//! Verarbeitung nach Zeitraum: ganzer Bereich und Monat für Monat mit Ablage.

use super::*;

impl HistoryRuntime {
    /// Zeitraum am Stück laden und rechnen (Tag, Woche, Monat). Die Stundenregel braucht den Vortag: Er kommt mit derselben
    /// Abfrage, jede Viertelstunde und jeder Preis wird nur einmal geladen.
    pub(super) async fn process_range(&self, c: &mut Calc<'_>, start: &str, end: &str, hour_based: bool) -> Result<(), HistoryError> {
        let store = &self.deps.store;
        if !hour_based {
            let energy = self.list_energy_slots_for_range(start, end).await?;
            let index = PriceIndex::new(store.list_price_slots(start, end).await?);
            let neg = c.neg_price_affected_for(&energy, &index);
            return accumulate_slots(c, energy, &index, &neg).await;
        }
        let lb_utc = local_midnight_iso(&add_days(&c.range.start_date, -1).unwrap_or_default()).unwrap_or_default();
        let from = parse_ms(start).unwrap_or(0);
        let in_view = |s: &Value| parse_ms(&to_js_string(s.get("ts"))).unwrap_or(0) >= from;
        let with_day_before = store.list_materialized_energy_slots(&lb_utc, end).await?;
        if !with_day_before.iter().any(in_view) {
            // Nur Einzelwerte vorhanden: eigene Zusammenfassung für Zeitraum und Vortag.
            let raw = store.list_aggregated_energy_slots(start, end).await?.unwrap_or_default();
            return self.process_whole_range(c, raw, start, end, true).await;
        }
        let index = PriceIndex::new(store.list_price_slots(&lb_utc, end).await?);
        let neg = c.neg_price_affected_for(&with_day_before, &index);
        accumulate_slots(c, with_day_before.into_iter().filter(in_view).collect(), &index, &neg).await
    }

    /// Abgeschlossener Monat (Monatsansicht): aus der Ablage, sonst rechnen und ablegen; liefert ihn für die Abregelung.
    pub(super) async fn process_closed_month(
        &self,
        c: &mut Calc<'_>,
        r: (&str, &str),
        pricing: &Value,
        hour_based: bool,
        current_date: &str,
    ) -> Result<Option<Value>, HistoryError> {
        let months = month_chunks(&c.range);
        let prefix = format!("v{SUMMARY_CACHE_VERSION}|{}|{}|", c.view, c.range.start_date);
        let mut probe = self.probe_month_cache(c, &months, &prefix, hour_based, pricing, current_date).await;
        if restore_from_cache(c, &months, &mut probe, &prefix).await >= 0 {
            return Ok(probe.curtail);
        }
        self.process_range(c, r.0, r.1, hour_based).await?;
        if c.cacheable
            && let (Some(month), Some(Some(fp)), Some(false)) = (months.first(), probe.chain.first(), probe.empty.first())
            && let Some(gz) = pack_month(c, 0).await
        {
            let _ = self.deps.store.put_history_cache_entry(&format!("{prefix}{}", month.key), fp, &gz).await;
        }
        Ok(probe.curtail)
    }

    /// `processWholeRange(energySlots)`.
    pub(super) async fn process_whole_range(
        &self,
        c: &mut Calc<'_>,
        energy: Vec<Value>,
        start: &str,
        end: &str,
        hour_based: bool,
    ) -> Result<(), HistoryError> {
        let index = PriceIndex::new(self.deps.store.list_price_slots(start, end).await?);
        let neg = if hour_based {
            let lb = add_days(&c.range.start_date, -1).unwrap_or_default();
            let lb_utc = local_midnight_iso(&lb).unwrap_or_default();
            let lb_slots = self.list_energy_slots_for_range(&lb_utc, end).await?;
            let lb_index = PriceIndex::new(self.deps.store.list_price_slots(&lb_utc, end).await?);
            let pre: Vec<Value> = lb_slots
                .into_iter()
                .filter(|s| {
                    let d = local_date(parse_ms(&to_js_string(s.get("ts"))).unwrap_or(0));
                    d >= lb && d < c.range.end_date_exclusive
                })
                .collect();
            c.neg_price_affected_for(&pre, &lb_index)
        } else {
            c.neg_price_affected_for(&energy, &index)
        };
        accumulate_slots(c, energy, &index, &neg).await
    }

    /// `processByMonth()`; liefert die abgeschlossenen Monate für die Abregelung (`curtailSections`).
    pub(super) async fn process_by_month(
        &self,
        c: &mut Calc<'_>,
        start: &str,
        pricing: &Value,
        hour_based: bool,
        current_date: &str,
    ) -> Result<Option<Value>, HistoryError> {
        let months = month_chunks(&c.range);
        let view = c.view.clone();
        let prefix = format!("v{SUMMARY_CACHE_VERSION}|{view}|{}|", c.range.start_date);
        let mut probe = self.probe_month_cache(c, &months, &prefix, hour_based, pricing, current_date).await;
        probe.restore = restore_from_cache(c, &months, &mut probe, &prefix).await;
        if probe.restore < 0 && hour_based {
            self.warm_up_neg_streak(c, start).await?;
        }
        let first = usize::try_from(probe.restore + 1).unwrap_or(0);
        self.process_months(c, &months, &probe, first, &prefix).await?;
        Ok(probe.curtail)
    }

    /// Ablage prüfen: Fingerabdrücke der abgeschlossenen Monate verketten und mit den Ablage-Einträgen vergleichen.
    /// Ein Fehler hier kostet nur die Ablage (alles wird gerechnet), nie die Antwort.
    async fn probe_month_cache(
        &self,
        c: &Calc<'_>,
        months: &[MonthChunk],
        prefix: &str,
        hour_based: bool,
        pricing: &Value,
        current_date: &str,
    ) -> CacheProbe {
        let d = &self.deps;
        let view = c.view.clone();
        let key_of = |m: &MonthChunk| format!("{prefix}{}", m.key);
        let mut chain: Vec<Option<String>> = vec![None; months.len()];
        let mut empty = vec![false; months.len()];
        let mut complete = 0usize;
        let mut entries = None;
        let mut restore: i64 = -1;
        let mut curtail: Option<Value> = None;
        let attempt: Result<(), HistoryError> = async {
            let cms = start_of_month(current_date).unwrap_or_default();
            while complete < months.len() && months[complete].chunk_end <= cms {
                complete += 1;
            }
            if complete == 0 {
                return Ok(());
            }
            let lb_utc = hour_based.then(|| local_midnight_iso(&add_days(&c.range.start_date, -1).unwrap_or_default()).unwrap_or_default());
            let mut bounds: Vec<String> = lb_utc.iter().cloned().collect();
            bounds.extend(months[..complete].iter().map(|m| m.start_utc.clone()));
            bounds.push(months[complete - 1].end_utc.clone());
            let fps = d.store.history_section_fingerprints(&bounds).await?;
            let offset = usize::from(lb_utc.is_some());
            let opt_cfg = (d.optimizer)();
            let mut head = json!({
                "v": SUMMARY_CACHE_VERSION,
                "view": view,
                "rangeStart": c.range.start_date,
                "pricingConfig": pricing,
                "weightedApplicableValueCtKwh": opt(c.weighted_av),
                "evFullCtKwh": opt(c.ev_full),
                "evPartialCtKwh": opt(c.ev_partial),
                "pvCostCtKwh": opt(finite_opt(c.pv_cost)),
                "batteryCostCtKwh": opt(c.battery_cost),
                "negPriceRule": c.neg_rule.to_json(),
                "battery": { "stages": opt_cfg.get("batteryStages").cloned().unwrap_or(Value::Null), "capacityWh": opt_cfg.get("batteryCapacityWh").cloned().unwrap_or(Value::Null) },
                "warmup": if lb_utc.is_some() { fps.first().map_or(Value::Null, |f| json!(f.fp)) } else { Value::Null },
            });
            if let (Some(rev), Value::Object(m)) = (tou_cache_revision(pricing), &mut head) {
                m.insert("touRev".into(), rev);
            }
            if c.provider_tariff {
                head["providerRev"] = json!(PROVIDER_CACHE_REVISION);
            }
            if let Some(fixed) = &c.feed_in.fixed {
                head["fixedFeedIn"] = feed_in::fixed_fingerprint(fixed);
            }
            // Alte Monatsstände ohne letzte geprüfte Stunde sind für
            // stundenbasierte Regeln an Lücken nicht zuverlässig fortsetzbar.
            if hour_based {
                head["negHourRev"] = json!(1);
            }
            let mut link = sha256(&stringify(Some(&head)));
            let mut sections = Vec::with_capacity(complete);
            for i in 0..complete {
                let fp = fps.get(i + offset).cloned().unwrap_or(crate::store::SectionFp { slot_rows: 0.0, fp: String::new() });
                empty[i] = fp.slot_rows == 0.0;
                let mv = c.smv_monthly.get(&months[i].key).cloned().unwrap_or(Value::Null);
                link = sha256(&format!("{link}|{}|{}|{}", months[i].key, fp.fp, stringify(Some(&mv))));
                chain[i] = Some(link.clone());
                // Die Abregelung hängt nur an den Messwerten des Monats, nicht an Tarif, Ansicht oder Vormonaten.
                sections.push(json!({ "startUtc": months[i].start_utc, "endUtc": months[i].end_utc, "dataFp": fp.fp }));
            }
            curtail = Some(Value::Array(sections));
            let e = d.store.get_history_cache_entries(prefix).await?;
            for i in 0..complete {
                if empty[i] {
                    continue;
                }
                match e.get(&key_of(&months[i])) {
                    Some(entry) if Some(&entry.fingerprint) == chain[i].as_ref() => restore = i as i64,
                    _ => break,
                }
            }
            entries = Some(e);
            Ok(())
        }
        .await;
        if attempt.is_err() {
            entries = None;
            restore = -1;
            complete = 0;
            curtail = None;
        }
        CacheProbe { chain, empty, complete, entries, restore, curtail }
    }

    /// Warmlauf für die Negativpreis-Folge: der Vortag vor Beginn des Zeitraums (nur ohne wiederhergestellten Stand).
    async fn warm_up_neg_streak(&self, c: &mut Calc<'_>, start: &str) -> Result<(), HistoryError> {
        let d = &self.deps;
        let lb = add_days(&c.range.start_date, -1).unwrap_or_default();
        let lb_utc = local_midnight_iso(&lb).unwrap_or_default();
        let warm: Vec<Value> = d
            .store
            .list_materialized_energy_slots(&lb_utc, start)
            .await?
            .into_iter()
            .filter(|s| local_date(parse_ms(&to_js_string(s.get("ts"))).unwrap_or(0)) >= lb)
            .collect();
        let idx = PriceIndex::new(d.store.list_price_slots(&lb_utc, start).await?);
        let mut sink = HashMap::new();
        c.feed_neg_price_streak(&warm, &idx, &mut sink);
        Ok(())
    }

    /// Monate rechnen, die nicht aus der Ablage kommen, und die abgeschlossenen in die Ablage schreiben.
    async fn process_months(
        &self,
        c: &mut Calc<'_>,
        months: &[MonthChunk],
        probe: &CacheProbe,
        first: usize,
        prefix: &str,
    ) -> Result<(), HistoryError> {
        let d = &self.deps;
        let (chain, empty, complete) = (&probe.chain, &probe.empty, probe.complete);
        let key_of = |m: &MonthChunk| format!("{prefix}{}", m.key);
        // Messlatte (`dvhub-history`): Die Abfragen des nächsten Monats laufen, während dieser Monat gerechnet wird, und die
        // Ablage schreibt im Hintergrund – Reihenfolge der Rechnung und Ergebnis wie Node.
        let load = |m: &MonthChunk| {
            let store = d.store.clone();
            let (s, e) = (m.start_utc.clone(), m.end_utc.clone());
            tokio::spawn(async move {
                let energy = store.list_materialized_energy_slots(&s, &e).await?;
                if energy.is_empty() {
                    return Ok::<_, crate::pg::DbError>((energy, Vec::new()));
                }
                let prices = store.list_price_slots(&s, &e).await?;
                Ok((energy, prices))
            })
        };
        let joined = |r: Result<crate::pg::DbResult<(Vec<Value>, Vec<Value>)>, tokio::task::JoinError>| -> Result<(Vec<Value>, Vec<Value>), HistoryError> {
            r.map_err(|e| HistoryError(e.to_string()))?.map_err(HistoryError::from)
        };
        let mut writes = Vec::new();
        let mut next = months.get(first).map(load);
        for (i, month) in months.iter().enumerate().skip(first) {
            let Some(pending) = next.take() else { break };
            next = months.get(i + 1).map(load);
            let before = c.slots.len();
            let (ms, prices) = joined(pending.await)?;
            if ms.is_empty() {
                continue;
            }
            let index = PriceIndex::new(prices);
            let neg = c.neg_price_affected_for(&ms, &index);
            accumulate_slots(c, ms, &index, &neg).await?;
            if i < complete
                && c.cacheable
                && let Some(fp) = chain[i].as_ref()
                && !empty[i]
                && let Some(gz) = pack_month(c, before).await
            {
                let (store, key, fp) = (d.store.clone(), key_of(month), fp.clone());
                writes.push(tokio::spawn(async move {
                    let _ = store.put_history_cache_entry(&key, &fp, &gz).await;
                }));
            }
            tokio::task::yield_now().await;
        }
        if let Some(p) = next {
            p.abort();
        }
        for w in writes {
            let _ = w.await;
        }
        Ok(())
    }
}

/// Rechenstufe für Anlagen mit Anbieter-Tarif im Kopf der Monatsablage; andere Anlagen rechnen nichts neu.
/// 1: 1.1.0 legte Monate auch ab, wenn die Anbieterpreise nach einem Neustart noch nicht geladen waren (gerechnet mit
/// Ersatzpreisen), unter demselben Prüfwert wie mit geladenen Preisen. Diese Einträge gelten nicht mehr.
pub(super) const PROVIDER_CACHE_REVISION: u32 = 1;

/// Rechenstufe der Zeitzonen-Auswertung (A-P14-23) im Kopf der Monatsablage. Erhöhen, wenn sich die Rechnung für
/// Tarife mit Bändern ändert; vor Z5 abgelegte Monate (Bänder als Festpreis gerechnet) werden so neu gerechnet.
/// 2: Standard-Zone getrennt von Bändern gleicher Beschriftung, Vergleichsquelle je Zeitraum (Codex-Runde 2).
/// 3: Vergleichs-Grundgebühr abgelaufener Zonen-Zeiträume nach Kennung und Beginn (Codex dev/1.1).
pub(super) const TOU_CACHE_REVISION: u32 = 3;

/// `Some(Rechenstufe)`, wenn die Preis-Einstellung Bänder hat (Standard-Tarif oder ein Zeitraum), sonst `None` (Kopf wie
/// Node).
pub(super) fn tou_cache_revision(pricing: &Value) -> Option<Value> {
    let non_empty = |v: &Value| v.get("timeBands").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
    let any = non_empty(pricing) || pricing.get("periods").and_then(Value::as_array).is_some_and(|ps| ps.iter().any(non_empty));
    any.then(|| json!(TOU_CACHE_REVISION))
}

/// Monatsabschnitte des Zeitraums.
fn month_chunks(range: &ViewRange) -> Vec<MonthChunk> {
    let mut months: Vec<MonthChunk> = Vec::new();
    let mut cursor = start_of_month(&range.start_date).unwrap_or_default();
    while cursor < range.end_date_exclusive {
        let me = normalize_view_range("month", &cursor, "").map(|r| r.end_date_exclusive).unwrap_or_default();
        let cs = if cursor < range.start_date { range.start_date.clone() } else { cursor.clone() };
        let ce = if me < range.end_date_exclusive { me.clone() } else { range.end_date_exclusive.clone() };
        months.push(MonthChunk {
            key: cursor[..7].to_string(),
            start_utc: local_midnight_iso(&cs).unwrap_or_default(),
            end_utc: local_midnight_iso(&ce).unwrap_or_default(),
            chunk_end: ce,
        });
        cursor = me;
    }
    months
}

/// Ergebnis der Ablage-Prüfung (`processByMonth`: `chain`, `empty`, `complete`, `entries`, `restoreUpTo`, `curtail`).
pub(super) struct CacheProbe {
    pub(super) chain: Vec<Option<String>>,
    pub(super) empty: Vec<bool>,
    pub(super) complete: usize,
    pub(super) entries: Option<HashMap<String, crate::store::CacheEntry>>,
    pub(super) restore: i64,
    pub(super) curtail: Option<Value>,
}

/// Viertelstunden anreichern und summieren. Gibt zwischendurch ab: auf einem Kern dauert ein Monat viele Sekunden, die
/// Regelung läuft auf denselben Threads.
async fn accumulate_slots(
    c: &mut Calc<'_>,
    energy: Vec<Value>,
    index: &PriceIndex,
    neg: &HashMap<String, bool>,
) -> Result<(), HistoryError> {
    for (i, s) in energy.into_iter().enumerate() {
        if i % SLOTS_PER_TURN == SLOTS_PER_TURN - 1 {
            tokio::task::yield_now().await;
        }
        let m = as_obj(s);
        if !c.in_range(ms_of(&m)) {
            continue;
        }
        let e = c.enrich(m, index, neg);
        c.accumulate(e);
    }
    Ok(())
}

/// Stand aus der Ablage wiederherstellen; liefert den letzten wiederhergestellten Monat (`-1` = keiner oder kaputt).
async fn restore_from_cache(c: &mut Calc<'_>, months: &[MonthChunk], probe: &mut CacheProbe, prefix: &str) -> i64 {
    let mut entries = probe.entries.take().unwrap_or_default();
    let Ok(last) = usize::try_from(probe.restore) else { return -1 };
    // Den Rechenstand braucht nur der letzte Monat.
    let wanted: Vec<usize> = (0..=last).filter(|i| !probe.empty[*i]).collect();
    let jobs: Vec<(usize, Vec<u8>)> =
        wanted.iter().filter_map(|i| entries.remove(&format!("{prefix}{}", months[*i].key)).map(|e| (*i, e.payload))).collect();
    if jobs.len() != wanted.len() {
        return -1;
    }
    // Eigener Thread: ein voller Monat braucht auf kleinen Geräten Sekunden.
    match tokio::task::spawn_blocking(move || parse_cache_payloads(jobs, last)).await {
        Ok(Some((slots, Some(st)))) => {
            // Ohne `normalize_numbers`: `jn` legt ganze Zahlen schon als Ganzzahl an, serde liest dieselben Zahlen-Arten zurück
            // (auch aus älteren Einträgen mit JS-Zahlentext; Vergleichslauf bytegleich).
            c.restore_state(&st);
            c.slots.extend(slots);
            probe.restore
        }
        _ => -1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Codex dev/1.1 Runde 1 (P2): Die Vergleichs-Grundgebühr abgelaufener Zonen-Zeiträume mit doppelter Kennung kommt
    /// seit 6d6ff442 aus Kennung und Beginn; vorher abgelegte Monate (alte Gebühr) müssen neu gerechnet werden.
    #[test]
    fn rechenstufe_nach_gebuehren_korrektur() {
        let band = json!([{ "id": "n", "start": "02:00", "end": "06:00", "priceCtKwh": 25.0 }]);
        assert_eq!(tou_cache_revision(&json!({ "mode": "fixed", "timeBands": band })), Some(json!(3)));
    }

    /// Codex-Runde 1 (P2): Mit Bändern trägt der Kopf der Monatsablage eine eigene Rechenstufe, damit Monate, die vor Z5
    /// (Zeitzonen-Tarif als Festpreis) abgelegt wurden, neu gerechnet werden; ohne Bänder bleibt der Kopf wie Node.
    #[test]
    fn rechenstufe_nur_mit_baendern() {
        let band = json!([{ "id": "n", "start": "02:00", "end": "06:00", "priceCtKwh": 25.0 }]);
        assert_eq!(tou_cache_revision(&json!({ "mode": "fixed", "timeBands": band })), Some(json!(TOU_CACHE_REVISION)));
        assert_eq!(
            tou_cache_revision(&json!({ "periods": [{ "mode": "fixed" }, { "timeBands": band }] })),
            Some(json!(TOU_CACHE_REVISION))
        );
        assert_eq!(tou_cache_revision(&json!({ "mode": "fixed", "timeBands": [] })), None);
        assert_eq!(tou_cache_revision(&json!({ "mode": "dynamic", "periods": [{ "mode": "fixed" }] })), None);
    }
}
