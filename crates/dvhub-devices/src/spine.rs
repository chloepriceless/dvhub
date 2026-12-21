//! SPiNE EnergyLink: Geräteliste der lokalen API (nur DVhub 1.1, A-P08-35). `GET /api/spine/devices` liest die im
//! SPiNE-Portal angelegten Geräte (`asset:*`) samt Messwerten und das Ergebnis der SPiNE-Netzsuche. Nur GET, nie
//! `/data/set` oder ein Suchlauf. Abgefragt wird nur auf Anforderung; die Antwort gilt [`CACHE`] lang (kleines Gerät).
//!
//! `DVHUB_SPINE_API`: Adresse der lokalen API, `auto` = `http://local-api` (Docker-Netz des EnergyLink), dann
//! `http://127.0.0.1` (Host-Netz); antwortet dort keine SPiNE-API, gilt `available: false`. Leer = kein EnergyLink, es geht
//! keine Anfrage hinaus.

use dvhub_core::Ctx;
use futures_util::{StreamExt, stream};
use serde_json::{Map, Value, json as j};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const CACHE: Duration = Duration::from_secs(15);
const TOTAL: Duration = Duration::from_secs(20);
const CALL: Duration = Duration::from_secs(6);
/// Einzelheiten eines gefundenen Geräts dauern am EnergyLink One 3–5 s (gemessen 14.12.2026).
const DETAIL_CALL: Duration = Duration::from_secs(20);
/// Antworten liegen bei wenigen KB (Schlüsselliste ~60 KB).
const MAX_BODY: usize = 1 << 20;
const PARALLEL: usize = 4;
const MAX_ASSETS: usize = 32;
const MAX_POINTS: usize = 240;
const MAX_DETAILS: usize = 16;

/// Letzte Netzsuche in Kurzform; Hersteller und Modell kommen aus [`DETAILS`] dazu.
#[derive(Clone)]
struct Scan {
    base: String,
    at: Value,
    found: usize,
    devices: Vec<Value>,
}
/// Gemerkte Antwort ohne Netzgeräte, dazu die Suche.
type Cached = Option<(Instant, String, Value, Option<Scan>)>;
/// Einzelheiten der Netzsuche, gültig für einen Suchlauf (`key` = Adresse und Zeit der Suche).
#[derive(Default)]
struct Details {
    key: String,
    running: bool,
    by_id: BTreeMap<String, Value>,
}
static DETAILS: std::sync::Mutex<Option<Details>> = std::sync::Mutex::new(None);

fn details() -> std::sync::MutexGuard<'static, Option<Details>> {
    DETAILS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

static LAST: tokio::sync::Mutex<Cached> = tokio::sync::Mutex::const_new(None);

/// Mögliche Adressen der lokalen API aus `DVHUB_SPINE_API`.
pub fn bases(setting: &str) -> Vec<String> {
    match setting.trim().trim_end_matches('/') {
        "" | "0" | "off" => vec![],
        "auto" => vec!["http://local-api".into(), "http://127.0.0.1".into()],
        s => vec![s.to_string()],
    }
}

/// Geräteliste für die Route; `setting` = Wert von `DVHUB_SPINE_API`.
pub async fn devices(ctx: &Ctx, setting: &str) -> Value {
    let bases = bases(setting);
    if bases.is_empty() {
        return j!({"ok": true, "available": false});
    }
    // Die Sperre hält über die Abfrage: gleichzeitige Aufrufe warten auf dasselbe Ergebnis.
    let mut last = LAST.lock().await;
    if let Some((at, s, v, scan)) = last.as_ref()
        && s == setting
        && at.elapsed() < CACHE
    {
        return with_network(ctx, v.clone(), scan.as_ref());
    }
    let (out, scan) = match tokio::time::timeout(TOTAL, read_all(ctx, &bases)).await {
        Ok(Ok((v, scan))) => (v, Some(scan)),
        // `auto` hat nie eine SPiNE-API gesehen: das ist kein EnergyLink.
        Ok(Err(e)) if setting.trim() == "auto" && details().is_none() && e != "timeout" => (j!({"ok": true, "available": false}), None),
        Ok(Err(e)) => (j!({"ok": false, "available": true, "error": e}), None),
        Err(_) => (j!({"ok": false, "available": true, "error": "timeout"}), None),
    };
    *last = Some((Instant::now(), setting.to_string(), out.clone(), scan.clone()));
    with_network(ctx, out, scan.as_ref())
}

async fn get(ctx: &Ctx, base: &str, path: &str, key: Option<&str>) -> Result<Value, String> {
    get_within(ctx, base, path, key, CALL).await
}

async fn get_within(ctx: &Ctx, base: &str, path: &str, key: Option<&str>, limit: Duration) -> Result<Value, String> {
    let mut url = reqwest::Url::parse(&format!("{base}{path}")).map_err(|_| "bad_url".to_string())?;
    if let Some(k) = key {
        url.query_pairs_mut().append_pair("key", k);
    }
    let rb = ctx.http.lan(reqwest::Method::GET, url.as_str()).map_err(|_| "bad_url".to_string())?;
    let mut res = rb.timeout(limit).send().await.map_err(|_| "unreachable".to_string())?;
    if !res.status().is_success() {
        return Err(format!("http_{}", res.status().as_u16()));
    }
    let mut body = Vec::new();
    while let Some(c) = res.chunk().await.map_err(|_| "unreachable".to_string())? {
        if body.len() + c.len() > MAX_BODY {
            return Err("too_large".into());
        }
        body.extend_from_slice(&c);
    }
    serde_json::from_slice(&body).map_err(|_| "invalid_json".to_string())
}

/// `asset:<art>:<nr>:<config|report>:<punkt>` → (`<art>:<nr>`, Bereich, Punkt).
fn split_key(k: &str) -> Option<(String, &str, &str)> {
    let mut p = k.strip_prefix("asset:")?.splitn(4, ':');
    let (cat, nr, area, name) = (p.next()?, p.next()?, p.next()?, p.next()?);
    nr.parse::<u32>().ok()?;
    Some((format!("{cat}:{nr}"), area, name))
}

/// Einzelne Phasen und Blindleistung bleiben weg (Zahl der Abfragen).
fn wanted(area: &str, name: &str) -> bool {
    match area {
        "config" => matches!(name, "name" | "role" | "capabilities"),
        "report" => !name.split(':').any(|s| matches!(s, "l1" | "l2" | "l3" | "reactive" | "generated" | "link")),
        _ => false,
    }
}

async fn read_all(ctx: &Ctx, bases: &[String]) -> Result<(Value, Scan), String> {
    let mut err = "unreachable".to_string();
    let mut found = None;
    for b in bases {
        match get(ctx, b, "/data/keys", None).await {
            // Nur die SPiNE-API antwortet mit `{"read":[…],"write":[…]}` (auf 127.0.0.1:80 kann anderes laufen).
            Ok(v) if v.get("read").is_some_and(Value::is_array) => {
                found = Some((b.as_str(), v));
                break;
            }
            Ok(_) => err = "not_spine".into(),
            Err(e) => err = e,
        }
    }
    let Some((base, keys)) = found else { return Err(err) };

    let mut points: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for k in keys["read"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if let Some((id, area, name)) = split_key(k)
            && wanted(area, name)
        {
            points.entry(id).or_default().push((format!("{area}/{name}"), k.to_string()));
        }
    }
    let mut truncated = points.len() > MAX_ASSETS;
    let mut jobs: Vec<(String, String, String)> =
        points.iter().take(MAX_ASSETS).flat_map(|(id, ps)| ps.iter().map(move |(n, k)| (id.clone(), n.clone(), k.clone()))).collect();
    // Namen und Steuerpunkte zuerst: die Obergrenze trifft höchstens Messwerte.
    jobs.sort_by_key(|(_, n, _)| !n.starts_with("config/"));
    truncated |= jobs.len() > MAX_POINTS;
    jobs.truncate(MAX_POINTS);
    let values: Vec<_> = stream::iter(jobs.into_iter().map(|(id, n, k)| async move {
        let v = get(ctx, base, "/data/get", Some(&k)).await;
        (id, n, v)
    }))
    .buffer_unordered(PARALLEL)
    .collect()
    .await;

    let mut assets: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for id in points.keys().take(MAX_ASSETS) {
        let (cat, nr) = id.split_once(':').unwrap_or((id, ""));
        let a = j!({"id": id, "category": cat, "instance": nr.parse::<u32>().ok(), "name": null, "role": null,
                    "reachable": null, "setpoints": [], "values": {}});
        if let Value::Object(a) = a {
            assets.insert(id.clone(), a);
        }
    }
    for (id, n, v) in values {
        let (Some(a), Ok(p)) = (assets.get_mut(&id), v) else { continue };
        let Some(value) = p.get("value").filter(|v| !v.is_null()) else { continue };
        match n.as_str() {
            "config/name" | "config/role" => {
                a.insert(n["config/".len()..].to_string(), value.clone());
            }
            "config/capabilities" => {
                if let Some(s) = value.get("setpoint").and_then(Value::as_object) {
                    a.insert("setpoints".into(), s.keys().cloned().collect());
                }
            }
            "report/reachable" => {
                a.insert("reachable".into(), value.clone());
            }
            _ => {
                if let Some(Value::Object(m)) = a.get_mut("values") {
                    let name = n.trim_start_matches("report/").to_string();
                    m.insert(name, j!({"value": value, "unit": p.get("unit"), "at": p.get("timestamp")}));
                }
            }
        }
    }
    let out = j!({
        "ok": true, "available": true, "base": base, "truncated": truncated,
        "assets": assets.into_values().map(Value::Object).collect::<Vec<_>>(),
    });
    Ok((out, read_scan(ctx, base).await))
}

/// Ergebnis der letzten SPiNE-Netzsuche: Geräte mit Modbus, SunSpec oder EEBUS, der Rest nur gezählt. Fehlt die Suche
/// (ältere Gerätesoftware), bleibt die Liste leer.
async fn read_scan(ctx: &Ctx, base: &str) -> Scan {
    let list = get(ctx, base, "/discovery/devices", None).await.unwrap_or_default();
    let list = list.as_array().cloned().unwrap_or_default();
    let others: Vec<&Value> = list.iter().filter(|d| d.get("self") != Some(&Value::Bool(true))).collect();
    let useful = |d: &&&Value| {
        let p = d.get("protocols").and_then(Value::as_array);
        p.is_some_and(|p| p.iter().any(|x| matches!(x.as_str(), Some("modbus" | "sunspec" | "eebus"))))
    };
    let devices: Vec<Value> = others.iter().filter(useful).map(|d| (*d).clone()).collect();
    let status = get(ctx, base, "/discovery/status", None).await.unwrap_or_default();
    let at = status.pointer("/scan/finished_at").or_else(|| status.pointer("/last/scan/finished_at")).cloned();
    Scan { base: base.to_string(), at: at.unwrap_or_default(), found: others.len(), devices }
}

/// Netzgeräte in die Antwort. Hersteller und Modell stehen nur in den Einzelheiten (höchstens [`MAX_DETAILS`] Geräte); die
/// kommen im Hintergrund nach, `detailsPending` sagt, dass welche fehlen.
fn with_network(ctx: &Ctx, mut out: Value, scan: Option<&Scan>) -> Value {
    let Some(Scan { base, at, found, devices: picked }) = scan else { return out };
    // Kennungen kommen aus dem Netz: nur harmlose Zeichen in den Pfad.
    let safe =
        |id: &str| !id.is_empty() && !id.contains("..") && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    let id_of = |d: &Value| d.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
    let (known, pending) = {
        let key = format!("{base} {at}");
        let mut g = details();
        let d = g.get_or_insert_with(Details::default);
        if d.key != key {
            *d = Details { key: key.clone(), ..Details::default() };
        }
        let missing: Vec<String> = picked.iter().take(MAX_DETAILS).map(id_of).filter(|id| safe(id) && !d.by_id.contains_key(id)).collect();
        if !missing.is_empty() && !d.running {
            d.running = true;
            tokio::spawn(load_details(ctx.clone(), base.clone(), key, missing.clone()));
        }
        (d.by_id.clone(), !missing.is_empty())
    };
    let mut network: Vec<Value> = picked
        .iter()
        .map(|d| {
            let more = known.get(&id_of(d)).unwrap_or(&Value::Null);
            let f = |k: &str| more.get(k).filter(|v| !v.is_null()).or_else(|| d.get(k)).cloned().unwrap_or(Value::Null);
            j!({"ip": f("ip"), "name": f("name"), "manufacturer": f("manufacturer"), "model": f("model"),
                "categories": f("categories"), "protocols": f("protocols"), "modbusPort": f("sunspec:port"),
                "modbusUnitId": f("sunspec:unit_id"), "present": f("state") == "present"})
        })
        .collect();
    network.sort_by_key(|d| (d["model"].is_null(), d["ip"].as_str().unwrap_or_default().to_string()));
    out["network"] = network.into();
    out["scan"] = j!({"at": at, "found": found});
    out["detailsPending"] = pending.into();
    out
}

/// Einzelheiten nacheinander holen (kleines Gerät). Ein Fehlschlag gilt als „nichts bekannt“ bis zur nächsten Suche.
async fn load_details(ctx: Ctx, base: String, key: String, ids: Vec<String>) {
    for id in ids {
        let v = get_within(&ctx, &base, &format!("/discovery/devices/{id}"), None, DETAIL_CALL).await.unwrap_or_default();
        let mut g = details();
        match g.as_mut() {
            Some(d) if d.key == key => d.by_id.insert(id, v),
            _ => return,
        };
    }
    if let Some(d) = details().as_mut().filter(|d| d.key == key) {
        d.running = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adressen_und_schluessel() {
        assert!(bases("").is_empty() && bases("0").is_empty());
        assert_eq!(bases("auto"), ["http://local-api", "http://127.0.0.1"]);
        assert_eq!(bases("http://10.0.0.5/ "), ["http://10.0.0.5"]);
        assert_eq!(split_key("asset:meter:2:report:active:power:+"), Some(("meter:2".into(), "report", "active:power:+")));
        assert_eq!(split_key("asset:meter:x:report:a"), None);
        assert_eq!(split_key("host:metric:report:memory:used"), None);
        assert!(wanted("report", "active:power:+") && !wanted("report", "active:power:l1:+"));
        assert!(wanted("config", "name") && !wanted("config", "hardware_id"));
    }
}
