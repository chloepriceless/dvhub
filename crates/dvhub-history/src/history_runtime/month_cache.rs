//! Monatsablage der Jahres- und Gesamtansicht (packen, entpacken).

use super::*;

/// Monat für Monat (`processByMonth`).
pub(super) struct MonthChunk {
    pub(super) key: String,
    pub(super) chunk_end: String,
    pub(super) start_utc: String,
    pub(super) end_utc: String,
}

/// So viele Viertelstunden am Stück, dann gibt die Rechnung den Thread kurz frei.
pub(super) const SLOTS_PER_TURN: usize = 32;

/// Rechenstand und Viertelstunden ab `from` als `{"state":…,"slots":[…]}`, gepackt. Stück für Stück: der ganze Text eines
/// vollen Monats (8 MB) liegt nie im Speicher. Zahlen direkt mit `serde_json` statt als JS-Text: ein voller Monat hat rund
/// 300 000 davon, der JS-Text kostete mehr Zeit als alles andere daran. Packstufe 3: halbe Rechenzeit, ein Zehntel größer.
pub(super) async fn pack_month(c: &Calc<'_>, from: usize) -> Option<Vec<u8>> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(3));
    let mut text = b"{\"state\":".to_vec();
    serde_json::to_writer(&mut text, &c.snapshot_state()).ok()?;
    text.extend_from_slice(b",\"slots\":[");
    for (i, s) in c.slots.get(from..)?.iter().enumerate() {
        if i > 0 {
            text.push(b',');
        }
        serde_json::to_writer(&mut text, s).ok()?;
        if i % SLOTS_PER_TURN == SLOTS_PER_TURN - 1 {
            e.write_all(&text).ok()?;
            text.clear();
            tokio::task::yield_now().await;
        }
    }
    text.extend_from_slice(b"]}");
    e.write_all(&text).ok()?;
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

/// Ablage-Einträge entpacken und lesen; `None`, wenn einer kaputt ist (Node: `restoreUpTo = -1`). Liefert die Viertelstunden
/// in Monatsreihenfolge und den Rechenstand des Monats `last`. Bewusst nacheinander: musl legt Speicher unter einer gemeinsamen
/// Sperre an, mehrere Threads warteten nur aufeinander und hielten mehrere entpackte Monate zugleich im Speicher.
pub(super) fn parse_cache_payloads(jobs: Vec<(usize, Vec<u8>)>, last: usize) -> Option<(Vec<Obj>, Option<Value>)> {
    let (mut slots, mut state) = (Vec::new(), None);
    for (i, bytes) in jobs {
        let raw = gunzip(&bytes)?;
        if i == last {
            let m: CachedMonth = serde_json::from_slice(&raw).ok()?;
            slots.extend(m.slots);
            state = m.state;
        } else {
            let m: CachedSlots = serde_json::from_slice(&raw).ok()?;
            slots.extend(m.slots);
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
