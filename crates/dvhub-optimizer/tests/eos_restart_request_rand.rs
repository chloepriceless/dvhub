//! A-P09-RAND (eos-restart-boot): Randfälle der `?boot=`-Auswertung in `GET /api/eos/restart-request`.
//!
//! Aufbau/Hilfsfunktionen sind aus `eos_restart_request_boot.rs` kopiert (Ctx, Uhr, Engine-Stub, POST/GET).
//! Kein DB-/Hardware-Zugriff.
//!
//! Node `helperPoll` (`services/optimizer/eos-restarter.js:176–191`, @84694cce):
//! ```js
//! 176  function helperPoll({ boot } = {}) {
//! 177    expireContainerRequest();
//! 178    helperSeenAt = now();
//! 179    const b = Number(boot);
//! 180    if (Number.isFinite(b) && b > 0) helperBootAt = b;
//! 181    }
//! 182    if (containerRequest && helperBootAt !== null && helperBootAt >= containerRequest.at) {
//! 183      const r = containerRequest;
//! 184      containerRequest = null;
//! 185      restarts += 1;
//! 186      lastRestart = { at: r.at, via: r.via, reason: r.reason, ok: true, pending: false, error: null };
//! 187      log('eos_restarted', { via: r.via, reason: r.reason, service: 'container', … });
//! 188    }
//! 189    publish();
//! 190    return { requestedAt: containerRequest ? containerRequest.at : null };
//! ```
//!
//! JS `Number()`-Semantik (ECMA StringToNumber, `dvhub_config::js::string_to_number`): `'abc'`→NaN, `''`→0,
//! `'-5'`→−5, `'0'`→0, `'NaN'`→NaN, `'Infinity'`→Infinity, `'1.0e6'`→1_000_000, `'<at>.0'`→at. Nur ein
//! finiter, positiver Wert setzt `helperBootAt`; nur `helperBootAt >= containerRequest.at` schließt ab.
//! Rust ist hier wortgleich — keine Abweichung, alle Tests laufen ohne Ignorieren.

use axum::body::Body;
use dvhub_core::http::AuthClass;
use dvhub_core::{Ctx, FakeClock, RouteTable};
use dvhub_optimizer::eos_restart::{EnginePort, EosRestart, RestartExec, set_restart_ctl};
use http::Method;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

/// Clock bei t=1_000_000 ms (damit `requestedAt > 0` und `boot < requestedAt` testbar ist).
const START_MS: i64 = 1_000_000;

fn ctx_with_eos(root: &str) -> Ctx {
    ctx_with_eos_at(root, START_MS)
}

/// Wie [`ctx_with_eos`], aber mit Uhr bei `start_ms`; `start_ms = 0` macht `at = 0` testbar (Fall 5),
/// kleine Startwerte machen exakte `?boot=`-Grenzwerte testbar (Fall 7).
fn ctx_with_eos_at(root: &str, start_ms: i64) -> Ctx {
    let mut loaded = dvhub_core::empty_config(format!("{root}-config.json"));
    loaded.effective_config = json!({"optimizer": {"eosProxy": {"enabled": true}}});
    Ctx::for_tests(loaded, Arc::new(FakeClock::new(start_ms)), dvhub_core::Paths::for_tests(root))
}

/// Engine-Stub (Node `exec(['restart', serviceName])`, eos-restarter.js:157): zählt die Aufrufe und blockiert
/// bis der Test ihn freigibt — so bleibt die Neustart-Anforderung (und `restarting`) offen und der
/// Hintergrund-Lauf zählt (erst nach Freigabe) nicht in `restarts`/Ereignissen mit.
fn stub_ctl() -> (Arc<EosRestart>, Arc<Notify>, Arc<AtomicUsize>) {
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let (r, c) = (release.clone(), calls.clone());
    let exec: RestartExec = Arc::new(move || {
        let (r, c) = (r.clone(), c.clone());
        Box::pin(async move {
            c.fetch_add(1, Ordering::SeqCst);
            r.notified().await;
            Ok(json!({"ok": true}))
        })
    });
    let port: EnginePort = Arc::new(move |_ctx: &Ctx| true);
    (Arc::new(EosRestart::new(exec, port)), release, calls)
}

/// POST /api/eos/restart über die echte Route.
async fn post_restart(ctx: &Ctx) -> (u16, Value) {
    let table = RouteTable::new(dvhub_optimizer::routes::all()).expect("eindeutige Routen");
    let (def, _params) = table.find(&Method::POST, "/api/eos/restart").expect("Route vorhanden");
    let req = axum::extract::Request::builder().method(Method::POST).uri("/api/eos/restart").body(Body::empty()).expect("req");
    let resp = def.handler.call(req, ctx.clone()).await;
    let status = resp.status().as_u16();
    let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.expect("body");
    (status, serde_json::from_slice(&body).expect("json"))
}

/// GET /api/eos/restart-request über die echte Route (mit optionalem `?boot=`-Parameter). Auth wie
/// registrationsseitig: Loopback (Node routes-api.js:7251 erzwingt `loopback_only` über den Authorizer).
async fn get_restart_request(ctx: &Ctx, boot: Option<&str>) -> (u16, Value) {
    let table = RouteTable::new(dvhub_optimizer::routes::all()).expect("eindeutige Routen");
    let (def, _params) = table.find(&Method::GET, "/api/eos/restart-request").expect("Route vorhanden");
    assert_eq!(def.meta.auth, AuthClass::Loopback, "Auth wie registrationsseitig");
    let uri = match boot {
        Some(b) => format!("/api/eos/restart-request?boot={b}"),
        None => "/api/eos/restart-request".to_string(),
    };
    let req = axum::extract::Request::builder().method(Method::GET).uri(&uri).body(Body::empty()).expect("req");
    let resp = def.handler.call(req, ctx.clone()).await;
    let status = resp.status().as_u16();
    let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.expect("body");
    (status, serde_json::from_slice(&body).expect("json"))
}

/// Anzahl der `eos_restarted`-Ereignisse im ereignis-Protokoll (Node `log('eos_restarted', …)`, 187).
fn count_eos_restarted(ctx: &Ctx) -> usize {
    ctx.events.recent(500).iter().filter(|e| e.event == "eos_restarted").count()
}

/// Fall 1: ungültige `boot`-Werte lassen die Anforderung offen (`requestedAt` unverändert).
///
/// Node eos-restarter.js:179–180: `const b = Number(boot); if (Number.isFinite(b) && b > 0) helperBootAt = b;`.
/// JS `Number()`: `'abc'`→NaN (nicht endlich), `''`→0 (nicht > 0), `'-5'`→−5 (nicht > 0), `'0'`→0 (nicht > 0),
/// `'NaN'`→NaN, `'Infinity'`→±∞ (nicht endlich) — keiner setzt `helperBootAt`, die Anforderung bleibt offen.
#[tokio::test]
async fn boot_ungueltig_laesst_anforderung_stehen() {
    let ctx = ctx_with_eos("/x/eos-boot-rand-ungueltig");
    let (ctl, release, _calls) = stub_ctl();
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(ctl));

    let (s0, _) = post_restart(&ctx).await;
    assert_eq!(s0, 202);

    let (s1, b1) = get_restart_request(&ctx, None).await;
    assert_eq!(s1, 200);
    let requested_at = b1["requestedAt"].as_f64().expect("requestedAt als Zahl");
    assert!(requested_at > 0.0, "requestedAt > 0 bei START_MS={START_MS}");

    // Keiner dieser Werte ist nach JS `Number()` endlich UND > 0 → helperBootAt bleibt unbelegt, Anforderung offen.
    for boot in ["abc", "", "-5", "0", "NaN", "Infinity"] {
        let (s, b) = get_restart_request(&ctx, Some(boot)).await;
        assert_eq!(s, 200, "boot={boot:?} → 200");
        assert_eq!(
            b["requestedAt"].as_f64(),
            Some(requested_at),
            "boot={boot:?} ist lt. Node 179–180 ungültig (Number.isFinite(b) && b > 0), Anforderung bleibt offen"
        );
    }

    // Kein ungültiger Wert hat helperBootAt gesetzt (Node 180 nicht ausgeführt) → GET ohne boot meldet weiter.
    let (s2, b2) = get_restart_request(&ctx, None).await;
    assert_eq!(s2, 200);
    assert_eq!(b2["requestedAt"].as_f64(), Some(requested_at), "helperBootAt unverändert, Anforderung weiter offen");

    release.notify_one();
}

/// Fall 2: Dezimal-/Exponent-Text wie JS `Number()` schließt ab (`requestedAt` danach null).
///
/// JS `Number('1.0e6') === 1_000_000` und `Number('<at>.0') === at`; da `at == START_MS == 1_000_000`, ist
/// `helperBootAt >= containerRequest.at` (Node 182) wahr → Abschluss. Rust parst über denselben
/// StringToNumber-Helfer (`string_to_number`), identisches Ergebnis.
#[tokio::test]
async fn boot_dezimal_und_exponent_text_schliessen_ab() {
    // (a) Dezimalschreibweise `<at>.0`.
    let ctx_a = ctx_with_eos("/x/eos-boot-rand-dezimal");
    let (ctl_a, release_a, _calls_a) = stub_ctl();
    set_restart_ctl(ctx_a.paths.data_dir.clone(), Some(ctl_a));
    let (s1, _) = post_restart(&ctx_a).await;
    assert_eq!(s1, 202);
    let (s2, b2) = get_restart_request(&ctx_a, None).await;
    assert_eq!(s2, 200);
    let at_a = b2["requestedAt"].as_f64().expect("requestedAt als Zahl");
    assert_eq!(at_a, START_MS as f64);
    let (s3, b3) = get_restart_request(&ctx_a, Some(&format!("{START_MS}.0"))).await;
    assert_eq!(s3, 200);
    assert_eq!(b3, json!({"ok": true, "requestedAt": Value::Null}), "boot='<at>.0' (JS Number === at) schließt ab (Node 182)");
    release_a.notify_one();

    // (b) Exponent-Schreibweise `1.0e6` (JS `Number('1.0e6') === 1_000_000 == at`).
    let ctx_b = ctx_with_eos("/x/eos-boot-rand-exponent");
    let (ctl_b, release_b, _calls_b) = stub_ctl();
    set_restart_ctl(ctx_b.paths.data_dir.clone(), Some(ctl_b));
    let (s4, _) = post_restart(&ctx_b).await;
    assert_eq!(s4, 202);
    let (s5, b5) = get_restart_request(&ctx_b, None).await;
    assert_eq!(s5, 200);
    assert_eq!(b5["requestedAt"].as_f64(), Some(START_MS as f64));
    let (s6, b6) = get_restart_request(&ctx_b, Some("1.0e6")).await;
    assert_eq!(s6, 200);
    assert_eq!(b6, json!({"ok": true, "requestedAt": Value::Null}), "boot='1.0e6' (JS Number('1.0e6') === 1e6 == at) schließt ab");
    release_b.notify_one();
}

/// Fall 3: `helperBootAt`-Persistenz (Node 101/180) über GET ohne boot + neue Anforderung at > X.
///
/// Node 182 prüft den **gemerkten** `helperBootAt` gegen die (ggf. neue) `containerRequest.at` — auch wenn der
/// aktuelle GET kein `boot` mitgibt (`Number(undefined)` = NaN, 179–180 lässt `helperBootAt` stehen). Rust ist
/// hier wortgleich (`helper_boot_at` wird nur bei finitem, positivem `boot` überschrieben, sonst behalten).
#[tokio::test]
async fn helper_boot_at_persistiert_und_schliesst_neue_anforderung() {
    // (a) Gemerkter boot X < at: GET ohne boot meldet die neue Anforderung offen, GET ?boot=Y (Y >= at) schließt.
    let ctx_a = ctx_with_eos("/x/eos-boot-rand-persist-offen");
    let (ctl_a, release_a, _calls_a) = stub_ctl();
    set_restart_ctl(ctx_a.paths.data_dir.clone(), Some(ctl_a));

    // GET ?boot=X ohne offene Anforderung merkt X (X < START_MS); keine Anforderung → requestedAt null.
    let x = (START_MS - 100) as f64;
    let (s1, b1) = get_restart_request(&ctx_a, Some(&x.to_string())).await;
    assert_eq!(s1, 200);
    assert_eq!(b1, json!({"ok": true, "requestedAt": Value::Null}), "GET ?boot=X merkt X, keine Anforderung offen");

    // POST legt Anforderung mit at (= START_MS) > X ab.
    let (s2, _) = post_restart(&ctx_a).await;
    assert_eq!(s2, 202);

    // GET ohne boot: gemerkter X < at (Node 182 `helperBootAt >= containerRequest.at` falsch) → bleibt offen.
    let (s3, b3) = get_restart_request(&ctx_a, None).await;
    assert_eq!(s3, 200);
    let requested_at = b3["requestedAt"].as_f64().expect("requestedAt als Zahl");
    assert!(requested_at > x, "at={requested_at} > gemerktem X={x}");
    assert_eq!(requested_at, START_MS as f64);

    // GET ?boot=Y mit Y >= at: Y == at → schließt ab (Node 182–188).
    let (s4, b4) = get_restart_request(&ctx_a, Some(&requested_at.to_string())).await;
    assert_eq!(s4, 200);
    assert_eq!(b4, json!({"ok": true, "requestedAt": Value::Null}), "boot >= at schließt ab");
    release_a.notify_one();

    // (b) Gemerkter boot >= at einer NEUEN Anforderung: ein GET OHNE boot schließt sie bereits, weil Node 182
    // den gemerkten Wert gegen die neue `containerRequest.at` prüft (der aktuelle GET sendet kein boot).
    let ctx_b = ctx_with_eos("/x/eos-boot-rand-persist-schliesst");
    let (ctl_b, release_b, _calls_b) = stub_ctl();
    set_restart_ctl(ctx_b.paths.data_dir.clone(), Some(ctl_b));

    // GET ?boot=BIG merkt BIG >= künftiges at (= START_MS); keine Anforderung → requestedAt null.
    let big = (START_MS + 500) as f64;
    let (s5, b5) = get_restart_request(&ctx_b, Some(&big.to_string())).await;
    assert_eq!(s5, 200);
    assert_eq!(b5, json!({"ok": true, "requestedAt": Value::Null}));

    // Neue Anforderung mit at <= BIG ablegen.
    let (s6, _) = post_restart(&ctx_b).await;
    assert_eq!(s6, 202);

    // GET OHNE boot: gemerktes BIG >= at (Node 182) → schließt die neue Anforderung bereits.
    let (s7, b7) = get_restart_request(&ctx_b, None).await;
    assert_eq!(s7, 200);
    assert_eq!(
        b7,
        json!({"ok": true, "requestedAt": Value::Null}),
        "gemerkter boot >= at einer neuen Anforderung schließt sie bei GET ohne boot (Node 182 nutzt helperBootAt)"
    );
    release_b.notify_one();
}

/// Fall 4: Abschluss zählt genau einmal — zwei GETs `?boot=` >= at hintereinander erhöhen `restarts` um genau 1
/// und werfen `eos_restarted` genau einmal.
///
/// Node: der erste GET mit `boot >= at` schließt ab (`restarts += 1`, `log('eos_restarted', …)`, 184–187); der
/// zweite GET findet `containerRequest` schon `null` (Node 182 wahr nur mit Anforderung) → kein zweiter Zähler.
#[tokio::test]
async fn zwei_gets_mit_boot_gleich_at_zaehlen_genau_einmal_ab() {
    let ctx = ctx_with_eos("/x/eos-boot-rand-einmal");
    let (ctl, release, _calls) = stub_ctl();
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(ctl.clone()));

    // Vorbedingung: 0 Neustarts, 0 eos_restarted-Ereignisse.
    let before = ctl.status(&ctx);
    assert_eq!(before["restarts"], json!(0), "Vorbedingung: restarts == 0");
    assert_eq!(count_eos_restarted(&ctx), 0, "Vorbedingung: kein eos_restarted");

    let (s1, _) = post_restart(&ctx).await;
    assert_eq!(s1, 202);
    let (s2, b2) = get_restart_request(&ctx, None).await;
    assert_eq!(s2, 200);
    let requested_at = b2["requestedAt"].as_f64().expect("requestedAt als Zahl");
    let boot_eq_at = requested_at.to_string();

    // Erster GET ?boot=at: schließt ab (restarts +1, eos_restarted).
    let (s3, b3) = get_restart_request(&ctx, Some(&boot_eq_at)).await;
    assert_eq!(s3, 200);
    assert_eq!(b3, json!({"ok": true, "requestedAt": Value::Null}), "erster GET schließt ab");

    // Zweiter GET ?boot=at: containerRequest ist schon null (Node 182) → kein zweiter Abschluss.
    let (s4, b4) = get_restart_request(&ctx, Some(&boot_eq_at)).await;
    assert_eq!(s4, 200);
    assert_eq!(b4, json!({"ok": true, "requestedAt": Value::Null}), "zweiter GET ist ein No-op");

    // restarts steigt über die zwei GETs um genau 1, eos_restarted genau einmal.
    // (Der Hintergrund-Lauf zählt hier NICHT mit: der Engine-Stub blockiert bis `release`, s. `stub_ctl`.)
    let after = ctl.status(&ctx);
    assert_eq!(
        after["restarts"],
        json!(1),
        "restarts steigt über zwei GETs ?boot= >= at um genau 1 (Node 184–187 zählt pro Abschluss nur einmal)"
    );
    assert_eq!(count_eos_restarted(&ctx), 1, "eos_restarted-Ereignis genau einmal (Node 187)");

    release.notify_one();
}

/// Fall 5: Uhr bei 0 (`at = 0`) — `?boot=` mit `''` und `0` lassen die Anforderung OFFEN.
///
/// Node eos-restarter.js:179–180: `const b = Number(boot); if (Number.isFinite(b) && b > 0) helperBootAt = b;`.
/// JS `Number('') === 0` und `Number('0') === 0` (ECMA StringToNumber: leerer Text → 0): endlich, aber
/// **nicht > 0** → `helperBootAt` bleibt unbelegt, Node 182 schließt nicht ab. Ohne die `b > 0`-Prüfung in
/// Rust (`eos_restart.rs`, `helper_poll`: `if b.is_finite() && b > 0.0`) schlösse `helperBootAt >= containerRequest.at`
/// hier als `0 >= 0` ab — mit `START_MS > 0` ist das unauffällig, deshalb dieser Fall mit FakeClock-Start 0.
#[tokio::test]
async fn boot_leer_und_null_lassen_anforderung_bei_uhr_null_offen() {
    let ctx = ctx_with_eos_at("/x/eos-boot-rand-uhr-null", 0);
    let (ctl, release, _calls) = stub_ctl();
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(ctl));

    let (s0, _) = post_restart(&ctx).await;
    assert_eq!(s0, 202);

    let (s1, b1) = get_restart_request(&ctx, None).await;
    assert_eq!(s1, 200);
    assert_eq!(b1["requestedAt"].as_f64(), Some(0.0), "at = 0 bei FakeClock-Start 0");

    // `''` → Number('') === 0 und `'0'` → Number('0') === 0: endlich, aber nicht > 0 (Node 180 `b > 0`)
    // → helperBootAt bleibt unbelegt, Anforderung bleibt offen (wäre sie mit `0 >= 0` abgeschlossen → rot).
    for boot in ["", "0"] {
        let (s, b) = get_restart_request(&ctx, Some(boot)).await;
        assert_eq!(s, 200, "boot={boot:?} → 200");
        assert_eq!(
            b["requestedAt"].as_f64(),
            Some(0.0),
            "boot={boot:?}: Number({boot:?}) === 0 ist lt. Node 180 (Number.isFinite(b) && b > 0) nicht > 0, Anforderung offen"
        );
    }

    // GET ohne boot prüft denselben Zustand: helperBootAt ist null → Anforderung weiterhin offen.
    let (s2, b2) = get_restart_request(&ctx, None).await;
    assert_eq!(s2, 200);
    assert_eq!(b2["requestedAt"].as_f64(), Some(0.0), "helperBootAt unverändert null, Anforderung weiter offen");

    release.notify_one();
}

/// Fall 6: Ein **kleinerer gültiger** boot überschreibt das gemerkte `helperBootAt` (Node 180–181: schlicht
/// `helperBootAt = b`, kein Maximum), ein **ungültiger** boot überschreibt ein gemerktes gültiges NICHT.
///
/// Reihenfolge: merke B = START_MS + 500 (größer als das künftige `at`), lege die Anforderung bei at = START_MS
/// an, dann `?boot=1e3` (JS `Number('1e3') === 1000`, endlich und > 0): 1000 < at → die Anforderung bleibt offen.
/// Wer B behalten würde (kein Überschreiben), schlösse er hier ab (B >= at) — der Test wäre dann rot.
#[tokio::test]
async fn boot_ueberschreibt_helper_boot_at_ohne_maximum_ungueltig_laesst_stehen() {
    let ctx = ctx_with_eos("/x/eos-boot-rand-ueberschreiben");
    let (ctl, release, _calls) = stub_ctl();
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(ctl));

    // Größerer gültiger boot B merkt sich helperBootAt = B (keine Anforderung offen → requestedAt null).
    let big = (START_MS + 500).to_string();
    let (s1, b1) = get_restart_request(&ctx, Some(&big)).await;
    assert_eq!(s1, 200);
    assert_eq!(b1, json!({"ok": true, "requestedAt": Value::Null}), "GET ?boot=B merkt B, keine Anforderung offen");

    // POST legt die Anforderung bei at = START_MS (< B) ab.
    let (s2, _) = post_restart(&ctx).await;
    assert_eq!(s2, 202);

    // Kleinerer gültiger boot '1e3' (Number('1e3') === 1000) überschreibt B (Node 180–181); 1000 < at → offen.
    let (s3, b3) = get_restart_request(&ctx, Some("1e3")).await;
    assert_eq!(s3, 200);
    let at = b3["requestedAt"].as_f64().expect("requestedAt als Zahl");
    assert_eq!(at, START_MS as f64, "kleinerer gültiger boot überschreibt helperBootAt, Anforderung bleibt offen");

    // Ungültiger boot 'abc' (Number('abc') === NaN, Node 179–180) überschreibt das gemerkte 1000 NICHT.
    let (s4, b4) = get_restart_request(&ctx, Some("abc")).await;
    assert_eq!(s4, 200);
    assert_eq!(b4["requestedAt"].as_f64(), Some(at), "ungültiger boot überschreibt helperBootAt nicht");

    // GET ohne boot prüft den gemerkten 1000 gegen at: 1000 < at → offen (Node 182 nutzt helperBootAt).
    let (s5, b5) = get_restart_request(&ctx, None).await;
    assert_eq!(s5, 200);
    assert_eq!(b5["requestedAt"].as_f64(), Some(at), "gemerkter 1000 < at, Anforderung offen");

    // boot = at setzt den gemerkten Wert auf at und schließt ab (Node 182).
    let (s6, b6) = get_restart_request(&ctx, Some(&at.to_string())).await;
    assert_eq!(s6, 200);
    assert_eq!(b6, json!({"ok": true, "requestedAt": Value::Null}), "boot >= at schließt ab");

    release.notify_one();
}

/// Genauigkeits-Klammer für eine `?boot=`-Darstellung: Die Anforderung bei at = V muss mit `?boot=<repr>`
/// abschließen (Number(repr) >= V), die bei at = V + 1 muss OFFEN bleiben (Number(repr) < V + 1). Zusammend
/// ergibt das Number(repr) == V exakt; eine falsche Parseart (NaN/0, falsch skaliert) kippt eine Seite.
/// `repr` ist bereits URL-kodiert (geht roh in den Query von [`get_restart_request`]).
async fn pruefe_boot_wert_ist_exakt(root: &str, repr: &str, v: f64) {
    // Untere Schranke: Anforderung bei at = V, boot = repr schließt ab ⇒ Number(repr) >= V.
    let ctx = ctx_with_eos_at(root, v as i64);
    let (ctl, release, _calls) = stub_ctl();
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(ctl));
    let (s1, _) = post_restart(&ctx).await;
    assert_eq!(s1, 202);
    let (s2, b2) = get_restart_request(&ctx, Some(repr)).await;
    assert_eq!(s2, 200);
    assert_eq!(
        b2,
        json!({"ok": true, "requestedAt": Value::Null}),
        "boot={repr:?} (erwarteter JS-Number-Wert {v}) muss >= at={v} sein und schließt ab"
    );
    release.notify_one();

    // Obere Schranke: Anforderung bei at = V + 1 bleibt offen ⇒ Number(repr) < V + 1 (auch GET ohne boot).
    let ctx2 = ctx_with_eos_at(&format!("{root}-hoch"), (v as i64) + 1);
    let (ctl2, release2, _calls2) = stub_ctl();
    set_restart_ctl(ctx2.paths.data_dir.clone(), Some(ctl2));
    let (s3, _) = post_restart(&ctx2).await;
    assert_eq!(s3, 202);
    let (s4, b4) = get_restart_request(&ctx2, Some(repr)).await;
    assert_eq!(s4, 200);
    assert_eq!(
        b4["requestedAt"].as_f64(),
        Some(v + 1.0),
        "boot={repr:?} (erwarteter JS-Number-Wert {v}) muss < at={} sein, Anforderung bleibt offen",
        v + 1.0
    );
    let (s5, b5) = get_restart_request(&ctx2, None).await;
    assert_eq!(s5, 200);
    assert_eq!(b5["requestedAt"].as_f64(), Some(v + 1.0), "gemerkter Wert {} < at={}", v, v + 1.0);
    release2.notify_one();
}

/// Fall 7: JS-`Number()`-Ränder der `?boot=`-Darstellung sind exakt — Erwartung jeweils aus ECMA StringToNumber
/// (`dvhub_config::js::string_to_number`, von `helper_poll` über `jsv::to_number` benutzt):
/// * `' 5'` → 5 (StringToNumber ignoriert führendes JS-Leerzeichen; im Query als `%20` gesetzt — URLSearchParams
///   dekodiert `%20` zu `' '`, Node `url.searchParams.get` und Rust `routes::search_get` machen dasselbe),
/// * `'1e3'` → 1000 (Exponent-Schreibweise),
/// * `'+5'` → 5 (Vorzeichen `+` wird akzeptiert; gesendet als `%2B`, damit der Wert als `+5` ankommt — ein
///   _roh_ gesetztes `+` dekodieren URLSearchParams zu `' '`, dann wäre es `' 5'` → ebenfalls 5),
/// * `'0x10'` → 16 (Hex-Literal mit `0x`-Prefix ist StringToNumber gültig).
#[tokio::test]
async fn boot_js_number_raender_sind_exakt() {
    // ' 5' → 5 (führendes Leerzeichen wird von StringToNumber ignoriert).
    pruefe_boot_wert_ist_exakt("/x/eos-boot-rand-r-leerzug", "%205", 5.0).await;
    // '1e3' → 1000 (Exponent).
    pruefe_boot_wert_ist_exakt("/x/eos-boot-rand-r-1e3", "1e3", 1000.0).await;
    // '+5' → 5 (Vorzeichen +).
    pruefe_boot_wert_ist_exakt("/x/eos-boot-rand-r-pluss", "%2B5", 5.0).await;
    // '0x10' → 16 (Hex).
    pruefe_boot_wert_ist_exakt("/x/eos-boot-rand-r-hex", "0x10", 16.0).await;
}

/// Fall 8: Ein **ungültiger** boot (`abc`, leer, `-5`) lässt ein gemerktes gültiges `helperBootAt` stehen
/// (Node 179–180: `Number.isFinite(b) && b > 0` falsch → Zeile 180 nicht ausgeführt, kein Zurücksetzen).
///
/// Der gemerkte Wert muss `>= at` der späteren Anforderung sein, sonst bliebe sie auch bei gelöschtem Wert offen
/// (Fall 6 allein beweist das nicht). Reihenfolge: B = START_MS + 500 merken, ungültige boots senden, DANN erst
/// POST (at = START_MS <= B), GET ohne boot: Node 182 (`helperBootAt >= containerRequest.at`) schließt ab.
#[tokio::test]
async fn ungueltiger_boot_loescht_gemerktes_helper_boot_at_nicht() {
    let ctx = ctx_with_eos("/x/eos-boot-rand-ungueltig-loescht-nicht");
    let (ctl, release, _calls) = stub_ctl();
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(ctl));

    let big = (START_MS + 500).to_string();
    let (s1, b1) = get_restart_request(&ctx, Some(&big)).await;
    assert_eq!(s1, 200);
    assert_eq!(b1, json!({"ok": true, "requestedAt": Value::Null}), "GET ?boot=B merkt B, keine Anforderung offen");

    for boot in ["abc", "", "-5"] {
        let (s, b) = get_restart_request(&ctx, Some(boot)).await;
        assert_eq!(s, 200, "boot={boot:?} → 200");
        assert_eq!(b, json!({"ok": true, "requestedAt": Value::Null}), "boot={boot:?} ungültig, keine Anforderung offen");
    }

    let (s2, _) = post_restart(&ctx).await;
    assert_eq!(s2, 202);

    let (s3, b3) = get_restart_request(&ctx, None).await;
    assert_eq!(s3, 200);
    assert_eq!(
        b3,
        json!({"ok": true, "requestedAt": Value::Null}),
        "gemerktes B >= at blieb trotz ungültiger boots stehen und schließt bei GET ohne boot ab (Node 182)"
    );
    release.notify_one();
}
