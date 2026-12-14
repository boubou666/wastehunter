use std::time::SystemTime;

pub fn fmt_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{} B", bytes) } else { format!("{:.1} {}", v, UNITS[u]) }
}

pub fn age_days(t: Option<SystemTime>, now: SystemTime) -> Option<u64> {
    t.and_then(|t| now.duration_since(t).ok()).map(|d| d.as_secs() / 86_400)
}

pub fn fmt_age(days: Option<u64>) -> String {
    match days {
        None => "unknown".into(),
        Some(0) => "today".into(),
        Some(1) => "1 day ago".into(),
        Some(d) if d < 60 => format!("{d} days ago"),
        Some(d) if d < 730 => format!("{} months ago", d / 30),
        Some(d) => format!("{:.1} years ago", d as f64 / 365.0),
    }
}
