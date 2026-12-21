//! Schreibfreigabe je Gerät (VCL v6 D.1 Vorprüfung 4, R-T2, R-L7; Node `RELEASE_STATES`).
//!
//! Nur `open` lässt alles durch. `profileInvalid` (Herstellerprofil kaputt, fehlend oder leer; die
//! config.json ist gültig): gesperrt sind `command`, `keepalive`, `protectiveLimit`, `autoRestore`;
//! genau ein `safetyRelease` je Punkt; Not-Halt-Durchgang und Zwangsfreigabe nur als festes Literal
//! Richtung Grundzustand (Christin 19.11.2026). Alle übrigen Zustände: kein Write, auch keine Rücknahme.
//! Ein nie gemeldetes Gerät gilt als `setupIncomplete` (fail-closed).
//!
//! Den Zustand liefert die Config (`writeSafety`, Paket P3): [`ReleaseState::from_config`] bildet
//! `EffectiveConfig::write_safety()` ab; der Aufrufer meldet ihn je Gerät mit [`crate::Gate::set_release`].

use dvhub_config::WriteSafety;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ReleaseState {
    Open,
    ProfileInvalid,
    #[default]
    SetupIncomplete,
    NotIdentified,
    IdentityMismatch,
}

impl ReleaseState {
    pub const ALL: [ReleaseState; 5] =
        [Self::Open, Self::ProfileInvalid, Self::SetupIncomplete, Self::NotIdentified, Self::IdentityMismatch];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::ProfileInvalid => "profileInvalid",
            Self::SetupIncomplete => "setupIncomplete",
            Self::NotIdentified => "notIdentified",
            Self::IdentityMismatch => "identityMismatch",
        }
    }

    /// `detail` einer Sperre in Vorprüfung 4 (Node `RELEASE_DETAIL`); `open` sperrt nicht.
    pub fn detail(self) -> Option<&'static str> {
        match self {
            Self::Open => None,
            Self::ProfileInvalid => Some("profile_invalid"),
            Self::SetupIncomplete => Some("setup_incomplete"),
            Self::NotIdentified => Some("not_identified"),
            Self::IdentityMismatch => Some("identity_mismatch"),
        }
    }

    /// Zustand aus der Config wie Node `inverterReleaseState` (`legacy.js@8c0f34ea`): kein `writeSafety`
    /// oder `ok` nicht `false` → `open`; Herstellerprofil-Fehler → `profileInvalid`; jeder andere Grund
    /// (kaputte config.json, ungültige Config, ohne Grund) → `setupIncomplete`.
    pub fn from_write_safety(ok: Option<bool>, reason: Option<&str>) -> Self {
        match (ok, reason) {
            (Some(false), Some("manufacturer_profile_error")) => Self::ProfileInvalid,
            (Some(false), _) => Self::SetupIncomplete,
            _ => Self::Open,
        }
    }

    /// Andockstelle P1×P3: Zustand aus der wirksamen Config (`EffectiveConfig::write_safety()`), über
    /// dieselbe Abbildung wie [`Self::from_write_safety`]. Ein `writeSafety`, das Rust nicht lesen kann
    /// ([`dvhub_config::WriteBlockReason::Unrecognized`]), sperrt wie „ok false ohne Grund“
    /// (`setupIncomplete`); Node hielte es teils für offen (`docs/ABWEICHUNGEN.md` A19).
    pub fn from_config(ws: &WriteSafety) -> Self {
        match ws {
            WriteSafety::Open => Self::from_write_safety(None, None),
            WriteSafety::Blocked { reason, .. } => Self::from_write_safety(Some(false), reason.node_name()),
        }
    }
}

impl From<&WriteSafety> for ReleaseState {
    fn from(ws: &WriteSafety) -> Self {
        Self::from_config(ws)
    }
}
