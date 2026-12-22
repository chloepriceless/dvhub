//! Erwartete PV-Erzeugung je Kalendermonat aus den echten Dachflächen über die PVGIS-Schnittstelle der EU (JRC
//! `PVcalc`) – Node `pvgis-expected-production.js` @84694cce (WS3). Je Dachfläche ein Abruf, die Monatswerte werden
//! addiert und in `reference-data/pvgis-expected-production.json` abgelegt (Schlüssel: Hash der Eingaben, nur bei
//! geänderter Geometrie/Lage neu abrufen). Die Historie liest den Zwischenspeicher
//! ([`read_cached_pvgis_monthly`]) für die Abregelungs-Kennzahl; fehlt er, rechnet sie mit dem alten Schätzwert
//! (`pvPotentialKwhAnnual` × feste Monatsverteilung).
//!
//! Wirft nie: jeder Fehlerweg liefert `None` (Node: `null`), der Aufrufer fällt zurück.

use crate::jsv::{jn, number};
use crate::pv_strings::PvFetch;
use dvhub_config::js::prop;
use dvhub_types::js::{number_to_string, to_fixed};
use dvhub_types::jsdate::iso;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `PVGIS_BASE`.
pub const PVGIS_BASE: &str = "https://re.jrc.ec.europa.eu/api/v5_2/PVcalc";
/// `DEFAULT_LOSS_PCT`.
pub const DEFAULT_LOSS_PCT: f64 = 14.0;
/// `FETCH_TIMEOUT_MS`.
pub const FETCH_TIMEOUT_MS: u64 = 20_000;
/// Dateiname im Ordner `reference-data` des Datenordners.
pub const CACHE_FILE: &str = "pvgis-expected-production.json";

/// Pfad des Zwischenspeichers (Node `server.js` 535: `<DATA_DIR>/reference-data/pvgis-expected-production.json`).
pub fn cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join("reference-data").join(CACHE_FILE)
}

/// `azimuthDegToPvgisAspect`: DVhub 0=N, 90=O, 180=S, 270=W → PVGIS 0=S, −90=O, 90=W, ±180=N, auf [−180, 180].
pub fn azimuth_deg_to_pvgis_aspect(azimuth_deg: f64) -> f64 {
    let mut aspect = azimuth_deg - 180.0;
    if aspect > 180.0 {
        aspect -= 360.0;
    }
    if aspect < -180.0 {
        aspect += 360.0;
    }
    aspect
}

/// `JSON.stringify` einer Zahl (nicht endlich → `null`).
fn js_num(x: f64) -> String {
    if x.is_finite() { number_to_string(x) } else { "null".into() }
}

/// `pvgisInputsHash`: 16 Hex-Zeichen von SHA-256 über `JSON.stringify({lat, lon, lossPct, planes})` mit `toFixed(4)`
/// für Lage und nach `JSON.stringify` sortierten Flächen.
///
/// Node sortiert mit `localeCompare`, hier nach Bytes: für diese Texte (nur Ziffern, `.`, `,`, `-`, `}`) gleich, einzig
/// `,` gegen `-` an derselben Stelle ordnet ICU anders – bei diesen Schlüsseln nicht erreichbar.
pub fn pvgis_inputs_hash(lat: f64, lon: f64, planes: &[Value], loss_pct: f64) -> String {
    let mut rows: Vec<String> = planes
        .iter()
        .map(|p| {
            format!(
                "{{\"kwp\":{},\"tiltDeg\":{},\"azimuthDeg\":{}}}",
                js_num(number(prop(Some(p), "kwp"))),
                js_num(number(prop(Some(p), "tiltDeg"))),
                js_num(number(prop(Some(p), "azimuthDeg")))
            )
        })
        .collect();
    rows.sort();
    let norm = format!(
        "{{\"lat\":\"{}\",\"lon\":\"{}\",\"lossPct\":{},\"planes\":[{}]}}",
        to_fixed(lat, 4),
        to_fixed(lon, 4),
        js_num(loss_pct),
        rows.join(",")
    );
    let digest = Sha256::digest(norm.as_bytes());
    hex::encode(digest)[..16].to_string()
}

/// `planesWithGeometry`: Einträge mit `kwp > 0`, endlichem `tiltDeg` und `azimuthDeg` (alle als `Number(…)`).
pub fn planes_with_geometry(planes: Option<&Value>) -> Vec<Value> {
    let Some(Value::Array(a)) = planes else { return Vec::new() };
    a.iter()
        .filter(|p| {
            dvhub_config::js::truthy(Some(p))
                && number(prop(Some(p), "kwp")).is_finite()
                && number(prop(Some(p), "kwp")) > 0.0
                && number(prop(Some(p), "tiltDeg")).is_finite()
                && number(prop(Some(p), "azimuthDeg")).is_finite()
        })
        .cloned()
        .collect()
}

/// `forecastPlants(cfg)` = `visiblePlants(cfg.userEnergyPricing.pvPlants)`: ohne Einträge mit `sizeMissing === true`.
fn forecast_plants(cfg: &Value) -> Value {
    match cfg.pointer("/userEnergyPricing/pvPlants") {
        Some(Value::Array(a)) => {
            Value::Array(a.iter().filter(|p| prop(Some(p), "sizeMissing") != Some(&Value::Bool(true))).cloned().collect())
        }
        _ => Value::Array(Vec::new()),
    }
}

/// `resolvePlanesFromConfig`: zuerst die Strings aus `forecast.pv.strings`, sonst die PV-Anlagen mit Geometrie.
pub fn resolve_planes_from_config(cfg: &Value) -> Vec<Value> {
    let from_strings = planes_with_geometry(cfg.pointer("/forecast/pv/strings"));
    if !from_strings.is_empty() {
        return from_strings;
    }
    planes_with_geometry(Some(&forecast_plants(cfg)))
}

/// `encodeURIComponent(String(x))` für eine Zahl (nur Ziffern, `.`, `-`, `e`, `+`).
fn enc_num(x: f64) -> String {
    number_to_string(x).replace('+', "%2B")
}

/// `fetchPlaneMonthly`: 12 Monatswerte (Jan–Dez, kWh) einer Fläche oder `None` bei jedem Fehler.
async fn fetch_plane_monthly(
    fetch: &dyn PvFetch,
    base: &str,
    (lat, lon, kwp, tilt_deg, azimuth_deg, loss_pct): (f64, f64, f64, f64, f64, f64),
) -> Option<[f64; 12]> {
    let aspect = azimuth_deg_to_pvgis_aspect(azimuth_deg);
    let url = format!(
        "{base}?lat={}&lon={}&peakpower={}&loss={}&angle={}&aspect={}&outputformat=json",
        enc_num(lat),
        enc_num(lon),
        enc_num(kwp),
        enc_num(loss_pct),
        enc_num(tilt_deg),
        enc_num(aspect)
    );
    let res = fetch.get(&url, &[], FETCH_TIMEOUT_MS, false).await.ok()?;
    if !(200..300).contains(&res.status) {
        return None;
    }
    let data: Value = serde_json::from_str(&res.text).ok()?;
    let monthly = data.pointer("/outputs/monthly/fixed")?.as_array()?;
    if monthly.len() != 12 {
        return None;
    }
    let mut by_month = [0.0_f64; 12];
    for m in monthly {
        let idx = number(prop(Some(m), "month")) - 1.0;
        let e = number(prop(Some(m), "E_m"));
        // JS: `byMonth[idx] = e` – ein Bruch als Index legt nur eine Eigenschaft an, die Reihe bleibt unberührt.
        if (0.0..12.0).contains(&idx) && idx.fract() == 0.0 && e.is_finite() {
            by_month[idx as usize] = e;
        }
    }
    Some(by_month)
}

/// `Number(x.toFixed(d))`.
fn rounded(x: f64, digits: usize) -> f64 {
    to_fixed(x, digits).parse().unwrap_or(f64::NAN)
}

/// Ergebnis von [`compute_pvgis_monthly_production`] als JSON-Objekt in der Schlüsselreihenfolge von Node:
/// `{ monthly, annualKwh, perPlane, lat, lon, lossPct, inputsHash, fetchedAt }`.
pub async fn compute_pvgis_monthly_production(
    fetch: &dyn PvFetch,
    base: &str,
    lat: f64,
    lon: f64,
    planes: &Value,
    loss_pct: f64,
    now_ms: i64,
) -> Option<Value> {
    if !lat.is_finite() || !lon.is_finite() {
        return None;
    }
    let geo = planes_with_geometry(Some(planes));
    if geo.is_empty() {
        return None;
    }
    let mut monthly = [0.0_f64; 12];
    let mut per_plane = Vec::new();
    for p in &geo {
        let (kwp, tilt, az) = (number(prop(Some(p), "kwp")), number(prop(Some(p), "tiltDeg")), number(prop(Some(p), "azimuthDeg")));
        // Teilergebnis würde die Kennzahl verfälschen: sofort zurück auf den Rückfall.
        let pm = fetch_plane_monthly(fetch, base, (lat, lon, kwp, tilt, az, loss_pct)).await?;
        for i in 0..12 {
            monthly[i] += pm[i];
        }
        per_plane.push(json!({ "kwp": jn(kwp), "tiltDeg": jn(tilt), "azimuthDeg": jn(az), "annualKwh": jn(rounded(pm.iter().sum(), 1)) }));
    }
    let annual = rounded(monthly.iter().sum(), 1);
    let mut o = Map::new();
    o.insert("monthly".into(), Value::Array(monthly.iter().map(|v| jn(rounded(*v, 2))).collect()));
    o.insert("annualKwh".into(), jn(annual));
    o.insert("perPlane".into(), Value::Array(per_plane));
    o.insert("lat".into(), jn(lat));
    o.insert("lon".into(), jn(lon));
    o.insert("lossPct".into(), jn(loss_pct));
    o.insert("inputsHash".into(), json!(pvgis_inputs_hash(lat, lon, &geo, loss_pct)));
    o.insert("fetchedAt".into(), json!(iso(now_ms)));
    Some(Value::Object(o))
}

/// `readCachedPvgisMonthly({ cachePath, planes })`: die 12 Monatswerte oder `None`. Mit `planes` muss zusätzlich der
/// Hash der abgelegten Eingaben zu den heutigen Flächen passen.
pub fn read_cached_pvgis_monthly(cache_path: &Path, planes: Option<&Value>) -> Option<Vec<Value>> {
    let text = std::fs::read_to_string(cache_path).ok()?;
    let cached: Value = serde_json::from_str(&text).ok()?;
    let monthly = cached.get("monthly")?.as_array()?;
    if monthly.len() != 12 {
        return None;
    }
    if let Some(planes) = planes {
        let geo = planes_with_geometry(Some(planes));
        if geo.is_empty() {
            return None;
        }
        // `cached.lossPct ?? 14`.
        let loss = match cached.get("lossPct") {
            None | Some(Value::Null) => DEFAULT_LOSS_PCT,
            v => number(v),
        };
        let want = pvgis_inputs_hash(number(cached.get("lat")), number(cached.get("lon")), &geo, loss);
        if cached.get("inputsHash").and_then(Value::as_str) != Some(want.as_str()) {
            return None;
        }
    }
    Some(monthly.clone())
}

/// Stimmen die abgelegten Koordinaten und der Verlustfaktor mit den heutigen Eingaben überein?
fn cache_inputs_match(cache_path: &Path, lat: f64, lon: f64) -> bool {
    let Some(cached) = std::fs::read_to_string(cache_path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
        return false;
    };
    let loss = match cached.get("lossPct") {
        None | Some(Value::Null) => DEFAULT_LOSS_PCT,
        v => number(v),
    };
    number(cached.get("lat")) == lat && number(cached.get("lon")) == lon && loss == DEFAULT_LOSS_PCT
}

/// Monatswerte für die Historie (`history-runtime.js` 1129): `Number(b)`, nicht numerisch bleibt `NaN` (dort `|| 0`).
pub fn read_cached_monthly_numbers(cache_path: &Path) -> Option<Vec<f64>> {
    read_cached_pvgis_monthly(cache_path, None).map(|m| m.iter().map(|v| number(Some(v))).collect())
}

/// `createPvgisExpectedProductionService({ cachePath, getCfg, fetchImpl })`.
pub struct PvgisExpectedProduction {
    pub cache_path: PathBuf,
    pub get_cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    pub fetch: Arc<dyn PvFetch>,
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Vorgabe [`PVGIS_BASE`]; Tests setzen eine Attrappe auf 127.0.0.1.
    pub base: String,
}

impl PvgisExpectedProduction {
    /// `resolveInputs()` → (lat, lon, Flächen).
    pub fn resolve_inputs(&self) -> (f64, f64, Vec<Value>) {
        let cfg = (self.get_cfg)();
        let loc = cfg.pointer("/forecast/location");
        let loc = loc.filter(|v| dvhub_config::js::truthy(Some(v)));
        (number(loc.and_then(|l| l.get("latitude"))), number(loc.and_then(|l| l.get("longitude"))), resolve_planes_from_config(&cfg))
    }

    /// `refresh()`: rechnet und schreibt den Zwischenspeicher; ohne Netz, wenn er zur Geometrie passt.
    pub async fn refresh(&self) -> Value {
        let (lat, lon, planes) = self.resolve_inputs();
        if !lat.is_finite() || !lon.is_finite() || planes.is_empty() {
            return json!({ "ok": false, "skipped": "no location or no geometried pvPlants" });
        }
        let planes = Value::Array(planes);
        // Abweichung S13-Historie (auch in Node): der Hash der Ablage wird aus den abgelegten Koordinaten gebildet; ein
        // geänderter Standort ließe den alten Eintrag sonst dauerhaft gelten. Darum zusätzlich Standort und Verlust prüfen.
        if read_cached_pvgis_monthly(&self.cache_path, Some(&planes)).is_some() && cache_inputs_match(&self.cache_path, lat, lon) {
            return json!({ "ok": true, "cached": true });
        }
        let Some(result) =
            compute_pvgis_monthly_production(self.fetch.as_ref(), &self.base, lat, lon, &planes, DEFAULT_LOSS_PCT, (self.now_ms)()).await
        else {
            return json!({ "ok": false, "error": "pvgis fetch failed" });
        };
        let written = dvhub_core::disk::blocking(|| -> std::io::Result<()> {
            if let Some(dir) = self.cache_path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&self.cache_path, serde_json::to_string_pretty(&result).unwrap_or_default())
        });
        match written {
            Ok(()) => json!({ "ok": true, "cached": false, "annualKwh": result.get("annualKwh").cloned().unwrap_or(Value::Null) }),
            Err(e) => json!({ "ok": false, "error": format!("cache write failed: {e}") }),
        }
    }
}
