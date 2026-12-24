//! Passt die Uhr zu den Daten? Eine Regel für alles, was nach Alter verdichtet oder löscht (A-P11-35): Messwerte im
//! Speicherwächter ([`crate::storage_guard`]), Protokoll in [`crate::log_retention`]. „Alt“ heißt dort „jetzt minus N Tage“.
//! Springt die Uhr vor, sähe sonst alles uralt aus und ginge verloren, gleich wie viel Platz frei ist.

use crate::sql::{DbResult, Sql, iso};
use serde_json::{Value, json};

/// Fenster des Belegs, in Tagen vor „jetzt“.
const FROM_DAYS: i64 = 9;
const TO_DAYS: i64 = 7;

/// Lebenszeichen der Anlage im Fenster `[$1, $2)`: Messwerte, Protokoll-Einträge oder Schaltbefehle. Messwerte allein
/// genügten nicht: Ist das Gerät wochenlang nicht erreichbar, gibt es keine, während sich das Protokoll mit Fehlern füllt.
/// Gibt es auch vor dem Fenster nichts, ist die Box jünger als eine Woche (R3-2-7); da ist nichts, was fälschlich alt aussähe.
const CLOCK_PROOF_SQL: &str = "SELECT (
      EXISTS (SELECT 1 FROM timeseries_samples_15m WHERE bucket_ts >= $1 AND bucket_ts < $2)
      OR EXISTS (SELECT 1 FROM audit_log WHERE ts_utc >= $1 AND ts_utc < $2)
      OR EXISTS (SELECT 1 FROM control_events WHERE ts_utc >= $1 AND ts_utc < $2)
      OR NOT (
        EXISTS (SELECT 1 FROM timeseries_samples_15m WHERE bucket_ts < $1)
        OR EXISTS (SELECT 1 FROM audit_log WHERE ts_utc < $1)
        OR EXISTS (SELECT 1 FROM control_events WHERE ts_utc < $1))) AS ok";

/// Darf nach Alter verdichtet und gelöscht werden? Nur wenn es zu `now` (ms) auch ein Lebenszeichen von vor gut einer Woche
/// gibt, oder die Box noch keine Woche alt ist.
pub(crate) async fn clock_fits(db: &dyn Sql, now: i64) -> DbResult<bool> {
    let at = |days: i64| json!(iso(now - days * 86_400_000));
    let r = db.query(CLOCK_PROOF_SQL, &[at(FROM_DAYS), at(TO_DAYS)]).await?;
    Ok(r.scalar("ok").and_then(Value::as_bool).unwrap_or(false))
}
