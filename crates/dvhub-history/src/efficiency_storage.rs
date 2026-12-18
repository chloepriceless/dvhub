//! Speicherweg mit Wandlung (T12) – `services/inverter-efficiency/storage.js` @84694cce: Messbarkeit je
//! Herstellerprofil, Summen eines Zeitraums aus `storage_efficiency_daily`, Tagesjob.
//!
//! Der Tagesjob (`createStorageEfficiencyDaily`) rechnet aus den Rohwerten mit derselben Probe-CTE wie der
//! Wechselrichter-Wirkungsgrad ([`crate::efficiency_daily`]).

use crate::jsv::round_d;
use crate::pg::{DbResult, Sql};
use serde_json::{Map, Value, json};

/// Unter dieser Akku-Leistung gilt der Akku als ruhend.
pub const STORAGE_MIN_BATTERY_W: f64 = 100.0;
/// Größte Probenlücke, die noch als durchgehend gilt.
pub const STORAGE_MAX_GAP_SECONDS: f64 = 90.0;
/// Ein Wirkungsgrad braucht mindestens so viel Energie in seiner Richtung.
pub const STORAGE_MIN_KWH: f64 = 1.0;
const NOT_MEASURABLE_ETA: f64 = 0.995;
const ETA_MIN: f64 = 0.5;
const ETA_MAX: f64 = 1.02;

/// `STORAGE_ROWS_SQL`.
pub const STORAGE_ROWS_SQL: &str = "
SELECT to_char(day, 'YYYY-MM-DD') AS day, charge_dc_wh, pv_to_batt_wh, conv_to_batt_wh, ac_in_wh,
       discharge_dc_wh, ac_out_wh, charge_all_wh, discharge_all_wh, converter_loss_wh,
       soc_delta_pct, soc_intervals, soc_seconds, seconds, samples
FROM storage_efficiency_daily
WHERE day >= $1::date AND day < $2::date
ORDER BY day";

fn profile_label(m: &str) -> Option<&'static str> {
    Some(match m {
        "victron" => "Victron",
        "sungrow" => "Sungrow",
        "deye-lv" => "Deye LV",
        "deye-lp1" => "Deye LP1",
        "deye-hp3" => "Deye HP3",
        "fronius" => "Fronius",
        "bridge-mqtt" => "Universal (MQTT-Bridge)",
        "dvhub-mqtt" => "Universal (DVhub-MQTT)",
        _ => return None,
    })
}

const DEYE_NOTE: &str = "Deye: am Gerät noch nicht gegengeprüft; die DC/DC-Wandlung PV→Akku im Hybrid-WR ist nicht einzeln erfasst";

/// `MEASURABLE_PROFILES[m]` → (verified, note).
fn measurable_profile(m: &str) -> Option<(bool, Option<&'static str>)> {
    Some(match m {
        "victron" => (true, None),
        "sungrow" => {
            (false, Some("Sungrow: am Gerät noch nicht gegengeprüft; die DC/DC-Wandlung PV→Akku im Hybrid-WR ist nicht einzeln erfasst"))
        }
        "deye-lv" | "deye-lp1" | "deye-hp3" => (false, Some(DEYE_NOTE)),
        _ => return None,
    })
}

fn not_measurable_reason(m: &str) -> Option<&'static str> {
    Some(match m {
        "fronius" => {
            "die PV-Leistung ist der AC-Ausgang des Wechselrichters (SunSpec 113, mit Akku-Anteil); die DC-PV-Leistung liest DVhub nicht"
        }
        "bridge-mqtt" => "ob Akku-Leistung (DC) und Hausverbrauch gemessen sind, hängt an der Bridge und ist nicht prüfbar",
        "dvhub-mqtt" => "ob Akku-Leistung (DC) und Hausverbrauch gemessen sind, hängt an der Quelle und ist nicht prüfbar",
        _ => return None,
    })
}

/// `storageEfficiencyCapability(cfg)`.
pub fn storage_efficiency_capability(cfg: &Value) -> Value {
    let manufacturer = match cfg.get("manufacturer") {
        Some(v) if dvhub_config::js::truthy(Some(v)) => dvhub_config::js::to_js_string(Some(v)),
        _ => "victron".to_string(),
    };
    let label = profile_label(&manufacturer).map_or_else(|| manufacturer.clone(), str::to_string);
    let out = |measurable: bool, reason: Option<String>, verified: bool, note: Option<&str>| {
        json!({ "measurable": measurable, "verified": verified, "manufacturer": manufacturer, "label": label,
                "reason": reason, "note": note })
    };
    let load = cfg.get("points").and_then(|p| p.get("selfConsumptionW"));
    if load.is_some_and(|l| dvhub_config::js::truthy(Some(l)) && l.get("enabled") == Some(&Value::Bool(false))) {
        return out(
            false,
            Some(format!(
                "nicht messbar bei {label}: der Hausverbrauch wird abgeleitet statt gemessen — Wandlerverluste heben sich in der Rechnung auf"
            )),
            false,
            None,
        );
    }
    if let Some(r) = not_measurable_reason(&manufacturer) {
        return out(false, Some(format!("nicht messbar bei {label}: {r}")), false, None);
    }
    let Some((verified, note)) = measurable_profile(&manufacturer) else {
        return out(
            false,
            Some(format!("nicht messbar bei {label}: Bedeutung der Register (DC/AC, gemessen/abgeleitet) nicht geprüft")),
            false,
            None,
        );
    };
    let second_host = cfg.get("sungrow").and_then(|s| s.get("secondInverter")).and_then(|s| s.get("host"));
    let second = match second_host {
        None | Some(Value::Null) => String::new(),
        Some(v) => dvhub_config::js::to_js_string(Some(v)),
    };
    if manufacturer == "sungrow" && !second.trim().is_empty() {
        return out(
            false,
            Some(format!("nicht messbar bei {label} mit zweitem Wechselrichter: die Hauslast wird mit dessen DC-Werten korrigiert")),
            false,
            None,
        );
    }
    out(true, None, verified, note)
}

/// `num(v)`: endlich → Zahl, sonst 0.
fn num(v: Option<&Value>) -> f64 {
    let x = crate::jsv::number(v);
    if x.is_finite() { x } else { 0.0 }
}

/// `numOrNull(v)`.
fn num_or_null(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        _ => Some(crate::jsv::number(v)).filter(|x| x.is_finite()),
    }
}

fn r3(x: f64) -> Value {
    crate::jsv::jn(round_d(x, 3))
}

/// `summarizeStorageRows(rows, {capacityKwhForDay})`.
pub fn summarize_storage_rows(
    rows: &[Map<String, Value>],
    capacity_kwh_for_day: Option<&(dyn Fn(&str) -> Option<f64> + Send + Sync)>,
) -> Value {
    #[derive(Default)]
    struct T {
        charge: f64,
        pv_to_batt: f64,
        conv_to_batt: f64,
        ac_in: f64,
        discharge: f64,
        ac_out: f64,
        charge_all: f64,
        discharge_all: f64,
        converter_loss: f64,
        seconds: f64,
        samples: f64,
        soc_intervals: f64,
        soc_seconds: f64,
    }
    let mut t = T::default();
    let mut days: Vec<String> = Vec::new();
    let mut delta_kwh = 0.0;
    let mut delta_known = true;
    for r in rows {
        let g = |k: &str| num(r.get(k));
        t.charge += g("charge_dc_wh");
        t.pv_to_batt += g("pv_to_batt_wh");
        t.conv_to_batt += g("conv_to_batt_wh");
        t.ac_in += g("ac_in_wh");
        t.discharge += g("discharge_dc_wh");
        t.ac_out += g("ac_out_wh");
        t.charge_all += g("charge_all_wh");
        t.discharge_all += g("discharge_all_wh");
        t.converter_loss += g("converter_loss_wh");
        t.seconds += g("seconds");
        t.samples += g("samples");
        t.soc_intervals += g("soc_intervals");
        t.soc_seconds += g("soc_seconds");
        if g("seconds") <= 0.0 || !dvhub_config::js::truthy(r.get("day")) {
            continue;
        }
        let day: String = dvhub_config::js::to_js_string(r.get("day")).chars().take(10).collect();
        days.push(day.clone());
        if g("soc_intervals") <= 0.0 {
            continue;
        }
        let soc_delta = num_or_null(r.get("soc_delta_pct"));
        let cap = capacity_kwh_for_day.and_then(|f| f(&day)).filter(|c| c.is_finite());
        match (soc_delta, cap) {
            (Some(d), Some(c)) if c > 0.0 => delta_kwh += (d / 100.0) * c,
            _ => delta_known = false,
        }
    }
    days.sort();
    let stored_delta_kwh = (delta_known && !days.is_empty()).then_some(delta_kwh);
    let input = t.pv_to_batt + t.ac_in;
    let charge_ok = t.charge / 1000.0 >= STORAGE_MIN_KWH && input > 0.0;
    let discharge_ok = t.discharge / 1000.0 >= STORAGE_MIN_KWH;
    let charge_eta = charge_ok.then(|| t.charge / input);
    let discharge_eta = discharge_ok.then(|| t.ac_out / t.discharge);
    let charger_eta = (t.ac_in / 1000.0 >= STORAGE_MIN_KWH).then(|| t.conv_to_batt / t.ac_in);
    let net_charge_wh = stored_delta_kwh.map(|d| t.charge_all - d * 1000.0);
    let dc_eta = match net_charge_wh {
        Some(n) if n > 0.0 && t.discharge_all / 1000.0 >= STORAGE_MIN_KWH => Some(t.discharge_all / n),
        _ => None,
    };
    let (status, reason): (&str, Option<String>) = if charge_eta.is_none() || discharge_eta.is_none() {
        (
            "insufficient_data",
            Some(if days.is_empty() {
                "noch keine Messwerte (Tagesjob läuft stündlich)".to_string()
            } else {
                format!("zu wenig Lade-/Entlademenge (mindestens je {} kWh)", dvhub_config::js::number_to_string(STORAGE_MIN_KWH))
            }),
        )
    } else if stored_delta_kwh.is_none() || dc_eta.is_none() {
        ("insufficient_data", Some("Ladestand oder Akku-Kapazität fehlt — ohne sie ist der Akku-Anteil nicht bestimmbar".into()))
    } else if discharge_eta.is_some_and(|e| e >= NOT_MEASURABLE_ETA) {
        ("not_measurable", Some("Entladen ohne Wandlerverlust: der Hausverbrauch wird offenbar aus der Akku-Leistung abgeleitet".into()))
    } else if [charge_eta, discharge_eta, dc_eta].iter().any(|e| e.is_none_or(|e| !(ETA_MIN..=ETA_MAX).contains(&e))) {
        ("implausible", Some("Messwerte nicht plausibel (Vorzeichen oder Bedeutung der Register prüfen)".into()))
    } else {
        ("ok", None)
    };
    let jo = crate::jsv::jo;
    let jn = crate::jsv::jn;
    json!({
        "status": status,
        "reason": reason,
        "days": days.len(),
        "firstDay": days.first(),
        "lastDay": days.last(),
        "hours": jn(round_d(t.seconds / 3600.0, 1)),
        "chargeDcKwh": r3(t.charge / 1000.0),
        "pvToBatteryKwh": r3(t.pv_to_batt / 1000.0),
        "chargerToBatteryKwh": r3(t.conv_to_batt / 1000.0),
        "acInKwh": r3(t.ac_in / 1000.0),
        "dischargeDcKwh": r3(t.discharge / 1000.0),
        "acOutKwh": r3(t.ac_out / 1000.0),
        "chargeAllKwh": r3(t.charge_all / 1000.0),
        "dischargeAllKwh": r3(t.discharge_all / 1000.0),
        "storedDeltaKwh": stored_delta_kwh.map_or(Value::Null, r3),
        "socComplete": if t.samples > 0.0 { json!(t.soc_intervals >= t.samples) } else { Value::Null },
        "socCoveragePct": if t.seconds > 0.0 { jn(round_d((t.soc_seconds / t.seconds) * 100.0, 2)) } else { Value::Null },
        "converterLossKwh": r3(t.converter_loss / 1000.0),
        "raw": {
            "chargeKwh": jn(t.charge / 1000.0),
            "inputKwh": jn(input / 1000.0),
            "dischargeKwh": jn(t.discharge / 1000.0),
            "acOutKwh": jn(t.ac_out / 1000.0),
            "chargeAllKwh": jn(t.charge_all / 1000.0),
            "dischargeAllKwh": jn(t.discharge_all / 1000.0),
            "storedDeltaKwh": jo(stored_delta_kwh),
        },
        "chargeEta": jo(charge_eta),
        "dischargeEta": jo(discharge_eta),
        "chargerEta": jo(charger_eta),
        "dcEta": jo(dc_eta),
    })
}

/// `loadStorageEfficiency(db, {from, toExclusive, capacityKwhForDay})`; `None` ohne Zeitraum.
pub async fn load_storage_efficiency(
    db: &dyn Sql,
    from: &str,
    to_exclusive: &str,
    capacity_kwh_for_day: Option<&(dyn Fn(&str) -> Option<f64> + Send + Sync)>,
) -> DbResult<Option<Value>> {
    if from.is_empty() || to_exclusive.is_empty() {
        return Ok(None);
    }
    let res = db.query(STORAGE_ROWS_SQL, &[json!(from), json!(to_exclusive)]).await?;
    Ok(Some(summarize_storage_rows(&res.rows, capacity_kwh_for_day)))
}

// ── Tagesjob ─────────────────────────────────────────────────────────────────

/// `STORAGE_SERIES_KEYS` = `EFFICIENCY_SERIES_KEYS` ∪ `pv_total_w` (schon enthalten).
pub const STORAGE_SERIES_KEYS: [&str; 13] = crate::efficiency_daily::EFFICIENCY_SERIES_KEYS;

/// `STORAGE_EFFICIENCY_SQL`.
pub fn storage_efficiency_sql() -> String {
    format!(
        "
WITH {},
q AS (
  SELECT *, lag(t) OVER (ORDER BY t) AS t_prev, lag(soc) OVER (ORDER BY t) AS soc_prev,
         lag(stale) OVER (ORDER BY t) AS stale_prev
  FROM p
),
r AS (
  SELECT extract(epoch FROM (t - t_prev)) AS dt,
         greatest(bp, 0) AS ch,
         greatest(-bp, 0) AS dis,
         greatest(pdc, 0) AS pdc,
         (ld + ge - gi - coalesce(ptot - pdc, pac)) AS ac,
         soc - soc_prev AS soc_d
  FROM q
  WHERE t_prev IS NOT NULL
    AND t > t_prev
    AND t - t_prev <= make_interval(secs => $5::float8)
    AND NOT coalesce(stale, false) AND NOT coalesce(stale_prev, false)
    AND bp IS NOT NULL AND ld IS NOT NULL AND gi IS NOT NULL AND ge IS NOT NULL
),
s AS (
  SELECT dt, ch, dis, pdc, ac, soc_d,
    CASE WHEN ch >= $4::float8 THEN ch ELSE 0 END AS ch_used,
    CASE WHEN ch >= $4::float8 THEN least(pdc, ch) ELSE 0 END AS pv_to_batt,
    CASE WHEN ch >= $4::float8 THEN ch - least(pdc, ch) ELSE 0 END AS conv_to_batt,
    CASE WHEN ch >= $4::float8 AND ch > pdc THEN greatest(-ac, 0) ELSE 0 END AS ac_in,
    CASE WHEN dis >= $4::float8 THEN dis ELSE 0 END AS dis_used,
    CASE WHEN dis >= $4::float8 THEN greatest(ac, 0) * dis / (dis + pdc) ELSE 0 END AS ac_out
  FROM r
)
SELECT coalesce(sum(ch_used * dt), 0) / 3600.0 AS charge_dc_wh,
       coalesce(sum(pv_to_batt * dt), 0) / 3600.0 AS pv_to_batt_wh,
       coalesce(sum(conv_to_batt * dt), 0) / 3600.0 AS conv_to_batt_wh,
       coalesce(sum(ac_in * dt), 0) / 3600.0 AS ac_in_wh,
       coalesce(sum(dis_used * dt), 0) / 3600.0 AS discharge_dc_wh,
       coalesce(sum(ac_out * dt), 0) / 3600.0 AS ac_out_wh,
       coalesce(sum(ch * dt) FILTER (WHERE soc_d IS NOT NULL), 0) / 3600.0 AS charge_all_wh,
       coalesce(sum(dis * dt) FILTER (WHERE soc_d IS NOT NULL), 0) / 3600.0 AS discharge_all_wh,
       coalesce(sum((pdc + dis - ch - ac) * dt), 0) / 3600.0 AS converter_loss_wh,
       sum(soc_d) AS soc_delta_pct,
       count(soc_d)::int AS soc_intervals,
       coalesce(sum(dt) FILTER (WHERE soc_d IS NOT NULL), 0) AS soc_seconds,
       coalesce(sum(dt), 0) AS seconds,
       count(*)::int AS samples
FROM s",
        crate::efficiency_daily::efficiency_samples_cte()
    )
}

/// `UPSERT_STORAGE_SQL`.
pub const UPSERT_STORAGE_SQL: &str = "
INSERT INTO storage_efficiency_daily (day, charge_dc_wh, pv_to_batt_wh, conv_to_batt_wh, ac_in_wh,
  discharge_dc_wh, ac_out_wh, charge_all_wh, discharge_all_wh, converter_loss_wh,
  soc_delta_pct, soc_intervals, soc_seconds, seconds, samples, computed_at)
VALUES ($1::date, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, now())
ON CONFLICT (day) DO UPDATE SET
  charge_dc_wh = EXCLUDED.charge_dc_wh,
  pv_to_batt_wh = EXCLUDED.pv_to_batt_wh,
  conv_to_batt_wh = EXCLUDED.conv_to_batt_wh,
  ac_in_wh = EXCLUDED.ac_in_wh,
  discharge_dc_wh = EXCLUDED.discharge_dc_wh,
  ac_out_wh = EXCLUDED.ac_out_wh,
  charge_all_wh = EXCLUDED.charge_all_wh,
  discharge_all_wh = EXCLUDED.discharge_all_wh,
  converter_loss_wh = EXCLUDED.converter_loss_wh,
  soc_delta_pct = EXCLUDED.soc_delta_pct,
  soc_intervals = EXCLUDED.soc_intervals,
  soc_seconds = EXCLUDED.soc_seconds,
  seconds = EXCLUDED.seconds,
  samples = EXCLUDED.samples,
  computed_at = now()";

/// `MISSING_STORAGE_DAYS_SQL`.
pub const MISSING_STORAGE_DAYS_SQL: &str = "
SELECT to_char(d, 'YYYY-MM-DD') AS day
FROM generate_series($1::date, $2::date, interval '1 day') AS d
WHERE NOT EXISTS (SELECT 1 FROM storage_efficiency_daily e WHERE e.day = d::date)
ORDER BY d DESC
LIMIT $3";

/// `createStorageEfficiencyDaily({ getDb, getCfg, pushLog, maxBackfillDays = 31 })`.
pub struct StorageEfficiencyDaily {
    pub state: crate::efficiency_daily::DailyState,
    pub max_backfill_days: i64,
    /// Keine älteren Tage mehr offen (`isBackfillDone()`, Platz-Wache).
    backfill_done: std::sync::atomic::AtomicBool,
}

impl Default for StorageEfficiencyDaily {
    fn default() -> Self {
        Self { state: Default::default(), max_backfill_days: 31, backfill_done: Default::default() }
    }
}

impl StorageEfficiencyDaily {
    /// `isBackfillDone()`.
    pub fn is_backfill_done(&self) -> bool {
        self.backfill_done.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn set_done(&self) {
        self.backfill_done.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// `computeDay(db, day)`: auch ein Tag ohne Proben bekommt eine Zeile (0).
    pub async fn compute_day(&self, db: &dyn Sql, cfg: &Value, day: &str) -> DbResult<()> {
        // Eine Tagesrechnung plant alle Blöcke und hielt 120 MB im PostgreSQL-Prozess: auf Kleinstgeräten einzeln (S13-A5).
        let _slot = db.heavy_slot().await;
        let tz = crate::efficiency_daily::time_zone_of(cfg);
        let (packed, bounds) = crate::efficiency_daily::packed_columns_for_day(db, day, &STORAGE_SERIES_KEYS, &tz).await?;
        let [k, t, v, s] = crate::efficiency_daily::packed_params(&packed);
        let res = db
            .query(
                &crate::efficiency_daily::with_day_bounds(&storage_efficiency_sql(), bounds.as_ref()),
                &[
                    json!(day),
                    json!(tz),
                    json!(STORAGE_SERIES_KEYS),
                    crate::jsv::jn(STORAGE_MIN_BATTERY_W),
                    crate::jsv::jn(STORAGE_MAX_GAP_SECONDS),
                    k,
                    t,
                    v,
                    s,
                ],
            )
            .await?;
        let r = res.rows.first();
        let g = |c: &str| crate::jsv::jn(num(r.and_then(|r| r.get(c))));
        let params = [
            json!(day),
            g("charge_dc_wh"),
            g("pv_to_batt_wh"),
            g("conv_to_batt_wh"),
            g("ac_in_wh"),
            g("discharge_dc_wh"),
            g("ac_out_wh"),
            g("charge_all_wh"),
            g("discharge_all_wh"),
            g("converter_loss_wh"),
            crate::jsv::jo(num_or_null(r.and_then(|r| r.get("soc_delta_pct")))),
            g("soc_intervals"),
            g("soc_seconds"),
            g("seconds"),
            g("samples"),
        ];
        db.query(UPSERT_STORAGE_SQL, &params).await?;
        Ok(())
    }

    /// `runOnce({ now })` wie der Wechselrichter-Job; nur wo der Speicherweg messbar ist.
    pub async fn run_once(
        &self,
        db: Option<&dyn Sql>,
        cfg: &Value,
        now_ms: i64,
        live_ready: bool,
        log: &crate::efficiency_daily::PushLog<'_>,
    ) -> Value {
        use crate::efficiency_daily::{local_date_string, time_zone_of};
        let Some(_guard) = self.state.try_run() else { return json!({ "skipped": "already running" }) };
        let Some(db) = db else { return json!({ "skipped": "no database" }) };
        if storage_efficiency_capability(cfg).get("measurable") != Some(&Value::Bool(true)) {
            self.set_done();
            return json!({ "skipped": "not measurable" });
        }
        let mut computed: Vec<String> = Vec::new();
        let res: DbResult<()> = async {
            let tz = time_zone_of(cfg);
            let today = local_date_string(now_ms, &tz);
            let yesterday = local_date_string(now_ms - 86_400_000, &tz);
            self.compute_day(db, cfg, &today).await?;
            computed.push(today);
            if self.state.needs_finalize(&yesterday) {
                self.compute_day(db, cfg, &yesterday).await?;
                computed.push(yesterday.clone());
                self.state.finalize(&yesterday);
            }
            let first = self.state.first_raw_day(db, &tz, live_ready).await?;
            match first.filter(|f| f.as_str() < yesterday.as_str()) {
                Some(first) => {
                    let missing =
                        db.query(MISSING_STORAGE_DAYS_SQL, &[json!(first), json!(yesterday), json!(self.max_backfill_days)]).await?;
                    for row in &missing.rows {
                        let day = dvhub_config::js::to_js_string(row.get("day"));
                        self.compute_day(db, cfg, &day).await?;
                        computed.push(day);
                    }
                    if (missing.rows.len() as i64) < self.max_backfill_days {
                        self.set_done();
                    }
                }
                None => self.set_done(),
            }
            Ok(())
        }
        .await;
        match res {
            Ok(()) => {
                log("storage_efficiency_daily", json!({ "days": computed.len(), "newest": computed.first(), "oldest": computed.last() }));
                json!({ "computed": computed })
            }
            Err(e) => {
                log("storage_efficiency_daily_error", json!({ "error": e.message, "computed": computed.len() }));
                json!({ "error": e.message, "computed": computed })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(day: &str, ch: f64, pv: f64, acin: f64, dis: f64, acout: f64, soc_d: f64) -> Map<String, Value> {
        json!({ "day": day, "charge_dc_wh": ch, "pv_to_batt_wh": pv, "conv_to_batt_wh": ch - pv, "ac_in_wh": acin,
                "discharge_dc_wh": dis, "ac_out_wh": acout, "charge_all_wh": ch, "discharge_all_wh": dis,
                "converter_loss_wh": 100.0, "soc_delta_pct": soc_d, "soc_intervals": 10, "soc_seconds": 3600, "seconds": 3600,
                "samples": 10 })
        .as_object()
        .cloned()
        .unwrap_or_default()
    }

    #[test]
    fn capability_wie_node() {
        assert_eq!(storage_efficiency_capability(&json!({}))["measurable"], json!(true));
        assert_eq!(storage_efficiency_capability(&json!({}))["verified"], json!(true));
        let f = storage_efficiency_capability(&json!({ "manufacturer": "fronius" }));
        assert_eq!(f["measurable"], json!(false));
        assert_eq!(f["label"], json!("Fronius"));
        let s =
            storage_efficiency_capability(&json!({ "manufacturer": "sungrow", "sungrow": { "secondInverter": { "host": " 1.2.3.4" } } }));
        assert_eq!(s["measurable"], json!(false));
        let x = storage_efficiency_capability(&json!({ "manufacturer": "foo" }));
        assert_eq!(x["label"], json!("foo"));
        let l = storage_efficiency_capability(&json!({ "points": { "selfConsumptionW": { "enabled": false } } }));
        assert_eq!(l["measurable"], json!(false));
    }

    #[test]
    fn summen_und_status() {
        let rows = vec![
            row("2026-11-02", 5000.0, 2000.0, 3500.0, 4000.0, 3600.0, 2.0),
            row("2026-11-01", 5000.0, 2000.0, 3500.0, 4000.0, 3600.0, -1.0),
        ];
        let cap = |_: &str| Some(10.0);
        let s = summarize_storage_rows(&rows, Some(&cap));
        assert_eq!(s["status"], json!("ok"));
        assert_eq!(s["firstDay"], json!("2026-11-01"));
        assert_eq!(s["storedDeltaKwh"], json!(0.1));
        assert_eq!(s["chargeEta"], json!(10000.0 / 11000.0));
        let none = summarize_storage_rows(&rows, None);
        assert_eq!(none["status"], json!("insufficient_data"));
        assert!(none["storedDeltaKwh"].is_null());
        let empty = summarize_storage_rows(&[], None);
        assert_eq!(empty["reason"], json!("noch keine Messwerte (Tagesjob läuft stündlich)"));
        assert_eq!(empty["socComplete"], Value::Null);
    }
}
