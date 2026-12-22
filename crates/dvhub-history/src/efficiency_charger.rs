//! Ladekurve des Wechselrichters (AC → Akku-DC), neu in DVhub 1.1 (kein Node-Vorbild).
//!
//! Die Entladekurve ([`crate::efficiency_calibrator`]) misst Akku-DC gegen AC-Ausgang. Für OHMRAKEL fehlte bisher das
//! Gegenstück: Laden mit 24 kW kostete im Modell genauso viel wie mit 7 kW. Hier wird je Tag und Lastbereich die AC-Aufnahme
//! gegen die Energie in den Akku gemessen (`charger_efficiency_bins_daily`) und daraus dieselbe Art Kurve gerechnet
//! (Fenster, Klassen, Mindestmengen, Status und Prüfsummen wie bei der Entladekurve, siehe
//! [`crate::efficiency_curve::fit_charger_curve`]). Das Ergebnis liegt in `<Datenordner>/charger-curve.json`; die
//! Entladekurven-Datei und ihre Messung bleiben unverändert.
//!
//! Messgröße je Probe (wie `conv_to_batt_wh`/`ac_in_wh` im Speicherweg, [`crate::efficiency_storage`]): AC-Aufnahme des
//! Wechselrichters = `−(Last + Einspeisung − Bezug − AC-PV)`, Energie in den Akku = Akku-Ladeleistung minus DC-PV. Nur
//! stetiges Laden ohne nennenswerte PV (< 10 % der Ladeleistung), damit die Aufnahme dem Netz zuzuordnen ist.

use crate::efficiency_curve::{curve_window, fit_charger_curve};
use crate::efficiency_daily::{
    DailyState, EFFICIENCY_BIN_COUNT, EFFICIENCY_BIN_EDGES, EFFICIENCY_SERIES_KEYS, PushLog, efficiency_samples_cte, local_date_string,
    nominal_inverter_power_w, packed_columns_for_day, packed_params, time_zone_of, with_day_bounds,
};
use crate::pg::{DbResult, Sql};
use dvhub_sql::live_packs::PACK_KEEP_DAYS;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Tagesgrenzen der Fein-Zählung in [`charger_efficiency_sql`]; `compute_day` ersetzt sie durch feste Grenzen (Chunk-Ausschluss).
const FINE_DAY_DEFAULT: &str =
    "ts_utc >= ($1::date::timestamp AT TIME ZONE $2::text) AND ts_utc < (($1::date + 1)::timestamp AT TIME ZONE $2::text)";

/// Dateiname im Datenordner.
pub const CHARGER_CURVE_FILE: &str = "charger-curve.json";

/// Unter dieser Akku-Ladeleistung zählt eine Probe nicht (wie `STORAGE_MIN_BATTERY_W`) …
const MIN_CHARGE_W: f64 = 300.0;
/// … bei kleinen Wechselrichtern aber höchstens dieser Anteil der Nennleistung: `fit_curve` verlangt eine Messung bei
/// höchstens 10 % Last, und 300 W Akku-DC sind auf einem 2,4-kW-Gerät schon über 12 % (Codex Sammel 20.12., P3). Die Hälfte
/// dieser Marke lässt Luft für Wandlerverluste.
const MIN_CHARGE_FRAC: f64 = 0.05;
/// Obergrenze des Verhältnisses Akku-DC / AC-Aufnahme je Probe. Ein Lader verliert immer etwas; ein Verhältnis von genau 1
/// entsteht nur, wenn die Hauslast aus der Energiebilanz abgeleitet wurde (Last = PV + Bezug − Einspeisung − Akku): dann ist
/// `ac_in` rechnerisch gleich `dc_in`. Solche Proben (alte Tage vor dem Wechsel auf ein messbares Profil) dürfen die Kurve
/// nicht aufblähen (Codex Sammel 20.12., P2).
const MAX_RATIO: f64 = 0.9995;
/// Größte Probenlücke (wie beim Entladen).
const MAX_GAP_SECONDS: i64 = 12;

/// Ladeproben je Lastbereich eines Tags: AC-Aufnahme, Energie in den Akku, Sekunden, Proben.
pub fn charger_efficiency_sql() -> String {
    format!(
        "
WITH {},
q AS (
  SELECT *, lag(bp) OVER (ORDER BY t) AS bp_prev, lag(t) OVER (ORDER BY t) AS t_prev,
         lag(stale) OVER (ORDER BY t) AS stale_prev,
         coalesce(ptot - pdc, pac) AS pac_all
  FROM p
),
r AS (
  SELECT -(ld + ge - gi - pac_all) AS ac_in,
         (bp - least(pdc, bp)) AS dc_in,
         extract(epoch FROM (t - t_prev)) AS dt
  FROM q
  WHERE bp > least({MIN_CHARGE_W}::float8, CASE WHEN $4::float8 > 0 THEN {MIN_CHARGE_FRAC} * $4::float8 ELSE {MIN_CHARGE_W}::float8 END)
    AND ld IS NOT NULL AND gi IS NOT NULL AND ge IS NOT NULL
    AND bp_prev IS NOT NULL
    AND t - t_prev < interval '{MAX_GAP_SECONDS} seconds'
    AND abs(bp - bp_prev) < 0.05 * abs(bp)
    AND soc BETWEEN 2 AND 98
    AND (pac_all + pdc) < 0.10 * bp
    AND NOT coalesce(stale, false) AND NOT coalesce(stale_prev, false)
),
b AS (
  SELECT width_bucket(ac_in / $4::float8, $5::float8[]) - 1 AS bin, ac_in, dc_in, dt
  FROM r
  WHERE ac_in > 0 AND dc_in > 0 AND dc_in / ac_in BETWEEN 0.4 AND {MAX_RATIO}
)
-- Zeile mit bin = -1: wie viele Proben der Tag überhaupt gelesen hat (vor jedem Filter). Daran erkennt der Aufrufer „keine
-- Eingabe“ (ablaufene oder unlesbare Rohdaten) im Unterschied zu „alle Proben verworfen“.
SELECT bin, ac_wh, dc_wh, seconds, samples FROM (
  SELECT bin,
         sum(ac_in * dt) / 3600.0 AS ac_wh,
         sum(dc_in * dt) / 3600.0 AS dc_wh,
         sum(dt) AS seconds,
         count(*)::int AS samples
  FROM b
  WHERE bin >= 0
  GROUP BY bin
  UNION ALL
  -- Fein aufgelöste Proben des Tages wie die Ablage sie nennt (`resolution_seconds < 900`, `FINE_LIVE_SQL` des Stores) und
  -- Paket-Proben; grobe 900-s-Zeilen zählen nicht (aus ihnen lässt sich keine Lücke < 12 s bilden).
  SELECT -1, 0::float8, 0::float8, 0::float8,
         (EXISTS (SELECT 1 FROM timeseries_samples
                   WHERE scope = 'live' AND series_key = 'battery_power_w' AND resolution_seconds < 900 AND {FINE_DAY_DEFAULT})
          OR 'battery_power_w' = ANY($6::text[]))::int
) x
ORDER BY bin",
        efficiency_samples_cte()
    )
}

/// Zeilen des Kurvenfensters (Spalten wie bei der Entladekurve; `ac_wh` = AC-Aufnahme, `dc_wh` = in den Akku).
pub const CHARGER_CURVE_ROWS_SQL: &str = "
SELECT to_char(day, 'YYYY-MM-DD') AS day, bin, ac_wh, dc_wh, seconds
FROM charger_efficiency_bins_daily
WHERE day >= $1::date AND day <= $2::date
  AND pnom_w = (SELECT pnom_w FROM charger_efficiency_bins_daily
                WHERE day >= $1::date AND day <= $2::date ORDER BY day DESC LIMIT 1)
ORDER BY day, bin";

/// Alle Bins eines Tags in einer Anweisung (Parameter 1 = Tag, 2 = Nennleistung, je Bin fünf Werte ab 3): ein Abbruch
/// lässt nie einen halben Tag zurück, denn jede vorhandene Tageszeile zählt als „berechnet“. Ersetzt vorhandene Bins.
pub fn upsert_charger_bins_sql(bins: usize) -> String {
    let rows: Vec<String> = (0..bins)
        .map(|i| {
            let o = 3 + 5 * i;
            format!("($1::date, ${}, ${}, ${}, ${}, ${}, $2, now())", o, o + 1, o + 2, o + 3, o + 4)
        })
        .collect();
    format!(
        "
INSERT INTO charger_efficiency_bins_daily (day, bin, ac_wh, dc_wh, seconds, samples, pnom_w, computed_at)
VALUES {}
ON CONFLICT (day, bin) DO UPDATE SET
  ac_wh = EXCLUDED.ac_wh,
  dc_wh = EXCLUDED.dc_wh,
  seconds = EXCLUDED.seconds,
  samples = EXCLUDED.samples,
  pnom_w = EXCLUDED.pnom_w,
  computed_at = now()",
        rows.join(",\n       ")
    )
}

/// Wie [`upsert_charger_bins_sql`], aber nur für einen Tag, der noch GAR KEINE Zeile hat (Tagesebene, nicht je Bin): für
/// Tage, deren Rechnung keine fein aufgelöste Probe gelesen hat. Ein vorhandener Tag, auch ein teilweise gefüllter, bleibt
/// unverändert (Codex Sammel Runde 6).
pub fn insert_new_day_charger_bins_sql(bins: usize) -> String {
    let rows: Vec<String> = (0..bins)
        .map(|i| {
            let o = 3 + 5 * i;
            format!(
                "($1::date, ${}::smallint, ${}::float8, ${}::float8, ${}::float8, ${}::int, $2::float8, now())",
                o,
                o + 1,
                o + 2,
                o + 3,
                o + 4
            )
        })
        .collect();
    format!(
        "
INSERT INTO charger_efficiency_bins_daily (day, bin, ac_wh, dc_wh, seconds, samples, pnom_w, computed_at)
SELECT * FROM (VALUES {}) AS v(day, bin, ac_wh, dc_wh, seconds, samples, pnom_w, computed_at)
WHERE NOT EXISTS (SELECT 1 FROM charger_efficiency_bins_daily WHERE day = $1::date)
ON CONFLICT (day, bin) DO NOTHING",
        rows.join(",\n       ")
    )
}

/// Offene Tage (Parameter: von, bis, Anzahl, Zeitzone, Bezugszeitpunkt). Ein Tag ohne Zeile ist offen. Ein Tag mit Zeilen ist
/// nur offen, wenn sie vorläufig sind (vor dem Ende des lokalen Tages berechnet: der Stundenlauf schreibt heute vorläufige
/// Bins) UND sein ganzer lokaler Tag im Rohdaten-Fenster liegt (Tagesbeginn jünger als die Löschgrenze der Pakete,
/// [`PACK_KEEP_DAYS`], minus ein Tag Abstand). Fertige Tage und vorläufige außerhalb des Fensters bleiben unverändert (alte
/// Tage wachsen aus dem 180-Tage-Fenster der Kurve heraus, Abweichung L1). Alles sind Zeitpunkte und Datumswerte, nie Text;
/// der Bezugszeitpunkt kommt vom Aufrufer, nicht aus `now()`.
pub fn missing_charger_days_sql() -> String {
    let safe_days = PACK_KEEP_DAYS - 1;
    format!(
        "
SELECT to_char(d, 'YYYY-MM-DD') AS day
FROM generate_series($1::date, $2::date, interval '1 day') AS d
WHERE NOT EXISTS (SELECT 1 FROM charger_efficiency_bins_daily e
                  WHERE e.day = d::date
                    AND ((d::date::timestamp AT TIME ZONE $4::text) < $5::timestamptz - interval '{safe_days} days'
                         OR e.computed_at >= (((d::date + 1)::timestamp) AT TIME ZONE $4::text)))
ORDER BY d DESC
LIMIT $3"
    )
}

/// Der Kalendertag vor `day` (`YYYY-MM-DD`): „jetzt − 24 h“ trifft am 25-Stunden-Tag der Zeitumstellung wieder denselben Tag.
pub fn previous_date(day: &str) -> String {
    match crate::jsv::parse_date_only(day) {
        Some((y, m, d)) => {
            let ms = crate::jsv::date_utc_ms(y, i64::from(m), i64::from(d)) - 86_400_000;
            crate::jsv::iso(ms)[..10].to_string()
        }
        None => day.to_string(),
    }
}

fn n0(v: Option<&Value>) -> f64 {
    let n = crate::jsv::number(v);
    if n.is_nan() { 0.0 } else { n }
}

/// Tagesjob der Ladekurve (Aufbau wie [`crate::efficiency_daily::InverterEfficiencyDaily`]); nur wo der Speicherweg
/// messbar ist ([`crate::efficiency_storage::storage_efficiency_capability`]).
pub struct ChargerEfficiencyDaily {
    pub state: DailyState,
    pub max_backfill_days: i64,
    /// Keine älteren Tage mehr offen: erst dann dürfen die Rohwerte nach Profil-Aufbewahrung gelöscht werden.
    backfill_done: AtomicBool,
}

impl Default for ChargerEfficiencyDaily {
    fn default() -> Self {
        Self { state: DailyState::default(), max_backfill_days: 31, backfill_done: AtomicBool::new(false) }
    }
}

impl ChargerEfficiencyDaily {
    /// Wie `StorageEfficiencyDaily::is_backfill_done`.
    pub fn is_backfill_done(&self) -> bool {
        self.backfill_done.load(Ordering::SeqCst)
    }

    /// Alle Bins eines Tags schreiben (0-Zeilen markieren den Tag als berechnet).
    pub async fn compute_day(&self, db: &dyn Sql, cfg: &Value, day: &str) -> DbResult<()> {
        let _slot = db.heavy_slot().await;
        let pnom = crate::jsv::jn(nominal_inverter_power_w(Some(cfg)));
        let tz = time_zone_of(cfg);
        let (packed, bounds) = packed_columns_for_day(db, day, &EFFICIENCY_SERIES_KEYS, &tz).await?;
        let edges: Vec<Value> = EFFICIENCY_BIN_EDGES.iter().map(|e| crate::jsv::jn(*e)).collect();
        let [k, t, v, s] = packed_params(&packed);
        let sql = match &bounds {
            Some((a, b)) => {
                charger_efficiency_sql().replace(FINE_DAY_DEFAULT, &format!("ts_utc >= '{a}'::timestamptz AND ts_utc < '{b}'::timestamptz"))
            }
            None => charger_efficiency_sql(),
        };
        let res = db
            .query(
                &with_day_bounds(&sql, bounds.as_ref()),
                &[json!(day), json!(tz), json!(EFFICIENCY_SERIES_KEYS), pnom.clone(), Value::Array(edges), k, t, v, s],
            )
            .await?;
        let mut params = vec![json!(day), pnom];
        for bin in 0..EFFICIENCY_BIN_COUNT {
            let r = res.rows.iter().find(|r| crate::jsv::number(r.get("bin")) == bin as f64);
            let g = |c: &str| n0(r.and_then(|r| r.get(c)));
            params.push(json!(bin));
            params.extend(["ac_wh", "dc_wh", "seconds", "samples"].iter().map(|c| crate::jsv::jn(g(c))));
        }
        // Hat die Rechnung keine fein aufgelöste Probe gelesen (Rohdaten abgelaufen, unlesbar oder nur grobe 900-s-Zeilen), bleibt
        // jede vorhandene Zeile des Tages stehen und wird erneut versucht, sobald wieder Daten da sind. Ein Tag ohne jede Zeile
        // wird mit Nullen angelegt (Tagesebene).
        let read = res.rows.iter().find(|r| crate::jsv::number(r.get("bin")) == -1.0).map_or(0.0, |r| n0(r.get("samples")));
        let sql =
            if read > 0.0 { upsert_charger_bins_sql(EFFICIENCY_BIN_COUNT) } else { insert_new_day_charger_bins_sql(EFFICIENCY_BIN_COUNT) };
        db.query(&sql, &params).await?;
        Ok(())
    }

    /// Heute, einmal je Tag den Vortag, dann bis zu `max_backfill_days` fehlende ältere Tage.
    pub async fn run_once(&self, db: Option<&dyn Sql>, cfg: &Value, now_ms: i64, live_ready: bool, log: &PushLog<'_>) -> Value {
        let Some(_guard) = self.state.try_run() else { return json!({ "skipped": "already running" }) };
        let Some(db) = db else { return json!({ "skipped": "no database" }) };
        if crate::efficiency_storage::storage_efficiency_capability(cfg).get("measurable") != Some(&Value::Bool(true)) {
            self.backfill_done.store(true, Ordering::SeqCst);
            return json!({ "skipped": "not measurable" });
        }
        // Wieder messbar (Einstellung später eingeschaltet): erst nach abgearbeitetem Rückstand wieder „fertig“.
        self.backfill_done.store(false, Ordering::SeqCst);
        let mut computed: Vec<String> = Vec::new();
        let res: DbResult<()> = async {
            let tz = time_zone_of(cfg);
            let today = local_date_string(now_ms, &tz);
            let yesterday = previous_date(&today);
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
                    let missing = db
                        .query(
                            &missing_charger_days_sql(),
                            &[json!(first), json!(yesterday), json!(self.max_backfill_days), json!(tz), json!(crate::jsv::iso(now_ms))],
                        )
                        .await?;
                    for row in &missing.rows {
                        let day = dvhub_config::js::to_js_string(row.get("day"));
                        self.compute_day(db, cfg, &day).await?;
                        computed.push(day);
                    }
                    if (missing.rows.len() as i64) < self.max_backfill_days {
                        self.backfill_done.store(true, Ordering::SeqCst);
                    }
                }
                None => self.backfill_done.store(true, Ordering::SeqCst),
            }
            Ok(())
        }
        .await;
        match res {
            Ok(()) => {
                log("charger_efficiency_daily", json!({ "days": computed.len(), "newest": computed.first(), "oldest": computed.last() }));
                json!({ "computed": computed })
            }
            Err(e) => {
                log("charger_efficiency_daily_error", json!({ "error": e.message, "computed": computed.len() }));
                json!({ "error": e.message, "computed": computed })
            }
        }
    }
}

/// Hält die gerechnete Ladekurve aktuell (Aufbau wie [`crate::efficiency_calibrator::InverterCurveCalibrator`]).
pub struct ChargerCurveCalibrator {
    current: Mutex<Option<Value>>,
    file: Option<PathBuf>,
}

impl ChargerCurveCalibrator {
    /// Liest die zuletzt gespeicherte Kurve (fehlt/kaputt → keine; alte Installationen haben die Datei nicht).
    pub fn new(file: Option<PathBuf>) -> Self {
        let current = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| serde_json::from_str::<Value>(&t).ok());
        Self { current: Mutex::new(current), file }
    }

    pub fn get(&self) -> Option<Value> {
        self.current.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Kurve neu rechnen → `(geändert, Kurve)`; geändert heißt anderer `curveHash` oder `status`.
    pub async fn refresh(&self, db: Option<&dyn Sql>, cfg: &Value, now_ms: i64, log: &PushLog<'_>) -> DbResult<(bool, Value)> {
        let Some(db) = db else { return Ok((false, json!({ "skipped": "no database" }))) };
        let tz = time_zone_of(cfg);
        let yesterday = previous_date(&local_date_string(now_ms, &tz));
        let window = curve_window(&yesterday).ok_or_else(|| crate::pg::DbError::msg("Invalid time value"))?;
        let res = db.query(CHARGER_CURVE_ROWS_SQL, &[json!(window.0), json!(window.1)]).await?;
        let pnom = crate::jsv::jn(nominal_inverter_power_w(Some(cfg)));
        let fit = fit_charger_curve(&res.rows, &pnom, Some((&window.0, &window.1)));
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
                log("charger_curve_persist_error", json!({ "error": e.to_string() }));
            }
        }
        let changed = fit["curveHash"] != prev_hash || fit["status"] != prev_status;
        if changed {
            log(
                "charger_curve_updated",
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::pg::{DbResult, Rows};
    use async_trait::async_trait;

    /// Zeichnet Abfragen auf; `rows_for` liefert Zeilen für Abfragen, die den Text enthalten.
    struct Stub {
        calls: Mutex<Vec<(String, Vec<Value>)>>,
        rows_for: Vec<(&'static str, Vec<Value>)>,
    }
    impl Stub {
        fn new(rows_for: Vec<(&'static str, Vec<Value>)>) -> Self {
            Self { calls: Mutex::new(Vec::new()), rows_for }
        }
    }
    #[async_trait]
    impl Sql for Stub {
        async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
            self.calls.lock().unwrap().push((sql.to_string(), params.to_vec()));
            let mut out = Rows::default();
            for (needle, rows) in &self.rows_for {
                if sql.contains(needle) {
                    out.rows = rows.iter().filter_map(|r| r.as_object().cloned()).collect();
                }
            }
            Ok(out)
        }
        async fn batch(&self, _sql: &str) -> DbResult<()> {
            Ok(())
        }
    }

    fn no_log(_: &str, _: Value) {}

    #[test]
    fn abfrage_misst_aufnahme_gegen_energie_in_den_akku() {
        let sql = charger_efficiency_sql();
        assert!(sql.contains("-(ld + ge - gi - pac_all) AS ac_in"), "{sql}");
        assert!(sql.contains("(bp - least(pdc, bp)) AS dc_in"), "{sql}");
        assert!(sql.contains("bp > least(300::float8"), "{sql}");
        assert!(sql.contains("dc_in / ac_in BETWEEN 0.4 AND 0.9995"), "{sql}");
        assert!(sql.contains("(pac_all + pdc) < 0.10 * bp"), "{sql}");
        assert!(sql.contains("width_bucket(ac_in / $4::float8, $5::float8[]) - 1"), "{sql}");
    }

    #[tokio::test]
    async fn tag_schreibt_alle_bins_mit_den_gemessenen_werten() {
        let db = Stub::new(vec![(
            "width_bucket",
            vec![
                json!({ "bin": 10, "ac_wh": 2200.0, "dc_wh": 2090.0, "seconds": 3600.0, "samples": 700 }),
                json!({ "bin": -1, "samples": 5000 }),
            ],
        )]);
        ChargerEfficiencyDaily::default()
            .compute_day(&db, &json!({ "optimizer": { "inverterMaxPowerW": 10000 } }), "2026-11-05")
            .await
            .unwrap();
        let calls = db.calls.lock().unwrap();
        // Alle Bins eines Tags in EINER Anweisung: ein Abbruch lässt nie einen halben Tag zurück (der Tag gälte als fertig).
        let upserts: Vec<_> = calls.iter().filter(|(s, _)| s.contains("INSERT INTO charger_efficiency_bins_daily")).collect();
        assert_eq!(upserts.len(), 1, "eine Anweisung je Tag");
        let (sql, params) = upserts[0];
        assert_eq!(sql.matches("$1::date").count(), EFFICIENCY_BIN_COUNT, "jeder Tag hat alle Bins (0-Zeilen eingeschlossen)");
        assert_eq!(params[0], json!("2026-11-05"));
        // Je Bin fünf Werte ab Parameter 3: bin, ac_wh, dc_wh, seconds, samples.
        let row = |bin: usize| &params[2 + 5 * bin..2 + 5 * (bin + 1)];
        assert_eq!(row(10)[0], json!(10));
        assert_eq!(row(10)[1].as_f64(), Some(2200.0));
        assert_eq!(row(10)[2].as_f64(), Some(2090.0));
        assert_eq!(row(10)[3].as_f64(), Some(3600.0));
        assert_eq!(row(0)[1].as_f64(), Some(0.0));
    }

    #[tokio::test]
    async fn nicht_messbare_anlage_rechnet_keine_ladetage() {
        let db = Stub::new(vec![]);
        let r = ChargerEfficiencyDaily::default()
            .run_once(Some(&db), &json!({ "manufacturer": "fronius" }), 1_796_601_600_000, false, &no_log)
            .await;
        assert_eq!(r["skipped"], json!("not measurable"));
        assert!(db.calls.lock().unwrap().is_empty());
    }

    fn zeilen() -> Vec<Value> {
        let mut rows = Vec::new();
        for d in 1..=20 {
            let day = format!("2026-11-{d:02}");
            rows.push(json!({ "day": day, "bin": 2, "ac_wh": 450.0, "dc_wh": 405.0, "seconds": 3600.0 }));
            rows.push(json!({ "day": day, "bin": 10, "ac_wh": 2200.0, "dc_wh": 2090.0, "seconds": 3600.0 }));
            rows.push(json!({ "day": day, "bin": 17, "ac_wh": 9000.0, "dc_wh": 8100.0, "seconds": 3600.0 }));
        }
        rows
    }

    #[tokio::test]
    async fn kalibrator_speichert_ladekurve_und_meldet_aenderung_einmal() {
        let dir = std::env::temp_dir().join(format!("ladekurve-kal-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join(CHARGER_CURVE_FILE);
        let _ = std::fs::remove_file(&file);
        let cal = ChargerCurveCalibrator::new(Some(file.clone()));
        assert!(cal.get().is_none(), "alte Installation ohne Ladeteil: keine Kurve, kein Fehler");
        let db = Stub::new(vec![("charger_efficiency_bins_daily", zeilen())]);
        let cfg = json!({ "optimizer": { "inverterMaxPowerW": 10000 } });
        let now = 1_796_601_600_000; // 2026-12-07
        let (changed, c) = cal.refresh(Some(&db), &cfg, now, &no_log).await.unwrap();
        assert!(changed);
        assert_eq!(c["status"], "ok", "{c}");
        assert_eq!(c["points"], json!([[0.045, 0.9], [0.22, 0.95], [0.9, 0.9]]));
        let (changed, _) = cal.refresh(Some(&db), &cfg, now, &no_log).await.unwrap();
        assert!(!changed, "gleiche Zeilen, gleicher Hash: keine Änderung");
        // Nach einem Neustart gilt sofort wieder dieselbe Kurve.
        let again = ChargerCurveCalibrator::new(Some(file)).get().unwrap();
        assert_eq!(again["points"], c["points"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vortag_nach_kalendertag() {
        assert_eq!(previous_date("2026-10-26"), "2026-10-25");
        assert_eq!(previous_date("2027-01-01"), "2026-12-31");
        assert_eq!(previous_date("2028-03-01"), "2028-02-29");
    }

    #[tokio::test]
    async fn zeitumstellung_der_vortag_wird_gerechnet() {
        // 25.10.2026 23:30 Berlin (Winterzeit, 25-Stunden-Tag): „jetzt − 24 h“ wäre wieder der 25., der 24. bliebe offen.
        let db = Stub::new(vec![]);
        let cfg = json!({ "optimizer": { "inverterMaxPowerW": 10000 } });
        ChargerEfficiencyDaily::default().run_once(Some(&db), &cfg, 1_792_967_400_000, false, &no_log).await;
        let days: Vec<Value> = db
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(s, _)| s.contains("INSERT INTO charger_efficiency_bins_daily"))
            .map(|(_, p)| p[0].clone())
            .collect();
        assert_eq!(days, vec![json!("2026-10-25"), json!("2026-10-24")]);
        // Dieselbe Rechnung gilt für die Kurve: Fenster bis gestern.
        let cal = ChargerCurveCalibrator::new(None);
        cal.refresh(Some(&db), &cfg, 1_792_967_400_000, &no_log).await.unwrap();
    }

    #[tokio::test]
    async fn rohwerte_bleiben_bis_der_ladejob_durch_ist() {
        let job = ChargerEfficiencyDaily::default();
        assert!(!job.is_backfill_done(), "neu: noch nicht fertig");
        let db = Stub::new(vec![]);
        // Nicht messbar: nichts nachzurechnen, gilt als fertig.
        job.run_once(Some(&db), &json!({ "manufacturer": "fronius" }), 1_792_967_400_000, false, &no_log).await;
        assert!(job.is_backfill_done());
        // Messbar und keine älteren Rohwerte: fertig.
        let job = ChargerEfficiencyDaily::default();
        job.run_once(Some(&db), &json!({}), 1_792_967_400_000, false, &no_log).await;
        assert!(job.is_backfill_done());
    }

    #[tokio::test]
    async fn rueckstand_nach_wieder_messbar_haelt_die_rohwerte_zurueck() {
        let job = ChargerEfficiencyDaily { max_backfill_days: 1, ..Default::default() };
        let db = Stub::new(vec![
            ("min(ts_utc)", vec![json!({ "first_day": "2026-01-01" })]),
            ("generate_series", vec![json!({ "day": "2026-10-20" })]),
        ]);
        job.run_once(Some(&db), &json!({ "manufacturer": "fronius" }), 1_792_967_400_000, false, &no_log).await;
        assert!(job.is_backfill_done(), "nicht messbar: fertig");
        job.run_once(Some(&db), &json!({}), 1_792_967_400_000, false, &no_log).await;
        assert!(!job.is_backfill_done(), "messbar und noch Tage offen: nicht fertig");
    }

    #[test]
    fn kurvenfenster_nimmt_nur_bins_der_juengsten_nennleistung() {
        // Wurde die Nennleistung korrigiert, dürfen Bins verschiedener Bezugsgrößen nicht vermischt werden.
        assert!(
            CHARGER_CURVE_ROWS_SQL.contains("AND pnom_w = (SELECT pnom_w FROM charger_efficiency_bins_daily"),
            "{CHARGER_CURVE_ROWS_SQL}"
        );
    }
}
