//! Not-Halt der Wallbox-Brücke: `ok:true` nur, wenn nichts von DVhub stehen bleibt; ein gescheiterter Versuch lässt sich
//! wiederholen und holt die Rücknahme dann nach (A-P10-9).

use async_trait::async_trait;
use dvhub_ev::eos_evcc_bridge::{AdapterCaps, BridgeConfig, BridgeDeps, ChargerAdapter, EosEvccBridge, LimitOpts, StopOpts};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// Zustand der Geräte und alles, was DVhub gesendet hat.
#[derive(Default)]
struct Welt {
    evcc_weg: bool,
    /// evcc antwortet auf `maxcurrent` mit einem Fehler.
    limit_kaputt: bool,
    /// Der Stopp der go-e bricht mit einer Ausnahme ab.
    goe_kaputt: bool,
    /// evcc nimmt den Modus nicht an.
    modus_kaputt: bool,
    mode: String,
    phasen: Value,
    gesendet: Vec<String>,
}
type W = Arc<Mutex<Welt>>;

fn lk(w: &W) -> std::sync::MutexGuard<'_, Welt> {
    w.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Box_ {
    w: W,
    art: String,
    stop_mode: String,
}

#[async_trait]
impl ChargerAdapter for Box_ {
    fn kind(&self) -> String {
        self.art.clone()
    }
    fn caps(&self) -> AdapterCaps {
        let evcc = self.art == "evcc";
        AdapterCaps { limit: evcc, set_phases: evcc, dvhub_state: self.art == "goe", ..AdapterCaps::BASIC }
    }
    fn is_configured(&self) -> bool {
        true
    }
    async fn status(&self, _fresh: bool) -> Result<Value, String> {
        let w = lk(&self.w);
        if self.art == "evcc" && w.evcc_weg {
            return Ok(json!({"ok": false, "error": "evcc nicht erreichbar"}));
        }
        Ok(json!({"ok": true, "connected": true, "raw": {"mode": w.mode, "phasesConfigured": w.phasen}}))
    }
    async fn dvhub_state(&self, _r: &Value) -> Result<Value, String> {
        Ok(json!({"known": true, "active": true}))
    }
    async fn stop(&self, _o: StopOpts) -> Result<Value, String> {
        let mut w = lk(&self.w);
        if self.art == "goe" && w.goe_kaputt {
            return Err("Ausnahme im Treiber".into());
        }
        if self.art == "evcc" && w.modus_kaputt {
            return Ok(json!({"ok": false, "error": "evcc HTTP 500"}));
        }
        w.gesendet.push(format!("{} stop {}", self.art, self.stop_mode));
        if self.art == "evcc" {
            w.mode = self.stop_mode.clone();
        }
        Ok(json!({"ok": true}))
    }
    async fn limit(&self, a: f64, _o: Option<LimitOpts>) -> Result<Value, String> {
        let mut w = lk(&self.w);
        if w.limit_kaputt {
            return Ok(json!({"ok": false, "error": "evcc HTTP 500"}));
        }
        w.gesendet.push(format!("{} limit {a}", self.art));
        Ok(json!({"ok": true}))
    }
    async fn set_phases(&self, p: f64) -> Result<Value, String> {
        lk(&self.w).gesendet.push(format!("{} phasen {p}", self.art));
        Ok(json!({"ok": true}))
    }
}

fn bruecke(w: &W, eigene: Value) -> EosEvccBridge {
    let g = w.clone();
    let mut d = BridgeDeps::new(
        Arc::new(|| json!({"evcc": {"url": "http://evcc.test"}}).into()),
        Arc::new(|_| Box::pin(async { Ok(None) })),
        Arc::new(move |_: &Value, bc: &BridgeConfig| -> Option<Arc<dyn ChargerAdapter>> {
            Some(Arc::new(Box_ { w: g.clone(), art: bc.charger.clone(), stop_mode: bc.stop_mode.clone() }))
        }),
    );
    d.is_paused = Arc::new(|| true);
    d.load_owned = Arc::new(move || Some(eigene.clone()));
    EosEvccBridge::new(d)
}

/// Offen und wiederholbar: kein Erfolg, kein `retry:false`.
fn wiederholbar(r: &Value) {
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().is_some_and(|e| !e.is_empty()), "{r}");
    assert_eq!(r.get("retry"), None, "{r}");
}

/// Der Netzanschluss-Deckel hat den Ladepunkt des Kunden ausgeschaltet, evcc startet beim Not-Halt gerade neu.
#[tokio::test]
async fn vom_deckel_abgeschalteter_ladepunkt_bleibt_offen_bis_evcc_antwortet() {
    let w: W = Arc::new(Mutex::new(Welt { evcc_weg: true, mode: "off".into(), ..Welt::default() }));
    let b = bruecke(
        &w,
        json!([{"charger": "evcc", "loadpoint": 1, "cmd": "limit", "confirmed": true, "gridCap": true, "limitOff": true,
            "restore": {"mode": "pv", "reason": "grid_cap"}, "dvhubModes": ["off"]}]),
    );
    wiederholbar(&b.emergency_stop_checked().await);
    assert!(lk(&w).gesendet.is_empty());

    lk(&w).evcc_weg = false;
    let r = b.emergency_stop_checked().await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(lk(&w).gesendet, ["evcc stop pv"], "der Modus des Kunden ist zurück");
}

/// Von DVhub umgeschaltete Phasen: evcc nicht erreichbar bzw. Phasen gerade nicht lesbar.
#[tokio::test]
async fn umgeschaltete_phasen_bleiben_offen_bis_evcc_sie_meldet() {
    for weg in [true, false] {
        let w: W = Arc::new(Mutex::new(Welt { evcc_weg: weg, mode: "off".into(), ..Welt::default() }));
        let b = bruecke(
            &w,
            json!([{"charger": "evcc", "loadpoint": 1, "cmd": "stop", "confirmed": true, "phases": 1, "phasesPrev": 3, "dvhubModes": ["off"]}]),
        );
        wiederholbar(&b.emergency_stop_checked().await);
        assert!(lk(&w).gesendet.is_empty());

        {
            let mut g = lk(&w);
            g.evcc_weg = false;
            g.phasen = json!(1);
        }
        let r = b.emergency_stop_checked().await;
        assert_eq!(r["ok"], true, "evcc weg: {weg}: {r}");
        assert_eq!(lk(&w).gesendet, ["evcc phasen 3"], "evcc weg: {weg}");
    }
}

/// Eine Box ohne Nachweis (KEBA) darf die Wiederholung einer anderen, gescheiterten Rücknahme nicht verhindern.
#[tokio::test]
async fn box_ohne_nachweis_verhindert_die_wiederholung_der_anderen_nicht() {
    let keba = json!({"charger": "keba", "loadpoint": 1, "cmd": "charge", "confirmed": true, "dvhubStarted": true, "currentA": 10});
    let evcc =
        json!({"charger": "evcc", "loadpoint": 2, "cmd": "limit", "confirmed": true, "gridCap": true, "limitA": 8, "origMaxCurrentA": 16});
    let goe = json!({"charger": "goe", "loadpoint": 1, "cmd": "charge", "confirmed": true, "dvhubStarted": true, "currentA": 10});
    // Einmal meldet der Treiber einen Fehler, einmal bricht er mit einer Ausnahme ab.
    for (eigene, danach) in [(json!([keba, evcc]), "evcc limit 16"), (json!([keba, goe]), "goe stop off")] {
        let w: W = Arc::new(Mutex::new(Welt { limit_kaputt: true, goe_kaputt: true, mode: "now".into(), ..Welt::default() }));
        let b = bruecke(&w, eigene);
        wiederholbar(&b.emergency_stop_checked().await);

        {
            let mut g = lk(&w);
            g.limit_kaputt = false;
            g.goe_kaputt = false;
        }
        let r = b.emergency_stop_checked().await;
        assert_eq!(lk(&w).gesendet, [danach], "{r}");
        // Jetzt ist nur noch die KEBA offen; bei ihr ändert Wiederholen nichts.
        assert_eq!((&r["ok"], &r["retry"]), (&json!(false), &json!(false)), "{r}");
    }
}

/// Der Deckel hatte erst den Strom gesenkt (8 statt 16 A) und den Ladepunkt dann ausgeschaltet (Modus des Kunden: „pv“).
fn gesenkt_und_aus() -> Value {
    json!([{"charger": "evcc", "loadpoint": 1, "identity": "evcc|http://evcc.test", "cmd": "limit", "confirmed": true, "gridCap": true,
        "limitA": 8, "origMaxCurrentA": 16, "limitOff": true, "restore": {"mode": "pv", "reason": "grid_cap"}, "dvhubModes": ["off"]}])
}

/// R2-1-5: Jeder Teil der Rücknahme ist erledigt, sobald er angekommen ist. Hier kommt der Strom an; der Modus ist nicht lesbar (evcc
/// startet gerade neu) oder lässt sich nicht stellen. Die Wiederholung schreibt den Strom nicht noch einmal: Der Kunde kann ihn
/// inzwischen selbst geändert haben.
#[tokio::test]
async fn angekommenen_strom_schreibt_die_wiederholung_nicht_noch_einmal() {
    for lesbar in [false, true] {
        let w: W = Arc::new(Mutex::new(Welt { evcc_weg: !lesbar, modus_kaputt: lesbar, mode: "off".into(), ..Welt::default() }));
        let b = bruecke(&w, gesenkt_und_aus());
        wiederholbar(&b.emergency_stop_checked().await);
        assert_eq!(lk(&w).gesendet, ["evcc limit 16"], "Modus lesbar: {lesbar}");

        {
            let mut g = lk(&w);
            g.evcc_weg = false;
            g.modus_kaputt = false;
        }
        let r = b.emergency_stop_checked().await;
        assert_eq!(r["ok"], true, "Modus lesbar: {lesbar}: {r}");
        assert_eq!(lk(&w).gesendet, ["evcc limit 16", "evcc stop pv"], "Modus lesbar: {lesbar}: der Strom nur einmal");
    }
}

/// Umgekehrt: Der Modus kommt an, der Strom nicht. Danach schaltet der Kunde den Ladepunkt selbst aus; das bleibt stehen.
#[tokio::test]
async fn angekommenen_modus_schreibt_die_wiederholung_nicht_noch_einmal() {
    let w: W = Arc::new(Mutex::new(Welt { limit_kaputt: true, mode: "off".into(), ..Welt::default() }));
    let b = bruecke(&w, gesenkt_und_aus());
    wiederholbar(&b.emergency_stop_checked().await);
    assert_eq!(lk(&w).gesendet, ["evcc stop pv"]);

    {
        let mut g = lk(&w);
        g.limit_kaputt = false;
        g.mode = "off".into();
    }
    let r = b.emergency_stop_checked().await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(lk(&w).gesendet, ["evcc stop pv", "evcc limit 16"], "der Modus nur einmal");
}
