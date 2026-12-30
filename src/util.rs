use std::path::Path;

pub fn read(p: impl AsRef<Path>) -> Option<String> {
    std::fs::read(p).ok().map(|b| String::from_utf8_lossy(&b).trim().to_string())
}

pub fn num(p: impl AsRef<Path>) -> Option<f64> {
    read(p)?.parse().ok()
}

pub fn list(p: impl AsRef<Path>) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(p)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    v.sort();
    v
}

pub fn bytes(b: f64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let (mut v, mut i) = (b.max(0.0), 0);
    while v >= 1023.95 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    match i {
        0 => format!("{v:.0} B"),
        _ if v < 9.995 => format!("{v:.2} {}", units[i]),
        _ if v < 99.95 => format!("{v:.1} {}", units[i]),
        _ => format!("{v:.0} {}", units[i]),
    }
}

/// Network rate: takes bytes per second, prints bits.
pub fn bits(bytes_per_s: f64) -> String {
    let units = ["bps", "Kbps", "Mbps", "Gbps"];
    let (mut v, mut i) = (bytes_per_s.max(0.0) * 8.0, 0);
    while v >= 999.5 && i < units.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i > 1 && v < 99.95 { format!("{v:.1} {}", units[i]) } else { format!("{v:.0} {}", units[i]) }
}

/// Smallest 1/2/5 x 10^n step not below `v`, so an automatic axis does not jitter.
pub fn nice(v: f64) -> f64 {
    let p = 10f64.powf(v.max(1e-9).log10().floor());
    [1.0, 2.0, 5.0, 10.0].iter().map(|m| m * p).find(|x| *x >= v * 0.999_999).unwrap_or(10.0 * p)
}

pub fn char_width(c: char) -> usize {
    match c as u32 {
        0x300..=0x36f | 0x200b..=0x200f | 0xfe00..=0xfe0f => 0,
        0x1100..=0x115f | 0x2e80..=0xa4cf | 0xac00..=0xd7a3 | 0xf900..=0xfaff | 0xfe30..=0xfe6f
        | 0xff00..=0xff60 | 0xffe0..=0xffe6 | 0x1f300..=0x1f64f | 0x1f680..=0x1f6ff
        | 0x1f900..=0x1f9ff | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

pub fn width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

pub fn fit(s: &str, w: usize) -> String {
    if width(s) <= w {
        return s.to_string();
    }
    let (mut out, mut n) = (String::new(), 0);
    for c in s.chars() {
        n += char_width(c);
        if n + 1 > w {
            break;
        }
        out.push(c);
    }
    if w > 0 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats() {
        assert_eq!(bytes(0.0), "0 B");
        assert_eq!(bytes(1536.0), "1.50 KiB");
        assert_eq!(bytes(10.7 * 1073741824.0), "10.7 GiB");
        assert_eq!(bytes(1048575.0), "1.00 MiB");
        assert_eq!(bits(8875.0), "71 Kbps");
        assert_eq!(bits(1_500_000.0), "12.0 Mbps");
    }
    #[test]
    fn axis() {
        assert_eq!(nice(3.0), 5.0);
        assert_eq!(nice(1000.0), 1000.0);
        assert_eq!(nice(1100.0), 2000.0);
    }
    #[test]
    fn fits() {
        assert_eq!(fit("процессор", 5), "проц…");
        assert_eq!(width(&fit("日本語テスト", 5)), 5);
        assert_eq!(fit("abc", 0), "");
    }
}
