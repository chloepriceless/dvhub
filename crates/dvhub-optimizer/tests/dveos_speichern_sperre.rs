//! Gleichzeitigkeit: `POST /api/integrations/dveos` liest den Roh-Stand erst unter der gemeinsamen
//! Speichersperre (`ConfigHandle::with_edit_lock`). Sonst überschreibt ein gleichzeitiges Speichern, das schon vor
//! dem Lesen fertig wurde, nichts – aber eines, das *während* des Wartens fertig wird, ginge mit dem alten Stand verloren.

use dvhub_core::ports::ConfigWriter;
use dvhub_core::{Clock, Ctx, FakeClock, Paths};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct FakeWriter(Mutex<Vec<Value>>);

#[async_trait::async_trait]
impl ConfigWriter for FakeWriter {
    async fn save_and_apply(&self, _ctx: &Ctx, next_raw: Value) -> Result<Value, String> {
        self.0.lock().expect("calls").push(next_raw);
        Ok(json!({"ok": true, "changedPaths": []}))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn dveos_adresse_liest_den_stand_erst_unter_der_speichersperre() {
    let dir = std::env::temp_dir().join(format!("dvhub-dveos-sperre-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    let datei = dir.join("config.json");
    std::fs::write(&datei, json!({"httpPort": 8080}).to_string()).expect("schreiben");
    let loaded = dvhub_config::load_config_file(&datei).expect("laden");
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(1_700_000_000_000));
    let ctx = Ctx::for_tests(loaded, clock, Paths::for_tests(&dir));
    let writer = Arc::new(FakeWriter(Mutex::new(Vec::new())));
    ctx.ports.config_writer.install(writer.clone());

    let routen = dvhub_optimizer::routes::all();
    let def = routen.iter().find(|d| d.meta.method.as_str() == "POST" && d.meta.path.as_str() == "/api/integrations/dveos").expect("Route");
    let req = http::Request::builder()
        .method("POST")
        .uri("/api/integrations/dveos")
        .body(axum::body::Body::from(json!({"url": "https://eos.example.org"}).to_string()))
        .expect("Anfrage");
    // Die Sperre wird zuerst belegt (join! fragt den ersten Zweig zuerst); die Route wartet darauf.
    let halten = ctx.config.with_edit_lock(async {
        // Die Route hat Zeit, sich (fälschlich) den alten Stand zu holen.
        tokio::time::sleep(Duration::from_millis(200)).await;
        // Ein anderes Speichern wird fertig, während die Route wartet.
        std::fs::write(&datei, json!({"httpPort": 8080, "marker": "zwischendurch"}).to_string()).expect("schreiben");
        ctx.config.publish(dvhub_config::load_config_file(&datei).expect("laden"));
    });
    let ((), resp) = tokio::join!(halten, def.handler.call(req, ctx.clone()));
    assert_eq!(resp.status().as_u16(), 200);
    let calls = writer.0.lock().expect("calls").clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["marker"], json!("zwischendurch"), "Stand von vor dem Warten gespeichert: {}", calls[0]);
    assert_eq!(calls[0]["optimizer"]["eosProxy"]["url"], json!("https://eos.example.org"));
    let _ = std::fs::remove_dir_all(&dir);
}
