//! Raw terminal: input parsing, cell buffer, output of changed cells only.
use crate::util::char_width;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, PartialEq)]
pub struct Cell {
    pub ch: char,
    pub fg: u32,
    pub bg: u32,
    pub bold: bool,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w: w.max(0), h: h.max(0) }
    }
    pub fn has(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
    pub fn inner(&self) -> Self {
        Rect::new(self.x + 1, self.y + 1, self.w - 2, self.h - 2)
    }
}

pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = ((a >> s & 255) as f32, (b >> s & 255) as f32);
        ((x + (y - x) * t.clamp(0.0, 1.0)).round() as u32) << s
    };
    ch(16) | ch(8) | ch(0)
}

pub struct Screen {
    pub w: i32,
    pub h: i32,
    cells: Vec<Cell>,
    shown: Vec<Cell>,
    full: bool,
    truecolor: bool,
    /// Colours of the terminal itself: its background, or only its 16 numbers.
    native: Native,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Native {
    #[default]
    No,
    /// This colour is the terminal's own background, printed as such to keep transparency.
    Background(u32),
    /// Every colour becomes one of the 16 or a default.
    Numbers,
}

/// SGR code for a colour of `theme::TTY`: hue picks the number, strength picks normal, bright or none.
fn number(c: u32, fg: bool) -> u32 {
    let ch = [c >> 16 & 255, c >> 8 & 255, c & 255];
    let (hi, lo) = (ch[0].max(ch[1]).max(ch[2]), ch[0].min(ch[1]).min(ch[2]));
    if (hi - lo) * 4 < hi || hi < 0x18 {
        return match (fg, hi) {
            // Barely visible things: black is the background or close to it in most themes.
            (true, ..=0x2f) => 30,
            (true, ..=0x77) => 90,
            (true, ..=0xc7) => 37,
            (true, _) => 39,
            (false, ..=0x17) => 49,
            (false, _) => 100,
        };
    }
    let hue: u32 = (0..3).filter(|i| ch[*i] * 2 >= hi + lo).map(|i| 1 << i).sum();
    match (fg, hi) {
        (true, ..=0x4f) => 30,
        (true, ..=0x8f) => 30 + hue,
        (true, _) => 90 + hue,
        // A faint tint: over a selected row it is still the selection.
        (false, ..=0x47) => if lo >= 0x18 { 100 } else { 49 },
        (false, _) => 40 + hue,
    }
}

/// Placeholder for the second half of a wide character.
const SKIP: char = '\0';

impl Screen {
    pub fn new(w: i32, h: i32, truecolor: bool) -> Self {
        let mut s = Screen { w: 0, h: 0, cells: vec![], shown: vec![], full: true, truecolor, native: Native::No };
        s.resize(w, h);
        s
    }
    pub fn resize(&mut self, w: i32, h: i32) {
        let blank = Cell { ch: ' ', fg: 0, bg: 0, bold: false };
        (self.w, self.h, self.full) = (w, h, true);
        self.cells = vec![blank; (w * h) as usize];
        self.shown = self.cells.clone();
    }
    pub fn set_native(&mut self, n: Native) {
        self.full |= self.native != n;
        self.native = n;
    }
    pub fn redraw(&mut self) {
        self.full = true;
    }
    pub fn at(&mut self, x: i32, y: i32) -> Option<&mut Cell> {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return None;
        }
        self.cells.get_mut((y * self.w + x) as usize)
    }
    pub fn fill(&mut self, r: Rect, bg: u32) {
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                if let Some(c) = self.at(x, y) {
                    *c = Cell { ch: ' ', fg: 0, bg, bold: false };
                }
            }
        }
    }
    /// Writes over the background that is already there. Returns the next x.
    pub fn text(&mut self, mut x: i32, y: i32, s: &str, fg: u32, bold: bool) -> i32 {
        for ch in s.chars() {
            let cw = char_width(ch) as i32;
            if cw == 0 {
                continue;
            }
            let ch = if ch.is_control() { '?' } else { ch };
            let ch = if cw == 2 && x + 1 >= self.w { ' ' } else { ch };
            for i in 0..cw {
                if let Some(c) = self.at(x + i, y) {
                    (c.ch, c.fg, c.bold) = (if i == 0 { ch } else { SKIP }, fg, bold);
                }
            }
            x += cw;
        }
        x
    }
    /// Fades everything drawn so far, so that a window on top stands out.
    pub fn darken(&mut self, by: f32) {
        for c in &mut self.cells {
            (c.fg, c.bg) = (mix(c.fg, 0, by), mix(c.bg, 0, by));
        }
    }
    pub fn border(&mut self, r: Rect, fg: u32) {
        if r.w < 2 || r.h < 2 {
            return;
        }
        let (x1, y1) = (r.x + r.w - 1, r.y + r.h - 1);
        for x in r.x + 1..x1 {
            self.text(x, r.y, "─", fg, false);
            self.text(x, y1, "─", fg, false);
        }
        for y in r.y + 1..y1 {
            self.text(r.x, y, "│", fg, false);
            self.text(x1, y, "│", fg, false);
        }
        for (x, y, c) in [(r.x, r.y, "╭"), (x1, r.y, "╮"), (r.x, y1, "╰"), (x1, y1, "╯")] {
            self.text(x, y, c, fg, false);
        }
    }
    fn color(&self, out: &mut String, c: u32, fg: bool) {
        use std::fmt::Write;
        match self.native {
            Native::Background(own) if !fg && c == own => return out.push_str("\x1b[49m"),
            Native::Numbers => {
                let _ = write!(out, "\x1b[{}m", number(c, fg));
                return;
            }
            _ => {}
        }
        let (r, g, b) = (c >> 16 & 255, c >> 8 & 255, c & 255);
        let base = if fg { 38 } else { 48 };
        if self.truecolor {
            let _ = write!(out, "\x1b[{base};2;{r};{g};{b}m");
        } else {
            let _ = write!(out, "\x1b[{base};5;{}m", to256(r, g, b));
        }
    }
    /// Escape sequences that turn what the terminal shows into the current frame.
    pub fn diff(&mut self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        let (mut pen, mut at): (Option<Cell>, (i32, i32)) = (None, (-1, -1));
        for y in 0..self.h {
            for x in 0..self.w {
                let i = (y * self.w + x) as usize;
                let mut c = self.cells[i];
                // Grey on the grey of a selected row could not be read.
                if self.native == Native::Numbers && number(c.bg, false) == 100 && matches!(number(c.fg, true), 30 | 37 | 90) {
                    c.fg = 0xffffff;
                }
                if !self.full && c == self.shown[i] {
                    continue;
                }
                self.shown[i] = c;
                if c.ch == SKIP {
                    continue;
                }
                if at != (x, y) {
                    let _ = write!(out, "\x1b[{};{}H", y + 1, x + 1);
                }
                if pen.is_none_or(|p| p.bold != c.bold) {
                    out.push_str(if c.bold { "\x1b[1m" } else { "\x1b[22m" });
                }
                if pen.is_none_or(|p| p.fg != c.fg) && c.ch != ' ' || pen.is_none() {
                    self.color(&mut out, c.fg, true);
                    pen = Some(Cell { bg: pen.map_or(!0, |p| p.bg), ..c });
                }
                if pen.is_none_or(|p| p.bg != c.bg) {
                    self.color(&mut out, c.bg, false);
                }
                let fg = if c.ch == ' ' { pen.map_or(c.fg, |p| p.fg) } else { c.fg };
                pen = Some(Cell { fg, ..c });
                out.push(c.ch);
                at = (x + char_width(c.ch) as i32, y);
            }
        }
        self.full = false;
        if !out.is_empty() {
            out.insert_str(0, "\x1b[?2026h");
            out.push_str("\x1b[?2026l");
        }
        out
    }
    #[cfg(test)]
    pub fn dump(&self) -> String {
        self.cells
            .chunks(self.w as usize)
            .map(|r| r.iter().filter(|c| c.ch != SKIP).map(|c| c.ch).collect::<String>() + "\n")
            .collect()
    }
}

fn to256(r: u32, g: u32, b: u32) -> u32 {
    let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
    if hi - lo < 12 {
        return if hi < 8 { 16 } else if lo > 246 { 231 } else { 232 + ((hi + lo) / 2).saturating_sub(8) * 23 / 238 };
    }
    let q = |v: u32| if v < 48 { 0 } else if v < 115 { 1 } else { (v - 35) / 40 };
    16 + 36 * q(r) + 6 * q(g) + q(b)
}

#[cfg(test)]
mod to256_tests {
    #[test]
    fn every_colour_fits() {
        for r in 0..=255 {
            for g in 0..=255 {
                for b in 0..=255 {
                    assert!((16..=255).contains(&super::to256(r, g, b)));
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Event {
    Char(char),
    Ctrl(char),
    /// Ctrl by itself going down or up, from terminals with the kitty keyboard protocol.
    CtrlKey(bool),
    /// Another modifier: only tells that Ctrl was not pressed alone.
    Modifier,
    /// Answer to `ask_colors`: 0 to 15, `FG` or `BG`.
    Color(u8, u32),
    /// Everything asked by `ask_colors` has been answered or ignored.
    Answered,
    /// The terminal reports bare modifier keys.
    Keys(bool),
    Enter,
    Esc,
    Tab,
    BackTab,
    F(u8),
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Click(i32, i32),
    Scroll(i32, i32, i32),
}

pub fn parse(buf: &[u8]) -> Vec<Event> {
    let mut ev = vec![];
    let mut i = 0;
    while i < buf.len() {
        let b = buf[i];
        if b == 0x1b && buf.get(i + 1) == Some(&b']') {
            let end = (i + 2..buf.len()).find(|j| matches!(buf[*j], 7 | 0x1b)).unwrap_or(buf.len());
            ev.extend(color(&String::from_utf8_lossy(&buf[i + 2..end])));
            i = end + if buf.get(end) == Some(&0x1b) { 2 } else { 1 };
            continue;
        }
        if b == 0x1b && i + 1 < buf.len() && (buf[i + 1] == b'[' || buf[i + 1] == b'O') {
            let start = i + 2;
            let mut j = start;
            while j < buf.len() && !(0x40..=0x7e).contains(&buf[j]) {
                j += 1;
            }
            if j >= buf.len() {
                break;
            }
            let args = std::str::from_utf8(&buf[start..j]).unwrap_or("");
            i = j + 1;
            if buf[j] == b'u' {
                ev.extend(kitty(args));
                continue;
            }
            // Arrows and the like: `1;modifiers:event`, event 3 is a release.
            if args.split(';').nth(1).is_some_and(|m| m.ends_with(":3")) {
                continue;
            }
            match buf[j] {
                b'A' => ev.push(Event::Up),
                b'B' => ev.push(Event::Down),
                b'C' => ev.push(Event::Right),
                b'D' => ev.push(Event::Left),
                b'c' if args.starts_with('?') => ev.push(Event::Answered),
                b'Z' => ev.push(Event::BackTab),
                b'P' => ev.push(Event::F(1)),
                b'Q' => ev.push(Event::F(2)),
                b'H' => ev.push(Event::Home),
                b'F' => ev.push(Event::End),
                b'~' => match args.split(';').next() {
                    Some("3") => ev.push(Event::Delete),
                    Some("11") => ev.push(Event::F(1)),
                    Some("12") => ev.push(Event::F(2)),
                    Some("5") => ev.push(Event::PageUp),
                    Some("6") => ev.push(Event::PageDown),
                    Some("1" | "7") => ev.push(Event::Home),
                    Some("4" | "8") => ev.push(Event::End),
                    _ => {}
                },
                k @ (b'M' | b'm') if args.starts_with('<') => {
                    let n: Vec<i32> = args[1..].split(';').filter_map(|v| v.parse().ok()).collect();
                    if let ([btn, x, y], b'M') = (&n[..], k) {
                        match btn & !28 {
                            0 => ev.push(Event::Click(x - 1, y - 1)),
                            64 => ev.push(Event::Scroll(x - 1, y - 1, -1)),
                            65 => ev.push(Event::Scroll(x - 1, y - 1, 1)),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        i += 1;
        match b {
            0x1b => ev.push(Event::Esc),
            b'\r' | b'\n' => ev.push(Event::Enter),
            b'\t' => ev.push(Event::Tab),
            0x7f | 8 => ev.push(Event::Backspace),
            1..=26 => ev.push(Event::Ctrl((b - 1 + b'a') as char)),
            0x20..=0x7e => ev.push(Event::Char(b as char)),
            0xc0..=0xf7 => {
                let n = if b >= 0xf0 { 4 } else if b >= 0xe0 { 3 } else { 2 };
                let end = (i - 1 + n).min(buf.len());
                if let Some(c) = std::str::from_utf8(&buf[i - 1..end]).ok().and_then(|s| s.chars().next()) {
                    ev.push(Event::Char(c));
                    i = end;
                }
            }
            _ => {}
        }
    }
    ev
}

pub const FG: u8 = 16;
pub const BG: u8 = 17;

/// Asks for the 16 colours, text and background. Terminals that do not know this stay silent.
pub fn ask_colors() {
    let mut q: String = (0..16).map(|i| format!("\x1b]4;{i};?\x1b\\")).collect();
    // The last one is "what are you": its answer means that no more colours will come.
    q.push_str("\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b[c");
    write_all(&q);
}

/// `4;N;rgb:RRRR/GGGG/BBBB`, `10;rgb:...` or `11;rgb:...`
fn color(s: &str) -> Option<Event> {
    let (head, spec) = s.rsplit_once(';')?;
    let id = match head {
        "10" => FG,
        "11" => BG,
        _ => head.strip_prefix("4;")?.parse().ok().filter(|n| *n < 16)?,
    };
    let spec = spec.strip_prefix("rgb:").or_else(|| spec.strip_prefix("rgba:"))?;
    let mut rgb = 0;
    let mut parts = spec.split('/');
    for _ in 0..3 {
        let p = parts.next()?;
        let max = (1u32 << (4 * u32::try_from(p.len()).ok().filter(|n| (1..=4).contains(n))?)) - 1;
        rgb = rgb << 8 | (u32::from_str_radix(p, 16).ok()? * 255 + max / 2) / max;
    }
    Some(Event::Color(id, rgb))
}

/// The buffer ends inside an escape sequence.
fn unfinished(buf: &[u8]) -> bool {
    let Some(i) = buf.iter().rposition(|b| *b == 0x1b) else { return false };
    match &buf[i + 1..] {
        // The end mark of an answer, or the Esc key.
        [] => true,
        [b'\\', ..] => false,
        [b'[' | b'O', rest @ ..] => !rest.iter().any(|b| (0x40..=0x7e).contains(b)),
        [b']', rest @ ..] => !rest.contains(&7),
        _ => false,
    }
}

/// `code:shifted:base;modifiers:event;text`
fn kitty(args: &str) -> Option<Event> {
    if let Some(flags) = args.strip_prefix('?') {
        return Some(Event::Keys(flags.parse::<u32>().ok()? & 10 == 10));
    }
    let mut parts = args.split(';');
    let mut codes = parts.next()?.split(':').map(|v| v.parse::<u32>().ok());
    let (code, shifted) = (codes.next()??, codes.next().flatten());
    let mut mods = parts.next().unwrap_or("1").split(':').map(|v| v.parse::<u32>().unwrap_or(1));
    let (mods, event) = (mods.next().unwrap_or(1).saturating_sub(1), mods.next().unwrap_or(1));
    let text = parts.next().and_then(|t| char::from_u32(t.split(':').next()?.parse().ok()?));
    if matches!(code, 57442 | 57448) {
        return (event != 2).then_some(Event::CtrlKey(event == 1));
    }
    if event == 3 {
        return None;
    }
    let (shift, alt, ctrl) = (mods & 1 != 0, mods & 2 != 0, mods & 4 != 0);
    Some(match code {
        27 => Event::Esc,
        13 | 57414 => Event::Enter,
        9 if shift => Event::BackTab,
        9 => Event::Tab,
        8 | 127 => Event::Backspace,
        57417 => Event::Left,
        57418 => Event::Right,
        57419 => Event::Up,
        57420 => Event::Down,
        57421 => Event::PageUp,
        57422 => Event::PageDown,
        57423 => Event::Home,
        57424 => Event::End,
        57426 => Event::Delete,
        57358..=57360 | 57441..=57454 => Event::Modifier,
        _ if ctrl => Event::Ctrl(char::from_u32(code)?),
        _ if alt || mods & 56 != 0 => Event::Modifier,
        _ => {
            let plain = char::from_u32(code).filter(|_| !(57344..=63743).contains(&code));
            let upper = || plain?.to_uppercase().next();
            let c = text.or(if shift { shifted.and_then(char::from_u32).or_else(upper) } else { plain })?;
            if c.is_control() { return None } else { Event::Char(c) }
        }
    })
}

pub static QUIT: AtomicBool = AtomicBool::new(false);
static mut SAVED: Option<libc::termios> = None;

extern "C" fn on_signal(sig: i32) {
    if sig != libc::SIGWINCH {
        QUIT.store(true, Ordering::Relaxed);
    }
}

pub fn write_all(s: &str) {
    let mut b = s.as_bytes();
    while !b.is_empty() {
        let n = unsafe { libc::write(1, b.as_ptr().cast(), b.len()) };
        if n < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return;
        }
        b = &b[n.max(0) as usize..];
    }
}

pub fn enter() -> bool {
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::isatty(1) == 0 || libc::tcgetattr(0, &mut t) != 0 {
            return false;
        }
        SAVED = Some(t);
        libc::cfmakeraw(&mut t);
        libc::tcsetattr(0, libc::TCSAFLUSH, &t);
        // No SA_RESTART: a signal has to interrupt poll().
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_signal as extern "C" fn(i32) as usize;
        for s in [libc::SIGWINCH, libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
            libc::sigaction(s, &sa, std::ptr::null_mut());
        }
    }
    write_all("\x1b[?1049h\x1b[?25l\x1b[?7l\x1b[?1000h\x1b[?1006h\x1b]2;potop\x07\x1b[>31u\x1b[?u");
    true
}

pub fn leave() {
    write_all("\x1b[<u\x1b[?1006l\x1b[?1000l\x1b[?7h\x1b[0m\x1b[?25h\x1b[?1049l");
    unsafe {
        if let Some(t) = *std::ptr::addr_of!(SAVED) {
            libc::tcsetattr(0, libc::TCSAFLUSH, &t);
        }
    }
}

/// Ctrl+Z: gives the terminal back to the shell until `fg`.
pub fn suspend() {
    leave();
    unsafe { libc::raise(libc::SIGSTOP) };
    enter();
}

pub fn size() -> (i32, i32) {
    unsafe {
        let mut w: libc::winsize = std::mem::zeroed();
        if libc::ioctl(1, libc::TIOCGWINSZ, &mut w) != 0 || w.ws_col == 0 {
            return (80, 24);
        }
        (w.ws_col as i32, w.ws_row as i32)
    }
}

/// Waits for input. `None` means the terminal is gone.
pub fn wait(ms: i32) -> Option<Vec<Event>> {
    let mut p = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    let n = unsafe { libc::poll(&mut p, 1, ms) };
    if n <= 0 {
        return Some(vec![]);
    }
    let mut all = vec![];
    loop {
        let mut buf = [0u8; 1024];
        let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            return None;
        }
        all.extend_from_slice(&buf[..n as usize]);
        // Half an answer must not be taken for keys. The rest is on its way; the Esc key is followed by nothing.
        if !unfinished(&all) || all.len() > 65536 || unsafe { libc::poll(&mut p, 1, 20) } <= 0 {
            return Some(parse(&all));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn input() {
        assert_eq!(parse(b"\x1b"), [Event::Esc]);
        assert_eq!(parse(b"\x1b[A\x1bOBq"), [Event::Up, Event::Down, Event::Char('q')]);
        assert_eq!(parse(b"\x1b[<0;5;3M\x1b[<0;5;3m"), [Event::Click(4, 2)]);
        assert_eq!(parse(b"\x1bOP\x1b[12~\x1b[Z"), [Event::F(1), Event::F(2), Event::BackTab]);
        assert_eq!(parse(b"\x1b[<65;1;1M"), [Event::Scroll(0, 0, 1)]);
        assert_eq!(parse("я".as_bytes()), [Event::Char('я')]);
        assert_eq!(parse(b"\x1b[3~\x03"), [Event::Delete, Event::Ctrl('c')]);
    }
    #[test]
    fn colour_answers() {
        let all = b"\x1b]4;1;rgb:d0d0/3535/2d2d\x1b\\\x1b]11;rgb:07/15/12\x07q\x1b]10;rgb:f/f/f\x1b\\";
        let ev = [Event::Color(1, 0xd0352d), Event::Color(BG, 0x071512), Event::Char('q'), Event::Color(FG, 0xffffff)];
        assert_eq!(parse(all), ev);
        assert_eq!(parse(b"\x1b]4;99;rgb:0/0/0\x07\x1b]52;c;abcd\x07"), []);
        for cut in 1..27 {
            assert_eq!(unfinished(&all[..cut]), cut < 26, "{cut}");
        }
        assert_eq!(parse(b"\x1b[?62;4c"), [Event::Answered]);
        assert!(unfinished(b"\x1b[<0;1") && !unfinished(b"\x1b[A") && !unfinished(b"abc"));
    }
    #[test]
    fn numbered_colours() {
        let t = crate::theme::TTY;
        let of = |c, fg| number(c, fg);
        assert_eq!((of(t.bg, false), of(t.side, false), of(t.sel, false)), (49, 49, 100));
        assert_eq!((of(t.fg, true), of(t.dim, true), of(t.side, true)), (39, 37, 30));
        assert_eq!(t.dev.map(|c| of(c, true)), [94, 96, 92, 95, 93, 92, 91]);
        // Fill of a graph and its grid.
        assert_eq!(t.dev.map(|c| of(mix(t.bg, c, 0.42), false)), [44, 46, 42, 45, 43, 42, 41]);
        assert!(t.dev.iter().all(|c| of(mix(t.bg, *c, 0.22), true) == 30));
        // A faint tint is nothing on the background and stays the selection on a selected row.
        assert!(t.dev.iter().all(|c| of(mix(t.bg, *c, 0.15), false) == 49 && of(mix(t.sel, *c, 0.1), false) == 100));
        assert_eq!((of(t.danger, false), of(t.accent, false)), (41, 44));
        let mut s = Screen::new(3, 1, true);
        s.set_native(Native::Background(0x071512));
        s.fill(Rect::new(0, 0, 3, 1), 0x071512);
        assert!(s.diff().contains("\x1b[49m"));
        s.set_native(Native::Numbers);
        assert!(!s.diff().contains(";2;"));
    }
    #[test]
    fn kitty_keys() {
        let k = |s: &str| parse(format!("\x1b[{s}").as_bytes());
        assert_eq!(k("57442;5:1u"), [Event::CtrlKey(true)]);
        assert_eq!(k("57442;5:2u"), []);
        assert_eq!(k("57442;1:3u"), [Event::CtrlKey(false)]);
        assert_eq!(k("99;5u"), [Event::Ctrl('c')]);
        assert_eq!(k("1089::99;5u"), [Event::Ctrl('с')]);
        assert_eq!(k("112;;112u"), [Event::Char('p')]);
        assert_eq!(k("112:80;2;80u"), [Event::Char('P')]);
        assert_eq!(k("53:37;2u"), [Event::Char('%')]);
        assert_eq!(k("1079;1;1079u"), [Event::Char('з')]);
        assert_eq!(k("112;1:3u"), []);
        assert_eq!(k("1;1:3A"), []);
        assert_eq!(k("1;1:2A"), [Event::Up]);
        assert_eq!(k("9;2u"), [Event::BackTab]);
        assert_eq!(k("?31u"), [Event::Keys(true)]);
        assert_eq!(k("?1u"), [Event::Keys(false)]);
        // Num Lock is not a modifier that changes commands.
        assert_eq!(k("113;129;113u"), [Event::Char('q')]);
    }
    #[test]
    fn diff_is_minimal() {
        let mut s = Screen::new(10, 2, true);
        s.diff();
        assert_eq!(s.diff(), "");
        s.text(3, 1, "x", 0xffffff, false);
        let d = s.diff();
        assert!(d.contains("\x1b[2;4H") && d.contains('x') && d.len() < 80, "{d:?}");
        assert_eq!(s.diff(), "");
    }
    #[test]
    fn palette() {
        assert_eq!(to256(0, 0, 0), 16);
        assert_eq!(to256(255, 255, 255), 231);
        assert_eq!(to256(255, 0, 0), 196);
    }
}
