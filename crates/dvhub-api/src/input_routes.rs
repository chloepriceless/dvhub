//! HTTP-Push-Eingang (Node `services/input-push.js` + `routes-api.js` `handleInputPush`, `/api/input/status`,
//! `/api/input/push-key` @84694cce) – Besitz `dvhub-api`.
//!
//! Werte aus Loxone/Home Assistant/Skripten landen über den Transport (`dvhub-read`, Hook `transport_ingest`) im selben Cache
//! wie die MQTT-Eingänge `<prefix>/input/…`. Aktiv nur mit dem DVhub-MQTT-Schema. Schlüssel: 32 Byte zufällig in
//! `${DATA_DIR}/input-push-key` (0600), Kopfzeile `X-DVhub-Push-Key` oder gültiger Bearer.

use crate::hooks::services;
use crate::server_utils::{installer_has_valid_bearer, json, push_log, read_json_body};
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use http::{Method, StatusCode};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

// Eine Quelle mit `dvhub-read`.
pub use dvhub_types::input_push::{PUSH_FIELDS, PUSH_HEADER, PUSH_KEY_FILE};

/// Ein angenommener Wert.
#[derive(Debug, Clone, PartialEq)]
pub struct PushValue {
    pub field: String,
    pub input: &'static str,
    pub value: f64,
}

/// JS `${n}` für die Grenzen in Fehlertexten (`1000000`, `-1000000`, `0`, `100`).
fn bound(n: f64) -> String {
    dvhub_config::js::number_to_string(n)
}

/// `/^-?\d+(\.\d+)?$/`.
fn is_plain_number(s: &str) -> bool {
    let t = s.strip_prefix('-').unwrap_or(s);
    let (a, b) = match t.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (t, None),
    };
    !a.is_empty() && a.bytes().all(|c| c.is_ascii_digit()) && b.is_none_or(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit()))
}

/// Node `parsePushFields(obj)` → `(values, errors)`; unbekannte Felder sind Fehler, `uiToken` wird übergangen.
pub fn parse_push_fields(obj: &Map<String, Value>) -> (Vec<PushValue>, Vec<String>) {
    let mut values = Vec::new();
    let mut errors = Vec::new();
    for (field, raw) in obj {
        if field == "uiToken" {
            continue;
        }
        let Some(&(_, dvhub_types::input_push::PushField { input, min, max, .. })) = PUSH_FIELDS.iter().find(|f| f.0 == field) else {
            errors.push(format!("{field}: unbekanntes Feld"));
            continue;
        };
        let s = match raw {
            Value::Number(_) => dvhub_config::js::to_js_string(Some(raw)),
            Value::Null => String::new(),
            other => dvhub_config::js::trim(&dvhub_config::js::to_js_string(Some(other))).replacen(',', ".", 1),
        };
        if !is_plain_number(&s) {
            errors.push(format!("{field}: keine Zahl"));
            continue;
        }
        let value = dvhub_config::js::string_to_number(&s);
        if value < min || value > max {
            errors.push(format!("{field}: außerhalb {}…{}", bound(min), bound(max)));
            continue;
        }
        values.push(PushValue { field: field.clone(), input, value });
    }
    (values, errors)
}

/// Node `ctx.getDataDir()` (`DV_DATA_DIR` bzw. Datenordner).
fn data_dir(ctx: &Ctx) -> PathBuf {
    std::env::var_os("DV_DATA_DIR").map_or_else(|| ctx.paths.data_dir.clone(), PathBuf::from)
}

fn key_path(ctx: &Ctx) -> PathBuf {
    data_dir(ctx).join(PUSH_KEY_FILE)
}

/// Node `readKey()`: 64 Kleinbuchstaben-Hex oder nichts.
pub fn read_key(ctx: &Ctx) -> Option<String> {
    let k = std::fs::read_to_string(key_path(ctx)).ok()?;
    let k = k.trim();
    (k.len() == 64 && k.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then(|| k.to_string())
}

/// Node `regenerate()`: neuer Schlüssel, atomar über `.tmp`, Rechte 0600.
pub fn regenerate(ctx: &Ctx) -> std::io::Result<String> {
    dvhub_core::disk::blocking(|| {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).map_err(|e| std::io::Error::other(e.to_string()))?;
        let k = hex::encode(b);
        let p = key_path(ctx);
        let tmp = PathBuf::from(format!("{}.tmp", p.display()));
        {
            use std::io::Write;
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
            o.open(&tmp)?.write_all(k.as_bytes())?;
        }
        std::fs::rename(tmp, p)?;
        Ok(k)
    })
}

/// Node `verifyKey(candidate)`.
pub fn verify_key(ctx: &Ctx, candidate: &str) -> bool {
    let Some(k) = read_key(ctx) else { return false };
    crate::auth::ct_eq(candidate.trim().as_bytes(), k.as_bytes())
}

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    let r = |m: Method, p: &'static str, a: AuthClass, h| RouteDef::new("P15", m, PathMatch::Exact(p), a, h);
    vec![
        r(Method::GET, "/api/input/push", AuthClass::PushKey, handler(push)),
        r(Method::POST, "/api/input/push", AuthClass::PushKey, handler(push)),
        r(Method::POST, "/api/input/push-key", AuthClass::UiToken, handler(push_key)),
        r(Method::GET, "/api/input/status", AuthClass::LanOrToken, handler(status)).lan_group("integrations"),
    ]
}

fn is_dvhub_schema(t: &Value) -> bool {
    t.get("type").and_then(Value::as_str) == Some("mqtt") && t.get("schema").and_then(Value::as_str) == Some("dvhub")
}

/// Node `handleInputPush` (Mengenbremse läuft vorher im Authorizer, Abschnitt 6).
async fn push(req: Request, ctx: Ctx) -> Response {
    let Some(transport) = services().transport() else {
        return json(StatusCode::SERVICE_UNAVAILABLE, &json!({ "ok": false, "error": "input_push_unavailable" }));
    };
    let cfg = ctx.config.effective();
    let header = req.headers().get(PUSH_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if !verify_key(&ctx, &header) && !installer_has_valid_bearer(req.headers(), &cfg) {
        let actor = crate::auth::actor_context(&req);
        push_log(&ctx, "input_push_auth_failed", json!({ "path": req.uri().path() }), Some(&actor), None);
        return json(
            StatusCode::UNAUTHORIZED,
            &json!({ "ok": false, "error": "push_key_invalid", "hint": format!("Header {PUSH_HEADER} mit dem Push-Schlüssel aus den Einstellungen setzen") }),
        );
    }
    if !is_dvhub_schema(&transport) {
        return json(
            StatusCode::CONFLICT,
            &json!({ "ok": false, "error": "input_push_inactive", "hint": "Hersteller-Profil „Universal (DVhub-MQTT-Schema: HA/Loxone)“ wählen" }),
        );
    }
    let fields: Map<String, Value> = if req.method() == Method::GET {
        match crate::server_utils::query_object(&req) {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    } else {
        match read_json_body(req).await {
            Ok((_, Value::Object(m))) => m,
            Ok(_) => Map::new(),
            Err(r) => return r,
        }
    };
    let (values, errors) = parse_push_fields(&fields);
    if values.is_empty() {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "keine_gueltigen_werte", "errors": errors }));
    }
    let now = ctx.clock.now_ms();
    let hooks = services();
    let accepted: Vec<&str> = values.iter().filter(|v| hooks.transport_ingest(v.input, v.value, now)).map(|v| v.field.as_str()).collect();
    json(StatusCode::OK, &json!({ "ok": true, "accepted": accepted, "errors": errors }))
}

async fn status(_req: Request, ctx: Ctx) -> Response {
    let t = services().transport().unwrap_or(Value::Null);
    let active = is_dvhub_schema(&t);
    let cfg = ctx.config.effective();
    let broker = if active {
        let mode = t.get("brokerMode").cloned().unwrap_or(Value::Null);
        match mode.as_str() {
            Some("own") => "eigene Broker-URL".into(),
            Some("hub") => "Broker der DVhub-MQTT-Integration".into(),
            Some("push-only") => "kein Broker — nur HTTP-Push (für MQTT: MQTT-Integration einschalten oder Broker-URL eintragen)".into(),
            _ => mode,
        }
    } else {
        Value::Null
    };
    let prefix = cfg
        .get("victron")
        .and_then(|v| v.get("mqtt"))
        .and_then(|m| m.get("topicPrefix"))
        .filter(|v| dvhub_config::js::truthy(Some(v)))
        .cloned()
        .unwrap_or("dvhub".into());
    let fields: Map<String, Value> = PUSH_FIELDS.iter().map(|(k, f)| ((*k).to_string(), Value::from(f.label))).collect();
    json(
        StatusCode::OK,
        &json!({
            "ok": true,
            "active": active,
            "prefix": if active { prefix } else { Value::Null },
            "broker": broker,
            "staleMaxAgeMs": if active { t.get("staleMaxAgeMs").cloned().unwrap_or(Value::Null) } else { Value::Null },
            "inputs": if active { t.get("inputStatus").cloned().unwrap_or(Value::Null) } else { Value::Null },
            "pushKeySet": read_key(&ctx).is_some(),
            "pushHeader": PUSH_HEADER,
            "pushFields": fields,
            "uiToken": ctx.ports.ui_nonce.issue()
        }),
    )
}

async fn push_key(req: Request, ctx: Ctx) -> Response {
    let headers = req.headers().clone();
    let actor = crate::auth::actor_context(&req);
    let body = match read_json_body(req).await {
        Ok((_, b)) => b,
        Err(r) => return r,
    };
    if !(installer_has_valid_bearer(&headers, &ctx.config.effective())
        || ctx.ports.ui_nonce.check(body.get("uiToken").and_then(Value::as_str)))
    {
        return json(StatusCode::FORBIDDEN, &json!({ "ok": false, "error": "ui_token_required" }));
    }
    match regenerate(&ctx) {
        Ok(key) => {
            push_log(&ctx, "input_push_key_regenerated", json!({}), Some(&actor), None);
            json(StatusCode::OK, &json!({ "ok": true, "key": key, "header": PUSH_HEADER }))
        }
        // Node wirft hier (500 aus dem allgemeinen Fehlerweg).
        Err(e) => json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e.to_string() })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn felder_wie_node() {
        let o = json!({ "grid_w": "-1200,5", "soc_pct": 101, "pv_w": "abc", "foo": 1, "uiToken": "x", "load_w": 300, "battery_w": " 12 " });
        let (v, e) = parse_push_fields(o.as_object().expect("obj"));
        assert_eq!(
            v,
            vec![
                PushValue { field: "grid_w".into(), input: "grid_total", value: -1200.5 },
                PushValue { field: "load_w".into(), input: "consumption_total", value: 300.0 },
                PushValue { field: "battery_w".into(), input: "battery_power", value: 12.0 },
            ]
        );
        assert_eq!(e, vec!["soc_pct: außerhalb 0…100", "pv_w: keine Zahl", "foo: unbekanntes Feld"]);
        let (_, e) = parse_push_fields(json!({ "grid_w": 2e6, "grid_l1_w": "1e3" }).as_object().expect("o"));
        assert_eq!(e, vec!["grid_w: außerhalb -1000000…1000000", "grid_l1_w: keine Zahl"]);
    }
}
