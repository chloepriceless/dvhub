//! Hauslast je Viertelstunde, wie sie die Verbrauchsprognose sieht (nur 1.1, A-P13-54). Ein SQL-Baustein für Prognose,
//! Nacht-Korrektur und Ist-Wert der Genauigkeit:
//!
//! 1. Je Viertelstunde zählt eine Quelle, die eigene Messung vor VRM.
//! 2. Lasten, die DVhub selbst plant, sind abgezogen (A-P13-49, ab `load_separation_since`, A-P13-50).
//! 3. Plant DVhub das Auto, fallen auffällig hohe Viertelstunden vor der ersten selbst gemessenen Ladung weg: Bis dahin
//!    steckt das Laden noch in der gemessenen Last und zählte sonst doppelt. Weggelassene Werte sind einfach Lücken.

use crate::load_forecast::planned_loads_separated;
use serde_json::{Value, json};

/// Ab dieser selbst abgezogenen Last (1 kW, in kWh je Viertelstunde) gilt eine Ladung als gemessen.
const MEASURED_KWH: f64 = 0.25;
/// So weit über dem mittleren Wert gilt eine Viertelstunde als altes Laden (3 kW, in kWh je Viertelstunde).
const HIGH_KWH: f64 = 0.75;
/// Träfe es mehr als ein Fünftel der Werte, bleibt alles drin (Gewerbe, große Wärmepumpe).
const KEEP_ALL_IF_OVER_ONE_IN: u32 = 5;

/// Was von der gemessenen Last abgeht.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HouseLoad {
    /// Gemessene Last.
    Measured,
    /// Ohne die Lasten, die DVhub plant.
    WithoutPlanned,
    /// Wie [`Self::WithoutPlanned`], dazu ohne altes Autoladen.
    WithoutPlannedAndOldCharging,
}

impl HouseLoad {
    pub fn for_config(cfg: &Value) -> Self {
        if !planned_loads_separated(cfg) {
            Self::Measured
        } else if cfg.pointer("/optimizer/eosOptimizeEv") == Some(&json!(true)) {
            Self::WithoutPlannedAndOldCharging
        } else {
            Self::WithoutPlanned
        }
    }

    /// Unterabfrage `slot_start_utc, value_num` (kWh) für `[from, to)`. `now`, `from` und `to` sind SQL-Ausdrücke vom Typ
    /// `timestamptz` (Parameter oder `NOW()`), nie Werte.
    pub fn sql(self, now: &str, from: &str, to: &str) -> String {
        match self {
            Self::Measured => format!(
                "SELECT slot_start_utc, {MEASURED} AS value_num
      FROM energy_slots_15m
      WHERE series_key = 'load_power_w' AND source_kind IN ('vrm_import', 'local_live') AND unit = 'kWh'
        AND slot_start_utc >= {from} AND slot_start_utc < {to}
      GROUP BY slot_start_utc"
            ),
            Self::WithoutPlanned => {
                format!("SELECT slot_start_utc, value_num FROM ({}) house WHERE value_num IS NOT NULL", without_planned(from, to))
            }
            Self::WithoutPlannedAndOldCharging => format!(
                "SELECT slot_start_utc, value_num FROM ({}) judged
      WHERE NOT dropped AND slot_start_utc >= {from} AND slot_start_utc < {to}",
                judged_sql(now, from)
            ),
        }
    }
}

const MEASURED: &str = "COALESCE(MAX(value_num) FILTER (WHERE series_key = 'load_power_w' AND source_kind = 'local_live'),
        MAX(value_num) FILTER (WHERE series_key = 'load_power_w' AND source_kind = 'vrm_import'))";

/// `slot_start_utc, value_num, planned` je Viertelstunde; `value_num` ist leer, wo keine Last gemessen ist.
fn without_planned(from: &str, to: &str) -> String {
    format!(
        "SELECT slot_start_utc, planned, CASE WHEN measured IS NOT NULL THEN GREATEST(measured - planned, 0) END AS value_num FROM (
        SELECT slot_start_utc, {MEASURED} AS measured,
          CASE WHEN slot_start_utc >= (SELECT since FROM load_separation_since) THEN GREATEST(COALESCE(
            MAX(value_num) FILTER (WHERE series_key = 'load_power_w' AND source_kind = 'local_live')
              - MAX(value_num) FILTER (WHERE series_key = 'load_power_w_ex_managed' AND source_kind = 'local_live'), 0), 0)
            ELSE 0 END AS planned
        FROM energy_slots_15m
        WHERE series_key IN ('load_power_w', 'load_power_w_ex_managed') AND source_kind IN ('vrm_import', 'local_live')
          AND unit = 'kWh' AND slot_start_utc >= {from} AND slot_start_utc < {to}
        GROUP BY slot_start_utc) slots"
    )
}

/// Alle Viertelstunden bis `now` mit Urteil: `slot_start_utc, value_num, boundary, dropped`. `boundary` ist die erste Viertelstunde
/// der letzten 56 Tage, in der DVhub mindestens 1 kW geplante Last abgezogen hat, sonst `now`: Nach vier Wochen ohne Auto (Urlaub)
/// bleibt hohe Hauslast so drin, ein nie gemessenes Auto fällt trotzdem weg. Davor fällt weg, was über dem
/// mittleren Wert der 28 Tage vor `boundary` plus 3 kW liegt, samt je einer Viertelstunde davor und danach. `MATERIALIZED`: Ohne
/// Statistik (frische Tabelle) rechnete PostgreSQL den mittleren Wert sonst je Viertelstunde neu.
pub fn judged_sql(now: &str, from: &str) -> String {
    let slots = without_planned(&format!("LEAST({from}, {now} - INTERVAL '56 days')"), now);
    format!(
        "WITH house AS MATERIALIZED (SELECT * FROM ({slots}) h WHERE value_num IS NOT NULL),
      first_measured AS MATERIALIZED (
        SELECT COALESCE(MIN(slot_start_utc) FILTER (WHERE planned >= {MEASURED_KWH} AND slot_start_utc >= {now} - INTERVAL '56 days'), {now})
          AS boundary FROM house),
      threshold AS MATERIALIZED (
        SELECT PERCENTILE_CONT(0.5) WITHIN GROUP (ORDER BY value_num) + {HIGH_KWH} AS high_kwh
        FROM house, first_measured WHERE slot_start_utc >= boundary - INTERVAL '28 days' AND slot_start_utc < boundary),
      marked AS (
        SELECT slot_start_utc, value_num, boundary, slot_start_utc >= boundary - INTERVAL '28 days' AND slot_start_utc < boundary AS counted,
          slot_start_utc < boundary AND COALESCE(BOOL_OR(slot_start_utc < boundary AND value_num > high_kwh) OVER (
            ORDER BY slot_start_utc RANGE BETWEEN INTERVAL '15 minutes' PRECEDING AND INTERVAL '15 minutes' FOLLOWING), FALSE) AS high
        FROM house, first_measured, threshold)
      SELECT slot_start_utc, value_num, boundary,
        high AND {KEEP_ALL_IF_OVER_ONE_IN} * COUNT(*) FILTER (WHERE high AND counted) OVER () <= COUNT(*) FILTER (WHERE counted) OVER () AS dropped
      FROM marked"
    )
}
