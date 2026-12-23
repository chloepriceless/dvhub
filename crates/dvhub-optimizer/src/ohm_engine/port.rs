//! Port `EosEngine` (`ctx.ports.eos`) über die In-Prozess-Fassung: jede Methode ist genau eine REST-Anfrage, wie Node
//! sie an EOS schickt (A5 „gleiche JSON-Grenze wie OHMRAKEL-REST“).
//!
//! Formen: `put_config({path, value})` = `PUT /v1/config/<path>`; `put_profile("battery/<name>", body)`;
//! `put_measurement({key, datetime, value})`; `import_prediction(<Provider>, body)`; `optimize` schickt
//! `req.extra` als Rumpf von `POST /v1/optimize` und gibt die Kennung der nativen Lösung zurück.

use std::sync::Arc;

use async_trait::async_trait;
use dvhub_core::Ctx;
use dvhub_core::ports::{EosEngine, EosFlavor, OptimizeRequest, PortError, PortResult, RunId};
use serde_json::{Value, json};

use super::{OhmEngine, Reply};

/// `ctx.ports.eos` mit der In-Prozess-Fassung.
pub struct EnginePort {
    pub engine: Arc<OhmEngine>,
    pub ctx: Ctx,
}

pub(super) fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn result(r: Reply) -> PortResult<Value> {
    if (200..300).contains(&r.status) {
        return Ok(r.body.unwrap_or(Value::Null));
    }
    let detail = r.body.as_ref().and_then(|b| b.get("detail")).map(|d| d.as_str().map_or_else(|| d.to_string(), str::to_string));
    if r.body.as_ref().and_then(|b| b.get("unsupported")) == Some(&Value::Bool(true)) {
        return Err(PortError::Rejected { code: "eos_unsupported".into(), message: detail });
    }
    Err(PortError::Rejected { code: format!("http_{}", r.status), message: detail })
}

impl EnginePort {
    fn call(&self, method: &str, path: &str, body: Option<Value>) -> PortResult<Value> {
        result(self.engine.handle(method, path, body, self.ctx.clock.now_ms()))
    }
}

#[async_trait]
impl EosEngine for EnginePort {
    fn flavor(&self) -> EosFlavor {
        EosFlavor::Ohmrakel
    }
    async fn version(&self) -> PortResult<Value> {
        self.call("GET", "/v1/health", None)
    }
    async fn put_config(&self, config: Value) -> PortResult<Value> {
        let path =
            config.get("path").and_then(Value::as_str).ok_or_else(|| PortError::Rejected { code: "path_missing".into(), message: None })?;
        self.call("PUT", &format!("/v1/config/{path}"), Some(config.get("value").cloned().unwrap_or(Value::Null)))
    }
    async fn get_config(&self) -> PortResult<Value> {
        self.call("GET", "/v1/config", None)
    }
    async fn put_profile(&self, id: &str, profile: Value) -> PortResult<Value> {
        self.call("PUT", &format!("/v1/profile/{id}"), Some(profile))
    }
    async fn put_measurement(&self, m: Value) -> PortResult<Value> {
        let s = |k: &str| m.get(k).map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string)).unwrap_or_default();
        self.call(
            "PUT",
            &format!("/v1/measurement/value?datetime={}&key={}&value={}", enc(&s("datetime")), enc(&s("key")), enc(&s("value"))),
            None,
        )
    }
    async fn import_prediction(&self, key: &str, data: Value) -> PortResult<Value> {
        self.call("PUT", &format!("/v1/prediction/import/{key}?force_enable=true"), Some(data))
    }
    async fn optimize(&self, req: OptimizeRequest) -> PortResult<RunId> {
        let body = if req.extra.is_null() { json!({}) } else { req.extra };
        self.call("POST", "/v1/optimize", Some(body))?;
        let native = self.call("GET", super::NATIVE_PATH, None)?;
        Ok(RunId(native.get("id").and_then(Value::as_str).unwrap_or_default().to_string()))
    }
    async fn solution(&self, _run: &RunId) -> PortResult<Value> {
        self.call("GET", "/v1/energy-management/optimization/solution", None)
    }
    async fn plan(&self, _run: &RunId) -> PortResult<Value> {
        self.call("GET", "/v1/energy-management/plan", None)
    }
}
