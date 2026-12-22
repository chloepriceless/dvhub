//! Schreibschutz der Leistungsvorgabe (16.12.2026, Abweichung P07-27; Node 84694cce hat ihn nicht).
//!
//! Der Regler `P = Akku + 0,7 · (Sollwert − Netz)` schrieb Register 13052 bei jeder Abweichung über `stepW` (100 W).
//! An einer Grenze mit schwankender Hauslast (±800 W alle 20 s) waren das rund 200–230 Writes je Stunde
//! (`tests/schreibrate.rs`). Hinzu kam der Zeitversatz zwischen Akku- und Netzwert: meldet der Akku die neue Leistung
//! schon, der Zähler aber noch den alten Bezug, zählt der Regler dieselbe Abweichung ein zweites Mal und schwingt
//! (3 s Zählerversatz bei 1-s-Takt: rund 2000 Writes je Stunde, bis 12 kW Bezug bei 8 kW Grenze).
//!
//! Regel (Stefans Prinzip „Sicherheit sofort, Komfort verzögert“, Energiezentrale `GRID_CHARGE_HOLD_S`,
//! `GRID_FEEDBACK_S`):
//! * **Senken, Stopp, Richtungswechsel, Self** gehen sofort durch (wie bisher ab `stepW`).
//! * **Erhöhen des Betrags** bei gleichem Befehl und gleichem Sollwert erst, wenn es mindestens [`RISE_STEP_W`] mehr
//!   sind UND der letzte Leistungs-Write [`RISE_HOLD_MS`] zurückliegt (seit SG-2 beides auf das Totband bzw. 0 s
//!   gesetzt: der Netzbezug bleibt nahe am Sollwert, es bleibt der Abgleich).
//! * **Abgleich nach einem Write:** [`FEEDBACK_MS`] lang keine weitere Erhöhung nach einer Erhöhung (der Zähler hat den
//!   letzten Write womöglich noch nicht gesehen). Senken und Seitenwechsel gelten sofort.
//! * **Schutzrichtungen immer sofort:** liegt der Bezug über der Bezugsgrenze (`gridConnection.limitKw`), jede
//!   Änderung zu weniger Bezug; ist die Einspeisung gesperrt (Negativpreis, DV-Sperre, `forcedOff`) und es wird
//!   eingespeist, jede Änderung zu weniger Einspeisung. Ein neuer Sollwert (anderer Wert oder andere Quelle, z. B.
//!   §14a, Plan) beginnt ohne Haltezeit. Not-Halt, Freigabe und Self-Rückfälle schreiben über eigene Wege und sind
//!   nicht betroffen.
//!
//! Gemerkt wird die zuletzt umgesetzte Gesamtvorgabe (bei zwei WR die Summe vor der Aufteilung), nicht der einzelne
//! Registerwert: so gilt die Regel gleich für External EMS, Forced mode und den Split.

use super::step::grid_limit_w;
use super::*;

/// Mindesthaltezeit vor einer Erhöhung: keine (SG-2, Christin 16.12.: Netzbezug nahe 0 hat Vorrang vor wenigen Writes).
/// Simulation `tests/schreibrate.rs` (Last ±800 W alle 20 s, 5 × 4 h), Eigenverbrauch: mittleres Netzabweichen / Minuten
/// je Stunde mit Bezug > 200 W über dem Sollwert: ohne Schutz 51 W / 0,5 min; 0 s und 10 s 72 W / 5,5 min (bei 100 W
/// Schwelle); 20 s 100 W / 11,4 min; 30 s 206 W / 19,9 min; 120 s 477 W / 38,5 min. Keine Variante pendelt (kein
/// Wechsel Laden/Entladen) oder schießt beim verzögerten Zähler über (höchster Bezug ≤ 8,45 kW an 8 kW). Den Gewinn beim
/// verzögerten Zähler bringt der Abgleich ([`FEEDBACK_MS`]): 2847–2855 → 530–578 Writes/h, Bezug höchstens 8,45 statt
/// 12,3 kW. Der Wert bleibt als Stellschraube.
pub(crate) const RISE_HOLD_MS: f64 = 0.0;
/// Mindestabstand einer Erhöhung = Schreibtoleranz `stepW` (100 W, Totband). 200 und 300 W hielten mehr Bezug stehen
/// (Eigenverbrauch 99 bzw. 136 W mittleres Netzabweichen), ohne dass 100 W pendelte.
pub(crate) const RISE_STEP_W: f64 = 100.0;
/// So lange nach einem Write keine weitere Änderung in dieselbe Richtung (Stefan: `GRID_FEEDBACK_S` 10 s).
pub(crate) const FEEDBACK_MS: f64 = 10_000.0;
/// Nach einem neuen Sollwert so lange keine Haltezeit vor Erhöhungen: der Regler setzt im ersten Schritt nur 70 % der
/// Abweichung um, der Rest kommt (je [`FEEDBACK_MS`] getrennt) in den nächsten Schritten.
pub(crate) const SETTLE_MS: f64 = 30_000.0;

/// Zuletzt umgesetzte Gesamtvorgabe.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Applied {
    /// Leistung mit Vorzeichen: + Laden, − Entladen (nie 0).
    pub signed_w: f64,
    /// Monotone Zeit, zu der sie gesetzt wurde.
    pub at_mono: f64,
    /// Richtung der Änderung, die sie gesetzt hat (+1 mehr Laden/weniger Entladen, −1 umgekehrt).
    pub dir: f64,
    /// Sollwert und Quelle, für die sie galt.
    pub target_key: String,
    /// Monotone Zeit, seit der dieser Sollwert gilt.
    pub target_since: f64,
}

/// Leistung mit Vorzeichen einer Lade-/Entlade-Vorgabe; `None` für Self, Stopp und alles andere.
pub(crate) fn signed_w(d: &Decision) -> Option<f64> {
    if d.mode != "forced" {
        return None;
    }
    let p = d.power_w.filter(|p| p.is_finite() && *p > 0.0)?;
    match d.command {
        Some("charge") => Some(p),
        Some("discharge") => Some(-p),
        _ => None,
    }
}

impl Run<'_> {
    /// Sollwert und Quelle, auf die der Regler gerade regelt.
    fn hold_target_key(&self) -> String {
        match &self.st.target {
            Some(t) => format!("{}|{}", dvhub_config::js::number_to_string(t.setpoint_w), t.source),
            None => "-".into(),
        }
    }

    /// Schutzrichtung: diese Änderung darf nie warten. Mehr Entladen, wenn der Bezug über der Bezugsgrenze
    /// (`gridConnection.limitKw`) oder über einem Bezugs-Sollwert (> 0 W: Netzladen, Deckel aus Peak Shaving, §14a
    /// oder Netzanschluss) liegt; mehr Laden, wenn bei gesperrter Einspeisung eingespeist wird.
    fn hold_protective(&self, delta: f64, tel: &Telemetry, cfg: &Value) -> bool {
        let grid = tel.grid_import_w;
        if delta < 0.0
            && let Some(imp) = grid
        {
            let ceiling = self.st.target.as_ref().map(|t| t.setpoint_w).filter(|s| s.is_finite() && *s > 0.0);
            if grid_limit_w(cfg).is_some_and(|g| imp > g) || ceiling.is_some_and(|c| imp > c) {
                return true;
            }
        }
        delta > 0.0 && grid.is_some_and(|x| x < 0.0) && self.feed_in_blocked()
    }

    /// Hält die Vorgabe des Reglers auf der zuletzt umgesetzten, wenn sie nur eine Komfort-Erhöhung oder ein
    /// Nachregeln vor der Rückmeldung wäre. Der gehaltene Wert passt zum Gerät, der Takt schreibt dann nichts.
    pub(crate) fn hold_power(&mut self, d: &mut Decision, tel: &Telemetry, cfg: &Value) {
        if !self.e.deps.write_guard || !self.st.owns {
            return;
        }
        let Some(a) = self.st.applied.clone() else { return };
        let Some(new) = signed_w(d) else { return };
        if a.target_key != self.hold_target_key() {
            return;
        }
        let delta = new - a.signed_w;
        if delta == 0.0 || self.hold_protective(delta, tel, cfg) {
            return;
        }
        let since = self.mono() - a.at_mono;
        let same_side = new.signum() == a.signed_w.signum();
        // Abgleich nur gegen eine weitere Erhöhung: Senken und Seitenwechsel gelten immer sofort (Codex P1).
        let feedback = since < FEEDBACK_MS && delta.signum() == a.dir && same_side && new.abs() > a.signed_w.abs();
        let settling = self.mono() - a.target_since < SETTLE_MS;
        let up = new.abs() - a.signed_w.abs();
        let rise = !settling && same_side && up > 0.0 && (up < RISE_STEP_W || since < RISE_HOLD_MS);
        if !(feedback || rise) {
            return;
        }
        d.command = Some(if a.signed_w > 0.0 { "charge" } else { "discharge" });
        d.power_w = Some(a.signed_w.abs());
        d.reason = if feedback { "feedback_hold" } else { "rise_hold" }.into();
    }

    /// Nach dem Takt: hat er eine neue Lade-/Entladeleistung umgesetzt (mehr als `step_w` anders, anderer Befehl oder
    /// anderer Sollwert), gilt sie ab jetzt. Self, Stopp und jeder Fehler vergessen sie (der nächste Takt hält nichts).
    pub(crate) fn note_applied(&mut self, out: &Value, step_w: f64) {
        let ok = out.get("ok") == Some(&Value::Bool(true));
        let new = if ok { self.st.decision.as_ref().and_then(|s| signed_w(&s.d)) } else { None };
        let Some(new) = new else {
            self.st.applied = None;
            return;
        };
        let key = self.hold_target_key();
        let changed = self
            .st
            .applied
            .as_ref()
            .is_none_or(|a| a.target_key != key || new.signum() != a.signed_w.signum() || (new - a.signed_w).abs() > step_w);
        if changed {
            let now = self.mono();
            let dir = self.st.applied.as_ref().map_or(new.signum(), |a| (new - a.signed_w).signum());
            let target_since = self.st.applied.as_ref().filter(|a| a.target_key == key).map_or(now, |a| a.target_since);
            self.st.applied = Some(Applied { signed_w: new, at_mono: now, dir, target_key: key, target_since });
        }
    }
}
