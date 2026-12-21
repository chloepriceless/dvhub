//! pvnode-Kontingent (Node `services/forecast/pvnode-quota.js`): Zähler je UTC-Monat in der Ablage, Warnstufen 80 %
//! und 95 %, Sperre nach `429` (`markExhausted`), knappes Budget für den Nachholer.

use crate::env::Env;
use crate::forecast_store::ForecastStore;
use crate::js;
use crate::pvnode_plans::resolve_pvnode_plan;
use crate::sql::DbResult;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

/// Ablage des Zählers (Node `store.incrementPvnodeQuota` / `getPvnodeQuotaUsed`).
#[async_trait]
pub trait QuotaStore: Send + Sync {
    async fn increment_pvnode_quota(&self, n: f64) -> DbResult<()>;
    async fn get_pvnode_quota_used(&self) -> DbResult<Value>;
}

#[async_trait]
impl QuotaStore for ForecastStore {
    async fn increment_pvnode_quota(&self, n: f64) -> DbResult<()> {
        ForecastStore::increment_pvnode_quota(self, n).await
    }
    async fn get_pvnode_quota_used(&self) -> DbResult<Value> {
        ForecastStore::get_pvnode_quota_used(self).await
    }
}

/// Stand (Node `getUsed()`).
#[derive(Debug, Clone, PartialEq)]
pub struct QuotaUsage {
    pub used: f64,
    pub limit: f64,
    pub remaining: f64,
    pub month_utc: String,
}

impl QuotaUsage {
    pub fn to_json(&self) -> Value {
        json!({
            "used": js::jnum(self.used),
            "limit": js::jnum(self.limit),
            "remaining": js::jnum(self.remaining),
            "month_utc": self.month_utc,
        })
    }
}

pub struct PvnodeQuota {
    env: Env,
    store: Arc<dyn QuotaStore>,
    exhausted_until: AtomicI64,
}

impl PvnodeQuota {
    pub fn new(env: Env, store: Arc<dyn QuotaStore>) -> Self {
        Self { env, store, exhausted_until: AtomicI64::new(0) }
    }

    fn limit(&self) -> f64 {
        resolve_pvnode_plan(&self.env.cfg()).plan.monthly_quota
    }

    /// `increment(n)`.
    pub async fn increment(&self, n: f64) -> DbResult<()> {
        self.store.increment_pvnode_quota(n).await?;
        let used_v = self.store.get_pvnode_quota_used().await?;
        let used = js::number(Some(&used_v));
        let limit = self.limit();
        let ratio = if limit > 0.0 { used / limit } else { 0.0 };
        self.env.log(
            "pvnode_quota_usage",
            json!({ "used": used_v, "limit": js::jnum(limit), "ratio": js::jnum(dvhub_types::js::math_round(ratio * 10000.0) / 10000.0) }),
        );
        if ratio >= 0.95 {
            self.env.log("pvnode_quota_critical", json!({ "used": used_v, "limit": js::jnum(limit) }));
        } else if ratio >= 0.80 {
            self.env.log("pvnode_quota_warning", json!({ "used": used_v, "limit": js::jnum(limit) }));
        }
        Ok(())
    }

    /// `getUsed()`.
    pub async fn get_used(&self) -> DbResult<QuotaUsage> {
        let used = js::number(Some(&self.store.get_pvnode_quota_used().await?));
        let limit = self.limit();
        Ok(QuotaUsage { used, limit, remaining: 0f64.max(limit - used), month_utc: format!("{}-01", &js::iso(self.env.now())[..7]) })
    }

    /// `isExhausted()`.
    pub fn is_exhausted(&self) -> bool {
        self.env.now() < self.exhausted_until.load(Ordering::SeqCst)
    }

    /// `markExhausted(retryAfterSeconds)`: ungültig oder ≤ 0 → 3600 s.
    pub fn mark_exhausted(&self, retry_after_seconds: Option<&Value>) {
        let raw = retry_after_seconds.cloned().unwrap_or(json!(3600));
        let n = js::number(Some(&raw));
        // JS: `retryAfterSeconds > 0` vergleicht mit Zahl-Umwandlung.
        let seconds = if n.is_finite() && n > 0.0 { n } else { 3600.0 };
        self.exhausted_until.store(self.env.now() + (seconds * 1000.0) as i64, Ordering::SeqCst);
        self.env.log("pvnode_quota_exhausted", json!({ "retryAfterSeconds": js::jnum(seconds) }));
    }

    /// `isLowBudget(threshold)`: ohne Grenze immer knapp.
    pub async fn is_low_budget(&self, threshold: f64) -> DbResult<bool> {
        let u = self.get_used().await?;
        if u.limit <= 0.0 {
            return Ok(true);
        }
        Ok((u.limit - u.used) / u.limit < threshold)
    }
}
