//! Konfiguration von DVhub.
//!
//! * [`profile`] – Herstellerprofile `hersteller/*.json` typisiert (Register-Abbildung), JSON-Schema
//!   aus den Typen, Prüfung beim Laden (ARCHITEKTUR.md §5). Ein ungültiges Profil stoppt nur den
//!   Treiber, nicht DVhub.
//! * [`profile_keys`] – Positivliste der Profilschlüssel (VCL v6 §0.4): unbekannter Schlüssel → Profil
//!   ungültig; erkannte, aber in Rust noch fehlende Lese-/Schreib-Semantik → gesperrt.
//! * [`effective`] – typisierte Sicht auf die **effektive** Config (config.json + Vorgaben +
//!   Herstellerprofil), wie sie Treiber und Schreibtor brauchen; mit Schreibsperre `writeSafety` (C2) und
//!   Lese-/Schreibsperre für nicht unterstützte Merkmale.
//! * [`load`] – `loadConfigFile`/`saveConfigFile` wie Node (raw/persisted/effective, Warnungen,
//!   sparse speichern mit Backup). Bausteine: [`sanitize`] (`sanitizeRawConfig`), [`normalize`]
//!   (`normalizeConfigInput`, `applyManufacturerProfile`, `applyVictronDefaults`), [`data`]
//!   (aus Node erzeugte Vorgaben/Felddefinitionen, `data/SOURCE.txt`), [`js`] (JS-Semantik).

pub mod data;
pub mod effective;
pub mod effective_pv;
mod ev_weekly;
pub mod fixed_feed_in;
pub mod forecast_window;
pub mod ip_access;
pub mod ipsec_profile;
pub mod js;
mod jspath;
pub mod load;
pub mod migration;
pub mod normalize;
pub mod profile;
pub mod profile_keys;
pub mod pv_plants;
pub mod sanitize;
pub mod system_timezone;
mod url;
pub mod violation;
pub mod vpn_iface;
pub use url::{FORBIDDEN_HOST, ends_in_number, special_default_port};

/// Höchstzahl weiterer E-Autos (`optimizer.evCars`): beim Speichern geprüft, von der Laufzeit gelesen.
pub const MAX_EXTRA_CARS: usize = 8;

pub use effective::{EffectiveConfig, WriteBlockReason, WriteSafety};
pub use load::{
    Confirmed, LoadedConfig, ParseErrorKind, SaveError, SaveOptions, is_config_file_broken, load_config_file, load_config_file_at,
    save_config_file, save_config_file_at, save_config_file_with,
};
pub use profile::{ManufacturerProfile, ProfileError};
pub use violation::Violation;
