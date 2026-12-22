//! Netzstrom im Akku im zählenden Prozess (`GridShareView::counting` + `GridSharePoll`) gegen Node
//! `createGridSharePollTick` mit `createGridShareTracker({readOnly:false})` @84694cce: 12 Folgen à 400 Messwerte
//! (`tests/data/grid-share-zaehlen.json.gz`, Werkzeug `tools/gs-poll-probe.mjs`): je Messwert die Felder
//! `victron.batteryGridShare*` (Stand-Patch), dazu alle Logs, Zustandsdatei und Protokoll am Ende – byte-gleich.

use dvhub_core::{Ctx, Paths, Slice};
use dvhub_grid::grid_share::{GridSharePoll, GridShareView};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::Arc;

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/grid-share-zaehlen.json.gz");

#[test]
fn zaehlt_wie_node() {
    let out = std::process::Command::new("gzip").args(["-dc", DATA]).output().expect("gzip fehlt");
    let cases: Vec<Value> = serde_json::from_slice(&out.stdout).expect("JSON");
    let mut counted = 0;
    for (ci, c) in cases.iter().enumerate() {
        let dir = std::env::temp_dir().join(format!("p04-gs-{}-{ci}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("Ordner");
        let s0 = &c["samples"][0];
        let w0 = s0["now"].as_i64().expect("now") - s0["mono"].as_i64().expect("mono");
        let clock = FakeClock::new(w0);
        let mut lc = dvhub_core::empty_config(dir.join("config.json"));
        lc.raw_config = c["cfg"].clone();
        lc.effective_config = c["cfg"].clone();
        let ctx = Ctx::for_tests(lc, Arc::new(clock.clone()), Paths::for_tests(&dir));
        let view = Arc::new(GridShareView::counting(ctx.paths.data_dir.clone()).with_mono_base(dvhub_types::Clock::mono(&clock)));
        let poll = GridSharePoll::new(&ctx, view);
        let mg = ctx.state.writer(Slice::MultiGx).expect("multiGx");
        let mut mono = 0;
        for (k, s) in c["samples"].as_array().expect("Messwerte").iter().enumerate() {
            let m = s["mono"].as_i64().expect("mono");
            clock.advance(m - mono);
            mono = m;
            mg.set(s["multiGx"].clone());
            let live = poll.tick(&s["victron"], s["now"].as_f64().expect("now")).expect("zählt");
            let got = json!({"wh": dvhub_types::js::math_round(live.grid_wh), "pct": live.share_pct, "home": live.to_home_w, "grid": live.to_grid_w});
            let mut got = got;
            let mut want = s["out"].clone();
            dvhub_config::js::normalize_numbers(&mut got);
            dvhub_config::js::normalize_numbers(&mut want);
            assert_eq!(got, want, "Fall {ci} Messwert {k}");
        }
        let logs: Vec<Value> = ctx
            .events
            .recent(10_000)
            .iter()
            .map(|e| {
                let lvl = match e.severity {
                    dvhub_core::Severity::Warn => json!("warn"),
                    dvhub_core::Severity::Error => json!("error"),
                    _ => Value::Null,
                };
                json!([e.event, e.details, lvl])
            })
            .collect();
        let mut want_logs = c["logs"].clone();
        for l in want_logs.as_array_mut().expect("Logs") {
            if l[2] == json!("info") {
                l[2] = Value::Null;
            }
        }
        let mut got_logs = json!(logs);
        dvhub_config::js::normalize_numbers(&mut got_logs);
        dvhub_config::js::normalize_numbers(&mut want_logs);
        assert_eq!(got_logs, want_logs, "Fall {ci} Logs");
        dvhub_core::durable::settle(std::time::Duration::from_secs(10));
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).ok();
        assert_eq!(read("battery_grid_share.json").map(Value::from), c["stateFile"].as_str().map(Value::from), "Fall {ci} Zustandsdatei");
        assert_eq!(read("battery_grid_share_log.jsonl").map(Value::from), c["protocol"].as_str().map(Value::from), "Fall {ci} Protokoll");
        if c["samples"].as_array().and_then(|a| a.last()).is_some_and(|s| s["out"]["wh"].as_f64() > Some(0.0)) {
            counted += 1;
        }
    }
    assert!(counted >= 5, "{counted} Folgen mit Netzstrom im Akku");
}
