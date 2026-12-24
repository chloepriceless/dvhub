//! Routen `/api/pv-strings*` (Node `routes-api.js` 4922–5092 @84694cce) und der Aufbau des Dienstes
//! ([`crate::pv_strings::PvStringsService`], Node `server.js` 1868: immer da, auch ohne Ablage).

use crate::pv_strings::{
    HttpPvFetch, PortPvStore, PvStringsDeps, PvStringsService, build_mppt_pvnode_csv, build_pvnode_csv, is_mppt_module,
    normalize_fronius_host, resolve_pv_string_groups, resolve_pv_string_sources, tz_of,
};
use crate::routes::{HistoryPackage, Query};
use dvhub_config::js::{self, num, string_to_number, to_js_string, to_number, truthy, utf16_prefix, value_in};
use dvhub_core::http::{self as dh, Request, Response};
use dvhub_core::{Ctx, Severity};
use dvhub_types::jsdate::{date_parse, iso};
use http::StatusCode;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

const DAY_MS: i64 = 86_400_000;

/// Dienst aus dem Kontext: Konfig, Protokoll (`…_error` als Fehler), `ctx.http`, Ablage über `ctx.db`/Ports `dvhub-store`,
/// VRM-Site-ID über den Port `dvhub-read`, Pausen enden beim Herunterfahren.
pub fn build_pv_strings(ctx: &Ctx) -> Arc<PvStringsService> {
    let (c1, c2, c3) = (ctx.clone(), ctx.clone(), ctx.clone());
    let site_ports = ctx.ports.clone();
    let shutdown = ctx.shutdown.clone();
    PvStringsService::new(PvStringsDeps {
        cfg: Arc::new(move || c1.config.effective().to_value()),
        log: Arc::new(move |ev: &str, d: Value| {
            c2.events.push(ev, d, if ev.ends_with("_error") { Severity::Error } else { Severity::Info });
        }),
        fetch: Arc::new(HttpPvFetch(ctx.http.clone())),
        store: Arc::new(PortPvStore {
            db: ctx.db.clone().map(|db| Arc::new(crate::pg::PortDb(db)) as Arc<dyn crate::pg::Sql>),
            ports: ctx.ports.clone(),
        }),
        site: Arc::new(move || site_ports.vrm_site.get()),
        sleep: Arc::new(move |ms| {
            let s = shutdown.clone();
            Box::pin(async move {
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(ms)) => {}
                    () = s.wait() => {}
                }
            })
        }),
        now_ms: Arc::new(move || c3.clock.now_ms()),
    })
}

fn err(status: StatusCode, e: &str) -> Response {
    dh::json(status, &json!({ "ok": false, "error": e }))
}

/// `parseIsoOrNull(s)`: leer → `Ok(None)`, ungültig → `Err`, sonst ISO.
fn parse_iso_or_null(s: Option<&str>) -> Result<Option<String>, ()> {
    match s {
        None | Some("") => Ok(None),
        Some(s) => date_parse(s).map(|ms| Some(iso(ms))).ok_or(()),
    }
}

fn csv(filename: &str, body: String) -> Response {
    let mut r = dh::download(filename, "text/csv; charset=utf-8", axum::body::Body::from(body));
    r.headers_mut().insert(http::header::CACHE_CONTROL, http::HeaderValue::from_static("no-store"));
    r
}

/// Objekt mit Ganzzahl-Schlüsseln in JS-Reihenfolge (aufsteigend).
fn int_keyed(m: BTreeMap<u32, Value>) -> Value {
    Value::Object(m.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

impl HistoryPackage {
    fn range(&self, q: &Query) -> Result<(String, String), Response> {
        let bad = || err(StatusCode::BAD_REQUEST, "invalid_timestamp");
        let start = parse_iso_or_null(q.get("start")).map_err(|()| bad())?;
        let end = parse_iso_or_null(q.get("end")).map_err(|()| bad())?;
        let end = end.unwrap_or_else(|| iso(self.ctx.clock.now_ms()));
        let start = start.unwrap_or_else(|| iso(date_parse(&end).unwrap_or(0) - 730 * DAY_MS));
        Ok((start, end))
    }

    /// `GET /api/pv-strings`: Übersicht (Abdeckung wird ggf. noch gezählt).
    pub(crate) async fn pv_overview(self: Arc<Self>, _req: Request) -> Response {
        match self.pv_strings.overview(14, false).await {
            Ok(Value::Object(m)) => {
                let mut o = Map::new();
                o.insert("ok".into(), json!(true));
                o.extend(m);
                dh::json(StatusCode::OK, &Value::Object(o))
            }
            Ok(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "overview"),
            Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, &e),
        }
    }

    /// `GET /api/pv-strings/discover`.
    pub(crate) async fn pv_discover(self: Arc<Self>, _req: Request) -> Response {
        match self.pv_strings.discover().await {
            Ok(r) => dh::json(if r["ok"] == json!(true) { StatusCode::OK } else { StatusCode::BAD_GATEWAY }, &r),
            Err(e) => err(StatusCode::BAD_GATEWAY, &e),
        }
    }

    /// `GET /api/pv-strings/discover-fronius?host=`.
    pub(crate) async fn pv_discover_fronius(self: Arc<Self>, req: Request) -> Response {
        let q = Query::of(&req);
        let Some(host) = normalize_fronius_host(q.get("host").map(|h| json!(h)).as_ref()) else {
            return err(
                StatusCode::BAD_REQUEST,
                "host: IP oder Hostname im Heimnetz (z.B. 192.168.x.x, symo.local), ohne http:// und Pfad",
            );
        };
        let r = self.pv_strings.discover_fronius(&host).await;
        dh::json(if r["ok"] == json!(true) { StatusCode::OK } else { StatusCode::BAD_GATEWAY }, &r)
    }

    /// `POST /api/pv-strings`: Einstellungen prüfen und speichern (`pvStrings`).
    pub(crate) async fn pv_save(self: Arc<Self>, req: Request) -> Response {
        let ac = dh::actor_context(&req);
        let Ok((_, body)) = dh::read_json_body(req).await else { return err(StatusCode::BAD_REQUEST, "invalid json") };
        if !body.is_object() && !body.is_array() {
            return err(StatusCode::BAD_REQUEST, "object required");
        }
        // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
        self.ctx.config.clone().with_edit_lock(async {
        let mut next = self.ctx.config.current().raw_config.clone();
        if !next.is_object() {
            next = json!({});
        }
        let mut ps = next.get("pvStrings").filter(|p| p.is_object()).cloned().unwrap_or_else(|| json!({}));
        let has = |k: &str| value_in(&body, k);
        if has("enabled") {
            ps["enabled"] = json!(body.get("enabled") == Some(&Value::Bool(true)));
        }
        if has("backfillDays") {
            let v = to_number(body.get("backfillDays"));
            if !(v.is_finite() && v.fract() == 0.0 && (1.0..=730.0).contains(&v)) {
                return err(StatusCode::BAD_REQUEST, "backfillDays must be 1..730");
            }
            ps["backfillDays"] = num(v);
        }
        if has("sources") {
            let Some(list) = body.get("sources").and_then(Value::as_array).filter(|l| l.len() <= 32) else {
                return err(StatusCode::BAD_REQUEST, "sources must be a list (max 32)");
            };
            let cleaned: Vec<Value> = resolve_pv_string_sources(&json!({ "pvStrings": { "sources": list } }))
                .into_iter()
                .map(|s| {
                    let mut o = match s.kind {
                        crate::pv_strings::Kind::Fronius => {
                            json!({ "id": s.id, "label": s.label, "kind": s.kind_str(), "host": s.host, "mppt": num(s.mppt) })
                        }
                        _ => json!({ "id": s.id, "label": s.label, "kind": s.kind_str(), "instance": num(s.instance), "tracker": num(s.tracker) }),
                    };
                    if let Some(k) = s.kwp {
                        o["kwp"] = num(k);
                    }
                    o
                })
                .collect();
            if cleaned.len() != list.len() {
                return err(
                    StatusCode::BAD_REQUEST,
                    "invalid source (id a-z0-9_-, ids unique; victron_vrm_tracker: instance/tracker >= 0; fronius_mppt: host + mppt 1..4)",
                );
            }
            ps["sources"] = json!(cleaned);
        }
        if has("groups") {
            let Some(list) = body.get("groups").and_then(Value::as_array).filter(|l| l.len() <= 16) else {
                return err(StatusCode::BAD_REQUEST, "groups must be a list (max 16)");
            };
            let sources =
                resolve_pv_string_sources(&json!({ "pvStrings": { "sources": ps.get("sources").cloned().unwrap_or(Value::Null) } }));
            let cleaned: Vec<Value> = resolve_pv_string_groups(&json!({ "pvStrings": { "groups": list } }), &sources)
                .into_iter()
                .map(|g| json!({ "id": g.id, "label": g.label, "members": g.members }))
                .collect();
            if cleaned.len() != list.len() {
                return err(StatusCode::BAD_REQUEST, "invalid group (id a-z0-9_-, not a string id, >= 2 existing members)");
            }
            ps["groups"] = json!(cleaned);
        }
        if has("mppt") {
            let m = body.get("mppt").filter(|m| truthy(Some(m)) && (m.is_object() || m.is_array())).cloned().unwrap_or_else(|| json!({}));
            let sub = |k: &str| m.get(k).filter(|v| truthy(Some(v)) && (v.is_object() || v.is_array())).cloned();
            let pairs = |v: Option<Value>| -> Vec<(String, Value)> {
                match v {
                    Some(Value::Object(o)) => js::js_key_order(&o).into_iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                    Some(Value::Array(a)) => a.into_iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect(),
                    _ => Vec::new(),
                }
            };
            let mut labels: BTreeMap<u32, Value> = BTreeMap::new();
            let mut kwp: BTreeMap<u32, Value> = BTreeMap::new();
            for (k, v) in pairs(sub("labels")) {
                let n = string_to_number(&k);
                if !is_mppt_module(n) {
                    continue;
                }
                let s = if v.is_null() { String::new() } else { to_js_string(Some(&v)) };
                let label = utf16_prefix(js::trim(&s), 80);
                if !label.is_empty() {
                    labels.insert(n as u32, json!(label));
                }
            }
            for (k, v) in pairs(sub("kwp")) {
                let n = string_to_number(&k);
                if !is_mppt_module(n) {
                    continue;
                }
                let val = to_number(Some(&v));
                if val.is_finite() && val > 0.0 {
                    kwp.insert(n as u32, num(val));
                }
            }
            ps["mppt"] = json!({ "labels": int_keyed(labels), "kwp": int_keyed(kwp) });
        }
        next["pvStrings"] = ps.clone();
        if self.ctx.ports.config_writer.get().save_and_apply(&self.ctx, next).await.is_err() {
            return err(StatusCode::INTERNAL_SERVER_ERROR, "save failed");
        }
        let len = |k: &str| ps.get(k).and_then(Value::as_array).map_or(0, Vec::len);
        let details =
            json!({ "enabled": ps.get("enabled") == Some(&Value::Bool(true)), "sources": len("sources"), "groups": len("groups") });
        dh::push_log(&self.ctx, "pv_strings_config_saved", details, Some(&ac), Some(Severity::Info));
        dh::json(StatusCode::OK, &json!({ "ok": true, "pvStrings": ps }))
        })
        .await
    }

    /// `POST /api/pv-strings/backfill`: Nachladen im Hintergrund (202), 409 wenn es schon läuft.
    pub(crate) async fn pv_backfill(self: Arc<Self>, req: Request) -> Response {
        let body = dh::read_json_body(req).await.ok().map(|(_, b)| b).filter(|b| truthy(Some(b))).unwrap_or_else(|| json!({}));
        let days = js::prop(Some(&body), "days").cloned();
        let Some(total) = self.pv_strings.begin_backfill(days.as_ref()) else {
            return err(StatusCode::CONFLICT, "laeuft bereits");
        };
        let svc = self.pv_strings.clone();
        tokio::spawn(async move {
            svc.run_backfill(total).await;
        });
        dh::json(StatusCode::ACCEPTED, &json!({ "ok": true, "started": true }))
    }

    /// `GET /api/pv-strings/export.csv?id=&start=&end=`: pvnode-CSV eines Strings oder einer Gruppe.
    pub(crate) async fn pv_export(self: Arc<Self>, req: Request) -> Response {
        let q = Query::of(&req);
        let id = q.get("id").unwrap_or("").to_string();
        let (start, end) = match self.range(&q) {
            Ok(r) => r,
            Err(r) => return r,
        };
        match self.pv_strings.read_series(&id, &start, &end).await {
            Ok(None) => err(StatusCode::NOT_FOUND, "unknown string id"),
            Ok(Some((source, rows))) => {
                let tz = tz_of(&self.ctx.config.effective());
                let r: Vec<(Option<i64>, f64)> = rows
                    .iter()
                    .map(|r| {
                        (
                            r.get("ts").and_then(Value::as_str).and_then(date_parse).map(|ms| ms - ms.rem_euclid(1000)),
                            to_number(r.get("value")),
                        )
                    })
                    .collect();
                csv(&format!("pvnode-{}.csv", source.id), build_pvnode_csv(&r, &tz))
            }
            Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, &e),
        }
    }

    /// `GET /api/pv-strings/mppt`: Übersicht je MPPT-String mit Live-Leistung aus dem Poller.
    pub(crate) async fn pv_mppt(self: Arc<Self>, _req: Request) -> Response {
        let victron = self.ctx.state.get(dvhub_core::Slice::Victron);
        let live: Vec<Value> = victron.get("mppt").and_then(Value::as_array).cloned().unwrap_or_default();
        let n_of = |m: &Value| to_number(js::prop(Some(m), "n"));
        let active: Vec<f64> = live.iter().map(n_of).filter(|n| is_mppt_module(*n)).collect();
        match self.pv_strings.mppt_overview(&active, 90).await {
            Ok(list) => {
                let sources: Vec<Value> = list
                    .into_iter()
                    .map(|mut s| {
                        let n = to_number(s.get("n"));
                        let lv = live.iter().rev().find(|m| n_of(m) == n);
                        let w = lv.map(|m| to_number(js::prop(Some(m), "w")));
                        s["liveW"] = match w {
                            Some(w) if w.is_finite() => num(w),
                            _ => Value::Null,
                        };
                        let v = lv.and_then(|m| js::prop(Some(m), "v")).filter(|v| !v.is_null());
                        s["liveV"] = v.map_or(Value::Null, |v| num(to_number(Some(v))));
                        s
                    })
                    .collect();
                dh::json(StatusCode::OK, &json!({ "ok": true, "enabled": !active.is_empty(), "sources": sources }))
            }
            Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, &e),
        }
    }

    /// `GET /api/pv-strings/mppt-export.csv?n=&start=&end=`: pvnode-CSV einer MPPT-Reihe (Bearer-pflichtig).
    pub(crate) async fn pv_mppt_export(self: Arc<Self>, req: Request) -> Response {
        let q = Query::of(&req);
        let n = q.get("n").map_or(0.0, string_to_number);
        if !is_mppt_module(n) {
            return err(StatusCode::BAD_REQUEST, "n: MPPT-Modulnummer 1..999");
        }
        let (start, end) = match self.range(&q) {
            Ok(r) => r,
            Err(r) => return r,
        };
        match self.pv_strings.read_mppt_series(n, &start, &end).await {
            Ok(None) => err(StatusCode::BAD_REQUEST, "n: MPPT-Modulnummer 1..999"),
            Ok(Some(rows)) => {
                let tz = tz_of(&self.ctx.config.effective());
                csv(&format!("pvnode-mppt-{}.csv", js::number_to_string(n)), build_mppt_pvnode_csv(&rows, &tz))
            }
            Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, &e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeitangaben_wie_parse_iso_or_null() {
        assert_eq!(parse_iso_or_null(None), Ok(None));
        assert_eq!(parse_iso_or_null(Some("")), Ok(None));
        assert_eq!(parse_iso_or_null(Some("x")), Err(()));
        assert_eq!(parse_iso_or_null(Some("2026-12-01T10:00:00+01:00")), Ok(Some("2026-12-01T09:00:00.000Z".into())));
    }
}
