//! Treiber-Schicht (M1: nur lesen).
//!
//! * [`decode`] – Registerwörter → Ingenieurwert, bitgleich zu `pointFromRegs` in `polling.js`.
//! * [`point_read`] – Lese-Engine der Herstellerprofile (`point-read.js`): Dekoder mit `notAvailableRaw`, `sign`,
//!   Skalenfaktor, `exact`, Wortfolge-Aliase; `combine`, `split`, `sfAddress`, `direction` mit Lese-Rückruf.
//! * [`identity`] – Kennungsprobe E10 (`identity-probe.js`): antwortet das Gerät, für das die Karte gilt?
//! * [`plan`] – Leseplan aus der effektiven Config: Zähler, Punkte in Node-Reihenfolge,
//!   DV-Rücklesungen, Netzspannung (30 s).
//! * [`poller`] – ein Poll-Durchlauf wie `pollMeter()` inkl. `pollEveryMs`, Backoff, Frische-Stempel
//!   (`fieldUpdatedAt`) und abgeleiteter Größen (PV gesamt, Energieflüsse).
//! * [`sungrow`] – Sungrow-Hybrid lesend (`sungrow.js`, `sungrow-second.js`): Erkennung, Info-Block, Zustand,
//!   zweiter WR mit eigenem Client, System-Telemetrie. Schreiben nur über das Schreibtor (M3).
//! * [`sunspec`] – SunSpec-Scan (`sunspec.js`): Modellkette lesen, `sunspec`-Einträge auflösen (Punkte, Zähler,
//!   Phasen, Skalenfaktor `sfOffset`), Modellbasis M160 für die Akku-Ableitung.
//! * [`telemetry`] – einfacher Ringpuffer für Telemetrie-Proben (Messbetrieb).
//!
//! Treiber bekommen nur einen [`dvhub_io::modbus::ModbusReader`] bzw. eine [`poller::RegisterSource`] –
//! sie können strukturell nicht schreiben. Schreiben geht nur über das Schreibtor (`dvhub-gate`).

pub mod decode;
pub mod grid_voltage;
pub mod identity;
pub mod plan;
pub mod point_read;
pub mod poller;
pub mod register_identify;
pub mod sungrow;
pub mod sunspec;
pub mod telemetry;
