//! P18-5: `save_sma_patch` speichert über den gemeinsamen Speicherweg – Port `ctx.ports.config_writer`
//! (Node `ctx.saveAndApplyConfig(next)`, routes-api.js; Rust-Muster: crates/dvhub-forecast/src/routes.rs:320) – statt
//! die Config-Datei selbst zu schreiben. Damit laufen die Folgen des gemeinsamen Wegs
//! (dvhub-api `config_routes::save_and_apply`: Platzhalter, Anlagengröße, Zeitzone, geänderte Pfade, Neustart-Hinweise
//! und die Sperre `ConfigHandle::with_edit_lock`) auch für die Börsenautomatik.
//!
//! Aufbau wie in den anderen Paketen: `Ctx::for_tests` mit temporärer Config-Datei, im Slot
//! `ctx.ports.config_writer` ein Fake-`ConfigWriter`, der die Aufrufe merkt und selbst NICHT schreibt.
//!
//! Ausgangsstand (rot): `save_sma_patch` ruft den Port nicht auf und schreibt die Datei selbst ⇒ a/b/schlagen fehl
//! (0 Port-Aufrufe, Platte verändert), c schlägt fehl (kein Err mit dem Fehler-Text des Fakes).

use dvhub_core::ports::ConfigWriter;
use dvhub_core::{Clock, Ctx, FakeClock, Paths};
use dvhub_iface::market_service::save_sma_patch;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};

/// Fake-ConfigWriter: merkt jeden Aufruf mit dem übergebenen Roh-JSON, schreibt die Platte nicht selbst.
struct FakeWriter {
    calls: Mutex<Vec<Value>>,
    fail_with: Mutex<Option<String>>,
}

#[async_trait::async_trait]
impl ConfigWriter for FakeWriter {
    async fn save_and_apply(&self, _ctx: &Ctx, next_raw: Value) -> Result<Value, String> {
        self.calls.lock().expect("calls").push(next_raw);
        match self.fail_with.lock().expect("fail").clone() {
            Some(e) => Err(e),
            None => Ok(json!({"ok": true, "changedPaths": []})),
        }
    }
}

/// Eindeutiger temporärer Ordner je Test (Parallelauführungen dürfen sich nicht in die Quere kommen).
fn temp_dir(name: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("dvhub-sma-speichern-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp-ordner");
    dir
}

/// Ctx mit temporärer Config-Datei (Inhalt wie auf der Platte) und eingebautem Fake-Writer.
/// Rückgabe: (Ctx, Pfad der Config-Datei, Text der Datei VORHER, Fake-Writer).
fn setup(name: &str, sma_start: Value) -> (Ctx, std::path::PathBuf, String, Arc<FakeWriter>) {
    let dir = temp_dir(name);
    let raw = json!({
        "httpPort": 8080,
        "schedule": {"timezone": "Europe/Berlin", "smallMarketAutomation": sma_start}
    });
    let text = serde_json::to_string_pretty(&raw).expect("json");
    let file = dir.join("config.json");
    std::fs::write(&file, &text).expect("config schreiben");
    let paths = Paths::for_tests(&dir);
    let loaded = dvhub_config::load_config_file(&file).expect("config laden");
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(1_700_000_000_000));
    let ctx = Ctx::for_tests(loaded, clock, paths);
    let writer = Arc::new(FakeWriter { calls: Mutex::new(Vec::new()), fail_with: Mutex::new(None) });
    ctx.ports.config_writer.install(writer.clone());
    (ctx, file, text, writer)
}

/// a) Genau EIN Aufruf des Ports mit dem zusammengeführten `schedule.smallMarketAutomation` (Patch-Werte gesetzt,
/// übrige Schlüssel unverändert) und die Config-Datei auf der Platte bleibt unverändert (Fake schreibt nichts).
#[tokio::test]
async fn speichert_genau_einmal_ueber_den_port_ohne_eigene_platten_datei() {
    let (ctx, file, vorher, writer) = setup("a", json!({"enabled": false, "minSocPct": 10, "beschriftung": "erhalt mich"}));
    let mut p: Map<String, Value> = Map::new();
    p.insert("enabled".into(), json!(true));
    p.insert("minSocPct".into(), json!(20));

    save_sma_patch(&ctx, &p).await.expect("speichern");

    let calls = writer.calls.lock().expect("calls").clone();
    assert_eq!(calls.len(), 1, "genau ein Aufruf über ctx.ports.config_writer (gemeinsamer Weg, gemeinsame Sperre)");
    let next = &calls[0];
    let sm = &next["schedule"]["smallMarketAutomation"];
    assert_eq!(sm["enabled"], json!(true), "Patch-Wert übernommen");
    assert_eq!(sm["minSocPct"], json!(20), "Patch-Wert übernommen");
    assert_eq!(sm["beschriftung"], json!("erhalt mich"), "übrige SMA-Schlüssel bleiben erhalten");
    assert_eq!(next["httpPort"], json!(8080), "außerhalb der SMA bleibt die Konfig unverändert");
    assert_eq!(next["schedule"]["timezone"], json!("Europe/Berlin"));
    assert_eq!(std::fs::read_to_string(&file).expect("config lesen"), vorher, "save_sma_patch schreibt die Platte nicht selbst");
}

/// b) Die Rückgabe `changed` nennt genau die tatsächlich geänderten Schlüssel.
#[tokio::test]
async fn rueckgabe_changed_nennt_genau_die_geaenderten_schluessel() {
    let (ctx, file, vorher, writer) = setup("b", json!({"enabled": false, "minSocPct": 10}));
    let mut p: Map<String, Value> = Map::new();
    p.insert("enabled".into(), json!(true));
    p.insert("minSocPct".into(), json!(10)); // war schon so → nicht geändert

    let changed = save_sma_patch(&ctx, &p).await.expect("speichern");

    assert_eq!(changed, ["schedule.smallMarketAutomation.enabled"], "nur der tatsächlich geänderte Schlüssel");
    assert_eq!(writer.calls.lock().expect("calls").len(), 1, "Gespeichert wurde über den Port");
    assert_eq!(std::fs::read_to_string(&file).expect("config lesen"), vorher);
}

/// c) Fehler des Fake-Writers erscheint als Err mit dessen Text (durchgereicht, kein eigenes Fehlerformat).
#[tokio::test]
async fn fehler_des_writers_erscheint_als_err_text() {
    let (ctx, _file, _vorher, writer) = setup("c", json!({"enabled": false}));
    *writer.fail_with.lock().expect("fail") = Some("disk full (test)".into());
    let mut p: Map<String, Value> = Map::new();
    p.insert("enabled".into(), json!(true));

    let e = save_sma_patch(&ctx, &p).await.expect_err("der Ports-Fehler muss als Err herauskommen");
    assert!(e.contains("disk full (test)"), "Fehler-Text des Writers durchgereicht, erhalten: {e}");
}
