//! HTTP-Routen `/api/eebus/*` und `/dv/control-value` (Node `routes-api.js:5999–6044`, `:3617` @84694cce; Pfad,
//! Methode und Auth wie `schema/routes.json`).

use crate::eebus_anschluss::BUS_TARGET;
use dvhub_core::Ctx;
use dvhub_core::bus::{Command, CommandError, CommandOrigin};
use dvhub_core::http::{AuthClass, PathMatch, Request, RouteDef, actor_context, handler, json, text};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// Node `MAX_BODY_BYTES`.
const MAX_BODY_BYTES: usize = 256 * 1024;

async fn body(req: Request) -> Result<Value, axum::response::Response> {
    let bytes = axum::body::to_bytes(req.into_body(), MAX_BODY_BYTES)
        .await
        .map_err(|_| json(StatusCode::PAYLOAD_TOO_LARGE, &json!({"ok": false, "error": "body_too_large"})))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&bytes).map_err(|_| json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "invalid_json_body"})))
}

fn unavailable() -> axum::response::Response {
    json(StatusCode::SERVICE_UNAVAILABLE, &json!({"ok": false, "error": "eebus not available"}))
}

/// Befehl an den EEBUS-Dienst (Bus `eebus`); `Err(503)`, wenn er nicht läuft (Node `if (!ctx.eebus)`).
async fn call(ctx: &Ctx, name: &str, payload: Value) -> Result<Value, axum::response::Response> {
    let cmd = Command::new(name, payload, CommandOrigin::Internal("eebus-route"));
    match ctx.bus.call(BUS_TARGET, cmd, Duration::from_secs(60)).await {
        Ok(v) => Ok(v),
        Err(CommandError::NoTarget(_) | CommandError::Closed(_)) => Err(unavailable()),
        Err(e) => Err(json(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": e.to_string()}))),
    }
}

use dvhub_types::jsvalue::merge;

/// Node `String(x || '')` für Kennungen.
fn js_str(v: Option<&Value>) -> String {
    match v {
        Some(x) if dvhub_config::js::truthy(Some(x)) => dvhub_config::js::to_js_string(Some(x)),
        _ => String::new(),
    }
}

fn route(method: Method, path: &'static str, f: Arc<dyn dvhub_core::http::Handler>) -> RouteDef {
    RouteDef::new(crate::PACKAGE, method, PathMatch::Exact(path), AuthClass::LanOrToken, f)
}

/// Node `ctx.controlValue()`: `expireLeaseIfNeeded()`, dann `forcedOff ? 0 : 1`. Das Lease gehört dem Kern
/// (`scheduler`, Befehl `dv_expire_lease`, nimmt ein abgelaufenes Lease zurück wie Node). Antwortet er nicht: seine
/// Lesesicht mit monoton gemessener Frist.
pub async fn control_value(ctx: &Ctx) -> u8 {
    let cmd = Command::new("dv_expire_lease", json!({}), CommandOrigin::Internal("dv-control-value"));
    if let Ok(r) = ctx.bus.call(crate::dv_dienst::SCHEDULER, cmd, Duration::from_secs(5)).await
        && let Some(f) = r.get("body").and_then(|b| b.get("forcedOff")).and_then(Value::as_bool)
    {
        return u8::from(!f);
    }
    let v = ctx.ports.ctrl_view.get();
    u8::from(v.get("forcedOff") != Some(Value::Bool(true)) || v.dv_lease_expired())
}

/// Die Routen; die Arbeit macht der Dienst `eebus` über den Bus.
pub fn routes() -> Vec<RouteDef> {
    vec![
        route(
            Method::GET,
            "/api/eebus/status",
            handler(|_req: Request, ctx: Ctx| async move {
                match call(&ctx, "status", Value::Null).await {
                    Ok(st) => json(StatusCode::OK, &merge(json!({"ok": true}), st)),
                    Err(r) => r,
                }
            }),
        ),
        route(
            Method::POST,
            "/api/eebus/pairing",
            handler(|req: Request, ctx: Ctx| async move {
                // Node prüft `ctx.eebus` vor dem Lesen des Körpers.
                if !ctx.bus.targets().iter().any(|t| t == BUS_TARGET) {
                    return unavailable();
                }
                let b = match body(req).await {
                    Ok(b) => b,
                    Err(r) => return r,
                };
                let r = match call(&ctx, "pairing", json!({"on": b.get("on") == Some(&Value::Bool(true))})).await {
                    Ok(r) => r,
                    Err(r) => return r,
                };
                let ok = dvhub_config::js::truthy(r.get("ok"));
                let err = r.get("error").filter(|e| dvhub_config::js::truthy(Some(e))).cloned().unwrap_or(Value::Null);
                let code = if ok { StatusCode::OK } else { StatusCode::CONFLICT };
                json(code, &json!({"ok": r.get("ok") == Some(&Value::Bool(true)), "error": err, "pairing": r["pairing"]}))
            }),
        ),
        route(Method::POST, "/api/eebus/trust", trust_handler()),
        route(Method::DELETE, "/api/eebus/trust", trust_handler()),
        route(
            Method::POST,
            "/api/eebus/device-limit",
            handler(|req: Request, ctx: Ctx| async move {
                if !ctx.bus.targets().iter().any(|t| t == BUS_TARGET) {
                    return unavailable();
                }
                let actor = actor_context(&req);
                let b = match body(req).await {
                    Ok(b) => b,
                    Err(r) => return r,
                };
                let ski = js_str(b.get("ski")).to_lowercase();
                let w = match b.get("w") {
                    None | Some(Value::Null) => None,
                    Some(x) => Some(dvhub_config::js::to_number(Some(x))),
                };
                if w.is_some_and(|w| !w.is_finite() || w < 0.0) {
                    return json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "invalid_w"}));
                }
                let dur = dvhub_config::js::to_number(b.get("durationS"));
                let dur = if dur.is_finite() && dur != 0.0 { dur } else { 0.0 };
                let wv = w.map(dvhub_config::js::num);
                let p = json!({"ski": ski, "w": wv.clone().unwrap_or(Value::Null), "durationS": dvhub_config::js::num(dur)});
                let r = match call(&ctx, "device_limit", p).await {
                    Ok(r) => r,
                    Err(r) => return r,
                };
                ctx.events.push(
                    "eebus_device_limit_manual",
                    merge(json!({"ski": ski, "w": wv.unwrap_or(Value::Null)}), actor),
                    dvhub_core::Severity::Info,
                );
                let ok = dvhub_config::js::truthy(r.get("ok"));
                let err = r.get("error").filter(|e| dvhub_config::js::truthy(Some(e))).cloned().unwrap_or(Value::Null);
                json(
                    if ok { StatusCode::OK } else { StatusCode::CONFLICT },
                    &json!({"ok": r.get("ok") == Some(&Value::Bool(true)), "error": err}),
                )
            }),
        ),
        route(
            Method::GET,
            "/dv/control-value",
            handler(|_req: Request, ctx: Ctx| async move { text(StatusCode::OK, control_value(&ctx).await.to_string()) }),
        )
        .lan_group("status")
        .pro("dv-interface"),
    ]
}

/// Node `url.searchParams.get(key)`: erstes Vorkommen, `+` = Leerzeichen, `%XX` dekodiert (ungültige Folgen bleiben).
pub fn search_param(query: &str, key: &str) -> Option<String> {
    fn dec(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'+' => out.push(b' '),
                b'%' if i + 2 < b.len() => {
                    let h = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
                    match h {
                        Some(x) => {
                            out.push(x);
                            i += 2;
                        }
                        None => out.push(b'%'),
                    }
                }
                c => out.push(c),
            }
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }
    query.split('&').filter(|p| !p.is_empty()).find_map(|p| {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        (dec(k) == key).then(|| dec(v))
    })
}

fn is_ski(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Vertrauensliste ändern und speichern: `add` = Anfrage beim Anlegen, `None` = entfernen.
async fn save_trust(ctx: &Ctx, ski: &str, add: Option<&Value>) -> Result<Vec<Value>, dvhub_core::http::Response> {
    let mut next = ctx.config.current().raw_config.clone();
    if !next.is_object() {
        next = json!({});
    }
    let root = next.as_object_mut().expect("Objekt");
    let eb = root.entry("eebus").or_insert_with(|| json!({}));
    if !eb.is_object() {
        *eb = json!({});
    }
    let eb = eb.as_object_mut().expect("Objekt");
    let mut list: Vec<Value> = match eb.get("trusted") {
        Some(Value::Array(a)) => a.iter().filter(|t| js_str(t.get("ski")).to_lowercase() != ski).cloned().collect(),
        _ => Vec::new(),
    };
    if let Some(b) = add {
        let role = if b.get("role") == Some(&json!("grid")) { "grid" } else { "device" };
        if role == "grid" && list.iter().any(|t| t.get("role") == Some(&json!("grid"))) {
            return Err(json(StatusCode::CONFLICT, &json!({"ok": false, "error": "grid_peer_exists"})));
        }
        let name: String = js_str(b.get("name")).encode_utf16().take(80).collect::<Vec<u16>>().pipe(|u| String::from_utf16_lossy(&u));
        let added = dvhub_types::tz::iso_string(ctx.clock.now_ms() as f64).unwrap_or_default();
        list.push(json!({"ski": ski, "name": name, "role": role, "addedAt": added}));
    }
    eb.insert("trusted".into(), Value::Array(list.clone()));
    ctx.ports.config_writer.get().save_and_apply(ctx, next).await.map_err(|e| {
        let e = if e.is_empty() { "save_failed".to_owned() } else { e };
        json(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": e}))
    })?;
    Ok(list)
}

/// Node `/api/eebus/trust` (POST anlegen, DELETE entfernen); speichert über `ports.config_writer` (`dvhub-api`).
fn trust_handler() -> Arc<dyn dvhub_core::http::Handler> {
    handler(|req: Request, ctx: Ctx| {
        async move {
            let post = req.method() == Method::POST;
            let actor = actor_context(&req);
            let query_ski = req.uri().query().and_then(|q| search_param(q, "ski"));
            let b = if post {
                match body(req).await {
                    Ok(b) => b,
                    Err(r) => return r,
                }
            } else {
                Value::Null
            };
            let raw = if post { js_str(b.get("ski")) } else { query_ski.unwrap_or_default() };
            let ski: String = raw.to_lowercase().chars().filter(|c| !c.is_whitespace() && *c != ':').collect();
            if !is_ski(&ski) {
                return json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "invalid_ski"}));
            }
            let list = match ctx.config.with_edit_lock(save_trust(&ctx, &ski, post.then_some(&b))).await {
                Ok(list) => list,
                Err(r) => return r,
            };
            let role = if post {
                b.get("role").filter(|r| dvhub_config::js::truthy(Some(r))).cloned().unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            ctx.events.push(
                if post { "eebus_trusted" } else { "eebus_untrusted" },
                merge(json!({"ski": ski, "role": role}), actor),
                dvhub_core::Severity::Info,
            );
            // Node `await ctx.eebus?.reload?.()`.
            let _ = call(&ctx, "reload", Value::Null).await;
            json(StatusCode::OK, &json!({"ok": true, "trusted": list}))
        }
    })
}

trait Pipe: Sized {
    fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
}
impl<T> Pipe for T {}
