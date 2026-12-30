//! Devices of the Performance tab, all described by one generic structure.
use crate::gpu::{cards, intel_clock, Card, Drm, Source};
use crate::worker::{Sensors, Worker};
use crate::util::{bits, bytes, list, nice, num, read};
use std::collections::{HashMap, VecDeque};
use std::path::Path;

/// Enough for two samples per terminal column at any interval.
const HISTORY: usize = 1200;

pub enum Scale {
    Fixed(f64, String),
    /// Smallest top, unit the steps are counted in, label.
    Auto(f64, f64, fn(f64) -> String),
}

pub struct Graph {
    pub title: &'static str,
    pub scale: Scale,
    pub series: Vec<VecDeque<f32>>,
    /// Samples ever pushed: keeps buckets in place while the graph scrolls.
    count: u64,
    /// Sources read once a second glide to this value instead of making steps.
    target: Option<f64>,
}

/// What a graph shows in a given number of dot columns.
pub struct View {
    pub max: f64,
    pub top: String,
    pub span: String,
    pub curves: Vec<Vec<Option<f32>>>,
}

impl Graph {
    fn new(title: &'static str, n: usize) -> Self {
        let scale = Scale::Fixed(1.0, "100%".into());
        Graph { title, scale, series: vec![VecDeque::new(); n], count: 0, target: None }
    }
    fn push(&mut self, v: &[f64]) {
        for (s, v) in self.series.iter_mut().zip(v) {
            if s.len() == HISTORY {
                s.pop_front();
            }
            s.push_back(*v as f32);
        }
        self.count += 1;
    }
    pub fn view(&self, dots: usize, interval: u32) -> View {
        let window = if interval < 500 { 20_000 } else { 60_000 };
        let n = (window / interval).max(10) as usize;
        let len = self.series.first().map_or(0, |s| s.len());
        let (shown, curves): (usize, Vec<Vec<Option<f32>>>) = if n * 2 <= dots {
            let curve = |s: &VecDeque<f32>| {
                let at = |i: usize| {
                    let p = i as f32 / (dots - 1) as f32 * (n - 1) as f32 + len as f32 - n as f32;
                    if p < 0.0 {
                        return None;
                    }
                    let a = *s.get(p as usize)?;
                    Some(a + (s.get(p as usize + 1).copied().unwrap_or(a) - a) * p.fract())
                };
                (0..dots).map(at).collect()
            };
            (n, self.series.iter().map(curve).collect())
        } else {
            let k = n.div_ceil(dots.max(1));
            let first = self.count - len as u64;
            let newest = self.count.saturating_sub(1) / k as u64;
            let curve = |s: &VecDeque<f32>| {
                let at = |i: usize| {
                    let b = (newest + 1 + i as u64).checked_sub(dots as u64)? * k as u64;
                    let from = b.max(first);
                    let to = (b + k as u64).min(self.count);
                    if from >= to {
                        return None;
                    }
                    Some((from..to).map(|x| s[(x - first) as usize]).sum::<f32>() / (to - from) as f32)
                };
                (0..dots).map(at).collect()
            };
            (dots * k, self.series.iter().map(curve).collect())
        };
        let (max, top) = match &self.scale {
            Scale::Fixed(m, t) => (*m, t.clone()),
            Scale::Auto(floor, unit, f) => {
                let m = curves.iter().flatten().flatten().fold(*floor, |a, b| a.max(*b as f64));
                let m = nice(m / unit) * unit;
                (m, f(m))
            }
        };
        let secs = (shown as f64 * interval as f64 / 1000.0).round() as u64;
        let span = match secs {
            60 => "1 minute".into(),
            0..=119 => format!("{secs} seconds"),
            _ => format!("{} minutes", (secs + 30) / 60),
        };
        View { max, top, span, curves }
    }
}

/// Order of kinds is the order in the sidebar and in `Theme::dev`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    Cpu,
    Mem,
    Disk,
    Net,
    Fan,
    Battery,
    Gpu,
}

pub struct Device {
    pub key: String,
    pub kind: Kind,
    pub title: String,
    pub model: String,
    pub lines: [String; 2],
    pub off: bool,
    pub graphs: Vec<Graph>,
    pub big: Vec<(&'static str, String)>,
    pub small: Vec<(&'static str, String)>,
    seen: bool,
}

fn device<'a>(v: &'a mut Vec<Device>, kind: Kind, key: &str, graphs: &[(&'static str, usize)]) -> &'a mut Device {
    let i = v.iter().position(|d| d.key == key).unwrap_or_else(|| {
        let i = v.partition_point(|d| (d.kind, d.key.as_str()) < (kind, key));
        let graphs = graphs.iter().map(|(t, n)| Graph::new(t, *n)).collect();
        v.insert(i, Device {
            key: key.into(), kind, title: String::new(), model: String::new(), lines: Default::default(), off: false,
            graphs, big: vec![], small: vec![], seen: true,
        });
        i
    });
    v[i].seen = true;
    // Some graphs are only known after the first reading of a slow sensor.
    for (t, n) in graphs.iter().skip(v[i].graphs.len()) {
        v[i].graphs.push(Graph::new(t, *n));
    }
    &mut v[i]
}

fn pct(v: f64) -> String {
    if v.is_nan() {
        return "…".into();
    }
    format!("{:.0}%", v * 100.0)
}
fn temp(t: Option<f64>) -> String {
    t.map_or(String::new(), |t| format!(" ({t:.0} °C)"))
}

struct Hw {
    name: String,
    dir: String,
    device: String,
    fans: Vec<usize>,
}

/// The previous counters for graphs (every tick) and for numbers (twice a second at most).
#[derive(Default)]
struct Rate<T> {
    fast: T,
    slow: T,
}

#[derive(Clone, Copy, Default)]
pub struct Tick {
    /// Seconds since the last tick, and since numbers and slow sources were last read.
    pub dt: f64,
    pub dt_text: f64,
    pub dt_slow: f64,
    pub text: bool,
    pub slow: bool,
}

struct Disk {
    name: String,
    size: f64,
    ty: &'static str,
    model: String,
    temp: Option<f64>,
}

struct Net {
    name: String,
    ty: &'static str,
    state: String,
    off: bool,
}

#[derive(Default)]
pub struct Sys {
    worker: Worker,
    sensors: Sensors,
    news: u32,
    pub devices: Vec<Device>,
    pub cores: Vec<Graph>,
    pub ncpu: usize,
    pub drm: Drm,
    pub gpu_procs: HashMap<i32, f32>,
    pub mem_total: f64,
    /// Load of each core for the numbers.
    pub loads: Vec<f64>,
    cpu_prev: Rate<Vec<(u64, u64)>>,
    cpu_temp: Option<f64>,
    cpu_info: Vec<(&'static str, String)>,
    cpu_name: String,
    disks: Vec<Disk>,
    smart: crate::smart::Reader,
    disk_prev: HashMap<String, Rate<[f64; 5]>>,
    nets: Vec<Net>,
    net_prev: HashMap<String, Rate<[f64; 2]>>,
    hw: Vec<Hw>,
    cards: Vec<(Card, Source)>,
}

fn cpu_times(l: &str) -> (u64, u64) {
    let n: Vec<u64> = l.split_ascii_whitespace().skip(1).take(8).filter_map(|v| v.parse().ok()).collect();
    (n.iter().sum(), n.get(3).unwrap_or(&0) + n.get(4).unwrap_or(&0))
}

pub fn meminfo(s: &str) -> HashMap<&str, f64> {
    s.lines()
        .filter_map(|l| l.split_once(':'))
        .filter_map(|(k, v)| Some((k, v.split_ascii_whitespace().next()?.parse::<f64>().ok()? * 1024.0)))
        .collect()
}

impl Sys {
    pub fn new() -> Self {
        let mut s = Sys::default();
        for n in list("/sys/class/hwmon") {
            let dir = format!("/sys/class/hwmon/{n}");
            let device = std::fs::canonicalize(format!("{dir}/device")).map(|p| p.display().to_string());
            let fans = (1..=8).filter(|i| Path::new(&format!("{dir}/fan{i}_input")).exists()).collect();
            s.hw.push(Hw { fans, name: read(format!("{dir}/name")).unwrap_or_default(), device: device.unwrap_or_default(), dir });
        }
        s.cards = cards().into_iter().map(|c| { let s = Source::of(&c); (c, s) }).collect();
        s.static_cpu();
        s
    }

    fn static_cpu(&mut self) {
        let info = read("/proc/cpuinfo").unwrap_or_default();
        let get = |k: &str| {
            info.lines().find(|l| l.starts_with(k)).and_then(|l| l.split_once(':')).map(|x| x.1.trim().to_string())
        };
        self.cpu_name = get("model name").unwrap_or("CPU".into()).replace("(R)", "®").replace("(TM)", "™");
        let flags = get("flags").unwrap_or_default();
        let has = |f| flags.split(' ').any(|x| x == f);
        let c = "/sys/devices/system/cpu";
        let (mut sockets, mut caches) = (std::collections::HashSet::new(), HashMap::new());
        for i in 0.. {
            let Some(p) = read(format!("{c}/cpu{i}/topology/physical_package_id")) else {
                if Path::new(&format!("{c}/cpu{i}")).exists() { continue } else { break }
            };
            sockets.insert(p);
            for ix in list(format!("{c}/cpu{i}/cache")).iter().filter(|n| n.starts_with("index")) {
                let g = |f| read(format!("{c}/cpu{i}/cache/{ix}/{f}")).unwrap_or_default();
                let kib: f64 = g("size").trim_end_matches('K').parse().unwrap_or(0.0);
                caches.insert((g("level"), g("type"), g("shared_cpu_map")), kib * 1024.0);
            }
        }
        let mut v = vec![];
        if let Some(b) = num(format!("{c}/cpu0/cpufreq/base_frequency")) {
            v.push(("Base speed", format!("{:.2} GHz", b / 1e6)));
        }
        v.push(("Sockets", sockets.len().to_string()));
        v.push(("Virtual processors", info.lines().filter(|l| l.starts_with("processor")).count().to_string()));
        let virt = if has("vmx") { "Intel VT-x" } else if has("svm") { "AMD-V" } else { "" };
        let kvm = if Path::new("/dev/kvm").exists() && !virt.is_empty() { "KVM / " } else { "" };
        v.push(("Virtualization", if virt.is_empty() { "No".into() } else { format!("{kvm}{virt}") }));
        v.push(("Virtual machine", if has("hypervisor") { "Yes" } else { "No" }.into()));
        for (l, t) in [("1", "L1 cache"), ("2", "L2 cache"), ("3", "L3 cache")] {
            let sum: f64 = caches.iter().filter(|(k, _)| k.0 == l).map(|x| x.1).sum();
            if sum > 0.0 {
                v.push((t, bytes(sum)));
            }
        }
        self.cpu_info = v;
    }

    /// `shown` is the open device page, `apps` tells that the process list is open.
    pub fn tick(&mut self, t: Tick, pids: &[i32], shown: &str, apps: bool) {
        if t.slow {
            self.devices.iter_mut().for_each(|d| d.seen = false);
            self.find();
        }
        self.cpu(t, pids.len());
        self.mem(t);
        self.disk(t);
        self.net(t);
        if t.slow {
            self.fans();
            self.batteries();
            self.gpus(t.dt_slow, pids, shown, apps);
            self.sensors.refresh(&mut self.worker);
            self.devices.retain(|d| d.seen);
        }
        let ease = (t.dt / 0.4).min(1.0);
        for g in self.devices.iter_mut().flat_map(|d| &mut d.graphs) {
            if let Some(to) = g.target {
                let last = g.series[0].back().map_or(to, |v| *v as f64);
                g.push(&[last + (to - last) * ease]);
            }
        }
    }

    /// Right after the start a slow answer has come in: worth showing at once.
    pub fn news(&mut self) -> bool {
        let n = self.worker.done().min(3);
        std::mem::replace(&mut self.news, n) != n
    }

    /// Disks, interfaces and temperatures: things that rarely change.
    fn find(&mut self) {
        self.cpu_temp = self.hw_temp(&["coretemp", "k10temp", "zenpower", "cpu_thermal", "acpitz"]);
        self.disks.clear();
        for name in list("/sys/block") {
            if ["loop", "zram", "ram", "dm-", "md", "sr", "fd"].iter().any(|p| name.starts_with(p)) {
                continue;
            }
            let b = format!("/sys/block/{name}");
            let size = num(format!("{b}/size")).unwrap_or(0.0) * 512.0;
            if size == 0.0 {
                continue;
            }
            let dev = std::fs::canonicalize(format!("{b}/device")).map(|p| p.display().to_string()).unwrap_or_default();
            let temp = self.hw.iter().find(|h| h.device == dev && !dev.is_empty())
                .and_then(|h| self.sensors.num(format!("{}/temp1_input", h.dir))).map(|t| t / 1000.0);
            let rot = num(format!("{b}/queue/rotational")) == Some(1.0);
            let ty = if name.starts_with("nvme") { "NVMe" } else if rot { "HDD" } else { "SSD" };
            let model = read(format!("{b}/device/model")).unwrap_or_default();
            let temp = temp.or_else(|| self.smart.disks.get(&name)?.temp);
            self.disks.push(Disk { name, size, ty, model, temp });
        }
        self.smart.tick(self.disks.iter().map(|d| d.name.clone()).collect());
        self.nets.clear();
        for name in list("/sys/class/net") {
            let b = format!("/sys/class/net/{name}");
            let uevent = read(format!("{b}/uevent")).unwrap_or_default();
            let vpn = uevent.contains("DEVTYPE=wireguard") || Path::new(&format!("{b}/tun_flags")).exists();
            if !vpn && !Path::new(&format!("{b}/device")).exists() {
                continue;
            }
            let ty = if vpn { "VPN" } else if uevent.contains("DEVTYPE=wlan") { "Wireless" } else { "Wired" };
            let state = read(format!("{b}/operstate")).unwrap_or_default();
            let off = state == "down" || state == "lowerlayerdown";
            self.nets.push(Net { name, ty, state, off });
        }
    }

    fn hw_temp(&self, names: &[&str]) -> Option<f64> {
        let h = names.iter().find_map(|n| self.hw.iter().find(|h| h.name == *n))?;
        self.sensors.num(format!("{}/temp1_input", h.dir)).map(|t| t / 1000.0)
    }

    fn cpu(&mut self, tick: Tick, procs: usize) {
        let stat = read("/proc/stat").unwrap_or_default();
        let now: Vec<_> = stat.lines().take_while(|l| l.starts_with("cpu")).map(cpu_times).collect();
        let first = self.cpu_prev.fast.len() != now.len();
        if first {
            self.cpu_prev = Rate { fast: now.clone(), slow: now.clone() };
        }
        let load = |i: usize, old: &[(u64, u64)]| {
            let d = now[i].0.saturating_sub(old[i].0);
            if d == 0 { 0.0 } else { 1.0 - (now[i].1.saturating_sub(old[i].1) as f64 / d as f64).min(1.0) }
        };
        self.ncpu = now.len().saturating_sub(1).max(1);
        if self.cores.len() != self.ncpu {
            self.cores = (0..self.ncpu).map(|_| Graph::new("", 1)).collect();
        }
        let t = self.cpu_temp;
        let graphs: &[_] = &[("Utilization", 1), ("Temperature", 1)];
        let d = device(&mut self.devices, Kind::Cpu, "cpu", &graphs[..1 + t.is_some() as usize]);
        if !first {
            d.graphs[0].push(&[load(0, &self.cpu_prev.fast)]);
            for (i, g) in self.cores.iter_mut().enumerate().take(now.len() - 1) {
                // One core counts about ten clock ticks in 100 ms, so its line is smoothed a little.
                let v = load(i + 1, &self.cpu_prev.fast);
                let last = g.series[0].back().map_or(v, |x| *x as f64);
                g.push(&[last + (v - last) * (tick.dt / 0.25).min(1.0)]);
            }
        }
        if let (Some(t), Some(g)) = (t, d.graphs.get_mut(1)) {
            g.target = Some(t);
            g.scale = Scale::Fixed(100.0, "100 °C".into());
        }
        if !tick.text || now.is_empty() {
            self.cpu_prev.fast = now;
            return;
        }
        // Nothing to compare with yet. The counters alone would give the average since boot.
        let known = |v: f64| if first { f64::NAN } else { v };
        let u = known(load(0, &self.cpu_prev.slow));
        self.loads = (1..now.len()).map(|i| known(load(i, &self.cpu_prev.slow))).collect();
        d.title = "CPU".into();
        d.model.clone_from(&self.cpu_name);
        d.lines = [self.cpu_name.clone(), pct(u) + &temp(t)];
        self.cpu_prev = Rate { fast: now.clone(), slow: now };
        if !tick.slow {
            if let Some(b) = d.big.first_mut() {
                b.1 = pct(u);
            }
            return;
        }
        let p = "/sys/devices/system/cpu/cpu";
        let f: Vec<f64> =
            (0..self.ncpu).filter_map(|i| num(format!("{p}{i}/cpufreq/scaling_cur_freq"))).collect();
        d.big = vec![("Utilization", pct(u))];
        if !f.is_empty() {
            d.big.push(("Speed", format!("{:.2} GHz", f.iter().sum::<f64>() / f.len() as f64 / 1e6)));
        }
        d.big.push(("Processes", procs.to_string()));
        let la = read("/proc/loadavg").unwrap_or_default();
        d.big.push(("Threads", la.split(['/', ' ']).nth(4).unwrap_or("?").into()));
        let fnr = read("/proc/sys/fs/file-nr").unwrap_or_default();
        d.big.push(("Handles", fnr.split_ascii_whitespace().next().unwrap_or("?").into()));
        let up = read("/proc/uptime").and_then(|s| s.split('.').next()?.parse::<u64>().ok()).unwrap_or(0);
        d.big.push(("Up time", format!("{:02}:{:02}:{:02}:{:02}", up / 86400, up / 3600 % 24, up / 60 % 60, up % 60)));
        if let Some(t) = t {
            d.big.push(("Temperature", format!("{t:.0} °C")));
        }
        d.small.clone_from(&self.cpu_info);
        for (l, f) in [
            ("Cpufreq driver", "scaling_driver"),
            ("Governor", "scaling_governor"),
            ("Power preference", "energy_performance_preference"),
        ] {
            if let Some(v) = read(format!("{p}0/cpufreq/{f}")) {
                d.small.push((l, v));
            }
        }
    }

    fn mem(&mut self, tick: Tick) {
        let raw = read("/proc/meminfo").unwrap_or_default();
        let m = meminfo(&raw);
        let g = |k: &str| m.get(k).copied().unwrap_or(0.0);
        let (total, avail, swap) = (g("MemTotal").max(1.0), g("MemAvailable"), g("SwapTotal"));
        let used = total - avail;
        self.mem_total = total;
        let graphs: &[_] = &[("Memory usage", 1), ("Swap usage", 1)];
        let d = device(&mut self.devices, Kind::Mem, "mem", &graphs[..1 + (swap > 0.0) as usize]);
        d.graphs[0].push(&[used]);
        d.graphs[0].scale = Scale::Fixed(total, bytes(total));
        let su = swap - g("SwapFree");
        if let Some(gr) = d.graphs.get_mut(1) {
            gr.push(&[su]);
            gr.scale = Scale::Fixed(swap.max(1.0), bytes(swap));
        }
        if !tick.text {
            return;
        }
        d.title = "Memory".into();
        d.model = bytes(total);
        d.lines = [format!("{} / {}", bytes(used), bytes(total)), pct(used / total)];
        d.big = vec![
            ("In use", bytes(used)),
            ("Available", bytes(avail)),
            ("Committed", bytes(g("Committed_AS"))),
            ("Cached", bytes(g("Cached") + g("SReclaimable") - g("Shmem"))),
            ("Swap used", bytes(su)),
        ];
        d.small = vec![
            ("Free", bytes(g("MemFree"))),
            ("Buffers", bytes(g("Buffers"))),
            ("Shared", bytes(g("Shmem"))),
            ("Kernel slab", bytes(g("Slab"))),
            ("Dirty", bytes(g("Dirty"))),
            ("Swap total", bytes(swap)),
        ];
        if g("Zswap") > 0.0 {
            d.small.push(("Zswap", bytes(g("Zswap"))));
        }
    }

    fn disk(&mut self, tick: Tick) {
        for (n, Disk { name, size, ty, model, temp: t }) in self.disks.iter().enumerate() {
            let Some(stat) = read(format!("/sys/block/{name}/stat")) else { continue };
            let s: Vec<f64> = stat.split_ascii_whitespace().filter_map(|v| v.parse().ok()).collect();
            if s.len() < 10 {
                continue;
            }
            // ios, bytes read, bytes written, ms waited, ms active
            let now = [s[0] + s[4], s[2] * 512.0, s[6] * 512.0, s[3] + s[7], s[9]];
            let key = format!("disk-{name}");
            let d = device(&mut self.devices, Kind::Disk, &key, &[("Active time", 1), ("Read and write", 2)]);
            d.graphs[1].scale = Scale::Auto(1048576.0, 1048576.0, |v| bytes(v) + "/s");
            let old = self.disk_prev.get(name.as_str()).map(|p| (p.fast, p.slow));
            let (fast, slow) = old.unwrap_or((now, now));
            if old.is_some() {
                let df = |i: usize| (now[i] - fast[i]).max(0.0) / tick.dt;
                d.graphs[0].push(&[(df(4) / 1000.0).min(1.0)]);
                d.graphs[1].push(&[df(1), df(2)]);
            }
            self.disk_prev.insert(name.clone(), Rate { fast: now, slow: if tick.text { now } else { slow } });
            if !tick.text {
                continue;
            }
            let t = *t;
            let df = |i: usize| (now[i] - slow[i]).max(0.0);
            let active = (df(4) / 1000.0 / tick.dt_text).min(1.0);
            let (rd, wr) = (df(1) / tick.dt_text, df(2) / tick.dt_text);
            d.title = format!("{ty} {n} ({name})");
            d.model.clone_from(model);
            d.lines = [d.model.clone(), pct(active) + &temp(t)];
            d.big = vec![
                ("Active time", pct(active)),
                ("Read speed", bytes(rd) + "/s"),
                ("Write speed", bytes(wr) + "/s"),
                ("Response time", format!("{:.1} ms", if df(0) > 0.0 { df(3) / df(0) } else { 0.0 })),
            ];
            if let Some(t) = t {
                d.big.push(("Temperature", format!("{t:.0} °C")));
            }
            let smart = self.smart.disks.get(name.as_str());
            d.big.extend(smart.into_iter().flat_map(crate::smart::totals));
            if !tick.slow {
                continue;
            }
            d.small = vec![
                ("Capacity", bytes(*size)),
                ("Type", (*ty).into()),
                ("Read since boot", bytes(now[1])),
                ("Written since boot", bytes(now[2])),
            ];
            let mounts = read("/proc/self/mounts").unwrap_or_default();
            let mut done = vec![];
            let mut system = "No";
            for (src, dst) in mounts.lines().filter_map(|l| { let mut w = l.split(' '); Some((w.next()?, w.next()?)) }) {
                let part = src.strip_prefix("/dev/").and_then(|s| s.strip_prefix(name.as_str()));
                if part.is_none_or(|p| !p.trim_start_matches('p').chars().all(|c| c.is_ascii_digit())) {
                    continue;
                }
                if dst == "/" {
                    system = "Yes";
                }
                if done.contains(&src) {
                    continue;
                }
                done.push(src);
                unsafe {
                    let mut v: libc::statvfs = std::mem::zeroed();
                    let c = std::ffi::CString::new(dst).unwrap_or_default();
                    if libc::statvfs(c.as_ptr(), &mut v) == 0 {
                        let (all, free) = (v.f_blocks as f64, v.f_bfree as f64);
                        let used = (all - free) * v.f_frsize as f64;
                        d.small.push(("Used", format!("{} {}", bytes(used), dst)));
                    }
                }
            }
            d.small.insert(2, ("System disk", system.into()));
            if let Some(s) = smart {
                d.small.extend(s.small.iter().cloned());
                d.small.push(("SMART read", s.age()));
            }
        }
    }

    fn net(&mut self, tick: Tick) {
        for Net { name, ty, state, off } in &self.nets {
            let b = format!("/sys/class/net/{name}");
            let g = |f| num(format!("{b}/statistics/{f}")).unwrap_or(0.0);
            let now = [g("tx_bytes"), g("rx_bytes")];
            let d = device(&mut self.devices, Kind::Net, &format!("net-{name}"), &[("Receive and send", 2)]);
            d.graphs[0].scale = Scale::Auto(12500.0, 125.0, bits);
            let old = self.net_prev.get(name.as_str()).map(|p| (p.fast, p.slow));
            let (fast, slow) = old.unwrap_or((now, now));
            if old.is_some() {
                // Packets come in bursts: smoothing keeps the line readable at 100 ms.
                let ease = (tick.dt / 0.3).min(1.0);
                let v: Vec<f64> = [1, 0].iter().zip(&d.graphs[0].series).map(|(i, s)| {
                    let v = (now[*i] - fast[*i]).max(0.0) / tick.dt;
                    let last = s.back().map_or(v, |x| *x as f64);
                    last + (v - last) * ease
                }).collect();
                d.graphs[0].push(&v);
            }
            self.net_prev.insert(name.clone(), Rate { fast: now, slow: if tick.text { now } else { slow } });
            if !tick.text {
                continue;
            }
            let (tx, rx) = ((now[0] - slow[0]).max(0.0) / tick.dt_text, (now[1] - slow[1]).max(0.0) / tick.dt_text);
            d.title = format!("{ty} ({name})");
            d.model.clone_from(name);
            d.off = *off;
            d.lines = if d.off {
                ["Unavailable".into(), String::new()]
            } else {
                [format!("S: {}", bits(tx)), format!("R: {}", bits(rx))]
            };
            d.big = vec![
                ("Send", bits(tx)),
                ("Receive", bits(rx)),
                ("Total sent", bytes(now[0])),
                ("Total received", bytes(now[1])),
            ];
            if !tick.slow {
                continue;
            }
            d.small = vec![("State", state.clone())];
            if let Some(s) = num(format!("{b}/speed")).filter(|s| *s > 0.0) {
                d.small.push(("Link speed", format!("{s:.0} Mbps")));
            }
            d.small.extend(addresses(name));
            if let Some(a) = read(format!("{b}/address")).filter(|a| !a.is_empty()) {
                d.small.push(("MAC", a));
            }
        }
    }

    fn fans(&mut self) {
        let mut n = 0;
        // Fans of AMD cards are on the page of the card: reading them here would keep it awake.
        for h in self.hw.iter().filter(|h| h.name != "amdgpu") {
            for &i in &h.fans {
                let Some(rpm) = self.sensors.num(format!("{}/fan{i}_input", h.dir)) else { continue };
                let key = format!("fan-{n}");
                let label = self.sensors.read(format!("{}/fan{i}_label", h.dir)).or_else(|| self.sensors.read(format!("{}/temp{i}_label", h.dir)));
                let t = self.sensors.num(format!("{}/temp{i}_input", h.dir)).filter(|t| *t > 0.0).map(|t| t / 1000.0);
                let pwm = self.sensors.num(format!("{}/pwm{i}", h.dir)).map(|p| p / 255.0);
                let d = device(&mut self.devices, Kind::Fan, &key,
                    &[("Fan speed", 1), ("Temperature", 1)][..1 + t.is_some() as usize]);
                d.title = format!("Fan {n}");
                n += 1;
                d.model = label.unwrap_or_else(|| h.name.clone());
                d.lines = [d.model.clone(), pwm.map_or(format!("{rpm:.0} RPM"), pct) + &temp(t)];
                d.graphs[0].target = Some(rpm);
                d.graphs[0].scale = Scale::Auto(1000.0, 1.0, |v| format!("{v:.0} RPM"));
                d.big = vec![("Speed", format!("{rpm:.0} RPM"))];
                if let Some(p) = pwm {
                    d.big.push(("PWM", pct(p)));
                }
                if let Some(t) = t {
                    d.big.push(("Temperature", format!("{t:.0} °C")));
                    if let Some(g) = d.graphs.get_mut(1) {
                        g.target = Some(t);
                        g.scale = Scale::Fixed(100.0, "100 °C".into());
                    }
                }
                d.small = vec![("Sensor", h.name.clone())];
            }
        }
    }

    fn batteries(&mut self) {
        let mut n = 0;
        for name in list("/sys/class/power_supply") {
            let b = format!("/sys/class/power_supply/{name}");
            let g = |f: &str| self.sensors.num(format!("{b}/{f}"));
            if read(format!("{b}/type")).as_deref() != Some("Battery")
                || read(format!("{b}/scope")).as_deref() == Some("Device") {
                continue;
            }
            let Some(cap) = g("capacity") else { continue };
            let volts = g("voltage_now").unwrap_or(0.0) / 1e6;
            let watts = g("power_now").or_else(|| Some(g("current_now")? * volts)).unwrap_or(0.0).abs() / 1e6;
            let d = device(&mut self.devices, Kind::Battery, &format!("bat-{name}"),
                &[("Charge", 1), ("Power", 1)]);
            d.title = format!("Battery {n}");
            n += 1;
            d.model = self.sensors.read(format!("{b}/model_name")).unwrap_or(name);
            d.lines = [d.model.clone(), format!("{cap:.0}%")];
            d.graphs[0].target = Some(cap / 100.0);
            d.graphs[1].target = Some(watts);
            d.graphs[1].scale = Scale::Auto(10.0, 1.0, |v| format!("{v:.0} W"));
            d.big = vec![
                ("Charge", format!("{cap:.0}%")),
                ("Status", self.sensors.read(format!("{b}/status")).unwrap_or_default()),
                ("Power", format!("{watts:.1} W")),
            ];
            let full = g("energy_full").or(g("charge_full"));
            let design = g("energy_full_design").or(g("charge_full_design"));
            if let (Some(f), Some(ds)) = (full, design.filter(|d| *d > 0.0)) {
                d.big.push(("Health", pct(f / ds)));
            }
            d.small = vec![("Voltage", format!("{volts:.1} V"))];
            if let Some(c) = g("cycle_count").filter(|c| *c > 0.0) {
                d.small.push(("Cycles", format!("{c:.0}")));
            }
            if let Some(t) = self.sensors.read(format!("{b}/technology")) {
                d.small.push(("Technology", t));
            }
        }
    }

    fn gpus(&mut self, dt: f64, pids: &[i32], shown: &str, apps: bool) {
        if self.cards.iter().any(|c| !matches!(c.1, Source::Nvidia(_))) {
            self.drm.tick(&mut self.worker, pids, dt);
        }
        self.gpu_procs.clone_from(&self.drm.procs);
        for (i, (c, source)) in self.cards.iter_mut().enumerate() {
            let key = format!("gpu-{}", c.pci);
            let two = !matches!(source, Source::Counters) as usize;
            let e = self.drm.engines.get(&c.pci);
            let d = device(&mut self.devices, Kind::Gpu, &key,
                &[("Utilization", 1), ("Memory usage", 1)][..1 + two]);
            if d.model.is_empty() {
                d.model.clone_from(&c.name);
            }
            d.title = crate::gpu::short_name(&d.model);
            let number = format!("GPU {i}");
            let reading = match source {
                Source::Nvidia(n) => match n.poll(&mut self.worker, c, key == shown, apps) {
                    None => {
                        d.lines[0] = number;
                        continue;
                    }
                    r => r,
                },
                Source::Amd(a) => Some(a.poll(c, e)),
                Source::Counters => None,
            };
            if let Some(reading) = reading {
                let Some(r) = reading else {
                    d.off = true;
                    d.lines = [number, "Asleep".into()];
                    d.graphs[0].target = Some(0.0);
                    d.graphs[1].target = Some(0.0);
                    d.big = vec![("Status", "Asleep or no driver access".into())];
                    continue;
                };
                d.off = false;
                if !r.name.is_empty() {
                    d.model.clone_from(&r.name);
                    d.title = crate::gpu::short_name(&d.model);
                }
                for (p, u) in &r.procs {
                    *self.gpu_procs.entry(*p).or_default() += u;
                }
                d.lines = [number, pct(r.util) + &temp(r.temp)];
                d.graphs[0].target = Some(r.util);
                d.graphs[1].target = Some(r.mem_used);
                d.graphs[1].scale = Scale::Fixed(r.mem_total.max(1.0), bytes(r.mem_total));
                d.big = vec![
                    ("Utilization", pct(r.util)),
                    ("Memory", format!("{} / {}", bytes(r.mem_used), bytes(r.mem_total))),
                ];
                let mut add = |l, v: Option<f64>, f: &dyn Fn(f64) -> String| {
                    if let Some(v) = v {
                        d.big.push((l, f(v)));
                    }
                };
                add("Power", r.watts, &|v| format!("{v:.1} W"));
                add("Speed", r.clock, &|v| format!("{v:.0} MHz"));
                add("Temperature", r.temp, &|v| format!("{v:.0} °C"));
                add("Encode", r.enc, &|v| format!("{v:.0}%"));
                add("Decode", r.dec, &|v| format!("{v:.0}%"));
                d.small = vec![("Driver", r.driver.clone()), ("PCI", c.pci.clone())];
                d.small.extend(r.more.iter().cloned());
            } else {
                let of = |k: &str| e.and_then(|e| e.get(k)).copied().unwrap_or(0.0).min(1.0);
                let u = e.into_iter().flatten().fold(0.0f64, |a, b| a.max(*b.1)).min(1.0);
                d.lines = [number, pct(u)];
                d.graphs[0].target = Some(u);
                d.big = vec![("Utilization", pct(u))];
                if let Some(f) = intel_clock(c) {
                    d.big.push(("Speed", format!("{f:.0} MHz")));
                }
                d.big.extend([("3D", pct(of("render"))), ("Video", pct(of("video"))), ("Copy", pct(of("copy")))]);
                d.small = vec![("PCI", c.pci.clone()), ("Counts", "own processes".into())];
            }
        }
        // Two equal cards are told apart by their numbers.
        let names: Vec<String> = self.devices.iter().filter(|d| d.kind == Kind::Gpu).map(|d| d.title.clone()).collect();
        for d in self.devices.iter_mut().filter(|d| d.kind == Kind::Gpu) {
            if names.iter().filter(|n| **n == d.title).count() > 1 {
                d.title = format!("{} #{}", d.title, d.lines[0].trim_start_matches("GPU "));
            }
        }
    }
}

fn addresses(name: &str) -> Vec<(&'static str, String)> {
    let mut v = vec![];
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return v;
        }
        let mut p = head;
        while let Some(i) = p.as_ref() {
            p = i.ifa_next;
            if i.ifa_addr.is_null() || std::ffi::CStr::from_ptr(i.ifa_name).to_bytes() != name.as_bytes() {
                continue;
            }
            match (*i.ifa_addr).sa_family as i32 {
                libc::AF_INET => {
                    let a = (*i.ifa_addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr;
                    v.push(("IPv4", std::net::Ipv4Addr::from(u32::from_be(a)).to_string()));
                }
                libc::AF_INET6 => {
                    let a = std::net::Ipv6Addr::from((*i.ifa_addr.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr);
                    v.push(("IPv6", a.to_string()));
                }
                _ => {}
            }
        }
        libc::freeifaddrs(head);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parsing() {
        assert_eq!(cpu_times("cpu  10 0 10 70 10 0 0 0 5 5"), (100, 80));
        assert_eq!(meminfo("MemTotal:  2 kB\nHugePages_Total: 0")["MemTotal"], 2048.0);
    }
    #[test]
    fn views() {
        let mut g = Graph::new("", 1);
        (0..3000).for_each(|i| g.push(&[i as f64]));
        assert_eq!(g.series[0].len(), HISTORY);
        // One sample per dot, newest on the right.
        let v = g.view(300, 100);
        assert_eq!((v.curves[0][299], v.curves[0][298], v.span.as_str()), (Some(2999.0), Some(2998.0), "30 seconds"));
        // Buckets keep their contents while scrolling: a full one only moves left.
        let old = g.view(100, 100).curves[0].clone();
        g.push(&[0.0]);
        g.push(&[0.0]);
        let new = g.view(100, 100).curves[0].clone();
        assert_eq!(new[..98], old[1..99]);
        // A slow interval stretches a minute over the whole width.
        assert_eq!(g.view(200, 1000).span, "1 minute");
        g.scale = Scale::Auto(1.0, 1.0, |v| v.to_string());
        assert_eq!(g.view(300, 100).max, 5000.0);
        assert!(Graph::new("", 1).view(50, 100).curves[0].iter().all(|v| v.is_none()));
    }
    #[test]
    fn device_order() {
        let mut v = vec![];
        for (k, n) in [(Kind::Gpu, "g"), (Kind::Cpu, "c"), (Kind::Disk, "b"), (Kind::Disk, "a")] {
            device(&mut v, k, n, &[]);
        }
        assert_eq!(v.iter().map(|d| d.key.as_str()).collect::<String>(), "cabg");
    }
    #[test]
    fn amd_page() {
        use crate::gpu::tests::{fake_amd, DGPU};
        let c = fake_amd("page", &DGPU);
        let node = c.node.clone();
        let mut s = Sys::default();
        s.cards = vec![(Card { pci: c.pci.clone(), node: node.clone(), vendor: c.vendor.clone(), name: c.name.clone() }, Source::of(&c))];
        s.gpus(1.0, &[], "", true);
        let d = &s.devices[0];
        assert_eq!((d.title.as_str(), d.lines[0].as_str()), ("Navi", "GPU 0"));
        assert_eq!((d.model.as_str(), d.lines[1].as_str(), d.off, d.graphs.len()), ("Navi", "37% (51 °C)", false, 2));
        assert!(d.big.contains(&("Memory", "4.00 GiB / 16.0 GiB".into())) && d.big.contains(&("Power", "87.0 W".into())));
        assert!(d.small.contains(&("Driver", "amdgpu".into())));
        let twin = Card { pci: "0000:04:00.0".into(), node: node.clone(), vendor: c.vendor.clone(), name: c.name.clone() };
        s.cards.push((twin.clone(), Source::of(&twin)));
        s.gpus(1.0, &[], "", true);
        s.gpus(1.0, &[], "", true);
        assert_eq!((s.devices[0].title.as_str(), s.devices[1].title.as_str()), ("Navi #0", "Navi #1"));
        std::fs::write(format!("{node}/device/power/runtime_status"), "suspended").unwrap();
        s.gpus(1.0, &[], "", true);
        assert_eq!((s.devices[0].off, s.devices[0].lines[1].as_str()), (true, "Asleep"));
        std::fs::remove_dir_all(node).unwrap();
    }
    #[test]
    fn live_machine() {
        let mut s = Sys::new();
        let me = [std::process::id() as i32];
        let t = Tick { dt: 1.0, dt_text: 1.0, dt_slow: 1.0, text: true, slow: true };
        s.tick(t, &me, "cpu", true);
        assert!(s.loads.iter().all(|l| l.is_nan()) && s.devices[0].lines[1].starts_with('…'), "no average since boot");
        s.tick(Tick { text: false, slow: false, dt: 0.1, ..t }, &me, "cpu", true);
        s.tick(t, &me, "cpu", true);
        assert!(s.devices[0].kind == Kind::Cpu && s.devices[1].kind == Kind::Mem);
        assert!(s.loads.iter().all(|l| !l.is_nan()));
        assert!(s.devices.iter().all(|d| d.graphs.iter().flat_map(|g| &g.series).flatten().all(|v| v.is_finite())));
    }
}
