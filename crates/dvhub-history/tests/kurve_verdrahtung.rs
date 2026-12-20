//! Integrations test der Verdrahtung, mit Fake-Ports statt Dienst:
//!
//! 1. [`HistoryPackage::new`] + [`HistoryPackage::install_ports`] setzen den Slot `ctx.ports.inverter_curve` so, dass
//!    `get()` die in `<Datenordner>/inverter-curve.json` hinterlegte Kurve liefert (Node `ctx.inverterCurve.get()`).
//! 2. [`EfficiencyJobs::run`] ruft bei Kurvenwechsel `ctx.ports.eos_config_sync.get().sync()` **genau einmal**
//!    (Node `onChange: () => ctx.eosConfigSync?.sync?.()`); mit leerem [`Sql`]-Stub und [`EosConfigSync`]-Fake.
//! 3. Die Routen `POST /api/admin/backfill` und `GET /api/admin/backfill/status` laufen über den Port
//!    `ctx.ports.pvnode_backfill`: 503 ohne Dienst, 400 bei ungültigen Daten, 202 bei gültigem `{from,to}`; der
//!    Status-Router gibt den Zustand des Ports durch.

use async_trait::async_trait;
use dvhub_core::ports::{EosConfigSync, PvnodeBackfillPort};
use dvhub_core::{Ctx, FakeClock, PathMatch, RouteDef};
use dvhub_history::efficiency_calibrator::EfficiencyJobs;
use dvhub_history::pg::{DbResult, Rows, Sql};
use dvhub_history::routes::HistoryPackage;
use http::Method;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Fest stehende Wanduhr: 2026-12-07T00:00:00Z (im Kurvenfenster der Wirkungsgrad-Jobs).
const NOW_MS: i64 = 1_796_601_600_000;

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dvhub-p12-kurve-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Tempo-Ordner anlegen");
    dir
}

fn test_ctx(dir: &Path) -> Ctx {
    let clock: Arc<dyn dvhub_types::Clock> = Arc::new(FakeClock::new(NOW_MS));
    Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), clock, dvhub_core::Paths::for_tests(dir))
}

// ── 1) install_ports setzt inverter_curve aus inverter-curve.json ──────────────────────────────────────────────────

#[tokio::test]
async fn install_ports_setzt_inverter_curve_aus_der_datei() {
    let dir = tmp_dir("slot");
    let curve = json!({ "status": "ok", "curveHash": "cafe1234deadbeef", "points": [[0.05, 0.9], [0.5, 0.95]] });
    std::fs::write(dir.join("inverter-curve.json"), curve.to_string()).expect("Kurven-Datei");
    let ctx = test_ctx(&dir);

    // Voraussetzung: ohne Verdrahtung ist der Slot leer (Node: `ctx.inverterCurve` nicht da → keine Kurve).
    assert!(ctx.ports.inverter_curve.get().get().is_none());

    let pkg = HistoryPackage::new(&ctx);
    pkg.install_ports();

    let got = ctx.ports.inverter_curve.get().get().expect("Slot muss die Kurve aus inverter-curve.json liefern");
    assert_eq!(got, curve);
    assert_eq!(got["curveHash"], json!("cafe1234deadbeef"));
    assert_eq!(got["status"], json!("ok"));
    let _ = std::fs::remove_dir_all(&dir);
}

// ── 2) EfficiencyJobs::run → eos_config_sync.genau_einmal_sync bei Kurvenwechsel ─────────────────────────────────

/// Zählt `sync()`-Aufrufe (Node `ctx.eosConfigSync.sync`).
struct SyncCounter(Arc<AtomicUsize>);

#[async_trait]
impl EosConfigSync for SyncCounter {
    async fn sync(&self) -> Value {
        self.0.fetch_add(1, Ordering::SeqCst);
        json!({ "ok": true })
    }
}

/// Leerer `Sql`-Stub: jede Abfrage liefert keine Zeile (wie eine frische, leere Datenbank).
struct EmptySql;

#[async_trait]
impl Sql for EmptySql {
    async fn query(&self, _sql: &str, _params: &[Value]) -> DbResult<Rows> {
        Ok(Rows::default())
    }
    async fn batch(&self, _sql: &str) -> DbResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn efficiency_jobs_sync_einmal_bei_kurvenwechsel() {
    let dir = tmp_dir("sync");
    let ctx = test_ctx(&dir);
    let calls = Arc::new(AtomicUsize::new(0));
    ctx.ports.eos_config_sync.install(Arc::new(SyncCounter(Arc::clone(&calls))));

    let jobs = EfficiencyJobs::new(&ctx);
    let stub = EmptySql;

    // Erster Lauf: die Kurve wechselt (keine → berechnet, auch aus leeren Zeilen ein neuer Status) → genau EIN sync().
    jobs.run(&ctx, Some(&stub), false).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "Kurvenwechsel muss genau einmal eos_config_sync.sync() auslösen");

    // Zweiter Lauf mit denselben (leeren) Daten: Kurve unverändert → kein weiterer sync().
    jobs.run(&ctx, Some(&stub), false).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "ohne Kurvenwechsel darf kein zweiter sync() kommen");

    let _ = std::fs::remove_dir_all(&dir);
}

// ── 2b) Ladekurve: Datei, Port und ein gemeinsamer sync() ─────────────────────────────────────────────────────────

/// Liefert für die Ladekurven-Abfrage 20 Tage Messzeilen (drei Lastbereiche), sonst nichts.
struct LadeZeilen;

#[async_trait]
impl Sql for LadeZeilen {
    async fn query(&self, sql: &str, _params: &[Value]) -> DbResult<Rows> {
        let mut out = Rows::default();
        if sql.contains("FROM charger_efficiency_bins_daily\nWHERE day >=") {
            for d in 1..=20 {
                let day = format!("2026-11-{d:02}");
                for (bin, ac, dc) in [(2, 450.0, 405.0), (10, 2200.0, 2090.0), (17, 9000.0, 8100.0)] {
                    let r = json!({ "day": day, "bin": bin, "ac_wh": ac, "dc_wh": dc, "seconds": 3600.0 });
                    out.rows.extend(r.as_object().cloned());
                }
            }
        }
        Ok(out)
    }
    async fn batch(&self, _sql: &str) -> DbResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn ladekurve_kommt_ueber_den_port_und_loest_einen_gemeinsamen_sync_aus() {
    let dir = tmp_dir("lade");
    let ctx = test_ctx(&dir);
    let calls = Arc::new(AtomicUsize::new(0));
    ctx.ports.eos_config_sync.install(Arc::new(SyncCounter(Arc::clone(&calls))));
    let pkg = HistoryPackage::new(&ctx);
    pkg.install_ports();
    assert!(ctx.ports.inverter_curve.get().charge_curve().is_none(), "ohne Messung keine Ladekurve");

    pkg.efficiency.run(&ctx, Some(&LadeZeilen), false).await;

    let c = ctx.ports.inverter_curve.get().charge_curve().expect("Ladekurve über den Port");
    assert_eq!(c["points"].as_array().map(Vec::len), Some(3), "{c}");
    assert!(dir.join("charger-curve.json").exists(), "eigene Datei, die Entladekurven-Datei bleibt getrennt");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "beide Kurven wechseln, aber nur EIN sync()");

    // Neustart: die Ladekurve gilt sofort wieder.
    let ctx2 = test_ctx(&dir);
    let pkg2 = HistoryPackage::new(&ctx2);
    pkg2.install_ports();
    assert_eq!(ctx2.ports.inverter_curve.get().charge_curve().map(|c| c["points"].clone()), Some(c["points"].clone()));
    let _ = std::fs::remove_dir_all(&dir);
}

// ── 3) /api/admin/backfill* über den Port pvnode_backfill ─────────────────────────────────────────────────────────

/// Fake für `dvhub-forecast` (`ctx.ports.pvnode_backfill`): zählt `run`-Aufrufe und meldet einen festen Zustand.
struct FakeBackfill {
    status: Value,
    calls: Arc<Mutex<Vec<(Value, Value)>>>,
    done: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl PvnodeBackfillPort for FakeBackfill {
    fn available(&self) -> bool {
        true
    }
    async fn run(&self, from: &Value, to: &Value) -> Value {
        self.calls.lock().expect("calls").push((from.clone(), to.clone()));
        self.done.notify_waiters();
        json!({ "ok": true })
    }
    fn get_status(&self) -> Value {
        self.status.clone()
    }
}

fn route(pkg: &Arc<HistoryPackage>, method: Method, path: &'static str) -> RouteDef {
    dvhub_history::routes::routes_of(pkg)
        .into_iter()
        .find(|r| r.meta.method == method && r.meta.path == PathMatch::Exact(path))
        .unwrap_or_else(|| panic!("Route fehlt: {method} {path}"))
}

async fn call(pkg: &Arc<HistoryPackage>, ctx: &Ctx, method: Method, path: &'static str, body: Option<&Value>) -> (u16, Value) {
    let def = route(pkg, method.clone(), path);
    let req = axum::extract::Request::builder()
        .method(method)
        .uri(path)
        .body(axum::body::Body::from(body.map_or_else(String::new, |v| v.to_string())))
        .expect("request");
    let resp = def.handler.call(req, ctx.clone()).await;
    let status = resp.status().as_u16();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.expect("antwort-Body");
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn admin_backfill_routen_laufeu_ber_den_port() {
    let dir = tmp_dir("backfill");
    let ctx = test_ctx(&dir);
    let pkg = HistoryPackage::new(&ctx);

    // Ohne Dienst (leerer Port): POST 503 wie Node ohne `ctx.pvnodeBackfill`, Status-Route meldet 'unavailable'.
    let (status, body) =
        call(&pkg, &ctx, Method::POST, "/api/admin/backfill", Some(&json!({"from": "2026-01-01", "to": "2026-01-31"}))).await;
    assert_eq!(status, 503);
    assert_eq!(body["error"], json!("pvnode_backfill_service_unavailable"));
    let (status, body) = call(&pkg, &ctx, Method::GET, "/api/admin/backfill/status", None).await;
    assert_eq!(status, 200);
    assert_eq!(body, json!({ "state": "unavailable" }));

    // Dienst da (Fake im Slot): `dvhub-history` leitet die Route über den Port.
    let calls = Arc::new(Mutex::new(Vec::<(Value, Value)>::new()));
    let done = Arc::new(tokio::sync::Notify::new());
    let state = json!({ "state": "idle", "lastResult": null });
    ctx.ports.pvnode_backfill.install(Arc::new(FakeBackfill { status: state.clone(), calls: Arc::clone(&calls), done: Arc::clone(&done) }));

    // Ungültige Daten → 400, der Port läuft nicht an.
    let (status, body) =
        call(&pkg, &ctx, Method::POST, "/api/admin/backfill", Some(&json!({"from": "2026-01-01", "to": "keine-datum"}))).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], json!("from and to must be YYYY-MM-DD"));
    assert!(calls.lock().expect("calls").is_empty(), "ungültige Anfrage darf den Port nicht starten");

    // Gültiges {from,to} → 202, der Port wird mit genau diesen Werten gerufen.
    let notified = done.notified();
    let (status, body) =
        call(&pkg, &ctx, Method::POST, "/api/admin/backfill", Some(&json!({"from": "2026-01-01", "to": "2026-01-31"}))).await;
    assert_eq!(status, 202);
    assert_eq!(body, json!({ "status": "started", "from": "2026-01-01", "to": "2026-01-31" }));
    tokio::time::timeout(std::time::Duration::from_secs(5), notified).await.expect("port.run wurde nicht aufgerufen");
    assert_eq!(*calls.lock().expect("calls"), vec![(json!("2026-01-01"), json!("2026-01-31"))]);

    // Status-Route gibt den Zustand des Ports durch (Node `ctx.pvnodeBackfill.getStatus()`).
    let (status, body) = call(&pkg, &ctx, Method::GET, "/api/admin/backfill/status", None).await;
    assert_eq!(status, 200);
    assert_eq!(body, state);

    let _ = std::fs::remove_dir_all(&dir);
}
