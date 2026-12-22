//! HTTP-Routen von `dvhub-devices` (Node `routes-api.js` @84694cce): `GET /api/ocpp/status`, Geräte (`/api/devices*`) und
//! Fahrzeug über evcc (`/api/vehicle-evcc*`). Die Dienste antworten über den Bus (Ziele `wallbox`, `devices`); ohne
//! Dienst verhalten sich die Routen wie Node ohne `ctx.deviceService`/`ctx.vehicleEvcc`.

use crate::device_schedulable::{
    DEVICE_KINDS, ENDPOINT_TYPES, allowed_endpoints_for_kind, is_schedulable_device, load_schedulable_devices, validate_schedulable_device,
};
use crate::devices_hub::BUS_TARGET as DEVICES;
use crate::vehicle_evcc::{load_catalog, mask_vehicle_settings, merge_vehicle_settings, validate_vehicle_settings};
use crate::wallbox_hub::BUS_TARGET;
use dvhub_core::bus::{Command, CommandOrigin};
use dvhub_core::events::Severity;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, actor_context, handler, json};
use dvhub_core::{Ctx, RouteDef};
use http::{Method, StatusCode};
use serde_json::{Map, Value, json as j};
use std::time::Duration;

/// Node `MAX_BODY_BYTES` (`server-utils.js`).
const MAX_BODY_BYTES: usize = 256 * 1024;
/// Node `DEVICE_HISTORY_ROW_LIMIT` (steht in der Abfrage des Dienstes).
pub const DEVICE_HISTORY_ROW_LIMIT: usize = 288;

async fn call(ctx: &Ctx, target: &str, name: &str, payload: Value, secs: u64) -> Option<Value> {
    let cmd = Command::new(name, payload, CommandOrigin::Internal("routes"));
    ctx.bus.call(target, cmd, Duration::from_secs(secs)).await.ok()
}

/// `pushLog(event, details, actorContext(req))`: Akteur flach in die Details.
fn push_actor(ctx: &Ctx, event: &str, mut details: Value, actor: &Value) {
    if let (Value::Object(m), Value::Object(a)) = (&mut details, actor) {
        for (k, v) in a {
            m.insert(k.clone(), v.clone());
        }
    }
    ctx.events.push(event, details, Severity::Info);
}

/// Node `parseBody(req)`: leer → `{}`; zu groß → 413, kein JSON → 400.
async fn parse_body(req: Request) -> Result<Value, StatusCode> {
    let bytes = axum::body::to_bytes(req.into_body(), MAX_BODY_BYTES).await.map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    if bytes.is_empty() {
        return Ok(j!({}));
    }
    serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)
}

/// `decodeURIComponent` (ungültige Kodierung → `None`, Node wirft `URIError`): eine Quelle in `dvhub-types`.
use dvhub_types::jsvalue::decode_uri_component;

fn raw_cfg(ctx: &Ctx) -> Value {
    ctx.config.current().raw_config.clone()
}

/// `GET /api/ocpp/status`: `{ ok: true, ...ocppServer.status() }`, ohne Zentrale 503 `ocpp_unavailable`.
async fn ocpp_status(_req: Request, ctx: Ctx) -> Response {
    match call(&ctx, BUS_TARGET, "ocpp_status", Value::Null, 5).await {
        Some(Value::Object(m)) => {
            let mut out = Map::new();
            out.insert("ok".into(), Value::Bool(true));
            out.extend(m);
            json(StatusCode::OK, &Value::Object(out))
        }
        _ => json(StatusCode::SERVICE_UNAVAILABLE, &j!({"ok": false, "error": "ocpp_unavailable"})),
    }
}

async fn device_list(ctx: &Ctx) -> Vec<Value> {
    match call(ctx, DEVICES, "list", Value::Null, 5).await {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    }
}

/// `GET /api/devices`: `ctx.deviceService?.getDevices() || []`.
async fn devices_get(_req: Request, ctx: Ctx) -> Response {
    json(StatusCode::OK, &Value::Array(device_list(&ctx).await))
}

/// `GET /api/devices/:id`: Gerät mit Verlauf aus `device_readings` (288 Zeilen, neueste zuerst).
async fn device_get(req: Request, ctx: Ctx) -> Response {
    let path = req.uri().path().to_string();
    let rest = path.strip_prefix("/api/devices/").unwrap_or_default();
    let Some(id) = decode_uri_component(rest) else {
        return json(StatusCode::BAD_REQUEST, &j!({"ok": false, "error": "invalid_device_id"}));
    };
    if id.is_empty() {
        return json(StatusCode::BAD_REQUEST, &j!({"error": "Missing device ID"}));
    }
    if id.contains('/') {
        return json(StatusCode::BAD_REQUEST, &j!({"ok": false, "error": "invalid_device_id"}));
    }
    let Some(mut dev) = device_list(&ctx).await.into_iter().find(|d| d.get("id").and_then(Value::as_str) == Some(id.as_str())) else {
        return json(StatusCode::NOT_FOUND, &j!({"error": "Device not found"}));
    };
    let mut history = Value::Array(Vec::new());
    match call(&ctx, DEVICES, "history", j!({"id": id}), 30).await {
        Some(r) if r.get("history").is_some_and(Value::is_array) => history = r["history"].clone(),
        Some(r) if r.get("error").is_some() => {
            ctx.events.push("device_history_error", j!({"device": id, "error": r["error"]}), Severity::Info);
        }
        _ => {}
    }
    if let Value::Object(m) = &mut dev {
        m.insert("history".into(), history);
    }
    json(StatusCode::OK, &dev)
}

/// `GET /api/devices/schedulable`: Geräte, Fehler, Auswahlhilfen, Brücken-/my-PV-Status.
async fn schedulable_get(_req: Request, ctx: Ctx) -> Response {
    let cfg = ctx.config.effective();
    let (devices, errors) = load_schedulable_devices(&cfg);
    let shelly: Vec<Value> = cfg
        .get("devices")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|d| d.is_object() && d.get("adapter") == Some(&j!("shelly-http")) && !is_schedulable_device(d))
                .map(|d| {
                    let mut o = Map::new();
                    for k in ["id", "name"] {
                        if let Some(v) = d.get(k) {
                            o.insert(k.into(), v.clone());
                        }
                    }
                    Value::Object(o)
                })
                .collect()
        })
        .unwrap_or_default();
    let mypv = call(&ctx, DEVICES, "mypv_status", Value::Null, 5).await.unwrap_or(Value::Null);
    json(
        StatusCode::OK,
        &j!({
            "ok": true,
            "devices": devices,
            "errors": errors,
            "kinds": DEVICE_KINDS,
            "endpointTypes": ENDPOINT_TYPES,
            "allowedEndpoints": {"deferrable": allowed_endpoints_for_kind("deferrable"), "modulating": allowed_endpoints_for_kind("modulating")},
            "shellyDevices": shelly,
            // Node `(ctx.mqttTopicObserver?.getTopics?.() || []).slice(0, 200)` (`dvhub-read` `MqttHubPort::topics`);
            // `ctx.eosDeviceBridge?.getStatus?.() || null` über den Port `device_bridge` (`dvhub-optimizer` setzt ihn ein).
            "mqttTopics": ctx.ports.mqtt_hub.get().topics().into_iter().take(200).collect::<Vec<_>>(),
            "bridge": Some(ctx.ports.device_bridge.get().status()).filter(|v| dvhub_config::js::truthy(Some(v))).unwrap_or(Value::Null),
            "mypv": mypv,
        }),
    )
}

/// `POST /api/devices/schedulable`: planbares Gerät anlegen/ersetzen (Upsert nach id).
async fn schedulable_post(req: Request, ctx: Ctx) -> Response {
    let actor = actor_context(&req);
    let Ok(body) = parse_body(req).await else {
        return json(StatusCode::BAD_REQUEST, &j!({"ok": false, "error": "invalid_json"}));
    };
    let mut input = match body {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    input.insert("schedulable".into(), Value::Bool(true));
    let device = match validate_schedulable_device(&Value::Object(input)) {
        Ok(d) => d,
        Err(errs) => return json(StatusCode::UNPROCESSABLE_ENTITY, &j!({"ok": false, "error": "validation_failed", "details": errs})),
    };
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config
        .clone()
        .with_edit_lock(async {
            let mut next = raw_cfg(&ctx);
            if !next.is_object() {
                next = j!({});
            }
            let id = device.get("id").cloned();
            let mut list: Vec<Value> = next.get("devices").and_then(Value::as_array).cloned().unwrap_or_default();
            list.retain(|d| !(is_schedulable_device(d) && d.get("id") == id.as_ref()));
            list.push(device.clone());
            next["devices"] = Value::Array(list);
            let result = match ctx.ports.config_writer.get().save_and_apply(&ctx, next).await {
                Ok(r) => r,
                Err(e) => {
                    ctx.events.push("schedulable_device_save_error", j!({"error": e}), Severity::Info);
                    return json(StatusCode::INTERNAL_SERVER_ERROR, &j!({"ok": false, "error": "save failed"}));
                }
            };
            push_actor(
                &ctx,
                "schedulable_device_saved",
                j!({"id": device.get("id"), "kind": device.get("kind"), "endpoint": device.pointer("/endpoint/type")}),
                &actor,
            );
            // Node `requestEosReplanAfterSave(ctx, 'devices')` und danach `ctx.eosDeviceBridge?.apply?.()` ohne Warten: die
            // Brücke wendet die geänderte Geräteliste sofort an (Befehlsmerker leeren, abgeschaltetes Gerät ausschalten).
            ctx.ports.eos_replan.get().request_replan("devices");
            let bridge = ctx.ports.device_bridge.get();
            tokio::spawn(async move {
                let _ = bridge.apply().await;
            });
            let restart = dvhub_config::js::truthy(result.get("restartRequired"));
            json(StatusCode::OK, &j!({"ok": true, "device": device, "restartRequired": restart}))
        })
        .await
}

/// `DELETE /api/devices/schedulable/:id`.
async fn schedulable_delete(req: Request, ctx: Ctx) -> Response {
    let actor = actor_context(&req);
    let path = req.uri().path().to_string();
    let rest = path.strip_prefix("/api/devices/schedulable/").unwrap_or_default();
    let Some(decoded) = decode_uri_component(rest) else {
        return json(StatusCode::BAD_REQUEST, &j!({"ok": false, "error": "id_required"}));
    };
    let id = decoded.split('/').next().unwrap_or_default().to_string();
    if id.is_empty() {
        return json(StatusCode::BAD_REQUEST, &j!({"ok": false, "error": "id_required"}));
    }
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config
        .clone()
        .with_edit_lock(async {
            let mut next = raw_cfg(&ctx);
            if !next.is_object() {
                next = j!({});
            }
            let mut list: Vec<Value> = next.get("devices").and_then(Value::as_array).cloned().unwrap_or_default();
            let before = list.len();
            list.retain(|d| !(is_schedulable_device(d) && d.get("id").and_then(Value::as_str) == Some(id.as_str())));
            if list.len() == before {
                return json(StatusCode::NOT_FOUND, &j!({"ok": false, "error": "not_found"}));
            }
            next["devices"] = Value::Array(list);
            if let Err(e) = ctx.ports.config_writer.get().save_and_apply(&ctx, next).await {
                ctx.events.push("schedulable_device_delete_error", j!({"error": e}), Severity::Info);
                return json(StatusCode::INTERNAL_SERVER_ERROR, &j!({"ok": false, "error": "save failed"}));
            }
            push_actor(&ctx, "schedulable_device_deleted", j!({"id": id}), &actor);
            ctx.ports.eos_replan.get().request_replan("devices");
            json(StatusCode::OK, &j!({"ok": true, "deleted": id}))
        })
        .await
}

/// `GET /api/vehicle-evcc`: Einstellungen ohne Geheimnisse, Zustand, Katalog.
async fn vehicle_evcc_get(_req: Request, ctx: Ctx) -> Response {
    let cat = load_catalog();
    let stored = ctx.config.effective().get("vehicleEvcc").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(j!({}));
    let state = call(&ctx, DEVICES, "vehicle_evcc_state", Value::Null, 5).await.unwrap_or(Value::Null);
    json(
        StatusCode::OK,
        &j!({
            "ok": true,
            "settings": mask_vehicle_settings(&stored),
            "state": state,
            "catalog": {"evccVersion": cat.get("evccVersion"), "products": cat.get("products"), "templates": cat.get("templates"), "excluded": cat.get("excluded")},
        }),
    )
}

/// `POST /api/vehicle-evcc/settings`: zusammenführen (Geheimnis leer/„***“ = behalten), prüfen, speichern.
async fn vehicle_evcc_settings(req: Request, ctx: Ctx) -> Response {
    let actor = actor_context(&req);
    let body = match parse_body(req).await {
        Ok(b) => b,
        Err(StatusCode::BAD_REQUEST) => return json(StatusCode::BAD_REQUEST, &j!({"ok": false, "error": "invalid_json_body"})),
        Err(_) => return json(StatusCode::PAYLOAD_TOO_LARGE, &j!({"ok": false, "error": "body_too_large"})),
    };
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config
        .clone()
        .with_edit_lock(async {
            let raw = raw_cfg(&ctx);
            let stored = raw.get("vehicleEvcc").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(j!({}));
            let input = if dvhub_config::js::truthy(Some(&body)) { body } else { j!({}) };
            let merged = merge_vehicle_settings(&stored, &input);
            let enabled = merged.get("enabled") == Some(&Value::Bool(true));
            if enabled {
                let v = validate_vehicle_settings(&merged);
                if v.get("ok") != Some(&Value::Bool(true)) {
                    return json(StatusCode::BAD_REQUEST, &j!({"ok": false, "error": "invalid", "errors": v.get("errors")}));
                }
            }
            let mut next = if raw.is_object() { raw } else { j!({}) };
            next["vehicleEvcc"] = merged.clone();
            // Node ruft `saveAndApplyConfig` ohne eigenen Fang (Fehler → allgemeiner 500er); hier `save failed` (A-P08-21).
            if ctx.ports.config_writer.get().save_and_apply(&ctx, next).await.is_err() {
                return json(StatusCode::INTERNAL_SERVER_ERROR, &j!({"ok": false, "error": "save failed"}));
            }
            push_actor(
                &ctx,
                "vehicle_evcc_settings",
                j!({"enabled": merged.get("enabled"), "template": merged.get("template"), "intervalMin": merged.get("intervalMin")}),
                &actor,
            );
            // Gleich abfragen (lädt beim ersten Mal das evcc-Programm), die Antwort wartet nicht darauf.
            if enabled {
                let cmd = Command::new("vehicle_evcc_refresh", j!({"reason": "settings"}), CommandOrigin::Internal("routes"));
                let _ = ctx.bus.send(DEVICES, cmd).await;
            }
            json(StatusCode::OK, &j!({"ok": true, "settings": mask_vehicle_settings(&merged)}))
        })
        .await
}

/// `POST /api/vehicle-evcc/refresh`: jetzt abfragen; ohne Dienst 503 `vehicle_evcc_unavailable`.
async fn vehicle_evcc_refresh(_req: Request, ctx: Ctx) -> Response {
    // Lauf bis 150 s plus erstes Laden des Programms.
    let Some(result) = call(&ctx, DEVICES, "vehicle_evcc_refresh", j!({"reason": "manual"}), 600).await else {
        return json(StatusCode::SERVICE_UNAVAILABLE, &j!({"ok": false, "error": "vehicle_evcc_unavailable"}));
    };
    let state = call(&ctx, DEVICES, "vehicle_evcc_state", Value::Null, 5).await.unwrap_or(Value::Null);
    json(StatusCode::OK, &j!({"ok": true, "result": result, "state": state}))
}

/// `GET /api/spine/devices`: Geräte aus dem SPiNE EnergyLink ([`crate::spine`]), ohne EnergyLink `available: false`.
async fn spine_get(_req: Request, ctx: Ctx) -> Response {
    let setting = std::env::var("DVHUB_SPINE_API").unwrap_or_default();
    json(StatusCode::OK, &crate::spine::devices(&ctx, &setting).await)
}

pub fn routes() -> Vec<RouteDef> {
    use AuthClass::LanOrToken as L;
    use PathMatch::{Exact as E, Prefix as P};
    let r = |m: Method, p: PathMatch, h| RouteDef::new(crate::PACKAGE, m, p, L, h);
    vec![
        r(Method::GET, E("/api/ocpp/status"), handler(ocpp_status)),
        r(Method::GET, E("/api/devices"), handler(devices_get)).lan_group("integrations"),
        r(Method::GET, P("/api/devices/"), handler(device_get)).lan_group("integrations"),
        r(Method::GET, E("/api/devices/schedulable"), handler(schedulable_get)).lan_group("integrations"),
        r(Method::POST, E("/api/devices/schedulable"), handler(schedulable_post)),
        r(Method::DELETE, P("/api/devices/schedulable/"), handler(schedulable_delete)),
        r(Method::GET, E("/api/spine/devices"), handler(spine_get)),
        r(Method::GET, E("/api/vehicle-evcc"), handler(vehicle_evcc_get)),
        r(Method::POST, E("/api/vehicle-evcc/settings"), handler(vehicle_evcc_settings)),
        r(Method::POST, E("/api/vehicle-evcc/refresh"), handler(vehicle_evcc_refresh)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_dekodieren_wie_js() {
        assert_eq!(decode_uri_component("a%20b").as_deref(), Some("a b"));
        assert_eq!(decode_uri_component("a%2Fb").as_deref(), Some("a/b"));
        assert_eq!(decode_uri_component("%E0%A4%A").as_deref(), None);
        assert_eq!(decode_uri_component("%ZZ"), None);
    }
}
