//! Themes, settings file and the matugen hookup.
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Theme {
    pub bg: u32,
    pub side: u32,
    pub sel: u32,
    pub fg: u32,
    pub dim: u32,
    pub accent: u32,
    pub danger: u32,
    /// Bars of cores that are nearly and fully busy.
    pub warn: u32,
    pub hot: u32,
    /// CPU, memory, disk, network, fan, battery, GPU.
    pub dev: [u32; 7],
}

const DEV: [u32; 7] = [0x2a7de1, 0x62a0ea, 0x2ec27e, 0xd17fe0, 0x9a4fc0, 0x57e389, 0xe8604c];
pub const BLACK: Theme = Theme {
    bg: 0x000000, side: 0x0c0c0e, sel: 0x26262b, fg: 0xffffff, dim: 0x9a9aa0, accent: 0x3584e4, danger: 0xc01c28, warn: 0xf5c211,
    hot: 0xed333b, dev: DEV,
};
pub const GREY: Theme = Theme { bg: 0x222226, side: 0x2e2e32, sel: 0x46464c, ..BLACK };

/// For terminals that do not tell their colours: `term::number` turns these into the 16 numbered ones.
pub const TTY: Theme = Theme {
    bg: 0x000000, side: 0x0c0c0c, sel: 0x2a2a2a, fg: 0xffffff, dim: 0xa0a0a0, accent: 0x4060ff, danger: 0xc02020,
    warn: 0xffe040, hot: 0xff4040,
    dev: [0x4060ff, 0x40e0ff, 0x40ff60, 0xff40ff, 0xffe040, 0x40ff60, 0xff4040],
};

/// Shades between the terminal's own colours. `c`: 0 to 15, then text and background.
pub fn from_terminal(c: &[Option<u32>; 18]) -> Option<Theme> {
    let at = |i: u8| c[i as usize];
    let (fg, bg) = (at(crate::term::FG)?, at(crate::term::BG)?);
    let mix = crate::term::mix;
    Some(Theme {
        bg, fg, side: mix(bg, fg, 0.05), sel: mix(bg, fg, 0.17), dim: mix(bg, fg, 0.62), accent: at(4)?, danger: at(1)?,
        warn: at(3)?, hot: at(9)?,
        dev: [at(4)?, at(6)?, at(2)?, at(5)?, at(3)?, at(10)?, at(9)?],
    })
}

const KEYS: [&str; 14] = [
    "background", "sidebar", "selected", "text", "dim", "accent", "danger", "cpu", "memory", "disk", "network", "fan",
    "battery", "gpu",
];

pub const TEMPLATE: &str = "\
# potop colours, filled in by matugen
background = {{colors.surface.default.hex}}
sidebar = {{colors.surface_container.default.hex}}
selected = {{colors.surface_container_highest.default.hex}}
text = {{colors.on_surface.default.hex}}
dim = {{colors.on_surface_variant.default.hex}}
accent = {{colors.primary.default.hex}}
danger = {{colors.error_container.default.hex}}
cpu = {{colors.primary.default.hex}}
memory = {{colors.secondary.default.hex}}
disk = {{colors.tertiary.default.hex}}
network = {{colors.primary_fixed_dim.default.hex}}
fan = {{colors.secondary_fixed_dim.default.hex}}
battery = {{colors.tertiary_fixed_dim.default.hex}}
gpu = {{colors.error.default.hex}}
";

/// `key = #rrggbb` lines over the black theme. `None` if no colour was readable.
pub fn parse(s: &str) -> Option<Theme> {
    let mut c = [BLACK.bg, BLACK.side, BLACK.sel, BLACK.fg, BLACK.dim, BLACK.accent, BLACK.danger, 0, 0, 0, 0, 0, 0, 0];
    c[7..].copy_from_slice(&DEV);
    let mut any = false;
    for l in s.lines() {
        let Some((k, v)) = l.split_once('=') else { continue };
        let v = v.trim().trim_start_matches('#');
        if let (Some(i), Ok(v), 6) = (KEYS.iter().position(|x| *x == k.trim()), u32::from_str_radix(v, 16), v.len()) {
            c[i] = v;
            any = true;
        }
    }
    let mut dev = [0; 7];
    dev.copy_from_slice(&c[7..]);
    any.then_some(Theme { bg: c[0], side: c[1], sel: c[2], fg: c[3], dim: c[4], accent: c[5], danger: c[6], dev, ..BLACK })
}

fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
}
fn dir() -> PathBuf {
    config_home().join("potop")
}
pub fn matugen_colors() -> PathBuf {
    dir().join("matugen.conf")
}

/// Writes the template and appends one block to matugen's config. Never rewrites existing lines.
pub fn connect_matugen() -> Result<&'static str, String> {
    use std::io::Write;
    let err = |e: std::io::Error| format!("matugen: {e}");
    std::fs::create_dir_all(dir()).map_err(err)?;
    let template = dir().join("matugen-template.conf");
    std::fs::write(&template, TEMPLATE).map_err(err)?;
    let cfg = config_home().join("matugen/config.toml");
    let old = match std::fs::read_to_string(&cfg) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(err(e)),
    };
    if old.lines().any(|l| l.trim_start().starts_with("[templates.potop]")) {
        return Ok("matugen is already connected");
    }
    std::fs::create_dir_all(cfg.parent().unwrap()).map_err(err)?;
    let head = if old.is_empty() { "[config]\n" } else { "" };
    let mut f = std::fs::OpenOptions::new().append(true).create(true).open(&cfg).map_err(err)?;
    let block = format!(
        "{head}\n[templates.potop]\ninput_path = '{}'\noutput_path = '{}'\n",
        template.display(),
        matugen_colors().display()
    );
    f.write_all(block.as_bytes()).map_err(err)?;
    Ok("matugen connected: colours arrive on its next run")
}

pub const THEMES: [&str; 4] = ["black", "grey", "matugen", "tty"];
pub const STYLES: [&str; 3] = ["line", "dots", "blocks"];
pub const LAYOUTS: [&str; 3] = ["all", "right", "below"];
/// Boxes of the "all" layout with the btop key of each.
pub const BOXES: [(char, &str); 6] =
    [('1', "cpu"), ('2', "memory"), ('3', "network"), ('4', "processes"), ('5', "gpu"), ('d', "disks")];

pub const COLUMNS: [&str; 5] = ["pid", "cpu", "memory", "disk", "gpu"];

#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    pub theme: usize,
    pub style: usize,
    pub layout: usize,
    pub interval: u32,
    pub sidebar: bool,
    pub info: bool,
    pub cores: bool,
    /// Process CPU as a share of one core instead of the whole machine.
    pub per_core: bool,
    pub mem_percent: bool,
    pub boxes: [bool; 6],
    /// Columns of the process list after the name.
    pub columns: [bool; 5],
    /// Devices the user has shown or hidden by hand.
    pub devices: BTreeMap<String, bool>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: 0, style: 0, layout: 0, interval: 100, sidebar: true, info: true, cores: false, per_core: false,
            mem_percent: false, boxes: [true; 6], columns: [true; 5], devices: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn parse(s: &str) -> Self {
        let mut o = Self::default();
        // Files without a layout come from the version whose fastest interval was 500 ms.
        let old = !s.lines().any(|l| l.starts_with("layout"));
        for (k, v) in s.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim(), v.trim())) {
            let pick = |l: &[&str], d| l.iter().position(|x| *x == v).unwrap_or(d);
            let words = || v.split(',').map(str::trim).filter(|w| !w.is_empty());
            match k {
                "theme" => o.theme = pick(&THEMES, o.theme),
                "graph" => o.style = pick(&STYLES, o.style),
                "layout" => o.layout = pick(&LAYOUTS, o.layout),
                "interval_ms" if !old => o.interval = v.parse().unwrap_or(o.interval).clamp(100, 10_000),
                "sidebar" => o.sidebar = v == "true",
                "info" => o.info = v == "true",
                "cores" => o.cores = v == "true",
                "cpu_per_core" => o.per_core = v == "true",
                "memory_percent" => o.mem_percent = v == "true",
                "boxes" => o.boxes = BOXES.map(|b| words().any(|w| w == b.1)),
                "columns" => o.columns = COLUMNS.map(|c| words().any(|w| w == c)),
                "hide" => o.devices.extend(words().map(|w| (w.to_string(), false))),
                "show" => o.devices.extend(words().map(|w| (w.to_string(), true))),
                _ => {}
            }
        }
        o
    }
    pub fn text(&self) -> String {
        let list = |on| {
            self.devices.iter().filter(|d| *d.1 == on).map(|d| d.0.as_str()).collect::<Vec<_>>().join(", ")
        };
        let boxes: Vec<_> = BOXES.iter().zip(self.boxes).filter(|b| b.1).map(|b| b.0 .1).collect();
        let columns: Vec<_> = COLUMNS.iter().zip(self.columns).filter(|c| c.1).map(|c| *c.0).collect();
        format!(
            "theme = {}\ngraph = {}\nlayout = {}\ninterval_ms = {}\nsidebar = {}\ninfo = {}\ncores = {}\n\
             cpu_per_core = {}\nmemory_percent = {}\nboxes = {}\ncolumns = {}\nhide = {}\nshow = {}\n",
            THEMES[self.theme], STYLES[self.style], LAYOUTS[self.layout], self.interval, self.sidebar, self.info,
            self.cores, self.per_core, self.mem_percent, boxes.join(", "), columns.join(", "), list(false), list(true)
        )
    }
    pub fn load() -> Self {
        // The user's own file, or else the first system-wide one.
        let system = std::env::var("XDG_CONFIG_DIRS").ok().filter(|v| !v.is_empty()).unwrap_or("/etc/xdg".into());
        let text = std::iter::once(config_home())
            .chain(std::env::split_paths(&system).filter(|p| p.is_absolute()))
            .find_map(|d| std::fs::read_to_string(d.join("potop/config")).ok());
        Self::parse(&text.unwrap_or_default())
    }
    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(dir())?;
        std::fs::write(dir().join("config"), self.text())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_round_trip() {
        let s = Settings {
            theme: 2, style: 1, layout: 2, interval: 300, sidebar: false, info: true, cores: true, per_core: true,
            mem_percent: true, boxes: [true, false, true, true, false, true],
            columns: [false, true, true, false, true],
            devices: BTreeMap::from([("bat-BAT0".into(), false), ("net-eth0".into(), true)]),
        };
        assert_eq!(Settings::parse(&s.text()), s);
        assert_eq!(Settings::parse("theme = nope\ninterval_ms = 500"), Settings::default());
    }
    #[test]
    fn terminal_colours() {
        let mut c = [Some(0x112233); 18];
        (c[4], c[17]) = (Some(0x5a8fac), Some(0x071512));
        let t = from_terminal(&c).unwrap();
        assert_eq!((t.bg, t.accent, t.dev[0]), (0x071512, 0x5a8fac, 0x5a8fac));
        c[16] = None;
        assert!(from_terminal(&c).is_none());
    }
    #[test]
    fn colours() {
        let t = parse("background = #101112\ncpu=#abcdef\ngpu = red").unwrap();
        assert_eq!((t.bg, t.dev[0], t.dev[6]), (0x101112, 0xabcdef, DEV[6]));
        assert!(parse("{{colors}}").is_none());
        assert!(KEYS.iter().all(|k| TEMPLATE.contains(&format!("\n{k} = "))));
    }
}
