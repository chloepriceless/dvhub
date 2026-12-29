//! Gesundheit je angebundenem System (Node `services/integrations-health-tracker.js` @84694cce) – Besitz `dvhub-api`.
//!
//! Im Speicher: Latenz-Ring (60), Fehler im 24-h-Fenster, Abstände der letzten Proben (7), letzte Probe,
//! Laufzeit seit Prozessstart, Firmware. Beim geordneten Beenden nach `integration_health_snapshots` gesichert,
//! beim Start wieder geladen (Laufzeit beginnt neu). Andere Pakete melden Proben über [`record_sample`]
//! (Verdrahtung `dvhub`, z. B. `EpexHooks::health`).

use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

const LATENCY_RING_CAP: usize = 60;
const HIST_RING_CAP: usize = 7;
const ERRORS_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
const RECENT_ERROR_WINDOW_MS: i64 = 15 * 60 * 1000;
const SCHEMA_VERSION: i64 = 1;
/// Börsenpreise holt DVhub nur wenige Male am Tag; nach gut einem Tag ohne Abruf stimmt etwas nicht.
const EPEX_MAX_AGE_MS: i64 = 26 * 60 * 60 * 1000;

#[derive(Debug, Clone, Default)]
struct SystemState {
    latency_ms: VecDeque<f64>,
    errors24h: VecDeque<i64>,
    last_sample_at: Option<i64>,
    /// Letzte gelungene Probe (nicht gesichert: nach dem Neustart füllt sie der erste Poll).
    last_ok_at: Option<i64>,
    /// Abfragetakt laut Quelle (`Sample::every_ms`).
    every_ms: Option<i64>,
    uptime_started_at: i64,
    firmware: Option<String>,
    hist: VecDeque<i64>,
}

/// Der Tracker (Einfügereihenfolge wie die Node-`Map`).
#[derive(Debug, Default)]
pub struct HealthTracker {
    state: Mutex<Vec<(String, SystemState)>>,
}

/// Eine Probe (Node `recordSample(system, { latencyMs, success, firmware })`).
#[derive(Debug, Clone, Default)]
pub struct Sample {
    pub latency_ms: Option<f64>,
    /// `Some(false)` zählt als Fehler; fehlt das Feld, nicht.
    pub success: Option<bool>,
    pub firmware: Option<String>,
    /// Abfragetakt der Quelle, falls er länger sein kann als die üblichen Sekunden (`meterPollMs`).
    pub every_ms: Option<i64>,
}

fn derive_status(system: &str, s: &SystemState, now: i64) -> (&'static str, &'static str) {
    let Some(last) = s.last_sample_at else { return ("err", "no_samples") };
    // Abweichung von Node: dort galt die 5-min-Grenze der Dauerabfragen auch hier, die Karte war fast immer rot.
    if system == "epex" {
        return match () {
            () if now - last > EPEX_MAX_AGE_MS => ("err", "stale"),
            () if s.errors24h.back() == Some(&last) => ("warn", "errors"),
            () => ("ok", "ok"),
        };
    }
    // Bei langem Abfragetakt (`meterPollMs`) liegt zwischen zwei Proben mehr als eine halbe Minute.
    let warn_after = s.every_ms.unwrap_or(0).saturating_mul(2).max(30 * 1000);
    let err_after = warn_after.saturating_mul(2).max(5 * 60 * 1000);
    // #60: die Anlage gilt nur mit frischen Werten als online; Fehlproben halten sie nicht am Leben.
    if system == "victron" {
        let age = s.last_ok_at.map_or(i64::MAX, |ok| now - ok);
        if age > err_after {
            return ("err", "stale");
        }
        if age > warn_after {
            return ("warn", "stale");
        }
    }
    if s.errors24h.len() > 10
        && let Some(e) = s.errors24h.back()
        && now - e < RECENT_ERROR_WINDOW_MS
    {
        return ("warn", "errors");
    }
    let age = now - last;
    if age > err_after {
        ("err", "stale")
    } else if age > warn_after {
        ("warn", "stale")
    } else {
        ("ok", "ok")
    }
}

impl HealthTracker {
    pub fn new() -> Self {
        Self::default()
    }

    fn with<R>(&self, f: impl FnOnce(&mut Vec<(String, SystemState)>) -> R) -> R {
        f(&mut self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// Node `recordSample` (leerer Name → nichts).
    pub fn record_sample(&self, system: &str, opts: &Sample, now: i64) {
        if system.is_empty() {
            return;
        }
        self.with(|st| {
            let i = match st.iter().position(|(k, _)| k == system) {
                Some(i) => i,
                None => {
                    st.push((system.to_string(), SystemState { uptime_started_at: now, ..SystemState::default() }));
                    st.len() - 1
                }
            };
            let s = &mut st[i].1;
            if let Some(last) = s.last_sample_at {
                s.hist.push_back(now - last);
                while s.hist.len() > HIST_RING_CAP {
                    s.hist.pop_front();
                }
            }
            s.last_sample_at = Some(now);
            if opts.success != Some(false) {
                s.last_ok_at = Some(now);
            }
            if opts.every_ms.is_some() {
                s.every_ms = opts.every_ms;
            }
            if let Some(l) = opts.latency_ms.filter(|l| l.is_finite() && *l >= 0.0) {
                s.latency_ms.push_back(l);
                while s.latency_ms.len() > LATENCY_RING_CAP {
                    s.latency_ms.pop_front();
                }
            }
            if opts.success == Some(false) {
                s.errors24h.push_back(now);
            }
            let cutoff = now - ERRORS_WINDOW_MS;
            while s.errors24h.front().is_some_and(|e| *e < cutoff) {
                s.errors24h.pop_front();
            }
            if let Some(fw) = opts.firmware.as_deref().filter(|f| !f.is_empty()) {
                s.firmware = Some(dvhub_config::js::utf16_prefix(fw, 64));
            }
        });
    }

    /// Node `snapshot()`.
    pub fn snapshot(&self, now: i64) -> Map<String, Value> {
        self.with(|st| {
            let mut out = Map::new();
            for (system, s) in st.iter() {
                let avg = if s.latency_ms.is_empty() {
                    Value::Null
                } else {
                    dvhub_config::js::num(js_round(s.latency_ms.iter().sum::<f64>() / s.latency_ms.len() as f64))
                };
                let (status, reason) = derive_status(system, s, now);
                out.insert(
                    system.clone(),
                    json!({
                        "latencyMs": avg,
                        "uptimeSec": ((now - s.uptime_started_at) / 1000).max(0),
                        "errors24h": s.errors24h.len(),
                        "lastSampleAt": s.last_sample_at.and_then(|t| dvhub_types::tz::iso_string(t as f64)),
                        "sampleIntervalHistogramMs": s.hist.iter().collect::<Vec<_>>(),
                        "firmware": s.firmware,
                        "status": status,
                        "statusReason": reason
                    }),
                );
            }
            out
        })
    }

    /// Sicherungs-Zeilen `(system, snapshot_jsonb)` wie Node `persistSnapshot`.
    pub fn persist_rows(&self, now: i64) -> Vec<(String, Value)> {
        let roll = self.snapshot(now);
        self.with(|st| {
            st.iter()
                .map(|(system, s)| {
                    let mut p = Map::new();
                    p.insert("version".into(), SCHEMA_VERSION.into());
                    if let Some(Value::Object(r)) = roll.get(system) {
                        for (k, v) in r {
                            p.insert(k.clone(), v.clone());
                        }
                    }
                    p.insert("_internalLatencyMs".into(), json!(s.latency_ms.iter().collect::<Vec<_>>()));
                    p.insert("_internalErrors24h".into(), json!(s.errors24h.iter().collect::<Vec<_>>()));
                    (system.clone(), Value::Object(p))
                })
                .collect()
        })
    }

    /// Node `loadSnapshot()` aus gelesenen Zeilen (fremde Schema-Versionen werden übergangen).
    pub fn load_rows(&self, rows: &[(String, Value)], now: i64) {
        self.with(|st| {
            for (system, snap) in rows {
                if snap.get("version").and_then(Value::as_i64) != Some(SCHEMA_VERSION) {
                    continue;
                }
                let arr = |k: &str| snap.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
                let lat: Vec<f64> = arr("_internalLatencyMs").iter().filter_map(Value::as_f64).collect();
                let errs: VecDeque<i64> = arr("_internalErrors24h")
                    .iter()
                    .filter_map(Value::as_f64)
                    .filter(|t| t.is_finite() && now as f64 - t < ERRORS_WINDOW_MS as f64)
                    .map(|t| t as i64)
                    .collect();
                let hist: Vec<i64> = arr("sampleIntervalHistogramMs").iter().filter_map(Value::as_f64).map(|t| t as i64).collect();
                let mut s = SystemState {
                    latency_ms: lat[lat.len().saturating_sub(LATENCY_RING_CAP)..].iter().copied().collect(),
                    errors24h: errs,
                    last_sample_at: snap.get("lastSampleAt").and_then(Value::as_str).and_then(crate::server_utils::parse_iso_ms),
                    uptime_started_at: now,
                    firmware: snap.get("firmware").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
                    hist: hist[hist.len().saturating_sub(HIST_RING_CAP)..].iter().copied().collect(),
                    last_ok_at: None,
                    every_ms: None,
                };
                match st.iter_mut().find(|(k, _)| k == system) {
                    // Der gesicherte Stand kommt nach den Migrationen: Proben seit dem Start sind jünger und gehen vor.
                    Some((_, live)) => {
                        s.latency_ms.append(&mut live.latency_ms);
                        s.errors24h.append(&mut live.errors24h);
                        s.hist.append(&mut live.hist);
                        s.last_sample_at = live.last_sample_at.or(s.last_sample_at);
                        s.last_ok_at = live.last_ok_at;
                        s.every_ms = live.every_ms;
                        s.firmware = live.firmware.take().or(s.firmware);
                        *live = s;
                    }
                    None => st.push((system.clone(), s)),
                }
            }
        });
    }
}

/// MQTT aus der lebenden Verbindung. Proben meldet dafür niemand; ein gesicherter Stand aus 1.0.x bliebe sonst für immer stehen.
pub fn mqtt_entry(connected: bool, connected_at: Option<i64>, now: i64) -> Value {
    let since = connected_at.filter(|_| connected).map(|t| ((now - t) / 1000).max(0));
    json!({
        "latencyMs": null,
        "uptimeSec": since,
        "errors24h": null,
        "lastSampleAt": null,
        "sampleIntervalHistogramMs": [],
        "firmware": null,
        "status": if connected { "ok" } else { "err" },
        "statusReason": if connected { "ok" } else { "disconnected" }
    })
}

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// Der Tracker des Prozesses (Node `ctx.healthTracker`).
pub fn tracker() -> &'static HealthTracker {
    static T: OnceLock<HealthTracker> = OnceLock::new();
    T.get_or_init(HealthTracker::new)
}

/// Probe melden (für die Verdrahtung in `dvhub`: `Arc::new(|ok, ms| record_sample("epex", …))`).
pub fn record_sample(system: &str, sample: &Sample, now_ms: i64) {
    tracker().record_sample(system, sample, now_ms);
}

/// Node `persistSnapshot()` – UPSERT je System; Fehler landen als `health_tracker_persist_error` im Protokoll.
pub async fn persist_snapshot(ctx: &dvhub_core::Ctx) {
    let Some(db) = ctx.db.clone() else { return };
    let rows = tracker().persist_rows(ctx.clock.now_ms());
    let conn = match db.conn().await {
        Ok(c) => c,
        Err(e) => {
            for (system, _) in &rows {
                crate::server_utils::push_log(
                    ctx,
                    "health_tracker_persist_error",
                    json!({ "system": system, "error": e.to_string() }),
                    None,
                    None,
                );
            }
            return;
        }
    };
    for (system, payload) in rows {
        let text = dvhub_config::js::stringify(Some(&payload));
        if let Err(e) = conn
            .execute(
                "INSERT INTO integration_health_snapshots (system, snapshot_jsonb, taken_at) VALUES ($1, $2::text::jsonb, NOW()) \
                 ON CONFLICT (system) DO UPDATE SET snapshot_jsonb = EXCLUDED.snapshot_jsonb, taken_at = EXCLUDED.taken_at",
                &[&system, &text],
            )
            .await
        {
            crate::server_utils::push_log(
                ctx,
                "health_tracker_persist_error",
                json!({ "system": system, "error": e.to_string() }),
                None,
                None,
            );
        }
    }
}

/// Node `loadSnapshot()` beim Start.
pub async fn load_snapshot(ctx: &dvhub_core::Ctx) {
    let Some(db) = ctx.db.clone() else { return };
    let res = async {
        let conn = db.conn().await.map_err(|e| e.to_string())?;
        let rows =
            conn.query("SELECT system, snapshot_jsonb::text FROM integration_health_snapshots", &[]).await.map_err(|e| e.to_string())?;
        Ok::<_, String>(
            rows.iter()
                .map(|r| (r.get::<_, String>(0), serde_json::from_str(&r.get::<_, String>(1)).unwrap_or(Value::Null)))
                .collect::<Vec<_>>(),
        )
    }
    .await;
    match res {
        Ok(rows) => tracker().load_rows(&rows, ctx.clock.now_ms()),
        Err(e) => crate::server_utils::push_log(ctx, "health_tracker_load_error", json!({ "error": e }), None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #60: „Online“ nur mit frischen Werten. Fehlproben zählen nicht als Lebenszeichen der Anlage.
    #[test]
    fn anlage_ohne_frische_werte_ist_nicht_online() {
        let t = HealthTracker::new();
        let t0 = 1_765_195_200_000;
        let probe = |ok: bool, at: i64| t.record_sample("victron", &Sample { success: Some(ok), ..Sample::default() }, at);
        let zustand = |at: i64| {
            let s = t.snapshot(at);
            (
                s["victron"]["status"].as_str().unwrap_or_default().to_string(),
                s["victron"]["statusReason"].as_str().unwrap_or_default().to_string(),
            )
        };
        probe(false, t0);
        assert_eq!(zustand(t0 + 1000), ("err".into(), "stale".into()), "nie ein Wert gekommen");
        probe(true, t0 + 5000);
        assert_eq!(zustand(t0 + 6000).0, "ok");
        for i in 1..=8 {
            probe(false, t0 + 5000 + i * 5000);
        }
        assert_eq!(zustand(t0 + 46_000), ("warn".into(), "stale".into()));
        probe(false, t0 + 5000 + 400_000);
        assert_eq!(zustand(t0 + 5000 + 401_000), ("err".into(), "stale".into()));
        probe(true, t0 + 500_000);
        assert_eq!(zustand(t0 + 501_000).0, "ok");
        // Ein später Fehlversuch macht alte Werte nicht wieder frisch.
        assert_eq!(zustand(t0 + 540_000), ("warn".into(), "stale".into()));
        probe(false, t0 + 550_000);
        assert_eq!(zustand(t0 + 551_000), ("warn".into(), "stale".into()));
    }

    /// Issue #60: bei langem Abfragetakt (`meterPollMs`) zählt der Takt, schon ab der ersten Probe.
    #[test]
    fn langer_abfragetakt_ist_nicht_veraltet() {
        let t = HealthTracker::new();
        let t0 = 1_765_195_200_000;
        let zustand = |at: i64| t.snapshot(at)["victron"]["status"].as_str().unwrap_or_default().to_string();
        let probe = |every: i64, at: i64| {
            t.record_sample("victron", &Sample { success: Some(true), every_ms: Some(every), ..Sample::default() }, at);
        };
        probe(60_000, t0);
        assert_eq!(zustand(t0 + 59_000), "ok");
        assert_eq!(zustand(t0 + 121_000), "warn");
        assert_eq!(zustand(t0 + 301_000), "err");
        probe(600_000, t0 + 400_000);
        assert_eq!(zustand(t0 + 990_000), "ok", "Takt 10 min");
        probe(1000, t0 + 1_000_000);
        assert_eq!(zustand(t0 + 1_031_000), "warn", "kurzer Takt: weiter 30 s");
    }

    /// Der gesicherte Stand kommt erst nach den Migrationen; Proben seit dem Start gelten weiter.
    #[test]
    fn gesicherter_stand_ueberschreibt_keine_frische_probe() {
        let t0 = 1_765_195_200_000;
        let alt = HealthTracker::new();
        alt.record_sample("victron", &Sample { success: Some(false), ..Sample::default() }, t0 - 3_600_000);
        let t = HealthTracker::new();
        t.record_sample("victron", &Sample { success: Some(true), ..Sample::default() }, t0);
        t.load_rows(&alt.persist_rows(t0 - 3_600_000), t0 + 1000);
        let s = t.snapshot(t0 + 2000);
        assert_eq!(s["victron"]["status"], "ok");
        assert_eq!(s["victron"]["errors24h"], 1, "Vorgeschichte ist übernommen");
    }

    #[test]
    fn proben_und_zustand_wie_node() {
        let t = HealthTracker::new();
        let t0 = 1_765_195_200_000;
        assert!(t.snapshot(t0).is_empty());
        t.record_sample(
            "victron",
            &Sample { latency_ms: Some(10.0), success: Some(true), firmware: Some("v3.50".into()), every_ms: None },
            t0,
        );
        t.record_sample("victron", &Sample { latency_ms: Some(21.0), success: Some(false), firmware: None, every_ms: None }, t0 + 5000);
        t.record_sample("", &Sample::default(), t0);
        let s = t.snapshot(t0 + 6000);
        let v = &s["victron"];
        assert_eq!(v["latencyMs"], 16); // round(15.5)
        assert_eq!(v["errors24h"], 1);
        assert_eq!(v["sampleIntervalHistogramMs"], json!([5000]));
        assert_eq!(v["firmware"], "v3.50");
        assert_eq!(v["uptimeSec"], 6);
        assert_eq!((v["status"].as_str(), v["statusReason"].as_str()), (Some("ok"), Some("ok")));
        assert_eq!(t.snapshot(t0 + 5000 + 31_000)["victron"]["status"], "warn");
        assert_eq!(t.snapshot(t0 + 5000 + 301_000)["victron"]["status"], "err");
        // Fehlerwelle: > 10 Fehler, letzter < 15 min → warn/errors, auch wenn frisch.
        for i in 0..11 {
            t.record_sample("mqtt", &Sample { success: Some(false), ..Sample::default() }, t0 + i);
        }
        assert_eq!(t.snapshot(t0 + 20)["mqtt"]["statusReason"], "errors");
        assert_eq!(t.snapshot(t0 + 16 * 60_000)["mqtt"]["statusReason"], "stale");
        // Sichern/Laden: Laufzeit beginnt neu, alte Fehler fallen aus dem Fenster.
        let rows = t.persist_rows(t0 + 6000);
        assert_eq!(rows[0].1["version"], 1);
        let u = HealthTracker::new();
        u.load_rows(&rows, t0 + ERRORS_WINDOW_MS + 10_000);
        let s = u.snapshot(t0 + ERRORS_WINDOW_MS + 10_000);
        assert_eq!(s["victron"]["errors24h"], 0);
        assert_eq!(s["victron"]["uptimeSec"], 0);
        assert_eq!(s["victron"]["latencyMs"], 16);
    }
}
