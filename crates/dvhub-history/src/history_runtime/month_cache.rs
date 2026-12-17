//! Monatsablage der Jahres- und Gesamtansicht (packen, entpacken).

use super::*;

/// Monat für Monat (`processByMonth`).
pub(super) struct MonthChunk {
    pub(super) key: String,
    pub(super) chunk_end: String,
    pub(super) start_utc: String,
    pub(super) end_utc: String,
}

pub(super) fn gzip(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(bytes).ok()?;
    e.finish().ok()
}

#[derive(serde::Deserialize)]
pub(super) struct CachedSlots {
    #[serde(default)]
    pub(super) slots: Vec<Obj>,
}

#[derive(serde::Deserialize)]
pub(super) struct CachedMonth {
    #[serde(default)]
    pub(super) slots: Vec<Obj>,
    pub(super) state: Option<Value>,
}

/// Ablage-Einträge entpacken und lesen (parallel); `None`, wenn einer kaputt ist (Node: `restoreUpTo = -1`).
/// Liefert die Viertelstunden in Monatsreihenfolge und den Rechenstand des Monats `last`.
pub(super) fn parse_cache_payloads(jobs: &[(usize, &[u8])], last: usize) -> Option<(Vec<Obj>, Option<Value>)> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 4).min(jobs.len().max(1));
    let parse = |(i, bytes): &(usize, &[u8])| -> Option<(Vec<Obj>, Option<Value>)> {
        let raw = gunzip(bytes)?;
        if *i == last {
            let m: CachedMonth = serde_json::from_slice(&raw).ok()?;
            Some((m.slots, m.state))
        } else {
            let m: CachedSlots = serde_json::from_slice(&raw).ok()?;
            Some((m.slots, None))
        }
    };
    let results: Vec<Option<(Vec<Obj>, Option<Value>)>> = if threads <= 1 {
        jobs.iter().map(parse).collect()
    } else {
        let chunk = jobs.len().div_ceil(threads);
        std::thread::scope(|sc| {
            let handles: Vec<_> = jobs.chunks(chunk).map(|part| sc.spawn(move || part.iter().map(parse).collect::<Vec<_>>())).collect();
            handles.into_iter().flat_map(|h| h.join().unwrap_or_else(|_| vec![None])).collect()
        })
    };
    let mut slots = Vec::new();
    let mut state = None;
    for r in results {
        let (s, st) = r?;
        slots.extend(s);
        if st.is_some() {
            state = st;
        }
    }
    Some((slots, state))
}

pub(super) fn gunzip(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut d = flate2::read::GzDecoder::new(bytes);
    let mut out = Vec::new();
    d.read_to_end(&mut out).ok()?;
    Some(out)
}
