//! Reine Fachlogik der Steuerung (Meilenstein M3, PLAN.md §1 und §3, ARCHITEKTUR.md §4).
//!
//! **Rein:** keine I/O, kein Netz, kein Async, keine Uhr. Jede Entscheidung ist eine Funktion
//! `entscheide(zustand, eingänge, jetzt, konfig) -> (neuer_zustand, Absichten)`; Uhr (`now_ms`) und Konfiguration
//! kommen als Eingabe. Geschrieben wird nie hier, sondern nur über das Schreibtor `dvhub-gate`; Bausteine mit
//! Schreibwirkung liefern dafür Schreibabsichten bzw. Aufträge, die die Schale ausführt und zurückmeldet.
//!
//! Jeder Baustein ist ein Port eines Node-Moduls (`feat/vcl-tor` 8c0f34ea) und wird gegen die Golden-Vektoren aus
//! der Node-Testsuite abgespielt (`testdata/vectors`, Tests unter `crates/dvhub-control/tests`). Bewusste
//! Abweichungen stehen in `docs/ABWEICHUNGEN.md` (Abschnitt P5).
//!
//! | Modul | Node-Quelle |
//! |---|---|
//! | [`not_halt`] | `services/emergency-stop/policy.js` |
//! | [`grid_connection`] | `services/grid-connection/index.js` (reine Exporte, ohne `createGridConnectionGuard`) |
//! | [`import_limit`] | `services/import-limit/core.js` |
//! | [`feed_in_arbiter`] | `services/feed-in-limit-arbiter.js` |
//! | [`paragraph14a`] | `services/paragraph14a/rules.js` + reine Exporte von `services/paragraph14a/index.js` |
//! | [`peak_shaving`] | `services/peak-shaving/index.js` (reine Exporte; + `beta-features.js` Update-Kanal) |
//! | [`power_limits`] | `services/power-limits.js` |
//! | [`battery_stages`] | `battery-stages.js` |
//! | [`feed_in_cap`], [`pv_stretch`] | Zusatz (A-P09-39): Einspeisegrenze der Planung, gestrecktes PV-Laden |
//! | [`grid_share`] | `services/optimizer/grid-share.js` (reine Exporte, Rauschfilter) |
//! | [`grid_share_tracker`] | `services/optimizer/grid-share.js` `createGridShareTracker` (Zustandsautomat ohne Dateien) |
//! | [`eos_zeitplan`] | `co-export-setpoint.js`, `eos-zeitplan-map.js` |
//! | [`ev_minmax`] | `services/optimizer/ev-minmax.js` (+ `ev-departure.js` `zonedToUtcMs`) |
//! | [`schedule_eval`] | `schedule-eval.js` (reine Exporte) |
//! | [`schedule_runtime`] | `schedule-runtime.js` (Regel-Fenster, Neuladen, Selbst-Abschaltung) |
//! | [`tz`] | `tz-fast.js` (`localDate`, nur Europe/Berlin) |

pub mod battery_stages;
pub mod ems;
pub mod eos_zeitplan;
pub mod ev_minmax;
pub mod feed_in_arbiter;
pub mod feed_in_cap;
pub mod grid_connection;
pub mod grid_share;
pub mod grid_share_tracker;
pub mod import_limit;
pub mod js;
pub mod not_halt;
pub mod paragraph14a;
pub mod peak_shaving;
pub mod power_limits;
pub mod pv_stretch;
pub mod schedule_eval;
pub mod schedule_runtime;
pub mod tz;
