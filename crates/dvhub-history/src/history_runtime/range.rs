//! Zeitraum einer Ansicht (`normalizeViewRange`).

use super::*;

// ── Zeitraum ───────────────────────────────────────────────────────────────

/// Zeitraum einer Ansicht.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewRange {
    pub start_date: String,
    pub end_date_exclusive: String,
}

/// `normalizeViewRange(view, date)`; `today` = `currentBerlinDate()` (nur für „Alle“).
pub fn normalize_view_range(view: &str, date: &str, today: &str) -> Result<ViewRange, String> {
    if !SUPPORTED_VIEWS.contains(&view) {
        return Err("unsupported view".into());
    }
    if !is_date_only(date) {
        return Err("date must use YYYY-MM-DD".into());
    }
    let r =
        |s: Option<String>, e: Option<String>| ViewRange { start_date: s.unwrap_or_default(), end_date_exclusive: e.unwrap_or_default() };
    Ok(match view {
        "day" => r(Some(date.to_string()), add_days(date, 1)),
        "week" => {
            let s = start_of_week(date);
            let e = s.as_deref().and_then(|s| add_days(s, 7));
            r(s, e)
        }
        "month" => {
            let s = start_of_month(date).unwrap_or_default();
            let (y, m, _) = parse_date_only(&s).unwrap_or((0, 1, 1));
            let next = if m == 12 { format!("{}-01-01", y + 1) } else { format!("{y:04}-{:02}-01", m + 1) };
            r(Some(s), Some(next))
        }
        "all" => {
            let y = parse_date_only(today).or_else(|| parse_date_only(date)).map_or(0, |p| p.0);
            r(Some("2015-01-01".into()), Some(format!("{}-01-01", y + 1)))
        }
        _ => {
            let s = start_of_year(date).unwrap_or_default();
            let (y, _, _) = parse_date_only(&s).unwrap_or((0, 1, 1));
            r(Some(s), Some(format!("{}-01-01", y + 1)))
        }
    })
}

/// `monthsOfRange(range)`.
pub(super) fn months_of_range(range: &ViewRange) -> Vec<String> {
    let mut out = Vec::new();
    let (Some((sy, sm, _)), Some((ey, em, ed))) = (parse_date_only(&range.start_date), parse_date_only(&range.end_date_exclusive)) else {
        return out;
    };
    let end_key = format!("{ey}-{em:02}");
    let end_incl = ed > 1;
    let (mut y, mut m) = (sy, sm);
    for _ in 0..1200 {
        let key = format!("{y}-{m:02}");
        if key > end_key || (key == end_key && !end_incl) {
            break;
        }
        out.push(key);
        m += 1;
        if m > 12 {
            m = 1;
            y += 1;
        }
    }
    out
}
