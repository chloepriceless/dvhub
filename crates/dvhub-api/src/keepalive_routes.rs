//! `/api/keepalive/modbus` und `/api/keepalive/pulse` (Node `routes-api.js` `keepaliveModbusPayload`,
//! `keepalivePulsePayload` @84694cce) – Besitz `dvhub-api`. `modbusLastQuery` schreibt `dvhub-iface` in die Scheibe `keepalive`.

use crate::server_utils::json;
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use dvhub_core::state::Slice;
use http::{Method, StatusCode};
use serde_json::{Value, json};

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    vec![
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/keepalive/modbus"), AuthClass::LanOrToken, handler(modbus))
            .lan_group("status"),
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/keepalive/pulse"), AuthClass::LanOrToken, handler(pulse))
            .lan_group("status"),
    ]
}

/// Node `keepaliveModbusPayload()`.
pub fn modbus_payload(keepalive: &Value, now_ms: i64) -> Value {
    let last = keepalive.get("modbusLastQuery").cloned().unwrap_or(Value::Null);
    json!({ "ok": dvhub_config::js::truthy(Some(&last)), "lastQuery": last, "now": now_ms })
}

/// Node `keepalivePulsePayload()`: Periode auf ≥ 1 s geklemmt, 60 s als Rückfall.
pub fn pulse_payload(cfg: &Value, now_ms: i64) -> Value {
    let raw = dvhub_config::js::to_number(cfg.get("keepalivePulseSec"));
    let period = if raw.is_finite() && raw != 0.0 { raw } else { 60.0 }.max(1.0);
    let slot = (now_ms as f64 / (period * 1000.0)).floor();
    let mut v = json!({ "ok": true, "periodSec": dvhub_config::js::num(period), "pulseSlot": dvhub_config::js::num(slot), "pulseTimestamp": dvhub_config::js::num(slot * period * 1000.0), "now": now_ms });
    dvhub_config::js::normalize_numbers(&mut v);
    v
}

async fn modbus(_req: Request, ctx: Ctx) -> Response {
    json(StatusCode::OK, &modbus_payload(&ctx.state.get(Slice::Keepalive), ctx.clock.now_ms()))
}

async fn pulse(_req: Request, ctx: Ctx) -> Response {
    json(StatusCode::OK, &pulse_payload(&ctx.config.current().effective_config, ctx.clock.now_ms()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puls_wie_node() {
        assert_eq!(
            pulse_payload(&json!({"keepalivePulseSec": 30}), 95_000),
            json!({"ok": true, "periodSec": 30, "pulseSlot": 3, "pulseTimestamp": 90000, "now": 95000})
        );
        assert_eq!(pulse_payload(&json!({"keepalivePulseSec": 0}), 95_000)["periodSec"], 60);
        assert_eq!(pulse_payload(&json!({"keepalivePulseSec": 0.2}), 2_500)["periodSec"], 1);
        assert_eq!(pulse_payload(&json!({"keepalivePulseSec": "x"}), 95_000)["periodSec"], 60);
        assert_eq!(modbus_payload(&json!({"modbusLastQuery": null}), 5), json!({"ok": false, "lastQuery": null, "now": 5}));
    }
}
