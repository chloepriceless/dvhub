//! Schlanke EOS-kompatible HTTP-Fassade für DVhub (`dvhub-optimize serve`).
//!
//! DVhub 1.0.x spricht mit ihr wie mit einem lokalen Akkudoktor-EOS v0.4 (Modus `local`,
//! `optimizer.eosProxy.url`): Abgleich (`eos-config-sync`), Prognose-Push
//! (`eos-forecast-bridge`), Lauf-Anstoß (`eos-run-trigger`), Adapter und Monitor bleiben
//! unverändert. Vorbild ist DVhubs Node-Fassade für den Fernbetrieb
//! (`services/optimizer/eos-remote.js`); statt an den Rechendienst geht jeder Lauf an einen
//! Kindprozess `dvhub-optimize run` ([`runner`]), der [`crate::api::run_job`] rechnet.
//!
//! * [`config`] – `GET /v1/config` (Profil wie EOS 0.4, Gerätevorlagen) und Messschlüssel,
//! * [`store`] – Konfigurationspfade, Prognosen, Messwerte, letztes Ergebnis,
//! * [`http`] – Endpunkte und Server (Liste dort),
//! * [`runner`] – Lauf im Kindprozess mit Frist,
//! * [`time`] – Zeitstempel wie in der Node-Fassade.
//!
//! Nicht nachgebildet: EOS' eigener Takt (`ems/mode = OPTIMIZATION`, nur bei
//! `optimizer.eosStartAfterPreviousRun`) – die Fassade rechnet nur auf `POST /v1/optimize`.

pub mod config;
pub mod http;
pub mod runner;
pub mod store;
pub mod time;

pub use http::{Facade, FacadeOptions, MAX_BODY, Reply};
pub use runner::ChildRunner;
