//! Not-Halt-Richtlinie: was DVhub im Not-Halt noch schreiben darf.
//!
//! Port von Node `services/emergency-stop/policy.js` @ `feat/vcl-tor` 8c0f34ea. Regel (Christin 06./07.11. und
//! 10.11.2026): Not-Halt heißt „als ob die Kiste aus ist“. Beim Eintritt nimmt DVhub jede **eigene** Vorgabe genau
//! einmal zurück (nur wo DVhub nachweislich selbst vorgibt), danach schreibt es nichts mehr – auch kein §14a, keine
//! §51-Abregelung, keine DV-Abregelung, keine Einspeisegrenze als Regelschleife, keine Nullung am SoC-Boden. Den
//! Netz-Sollwert schreibt der Eintritt gar nicht (auch keine 0).
//!
//! Jede Klasse lässt sich einzeln wieder einschalten ([`NotHaltPolicy`], `true` = schreibt im Not-Halt weiter wie bis
//! 1.0.9). Die Vorgabe [`NotHaltPolicy::AS_IF_OFF`] schaltet alle aus. Unbekannte Quelle oder Klasse → **nein**
//! (fail-safe).
//!
//! Nicht portiert: `setNotHaltProbe`/`notHaltActive` (globaler Modulzustand in Node). In Rust bekommt jede Entscheidung
//! den Not-Halt-Zustand als Eingabe (siehe `docs/ABWEICHUNGEN.md`, Abschnitt P5).

/// Klasse einer rechtlichen bzw. Schutz-Abregelung, die im Not-Halt einzeln weiterlaufen könnte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NotHaltClass {
    /// § 51 EEG: Abregelung/Sollwert bei negativem Preis (Quelle `negative_price_protection`, PV-Sperre).
    NegativePrice,
    /// Direktvermarkter: Abregelung `forcedOff` und Teilvorgabe auf den Begrenzer 2706 (Quelle `dv`).
    DvCurtailment,
    /// Einspeisegrenze der Steuerbox (EEBUS LPP, § 9 EEG): Begrenzer 2706 (Quelle `eebus_lpp`) bzw. PV-Sperre.
    GridOperatorProduction,
    /// Feste Einspeisegrenze (60/70 %) als Regelschleife an SunSpec-Wechselrichtern (WMaxLimPct alle 5 s).
    FeedInCapLoop,
    /// Sicherheits-Nullung am SoC-Boden (Quelle `manual_override_soc_floor`).
    SocFloor,
}

impl NotHaltClass {
    /// Alle Klassen in der Reihenfolge von Node (`NOT_HALT_CONTINUES`, `CLASS_LABELS`).
    pub const ALL: [NotHaltClass; 5] =
        [Self::NegativePrice, Self::DvCurtailment, Self::GridOperatorProduction, Self::FeedInCapLoop, Self::SocFloor];

    /// Name wie in Node (`negativePrice`, …).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NegativePrice => "negativePrice",
            Self::DvCurtailment => "dvCurtailment",
            Self::GridOperatorProduction => "gridOperatorProduction",
            Self::FeedInCapLoop => "feedInCapLoop",
            Self::SocFloor => "socFloor",
        }
    }

    /// Klasse aus ihrem Node-Namen; unbekannt → `None`.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == name)
    }

    /// Text für Leitstand/Status (Node `CLASS_LABELS`).
    pub fn label(self) -> &'static str {
        match self {
            Self::NegativePrice => "§51-Abregelung bei negativen Preisen",
            Self::DvCurtailment => "Abregelung durch den Direktvermarkter (inkl. Teilvorgabe)",
            Self::GridOperatorProduction => "Einspeisegrenze der Steuerbox (EEBUS LPP)",
            Self::FeedInCapLoop => "feste Einspeisegrenze als Regelschleife (SunSpec-Wechselrichter)",
            Self::SocFloor => "Schutz am SoC-Boden (Sicherheits-Nullung)",
        }
    }
}

/// Welche Klassen im Not-Halt weiterschreiben (`true` = wie bis 1.0.9). Node `NOT_HALT_CONTINUES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NotHaltPolicy {
    pub negative_price: bool,
    pub dv_curtailment: bool,
    pub grid_operator_production: bool,
    pub feed_in_cap_loop: bool,
    pub soc_floor: bool,
}

impl NotHaltPolicy {
    /// Stand 1.0.10 (Christin 10.11.2026): keine Klasse schreibt im Not-Halt weiter.
    pub const AS_IF_OFF: NotHaltPolicy = NotHaltPolicy {
        negative_price: false,
        dv_curtailment: false,
        grid_operator_production: false,
        feed_in_cap_loop: false,
        soc_floor: false,
    };

    /// Läuft diese Klasse im Not-Halt weiter?
    pub fn continues(&self, cls: NotHaltClass) -> bool {
        match cls {
            NotHaltClass::NegativePrice => self.negative_price,
            NotHaltClass::DvCurtailment => self.dv_curtailment,
            NotHaltClass::GridOperatorProduction => self.grid_operator_production,
            NotHaltClass::FeedInCapLoop => self.feed_in_cap_loop,
            NotHaltClass::SocFloor => self.soc_floor,
        }
    }

    /// Eine Klasse ein- oder ausschalten (für Werkzeuge und Tests; Node: `{ ...NOT_HALT_CONTINUES, x: true }`).
    pub fn with(mut self, cls: NotHaltClass, on: bool) -> Self {
        let slot = match cls {
            NotHaltClass::NegativePrice => &mut self.negative_price,
            NotHaltClass::DvCurtailment => &mut self.dv_curtailment,
            NotHaltClass::GridOperatorProduction => &mut self.grid_operator_production,
            NotHaltClass::FeedInCapLoop => &mut self.feed_in_cap_loop,
            NotHaltClass::SocFloor => &mut self.soc_floor,
        };
        *slot = on;
        self
    }
}

/// Quellen in `applyControlTarget` (schedule-eval), die das Not-Halt-Tor einer Klasse zuordnet. `emergency_stop` fehlt
/// bewusst (Netz-Sollwert beim Eintritt unverändert, Christin 10.11.2026) – fehlt eine Quelle, blockt das Tor sie.
pub fn control_source_class(source: &str) -> Option<NotHaltClass> {
    match source {
        "negative_price_protection" => Some(NotHaltClass::NegativePrice),
        "manual_override_soc_floor" => Some(NotHaltClass::SocFloor),
        _ => None,
    }
}

/// Gründe der PV-Sperre (`applyDvVictronControl`) → Klasse.
pub fn dv_reason_class(reason: &str) -> Option<NotHaltClass> {
    match reason {
        "dv_forced_off" => Some(NotHaltClass::DvCurtailment),
        "negative_price_protection" => Some(NotHaltClass::NegativePrice),
        "paragraph14a_production_block" => Some(NotHaltClass::GridOperatorProduction),
        _ => None,
    }
}

/// Quellen im Begrenzer 2706 → Klasse. `fixed` fehlt bewusst: die feste Grenze steht im Gerät gespeichert und gilt
/// auch, wenn DVhub aus ist – im Not-Halt schreibt DVhub sie nicht nach.
pub fn feed_in_source_class(source: &str) -> Option<NotHaltClass> {
    match source {
        "dv" => Some(NotHaltClass::DvCurtailment),
        "eebus_lpp" => Some(NotHaltClass::GridOperatorProduction),
        _ => None,
    }
}

/// Läuft diese Klasse im Not-Halt weiter? Keine Klasse = nein (fail-safe). Node `notHaltContinues`.
pub fn not_halt_continues(cls: Option<NotHaltClass>, policy: &NotHaltPolicy) -> bool {
    cls.is_some_and(|c| policy.continues(c))
}

/// Quelle von `applyControlTarget` darf im Not-Halt schreiben. Node `notHaltAllowsControlSource`.
pub fn allows_control_source(source: &str, policy: &NotHaltPolicy) -> bool {
    not_halt_continues(control_source_class(source), policy)
}

/// Grund einer PV-Sperre darf im Not-Halt schreiben. Node `notHaltAllowsDvReason`.
pub fn allows_dv_reason(reason: &str, policy: &NotHaltPolicy) -> bool {
    not_halt_continues(dv_reason_class(reason), policy)
}

/// Quelle des Begrenzers 2706 darf im Not-Halt schreiben. Node `notHaltAllowsFeedInSource`.
pub fn allows_feed_in_source(source: &str, policy: &NotHaltPolicy) -> bool {
    not_halt_continues(feed_in_source_class(source), policy)
}

/// §14a ist im Not-Halt immer ausgesetzt (erster Eintrag der Leitstand-Liste).
pub const P14A_LABEL: &str = "§14a-Steuerung (EEBUS-Grenzen an Wallbox, Wärmepumpe, Speicher)";
/// Alles Diskretionäre (letzter Eintrag der Leitstand-Liste).
pub const DISCRETIONARY_LABEL: &str = "alle Optimierungen, Zeitpläne, Wallbox, Heizstab, Geräte, zweite GX";

/// Texte aller im Not-Halt ausgesetzten Funktionen (inkl. §14a, immer ausgesetzt). Node `notHaltSuspendedLabels`.
pub fn suspended_labels(policy: &NotHaltPolicy) -> Vec<&'static str> {
    let mut list = vec![P14A_LABEL];
    list.extend(NotHaltClass::ALL.into_iter().filter(|c| !policy.continues(*c)).map(NotHaltClass::label));
    list.push(DISCRETIONARY_LABEL);
    list
}

/// Quellen, die im Not-Halt genau **eine** Rücknahme einer eigenen Vorgabe schreiben (Wertprüfung macht der Aufrufer).
/// Das Tor lässt jede höchstens einmal je Not-Halt durch – kein Wiederholen, wenn sie scheitert.
/// Node `NOT_HALT_ONE_SHOT_SOURCES`.
pub const ONE_SHOT_SOURCES: [&str; 3] = ["peak_shaving_restore", "grid_connection_restore", "multi_gx_handoff_stop"];

#[cfg(test)]
mod tests {
    use super::*;

    // Node test/nothalt-als-ob-aus.test.js „Richtlinie 10.11.2026: keine Pflicht-Klasse schreibt im Not-Halt weiter;
    // Leitstand nennt alles Ausgesetzte“.
    #[test]
    fn richtlinie_als_ob_aus() {
        let p = NotHaltPolicy::AS_IF_OFF;
        assert_eq!(p, NotHaltPolicy::default());
        assert!(NotHaltClass::ALL.iter().all(|c| !p.continues(*c)));
        assert!(!allows_control_source("emergency_stop", &p), "kein Netz-Sollwert-Write im Not-Halt");
        for src in ["negative_price_protection", "manual_override_soc_floor", "eos_optimization", "rule:x", "kaputt"] {
            assert!(!allows_control_source(src, &p), "{src}");
        }
        for r in ["dv_forced_off", "negative_price_protection", "paragraph14a_production_block"] {
            assert!(!allows_dv_reason(r, &p), "{r}");
        }
        for src in ["dv", "eebus_lpp", "fixed"] {
            assert!(!allows_feed_in_source(src, &p), "{src}");
        }
        let old = p.with(NotHaltClass::NegativePrice, true);
        assert!(allows_control_source("negative_price_protection", &old));
        assert!(!allows_control_source("manual_override_soc_floor", &old));
        let labels = suspended_labels(&p).join(" | ");
        for t in ["§14a", "§51", "Direktvermarkter", "SoC-Boden", "Steuerbox"] {
            assert!(labels.contains(t), "{t}");
        }
    }

    #[test]
    fn feste_grenze_nie_im_not_halt() {
        // Auch mit allen Klassen an: `fixed` hat keine Klasse und schreibt im Not-Halt nie.
        let all = NotHaltClass::ALL.into_iter().fold(NotHaltPolicy::AS_IF_OFF, |p, c| p.with(c, true));
        assert!(!allows_feed_in_source("fixed", &all));
        assert!(allows_feed_in_source("dv", &all));
        assert_eq!(suspended_labels(&all), vec![P14A_LABEL, DISCRETIONARY_LABEL]);
    }

    #[test]
    fn klassennamen_rund() {
        for c in NotHaltClass::ALL {
            assert_eq!(NotHaltClass::from_name(c.as_str()), Some(c));
        }
        assert_eq!(NotHaltClass::from_name("toString"), None);
    }
}
