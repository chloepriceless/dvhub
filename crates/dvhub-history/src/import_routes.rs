//! Import-Routen (Node `routes-api.js` 8904–9070: `POST /api/history/import`, `/api/history/backfill/vrm`,
//! `/api/history/backfill/prices`), `historyApi.postPriceBackfill` (`history-runtime.js` 3544) und die Betriebs-Seite des
//! Import-Verwalters: Ablage über PostgreSQL (`telemetry-store-pg.js` `writeImportJob`, `listImportJobRanges`,
//! `listMissingPriceBuckets`) und den Preis-Port, Abrufe über `ctx.http`.

use crate::history_import::{
    FetchFailure, FetchReply, HistoryImportManager, ImportDeps, ImportError, ImportFetch, ImportStore, MISSING_PRICE_SERIES, RunOpts,
};
use crate::jsv::truthy;
use crate::routes::HistoryPackage;
use async_trait::async_trait;
use dvhub_core::http::{self as dh, Request, Response};
use dvhub_core::ports::{Db, PriceStore};
use dvhub_core::{Ctx, Severity};
use http::StatusCode;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// Ablage des Imports an PostgreSQL (Proben und Grenzen über den Preis-Port `ctx.ports.price_store`).
pub struct PgImportStore {
    pub db: Db,
    pub prices: Arc<dyn Fn() -> Arc<dyn PriceStore> + Send + Sync>,
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
}

fn s_err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// `isoTimestamp(x)` für Zeilen aus der Datenbank (`Date` → ISO).
fn row_iso(v: Option<&Value>) -> Value {
    match v.filter(|v| truthy(Some(v))) {
        Some(x) => crate::history_import::date_ms(x).map_or(Value::Null, |ms| json!(crate::jsv::iso(ms as i64))),
        None => Value::Null,
    }
}

#[async_trait]
impl ImportStore for PgImportStore {
    async fn write_samples(&self, rows: Vec<Value>) -> Result<(), String> {
        (self.prices)().write_samples(rows).await.map_err(s_err)
    }

    /// Node `writeImportJob(job)`.
    async fn write_import_job(&self, job: Value) -> Result<i64, String> {
        let now = json!(crate::jsv::iso((self.now_ms)()));
        let g = |k: &str| job.get(k).cloned().unwrap_or(Value::Null);
        let status = job.get("status").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!("completed"));
        let meta = job.get("meta").filter(|m| !m.is_null()).map_or(Value::Null, |m| json!(dvhub_config::js::stringify(Some(m))));
        let rows = crate::store::unnamed_query(
            &self.db,
            "
      INSERT INTO import_jobs (job_type, started_at, finished_at, status, requested_from, requested_to, imported_rows, source_account, meta_json)
      VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::text::json)
      RETURNING id
    ",
            &[
                g("jobType"),
                now.clone(),
                now,
                status,
                g("requestedFrom"),
                g("requestedTo"),
                crate::jsv::jn(crate::jsv::num0(job.get("importedRows"))),
                g("sourceAccount"),
                meta,
            ],
        )
        .await
        .map_err(s_err)?;
        Ok(rows.first().map_or(0.0, |r| crate::jsv::number(r.get("id"))) as i64)
    }

    /// Node `listImportJobRanges({...})`.
    async fn list_import_job_ranges(
        &self,
        job_types: &[&str],
        statuses: &[&str],
        source_account: Option<String>,
        from: Option<String>,
        to: Option<String>,
    ) -> Result<Vec<Value>, String> {
        let mut clauses = vec!["requested_from IS NOT NULL".to_string(), "requested_to IS NOT NULL".to_string()];
        let mut params: Vec<Value> = Vec::new();
        for (vals, col) in [(job_types, "job_type"), (statuses, "status")] {
            let v: Vec<&str> = vals.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
            if v.is_empty() {
                continue;
            }
            let ph: Vec<String> = (0..v.len()).map(|i| format!("${}", params.len() + i + 1)).collect();
            clauses.push(format!("{col} IN ({})", ph.join(", ")));
            params.extend(v.iter().map(|s| json!(s)));
        }
        // `requested_from`/`_to` sind TEXT mit ISO-Zeiten. node-pg schickt die Grenze untypisiert (Text, Textvergleich);
        // typisierte Parameter schicken ISO-Zeiten als TIMESTAMPTZ, `text > timestamptz` gibt es nicht. Darum beide
        // Seiten als Zeitpunkt vergleichen (ISO-Texte sind gleichförmig, der Vergleich ändert die Reihenfolge nicht).
        for (clause, cast, v) in [
            ("source_account =", "", source_account),
            ("requested_to::timestamptz >", "::timestamptz", from),
            ("requested_from::timestamptz <", "::timestamptz", to),
        ] {
            if let Some(v) = v.filter(|s| !s.is_empty()) {
                clauses.push(format!("{clause} ${}{cast}", params.len() + 1));
                params.push(json!(v));
            }
        }
        let sql = format!(
            "
      SELECT job_type, status,
             to_char(requested_from::timestamptz AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS requested_from,
             to_char(requested_to::timestamptz AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS requested_to,
             imported_rows, source_account, meta_json
      FROM import_jobs WHERE {}
      ORDER BY import_jobs.requested_from::timestamptz ASC, import_jobs.requested_to::timestamptz ASC
    ",
            clauses.join(" AND ")
        );
        let rows = crate::store::unnamed_query(&self.db, &sql, &params).await.map_err(s_err)?;
        Ok(rows
            .iter()
            .map(|r| {
                json!({
                    "jobType": r.get("job_type").cloned().unwrap_or(Value::Null),
                    "status": r.get("status").cloned().unwrap_or(Value::Null),
                    "requestedFrom": row_iso(r.get("requested_from")),
                    "requestedTo": row_iso(r.get("requested_to")),
                    "importedRows": crate::jsv::jn(crate::jsv::num0(r.get("imported_rows"))),
                    "sourceAccount": r.get("source_account").filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null),
                })
            })
            .collect())
    }

    async fn telemetry_bounds(&self) -> Result<Value, String> {
        (self.prices)().telemetry_bounds().await.map_err(s_err)
    }

    /// Node `listMissingPriceBuckets({start, end})` (Vorgabe-Reihen).
    async fn list_missing_price_buckets(&self, start: &str, end: &str) -> Result<Vec<String>, String> {
        let range = |col: &str| format!("($2::timestamptz IS NULL OR {col} >= $2) AND ($3::timestamptz IS NULL OR {col} < $3)");
        let expansion = crate::aggregator::cards_c::hourly_price_expansion_cte_sql(
            "price_ct_kwh",
            "($2::timestamptz IS NULL OR ts_utc >= $2::timestamptz - interval '1 hour') AND ($3::timestamptz IS NULL OR ts_utc < $3::timestamptz + interval '1 hour')",
        );
        let origin = "TIMESTAMPTZ '2000-01-01 00:00:00+00'";
        let sql = format!(
            "
      WITH measured AS (
        SELECT DISTINCT date_bin('900 seconds', ts_utc, {origin}) AS b
          FROM timeseries_samples WHERE series_key = ANY($1::text[]) AND {}
        UNION
        SELECT DISTINCT date_bin('900 seconds', slot_start_utc, {origin})
          FROM energy_slots_15m WHERE series_key = ANY($1::text[]) AND {}
      ), {expansion}, priced AS (
        -- Stundenpreise (vor 10/2025) decken auch :15/:30/:45 ihrer Stunde.
        SELECT DISTINCT date_bin('900 seconds', ts, {origin}) AS b FROM price_expanded
      )
      SELECT m.b FROM measured m LEFT JOIN priced p ON p.b = m.b WHERE p.b IS NULL ORDER BY m.b",
            range("ts_utc"),
            range("slot_start_utc")
        );
        let params = [json!(MISSING_PRICE_SERIES), json!(start), json!(end)];
        let rows = crate::store::unnamed_query(&self.db, &sql, &params).await.map_err(s_err)?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                let ms = crate::history_import::date_ms(r.get("b")?)?;
                Some(crate::jsv::iso(((ms / 900_000.0).floor() * 900_000.0) as i64))
            })
            .collect())
    }
}

/// Abrufe über `ctx.http` (Internet-Weg mit Adressprüfung; Node `globalThis.fetch` bzw. `outboundFetch`).
pub struct HttpImportFetch(pub dvhub_core::OutboundHttp);

fn io_code(e: &(dyn std::error::Error + 'static)) -> Option<String> {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(c) = cur {
        if let Some(io) = c.downcast_ref::<std::io::Error>() {
            use std::io::ErrorKind as K;
            return Some(
                match io.kind() {
                    K::ConnectionRefused => "ECONNREFUSED",
                    K::ConnectionReset => "ECONNRESET",
                    K::TimedOut => "ETIMEDOUT",
                    K::NotFound => "ENOTFOUND",
                    _ => return None,
                }
                .into(),
            );
        }
        cur = c.source();
    }
    None
}

#[async_trait]
impl ImportFetch for HttpImportFetch {
    async fn get(
        &self,
        url: &str,
        headers: &[(&str, String)],
        timeout_ms: Option<u64>,
        _checked: bool,
    ) -> Result<FetchReply, FetchFailure> {
        let mut rb =
            self.0.internet(http::Method::GET, url).map_err(|e| FetchFailure { code: None, timeout: false, message: e.to_string() })?;
        for (k, v) in headers {
            rb = rb.header(*k, v.as_str());
        }
        if let Some(t) = timeout_ms {
            rb = rb.timeout(Duration::from_millis(t));
        }
        let fail = |text: String, timeout: bool| FetchFailure {
            code: None,
            timeout,
            message: if timeout { "The operation was aborted due to timeout".into() } else { format!("fetch failed: {text}") },
        };
        let res = rb
            .send()
            .await
            .map_err(|e| FetchFailure { code: io_code(&e), ..fail(dvhub_core::outbound::error_text(&e), e.is_timeout()) })?;
        let status = res.status().as_u16();
        let text = res
            .text()
            .await
            .map_err(|e| FetchFailure { code: io_code(&e), ..fail(dvhub_core::outbound::error_text(&e), e.is_timeout()) })?;
        Ok(FetchReply { status, text })
    }
}

/// Import-Verwalter aus dem Kontext (Node `server.js` 2837: nur mit Ablage).
pub fn build_manager(ctx: &Ctx) -> Option<Arc<HistoryImportManager>> {
    let db = ctx.db.clone()?;
    let (c1, c2, c3, c4, c5) = (ctx.clone(), ctx.clone(), ctx.clone(), ctx.clone(), ctx.clone());
    let ports = ctx.ports.clone();
    let site_ports = ctx.ports.clone();
    let store = PgImportStore { db, prices: Arc::new(move || ports.price_store.get()), now_ms: Arc::new(move || c1.clock.now_ms()) };
    let sub = |c: &Ctx, k: &str| c.config.effective().get(k).filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| json!({}));
    Some(HistoryImportManager::new(ImportDeps {
        store: Arc::new(store),
        fetch: Arc::new(HttpImportFetch(ctx.http.clone())),
        site: Arc::new(move || site_ports.vrm_site.get()),
        telemetry_cfg: Arc::new(move || sub(&c2, "telemetry")),
        epex_cfg: Arc::new(move || sub(&c3, "epex")),
        now_ms: Arc::new(move || c4.clock.now_ms()),
        wait: Arc::new(|ms| Box::pin(tokio::time::sleep(Duration::from_millis(ms)))),
        log: Arc::new(move |ev, d, sev| c5.events.push(ev, d, sev)),
        schedule: {
            let shutdown = ctx.shutdown.clone();
            Arc::new(move |ms, fut| {
                let s = shutdown.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_millis(ms)) => fut.await,
                        () = s.wait() => {}
                    }
                });
            })
        },
    }))
}

// ── Anfrage-Hilfen (wie `dvhub-api::server_utils`) ──────────────────────────────────────────────────

/// `readJsonBody(req, res)` über `dvhub_core::http::read_json_body` (leer → `{}`, kaputt → 400, über 256 KB → 413).
/// `null` als Körper: Node antwortet gar nicht (readJsonBody → null) – hier weiter 400 (Abweichung 15); der Kern liefert
/// dafür `Ok(Null)`.
async fn read_json_body(req: Request) -> Result<(http::request::Parts, Value), Response> {
    match dh::read_json_body(req).await? {
        (_, Value::Null) => Err(dh::json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid_json_body" }))),
        ok => Ok(ok),
    }
}

/// Anfrage-Kopf für das Protokoll: `x-actor`, Absender-IP, `actorContext`.
struct Audit {
    actor: Value,
    actor_ip: String,
    ctx_actor: Option<dvhub_core::Actor>,
    path: String,
    method: String,
}

impl Audit {
    fn of(req: &Request, cfg: &Value) -> Self {
        let ac = dh::actor_context(req);
        let raw = ac["actor_ip"].as_str().unwrap_or("").to_string();
        let actor = req.headers().get("x-actor").and_then(|v| v.to_str().ok()).filter(|s| !s.is_empty()).unwrap_or("admin");
        let ctx_actor = dh::actor_from_json(&ac);
        Self {
            actor: json!(actor),
            actor_ip: dh::derive_client_ip(&raw, req.headers(), cfg),
            ctx_actor,
            path: req.uri().path_and_query().map_or_else(|| req.uri().path().to_string(), |p| p.as_str().to_string()),
            method: req.method().as_str().to_string(),
        }
    }
    fn log(&self, ctx: &Ctx, ev: &str, d: Value, sev: Severity) {
        match &self.ctx_actor {
            Some(a) => ctx.events.push_by(ev, d, sev, a.clone()),
            None => ctx.events.push(ev, d, sev),
        }
    }
}

fn nn(v: Option<&Value>) -> Value {
    v.filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null)
}

/// `a ?? b ?? null`.
fn coalesce(body: &Value, a: &str, b: &str) -> Value {
    body.get(a).filter(|v| !v.is_null()).or_else(|| body.get(b).filter(|v| !v.is_null())).cloned().unwrap_or(Value::Null)
}

/// `Number(x ?? y ?? 0)`.
fn num_of(r: &Value, a: &str, b: &str) -> Value {
    let v = r.get(a).filter(|v| !v.is_null()).or_else(|| r.get(b).filter(|v| !v.is_null()));
    crate::jsv::jn(v.map_or(0.0, |v| crate::jsv::number(Some(v))))
}

/// `isIsoTimestamp(value)` aus `runtime-commands.js`.
fn is_iso_timestamp(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) if !s.is_empty() => dvhub_types::jsdate::date_parse(s).is_some(),
        _ => false,
    }
}

fn result_status(r: &Value) -> StatusCode {
    if r.get("ok") == Some(&json!(true)) { StatusCode::OK } else { StatusCode::BAD_REQUEST }
}

fn now_ms(ctx: &Ctx) -> i64 {
    ctx.clock.now_ms()
}

impl HistoryPackage {
    /// `POST /api/history/import`.
    pub(crate) async fn import_post(self: Arc<Self>, req: Request) -> Response {
        let Some(m) = self.import.clone() else { return crate::routes::disabled() };
        let cfg = self.ctx.config.effective().clone();
        let audit = Audit::of(&req, &cfg);
        let body = match read_json_body(req).await {
            Ok((_, b)) => b,
            Err(r) => return r,
        };
        let started = now_ms(&self.ctx);
        let source_v = body
            .get("provider")
            .filter(|v| truthy(Some(v)))
            .or_else(|| cfg.pointer("/telemetry/historyImport/provider").filter(|v| truthy(Some(v))))
            .cloned()
            .unwrap_or(json!("vrm"));
        let source = dvhub_config::js::to_js_string(Some(&source_v));
        let range = json!({ "from": coalesce(&body, "requestedFrom", "start"), "to": coalesce(&body, "requestedTo", "end") });
        let failed = |e: ImportError, ctx: &Ctx, audit: &Audit| {
            audit.log(
                ctx,
                "history_import_finished",
                json!({ "actor": audit.actor, "rowsWritten": null, "durationMs": now_ms(ctx) - started, "status": "error", "errorMessage": e.message }),
                Severity::Error,
            );
            dh::json(StatusCode::BAD_GATEWAY, &json!({ "ok": false, "error": format!("Historien-Import fehlgeschlagen: {}", e.message) }))
        };
        let result = if body.get("mode") == Some(&json!("backfill")) {
            audit.log(
                &self.ctx,
                "history_import_started",
                json!({ "actor": audit.actor, "actorIp": audit.actor_ip, "range": range, "source": source }),
                Severity::Info,
            );
            match m.backfill_history_from_configured_source(false, RunOpts::default()).await {
                Ok(r) => r,
                Err(e) => return failed(e, &self.ctx, &audit),
            }
        } else {
            // assertValidRuntimeCommand('history_import', …): Fehler → 400 über den Fehler-Pfad des Servers.
            let err = if source.trim().is_empty() {
                Some("history_import provider is required")
            } else if !is_iso_timestamp(&range["from"]) || !is_iso_timestamp(&range["to"]) {
                Some("history_import requestedFrom/requestedTo must be valid ISO timestamps")
            } else {
                None
            };
            if let Some(e) = err {
                self.ctx.events.push(
                    "route_dispatch_error",
                    json!({ "path": audit.path, "method": audit.method, "error": e, "statusCode": 400 }),
                    Severity::Error,
                );
                return dh::json(StatusCode::BAD_REQUEST, &json!({ "error": e }));
            }
            audit.log(
                &self.ctx,
                "history_import_started",
                json!({ "actor": audit.actor, "actorIp": audit.actor_ip, "range": range, "source": source }),
                Severity::Info,
            );
            let rows = body.get("rows").and_then(Value::as_array).filter(|a| !a.is_empty());
            let r = match rows {
                Some(rows) => {
                    m.import_samples(
                        &source,
                        rows,
                        nn(body.get("requestedFrom")),
                        nn(body.get("requestedTo")),
                        nn(body.get("sourceAccount")),
                    )
                    .await
                }
                None => {
                    let interval = body.get("interval").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!("15mins"));
                    let start = coalesce_undef(&body, "requestedFrom", "start");
                    let end = coalesce_undef(&body, "requestedTo", "end");
                    m.import_from_configured_source(&start, &end, &interval).await
                }
            };
            match r {
                Ok(r) => r,
                Err(e) => return failed(e, &self.ctx, &audit),
            }
        };
        let ok = result.get("ok") == Some(&json!(true));
        audit.log(
            &self.ctx,
            "history_import_finished",
            json!({
                "actor": audit.actor,
                "rowsWritten": num_of(&result, "importedRows", "rowsWritten"),
                "durationMs": now_ms(&self.ctx) - started,
                "status": if ok { "ok" } else { "error" },
                "errorMessage": result.get("error").filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null),
            }),
            if ok { Severity::Info } else { Severity::Error },
        );
        self.publish_import_status();
        dh::json(result_status(&result), &result)
    }

    /// `POST /api/history/backfill/vrm`.
    pub(crate) async fn backfill_vrm(self: Arc<Self>, req: Request) -> Response {
        let Some(m) = self.import.clone() else { return crate::routes::disabled() };
        let cfg = self.ctx.config.effective().clone();
        let audit = Audit::of(&req, &cfg);
        let body = match read_json_body(req).await {
            Ok((_, b)) => b,
            Err(r) => return r,
        };
        let full = body.get("mode") == Some(&json!("full"));
        let started = now_ms(&self.ctx);
        audit.log(
            &self.ctx,
            "backfill_started",
            json!({
                "kind": "vrm", "actor": audit.actor, "actorIp": audit.actor_ip,
                "range": { "from": coalesce(&body, "requestedFrom", "start"), "to": coalesce(&body, "requestedTo", "end") },
            }),
            Severity::Info,
        );
        let result = match m.backfill_history_from_configured_source(full, RunOpts::default()).await {
            Ok(r) => r,
            Err(e) => {
                audit.log(
                    &self.ctx,
                    "backfill_finished",
                    json!({ "kind": "vrm", "status": "error", "error": e.message, "durationMs": now_ms(&self.ctx) - started }),
                    Severity::Warn,
                );
                return dh::json(
                    StatusCode::BAD_GATEWAY,
                    &json!({ "ok": false, "error": format!("VRM-Nachimport fehlgeschlagen: {}", e.message) }),
                );
            }
        };
        let ok = result.get("ok") == Some(&json!(true));
        audit.log(
            &self.ctx,
            "backfill_finished",
            json!({
                "kind": "vrm",
                "daysDone": num_of(&result, "daysDone", "daysDone"),
                "slotsWritten": num_of(&result, "importedRows", "slotsWritten"),
                "status": if ok { "ok" } else { "error" },
                "durationMs": now_ms(&self.ctx) - started,
            }),
            if ok { Severity::Info } else { Severity::Warn },
        );
        self.publish_import_status();
        dh::json(result_status(&result), &result)
    }

    /// `POST /api/admin/backfill` (Node `routes-api.js` 9504): PV-Prognose-Nachimport über den Port
    /// `ctx.ports.pvnode_backfill` (`dvhub-forecast`), `{from, to}` als `YYYY-MM-DD`, Lauf im Hintergrund (202), 409 wenn er läuft.
    pub(crate) async fn admin_backfill(self: Arc<Self>, req: Request) -> Response {
        let port = self.ctx.ports.pvnode_backfill.get();
        if !port.available() {
            return dh::json(StatusCode::SERVICE_UNAVAILABLE, &json!({ "error": "pvnode_backfill_service_unavailable" }));
        }
        let cfg = self.ctx.config.effective().clone();
        let audit = Audit::of(&req, &cfg);
        let bad = || dh::json(StatusCode::BAD_REQUEST, &json!({ "error": "invalid_json_body" }));
        let Ok(bytes) = axum::body::to_bytes(req.into_body(), 4096).await else { return bad() };
        let body = if bytes.is_empty() {
            json!({})
        } else {
            match dvhub_config::load::parse_json_text(&String::from_utf8_lossy(&bytes)) {
                Ok(v) => v,
                Err(_) => return bad(),
            }
        };
        let (from, to) = match &body {
            Value::Object(m) => (m.get("from").cloned(), m.get("to").cloned()),
            _ => (None, None),
        };
        let date_ok = |v: &Option<Value>| {
            let s = dvhub_config::js::to_js_string(v.as_ref());
            let b = s.as_bytes();
            b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
        };
        if !date_ok(&from) || !date_ok(&to) {
            return dh::json(StatusCode::BAD_REQUEST, &json!({ "error": "from and to must be YYYY-MM-DD" }));
        }
        let (fs, ts) = (dvhub_config::js::to_js_string(from.as_ref()), dvhub_config::js::to_js_string(to.as_ref()));
        if fs > ts {
            return dh::json(StatusCode::BAD_REQUEST, &json!({ "error": "from must be <= to" }));
        }
        let status = port.get_status();
        if status.get("state") == Some(&json!("running")) {
            return dh::json(StatusCode::CONFLICT, &json!({ "error": "backfill_already_running", "status": status }));
        }
        let (from, to) = (from.unwrap_or(Value::Null), to.unwrap_or(Value::Null));
        audit.log(
            &self.ctx,
            "backfill_started",
            json!({ "kind": "pvnode", "actor": audit.actor, "actorIp": audit.actor_ip, "range": { "from": from, "to": to } }),
            Severity::Info,
        );
        let (f, t) = (from.clone(), to.clone());
        tokio::spawn(async move {
            port.run(&f, &t).await;
        });
        dh::json(StatusCode::ACCEPTED, &json!({ "status": "started", "from": from, "to": to }))
    }

    /// `GET /api/admin/backfill/status` (Node `routes-api.js` 9558).
    pub(crate) async fn admin_backfill_status(self: Arc<Self>, _req: Request) -> Response {
        let port = self.ctx.ports.pvnode_backfill.get();
        let status = if port.available() { port.get_status() } else { Value::Null };
        let status = if dvhub_config::js::truthy(Some(&status)) { status } else { json!({ "state": "unavailable" }) };
        dh::json(StatusCode::OK, &status)
    }

    /// `POST /api/history/backfill/prices` (+ `historyApi.postPriceBackfill`).
    pub(crate) async fn backfill_prices(self: Arc<Self>, req: Request) -> Response {
        let Some(m) = self.import.clone() else { return crate::routes::disabled() };
        let cfg = self.ctx.config.effective().clone();
        let audit = Audit::of(&req, &cfg);
        let body = match read_json_body(req).await {
            Ok((_, b)) => b,
            Err(r) => return r,
        };
        let started = now_ms(&self.ctx);
        audit.log(
            &self.ctx,
            "backfill_started",
            json!({ "kind": "price", "actor": audit.actor, "actorIp": audit.actor_ip, "range": { "from": nn(body.get("from")), "to": nn(body.get("to")) } }),
            Severity::Info,
        );
        let (status, out) = self.post_price_backfill(&m, &body, &cfg).await;
        let ok = (200..300).contains(&status.as_u16());
        audit.log(
            &self.ctx,
            "backfill_finished",
            json!({
                "kind": "price",
                "daysDone": num_of(&out, "daysDone", "daysDone"),
                "slotsWritten": num_of(&out, "slotsWritten", "rowsWritten"),
                "status": if ok { "ok" } else { "error" },
                "durationMs": now_ms(&self.ctx) - started,
            }),
            if ok { Severity::Info } else { Severity::Warn },
        );
        dh::json(status, &out)
    }

    /// `historyApi.postPriceBackfill(body)`.
    async fn post_price_backfill(&self, m: &HistoryImportManager, body: &Value, cfg: &Value) -> (StatusCode, Value) {
        let mut start = coalesce(body, "start", "requestedFrom");
        let mut end = coalesce(body, "end", "requestedTo");
        if (!truthy(Some(&start)) || !truthy(Some(&end))) && (truthy(body.get("view")) || truthy(body.get("date"))) {
            let today = crate::jsv::local_date(now_ms(&self.ctx));
            let v = dvhub_config::js::to_js_string(body.get("view").filter(|v| truthy(Some(v))));
            let view = if crate::history_runtime::SUPPORTED_VIEWS.contains(&v.as_str()) { v } else { "day".into() };
            let d = dvhub_config::js::to_js_string(body.get("date").filter(|v| truthy(Some(v))));
            let date = if crate::jsv::is_date_only(&d) { d } else { today.clone() };
            if let Ok(r) = crate::history_runtime::normalize_view_range(&view, &date, &today) {
                let at = |s: &str| crate::jsv::local_date_time_to_utc_ms(s, 0, 0).map_or(Value::Null, |ms| json!(crate::jsv::iso(ms)));
                start = at(&r.start_date);
                end = at(&r.end_date_exclusive);
            }
        }
        let bzn_v = body
            .get("bzn")
            .filter(|v| truthy(Some(v)))
            .or_else(|| cfg.pointer("/epex/bzn").filter(|v| truthy(Some(v))))
            .cloned()
            .unwrap_or(json!("DE-LU"));
        let bzn = dvhub_config::js::to_js_string(Some(&bzn_v));
        match m.backfill_missing_price_history(&bzn, &start, &end).await {
            Ok(r) => (result_status(&r), r),
            Err(e) => (StatusCode::BAD_GATEWAY, json!({ "ok": false, "error": e.message })),
        }
    }

    /// `historyImport` im Laufzeit-Zustand (Node `historyImportManager.getStatus()` im Schnappschuss).
    pub fn publish_import_status(&self) {
        if let (Some(m), Some(w)) = (&self.import, self.import_writer.get()) {
            w.set(m.get_status());
        }
    }
}

/// `body.a ?? body.b` (fehlend bleibt fehlend: `undefined` → `Value::Null` gilt in der Prüfung als „nicht da“).
fn coalesce_undef(body: &Value, a: &str, b: &str) -> Value {
    coalesce(body, a, b)
}

/// Start des Laufzeit-Prozesses: automatischer Lücken-Nachimport (Node `server.js` 2852).
pub fn start_automatic(pkg: &Arc<HistoryPackage>) {
    if let Some(m) = pkg.import.clone() {
        let pkg2 = pkg.clone();
        tokio::spawn(async move {
            let _ = m.start_automatic_backfill(RunOpts::default(), 0, 0).await;
            pkg2.publish_import_status();
        });
    }
}
