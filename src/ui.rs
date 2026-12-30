//! State, drawing and input.
use crate::procs::{describe, elevate, groups, pids, signal, Desktop, Group, Procs};
use crate::sys::{Device, Graph, Kind, Sys, Tick, View};
use crate::term::{mix, Event, Native, Rect, Screen};
use crate::theme::{self, Settings, Theme, BOXES};
use crate::util::{bytes, fit, width};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, PartialEq, Debug)]
enum Key {
    Header(bool),
    Group(bool, String),
    Pid(i32),
}

struct Row {
    key: Key,
    depth: usize,
    name: String,
    count: usize,
    open: bool,
    pid: Option<i32>,
    cpu: f32,
    mem: f64,
    exact: bool,
    disk: f64,
    gpu: f32,
}

#[derive(Clone)]
enum Hit {
    Tab(usize),
    Device(usize),
    /// A box of the overview: a second click opens its page.
    Pane(usize),
    Sidebar,
    Info,
    Settings,
    Quit,
    Search,
    Sort(usize),
    Row(usize),
    Button(usize),
    Setting(usize),
    /// A page of the settings window.
    Page(usize),
    Nothing,
}

struct Dialog {
    name: String,
    targets: Vec<(i32, u64)>,
    button: usize,
}

const COLS: [(&str, i32); 6] = [("Name", 0), ("PID", 9), ("CPU", 9), ("Memory", 12), ("Disk", 13), ("GPU", 7)];
/// Order in which columns give way in a narrow window.
const DROP: [usize; 5] = [4, 5, 1, 3, 2];
/// Position in `theme::THEMES`.
const TTY: usize = 3;
const PAGES: [&str; 4] = ["General", "Overview", "Performance", "Processes"];

/// One line of the settings window.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Item {
    Theme,
    Style,
    Interval,
    Matugen,
    Layout,
    /// Index in `BOXES`.
    Box(usize),
    /// Index in `Sys::devices`.
    Device(usize),
    Panel,
    Info,
    Cores,
    PerCore,
    MemPercent,
    /// Index in `COLS`; the name cannot be hidden.
    Column(usize),
    Heading(&'static str),
}

const TEXT_MS: u128 = 500;
/// The first numbers come sooner: until then there is nothing to show.
const FIRST_MS: u128 = 300;
const SLOW_MS: u128 = 1000;

const OVERVIEW: usize = 0;
const PERFORMANCE: usize = 1;
const APPS: usize = 2;

const HELP: [(&str, &str); 24] = [
    ("Tab, Shift+Tab", "next, previous tab"),
    ("Esc, m, o, F2", "settings"),
    ("?, h, F1", "this window"),
    ("p, P", "next, previous overview layout"),
    ("1 2 3 4 5 d", "CPU, memory, network, processes, GPU, disks"),
    ("+, -", "update interval by 100 ms"),
    ("Up, Down", "select process or device"),
    ("PgUp PgDn Home End", "jump in the list"),
    ("Left, Right", "sorting column"),
    ("r", "reverse sorting"),
    ("f, /", "filter"),
    ("Delete", "clear filter"),
    ("e", "process tree"),
    ("Space", "expand or collapse"),
    ("Enter", "process details"),
    ("c", "CPU per core"),
    ("%", "memory in percent"),
    ("Ctrl or u", "freeze process list"),
    ("t", "terminate (SIGTERM)"),
    ("k", "kill (SIGKILL)"),
    ("b, n", "previous, next network device"),
    ("[, ]", "previous, next device"),
    ("v, i", "device panel, info panel"),
    ("q, Ctrl+C, Ctrl+Z", "quit, suspend"),
];

pub struct App {
    pub sys: Sys,
    procs: Procs,
    desk: Option<Desktop>,
    pub set: Settings,
    theme: Theme,
    theme_time: Option<SystemTime>,
    /// What the terminal said about its colours, and how the screen should use them.
    term_colors: [Option<u32>; 18],
    pub native: Native,
    pub truecolor: bool,
    pub ask_colors: bool,
    pub answered: bool,
    asked: u32,
    last_ask: Option<Instant>,
    tab: usize,
    dev: String,
    scroll: usize,
    rows: Vec<Row>,
    sel: Option<Key>,
    /// Until the user picks a row the selection stays at the top.
    touched: bool,
    top: usize,
    /// Rows of the list that fit on screen, as last drawn.
    fits: usize,
    /// The view follows the selection. The wheel turns this off, so re-sorting does not move the view.
    follow: bool,
    open: HashSet<(bool, String)>,
    tree: bool,
    sort: usize,
    reverse: bool,
    query: String,
    typing: bool,
    dialog: Option<Dialog>,
    /// Selected line of the open settings window, and its page.
    menu: Option<usize>,
    page: usize,
    help: bool,
    /// Title and lines of the process details window.
    info: Option<(String, Vec<(&'static str, String)>)>,
    paused: bool,
    /// Ctrl is down and nothing else was pressed since.
    ctrl_alone: bool,
    /// The terminal reports Ctrl by itself.
    ctrl_works: bool,
    closed: HashSet<i32>,
    net: String,
    msg: Option<(String, Instant)>,
    child: Option<std::process::Child>,
    hits: Vec<(Rect, Hit)>,
    born: Instant,
    last: Option<Instant>,
    last_text: Option<Instant>,
    last_slow: Option<Instant>,
    next_data: Instant,
    next_procs: Instant,
    pub next: Instant,
    pub suspend: bool,
    pub quit: bool,
    pub persist: bool,
}

impl App {
    pub fn new(set: Settings) -> Self {
        let mut a = App {
            sys: Sys::new(), procs: Procs::default(), desk: None, set, theme: theme::BLACK, theme_time: None,
            term_colors: [None; 18], native: Native::No, truecolor: true, ask_colors: false, answered: false, asked: 0, last_ask: None, tab: 0,
            dev: "cpu".into(), scroll: 0, rows: vec![], sel: None, touched: false, top: 0, fits: 1, follow: true, open: HashSet::new(), tree: false, sort: 2,
            reverse: false, query: String::new(), typing: false, dialog: None, menu: None, page: 0, help: false, info: None, paused: false,
            ctrl_alone: false, ctrl_works: false,
            closed: HashSet::new(), net: String::new(), msg: None, child: None,
            hits: vec![], born: Instant::now(), last: None, last_text: None, last_slow: None, next_data: Instant::now(),
            next_procs: Instant::now(), next: Instant::now(), suspend: false, quit: false, persist: true,
        };
        a.load_theme(true);
        a
    }

    pub fn wants_colors(&self) -> bool {
        self.set.theme == TTY && self.truecolor && self.native == Native::Numbers
    }

    fn load_theme(&mut self, force: bool) {
        self.native = Native::No;
        if self.set.theme == TTY {
            // Asked again now and then: the terminal may change its theme. A silent one is left alone.
            let due = self.last_ask.is_none_or(|t| t.elapsed() > Duration::from_secs(2));
            if self.truecolor && (force || due && (self.asked < 3 || self.term_colors[0].is_some())) {
                (self.ask_colors, self.last_ask) = (true, Some(Instant::now()));
                self.asked += 1;
            }
            (self.theme, self.native) = match theme::from_terminal(&self.term_colors).filter(|_| self.truecolor) {
                Some(t) => (t, Native::Background(t.bg)),
                None => (theme::TTY, Native::Numbers),
            };
            return;
        }
        if self.set.theme < 2 {
            self.theme = [theme::BLACK, theme::GREY][self.set.theme];
            self.theme_time = None;
            return;
        }
        let path = theme::matugen_colors();
        let time = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        if !force && time == self.theme_time {
            return;
        }
        self.theme_time = time;
        match std::fs::read_to_string(&path).ok().and_then(|s| theme::parse(&s)) {
            Some(t) => self.theme = t,
            // The file may be caught half written, so a working theme stays.
            None if force => {
                self.theme = theme::BLACK;
                self.say("No matugen colours yet: choose Connect matugen in settings, then run matugen");
            }
            None => {}
        }
    }

    fn say(&mut self, s: impl Into<String>) {
        self.msg = Some((s.into(), Instant::now() + Duration::from_secs(5)));
    }

    /// The process list is on screen.
    fn listing(&self) -> bool {
        self.tab == APPS || self.tab == OVERVIEW && self.set.boxes[3]
    }

    pub fn tick(&mut self) {
        let now = Instant::now();
        let step = Duration::from_millis(self.set.interval as u64);
        let since = |t: Option<Instant>| t.map_or(1.0, |t| (now - t).as_secs_f64()).max(0.01);
        let passed = |t: Option<Instant>, ms: u128| t.is_none_or(|t| (now - t).as_millis() + 20 >= ms);
        let mut ids = vec![];
        // Not a reason to count percentages anew: over a few milliseconds one busy moment looks like 100%.
        let news = self.sys.news();
        if now >= self.next_data || news {
            let t = Tick {
                dt: since(self.last), dt_text: since(self.last_text), dt_slow: since(self.last_slow),
                text: passed(self.last_text, if self.sys.loads.iter().any(|l| l.is_nan()) { FIRST_MS } else { TEXT_MS }), slow: news || passed(self.last_slow, SLOW_MS),
            };
            self.last = Some(now);
            if t.slow {
                self.last_slow = Some(now);
                ids = pids();
            }
            if t.text {
                self.last_text = Some(now);
            }
            let shown = if self.tab == PERFORMANCE { self.dev.as_str() } else { "" };
            self.sys.tick(t, &ids, shown, self.listing());
            if t.slow {
                self.load_theme(false);
            }
            // A steady beat, unless this tick came late.
            self.next_data = (self.next_data + step).max(now + step / 2);
            if self.born.elapsed() < Duration::from_millis(500) {
                // Slow sensors answer soon after the start.
                self.next_data = self.next_data.min(now + Duration::from_millis(100));
            }
        }
        if self.listing() && now >= self.next_procs {
            if ids.is_empty() {
                ids = pids();
            }
            if self.paused && !self.procs.all.is_empty() {
                self.next_procs = now + Duration::from_secs(1);
                let before = self.procs.all.len();
                self.procs.prune(&ids);
                if self.rows.is_empty() || self.procs.all.len() != before {
                    self.build();
                }
            } else {
                let soon = self.procs.tick(&ids, self.sys.ncpu, &self.sys.gpu_procs);
                self.next_procs = now + if soon { Duration::from_millis(250) } else { step.max(Duration::from_secs(1)) };
                self.build();
            }
        }
        if self.msg.as_ref().is_some_and(|m| m.1 < now) {
            self.msg = None;
        }
        if let Some(Ok(Some(st))) = self.child.as_mut().map(|c| c.try_wait()) {
            self.child = None;
            self.say(match st.code() {
                Some(0) => "Done with administrator rights",
                Some(126) => "Cancelled: no permission given",
                Some(127) => "No permission: is a polkit agent running?",
                _ => "Some processes could not be ended",
            });
        }
        self.next = if self.listing() { self.next_data.min(self.next_procs) } else { self.next_data };
    }

    fn row(&self, pid: i32, depth: usize) -> Option<Row> {
        let p = self.procs.all.get(&pid)?;
        Some(Row {
            key: Key::Pid(pid), depth, name: p.name.clone(), count: 1, open: false, pid: Some(pid), cpu: p.cpu,
            mem: p.mem(), exact: p.exact(), disk: p.disk, gpu: p.gpu,
        })
    }

    fn order(&self, v: &mut [Row]) {
        v.sort_by(|a, b| {
            let o = match self.sort {
                0 => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                1 => a.pid.cmp(&b.pid),
                2 => b.cpu.total_cmp(&a.cpu),
                3 => b.mem.total_cmp(&a.mem),
                4 => b.disk.total_cmp(&a.disk),
                _ => b.gpu.total_cmp(&a.gpu),
            };
            let o = if self.reverse { o.reverse() } else { o };
            o.then_with(|| b.mem.total_cmp(&a.mem)).then_with(|| a.pid.cmp(&b.pid))
        });
    }

    fn matches(&self, r: &Row, q: &str) -> bool {
        r.name.to_lowercase().contains(q) || r.pid.is_some_and(|p| p.to_string().starts_with(q))
    }

    fn build(&mut self) {
        let q = self.query.to_lowercase();
        let old = self.index();
        let mut out = vec![];
        if self.tree {
            self.build_tree(&q, &mut out);
        } else {
            let desk = self.desk.get_or_insert_with(Desktop::load);
            let mut found: [Vec<(Row, Vec<Row>)>; 2] = Default::default();
            for Group { name, app, pids } in groups(&self.procs.all, desk) {
                let mut kids: Vec<Row> = pids.iter().filter_map(|p| self.row(*p, 1)).collect();
                let key = (app, name.clone());
                let mut open = self.open.contains(&key);
                let sum = |f: fn(&Row) -> f64| kids.iter().map(f).sum::<f64>();
                let mut head = Row {
                    key: Key::Group(app, name.clone()), depth: 0, count: kids.len(),
                    pid: (kids.len() == 1).then(|| pids[0]), cpu: sum(|r| r.cpu as f64) as f32, mem: sum(|r| r.mem),
                    exact: kids.iter().all(|r| r.exact), disk: sum(|r| r.disk),
                    gpu: (sum(|r| r.gpu as f64) as f32).min(1.0), name, open: false,
                };
                if !q.is_empty() && !self.matches(&head, &q) {
                    kids.retain(|r| self.matches(r, &q));
                    if kids.is_empty() {
                        continue;
                    }
                    open = true;
                }
                head.open = open && head.count > 1;
                self.order(&mut kids);
                found[!app as usize].push((head, kids));
            }
            for (i, list) in found.into_iter().enumerate() {
                if list.is_empty() {
                    continue;
                }
                let name = format!("{} ({})", ["Apps", "Background"][i], list.len());
                let mut kids: HashMap<String, Vec<Row>> = HashMap::new();
                let mut heads = vec![];
                for (h, k) in list {
                    kids.insert(h.name.clone(), k);
                    heads.push(h);
                }
                self.order(&mut heads);
                out.push(Row {
                    key: Key::Header(i == 0), depth: 0, name, count: 0, open: false, pid: None, cpu: 0.0, mem: 0.0,
                    exact: true, disk: 0.0, gpu: 0.0,
                });
                for h in heads {
                    let k = if h.open { kids.remove(&h.name) } else { None };
                    out.push(h);
                    out.extend(k.into_iter().flatten());
                }
            }
        }
        self.rows = out;
        if self.index().is_none() || !self.touched {
            self.select(if self.touched { old.unwrap_or(1) } else { 0 }, 1);
        }
    }

    fn build_tree(&self, q: &str, out: &mut Vec<Row>) {
        let mut kids: HashMap<i32, Vec<Row>> = HashMap::new();
        let mut keep: HashSet<i32> = HashSet::new();
        for p in self.procs.all.values() {
            let Some(r) = self.row(p.pid, 0) else { continue };
            if !q.is_empty() && self.matches(&r, q) {
                let mut at = Some(p);
                while let Some(x) = at.filter(|x| keep.insert(x.pid)) {
                    at = self.procs.all.get(&x.ppid);
                }
            }
            let parent = if self.procs.all.contains_key(&p.ppid) { p.ppid } else { 0 };
            kids.entry(parent).or_default().push(r);
        }
        kids.values_mut().for_each(|v| self.order(v));
        let mut stack: Vec<Row> = kids.remove(&0).unwrap_or_default().into_iter().rev().collect();
        while let Some(r) = stack.pop() {
            let (pid, depth) = (r.pid.unwrap_or(0), r.depth);
            if !q.is_empty() && !keep.contains(&pid) {
                continue;
            }
            let below = kids.get(&pid).map_or(0, |k| k.len());
            let shut = self.closed.contains(&pid) && q.is_empty();
            out.push(Row { count: below + 1, open: !shut, ..r });
            if shut {
                continue;
            }
            for mut k in kids.remove(&pid).unwrap_or_default().into_iter().rev() {
                k.depth = depth + 1;
                stack.push(k);
            }
        }
    }

    fn index(&self) -> Option<usize> {
        let k = self.sel.as_ref()?;
        self.rows.iter().position(|r| r.key == *k)
    }

    /// Selects a row, stepping over section headers in the given direction.
    fn select(&mut self, i: usize, dir: isize) {
        let n = self.rows.len();
        if n == 0 {
            self.sel = None;
            return;
        }
        let i = i.min(n - 1);
        let ok = |i: &usize| !matches!(self.rows[*i].key, Key::Header(_));
        let (mut fwd, mut back) = (i..n, (0..=i).rev());
        let j = if dir < 0 { back.find(ok).or_else(|| fwd.find(ok)) } else { fwd.find(ok).or_else(|| back.find(ok)) };
        self.sel = j.map(|j| self.rows[j].key.clone());
    }

    fn go(&mut self, by: isize) {
        if self.listing() {
            (self.touched, self.follow) = (true, true);
            let i = self.index().unwrap_or(0) as isize + by;
            return self.select(i.max(0) as usize, by);
        }
        self.step_device(by);
    }

    /// The wheel moves the whole list. The selection stays on its row until that row leaves the
    /// screen, then it waits at the edge: keys never act on something out of sight.
    fn wheel(&mut self, by: isize) {
        let last = self.rows.len().saturating_sub(self.fits);
        self.top = (self.top as isize + by * 3).clamp(0, last as isize) as usize;
        (self.touched, self.follow) = (true, false);
        let bottom = self.top + self.fits - 1;
        match self.index() {
            Some(i) if i < self.top => self.select(self.top, 1),
            Some(i) if i > bottom => self.select(bottom, -1),
            _ => {}
        }
    }

    /// Hidden by hand, or a network port with nothing plugged in.
    fn visible(&self, d: &Device) -> bool {
        self.set.devices.get(&d.key).copied().unwrap_or(!(d.kind == Kind::Net && d.off))
    }
    /// Hiding is for the overview: the Performance tab always lists everything.
    fn shown(&self) -> Vec<usize> {
        let all = self.tab == PERFORMANCE;
        (0..self.sys.devices.len()).filter(|i| all || self.visible(&self.sys.devices[*i])).collect()
    }
    /// The selected device, or the first one if it is hidden or gone.
    fn current(&self) -> Option<usize> {
        let v = self.shown();
        v.iter().copied().find(|i| self.sys.devices[*i].key == self.dev).or(v.first().copied())
    }

    fn step_device(&mut self, by: isize) {
        let v = self.shown();
        if let Some(at) = self.current().and_then(|c| v.iter().position(|i| *i == c)) {
            self.pick(v[(at as isize + by).clamp(0, v.len() as isize - 1) as usize]);
        }
    }

    fn step_net(&mut self, by: isize) {
        let v: Vec<usize> = self.shown().into_iter().filter(|i| self.sys.devices[*i].kind == Kind::Net).collect();
        if v.is_empty() {
            return;
        }
        let at = v.iter().position(|i| self.sys.devices[*i].key == self.net).unwrap_or(0) as isize;
        let i = v[(at + by).rem_euclid(v.len() as isize) as usize];
        self.net.clone_from(&self.sys.devices[i].key);
        self.pick(i);
    }

    fn pick(&mut self, i: usize) {
        if let Some(d) = self.sys.devices.get(i) {
            self.dev.clone_from(&d.key);
            if d.kind == Kind::Net {
                self.net.clone_from(&d.key);
            }
        }
    }

    fn show_tab(&mut self, t: usize) {
        if self.tab != t {
            (self.tab, self.typing, self.follow) = (t, false, true);
            self.next = Instant::now();
            self.next_procs = self.next;
        }
    }

    fn layout(&mut self, by: isize) {
        if self.tab != OVERVIEW {
            return self.show_tab(OVERVIEW);
        }
        self.change(Item::Layout, by);
        self.say(format!("Layout: {}", LAYOUT_NAMES[self.set.layout]));
    }

    fn interval(&mut self, by: isize) {
        // Whole tenths, so that + and - always land on round numbers.
        let v = (self.set.interval as isize / 100 + by).clamp(1, 100);
        self.set.interval = v as u32 * 100;
        self.next_data = Instant::now();
        self.next = self.next_data;
        self.save();
    }

    fn toggle_open(&mut self) {
        self.touched = true;
        let Some(r) = self.index().map(|i| &self.rows[i]) else { return };
        if r.count < 2 {
            return;
        }
        match &r.key {
            Key::Group(a, n) => {
                let k = (*a, n.clone());
                if !self.open.remove(&k) {
                    self.open.insert(k);
                }
            }
            Key::Pid(p) => {
                if !self.closed.remove(p) {
                    self.closed.insert(*p);
                }
            }
            Key::Header(_) => return,
        }
        self.build();
    }

    fn details(&mut self) {
        self.touched = true;
        let Some(r) = self.index().map(|i| &self.rows[i]) else { return };
        match r.pid {
            Some(pid) => {
                let near = if r.exact { "" } else { "~" };
                let mut v = vec![("PID", pid.to_string()), ("Memory (PSS)", format!("{near}{}", bytes(r.mem)))];
                v.extend(describe(pid));
                self.info = Some((r.name.clone(), v));
            }
            None => self.toggle_open(),
        }
    }

    fn ask_end(&mut self, button: usize) {
        self.touched = true;
        let Some(r) = self.index().map(|i| &self.rows[i]) else { return };
        let ids: Vec<i32> = match &r.key {
            Key::Pid(p) => vec![*p],
            Key::Group(a, n) => {
                let desk = self.desk.get_or_insert_with(Desktop::load);
                let g = groups(&self.procs.all, desk).into_iter().find(|g| g.app == *a && g.name == *n);
                g.map(|g| g.pids).unwrap_or_default()
            }
            Key::Header(_) => return,
        };
        let all = &self.procs.all;
        let targets: Vec<_> = ids
            .iter()
            .filter_map(|p| all.get(p))
            .filter(|p| p.pid > 1 && !p.kernel())
            .map(|p| (p.pid, p.start))
            .collect();
        let name = r.name.clone();
        if targets.is_empty() {
            return self.say(format!("{name} is part of the system and cannot be ended"));
        }
        self.dialog = Some(Dialog { name, targets, button });
    }

    fn answer(&mut self, button: usize) {
        let Some(d) = self.dialog.take() else { return };
        let sig = match button {
            0 => libc::SIGTERM,
            1 => libc::SIGKILL,
            _ => return,
        };
        let (sent, foreign) = signal(&d.targets, sig);
        self.next_procs = Instant::now() + Duration::from_millis(150);
        if foreign.is_empty() {
            return self.say(if sent == 0 { format!("{} has already ended", d.name) } else { format!("Signal sent: {}", d.name) });
        }
        if self.child.is_some() {
            return self.say("A password request is already open");
        }
        match elevate(&foreign, sig) {
            Ok(c) => {
                self.child = Some(c);
                self.say("Waiting for the administrator password");
            }
            Err(e) => self.say(format!("pkexec: {e}")),
        }
    }

    fn items(&self, page: usize) -> Vec<Item> {
        match page {
            0 => vec![Item::Theme, Item::Style, Item::Interval, Item::Matugen],
            1 => {
                let mut v = vec![Item::Layout, Item::Heading("Boxes")];
                v.extend((0..BOXES.len()).map(Item::Box));
                v.push(Item::Heading("Devices"));
                v.extend((0..self.sys.devices.len()).map(Item::Device));
                v
            }
            2 => vec![Item::Panel, Item::Info, Item::Cores],
            _ => {
                let mut v = vec![Item::Heading("Columns")];
                v.extend((1..COLS.len()).map(Item::Column));
                v.extend([Item::Heading("Units"), Item::PerCore, Item::MemPercent]);
                v
            }
        }
    }

    /// Label, value, and whether it is something switched off.
    fn describe(&self, i: Item) -> (String, String, bool) {
        let set = &self.set;
        let pick = |l: &str, v: &str| (l.to_string(), v.to_string(), false);
        let on = |l: &str, b: bool| (l.to_string(), if b { "shown" } else { "hidden" }.to_string(), !b);
        match i {
            Item::Theme => pick("Theme", ["Black", "Grey", "Matugen", "tty"][set.theme]),
            Item::Style => pick("Graph", ["Line and fill", "Dots", "Blocks"][set.style]),
            Item::Interval => pick("Update interval", &format!("{} ms", set.interval)),
            Item::Matugen => pick("Connect matugen", ""),
            Item::Layout => pick("Layout", LAYOUT_NAMES[set.layout]),
            Item::Box(b) => {
                let name = ["CPU", "Memory", "Network", "Processes", "GPU", "Disks"][b];
                on(&format!("{name}  ({})", BOXES[b].0), set.boxes[b])
            }
            Item::Device(d) => self.sys.devices.get(d).map_or(pick("", ""), |d| on(&d.title, self.visible(d))),
            Item::Panel => on("Device panel", set.sidebar),
            Item::Info => on("Info panel", set.info),
            Item::Cores => pick("CPU graph", if set.cores { "each core" } else { "total" }),
            Item::PerCore => pick("CPU", if set.per_core { "% of one core" } else { "% of the machine" }),
            Item::MemPercent => pick("Memory", if set.mem_percent { "percent" } else { "bytes" }),
            Item::Column(c) => on(COLS[c].0, set.columns[c - 1]),
            Item::Heading(l) => pick(l, ""),
        }
    }

    fn open_page(&mut self, page: usize) {
        self.page = page % PAGES.len();
        let first = self.items(self.page).iter().position(|i| !matches!(i, Item::Heading(_)));
        self.menu = first;
    }

    fn change(&mut self, i: Item, by: isize) {
        let turn = |v: usize, n: usize| (v as isize + by).rem_euclid(n as isize) as usize;
        match i {
            Item::Theme => {
                self.set.theme = turn(self.set.theme, theme::THEMES.len());
                self.load_theme(true);
            }
            Item::Style => self.set.style = turn(self.set.style, 3),
            Item::Layout => self.set.layout = turn(self.set.layout, 3),
            Item::Interval => return self.interval(by),
            Item::Box(b) => {
                self.set.boxes[b] ^= true;
                self.next_procs = Instant::now();
                self.next = self.next_procs;
            }
            Item::Panel => self.set.sidebar ^= true,
            Item::Info => self.set.info ^= true,
            Item::Cores => self.set.cores ^= true,
            Item::PerCore => self.set.per_core ^= true,
            Item::MemPercent => self.set.mem_percent ^= true,
            Item::Column(c) => {
                self.set.columns[c - 1] ^= true;
                // Sorting by a column nobody sees would look like chaos.
                if !self.sortable(self.sort) {
                    (self.sort, self.reverse) = ([2, 3, 4, 5, 1].into_iter().find(|c| self.sortable(*c)).unwrap_or(0), false);
                    self.build();
                }
            }
            Item::Matugen => match theme::connect_matugen() {
                Ok(s) => {
                    self.set.theme = 2;
                    self.load_theme(true);
                    self.say(s);
                }
                Err(e) => self.say(e),
            },
            Item::Device(d) => {
                let Some(d) = self.sys.devices.get(d) else { return };
                let (key, on) = (d.key.clone(), self.visible(d));
                self.set.devices.insert(key, !on);
            }
            Item::Heading(_) => return,
        }
        self.save();
    }

    fn sortable(&self, column: usize) -> bool {
        column == 0 || self.set.columns[column - 1]
    }

    fn next_sort(&mut self, by: usize) {
        let n = COLS.len();
        if let Some(i) = (1..n).map(|k| (self.sort + k * by) % n).find(|i| self.sortable(*i)) {
            self.sort_by(i);
        }
    }

    fn save(&mut self) {
        if self.persist {
            if let Err(e) = self.set.save() {
                self.say(format!("Settings not saved: {e}"));
            }
        }
    }

    fn freeze(&mut self) {
        self.paused ^= true;
        self.next_procs = Instant::now();
        self.next = self.next_procs;
    }

    pub fn event(&mut self, e: Event) {
        let alone = std::mem::take(&mut self.ctrl_alone);
        match e {
            Event::Color(i, c) => {
                self.term_colors[i as usize] = Some(c);
                if self.set.theme == TTY {
                    self.load_theme(false);
                }
                // An answer is not a key: Ctrl may still be alone.
                return self.ctrl_alone = alone;
            }
            Event::Answered => {
                self.answered = true;
                return self.ctrl_alone = alone;
            }
            Event::Keys(v) => return self.ctrl_works = v,
            Event::Modifier => return,
            Event::CtrlKey(true) => return self.ctrl_alone = true,
            Event::CtrlKey(false) => {
                // Acts on release: only then it is clear that this was not Ctrl+C.
                if alone && self.listing() {
                    self.freeze();
                }
                return;
            }
            _ => {}
        }
        let e = if let Event::Ctrl(c) = e { Event::Ctrl(latin(c)) } else { e };
        if e == Event::Ctrl('c') {
            self.quit = true;
            return;
        }
        if let Event::Click(x, y) = e {
            let h = self.hits.iter().rev().find(|h| h.0.has(x, y)).map(|h| h.1.clone());
            return self.click(h);
        }
        if e == Event::Ctrl('z') {
            self.suspend = true;
            return;
        }
        // Commands work on a Russian layout too: the same key, whatever letter it prints.
        let e = match e {
            Event::Char(c) if !self.typing => Event::Char(latin(c)),
            e => e,
        };
        if self.help || self.info.is_some() {
            if !matches!(e, Event::Scroll(..)) {
                (self.help, self.info) = (false, None);
            }
            return;
        }
        if let Some(d) = &mut self.dialog {
            match e {
                Event::Left => d.button = d.button.saturating_sub(1),
                Event::Right | Event::Tab => d.button = (d.button + 1) % 3,
                Event::Enter => {
                    let b = d.button;
                    self.answer(b);
                }
                Event::Esc | Event::Char('q') => self.dialog = None,
                _ => {}
            }
            return;
        }
        if let Some(m) = self.menu {
            let items = self.items(self.page);
            let m = m.min(items.len() - 1);
            match e {
                Event::Up | Event::Down | Event::Scroll(..) => {
                    let ok = |i: &usize| !matches!(items[*i], Item::Heading(_));
                    let to = if matches!(e, Event::Up | Event::Scroll(_, _, -1)) {
                        (0..m).rev().find(ok)
                    } else {
                        (m + 1..items.len()).find(ok)
                    };
                    self.menu = to.or(Some(m));
                }
                Event::Tab => self.open_page(self.page + 1),
                Event::BackTab => self.open_page(self.page + PAGES.len() - 1),
                Event::Char(c @ '1'..='4') => self.open_page(c as usize - '1' as usize),
                Event::Left if items[m] != Item::Matugen => self.change(items[m], -1),
                Event::Right if items[m] != Item::Matugen => self.change(items[m], 1),
                Event::Enter | Event::Char(' ') => self.change(items[m], 1),
                Event::Esc | Event::Char('q' | 'm' | 'o') | Event::F(2) => self.menu = None,
                _ => {}
            }
            return;
        }
        if self.typing {
            self.follow = !matches!(e, Event::Scroll(..));
            match e {
                Event::Scroll(_, _, d) => return self.wheel(d as isize),
                Event::Char(c) => self.query.push(c),
                Event::Backspace => {
                    self.query.pop();
                }
                Event::Enter => self.typing = false,
                Event::Esc => {
                    self.typing = false;
                    self.query.clear();
                }
                Event::Up => self.go(-1),
                Event::Down => self.go(1),
                _ => {}
            }
            return self.build();
        }
        match e {
            Event::Char('q') => self.quit = true,
            Event::Tab => self.show_tab((self.tab + 1) % 3),
            Event::BackTab => self.show_tab((self.tab + 2) % 3),
            Event::Esc | Event::Char('m' | 'o') | Event::F(2) => self.open_page(self.page),
            Event::Char('?' | 'h') | Event::F(1) => self.help = true,
            Event::Char('p') => self.layout(1),
            Event::Char('P') => self.layout(-1),
            Event::Char('+' | '=') => self.interval(1),
            Event::Char('-') => self.interval(-1),
            Event::Char('v') => self.change(Item::Panel, 1),
            Event::Char('i') => self.change(Item::Info, 1),
            Event::Char('b') => self.step_net(-1),
            Event::Char('n') => self.step_net(1),
            Event::Char('[') => self.step_device(-1),
            Event::Char(']') => self.step_device(1),
            Event::Up => self.go(-1),
            Event::Down => self.go(1),
            Event::PageUp => self.go(-10),
            Event::PageDown => self.go(10),
            Event::Home => self.go(-1_000_000),
            Event::End => self.go(1_000_000),
            Event::Scroll(_, _, d) if self.listing() => self.wheel(d as isize),
            Event::Scroll(_, _, d) => self.go(d as isize),
            Event::Char(c @ ('1'..='5' | 'd')) if self.tab == OVERVIEW => {
                self.change(Item::Box(BOXES.iter().position(|b| b.0 == c).unwrap()), 1);
            }
            Event::Char('c') if !self.listing() => {
                self.change(Item::Cores, 1);
                self.dev = "cpu".into();
            }
            _ if !self.listing() => {}
            Event::Char('c') => self.change(Item::PerCore, 1),
            Event::Char('%') => self.change(Item::MemPercent, 1),
            Event::Char('f' | '/') => self.typing = true,
            Event::Delete => {
                self.query.clear();
                self.build();
            }
            Event::Char('e') => {
                self.tree ^= true;
                self.build();
            }
            Event::Char('u') => self.freeze(),
            Event::Left => self.next_sort(5),
            Event::Right => self.next_sort(1),
            Event::Char('r') => self.sort_by(self.sort),
            Event::Char('t') => self.ask_end(0),
            Event::Char('k') => self.ask_end(1),
            Event::Char(' ') => self.toggle_open(),
            Event::Enter => self.details(),
            _ => {}
        }
    }

    fn sort_by(&mut self, i: usize) {
        self.reverse = i == self.sort && !self.reverse;
        self.sort = i;
        self.follow = true;
        self.build();
    }

    fn click(&mut self, h: Option<Hit>) {
        if self.help || self.info.is_some() {
            (self.help, self.info) = (false, None);
            return;
        }
        let modal = self.dialog.is_some() || self.menu.is_some();
        match h {
            Some(Hit::Button(i)) => self.answer(i),
            Some(Hit::Setting(i)) => {
                self.menu = Some(i);
                if let Some(i) = self.items(self.page).get(i) {
                    self.change(*i, 1);
                }
            }
            Some(Hit::Page(i)) => self.open_page(i),
            Some(Hit::Nothing) => {}
            _ if modal => (self.dialog, self.menu) = (None, None),
            Some(Hit::Tab(i)) => self.show_tab(i),
            Some(Hit::Device(i)) => self.pick(i),
            Some(Hit::Pane(i)) => {
                if self.sys.devices.get(i).is_some_and(|d| d.key == self.dev) {
                    self.show_tab(PERFORMANCE);
                }
                self.pick(i);
            }
            Some(Hit::Sidebar) => self.change(Item::Panel, 1),
            Some(Hit::Info) => self.change(Item::Info, 1),
            Some(Hit::Settings) => self.open_page(self.page),
            Some(Hit::Quit) => self.quit = true,
            Some(Hit::Search) => self.typing = true,
            Some(Hit::Sort(i)) => self.sort_by(i),
            Some(Hit::Row(i)) => {
                self.touched = true;
                let same = self.index() == Some(i);
                self.select(i, 1);
                if same {
                    self.toggle_open();
                }
            }
            None => {}
        }
    }

    pub fn draw(&mut self, s: &mut Screen) {
        s.set_native(self.native);
        let t = self.theme;
        self.hits.clear();
        s.fill(Rect::new(0, 0, s.w, s.h), t.bg);
        if s.w < 40 || s.h < 12 {
            s.text(0, 0, "potop: window too small", t.fg, false);
            return;
        }
        let panel = self.tab == PERFORMANCE || self.tab == OVERVIEW && self.set.layout > 0;
        let side = if panel && self.set.sidebar { if s.w < 110 { 28 } else { 36 } } else { 0 };
        // Too narrow: the panel would run into the tabs.
        let side = if s.w < 73 { 0 } else { side };
        if side > 0 {
            self.sidebar(s, side);
        }
        self.header(s);
        match self.tab {
            OVERVIEW => self.overview(s, side),
            PERFORMANCE => self.page(s, side),
            _ => self.table(s, Rect::new(0, 2, s.w, s.h - 3), true),
        }
        if self.menu.is_some() || self.dialog.is_some() || self.help || self.info.is_some() {
            s.darken(0.5);
        }
        self.footer(s);
        self.overlay(s);
    }

    /// Everything here depends on the window width alone, so nothing moves between tabs.
    fn header(&mut self, s: &mut Screen) {
        let t = self.theme;
        let names = if s.w < 110 { [" All ", " Perf ", " Apps "] } else { ["  Overview  ", "  Performance  ", "  Apps  "] };
        let mut x = (s.w - names.iter().map(|n| width(n) as i32).sum::<i32>()) / 2;
        for (i, name) in names.iter().enumerate() {
            let r = Rect::new(x, 0, width(name) as i32, 1);
            if i == self.tab {
                s.fill(r, t.sel);
            }
            s.text(x, 0, name, t.fg, i == self.tab);
            self.hits.push((r, Hit::Tab(i)));
            x += r.w;
        }
        let panels = self.tab == PERFORMANCE || self.tab == OVERVIEW && self.set.layout > 0;
        // Words, not symbols: icons come out clipped or uneven, depending on the font.
        let roomy = s.w >= 72;
        let mut x = s.w - 1;
        for (name, on, show, h) in [
            (" × ", false, true, Hit::Quit),
            (" Menu ", self.menu.is_some(), true, Hit::Settings),
            (" Info ", self.set.info, panels && roomy, Hit::Info),
            (" Panel ", self.set.sidebar, panels && roomy, Hit::Sidebar),
        ] {
            if show {
                let w = width(name) as i32;
                x -= w;
                let r = Rect::new(x, 0, w, 1);
                if on {
                    s.fill(r, t.sel);
                }
                s.text(x, 0, name, if on { t.fg } else { t.dim }, false);
                self.hits.push((r, h));
                x -= 1;
            }
        }
    }

    fn sidebar(&mut self, s: &mut Screen, w: i32) {
        let t = self.theme;
        s.fill(Rect::new(0, 0, w, s.h - 1), t.side);
        s.text(w / 2 - 4, 0, "Devices", t.fg, true);
        let n = ((s.h - 2) / 4).max(1) as usize;
        let shown = self.shown();
        let total = shown.len();
        let now = self.current();
        let cur = shown.iter().position(|i| Some(*i) == now).unwrap_or(0);
        self.scroll = self.scroll.clamp((cur + 1).saturating_sub(n), cur).min(total.saturating_sub(n));
        for (i, k) in shown.iter().enumerate().skip(self.scroll).take(n) {
            let d = &self.sys.devices[*k];
            let y = 1 + (i - self.scroll) as i32 * 4;
            let bg = if i == cur { t.sel } else { t.side };
            let r = Rect::new(1, y, w - 2, 4);
            s.fill(r, bg);
            let c = t.dev[d.kind as usize];
            let c = if d.off { mix(bg, c, 0.5) } else { c };
            let g = Rect::new(2, y, 11, 4);
            self.plot(s, g.inner(), &d.graphs[0], c, bg, true);
            s.border(g, c);
            let (fg, tw) = (if d.off { t.dim } else { t.fg }, (w - 16) as usize);
            s.text(14, y, &fit(&d.title, tw), fg, false);
            s.text(14, y + 1, &fit(&d.lines[0], tw), mix(fg, t.dim, 0.5), false);
            s.text(14, y + 2, &fit(&d.lines[1], tw), mix(fg, t.dim, 0.5), false);
            self.hits.push((r, Hit::Device(*k)));
        }
        if total > n {
            let h = s.h - 2;
            let len = (h * n as i32 / total as i32).max(1);
            let at = (h - len) * self.scroll as i32 / (total - n) as i32;
            for y in 0..len {
                s.text(w - 1, 1 + at + y, "▐", t.dim, false);
            }
        }
    }

    fn plot(&self, s: &mut Screen, r: Rect, g: &Graph, color: u32, bg: u32, mini: bool) -> View {
        let v = g.view((r.w * 2).max(1) as usize, self.set.interval);
        let t = &self.theme;
        // Only the processor has a colour for trouble; numbered colours have no shades between them.
        let shade = if color == t.dev[Kind::Cpu as usize] {
            Shade { base: color, warn: t.warn, hot: t.hot, smooth: self.native != Native::Numbers }
        } else {
            Shade::flat(color)
        };
        plot(s, r, &v, shade, bg, t.fg, self.set.style, mini);
        v
    }

    /// Everything on one screen.
    fn overview(&mut self, s: &mut Screen, side: i32) {
        if self.set.layout == 0 {
            return self.boxes(s);
        }
        let list = self.set.boxes[3];
        let w = s.w - side;
        let Some(d) = self.current().map(|i| &self.sys.devices[i]) else {
            return if list { self.table(s, Rect::new(side, 2, w, s.h - 3), true) };
        };
        if self.set.layout == 1 {
            let pw = if !list { 0 } else if s.w < 100 { w * 5 / 8 } else { w * 11 / 20 };
            let gw = w - pw - 1;
            let below = if self.set.info && gw >= 24 { (s.h / 4).min(9) } else { 0 };
            self.stack(s, d, Rect::new(side + 1, 2, gw - 1, s.h - 3 - below), false);
            details(s, d, &self.theme, Rect::new(side + 1, s.h - 1 - below, gw - 1, below), None);
            if list {
                self.table(s, Rect::new(side + gw + 1, 2, pw, s.h - 3), true);
            }
        } else {
            let h = if list { (s.h - 3) * 2 / 5 } else { s.h - 3 };
            self.stack(s, d, Rect::new(side + 1, 2, w - 2, h), true);
            if list {
                self.table(s, Rect::new(side, 2 + h, w, s.h - 3 - h), false);
            }
        }
    }

    /// Title and graphs of one device, side by side when `flat`.
    fn stack(&self, s: &mut Screen, d: &Device, r: Rect, flat: bool) {
        let (t, c) = (&self.theme, self.theme.dev[d.kind as usize]);
        let title = d.title.split(" (").next().unwrap_or("");
        s.text(r.x, r.y, title, t.fg, true);
        let model = fit(&d.model, (r.w - width(title) as i32 - 2).max(0) as usize);
        s.text(r.x + r.w - width(&model) as i32, r.y, &model, t.fg, true);
        let (y, h) = (r.y + 1, r.h - 1);
        let one = if flat { r.w < 70 } else { h < 14 };
        let n = if one { 1 } else { d.graphs.len() as i32 };
        for (i, g) in d.graphs.iter().take(n as usize).enumerate() {
            let i = i as i32;
            let b = if flat {
                Rect::new(r.x + i * (r.w / n), y, r.w / n - (i < n - 1) as i32, h)
            } else {
                Rect::new(r.x, y + i * (h / n), r.w, h / n)
            };
            self.titled(s, b, g, c);
        }
    }

    /// A graph with its name and top value on the line above.
    fn titled(&self, s: &mut Screen, b: Rect, g: &Graph, c: u32) {
        let r = Rect::new(b.x, b.y + 1, b.w, b.h - 1);
        let v = self.plot(s, r.inner(), g, c, self.theme.bg, false);
        s.border(r, c);
        let top = width(&v.top) as i32;
        let title = fit(&format!("{} over {}", g.title, v.span), (b.w - top - 1).max(0) as usize);
        s.text(b.x, b.y, &title, self.theme.dim, false);
        s.text(b.x + b.w - top, b.y, &v.top, self.theme.dim, false);
    }

    /// One device as a framed graph with the numbers in the frame.
    fn pane(&mut self, s: &mut Screen, r: Rect, i: usize) {
        let t = self.theme;
        let d = &self.sys.devices[i];
        let on = self.current() == Some(i);
        let c = t.dev[d.kind as usize];
        self.plot(s, r.inner(), &d.graphs[0], c, t.bg, false);
        s.border(r, if on { c } else { mix(t.bg, c, 0.6) });
        let narrow = r.w < 40;
        let v = match d.kind {
            _ if d.off => d.lines[1].clone() + if d.kind == Kind::Net { "Unavailable" } else { "" },
            Kind::Net if narrow => d.lines[1].clone(),
            Kind::Mem if !narrow => format!("{}  {}", d.lines[0], d.lines[1]),
            Kind::Net => format!("{}  {}", d.lines[0], d.lines[1]),
            _ => d.lines[1].clone(),
        };
        let v = format!(" {} ", fit(&v, (r.w - 14).max(4) as usize));
        let x = r.x + r.w - 2 - width(&v) as i32;
        s.text(x, r.y, &v, t.fg, true);
        let name = if narrow || d.kind == Kind::Cpu { d.title.split(" (").next().unwrap_or("") } else { &d.title };
        let name = format!(" {} ", fit(name, (x - r.x - 5).max(0) as usize));
        s.text(r.x + 2, r.y, &name, if on { t.fg } else { mix(t.fg, t.dim, 0.6) }, on);
        self.hits.push((r, Hit::Pane(i)));
    }

    /// Layout of btop: CPU on top, devices on the left, processes on the right.
    fn boxes(&mut self, s: &mut Screen) {
        let t = self.theme;
        let on = self.set.boxes;
        let shown = self.shown();
        let kind = |k: Kind| shown.iter().copied().filter(|i| self.sys.devices[*i].kind == k).collect::<Vec<_>>();
        let (cpu, net, gpu, disks) = (kind(Kind::Cpu), kind(Kind::Net), kind(Kind::Gpu), kind(Kind::Disk));
        // Which devices get a box when there is no room for all.
        let mut left: Vec<usize> = vec![];
        if on[1] {
            left.extend(kind(Kind::Mem));
        }
        let busy = |i: &&usize| !self.sys.devices[**i].off;
        let chosen = net.iter().find(|i| self.sys.devices[**i].key == self.net);
        if on[2] {
            left.extend(chosen.or(net.iter().find(busy)).or(net.first()));
        }
        if on[4] {
            left.extend(gpu.iter().rev());
        }
        if on[5] {
            let at = left.len().min(3);
            left.splice(at..at, disks.first().copied());
            left.extend(disks.iter().skip(1));
        }
        left.extend(kind(Kind::Battery));
        left.extend(kind(Kind::Fan));
        let mut y = 1;
        let bottom = s.h - 1;
        if let (true, Some(cpu)) = (on[0], cpu.first()) {
            let rest = !left.is_empty() || on[3];
            let h = if rest { ((s.h - 3) * 3 / 10).max(6) } else { bottom - y };
            let cw = if s.w >= 100 { s.w * 9 / 25 } else { 0 };
            self.pane(s, Rect::new(0, y, s.w - cw, h), *cpu);
            if cw > 0 {
                self.meters(s, Rect::new(s.w - cw, y, cw, h));
            }
            y += h;
        }
        let h = bottom - y;
        let lw = if left.is_empty() { 0 } else if !on[3] { s.w } else if s.w < 100 { s.w * 7 / 20 } else { s.w * 9 / 25 };
        // Without processes the boxes take the whole width in two columns.
        let cols = if lw > 100 && left.len() > 1 { 2 } else { 1 };
        left.truncate(((h / 5).max(1) * cols) as usize);
        left.sort();
        let rows = (left.len() as i32 + cols - 1) / cols;
        for (k, i) in left.iter().enumerate() {
            let (cx, cy) = (k as i32 % cols, k as i32 / cols);
            let (y0, y1) = (h * cy / rows, h * (cy + 1) / rows);
            let last = k + 1 == left.len();
            let w = if last { lw - cx * (lw / cols) } else { lw / cols };
            self.pane(s, Rect::new(cx * (lw / cols), y + y0, w, y1 - y0), *i);
        }
        if on[3] {
            self.table(s, Rect::new(lw, y, s.w - lw, h), false);
        } else if lw == 0 && !(on[0] && !cpu.is_empty()) {
            s.text(2, 2, "All boxes are off: keys 1 to 5 and d bring them back", t.dim, false);
        }
    }

    /// A bar for every core.
    fn meters(&self, s: &mut Screen, r: Rect) {
        let t = self.theme;
        let c = t.dev[0];
        s.border(r, mix(t.bg, c, 0.6));
        s.text(r.x + 2, r.y, " Cores ", mix(t.fg, t.dim, 0.6), false);
        let (rows, n) = (r.h - 2, self.sys.loads.len() as i32);
        // Too many cores for the box: then as many as fit.
        let cols = ((n + rows - 1) / rows).clamp(1, ((r.w - 2) / 12).max(1));
        let cw = (r.w - 2) / cols;
        for (i, v) in self.sys.loads.iter().enumerate().take((cols * rows) as usize) {
            let (x, y) = (r.x + 2 + i as i32 / rows * cw, r.y + 1 + i as i32 % rows);
            s.text(x, y, &format!("{i:>2}"), t.dim, false);
            let len = cw - 10;
            let (c, busy) = core_color(*v, &t);
            for k in 0..len {
                let full = (k as f64) < v * len as f64;
                let on = mix(c, t.fg, k as f32 / len as f32 * 0.4);
                s.text(x + 3 + k, y, "■", if full { on } else { t.sel }, false);
            }
            let number = if v.is_nan() { "    …".into() } else { format!("{:>4.0}%", v * 100.0) };
            s.text(x + 3 + len, y, &number, if busy { c } else { t.fg }, busy);
        }
    }

    fn page(&mut self, s: &mut Screen, side: i32) {
        let t = self.theme;
        let Some(d) = self.current().map(|i| &self.sys.devices[i]) else {
            s.text(side + 2, 2, "All devices are hidden: Esc opens settings", t.dim, false);
            return;
        };
        let (x, w) = (side + 1, s.w - side - 2);
        let c = t.dev[d.kind as usize];
        let wide = self.set.info && w >= 88;
        let gw = if wide { w - 38 } else { w };
        let title = d.title.split(" (").next().unwrap_or("");
        s.text(x, 2, title, t.fg, true);
        let model = fit(&d.model, (gw - width(title) as i32 - 2).max(0) as usize);
        s.text(x + gw - width(&model) as i32, 2, &model, t.fg, true);
        let below = if self.set.info && !wide { ((s.h - 14) / 2).clamp(0, 3) * 2 } else { 0 };
        let (y, h) = (3, s.h - 1 - 3 - below);
        if self.set.cores && d.kind == Kind::Cpu {
            let mut span = String::new();
            let n = self.sys.cores.len() as i32;
            let cols = (1..=n).find(|c| (n + c - 1) / c * 4 < h).unwrap_or(n).max((gw / 34).min(n)).max(1);
            let (cw, ch) = ((gw / cols).max(4), ((h - 1) / ((n + cols - 1) / cols)).max(3));
            for (k, g) in self.sys.cores.iter().enumerate() {
                let r = Rect::new(x + k as i32 % cols * cw, y + 1 + k as i32 / cols * ch, cw, ch);
                span = self.plot(s, r.inner(), g, c, t.bg, false).span;
                s.border(r, mix(t.bg, c, 0.7));
                s.text(r.x + 2, r.y, &format!(" {k} "), t.dim, false);
            }
            s.text(x, y, &format!("Utilization per core over {span}"), t.dim, false);
        } else {
            let n = if h < 15 { 1 } else { d.graphs.len() as i32 };
            let first = if n == 1 { h } else { h * 2 / 3 };
            let mut y = y;
            for (k, g) in d.graphs.iter().take(n as usize).enumerate() {
                let h = if k == 0 { first } else { h - first };
                self.titled(s, Rect::new(x, y, gw, h), g, c);
                y += h;
            }
        }
        if wide {
            details(s, d, &t, Rect::new(x + gw + 2, 4, 36, s.h - 6), Some(3));
        } else if below > 0 {
            details(s, d, &t, Rect::new(x, s.h - 1 - below, w, below), None);
        }
    }

    /// Process list in `a`. `airy` leaves empty lines around the header.
    fn table(&mut self, s: &mut Screen, a: Rect, airy: bool) {
        let t = self.theme;
        let right = a.x + a.w;
        let title = if self.tree { "Processes" } else { "Apps" };
        let x = s.text(a.x + 2, a.y, title, t.fg, true);
        if self.paused {
            let key = if self.ctrl_works { "Ctrl" } else { "u" };
            s.text(x + 1, a.y, &fit(&format!("frozen, {key} resumes"), (a.w - 42).max(6) as usize), t.accent, true);
        }
        let sw = (a.w - 22).clamp(10, 30);
        let r = Rect::new(right - sw - 2, a.y, sw, 1);
        s.fill(r, t.sel);
        let (q, c) = match (&self.query[..], self.typing) {
            ("", false) => ("Filter".to_string(), t.dim),
            (q, true) => (format!("{q}█"), t.fg),
            (q, _) => (q.to_string(), t.fg),
        };
        let skip = width(&q).saturating_sub(sw as usize - 4);
        s.text(r.x + 1, a.y, &format!("/ {}", q.chars().skip(skip).collect::<String>()), c, false);
        self.hits.push((r, Hit::Search));

        let mut cols: Vec<usize> = (0..COLS.len()).filter(|i| self.sortable(*i)).collect();
        for d in DROP {
            // Names need room too.
            if cols.iter().map(|i| COLS[*i].1).sum::<i32>() + 20 > a.w {
                cols.retain(|i| *i != d);
            }
        }
        let mut xs = [0; 6];
        let mut name_w = right - 1;
        for &i in cols[1..].iter().rev() {
            name_w -= COLS[i].1;
            xs[i] = name_w;
        }
        let head = a.y + 1 + airy as i32;
        for &i in &cols {
            let mark = if i != self.sort { "" } else if self.reverse != (i < 2) { " ▴" } else { " ▾" };
            let l = format!("{}{mark}", COLS[i].0);
            let x = if i == 0 { a.x + 4 } else { xs[i] + COLS[i].1 - 1 - width(&l) as i32 };
            s.text(x, head, &l, if i == self.sort { t.fg } else { t.dim }, i == self.sort);
            let r = if i == 0 { Rect::new(a.x + 1, head, name_w - a.x - 1, 1) } else { Rect::new(xs[i], head, COLS[i].1, 1) };
            self.hits.push((r, Hit::Sort(i)));
        }

        let first = head + 1;
        let n = (a.y + a.h - first).max(1) as usize;
        let sel = self.index();
        self.fits = n;
        if let Some(i) = sel.filter(|_| self.follow) {
            // Keeps the section header above the first row visible.
            let low = if i == 1 { 0 } else { i };
            self.top = self.top.clamp((i + 1).saturating_sub(n), low.max((i + 1).saturating_sub(n)));
        }
        self.top = self.top.min(self.rows.len().saturating_sub(n));
        if self.rows.is_empty() {
            s.text(a.x + 4, first, if self.query.is_empty() { "Reading processes…" } else { "Nothing found" }, t.dim, false);
        }
        let total = self.sys.mem_total.max(1.0);
        let scale = if self.set.per_core { self.sys.ncpu as f32 } else { 1.0 };
        for (i, r) in self.rows.iter().enumerate().skip(self.top).take(n) {
            let y = first + (i - self.top) as i32;
            if let Key::Header(_) = r.key {
                s.text(a.x + 2, y, &r.name, t.accent, true);
                continue;
            }
            let bg = if sel == Some(i) { t.sel } else { t.bg };
            let line = Rect::new(a.x + 1, y, a.w - 2, 1);
            s.fill(line, bg);
            self.hits.push((line, Hit::Row(i)));
            let indent = a.x + 2 + (r.depth as i32 * 2).min((name_w - a.x) / 2);
            let mark = if r.count < 2 { if self.tree && r.depth > 0 { "└" } else { "" } } else if r.open { "▾" } else { "▸" };
            s.text(indent, y, mark, t.dim, false);
            let name = if r.count > 1 && !self.tree { format!("{} ({})", r.name, r.count) } else { r.name.clone() };
            let head = matches!(r.key, Key::Group(true, _));
            let fg = if r.depth > 0 && !self.tree { mix(t.fg, t.dim, 0.5) } else { t.fg };
            s.text(indent + 2, y, &fit(&name, (name_w - indent - 2).max(0) as usize), fg, head);
            let near = if r.exact { "" } else { "~" };
            let v = [
                (r.pid.map_or(String::new(), |p| p.to_string()), 0.0, 0),
                (format!("{:.1}%", r.cpu * scale * 100.0), r.cpu as f64 * 8.0, 0),
                (if self.set.mem_percent { format!("{near}{:.1}%", r.mem / total * 100.0) } else { format!("{near}{}", bytes(r.mem)) }, r.mem / total * 6.0, 1),
                (if r.disk < 1.0 { "0".into() } else { bytes(r.disk) + "/s" }, r.disk / 5e7, 2),
                (format!("{:.0}%", r.gpu * 100.0), r.gpu as f64 * 3.0, 6),
            ];
            for (k, (text, heat, c)) in v.into_iter().enumerate().filter(|(k, _)| cols.contains(&(k + 1))) {
                let (x, cw) = (xs[k + 1], COLS[k + 1].1);
                if heat > 0.02 {
                    s.fill(Rect::new(x, y, cw, 1), mix(bg, t.dev[c], heat.min(0.6) as f32));
                }
                let zero = k == 0 || matches!(text.as_str(), "0" | "0%" | "0.0%" | "0 B");
                s.text(x + cw - 1 - width(&text) as i32, y, &text, if zero { t.dim } else { t.fg }, false);
            }
        }
        if self.rows.len() > n {
            let len = (n * n / self.rows.len()).max(1);
            let at = (n - len) * self.top / (self.rows.len() - n);
            for y in 0..len {
                s.text(right - 1, first + (at + y) as i32, "▐", t.dim, false);
            }
        }
    }

    fn footer(&mut self, s: &mut Screen) {
        let t = self.theme;
        let y = s.h - 1;
        s.fill(Rect::new(0, y, s.w, 1), t.side);
        let ms = format!("{} ms", self.set.interval);
        s.text(s.w - 1 - width(&ms) as i32, y, &ms, t.dim, false);
        let end = s.w - width(&ms) as i32 - 2;
        if let Some((m, _)) = &self.msg {
            s.text(1, y, &fit(m, end as usize - 1), t.fg, false);
            return;
        }
        let freeze = if self.ctrl_works { "Ctrl" } else { "u" };
        let keys: &[(&str, &str)] = if self.dialog.is_some() {
            &[("←→", "Choose"), ("Enter", "Confirm"), ("Esc", "Cancel")]
        } else if self.menu.is_some() {
            &[("Tab", "Page"), ("↑↓", "Item"), ("←→ Space", "Change"), ("Esc", "Close")]
        } else if self.help || self.info.is_some() {
            &[("Esc", "Close")]
        } else if self.typing {
            &[("Enter", "Keep filter"), ("Esc", "Clear")]
        } else if self.tab == PERFORMANCE {
            &[("Tab", "Apps"), ("↑↓", "Device"), ("c", "Cores"), ("v", "Panel"), ("i", "Info"), ("+-", "Speed"),
                ("Esc", "Settings"), ("h", "Help"), ("q", "Quit")]
        } else if self.tab == OVERVIEW {
            &[(freeze, "Freeze"), ("p", "Layout"), ("1-5 d", "Boxes"), ("f", "Filter"), ("e", if self.tree { "Apps" } else { "Tree" }),
                ("t", "End"), ("k", "Kill"), ("Esc", "Settings"), ("h", "Help"), ("+-", "Speed"), ("q", "Quit")]
        } else {
            &[("Tab", "Overview"), (freeze, "Freeze"), ("f", "Filter"), ("e", if self.tree { "Apps" } else { "Tree" }), ("t", "End"),
                ("k", "Kill"), ("←→", "Sort"), ("Esc", "Settings"), ("h", "Help"), ("q", "Quit")]
        };
        let mut x = 1;
        for (k, l) in keys {
            if x + (width(k) + width(l)) as i32 + 1 > end {
                break;
            }
            x = s.text(x, y, k, t.fg, true) + 1;
            x = s.text(x, y, l, t.dim, false) + 2;
        }
    }

    fn overlay(&mut self, s: &mut Screen) {
        let t = self.theme;
        let window = |s: &mut Screen, w: i32, h: i32, hits: &mut Vec<(Rect, Hit)>| {
            let w = w.min(s.w - 2);
            let r = Rect::new((s.w - w) / 2, (s.h - h) / 2, w, h);
            s.fill(r, t.side);
            s.border(r, t.accent);
            hits.push((r, Hit::Nothing));
            r
        };
        if let Some(d) = &self.dialog {
            let r = window(s, 48, 8, &mut self.hits);
            let mut mid = |y: i32, l: &str, c: u32, b: bool| {
                let l = fit(l, r.w as usize - 4);
                s.text(r.x + (r.w - width(&l) as i32) / 2, r.y + y, &l, c, b);
            };
            mid(2, &format!("End “{}”?", fit(&d.name, 30)), t.fg, true);
            let n = d.targets.len();
            let many = if n == 1 { "1 process".into() } else { format!("{n} processes") };
            mid(3, &format!("{many}. Unsaved data may be lost."), t.dim, false);
            let names = ["  End  ", " Force stop ", " Cancel "];
            let mut x = r.x + (r.w - 31) / 2;
            for (i, l) in names.iter().enumerate() {
                let b = Rect::new(x, r.y + 5, width(l) as i32, 1);
                s.fill(b, if i != d.button { t.sel } else if i < 2 { t.danger } else { t.accent });
                s.text(x, b.y, l, t.fg, i == d.button);
                self.hits.push((b, Hit::Button(i)));
                x += b.w + 2;
            }
        } else if let Some(m) = self.menu {
            // The same height for all pages, so that the window does not jump.
            let tallest = (0..PAGES.len()).map(|p| self.items(p).len()).max().unwrap_or(0);
            let rows = tallest.min((s.h - 7).max(1) as usize);
            let r = window(s, 54, rows as i32 + 5, &mut self.hits);
            let gap = (r.w - 2 - PAGES.iter().map(|p| width(p) as i32 + 2).sum::<i32>()) / (PAGES.len() as i32 + 1);
            let mut x = r.x + 1 + gap;
            for (i, p) in PAGES.iter().enumerate() {
                let b = Rect::new(x, r.y + 1, width(p) as i32 + 2, 1);
                if i == self.page {
                    s.fill(b, t.accent);
                }
                s.text(x + 1, b.y, p, if i == self.page { t.side } else { t.dim }, i == self.page);
                self.hits.push((b, Hit::Page(i)));
                x += b.w + gap;
            }
            let items = self.items(self.page);
            let m = m.min(items.len() - 1);
            let from = (m + 2).saturating_sub(rows).min(items.len().saturating_sub(rows));
            for (k, (i, item)) in items.iter().enumerate().skip(from).take(rows).enumerate() {
                let b = Rect::new(r.x + 1, r.y + 3 + k as i32, r.w - 2, 1);
                let (l, v, off) = self.describe(*item);
                if let Item::Heading(l) = item {
                    s.text(b.x + 2, b.y, l, t.accent, true);
                    continue;
                }
                if i == m {
                    s.fill(b, t.sel);
                }
                let l = fit(&l, b.w as usize - 22);
                s.text(b.x + 2, b.y, &l, if off { t.dim } else { t.fg }, i == m);
                let v = if *item == Item::Matugen { "Enter ↵".into() } else { format!("‹ {v} ›") };
                s.text(b.x + b.w - 2 - width(&v) as i32, b.y, &v, t.dim, false);
                self.hits.push((b, Hit::Setting(i)));
            }
        } else if self.help || self.info.is_some() {
            let help = HELP.map(|(k, v)| (k, v.to_string()));
            let (title, lines) = match &self.info {
                Some((n, l)) => (n.as_str(), &l[..]),
                None => ("Keys", &help[..]),
            };
            let two = lines.len() as i32 + 4 > s.h - 2 && s.w >= 100;
            let rows = if two { lines.len().div_ceil(2) } else { lines.len() }.min((s.h - 6).max(1) as usize);
            let r = window(s, if two { 134 } else { 70 }, rows as i32 + 4, &mut self.hits);
            s.text(r.x + 3, r.y + 1, &fit(title, r.w as usize - 6), t.fg, true);
            let cw = if two { (r.w - 4) / 2 } else { r.w - 4 };
            for (i, (k, v)) in lines.iter().enumerate().take(rows * (1 + two as usize)) {
                let (x, y) = (r.x + 3 + (i / rows) as i32 * cw, r.y + 3 + (i % rows) as i32);
                s.text(x, y, k, t.accent, false);
                s.text(x + 20, y, &fit(v, (cw - 22).max(0) as usize), t.fg, false);
            }
        }
    }
}

/// Colour of a core's whole bar, and whether the core is busy enough to stand out.
fn core_color(load: f64, t: &Theme) -> (u32, bool) {
    match load {
        0.9.. => (t.hot, true),
        0.7.. => (t.warn, true),
        _ => (t.dev[0], false),
    }
}

const LAYOUT_NAMES: [&str; 3] = ["All at once", "Processes right", "Processes below"];

fn latin(c: char) -> char {
    const RU: &str = "йцукенгшщзхъфывапролджэячсмитьбю";
    const EN: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.";
    let low = c.to_lowercase().next().unwrap_or(c);
    let Some(l) = RU.chars().position(|r| r == low).and_then(|i| EN.chars().nth(i)) else { return c };
    if low == c { l } else { l.to_ascii_uppercase() }
}

/// Numbers of a device. `gap`: line step of the big ones when the small ones follow below.
fn details(s: &mut Screen, d: &Device, t: &Theme, r: Rect, gap: Option<i32>) {
    let step = gap.unwrap_or(if r.h >= 9 { 3 } else { 2 });
    let (mut x, mut y) = (r.x, r.y);
    for (l, v) in &d.big {
        let w = (width(l).max(width(v)) + 2) as i32;
        if x > r.x && x + w - 2 > r.x + r.w {
            (x, y) = (r.x, y + step);
        }
        if y + 2 > r.y + r.h {
            return;
        }
        s.text(x, y, l, t.dim, false);
        s.text(x, y + 1, &fit(v, r.w as usize), t.fg, true);
        x += w;
    }
    if gap.is_none() {
        return;
    }
    y += 4;
    for (l, v) in &d.small {
        if y >= r.y + r.h {
            return;
        }
        s.text(r.x, y, &format!("{l}:"), t.dim, false);
        s.text(r.x + 20, y, &fit(v, (r.w - 20) as usize), mix(t.fg, t.dim, 0.3), false);
        y += 1;
    }
}

/// Colour of a graph by height.
#[derive(Clone, Copy)]
struct Shade {
    base: u32,
    warn: u32,
    hot: u32,
    smooth: bool,
}

impl Shade {
    fn flat(c: u32) -> Self {
        Shade { base: c, warn: c, hot: c, smooth: false }
    }
    /// `h`: 0 at the bottom, 1 at the top.
    fn at(&self, h: f32) -> u32 {
        if !self.smooth {
            return if h >= 0.9 { self.hot } else if h >= 0.7 { self.warn } else { self.base };
        }
        if h < 0.65 {
            mix(self.base, self.warn, (h - 0.4) / 0.25)
        } else {
            mix(self.warn, self.hot, (h - 0.65) / 0.25)
        }
    }
}

/// Filled line graph. Braille dots carry the line, cell backgrounds carry the fill.
#[allow(clippy::too_many_arguments)]
fn plot(s: &mut Screen, r: Rect, g: &View, shade: Shade, bg: u32, fg: u32, style: usize, mini: bool) {
    s.fill(r, bg);
    if r.w < 1 || r.h < 1 {
        return;
    }
    let (gx, gy) = ((r.w / 10).max(6), (r.h / 8).max(2));
    let (dw, dh) = (r.w * 2, r.h * 4);
    let mut busy = vec![0u8; (r.w * r.h) as usize];
    for (k, data) in g.curves.iter().enumerate() {
        // Height of the curve at a dot column, 0..=1.
        let at = |i: i32| Some((data[i as usize]? / g.max as f32).clamp(0.0, 1.0));
        let mut prev: Option<i32> = None;
        let dots: Vec<Option<(i32, i32, f32)>> = (0..dw)
            .map(|i| {
                let v = at(i)?;
                let y = (v * (dh - 1) as f32).round() as i32;
                let p = prev.replace(y).unwrap_or(y);
                let (lo, hi) = if p < y { (p + 1, y) } else if p > y { (y, p - 1) } else { (y, y) };
                Some((lo, hi, v * r.h as f32))
            })
            .collect();
        for cx in 0..r.w {
            let pair = [dots[2 * cx as usize], dots[2 * cx as usize + 1]];
            // History that starts in the middle of a cell would leave a half-high step there.
            let [Some(a), Some(b)] = pair else { continue };
            let level = (a.2 + b.2) / 2.0;
            for row in 0..r.h {
                let cov = (level - row as f32).clamp(0.0, 1.0);
                let color = shade.at((row as f32 + 0.5) / r.h as f32);
                let Some(c) = s.at(r.x + cx, r.y + r.h - 1 - row) else { continue };
                let b = &mut busy[(row * r.w + cx) as usize];
                if style == 2 && k == 0 {
                    let n = (cov * 8.0).round() as u32;
                    if n > 0 {
                        (c.ch, c.fg) = (char::from_u32(0x2580 + n).unwrap(), mix(bg, color, 0.7));
                    }
                    continue;
                }
                if style == 0 && k == 0 {
                    c.bg = mix(bg, mix(bg, color, 0.42), cov);
                }
                let mut bits = 0u8;
                for (a, p) in pair.iter().enumerate() {
                    let Some((lo, hi, _)) = p else { continue };
                    for d in 0..4 {
                        let lv = row * 4 + 3 - d;
                        if lv <= *hi && (lv >= *lo || style == 1 && k == 0) {
                            bits |= [[1, 2, 4, 64], [8, 16, 32, 128]][a][d as usize];
                        }
                    }
                }
                if bits != 0 {
                    if style == 2 && c.ch != ' ' && *b == 0 {
                        c.bg = mix(bg, color, 0.45);
                    }
                    *b |= bits;
                    c.ch = char::from_u32(0x2800 + *b as u32).unwrap();
                    c.fg = if k > 0 { mix(color, fg, 0.55) }
                        else if style == 1 { mix(bg, color, 0.45 + 0.55 * (row + 1) as f32 / r.h as f32) }
                        else { color };
                }
            }
        }
    }
    if mini {
        return;
    }
    for cy in 0..r.h {
        for cx in 0..r.w {
            let (v, h) = ((cx + 1) % gx == 0, (r.h - cy) % gy == 0);
            if let Some(c) = s.at(r.x + cx, r.y + cy).filter(|c| c.ch == ' ' && (v || h)) {
                c.ch = if v && h { '┼' } else if v { '│' } else { '─' };
                let color = if c.bg == bg { shade.base } else { shade.at((r.h - cy) as f32 / r.h as f32 - 0.5 / r.h as f32) };
                c.fg = mix(c.bg, color, 0.22);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn app() -> App {
        let mut a = App::new(Settings::default());
        a.persist = false;
        a.tick();
        a
    }
    fn dump(a: &mut App, w: i32, h: i32) -> String {
        let mut s = Screen::new(w, h, true);
        a.draw(&mut s);
        s.dump()
    }
    #[test]
    fn draws_at_any_size() {
        let mut a = app();
        for tab in 0..3 {
            a.show_tab(tab);
            a.tick();
            for layout in 0..3 {
                a.set.layout = layout;
                for window in 0..4 {
                    a.set.cores = window == 1;
                    a.menu = (window == 2).then_some(9);
                    a.page = (a.page + 1) % PAGES.len();
                    a.help = window == 3;
                    for (w, h) in [(1, 1), (40, 12), (65, 13), (80, 24), (110, 32), (150, 44), (300, 90)] {
                        a.set.style = (a.set.style + 1) % 3;
                        a.draw(&mut Screen::new(w, h, true));
                    }
                }
            }
        }
    }
    #[test]
    fn any_boxes_draw() {
        let mut a = app();
        for bits in 0..64 {
            a.set.boxes = std::array::from_fn(|i| bits >> i & 1 == 1);
            for (w, h) in [(40, 12), (80, 24), (150, 44)] {
                a.draw(&mut Screen::new(w, h, true));
            }
        }
    }
    #[test]
    fn panel_can_be_hidden() {
        let mut a = app();
        a.show_tab(PERFORMANCE);
        assert!(dump(&mut a, 120, 40).contains("Devices"));
        a.event(Event::Char('v'));
        assert!(!dump(&mut a, 120, 40).contains("Devices"));
        let r = a.hits.iter().find(|h| matches!(h.1, Hit::Sidebar)).unwrap().0;
        a.event(Event::Click(r.x, r.y));
        assert!(a.set.sidebar);
    }
    #[test]
    fn devices_can_be_hidden_from_overview_only() {
        let mut a = app();
        let i = a.sys.devices.iter().position(|d| d.key == "mem").unwrap();
        a.dev = "mem".into();
        a.change(Item::Device(i), 1);
        for layout in 0..3 {
            a.set.layout = layout;
            assert!(!a.shown().contains(&i) && a.current() != Some(i));
            assert!(!dump(&mut a, 150, 60).contains("Memory usage"));
        }
        a.show_tab(PERFORMANCE);
        assert_eq!((a.shown().len(), a.current()), (a.sys.devices.len(), Some(i)));
        assert!(dump(&mut a, 120, 60).contains("Memory usage"));
        a.show_tab(OVERVIEW);
        a.change(Item::Device(i), 1);
        assert_eq!(a.current(), Some(i));
    }
    #[test]
    fn unplugged_port_is_hidden_until_asked_for() {
        let mut a = app();
        let Some(i) = a.sys.devices.iter().position(|d| d.kind == Kind::Net) else { return };
        a.sys.devices[i].off = true;
        assert!(!a.shown().contains(&i));
        a.change(Item::Device(i), 1);
        assert!(a.shown().contains(&i));
    }
    #[test]
    fn tabs_never_move() {
        let mut a = app();
        for w in [40, 60, 73, 80, 100, 109, 110, 150] {
            let mut seen = HashSet::new();
            for state in 0..36 {
                a.show_tab(state % 3);
                a.set.layout = state / 3 % 3;
                a.set.sidebar = state / 9 % 2 == 0;
                a.menu = (state >= 18).then_some(0);
                a.draw(&mut Screen::new(w, 40, true));
                let at: Vec<i32> = a.hits.iter().filter(|h| matches!(h.1, Hit::Tab(_))).map(|h| h.0.x).collect();
                let end = a.hits.iter().find(|h| matches!(h.1, Hit::Tab(2))).unwrap().0;
                assert!((at[0] - (w - end.x - end.w)).abs() <= 1, "not centred at {w}");
                let buttons = a.hits.iter().filter(|h| matches!(h.1, Hit::Quit | Hit::Settings | Hit::Info | Hit::Sidebar));
                assert!(buttons.map(|h| h.0.x).min().unwrap() >= end.x + end.w, "buttons over tabs at {w}");
                seen.insert(at);
            }
            assert_eq!(seen.len(), 1);
        }
    }
    #[test]
    fn ctrl_alone_freezes_the_list() {
        let mut a = app();
        let tap = |a: &mut App| [true, false].map(|d| a.event(Event::CtrlKey(d)));
        tap(&mut a);
        assert!(a.paused);
        let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        a.tick();
        assert!(!a.procs.all.contains_key(&(child.id() as i32)), "a frozen list takes nothing new");
        tap(&mut a);
        assert!(!a.paused);
        a.tick();
        assert!(a.procs.all.contains_key(&(child.id() as i32)));
        tap(&mut a);
        child.kill().unwrap();
        child.wait().unwrap();
        a.next_procs = Instant::now();
        a.tick();
        assert!(a.paused && !a.procs.all.contains_key(&(child.id() as i32)), "ended ones leave");
        // Part of a shortcut: not a tap.
        for other in [Event::Ctrl('l'), Event::Modifier, Event::Scroll(0, 0, 1)] {
            a.event(Event::CtrlKey(true));
            a.event(other);
            a.event(Event::CtrlKey(false));
            assert!(a.paused);
        }
        a.show_tab(PERFORMANCE);
        tap(&mut a);
        assert!(a.paused, "nothing to freeze there");
    }
    #[test]
    fn flat_line_has_a_straight_edge() {
        let r = Rect::new(0, 0, 40, 8);
        for style in 0..3 {
            for known in 1..80 {
                let curve = (0..80).map(|i| (i >= 80 - known).then_some(0.46)).collect();
                let v = View { max: 1.0, top: String::new(), span: String::new(), curves: vec![curve] };
                let mut s = Screen::new(40, 8, true);
                plot(&mut s, r, &v, Shade::flat(0x2a7de1), 0, 0xffffff, style, true);
                let column = |s: &mut Screen, x| (0..8).map(|y| *s.at(x, y).unwrap()).map(|c| (c.ch, c.fg, c.bg)).collect::<Vec<_>>();
                let mut kinds: Vec<_> = (0..40).map(|x| column(&mut s, x)).collect();
                kinds.dedup();
                assert!(kinds.len() <= 2, "style {style}, {known} dots: {} kinds of columns", kinds.len());
            }
        }
    }
    #[test]
    fn wheel_moves_the_list() {
        let mut a = app();
        a.show_tab(APPS);
        a.tick();
        a.event(Event::Char('e'));
        let mut s = Screen::new(100, 14, true);
        a.draw(&mut s);
        // Not the real list: a build sandbox has only a few processes.
        a.rows = (1..=60)
            .map(|p| Row {
                key: Key::Pid(p), depth: 0, name: "p".into(), count: 1, open: false, pid: Some(p), cpu: 0.0, mem: 0.0,
                exact: true, disk: 0.0, gpu: 0.0,
            })
            .collect();
        (a.sel, a.top) = (Some(Key::Pid(1)), 0);
        (0..4).for_each(|_| a.event(Event::Down));
        a.draw(&mut s);
        let (sel, top) = (a.sel.clone(), a.top);
        a.event(Event::Scroll(0, 0, 1));
        a.draw(&mut s);
        assert_eq!((a.top, a.sel.clone()), (top + 3, sel.clone()), "the view moves, the selection does not");
        a.event(Event::Scroll(0, 0, 1));
        a.draw(&mut s);
        assert_eq!((a.top, a.index()), (top + 6, Some(top + 6)), "and it is kept on screen");
        (0..5).for_each(|_| a.event(Event::Scroll(0, 0, -1)));
        a.draw(&mut s);
        assert_eq!((a.top, a.index()), (0, Some(a.fits - 1).min(Some(6))));
        (0..999).for_each(|_| a.event(Event::Scroll(0, 0, 1)));
        a.draw(&mut s);
        assert_eq!(a.top, a.rows.len() - a.fits);
        a.event(Event::Home);
        a.draw(&mut s);
        assert_eq!((a.top, a.index()), (0, Some(0)));
    }
    #[test]
    fn settings_pages() {
        let mut a = app();
        a.event(Event::Esc);
        for (i, p) in PAGES.iter().enumerate() {
            assert_eq!(a.page, i);
            assert!(!matches!(a.items(i)[a.menu.unwrap()], Item::Heading(_)));
            // Every line can be reached, and headings are stepped over.
            let mut seen = HashSet::new();
            while seen.insert(a.menu.unwrap()) {
                a.event(Event::Down);
            }
            let real = a.items(i).iter().filter(|i| !matches!(i, Item::Heading(_))).count();
            assert_eq!(seen.len(), real, "{p}");
            a.event(Event::Tab);
        }
        assert_eq!(a.page, 0);
        a.event(Event::BackTab);
        assert_eq!(a.page, 3);
        dump(&mut a, 120, 50);
        let r = a.hits.iter().find(|h| matches!(h.1, Hit::Page(1))).unwrap().0;
        a.event(Event::Click(r.x, r.y));
        assert_eq!(a.page, 1);
        // Reopened where it was left.
        a.event(Event::Esc);
        a.event(Event::Esc);
        assert_eq!(a.page, 1);
    }
    #[test]
    fn columns_can_be_hidden() {
        let mut a = app();
        a.show_tab(APPS);
        a.tick();
        let head = |a: &mut App| dump(a, 120, 40).lines().nth(4).unwrap().to_string();
        assert!(["Name", "PID", "CPU ▾", "Memory", "Disk", "GPU"].iter().all(|c| head(&mut a).contains(c)));
        a.change(Item::Column(4), 1);
        a.change(Item::Column(2), 1);
        let h = head(&mut a);
        assert!(!h.contains("Disk") && !h.contains("CPU") && h.contains("Memory ▾"), "{h}");
        // The sorting keys step over hidden columns.
        a.event(Event::Right);
        assert_eq!(a.sort, 5);
        (1..6).filter(|c| a.set.columns[c - 1]).collect::<Vec<_>>().into_iter().for_each(|c| a.change(Item::Column(c), 1));
        assert_eq!((a.sort, head(&mut a).trim()), (0, "Name ▴"));
        a.event(Event::Left);
        for w in [40, 45, 52, 66, 80] {
            dump(&mut a, w, 20);
        }
    }
    #[test]
    fn tty_theme_uses_the_terminal() {
        let mut a = app();
        a.set.theme = TTY;
        a.load_theme(true);
        assert!(a.ask_colors && a.wants_colors() && a.theme == theme::TTY);
        let mut s = Screen::new(120, 40, true);
        a.draw(&mut s);
        let out = s.diff();
        assert!(!out.contains(";2;"), "only the terminal's own numbers");
        (0..18).for_each(|i| a.event(Event::Color(i, 0x010101 * (i as u32 + 1))));
        assert_eq!((a.theme.accent, a.native), (0x050505, Native::Background(0x121212)));
        a.draw(&mut s);
        assert!(s.diff().contains("\x1b[49m"));
        a.event(Event::Color(4, 0xabcdef));
        assert_eq!(a.theme.accent, 0xabcdef);
        a.truecolor = false;
        a.load_theme(true);
        assert_eq!(a.native, Native::Numbers);
        a.set.theme = 0;
        a.load_theme(true);
        assert_eq!((a.native, a.theme), (Native::No, theme::BLACK));
    }
    #[test]
    fn busy_cores_change_colour() {
        let mut a = app();
        a.sys.loads = vec![0.5, 0.7, 0.95];
        let t = a.theme;
        let mut s = Screen::new(60, 6, true);
        a.meters(&mut s, Rect::new(0, 0, 60, 6));
        for (y, c) in [(1, t.dev[0]), (2, t.warn), (3, t.hot)] {
            assert_eq!(s.at(5, y).unwrap().fg, c);
        }
        // The whole bar, not only its end.
        assert!((5..45).all(|x| s.at(x, 3).unwrap().fg >> 16 > 0xe0));
    }
    #[test]
    fn higher_is_redder() {
        let hot = |c: u32| (c >> 16 & 255) as i32 - (c & 255) as i32;
        let t = theme::BLACK;
        for smooth in [true, false] {
            let sh = Shade { base: t.dev[0], warn: t.warn, hot: t.hot, smooth };
            assert_eq!((sh.at(0.1), sh.at(0.95)), (t.dev[0], t.hot));
            let v = View { max: 1.0, top: String::new(), span: String::new(), curves: vec![vec![Some(1.0); 20]] };
            for style in 0..3 {
                let mut s = Screen::new(10, 20, true);
                plot(&mut s, Rect::new(0, 0, 10, 20), &v, sh, 0, 0xffffff, style, true);
                let of = |c: &crate::term::Cell| if style == 0 { c.bg } else { c.fg };
                let (top, bottom) = (of(s.at(3, 1).unwrap()), of(s.at(3, 18).unwrap()));
                assert!(hot(top) > 60 && hot(bottom) < -40, "style {style}: {top:06x} over {bottom:06x}");
            }
        }
        assert_eq!(Shade::flat(7).at(1.0), 7);
    }
    #[test]
    fn btop_keys() {
        let mut a = app();
        a.event(Event::Char('p'));
        assert_eq!(a.set.layout, 1);
        a.event(Event::Char('З'));
        assert_eq!(a.set.layout, 0);
        a.event(Event::Char('+'));
        assert_eq!(a.set.interval, 200);
        a.event(Event::Char('-'));
        a.event(Event::Char('-'));
        assert_eq!(a.set.interval, 100);
        a.event(Event::Char('4'));
        assert!(!a.listing());
        a.event(Event::Char('4'));
        a.event(Event::Right);
        assert_eq!(a.sort, 3);
        a.event(Event::Char('h'));
        assert!(a.help && dump(&mut a, 150, 44).contains("terminate"));
        a.event(Event::Esc);
        assert!(!a.help && a.menu.is_none());
    }
    #[test]
    fn settings_by_escape() {
        let mut a = app();
        a.event(Event::Esc);
        assert_eq!((a.menu, a.page), (Some(0), 0));
        a.event(Event::Right);
        assert_eq!(a.theme, theme::GREY);
        a.event(Event::Esc);
        assert_eq!(a.menu, None);
    }
    #[test]
    fn search_finds_this_process_and_end_asks_first() {
        let mut a = app();
        a.show_tab(APPS);
        a.tick();
        a.event(Event::Char('e'));
        a.event(Event::Char('/'));
        std::process::id().to_string().chars().for_each(|c| a.event(Event::Char(c)));
        a.event(Event::Enter);
        let me = Key::Pid(std::process::id() as i32);
        assert!(a.rows.iter().any(|r| r.key == me));
        (a.sel, a.touched) = (Some(me), true);
        a.event(Event::Enter);
        assert!(a.info.as_ref().unwrap().1.iter().any(|l| l.0 == "Command"));
        a.event(Event::Esc);
        for (key, button) in [('t', 0), ('k', 1)] {
            a.event(Event::Char(key));
            let d = a.dialog.as_ref().unwrap();
            assert_eq!((d.targets.len(), d.button), (1, button));
            a.event(Event::Esc);
            assert!(a.dialog.is_none());
        }
    }
}
