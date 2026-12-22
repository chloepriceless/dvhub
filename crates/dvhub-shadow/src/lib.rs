//! Abgriff-Schatten – **Gerüst** (M1). PLAN.md §2.4: Rust liest den Recorder-Strom von Node
//! (`dvhub.write/2`, später zusätzlich `dvhub.input/1`), rechnet mit denselben Eingängen und vergleicht
//! je Takt. Hier fertig: der **Vergleich** (Schlüssel `(tick.loop, tick.seq, target.device, point)`,
//! nur Bedeutungs-Ebene, Klassen `sicherheit`/`sollwert`/`geräte`/`anzeige`, Toleranzen) und ein
//! Datei-Nachleser ([`Tail`]) für den laufenden Recorder-Strom. Offen (M3): Rust-Takt von Node
//! anstoßen lassen (Tick-Ereignisse), Tagesbericht, `/api/shadow/report`.

use dvhub_record::write::{CompareKey, EngValue, Kind, Layer, Outcome, WriteEvent};
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::{BufRead, Seek};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    Sicherheit,
    Sollwert,
    Geraete,
    Anzeige,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Gleich,
    Toleriert,
    Abweichend,
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub key: String,
    pub class: Class,
    pub verdict: Verdict,
    pub node: Option<String>,
    pub rust: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    pub node_events: usize,
    pub rust_events: usize,
    pub keys: usize,
    pub gleich: usize,
    pub toleriert: usize,
    pub abweichend: usize,
    /// Abweichungen der Klasse `sicherheit` (Abnahme S1: 0 ungeklärte).
    pub safety_deviations: usize,
    pub by_class: BTreeMap<String, usize>,
    /// Nur nicht gleiche Zeilen (höchstens 500).
    pub rows: Vec<Row>,
}

const SETPOINT_POINTS: [&str; 6] = ["gridSetpointW", "chargeCurrentA", "minSocPct", "maxDischargeW", "dvFeedInLimitW", "feedExcessDcPv"];

/// Klasse einer Entscheidung. Not-Halt, Neutralisierung, Sperren und DV/§14a sind immer Sicherheit.
pub fn classify(e: &WriteEvent) -> Class {
    let src = e.cause.source.as_str();
    if e.state_flags.not_halt
        || e.kind == Kind::Neutralize
        || matches!(e.outcome, Outcome::BlockedNothalt | Outcome::BlockedReadonly)
        || src.starts_with("emergency")
        || src.contains("paragraph14a")
        || src.starts_with("dv")
        || src.contains("negative_price")
        || src.contains("grid_connection")
        || src.contains("soc_floor")
    {
        return Class::Sicherheit;
    }
    if SETPOINT_POINTS.contains(&e.point.as_str()) || e.point == "dontFeedExcessAcPv" {
        return Class::Sollwert;
    }
    if e.target.device.starts_with("wallbox")
        || e.target.device.starts_with("heater")
        || e.target.device.starts_with("mypv")
        || e.target.device.starts_with("device")
    {
        return Class::Geraete;
    }
    Class::Anzeige
}

fn reached(e: &WriteEvent) -> bool {
    matches!(e.outcome, Outcome::Ok | Outcome::Error | Outcome::ShadowSuppressed)
}

fn show(e: &WriteEvent) -> String {
    format!("{:?} {:?} {:?}", e.outcome, e.value.eng, e.cause.source)
}

/// Toleranz je Einheit: W ±1 (Rundung), A ±0, sonst exakt.
/// Modus-Werte je Punkt (Victron-Profil): nie mit Toleranz vergleichen – 2704: −1 = unbegrenzt,
/// 0 = gesperrt; 2706: −1 = unbegrenzt.
pub fn default_sentinels() -> BTreeMap<String, Vec<f64>> {
    [("maxDischargeW", vec![-1.0, 0.0, 32767.0]), ("dvFeedInLimitW", vec![-1.0]), ("chargeCurrentA", vec![-1.0])]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
}

fn values_close(a: &EngValue, b: &EngValue, unit: Option<&str>, sentinels: &[f64]) -> (bool, bool) {
    match (a, b) {
        (EngValue::Number(x), EngValue::Number(y)) => {
            if x == y {
                (true, false)
            } else if sentinels.contains(x) || sentinels.contains(y) {
                (false, false)
            } else if unit == Some("W") && (x - y).abs() <= 1.0 {
                (true, true)
            } else {
                (false, false)
            }
        }
        _ => (a == b, false),
    }
}

fn key_str(k: &CompareKey) -> String {
    format!("{:?}/{}/{}/{}", k.loop_, k.seq, k.device, k.point)
}

/// Eine Entscheidung je Seite vergleichen.
fn judge(x: &WriteEvent, y: &WriteEvent, sentinels: &[f64]) -> (Verdict, String) {
    if reached(x) != reached(y) {
        let w = |e: &WriteEvent| if reached(e) { "schreibt" } else { "schreibt nicht" };
        return (Verdict::Abweichend, format!("Node {}, Rust {}", w(x), w(y)));
    }
    if !reached(x) && x.outcome != y.outcome {
        return (Verdict::Abweichend, format!("Grund verschieden: {:?} / {:?}", x.outcome, y.outcome));
    }
    match values_close(&x.value.eng, &y.value.eng, x.value.unit.as_deref(), sentinels) {
        (true, false) => (Verdict::Gleich, String::new()),
        (true, true) => (Verdict::Toleriert, "Rundung ±1 W".into()),
        _ => (Verdict::Abweichend, "Wert verschieden".into()),
    }
}

/// Bedeutungs-Ebene beider Seiten je Schlüssel vergleichen. Schatten-Ereignisse von Rust
/// (`shadow_suppressed`) entsprechen „hätte geschrieben“. Mehrere Entscheidungen je Schlüssel werden
/// in Reihenfolge verglichen; eine andere Anzahl ist eine Abweichung.
pub fn compare(node: &[WriteEvent], rust: &[WriteEvent]) -> Report {
    compare_with(node, rust, &default_sentinels())
}

pub fn compare_with(node: &[WriteEvent], rust: &[WriteEvent], sentinels: &BTreeMap<String, Vec<f64>>) -> Report {
    let sem = |v: &[WriteEvent]| -> BTreeMap<CompareKey, Vec<WriteEvent>> {
        let mut m: BTreeMap<CompareKey, Vec<WriteEvent>> = BTreeMap::new();
        for e in v.iter().filter(|e| e.layer == Layer::Semantic) {
            m.entry(e.compare_key()).or_default().push(e.clone());
        }
        m
    };
    let (n, r) = (sem(node), sem(rust));
    let mut rep = Report { node_events: node.len(), rust_events: rust.len(), ..Default::default() };
    let mut keys: Vec<&CompareKey> = n.keys().chain(r.keys()).collect();
    keys.sort();
    keys.dedup();
    rep.keys = keys.len();
    let empty: Vec<WriteEvent> = Vec::new();
    for k in keys {
        let (a, b) = (n.get(k).unwrap_or(&empty), r.get(k).unwrap_or(&empty));
        // Schwerste Klasse beider Seiten: Rust im Not-Halt gegen Node-Regel = Sicherheit.
        let class = a.iter().chain(b.iter()).map(classify).min().unwrap_or(Class::Anzeige);
        let sent = sentinels.get(&k.point).map(Vec::as_slice).unwrap_or(&[]);
        let (verdict, reason) = if a.is_empty() {
            (Verdict::Abweichend, "nur Rust".into())
        } else if b.is_empty() {
            (Verdict::Abweichend, "nur Node".into())
        } else if a.len() != b.len() {
            (Verdict::Abweichend, format!("Anzahl Entscheidungen Node {} / Rust {}", a.len(), b.len()))
        } else {
            let mut worst = (Verdict::Gleich, String::new());
            for (x, y) in a.iter().zip(b.iter()) {
                let v = judge(x, y, sent);
                let rank = |v: Verdict| match v {
                    Verdict::Gleich => 0,
                    Verdict::Toleriert => 1,
                    Verdict::Abweichend => 2,
                };
                if rank(v.0) > rank(worst.0) {
                    worst = v;
                }
            }
            worst
        };
        match verdict {
            Verdict::Gleich => rep.gleich += 1,
            Verdict::Toleriert => rep.toleriert += 1,
            Verdict::Abweichend => {
                rep.abweichend += 1;
                if class == Class::Sicherheit {
                    rep.safety_deviations += 1;
                }
            }
        }
        if verdict != Verdict::Gleich {
            *rep.by_class.entry(format!("{class:?}").to_lowercase()).or_default() += 1;
            if rep.rows.len() < 500 {
                rep.rows.push(Row { key: key_str(k), class, verdict, node: a.last().map(show), rust: b.last().map(show), reason });
            }
        }
    }
    rep
}

pub fn read_events(path: &Path) -> Result<Vec<WriteEvent>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut v = Vec::new();
    for (i, l) in std::io::BufReader::new(f).lines().enumerate() {
        let l = l.map_err(|e| e.to_string())?;
        if l.trim().is_empty() {
            continue;
        }
        v.push(dvhub_record::parse_line(&l).map_err(|e| format!("{}:{}: {e}", path.display(), i + 1))?);
    }
    Ok(v)
}

pub fn compare_files(node: &Path, rust: &Path) -> Result<Report, String> {
    Ok(compare(&read_events(node)?, &read_events(rust)?))
}

/// Liest eine wachsende NDJSON-Datei nach (Recorder-Strom von Node). Unvollständige letzte Zeilen
/// bleiben bis zum nächsten Aufruf liegen; Kürzen/Rotieren der Datei setzt auf den Anfang zurück.
pub struct Tail {
    path: std::path::PathBuf,
    pos: u64,
    partial: String,
    /// Datei-Identität (Gerät, Inode): bei Austausch per rename neu von vorn.
    ident: Option<(u64, u64)>,
}

impl Tail {
    pub fn new(path: &Path) -> Self {
        Self { path: path.to_path_buf(), pos: 0, partial: String::new(), ident: None }
    }

    /// Neue vollständige Zeilen seit dem letzten Aufruf.
    pub fn poll(&mut self) -> std::io::Result<Vec<String>> {
        use std::os::unix::fs::MetadataExt;
        let mut f = std::fs::File::open(&self.path)?;
        let md = f.metadata()?;
        let len = md.len();
        let ident = Some((md.dev(), md.ino()));
        if self.ident.is_some() && self.ident != ident {
            self.pos = 0;
            self.partial.clear();
        }
        self.ident = ident;
        if len < self.pos {
            self.pos = 0;
            self.partial.clear();
        }
        f.seek(std::io::SeekFrom::Start(self.pos))?;
        let mut buf = String::new();
        let n = std::io::Read::read_to_string(&mut f, &mut buf)?;
        self.pos += n as u64;
        self.partial.push_str(&buf);
        let mut out = Vec::new();
        while let Some(i) = self.partial.find('\n') {
            let line: String = self.partial.drain(..=i).collect();
            let line = line.trim_end().to_string();
            if !line.is_empty() {
                out.push(line);
            }
        }
        Ok(out)
    }
}
