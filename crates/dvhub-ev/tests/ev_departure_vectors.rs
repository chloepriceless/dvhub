//! Abspieltest: Node `services/optimizer/ev-departure.js` @84694cce gegen `dvhub_ev::ev_departure`.
//!
//! Vektoren aus dem Hook (`tools/node-vectors/hook`, Lauf über die E-Auto-Tests) in
//! `testdata/p10/vectors/services.optimizer.ev-departure.jsonl` (eigener Ordner, damit `testdata/vectors/PIN.txt` von `dvhub`
//! unberührt bleibt; ref und sha256 stehen in `testdata/p10/vectors/PIN-ev-departure.txt`). Jede Funktion des Moduls hat
//! ein Gegenstück; alle reinen Vektoren müssen gleich sein (Zahlen nach Wert, Objekte ohne Schlüsselreihenfolge).
//! Uhr (`Date.now` als Vorgabe von `nowMs`) kommt aus `ext`.

use dvhub_ev::ev_departure as ed;
use dvhub_vectors::{Ext, Outcome, Vector, diff, is_undefined, same};
use serde_json::{Value, json};

const DATEI: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/p10/vectors/services.optimizer.ev-departure.jsonl");

const EXPORTE: [&str; 23] = [
    "buildEvTrips",
    "departsNextDay",
    "departuresFromLegacy",
    "describeEvOnce",
    "earlyDepartureWithoutArrival",
    "effectiveLegacyWeeklyPlan",
    "effectiveWeeklyPlan",
    "evOnceCleanupPatch",
    "evOnceUnplugPatch",
    "legacyFromDepartures",
    "legacyPlanKey",
    "migrateWeeklyConfig",
    "migrateWeeklyPlanRows",
    "nextWeeklyDeparture",
    "normalizeDepartureRows",
    "parseEvDeparturePatch",
    "previewEvDeparture",
    "resolveEvDeparture",
    "resolveEvWindow",
    "summarizeEvPlan",
    "targetSocPct",
    "weeklyMigrationNotice",
    "zonedToUtcMs",
];

/// `undefined` (`{"$undefined":true}`) aus Objekten entfernen – in Rust heißt „fehlt“ wie in JS „undefined“.
fn strip(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(m.iter().filter(|(_, x)| !is_undefined(x)).map(|(k, x)| (k.clone(), strip(x))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(strip).collect()),
        _ => v.clone(),
    }
}

fn arg(v: &Vector, i: usize) -> Option<Value> {
    v.args.get(i).filter(|x| !is_undefined(x)).map(strip)
}

fn arg_or(v: &Vector, i: usize, d: Value) -> Value {
    arg(v, i).unwrap_or(d)
}

fn num(v: &Vector, i: usize) -> f64 {
    dvhub_config::js::to_number(arg(v, i).as_ref())
}

fn clock(v: &Vector) -> f64 {
    v.ext
        .iter()
        .find_map(|e| match e {
            Ext::Clock { value, .. } => value.as_f64(),
            _ => None,
        })
        .expect("Uhr in ext")
}

fn opt_field(o: &Option<Value>, k: &str) -> Option<Value> {
    o.as_ref().and_then(|o| o.get(k)).cloned()
}

fn run(v: &Vector) -> Value {
    match v.function.as_str() {
        "buildEvTrips" => {
            let days = opt_field(&arg(v, 2), "days").map_or(8.0, |d| dvhub_config::js::to_number(Some(&d)));
            ed::build_ev_trips(&arg_or(v, 0, Value::Null), num(v, 1), days)
        }
        "departsNextDay" => json!(ed::departs_next_day(&arg_or(v, 0, Value::Null))),
        "departuresFromLegacy" => {
            let o = arg(v, 2);
            let flag = |k: &str| opt_field(&o, k).is_none_or(|x| dvhub_config::js::truthy(Some(&x)));
            ed::departures_from_legacy(
                &arg_or(v, 0, Value::Null),
                &arg_or(v, 1, json!({})),
                flag("dropHelperArrivals"),
                flag("attachOrphanArrivals"),
            )
        }
        "describeEvOnce" => ed::describe_ev_once(&arg_or(v, 0, Value::Null), num(v, 1)),
        "earlyDepartureWithoutArrival" => json!(ed::early_departure_without_arrival(&arg_or(v, 0, Value::Null))),
        "effectiveLegacyWeeklyPlan" => ed::effective_legacy_weekly_plan(&arg_or(v, 0, json!({}))),
        "effectiveWeeklyPlan" => ed::effective_weekly_plan(&arg_or(v, 0, json!({}))),
        "evOnceCleanupPatch" => ed::ev_once_cleanup_patch(&arg_or(v, 0, Value::Null), num(v, 1)),
        "evOnceUnplugPatch" => ed::ev_once_unplug_patch(&arg_or(v, 0, Value::Null), num(v, 1)),
        "legacyFromDepartures" => ed::legacy_from_departures(&arg_or(v, 0, Value::Null)),
        "legacyPlanKey" => json!(ed::legacy_plan_key(&arg_or(v, 0, Value::Null), &arg_or(v, 1, json!({})))),
        "migrateWeeklyConfig" => {
            let now = opt_field(&arg(v, 1), "nowMs").and_then(|x| x.as_f64()).unwrap_or_else(|| clock(v));
            ed::migrate_weekly_config(&arg_or(v, 0, json!({})), now)
        }
        "migrateWeeklyPlanRows" => ed::migrate_weekly_plan_rows(&arg_or(v, 0, Value::Null), &arg_or(v, 1, json!({}))),
        "nextWeeklyDeparture" => ed::next_weekly_departure(&arg_or(v, 0, json!({}))),
        "normalizeDepartureRows" => ed::normalize_departure_rows(&arg_or(v, 0, Value::Null)),
        "parseEvDeparturePatch" => {
            let o = arg(v, 2);
            let prefix = arg(v, 1).and_then(|p| p.as_str().map(str::to_string)).unwrap_or_else(|| "departure".into());
            let now = opt_field(&o, "nowMs").filter(|x| !x.is_null()).map(|x| dvhub_config::js::to_number(Some(&x)));
            ed::parse_ev_departure_patch(&arg_or(v, 0, Value::Null), &prefix, &opt_field(&o, "opt").unwrap_or(json!({})), now)
        }
        "previewEvDeparture" => {
            let o = arg(v, 2);
            let now = opt_field(&o, "nowMs").and_then(|x| x.as_f64()).unwrap_or_else(|| clock(v));
            let cap = opt_field(&o, "capacityWh");
            ed::preview_ev_departure(&arg_or(v, 0, Value::Null), &arg_or(v, 1, Value::Null), now, cap.as_ref())
        }
        "resolveEvDeparture" => ed::resolve_ev_departure(&arg_or(v, 0, Value::Null), num(v, 1)),
        "resolveEvWindow" => {
            let tz = arg(v, 1).and_then(|t| t.as_str().map(str::to_string)).unwrap_or_else(|| "Europe/Berlin".into());
            ed::resolve_ev_window(&arg_or(v, 0, json!({})), &tz, num(v, 2))
        }
        "summarizeEvPlan" => {
            let o = arg_or(v, 1, json!({}));
            let now = if o.get("nowMs").is_some() { f64::NAN } else { clock(v) };
            ed::summarize_ev_plan(&arg_or(v, 0, Value::Null), &o, now)
        }
        "targetSocPct" => ed::target_soc_pct(&arg_or(v, 0, json!({}))),
        "weeklyMigrationNotice" => ed::weekly_migration_notice(&arg_or(v, 0, json!({}))),
        "zonedToUtcMs" => {
            let tz = arg(v, 5).and_then(|t| t.as_str().map(str::to_string)).unwrap_or_else(|| "Europe/Berlin".into());
            json!(ed::zoned_to_utc_ms(num(v, 0), num(v, 1), num(v, 2), num(v, 3), num(v, 4), &tz))
        }
        f => panic!("unbekannte Funktion {f}"),
    }
}

fn vectors() -> Vec<Vector> {
    let text = std::fs::read_to_string(DATEI).expect("Vektordatei");
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| Vector::parse(l).expect("Vektor")).collect()
}

#[test]
fn alle_exporte_haben_vektoren() {
    let vs = vectors();
    for f in EXPORTE {
        assert!(vs.iter().any(|v| v.function == f), "keine Vektoren für {f}");
    }
    assert!(vs.iter().all(|v| EXPORTE.contains(&v.function.as_str())), "unbekannte Funktion in den Vektoren");
}

#[test]
fn vektoren_gleich() {
    let vs = vectors();
    let mut fehler = Vec::new();
    let mut n = 0;
    for v in vs.iter().filter(|v| v.replayable() && v.events.is_none()) {
        let Outcome::Returns(soll) = &v.outcome else {
            fehler.push(format!("{} wirft in Node ({}) – nicht abgebildet", v.function, v.src));
            continue;
        };
        n += 1;
        let ist = run(v);
        if !same(&ist, soll) {
            if fehler.len() < 15 {
                fehler.push(format!(
                    "{} ({}): {}\n  args={}\n  ist={}\n  soll={}",
                    v.function,
                    v.src,
                    diff(&ist, soll).unwrap_or_default(),
                    serde_json::to_string(&v.args).unwrap_or_default().chars().take(600).collect::<String>(),
                    serde_json::to_string(&ist).unwrap_or_default().chars().take(600).collect::<String>(),
                    serde_json::to_string(soll).unwrap_or_default().chars().take(600).collect::<String>(),
                ));
            } else {
                fehler.push(String::new());
            }
        }
    }
    assert!(n > 2500, "zu wenige Vektoren abgespielt: {n}");
    assert!(
        fehler.is_empty(),
        "{} von {n} Vektoren abweichend:\n{}",
        fehler.len(),
        fehler.iter().filter(|f| !f.is_empty()).cloned().collect::<Vec<_>>().join("\n")
    );
}

/// Grenze „höchstens 24 h entfernt“ (`supersededWindow`, strikt `<`): Wochenplan-Abfahrt genau 24 h nach der einmaligen
/// ersetzt nichts. Soll aus Node 84694cce (Skript im `dvhub-ev`-Scratchpad `mut-a/grenze.mjs`); kein Hook-Vektor trifft die
/// Grenze (Hand-Mutation `< DAY_MS` → `<= DAY_MS` blieb dort grün).
#[test]
fn einmal_abfahrt_genau_24_h_ersetzt_nichts() {
    let opt = json!({"evDepartureEnabled": true, "evDepartureOnce": "2026-12-08T06:00:00.000Z",
        "evWeeklyDepartures": [{"day": 3, "departure": "07:00", "homeFrom": "06:30", "homeFromPrevDay": true, "minSocPct": 70, "tripSocPct": 20}]});
    let now = 1_796_644_800_000.0; // 2026-12-07T12:00:00Z
    let soll: Value = serde_json::from_str(r#"{"window":{"day":3,"arrivalMs":1796707800000,"departureMs":1796709600000,"minSocPct":70,"tripSocPct":20,"source":"once","arrivalSource":"weekly"},"tripStartMs":1796191200000,"prevTripSocPct":20}"#).expect("Soll-JSON");
    let ist = ed::resolve_ev_window(&opt, "Europe/Berlin", now);
    assert!(same(&ist, &soll), "{}", diff(&ist, &soll).unwrap_or_default());
    assert!(ed::describe_ev_once(&json!({"optimizer": opt}), now)["departure"]["replaces"].is_null());
}
