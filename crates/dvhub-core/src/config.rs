//! [`ConfigHandle`] – die geladene `config.json` für alle Dienste, mit Neuladen (A9).
//!
//! Laden/Normalisieren/Speichern macht `dvhub-config`. Hier liegt nur die Verteilung: ein `watch`-Kanal mit
//! dem jeweils gültigen Stand. Wer Änderungen braucht, abonniert ([`ConfigHandle::subscribe`]) und baut seinen
//! Zustand beim nächsten Takt neu auf – wie Node, das bei jedem Zugriff `getCfg()` liest.

use dvhub_config::LoadedConfig;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::watch;

/// Vom SunSpec-Scan des Pollers aufgelöste Schreibpunkte (`controlWrite.<name>` mit Adresse), gültig nur für den
/// Konfigurationsstand, aus dem der Poller sie berechnet hat.
struct ResolvedControlWrite {
    base: Arc<LoadedConfig>,
    points: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone)]
pub struct ConfigHandle {
    tx: Arc<watch::Sender<Arc<LoadedConfig>>>,
    resolved: Arc<Mutex<Option<ResolvedControlWrite>>>,
    /// Sperre für jeden Speicherweg (Lesen des Stands, Zusammenführen, Prüfen, Schreiben, Veröffentlichen).
    edit: Arc<tokio::sync::Mutex<()>>,
}

tokio::task_local! {
    /// Kennung der Sperre, die die laufende Aufgabe schon hält (damit `save_and_apply` unter [`ConfigHandle::with_edit_lock`] nicht
    /// ein zweites Mal wartet).
    static EDIT_HELD: usize;
}

impl ConfigHandle {
    /// Start: wie Node `applyLoadedConfig` → `applySystemTimeZone(cfg)` vor dem ersten Lesen.
    pub fn new(mut initial: LoadedConfig) -> Self {
        apply_time_zone(&mut initial);
        let (tx, _rx) = watch::channel(Arc::new(initial));
        Self { tx: Arc::new(tx), resolved: Arc::new(Mutex::new(None)), edit: Arc::new(tokio::sync::Mutex::new(())) }
    }

    /// Führt `body` unter der gemeinsamen Speichersperre aus. Wer einen neuen Stand aus dem aktuellen ableitet (lesen,
    /// zusammenführen, prüfen, speichern, veröffentlichen), muss den **ganzen** Ablauf hier hineinlegen und den Stand erst
    /// **innerhalb** lesen; sonst überschreibt ein gleichzeitiger zweiter Speichervorgang den ersten mit altem Stand.
    /// Wiedereintritt derselben Aufgabe (z. B. `save_and_apply` innerhalb) wartet nicht noch einmal.
    pub async fn with_edit_lock<F: std::future::Future>(&self, body: F) -> F::Output {
        let id = Arc::as_ptr(&self.edit) as usize;
        if EDIT_HELD.try_with(|h| *h == id).unwrap_or(false) {
            return body.await;
        }
        let _guard = self.edit.lock().await;
        EDIT_HELD.scope(id, body).await
    }

    /// Gültiger Stand (billig: ein `Arc`-Klon).
    pub fn current(&self) -> Arc<LoadedConfig> {
        Arc::clone(&self.tx.borrow())
    }

    /// Effektive Konfig als JSON (`getCfg()` in Node).
    pub fn effective(&self) -> serde_json::Value {
        self.current().effective_config.clone()
    }

    /// Wie [`Self::effective`], aber mit den vom SunSpec-Scan aufgelösten Schreibadressen (`controlWrite.<name>`).
    /// Node: der Scan schreibt die Adresse in dasselbe `cfg`-Objekt, das der Regler über `getCfg()` liest
    /// (`polling.js:587–588,638–641`). Gilt nur, solange der Stand der Konfiguration derselbe ist wie beim Scan.
    pub fn effective_resolved(&self) -> serde_json::Value {
        let cur = self.current();
        let mut v = cur.effective_config.clone();
        let g = self.resolved.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(r) = g.as_ref().filter(|r| Arc::ptr_eq(&r.base, &cur))
            && let Some(serde_json::Value::Object(cw)) = v.get_mut("controlWrite")
        {
            for (k, c) in &r.points {
                if let Some(slot) = cw.get_mut(k) {
                    *slot = c.clone();
                }
            }
        }
        v
    }

    /// Der Poller meldet die aufgelösten Schreibpunkte zu dem Stand `base`, aus dem er seinen Plan gebaut hat. Ein
    /// inzwischen veröffentlichter neuer Stand lässt sie verfallen. Gibt `true` zurück, wenn sich etwas geändert hat.
    pub fn publish_resolved_control_write(&self, base: &Arc<LoadedConfig>, points: serde_json::Map<String, serde_json::Value>) -> bool {
        let mut g = self.resolved.lock().unwrap_or_else(PoisonError::into_inner);
        if g.as_ref().is_some_and(|r| Arc::ptr_eq(&r.base, base) && r.points == points) {
            return false;
        }
        *g = Some(ResolvedControlWrite { base: Arc::clone(base), points });
        true
    }

    /// Änderungen abonnieren.
    pub fn subscribe(&self) -> watch::Receiver<Arc<LoadedConfig>> {
        self.tx.subscribe()
    }

    /// Neuen Stand veröffentlichen (nach Speichern oder Neuladen; `dvhub-api`). Alle Abonnenten werden geweckt.
    ///
    /// Die Systemzeitzone gilt für jeden neuen Stand (Node `saveAndApplyConfig` → `applySystemTimeZone`), auch wenn
    /// ein Dienst (§14a-Geräte, Zeitplan-Standardwerte) die frisch geladene Config selbst veröffentlicht.
    pub fn publish(&self, mut next: LoadedConfig) {
        apply_time_zone(&mut next);
        self.tx.send_replace(Arc::new(next));
    }

    /// Node `refreshDerivedBatteryCapacity()` (`server.js:3273`, stündlich): zieht den aus den Akku-Ausbaustufen abgeleiteten
    /// Jetzt-Wert nach, wenn der Kalendertag (Berlin) über eine Stufengrenze gelaufen ist. Ändert nur die wirksame
    /// Konfiguration; Fallback ist der gespeicherte Handwert. Gibt `(vorher, jetzt)` bei einem Wechsel zurück.
    pub async fn refresh_derived_battery_capacity(&self, now_ms: i64) -> Option<(f64, f64)> {
        self.with_edit_lock(async {
            let cur = self.current();
            let stages = cur.effective_config.pointer("/optimizer/batteryStages").and_then(serde_json::Value::as_array)?;
            if stages.is_empty() {
                return None;
            }
            let previous = dvhub_config::js::to_number(cur.effective_config.pointer("/optimizer/batteryCapacityWh"));
            let derived = dvhub_config::normalize::resolve_battery_capacity_wh_for_date(
                stages,
                &dvhub_config::normalize::berlin_local_date(now_ms),
                cur.raw_config.pointer("/optimizer/batteryCapacityWh"),
            )?;
            if !derived.is_finite() || derived <= 0.0 || derived == previous {
                return None;
            }
            let mut next = (*cur).clone();
            next.effective_config["optimizer"]["batteryCapacityWh"] = dvhub_config::js::num(derived);
            self.publish(next);
            Some((previous, derived))
        })
        .await
    }

    /// Von der Platte neu laden und veröffentlichen. Bei einem Fehler bleibt der alte Stand (wie Node, das beim
    /// Neuladen einen Wurf meldet und weiterläuft).
    pub fn reload_from_disk(&self) -> Result<Arc<LoadedConfig>, String> {
        let path = self.current().path.clone();
        let mut next = dvhub_config::load_config_file(&path).map_err(|e| e.to_string())?;
        apply_time_zone(&mut next);
        self.publish(next);
        Ok(self.current())
    }
}

/// Node `applySystemTimeZone(cfg)` nach jedem Laden (`server.js:280`): `schedule.timezone` (sonst `Europe/Berlin`) nach
/// `epex.timezone`/`optimizer.timezone`, sofern diese Objekte da sind; `dvhub-api` wendet sie nach dem Speichern selbst an.
fn apply_time_zone(c: &mut LoadedConfig) {
    let _ =
        dvhub_config::system_timezone::apply_system_time_zone(&mut c.effective_config, dvhub_config::system_timezone::process_time_zone());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn neuer_stand_weckt_abonnenten() {
        let h = ConfigHandle::new(crate::empty_config("/nicht/da/config.json"));
        let mut rx = h.subscribe();
        let mut next = crate::empty_config("/nicht/da/config.json");
        next.effective_config = serde_json::json!({"httpPort": 8099});
        h.publish(next);
        rx.changed().await.expect("geweckt");
        assert_eq!(h.effective()["httpPort"], 8099);
    }

    /// Befund V-REST1: `publish` darf die Zone nicht unangewandt lassen (§14a-Geräte speichern, Zeitplan-Standardwerte).
    #[tokio::test]
    async fn publish_wendet_die_zone_an() {
        let h = ConfigHandle::new(crate::empty_config("/nicht/da/config.json"));
        let mut next = crate::empty_config("/nicht/da/config.json");
        next.effective_config =
            serde_json::json!({"schedule": {"timezone": "UTC"}, "epex": {"timezone": "Europe/Berlin"}, "optimizer": {}});
        h.publish(next);
        assert_eq!(h.effective()["epex"]["timezone"], "UTC");
        assert_eq!(h.effective()["optimizer"]["timezone"], "UTC");
    }

    /// Befund V-API1: zwei Speicherwege, die den Stand erst lesen und dann schreiben, dürfen sich nicht überlappen;
    /// derselbe Ablauf darf die Sperre aber erneut betreten (`save_and_apply` innerhalb).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn edit_lock_serialisiert_lesen_und_schreiben() {
        let h = ConfigHandle::new(crate::empty_config("/nicht/da/config.json"));
        let zaehler = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let mut tasks = vec![];
        for _ in 0..8 {
            let (h, z) = (h.clone(), zaehler.clone());
            tasks.push(tokio::spawn(async move {
                h.with_edit_lock(async {
                    let gelesen = z.load(std::sync::atomic::Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    // Innen erneut betreten: kein Selbst-Stau.
                    h.with_edit_lock(async {}).await;
                    z.store(gelesen + 1, std::sync::atomic::Ordering::SeqCst);
                })
                .await;
            }));
        }
        for t in tasks {
            t.await.expect("Aufgabe");
        }
        assert_eq!(zaehler.load(std::sync::atomic::Ordering::SeqCst), 8, "kein verlorenes Schreiben");
    }

    /// Befund 16 P1: eine ab heute gültige Ausbaustufe greift im laufenden Betrieb, ohne Speichern und Neustart.
    #[tokio::test]
    async fn ausbaustufe_wird_im_betrieb_nachgezogen() {
        let mut c = crate::empty_config("/nicht/da/config.json");
        let stages =
            serde_json::json!([{"startDate": "2020-01-01", "capacityWh": 10000}, {"startDate": "2026-12-15", "capacityWh": 15000}]);
        c.raw_config = serde_json::json!({"optimizer": {"batteryStages": stages}});
        c.effective_config = serde_json::json!({"optimizer": {"batteryStages": stages, "batteryCapacityWh": 10000}});
        let h = ConfigHandle::new(c);
        let day = |d: i64| d * 86_400_000 + 12 * 3_600_000;
        // 14.12.2026 = Tag 20801 seit 1970; vor der Stufe bleibt es bei 10 kWh.
        assert_eq!(h.refresh_derived_battery_capacity(day(20_801)).await, None);
        assert_eq!(h.refresh_derived_battery_capacity(day(20_802)).await, Some((10000.0, 15000.0)));
        assert_eq!(h.effective()["optimizer"]["batteryCapacityWh"], 15000);
        assert_eq!(h.refresh_derived_battery_capacity(day(20_803)).await, None, "unverändert: keine Meldung");
    }

    /// Die Zone gilt schon beim Start, nicht erst nach dem ersten Speichern.
    #[test]
    fn zeitzone_beim_start_angewandt() {
        let mut c = crate::empty_config("/nicht/da/config.json");
        c.effective_config = serde_json::json!({"schedule": {"timezone": "UTC"}, "epex": {}, "optimizer": {}});
        let h = ConfigHandle::new(c);
        assert_eq!(h.effective()["epex"]["timezone"], "UTC");
        assert_eq!(h.effective()["optimizer"]["timezone"], "UTC");
        let mut c = crate::empty_config("/nicht/da/config.json");
        c.effective_config = serde_json::json!({"epex": {}});
        assert_eq!(ConfigHandle::new(c).effective()["epex"]["timezone"], "Europe/Berlin");
    }
}

#[cfg(test)]
mod resolved_tests {
    use super::*;
    use serde_json::json;

    fn handle() -> ConfigHandle {
        let mut c = crate::empty_config("/nicht/da/config.json");
        c.effective_config =
            json!({"controlWrite": {"wMaxLimPct": {"enabled": true, "sunspec": {"model": 123}}, "andere": {"address": 7}}});
        ConfigHandle::new(c)
    }

    fn punkt(adr: i64) -> serde_json::Map<String, serde_json::Value> {
        let mut m = serde_json::Map::new();
        m.insert("wMaxLimPct".into(), json!({"enabled": true, "sunspec": {"model": 123}, "address": adr}));
        m.insert("fremd".into(), json!({"address": 1}));
        m
    }

    #[test]
    fn aufgeloeste_adresse_gilt_nur_fuer_den_stand_des_scans() {
        let h = handle();
        assert!(h.effective_resolved()["controlWrite"]["wMaxLimPct"]["address"].is_null());
        let base = h.current();
        assert!(h.publish_resolved_control_write(&base, punkt(40_013)));
        assert!(!h.publish_resolved_control_write(&base, punkt(40_013)), "unverändert");
        let v = h.effective_resolved();
        assert_eq!(v["controlWrite"]["wMaxLimPct"]["address"], json!(40_013));
        assert!(v["controlWrite"].get("fremd").is_none(), "nur vorhandene Punkte");
        assert_eq!(v["controlWrite"]["andere"]["address"], json!(7));
        // Roh bleibt roh.
        assert!(h.effective()["controlWrite"]["wMaxLimPct"]["address"].is_null());
        // Neuer Konfigurationsstand (z. B. anderer Endpunkt): die alte Adresse darf nicht weiter gelten.
        let mut next = crate::empty_config("/nicht/da/config.json");
        next.effective_config = base.effective_config.clone();
        h.publish(next);
        assert!(h.effective_resolved()["controlWrite"]["wMaxLimPct"]["address"].is_null());
    }
}
