//! Pflicht-Test des Tag/Nacht-Dienstes ([`IsDayDienst`](dvhub_iface::is_day::IsDayDienst), Node `server.js:1740–1754`
//! `ctx.getIsDay(now)`): die Scheibe [`Slice::IsDay`] muss `true`/`false`/`null` in Node-Form liefern. Geprüft wird
//! über [`StateHub::status_map`](dvhub_core::StateHub::status_map) (was `/api/status` ausliefert, Schlüssel `isDay`)
//! und [`StateHub::get`](dvhub_core::StateHub::get) (was `GET /api/family/status` in `dvhub-mobile` liest). Ein
//! HTTP-Test geht hier nicht: `dvhub-iface` darf `dvhub-api` nicht einbinden – die Scheibe ist die Quelle beider
//! Routen.

use dvhub_core::service::Service;
use dvhub_core::{Ctx, FakeClock, Paths, Slice, empty_config};
use dvhub_iface::is_day::IsDayDienst;
use dvhub_types::tz::days_from_civil;
use serde_json::{Value, json};
use std::sync::Arc;

fn utc_ms(y: i64, m: u32, d: u32, h: i64, mi: i64) -> i64 {
    days_from_civil(y, m, d) * 86_400_000 + h * 3_600_000 + mi * 60_000
}

/// Konfig mit Standort, gestellte Uhr, Dienst starten und auf die erste Scheibe warten (die steht vor der
/// 60-s-Schleife, hier ohne echte Wartezeit).
async fn starte(location: Value, now_ms: i64) -> (Ctx, tokio::task::JoinHandle<()>) {
    let mut cfg = empty_config("/x/config.json");
    cfg.effective_config = json!({"schedule": {"smallMarketAutomation": {"location": location}}});
    let ctx = Ctx::for_tests(cfg, Arc::new(FakeClock::new(now_ms)), Paths::for_tests("/x"));
    let dienst = Arc::new(IsDayDienst::default());
    let pruef_ctx = ctx.clone();
    let h = tokio::spawn(async move { dienst.start(ctx).await.expect("Start") });
    for _ in 0..200 {
        tokio::task::yield_now().await;
        if !pruef_ctx.state.get(Slice::IsDay).is_null() {
            break;
        }
    }
    (pruef_ctx, h)
}

/// Scheibe in beiden Lesewegen prüfen: `status_map()["isDay"]` (`/api/status`) und `state.get(Slice::IsDay)`
/// (`/api/family/status`), und beide wieder sauber stoppen.
async fn pruefe(ctx: Ctx, h: tokio::task::JoinHandle<()>, erwartet: Value) {
    let status = ctx.state.status_map();
    assert_eq!(status["isDay"], erwartet, "status_map (was /api/status ausliefert)");
    assert_eq!(*ctx.state.get(Slice::IsDay), erwartet, "state.get(Slice::IsDay) (was family_routes liest)");
    ctx.shutdown.trigger();
    h.await.expect("Start-task endet");
}

#[tokio::test]
async fn berlin_juni_vormittag_ist_tag() {
    // 2026-06-21 10:00 UTC in Berlin (52.52, 13.405): zwischen Sonnenauf- und -untergang.
    let (ctx, h) = starte(json!({"latitude": 52.52, "longitude": 13.405}), utc_ms(2026, 6, 21, 10, 0)).await;
    pruefe(ctx, h, json!(true)).await;
}

#[tokio::test]
async fn berlin_juni_nacht_ist_nacht() {
    // 2026-06-21 23:30 UTC in Berlin: nach dem Sonnenuntergang (~17:40 UTC an der Sommersonnenwende).
    let (ctx, h) = starte(json!({"latitude": 52.52, "longitude": 13.405}), utc_ms(2026, 6, 21, 23, 30)).await;
    pruefe(ctx, h, json!(false)).await;
}

#[tokio::test]
async fn standort_0_0_faellt_auf_deutschland_zurueck() {
    // Node server.js:1740–1754: 0/0 → Deutschland (51.1657, 10.4515), also ein echter Wert, nie null.
    let (ctx, h) = starte(json!({"latitude": 0, "longitude": 0}), utc_ms(2026, 6, 21, 10, 0)).await;
    let status = ctx.state.status_map();
    assert!(!status["isDay"].is_null(), "Standort 0/0 → Deutschland, keine null");
    assert_eq!(*ctx.state.get(Slice::IsDay), status["isDay"]);
    ctx.shutdown.trigger();
    h.await.expect("Start-task endet");
}

#[tokio::test]
async fn polartag_ist_tag() {
    // lat 78 im Juni: Mitternachtssonne → computeSunriseSunset meldet polar 'day' → true.
    let (ctx, h) = starte(json!({"latitude": 78, "longitude": 15}), utc_ms(2026, 6, 21, 10, 0)).await;
    pruefe(ctx, h, json!(true)).await;
}
