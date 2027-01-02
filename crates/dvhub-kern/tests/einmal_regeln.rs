//! Wann endet eine Einmal-Regel? Beim ersten Greifen steht das Ende ihres Fensters als Zeitpunkt fest; abgelaufen ist sie genau
//! dann, wenn es erreicht ist – über Mitternacht, in den Umstellungsnächten, über Neustarts und mit falscher Uhr.

mod common;

use common::*;
use dvhub_core::Clock;
use serde_json::{Value, json};

const H: i64 = 3_600_000;
const MIN: i64 = 60_000;
const TAG: i64 = 24 * H;

fn cfg() -> Value {
    json!({
        "victron": {"transport": "modbus"},
        "controlWrite": {"gridSetpointW": {"enabled": true, "address": 2700, "fc": 6, "signed": true, "keepaliveMs": 30000}},
        "schedule": {"rules": [], "defaultGridSetpointW": -50},
        "dvControl": {"enabled": false}
    })
}

fn regel(start: &str, end: &str) -> Value {
    json!({"id": "r", "target": "gridSetpointW", "value": -100, "start": start, "end": end})
}

async fn lege_an(l: &Lauf, r: Value) {
    let (status, body) = l.kern.set_schedule_rules(&json!({"rules": [r]})).await;
    assert_eq!(status, 200, "{body}");
}

async fn neu(name: &str, t: i64, r: Value) -> Lauf {
    let l = lauf_in(common_dir(name), cfg(), t).await;
    lege_an(&l, r).await;
    l
}

fn common_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-einmal-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("Ordner");
    d
}

/// Ein Takt zum Zeitpunkt `t`; liefert `(die Regel wurde geschrieben, die Regel ist noch eingeschaltet)`.
async fn takt(l: &Lauf, t: i64) -> (bool, bool) {
    takt_soc(l, t, 60).await
}

async fn takt_soc(l: &Lauf, t: i64, soc: i64) -> (bool, bool) {
    l.clock.advance(t - l.clock.now_ms());
    l.victron.set(json!({"soc": soc, "pvTotalW": 0, "selfConsumptionW": 1000,
        "fieldUpdatedAt": {"soc": t, "selfConsumptionW": t}}));
    l.spur.take();
    l.kern.evaluate_schedule().await;
    let geschrieben = l.spur.take().iter().any(|o| o.0 == "gridSetpointW" && o.1 == -100.0);
    let an = l.kern.st.lock().await.rules()[0]["enabled"] != json!(false);
    (geschrieben, an)
}

/// Neustart aus derselben Ablage zur Uhrzeit `t`.
async fn neustart(l: &Lauf, t: i64) -> Lauf {
    let datei = l.kern.ctx.paths.state_file("schedule-rules.json");
    dvhub_core::durable::outcome(&datei, std::time::Duration::from_secs(60)).expect("gespeichert");
    lauf_in(l.dir.clone(), cfg(), t).await
}

const LAEUFT: (bool, bool) = (true, true);
const AUS: (bool, bool) = (false, false);

/// Fenster und Zeitumstellung: (Name, Start, Ende, erstes Greifen, [(Zeitpunkt, Regel noch an)]).
#[tokio::test]
async fn fenster_enden_auch_ueber_mitternacht_und_zeitumstellung() {
    let herbst = 1_824_930_000_000; // 30.10.2027 23:00 MESZ
    let fruehling = 1_806_184_800_000; // 27.03.2027 23:00 MEZ
    let faelle: [(&str, &str, &str, i64, Vec<(i64, bool)>); 6] = [
        (
            "winterzeit",
            "22:00",
            "06:00",
            herbst,
            vec![
                (1_824_945_300_000, true), // 02:15 MEZ
                (1_824_958_800_000 - MIN, true),
                (1_824_958_800_000, false), // 06:00 MEZ
            ],
        ),
        (
            "sommerzeit",
            "22:00",
            "06:00",
            fruehling,
            vec![
                (1_806_197_400_000, true), // 03:30 MESZ
                (1_806_206_400_000 - MIN, true),
                (1_806_206_400_000, false), // 06:00 MESZ
            ],
        ),
        // Das Ende 02:30 gibt es nicht: Um 03:00 MESZ ist das Fenster vorbei.
        ("ende-fehlt", "00:00", "02:30", 1_806_192_000_000, vec![(1_806_195_600_000 - MIN, true), (1_806_195_600_000, false)]),
        // Das Ende 02:30 gibt es zweimal: Das erste zählt, in der wiederholten Stunde läuft nichts wieder an.
        ("ende-doppelt", "01:00", "02:30", 1_824_939_000_000, vec![(1_824_942_600_000, false), (1_824_945_000_000, false)]),
        ("ueber-nacht", "22:00", "02:00", NOON + 11 * H, vec![(NOON + 13 * H, true), (NOON + 14 * H, false)]),
        ("ganztags", "00:00", "23:59", NOON, vec![(NOON + 11 * H + 58 * MIN, true), (NOON + TAG, false)]),
    ];
    for (name, start, end, greift, schritte) in faelle {
        let l = neu(name, greift, regel(start, end)).await;
        assert_eq!(takt(&l, greift).await, LAEUFT, "{name}: greift");
        for (t, an) in schritte {
            assert_eq!(takt(&l, t).await, if an { LAEUFT } else { AUS }, "{name} zum Zeitpunkt {t}");
        }
    }
}

#[tokio::test]
async fn neustart_vor_im_und_nach_dem_fenster() {
    // Vor dem ersten Greifen neu gestartet: Die Regel läuft.
    let l = neu("start-vor", NOON - 2 * H, regel("11:00", "13:00")).await;
    let l = neustart(&l, NOON - 90 * MIN).await;
    assert_eq!(takt(&l, NOON).await, LAEUFT, "vorher");
    for (name, t, soll) in [
        ("im", NOON + 10 * MIN, LAEUFT),
        ("nach", NOON + H + MIN, AUS),
        ("morgen-davor", NOON + TAG - 2 * H, AUS),
        ("morgen-drin", NOON + TAG, AUS),
    ] {
        let l = neu(name, NOON, regel("11:00", "13:00")).await;
        assert_eq!(takt(&l, NOON).await, LAEUFT);
        let l = neustart(&l, t).await;
        assert_eq!(takt(&l, t).await, soll, "{name}");
    }
}

/// Aus- und wieder eingeschaltet, auch nach dem SoC-Stopp: Die Regel gilt als neu.
#[tokio::test]
async fn wieder_eingeschaltet_laeuft_die_regel_wie_neu() {
    for (name, soc_stopp, wann) in [
        ("von-hand-im-fenster", false, NOON + TAG + MIN),
        ("von-hand-davor", false, NOON + TAG - 2 * H),
        ("soc-stopp-im-fenster", true, NOON + TAG + MIN),
        ("soc-stopp-davor", true, NOON + TAG - 2 * H),
    ] {
        let mut r = regel("11:00", "13:00");
        r["stopSocPct"] = json!(50);
        let l = neu(name, NOON, r).await;
        assert_eq!(takt(&l, NOON).await, LAEUFT);
        if soc_stopp {
            assert!(!takt_soc(&l, NOON + MIN, 40).await.1, "{name}: SoC-Stopp");
        } else {
            assert_eq!(l.kern.toggle_schedule_rules(&json!({"ids": ["r"], "enabled": false})).await.0, 200);
        }
        l.clock.advance(wann - l.clock.now_ms());
        assert_eq!(l.kern.toggle_schedule_rules(&json!({"ids": ["r"], "enabled": true})).await.0, 200);
        if wann < NOON + TAG - H {
            assert_eq!(takt(&l, wann).await, (false, true), "{name}: wartet auf das Fenster");
            assert_eq!(takt(&l, NOON + TAG).await, LAEUFT, "{name}");
        } else {
            assert_eq!(takt(&l, wann).await, LAEUFT, "{name}");
        }
        assert_eq!(takt(&l, NOON + TAG + H + MIN).await, AUS, "{name}: endet wieder");
    }
}

#[tokio::test]
async fn falsche_uhr_kostet_keine_regel_und_keinen_zweiten_lauf() {
    // Start ohne Echtzeituhr (1970), die Regel lief noch nie: Nach dem Stellen der Uhr läuft sie.
    let l = neu("uhr-1970", NOON, regel("00:00", "23:59")).await;
    let l = neustart(&l, 1_000_000).await;
    takt(&l, 1_000_000).await;
    assert_eq!(takt(&l, NOON).await, LAEUFT, "1970");
    // Die Uhr ging beim ersten Greifen einen Tag vor: Danach endet die Regel heute und läuft morgen nicht noch einmal.
    let l = neu("uhr-vor", NOON + TAG, regel("11:00", "13:00")).await;
    assert_eq!(takt(&l, NOON + TAG).await, LAEUFT);
    assert!(takt(&l, NOON + 10 * MIN).await.1, "Uhr gestellt");
    assert_eq!(l.kern.st.lock().await.rules()[0]["_wasActiveUntil"], json!(NOON + H), "Ende neu gemerkt");
    assert_eq!(takt(&l, NOON + H + MIN).await, AUS, "endet heute");
    // Die Uhr geht beim Neustart einen Tag zurück: nichts abschalten.
    let l = neu("uhr-zurueck", NOON, regel("11:00", "13:00")).await;
    assert_eq!(takt(&l, NOON).await, LAEUFT);
    let l = neustart(&l, NOON - TAG - 4 * H).await;
    assert!(takt(&l, NOON - TAG - 4 * H).await.1, "Uhr zurück");
    assert_eq!(takt(&l, NOON + 15 * MIN).await, LAEUFT, "Uhr wieder richtig");
}

/// Ablagen früherer Stände (`true` oder nur der Zeitpunkt des Greifens) bleiben lesbar; neu kommen nur `_`-Felder dazu, die
/// 1.1.1 beim Lesen weglässt.
#[tokio::test]
async fn alte_ablagen_bleiben_lesbar() {
    for (name, merker, t, soll) in [
        ("alt-true-drin", json!(true), NOON, LAEUFT),
        ("alt-true-nach", json!(true), NOON + 2 * H, AUS),
        ("alt-zeit-drin", json!(NOON), NOON + 10 * MIN, LAEUFT),
        ("alt-zeit-morgen", json!(NOON), NOON + TAG, AUS),
    ] {
        let dir = common_dir(name);
        let mut r = regel("11:00", "13:00");
        r["enabled"] = json!(true);
        r["_wasActive"] = merker;
        std::fs::write(dir.join("schedule-rules.json"), json!({"rules": [r]}).to_string()).expect("Ablage");
        let l = lauf_in(dir, cfg(), t).await;
        l.kern.load_schedule_rules().await;
        assert_eq!(takt(&l, t).await, soll, "{name}");
    }
    let l = neu("neue-ablage", NOON, regel("11:00", "13:00")).await;
    takt(&l, NOON).await;
    let datei = l.kern.ctx.paths.state_file("schedule-rules.json");
    dvhub_core::durable::outcome(&datei, std::time::Duration::from_secs(60)).expect("gespeichert");
    let ablage: Value = serde_json::from_str(&std::fs::read_to_string(datei).expect("Datei")).expect("JSON");
    let r = ablage["rules"][0].as_object().expect("Regel");
    assert_eq!(r["_wasActive"], json!(NOON));
    assert_eq!(r["_wasActiveUntil"], json!(NOON + H), "Ende 13:00");
}
