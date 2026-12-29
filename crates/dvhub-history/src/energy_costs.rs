//! Laufende Tageskosten (Scheibe `costs`, `GET /api/costs`) – Node `polling.js` `loadEnergy`/`persistEnergy`/
//! `updateEnergyIntegrals` und `routes-api.js` `costSummary()` @84694cce.
//!
//! Node zählt im Zähler-Takt (`updateEnergyIntegrals(state.meter.updatedAt, total)` nach einer erfolgreichen
//! Zählerlesung). Rust hängt sich als `PollCycleListener` an den Takt von `dvhub-read` und zählt, wenn `meter.ok` und ein
//! neuer `meter.updatedAt` vorliegt (Abweichung P12 Nr. 6). Bezugspreis über den Port `TariffModel` (`dvhub-prices`) wie Node
//! `resolveUserImportPriceCtKwhForSlot`, Börsenpreis aus der Scheibe `epex` wie `epexNowNext().current`.

use crate::feed_in::FixedFeedIn;
use dvhub_core::ports::{PollCycle, PollCycleListener};
use dvhub_core::{Ctx, Severity, Slice, SliceWriter};
use dvhub_types::js::to_fixed;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Zustand wie Node `state.energy`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Energy {
    pub day: Option<String>,
    pub import_wh: f64,
    pub export_wh: f64,
    pub cost_eur: f64,
    pub revenue_eur: f64,
    pub last_ts: f64,
    /// Netzleistung des letzten gültigen Messwerts, Bezug positiv [W] (unabhängig von `gridPositiveMeans`, das sich
    /// während eines Ausfalls ändern kann); `None` vor dem ersten und nach einem Stand ohne sie.
    pub last_import_w: Option<f64>,
    pub missing_seconds: f64,
    pub unpriced_import_wh: f64,
    pub unpriced_export_wh: f64,
    /// Viertelstunden des Tages mit geschätzten Werten (Unix-Zeit / 15 min).
    pub estimated_quarters: std::collections::BTreeSet<i64>,
    /// Nach einem Neustart an einem anderen Tag: der Tag des übernommenen letzten Messwerts, dessen Summen nicht mehr
    /// gelten. Der erste neue Messwert prüft daran, ob ein ganzer Tag dazwischen fehlt. Wird nicht gespeichert.
    pub restored_day: Option<String>,
}

const QUARTER_MS: i64 = 15 * 60 * 1000;

/// `Number(x.toFixed(n))`.
fn fixed(x: f64, n: usize) -> Value {
    crate::jsv::jn(dvhub_config::js::string_to_number(&to_fixed(x, n)))
}

/// `berlinDateString(new Date(ms), tz)` (YYYY-MM-DD in der Zone).
fn date_in_zone(ms: i64, tz: &str) -> String {
    dvhub_types::zones::local_date(ms, tz)
}

/// `gridDirection(value, gridPositiveMeans).mode`.
fn grid_mode(v: f64, positive_means: &str) -> &'static str {
    let v = if v.is_nan() { 0.0 } else { v };
    if v == 0.0 {
        return "neutral";
    }
    let exporting = if positive_means != "grid_import" { v > 0.0 } else { v < 0.0 };
    if exporting { "feed_in" } else { "grid_import" }
}

/// `epexNowNext()?.current?.ct_kwh` aus dem Stand der Scheibe `epex`.
fn epex_current_ct(epex: &Value, now_ms: i64) -> Option<f64> {
    dvhub_core::ports::market::market_row_at(epex, now_ms)?.get("ct_kwh")?.as_f64()
}

impl Energy {
    /// Nur bewertete Mengen gehen in die Geldsummen ein. Bei fehlenden
    /// Preisen bleibt die Energiemenge separat nachvollziehbar.
    fn integrate(&mut self, ctx: &Ctx, cfg: &Value, mut start: i64, end: i64, total_w: f64) {
        if total_w == 0.0 || start >= end {
            return;
        }
        let import = grid_mode(total_w, cfg.get("gridPositiveMeans").and_then(Value::as_str).unwrap_or("feed_in")) == "grid_import";
        let epex = ctx.state.get(Slice::Epex);
        let zone = cfg.pointer("/schedule/timezone").and_then(Value::as_str).filter(|z| !z.is_empty()).unwrap_or("Europe/Berlin");
        let pricing = cfg.get("userEnergyPricing").unwrap_or(&Value::Null);
        let tariff = ctx.ports.tariff_model.get();
        // Feste Einspeisevergütung wie in der Historie (Issue #49). Von den §51-Regeln zählt hier nur die je Viertelstunde: Die
        // Stundenregeln gelten ab 400 kWp, und dort gibt es keine feste Vergütung mehr.
        let fixed = FixedFeedIn::from_optimizer(cfg.get("optimizer"));
        let quarter_rule = fixed.is_some() && crate::feed_in::neg_price_rule(pricing.get("pvPlants")).rule == "15min";
        // Tarifgrenzen liegen auf vollen Minuten, Marktpreise auf Viertelstunden.
        // [start, end) gehört bis zur Grenze noch vollständig zum alten Tarif.
        let split = pricing.is_object() || epex["ok"] == true;
        while start < end {
            let until = if split { end.min(start + 60_000 - start.rem_euclid(60_000)) } else { end };
            let wh = total_w.abs() * ((until - start) as f64 / 3_600_000.0);
            let market = epex_current_ct(&epex, start);
            if import {
                self.import_wh += wh;
                let price = tariff.resolve_user_import_price_ct_kwh_for_slot_with_tz(&crate::jsv::iso(start), market, zone, pricing);
                if let Some(ct) = price.filter(|v| v.is_finite()) {
                    self.cost_eur += wh * ct / 100_000.0;
                } else {
                    self.unpriced_import_wh += wh;
                }
            } else {
                self.export_wh += wh;
                let neg = quarter_rule && market.is_some_and(|m| m < 0.0);
                if let Some(ct) = fixed.as_ref().and_then(|x| x.ct_at(&date_in_zone(start, zone), neg)).or(market) {
                    self.revenue_eur += wh * ct / 100_000.0;
                } else {
                    self.unpriced_export_wh += wh;
                }
            }
            start = until;
        }
    }

    /// Schätzt `[from, to)` innerhalb der Messlücke `gap`: Die Leistung läuft linear vom Wert davor zum Wert danach
    /// (`watts`). Bewertet wird minutenweise zum Preis der jeweiligen Zeit; die berührten Viertelstunden gelten als
    /// geschätzt (Christin 17.12.2026).
    fn estimate(&mut self, ctx: &Ctx, cfg: &Value, gap: (i64, i64), import_w: (f64, f64), from: i64, to: i64) {
        // Nie über die Messlücke hinaus (eine geänderte Zeitzone kann Mitternacht vor den letzten Messwert legen).
        let (from, to) = (from.max(gap.0), to.min(gap.1));
        if from >= to {
            return;
        }
        let import_means_positive = cfg.get("gridPositiveMeans").and_then(Value::as_str) == Some("grid_import");
        let power = |t: i64| import_w.0 + (import_w.1 - import_w.0) * (t - gap.0) as f64 / (gap.1 - gap.0) as f64;
        let part = |me: &mut Self, a: i64, b: i64, mean_import_w: f64| {
            me.integrate(ctx, cfg, a, b, if import_means_positive { mean_import_w } else { -mean_import_w });
        };
        let mut start = from;
        while start < to {
            let until = to.min(start + 60_000 - start.rem_euclid(60_000));
            let (pa, pb) = (power(start), power(until));
            // Wechselt die Richtung in der Minute, getrennt: sonst höben sich Bezug und Einspeisung auf.
            let cross = (pa * pb < 0.0).then(|| start + ((until - start) as f64 * pa / (pa - pb)).round() as i64);
            if let Some(cross) = cross.filter(|c| start < *c && *c < until) {
                part(self, start, cross, pa / 2.0);
                part(self, cross, until, pb / 2.0);
            } else {
                part(self, start, until, (pa + pb) / 2.0);
            }
            start = until;
        }
        self.estimated_quarters.extend(from.div_euclid(QUARTER_MS)..=(to - 1).div_euclid(QUARTER_MS));
    }

    fn mark_incomplete(&self, out: &mut Value) {
        if !self.estimated_quarters.is_empty() {
            out["estimatedSlots"] = json!(self.estimated_quarters.len());
        }
        for (key, value) in [
            ("missingSeconds", self.missing_seconds),
            ("unpricedImportWh", self.unpriced_import_wh),
            ("unpricedExportWh", self.unpriced_export_wh),
        ] {
            if value > 0.0 {
                out[key] = fixed(value, 3);
            }
        }
    }
}

/// Zähler der Tageskosten mit Ablage `energy_state.json`.
pub struct EnergyCosts {
    ctx: Ctx,
    path: PathBuf,
    // Das Flag unterbricht das Messpaar nach einem ungültigen Poll.
    st: Mutex<(Energy, bool)>,
    /// `last_ts` stammt noch aus der Datei; der erste gültige Messwert prüft ihn gegen seine Zeit.
    restored: std::sync::atomic::AtomicBool,
    /// Zuletzt geschriebener Stand (Tag, Zähler) und Zeitpunkt, für [`EnergyCosts::persist_periodic`].
    last_import_written: Mutex<Option<(String, i64)>>,
    writer: Option<SliceWriter>,
}

/// Längster Abstand zwischen zwei Schreibvorgängen bei unverändertem Stand: so alt dürfen `savedAt`/`lastTs` der
/// Datei höchstens werden (Rückweg auf Node liest `lastTs`). Der 60-s-Takt schreibt sonst jede Minute dieselben Zähler.
pub const UNCHANGED_REWRITE_MS: i64 = 15 * 60 * 1000;

/// Größter Abstand zweier Live-Messwerte, über den noch Leistung zu Energie gerechnet wird: eine Abrechnungs-
/// Viertelstunde. Nicht aus `meterPollMs` abgeleitet: den echten Takt bestimmen das Herstellerprofil
/// (`victron.requestPacing`, SMA Speedwire frühestens alle 10 s, mit Pausen je Anfrage bis etwa 50 s je Durchgang)
/// und langsam meldende MQTT-Zähler. Eine engere Grenze ließ dort jede Messung als Pause gelten, Tagesenergie und
/// Kosten blieben 0 (Review 17.12.2026). Node rechnet ohne jede Grenze weiter.
pub const LIVE_MAX_GAP_MS: i64 = 15 * 60 * 1000;

/// Längste Lücke, die noch geschätzt wird. Darüber sagen zwei Leistungswerte nichts mehr über die Zeit dazwischen;
/// sie bleibt als `missingSeconds` offen.
pub const MAX_ESTIMATE_MS: i64 = 24 * 3600 * 1000;

impl EnergyCosts {
    /// Liest den Stand des heutigen Tages (Node `loadEnergy`) und belegt die Scheibe `costs`.
    pub fn new(ctx: &Ctx) -> Arc<Self> {
        let path = ctx.paths.data_dir.join("energy_state.json");
        let writer = ctx.state.writer(Slice::Costs).ok();
        let me = Arc::new(Self {
            ctx: ctx.clone(),
            path,
            st: Mutex::new((Energy::default(), false)),
            restored: false.into(),
            last_import_written: Mutex::new(None),
            writer,
        });
        me.load();
        me.publish();
        me
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (Energy, bool)> {
        self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn tz(&self) -> String {
        let cfg = self.ctx.config.effective();
        cfg.pointer("/epex/timezone").and_then(Value::as_str).unwrap_or("Europe/Berlin").to_string()
    }

    /// Node `loadEnergy(state, energyPath, cfg.epex.timezone)`.
    pub fn load(&self) {
        let Ok(text) = dvhub_core::durable::read(&self.path).map(|t| String::from_utf8_lossy(&t).into_owned()) else { return };
        let Ok(data) = dvhub_config::load::parse_json_text(&text) else { return };
        let now = self.ctx.clock.now_ms();
        let today = date_in_zone(now, &self.tz());
        if data.get("day").and_then(Value::as_str) == Some(today.as_str()) {
            let n = |k: &str| {
                let x = crate::jsv::number(data.get(k));
                if x.is_nan() { 0.0 } else { x }
            };
            let mut g = self.lock();
            g.0 = Energy {
                day: Some(today),
                import_wh: n("importWh"),
                export_wh: n("exportWh"),
                cost_eur: n("costEur"),
                revenue_eur: n("revenueEur"),
                // Die Ausfallzeit wird nicht mit dem ersten Zählerwert hochgerechnet (Node), sondern aus der Leistung
                // davor und danach geschätzt und ausgewiesen. Dafür bleibt der gespeicherte Zeitstempel der Beginn der
                // Messpause. Liegt er nach der Uhr (Uhr ging vor), gilt er nicht.
                last_ts: Some(n("lastTs")).filter(|t| *t > 0.0 && *t <= now as f64).unwrap_or(0.0),
                last_import_w: data.get("lastImportW").and_then(Value::as_f64).filter(|w| w.is_finite()),
                missing_seconds: n("missingSeconds"),
                unpriced_import_wh: n("unpricedImportWh"),
                unpriced_export_wh: n("unpricedExportWh"),
                estimated_quarters: data
                    .get("estimatedQuarters")
                    .and_then(Value::as_array)
                    .map(|list| list.iter().filter_map(Value::as_i64).collect())
                    .unwrap_or_default(),
                restored_day: None,
            };
            // Nur ein übernommener Zeitstempel vor der Uhr ist eine Messpause.
            g.1 = g.0.last_ts > 0.0 && g.0.last_ts < now as f64;
            self.restored.store(g.0.last_ts > 0.0, std::sync::atomic::Ordering::Relaxed);
        } else if let Some(ts) = data.get("lastTs").and_then(Value::as_f64).filter(|t| *t > 0.0 && *t < now as f64) {
            // Ausfall über Mitternacht: Die Summen des alten Tages gelten nicht mehr, aber sein letzter Messwert ist der
            // Beginn der Lücke. Ob sie heute ab Mitternacht geschätzt wird oder offen bleibt (ganzer Tag dazwischen, über
            // 24 h), entscheidet der erste neue Messwert in `record` wie im laufenden Betrieb.
            let w = data.get("lastImportW").and_then(Value::as_f64).filter(|w| w.is_finite());
            let restored_day = Some(date_in_zone(ts as i64, &self.tz()));
            let mut g = self.lock();
            g.0 = Energy { last_ts: ts, last_import_w: w, restored_day, ..Energy::default() };
            g.1 = true;
            self.restored.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Node `persistEnergy()` (Datei + `.tmp`, umbenennen; Fehler nur im Programmprotokoll).
    pub fn persist(&self) {
        let e = self.lock().0.clone();
        let now = self.ctx.clock.now_ms();
        let data = json!({
            "day": e.day, "importWh": crate::jsv::jn(e.import_wh), "exportWh": crate::jsv::jn(e.export_wh),
            "costEur": crate::jsv::jn(e.cost_eur), "revenueEur": crate::jsv::jn(e.revenue_eur), "lastTs": crate::jsv::jn(e.last_ts),
            "savedAt": now,
            "missingSeconds":e.missing_seconds, "unpricedImportWh":e.unpriced_import_wh, "unpricedExportWh":e.unpriced_export_wh,
            "lastImportW": e.last_import_w, "estimatedQuarters": e.estimated_quarters,
        });
        let text = format!("{}\n", dvhub_config::js::stringify(Some(&data)));
        // Nur vormerken, ein Fehlschlag wird im Hintergrund wiederholt. Ohne fsync: ein reiner Zähler, jede Minute.
        dvhub_core::durable::later(&self.path, Some(text.into_bytes()), false, dvhub_core::durable::Flush::Skip, |_| ());
        *self.last_import_written.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((Self::stand_key(&e), now));
    }

    /// Zähler ohne die ständig laufenden Zeitmarken (`lastTs`, `savedAt`): ändert sich nur der Zeitstempel, ändert sich
    /// nichts, was beim Laden gebraucht wird.
    fn stand_key(e: &Energy) -> String {
        format!(
            "{:?}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            e.day,
            e.import_wh,
            e.export_wh,
            e.cost_eur,
            e.revenue_eur,
            e.missing_seconds,
            e.unpriced_import_wh,
            e.unpriced_export_wh,
            e.estimated_quarters.len(),
            // Bleiben die Zähler stehen, ist die Leistung 0: Der Wechsel dorthin wird einmal geschrieben, sonst schätzte
            // ein Neustart mit der alten Leistung.
            e.last_import_w.is_some_and(|w| w == 0.0)
        )
    }

    /// Takt-Speichern (alle 60 s): wie [`EnergyCosts::persist`], aber ohne Schreiben, solange sich Tag und Zähler seit
    /// dem letzten Schreiben nicht geändert haben (höchstens [`UNCHANGED_REWRITE_MS`]). Abweichung von Node (schreibt
    /// jede Minute), siehe docs/abweichungen/V-schreib.md. Beenden und Tageswechsel schreiben immer ([`EnergyCosts::persist`]).
    pub fn persist_periodic(&self) {
        let key = Self::stand_key(&self.lock().0);
        let now = self.ctx.clock.now_ms();
        let skip = matches!(
            &*self.last_import_written.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
            Some((k, at)) if *k == key && now - *at < UNCHANGED_REWRITE_MS && self.path.exists()
        );
        if !skip {
            self.persist();
        }
    }

    /// Einzelne Messintervalle bis zu einer Stunde, z. B. bei historischen
    /// Stundendaten. Der Live-Poller setzt eine engere Grenze je nach Takt.
    pub fn update(&self, now_ms: f64, total_w: f64) {
        self.record(now_ms, total_w, 3_600_000);
    }

    fn record(&self, now_ms: f64, total_w: f64, max_gap_ms: i64) {
        if !now_ms.is_finite() || !(1.0..=8.64e15).contains(&now_ms) || !total_w.is_finite() {
            self.lock().1 = true;
            return;
        }
        let at = now_ms as i64;
        let cfg = self.ctx.config.effective();
        let zone = cfg.pointer("/epex/timezone").and_then(Value::as_str).unwrap_or("Europe/Berlin");
        let day = date_in_zone(at, zone);
        let mut g = self.lock();
        let (e, interrupted) = &mut *g;
        let mut start = e.last_ts as i64;
        // Der aus der Datei übernommene Zeitstempel gilt nur, solange die Uhr des Dienstes nicht vor ihm steht. Sonst
        // ging sie beim letzten Lauf oder beim Start vor, und die Bilanz bliebe stehen, bis sie ihn wieder erreicht.
        // Eine nur verspätete Meldung (die Uhr steht nach dem Zeitstempel) setzt den Stand nie zurück.
        let restored = self.restored.load(std::sync::atomic::Ordering::Relaxed);
        if restored && self.ctx.clock.now_ms() < start {
            e.last_ts = 0.0;
            e.last_import_w = None;
            start = 0;
            *interrupted = false;
        }
        if at <= start || e.day.as_ref().is_some_and(|d| d > &day) {
            return;
        }
        if restored {
            self.restored.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        let changed_day = e.day.as_ref() != Some(&day);
        let gap = *interrupted || at - start > max_gap_ms;
        *interrupted = false;
        // Eine Lücke wird aus der Leistung davor und danach geschätzt, solange sie höchstens einen Tag dauert und
        // kein ganzer Tag fehlt (siehe unten). Ohne die Leistung davor (Stand einer älteren Version) bleibt sie offen:
        // Der erste Wert nach dem Ausfall allein sagt nichts über die Zeit davor.
        let whole = (start, at);
        let import_now = if cfg.get("gridPositiveMeans").and_then(Value::as_str) == Some("grid_import") { total_w } else { -total_w };
        let watts = (e.last_import_w.unwrap_or(import_now), import_now);
        let mut estimable = e.last_import_w.is_some() && at - start <= MAX_ESTIMATE_MS;
        if changed_day {
            let midnight = dvhub_types::zones::local_midnight(&day, zone).map_or(at, |m| m.0);
            if let Some(previous) = e.day.clone() {
                // Bei mehreren ausgefallenen Tagen endet der alte Tag an seiner
                // eigenen Ortsmitternacht (auch bei 23 bzw. 25 Stunden).
                let old_end = dvhub_types::zones::add_days(&previous, 1)
                    .and_then(|next| dvhub_types::zones::local_midnight(&next, zone))
                    .map_or(midnight, |m| m.0.min(midnight));
                estimable &= old_end == midnight;
                if start > 0 && !gap {
                    e.integrate(&self.ctx, &cfg, start, midnight, total_w);
                } else if start > 0 && estimable {
                    e.estimate(&self.ctx, &cfg, whole, watts, start, midnight);
                } else if start > 0 {
                    e.missing_seconds += (old_end - start).max(0) as f64 / 1000.0;
                }
                let mut ended = json!({ "day": e.day, "importKwh": fixed(e.import_wh / 1000.0, 4), "exportKwh": fixed(e.export_wh / 1000.0, 4),
                        "costEur": fixed(e.cost_eur, 4), "revenueEur": fixed(e.revenue_eur, 4) });
                e.mark_incomplete(&mut ended);
                self.ctx.events.push("energy_day_end", ended, Severity::Info);
                if start > 0 && old_end < midnight {
                    // Ein Ereignis für den gesamten Ausfall, auch nach großen Uhrsprüngen.
                    self.ctx.events.push(
                        "energy_days_missing",
                        json!({
                            "from":date_in_zone(old_end,zone),"untilExclusive":day,
                            "missingSeconds": (midnight-old_end)/1000
                        }),
                        Severity::Warn,
                    );
                }
            }
            if e.day.is_none()
                && let Some(previous) = e.restored_day.take()
            {
                // Erster Messwert nach einem Neustart über Mitternacht: dieselbe Prüfung wie oben, ohne Tagesabschluss.
                let old_end = dvhub_types::zones::add_days(&previous, 1)
                    .and_then(|next| dvhub_types::zones::local_midnight(&next, zone))
                    .map_or(midnight, |m| m.0.min(midnight));
                estimable &= old_end == midnight;
            }
            if start > 0 {
                // Nie vor den letzten Messwert (eine geänderte Zeitzone kann Mitternacht davor legen).
                start = midnight.max(start);
            }
            *e = Energy { day: Some(day), ..Energy::default() };
        }
        if start > 0 {
            if !gap {
                e.integrate(&self.ctx, &cfg, start, at, total_w);
            } else if estimable {
                e.estimate(&self.ctx, &cfg, whole, watts, start, at);
            } else {
                e.missing_seconds += (at - start) as f64 / 1000.0;
            }
        }
        e.last_ts = at as f64;
        e.last_import_w = Some(import_now);
        drop(g);
        if changed_day {
            self.persist();
        }
        self.publish();
    }

    /// Node `costSummary()`.
    pub fn summary(&self) -> Value {
        let e = self.lock().0.clone();
        let epex = self.ctx.state.get(Slice::Epex);
        let price_now = epex_current_ct(&epex, self.ctx.clock.now_ms());
        let uep = self.ctx.state.get(Slice::UserEnergyPricing);
        let user_now = uep.pointer("/current/importPriceCtKwh").and_then(Value::as_f64);
        let mut out = json!({
            "day": e.day,
            "importWh": fixed(e.import_wh, 3),
            "exportWh": fixed(e.export_wh, 3),
            "importKwh": fixed(e.import_wh / 1000.0, 4),
            "exportKwh": fixed(e.export_wh / 1000.0, 4),
            "costEur": fixed(e.cost_eur, 4),
            "revenueEur": fixed(e.revenue_eur, 4),
            "netEur": fixed(e.revenue_eur - e.cost_eur, 4),
            "priceNowCtKwh": price_now,
            "userImportPriceNowCtKwh": user_now,
        });
        e.mark_incomplete(&mut out);
        out
    }

    fn publish(&self) {
        if let Some(w) = &self.writer {
            w.set(self.summary());
        }
    }

    /// Stand (für Tests).
    pub fn energy(&self) -> Energy {
        self.lock().0.clone()
    }
}

#[async_trait::async_trait]
impl PollCycleListener for EnergyCosts {
    async fn after_poll(&self, cycle: &PollCycle) {
        let m = &cycle.meter;
        let sample = m.get("updatedAt").and_then(Value::as_f64).zip(m.get("grid_total_w").and_then(Value::as_f64));
        let Some((at, total)) = sample.filter(|_| m.get("ok") == Some(&Value::Bool(true))) else {
            self.lock().1 = true;
            return;
        };
        // Ein gemeldeter Fehler trennt sofort (oben). Ohne Fehler gilt erst ein Abstand über
        // [`LIVE_MAX_GAP_MS`] als Messpause.
        self.record(at, total, LIVE_MAX_GAP_MS);
    }
}
