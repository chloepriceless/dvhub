//! Preis-Index der Preisviertelstunden.

use super::*;

// ── Laufzeit ───────────────────────────────────────────────────────────────

/// Preis-Index (`buildPriceIndex`).
pub(super) struct PriceIndex {
    pub(super) rows: Vec<Value>,
    pub(super) by_ts: HashMap<String, usize>,
    pub(super) by_bucket: HashMap<String, usize>,
}

/// Abweichung S13-Historie (auch in Node): hat eine Preiszeile nur `priceEurMwh` (z. B. manueller Import), gilt
/// `priceEurMwh / 10` als ct/kWh – sonst würde sie als 0 ct bewertet und negative Preise gingen verloren.
pub(crate) fn fill_ct_from_eur(rows: &mut [Value]) {
    for r in rows {
        let ct_missing = matches!(r.get("priceCtKwh"), None | Some(Value::Null));
        if !ct_missing {
            continue;
        }
        let eur = match r.get("priceEurMwh") {
            None | Some(Value::Null) => continue,
            v => number(v),
        };
        if eur.is_finite() {
            r["priceCtKwh"] = jn(eur / 10.0);
        }
    }
}

impl PriceIndex {
    pub(super) fn new(mut rows: Vec<Value>) -> Self {
        fill_ct_from_eur(&mut rows);
        let mut by_ts = HashMap::with_capacity(rows.len());
        let mut by_bucket = HashMap::with_capacity(rows.len());
        for (i, r) in rows.iter().enumerate() {
            let ts = to_js_string(r.get("ts"));
            by_bucket.insert(bucket_timestamp(&ts), i);
            by_ts.insert(ts, i);
        }
        Self { rows, by_ts, by_bucket }
    }
    /// `priceFor(index, ts)` → `priceCtKwh` als JS-Wert (`undefined` = `None`).
    pub(super) fn price(&self, ts: &str) -> Option<&Value> {
        let i = self.by_ts.get(ts).or_else(|| self.by_bucket.get(&bucket_timestamp(ts)))?;
        self.rows[*i].get("priceCtKwh")
    }
    /// `priceCtOf(priceFor(index, ts))`.
    pub(super) fn price_ct(&self, ts: &str) -> Option<f64> {
        finite_opt(match self.price(ts) {
            None => f64::NAN,
            Some(v) => number(Some(v)),
        })
    }
}
