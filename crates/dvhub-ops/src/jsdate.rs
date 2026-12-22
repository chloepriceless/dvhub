//! Kleine Datums-Hilfen wie JavaScript: `Date.parse` für ISO-8601-Zeitpunkte und `toISOString`.
//!
//! Nur die Formen, die in den `dvhub-ops`-Dateien vorkommen (Keygen-/Portal-Zeitstempel, eigene `toISOString`-Werte):
//! `YYYY`, `YYYY-MM`, `YYYY-MM-DD` (UTC), `YYYY-MM-DDTHH:mm[:ss[.sss]]` mit `Z`/`±HH:mm` oder ohne Zone (dann
//! Ortszeit – hier Europe/Berlin wie die Box). Andere Formen, die V8 zusätzlich kennt (`Dec 8 2026`, RFC 2822),
//! liefern `None` (Abweichung A-P16-10).

/// `Date.parse(s)` → ms seit 1970 oder `None` (= `NaN`).
pub fn date_parse(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> {
        let part = b.get(from..from + len)?;
        if !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(part).ok()?.parse().ok()
    };
    let (year, mut i) = match b.first() {
        Some(b'+') | Some(b'-') => {
            let y = num(1, 6)?;
            if b[0] == b'-' && y == 0 {
                return None;
            }
            (if b[0] == b'-' { -y } else { y }, 7)
        }
        _ => (num(0, 4)?, 4),
    };
    let (mut month, mut day) = (1, 1);
    if b.get(i) == Some(&b'-') {
        month = num(i + 1, 2)?;
        i += 3;
        if b.get(i) == Some(&b'-') {
            day = num(i + 1, 2)?;
            i += 3;
        }
    }
    if !(1..=12).contains(&month) || day < 1 || day > i64::from(dvhub_types::tz::days_in_month(year, month as u32)) {
        return None;
    }
    let days = dvhub_types::tz::days_from_civil(year, month as u32, day as u32);
    if i == b.len() {
        return Some(days * 86_400_000);
    }
    if b.get(i) != Some(&b'T') && b.get(i) != Some(&b't') {
        return None;
    }
    let hour = num(i + 1, 2)?;
    if b.get(i + 3) != Some(&b':') {
        return None;
    }
    let minute = num(i + 4, 2)?;
    i += 6;
    let (mut sec, mut ms) = (0, 0);
    if b.get(i) == Some(&b':') {
        sec = num(i + 1, 2)?;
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
            ms = format!("{frac:0<3}").parse().ok()?;
            i = j;
        }
    }
    if hour > 24 || minute > 59 || sec > 59 || (hour == 24 && (minute, sec, ms) != (0, 0, 0)) {
        return None;
    }
    let local = days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + sec * 1000 + ms;
    match b.get(i) {
        None => Some(local - dvhub_types::tz::berlin_offset_ms(local - dvhub_types::tz::berlin_offset_ms(local))),
        Some(b'Z') | Some(b'z') if i + 1 == b.len() => Some(local),
        Some(&c @ (b'+' | b'-')) if b.len() == i + 6 && b[i + 3] == b':' => {
            let off = num(i + 1, 2)? * 3_600_000 + num(i + 4, 2)? * 60_000;
            Some(if c == b'+' { local - off } else { local + off })
        }
        _ => None,
    }
}

pub use dvhub_types::jsdate::iso;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_formen() {
        assert_eq!(date_parse("2026-12-08T10:00:00.000Z"), Some(1_796_724_000_000));
        assert_eq!(date_parse("2026-12-08T10:00:00Z"), Some(1_796_724_000_000));
        assert_eq!(date_parse("2026-12-08T11:00:00+01:00"), Some(1_796_724_000_000));
        assert_eq!(date_parse("2026-12-08"), Some(1_796_688_000_000));
        assert_eq!(date_parse("2026-12-08T10:00:00.5Z"), Some(1_796_724_000_500));
        assert_eq!(date_parse("2026-12-08T11:00:00"), Some(1_796_724_000_000));
        assert_eq!(date_parse("kaputt"), None);
        assert_eq!(date_parse(""), None);
        assert_eq!(date_parse("2026-02-30"), None);
        assert_eq!(iso(1_796_724_000_000), "2026-12-08T10:00:00.000Z");
    }
}
