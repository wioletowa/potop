//! NVIDIA through NVML loaded at run time, AMD through files of the amdgpu driver,
//! Intel and the load of single processes through DRM fdinfo counters.
use crate::util::{num, read};
use libc::{c_char, c_int, c_uint, c_ulonglong, c_void};
use std::collections::HashMap;
use crate::worker::{Slot, Worker};
use std::ffi::CString;
use std::sync::{Arc, Mutex};

type Dev = *mut c_void;
type U32Fn = unsafe extern "C" fn(Dev, *mut c_uint) -> c_int;
type U32x2Fn = unsafe extern "C" fn(Dev, *mut c_uint, *mut c_uint) -> c_int;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Sample {
    pid: c_uint,
    ts: c_ulonglong,
    sm: c_uint,
    mem: c_uint,
    enc: c_uint,
    dec: c_uint,
}

struct Nvml {
    lib: *mut c_void,
}

#[derive(Default, Clone)]
pub struct Reading {
    pub name: String,
    pub driver: String,
    pub util: f64,
    pub mem_used: f64,
    pub mem_total: f64,
    pub temp: Option<f64>,
    pub watts: Option<f64>,
    pub clock: Option<f64>,
    pub enc: Option<f64>,
    pub dec: Option<f64>,
    pub procs: Vec<(i32, f32)>,
    /// Lines only some drivers have.
    pub more: Vec<(&'static str, String)>,
}

impl Nvml {
    fn open() -> Option<Self> {
        unsafe {
            // The second path is NixOS: drivers are not on the library search path there.
            let lib = [c"libnvidia-ml.so.1", c"/run/opengl-driver/lib/libnvidia-ml.so.1"]
                .iter()
                .map(|n| libc::dlopen(n.as_ptr(), libc::RTLD_LAZY))
                .find(|l| !l.is_null())?;
            let n = Nvml { lib };
            let init: unsafe extern "C" fn() -> c_int = n.sym(c"nvmlInit_v2")?;
            if init() != 0 {
                libc::dlclose(lib);
                return None;
            }
            Some(n)
        }
    }
    unsafe fn sym<T: Copy>(&self, name: &std::ffi::CStr) -> Option<T> {
        let p = libc::dlsym(self.lib, name.as_ptr());
        if p.is_null() { None } else { Some(std::mem::transmute_copy(&p)) }
    }
    unsafe fn one(&self, name: &std::ffi::CStr, d: Dev) -> Option<f64> {
        let mut v = 0;
        (self.sym::<U32Fn>(name)?(d, &mut v) == 0).then_some(v as f64)
    }
    unsafe fn first(&self, name: &std::ffi::CStr, d: Dev) -> Option<f64> {
        let (mut v, mut period) = (0, 0);
        (self.sym::<U32x2Fn>(name)?(d, &mut v, &mut period) == 0).then_some(v as f64)
    }
    fn poll(&self, pci: &str, full: bool, procs: bool, last: &mut u64) -> Option<Reading> {
        unsafe {
            let mut d: Dev = std::ptr::null_mut();
            let bus = CString::new(pci).ok()?;
            let get: unsafe extern "C" fn(*const c_char, *mut Dev) -> c_int =
                self.sym(c"nvmlDeviceGetHandleByPciBusId_v2")?;
            if get(bus.as_ptr(), &mut d) != 0 {
                return None;
            }
            let mut r = Reading::default();
            let mut buf = [0 as c_char; 96];
            let name: unsafe extern "C" fn(Dev, *mut c_char, c_uint) -> c_int = self.sym(c"nvmlDeviceGetName")?;
            if name(d, buf.as_mut_ptr(), 96) == 0 {
                r.name = std::ffi::CStr::from_ptr(buf.as_ptr()).to_string_lossy().into();
            }
            let drv: unsafe extern "C" fn(*mut c_char, c_uint) -> c_int = self.sym(c"nvmlSystemGetDriverVersion")?;
            if drv(buf.as_mut_ptr(), 96) == 0 {
                r.driver = std::ffi::CStr::from_ptr(buf.as_ptr()).to_string_lossy().into();
                r.driver.insert_str(0, "nvidia ");
            }
            let mut u = [0 as c_uint; 2];
            let util: unsafe extern "C" fn(Dev, *mut [c_uint; 2]) -> c_int =
                self.sym(c"nvmlDeviceGetUtilizationRates")?;
            if util(d, &mut u) == 0 {
                r.util = u[0] as f64 / 100.0;
            }
            let mut m = [0 as c_ulonglong; 3];
            let mem: unsafe extern "C" fn(Dev, *mut [c_ulonglong; 3]) -> c_int = self.sym(c"nvmlDeviceGetMemoryInfo")?;
            if mem(d, &mut m) == 0 {
                (r.mem_total, r.mem_used) = (m[0] as f64, m[2] as f64);
            }
            let kind: Option<unsafe extern "C" fn(Dev, c_uint, *mut c_uint) -> c_int> =
                self.sym(c"nvmlDeviceGetTemperature");
            let mut v = 0;
            r.temp = kind.filter(|f| f(d, 0, &mut v) == 0).map(|_| v as f64);
            // These take 2 to 6 ms each.
            if full {
                let kind: Option<unsafe extern "C" fn(Dev, c_uint, *mut c_uint) -> c_int> =
                    self.sym(c"nvmlDeviceGetClockInfo");
                r.clock = kind.filter(|f| f(d, 0, &mut v) == 0).map(|_| v as f64);
                r.watts = self.one(c"nvmlDeviceGetPowerUsage", d).map(|w| w / 1000.0);
                r.enc = self.first(c"nvmlDeviceGetEncoderUtilization", d);
                r.dec = self.first(c"nvmlDeviceGetDecoderUtilization", d);
            }
            if !procs {
                return Some(r);
            }
            let per: Option<unsafe extern "C" fn(Dev, *mut Sample, *mut c_uint, c_ulonglong) -> c_int> =
                self.sym(c"nvmlDeviceGetProcessUtilization");
            if let Some(per) = per {
                let mut s = [Sample::default(); 128];
                let mut n = s.len() as c_uint;
                if per(d, s.as_mut_ptr(), &mut n, *last) == 0 {
                    let got = &mut s[..(n as usize).min(128)];
                    got.sort_by_key(|x| x.ts);
                    let mut by: HashMap<i32, f32> = HashMap::new();
                    for x in got.iter() {
                        *last = x.ts.max(*last);
                        by.insert(x.pid as i32, x.sm.max(x.enc).max(x.dec) as f32 / 100.0);
                    }
                    r.procs = by.into_iter().collect();
                }
            }
            Some(r)
        }
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe {
            if let Some(f) = self.sym::<unsafe extern "C" fn() -> c_int>(c"nvmlShutdown") {
                f();
            }
            libc::dlclose(self.lib);
        }
    }
}

/// `drm-*` fields of one fdinfo file.
#[derive(Default, Debug, PartialEq)]
pub struct FdInfo {
    pub pdev: String,
    pub client: u64,
    pub engines: Vec<(String, u64)>,
}

pub fn parse_fdinfo(s: &str) -> Option<FdInfo> {
    let mut f = FdInfo::default();
    let mut groups: Vec<(&str, u64)> = vec![];
    for (k, v) in s.lines().filter_map(|l| l.split_once(':')).map(|(k, v)| (k, v.trim())) {
        match k {
            "drm-pdev" => f.pdev = v.into(),
            "drm-client-id" => f.client = v.parse().ok()?,
            _ if k.starts_with("drm-engine-capacity-") => {
                groups.push((&k["drm-engine-capacity-".len()..], v.parse().ok().filter(|n| *n > 0)?));
            }
            _ => {
                if let (Some(e), Some(ns)) = (k.strip_prefix("drm-engine-"), v.strip_suffix(" ns")) {
                    f.engines.push((e.into(), ns.trim().parse().ok()?));
                }
            }
        }
    }
    // Several equal engines share one counter: 100% is all of them busy.
    for (e, ns) in &mut f.engines {
        *ns /= groups.iter().find(|g| g.0 == *e).map_or(1, |g| g.1);
    }
    (!f.engines.is_empty()).then_some(f)
}

#[derive(Default)]
pub struct Drm {
    fds: HashMap<i32, Vec<String>>,
    found: Slot<Vec<(i32, Vec<String>)>>,
    prev: HashMap<(String, u64), Vec<(String, u64)>>,
    turn: usize,
    /// Busy share per PCI device and engine.
    pub engines: HashMap<String, HashMap<String, f64>>,
    pub procs: HashMap<i32, f32>,
}

/// Every process has its descriptors listed once in this many ticks.
const ROUNDS: usize = 10;

fn drm_files(pid: i32) -> Vec<String> {
    let mut v = vec![];
    for e in std::fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten() {
        if std::fs::read_link(e.path()).is_ok_and(|l| l.starts_with("/dev/dri")) {
            v.extend(e.file_name().into_string());
        }
    }
    v
}

impl Drm {
    pub fn tick(&mut self, w: &mut Worker, pids: &[i32], dt: f64) {
        self.turn += 1;
        self.fds.extend(self.found.take().into_iter().flatten());
        if !self.found.busy() {
            let due = |p: &&i32| !self.fds.contains_key(p) || (**p as usize + self.turn) % ROUNDS == 0;
            let due: Vec<i32> = pids.iter().filter(due).copied().collect();
            self.found.ask(w, move || due.into_iter().map(|p| (p, drm_files(p))).collect());
        }
        self.engines.clear();
        self.procs.clear();
        let live: std::collections::HashSet<i32> = pids.iter().copied().collect();
        self.fds.retain(|p, _| live.contains(p));
        let mut now = HashMap::new();
        for (&p, fds) in &self.fds {
            for fd in fds {
                let Some(f) = read(format!("/proc/{p}/fdinfo/{fd}")).and_then(|s| parse_fdinfo(&s)) else { continue };
                let key = (f.pdev, f.client);
                if now.contains_key(&key) {
                    continue;
                }
                if let Some(old) = self.prev.get(&key) {
                    let dev = self.engines.entry(key.0.clone()).or_default();
                    for (e, ns) in &f.engines {
                        let was = old.iter().find(|o| o.0 == *e).map_or(*ns, |o| o.1);
                        let busy = ns.saturating_sub(was) as f64 / 1e9 / dt;
                        *dev.entry(e.clone()).or_default() += busy;
                        *self.procs.entry(p).or_default() += busy as f32;
                    }
                }
                now.insert(key, f.engines);
            }
        }
        self.prev = now;
    }
}

#[derive(Clone)]
pub struct Card {
    pub pci: String,
    pub node: String,
    pub vendor: String,
    pub name: String,
}

pub fn cards() -> Vec<Card> {
    let mut v = vec![];
    for n in crate::util::list("/sys/class/drm") {
        if !n.starts_with("card") || n.contains('-') {
            continue;
        }
        let node = format!("/sys/class/drm/{n}");
        let (Some(vendor), Some(id)) = (read(format!("{node}/device/vendor")), read(format!("{node}/device/device")))
        else { continue };
        let pci = std::fs::canonicalize(format!("{node}/device")).ok();
        let pci = pci.and_then(|p| Some(p.file_name()?.to_str()?.to_string())).unwrap_or_default();
        let (maker, d) = (vendor.trim_start_matches("0x"), id.trim_start_matches("0x"));
        // One AMD number covers several models, only the revision tells which.
        let revision = read(format!("{node}/device/revision")).filter(|_| maker == "1002");
        let exact = revision.and_then(|r| {
            let paths = [option_env!("POTOP_AMD_IDS").unwrap_or(""), "/usr/share/libdrm/amdgpu.ids"];
            amd_name(&paths.iter().find_map(read)?, d, r.trim_start_matches("0x"))
        });
        let name = exact.or_else(|| pci_name(maker, d)).unwrap_or(id);
        v.push(Card { pci, node, vendor, name });
    }
    v.sort_by(|a, b| a.pci.cmp(&b.pci));
    v
}

/// Lines of libdrm's list: `73BF,\tC1,\tAMD Radeon RX 6800 XT`.
fn amd_name(list: &str, device: &str, revision: &str) -> Option<String> {
    list.lines().find_map(|l| {
        let mut f = l.splitn(3, ',').map(str::trim);
        let same = f.next()?.eq_ignore_ascii_case(device) && f.next()?.eq_ignore_ascii_case(revision);
        f.next().filter(|n| same && !n.is_empty()).map(String::from)
    })
}

/// `CoffeeLake-H GT2 (UHD Graphics 630)` is sold as the part in brackets.
pub fn short_name(s: &str) -> String {
    // The bracket that the last one closes: names may have brackets of their own inside.
    let mut depth = 0;
    let open = s.char_indices().rev().find(|(_, c)| {
        depth += (*c == ')') as i32 - (*c == '(') as i32;
        depth == 0
    });
    let inner = open.filter(|_| s.ends_with(')')).map(|(i, _)| &s[i + 1..s.len() - 1]);
    let mut n = inner.map(str::trim).filter(|r| !r.is_empty()).unwrap_or(s.trim());
    for maker in ["NVIDIA ", "AMD ", "Intel "] {
        n = n.strip_prefix(maker).unwrap_or(n);
    }
    n.to_string()
}

fn pci_name(vendor: &str, device: &str) -> Option<String> {
    use std::io::{BufRead, BufReader};
    // Packages outside /usr give the path at build time.
    let paths = [option_env!("POTOP_PCI_IDS").unwrap_or(""), "/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"];
    let f = paths.iter().find_map(|p| std::fs::File::open(p).ok())?;
    let (mut r, mut l, mut inside) = (BufReader::new(f), Vec::new(), false);
    while r.read_until(b'\n', &mut l).ok()? > 0 {
        if l.first().is_some_and(|c| c.is_ascii_hexdigit()) {
            inside = l.starts_with(vendor.as_bytes());
        } else if inside && l.starts_with(b"\t") && l[1..].starts_with(device.as_bytes()) {
            let s = String::from_utf8_lossy(&l[1 + device.len()..]).trim().replace('[', "(").replace(']', ")");
            return Some(s);
        }
        l.clear();
    }
    None
}

/// NVML pulls in libcuda and holds over 20 MiB while loaded, but loading it takes about 5 ms.
/// So it is loaded for one reading and unloaded again; between readings the last one is shown.
///
/// Readings also keep a card with runtime power management awake, so after `IDLE` quiet ones
/// the card is left alone for `REST` readings and gets a chance to suspend.
#[derive(Default)]
struct NvidiaState {
    failed: bool,
    quiet: u32,
    resting: u32,
    turn: u32,
    last_sample: u64,
    last: Option<Reading>,
}
const EVERY: u32 = 3;
const IDLE: u32 = 5;
const REST: u32 = 20;

/// Asks the card from the background thread.
#[derive(Default)]
pub struct Nvidia {
    state: Arc<Mutex<NvidiaState>>,
    slot: Slot<Option<Reading>>,
    last: Option<Option<Reading>>,
}

impl Nvidia {
    /// Outer `None`: no answer yet. Inner `None`: asleep or not readable.
    pub fn poll(&mut self, w: &mut Worker, c: &Card, shown: bool, procs: bool) -> Option<Option<&Reading>> {
        self.last = self.slot.take().or(self.last.take());
        let (state, c) = (self.state.clone(), c.clone());
        self.slot.ask(w, move || state.lock().unwrap().poll(&c, shown, procs).cloned());
        self.last.as_ref().map(|r| r.as_ref())
    }
}

impl NvidiaState {
    /// `None`: asleep or not readable. `shown`: the card's page is open, read everything every time.
    fn poll(&mut self, c: &Card, shown: bool, procs: bool) -> Option<&Reading> {
        let first = self.turn == 0;
        self.turn += 1;
        if !first && !shown && self.turn % EVERY != 0 {
            return self.last.as_ref();
        }
        let auto = read(format!("{}/device/power/control", c.node)).as_deref() == Some("auto");
        let asleep = read(format!("{}/device/power/runtime_status", c.node)).as_deref() == Some("suspended");
        if self.failed || asleep {
            (self.last, self.resting) = (None, 0);
            return None;
        }
        if self.resting > 0 {
            self.resting -= 1;
            return self.last.as_ref();
        }
        let Some(lib) = Nvml::open() else {
            self.failed = true;
            return None;
        };
        let mut r = lib.poll(&c.pci, shown || first, procs, &mut self.last_sample);
        drop(lib);
        if let (Some(r), Some(old)) = (&mut r, &self.last) {
            if !shown {
                (r.watts, r.clock, r.enc, r.dec) = (old.watts, old.clock, old.enc, old.dec);
            }
        }
        self.quiet = if auto && r.as_ref().is_some_and(|r| r.util == 0.0) { self.quiet + 1 } else { 0 };
        if self.quiet >= IDLE {
            (self.quiet, self.resting) = (0, REST);
        }
        self.last = r;
        self.last.as_ref()
    }
}

/// Where the numbers of a card come from.
pub enum Source {
    Nvidia(Nvidia),
    Amd(Amd),
    /// Only what processes report in fdinfo.
    Counters,
}

impl Source {
    pub fn of(c: &Card) -> Self {
        let driver = std::fs::read_link(format!("{}/device/driver", c.node)).unwrap_or_default();
        match c.vendor.as_str() {
            "0x10de" => Source::Nvidia(Nvidia::default()),
            // The old `radeon` driver has none of these files.
            "0x1002" if driver.ends_with("amdgpu") => Source::Amd(Amd::default()),
            _ => Source::Counters,
        }
    }
}

/// Reading some of the files wakes a sleeping card or keeps it awake, so it gets pauses like NVIDIA does.
#[derive(Default)]
pub struct Amd {
    quiet: u32,
    resting: u32,
    last: Option<Reading>,
}
const AMD_IDLE: u32 = 15;
const AMD_REST: u32 = 60;

impl Amd {
    /// `None`: asleep. `engines`: busy shares from fdinfo, used where the driver gives no total.
    pub fn poll(&mut self, c: &Card, engines: Option<&HashMap<String, f64>>) -> Option<&Reading> {
        let dir = format!("{}/device", c.node);
        if read(format!("{dir}/power/runtime_status")).as_deref() == Some("suspended") {
            (self.last, self.resting) = (None, 0);
            return None;
        }
        if self.resting > 0 {
            self.resting -= 1;
            return self.last.as_ref();
        }
        let r = amd(&dir, engines);
        let auto = read(format!("{dir}/power/control")).as_deref() == Some("auto");
        self.quiet = if auto && r.util == 0.0 { self.quiet + 1 } else { 0 };
        if self.quiet >= AMD_IDLE {
            (self.quiet, self.resting) = (0, AMD_REST);
        }
        self.last = Some(r);
        self.last.as_ref()
    }
}

fn amd(dir: &str, engines: Option<&HashMap<String, f64>>) -> Reading {
    use crate::util::bytes;
    let g = |f: &str| num(format!("{dir}/{f}"));
    let hw = crate::util::list(format!("{dir}/hwmon")).first().map(|h| format!("{dir}/hwmon/{h}")).unwrap_or_default();
    let h = |f: &str| num(format!("{hw}/{f}"));
    let busy = |name: &str| {
        let all = engines?.iter().filter(|e| e.0 == name || e.0.strip_prefix(name).is_some_and(|r| r.starts_with('_')));
        all.map(|e| *e.1).reduce(f64::max).map(|v| v.min(1.0) * 100.0)
    };
    let most = || engines.into_iter().flatten().fold(0.0f64, |a, b| a.max(*b.1));
    let mut more = vec![];
    let mut add = |l, v: Option<String>| more.extend(v.map(|v| (l, v)));
    // Chips differ in which sensors they have, so the driver's labels decide.
    let sensor = |label: &str| {
        let i = (1..=3).find(|i| read(format!("{hw}/temp{i}_label")).as_deref() == Some(label))?;
        h(&format!("temp{i}_input")).map(|t| t / 1000.0)
    };
    add("Hot spot", sensor("junction").map(|t| format!("{t:.0} °C")));
    add("Memory temp", sensor("mem").map(|t| format!("{t:.0} °C")));
    add("Memory speed", h("freq2_input").map(|f| format!("{:.0} MHz", f / 1e6)));
    add("Memory bus", g("mem_busy_percent").map(|v| format!("{v:.0}%")));
    add("Shared memory", g("mem_info_gtt_used").zip(g("mem_info_gtt_total")).map(|(u, t)| format!("{} / {}", bytes(u), bytes(t))));
    add("Fan", h("fan1_input").map(|v| format!("{v:.0} RPM")));
    add("Power limit", h("power1_cap").filter(|v| *v > 0.0).map(|v| format!("{:.0} W", v / 1e6)));
    Reading {
        driver: "amdgpu".into(),
        util: g("gpu_busy_percent").map_or_else(most, |v| v / 100.0).clamp(0.0, 1.0),
        mem_used: g("mem_info_vram_used").unwrap_or(0.0),
        mem_total: g("mem_info_vram_total").unwrap_or(0.0),
        temp: sensor("edge").or_else(|| h("temp1_input").map(|t| t / 1000.0)),
        // Newer chips have only the momentary value.
        watts: h("power1_average").or_else(|| h("power1_input")).map(|w| w / 1e6),
        clock: h("freq1_input").map(|f| f / 1e6),
        enc: busy("enc"),
        dec: busy("dec"),
        more,
        ..Reading::default()
    }
}

pub fn intel_clock(c: &Card) -> Option<f64> {
    num(format!("{}/gt_act_freq_mhz", c.node))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    #[test]
    fn fdinfo() {
        let f = parse_fdinfo("pos:\t0\ndrm-client-id:\t42\ndrm-pdev:\t0000:00:02.0\ndrm-engine-render:\t150 ns\n").unwrap();
        assert_eq!(f, FdInfo { pdev: "0000:00:02.0".into(), client: 42, engines: vec![("render".into(), 150)] });
        assert!(parse_fdinfo("pos:\t0\n").is_none());
    }
    #[test]
    fn equal_engines_share_a_counter() {
        let s = "drm-driver:\tamdgpu\ndrm-client-id:\t7\ndrm-pdev:\t0000:03:00.0\ndrm-engine-gfx:\t900 ns\n\
                 drm-engine-compute:\t400 ns\ndrm-engine-capacity-compute:\t4\n";
        assert_eq!(parse_fdinfo(s).unwrap().engines, [("gfx".into(), 900), ("compute".into(), 100)]);
    }

    /// The driver's files in a temporary folder: there is no AMD card to test on.
    pub fn fake_amd(name: &str, files: &[(&str, &str)]) -> Card {
        let node = std::env::temp_dir().join(format!("potop-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&node);
        for (f, v) in files {
            let f = node.join("device").join(f);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, format!("{v}\n")).unwrap();
        }
        std::os::unix::fs::symlink("/x/drivers/amdgpu", node.join("device/driver")).unwrap();
        Card { pci: "0000:03:00.0".into(), node: node.display().to_string(), vendor: "0x1002".into(), name: "Navi".into() }
    }
    pub const DGPU: [(&str, &str); 18] = [
        ("power/control", "auto"), ("power/runtime_status", "active"), ("gpu_busy_percent", "37"),
        ("mem_busy_percent", "12"), ("mem_info_vram_total", "17163091968"), ("mem_info_vram_used", "4290772992"),
        ("mem_info_gtt_total", "16777216000"), ("mem_info_gtt_used", "104857600"),
        ("hwmon/hwmon3/temp1_label", "edge"), ("hwmon/hwmon3/temp1_input", "51000"),
        ("hwmon/hwmon3/temp2_label", "junction"), ("hwmon/hwmon3/temp2_input", "63000"),
        ("hwmon/hwmon3/power1_average", "87000000"), ("hwmon/hwmon3/power1_cap", "203000000"),
        ("hwmon/hwmon3/freq1_input", "2105000000"), ("hwmon/hwmon3/freq2_input", "1000000000"),
        ("hwmon/hwmon3/fan1_input", "1340"), ("hwmon/hwmon3/name", "amdgpu"),
    ];
    #[test]
    fn amd_desktop_card() {
        let c = fake_amd("dgpu", &DGPU);
        let Source::Amd(mut a) = Source::of(&c) else { panic!("not taken for amdgpu") };
        let r = a.poll(&c, None).unwrap();
        assert_eq!((r.util, r.temp, r.watts, r.clock), (0.37, Some(51.0), Some(87.0), Some(2105.0)));
        assert_eq!((r.mem_used, r.mem_total), (4290772992.0, 17163091968.0));
        for l in [("Hot spot", "63 °C"), ("Memory speed", "1000 MHz"), ("Fan", "1340 RPM"), ("Power limit", "203 W")] {
            assert!(r.more.contains(&(l.0, l.1.into())), "{l:?} in {:?}", r.more);
        }
        assert!(!r.more.iter().any(|l| l.0 == "Memory temp"));
        std::fs::remove_dir_all(&c.node).unwrap();
    }
    #[test]
    fn amd_integrated_without_total() {
        let c = fake_amd("apu", &[("hwmon/hwmon1/temp1_input", "44000"), ("hwmon/hwmon1/power1_input", "9000000")]);
        let e = HashMap::from([("gfx".to_string(), 0.4), ("enc_1".into(), 0.6), ("dec".into(), 0.1)]);
        let r = amd(&format!("{}/device", c.node), Some(&e));
        assert_eq!((r.util, r.temp, r.watts, r.enc, r.dec), (0.6, Some(44.0), Some(9.0), Some(60.0), Some(10.0)));
        assert!(r.more.is_empty() && r.clock.is_none());
        std::fs::remove_dir_all(&c.node).unwrap();
    }
    #[test]
    fn idle_amd_is_left_alone() {
        let c = fake_amd("idle", &DGPU);
        let set = |f: &str, v: &str| std::fs::write(format!("{}/device/{f}", c.node), v).unwrap();
        let mut a = Amd::default();
        set("gpu_busy_percent", "0");
        (0..AMD_IDLE).for_each(|_| assert_eq!(a.poll(&c, None).unwrap().util, 0.0));
        // Not read during the pause.
        set("gpu_busy_percent", "80");
        (0..AMD_REST).for_each(|_| assert_eq!(a.poll(&c, None).unwrap().util, 0.0));
        assert_eq!(a.poll(&c, None).unwrap().util, 0.8);
        set("power/runtime_status", "suspended");
        assert!(a.poll(&c, None).is_none());
        std::fs::remove_dir_all(&c.node).unwrap();
    }
    #[test]
    fn names_people_know() {
        for (full, short) in [
            ("CoffeeLake-H GT2 (UHD Graphics 630)", "UHD Graphics 630"),
            ("Navi 21 (Radeon RX 6800/6800 XT / 6900 XT)", "Radeon RX 6800/6800 XT / 6900 XT"),
            ("NVIDIA GeForce RTX 3060", "GeForce RTX 3060"),
            ("Quadro T2000", "Quadro T2000"),
            ("GB20B (RTX Spark N1X (6144-core Blackwell RTX GPU))", "RTX Spark N1X (6144-core Blackwell RTX GPU)"),
            ("RV350/M10 (Mobility Radeon 9600 (PRO) / 9700)", "Mobility Radeon 9600 (PRO) / 9700"),
            ("Odd ()", "Odd ()"),
            ("0x3e9b", "0x3e9b"),
        ] {
            assert_eq!(short_name(full), short);
        }
        let list = "# comment\n1.0.0\n73BF,\tC0,\tAMD Radeon RX 6900 XT\n73BF,\tC1,\tAMD Radeon RX 6800 XT\n";
        assert_eq!(amd_name(list, "73bf", "c1").as_deref(), Some("AMD Radeon RX 6800 XT"));
        assert_eq!(amd_name(list, "73bf", "ff"), None);
    }
    #[test]
    fn sample_layout() {
        assert_eq!(std::mem::size_of::<Sample>(), 32);
    }
}
