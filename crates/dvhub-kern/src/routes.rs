//! HTTP-Routen von `dvhub-kern` (Pfad/Methode/Auth wie `schema/routes.json`, Node `routes-api.js` @84694cce).
//!
//! Lesende Routen lesen die Scheibe `schedule`; alles, was den Zustand ändert, geht als Befehl über den Bus an den
//! Dienst `scheduler` (Node: Web-Prozess → Laufzeit-Prozess), der die Kern-Sperre hält.

use dvhub_core::bus::{Command, CommandError, CommandOrigin};
use dvhub_core::http::{AuthClass, PathMatch, Request, RouteDef, handler, json};
use dvhub_core::{Ctx, Slice};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;

/// Bus-Name des Regeltakt-Dienstes.
pub const BUS_TARGET: &str = "scheduler";
/// Node `MAX_BODY_BYTES` (liegt in `dvhub_core::http`).
pub use dvhub_core::http::MAX_BODY_BYTES;

/// Wer ruft (Node `actorContext(req)`, mit Support-Tunnel-Markierung).
pub use dvhub_core::http::actor_context;

/// Node `readJsonBody`: leer → `{}`, kaputt → 400 `invalid_json_body`, zu groß → 413 `body_too_large`. Läuft
/// über [`dvhub_core::http::read_json_body`] (wie `dvhub-api`: Buffer → utf8 mit U+FFFD, Node-`JSON.parse`,
/// Körper-Schlüssel ins Support-Protokoll).
pub async fn read_json_body(req: Request) -> Result<Value, axum::response::Response> {
    dvhub_core::http::read_json_body(req).await.map(|(_, v)| v)
}

fn status(code: u16) -> StatusCode {
    StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

fn payload_actor(p: &Value) -> String {
    p.get("actor").and_then(|a| a.get("actor_ip")).and_then(Value::as_str).unwrap_or("").to_owned()
}

/// So lange wartet die Antwort auf einen Not-Halt höchstens auf die Rücknahme an den Geräten.
pub const STOP_ANSWER: Duration = Duration::from_millis(700);

/// Not-Halt auslösen; Antwort `(Status, Körper)` für Route, App und MQTT. `ok: true` heißt „gesperrt“ und kommt spätestens nach
/// [`STOP_ANSWER`]; die Rücknahme läuft unabhängig vom Aufrufer weiter und steht je Gerät in `release` (auch in
/// `/api/status` `emergencyStop.release`).
pub async fn emergency_stop(ctx: &Ctx, payload: Value, origin: CommandOrigin) -> (u16, Value) {
    match ctx.bus.call(BUS_TARGET, Command::new("emergency_stop", payload, origin), STOP_ANSWER).await {
        Ok(v) => (v.get("status").and_then(Value::as_u64).unwrap_or(200) as u16, v.get("body").cloned().unwrap_or(Value::Null)),
        Err(CommandError::Timeout(_)) if ctx.gate.is_halted() => {
            let es = ctx.state.get(dvhub_core::Slice::EmergencyStop);
            // `neutralize` lesen ältere Apps: ohne das Feld meldeten sie „Erledigt“, obwohl der letzte Sollwert noch wirken kann.
            let body = json!({"ok": true, "paused": true, "pausedAt": es["pausedAt"], "releasePending": true,
                "neutralize": {"ok": false, "pending": true, "error": "Rücknahme läuft noch"}, "release": es["release"]});
            (200, body)
        }
        Err(CommandError::Rejected { status, error, .. }) => (status, json!({"ok": false, "error": error})),
        Err(e) => (503, json!({"ok": false, "error": format!("scheduler not available: {e}")})),
    }
}

/// Befehl an den Regeltakt; Antwort `{status, body}`.
async fn call(ctx: &Ctx, name: &str, payload: Value) -> axum::response::Response {
    let origin = CommandOrigin::Api { actor: payload_actor(&payload) };
    if name == "emergency_stop" {
        let (code, body) = emergency_stop(ctx, payload, origin).await;
        return json(status(code), &body);
    }
    let cmd = Command::new(name, payload, origin);
    match ctx.bus.call(BUS_TARGET, cmd, Duration::from_secs(30)).await {
        Ok(v) => {
            let code = v.get("status").and_then(Value::as_u64).unwrap_or(200) as u16;
            json(status(code), v.get("body").unwrap_or(&Value::Null))
        }
        Err(CommandError::Rejected { status: s, error, .. }) => json(status(s), &json!({"ok": false, "error": error})),
        Err(e) => json(StatusCode::SERVICE_UNAVAILABLE, &json!({"ok": false, "error": format!("scheduler not available: {e}")})),
    }
}

fn post(path: &'static str, name: &'static str, with_body: bool) -> RouteDef {
    RouteDef::new(
        crate::PACKAGE,
        Method::POST,
        PathMatch::Exact(path),
        AuthClass::LanOrToken,
        handler(move |req: Request, ctx: Ctx| async move {
            let actor = actor_context(&req);
            let body = if with_body {
                match read_json_body(req).await {
                    Ok(b) => b,
                    Err(r) => return r,
                }
            } else {
                json!({})
            };
            call(&ctx, name, json!({"body": body, "actor": actor})).await
        }),
    )
}

fn get_cmd(path: &'static str, name: &'static str) -> RouteDef {
    RouteDef::new(
        crate::PACKAGE,
        Method::GET,
        PathMatch::Exact(path),
        AuthClass::LanOrToken,
        handler(move |_req: Request, ctx: Ctx| async move { call(&ctx, name, json!({})).await }),
    )
}

/// Bus-Name des `dvhub-iface`-Dienstes „kleine Börsenautomatik“.
pub const SMA_TARGET: &str = "sma";

/// Route der Börsenautomatik → Bus `sma` (`dvhub-iface`). Ohne angemeldeten Dienst 501 wie bisher.
fn sma_route(method: Method, path: &'static str, name: &'static str) -> RouteDef {
    let with_body = method == Method::POST && name == "config_set";
    RouteDef::new(
        crate::PACKAGE,
        method,
        PathMatch::Exact(path),
        AuthClass::LanOrToken,
        handler(move |req: Request, ctx: Ctx| async move {
            let actor = actor_context(&req);
            let mobile = dvhub_core::mobile_automation::is_mobile_link(req.headers());
            let mut body = if with_body {
                match read_json_body(req).await {
                    Ok(b) => b,
                    Err(r) => return r,
                }
            } else {
                Value::Null
            };
            // Handy-App (zweite Schicht wie Node `routes-api.js:9179/9210`): nur geprüfte Felder hinein,
            // der Dienst sieht nie Standort, Stufen oder Engine.
            if mobile && with_body {
                let plant = dvhub_core::mobile_automation::plant_max_discharge_w(&ctx.config.effective());
                if !body.is_object() {
                    return json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "invalid body"}));
                }
                match dvhub_core::mobile_automation::parse_patch(&body, plant) {
                    Ok(p) => body = Value::Object(p),
                    Err((code, error)) => return json(status(code), &json!({"ok": false, "error": error})),
                }
            }
            let cmd = Command::new(
                name,
                json!({"body": body, "actor": actor, "mobile": mobile}),
                CommandOrigin::Api { actor: payload_actor(&json!({"actor": actor})) },
            );
            match ctx.bus.call(SMA_TARGET, cmd, Duration::from_secs(60)).await {
                Ok(v) => {
                    let code = v.get("status").and_then(Value::as_u64).unwrap_or(200) as u16;
                    let out = v.get("body").cloned().unwrap_or(Value::Null);
                    let out = if mobile && name != "replan" { mobile_view(&ctx, &out, with_body) } else { out };
                    json(status(code), &out)
                }
                Err(CommandError::NoTarget(_)) => dvhub_core::http::not_yet(path),
                Err(e) => json(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": e.to_string()})),
            }
        }),
    )
}

/// Antwort an die Handy-App nur in der schmalen Sicht (`dvhub_core::mobile_automation`): GET
/// `{ok, config, optimizerEnabled, globalMinSocPct}`, POST `{ok, config}`; Fehler nur `{ok, error}`. Was der Dienst
/// sonst noch liefert, fällt hier weg.
fn mobile_view(ctx: &Ctx, out: &Value, post: bool) -> Value {
    if out.get("ok") != Some(&Value::Bool(true)) {
        let mut e = serde_json::Map::new();
        e.insert("ok".into(), out.get("ok").cloned().unwrap_or(Value::Bool(false)));
        if let Some(err) = out.get("error").filter(|e| e.is_string()) {
            e.insert("error".into(), err.clone());
        }
        return Value::Object(e);
    }
    let plant = dvhub_core::mobile_automation::plant_max_discharge_w(&ctx.config.effective());
    let config = dvhub_core::mobile_automation::config_view(out.get("config"), plant);
    if post {
        return json!({"ok": true, "config": config});
    }
    json!({"ok": true, "config": config, "optimizerEnabled": out.get("optimizerEnabled") == Some(&Value::Bool(true)),
        "globalMinSocPct": out.get("globalMinSocPct").filter(|v| v.is_number()).cloned().unwrap_or(Value::Null)})
}

/// Die `dvhub-kern`-Routen.
pub fn all() -> Vec<RouteDef> {
    vec![
        RouteDef::new(
            crate::PACKAGE,
            Method::GET,
            PathMatch::Exact("/api/schedule"),
            AuthClass::LanOrToken,
            handler(|_req: Request, ctx: Ctx| async move {
                let s = ctx.state.get(Slice::Schedule);
                let f = |k: &str| s.get(k).cloned().unwrap_or(Value::Null);
                json(
                    StatusCode::OK,
                    &json!({"config": f("config"), "rules": f("rules"), "active": f("active"), "lastWrite": f("lastWrite")}),
                )
            }),
        )
        .lan_group("integrations"),
        post("/api/schedule/rules", "rules_set", true),
        post("/api/schedule/rules/toggle", "rules_toggle", true),
        post("/api/schedule/config", "config_set", true),
        post("/api/control/write", "control_write", true),
        post("/api/control/stop", "emergency_stop", false),
        post("/api/control/resume", "emergency_resume", false),
        get_cmd("/api/control/curtailment-test", "curtailment_test_status"),
        post("/api/control/curtailment-test", "curtailment_test_start", true),
        post("/api/control/curtailment-test/stop", "curtailment_test_stop", false),
        // Kleine Börsenautomatik (`dvhub-iface`): Paket laut Schema `dvhub-kern`, die Arbeit macht der `dvhub-iface`-Dienst (Bus `sma`).
        sma_route(Method::GET, "/api/schedule/automation/config", "config_get").lan_group("integrations"),
        sma_route(Method::POST, "/api/schedule/automation/config", "config_set"),
        sma_route(Method::POST, "/api/schedule/automation/replan", "replan"),
        // /api/curtailment/preview|recalibrate: seit 08.12. Paket `dvhub-actuators` (Koordinator), dort eingehängt.
    ]
}
