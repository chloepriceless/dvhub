//! Anwesenheitsprognose des Anbieters `PresenceHistory` (Port der reinen Funktion `forecast_presence` aus
//! `prediction/presence.py`, OHMRAKEL-Release fab6332f). Die Providerklasse `PresenceHistory` und die
//! Pydantic-Modelle sind nicht Teil des Ports: [`forecast_presence`] nimmt die aufgelösten Eingaben direkt an.
//!
//! Die Prognose drückt Anwesenheitswahrscheinlichkeit aus, kein Garantum für die Rückkehr einer Person. Fehlende
//! oder ungültige Messwerte zählen nie als Abwesenheit.

/// Ein Messwert eines Kanals (`MeasurementSample`, genutzte Felder: Zeit, Kanal, Wert, Güte).
#[derive(Debug, Clone)]
pub struct Sample {
    /// Zeitstempel in vollen Unix-Sekunden.
    pub time_s: i64,
    /// Messkanal der Meldung.
    pub key: String,
    /// Messwert; `None` = ungültig (fehlend oder nicht endlich).
    pub value: Option<f64>,
    /// Güte der Meldung (`_valid` verlangt `"measured"`).
    pub status: String,
}

/// Eine gemeldete Abwesenheit wie `PresenceAbsence.resolve`: [Anfang, Ende] in vollen Unix-Sekunden.
/// `end_s = None` bedeutet „bis auf Widerruf“: die Planung nimmt dann für ihr ganzes Vorhorizon Abwesenheit an.
#[derive(Debug, Clone)]
pub struct Absence {
    pub start_s: i64,
    pub end_s: Option<i64>,
}

/// Vorgaben des Anbieters (`PresenceCommonSettings`, ohne die Zonen-Bindungen).
#[derive(Debug, Clone)]
pub struct Settings {
    pub history_days: i64,
    pub minimum_support_days: i64,
    pub allow_provisional_setback: bool,
    pub sample_max_age_seconds: i64,
    pub occupancy_hold_seconds: i64,
    pub absence_delay_seconds: i64,
    pub local_correction_seconds: i64,
    pub recency_half_life_days: f64,
    pub minimum_bucket_coverage: f64,
    pub absence_probability_threshold: f64,
    pub absence_return_hold_minutes: i64,
    /// Gemeldete Abwesenheiten der Einstellungen (von `Input::absences` übersteuerbar).
    pub absences: Vec<Absence>,
}

/// Manuelle Korrektur mit befristetem Leasing (`PresenceCorrection`, geleast).
#[derive(Debug, Clone)]
pub struct Correction {
    /// `"comfort"` oder `"away"`.
    pub kind: String,
    pub issued_at_s: i64,
    pub valid_until_s: i64,
}

/// Die Anwesenheitswahrscheinlichkeit eines Intervalls und ihre Quelle (`PresenceEstimate`).
#[derive(Debug, Clone)]
pub struct Estimate {
    /// Anfang des Intervalls in vollen Unix-Sekunden.
    pub start_s: i64,
    pub probability: Option<f64>,
    pub historical_probability: Option<f64>,
    pub probability_upper: Option<f64>,
    pub support_days: i64,
    pub history_is_provisional: bool,
    pub require_comfort: bool,
    /// `unknown`, `history`, `sensor_present`, `sensor_absent`, `manual_comfort`, `manual_away`,
    /// `reported_absence`, `reported_return`.
    pub source: String,
}

/// Eingabe der Anwesenheitsprognose. Alle Zeiten sind volle Unix-Sekunden (also immer zeitzonenbehaftet, wie
/// Python `AwareDatetime`); die Ortszeit kommt aus [`Input::timezone_name`] (Aufgelöst wie `multi_day.rs` über
/// `dvhub_types::zones`, dort steht `local_midnight_ms` Pate).
#[derive(Debug, Clone)]
pub struct Input {
    /// Alle Meldungen (auch fremder Kanäle; gefiltert wird auf [`Input::measurement_key`]).
    pub samples: Vec<Sample>,
    pub measurement_key: String,
    pub now_s: i64,
    /// Anfangszeitpunkte der künftigen Intervalle (Viertelstunden-Raster).
    pub starts_s: Vec<i64>,
    pub timezone_name: String,
    pub settings: Settings,
    pub correction: Option<Correction>,
    /// `None` = die Abwesenheiten der Einstellungen ([`Settings::absences`]).
    pub absences: Option<Vec<Absence>>,
    /// Lokale Tageszeiten- (`HH:MM`) ohne Versatz, z. B. `("01:00", "03:00")`.
    pub ignore_windows: Vec<(String, String)>,
    /// Ende der teilschrittenen ersten Viertelstunde; von aufrufenden Planungen innerhalb einer Viertelstunde gesetzt.
    pub first_interval_end_s: Option<i64>,
}

/// Länge eines Slots in Sekunden (`_SLOT_SECONDS`).
const SLOT_SECONDS: i64 = 900;

/// Eingabeprüfung von `forecast_presence` (Python-Zeilen 362–416), Zeile für Zeile portiert.
///
/// Die beiden „aware“-Prüfungen (Zeilen 362–365 und 405–406) fallen hier weg: jede Zeit ist bereits eine vollen
/// Unix-Sekunden und damit immer zeitzonenbehaftet.
fn check_input(input: &Input) -> Result<(), String> {
    // if len(starts) > 288 or any(value.tzinfo is None ... for value in starts):
    if input.starts_s.len() > 288 {
        return Err("Presence forecast requires at most 288 prospective aware intervals".into());
    }
    // if any(value < now for value in starts):
    if input.starts_s.iter().any(|s| *s < input.now_s) {
        return Err("Presence forecast requires prospective intervals".into());
    }
    // if any(b <= a for a, b in zip(starts, starts[1:])):
    if input.starts_s.windows(2).any(|w| w[1] <= w[0]) {
        return Err("Presence forecast intervals must be ordered and unique".into());
    }
    let interval_duration = SLOT_SECONDS;
    if let Some(partial_end) = input.first_interval_end_s {
        // not starts or not starts[0] < partial_end <= starts[0] + interval_duration
        //     or (len(starts) > 1 and partial_end > starts[1]):
        let well_placed = match input.starts_s.first() {
            None => false,
            Some(&first) => {
                partial_end > first
                    && partial_end <= first + interval_duration
                    && (input.starts_s.len() < 2 || partial_end <= input.starts_s[1])
            }
        };
        if !well_placed {
            return Err("The first presence interval must be positive and at most a quarter-hour".into());
        }
    }
    Ok(())
}

/// `sample.quality.status == "measured"` und `sample.value in (0.0, 1.0)` (`_valid`, Python-Zeile 211).
/// Wird von [`sensor_state`] und [`forecast_presence`] gebraucht.
fn valid(sample: &Sample) -> bool {
    sample.status == "measured" && matches!(sample.value, Some(0.0) | Some(1.0))
}

/// Rate-Modelle der Markov-Kette (`_RATE_MODELS`, Python-Zeile 218), Iterationsreihenfolge erst `"enter"` dann
/// `"leave"`: (Harmonische der Tageszeit, ab Werktag/Wochenende geteilte Harmonische mit Wochenend-Versatz,
/// L2-Stärke).
const RATE_MODELS: [(&str, usize, bool, f64); 2] = [("enter", 6, true, 1.0), ("leave", 6, false, 1.0)];

/// Viertelstunden (zwei Tage), die das Profil vor dem laufenden läuft (`_PROFILE_LEAD`, Python-Zeile 220).
const PROFILE_LEAD: usize = 192;

/// Ein Slot zählt als belegt, wenn die gehaltene Anwesenheit die Hälfte abdeckt (`_OCCUPIED_SHARE`, Python-Zeile 221).
const OCCUPIED_SHARE: f64 = 0.5;

/// Fourie-Merkmale der Tageszeit nach Tagart und ihre L2-Strafgewichte (`_basis`, Python-Zeilen 224–241).
/// Rückgabe: Merkmale im Zeilenspeicher (n×`cols`), Strafgewichte (Länge `cols`) und `cols`.
fn basis(clock_h: &[f64], weekend: &[bool], harmonics: usize, shared: bool) -> (Vec<f64>, Vec<f64>, usize) {
    let n = clock_h.len();
    let base_cols = 2 * harmonics + 1;
    let mut base = vec![0.0; n * base_cols];
    for (i, &h) in clock_h.iter().enumerate() {
        let theta = 2.0 * std::f64::consts::PI * h / 24.0;
        base[i * base_cols] = 1.0;
        for k in 1..=harmonics {
            base[i * base_cols + 2 * k - 1] = (k as f64 * theta).cos();
            base[i * base_cols + 2 * k] = (k as f64 * theta).sin();
        }
    }
    if shared {
        let cols = base_cols + 1;
        let mut features = vec![0.0; n * cols];
        for i in 0..n {
            features[i * cols..i * cols + base_cols].copy_from_slice(&base[i * base_cols..(i + 1) * base_cols]);
            features[i * cols + base_cols] = f64::from(weekend[i]);
        }
        let mut penalty = vec![1.0; cols];
        penalty[0] = 0.0;
        penalty[cols - 1] = 0.1;
        (features, penalty, cols)
    } else {
        let cols = 2 * base_cols;
        let mut features = vec![0.0; n * cols];
        for i in 0..n {
            let flag = f64::from(weekend[i]);
            for j in 0..base_cols {
                features[i * cols + j] = base[i * base_cols + j] * (1.0 - flag);
                features[i * cols + base_cols + j] = base[i * base_cols + j] * flag;
            }
        }
        let mut penalty = vec![1.0; cols];
        penalty[0] = 0.0;
        penalty[base_cols] = 0.0;
        (features, penalty, cols)
    }
}

/// Logistische Verknüpfung mit Abschneidung (`_logistic`, Python-Zeilen 243–244), elementweise.
fn logistic(z: f64) -> f64 {
    1.0 / (1.0 + (-z.clamp(-30.0, 30.0)).exp())
}

/// Gewichtete Maximum-Likelihood mit L2-Strafe über Newton-Schritte (IRLS, `_fit_logit`, Python-Zeilen 247–266).
/// `features` im Zeilenspeicher (n×`cols`); Rückgabe die Koeffizienten.
fn fit_logit(features: &[f64], target: &[f64], weight: &[f64], strength: f64, penalty: &[f64], cols: usize) -> Result<Vec<f64>, String> {
    let n = target.len();
    let ridge: Vec<f64> = penalty.iter().map(|&p| strength * p + 1e-9).collect();
    let mut beta = vec![0.0; cols];
    for _ in 0..40 {
        let p: Vec<f64> = (0..n).map(|i| logistic((0..cols).map(|j| features[i * cols + j] * beta[j]).sum::<f64>())).collect();
        let mut gradient = vec![0.0; cols];
        for i in 0..n {
            let r = weight[i] * (p[i] - target[i]);
            for j in 0..cols {
                gradient[j] += features[i * cols + j] * r;
            }
        }
        for j in 0..cols {
            gradient[j] += ridge[j] * beta[j];
        }
        let mut hessian = vec![0.0; cols * cols];
        for i in 0..n {
            let w = weight[i] * p[i] * (1.0 - p[i]) + 1e-12;
            for j in 0..cols {
                for k in j..cols {
                    hessian[j * cols + k] += features[i * cols + j] * features[i * cols + k] * w;
                }
            }
        }
        for j in 0..cols {
            for k in 0..j {
                hessian[j * cols + k] = hessian[k * cols + j];
            }
            hessian[j * cols + j] += ridge[j];
        }
        let step = super::linalg::solve(&hessian, &gradient, cols)?;
        let mut max_step: f64 = 0.0;
        for j in 0..cols {
            beta[j] -= step[j];
            max_step = max_step.max(step[j].abs());
        }
        if max_step < 1e-7 {
            break;
        }
    }
    Ok(beta)
}

/// Ortszeit des Slot-Mittelpunkts (Anfang + 450 s) in Stunden [h] und Wochenend-Flag (`_local_clock`,
/// Python-Zeilen 268–275). Die Ortszeit rechnet über [`dvhub_types::zones::offset_ms`] (wie
/// `multi_day.rs::local_midnight_ms`), der Versatz enthält die Sommerzeit: die Uhr wiederholt oder überspringt
/// die Stunde bei der Umstellung. `weekend` ist `day_of_week >= 5` (pandas: Montag = 0).
fn local_clock(stamps: &[i64], tz: &str) -> (Vec<f64>, Vec<bool>) {
    let mut clock = Vec::with_capacity(stamps.len());
    let mut weekend = Vec::with_capacity(stamps.len());
    for &s in stamps {
        let utc_ms = s * 1000 + SLOT_SECONDS / 2 * 1000;
        let local = utc_ms + dvhub_types::zones::offset_ms(utc_ms, tz);
        let day = local.div_euclid(86_400_000);
        let tod = local.rem_euclid(86_400_000);
        let hour = tod / 3_600_000;
        let minute = (tod % 3_600_000) / 60_000;
        let second = (tod % 60_000) / 1_000;
        clock.push(hour as f64 + minute as f64 / 60.0 + second as f64 / 3600.0);
        weekend.push((day + 3).rem_euclid(7) >= 5);
    }
    (clock, weekend)
}

/// Belegungswahrscheinlichkeit ab der laufenden Viertelstunde mit und ohne Zustand (`_markov_paths`,
/// Python-Zeilen 277–324). `slots` sind die sortierten Anfänge der bekannten Viertelstunden mit ihrem 0/1-Zustand
/// `occupied` (parallel); `start = None` startet den ersten Pfad vom stationären Profil. `None` ohne einen Tag
/// Übergängen. Der erste Tupfel ist der Pfad ab Zustand, der zweite das Profil.
fn markov_paths(
    slots: &[i64],
    occupied: &[f64],
    now: f64,
    count: usize,
    start: Option<f64>,
    tz: &str,
    half_life_days: f64,
) -> Option<Result<(Vec<f64>, Vec<f64>), String>> {
    // rows = np.nonzero(np.diff(slots) == _SLOT_SECONDS)[0] + 1
    let rows: Vec<usize> = (1..slots.len()).filter(|&i| slots[i] - slots[i - 1] == SLOT_SECONDS).collect();
    if rows.len() < 96 {
        return None;
    }
    let previous: Vec<f64> = rows.iter().map(|&r| occupied[r - 1]).collect();
    let current: Vec<f64> = rows.iter().map(|&r| occupied[r]).collect();
    let mut weight: Vec<f64> = rows.iter().map(|&r| 2.0f64.powf(-(now - slots[r] as f64) / 86_400.0 / half_life_days)).collect();
    let mean = super::linalg::np_mean(&weight);
    for w in weight.iter_mut() {
        *w /= mean;
    }
    // ahead = now // _SLOT_SECONDS * _SLOT_SECONDS + _SLOT_SECONDS * np.arange(-_PROFILE_LEAD, count)
    let base = (now / SLOT_SECONDS as f64).floor() as i64 * SLOT_SECONDS;
    let ahead: Vec<i64> = (0..PROFILE_LEAD + count).map(|j| base + SLOT_SECONDS * (j as i64 - PROFILE_LEAD as i64)).collect();
    let (clock, weekend) = local_clock(&ahead, tz);
    let past_slots: Vec<i64> = rows.iter().map(|&r| slots[r]).collect();
    let (clock_past, weekend_past) = local_clock(&past_slots, tz);
    let mut rates: Vec<Vec<f64>> = Vec::with_capacity(RATE_MODELS.len());
    for &(name, harmonics, shared, strength) in RATE_MODELS.iter() {
        let is_enter = name == "enter";
        let (features, penalty, cols) = basis(&clock_past, &weekend_past, harmonics, shared);
        let keep: Vec<usize> = (0..rows.len()).filter(|&i| previous[i] == if is_enter { 0.0 } else { 1.0 }).collect();
        let mut sel_features = vec![0.0; keep.len() * cols];
        let mut sel_target = vec![0.0; keep.len()];
        let mut sel_weight = vec![0.0; keep.len()];
        for (m, &i) in keep.iter().enumerate() {
            sel_features[m * cols..(m + 1) * cols].copy_from_slice(&features[i * cols..(i + 1) * cols]);
            sel_target[m] = if is_enter { current[i] } else { 1.0 - current[i] };
            sel_weight[m] = weight[i];
        }
        let beta = fit_logit(&sel_features, &sel_target, &sel_weight, strength, &penalty, cols).ok()?;
        let (feats_ahead, _, _) = basis(&clock, &weekend, harmonics, shared);
        let p: Vec<f64> = (0..ahead.len()).map(|i| logistic((0..cols).map(|j| feats_ahead[i * cols + j] * beta[j]).sum::<f64>())).collect();
        rates.push(p);
    }
    let (enter, leave) = (&rates[0], &rates[1]);
    let walk = |first: f64, begin: usize| -> Vec<f64> {
        let mut path = vec![0.0; enter.len()];
        path[begin] = first;
        let mut prev = first;
        for k in begin + 1..enter.len() {
            let next = prev * (1.0 - leave[k]) + (1.0 - prev) * enter[k];
            path[k] = next;
            prev = next;
        }
        path[PROFILE_LEAD..].to_vec()
    };
    // Das Profil ist die Kette, eingespielt vom stationären Anteil eines Slots zwei Tage früher.
    let profile = walk(enter[0] / (enter[0] + leave[0]), 0);
    let with_state = match start {
        None => profile.clone(),
        Some(s) => walk(s, PROFILE_LEAD),
    };
    Some(Ok((with_state, profile)))
}

/// Präsenz innerhalb der Haltezeit einer Erkennung; Abwesenheit erst nach einer durchgehenden Abwesenheitskette
/// (`_sensor_state`, Python-Zeilen 326–359). `seen` entscheidet, ob ein Wert eine als Präsenz zählende Erkennung
/// ist (Vorgabe der Python-Signatur: `value == 1.0`); jeder andere gültige Wert ist eine Abwesenheit.
fn sensor_state(samples: &[Sample], now_s: i64, settings: &Settings, seen: impl Fn(&Sample) -> bool) -> &'static str {
    let Some(latest) = samples.last() else {
        return "unknown";
    };
    if (now_s - latest.time_s) > settings.sample_max_age_seconds || !valid(latest) {
        return "unknown";
    }
    for (idx, sample) in samples.iter().enumerate().rev() {
        if idx + 1 != samples.len() && (now_s - sample.time_s) > settings.occupancy_hold_seconds {
            break;
        }
        if valid(sample) && seen(sample) {
            return "present";
        }
    }
    let mut since = latest.time_s;
    for sample in samples[..samples.len() - 1].iter().rev() {
        if !valid(sample) || seen(sample) {
            break;
        }
        if (since - sample.time_s) > settings.sample_max_age_seconds {
            break;
        }
        since = sample.time_s;
    }
    if (now_s - since) >= settings.absence_delay_seconds { "absent" } else { "unknown" }
}

/// `Time.fromisoformat` der Störfenster: `HH:MM` (oder `HH:MM:SS`) → Sekunden seit Ortszeit-Mitternacht.
fn parse_clock_s(text: &str) -> Result<i64, String> {
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return Err(format!("Presence forecast requires an ignore window as HH:MM, got {text:?}"));
    }
    let mut secs = [0i64; 3];
    for (i, slot) in secs.iter_mut().enumerate().take(parts.len()) {
        *slot = parts[i].parse().map_err(|_| format!("Presence forecast requires an ignore window as HH:MM, got {text:?}"))?;
    }
    Ok(secs[0] * 3600 + secs[1] * 60 + secs[2])
}

/// Anwesenheitsprognose: lokale Wochentagsmuster passen und die nahe Zukunft nur mit vergangenen Messwerten
/// korrigieren (Python `forecast_presence`, Zeilen 361–575).
///
/// Produktiver Aufrufer ist der Dienst (`mod.rs::resolve_with`): dort baut er für
/// `presence.provider == "PresenceHistory"` je Zone aus Messspeicher und Konfiguration die Eingabe dieser
/// Funktion (Port der Python-Providerklasse `PresenceHistory.forecast_zone`, presence.py:624–675; deren
/// Einzelaufruf steht in presence.py:646) und hängt sie an [`super::thermal::ThermalWorld::presence`].
/// Die gemeldeten Abwesenheiten kommen dabei aus der Konfiguration (`presence.absences`, in
/// [`Settings::absences`] nach `zone_ids` gefiltert); leer bleibt nur der REST-Abwesenheitsspeicher, den es
/// in Rust nicht gibt (Doku `docs/abweichungen/P09.md`). Ohne Provider oder ohne Messdaten der Fläche bleibt
/// `presence: None`, und
/// die Wärmeplanung lehnt den Lauf mit `Resolve::Unsupported` ab wie bisher.
/// Belege: `tests/ohm_presence_dienst.rs` (echter Dienstweg, Slot-für-Slot gegen diese Funktion) und die
/// Beleg-Vektoren (`tests/vektoren_presence_history.rs`).
pub fn forecast_presence(input: &Input) -> Result<Vec<Estimate>, String> {
    check_input(input)?;
    let settings = &input.settings;
    let tz = input.timezone_name.as_str();
    // quiet = [(Time.fromisoformat(a), Time.fromisoformat(b)) for a, b in ignore_windows]
    let mut quiet: Vec<(i64, i64)> = Vec::with_capacity(input.ignore_windows.len());
    for (a, b) in &input.ignore_windows {
        quiet.push((parse_clock_s(a)?, parse_clock_s(b)?));
    }

    // def seen(sample): eine Erkennung (Wert 1.0) außerhalb der Störfenster zählt als Präsenz.
    let seen = |sample: &Sample| -> bool {
        if sample.value != Some(1.0) {
            return false;
        }
        if quiet.is_empty() {
            return true;
        }
        let utc_ms = sample.time_s * 1000;
        let local = utc_ms + dvhub_types::zones::offset_ms(utc_ms, tz);
        let clock = local.rem_euclid(86_400_000) / 1000;
        !quiet.iter().any(|&(a, b)| if a < b { a <= clock && clock < b } else { clock >= a || clock < b })
    };

    // Gemeldete Abwesenheiten als (Anfang, Ende|None) in Epoche-Sekunden. Ohne Einträge ändert sich nichts.
    let windows: Vec<(i64, Option<i64>)> = match &input.absences {
        Some(list) => list.iter().map(|a| (a.start_s, a.end_s)).collect(),
        None => settings.absences.iter().map(|a| (a.start_s, a.end_s)).collect(),
    };
    let hold = settings.absence_return_hold_minutes * 60;
    let now_epoch = input.now_s as f64;
    let cutoff = input.now_s - settings.history_days * 86_400;
    // Ein doppelter Schlüssel/Zeitpunkt ist ein Ersatz. Letzte Eingabe gewinnt, auch die Ungültigmachung.
    let mut by_time: std::collections::BTreeMap<i64, &Sample> = std::collections::BTreeMap::new();
    for sample in &input.samples {
        if sample.key != input.measurement_key {
            continue;
        }
        let ts = sample.time_s;
        if ts >= cutoff && ts <= input.now_s {
            by_time.insert(ts, sample);
        }
    }
    let timestamps: Vec<i64> = by_time.keys().copied().collect();
    let history: Vec<Sample> = timestamps.iter().map(|&ts| by_time[&ts].clone()).collect();
    // Viertelstunden mit ihrer gehaltenen Präsenz: exakte Überlappung der gehaltenen Werte, kein Minute-Raster.
    // Die gedeckte Zeit ist die Zeit, die ein gültiger Wert hält; eine Erkennung zählt die Haltezeit lang als
    // Präsenz (Vereinigung: ``held_until`` ist das Ende der letzten) innerhalb der Viertelstunde.
    let mut occurrences: std::collections::BTreeMap<i64, (f64, f64)> = std::collections::BTreeMap::new();
    let mut held_until = f64::NEG_INFINITY;
    for (i, &ts) in timestamps.iter().enumerate() {
        let Some(&sample) = by_time.get(&ts) else { continue };
        if !valid(sample) {
            continue;
        }
        let mut cursor = ts as f64;
        let end =
            (cursor + settings.sample_max_age_seconds as f64).min(timestamps.get(i + 1).map_or(now_epoch, |&n| n as f64)).min(now_epoch);
        if seen(sample) {
            held_until = cursor + settings.occupancy_hold_seconds as f64;
            if settings.occupancy_hold_seconds == 0 {
                held_until = end;
            }
        }
        while cursor < end {
            let bucket = (cursor / SLOT_SECONDS as f64).floor() * SLOT_SECONDS as f64;
            let right = end.min(bucket + SLOT_SECONDS as f64);
            if bucket + SLOT_SECONDS as f64 <= now_epoch {
                let occ = occurrences.entry(bucket as i64).or_insert((0.0, 0.0));
                occ.0 += right - cursor;
                occ.1 += (right.min(held_until) - cursor).max(0.0);
            }
            cursor = right;
        }
    }
    // Nur beobachtete Viertelstunden lehren (kein leerer Tag oder Sensorausfall ist eine Abwesenheit) und nicht
    // die einer gemeldeten Abwesenheit: das ist kein lernbares Tagesmuster.
    let known: Vec<i64> = occurrences
        .iter()
        .filter(|&(stamp, &(covered, _))| {
            covered / SLOT_SECONDS as f64 >= settings.minimum_bucket_coverage
                && !windows.iter().any(|&(a, b)| a < stamp + SLOT_SECONDS && b.is_none_or(|b| *stamp < b))
        })
        .map(|(&stamp, _)| stamp)
        .collect();
    let state: Vec<f64> = known
        .iter()
        .map(|&s| {
            let held = occurrences.get(&s).map_or(0.0, |&(_, h)| h);
            if held / SLOT_SECONDS as f64 >= OCCUPIED_SHARE { 1.0 } else { 0.0 }
        })
        .collect();
    let days = known.len() as f64 / 96.0;
    let provisional = days < settings.minimum_support_days as f64;
    let sensor = sensor_state(&history, input.now_s, settings, seen);
    let quarter = (now_epoch / SLOT_SECONDS as f64).floor() as i64 * SLOT_SECONDS;
    let count = input.starts_s.last().map_or(0, |&last| ((last - quarter) as f64 / SLOT_SECONDS as f64).floor() as i64 + 1);
    let mut probability_path: Option<Vec<f64>> = None;
    let mut baseline_path: Option<Vec<f64>> = None;
    if days >= 1.0 && count > 0 {
        let start = match sensor {
            "present" => Some(1.0),
            "absent" => Some(0.0),
            _ => None,
        };
        if let Some(result) = markov_paths(&known, &state, now_epoch, count as usize, start, tz, settings.recency_half_life_days) {
            let (p, b) = result?;
            probability_path = Some(p);
            baseline_path = Some(b);
        }
    }
    Ok(estimate_slots(
        input,
        &PresenceContext {
            windows: &windows,
            hold,
            now_epoch,
            quarter,
            sensor,
            probability_path: probability_path.as_deref(),
            baseline_path: baseline_path.as_deref(),
            days,
            provisional,
        },
    ))
}

/// Was `forecast_presence` aus Historie, Sensor und Konfiguration gelernt hat; Grundlage der Schätzung je Startzeit.
struct PresenceContext<'a> {
    windows: &'a [(i64, Option<i64>)],
    hold: i64,
    now_epoch: f64,
    quarter: i64,
    sensor: &'a str,
    probability_path: Option<&'a [f64]>,
    baseline_path: Option<&'a [f64]>,
    days: f64,
    provisional: bool,
}

/// Eine Schätzung je Startzeit: Pfad der Markov-Kette, dann Sensor, gemeldete Abwesenheit und manuelle Korrektur darüber.
fn estimate_slots(input: &Input, cx: &PresenceContext) -> Vec<Estimate> {
    let settings = &input.settings;
    let PresenceContext { windows, hold, now_epoch, quarter, sensor, probability_path, baseline_path, days, provisional } = *cx;
    let mut output: Vec<Estimate> = Vec::with_capacity(input.starts_s.len());
    for (index, &start) in input.starts_s.iter().enumerate() {
        let interval_end = match (index, input.first_interval_end_s) {
            (0, Some(partial_end)) => partial_end,
            _ => start + SLOT_SECONDS,
        };
        let k = ((start - quarter) as f64 / SLOT_SECONDS as f64).floor() as usize;
        let mut probability = probability_path.map(|path| path[k]);
        let historical = baseline_path.map(|path| path[k]);
        let mut source = if probability.is_some() { "history" } else { "unknown" };
        let ahead = start as f64 - now_epoch;
        if ahead < settings.local_correction_seconds as f64 {
            // Der Sensorzustand steckt im Pfad; ein unfitter Sensor kann keine Near-Term-Komfortsenkung
            // rechtfertigen.
            if sensor == "present" {
                // Eine Erkennung hält die Haltezeit lang als Präsenz: bis dahin sicher.
                let held = ahead <= settings.occupancy_hold_seconds as f64;
                if probability.is_none() || held {
                    probability = Some(1.0);
                }
                source = "sensor_present";
            } else if sensor == "absent" && probability.is_some() {
                source = "sensor_absent";
            } else if sensor == "unknown" {
                source = "unknown";
            }
        }
        // Zu wenig Historie senkt den Komfort nie ohne Opt-in (die Wahrscheinlichkeit bleibt).
        let mut require_comfort = source == "unknown"
            || match probability {
                None => true,
                Some(p) => p > settings.absence_probability_threshold || (provisional && !settings.allow_provisional_setback),
            };
        let mut upper = probability;
        if !windows.is_empty() {
            let (first, last) = (start, interval_end);
            if windows.iter().any(|&(a, b)| a <= first && b.is_none_or(|b| last <= b)) {
                if source != "sensor_present" {
                    // jemand ist gerade zu Hause: der Sensor gewinnt
                    probability = Some(0.0);
                    upper = Some(0.0);
                    source = "reported_absence";
                    require_comfort = false;
                }
            } else if windows.iter().any(|&(_, b)| b.is_some_and(|b| (first < b && b < last) || (b <= first && first < b + hold))) {
                // Die Viertelstunde der gemeldeten Rückkehr und die Haltezeit danach brauchen Komfort, damit die
                // Planung den Raum mit ihrer normalen Aufheiz-/Wiederanlauf-Logik vorwärmt.
                probability = Some(1.0);
                upper = Some(1.0);
                source = "reported_return";
                require_comfort = true;
            }
        }
        if let Some(correction) = &input.correction
            && correction.issued_at_s <= input.now_s
            && input.now_s < correction.valid_until_s
            && start >= correction.issued_at_s
            && interval_end <= correction.valid_until_s
        {
            // Eine Viertelstunde über die Rückkehrgrenze hinweg muss schon komfortabel sein.
            if correction.kind == "comfort" {
                probability = Some(1.0);
                upper = Some(1.0);
                source = "manual_comfort";
                require_comfort = true;
            } else if sensor != "present" && ahead >= 0.0 {
                probability = Some(0.0);
                upper = Some(0.0);
                source = "manual_away";
                require_comfort = false;
            }
        }
        output.push(Estimate {
            start_s: start,
            probability,
            historical_probability: historical,
            probability_upper: upper,
            support_days: days as i64,
            history_is_provisional: provisional,
            require_comfort,
            source: source.to_string(),
        });
    }
    output
}
