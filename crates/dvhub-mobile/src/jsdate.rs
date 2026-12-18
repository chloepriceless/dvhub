//! `Date.parse` (ISO-Formen) und `toISOString` – klein, für Zeitstempel in Sichten.

/// `Date.parse(s)` für `YYYY-MM-DD`, `YYYY-MM-DDTHH:MM(:SS(.mmm))(Z|±HH:MM)`; ohne Zone = Ortszeit Berlin (wie Node mit
/// TZ=Europe/Berlin), reines Datum = UTC.
pub fn parse(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let n = |r: std::ops::Range<usize>| -> Option<i64> { std::str::from_utf8(b.get(r)?).ok()?.parse::<i64>().ok() };
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (y, mo, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    if !(1..=12).contains(&mo) || d < 1 || d > i64::from(dvhub_types::tz::days_in_month(y, mo as u32)) {
        return None;
    }
    let days = dvhub_types::tz::days_from_civil(y, mo as u32, d as u32);
    if b.len() == 10 {
        return Some(days * 86_400_000);
    }
    if b.len() < 16 || (b[10] != b'T' && b[10] != b' ') || b[13] != b':' {
        return None;
    }
    let (h, mi) = (n(11..13)?, n(14..16)?);
    let mut i = 16;
    let (mut sec, mut ms) = (0, 0);
    if b.get(i) == Some(&b':') {
        sec = n(i + 1..i + 3)?;
        i += 3;
        if b.get(i) == Some(&b'.') {
            let start = i + 1;
            let mut j = start;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j == start {
                return None;
            }
            let frac = std::str::from_utf8(&b[start..j.min(start + 3)]).ok()?;
            ms = frac.parse::<i64>().ok()? * 10_i64.pow(3 - u32::try_from(frac.len()).ok()?);
            i = j;
        }
    }
    if h > 24 || mi > 59 || sec > 59 {
        return None;
    }
    let local = days * 86_400_000 + h * 3_600_000 + mi * 60_000 + sec * 1000 + ms;
    match b.get(i) {
        None => Some(local - dvhub_types::tz::berlin_offset_ms(local - dvhub_types::tz::berlin_offset_ms(local))),
        Some(b'Z') if i + 1 == b.len() => Some(local),
        Some(c @ (b'+' | b'-')) if b.len() == i + 6 && b[i + 3] == b':' => {
            let o = n(i + 1..i + 3)? * 60 + n(i + 4..i + 6)?;
            Some(local - if *c == b'+' { o } else { -o } * 60_000)
        }
        _ => None,
    }
}

pub use dvhub_types::jsdate::iso;
