//! Besitz-Register: welches Ziel steuert DVhub gerade, seit wann, mit welchem Wert (VCL v6 A.3).
//!
//! Regeln (Node und Rust identisch; Node `services/gate/owner.js@8c0f34ea`):
//! * Besitz beginnt **vor** dem Senden ([`Register::begin`]): bricht der Aufrufer ab, gilt der Befehl
//!   als womöglich angekommen;
//! * `acked` macht den Wert zum bestätigten und ersetzt alles Unsichere davor;
//! * `unknown` (Zeitüberschreitung, mehrdeutige Modbus-Ausnahme, keine Quittung) zählt als angekommen:
//!   der Wert bleibt Kandidat – ein später gescheiterter 0-W-Befehl hebt einen bestätigten positiven
//!   Befehl nicht auf;
//! * `rejected`/`notSent` (nachweislich nicht angekommen) ändert nichts: nur der Versuch fällt raus.
//!
//! Ohne Quittung (MQTT QoS 0) endet jeder Versuch `unknown`. Damit die Kandidaten nicht ohne Ende wachsen,
//! steht jeder Wert höchstens einmal in `uncertain` (der jüngste Versuch zählt), und mehr als
//! [`MAX_UNCERTAIN`] verschiedene Werte werden auf die jüngsten gekürzt – mit `truncated: true`: die
//! Kandidatenmenge ist dann ausdrücklich unvollständig (Node Codex 710d8f36 P2). Ein quittierter Write
//! hebt die Kürzung wieder auf.
//!
//! Anders als Node braucht Rust keine Überlappungs-Regel: das Tor schreibt unter seiner Sperre, zwei
//! Versuche an denselben Punkt laufen nie gleichzeitig.

use crate::delivery::Delivery;
use dvhub_record::write::EngValue;
use std::collections::BTreeMap;

/// Höchstzahl unsicherer Kandidaten je Punkt (Node `MAX_UNCERTAIN`).
pub const MAX_UNCERTAIN: usize = 32;

#[derive(Debug, Clone, PartialEq)]
pub struct Owned {
    /// Letzter vom Gerät bestätigter Wert.
    pub confirmed: Option<EngValue>,
    /// Seit der letzten Bestätigung gesendete, aber unbestätigte Werte (je Wert einmal, älteste zuerst).
    pub uncertain: Vec<EngValue>,
    /// Gesendet, Ausgang noch offen (oder der Aufrufer brach ab). Zählt als Kandidat, verdrängt aber
    /// keinen unsicheren Wert, bevor feststeht, ob er ankam (Codex 23280a0 P2).
    pub inflight: Vec<EngValue>,
    /// Ältere unsichere Werte wurden gekürzt – die Kandidatenmenge ist unvollständig.
    pub truncated: bool,
    /// Seit einem Not-Halt ist der bestätigte Wert nicht mehr belegt (von außen änderbar): bleibt
    /// Eigentumsbeleg, gilt aber nicht für „unverändert“, bis ein neuer Write quittiert ist.
    pub stale: bool,
    pub since_ms: i64,
    pub last_ms: i64,
    pub source: String,
    /// Wert vor DVhubs erstem Befehl (wenn bekannt) – Grundlage für „zurücksetzen“.
    pub before: Option<EngValue>,
}

impl Owned {
    /// Alle Werte, die gerade am Gerät stehen könnten (bei `truncated` nicht vollständig).
    pub fn candidates(&self) -> impl Iterator<Item = &EngValue> {
        self.confirmed.iter().chain(self.uncertain.iter()).chain(self.inflight.iter())
    }

    /// Bestätigt, nichts unsicher oder offen, nichts gekürzt, kein Not-Halt seither – Grundlage für
    /// „unverändert“.
    pub fn settled(&self) -> Option<&EngValue> {
        if self.uncertain.is_empty() && self.inflight.is_empty() && !self.truncated && !self.stale { self.confirmed.as_ref() } else { None }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Register {
    map: BTreeMap<(String, String), Owned>,
}

fn key(device: &str, point: &str) -> (String, String) {
    (device.to_string(), point.to_string())
}

/// Älteste unsichere Werte über [`MAX_UNCERTAIN`] kürzen und das vermerken.
fn cap(e: &mut Owned) {
    if e.uncertain.len() > MAX_UNCERTAIN {
        let drop = e.uncertain.len() - MAX_UNCERTAIN;
        e.uncertain.drain(..drop);
        e.truncated = true;
    }
}

/// Je Wert nur der jüngste Eintrag (Reihenfolge der jüngsten Vorkommen bleibt).
fn dedupe_keep_last(v: &mut Vec<EngValue>) {
    let mut out: Vec<EngValue> = Vec::with_capacity(v.len());
    for x in v.drain(..).rev() {
        if !out.contains(&x) {
            out.push(x);
        }
    }
    out.reverse();
    *v = out;
}

impl Register {
    pub fn get(&self, device: &str, point: &str) -> Option<&Owned> {
        self.map.get(&key(device, point))
    }

    /// Versuch in einem Zug eintragen (Schatten: „so, als hätte Rust geschrieben“).
    #[allow(clippy::too_many_arguments)]
    pub fn note(
        &mut self,
        device: &str,
        point: &str,
        value: EngValue,
        delivery: Delivery,
        source: &str,
        now_ms: i64,
        before: Option<EngValue>,
    ) {
        self.begin(device, point, value.clone(), source, now_ms, before);
        self.finish(device, point, &value, delivery);
    }

    /// Vor dem Senden: Wert als „unterwegs“ (unbestätigt) eintragen. Wird der Aufrufer abgebrochen,
    /// bleibt der Eintrag stehen – ein womöglich angekommener Befehl gilt als angekommen (Codex 76df P1).
    pub fn begin(&mut self, device: &str, point: &str, value: EngValue, source: &str, now_ms: i64, before: Option<EngValue>) {
        let e = self.map.entry(key(device, point)).or_insert_with(|| Owned {
            confirmed: None,
            uncertain: Vec::new(),
            inflight: Vec::new(),
            truncated: false,
            stale: false,
            since_ms: now_ms,
            last_ms: now_ms,
            source: source.to_string(),
            before,
        });
        e.last_ms = now_ms;
        e.source = source.to_string();
        // Das Tor schreibt unter seiner Sperre: ein noch offener Versuch gehört zu einem abgebrochenen
        // Aufrufer – sein Ausgang bleibt unbekannt, er zählt als angekommen.
        let orphaned = std::mem::take(&mut e.inflight);
        if !orphaned.is_empty() {
            e.uncertain.extend(orphaned);
            dedupe_keep_last(&mut e.uncertain);
            cap(e);
        }
        e.inflight.push(value);
    }

    /// Nach dem Senden: Ergebnis zum vorher mit [`begin`](Self::begin) eingetragenen Wert.
    pub fn finish(&mut self, device: &str, point: &str, value: &EngValue, delivery: Delivery) {
        let k = key(device, point);
        let Some(e) = self.map.get_mut(&k) else { return };
        if let Some(pos) = e.inflight.iter().rposition(|v| v == value) {
            e.inflight.remove(pos);
        }
        match delivery {
            Delivery::Acked => {
                e.confirmed = Some(value.clone());
                e.uncertain.clear();
                e.truncated = false;
                e.stale = false;
            }
            Delivery::Unknown => {
                e.uncertain.push(value.clone());
                dedupe_keep_last(&mut e.uncertain);
                cap(e);
            }
            // Nachweislich nicht angekommen: nur der Versuch fällt raus.
            Delivery::Rejected | Delivery::NotSent => {}
        }
        if e.confirmed.is_none() && e.uncertain.is_empty() && e.inflight.is_empty() && !e.truncated {
            self.map.remove(&k);
        }
    }

    /// Nach dem Not-Halt: kein Wert gilt mehr als bestätigt – während des Not-Halts kann jeder Wert von
    /// außen geändert worden sein („als ob die Kiste aus war“). Die Kandidaten bleiben als
    /// Eigentumsbeleg, aber „unverändert“ unterdrückt den ersten Write danach nicht (Codex f5ef6ff P2).
    /// Der bestätigte Wert bleibt dabei stehen (nicht verdrängbar durch die Obergrenze, Codex 703066a P2).
    pub fn unsettle_all(&mut self) {
        for e in self.map.values_mut() {
            e.stale = true;
        }
    }

    /// DVhub gibt das Ziel ab (bestätigte Rücknahme, neues Ziel, Wegfall der Richtlinie).
    pub fn release(&mut self, device: &str, point: &str) {
        self.map.remove(&key(device, point));
    }

    pub fn keys(&self) -> Vec<(String, String)> {
        self.map.keys().cloned().collect()
    }
}
