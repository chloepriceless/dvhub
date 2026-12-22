//! Folgen eines Konfig-Speicherns (08.12.2026).
//!
//! Node `saveAndApplyConfig`/Import/`/api/setup/complete` stößt nach dem Speichern andere Dienste direkt an. In Rust
//! liest `dvhub-api` dafür diese Ports aus `ctx.ports`; die Besitzer setzen ihre Umsetzung beim Verdrahten ein.
//!
//! | Node | Port | Besitzer |
//! |---|---|---|
//! | `licenseService.syncProActive`, `applicableValueService.tick`, `curtailmentService.noteConfigChanged`, `reconcileEosRemote`, PVGIS `refresh`, EOS-Config-Abgleich | [`ConfigSaved`] (mehrere, [`crate::SlotList`]) | `dvhub-ops`, `dvhub-prices`, `dvhub-actuators`, `dvhub-optimizer`, `dvhub-forecast` |
//! | `ctx.getManualScheduleRules` / `replaceManualScheduleRules` | [`ScheduleRules`] | `dvhub-kern` |
//! | `requestEosReplanAfterSave(ctx, 'config')` | [`EosReplan`] | `dvhub-optimizer` |
//! | `ctx.regenerateSmallMarketAutomationRules({force:true})` | [`super::MarketAutomation::regenerate_forced`] | `dvhub-iface` |
//! | `ctx.getApplicableValueStatus()` | [`super::MarketValues::applicable_value_status`] | `dvhub-prices` |
//! | `licenseService.getState()` `max_kwp`/`system_kwp` | [`super::LicenseView::kwp`] | `dvhub-ops` |
//!
//! Die Regeln für Zeitplan + `schedule`-Standardwerte legt der Kern (`dvhub-kern`) selbst ab; [`super::SchedulePersist`] ist
//! nur der Haken für den Schnappschuss danach – das ist die Gegenrichtung.

use serde_json::Value;

/// Rohe Konfig speichern und anwenden (Node `ctx.saveAndApplyConfig(nextRaw)`): für Routen
/// anderer Pakete (`dvhub-ops`: Benachrichtigungen, Uptime Kuma, Lizenz, VPN, Datenspende, Ortsnetz, Installateur). Den Weg
/// hat `dvhub-api` (`dvhub_api::config_routes::save_and_apply`: Platzhalter, Anlagengröße, Zeitzone, `config_saved`,
/// geänderte Pfade); `dvhub serve` setzt den Adapter ein. Ergebnis wie Node
/// `{ ok, changedPaths, restartRequired, restartRequiredPaths }`, Fehler als Node-Text.
#[async_trait::async_trait]
pub trait ConfigWriter: Send + Sync {
    async fn save_and_apply(&self, _ctx: &crate::Ctx, _next_raw: Value) -> Result<Value, String> {
        Err("config writer not wired (P15)".into())
    }
}

/// Leer: Speichern nicht angeschlossen.
pub struct NoConfigWriter;
#[async_trait::async_trait]
impl ConfigWriter for NoConfigWriter {}

/// Ein Dienst, der nach jedem Speichern der Konfig nachzieht (Node: Aufrufe am Ende von `saveAndApplyConfig`).
///
/// Wird **nach** dem Veröffentlichen des neuen Stands über [`crate::ConfigHandle`] gerufen, in der Reihenfolge des
/// Eintragens; darf nicht blockieren (Langes in eine eigene Aufgabe). Fehler meldet der Dienst selbst ins Protokoll.
pub trait ConfigSaved: Send + Sync {
    /// `changed_paths`: geänderte Schlüsselpfade (`schedule.timezone`, `pvPlants`, …), leer = unbekannt/alles.
    fn after_save(&self, changed_paths: &[String], effective: &Value);
}

/// Ergebnis von [`ScheduleRules::replace_manual_rules`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplacedRules {
    /// Zahl der übernommenen Regeln.
    pub count: usize,
    /// `false`: die Regeldatei ließ sich nicht schreiben, die Regeln gelten nur bis zum Neustart.
    pub persisted: bool,
}

/// Manuelle Zeitplan-Regeln lesen/ersetzen (Konfig-Export/-Import). `None` = Dienst nicht da (Node: Funktion fehlt).
/// Asynchron, weil der Regeltakt (`dvhub-kern`) seinen Zustand hinter einer Sperre hält.
#[async_trait::async_trait]
pub trait ScheduleRules: Send + Sync {
    async fn manual_rules(&self) -> Option<Vec<Value>> {
        None
    }
    /// Ersetzt die manuellen Regeln.
    async fn replace_manual_rules(&self, _rules: &[Value]) -> Option<ReplacedRules> {
        None
    }
}

/// Leer: kein Zeitplan-Dienst.
pub struct NoScheduleRules;
#[async_trait::async_trait]
impl ScheduleRules for NoScheduleRules {}

/// EOS-Neuplanung anstoßen (Node `requestEosReplanAfterSave`, `requestEosReplanIfSparse`).
pub trait EosReplan: Send + Sync {
    /// `reason`: `config`, `dayahead`, `tariff`, … wie Node.
    fn request_replan(&self, _reason: &str) {}
}

/// Leer: keine Neuplanung (EOS aus).
pub struct NoEosReplan;
impl EosReplan for NoEosReplan {}
