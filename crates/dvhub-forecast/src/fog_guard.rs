//! Nebelmodus der PV-Prognose, Dienstteil: merkt sich die Wettercodes, entscheidet je Ortstag, holt Gelerntes und Messwerte
//! aus der Ablage und liefert [`crate::pv_forecast`] den Faktor. Regeln und Zahlen stehen in [`crate::fog_mode`].
//!
//! Grundsatz: Fehlt etwas (Wetter, Standort, Datenbank) oder geht etwas schief, wird nicht gedämpft; die Prognose kommt
//! trotzdem. Geschrieben wird nur bei Änderung: eine Zeile je Tag, dazu höchstens stündlich geänderte pvnode-Codes.

use crate::accuracy_tracker::{filter_negative_price_slots, filter_offline_gaps, match_forecast_to_actuals};
use crate::env::Env;
use crate::fog_mode::{self as fm, HOUR_MS, Learned, SLOT_MS};
use crate::forecast::DbActuals;
use crate::forecast_store::ForecastStore;
use crate::js;
use crate::tz;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const FOG_SCHEMA_SQL: &str = include_str!("fog_schema.sql");
/// Länger darf die Entscheidung die Prognose nicht aufhalten.
const EVALUATE_TIMEOUT: Duration = Duration::from_secs(10);
const DAY_MS: i64 = 86_400_000;
/// Ab diesem Faktor gilt ein Tag als „nicht gesenkt“.
const NO_DAMPING: f64 = 0.995;
/// Ausgewertet wird ein Tag nur, wenn für mindestens diesen Anteil der hellen Viertelstunden Messwerte da sind.
const MIN_COVERAGE: f64 = 0.7;
const MIN_RAW_KWH: f64 = 0.1;
pub const PVNODE_WEATHER_KEEP_DAYS: i64 = 400;
/// Gelernt wird nur, wenn die Anlage mindestens diesen Anteil ihrer PV-Leistung (in %) einspeisen darf.
const MIN_EXPORT_PCT: i64 = 50;
const NOT_LEARNING: &str = "DVhub lernt nicht aus deinen Nebeltagen, weil deine Einspeisung auf weniger als die Hälfte der eingetragenen \
     PV-Leistung begrenzt ist: Bei vollem Akku wird die PV dann gedrosselt, und die Messwerte sind zu niedrig.";

/// Zeile `pv_fog_days`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FogDay {
    pub day: String,
    pub hours_open_meteo: Option<u8>,
    pub hours_pvnode: Option<u8>,
    pub source: Option<String>,
    pub fog: bool,
    pub start_factor: Option<f64>,
    pub factor: Option<f64>,
    pub raw_kwh: Option<f64>,
    pub actual_kwh: Option<f64>,
}

/// Stundenwert des pvnode-Wetters.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PvnodeHour {
    pub ts_ms: i64,
    pub weather_code: Option<i64>,
    pub temperature_c: Option<f64>,
    pub wind_speed_ms: Option<f64>,
    pub humidity_pct: Option<f64>,
    pub precipitation_mm: Option<f64>,
}

/// Ablage des Nebelmodus. Zeiten als ISO-Text, Tage als `YYYY-MM-DD`.
#[async_trait]
pub trait FogData: Send + Sync {
    fn is_ready(&self) -> bool;
    async fn load_days(&self, from_day: &str) -> Result<Vec<FogDay>, String>;
    async fn save_day(&self, d: &FogDay) -> Result<(), String>;
    async fn save_measured(&self, day: &str, raw_kwh: f64, actual_kwh: f64) -> Result<(), String>;
    /// Ungedämpfte Prognose aus den Schnappschüssen: `[{ts_utc, power_w}]`.
    async fn raw_forecast(&self, from: &str, to: &str) -> Result<Vec<Value>, String>;
    /// Gemessene PV-Leistung: `[{ts_utc, value_num}]` in W.
    async fn actuals(&self, from: &str, to: &str) -> Result<Vec<Value>, String>;
    /// Viertelstunden mit negativem Börsenpreis (dort wird abgeregelt).
    async fn negative_slots(&self, from: &str, to: &str) -> Result<HashSet<String>, String>;
    async fn save_pvnode_weather(&self, rows: &[(PvnodeHour, u8)]) -> Result<(), String>;
    async fn prune(&self) -> Result<(), String>;
}

pub struct DbFog {
    pub store: Arc<ForecastStore>,
    pub actuals: Arc<DbActuals>,
}

fn msg(e: crate::sql::DbError) -> String {
    e.message
}

fn num(v: Option<&Value>) -> Option<f64> {
    v.filter(|v| !v.is_null()).map(|v| js::number(Some(v))).filter(|n| n.is_finite())
}

fn hours(v: Option<&Value>) -> Option<u8> {
    num(v).map(|n| n.clamp(0.0, 24.0) as u8)
}

#[async_trait]
impl FogData for DbFog {
    fn is_ready(&self) -> bool {
        self.store.is_ready()
    }

    async fn load_days(&self, from_day: &str) -> Result<Vec<FogDay>, String> {
        let r = self
            .store
            .query(
                "SELECT to_char(day, 'YYYY-MM-DD') AS day_text, hours_open_meteo, hours_pvnode, source, fog, start_factor, factor,
                        raw_kwh, actual_kwh
                 FROM pv_fog_days WHERE day >= $1::text::date ORDER BY day",
                &[json!(from_day)],
            )
            .await
            .map_err(msg)?;
        Ok(r.rows
            .iter()
            .filter_map(|x| {
                Some(FogDay {
                    day: x.get("day_text")?.as_str()?.to_string(),
                    hours_open_meteo: hours(x.get("hours_open_meteo")),
                    hours_pvnode: hours(x.get("hours_pvnode")),
                    source: x.get("source").and_then(Value::as_str).map(str::to_string),
                    fog: x.get("fog") == Some(&Value::Bool(true)),
                    start_factor: num(x.get("start_factor")),
                    factor: num(x.get("factor")),
                    raw_kwh: num(x.get("raw_kwh")),
                    actual_kwh: num(x.get("actual_kwh")),
                })
            })
            .collect())
    }

    async fn save_day(&self, d: &FogDay) -> Result<(), String> {
        self.store
            .query(
                "INSERT INTO pv_fog_days (day, hours_open_meteo, hours_pvnode, source, fog, start_factor, factor)
                 VALUES ($1::text::date, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (day) DO UPDATE SET
                   hours_open_meteo = EXCLUDED.hours_open_meteo, hours_pvnode = EXCLUDED.hours_pvnode, source = EXCLUDED.source,
                   fog = EXCLUDED.fog, start_factor = EXCLUDED.start_factor, factor = EXCLUDED.factor, updated_at = NOW()",
                &[
                    json!(d.day),
                    json!(d.hours_open_meteo),
                    json!(d.hours_pvnode),
                    json!(d.source),
                    json!(d.fog),
                    json!(d.start_factor),
                    json!(d.factor),
                ],
            )
            .await
            .map(|_| ())
            .map_err(msg)
    }

    async fn save_measured(&self, day: &str, raw_kwh: f64, actual_kwh: f64) -> Result<(), String> {
        self.store
            .query(
                "UPDATE pv_fog_days SET raw_kwh = $2, actual_kwh = $3, updated_at = NOW() WHERE day = $1::text::date",
                &[json!(day), json!(raw_kwh), json!(actual_kwh)],
            )
            .await
            .map(|_| ())
            .map_err(msg)
    }

    async fn raw_forecast(&self, from: &str, to: &str) -> Result<Vec<Value>, String> {
        // `merged_raw` gibt es nur für gedämpfte Viertelstunden. Es zählt nur, wenn es aus demselben Schnappschuss stammt wie
        // `merged`: sonst blieb es von einem älteren Lauf übrig, nach dem der Nebel wieder abgemeldet wurde.
        let r = self
            .store
            .query(
                "SELECT m.slot_utc AS ts_utc, COALESCE(r.power_w, m.power_w) AS power_w
                 FROM forecast_snapshots m
                 LEFT JOIN forecast_snapshots r ON r.target_date = m.target_date AND r.slot_utc = m.slot_utc
                   AND r.layer = 'merged_raw' AND r.forecast_date = m.forecast_date
                 WHERE m.layer = 'merged' AND m.slot_utc >= $1::text::timestamptz AND m.slot_utc < $2::text::timestamptz
                   AND m.target_date BETWEEN ($1::text::timestamptz AT TIME ZONE 'UTC')::date AND ($2::text::timestamptz AT TIME ZONE 'UTC')::date
                 ORDER BY m.slot_utc",
                &[json!(from), json!(to)],
            )
            .await
            .map_err(msg)?;
        Ok(r.rows.into_iter().map(Value::Object).collect())
    }

    async fn actuals(&self, from: &str, to: &str) -> Result<Vec<Value>, String> {
        let rows = self.actuals.list("pv_total_w", &json!(from), &json!(to)).await?;
        Ok(rows.iter().map(|r| json!({ "ts_utc": r["start"], "value_num": r["powerW"] })).collect())
    }

    async fn negative_slots(&self, from: &str, to: &str) -> Result<HashSet<String>, String> {
        let r = self
            .store
            .query(
                "SELECT ts_utc, resolution_seconds FROM timeseries_samples
                 WHERE series_key = 'price_ct_kwh' AND value_num < 0
                   AND ts_utc >= $1::text::timestamptz - INTERVAL '1 hour' AND ts_utc < $2::text::timestamptz",
                &[json!(from), json!(to)],
            )
            .await
            .map_err(msg)?;
        let mut out = HashSet::new();
        for row in &r.rows {
            let Some(t) = js::ts_of(row.get("ts_utc")) else { continue };
            // Stundenpreise gelten für vier Viertelstunden.
            let n = (num(row.get("resolution_seconds")).unwrap_or(900.0) / 900.0).clamp(1.0, 4.0) as i64;
            out.extend((0..n).map(|i| js::iso(t + i * SLOT_MS)));
        }
        Ok(out)
    }

    async fn save_pvnode_weather(&self, rows: &[(PvnodeHour, u8)]) -> Result<(), String> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut params = Vec::with_capacity(rows.len() * 7);
        for (h, lead) in rows {
            params.extend([
                json!(js::iso(h.ts_ms)),
                json!(lead),
                json!(h.weather_code),
                json!(h.temperature_c),
                json!(h.wind_speed_ms),
                json!(h.humidity_pct),
                json!(h.precipitation_mm),
            ]);
        }
        let values: Vec<String> =
            (0..rows.len()).map(|i| format!("({})", (1..=7).map(|c| format!("${}", i * 7 + c)).collect::<Vec<_>>().join(", "))).collect();
        let sql = format!(
            "INSERT INTO pvnode_weather (ts_utc, lead_days, weather_code, temperature_c, wind_speed_ms, humidity_pct, precipitation_mm)
             VALUES {}
             ON CONFLICT (ts_utc, lead_days) DO UPDATE SET
               weather_code = EXCLUDED.weather_code, temperature_c = EXCLUDED.temperature_c, wind_speed_ms = EXCLUDED.wind_speed_ms,
               humidity_pct = EXCLUDED.humidity_pct, precipitation_mm = EXCLUDED.precipitation_mm, fetched_at = NOW()",
            values.join(", ")
        );
        self.store.query(&sql, &params).await.map(|_| ()).map_err(msg)
    }

    async fn prune(&self) -> Result<(), String> {
        let sql = format!("DELETE FROM pvnode_weather WHERE ts_utc < NOW() - INTERVAL '{PVNODE_WEATHER_KEEP_DAYS} days'");
        self.store.query(&sql, &[]).await.map(|_| ()).map_err(msg)
    }
}

/// Faktoren einer Entscheidung.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Damping {
    zone: String,
    /// Ortstag → Faktor; fehlt ein Tag, wird er nicht gedämpft.
    days: BTreeMap<String, f64>,
    /// Laufender Tag: ab wann welcher Faktor galt. Was schon vorbei ist, bleibt, wie es ausgeliefert wurde.
    live: Option<(String, Vec<(i64, f64)>)>,
}

impl Damping {
    pub fn is_none(&self) -> bool {
        self.days.is_empty()
    }

    pub fn factor(&self, ts_ms: i64) -> f64 {
        if self.days.is_empty() {
            return 1.0;
        }
        let day = tz::local_date(ts_ms, &self.zone);
        let Some(base) = self.days.get(&day) else { return 1.0 };
        self.live
            .as_ref()
            .filter(|(d, _)| *d == day)
            .and_then(|(_, steps)| steps.iter().rev().find(|(from, _)| *from <= ts_ms))
            .map_or(*base, |(_, f)| f.max(*base))
    }

    /// Gedämpfte Kopie der Zeilen `{ts_utc, power_w}`; ohne Nebeltag unverändert.
    pub fn apply(&self, raw: &[Value]) -> Vec<Value> {
        if self.is_none() {
            return raw.to_vec();
        }
        raw.iter()
            .map(|r| {
                let mut r = r.clone();
                let f = js::ts_of(r.get("ts_utc")).map_or(1.0, |t| self.factor(t));
                let p = js::number(r.get("power_w"));
                if f < 1.0 && p.is_finite() {
                    r["power_w"] = js::jnum(fm::damp(p, f));
                }
                r
            })
            .collect()
    }
}

#[derive(Default)]
struct Inner {
    open_meteo: BTreeMap<i64, i64>,
    pvnode: BTreeMap<i64, i64>,
    /// Zeilen ab gestern, wie zuletzt gespeichert bzw. geladen.
    days: BTreeMap<String, FogDay>,
    /// Geändert, aber noch nicht gespeichert (gespeichert werden nur heute und morgen).
    unsaved: BTreeSet<String>,
    /// `None` = noch nicht geladen, dann wird nicht gedämpft.
    learned: Option<Vec<Learned>>,
    live: Option<(String, Vec<(i64, f64)>)>,
    last: Damping,
    measured_on: Option<String>,
    logged: BTreeMap<String, (i64, i64)>,
    /// Letzter gemeldeter Fehler je Schritt.
    errors: BTreeMap<String, String>,
    /// Warum gerade nicht entschieden wird; `None` = alles da.
    missing: Option<&'static str>,
    evaluated: bool,
    /// Letzte Viertelstunde mit PV je Tag (danach ist der Hinweis für heute überholt).
    last_light: BTreeMap<String, i64>,
    pvnode_written: HashMap<(i64, u8), Option<i64>>,
    pvnode_written_at: Option<i64>,
}

pub struct FogGuard {
    env: Env,
    data: Arc<dyn FogData>,
    inner: Mutex<Inner>,
}

/// Nebelmodus eingeschaltet? Vorgabe „Automatisch“ (auch ohne den Schlüssel).
pub fn enabled(cfg: &Value) -> bool {
    cfg.pointer("/forecast/pv/fogMode").and_then(Value::as_str) != Some("off")
}

fn zone_of(cfg: &Value) -> String {
    cfg.pointer("/schedule/timezone").and_then(Value::as_str).filter(|z| tz::is_known_zone(z)).map_or_else(tz::process_tz, str::to_string)
}

fn latitude(cfg: &Value) -> Option<f64> {
    let loc = crate::weather_fetch::resolve_weather_location(cfg)?;
    Some(js::number(loc.get("lat"))).filter(|l| l.is_finite() && l.abs() <= 90.0)
}

fn percent(f: f64) -> i64 {
    dvhub_types::js::math_round(f * 100.0) as i64
}

/// Taugen die Messwerte zum Lernen? Bei kleiner Einspeisegrenze ist die PV mit vollem Akku gedrosselt: Ein Nebeltag, an dem doch die
/// Sonne kam, sähe dunkel aus, und der Fehler verstärkte sich selbst (weniger PV erwartet, mehr Netzladen, Akku früher voll).
fn may_learn(cfg: &Value) -> bool {
    let Some(limit_w) = dvhub_control::feed_in_cap::export_limit_w(cfg) else { return true };
    // Ganze Prozent, weil Grenze und Anlagengröße verschieden gerundet sind. Größe unbekannt: im Zweifel nicht lernen.
    crate::effective_pv::effective_pv_kwp(cfg).is_some_and(|kwp| percent(limit_w / (kwp * 1000.0)) >= MIN_EXPORT_PCT)
}

impl FogGuard {
    pub fn new(env: Env, data: Arc<dyn FogData>) -> Arc<Self> {
        Arc::new(Self { env, data, inner: Mutex::new(Inner::default()) })
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn error(&self, what: &str, e: &str) {
        let old = self.inner().errors.insert(what.into(), e.into());
        if old.as_deref() != Some(e) {
            self.env.log("pv_fog_error", json!({ "step": what, "error": e }));
        }
    }

    /// Wettercodes des letzten Open-Meteo-Abrufs (Beginn der Stunde → Code).
    pub fn note_open_meteo(&self, codes: BTreeMap<i64, i64>) {
        if !codes.is_empty() {
            self.inner().open_meteo = codes;
        }
    }

    /// Wetter aus der pvnode-Antwort: sofort für die Entscheidung merken, Änderungen nebenher speichern.
    pub fn note_pvnode(self: &Arc<Self>, hours: Vec<PvnodeHour>) {
        let now = self.env.now();
        let zone = zone_of(&self.env.cfg());
        let today = tz::local_date(now, &zone);
        let tomorrow = tz::add_days(&today, 1);
        let rows: Vec<(PvnodeHour, u8)> = {
            let mut i = self.inner();
            i.pvnode.retain(|t, _| *t >= now - 2 * DAY_MS);
            i.pvnode.extend(hours.iter().filter_map(|h| h.weather_code.map(|c| (h.ts_ms, c))));
            if !self.data.is_ready() || i.pvnode_written_at.is_some_and(|t| now - t < HOUR_MS) {
                return;
            }
            i.pvnode_written.retain(|(t, _), _| *t >= now - 2 * DAY_MS);
            let rows: Vec<_> = hours
                .into_iter()
                .filter_map(|h| {
                    let day = tz::local_date(h.ts_ms, &zone);
                    // Vergangene Stunden bleiben, wie sie zuletzt vorhergesagt waren.
                    let lead = if day == today && h.ts_ms + HOUR_MS > now {
                        0
                    } else if Some(&day) == tomorrow.as_ref() {
                        1
                    } else {
                        return None;
                    };
                    (i.pvnode_written.get(&(h.ts_ms, lead)) != Some(&h.weather_code)).then_some((h, lead))
                })
                .collect();
            if rows.is_empty() {
                return;
            }
            i.pvnode_written_at = Some(now);
            rows
        };
        let me = Arc::clone(self);
        tokio::spawn(async move {
            match me.data.save_pvnode_weather(&rows).await {
                Ok(()) => me.inner().pvnode_written.extend(rows.iter().map(|(h, l)| ((h.ts_ms, *l), h.weather_code))),
                Err(e) => me.error("pvnode_weather", &e),
            }
        });
    }

    async fn load(&self, today: &str) -> Result<(), String> {
        if self.inner().learned.is_some() {
            return Ok(());
        }
        let from = tz::add_days(today, -fm::LEARN_DAYS - 1).ok_or("Datum")?;
        let rows = self.data.load_days(&from).await?;
        let learned = rows
            .iter()
            .filter(|r| r.fog)
            .filter_map(|r| Some(Learned { day: r.day.clone(), q: fm::quotient(r.actual_kwh?, r.raw_kwh?)? }))
            .collect();
        let yesterday = tz::add_days(today, -1).unwrap_or_default();
        let mut i = self.inner();
        i.learned = Some(learned);
        for r in rows.into_iter().filter(|r| r.day >= yesterday) {
            // Was in dieser Laufzeit schon entschieden wurde, ist neuer als die Ablage.
            i.days.entry(r.day.clone()).or_insert(r);
        }
        Ok(())
    }

    /// Entscheidet für alle Tage der ungedämpften Reihe `raw` (`{ts_utc, power_w}`). Hält die Prognose nie auf: nach 10 s
    /// oder bei einem Fehler gilt der letzte Stand bzw. keine Dämpfung.
    pub async fn evaluate(&self, raw: &[Value]) -> Damping {
        match tokio::time::timeout(EVALUATE_TIMEOUT, self.evaluate_inner(raw)).await {
            Ok(d) => d,
            Err(_) => {
                self.error("evaluate", "Zeitgrenze");
                self.inner().last.clone()
            }
        }
    }

    fn none(&self, why: Option<&'static str>) -> Damping {
        let mut i = self.inner();
        i.last = Damping::default();
        i.live = None;
        // Beim nächsten Mal neu aus der Ablage holen.
        i.days.clear();
        i.unsaved.clear();
        i.learned = None;
        i.logged.clear();
        i.missing = why;
        i.evaluated = why.is_some();
        Damping::default()
    }

    async fn evaluate_inner(&self, raw: &[Value]) -> Damping {
        let cfg = self.env.cfg();
        if !enabled(&cfg) {
            return self.none(None);
        }
        let Some(lat) = latitude(&cfg) else { return self.none(Some("kein Standort eingetragen")) };
        if !self.data.is_ready() {
            return self.none(Some("keine Datenbank"));
        }
        let now = self.env.now();
        let zone = zone_of(&cfg);
        let today = tz::local_date(now, &zone);
        if let Err(e) = self.load(&today).await {
            self.error("load", &e);
            return self.none(Some("Datenbank nicht lesbar"));
        }
        let series: BTreeMap<i64, f64> = raw
            .iter()
            .filter_map(|r| Some((js::ts_of(r.get("ts_utc"))?, js::number(r.get("power_w")))))
            .filter(|(_, p)| p.is_finite())
            .collect();
        let mut last_light: BTreeMap<String, i64> = BTreeMap::new();
        let mut peak_today = 0.0_f64;
        for (t, p) in &series {
            let day = tz::local_date(*t, &zone);
            if day == today {
                peak_today = peak_today.max(*p);
            }
            if *p > 0.0 && day >= today {
                last_light.insert(day, *t);
            }
        }
        let base_today = self.decide(&last_light, lat, &zone, &today, may_learn(&cfg));
        self.follow_today(base_today, &series, peak_today, &today, now).await;
        let save_until = tz::add_days(&today, 1).unwrap_or_default();
        let open: Vec<FogDay> = {
            let i = self.inner();
            i.unsaved.iter().filter(|d| **d <= save_until).filter_map(|d| i.days.get(d).cloned()).collect()
        };
        for d in open {
            match self.data.save_day(&d).await {
                Ok(()) => {
                    self.inner().unsaved.remove(&d.day);
                }
                // Bleibt offen und wird beim nächsten Mal noch einmal versucht; gedämpft wird trotzdem.
                Err(e) => self.error("save_day", &e),
            }
        }
        self.finish(last_light, &zone, &today)
    }

    /// Nebeltage bestimmen. Liefert den Faktor für heute.
    fn decide(&self, light: &BTreeMap<String, i64>, lat: f64, zone: &str, today: &str, learn: bool) -> Option<f64> {
        let mut i = self.inner();
        let om = fm::count_fog_hours(&i.open_meteo, zone);
        let pn = fm::count_fog_hours(&i.pvnode, zone);
        let yesterday = tz::add_days(today, -1).unwrap_or_default();
        i.days.retain(|d, _| *d >= yesterday);
        i.missing = Some("noch keine Wetterdaten");
        i.unsaved.retain(|d| *d >= yesterday);
        for day in light.keys() {
            let old = i.days.get(day).cloned();
            // Heute gilt, was am Vortag oder seither gemeldet war: verschwindet die Meldung am Tag selbst, war der Nebel oft
            // trotzdem da (Rückrechnung: 9,25 statt 9,8 kWh). Scheint die Sonne, nimmt `follow_today` die Dämpfung zurück.
            let merged = |c: Option<&fm::DayCount>, old: Option<u8>| {
                let new = c.filter(|c| c.known >= fm::MIN_KNOWN_HOURS).map(|c| c.fog);
                if day == today { new.max(old) } else { new.or(old) }
            };
            let hours_om = merged(om.get(day), old.as_ref().and_then(|o| o.hours_open_meteo));
            let hours_pn = merged(pn.get(day), old.as_ref().and_then(|o| o.hours_pvnode));
            let (hours, source) = match (hours_om, hours_pn) {
                (Some(h), _) => (h, "open_meteo"),
                (None, Some(h)) => (h, "pvnode"),
                _ => continue,
            };
            i.missing = None;
            let fog = hours >= fm::MIN_FOG_HOURS;
            let start = fog.then(|| fm::noon_height_deg(lat, day).map(fm::start_value)).flatten();
            let learned = i.learned.as_deref().filter(|_| learn).unwrap_or_default();
            let factor = start.map(|s| fm::learned_factor(s, day, learned));
            let new = FogDay {
                day: day.clone(),
                hours_open_meteo: hours_om,
                hours_pvnode: hours_pn,
                source: Some(source.into()),
                fog,
                start_factor: start,
                factor,
                raw_kwh: old.as_ref().and_then(|o| o.raw_kwh),
                actual_kwh: old.as_ref().and_then(|o| o.actual_kwh),
            };
            if old.as_ref() != Some(&new) {
                i.unsaved.insert(day.clone());
                i.days.insert(day.clone(), new);
            }
        }
        i.days.get(today).and_then(|d| d.factor)
    }

    /// Laufender Nebeltag: kommt die Sonne durch (oder hat sich der Dienst selbst korrigiert), wird weniger gedämpft.
    async fn follow_today(&self, base: Option<f64>, series: &BTreeMap<i64, f64>, peak: f64, today: &str, now: i64) {
        let Some(base) = base.filter(|b| *b < NO_DAMPING) else {
            self.inner().live = None;
            return;
        };
        let current = {
            let mut i = self.inner();
            if i.live.as_ref().is_none_or(|(d, _)| d != today) {
                i.live = Some((today.to_string(), Vec::new()));
            }
            i.live.as_ref().and_then(|(_, s)| s.last().map(|x| x.1)).unwrap_or(base).max(base)
        };
        let none = HashSet::new();
        // Reicht die Prognose im Fenster nicht aus (nachts, früh, spät), braucht es keine Abfrage.
        if fm::recent_ratio(series, series, &none, now, peak).is_none() {
            return;
        }
        let end = now.div_euclid(SLOT_MS) * SLOT_MS;
        let (from, to) = (js::iso(end - fm::WINDOW_SLOTS * SLOT_MS), js::iso(end));
        let actual = match self.data.actuals(&from, &to).await {
            Ok(a) => a,
            Err(e) => return self.error("actuals", &e),
        };
        let skip: HashSet<i64> = match self.data.negative_slots(&from, &to).await {
            Ok(s) => s.iter().filter_map(|t| js::ts_of(Some(&json!(t)))).collect(),
            Err(e) => return self.error("prices", &e),
        };
        let actual: BTreeMap<i64, f64> = actual
            .iter()
            .filter_map(|r| Some((js::ts_of(r.get("ts_utc"))?, js::number(r.get("value_num")))))
            .filter(|(_, p)| p.is_finite())
            .collect();
        let next = fm::effective_factor(base, current, fm::recent_ratio(series, &actual, &skip, now, peak));
        if (next - current).abs() > 1e-9
            && let Some((_, steps)) = self.inner().live.as_mut()
        {
            steps.retain(|(t, _)| *t < end);
            steps.push((end, next));
        }
    }

    fn finish(&self, last_light: BTreeMap<String, i64>, zone: &str, today: &str) -> Damping {
        let (d, news) = {
            let mut i = self.inner();
            let days: BTreeMap<String, f64> =
                i.days.values().filter_map(|d| d.factor.filter(|f| *f < NO_DAMPING).map(|f| (d.day.clone(), f))).collect();
            let d = Damping { zone: zone.to_string(), days, live: i.live.clone() };
            i.last = d.clone();
            i.last_light = last_light;
            i.evaluated = true;
            // Protokoll nur, wenn sich für heute oder später etwas ändert.
            let live = i.live.as_ref().filter(|(x, _)| x == today).and_then(|(_, s)| s.last().map(|x| x.1));
            let state: BTreeMap<String, (i64, i64)> = d
                .days
                .iter()
                .filter(|(day, _)| day.as_str() >= today)
                .map(|(day, f)| (day.clone(), (percent(*f), percent(if day == today { live.unwrap_or(*f).max(*f) } else { *f }))))
                .collect();
            i.logged.retain(|day, _| day.as_str() >= today);
            let news = (state != i.logged).then(|| {
                let mut list: Vec<Value> = Vec::new();
                for (day, v) in &state {
                    if i.logged.get(day) != Some(v) {
                        let row = i.days.get(day);
                        let hours = row.and_then(|r| r.hours_open_meteo.or(r.hours_pvnode));
                        list.push(json!({ "day": day, "fogHours": hours, "factorPct": v.0, "effectivePct": v.1, "source": row.and_then(|r| r.source.clone()) }));
                    }
                }
                for day in i.logged.keys().filter(|day| !state.contains_key(*day)) {
                    list.push(json!({ "day": day, "factorPct": 100, "effectivePct": 100, "reason": "nicht mehr gemeldet" }));
                }
                list
            });
            i.logged = state;
            (d, news)
        };
        if let Some(list) = news {
            self.env.log("pv_fog_mode", json!({ "days": list }));
        }
        d
    }

    /// Letzte Entscheidung (für bereits gespeicherte Rohzeilen).
    pub fn last(&self) -> Damping {
        self.inner().last.clone()
    }

    /// Zurzeit wirksamer Faktor für heute (0) oder einen der nächsten Tage.
    pub fn day_factor(&self, ahead: i64) -> f64 {
        let now = self.env.now();
        let i = self.inner();
        if ahead == 0 {
            return i.last.factor(now);
        }
        let zone = zone_of(&self.env.cfg());
        tz::add_days(&tz::local_date(now, &zone), ahead).and_then(|d| i.last.days.get(&d).copied()).unwrap_or(1.0)
    }

    /// Einmal am Tag ab 00:30 Ortszeit: die vergangenen Tage auswerten (ungedämpfte Prognose gegen Messung) und neu lernen.
    pub async fn daily(&self) {
        if !self.data.is_ready() {
            return;
        }
        let cfg = self.env.cfg();
        let zone = zone_of(&cfg);
        let now = self.env.now();
        let today = tz::local_date(now, &zone);
        if tz::local_minute_of_day(now, &zone) < 30 || self.inner().measured_on.as_deref() == Some(&today) {
            return;
        }
        if let Err(e) = self.data.prune().await {
            self.error("prune", &e);
        }
        if enabled(&cfg)
            && let Err(e) = self.measure_open_days(&zone, &today).await
        {
            return self.error("measure", &e);
        }
        self.inner().measured_on = Some(today);
    }

    async fn measure_open_days(&self, zone: &str, today: &str) -> Result<(), String> {
        let from = tz::add_days(today, -fm::LEARN_DAYS - 1).ok_or("Datum")?;
        let rows = self.data.load_days(&from).await?;
        let mut done = false;
        for r in rows.iter().filter(|r| r.day.as_str() < today && r.actual_kwh.is_none()) {
            if let Some((raw, actual)) = self.measure(&r.day, zone).await? {
                self.data.save_measured(&r.day, raw, actual).await?;
                done = true;
            }
        }
        if done {
            self.inner().learned = None;
            self.load(today).await?;
        }
        Ok(())
    }

    /// Tagessummen (kWh) über dieselben Viertelstunden, ohne Negativpreise und Ausfälle. `None`: zu wenig Werte.
    async fn measure(&self, day: &str, zone: &str) -> Result<Option<(f64, f64)>, String> {
        let next = tz::add_days(day, 1).ok_or("Datum")?;
        let ms = |d: &str| tz::local_midnight(d, zone).map(|x| js::iso(x.0)).ok_or("Datum");
        let (from, to) = (ms(day)?, ms(&next)?);
        let raw = self.data.raw_forecast(&from, &to).await?;
        let actual = self.data.actuals(&from, &to).await?;
        let neg = self.data.negative_slots(&from, &to).await?;
        let light = |rows: &[Value], key: &str| rows.iter().filter(|r| js::number(r.get(key)) > 0.0).count();
        let expected = light(&raw, "power_w");
        let m = filter_negative_price_slots(&filter_offline_gaps(&match_forecast_to_actuals(&raw, &actual)?), Some(&neg))?;
        if expected == 0 || (light(&m, "forecasted") as f64) < MIN_COVERAGE * expected as f64 {
            return Ok(None);
        }
        let sum = |key: &str| m.iter().map(|r| js::number(r.get(key))).filter(|p| p.is_finite()).sum::<f64>() / 4000.0;
        let (r, a) = (sum("forecasted"), sum("actual"));
        Ok((r >= MIN_RAW_KWH).then_some((r, a)))
    }

    /// `meta.nebel` für `/api/forecast`; `None`: aus oder noch nichts entschieden.
    pub fn status(&self) -> Option<Value> {
        let cfg = self.env.cfg();
        if !enabled(&cfg) {
            return None;
        }
        let now = self.env.now();
        let today = tz::local_date(now, &zone_of(&cfg));
        let i = self.inner();
        if !i.evaluated {
            return None;
        }
        let mut days = Vec::new();
        let mut parts: Vec<String> = Vec::new();
        let mut sun = false;
        for d in i.days.values().filter(|d| d.fog && d.day >= today) {
            let hours = if d.source.as_deref() == Some("pvnode") { d.hours_pvnode } else { d.hours_open_meteo }.unwrap_or(0);
            let from = if d.source.as_deref() == Some("pvnode") { "pvnode" } else { "Open-Meteo" };
            let f = d.factor.unwrap_or(1.0);
            let is_today = d.day == today;
            let eff = if is_today { i.last.factor(now) } else { f };
            let base = format!("Nebel an {hours} von 9 Stunden gemeldet ({from})");
            let grund = if f >= NO_DAMPING {
                format!("{base}, die Sonne steht aber hoch genug")
            } else if eff > f + 1e-9 {
                format!("{base}, die Anlage liefert aber mehr als erwartet")
            } else {
                base
            };
            days.push(json!({ "tag": d.day, "stunden": hours, "faktor": js::jnum(percent(f) as f64 / 100.0),
                "wirksam": js::jnum(percent(eff) as f64 / 100.0), "grund": grund }));
            if f >= NO_DAMPING || (is_today && i.last_light.get(&d.day).is_none_or(|t| *t < now)) {
                continue;
            }
            let less = 100 - percent(eff);
            if less <= 0 {
                sun = true;
                continue;
            }
            let ahead = tz::day_number(&d.day).zip(tz::day_number(&today)).map(|(a, b)| a - b);
            let name = match ahead {
                Some(0) => "heute".to_string(),
                Some(1) => "morgen".to_string(),
                Some(2) => "übermorgen".to_string(),
                _ => {
                    let (_, m, t) = tz::parse_date(&d.day).unwrap_or_default();
                    format!("den {t}.{m}.")
                }
            };
            parts.push(format!("für {name} um {less} %"));
        }
        let hint = match parts.split_last() {
            Some((last, [])) => Some(format!("Nebel erwartet: PV-Prognose {last} gesenkt")),
            Some((last, rest)) => Some(format!("Nebel erwartet: PV-Prognose {} und {last} gesenkt", rest.join(", "))),
            None if sun => Some("Nebel war gemeldet, aber die Sonne kommt durch: PV-Prognose für heute nicht mehr gesenkt".to_string()),
            None => None,
        };
        let no_learning = (!may_learn(&cfg)).then_some(NOT_LEARNING);
        Some(json!({ "tage": days, "hinweis": hint, "grund": i.missing, "lernhinweis": no_learning }))
    }
}
