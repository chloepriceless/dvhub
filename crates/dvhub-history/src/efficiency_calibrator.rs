//! `services/inverter-efficiency/calibrator.js` @84694cce – hält die kalibrierte Wechselrichter-Kurve aktuell.
//!
//! Läuft nach jedem Tagesjob: liest das 180-Tage-Fenster bis zum Ende der zuletzt abgeschlossenen 30-Tage-Periode
//! ([`crate::efficiency_curve::curve_window`]), rechnet die Kurve und meldet nur bei echter Änderung (`curveHash` oder
//! `status`). Das letzte Ergebnis liegt in `<Datenordner>/inverter-curve.json` (wie Node), damit nach einem Neustart
//! sofort wieder dieselbe Kurve gilt.

use crate::efficiency_curve::{curve_window, fit_inverter_curve};
use crate::efficiency_daily::{PushLog, local_date_string, nominal_inverter_power_w, time_zone_of};
use crate::pg::{DbResult, Sql};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Mutex;

/// `CURVE_ROWS_SQL`.
pub const CURVE_ROWS_SQL: &str = "
SELECT to_char(day, 'YYYY-MM-DD') AS day, bin, ac_wh, dc_wh, seconds
FROM inverter_efficiency_bins_daily
WHERE day >= $1::date AND day <= $2::date
ORDER BY day, bin";

/// Dateiname im Datenordner (Node `path.join(DATA_DIR, 'inverter-curve.json')`).
pub const CURVE_FILE: &str = "inverter-curve.json";

/// `createInverterCurveCalibrator({ getDb, getCfg, filePath, onChange, pushLog })`. `onChange` ruft der Aufrufer, wenn
/// [`Self::refresh`] `changed: true` meldet.
pub struct InverterCurveCalibrator {
    current: Mutex<Option<Value>>,
    file: Option<PathBuf>,
}

impl InverterCurveCalibrator {
    /// Liest die zuletzt gespeicherte Kurve (fehlt/kaputt → keine).
    pub fn new(file: Option<PathBuf>) -> Self {
        let current = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| serde_json::from_str::<Value>(&t).ok());
        Self { current: Mutex::new(current), file }
    }

    /// `get()`.
    pub fn get(&self) -> Option<Value> {
        self.current.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// `refresh({ now })` → `{ changed, curve }` bzw. `{ skipped: 'no database' }`. Ein Datenbankfehler geht an den
    /// Aufrufer (Node: Ablehnung, `server.js` protokolliert `inverter_efficiency_daily_error`).
    pub async fn refresh(&self, db: Option<&dyn Sql>, cfg: &Value, now_ms: i64, log: &PushLog<'_>) -> DbResult<(bool, Value)> {
        let Some(db) = db else { return Ok((false, json!({ "skipped": "no database" }))) };
        let tz = time_zone_of(cfg);
        let yesterday = local_date_string(now_ms - 86_400_000, &tz);
        let window = curve_window(&yesterday).ok_or_else(|| crate::pg::DbError::msg("Invalid time value"))?;
        let res = db.query(CURVE_ROWS_SQL, &[json!(window.0), json!(window.1)]).await?;
        let pnom = crate::jsv::jn(nominal_inverter_power_w(Some(cfg)));
        let fit = fit_inverter_curve(&res.rows, &pnom, Some((&window.0, &window.1)));
        let mut current = fit.clone();
        if let Some(m) = current.as_object_mut() {
            m.insert("computedAt".into(), json!(crate::jsv::iso(now_ms)));
        }
        let (prev_hash, prev_status) = {
            let mut cur = self.current.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev =
                cur.as_ref().map(|c| (c.get("curveHash").cloned().unwrap_or(Value::Null), c.get("status").cloned().unwrap_or(Value::Null)));
            *cur = Some(current.clone());
            prev.unwrap_or((Value::Null, Value::Null))
        };
        if let Some(path) = &self.file {
            let tmp = PathBuf::from(format!("{}.tmp", path.display()));
            let text = dvhub_config::js::stringify_pretty(&current);
            if let Err(e) = dvhub_core::disk::blocking(|| std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path))) {
                log("inverter_curve_persist_error", json!({ "error": e.to_string() }));
            }
        }
        let changed = fit["curveHash"] != prev_hash || fit["status"] != prev_status;
        if changed {
            log(
                "inverter_curve_updated",
                json!({
                    "status": fit["status"], "reason": fit["reason"], "days": fit["days"], "hours": fit["hours"],
                    "points": fit["points"].as_array().map_or(0, Vec::len), "referenceEta": fit["referenceEta"],
                    "curveHash": fit["curveHash"],
                }),
            );
        }
        Ok((changed, current))
    }
}

/// `effectiveInverterCurve(cfg, curve)`: nur bei `status: 'ok'` mit mindestens zwei Stützstellen und eingeschalteter
/// Automatik (`optimizer.inverterEfficiencyAuto !== false`).
pub fn effective_inverter_curve<'a>(cfg: &Value, curve: Option<&'a Value>) -> Option<&'a Value> {
    if cfg.pointer("/optimizer/inverterEfficiencyAuto") == Some(&Value::Bool(false)) {
        return None;
    }
    let c = curve?;
    (c.get("status").and_then(Value::as_str) == Some("ok") && c.get("points").and_then(Value::as_array).is_some_and(|p| p.len() >= 2))
        .then_some(c)
}

/// Die drei Wirkungsgrad-Aufgaben im Takt von Node `server.js` 2943–2961/3072: Wechselrichter-Tagesjob, danach der
/// Speicherweg (T12), danach die Kurve; ändert sich die Kurve, gleicht EOS neu ab (Port `eos_config_sync`).
pub struct EfficiencyJobs {
    pub daily: crate::efficiency_daily::InverterEfficiencyDaily,
    pub storage: crate::efficiency_storage::StorageEfficiencyDaily,
    pub curve: InverterCurveCalibrator,
    /// Ladekurve (AC → Akku-DC), eigener Tagesjob und eigene Datei `charger-curve.json`.
    pub charger: crate::efficiency_charger::ChargerEfficiencyDaily,
    pub charge_curve: crate::efficiency_charger::ChargerCurveCalibrator,
}

impl EfficiencyJobs {
    pub fn new(ctx: &dvhub_core::Ctx) -> Self {
        Self {
            daily: Default::default(),
            storage: Default::default(),
            curve: InverterCurveCalibrator::new(Some(ctx.paths.state_file(CURVE_FILE))),
            charger: Default::default(),
            charge_curve: crate::efficiency_charger::ChargerCurveCalibrator::new(Some(
                ctx.paths.state_file(crate::efficiency_charger::CHARGER_CURVE_FILE),
            )),
        }
    }

    /// `runInverterEfficiencyDaily()`.
    pub async fn run(&self, ctx: &dvhub_core::Ctx, db: Option<&dyn Sql>, live_ready: bool) {
        let cfg = ctx.config.effective().clone();
        let now = ctx.clock.now_ms();
        let ev = ctx.events.clone();
        let log = move |e: &str, d: Value| ev.push(e, d, dvhub_core::http::infer_severity(e));
        self.daily.run_once(db, &cfg, now, live_ready, &log).await;
        self.storage.run_once(db, &cfg, ctx.clock.now_ms(), live_ready, &log).await;
        let mut changed = match self.curve.refresh(db, &cfg, ctx.clock.now_ms(), &log).await {
            Ok((changed, _)) => changed,
            Err(e) => {
                log("inverter_efficiency_daily_error", json!({ "error": e.message }));
                false
            }
        };
        // Ladekurve: ein Fehler hier lässt die Entladekurve unberührt (und umgekehrt).
        self.charger.run_once(db, &cfg, ctx.clock.now_ms(), live_ready, &log).await;
        match self.charge_curve.refresh(db, &cfg, ctx.clock.now_ms(), &log).await {
            Ok((c, _)) => changed |= c,
            Err(e) => log("charger_curve_error", json!({ "error": e.message })),
        }
        if changed {
            // Node `onChange: () => ctx.eosConfigSync?.sync?.()` – einmal, auch wenn beide Kurven wechseln.
            let sync = ctx.ports.eos_config_sync.get();
            if sync.available() {
                sync.sync().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wirksame_kurve() {
        let ok = json!({ "status": "ok", "points": [[0.05, 0.9], [0.5, 0.95]] });
        assert!(effective_inverter_curve(&json!({}), Some(&ok)).is_some());
        assert!(effective_inverter_curve(&json!({ "optimizer": { "inverterEfficiencyAuto": false } }), Some(&ok)).is_none());
        assert!(effective_inverter_curve(&json!({}), Some(&json!({ "status": "ok", "points": [1] }))).is_none());
        assert!(effective_inverter_curve(&json!({}), None).is_none());
    }

    #[test]
    fn datei_kaputt_heisst_keine_kurve() {
        let dir = std::env::temp_dir().join(format!("p12-kurve-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join(CURVE_FILE);
        let _ = std::fs::write(&f, "{kaputt");
        assert_eq!(InverterCurveCalibrator::new(Some(f.clone())).get(), None);
        let _ = std::fs::write(&f, r#"{"status":"ok","curveHash":"abc"}"#);
        assert_eq!(
            InverterCurveCalibrator::new(Some(f)).get().and_then(|c| c["curveHash"].as_str().map(str::to_string)),
            Some("abc".into())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
