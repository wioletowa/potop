//! SMART from UDisks2 through `busctl`: no root needed, and UDisks2 answers from its own cache,
//! so sleeping disks are not woken.
use crate::util::bytes;
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant, SystemTime};

#[derive(Default, Debug, Clone, PartialEq)]
pub struct Smart {
    pub temp: Option<f64>,
    pub read: Option<f64>,
    pub written: Option<f64>,
    pub small: Vec<(&'static str, String)>,
    /// Unix time of the measurement.
    pub updated: u64,
}

impl Smart {
    pub fn age(&self) -> String {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        match now.saturating_sub(self.updated) / 60 {
            0 => "just now".into(),
            m if m < 120 => format!("{m} min ago"),
            m => format!("{} h ago", m / 60),
        }
    }
}

const PERIOD: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Reader {
    pub disks: HashMap<String, Smart>,
    asked: Option<Instant>,
    answer: Option<Receiver<HashMap<String, Smart>>>,
}

impl Reader {
    /// Never waits: UDisks2 is asked from a short-lived thread once a minute.
    pub fn tick(&mut self, names: Vec<String>) {
        if let Some(v) = self.answer.as_ref().and_then(|a| a.try_recv().ok()) {
            (self.disks, self.answer) = (v, None);
        }
        if self.asked.is_some_and(|t| t.elapsed() < PERIOD) || names.is_empty() {
            return;
        }
        self.asked = Some(Instant::now());
        let (tx, rx) = channel();
        self.answer = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(names.into_iter().filter_map(|n| Some((n.clone(), fetch(&n)?))).collect());
        });
    }
}

fn busctl(args: &[&str]) -> Option<String> {
    let o = Command::new("busctl")
        .args(["--system", "--timeout=5"])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

pub fn fetch(name: &str) -> Option<Smart> {
    const BUS: &str = "org.freedesktop.UDisks2";
    let block = format!("/org/freedesktop/UDisks2/block_devices/{name}");
    let drive = busctl(&["get-property", BUS, &block, "org.freedesktop.UDisks2.Block", "Drive"])?;
    let drive = drive.split('"').nth(1)?;
    let get = |iface: &str, props: &[&str]| {
        let mut a = vec!["get-property", BUS, drive, iface];
        a.extend(props);
        let p = busctl(&a)?;
        let v = busctl(&["call", BUS, drive, iface, "SmartGetAttributes", "a{sv}", "0"])?;
        Some((p, v))
    };
    if name.starts_with("nvme") {
        let props = ["SmartUpdated", "SmartTemperature", "SmartPowerOnHours", "SmartCriticalWarning"];
        let (p, v) = get("org.freedesktop.UDisks2.NVMe.Controller", &props)?;
        nvme(&p, &v)
    } else {
        let props = ["SmartUpdated", "SmartTemperature", "SmartPowerOnSeconds", "SmartFailing", "SmartNumBadSectors"];
        let (p, v) = get("org.freedesktop.UDisks2.Drive.Ata", &props)?;
        ata(&p, &v)
    }
}

/// `busctl` prints one property per line: type, then value.
fn values(s: &str) -> Vec<&str> {
    s.lines().map(|l| l.split_once(' ').map_or("", |x| x.1).trim()).collect()
}

fn kelvin(v: &str) -> Option<f64> {
    v.parse::<f64>().ok().filter(|k| *k > 0.0).map(|k| k - 273.15)
}

fn hours(h: u64) -> String {
    if h < 48 { format!("{h} h") } else { format!("{} days", h / 24) }
}

/// Attributes look like `"name" type value`.
fn nvme(props: &str, attrs: &str) -> Option<Smart> {
    let p = values(props);
    let updated = p.first()?.parse().ok().filter(|t| *t > 0)?;
    let words: Vec<&str> = attrs.split_ascii_whitespace().collect();
    let get = |k: &str| {
        let i = words.iter().position(|w| w.trim_matches('"') == k)?;
        words.get(i + 2)?.parse::<f64>().ok()
    };
    let mut small = vec![("SMART status", if p.get(3)?.starts_with('0') { "Good" } else { "Warning" }.to_string())];
    let mut add = |l, v: Option<String>| small.extend(v.map(|v| (l, v)));
    add("Wear", get("percent_used").map(|v| format!("{v:.0}%")));
    add("Available spare", get("avail_spare").map(|v| format!("{v:.0}%")));
    add("Powered on", p.get(2)?.parse().ok().map(hours));
    add("Power cycles", get("power_cycles").map(|v| v.to_string()));
    add("Unsafe shutdowns", get("unsafe_shutdowns").map(|v| v.to_string()));
    add("Media errors", get("media_errors").map(|v| v.to_string()));
    let (read, written) = (get("total_data_read"), get("total_data_written"));
    Some(Smart { temp: kelvin(p.get(1)?), read, written, small, updated })
}

/// Attributes look like `id "name" flags value worst threshold pretty unit expansion`.
fn ata(props: &str, attrs: &str) -> Option<Smart> {
    let p = values(props);
    let updated = p.first()?.parse().ok().filter(|t| *t > 0)?;
    let words: Vec<&str> = attrs.split_ascii_whitespace().collect();
    let get = |k: &str, unit: &str| {
        let i = words.iter().position(|w| w.trim_matches('"') == k)?;
        (*words.get(i + 6)? == unit).then(|| words[i + 5].parse::<f64>().ok())?
    };
    // Unit 7: megabytes, already converted from the maker's own units.
    let total = |k| get(k, "7").filter(|v| *v > 0.0).map(|v| v * 1e6);
    let mut small = vec![("SMART status", if *p.get(3)? == "false" { "Good" } else { "Failing" }.to_string())];
    let mut add = |l, v: Option<String>| small.extend(v.map(|v| (l, v)));
    add("Life left", get("endurance-remaining", "6").map(|v| format!("{v:.0}%")));
    add("Powered on", p.get(2)?.parse::<u64>().ok().filter(|s| *s > 0).map(|s| hours(s / 3600)));
    add("Power cycles", get("power-cycle-count", "1").map(|v| v.to_string()));
    add("Bad sectors", p.get(4)?.parse::<i64>().ok().filter(|v| *v >= 0).map(|v| v.to_string()));
    let (read, written) = (total("total-lbas-read"), total("total-lbas-written"));
    Some(Smart { temp: kelvin(p.get(1)?), read, written, small, updated })
}

/// Lifetime totals for the big numbers.
pub fn totals(s: &Smart) -> impl Iterator<Item = (&'static str, String)> + '_ {
    [("Total data read", s.read), ("Total data written", s.written)]
        .into_iter()
        .filter_map(|(l, v)| Some((l, bytes(v?))))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nvme_answer() {
        let s = nvme(
            "t 1798667803\nq 310\nt 1685\nas 0\n",
            r#"a{sv} 4 "avail_spare" y 100 "percent_used" y 7 "total_data_read" t 33011299840000 "total_data_written" t 44296615424000 "power_cycles" t 2435"#,
        )
        .unwrap();
        let t: Vec<_> = totals(&s).map(|t| t.1).collect();
        assert_eq!(t, ["30.0 TiB", "40.3 TiB"]);
        assert_eq!(s.temp.unwrap().round(), 37.0);
        assert!(s.small.contains(&("Wear", "7%".into())) && s.small.contains(&("Powered on", "70 days".into())));
        assert!(nvme("t 0\nq 0\nt 0\nas 0\n", "").is_none());
    }
    #[test]
    fn ata_answer() {
        let s = ata(
            "t 1798667803\nd 301\nt 3891600\nb false\nx 0\n",
            r#"a(ysqiiixia{sv}) 3 12 "power-cycle-count" 50 100 100 0 773 1 0 232 "endurance-remaining" 50 100 100 0 100 6 0 241 "total-lbas-written" 50 100 100 0 11719824 7 0"#,
        )
        .unwrap();
        assert_eq!((s.written, s.read), (Some(11719824e6), None));
        assert!(s.small.contains(&("Life left", "100%".into())) && s.small.contains(&("Power cycles", "773".into())));
    }
    #[test]
    #[ignore = "asks this machine's UDisks2"]
    fn print_smart() {
        for n in crate::util::list("/sys/block") {
            println!("{n}: {:?}", fetch(&n));
        }
    }
}
