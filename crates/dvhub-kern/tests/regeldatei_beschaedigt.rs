//! T9-2: Eine beim Start unlesbare `schedule-rules.json` wird gesichert und gemeldet, nicht still durch „keine Regeln“ ersetzt.
#![allow(clippy::unwrap_used)]

use dvhub_core::Ctx;
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const NOON: i64 = 1_796_727_600_000;

async fn boot(dir: &Path) -> (Ctx, Arc<dvhub_kern::regeltakt::Kern>) {
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    let cfg = json!({"victron": {"transport": "modbus"}, "schedule": {"rules": []}, "dvControl": {"enabled": false}});
    lc.effective_config = cfg.clone();
    lc.raw_config = cfg;
    let ctx = Ctx::for_tests(lc, Arc::new(FakeClock::new(NOON)), dvhub_core::paths::Paths::for_tests(dir));
    let k = dvhub_kern::service::boot(&ctx).await;
    (ctx, k)
}

fn dir(n: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-regeldatei-{n}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn copies(d: &Path) -> Vec<PathBuf> {
    let it = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path());
    it.filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("schedule-rules.json.broken-")).collect()
}

fn warning(ctx: &Ctx) -> Option<Value> {
    ctx.state.warnings_json().as_array()?.iter().find(|w| w["id"] == "schedule_rules_unreadable").cloned()
}

#[tokio::test]
async fn beschaedigte_regeldatei_wird_gesichert_und_gemeldet() {
    let halb = r#"{"savedAt":"2026-12-08T11:00:00.000Z","rules":[{"id":"hand1","target":"minSoc"#;
    for (n, text) in [("leer", ""), ("halb", halb), ("ohne-liste", "{}")] {
        let d = dir(n);
        std::fs::write(d.join("schedule-rules.json"), text).unwrap();
        let (ctx, _k) = boot(&d).await;
        let c = copies(&d);
        assert_eq!(c.len(), 1, "{n}: genau eine Sicherung");
        assert_eq!(std::fs::read_to_string(&c[0]).unwrap(), text, "{n}");
        let w = warning(&ctx).unwrap_or_else(|| panic!("{n}: kein Hinweis"));
        assert!(w["message"].as_str().unwrap().contains(&*c[0].file_name().unwrap().to_string_lossy()), "{n}: {w}");
        assert!(ctx.events.recent(50).iter().any(|e| e.event == "schedule_rules_unreadable"), "{n}: Ereignis");

        // Zweiter Start mit derselben Datei: keine weitere Kopie.
        let (ctx, _k) = boot(&d).await;
        assert_eq!(copies(&d).len(), 1, "{n}: zweiter Start");
        // Neue Regel ersetzt die Datei, die Sicherung bleibt; danach ist der Hinweis beim Start weg.
        let neu = [json!({"id": "x", "target": "minSocPct", "value": 20, "start": "10:00", "end": "11:00"})];
        ctx.ports.schedule_rules.get().replace_manual_rules(&neu).await.unwrap();
        assert_eq!(std::fs::read_to_string(&c[0]).unwrap(), text, "{n}: Sicherung bleibt");
        let (ctx, _k) = boot(&d).await;
        assert!(warning(&ctx).is_none(), "{n}");
        assert_eq!(ctx.ports.schedule_rules.get().manual_rules().await.unwrap()[0]["id"], "x");
        let _ = std::fs::remove_dir_all(&d);
    }
}
