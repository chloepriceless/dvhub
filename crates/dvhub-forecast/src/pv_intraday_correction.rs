//! Intraday-Korrektur der PV-Prognose — 1:1-Port von `services/forecast/pv-intraday-correction.js` (Node
//! @84694cce, Zeilenangaben `Lx–y` unten = Zitate aus dieser Datei).
//!
//! Passt die RESTLICHE Tages-Prognose an die tatsächlich gemessene Leistung an (Nebel/Dunkelheit): über die
//! letzten 3 h (12 abgeschlossene 15-Minuten-Slots) wird das Verhältnis Messung/Prognose gebildet und ein
//! Hysterese-Schwellwert angewandt (ein bei r < 0,7; aus erst bei r >= 0,9, Faktor folgt r in [0,05; 1]).
//! Zusätzlich trägt eine Schnee-Kürzung bei Schneewetter über Nacht in den Folgetag über (max. 48 h, endet
//! sobald die Schneebedingung entfällt).
//!
//! Reines Rechenmodul (Node L14: „keine Abhängigkeiten, keine Konsolenausgaben, keine Seiteneffekte“):
//! Eingaben werden nie verändert (alle ausgegebenen Slots sind flache Kopien, L133–134) und es panict nie
//! — Node fängt jeden Pfad in `try/catch` (L147, L256–259); in Rust gibt es keine werfenden Pfade:
//! kein `unwrap`, keine ungeprüften Indizes, zeitkritische Arithmetik rechnet mit `checked`/`saturating`/`i128`.
//!
//! Anschluss (Begründung): [`correct_pv_forecast`] ist ein reines Rechenmodul ohne Seiteneffekte (Node-Vorlage
//! L13–17: „keine Abhängigkeiten, keine Konsolenausgaben, keine Seiteneffekte“; Zustand wird als `Input::state`
//! hinein- und als `Output::state` herausgereicht). Einziger korrekter Produktions-Aufrufer ist der Node-Pendant
//! `services/forecast/index.js` → `buildForecastResponse` (Node-Vorlage L19–20) — in Rust [`crate::forecast`] —,
//! der außerhalb der Dateiliste des Auftrags liegt, der dieses Modul angelegt hat (erlaubt waren nur
//! `pv_intraday_correction.rs` und `lib.rs`); dort andocken ist ein Folgetag-Auftrag. Bis dahin öffentliche API,
//! aus `lib.rs` re-exportiert (`pub use pv_intraday_correction::correct_pv_forecast;`), ohne interne Abhängigkeiten,
//! und vollständig durch `tests/vektoren_pv_tageskorrektur.rs` abgedeckt (5380 Vektoren inkl. der `toFixed(2)`-Kanten).

use crate::tz;
use std::collections::{HashMap, HashSet};

// ── Konstanten (Node L22–31) ─────────────────────────────────────────────────────────────────────────────────────
const SLOT_MS: i64 = 15 * 60 * 1000; // 15-Minuten-Raster (Q)
const HOUR_MS: i64 = 60 * 60 * 1000;
const WINDOW_SLOTS: i64 = 12; // Messfenster: die letzten 3 h
const RELEASE_WINDOW_SLOTS: i64 = 4; // letzte Stunde (los-Release-Prüfung)
const CARRY_TTL_MS: i64 = 48 * HOUR_MS; // Schnee-Übertrag endet nach 48 h
const SNOW_LOOKBACK_MS: i64 = 72 * HOUR_MS; // Schneefall der letzten 72 h zählt
const MIN_FACTOR: f64 = 0.05;
const STAGE1_TRIGGER: f64 = 0.7; // unter diesem Verhältnis wird gekürzt
const RELEASE_RATIO: f64 = 0.9; // ab diesem Verhältnis wird zurückgenommen
const MIN_MEAN_FORECAST_FRAC: f64 = 0.05; // Fenster nur bei >= 5 % installierter Leistung

/// Ein Prognose-/Mess-Slot (Node `{ start: string, powerW: number }`); `power_w: None` = fehlt (Node `null`).
#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    pub start_ms: i64,
    pub power_w: Option<f64>,
}

/// Stündliche Wetterdaten (Node `weatherHours`, Auswertung in `isSnowCondition` L92–109).
#[derive(Debug, Clone, PartialEq)]
pub struct WeatherHour {
    pub ts: i64,
    pub snowfall_cm: Option<f64>,
    pub snow_depth_cm: Option<f64>,
    pub temperature_c: Option<f64>,
    pub weather_code: Option<f64>,
    pub visibility_m: Option<f64>,
}

/// Schnee-Übertrag in den Folgetag (Node `carry`: `{ factor, sinceMs, day }`).
#[derive(Debug, Clone, PartialEq)]
pub struct Carry {
    pub factor: f64,
    pub since_ms: i64,
    pub day: String,
}

/// Zustand des vorigen Aufrufs (Node `state`: `{ active, factor, day, carry }`).
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub active: bool,
    pub factor: f64,
    pub day: Option<String>,
    pub carry: Option<Carry>,
}

/// Diagnose eines Aufrufs (Node `info`: `stage: 'none'|'stage1'|'carry'`, `ratio: number|null`, `reason: string`).
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub stage: &'static str,
    pub ratio: Option<f64>,
    pub reason: String,
}

/// Gesamtausgabe (Node-Rückgabe `{ slots, state, info }`, L131).
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub slots: Vec<Slot>,
    pub state: State,
    pub info: Info,
}

/// Eingabe von [`correct_pv_forecast`] — die Parameter von Node L132; `measuredSlots`/`weatherHours`/
/// `curtailedStarts`/`holdReason` haben dort die Defaults `[]`/`[]`/`[]`/`null` und dürfen leer sein.
pub struct Input<'a> {
    pub now_ms: i64,
    pub time_zone: &'a str,
    pub installed_ac_w: f64,
    pub forecast: &'a [Slot],
    pub measured: &'a [Slot],
    pub weather: &'a [WeatherHour],
    pub state: Option<&'a State>,
    pub curtailed_starts: &'a [i64],
    pub hold_reason: Option<&'a str>,
}

/// Node `toNum` (L37–45): fehlende Werte sind KEINE Nullen; nur endliche Zahlen zählen (NaN/inf = fehlt).
/// In Rust ist „fehlt“ durch `Option<f64>` ausgedrückt, deshalb nur noch die Endlich-Prüfung.
fn to_num(v: f64) -> Option<f64> {
    if v.is_finite() { Some(v) } else { None }
}

/// Node `clampFactor` (L48–50): `Math.min(1, Math.max(MIN_FACTOR, x))` — klammert auf [0,05; 1].
fn clamp_factor(x: f64) -> f64 {
    x.clamp(MIN_FACTOR, 1.0)
}

/// JS `x.toFixed(2)` wie in Node L250–252 (`Faktor ${factor.toFixed(2)}`, `ratio.toFixed(2)`,
/// `carry.factor.toFixed(2)`). ECMA-262 `Number#toFixed`: negatives x wird zuerst negativ markiert und
/// betragsmäßig weitergerechnet (bei der Mitte also vom Betrag her aufgerundet: „-0.125“ → „-0.13“), dann
/// wird auf das nächstgelegene n gerundet; JS nutzt den EXAKTEN Dezimalwert des doubles — nur wenn dieser
/// exakt auf der Mitte (2k+1)/200 liegt, wird aufgerundet (0,125 → „0.13“; 0,615 als double liegt knapp
/// UNTER der Mitte → „0.61“), sonst gilt „nearest“. Rusts `format!("{x:.2}")` rundet korrekt auf „nearest“
/// (bei exakter Mitte gerad-zur-geraden) — beide stimmen außerhalb exakter Mitten überein.
/// Exakte Erkennung der Mitte OHNE Rundungsrisiko: Mitte(n für 2 Nachkommastellen) ist (2k+1)/200;
/// ein double liegt exakt darauf ⇔ x·200 ungerade ganzzahlig ⇔ x = ±m/8 mit ungeradem ganzzahligem m
/// (die Mitte (25m)/200 = m/8 ist nur für m/8 exakt darstellbar). x·8 ist eine Multiplikation mit
/// 2³ — IMMER exakt (kein Runden, nur Undef/Overflow möglich), daher sicher prüfbar — anders als das
/// bisherige x·200 (kann runden: 0,615·200 = 123,0, obwohl 0,615 als double UNTER der Mitte liegt).
/// Alle anderen x gehen in `format!("{x:.2}")` über (NaN/inf: bricht die Bedingung fehl).
fn js_to_fixed_2(x: f64) -> String {
    let x8 = x * 8.0;
    if x8.fract() == 0.0 && x8.abs() < 9.2e18 && (x8 as i64).abs() % 2 == 1 {
        // Exakte Mitte: x = ±m/8 (m ungerade), also |x|·100 = m·25/2 mit ungeradem Zähler.
        // JS rundet vom Betrag her auf; das ergibt ganzzahlig n = floor(|x|·100) + 1.
        let m = (x8 as i128).abs();
        let n = (m * 25 + 1) / 2;
        let sign = if x.is_sign_negative() { "-" } else { "" };
        format!("{sign}{}.{:02}", n / 100, n % 100)
    } else {
        format!("{x:.2}")
    }
}

/// Node `isSnowCondition` (L92–109): true nur wenn (Schneefall der letzten 72 h >= 0,5 cm ODER Schneehöhe
/// >= 1 cm) UND Temperatur <= 1 °C UND NICHT neblig (Wettercode 45/48 oder Sicht < 1000 m).
fn is_snow_condition(weather_hours: &[WeatherHour], now_ms: i64) -> bool {
    if weather_hours.is_empty() {
        return false; // L93: leeres/fehlendes Array → false.
    }
    // Aktuelle Stunde = Eintrag mit ts <= nowMs < ts + 1 h; fehlt sie → snow = false (L94–96).
    // `ts + HOUR_MS` rechnet in i128 wie JS-Zahlmathematik (kein i64-Überlauf).
    let Some(hour) = weather_hours.iter().find(|w| w.ts <= now_ms && (w.ts as i128) + (HOUR_MS as i128) > (now_ms as i128)) else {
        return false;
    };
    let mut schneefall_summe = 0.0;
    for w in weather_hours {
        let ts = w.ts as i128;
        // L100–102: Schneefall der letzten 72 h zählt; fehlende Werte sind 0 (Node `toNum(..) ?? 0`).
        if (now_ms as i128) - (SNOW_LOOKBACK_MS as i128) < ts && ts <= (now_ms as i128) {
            schneefall_summe += w.snowfall_cm.and_then(to_num).unwrap_or(0.0);
        }
    }
    let schnee_kuerzlich = schneefall_summe >= 0.5 || hour.snow_depth_cm.and_then(to_num).unwrap_or(0.0) >= 1.0; // L103
    let temp = hour.temperature_c.and_then(to_num); // L104
    let kalt = temp.is_some_and(|t| t <= 1.0); // L105
    let code = hour.weather_code.and_then(to_num); // L106
    let vis = hour.visibility_m.and_then(to_num); // L107
    let nebel = code == Some(45.0) || code == Some(48.0) || vis.is_some_and(|v| v < 1000.0); // L108
    schnee_kuerzlich && kalt && !nebel // L109
}

/// Node `applyFactor` (L236–244): ab `slotJetzt` und auf dem Ortstag `day` jede endliche Leistung mit `f`
/// skalieren; Slots davor, an anderen Tagen oder ohne Leistung bleiben unverändert.
fn apply_factor(slots: &mut [Slot], day: &str, f: f64, slot_jetzt: i64, time_zone: &str) {
    for s in slots.iter_mut() {
        if s.start_ms < slot_jetzt {
            continue; // L239: t < slotJetzt (start_ms ist in Rust immer endlich, NaN-Zweig entfällt).
        }
        if tz::local_date(s.start_ms, time_zone) != day {
            continue; // L240
        }
        if let Some(w) = s.power_w.and_then(to_num) {
            // L241–242
            s.power_w = Some(w * f);
        }
    }
}

/// Messfenster (Node L191–204): die 12 abgeschlossenen Slots, ältester zuerst, summiert in Node-Reihenfolge. Liefert, ob das
/// Fenster gültig ist, den Sperrgrund bei Abregelung und die Summen `[Prognose12, Messung12, Prognose4, Messung4]`.
fn window_sums(
    slot_jetzt: i64,
    forecast_by_start: &HashMap<i64, &Slot>,
    measured_by_start: &HashMap<i64, &Slot>,
    curtailed: &HashSet<i64>,
    heute: &str,
    time_zone: &str,
) -> (bool, Option<String>, [f64; 4]) {
    let mut valid = true;
    let mut reason: Option<String> = None;
    let mut sum_fc = 0.0;
    let mut sum_ms = 0.0;
    let mut sum_fc1 = 0.0;
    let mut sum_ms1 = 0.0;
    // L191: for (let i = WINDOW_SLOTS; i >= 1; i--) — ältester Slot zuerst, Summenreihenfolge wie Node.
    for i in (1..=WINDOW_SLOTS).rev() {
        let start = slot_jetzt.saturating_sub(i * SLOT_MS); // L192
        let Some(f) = forecast_by_start.get(&start) else {
            valid = false;
            break;
        }; // L193+195
        let Some(m) = measured_by_start.get(&start) else {
            valid = false;
            break;
        };
        if curtailed.contains(&start) {
            valid = false;
            reason = Some("Abregelung im Messfenster".to_owned()); // L196
            break;
        }
        let Some(fw) = f.power_w.and_then(to_num) else {
            valid = false;
            break;
        }; // L197+200
        let Some(mw) = m.power_w.and_then(to_num) else {
            valid = false;
            break;
        }; // L198+200
        // Alle 12 Slots müssen denselben Ortstag wie heute haben (L199–200).
        if tz::local_date(start, time_zone) != heute {
            valid = false;
            break;
        }
        sum_fc += fw;
        sum_ms += mw;
        if i <= RELEASE_WINDOW_SLOTS {
            sum_fc1 += fw;
            sum_ms1 += mw;
        }
    }
    (valid, reason, [sum_fc, sum_ms, sum_fc1, sum_ms1])
}

/// Diagnose-Info (Node L248–253). JS `x.toFixed(2)` → [`js_to_fixed_2`]; „–“ ist U+2013.
fn build_info(
    active: bool,
    ratio: Option<f64>,
    factor: f64,
    carry: &Option<Carry>,
    window_valid: bool,
    block_reason: &Option<String>,
) -> Info {
    if active {
        let prognose = ratio.map_or_else(|| "–".to_owned(), js_to_fixed_2);
        Info {
            stage: "stage1",
            ratio,
            reason: format!("Intraday-Korrektur aktiv: Faktor {} (Messung/Prognose {prognose})", js_to_fixed_2(factor)),
        }
    } else if let Some(c) = &carry {
        Info { stage: "carry", ratio, reason: format!("Schnee-Übertrag aktiv: Faktor {} bis {}", js_to_fixed_2(c.factor), c.day) }
    } else {
        let reason = if window_valid {
            "Verhältnis im Toleranzbereich – keine Korrektur".to_owned()
        } else if let Some(br) = &block_reason {
            format!("keine Entscheidung: {br}")
        } else {
            "Messfenster unvollständig oder zu wenig Tageslicht".to_owned()
        };
        Info { stage: "none", ratio, reason }
    }
}

/// Node `correctPvForecast` (L132–259) — Korrektur der PV-Intraday-Prognose (Stufe 1 + Schnee-Übertrag).
///
/// Ablauf (Node L114–122): Zustand des heutigen Tages übernehmen → Schneebedingung → Übertrag altern lassen →
/// Messfenster der letzten 12 abgeschlossenen Slots prüfen → Hysterese-Entscheidung (r3 = Verhältnis über
/// 12 Slots, r1 über die letzten 4; ein bei r3 < 0,7, aus erst bei r3 >= 0,9 ODER r1 >= 0,9) → Faktor/Kürzung
/// auf KOPIEN der Slots anwenden (Stufe 1 nur heute ab jetzt, Übertrag auf carry.day).
pub fn correct_pv_forecast(input: &Input<'_>) -> Output {
    // FLACHE KOPIEN — die Eingaben bleiben unverändert (L133–134).
    let mut slots: Vec<Slot> = input.forecast.to_vec();
    // Ortstag 'YYYY-MM-DD' des Intl-Formatters (L135–136; `makeDayFormatter` L58–74) über crate::tz.
    // nowMs ist in Rust immer endlich und der Ortstag-Formatter wirft nie → der Early-Return-Test L148–151
    // reduziert sich hier auf „keine Prognose“.
    let heute = tz::local_date(input.now_ms, input.time_zone);

    // Node `makeState` (L138–144): inaktiv ⇒ factor exakt 1; `day` ist immer der heutige Ortstag.
    let make_state = |active: bool, factor: f64, carry: Option<Carry>| State {
        active,
        factor: if active && factor.is_finite() { factor } else { 1.0 },
        day: Some(heute.clone()),
        carry,
    };
    // Node `unchangedInfo` (L145).
    let unchanged = |reason: &str| Info { stage: "none", ratio: None, reason: reason.to_owned() };

    // Nie werfen: ohne gültigen Zeitpunkt oder ohne Prognose nichts korrigieren (L148–151).
    if slots.is_empty() {
        return Output { slots, state: make_state(false, 1.0, None), info: unchanged("keine Prognose – unverändert") };
    }

    // 1) Stufe-1-Zustand übernehmen (nur wenn er für HEUTE gilt; L153–159).
    let mut active = false;
    let mut factor = 1.0;
    if let Some(state) = input.state
        && state.day.as_deref() == Some(heute.as_str())
    {
        active = state.active;
        factor = if active && state.factor.is_finite() { state.factor } else { 1.0 };
    }

    // 2) Schneebedingung zum jetzigen Zeitpunkt (L161–162).
    let snow = is_snow_condition(input.weather, input.now_ms);

    // 3) Übertrag übernehmen — endet nach 48 h oder wenn snow entfällt (L164–168). sinceMs ist als i64 immer
    //    endlich (Node `toNum(carry.sinceMs) == null` kann hier nie eintreten); die Differenz rechnet in i128.
    let mut carry = input.state.and_then(|s| s.carry.clone());
    let ueberfaellig = carry.as_ref().is_some_and(|c| (input.now_ms as i128) - (c.since_ms as i128) > (CARRY_TTL_MS as i128));
    if ueberfaellig || !snow {
        carry = None;
    }

    // 4) Messfenster: die 12 abgeschlossenen Slots slotJetzt−12Q … slotJetzt−Q (L170–206).
    let slot_jetzt = input.now_ms.div_euclid(SLOT_MS).saturating_mul(SLOT_MS); // L171: Math.floor(nowMs/Q)*Q
    let ac_w = to_num(input.installed_ac_w); // L172: toNum(installedAcW)
    // Maps wie Node (L173–176): bei doppelten Startzeiten gewinnt der LETZTE Eintrag (Map#set überschreibt).
    let mut forecast_by_start: HashMap<i64, &Slot> = HashMap::new();
    for s in &slots {
        forecast_by_start.insert(s.start_ms, s);
    }
    let mut measured_by_start: HashMap<i64, &Slot> = HashMap::new();
    for m in input.measured {
        measured_by_start.insert(m.start_ms, m);
    }

    let mut ratio: Option<f64> = None;
    let mut window_valid = ac_w.is_some_and(|x| x > 0.0); // L179
    // Abregelung/Sperrgrund: dann nichts neu entscheiden (Zustand bleibt; L180–185).
    let curtailed: HashSet<i64> = input.curtailed_starts.iter().copied().collect(); // L181–183
    let mut block_reason = input.hold_reason.filter(|s| !s.is_empty()).map(str::to_owned); // L184
    if block_reason.is_some() {
        window_valid = false; // L185
    }
    if window_valid {
        let (valid, curtailed_reason, sums) =
            window_sums(slot_jetzt, &forecast_by_start, &measured_by_start, &curtailed, &heute, input.time_zone);
        window_valid = valid;
        if curtailed_reason.is_some() {
            block_reason = curtailed_reason;
        }
        let [sum_fc, sum_ms, sum_fc1, sum_ms1] = sums;
        // Nur entscheiden, wenn im Fenster überhaupt Tageslicht prognostiziert ist (L205–206).
        if let Some(ac) = ac_w
            && window_valid
            && sum_fc < MIN_MEAN_FORECAST_FRAC * ac * (WINDOW_SLOTS as f64)
        {
            window_valid = false;
        }

        // 5) Hysterese-Entscheidung (nur bei gültigem Fenster; L208–231).
        if window_valid {
            let r3 = if sum_fc > 0.0 { Some(sum_ms / sum_fc) } else { None }; // L210
            let r1 = if sum_fc1 > 0.0 { Some(sum_ms1 / sum_fc1) } else { None }; // L211
            ratio = r3; // L212
            if let Some(r3v) = r3 {
                // L213–224: ein bei r3 < 0,7; aus erst bei r3 >= 0,9 ODER r1 >= 0,9.
                if !active && r3v < STAGE1_TRIGGER {
                    active = true;
                    factor = clamp_factor(r3v);
                } else if active {
                    if r3v >= RELEASE_RATIO || r1.is_some_and(|x| x >= RELEASE_RATIO) {
                        active = false;
                        factor = 1.0;
                    } else {
                        factor = clamp_factor(r3v);
                    }
                }
                // Übertrag neu setzen: nur bei aktiver Kürzung UND Schnee gilt er weiter (L225–228);
                // carry.day ist der Folgetag (Node `nextDay` L76–79 → crate::tz::add_days).
                carry =
                    if active && snow { tz::add_days(&heute, 1).map(|day| Carry { factor, since_ms: input.now_ms, day }) } else { None };
            }
        }
        // 6) Ungültiges Fenster: Stufe-1-Zustand und carry bleiben wie in 1+3 (L231–232).
    }

    // 7) Anwenden (auf den KOPIEN): Stufe 1 skaliert heute ab jetzt, der Übertrag skaliert carry.day ab jetzt
    //    — der Zukunftsteil je Ortstag (L234–246, Helper `apply_factor`).
    if active {
        apply_factor(&mut slots, &heute, factor, slot_jetzt, input.time_zone); // L245
    }
    if let Some(c) = &carry {
        apply_factor(&mut slots, &c.day, c.factor, slot_jetzt, input.time_zone); // L246
    }

    // 8) Diagnose-Info (L248–253). JS `x.toFixed(2)` → [`js_to_fixed_2`] (weicht bei exakten Mitten
    //    von `format!("{x:.2}")` ab, s. dort); „–“ ist U+2013.
    let info = build_info(active, ratio, factor, &carry, window_valid, &block_reason);

    Output { slots, state: make_state(active, factor, carry), info }
}
