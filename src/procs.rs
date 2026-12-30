//! Processes: reading, grouping into applications, tree, signals.
use crate::util::read;
use std::collections::{HashMap, HashSet};
use crate::worker::{Slot, Worker};
use std::time::{Duration, Instant};

#[derive(Clone, Default, Debug)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    pub start: u64,
    pub sid: i32,
    pub name: String,
    pub unit: String,
    /// Directory of the executable, empty when the kernel does not tell.
    pub dir: String,
    pub cpu: f32,
    pub disk: f64,
    pub gpu: f32,
    /// resident - shared, always known.
    private: f64,
    rss: f64,
    /// PSS and the RSS at the moment it was measured.
    pss: Option<(f64, f64)>,
    measured: Option<Instant>,
    denied: bool,
    comm: String,
    ticks: u64,
    io: Option<f64>,
    age: u32,
}

impl Proc {
    /// Proportional memory. Between measurements it follows the change in RSS.
    pub fn mem(&self) -> f64 {
        self.pss.map_or(self.private, |(p, r)| (p + self.rss - r).max(0.0))
    }
    /// In a container numbers 1 and 2 may be ordinary programs, but kernel threads never have memory.
    pub fn kernel(&self) -> bool {
        (self.pid == 2 || self.ppid == 2) && self.rss == 0.0
    }
    pub fn exact(&self) -> bool {
        self.pss.is_some() || self.rss == 0.0
    }
}

pub fn pids() -> Vec<i32> {
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect()
}

/// comm, ppid, utime + stime, start time, session.
fn parse_stat(s: &str) -> Option<(&str, i32, u64, u64, i32)> {
    let (a, b) = (s.find('(')?, s.rfind(')')?);
    let f: Vec<&str> = s[b + 1..].split_ascii_whitespace().collect();
    let n = |i: usize| f.get(i)?.parse::<u64>().ok();
    Some((&s[a + 1..b], f.get(1)?.parse().ok()?, n(11)? + n(12)?, n(19)?, f.get(3)?.parse().ok()?))
}

fn parse_pss(s: &str) -> Option<f64> {
    let l = s.lines().find(|l| l.starts_with("Pss:"))?;
    Some(l.split_ascii_whitespace().nth(1)?.parse::<f64>().ok()? * 1024.0)
}

/// The kernel cuts names at 15 characters; the command line has the rest.
fn full_name(comm: &str, cmdline: &[u8]) -> String {
    if let Some(n) = unwrapped(comm, cmdline) {
        return n;
    }
    if comm.len() < 15 {
        return comm.into();
    }
    let argv0 = String::from_utf8_lossy(cmdline.split(|b| *b == 0).next().unwrap_or(&[])).into_owned();
    let base = argv0.split(' ').next().unwrap_or("").rsplit('/').next().unwrap_or("");
    if base.starts_with(comm) { base.into() } else { comm.into() }
}

/// nixpkgs renames a wrapped program to `.name-wrapped`, and the kernel cuts that at 15 characters too.
fn unwrapped(comm: &str, cmdline: &[u8]) -> Option<String> {
    let cut = comm.strip_prefix('.')?;
    let mark = "-wrapped";
    let stem = (1..=mark.len()).rev().find_map(|n| cut.strip_suffix(&mark[..n]));
    // Without the whole mark at the end the name must have been cut.
    let stem = if cut.ends_with(mark) || comm.len() == 15 { stem.unwrap_or(cut) } else { return None };
    let argv0 = String::from_utf8_lossy(cmdline.split(|b| *b == 0).next()?).into_owned();
    let base = argv0.split(' ').next()?.rsplit('/').next()?;
    let base = base.strip_prefix('.').and_then(|b| b.strip_suffix(mark)).unwrap_or(base);
    if !stem.is_empty() && base.starts_with(stem) { Some(base.into()) } else { cut.strip_suffix(mark).map(String::from) }
}

/// pkexec wants a full path, and on NixOS there is no /usr/bin/kill.
fn kill_path() -> &'static str {
    let paths = ["/usr/bin/kill", "/bin/kill", "/run/current-system/sw/bin/kill"];
    paths.into_iter().find(|p| std::path::Path::new(p).exists()).unwrap_or("kill")
}

#[derive(Default)]
pub struct Procs {
    pub all: HashMap<i32, Proc>,
    last: Option<Instant>,
    worker: Worker,
    /// PID, start time, and PSS or `None` where the kernel refuses.
    measured: Slot<Vec<(i32, u64, Option<f64>)>>,
}

/// Time per tick given to exact memory readings: the kernel walks page tables for each.
const BUDGET: Duration = Duration::from_millis(15);
/// At the start everything is due. In portions, or potop itself would keep a core busy; the largest go first.
const FIRST_BUDGET: Duration = Duration::from_millis(50);

impl Procs {
    /// True while CPU shares or exact memory are not there yet, so the next tick should come sooner.
    pub fn tick(&mut self, pids: &[i32], ncpu: usize, gpu: &HashMap<i32, f32>) -> bool {
        let now = Instant::now();
        let dt = self.last.map(|l| (now - l).as_secs_f64()).filter(|d| *d < 12.0);
        self.last = Some(now);
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as f64;
        let mut live = HashSet::with_capacity(pids.len());
        for &pid in pids {
            let Some(stat) = read(format!("/proc/{pid}/stat")) else { continue };
            let Some((comm, ppid, ticks, start, sid)) = parse_stat(&stat) else { continue };
            live.insert(pid);
            let p = self.all.entry(pid).or_default();
            if p.start != start || p.pid != pid {
                *p = Proc { pid, start, ticks, ..Default::default() };
                p.age = 0;
            }
            (p.ppid, p.sid) = (ppid, sid);
            p.cpu = dt.filter(|_| p.age > 0).map_or(0.0, |dt| {
                (ticks.saturating_sub(p.ticks) as f64 / hz / dt / ncpu as f64).min(1.0) as f32
            });
            p.ticks = ticks;
            if p.comm != comm {
                p.comm = comm.into();
                p.name = full_name(comm, &std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default());
            }
            if p.age < 4 && !p.denied {
                let exe = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_default();
                p.dir = exe.parent().map(|d| d.display().to_string()).unwrap_or_default();
            }
            // A process is moved into its scope shortly after it starts.
            if p.age < 4 {
                p.unit = read(format!("/proc/{pid}/cgroup"))
                    .and_then(|c| Some(c.lines().find_map(|l| l.strip_prefix("0::"))?.to_string()))
                    .unwrap_or_default();
            }
            let statm = read(format!("/proc/{pid}/statm")).unwrap_or_default();
            let m: Vec<f64> = statm.split(' ').skip(1).take(2).filter_map(|v| v.parse().ok()).collect();
            if let [r, s] = m[..] {
                (p.rss, p.private) = (r * page, (r - s).max(0.0) * page);
            }
            let io = if p.denied || p.rss == 0.0 { None } else { read(format!("/proc/{pid}/io")) };
            let io = io.map(|s| {
                s.lines()
                    .filter_map(|l| l.strip_prefix("read_bytes: ").or_else(|| l.strip_prefix("write_bytes: ")))
                    .filter_map(|v| v.parse::<f64>().ok())
                    .sum::<f64>()
            });
            p.disk = match (io, p.io, dt) {
                (Some(a), Some(b), Some(dt)) => (a - b).max(0.0) / dt,
                _ => 0.0,
            };
            p.io = io;
            p.gpu = gpu.get(&pid).copied().unwrap_or(0.0).min(1.0);
            p.age += 1;
        }
        self.all.retain(|p, _| live.contains(p));
        dt.is_none() | self.measure()
    }

    /// For the frozen list: numbers stay, but ended processes go away.
    pub fn prune(&mut self, pids: &[i32]) {
        let live: HashSet<i32> = pids.iter().copied().collect();
        self.all.retain(|p, _| live.contains(p));
    }

    fn measure(&mut self) -> bool {
        let now = Instant::now();
        for (pid, start, pss) in self.measured.take().into_iter().flatten() {
            let Some(p) = self.all.get_mut(&pid).filter(|p| p.start == start) else { continue };
            match pss {
                Some(v) => (p.pss, p.measured) = (Some((v, p.rss)), Some(now)),
                None => p.denied = true,
            }
        }
        let mut due: Vec<(f64, i32, u64)> = vec![];
        for p in self.all.values().filter(|p| !p.denied && p.rss > 0.0) {
            match (p.pss, p.measured) {
                (Some((_, r)), Some(t)) => {
                    let (age, moved) = ((now - t).as_secs_f64(), (p.rss - r).abs());
                    if age > 60.0 || age > 5.0 && moved > 4e6 {
                        due.push((moved + age * 1e4, p.pid, p.start));
                    }
                }
                _ => due.push((1e15 + p.rss, p.pid, p.start)),
            }
        }
        due.sort_by(|a, b| b.0.total_cmp(&a.0));
        let first = due.first().is_some_and(|d| d.0 >= 1e15);
        if !due.is_empty() {
            let budget = if first { FIRST_BUDGET } else { BUDGET };
            self.measured.ask(&mut self.worker, move || {
                let t = Instant::now();
                let list = due.into_iter().take_while(|_| t.elapsed() < budget);
                list.map(|(_, pid, start)| (pid, start, pss(pid))).collect()
            });
        }
        first
    }
}

fn pss(pid: i32) -> Option<f64> {
    parse_pss(&std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?)
}

#[derive(Default)]
pub struct Desktop {
    /// Lowercase id, executable or window class to display name and `Terminal=`.
    names: HashMap<String, (String, bool)>,
}

impl Desktop {
    pub fn load() -> Self {
        let home = std::env::var("HOME").unwrap_or_default();
        let data = std::env::var("XDG_DATA_HOME").unwrap_or(format!("{home}/.local/share"));
        let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or("/usr/local/share:/usr/share".into());
        let mut d = Desktop::default();
        let flatpak = [format!("{data}/flatpak/exports/share"), "/var/lib/flatpak/exports/share".into()];
        for dir in std::iter::once(data).chain(dirs.split(':').map(String::from)).chain(flatpak) {
            for f in crate::util::list(format!("{dir}/applications")) {
                if let (Some(id), Some(s)) = (f.strip_suffix(".desktop"), read(format!("{dir}/applications/{f}"))) {
                    d.add(id, &s);
                }
            }
        }
        d
    }
    fn add(&mut self, id: &str, s: &str) {
        let main = s.lines().skip_while(|l| *l != "[Desktop Entry]").skip(1).take_while(|l| !l.starts_with('['));
        let (mut name, mut exec, mut class, mut hidden, mut tty) = ("", "", "", false, false);
        for (k, v) in main.filter_map(|l| l.split_once('=')) {
            match k.trim() {
                "Name" => name = v.trim(),
                "Exec" => exec = v.trim(),
                "StartupWMClass" => class = v.trim(),
                "Terminal" => tty = v.trim() == "true",
                "NoDisplay" | "Hidden" => hidden |= v.trim() == "true",
                _ => {}
            }
        }
        if name.is_empty() || hidden {
            return;
        }
        let mut words = exec.split_ascii_whitespace().filter(|w| *w != "env" && !w.contains('='));
        let bin = words.next().unwrap_or("").trim_matches('"').rsplit('/').next().unwrap_or("");
        let generic = ["flatpak", "sh", "bash", "python", "python3", "java", "steam", "xdg-open", "gjs", "wine", ""];
        // An entry with arguments may be a web app or a game started through another program.
        let plain = words.all(|w| w.starts_with('%') || w.starts_with('-') && !w.starts_with("--app"));
        for k in [Some(id), Some(class), (plain && !generic.contains(&bin)).then_some(bin)].into_iter().flatten() {
            if !k.is_empty() {
                self.names.entry(k.to_lowercase()).or_insert_with(|| (name.into(), tty));
            }
        }
    }
    fn get(&self, k: &str) -> Option<&String> {
        self.names.get(&k.to_lowercase()).map(|v| &v.0)
    }
    /// Only programs with a window of their own: btop inside a terminal is part of the terminal.
    fn window(&self, k: &str) -> Option<&String> {
        self.names.get(&k.to_lowercase()).filter(|v| !v.1).map(|v| &v.0)
    }
}

fn unescape(s: &str) -> String {
    let (mut out, mut b) = (Vec::new(), s.as_bytes());
    while let Some(&c) = b.first() {
        let hex = b.strip_prefix(b"\\x").and_then(|r| std::str::from_utf8(r.get(..2)?).ok());
        if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            out.push(v);
            b = &b[4..];
        } else {
            out.push(c);
            b = &b[1..];
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Last unit in a cgroup path and whether it is a scope of the user's app.slice.
fn unit(cgroup: &str) -> Option<(&str, bool)> {
    let u = cgroup.rsplit('/').find(|s| s.ends_with(".scope") || s.ends_with(".service"))?;
    Some((u, u.ends_with(".scope") && cgroup.contains("/app.slice/")))
}

/// Application ids a scope name may contain, the longest first.
fn scope_ids(u: &str) -> Vec<String> {
    let s = unescape(u.trim_end_matches(".scope"));
    let s = s.strip_prefix("app-").unwrap_or(&s);
    let mut parts: Vec<&str> = s.split('-').collect();
    while parts.len() > 1 && parts.last().unwrap().chars().all(|c| c.is_ascii_digit()) {
        parts.pop();
    }
    (0..parts.len()).map(|i| parts[i..].join("-")).collect()
}

const WRAPPERS: [&str; 9] = ["sh", "bash", "dash", "zsh", "env", "bwrap", "systemd-run", "uwsm", "xdg-dbus-proxy"];

#[derive(Debug, Clone, Default)]
pub struct Group {
    pub name: String,
    pub app: bool,
    pub pids: Vec<i32>,
}

/// Directories shared by unrelated programs say nothing about whose a process is.
fn private_dir(d: &str) -> bool {
    d.split('/').filter(|p| !p.is_empty()).count() > 1
        && !["/bin", "/sbin", "/lib", "/libexec", "/lib64"].iter().any(|e| d.ends_with(e))
}

/// A cgroup is the first guess. A shell or launcher often leaves the programs it starts in its own
/// cgroup, so inside one every process goes to its nearest ancestor that is an application.
pub fn groups(all: &HashMap<i32, Proc>, desk: &Desktop) -> Vec<Group> {
    type Id = (bool, String);
    let mut units: HashMap<&str, Vec<&Proc>> = HashMap::new();
    let mut out: HashMap<Id, Vec<i32>> = HashMap::new();
    let mut dirs: HashMap<&str, Id> = HashMap::new();
    let mut orphans: Vec<(&Proc, Id)> = vec![];
    for p in all.values() {
        if p.kernel() {
            out.entry((false, "Kernel threads".into())).or_default().push(p.pid);
        } else {
            units.entry(&p.unit).or_default().push(p);
        }
    }
    for (cg, mut ps) in units {
        ps.sort_by_key(|p| (p.start, p.pid));
        let Some((u, app)) = unit(cg) else {
            for p in ps {
                out.entry((false, p.name.clone())).or_default().push(p.pid);
            }
            continue;
        };
        let lead = *ps.iter().find(|p| !WRAPPERS.contains(&p.name.as_str())).unwrap_or(&ps[0]);
        let name = if u.ends_with(".service") {
            unescape(u.trim_end_matches(".service"))
        } else {
            // A compositor puts its own name into scopes of everything it starts.
            let ids = scope_ids(u);
            let by_id = ids.iter().find_map(|i| desk.get(i)).filter(|_| ids[0].contains('.'));
            by_id.or_else(|| desk.get(&lead.name)).cloned().unwrap_or_else(|| lead.name.clone())
        };
        // kitty puts the shell of each window into a scope of its own.
        let starter = all.get(&lead.ppid).filter(|_| app && desk.window(&lead.name).is_none());
        let own = match starter.and_then(|p| desk.window(&p.name)) {
            Some(n) => (true, n.clone()),
            None => (app, name),
        };
        if app && private_dir(&lead.dir) {
            dirs.insert(&lead.dir, own.clone());
        }
        // Names inside a flatpak belong to that flatpak.
        if !cg.starts_with("/user.slice/") || u.contains("flatpak") {
            out.entry(own).or_default().extend(ps.iter().map(|p| p.pid));
            continue;
        }
        let main = desk.window(&lead.name);
        for p in &ps {
            let (mut at, mut steps) = (*p, 0);
            let id = loop {
                if at.pid == lead.pid {
                    break Some(own.clone());
                }
                if let Some(n) = desk.window(&at.name) {
                    if Some(n) == main {
                        break Some(own.clone());
                    }
                    let id = (true, n.clone());
                    if private_dir(&at.dir) {
                        dirs.entry(&at.dir).or_insert_with(|| id.clone());
                    }
                    break Some(id);
                }
                steps += 1;
                match all.get(&at.ppid).filter(|x| x.unit == p.unit && steps < 64) {
                    Some(x) => at = x,
                    None => {
                        // A detached daemon only shares the cgroup it was started from.
                        let daemon = at.sid == at.pid && main.is_some();
                        orphans.push((p, if daemon { (false, at.name.clone()) } else { own.clone() }));
                        break None;
                    }
                }
            };
            if let Some(id) = id {
                out.entry(id).or_default().push(p.pid);
            }
        }
    }
    // The parent is gone, but the program may lie next to a known application.
    for (p, own) in orphans {
        let near = dirs.iter().filter(|(d, _)| {
            p.dir.strip_prefix(**d).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        });
        let id = near.max_by_key(|(d, _)| d.len()).map_or(own, |(_, id)| id.clone());
        out.entry(id).or_default().push(p.pid);
    }
    out.into_iter().map(|((app, name), pids)| Group { name, app, pids }).collect()
}

/// Signals processes that are still the same ones. Returns those that belong to someone else.
pub fn signal(targets: &[(i32, u64)], sig: i32) -> (usize, Vec<i32>) {
    let (mut sent, mut foreign) = (0, vec![]);
    for &(pid, start) in targets {
        let same = read(format!("/proc/{pid}/stat")).and_then(|s| Some(parse_stat(&s)?.3)) == Some(start);
        if pid <= 1 || !same {
            continue;
        }
        if unsafe { libc::kill(pid, sig) } == 0 {
            sent += 1;
        } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) {
            foreign.push(pid);
        }
    }
    (sent, foreign)
}

/// Lines of the details window.
pub fn describe(pid: i32) -> Vec<(&'static str, String)> {
    let status = read(format!("/proc/{pid}/status")).unwrap_or_default();
    let get = |k: &str| status.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix(':')).map(|v| v.trim().to_string());
    let kib = |k| get(k).and_then(|v| v.split(' ').next()?.parse::<f64>().ok()).map(|v| crate::util::bytes(v * 1024.0));
    let uid = get("Uid").and_then(|v| Some(v.split_ascii_whitespace().next()?.to_string()));
    let users = read("/etc/passwd").unwrap_or_default();
    let user = uid.map(|u| {
        let name = users.lines().find(|l| l.split(':').nth(2) == Some(&u)).and_then(|l| l.split(':').next());
        name.map_or(u.clone(), String::from)
    });
    let start = read(format!("/proc/{pid}/stat")).and_then(|s| Some(parse_stat(&s)?.3 as f64));
    let up = read("/proc/uptime").and_then(|u| u.split(' ').next()?.parse::<f64>().ok());
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    let ran = start.zip(up).map(|(s, u)| {
        let t = (u - s / hz).max(0.0) as u64;
        format!("{:02}:{:02}:{:02}:{:02}", t / 86400, t / 3600 % 24, t / 60 % 60, t % 60)
    });
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let cmd = String::from_utf8_lossy(&cmd).trim_end_matches('\0').replace('\0', " ");
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok().map(|p| p.display().to_string());
    let list = [
        ("Resident (RSS)", kib("VmRSS")), ("Swapped", kib("VmSwap")), ("User", user), ("State", get("State")),
        ("Parent PID", get("PPid")), ("Threads", get("Threads")), ("Running for", ran), ("Program", exe),
        ("Command", Some(cmd)),
    ];
    list.into_iter().filter_map(|(k, v)| Some((k, v?))).collect()
}

pub fn elevate(pids: &[i32], sig: i32) -> std::io::Result<std::process::Child> {
    use std::process::{Command, Stdio};
    Command::new("pkexec")
        .args(["--disable-internal-agent", kill_path(), "-s", if sig == libc::SIGKILL { "KILL" } else { "TERM" }, "--"])
        .args(pids.iter().map(|p| p.to_string()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stat_with_odd_name() {
        let s = "7 (a) (b c) S 3 7 7 0 -1 4 1 0 0 0 30 12 0 0 20 0 1 0 555 1 1";
        assert_eq!(parse_stat(s), Some(("a) (b c", 3, 42, 555, 7)));
        assert_eq!(parse_pss("Rss: 9 kB\nPss:   3 kB\nPss_Dirty: 1 kB"), Some(3072.0));
    }
    #[test]
    fn names() {
        assert_eq!(full_name("xdg-desktop-por", b"/usr/lib/xdg-desktop-portal\0-v"), "xdg-desktop-portal");
        assert_eq!(full_name("gdm-session-wor", b"gdm-session-worker [pam/gdm-password]\0"), "gdm-session-worker");
        assert_eq!(full_name(".foo-wrapped", b"/nix/store/x/bin/foo\0"), "foo");
        assert_eq!(full_name(".firefox-wrappe", b"/nix/store/x/bin/.firefox-wrapped\0-x"), "firefox");
        assert_eq!(full_name(".telegram-deskt", b"telegram-desktop\0"), "telegram-desktop");
        assert_eq!(full_name(".foo-wrapped", b""), "foo");
        assert_eq!(full_name(".hidden", b".hidden\0"), ".hidden");
        assert_eq!(full_name("Isolated Web Co", b"/opt/zen/zen-bin\0"), "Isolated Web Co");
        assert_eq!(unescape(r"app-dbus\x2dbroker"), "app-dbus-broker");
        assert_eq!(scope_ids("app-flatpak-org.x.Y-123.scope"), ["flatpak-org.x.Y", "org.x.Y"]);
    }
    fn p(pid: i32, ppid: i32, name: &str, unit: &str) -> (i32, Proc) {
        (pid, Proc { pid, ppid, start: pid as u64, name: name.into(), unit: unit.into(), ..Default::default() })
    }
    #[test]
    fn grouping() {
        let mut d = Desktop::default();
        d.add("org.x.Y", "[Desktop Entry]\nName=Why\nExec=flatpak run org.x.Y\n");
        d.add("firefox", "[Desktop Entry]\nName=Firefox\nExec=/usr/bin/firefox %u\n[Desktop Action a]\nName=Bad");
        let a = "/user.slice/user@1.service/app.slice/";
        let all = HashMap::from([
            p(1, 0, "systemd", "/init.scope"),
            p(2, 0, "kthreadd", "/"),
            p(9, 2, "kworker", "/"),
            p(20, 1, "sh", &format!("{a}app-umbriel-20-1.scope")),
            p(21, 20, "firefox", &format!("{a}app-umbriel-20-1.scope")),
            p(30, 1, "firefox", &format!("{a}app-umbriel-30-2.scope")),
            p(40, 1, "bwrap", &format!("{a}app-org.x.Y.slice/app-flatpak-org.x.Y-40.scope")),
            p(50, 1, "NetworkManager", "/system.slice/NetworkManager.service"),
        ]);
        let mut g = groups(&all, &d);
        g.sort_by(|a, b| a.name.cmp(&b.name));
        let s: Vec<_> = g.iter().map(|g| (g.name.as_str(), g.app, g.pids.len())).collect();
        assert_eq!(s, [("Firefox", true, 3), ("Kernel threads", false, 2), ("NetworkManager", false, 1),
            ("Why", true, 1), ("systemd", false, 1)]);
    }
    #[test]
    fn programs_started_from_a_shell_are_separate() {
        let mut d = Desktop::default();
        d.add("ytm-rs", "[Desktop Entry]\nName=Aeri\nExec=/x/ytm-rs %u\nTerminal=false");
        d.add("btop", "[Desktop Entry]\nName=btop++\nExec=btop\nTerminal=true");
        let u = "/user.slice/user@1.service/app.slice/app-umbriel-1-318.scope";
        let chat = "/user.slice/user@1.service/app.slice/app-umbriel-1-9.scope";
        let mut all = HashMap::from([
            p(10, 1, "hikari", u), p(11, 10, "pactl", u), p(12, 10, "btop", u),
            p(20, 10, "ytm-rs", u), p(21, 20, "helper", u),
            p(30, 1, "crashpad", u), p(31, 1, "wl-copy", u), p(40, 1, "ChatGPT", chat),
        ]);
        let zen = "/user.slice/user@1.service/app.slice/app-umbriel-1-1.scope";
        d.add("kitty", "[Desktop Entry]\nName=kitty\nExec=kitty");
        all.extend([
            p(50, 1, "kitty", zen), p(51, 50, "fish", "/user.slice/user@1.service/app.slice/kitty-50-0.scope"),
            p(60, 1, "opencode-cli", zen), p(61, 60, "node", zen),
        ]);
        all.get_mut(&60).unwrap().sid = 60;
        for (pid, dir) in [(30, "/usr/lib/chatgpt"), (40, "/usr/lib/chatgpt"), (31, "/usr/bin"), (10, "/usr/bin")] {
            all.get_mut(&pid).unwrap().dir = dir.into();
        }
        let mut g = groups(&all, &d);
        g.iter_mut().for_each(|g| g.pids.sort());
        g.sort_by(|a, b| a.name.cmp(&b.name));
        let s: Vec<_> = g.into_iter().map(|g| (g.name, g.app, g.pids)).collect();
        assert_eq!(s, [("Aeri".into(), true, vec![20, 21]), ("ChatGPT".into(), true, vec![30, 40]),
            ("hikari".into(), true, vec![10, 11, 12, 31]), ("kitty".into(), true, vec![50, 51]),
            ("opencode-cli".into(), false, vec![60, 61])]);
    }
    #[test]
    #[ignore = "prints this machine's groups"]
    fn print_groups() {
        let mut ps = Procs::default();
        while ps.tick(&pids(), 1, &HashMap::new()) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let mut g = groups(&ps.all, &Desktop::load());
        assert_eq!(g.iter().map(|g| g.pids.len()).sum::<usize>(), ps.all.len());
        g.retain(|g| g.app);
        for g in g {
            let mb: f64 = g.pids.iter().map(|p| ps.all[p].mem()).sum::<f64>() / 1048576.0;
            let mut n: Vec<_> = g.pids.iter().map(|p| ps.all[p].name.as_str()).collect();
            n.sort();
            n.dedup();
            println!("{:24} {:3} {mb:7.0} MiB  {}", g.name, g.pids.len(), n.join(", "));
        }
    }
    #[test]
    fn signals_only_the_same_process() {
        let mut c = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        let pid = c.id() as i32;
        let start = parse_stat(&read(format!("/proc/{pid}/stat")).unwrap()).unwrap().3;
        assert_eq!(signal(&[(pid, start + 1)], libc::SIGTERM), (0, vec![]));
        assert!(c.try_wait().unwrap().is_none());
        assert_eq!(signal(&[(pid, start)], libc::SIGTERM), (1, vec![]));
        assert!(!c.wait().unwrap().success());
    }
    #[test]
    fn own_memory_is_exact() {
        let me = std::process::id() as i32;
        let mut ps = Procs::default();
        while ps.tick(&[me], 1, &HashMap::new()) || !ps.all[&me].exact() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let p = &ps.all[&me];
        assert!(p.exact() && p.mem() > 0.0 && p.mem() <= p.rss);
    }
}
