//! Einrichtungsfenster (`routes-api.js` `/api/setup/*`, `setupStatePayload`, `completeSetup`, Bootstrap-Token
//! `requireBootstrapToken`/`consumeBootstrapToken`; `server.js` legt das Token beim Start an) @84694cce.
//!
//! Das Tor davor (Rate-Limit, nur Heimnetz/Loopback unter einem Box-Namen, 404 für andere Methoden) steht in
//! [`crate::auth`].

use crate::auth::{actor_context, ct_eq, raw_json};
use crate::config_routes::{self, SaveFailure};
use crate::server_utils::{json, read_json_body};
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use http::{Method, StatusCode};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    vec![
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/setup/state"), AuthClass::Bootstrap, handler(state)),
        RouteDef::new("P15", Method::POST, PathMatch::Exact("/api/setup/complete"), AuthClass::Bootstrap, handler(complete)),
    ]
}

/// `getBootstrapTokenPath()`: `$DV_DATA_DIR/bootstrap.token`, sonst im Datenordner.
pub fn bootstrap_token_path(ctx: &Ctx) -> PathBuf {
    let dir = std::env::var_os("DV_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| ctx.paths.data_dir.clone());
    dir.join("bootstrap.token")
}

/// Beim Start (`server.js`): ohne `apiToken` ein Einmal-Token (24 Byte hex + Zeilenende, 0600) anlegen, falls noch
/// keins da ist. Gibt den Pfad zurück, wenn eins (neu oder schon) liegt.
pub fn ensure_bootstrap_token(ctx: &Ctx) -> Option<PathBuf> {
    dvhub_core::disk::blocking(|| {
        let p = bootstrap_token_path(ctx);
        let has_token = ctx.config.effective().get("apiToken").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
        if has_token {
            return None;
        }
        if p.exists() {
            return Some(p);
        }
        let mut b = [0u8; 24];
        getrandom::fill(&mut b).ok()?;
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        // Node `writeFileSync(path, token + '\n', { mode: 0o600 })`: die Datei entsteht gleich mit 0600, nie kurz offen.
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        std::io::Write::write_all(&mut o.open(&p).ok()?, format!("{}\n", hex::encode(b)).as_bytes()).ok()?;
        Some(p)
    })
}

/// `requireBootstrapToken(req, res)`: `Err` ist die fertige 403-Antwort.
pub fn require_bootstrap_token(ctx: &Ctx, headers: &http::HeaderMap, actor: &Value) -> Result<(), Response> {
    let p = bootstrap_token_path(ctx);
    if !p.exists() {
        config_routes::push(ctx, "setup_bootstrap_unavailable", json!({ "path": p.display().to_string() }), actor);
        return Err(raw_json(StatusCode::FORBIDDEN, &json!({ "ok": false, "error": "setup_already_completed" }), &[]));
    }
    let expected = std::fs::read_to_string(&p).map(|s| dvhub_config::js::trim(&s).to_string()).unwrap_or_default();
    let given =
        headers.get("x-bootstrap-token").and_then(|v| v.to_str().ok()).map(|s| dvhub_config::js::trim(s).to_string()).unwrap_or_default();
    if expected.is_empty() || given.is_empty() || !ct_eq(given.as_bytes(), expected.as_bytes()) {
        config_routes::push(ctx, "setup_bootstrap_rejected", json!({}), actor);
        return Err(raw_json(StatusCode::FORBIDDEN, &json!({ "ok": false, "error": "bootstrap_token_required_or_invalid" }), &[]));
    }
    Ok(())
}

/// `consumeBootstrapToken()`.
pub fn consume_bootstrap_token(ctx: &Ctx) {
    let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(bootstrap_token_path(ctx)));
}

fn basename(p: &std::path::Path) -> Value {
    p.file_name().map_or(Value::Null, |n| Value::String(n.to_string_lossy().into_owned()))
}

/// `setupStatePayload()`.
pub fn setup_state_payload(ctx: &Ctx) -> Value {
    let cur = ctx.config.current();
    let cfg = &cur.effective_config;
    let loc = cfg.get("forecast").and_then(|f| f.get("location")).filter(|l| l.is_object() || l.is_array());
    let host = cfg.get("victron").and_then(|v| v.get("host")).and_then(Value::as_str).unwrap_or("");
    // Platzhalter aus config.example.json („192.168.x.x“) nicht vorbelegen (`/x\.x$/i`).
    let real_host = if host.to_lowercase().ends_with("x.x") { "" } else { host };
    let coord = |k: &str| {
        let n = dvhub_config::js::to_number(loc.and_then(|l| l.get(k)));
        if n.is_finite() { dvhub_config::js::num(n) } else { Value::Null }
    };
    let manufacturer = cfg.get("manufacturer").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(json!("victron"));
    json!({
        "ok": true,
        "needsSetup": cur.needs_setup,
        "configBroken": cur.broken,
        "brokenCopy": cur.broken_copy_path.as_deref().map_or(Value::Null, basename),
        "manufacturer": manufacturer,
        "chooseManufacturer": choose_manufacturer(&cur),
        "manufacturers": config_routes::list_manufacturer_profiles(ctx),
        "betaHint": config_routes::BETA_HINT,
        "profileError": cur.manufacturer_profile_error,
        "victronHost": real_host,
        "location": { "latitude": coord("latitude"), "longitude": coord("longitude") },
    })
}

async fn state(_req: Request, ctx: Ctx) -> Response {
    json(StatusCode::OK, &setup_state_payload(&ctx))
}

async fn complete(req: Request, ctx: Ctx) -> Response {
    if !ctx.config.current().needs_setup {
        return json(StatusCode::FORBIDDEN, &json!({ "ok": false, "error": "setup_already_completed" }));
    }
    let actor = actor_context(&req);
    // Befund V-API9: Das Einrichtungsfenster ist auch offen, wenn eine eingerichtete Box nur ein Herstellerprofil verloren hat. Die
    // Einrichtung bleibt dann möglich (wie Node), ein schon vorhandenes API-Token kommt aber nur mit Bearer-Nachweis zurück.
    let had_token = ctx.config.current().raw_config.get("apiToken").and_then(Value::as_str).is_some_and(|t| !t.is_empty());
    // Ausnahme Ersteinrichtung (`setupCompleted: false`): Pakete und Installer erzeugen das Token schon vorab. Wer die Box
    // zuerst einrichtet, bekommt es einmal in den Browser – sonst fehlte es ihm für alle Aufrufe mit Tokenpflicht.
    let first_setup = {
        let c = ctx.config.current();
        c.exists && c.valid && !c.broken && c.persisted_config.get("setupCompleted") == Some(&json!(false))
    };
    let show_token = !had_token || first_setup || config_routes::has_valid_bearer(req.headers(), &ctx.config.effective());
    let (_parts, body) = match read_json_body(req).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    complete_setup(&ctx, &body, &actor, show_token).await
}

/// Hersteller und MQTT-Felder gibt es nur bei echter Ersteinrichtung (#59): keine config.json, noch nie abgeschlossen oder
/// Datei kein JSON. Eine fertige Box, die nur ihr Profil verloren hat, richtet sich wie bisher ein.
fn choose_manufacturer(cur: &dvhub_config::LoadedConfig) -> bool {
    // Nicht an `valid`: ein kaputtes voreingestelltes Profil darf die Ersteinrichtung nicht sperren.
    !cur.exists || cur.persisted_config.get("setupCompleted") == Some(&json!(false)) || dvhub_config::load::is_config_file_broken(&cur.path)
}

/// Ändert sich eines davon, gehören die gespeicherten MQTT-Zugangsdaten nicht mehr zum Ziel (#59).
fn mqtt_target(cfg: &Value) -> [String; 3] {
    let at = |p: &str| cfg.pointer(p).and_then(Value::as_str).map(dvhub_config::js::trim).unwrap_or("").to_string();
    let manufacturer = at("/manufacturer");
    [if manufacturer.is_empty() { "victron".into() } else { manufacturer }, at("/victron/host"), at("/victron/mqtt/broker")]
}

/// `mqtt(s)://` oder `ws(s)://` mit Rechnername und Port ab 1 (Regel wie connection-setup.js).
fn is_broker_url(raw: &str) -> bool {
    // wurl ergänzt bei ws(s) das fehlende //, der Transport nicht.
    raw.contains("://")
        && !raw.chars().any(dvhub_config::js::is_js_space)
        && crate::wurl::parse(raw)
            .is_some_and(|u| matches!(u.scheme.as_str(), "mqtt" | "mqtts" | "ws" | "wss") && !u.hostname.is_empty() && u.port != "0")
}

/// `completeSetup(req, res, body)`.
pub async fn complete_setup(ctx: &Ctx, body: &Value, actor: &Value, show_token: bool) -> Response {
    // Stand lesen, zusammenführen und speichern unter der gemeinsamen Sperre (Befund V-API1).
    ctx.config.with_edit_lock(complete_setup_locked(ctx, body, actor, show_token)).await
}

async fn complete_setup_locked(ctx: &Ctx, body: &Value, actor: &Value, show_token: bool) -> Response {
    let empty = Map::new();
    let input = body.as_object().unwrap_or(&empty);
    let text = |k: &str| input.get(k).and_then(Value::as_str).map(|s| dvhub_config::js::trim(s).to_string()).unwrap_or_default();
    let choose = choose_manufacturer(&ctx.config.current());
    if !choose && ["manufacturer", "mqttBroker", "topicPrefix"].iter().any(|k| input.contains_key(*k)) {
        return json(StatusCode::FORBIDDEN, &json!({ "ok": false, "error": "first_setup_only" }));
    }
    // Issue #59: `manufacturer` ist neu und freiwillig. Ohne Angabe gilt wie bisher der eingestellte Hersteller (sonst Victron)
    // und `victronHost` ist Pflicht.
    let chosen = text("manufacturer");
    if !chosen.is_empty()
        && !config_routes::list_manufacturer_profiles(ctx).iter().any(|m| m["value"] == chosen.as_str() && m.get("error").is_none())
    {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid_manufacturer" }));
    }
    // Welche Felder ein Profil hat: wie public/connection-setup.js.
    let own_address = chosen != "dvhub-mqtt";
    let has_broker = matches!(chosen.as_str(), "bridge-mqtt" | "dvhub-mqtt");
    let has_topic = chosen == "dvhub-mqtt";
    // Schlüssel fehlt = Wert bleibt, Schlüssel leer = entfernen.
    let broker = if has_broker { text("mqttBroker") } else { String::new() };
    let topic_prefix = if has_topic { text("topicPrefix") } else { String::new() };
    if topic_prefix.contains(['#', '+', '\0']) {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid_topic_prefix" }));
    }
    if !broker.is_empty() && !is_broker_url(&broker) {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid_mqtt_broker" }));
    }
    let raw_host = if own_address { text("victronHost") } else { String::new() };
    let host_required = own_address && !(chosen == "bridge-mqtt" && !broker.is_empty());
    if (raw_host.is_empty() && host_required)
        || dvhub_config::js::utf16_len(&raw_host) > 255
        || raw_host.chars().any(dvhub_config::js::is_js_space)
        || raw_host.contains(['/', '\\', '@'])
    {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid_victron_host" }));
    }
    let loc_in = input.get("location").filter(|l| l.is_object() || l.is_array());
    let present = |v: Option<&Value>| !matches!(v, None | Some(Value::Null)) && v.and_then(Value::as_str) != Some("");
    let lat_v = loc_in.and_then(|l| l.get("latitude"));
    let lon_v = loc_in.and_then(|l| l.get("longitude"));
    let mut coords = None;
    if present(lat_v) || present(lon_v) {
        let (lat, lon) = (dvhub_config::js::to_number(lat_v), dvhub_config::js::to_number(lon_v));
        if !lat.is_finite() || !(-90.0..=90.0).contains(&lat) || !lon.is_finite() || !(-180.0..=180.0).contains(&lon) {
            return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid_location" }));
        }
        coords = Some((lat, lon));
    }
    let mut next = ctx.config.current().raw_config.clone();
    if !next.is_object() {
        next = json!({});
    }
    let Some(m) = next.as_object_mut() else {
        return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": "setup_save_failed" }));
    };
    let keep = m.get("manufacturer").and_then(Value::as_str).is_some_and(|s| !dvhub_config::js::trim(s).is_empty());
    if !chosen.is_empty() {
        m.insert("manufacturer".into(), json!(chosen));
    } else if !keep {
        m.insert("manufacturer".into(), json!("victron"));
    }
    if !m.get("victron").is_some_and(|v| v.is_object() || v.is_array()) {
        m.insert("victron".into(), json!({}));
    }
    if let Some(Value::Object(v)) = m.get_mut("victron") {
        if !raw_host.is_empty() {
            v.insert("host".into(), Value::String(raw_host));
        } else if own_address && input.contains_key("victronHost") {
            v.remove("host");
        }
        for (key, field, visible, value) in
            [("broker", "mqttBroker", has_broker, broker), ("topicPrefix", "topicPrefix", has_topic, topic_prefix)]
        {
            if !visible || !input.contains_key(field) {
                continue;
            }
            if value.is_empty() {
                if let Some(mqtt) = v.get_mut("mqtt").and_then(Value::as_object_mut) {
                    mqtt.remove(key);
                }
                continue;
            }
            let mqtt = v.entry("mqtt").or_insert_with(|| json!({}));
            if !mqtt.is_object() {
                *mqtt = json!({});
            }
            mqtt[key] = Value::String(value);
        }
    }
    if let Some((lat, lon)) = coords {
        if !m.get("forecast").is_some_and(Value::is_object) {
            m.insert("forecast".into(), json!({}));
        }
        if let Some(Value::Object(f)) = m.get_mut("forecast") {
            if !f.get("location").is_some_and(Value::is_object) {
                f.insert("location".into(), json!({}));
            }
            if let Some(Value::Object(l)) = f.get_mut("location") {
                l.insert("latitude".into(), dvhub_config::js::num(lat));
                l.insert("longitude".into(), dvhub_config::js::num(lon));
            }
        }
    }
    m.insert("setupCompleted".into(), json!(true));
    // Alte Zugangsdaten gehen nie an ein neues Ziel: jede Änderung entfernt sie, auf jedem Weg.
    if mqtt_target(&next) != mqtt_target(&ctx.config.current().raw_config)
        && let Some(mqtt) = next.pointer_mut("/victron/mqtt").and_then(Value::as_object_mut)
    {
        let dropped: Vec<String> =
            ["username", "password"].iter().filter(|k| mqtt.remove(**k).is_some()).map(|k| format!("victron.mqtt.{k}")).collect();
        if !dropped.is_empty() {
            push_actor(ctx, "config_secret_dropped_target_changed", json!({ "paths": dropped }), actor);
        }
    }
    let overwrite = input.get("confirmOverwriteBrokenConfig") == Some(&json!(true));
    let result = match config_routes::save_and_apply(ctx, next, overwrite).await {
        Ok(r) => r,
        Err(SaveFailure::Broken { body, broken_copy }) => {
            push_actor(ctx, "setup_complete_config_broken", json!({ "brokenCopy": broken_copy }), actor);
            return json(StatusCode::CONFLICT, &body);
        }
        Err(SaveFailure::Invalid(body)) => return json(StatusCode::BAD_REQUEST, &body),
        Err(SaveFailure::Other(e)) => {
            push_actor(ctx, "setup_complete_failed", json!({ "error": e }), actor);
            return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": "setup_save_failed" }));
        }
    };
    consume_bootstrap_token(ctx);
    push_actor(
        ctx,
        "setup_completed",
        json!({ "victronHost": "set", "location": coords.is_some(), "restartRequired": result.restart_required }),
        actor,
    );
    let token =
        if show_token { ctx.config.effective().get("apiToken").and_then(Value::as_str).unwrap_or("").to_string() } else { String::new() };
    json(
        StatusCode::OK,
        &json!({ "ok": true, "apiToken": token, "restartRequired": result.restart_required, "redirect": "/", "needsSetup": ctx.config.current().needs_setup }),
    )
}

fn push_actor(ctx: &Ctx, event: &str, details: Value, actor: &Value) {
    config_routes::push(ctx, event, details, actor);
}
