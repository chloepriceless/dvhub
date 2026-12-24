//! Ports in den Regeltakt (`dvhub-kern`): was andere Pakete je Takt beisteuern.
//!
//! Der Kern fragt je Takt über einen Adapter (`dvhub_kern::regeltakt::PortHooks`) diese Ports ab; jedes Paket setzt
//! seinen Teil beim Verdrahten in `ctx.ports.<port>` ein (`install`). Leer-Umsetzungen verhalten sich wie Node ohne
//! den jeweiligen Dienst.
//!
//! | Port | Anbieter | Node |
//! |---|---|---|
//! | [`GridHooks`] | `dvhub-grid` | `gridShare.isLocked`, `gridConnection.*`, `peakShaving.clampGridSetpoint`, `p14aBatteryGridW`, Mehr-GX |
//! | [`SocHooks`] | `dvhub-sungrow` | Sungrow fensterrelativer SoC → echt, niedrigerer SoC zweier WR |
//! | [`MarketAutomation`] | `dvhub-iface` | kleine Börsenautomatik (`regenerateSmallMarketAutomationRules`) |
//! | [`SchedulePersist`] | `dvhub-store` | Schnappschuss nach `persistConfig` (`schedule_snapshots`) |
//! | [`FeedInLimitHooks`] | `dvhub-watch` | feste Einspeisegrenze (`feedInCap.limitForLoop`), Begrenzer im Not-Halt |
//! | [`DvFeedInLimit`] | `dvhub-kern` → `dvhub-watch` | Schreibweg der DV-Einspeisegrenze (`applyDvFeedInLimit`) |
//! | [`PollCycleListener`] | `dvhub-watch` ← `dvhub-read` | Wächter im Poll-Takt |
//! | [`CtrlView`] | `dvhub-kern` → `dvhub-grid`, `dvhub-iface` | lesender Zugriff auf `state.ctrl` |
//! | [`GridTakt`] (mit [`KernTakt`]) | `dvhub-grid` → `dvhub-kern` | Entladetakt Peak Shaving, Mehr-GX-Übergabe mit Kern-Zugang |

use serde_json::{Map, Value};

/// Ergebnis des Peak-Shaving-Deckels (Node `clampGridSetpoint`).
#[derive(Debug, Clone, PartialEq)]
pub struct PeakClamp {
    pub value: f64,
    pub clamped: bool,
    pub mode: Option<String>,
    pub reason: String,
    pub limit_w: Option<f64>,
    pub target_w: Option<f64>,
    /// Budget-Modus (Node protokolliert ihn bei `peak_shaving_clamp` mit). `None` = ohne Budget.
    pub budget_mode: Option<String>,
}

/// Netz-Beiträge zum Takt (`dvhub-grid`).
pub trait GridHooks: Send + Sync {
    /// Netzstrom im Akku gesperrt (`gridShare.isLocked`).
    fn grid_share_locked(&self) -> bool {
        false
    }
    /// Decke des positiven Sollwerts durch den Netzanschluss (`gridConnection.batteryCeilingW`).
    fn battery_ceiling_w(&self) -> Option<f64> {
        None
    }
    /// Entlade-Boden „Akku zuerst“ (`gridConnection.dischargeFloorW`).
    fn discharge_floor_w(&self) -> Option<f64> {
        None
    }
    /// Merker der Akku-Hilfe (`gridConnection.persistedRestoreW`).
    fn persisted_restore_w(&self) -> Option<f64> {
        None
    }
    /// Peak-Shaving-Deckel des Netz-Sollwerts: `None` = nicht aktiv.
    fn peak_shaving_clamp(&self, _cfg: &Value, _value: f64, _source: &str) -> Option<PeakClamp> {
        None
    }
    /// §14a-Anteil des Akkus am Budget (`state.ctrl.p14aBatteryGridW`).
    fn p14a_battery_grid_w(&self) -> Option<f64> {
        None
    }
    /// §14a-Deckel der Wallbox (`state.ctrl.p14aWallboxCapW`); der Kern legt ihn auf `ctrl`, damit Wallbox-Brücke und
    /// EEBUS ihn lesen.
    fn p14a_wallbox_cap_w(&self) -> Option<f64> {
        None
    }
    /// Akku-Kapazität/Ladeleistung für die Live-SoC-Reserve (Mehr-GX: beide Akkus); Vorgabe unverändert.
    fn planning_cfg(&self, cfg: &Value) -> Value {
        cfg.clone()
    }
    /// An die erreichte Spitze **angepasstes** Peak-Shaving-Ziel für EOS (Node `ctx.peakShaving.eosTargetW(cfg)`). `None` = Peak Shaving nicht aktiv bzw. kein Dienst; der Aufrufer (`dvhub-optimizer`/`dvhub-ev`) rechnet dann wie bisher
    /// mit dem eingestellten Ziel.
    fn peak_shaving_eos_target_w(&self, _cfg: &Value) -> Option<f64> {
        None
    }
    /// EOS-Schwelle je Steuertakt vor dem Schreiben von `gridSetpointW` (Node schedule-eval 3176–3185:
    /// `eosThreshold.tick(eff.value == null ? null : eff.rule)`); Ergebnis → `state.ctrl.eosThreshold`. Vorgabe `null`.
    fn eos_threshold_tick(&self, _rule: Option<&Value>) -> Value {
        Value::Null
    }
    /// Node `floorHandoff.onFloorHold({target, requested, original, source})` innerhalb von `applyControlTarget`
    /// (schedule-eval 2410): neuer Wert oder `None`. `kern_state` = `{ctrl, schedule}` des Kerns
    /// (liest `schedule.manualOverride`, `schedule.lastWrite`, `ctrl`). Vorgabe: Node ohne Mehr-GX.
    fn floor_hold(&self, _cfg: &Value, _req: &Value, _kern_state: &Value) -> Option<f64> {
        None
    }
    /// Node `floorHandoff.isStopRestore(value)` (schedule-eval 1966): das Not-Halt-Tor lässt genau
    /// diesen Write durch. Vorgabe `false`.
    fn floor_stop_restore(&self, _value: f64) -> bool {
        false
    }
    /// Mehr-GX-Zweig von Node `multi-gx/planning.js#planningSocPct` (zweite GX, nach Kapazität gewichtet). Gilt nur ohne Sungrow – mit Sungrow nimmt die Kette in `serve` [`SocHooks`].
    /// Vorgabe `victron.soc`.
    fn planning_soc_pct(&self, victron: &Value) -> Option<Value> {
        victron.get("soc").cloned()
    }
    /// Mehr-GX-Zweig von Node `planningMinSocPct(ctx, primary)`. Vorgabe `primary`.
    fn planning_min_soc_pct(&self, primary: f64) -> f64 {
        primary
    }
    /// Akku der zweiten GX für die Flussaufteilung (Node `followerBatteryForFlow`): `(Leistung W, + = Laden; SoC %)`,
    /// `None` = keine einbezogen oder Werte zu alt.
    fn follower_battery(&self) -> Option<(f64, f64)> {
        None
    }
    /// Node `ctx.p14a.update()` (EEBUS bei geänderter Bezugsgrenze); `false` = kein §14a-Dienst,
    /// EEBUS teilt dann selbst auf.
    fn p14a_update(&self) -> bool {
        false
    }
    /// Node `Number(ctx.p14a?.pminW?.())` (Mindestleistung); `NaN` = kein §14a-Dienst.
    fn p14a_pmin_w(&self) -> f64 {
        f64::NAN
    }
}

/// Leer: kein Netz-Dienst.
pub struct NoGridHooks;
impl GridHooks for NoGridHooks {}

/// Ergebnis von Node `sungrowSystemCapacityInput(ctx, cfg, mainCapWh)` (grid-share-poll.js Z. 47–68):
/// Kapazität und Ladestand des Netzstrom-Zählers bei zwei Sungrow-WR im Parallelbetrieb. `capacity_missing` = die
/// Summe ist unbekannt (Zweit-Kapazität fehlt) → wie eine fehlende Kapazität behandeln (keine Kappung, nichts
/// abbuchen).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SystemCapacity {
    /// Kapazität der System-Akkus (Summe beider WR) oder `None` = unbekannt.
    pub capacity_wh: Option<f64>,
    /// Echter System-SoC (beide WR gemeldet), `None` = unbekannt (Slave ohne frische Werte).
    pub soc_pct: Option<f64>,
    /// Fehlende Kapazität: Zweit-Kapazität ungültig → Summe unbekannt.
    pub capacity_missing: bool,
}

/// SoC-Beiträge (`dvhub-sungrow` Sungrow).
pub trait SocHooks: Send + Sync {
    /// Echter SoC für Stopp-Bedingungen; Vorgabe `victron.soc`.
    fn planning_soc_pct(&self, victron: &Value) -> Option<Value> {
        victron.get("soc").cloned()
    }
    /// SoC für den Entlade-Boden (niedrigerer der beiden WR); Vorgabe `victron.soc`.
    fn floor_soc_pct(&self, victron: &Value) -> Option<Value> {
        victron.get("soc").cloned()
    }
    /// Sungrow-Teil von Node `multi-gx/planning.js#planningCfg` (Master + zweiter WR: Lade-/Entladeleistung und
    /// Kapazität addiert, `sungrowSystemLimits`). Der Kern wendet ihn **vor**
    /// [`GridHooks::planning_cfg`] an; `None` = kein Sungrow-Zweig, Konfig unverändert weiter.
    fn planning_cfg(&self, _cfg: &Value) -> Option<Value> {
        None
    }
    /// Node `planningMinSocPct(ctx, primary)`: Sungrow = max(primär, Geräte-Min-SoC je WR +
    /// Puffer), sonst Mehr-GX ([`GridHooks::planning_min_soc_pct`]). Vorgabe `primary`.
    fn planning_min_soc_pct(&self, primary: f64) -> f64 {
        primary
    }
    /// Systemkapazität/Ladestand des Netzstrom-Zählers bei zwei Sungrow-WR (Node `sungrowSystemCapacityInput`,
    /// grid-share-poll.js Z. 47–68). `None` = wird gerade NICHT aggregiert
    /// (`resolveSecondInverter(cfg).aggregateTelemetry` aus) → der normale (Master-only-) Pfad gilt.
    fn system_capacity_input(&self, _cfg: &Value, _main_cap_wh: f64) -> Option<SystemCapacity> {
        None
    }
    /// M37: Ist ein zweiter Sungrow-WR zum Zusammenzählen eingebunden (`aggregateTelemetry`), liefert aber gerade
    /// keine frischen Werte (Node `sungrowSlaveMissing`, grid-share-poll.js Z. 41–45)? Vorgabe `false`.
    fn second_inverter_missing(&self) -> bool {
        false
    }
}

/// Feste Einspeisegrenze und Begrenzer 2706 → Regeltakt (`dvhub-watch` setzt ein). Eigener Port statt `GridHooks`, weil der Begrenzer bei `dvhub-watch` liegt, die Netz-Haken bei `dvhub-grid`.
///
/// Not-Halt-Vertrag: der Kern hält beim Aufruf von [`Self::emergency_stop_feed_in_limit`] seine Halt-Sperre – die
/// Umsetzung darf den Schreibweg ([`DvFeedInLimit`]) dort **nicht** selbst rufen (Verklemmung), sondern liefert nur
/// die Grenze; geschrieben wird vom Kern, das Ergebnis kommt über [`Self::emergency_stop_feed_in_limit_done`] zurück
/// (Node `arbiter.emergencyStop()` → `applyLimit(kept)` → Protokoll `feed_in_limit`).
pub trait FeedInLimitHooks: Send + Sync {
    /// Feste Einspeisegrenze als Regelschleife (Node `ctx.feedInCap.limitForLoop()`): Grenze in W, `None` = aus.
    fn feed_in_cap_limit_w(&self) -> Option<f64> {
        None
    }
    /// Zähler frisch laut Einspeisegrenzen-Dienst (Node `ctx.feedInCap.meterFresh()`); `None` = Dienst fehlt → der
    /// Kern prüft selbst (`meter.ok` und jünger als 15 s).
    fn feed_in_cap_meter_fresh(&self) -> Option<bool> {
        None
    }
    /// Not-Halt (Node `setEmergencyStop` → Schiedsrichter `emergencyStop()` → `applyDvFeedInLimit(limit)`): siehe [`FeedInStop`].
    fn emergency_stop_feed_in_limit(&self) -> FeedInStop {
        FeedInStop::Nothing
    }
    /// Ergebnis des Schreibschritts nach [`FeedInStop::Write`] (`Err` mit Node-Text); Rückgabe landet in der Antwort
    /// von `/api/control/stop` unter `devices.feedInLimit` (`None` = Feld bleibt `null`).
    fn emergency_stop_feed_in_limit_done(&self, _result: Result<(), String>) -> Option<Value> {
        None
    }
    /// Wirksame Einspeisegrenze in W (Node `ctx.feedInLimit.effective()`, kompakter App-Stand/Installateurs-Portal). `None` = keine Grenze bzw. kein Schiedsrichter.
    fn effective_limit_w(&self) -> Option<f64> {
        None
    }
    /// Quellen der Einspeisegrenze (Node `ctx.feedInLimit.sources()`). Vorgabe `{}`.
    fn limit_sources(&self) -> Value {
        Value::Object(serde_json::Map::new())
    }
    /// Node `!!ctx.feedInLimit`: gibt es einen Schiedsrichter? Ohne ihn regelt LUOX eine
    /// Teilvorgabe ganz ab (`dv_partial_as_off`) wie Node.
    fn has_source_limit(&self) -> bool {
        false
    }
    /// Node `ctx.feedInLimit.set(source, w)` (Quellen `eebus_lpp`, `dv`); `None` nimmt die Grenze
    /// dieser Quelle zurück. `Err` mit Node-Text. Geschrieben wird über den Schiedsrichter (`dvhub-grid`) und damit über den
    /// Schreibweg der Einspeisegrenze im Kern – nie direkt.
    fn set_source_limit(
        &self,
        _source: &str,
        _w: Option<f64>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>> {
        Box::pin(async { Ok(()) })
    }
}

/// Antwort des Einspeise-Schiedsrichters auf den Not-Halt ([`FeedInLimitHooks::emergency_stop_feed_in_limit`]).
#[derive(Debug, Clone, PartialEq)]
pub enum FeedInStop {
    /// Kein Schiedsrichter (Node ohne `arbiter`): nichts schreiben, `devices.feedInLimit` bleibt `null`.
    Nothing,
    /// Nichts schreiben, der Wert geht unverändert nach `devices.feedInLimit` – Node `{ ok: true, skipped:
    /// 'unchanged' }`, wenn die verbleibende Grenze schon gilt (`feed-in-limit-arbiter.js:104`, P03-18).
    Skip(Value),
    /// Der Kern setzt unter der Halt-Sperre die DV-Einspeisegrenze: `None` = Rücknahme (Aktion `haltNeutralize`),
    /// `Some(w)` = Schutzgrenze `w`; danach [`FeedInLimitHooks::emergency_stop_feed_in_limit_done`].
    Write(Option<f64>),
}

/// Leer: keine feste Einspeisegrenze, kein Begrenzer.
pub struct NoFeedInLimitHooks;
impl FeedInLimitHooks for NoFeedInLimitHooks {}

/// Gilt ein wartender Auftrag noch? (siehe [`DvFeedInLimit::apply`])
pub type StillValid = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// Schreibweg der DV-Einspeisegrenze (Node `scheduler.applyDvFeedInLimit`, `schedule-eval.js:1154`: Sequenz
/// `dvFeedInLimitW` mit `saveBefore`/`restore` über das Tor). `dvhub-kern` setzt ein, der Begrenzer (`dvhub-watch`) ruft. `None` = Rücknahme.
///
/// `still_valid` fragt der Anbieter unter seiner eigenen Sperre unmittelbar vor dem Write: `false` = der Auftrag ist
/// inzwischen überholt (Not-Halt nahm die Grenze zurück, während er wartete) → nichts schreiben, Fehler zurück.
///
/// Fehler: [`super::PortError::Rejected`] nur, wenn am Gerät nachweislich der alte Wert gilt; alles andere heißt „kann angekommen sein“.
#[async_trait::async_trait]
pub trait DvFeedInLimit: Send + Sync {
    async fn apply(&self, _limit_w: Option<f64>, _still_valid: StillValid) -> super::PortResult<()> {
        Err(super::PortError::NotYet("DvFeedInLimit (P02)"))
    }
}

/// Leer: kein Schreibweg (`NotYet`; der Begrenzer protokolliert einmal `feed_in_limit_unwired`).
pub struct NoDvFeedInLimit;
#[async_trait::async_trait]
impl DvFeedInLimit for NoDvFeedInLimit {}

/// Ein abgeschlossener Poll-Durchlauf (Node `onPollComplete`, `polling.js:1777/1781`), für die Wächter (`dvhub-watch`) im
/// Poll-Takt. `meter`/`victron` in Node-Form (`state.meter`, `state.victron`).
#[derive(Debug, Clone)]
pub struct PollCycle {
    pub wall_ms: i64,
    pub mono: std::time::Instant,
    pub meter: Value,
    pub victron: Value,
    /// `state.dvRegs[0,1,3,4]` dieses Takts (Node `polling.js:1259–1262`; Index 2 ungenutzt), für den DV-Modbus-Server (`dvhub-iface`).
    pub dv_regs: [u16; 5],
}

/// Änderungen der Wächter an `state.meter`/`state.victron` in einem Takt: die Schlüssel ersetzen
/// die obersten Felder (`victron.freeze`, `freezeSuspect`, `setpointFollow`, `sourceMismatch`, zurückdatierte
/// `fieldUpdatedAt`, `meter.ok`/`meter.error`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StatePatch {
    pub meter: Map<String, Value>,
    pub victron: Map<String, Value>,
}

impl StatePatch {
    pub fn is_empty(&self) -> bool {
        self.meter.is_empty() && self.victron.is_empty()
    }
    /// Auf den Stand legen (nur Objekte; ein `null`-Stand bleibt `null`).
    pub fn apply(&self, meter: &mut Value, victron: &mut Value) {
        if let Some(m) = meter.as_object_mut() {
            m.extend(self.meter.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        if let Some(v) = victron.as_object_mut() {
            v.extend(self.victron.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
    }
}

/// Wer in jedem Poll-Durchlauf etwas tun muss (`dvhub-watch`: Einfrier-Wächter, Entlade-Wächter, Kreuzprobe).
///
/// Ablauf je Takt im Poller (`dvhub-read`, wie Node `polling.js:1770` „NACH allen Reads/Ableitungen, VOR dem Snapshot“):
/// Stand bauen → [`Self::after_poll`] aller Einträge von `ctx.ports.poll_cycle` nach [`Self::order`], sonst in
/// Eintrage-Reihenfolge; nach jedem liegen die [`Self::state_patch`] der bisherigen Einträge auf dem Stand, den der
/// nächste sieht → erst dann veröffentlichen (Scheiben, Telemetrie).
/// So sieht der Kern `victron.freeze`/`sourceMismatch` im selben Takt (Entlade-Boden bei eingefrorenen Werten).
/// Langes in eine eigene Aufgabe (der Poller wartet).
#[async_trait::async_trait]
pub trait PollCycleListener: Send + Sync {
    async fn after_poll(&self, cycle: &PollCycle);
    /// Kleinere zuerst. Wer mit dem von den Wächtern geprüften Stand rechnet (Netzstrom-Zähler), nimmt 1.
    fn order(&self) -> u8 {
        0
    }
    /// Felder, die vor dem Veröffentlichen dieses Takts auf `meter`/`victron` gelegt werden (`None` = keine).
    fn state_patch(&self, _cycle: &PollCycle) -> Option<StatePatch> {
        None
    }
}

/// Leer: SoC aus `victron.soc`.
pub struct NoSocHooks;
impl SocHooks for NoSocHooks {}

/// Kleine Börsenautomatik (`dvhub-iface`).
pub trait MarketAutomation: Send + Sync {
    /// Neu planen; die neuen Regeln oder `None` (nichts geändert).
    fn regenerate(&self, _now_ms: i64, _rules: &[Value]) -> Option<Vec<Value>> {
        None
    }
    /// Node `ctx.regenerateSmallMarketAutomationRules({ force: true })` nach dem Speichern der Konfig: Regeln neu erzeugen und selbst ablegen.
    fn regenerate_forced(&self) {}
}

/// Sperr-Zustand der Steuerung (Node `state.ctrl`), lesend für die Akku-Aktuatoren. `dvhub-kern` setzt ein.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ControlFlags {
    /// Einspeisung gesperrt (Node `feedInBlockedNow(state)`: `_lastDvFeedIn === false`, `_dvPartialBlock`,
    /// `forcedOff`, `negativePriceActive`).
    pub feed_in_blocked: bool,
    /// Laden gesperrt durch den Feldtest „Abregelung testen – Akku nicht laden“ (Node
    /// `curtailmentChargeBlocked(state, now)`). Nicht der Max-SoC-Netzladestopp: der wirkt in Node über den
    /// Sollwert, nicht über diese Flagge.
    pub charge_blocked: bool,
    /// `ctrl.pausedAt` (ms, Not-Halt-Eintritt); `None` = nicht pausiert (Node `pausedAt || 0`).
    pub paused_at_ms: Option<i64>,
}

/// Planungs-Akku (Node `energyBalanceBattery` mit Mehr-GX/Sungrow: Akku-Sicht der Planung statt `victron`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PlanningBattery {
    pub capacity_wh: Option<f64>,
    pub soc_pct: Option<f64>,
    pub min_soc_pct: Option<f64>,
    /// Sungrow-Herkunft des Bodens (Node `planningSocFloorParts`, landet in `energyBalance.battery`): Geräte-Min-SoC …
    pub device_min_soc_pct: Option<f64>,
    /// … und Puffer darüber.
    pub floor_buffer_pct: Option<f64>,
}

/// Lesesicht auf den Planungs-Akku (`dvhub-grid` Mehr-GX, `dvhub-sungrow` Sungrow). `None` = keine eigene Sicht (Node: `victron`).
pub trait PlanningBatteryView: Send + Sync {
    fn planning_battery(&self) -> Option<PlanningBattery> {
        None
    }
}

/// Leer: keine Planungssicht.
pub struct NoPlanningBattery;
impl PlanningBatteryView for NoPlanningBattery {}

/// Lesender Zugriff auf den Kern-Zustand `state.ctrl`: z. B. `p14aBatteryWantW` (`{w, at}`),
/// `eebusConsumptionLimitW`, `eebusConsumptionLimitUntil`, `discretionaryWritesPaused`. `dvhub-kern` setzt ein, Werte in
/// Node-Form; `None` = Schlüssel fehlt (Node `undefined`).
pub trait CtrlView: Send + Sync {
    fn get(&self, _key: &str) -> Option<Value> {
        None
    }
    /// Ist die Abregelung des Direktvermarkters (`forcedOff`) abgelaufen? Der Kern misst die Frist monoton (Node
    /// `ctrlDeadlinePassed(state.ctrl, 'offUntil')`); nie selbst mit der Wanduhr rechnen, sonst gibt ein Zeitsprung
    /// die Einspeisung vor der Frist frei.
    fn dv_lease_expired(&self) -> bool {
        false
    }
}

/// Leer: kein Kern, alle Schlüssel fehlen.
pub struct NoCtrlView;
impl CtrlView for NoCtrlView {}

/// Lesesicht auf [`ControlFlags`].
pub trait ControlStateView: Send + Sync {
    fn flags(&self) -> ControlFlags {
        ControlFlags::default()
    }
    /// Node `deviceWriteGate(cfg)` (schedule-eval.js:386): Gerät nicht (sicher) erkannt oder Konfiguration unsicher →
    /// Fehlertext, dann schreibt kein Akku-Aktuator. `None` = frei. Ohne Kern (Vorgabe) gibt es keine Sperre.
    fn device_gate(&self, _cfg: &Value) -> Option<String> {
        None
    }
}

/// Leer: keine Sperre, nicht pausiert.
pub struct NoControlState;
impl ControlStateView for NoControlState {}

/// Leer: keine Börsenautomatik.
pub struct NoMarketAutomation;
impl MarketAutomation for NoMarketAutomation {}

/// Nach dem Speichern der Zeitplan-Regeln (Node `persistConfig`, server.js:811): der Kern legt Plan-Regeln
/// (`optimizer-rules.json`), Hand-Regeln (`schedule-rules.json`) und geänderte Standardwerte (`config.json`) selbst ab
/// und ruft den Haken **nur, wenn sich Regeln oder Standardwerte geändert haben**. `rules` sind die Hand-Regeln
/// (Node `getManualScheduleRules()`). Umsetzung `dvhub-store`: Schnappschuss in `schedule_snapshots`
/// (Node `telemetryStore.writeScheduleSnapshot`).
pub trait SchedulePersist: Send + Sync {
    fn persist(&self, _source: &str, _rules: &[Value], _schedule_config: &Value) {}
}

/// Leer: kein Schnappschuss (ohne Datenbank).
pub struct NoSchedulePersist;
impl SchedulePersist for NoSchedulePersist {}

/// Zugang zum Kern **während** des Steuertakts (Kern-Sperre gehalten). Umsetzung `dvhub-kern`, gültig nur für die
/// Dauer eines Aufrufs von [`GridTakt`]. Ein Bus-Befehl an den Kern ginge hier nicht: er liefe erst nach dem Takt, ein
/// Warten darauf verklemmte.
#[async_trait::async_trait]
pub trait KernTakt: Send {
    /// Node `applyControlTarget(target, value, source, origin)` im selben Takt; Ergebnis in Node-Form
    /// (`{ok, skipped, reason, error}`).
    async fn apply_control_target(&mut self, target: &str, value: f64, source: &str, origin: &Value) -> Value;
    /// `state.ctrl[key]` lesen; fehlender Schlüssel = `None` (Node `undefined`).
    fn ctrl_get(&self, key: &str) -> Option<Value>;
    /// `state.ctrl[key] = value` (z. B. `_peakShaving` mit Zähler, Rücklesung, Phase).
    fn ctrl_set(&mut self, key: &str, value: Value);
    /// `state.schedule.lastWrite[target]`.
    fn last_write(&self, target: &str) -> Option<Value>;
    /// Node `delete state.schedule.lastWrite[target]` (schedule-eval 2836 „superseded“, 2860 „Rücklesung ≠ letzter
    /// Write“) – sonst liefe eine gleiche Neu-Freigabe in den „unverändert“-Kurzschluss.
    fn forget_last_write(&mut self, target: &str);
    /// Node `deviceWriteGate(cfg)` (schedule-eval 386): Sperrgrund oder `None` = Schreiben erlaubt.
    /// Ohne Vorgabe, damit kein Kern „erlaubt“ meldet, ohne zu prüfen.
    fn device_write_gate(&mut self, cfg: &Value) -> Option<String>;
}

/// Takt-Teile von `dvhub-grid` mit Kern-Zugang (mit `dvhub-grid` abgestimmt): `dvhub-grid` setzt ein, `dvhub-kern` ruft an den Node-Stellen
/// (schedule-eval 3163 und 3452–3458) mit `await` im selben Takt. 2720/2704 liest `dvhub-grid` selbst über
/// `ctx.ports.register_read`, die eingebaute Funktion schreibt über `ctx.gate`. Vorgabe: nichts (Node ohne Dienst).
#[async_trait::async_trait]
pub trait GridTakt: Send + Sync {
    /// Node `floorHandoff.maintain(applyControlTarget)`: vor den Sollwerten.
    async fn floor_handoff_maintain(&self, _cfg: &Value, _kern: &mut dyn KernTakt) {}
    /// Node `peakShavingDischargeTick()` und danach `peakShavingBuiltin.tick()`: nach den Sollwerten und `eosGridHold`,
    /// vor der DV-Steuerung. Fehler protokolliert `dvhub-grid` selbst (`peak_shaving_error`).
    async fn after_setpoints(&self, _cfg: &Value, _kern: &mut dyn KernTakt) {}
}

/// Leer: kein Netz-Dienst im Takt.
pub struct NoGridTakt;
impl GridTakt for NoGridTakt {}
