//! Words that change with the platform or the drive, so every screen says the same thing.

use oopsie_recovery::model::{Chance, Drive, DriveKind};
use oopsie_recovery::recover::human_size;

/// "this Mac", "this PC" or "this computer".
pub fn this_computer() -> &'static str {
    if cfg!(target_os = "macos") {
        "this Mac"
    } else if cfg!(windows) {
        "this PC"
    } else {
        "this computer"
    }
}

/// The same, capitalised for the start of a sentence or a row title.
pub fn this_computer_title() -> &'static str {
    if cfg!(target_os = "macos") {
        "This Mac"
    } else if cfg!(windows) {
        "This PC"
    } else {
        "This computer"
    }
}

/// The file manager's name: "Finder", "File Explorer" or "Files".
pub fn file_manager() -> &'static str {
    if cfg!(target_os = "macos") {
        "Finder"
    } else if cfg!(windows) {
        "File Explorer"
    } else {
        "Files"
    }
}

/// What to call a drive in a sentence: "card", "drive", "copy".
pub fn noun(kind: DriveKind) -> &'static str {
    match kind {
        DriveKind::MemoryCard => "card",
        DriveKind::DiskImage => "copy",
        DriveKind::ThisComputer => "drive",
        DriveKind::UsbDrive | DriveKind::Other => "drive",
    }
}

/// The kind, as a row title.
pub fn kind_title(kind: DriveKind) -> &'static str {
    match kind {
        DriveKind::MemoryCard => "Memory card",
        DriveKind::UsbDrive => "USB drive",
        DriveKind::ThisComputer => this_computer_title(),
        DriveKind::DiskImage => "Saved copy of a drive",
        DriveKind::Other => "Drive",
    }
}

/// "64 GB" split into ("64", "GB") for the card label.
pub fn size_parts(bytes: u64) -> (String, String) {
    let s = human_size(bytes);
    match s.split_once(' ') {
        Some((a, b)) => (a.to_string(), b.to_string()),
        None => (s, String::new()),
    }
}

/// The honest chance, as a sentence.
pub fn chance_line(d: &Drive) -> String {
    match (d.kind, d.chance) {
        (_, Chance::Low) => "Low chance. Oopsie will show you better places to look.".into(),
        (DriveKind::MemoryCard, _) => "Good chance of getting photos back. Cards keep them after deleting or formatting until new photos are taken.".into(),
        (DriveKind::DiskImage, _) => format!("A saved copy, {}.", human_size(d.size)),
        _ => format!("{}, {}. Good chance.", kind_title(d.kind), human_size(d.size)),
    }
}

/// A count with its noun: "1 photo", "1,204 photos".
pub fn count(n: usize, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        thousands(n as u64),
        if n == 1 { one } else { many }
    )
}

/// 1204 to "1,204".
pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `2026-03-14` to "Saturday 14 March 2026" (the year only when it isn't this year).
pub fn day_label(day: &str, this_year: i32) -> String {
    let parts: Vec<i32> = day.split('-').filter_map(|p| p.parse().ok()).collect();
    let (Some(&y), Some(&m), Some(&d)) = (parts.first(), parts.get(1), parts.get(2)) else {
        return day.to_string();
    };
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    let month = usize::try_from(m - 1)
        .ok()
        .and_then(|i| MONTHS.get(i))
        .copied()
        .unwrap_or("");
    // Sakamoto's day of the week.
    let t = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let yy = if m < 3 { y - 1 } else { y };
    let idx = usize::try_from(m - 1).unwrap_or(0).min(11);
    let dow = (yy + yy / 4 - yy / 100 + yy / 400 + t[idx] + d).rem_euclid(7);
    let weekday = DAYS.get(dow as usize).copied().unwrap_or("");
    if y == this_year {
        format!("{weekday} {d} {month}")
    } else {
        format!("{weekday} {d} {month} {y}")
    }
}

/// Today as `(year, month, day)`, from the system clock (UTC is close enough for a label).
pub fn today() -> (i32, u32, u32) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    civil(secs.div_euclid(86_400))
}

/// Days since 1970-01-01 to a date (Howard Hinnant's algorithm).
pub fn civil(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((if m <= 2 { y + 1 } else { y }) as i32, m, d)
}

/// "About 12 minutes left", from bytes left and a rate in bytes per second.
pub fn time_left(bytes_left: u64, rate: f64) -> Option<String> {
    if !rate.is_finite() || rate <= 1.0 {
        return None;
    }
    let secs = bytes_left as f64 / rate;
    let mins = (secs / 60.0).round() as u64;
    Some(match mins {
        0 => "Less than a minute left".into(),
        1 => "About a minute left".into(),
        2..=89 => format!("About {mins} minutes left"),
        _ => {
            let hours = ((secs / 3600.0) * 2.0).round() / 2.0;
            if hours <= 1.5 {
                "About an hour and a half left".into()
            } else {
                format!("About {hours} hours left")
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_days() {
        assert_eq!(thousands(1_204), "1,204");
        assert_eq!(thousands(12), "12");
        assert_eq!(thousands(1_000_000), "1,000,000");
        assert_eq!(day_label("2026-03-14", 2026), "Saturday 14 March");
        assert_eq!(day_label("2025-12-25", 2026), "Thursday 25 December 2025");
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_526), (2026, 3, 14));
        assert_eq!(count(1, "photo", "photos"), "1 photo");
        assert_eq!(size_parts(63_864_569_856), ("64".into(), "GB".into()));
        assert_eq!(
            time_left(600_000_000, 1_000_000.0).as_deref(),
            Some("About 10 minutes left")
        );
    }
}
