//! Weiche Reserve (A-P09-46): macht aus Reserve-Fenstern, Preisen und dem letzten Plan die Vorkommen für
//! `eos_ohmrakel::softreserve`. Rust-Umsetzung zu Akkudoktor-EOS #1689 mit DVhub-Tarifstufen.
//!
//! - Die Automatik bewertet eine gespeicherte kWh nach dem Preisunterschied im Plan und den Verlusten.
//!   Deckt die Preisspanne die Verluste nicht, füllt nur PV die Reserve.
//! - Das laufende Vorkommen wird nur gelockert, soweit ungeplanter Verbrauch die Reserve angegriffen hat
//!   ([`Memory`]), und nur bis zum Ende der nächsten günstigen Zeit, in der das Nachladen möglich ist.
use super::resolve::{Resolve, TimeGrid, fl, fls};
use serde_json::{Value, json};

/// Älter als das ist der letzte Plan keine Erwartung für jetzt mehr.
const MAX_PLAN_AGE_S: f64 = 3.0 * 3600.0;

/// Index in der Konfiguration und tatsächlicher Fensterbeginn in UTC-Sekunden.
pub(super) type WindowKey = (usize, i64);

/// Abgesenkter Boden eines Fensters und sein Ablauf [Unix-Sekunden]: das Ende der nächsten günstigen Zeit, in der
/// nachgeladen werden kann. Danach gilt wieder der eingestellte Wert, auch wenn das Fenster zwischendurch von einem
/// vorrangigen verdeckt war.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Lowered {
    pub floor: f64,
    pub until_s: f64,
}

impl Lowered {
    /// Boden zum Zeitpunkt `t_s` bei eingestelltem Wert `full`.
    pub(super) fn at(self, t_s: i64, full: f64) -> f64 {
        if (t_s as f64) < self.until_s { self.floor.min(full) } else { full }
    }
}

/// Boden aus allen Stufen, die zum Zeitpunkt `t_s` noch laufen.
pub(super) fn floor_at(steps: &[Lowered], t_s: i64, full: f64) -> f64 {
    steps.iter().fold(full, |floor, step| step.at(t_s, floor))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct WindowMemory {
    pub active: Option<WindowKey>,
    /// Stufen des laufenden Fensters aus der Zeit vor einer Unterbrechung.
    pub resumed: Vec<Lowered>,
    /// Stufen je Fenster für die Zeit, in der ein vorrangiges es verdeckt. Mehrere Senkungen laufen einzeln ab.
    pub floors: std::collections::BTreeMap<WindowKey, Vec<Lowered>>,
    /// Beginn des vorrangigen Fensters, das das laufende als Nächstes verdeckt [Unix-Sekunden].
    pub hidden_from_s: Option<f64>,
}

impl WindowMemory {
    /// Merkt den Stand des laufenden Fensters `key` mit eingestelltem Wert `full`: Die Stufen von vor einer
    /// Unterbrechung laufen weiter, die Senkung dieses Laufs um `drawn` Punkte kommt bis `until_s` dazu.
    /// `cap`: Obergrenze des neuen Bodens (der Ladestand, wenn es keinen letzten Plan gibt).
    pub(super) fn remember(&mut self, key: WindowKey, full: f64, drawn: f64, until_s: Option<f64>, min_soc: f64, cap: f64) {
        let lower = |floor: f64| (floor - drawn).max(min_soc);
        let until_s = until_s.unwrap_or(f64::INFINITY);
        let mut steps = self.resumed.clone();
        if drawn > 0.0 {
            steps.extend(self.resumed.iter().map(|old| Lowered { floor: lower(old.floor), until_s: old.until_s.min(until_s) }));
        }
        steps.push(Lowered { floor: lower(full).min(cap), until_s });
        // Nur Stufen behalten, die tiefer liegen als alle länger laufenden: sonst verdoppelte jede Senkung die Liste.
        steps.sort_by(|a, b| b.until_s.total_cmp(&a.until_s).then(a.floor.total_cmp(&b.floor)));
        let mut lowest = f64::INFINITY;
        steps.retain(|step| {
            let lower = step.floor < lowest;
            lowest = lowest.min(step.floor);
            lower
        });
        self.floors.insert(key, steps);
    }

    /// Ob das Fenster `key` seit dem Lauf dieses Merkzettels bis `t_s` ohne Unterbrechung lief. Fiel ein vorrangiges
    /// Fenster ganz zwischen zwei Läufe, gelten wie nach jeder Unterbrechung die gemerkten Stufen.
    pub(super) fn uninterrupted(&self, key: WindowKey, t_s: f64) -> bool {
        self.active == Some(key) && self.hidden_from_s.is_none_or(|hidden| t_s < hidden)
    }
}

/// Was ein Lauf über die Reserve eines Akkus für den nächsten merkt. Geht bei einem Neustart verloren.
#[derive(Clone, Debug, PartialEq)]
pub struct Memory {
    /// Reserve-Einstellung und Akku, für die es gilt; ändert sich etwas, beginnt alles neu.
    pub signature: String,
    pub(super) windows: WindowMemory,
    /// Reserve, die ungeplanter Verbrauch im laufenden Abschnitt aufgebraucht hat [Prozentpunkte].
    pub drawn_pct: f64,
    /// Abweichung vor Rundung und Begrenzung, einschließlich Gutschrift für Mehrertrag.
    pub balance_pct: f64,
    /// Stand bei Nutzung aller freigegebenen Entladungen, mit den Zeiten aus `expected`.
    pub allowed: Vec<f64>,
    /// Ende des Abschnitts, bis zu dem `drawn_pct` gilt [Unix-Sekunden].
    pub until_s: f64,
    /// Ablauf dieser Senkung über das ganze Fenster, auch hinter einem vorrangigen [Unix-Sekunden]; `None` ohne Senkung.
    pub(super) window_until_s: Option<f64>,
    /// Ladestand laut Plan: (Unix-Sekunden, %).
    pub expected: Vec<(f64, f64)>,
}

impl Memory {
    pub(super) fn usable(&self, signature: &str, now: f64) -> bool {
        self.signature == signature && self.expected.first().is_some_and(|(t, _)| (0.0..=MAX_PLAN_AGE_S).contains(&(now - t)))
    }

    /// Vom letzten Plan erwarteter Ladestand zu einem Zeitpunkt; `None` außerhalb des Plans.
    fn expected_at(&self, t_s: f64) -> Option<f64> {
        self.interpolate(t_s, false)
    }

    /// Unteres Ende des erwarteten Bereichs: Plan oder Stand bei Nutzung der Entladefreigabe, je nachdem, was tiefer
    /// liegt. Ohne Freigabe-Kurs der Plan; `None` außerhalb des Plans.
    fn lowest_expected_at(&self, t_s: f64) -> Option<f64> {
        let planned = self.expected_at(t_s)?;
        Some(self.interpolate(t_s, true).map_or(planned, |allowed| planned.min(allowed)))
    }

    fn interpolate(&self, t_s: f64, allowed: bool) -> Option<f64> {
        let right = self.expected.partition_point(|(t, _)| *t <= t_s);
        let (t0, s0) = *self.expected.get(right.checked_sub(1)?)?;
        let s0 = if allowed { *self.allowed.get(right - 1)? } else { s0 };
        match self.expected.get(right) {
            Some((t1, s1)) => {
                let s1 = if allowed { *self.allowed.get(right)? } else { *s1 };
                Some(s0 + (s1 - s0) * (t_s - t0) / (t1 - t0))
            }
            None => (t0 == t_s).then_some(s0),
        }
    }
}

/// Wert einer fehlenden kWh in EUR gemäß #1689. Preise und Einspeisevergütung stehen in EUR/Wh.
/// Bei ausreichender Spanne liegt er zwischen dem günstigsten Nachladen einschließlich Verlusten
/// und dem teuersten Bezug. Andernfalls lohnt höchstens das Speichern von Solarüberschuss.
fn auto_value(prices: &[f64], tariffs: &[f64], charge: f64, discharge: f64) -> f64 {
    let known = || prices.iter().copied().filter(|p| p.is_finite());
    let Some(low) = known().reduce(f64::min) else { return 0.0 };
    let high = known().fold(low, f64::max);
    let refill = low / (charge * discharge);
    if high > refill {
        return f64::midpoint(refill, high).max(0.0) * 1000.0;
    }
    let export = tariffs.iter().copied().filter(|p| p.is_finite()).fold(0.0, f64::max);
    if export < low { f64::midpoint(export, low) / charge * 1000.0 } else { 0.0 }
}

/// EOS gibt den Wert in EUR/kWh an. Fehlend oder „auto“ wählt die Tarifautomatik.
pub fn reserve_value(setting: Option<&Value>) -> Result<Option<f64>, Resolve> {
    let Some(setting) = setting else { return Ok(None) };
    if setting.as_str().is_some_and(|s| s.trim().eq_ignore_ascii_case("auto")) {
        return Ok(None);
    }
    let value = setting.as_f64().or_else(|| setting.as_str()?.trim().parse().ok());
    match value {
        Some(v) if v.is_finite() && v >= 0.0 => Ok(Some(v)),
        _ => Err(Resolve::Invalid("battery_reserve_value must be auto or a finite non-negative price in EUR/kWh.".into())),
    }
}

/// Ein Akku mit weicher Reserve.
pub struct Battery<'a> {
    /// Manueller Reservewert in EUR/kWh. Ohne Vorgabe gilt die Automatik.
    pub fixed_value: Option<f64>,
    pub signature: String,
    /// Reserve je Steuer-Slot [%], schon im erlaubten Bereich; `None` außerhalb der Fenster.
    pub percent: &'a [Option<f64>],
    /// `linked[s]`: Slot `s` und `s + 1` gehören zu demselben Vorkommen.
    pub linked: &'a [bool],
    /// Letzte Slotgrenze des laufenden Fensters, auch hinter Abschnitten, in denen ein vorrangiges es verdeckt;
    /// 0 ohne laufendes Fenster.
    pub window_last: usize,
    /// Je Slot, ob dort das laufende Fenster gilt (nicht von einem vorrangigen verdeckt); leer ohne laufendes Fenster.
    pub own: &'a [bool],
    pub min_soc_pct: f64,
    pub soc_pct: f64,
    /// `false`: Es gibt keinen Messwert, `soc_pct` ist ein Ersatz.
    pub soc_known: bool,
    pub capacity_wh: f64,
    /// Höchste Leistung, mit der Netzladen den Ladestand erhöht [W].
    pub refill_w: f64,
    /// Vom Netz in den Akku.
    pub charging_efficiency: f64,
    /// Vom Akku ins Haus, bester Punkt der Kurve.
    pub discharging_efficiency: f64,
}

/// Ergebnis: Eingabe des Kerns und der Merkzettel ohne die erwarteten Ladestände (die kennt erst der fertige Plan).
pub struct Resolved {
    pub json: Value,
    pub memory: Option<Memory>,
    /// Bis wann das laufende Vorkommen in diesem Lauf abgesenkt ist [Unix-Sekunden]; `None` ohne Absenkung.
    pub(super) lowered_until_s: Option<f64>,
}

/// Ein Vorkommen vor der Auflösung: erste Slotgrenze und Reserve je Grenze.
struct Part {
    first: usize,
    floor: Vec<f64>,
}

impl Part {
    fn last(&self) -> usize {
        self.first + self.floor.len() - 1
    }
}

/// Vorkommen aus Slots: zusammenhängende Slots eines Vorkommens; an einer Grenze gilt die höhere Reserve der Slots daneben.
fn occurrences(percent: &[Option<f64>], linked: &[bool]) -> Vec<Part> {
    let mut parts: Vec<Part> = Vec::new();
    for (slot, floor) in percent.iter().enumerate() {
        let Some(floor) = *floor else { continue };
        let continues = slot > 0 && percent[slot - 1].is_some() && linked[slot - 1];
        match parts.last_mut().filter(|_| continues) {
            Some(part) => {
                let edge = part.floor.len() - 1;
                part.floor[edge] = part.floor[edge].max(floor);
                part.floor.push(floor);
            }
            None => parts.push(Part { first: slot, floor: vec![floor, floor] }),
        }
    }
    parts
}

/// Zeitpunkt einer Slotgrenze; Grenze 0 ist der Zeitpunkt der Planung.
fn boundary_s(grid: &TimeGrid, boundary: usize) -> f64 {
    if boundary == 0 { grid.observation_ms as f64 / 1000.0 } else { grid.slot_start_s(boundary as i64) as f64 }
}

/// Ende der nächsten günstigen Zeit, in der `missing_wh` zu höchstens `highest_price` nachgeladen werden kann; ohne eine
/// solche das Ende des Vorkommens.
fn refill_end(grid: &TimeGrid, prices: &[f64], highest_price: f64, last: usize, missing_wh: f64, refill_w: f64) -> usize {
    if refill_w <= 0.0 {
        return last;
    }
    let needed_s = missing_wh / refill_w * 3600.0;
    let mut begin: Option<usize> = None;
    for slot in 0..=last {
        if slot < last && prices.get(slot).is_some_and(|p| *p < highest_price) {
            begin.get_or_insert(slot);
        } else if let Some(from) = begin.take()
            && boundary_s(grid, slot) - boundary_s(grid, from) >= needed_s - 1.0
        {
            return slot;
        }
    }
    last
}

/// Teilt ein Vorkommen an den Wechseln von `lowered` (je Slot) und senkt die betroffenen Abschnitte mit `lower`.
fn lower_slots(part: &Part, lowered: impl Fn(usize) -> bool, lower: impl Fn(f64) -> f64) -> Vec<Part> {
    let mut out = Vec::new();
    let mut from = part.first;
    for slot in part.first..part.last() {
        let next = slot + 1;
        if next == part.last() || lowered(next) != lowered(slot) {
            let floor = &part.floor[from - part.first..=next - part.first];
            let floor = if lowered(slot) { floor.iter().map(|f| lower(*f)).collect() } else { floor.to_vec() };
            out.push(Part { first: from, floor });
            from = next;
        }
    }
    out
}

/// Preis und Vorkommen der weichen Reserve für die Steuer-Slots des aktuellen Laufs.
pub fn resolve(
    grid: &TimeGrid,
    battery: &Battery<'_>,
    prices: &[f64],
    tariffs: &[f64],
    memory: Option<&Memory>,
) -> Result<Resolved, Resolve> {
    let charge = battery.charging_efficiency;
    let discharge = battery.discharging_efficiency;
    if !(charge > 0.0 && discharge > 0.0) {
        return Err(Resolve::Invalid("The soft reserve needs positive battery efficiencies.".into()));
    }
    let value = battery.fixed_value.unwrap_or_else(|| auto_value(prices, tariffs, charge, discharge));
    let highest_price = value * charge * discharge / 1000.0;
    let mut parts = occurrences(battery.percent, battery.linked);
    let now = boundary_s(grid, 0);
    let mut drawn = 0.0;
    let mut balance = 0.0;
    let mut until_s = now;
    let mut lowered_until_s = None;
    let mut window_until_s = None;
    if let Some(current) = parts.first().filter(|p| p.first == 0) {
        let last = current.last();
        let per_pct = battery.capacity_wh / 100.0;
        let end_for = |missing: f64| refill_end(grid, prices, highest_price, last, missing * per_pct, battery.refill_w);
        let floor_now = current.floor[0];
        let below = (floor_now - battery.soc_pct).max(0.0);
        let known = memory.filter(|m| battery.soc_known && m.usable(&battery.signature, now));
        if let Some(memory) = known
            && let Some(expected) = memory.expected_at(now)
        {
            let before = if now < memory.until_s { memory.balance_pct } else { 0.0 };
            // Die Regelung kann dem Halteplan oder der Entladefreigabe folgen. Nur außerhalb
            // dieses Bereichs ist Verbrauch bzw. Ertrag ungeplant.
            let allowed = memory.interpolate(now, true).unwrap_or(expected);
            let missing = battery.soc_pct.clamp(expected.min(allowed), expected.max(allowed)) - battery.soc_pct;
            balance = if missing > 0.0 {
                // Nur was die Reserve trifft: Verbrauch aus dem Teil, der laut Plan über ihr geblieben wäre, zählt nicht.
                // Gemessen wird wie `missing` vom unteren Kurs: Wer der Entladefreigabe folgt, hat nur den Raum
                // zwischen ihr und der Reserve (sonst bliebe der Boden über dem Messwert).
                let end = end_for(below.max(before + missing));
                let spare = (0..=end)
                    .filter_map(|b| Some(memory.lowest_expected_at(boundary_s(grid, b))? - current.floor[b]))
                    .fold(f64::INFINITY, f64::min);
                before.max((before + missing).min(missing - spare))
            } else {
                before + missing
            };
            // Erst mehr als ein Prozentpunkt über alle Läufe zählt. Auch negative Reste
            // bleiben erhalten, damit gerundete Messungen nicht in eine Richtung driften.
            drawn = if balance > 1.0 { balance } else { 0.0 };
            if balance != 0.0 {
                // Läuft schon eine Senkung, rückt ihr Ende nur nach vorn. In der laufenden günstigen Zeit reicht deren
                // Rest oft nicht mehr; ein neues Ende wanderte dann mit jedem Lauf.
                let end_s = boundary_s(grid, end_for(below.max(drawn)));
                until_s = if before != 0.0 { end_s.min(memory.until_s) } else { end_s };
            }
        }
        // Liegt der Akku schon unter der Reserve (auch nach einem Neustart), ist das Vergangenheit: Bis zur nächsten
        // günstigen Zeit zählt nur, was noch tiefer geht. Danach gilt die volle Reserve wieder.
        if drawn > 0.0 || below > 0.0 {
            let end = if drawn > 0.0 { (1..=last).find(|b| boundary_s(grid, *b) >= until_s - 0.5).unwrap_or(last) } else { end_for(below) };
            // Endet der sichtbare Abschnitt vor dem Fenster, weil ein vorrangiges es verdeckt, zählt für den Ablauf
            // die günstige Zeit im ganzen Fenster: sonst wäre die Absenkung beim Weiterlaufen schon abgelaufen.
            // Endet er, weil eine ältere Senkung abläuft, endet auch diese dort: Der nächste Lauf kennt sie nicht mehr.
            let interrupted = battery.window_last > last && battery.own.get(last) == Some(&false);
            let mut expiry = if end == last && interrupted {
                refill_end(grid, prices, highest_price, battery.window_last, below.max(drawn) * per_pct, battery.refill_w)
            } else {
                end
            };
            // Wie im sichtbaren Abschnitt: Läuft die Senkung schon, rückt auch dieser Ablauf nur nach vorn. Ein Rest
            // unter einem Prozentpunkt ist keine Senkung und legt nichts fest.
            let mut established = false;
            if let Some(before_s) = known.filter(|m| now < m.until_s).and_then(|m| m.window_until_s)
                && before_s <= boundary_s(grid, expiry)
            {
                expiry = (end..=expiry).find(|b| boundary_s(grid, *b) >= before_s - 0.5).unwrap_or(expiry);
                established = true;
            }
            lowered_until_s = Some(boundary_s(grid, expiry));
            // Das Ende der Vorschau ist kein Ablauf: Der nächste Lauf sieht weiter und rechnet neu. Ein schon
            // festgelegter Ablauf bleibt, auch wenn die Vorschau jetzt genau dort endet.
            window_until_s = lowered_until_s.filter(|_| drawn > 0.0 && (established || expiry < battery.percent.len()));
            let lower = |f: f64| (f - drawn).max(battery.min_soc_pct.min(f));
            let rest = Part { first: end, floor: current.floor[end..].to_vec() };
            let now_part = Part { first: 0, floor: current.floor[..=end].iter().map(|f| lower(*f)).collect() };
            let mut split_parts = vec![now_part];
            if end < last {
                split_parts.push(rest);
            }
            // Abschnitte desselben Fensters hinter einem vorrangigen tragen dieselbe Senkung bis zum Ablauf: sonst
            // plante der Lauf dort mit der vollen Reserve, obwohl sie beim Weiterlaufen gesenkt ist.
            if drawn > 0.0 && expiry > last {
                let lowered = |slot: usize| slot < expiry && battery.own.get(slot).is_some_and(|own| *own);
                split_parts.extend(parts.drain(1..).flat_map(|part| lower_slots(&part, lowered, lower)));
            }
            parts.splice(0..1, split_parts);
        }
    }
    let json = json!({
        "value_eur_per_kwh": fl(value),
        "max_charge_price_eur_per_kwh": fl(highest_price * 1000.0),
        "occurrences": parts.iter().map(|p| json!({"first": p.first, "floor_pct": fls(&p.floor)})).collect::<Vec<_>>(),
    });
    let memory = battery.soc_known.then(|| Memory {
        signature: battery.signature.clone(),
        windows: WindowMemory::default(),
        drawn_pct: drawn,
        balance_pct: balance,
        until_s,
        window_until_s,
        expected: Vec::new(),
        allowed: Vec::new(),
    });
    Ok(Resolved { json, memory, lowered_until_s })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::resolve::ReserveIn;
    use super::*;

    const HOUR: i64 = 3600;
    // 09.12.2026 00:00 Berlin
    const DAY0: i64 = 1_796_770_800;

    #[test]
    fn reservewert_automatisch_oder_endlicher_preis() {
        assert_eq!(reserve_value(None).unwrap(), None);
        assert_eq!(reserve_value(Some(&json!(" auto "))).unwrap(), None);
        for value in [json!(0.2), json!("0.2")] {
            assert_eq!(reserve_value(Some(&value)).unwrap(), Some(0.2));
        }
        for value in [json!(-1), json!("NaN"), json!("inf"), json!(false), Value::Null] {
            assert!(reserve_value(Some(&value)).is_err());
        }
    }

    fn grid(hour: i64) -> TimeGrid {
        TimeGrid {
            interval: HOUR,
            start_s: DAY0 + hour * HOUR,
            observation_ms: (DAY0 + hour * HOUR) * 1000,
            origin_s: DAY0,
            first: hour as usize,
            control: 24,
            requested_tail: 0,
            prediction_hours: 48,
            configured_tail: 0,
            tz: "Europe/Berlin".into(),
        }
    }

    /// Vorkommen der Fenster `(Beginn, Dauer in Stunden, Wert)` über 48 Stunden ab Mitternacht: (erste, letzte Grenze).
    fn spans(windows: &[(&str, i64, f64)]) -> Vec<(usize, usize)> {
        let list: Vec<Value> =
            windows.iter().map(|(start, h, v)| json!({"start_time": start, "duration": format!("{h} hours"), "value": v})).collect();
        let ws = ReserveIn::windows(Some(&json!({"windows": list}))).unwrap();
        let r = ReserveIn { start_s: DAY0, interval: HOUR, slots: 48, tz: "Europe/Berlin".into() };
        occurrences(&r.slot_percents(&ws, None), &r.linked_slots(&ws, None)).iter().map(|p| (p.first, p.last())).collect()
    }

    #[test]
    fn vorrang_unterbricht_nur_das_aktuelle_fenster() {
        for priority in [json!(70), Value::Null] {
            let ws = ReserveIn::windows(Some(&json!({"windows":[
                {"start_time":"12:00", "duration":"1 hour", "value":priority},
                {"start_time":"06:00", "duration":"16 hours", "value":50}
            ]})))
            .unwrap();
            let at = |hour, slots, prev: Option<&WindowMemory>| {
                ReserveIn { start_s: DAY0 + hour * HOUR, interval: HOUR, slots, tz: "Europe/Berlin".into() }.soft_windows(&ws, None, prev)
            };
            let (_, mut morning) = at(11, 1, None);
            morning.floors.insert(morning.active.unwrap(), vec![Lowered { floor: 40.0, until_s: f64::INFINITY }]);
            for slots in [1, 24] {
                let (now, noon) = at(12, slots, Some(&morning));
                assert_eq!(now[0], priority.as_f64());
                if slots > 1 {
                    assert_eq!(now[1], Some(40.0));
                }
                let (after, resumed) = at(13, 24, Some(&noon));
                assert_eq!(after[0], Some(40.0));
                assert_eq!(after[17], Some(50.0), "neuer Tag");
                assert_eq!(at(14, 1, Some(&resumed)).0[0], Some(40.0));
            }
        }
    }

    /// Review 17.12.: Die Absenkung läuft auch nach einer Unterbrechung zum Ende der günstigen Zeit ab.
    #[test]
    fn absenkung_laeuft_nach_einer_unterbrechung_ab() {
        let ws = ReserveIn::windows(Some(&json!({"windows":[
            {"start_time":"12:00", "duration":"1 hour", "value":70},
            {"start_time":"06:00", "duration":"16 hours", "value":50}
        ]})))
        .unwrap();
        let at = |hour, slots, prev: Option<&WindowMemory>| {
            ReserveIn { start_s: DAY0 + hour * HOUR, interval: HOUR, slots, tz: "Europe/Berlin".into() }.soft_windows(&ws, None, prev)
        };
        // Um 11 Uhr auf 40 % abgesenkt, nachgeladen wird in der günstigen Stunde bis 15 Uhr.
        let (_, mut morning) = at(11, 1, None);
        morning.floors.insert(morning.active.unwrap(), vec![Lowered { floor: 40.0, until_s: (DAY0 + 15 * HOUR) as f64 }]);
        let (now, noon) = at(12, 12, Some(&morning));
        assert_eq!(now[..4], [Some(70.0), Some(40.0), Some(40.0), Some(50.0)], "verdeckt: 13 und 14 Uhr abgesenkt, ab 15 Uhr voll");
        let (after, resumed) = at(13, 12, Some(&noon));
        assert_eq!(after[..3], [Some(40.0), Some(40.0), Some(50.0)], "weiterlaufend");
        let (later, _) = at(15, 1, Some(&at(14, 1, Some(&resumed)).1));
        assert_eq!(later[0], Some(50.0), "nach Ablauf gilt wieder der eingestellte Wert");
        // Ein nie abgesenktes Fenster vererbt keinen Ablauf an eine spätere Absenkung.
        let (_, plain) = at(11, 1, None);
        let (_, hidden) = at(12, 1, Some(&plain));
        assert_eq!(at(13, 1, Some(&hidden)).1.resumed, []);
    }

    /// Review 17.12.: Der Ablauf rechnet mit der günstigen Zeit im ganzen Fenster, nicht nur bis zum Vorrang-Fenster.
    #[test]
    fn ablauf_reicht_ueber_ein_vorrangiges_fenster() {
        // 11 Uhr, Fenster 06–22 Uhr mit 50 %, von 12 bis 13 Uhr gilt vorrangig 70 %. Günstig ist es von 12 bis 16 Uhr.
        let percent: Vec<Option<f64>> = (11..35).map(|h| (h < 22).then_some(if h == 12 { 70.0 } else { 50.0 })).collect();
        let linked: Vec<bool> = percent.windows(2).map(|w| w[0].is_some() && w[0] == w[1]).collect();
        let prices: Vec<f64> = (11..35_i64)
            .map(|h| {
                let ct = if (12..16).contains(&(h % 24)) { 20.0 } else { 40.0 };
                ct / 100_000.0
            })
            .collect();
        let own: Vec<bool> = (11..35).map(|h| h < 22 && h != 12).collect();
        let until = |window_last| {
            let battery = Battery {
                signature: "a".into(),
                fixed_value: None,
                percent: &percent,
                linked: &linked,
                window_last,
                own: &own,
                min_soc_pct: 10.0,
                soc_pct: 40.0,
                soc_known: true,
                capacity_wh: 10_000.0,
                refill_w: 2500.0,
                charging_efficiency: 0.9,
                discharging_efficiency: 0.9,
            };
            let r = resolve(&grid(11), &battery, &prices, &[], None).unwrap();
            (r.lowered_until_s.unwrap() as i64 - DAY0) / HOUR
        };
        assert_eq!(until(0), 12, "nur der sichtbare Abschnitt bis zum Vorrang-Fenster");
        assert_eq!(until(11), 16, "günstige Zeit im ganzen Fenster");
    }

    const WINDOW: WindowKey = (1, DAY0 + 6 * HOUR);

    type Run = (Vec<(usize, Vec<f64>)>, Option<i64>, Memory);

    /// Lauf um `hour` für ein Fenster bis 22 Uhr: Reserve und Sichtbarkeit je Stunde, Preise als Tagesgang [ct/kWh].
    /// Liefert die Vorkommen, den Ablauf der Senkung als Stunde und den Merkzettel.
    fn window_run(
        hour: i64,
        soc: f64,
        memory: Option<&Memory>,
        ct: impl Fn(i64) -> f64,
        floor: impl Fn(i64) -> f64,
        visible: impl Fn(i64) -> bool,
        slots: i64,
    ) -> Run {
        let hours = hour..hour + slots;
        let percent: Vec<Option<f64>> = hours.clone().map(|h| (h < 22).then(|| floor(h))).collect();
        let linked: Vec<bool> = percent.windows(2).map(|w| w[0].is_some() && w[0] == w[1]).collect();
        let own: Vec<bool> = hours.clone().map(|h| h < 22 && visible(h)).collect();
        let prices: Vec<f64> = hours.map(|h| ct(h % 24) / 100_000.0).collect();
        let battery = Battery {
            signature: "a".into(),
            fixed_value: None,
            percent: &percent,
            linked: &linked,
            window_last: (22 - hour).min(slots) as usize,
            own: &own,
            min_soc_pct: 10.0,
            soc_pct: soc,
            soc_known: true,
            capacity_wh: 10_000.0,
            refill_w: 2500.0,
            charging_efficiency: 0.9,
            discharging_efficiency: 0.9,
        };
        let r = resolve(&grid(hour), &battery, &prices, &[], memory).unwrap();
        let floor = |v: &Value| v.as_array().unwrap().iter().map(|x| x.as_str().unwrap().parse().unwrap()).collect();
        let parts = r.json["occurrences"].as_array().unwrap();
        let parts = parts.iter().map(|p| (p["first"].as_u64().unwrap() as usize, floor(&p["floor_pct"]))).collect();
        (parts, r.lowered_until_s.map(|s| (s as i64 - DAY0) / HOUR), r.memory.unwrap())
    }

    /// Fenster 06–22 Uhr mit 50 %, von 12 bis 13 Uhr gilt vorrangig 70 %; Lauf um `hour` (vor 12 Uhr).
    fn interrupted(hour: i64, soc: f64, memory: Option<&Memory>, ct: impl Fn(i64) -> f64) -> Run {
        window_run(hour, soc, memory, ct, |h| if h == 12 { 70.0 } else { 50.0 }, |h| h != 12, 24)
    }

    /// Christin 17.12.: Die Senkung gilt im selben Lauf auch für den Teil des Fensters hinter dem vorrangigen, bis sie
    /// abläuft. Sonst plante der Lauf dort mit der vollen Reserve, obwohl sie beim Weiterlaufen gesenkt ist.
    #[test]
    fn senkung_gilt_auch_hinter_dem_vorrangigen_fenster() {
        let noon = |h: i64| if (12..16).contains(&h) { 20.0 } else { 40.0 };
        let (parts, until, first) = interrupted(10, 50.0, None, noon);
        assert_eq!((parts.len(), until), (3, None), "wie geplant: nichts gesenkt");
        assert_eq!(parts[2], (3, vec![50.0; 10]));
        // 12 Punkte fehlen um 11 Uhr: bis 12 Uhr gesenkt, um 12 Uhr vorrangig 70 %, danach bis 16 Uhr weiter gesenkt.
        let (parts, until, memory) = interrupted(11, 38.0, Some(&holding(first, 10, 50.0)), noon);
        assert_eq!((memory.drawn_pct, until), (12.0, Some(16)));
        assert_eq!(parts, [(0, vec![38.0; 2]), (1, vec![70.0; 2]), (2, vec![38.0; 4]), (5, vec![50.0; 7])]);
        // Ohne günstige Zeit im Fenster bleibt es bis zu dessen Ende gesenkt.
        let never = |_: i64| 40.0;
        let first = interrupted(10, 50.0, None, never).2;
        let (parts, until, _) = interrupted(11, 38.0, Some(&holding(first, 10, 50.0)), never);
        assert_eq!(until, Some(22));
        assert_eq!(parts, [(0, vec![38.0; 2]), (1, vec![70.0; 2]), (2, vec![38.0; 10])]);
    }

    /// Christin 17.12.: Auch der Ablauf über das ganze Fenster rückt nur nach vorn, sonst wanderte er mit jedem Lauf.
    #[test]
    fn ablauf_ueber_das_ganze_fenster_rueckt_nur_nach_vorn() {
        let noon = |h: i64| if (12..16).contains(&h) { 20.0 } else { 40.0 };
        let first = interrupted(9, 50.0, None, noon).2;
        let (_, until, drawn) = interrupted(10, 38.0, Some(&holding(first, 9, 50.0)), noon);
        assert_eq!(until, Some(16));
        let mut drawn = holding(drawn, 10, 38.0);
        // Der Ablauf, den der Planer für das verdeckte Fenster merkt, kann später liegen; er zählt hier nicht.
        drawn.windows.active = Some(WINDOW);
        drawn.windows.floors.insert(WINDOW, vec![Lowered { floor: 38.0, until_s: (DAY0 + 19 * HOUR) as f64 }]);
        // Die günstige Zeit verschiebt sich auf 17 bis 19 Uhr: Es bleibt bei 16 Uhr.
        let evening = |h: i64| if (17..19).contains(&h) { 20.0 } else { 40.0 };
        let (parts, until, _) = interrupted(11, 38.0, Some(&drawn), evening);
        assert_eq!(until, Some(16));
        assert_eq!(parts[2..], [(2, vec![38.0; 4]), (5, vec![50.0; 7])]);
        // Es wird früher günstig: Das frühere Ende gilt.
        let early = |h: i64| if (12..14).contains(&h) { 20.0 } else { 40.0 };
        assert_eq!(interrupted(11, 38.0, Some(&drawn), early).1, Some(14));
    }

    /// Codex 17.12.: Ein Rest unter einem Prozentpunkt ist keine Senkung und legt keinen Ablauf fest.
    #[test]
    fn rest_unter_einem_punkt_legt_den_ablauf_nicht_fest() {
        let noon = |h: i64| if (12..16).contains(&h) { 20.0 } else { 40.0 };
        let first = interrupted(9, 50.0, None, noon).2;
        let (parts, until, small) = interrupted(10, 49.5, Some(&holding(first, 9, 50.0)), noon);
        assert_eq!((small.drawn_pct, small.balance_pct, until), (0.0, 0.5, Some(16)));
        assert_eq!(parts[2], (3, vec![50.0; 10]), "nichts gesenkt");
        // Danach fehlen 30 Punkte, günstig ist es erst von 17 bis 19 Uhr: Die Senkung gilt bis 19 Uhr.
        let evening = |h: i64| if (17..19).contains(&h) { 20.0 } else { 40.0 };
        let (parts, until, drawn) = interrupted(11, 20.0, Some(&holding(small, 10, 49.5)), evening);
        assert_eq!((drawn.drawn_pct, until), (30.0, Some(19)));
        assert_eq!(parts[2..], [(2, vec![20.0; 7]), (8, vec![50.0; 4])]);
    }

    /// Codex 17.12.: Endet der Abschnitt ohne vorrangiges Fenster (eine ältere Senkung läuft ab), endet die neue
    /// Senkung mit ihm; der Plan senkt dahinter nichts, was der nächste Lauf nicht auch senkte.
    #[test]
    fn senkung_endet_mit_dem_abschnitt_ohne_vorrangiges_fenster() {
        let evening = |h: i64| if (18..20).contains(&h) { 20.0 } else { 40.0 };
        let resumed = |h: i64| if h < 16 { 38.0 } else { 50.0 };
        let first = window_run(14, 38.0, None, evening, resumed, |_| true, 24).2;
        let (parts, until, memory) = window_run(15, 33.0, Some(&holding(first, 14, 38.0)), evening, resumed, |_| true, 24);
        assert_eq!((memory.drawn_pct, until), (5.0, Some(16)));
        assert_eq!(parts, [(0, vec![33.0; 2]), (1, vec![50.0; 7])]);
    }

    /// Codex 17.12.: Endet die Vorschau vor dem Fenster, ist ihr Ende kein Ablauf, an dem die Senkung festhält.
    #[test]
    fn ende_der_vorschau_ist_kein_ablauf() {
        let never = |_: i64| 40.0;
        let short = |hour, soc, memory: Option<&Memory>| {
            window_run(hour, soc, memory, never, |h| if h == 12 { 70.0 } else { 50.0 }, |h| h != 12, 4)
        };
        let first = short(9, 50.0, None).2;
        let (_, until, drawn) = short(10, 38.0, Some(&holding(first, 9, 50.0)));
        assert_eq!((drawn.drawn_pct, until, drawn.window_until_s), (12.0, Some(14), None));
        let (parts, until, _) = short(11, 38.0, Some(&holding(drawn, 10, 38.0)));
        assert_eq!(until, Some(15), "die Vorschau reicht jetzt eine Stunde weiter");
        assert_eq!(parts, [(0, vec![38.0; 2]), (1, vec![70.0; 2]), (2, vec![38.0; 3])]);
    }

    /// Codex 17.12.: Fällt das vorrangige Fenster ganz zwischen zwei Läufe, gelten danach die gemerkten Stufen wie
    /// nach jeder Unterbrechung, und der Merkzettel des Abschnitts davor zählt nicht noch einmal.
    #[test]
    fn uebersprungenes_vorrangiges_fenster_zaehlt_als_unterbrechung() {
        let ws = ReserveIn::windows(Some(&json!({"windows":[
            {"start_time":"12:00", "duration":"1 hour", "value":70},
            {"start_time":"06:00", "duration":"16 hours", "value":50}
        ]})))
        .unwrap();
        let at = |hour, slots, prev: Option<&WindowMemory>| {
            ReserveIn { start_s: DAY0 + hour * HOUR, interval: HOUR, slots, tz: "Europe/Berlin".into() }.soft_windows(&ws, None, prev)
        };
        // Lauf um 11 Uhr: bis 16 Uhr auf 38 % gesenkt, ab 12 Uhr verdeckt.
        let (_, mut morning) = at(11, 1, None);
        morning.hidden_from_s = Some((DAY0 + 12 * HOUR) as f64);
        morning.floors.insert(WINDOW, vec![Lowered { floor: 38.0, until_s: (DAY0 + 16 * HOUR) as f64 }]);
        assert!(morning.uninterrupted(WINDOW, (DAY0 + 11 * HOUR) as f64));
        assert_eq!(at(11, 1, Some(&morning)).0, [Some(50.0)], "davor senkt der Merkzettel des Abschnitts, nicht die Stufe");
        // Der nächste Lauf kommt erst um 13 Uhr.
        assert!(!morning.uninterrupted(WINDOW, (DAY0 + 13 * HOUR) as f64));
        let (after, state) = at(13, 4, Some(&morning));
        assert_eq!(after, [Some(38.0), Some(38.0), Some(38.0), Some(50.0)]);
        assert_eq!(state.resumed.len(), 1);
    }

    /// Codex 17.12.: Ein festgelegter Ablauf bleibt, auch wenn die Vorschau zwischendurch genau dort endet.
    #[test]
    fn festgelegter_ablauf_ueberlebt_eine_kurze_vorschau() {
        let noon = |h: i64| if (12..16).contains(&h) { 20.0 } else { 40.0 };
        let first = interrupted(8, 50.0, None, noon).2;
        let (_, until, drawn) = interrupted(9, 38.0, Some(&holding(first, 8, 50.0)), noon);
        assert_eq!(until, Some(16));
        let short = window_run(10, 38.0, Some(&holding(drawn, 9, 38.0)), noon, |h| if h == 12 { 70.0 } else { 50.0 }, |h| h != 12, 6).2;
        assert_eq!(short.window_until_s, Some((DAY0 + 16 * HOUR) as f64));
        let evening = |h: i64| if (17..19).contains(&h) { 20.0 } else { 40.0 };
        assert_eq!(interrupted(11, 38.0, Some(&holding(short, 10, 38.0)), evening).1, Some(16));
    }

    /// Codex 17.12.: Mehrere Senkungen eines Fensters laufen einzeln ab, auch während ein vorrangiges es verdeckt.
    #[test]
    fn mehrere_senkungen_laufen_einzeln_ab() {
        let at = |h: i64| (DAY0 + h * HOUR) as f64;
        let floors = |old_until: i64, new_until: i64| {
            let mut state = WindowMemory {
                active: Some(WINDOW),
                resumed: vec![Lowered { floor: 38.0, until_s: at(old_until) }],
                ..WindowMemory::default()
            };
            state.remember(WINDOW, 50.0, 5.0, Some(at(new_until)), 10.0, f64::INFINITY);
            let steps = state.floors[&WINDOW].clone();
            [12, 14, 17, 20].map(|h| floor_at(&steps, DAY0 + h * HOUR, 50.0))
        };
        // Weitergelaufen mit 38 % bis 13 Uhr, weitere 5 Punkte bis 16 Uhr: danach 45 %, nicht 33 %.
        assert_eq!(floors(13, 16), [33.0, 45.0, 50.0, 50.0]);
        // Die zweite Senkung endet früher als die erste: Dann gilt wieder nur die erste.
        assert_eq!(floors(19, 16), [33.0, 33.0, 38.0, 50.0]);
        // Ohne Senkung in diesem Lauf bleibt, was schon lief.
        let mut state = WindowMemory { resumed: vec![Lowered { floor: 38.0, until_s: at(13) }], ..WindowMemory::default() };
        state.remember(WINDOW, 50.0, 0.0, None, 10.0, f64::INFINITY);
        assert_eq!([12, 14].map(|h| floor_at(&state.floors[&WINDOW], DAY0 + h * HOUR, 50.0)), [38.0, 50.0]);
        // Viele Senkungen mit demselben Ablauf bleiben eine Stufe.
        let mut state = WindowMemory::default();
        for _ in 0..20 {
            state.remember(WINDOW, 50.0, 1.0, Some(at(16)), 10.0, f64::INFINITY);
            state.resumed = state.floors[&WINDOW].clone();
        }
        assert_eq!(state.resumed, [Lowered { floor: 30.0, until_s: at(16) }]);
        // Erster Lauf unter der Reserve: Der Ladestand ist der Boden bis zur günstigen Zeit.
        let mut state = WindowMemory::default();
        state.remember(WINDOW, 50.0, 0.0, Some(at(16)), 10.0, 42.0);
        assert_eq!([12, 17].map(|h| floor_at(&state.floors[&WINDOW], DAY0 + h * HOUR, 50.0)), [42.0, 50.0]);
    }

    /// Welche Slots zum laufenden Fenster gehören, ohne die von einem vorrangigen verdeckten.
    #[test]
    fn sichtbare_slots_des_laufenden_fensters() {
        let ws = ReserveIn::windows(Some(&json!({"windows":[
            {"start_time":"12:00", "duration":"1 hour", "value":70},
            {"start_time":"06:00", "duration":"16 hours", "value":50}
        ]})))
        .unwrap();
        let r = ReserveIn { start_s: DAY0 + 11 * HOUR, interval: HOUR, slots: 12, tz: "Europe/Berlin".into() };
        let expected: Vec<bool> = (11..23).map(|h| h != 12 && h < 22).collect();
        assert_eq!(r.visible_slots(&ws, WINDOW), expected);
        assert_eq!(r.visible_slots(&ws, (0, DAY0 + 12 * HOUR))[..3], [false, true, false]);
    }

    /// Punkt 5: Überlappende Fenster sind ein Vorkommen, angrenzende zwei mit gemeinsamer Grenze.
    #[test]
    fn vorkommen_aus_fenstern() {
        assert_eq!(spans(&[("06:00", 16, 50.0)]), [(6, 22), (30, 46)]);
        assert_eq!(spans(&[("06:00", 8, 50.0), ("10:00", 12, 30.0)]), [(6, 22), (30, 46)], "überlappend");
        assert_eq!(spans(&[("06:00", 16, 50.0), ("10:00", 2, 30.0)]), [(6, 22), (30, 46)], "eins im anderen");
        assert_eq!(spans(&[("06:00", 6, 50.0), ("12:00", 10, 30.0)]), [(6, 12), (12, 22), (30, 36), (36, 46)], "angrenzend");
        assert_eq!(spans(&[("00:00", 24, 50.0)]), [(0, 24), (24, 48)], "jeder Tag für sich");
        assert_eq!(spans(&[("20:00", 10, 50.0)]), [(0, 6), (20, 30), (44, 48)], "über Mitternacht");
    }

    /// Ob sich Fenster überlappen, entscheiden ihre Zeiten, nicht die Slotanfänge.
    #[test]
    fn ueberlappung_zwischen_slotanfaengen() {
        let spans = |windows: Value, interval: i64| -> Vec<(usize, usize)> {
            let ws = ReserveIn::windows(Some(&json!({"windows": windows}))).unwrap();
            let r = ReserveIn { start_s: DAY0, interval, slots: (24 * HOUR / interval) as usize, tz: "Europe/Berlin".into() };
            occurrences(&r.slot_percents(&ws, Some(50.0)), &r.linked_slots(&ws, Some(50.0))).iter().map(|p| (p.first, p.last())).collect()
        };
        let window = |start: &str, end: &str| json!({"start_time": start, "end_time": end});
        let overlapping = json!([window("06:00", "12:00"), window("11:30", "22:00")]);
        assert_eq!(spans(overlapping.clone(), HOUR), [(6, 22)]);
        assert_eq!(spans(overlapping, HOUR / 4), [(24, 88)]);
        let chained = json!([window("06:00", "11:20"), window("11:10", "11:50"), window("11:40", "22:00")]);
        assert_eq!(spans(chained, HOUR), [(6, 22)], "über ein drittes Fenster verbunden");
        let adjacent = json!([window("06:00", "11:30"), window("11:30", "22:00")]);
        assert_eq!(spans(adjacent.clone(), HOUR), [(6, 12), (12, 22)], "nur angrenzend");
        assert_eq!(spans(adjacent, HOUR / 4), [(24, 46), (46, 88)], "nur angrenzend");
    }

    #[test]
    fn wert_zwischen_guenstig_und_teuer() {
        let heat: Vec<f64> = (0..24)
            .map(|h| match h {
                2..6 | 12..16 => 25.91,
                18..21 => 37.91,
                _ => 32.92,
            })
            .map(|ct| ct / 100_000.0)
            .collect();
        let v = auto_value(&heat, &[], 0.9, 0.9);
        assert!(v > 0.2591 / 0.81 && v < 0.3292 / 0.81, "{v}");
        assert!((v - (0.2591 / 0.81 + 0.3791) / 2.0).abs() < 1e-9);
        assert_eq!(auto_value(&[f64::NAN], &[], 0.9, 0.9), 0.0);
        assert_eq!(auto_value(&[-0.0001, -0.0002], &[], 0.9, 0.9), 0.0);
    }

    #[test]
    fn wert_loest_kein_laden_mit_verlust_aus() {
        for high in [30.0, 30.5, 37.0] {
            let value = auto_value(&[0.0003, high / 100_000.0], &[0.00007], 0.9, 0.9);
            assert!((value - 0.185 / 0.9).abs() < 1e-9);
            assert!(value * 0.81 < 0.30);
        }
        assert_eq!(auto_value(&[0.0003; 4], &[0.0003], 0.9, 0.9), 0.0);
        assert_eq!(auto_value(&[0.0; 4], &[], 0.9, 0.9), 0.0);
    }

    /// Fenster 06–24 Uhr, Reserve 50 %, günstig 12–16 Uhr; Lauf um `hour`. Liefert die Vorkommen und den Merkzettel.
    fn run(hour: i64, soc: f64, memory: Option<&Memory>) -> (Vec<(usize, Vec<f64>)>, Memory) {
        run_at(hour, soc, memory, |h| if (12..16).contains(&h) { 20.0 } else { 40.0 })
    }

    /// Wie [`run`] mit eigenem Tagesgang der Preise [ct/kWh].
    fn run_at(hour: i64, soc: f64, memory: Option<&Memory>, ct: impl Fn(i64) -> f64) -> (Vec<(usize, Vec<f64>)>, Memory) {
        let refill_w = 2500.0;
        let price = |h: i64| ct(h % 24) / 100_000.0;
        let percent: Vec<Option<f64>> = (0..24).map(|s| ((hour + s) % 24 >= 6).then_some(50.0)).collect();
        let linked: Vec<bool> = percent.windows(2).map(|w| w[0].is_some() && w[1].is_some()).collect();
        let battery = Battery {
            signature: "a".into(),
            fixed_value: None,
            percent: &percent,
            linked: &linked,
            window_last: 0,
            own: &[],
            min_soc_pct: 10.0,
            soc_pct: soc,
            soc_known: true,
            capacity_wh: 10_000.0,
            refill_w,
            charging_efficiency: 0.9,
            discharging_efficiency: 0.9,
        };
        let prices: Vec<f64> = (hour..hour + 24).map(price).collect();
        let r = resolve(&grid(hour), &battery, &prices, &[], memory).unwrap();
        let floor = |v: &Value| v.as_array().unwrap().iter().map(|x| x.as_str().unwrap().parse().unwrap()).collect();
        let parts = r.json["occurrences"].as_array().unwrap();
        (parts.iter().map(|p| (p["first"].as_u64().unwrap() as usize, floor(&p["floor_pct"]))).collect(), r.memory.unwrap())
    }

    /// Merkzettel nach einem Lauf um `hour`, dessen Plan den Ladestand `soc` hält.
    fn holding(mut memory: Memory, hour: i64, soc: f64) -> Memory {
        memory.expected = (0..=24).map(|s| ((DAY0 + (hour + s) * HOUR) as f64, soc)).collect();
        memory
    }

    /// Nur ungeplanter Verbrauch senkt, und nur bis zum Ende der nächsten günstigen Zeit.
    #[test]
    fn senken_nur_bei_ungeplantem_verbrauch() {
        let (parts, first) = run(9, 50.0, None);
        assert_eq!(parts[0], (0, vec![50.0; 16]), "erster Lauf: volle Reserve bis 24 Uhr");
        let first = holding(first, 9, 50.0);
        assert_eq!(run(10, 50.0, Some(&first)).0[0], (0, vec![50.0; 15]), "wie geplant");
        // 12 Punkte fehlen um 10 Uhr: gesenkt bis 16 Uhr, danach wieder voll.
        let (parts, memory) = run(10, 38.0, Some(&first));
        assert_eq!((&parts[0], &parts[1]), (&(0, vec![38.0; 7]), &(6, vec![50.0; 9])));
        assert_eq!(memory.drawn_pct, 12.0);
        // Der nächste Lauf trifft den Plan: Die Senkung bleibt, sie wächst nicht.
        let memory = holding(memory, 10, 38.0);
        let (parts, memory) = run(11, 38.0, Some(&memory));
        assert_eq!((parts[0].1[0], memory.drawn_pct), (38.0, 12.0));
        // Um 16 Uhr ist der Abschnitt vorbei.
        let (parts, after) = run(16, 50.0, Some(&holding(memory, 14, 50.0)));
        assert_eq!((parts[0].clone(), after.drawn_pct), ((0, vec![50.0; 9]), 0.0));
    }

    /// Verbrauch aus dem Teil über der Reserve senkt nichts, erst was sie trifft.
    #[test]
    fn verbrauch_ueber_der_reserve_senkt_nicht() {
        let high = holding(run(9, 80.0, None).1, 9, 80.0);
        assert_eq!(run(10, 60.0, Some(&high)).1.drawn_pct, 0.0);
        assert_eq!(run(10, 45.0, Some(&high)).1.drawn_pct, 5.0);
    }

    /// Kleine Abweichungen in beide Richtungen heben sich über viele Läufe auf.
    #[test]
    fn abweichungen_schaukeln_sich_nicht_auf() {
        let mut memory = holding(run(6, 50.0, None).1, 6, 50.0);
        let mut soc = 50.0;
        let mut deepest = 0.0_f64;
        for i in 0..40 {
            soc += if i % 2 == 0 { -1.0 } else { 1.0 };
            memory.until_s = f64::INFINITY;
            let (_, next) = run(7, soc, Some(&memory));
            deepest = deepest.max(next.drawn_pct);
            memory = holding(next, 6, soc);
        }
        assert!(deepest <= 1.0 + 1e-9, "{deepest}");
    }

    #[test]
    fn freigegebene_entladung_rundung_und_gutschrift() {
        let mut m = holding(run(6, 50.0, None).1, 6, 50.0);
        m.allowed = vec![48.0; m.expected.len()];
        m.allowed[0] = 50.0;
        for soc in [48.0, 49.0, 50.0] {
            assert_eq!(run(7, soc, Some(&m)).1.balance_pct, 0.0);
        }
        assert_eq!(run(7, 45.0, Some(&m)).1.drawn_pct, 3.0);
        let plus = holding(run(7, 52.0, Some(&m)).1, 7, 52.0);
        assert_eq!(run(8, 49.0, Some(&plus)).1.drawn_pct, 0.0);
        let mut m = holding(run(6, 50.0, None).1, 6, 50.0);
        for (h, soc, drawn) in [(7, 49.5, 0.0), (8, 49.0, 0.0), (9, 48.5, 1.5)] {
            let next = run(h, soc, Some(&m)).1;
            assert_eq!(next.drawn_pct, drawn);
            m = holding(next, h, soc);
        }
    }

    /// Plan hält 60 %, die Entladefreigabe führt zu 55 %, Reserve 50 %. Wer der Freigabe folgt, steht bei 55 %:
    /// Nur 5 Punkte liegen zwischen diesem Kurs und der Reserve, der Boden darf nicht über dem Messwert bleiben
    /// (wie Akkudoktor-EOS 075d9ec0).
    #[test]
    fn spielraum_einer_freigegebenen_entladung_vom_unteren_kurs() {
        let mut m = holding(run(9, 60.0, None).1, 9, 60.0);
        m.allowed = vec![55.0; m.expected.len()];
        m.allowed[0] = 60.0;
        // Im erwarteten Bereich fehlt nichts.
        let (parts, next) = run(10, 57.0, Some(&m));
        assert_eq!((parts[0].1[0], next.drawn_pct), (50.0, 0.0));
        // 10 bzw. 15 Punkte unter dem erlaubten Kurs, davon 5 über der Reserve.
        let (parts, next) = run(10, 45.0, Some(&m));
        assert_eq!((parts[0].1[0], next.drawn_pct), (45.0, 5.0));
        let (parts, next) = run(10, 40.0, Some(&m));
        assert_eq!((parts[0].1[0], next.drawn_pct), (40.0, 10.0));
    }

    /// Zu Preisen, zu denen für die Reserve nicht geladen wird, gilt sie auch nicht als nachgeladen.
    #[test]
    fn nachladezeit_nur_bis_zum_hoechsten_ladepreis() {
        // Gegen 36 ct decken 28 ct die Verluste (0,81 × 36 = 29,2), 30 ct nicht.
        let steps = |h: i64| match h {
            11 | 12 => 30.0,
            14 | 15 => 28.0,
            _ => 36.0,
        };
        let first = holding(run_at(9, 50.0, None, steps).1, 9, 50.0);
        let (parts, memory) = run_at(10, 38.0, Some(&first), steps);
        assert_eq!((&parts[0], parts[1].0), (&(0, vec![38.0; 7]), 6));
        assert_eq!(memory.until_s, (DAY0 + 16 * HOUR) as f64);
        // Ohne eine Zeit, in der geladen wird, gilt die Senkung bis zum Ende des Vorkommens.
        let never = |h: i64| if (11..13).contains(&h) { 30.0 } else { 36.0 };
        let first = holding(run_at(9, 50.0, None, never).1, 9, 50.0);
        let (parts, memory) = run_at(10, 38.0, Some(&first), never);
        assert_eq!(parts[0], (0, vec![38.0; 15]));
        assert_eq!(memory.until_s, (DAY0 + 24 * HOUR) as f64);
    }

    /// Braucht der Fehlbetrag weniger Ladezeit oder wird es früher günstig, endet die Senkung früher, aber nie später.
    #[test]
    fn senkung_endet_frueher_aber_nie_spaeter() {
        let until = |memory: &Memory| (memory.until_s as i64 - DAY0) / HOUR;
        // 30 Punkte sind 3 kWh; bei 2,5 kW reicht dafür erst die zweite günstige Zeit.
        let two = |h: i64| if h == 12 || (15..18).contains(&h) { 20.0 } else { 40.0 };
        let first = holding(run_at(9, 50.0, None, two).1, 9, 50.0);
        let (_, drawn) = run_at(10, 20.0, Some(&first), two);
        assert_eq!((drawn.drawn_pct, until(&drawn)), (30.0, 18));
        let drawn = holding(drawn, 10, 20.0);
        // 20 Punkte weniger verbraucht als gedacht: Der Rest passt in die Stunde ab 12 Uhr.
        let (parts, less) = run_at(11, 40.0, Some(&drawn), two);
        assert_eq!((less.drawn_pct, until(&less), parts[0].1.len()), (10.0, 13, 3));
        // Es wird früher günstig, danach wieder wie vorher: Das frühere Ende bleibt.
        let early = |h: i64| if (12..14).contains(&h) || (15..18).contains(&h) { 20.0 } else { 40.0 };
        let (_, sooner) = run_at(10, 20.0, Some(&drawn), early);
        assert_eq!(until(&sooner), 14);
        let (_, again) = run_at(11, 20.0, Some(&holding(sooner, 10, 20.0)), two);
        assert_eq!(until(&again), 14);
    }

    /// In der laufenden günstigen Zeit gilt die Senkung bis zu deren Ende, auch wenn der Rest der Zeit nicht mehr reicht.
    #[test]
    fn senkung_bleibt_waehrend_des_nachladens() {
        let noon = |h: i64| if (12..16).contains(&h) { 20.0 } else { 40.0 };
        let first = holding(run_at(9, 50.0, None, noon).1, 9, 50.0);
        let mut memory = holding(run_at(10, 20.0, Some(&first), noon).1, 10, 20.0);
        for (hour, soc) in [(11, 20.0), (12, 20.0), (13, 20.0), (14, 20.0), (15, 35.0)] {
            let (parts, next) = run_at(hour, soc, Some(&holding(memory.clone(), hour - 1, soc)), noon);
            assert_eq!((next.drawn_pct, next.until_s), (30.0, (DAY0 + 16 * HOUR) as f64), "{hour} Uhr");
            assert_eq!(parts[0], (0, vec![20.0; (17 - hour) as usize]), "{hour} Uhr");
            memory = next;
        }
        // Auch etwas mehr Verbrauch verschiebt das Ende nicht, sonst wanderte es mit jedem Lauf.
        let (_, more) = run_at(15, 19.0, Some(&holding(memory.clone(), 14, 20.0)), noon);
        assert_eq!((more.drawn_pct, more.until_s), (31.0, (DAY0 + 16 * HOUR) as f64));
        let (parts, after) = run_at(16, 50.0, Some(&holding(memory, 15, 50.0)), noon);
        assert_eq!((parts[0].1[0], after.drawn_pct), (50.0, 0.0));
    }

    /// Andere Einstellung, alter Plan oder fehlender Messwert: kein Senken.
    #[test]
    fn ohne_brauchbaren_letzten_plan_wird_nicht_gesenkt() {
        let memory = holding(run(9, 50.0, None).1, 9, 50.0);
        assert!(run(10, 38.0, Some(&memory)).1.drawn_pct > 0.0);
        let other = Memory { signature: "b".into(), ..memory.clone() };
        assert_eq!(run(10, 38.0, Some(&other)).1.drawn_pct, 0.0);
        assert_eq!(run(13, 38.0, Some(&memory)).1.drawn_pct, 0.0, "letzter Plan vier Stunden alt");
        // Unter der Reserve ohne letzten Plan: volle Reserve, aber geteilt, damit mittags nachgeladen wird.
        let (parts, _) = run(10, 38.0, None);
        assert_eq!((&parts[0], &parts[1]), (&(0, vec![50.0; 7]), &(6, vec![50.0; 9])));
    }

    /// Reicht die laufende günstige Zeit zum Nachladen nicht mehr, gilt die Senkung bis zur nächsten.
    #[test]
    fn zu_kurze_guenstige_zeit_zaehlt_nicht() {
        let percent = vec![Some(50.0); 24];
        let grid = grid(15);
        let price: Vec<f64> = (15..39).map(|h| if (12..16).contains(&(h % 24)) { 0.0002 } else { 0.0004 }).collect();
        let last = percent.len();
        assert_eq!(refill_end(&grid, &price, 0.0003, last, 4000.0, 5000.0), 1);
        assert_eq!(refill_end(&grid, &price, 0.0003, last, 6000.0, 5000.0), 24, "die zweite günstige Zeit endet mit dem Lauf");
        assert_eq!(refill_end(&grid, &price, 0.0003, last, 100.0, 0.0), 24, "ohne Netzladen");
    }
}
