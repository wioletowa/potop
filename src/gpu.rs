//! NVIDIA through NVML loaded at run time, Intel through DRM fdinfo counters.
use crate::util::{num, read};
use libc::{c_char, c_int, c_uint, c_ulonglong, c_void};
use std::collections::HashMap;
use std::ffi::CString;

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

#[derive(Default)]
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
    for (k, v) in s.lines().filter_map(|l| l.split_once(':')).map(|(k, v)| (k, v.trim())) {
        match k {
            "drm-pdev" => f.pdev = v.into(),
            "drm-client-id" => f.client = v.parse().ok()?,
            _ => {
                if let (Some(e), Some(ns)) = (k.strip_prefix("drm-engine-"), v.strip_suffix(" ns")) {
                    f.engines.push((e.into(), ns.trim().parse().ok()?));
                }
            }
        }
    }
    (!f.engines.is_empty()).then_some(f)
}

#[derive(Default)]
pub struct Drm {
    fds: HashMap<i32, Vec<String>>,
    prev: HashMap<(String, u64), Vec<(String, u64)>>,
    turn: usize,
    /// Busy share per PCI device and engine.
    pub engines: HashMap<String, HashMap<String, f64>>,
    pub procs: HashMap<i32, f32>,
}

/// Every process has its descriptors listed once in this many ticks.
const ROUNDS: usize = 10;

impl Drm {
    pub fn tick(&mut self, pids: &[i32], dt: f64) {
        self.turn += 1;
        for &p in pids {
            let new = !self.fds.contains_key(&p);
            if !new && (p as usize + self.turn) % ROUNDS != 0 {
                continue;
            }
            let mut v = vec![];
            for e in std::fs::read_dir(format!("/proc/{p}/fd")).into_iter().flatten().flatten() {
                if std::fs::read_link(e.path()).is_ok_and(|l| l.starts_with("/dev/dri")) {
                    v.extend(e.file_name().into_string());
                }
            }
            self.fds.insert(p, v);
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
        let name = pci_name(vendor.trim_start_matches("0x"), id.trim_start_matches("0x")).unwrap_or(id);
        v.push(Card { pci, node, vendor, name });
    }
    v.sort_by(|a, b| a.pci.cmp(&b.pci));
    v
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
pub struct Nvidia {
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

impl Nvidia {
    pub fn new() -> Self {
        Nvidia { failed: false, quiet: 0, resting: 0, turn: 0, last_sample: 0, last: None }
    }
    /// `None`: asleep or not readable. `shown`: the card's page is open, read everything every time.
    pub fn poll(&mut self, c: &Card, shown: bool, procs: bool) -> Option<&Reading> {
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

pub fn intel_clock(c: &Card) -> Option<f64> {
    num(format!("{}/gt_act_freq_mhz", c.node))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fdinfo() {
        let f = parse_fdinfo("pos:\t0\ndrm-client-id:\t42\ndrm-pdev:\t0000:00:02.0\ndrm-engine-render:\t150 ns\n").unwrap();
        assert_eq!(f, FdInfo { pdev: "0000:00:02.0".into(), client: 42, engines: vec![("render".into(), 150)] });
        assert!(parse_fdinfo("pos:\t0\n").is_none());
    }
    #[test]
    fn sample_layout() {
        assert_eq!(std::mem::size_of::<Sample>(), 32);
    }
}
