//! pvnode-Nachholer (Node `services/forecast/pvnode-backfill.js`): holt vergangene Tage in 30-Tage-Teilen über
//! `fetchHistory`, schreibt nur fehlende Tage als Schnappschuss-Ebene `pvnode`, hält bei knappem Kontingent an und
//! setzt den Nowcast währenddessen aus.

use crate::env::Env;
use crate::forecast_store::ForecastStore;
use crate::js;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

pub const CHUNK_DAYS_DEFAULT: i64 = 30;
pub const INTER_CHUNK_DELAY_MS: u64 = 500;
pub const LOW_BUDGET_THRESHOLD: f64 = 0.20;

/// Ein Teilbereich `{startDate, endDate}` (beide einschließlich).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub start_date: String,
    pub end_date: String,
}

impl Chunk {
    pub fn to_json(&self) -> Value {
        json!({ "startDate": self.start_date, "endDate": self.end_date })
    }
    fn label(&self) -> String {
        format!("{}..{}", self.start_date, self.end_date)
    }
}

use dvhub_config::pv_plants::is_ymd;

/// `new Date(ymd + 'T00:00:00Z')` (ungültig → `None`, z. B. `2026-02-30` rollt in JS NICHT, sondern ist ungültig).
fn day_ms(ymd: &str) -> Option<i64> {
    js::date_parse_tag_ueberlauf(&format!("{ymd}T00:00:00Z"))
}

fn ymd(ms: i64) -> String {
    js::iso(ms)[..10].to_string()
}

const DAY: i64 = 86_400_000;

/// `splitDateRange(from, to, chunkDays)`; Fehlertexte wie Node.
pub fn split_date_range(from: &Value, to: &Value, chunk_days: &Value) -> Result<Vec<Chunk>, String> {
    let f = from.as_str().filter(|s| is_ymd(s));
    let Some(f) = f else {
        return Err(format!("splitDateRange: fromInclusive must be YYYY-MM-DD, got {}", js::to_js_string(Some(from))));
    };
    let Some(t) = to.as_str().filter(|s| is_ymd(s)) else {
        return Err(format!("splitDateRange: toInclusive must be YYYY-MM-DD, got {}", js::to_js_string(Some(to))));
    };
    let n = chunk_days.as_f64().filter(|n| n.fract() == 0.0 && *n >= 1.0);
    let Some(n) = n else {
        return Err(format!("splitDateRange: chunkDays must be a positive integer, got {}", js::to_js_string(Some(chunk_days))));
    };
    let n = n as i64;
    let mut out = Vec::new();
    // Ungültige Daten (NaN) vergleichen in JS immer falsch → keine Teile.
    let (Some(mut cursor), Some(end)) = (day_ms(f), day_ms(t)) else { return Ok(out) };
    while cursor <= end {
        let chunk_end = (cursor + (n - 1) * DAY).min(end);
        out.push(Chunk { start_date: ymd(cursor), end_date: ymd(chunk_end) });
        cursor = chunk_end + DAY;
    }
    Ok(out)
}

/// `expandChunkDays(chunk)`: alle Tage des Teils.
pub fn expand_chunk_days(start: &str, end: &str) -> Vec<String> {
    let mut days = Vec::new();
    let (Some(mut c), Some(e)) = (day_ms(start), day_ms(end)) else { return days };
    while c <= e {
        days.push(ymd(c));
        c += DAY;
    }
    days
}

/// Abruf der Vergangenheit (Node `pvnodeClient.fetchHistory`): Slots `{ts_utc, power_w}` und Zahl der Aufrufe.
#[async_trait]
pub trait HistoryClient: Send + Sync {
    async fn fetch_history(&self, start_date: &str, end_date: &str) -> Result<(Vec<Value>, Option<f64>), String>;
}

/// Kontingent-Frage (Node `quota.isLowBudget`).
#[async_trait]
pub trait BudgetCheck: Send + Sync {
    async fn is_low_budget(&self, threshold: f64) -> Result<bool, String>;
}

#[async_trait]
impl BudgetCheck for crate::pvnode_quota::PvnodeQuota {
    async fn is_low_budget(&self, threshold: f64) -> Result<bool, String> {
        crate::pvnode_quota::PvnodeQuota::is_low_budget(self, threshold).await.map_err(|e| e.message)
    }
}

#[derive(Debug, Clone, Default)]
struct State {
    state: &'static str,
    days_done: usize,
    days_total: usize,
    api_calls_used: f64,
    from: Value,
    to: Value,
    started_at: Option<String>,
    finished_at: Option<String>,
    error: Option<String>,
}

pub struct PvnodeBackfill {
    env: Env,
    client: Arc<dyn HistoryClient>,
    quota: Option<Arc<dyn BudgetCheck>>,
    store: Arc<ForecastStore>,
    set_nowcast_suspended: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    state: Mutex<State>,
    /// Pause zwischen Teilen (Node 500 ms); in Tests 0.
    pub inter_chunk_delay_ms: u64,
}

impl PvnodeBackfill {
    pub fn new(
        env: Env,
        client: Arc<dyn HistoryClient>,
        quota: Option<Arc<dyn BudgetCheck>>,
        store: Arc<ForecastStore>,
        set_nowcast_suspended: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    ) -> Self {
        Self {
            env,
            client,
            quota,
            store,
            set_nowcast_suspended,
            state: Mutex::new(State { state: "idle", from: Value::Null, to: Value::Null, ..State::default() }),
            inter_chunk_delay_ms: INTER_CHUNK_DELAY_MS,
        }
    }

    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn days_already_present(&self, days: &[String]) -> Result<HashSet<String>, String> {
        if days.is_empty() {
            return Ok(HashSet::new());
        }
        let r = self
            .store
            .query(
                "SELECT DISTINCT target_date
         FROM forecast_snapshots
        WHERE target_date = ANY($1::date[])
          AND layer = 'pvnode'",
                &[json!(days)],
            )
            .await
            .map_err(|e| e.message)?;
        Ok(r.rows.iter().map(|row| js::to_js_string(row.get("target_date")).chars().take(10).collect()).collect())
    }

    /// `run({from, to, chunkDays})`.
    pub async fn run(&self, from: &Value, to: &Value, chunk_days: Option<&Value>) -> Value {
        {
            let mut s = self.st();
            if s.state == "running" {
                drop(s);
                self.env.log("pvnode_backfill_already_running", json!({ "from": from, "to": to }));
                return json!({ "ok": false, "error": "already_running" });
            }
            s.state = "running";
            s.from = from.clone();
            s.to = to.clone();
            s.days_done = 0;
            s.days_total = expand_chunk_days(from.as_str().unwrap_or(""), to.as_str().unwrap_or("")).len();
            s.api_calls_used = 0.0;
            s.started_at = Some(js::iso(self.env.now()));
            s.finished_at = None;
            s.error = None;
        }
        let run_started = self.env.now();
        if let Some(f) = &self.set_nowcast_suspended {
            f(true);
        }
        let r = self.run_inner(from, to, chunk_days.cloned().unwrap_or(json!(CHUNK_DAYS_DEFAULT)), run_started).await;
        if let Some(f) = &self.set_nowcast_suspended {
            f(false);
        }
        r
    }

    async fn run_inner(&self, from: &Value, to: &Value, chunk_days: Value, run_started: i64) -> Value {
        let mut slots_total_written = 0usize;
        let mut chunk_errors = 0usize;
        let chunks = match split_date_range(from, to, &chunk_days) {
            Ok(c) => c,
            Err(e) => {
                let mut s = self.st();
                s.state = "error";
                s.error = Some(e.clone());
                s.finished_at = Some(js::iso(self.env.now()));
                let done = s.days_done;
                drop(s);
                self.env.log("pvnode_backfill_error", json!({ "error": e }));
                self.env.log_at(
                    "backfill_finished",
                    json!({ "kind": "pvnode", "daysDone": done, "slotsWritten": 0, "status": "error",
                            "durationMs": self.env.now() - run_started, "errorMessage": e }),
                    "error",
                );
                return json!({ "ok": false, "error": e });
            }
        };
        let total = self.st().days_total;
        self.env.log("pvnode_backfill_started", json!({ "from": from, "to": to, "chunks": chunks.len(), "days_total": total }));
        self.env.log_at("backfill_started", json!({ "kind": "pvnode", "range": { "from": from, "to": to } }), "info");
        let forecast_date = ymd(self.env.now());

        for chunk in &chunks {
            let days = expand_chunk_days(&chunk.start_date, &chunk.end_date);
            let present = match self.days_already_present(&days).await {
                Ok(p) => p,
                Err(e) => {
                    self.env.log("pvnode_backfill_idempotency_error", json!({ "chunk": chunk.label(), "error": e }));
                    HashSet::new()
                }
            };
            let missing: Vec<&String> = days.iter().filter(|d| !present.contains(*d)).collect();
            if missing.is_empty() {
                self.env.log("pvnode_backfill_skip_all_days_present", json!({ "chunk": chunk.label(), "present": present.len() }));
                self.st().days_done += days.len();
                continue;
            }
            if let Some(q) = &self.quota {
                match q.is_low_budget(LOW_BUDGET_THRESHOLD).await {
                    Ok(true) => {
                        let (done, total) = {
                            let mut s = self.st();
                            s.state = "paused";
                            (s.days_done, s.days_total)
                        };
                        self.env.log(
                            "pvnode_backfill_paused",
                            json!({ "reason": "quota_low", "chunk": chunk.label(), "days_done": done, "days_total": total }),
                        );
                        self.env.log_at(
                            "backfill_finished",
                            json!({ "kind": "pvnode", "daysDone": done, "slotsWritten": slots_total_written,
                                    "status": "partial", "durationMs": self.env.now() - run_started }),
                            "warn",
                        );
                        let calls = self.st().api_calls_used;
                        return json!({ "ok": false, "error": "quota_low", "daysDone": done, "apiCallsUsed": js::jnum(calls) });
                    }
                    Ok(false) => {}
                    Err(e) => self.env.log("pvnode_backfill_quota_check_error", json!({ "error": e })),
                }
            }
            match self.client.fetch_history(&chunk.start_date, &chunk.end_date).await {
                Ok((slots, groups)) => {
                    let used = groups.filter(|g| g.is_finite()).unwrap_or_else(|| {
                        let cfg = self.env.cfg();
                        let n = cfg.pointer("/userEnergyPricing/pvPlants").and_then(Value::as_array).map_or(2.0, |a| a.len() as f64);
                        (n / 2.0).ceil()
                    });
                    self.st().api_calls_used += used;
                    let missing_set: HashSet<&str> = missing.iter().map(|s| s.as_str()).collect();
                    let rows: Vec<Value> = slots
                        .iter()
                        .filter_map(|slot| {
                            let ts = js::get(Some(slot), "ts_utc").filter(|v| js::truthy(Some(v)));
                            let ts_text = ts.map_or_else(String::new, |v| js::to_js_string(Some(v)));
                            let day: String = ts_text.chars().take(10).collect();
                            missing_set.contains(day.as_str()).then(|| {
                                json!({ "forecast_date": forecast_date, "target_date": day, "slot_utc": slot.get("ts_utc").cloned().unwrap_or(Value::Null),
                                        "layer": "pvnode", "power_w": slot.get("power_w").cloned().unwrap_or(Value::Null) })
                            })
                        })
                        .collect();
                    let mut write_err = None;
                    if !rows.is_empty()
                        && let Err(e) = self.store.insert_snapshot_batch(&rows).await
                    {
                        write_err = Some(e.message);
                    }
                    if let Some(e) = write_err {
                        chunk_errors += 1;
                        self.env.log("pvnode_backfill_chunk_error", json!({ "chunk": chunk.label(), "error": e }));
                    } else {
                        slots_total_written += rows.len();
                        self.st().days_done += days.len();
                        self.env.log(
                            "pvnode_backfill_chunk_ok",
                            json!({ "chunk": chunk.label(), "slots_total": slots.len(), "slots_written": rows.len(),
                                    "missing_days": missing.len(), "plane_groups_called": js::jnum(used) }),
                        );
                    }
                }
                Err(e) => {
                    chunk_errors += 1;
                    self.env.log("pvnode_backfill_chunk_error", json!({ "chunk": chunk.label(), "error": e }));
                }
            }
            if self.inter_chunk_delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(self.inter_chunk_delay_ms)).await;
            }
        }
        let (done, total, calls) = {
            let mut s = self.st();
            s.state = "completed";
            s.finished_at = Some(js::iso(self.env.now()));
            (s.days_done, s.days_total, s.api_calls_used)
        };
        self.env.log("pvnode_backfill_completed", json!({ "daysDone": done, "daysTotal": total, "apiCallsUsed": js::jnum(calls) }));
        let (status, level) = if chunk_errors == 0 { ("ok", "info") } else { ("partial", "warn") };
        self.env.log_at(
            "backfill_finished",
            json!({ "kind": "pvnode", "daysDone": done, "slotsWritten": slots_total_written, "status": status,
                    "durationMs": self.env.now() - run_started }),
            level,
        );
        json!({ "ok": true, "daysDone": done, "apiCallsUsed": js::jnum(calls) })
    }

    /// `getStatus()`.
    pub fn get_status(&self) -> Value {
        let s = self.st().clone();
        let percent = if s.days_total > 0 { dvhub_types::js::math_round(s.days_done as f64 / s.days_total as f64 * 100.0) } else { 0.0 };
        let mut est = Value::Null;
        if s.state == "running"
            && s.days_done > 0
            && s.days_total > 0
            && let Some(started) = s.started_at.as_deref().and_then(js::date_parse_tag_ueberlauf)
        {
            let now = self.env.now();
            let per_day = (now - started) as f64 / s.days_done as f64;
            let remaining = (s.days_total - s.days_done) as f64;
            est = json!(js::iso(now + (remaining * per_day) as i64));
        }
        json!({
            "state": s.state,
            "percent_complete": js::jnum(percent),
            "days_done": s.days_done,
            "days_total": s.days_total,
            "api_calls_used": js::jnum(s.api_calls_used),
            "from": s.from,
            "to": s.to,
            "started_at": s.started_at,
            "finished_at": s.finished_at,
            "estimated_completion": est,
            "error": s.error,
        })
    }
}
