//! Beleg für die Status-Scheibe `gridShare` (Node `server.js:~1018 buildCurrentStatusPayload`
//! `gridShare: (() => { try { return ctx.gridShare?.summary?.() ?? null; } catch { return null; } })()` @84694cce):
//! Nach `GridSharePoll::new` und einem Tick/`after_poll` steht in `ctx.state.get(Slice::GridShare)` ein JSON-Objekt,
//! dessen Feldname-Liste exakt dem Eintrag `gridShare` in `schema/status-slices.json`
//! (= `services/optimizer/grid-share.js summary()` @84694cce, 21 Felder) entspricht – `gridWh` Zahl, `locked` bool.
//! Zweiter Fall: Lese-Sicht ([`GridShareView::new`], nicht zählend) verlangt ebenfalls ein Objekt (Node: der
//! Web-Prozess liefert `summary()` der Lese-Sicht; ohne Schreiber bliebe die Scheibe `null`).

use dvhub_core::{Ctx, Paths, Slice};
use dvhub_grid::grid_share::{GridSharePoll, GridShareView};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::Arc;

/// Wanduhr-Start wie ein realer Zeitpunkt (kein 1970), damit `today`/Zeitzonen-Felder plausibel sind.
const NOW_MS: i64 = 1_765_000_000_000;

/// Feldnamen des Eintrags `gridShare` aus `schema/status-slices.json` (sortiert, da `serde_json::Map`
/// ohne `preserve_order` keine Einfüge-Reihenfolge hat).
fn schema_grid_share_fields() -> Vec<String> {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../schema/status-slices.json"))
        .expect("schema/status-slices.json");
    let v: Value = serde_json::from_str(&text).expect("Schema-JSON");
    let entry = v["slices"].as_array().expect("slices").iter().find(|e| e["key"] == json!("gridShare")).expect("gridShare-Eintrag");
    let mut names: Vec<String> =
        entry["fields"].as_array().expect("fields").iter().map(|f| f.as_str().expect("Feldname").to_string()).collect();
    names.sort();
    names
}

fn frischer_ctx(name: &str) -> (Ctx, FakeClock, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("p04-gs-status-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let clock = FakeClock::new(NOW_MS);
    let lc = dvhub_core::empty_config(dir.join("config.json"));
    let ctx = Ctx::for_tests(lc, Arc::new(clock.clone()), Paths::for_tests(&dir));
    (ctx, clock, dir)
}

/// Scheibe muss ein Objekt sein, dessen Feldnamen exakt dem Schema-Eintrag entsprechen; `gridWh` Zahl, `locked` bool.
fn pruefe_scheibe(v: &Value, was: &str) {
    let obj = v.as_object().unwrap_or_else(|| panic!("{was}: gridShare-Scheibe ist kein Objekt (Scheibe null?): {v}"));
    let mut names: Vec<String> = obj.keys().cloned().collect();
    names.sort();
    assert_eq!(names, schema_grid_share_fields(), "{was}: Feldname-Liste weicht von schema/status-slices.json (gridShare) ab");
    assert!(obj.get("gridWh").is_some_and(Value::is_number), "{was}: gridWh ist keine Zahl: {}", obj["gridWh"]);
    assert!(obj.get("locked").is_some_and(Value::is_boolean), "{was}: locked ist kein bool: {}", obj["locked"]);
}

#[test]
fn grid_share_scheibe_zaehlend_wie_node_summary() {
    let (ctx, clock, dir) = frischer_ctx("zaehlend");
    let view = Arc::new(GridShareView::counting(ctx.paths.data_dir.clone()).with_mono_base(dvhub_types::Clock::mono(&clock)));
    let poll = GridSharePoll::new(&ctx, view);
    let live = poll.tick(&json!({"soc": 50, "batteryPowerW": -2000}), NOW_MS as f64).expect("zählt");
    assert!(live.grid_wh >= 0.0, "Messwert zählt nicht: {}", live.grid_wh);
    let got = ctx.state.get(Slice::GridShare);
    pruefe_scheibe(&got, "zählend");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn grid_share_scheibe_lese_sicht_ist_auch_ein_objekt() {
    let (ctx, clock, dir) = frischer_ctx("lesend");
    let view = Arc::new(GridShareView::new(ctx.paths.data_dir.clone()).with_mono_base(dvhub_types::Clock::mono(&clock)));
    assert!(!view.is_counting(), "Lese-Sicht zählt nicht");
    let poll = GridSharePoll::new(&ctx, view);
    // Nicht zählend: kein Messwert wird gebucht, die Scheibe muss trotzdem das Objekt der Lese-Sicht sein.
    assert!(poll.tick(&json!({"soc": 50, "batteryPowerW": -2000}), NOW_MS as f64).is_none());
    let got = ctx.state.get(Slice::GridShare);
    pruefe_scheibe(&got, "lesend");
    std::fs::remove_dir_all(&dir).ok();
}
