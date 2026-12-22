//! S13-1 (Node `server.js:752–767`, `readOptimizerRules`): vor dem ersten Takt setzt der Dienst `planRules` die zuletzt
//! gültigen Plan-Regeln aus `optimizer-rules.json` über den Bus (`plan_rules_replace`) wieder ein — abgelaufene Slots,
//! zu alte und altersunbekannte EOS-Regeln fallen weg, Regeln des eingebauten Planers bleiben.
#![allow(clippy::unwrap_used)]

use dvhub_core::bus::Envelope;
use dvhub_core::{Ctx, FakeClock, Paths, Service};
use dvhub_optimizer::rule_store::PlanRulesRestore;
use serde_json::{Value, json};
use std::sync::Arc;

const T0: i64 = 1_796_750_000_000;
const H: i64 = 3_600_000;

fn ctx_in(dir: &std::path::Path, cfg: Value) -> Ctx {
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg;
    Ctx::for_tests(c, Arc::new(FakeClock::new(T0)), Paths::for_tests(dir))
}

fn fake_scheduler(c: &Ctx) -> Arc<std::sync::Mutex<Vec<Value>>> {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut inbox = c.bus.register("scheduler", 4).unwrap();
    let s = seen.clone();
    tokio::spawn(async move {
        while let Some(Envelope { cmd, reply, .. }) = inbox.recv().await {
            let n = cmd.payload["body"]["rules"].as_array().map_or(0, Vec::len);
            s.lock().unwrap().push(cmd.payload);
            if let Some(tx) = reply {
                let _ = tx.send(Ok(json!({"status": 200, "body": {"ok": true, "count": n}})));
            }
        }
    });
    seen
}

#[tokio::test]
async fn start_setzt_die_abgelegten_plan_regeln_wieder_ein() {
    let dir = std::env::temp_dir().join(format!("dvhub-p09-restore-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rule = |id: &str, extra: Value| {
        let mut r = json!({"id": id, "source": "forecast_optimizer", "optimizer": "eos", "target": "gridSetpointW", "value": -500,
                           "start": "10:00", "end": "10:15", "slotEndTs": T0 + H, "_wasActive": true});
        r.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        r
    };
    let rules = json!({"savedAt": "x", "rules": [
        rule("frisch", json!({"planAt": T0 - H})),
        rule("abgelaufen", json!({"planAt": T0 - H, "slotEndTs": T0 - 1})),
        rule("zu-alt", json!({"planAt": T0 - 13 * H})),
        rule("ohne-alter", json!({})),
        rule("intern", json!({"optimizer": "internal"})),
        {"id": "hand", "target": "gridSetpointW", "value": 1},
    ]});
    std::fs::write(dir.join("optimizer-rules.json"), rules.to_string()).unwrap();

    let c = ctx_in(&dir, json!({}));
    let seen = fake_scheduler(&c);
    Arc::new(PlanRulesRestore).start(c.clone()).await.unwrap();

    let sent = seen.lock().unwrap();
    assert_eq!(sent.len(), 1, "ein Wiedereinsetzen");
    let ids: Vec<&str> = sent[0]["body"]["rules"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["frisch", "intern"], "abgelaufen, zu alt, ohne nachweisbares Alter und Handregeln fallen weg");
    let frisch = &sent[0]["body"]["rules"][0];
    assert!(frisch.get("_wasActive").is_none(), "Laufzeitfelder bleiben draußen");
    assert_eq!(frisch["planAt"], json!(T0 - H));
    assert_eq!(frisch["_stored"]["ageMs"].as_f64(), Some(H as f64), "Marke trägt das Alter des Plans");
}

#[tokio::test]
async fn regel_ohne_planat_erbt_das_alter_aus_dem_gemerkten_plan() {
    let dir = std::env::temp_dir().join(format!("dvhub-p09-restore-last-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Gemerkter Plan (Node `eos-last-plan.json`): ein Netz-Sollwert-Slot, der noch läuft.
    let slot = json!({"ts": T0, "endTs": T0 + 900_000, "powerW": 3000});
    std::fs::write(
        dir.join("eos-last-plan.json"),
        json!({"schedule": [slot.clone()], "gridSetpoints": [slot.clone()], "at": T0 - H}).to_string(),
    )
    .unwrap();
    let built = dvhub_optimizer::schedule_builder::build_schedule_rules(&dvhub_optimizer::schedule_builder::RuleInput {
        slots: &[slot],
        source: "forecast_optimizer",
        optimizer: "eos",
        timezone: "Europe/Berlin",
        plan_at: None,
    })
    .unwrap();
    let regel = built[0].clone();
    let mut fremd = regel.clone();
    fremd["value"] = json!(12345);
    fremd["id"] = json!("fremd");
    std::fs::write(dir.join("optimizer-rules.json"), json!({"savedAt": "x", "rules": [regel, fremd]}).to_string()).unwrap();

    let c = ctx_in(&dir, json!({}));
    let seen = fake_scheduler(&c);
    Arc::new(PlanRulesRestore).start(c.clone()).await.unwrap();
    let sent = seen.lock().unwrap();
    let rules = sent[0]["body"]["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 1, "nur die Regel, die im gemerkten Plan steht, hat ein nachweisbares Alter");
    assert_eq!(rules[0]["planAt"], json!(T0 - H));
}
