//! Datenmodell der GENETIC-Lösung (`geneticsolution.py`, `terminalvalue.py`).
//!
//! Reine Daten ohne versteckte Invarianten: der Rust-GA füllt diese Strukturen am Ende eines
//! Laufs (Python: `GeneticOptimization.optimize_ems`, Rückgabe `GeneticSolution(...)`), die
//! Ausgabeschicht in [`super`] macht daraus die JSON-Antworten des EOS-Servers.
//!
//! Feldnamen und -reihenfolge wie in Python (Pydantic-Deklarationsreihenfolge), damit
//! `serde_json::to_value` dieselbe Schlüsselfolge liefert (Workspace-`serde_json` mit
//! `preserve_order`). Abgeleitete Felder (`@computed_field`, alte deutsche Namen wie
//! `Last_Wh_pro_Stunde`, `eautocharge_hours_float`, `pv_akku`) sind **nicht** Teil der
//! Strukturen; sie entstehen erst in [`super::optimize_response`]. Beim Einlesen eines Python-
//! Dumps (`model_dump(mode="json")`, enthält diese Felder) werden sie ignoriert bzw. bei
//! `parameters` vor dem Einlesen entfernt.
//!
//! NaN: Python legt NaN in `list[float]` ab, der Server schreibt es als JSON `null`. Beim
//! Einlesen wird `null` in Zahlenreihen wieder zu NaN, beim Schreiben NaN/±inf zu `null`
//! (serde_json-Verhalten für nicht endliche Zahlen).
//!
//! E (`soc_value_steps`, #1532) hat wie in Python kein eigenes Lösungsfeld: es erscheint nur in
//! `parameters.ev` (und `eauto`) und kommt über die Parameter mit. D (#1531, Schwellen-
//! Spitzenkappung): `peak_shaving_wh_per_hour` im Ergebnis (aus `SimResult::peak_shaving`, ohne
//! Netzbezugsgrenze `null`), Klemm-Ausnahme in [`super::soc_clamped_operation_factors`] und
//! [`super::plan::PlanInstruction::peak_shaving_threshold_w`] an jeder FRBC-Anweisung.

use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone, Utc};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::params::GeneticOptimizationParameters;

// --------------------------------------------------------------------------- Hilfstypen

/// Geordnete Zuordnung `device_id → Wert` (Python-`dict`, Einfügereihenfolge bleibt erhalten).
///
/// Als Liste von Paaren gespeichert, damit die Reihenfolge der Geräte (Python: Reihenfolge der
/// `home_appliances`) ohne zusätzliche Abhängigkeit erhalten bleibt. Doppelte Schlüssel prüft der
/// Typ nicht; [`OrderedMap::insert`] ersetzt an Ort und Stelle (wie `dict[key] = value`).
#[derive(Debug, Clone, PartialEq)]
pub struct OrderedMap<V>(pub Vec<(String, V)>);

impl<V> Default for OrderedMap<V> {
    fn default() -> Self {
        OrderedMap(Vec::new())
    }
}

impl<V> OrderedMap<V> {
    pub fn new() -> Self {
        Self::default()
    }

    /// `dict[key] = value`: vorhandenen Schlüssel an seiner Stelle ersetzen, sonst anhängen.
    pub fn insert(&mut self, key: impl Into<String>, value: V) {
        let key = key.into();
        if let Some(slot) = self.0.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = value;
        } else {
            self.0.push((key, value));
        }
    }

    pub fn get(&self, key: &str) -> Option<&V> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<V: Serialize> Serialize for OrderedMap<V> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

impl<'de, V: Deserialize<'de>> Deserialize<'de> for OrderedMap<V> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visit<V>(std::marker::PhantomData<V>);
        impl<'de, V: Deserialize<'de>> serde::de::Visitor<'de> for Visit<V> {
            type Value = OrderedMap<V>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a map")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
                let mut out = OrderedMap::new();
                while let Some((k, v)) = a.next_entry::<String, V>()? {
                    out.insert(k, v);
                }
                Ok(out)
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(OrderedMap::new())
            }
        }
        d.deserialize_any(Visit(std::marker::PhantomData))
    }
}

/// Serde-Helfer: Zahlen, bei denen JSON `null` für NaN steht.
pub mod nan {
    use super::*;

    /// `f64`; `null` → NaN.
    pub fn de_f64<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
        Ok(Option::<f64>::deserialize(d)?.unwrap_or(f64::NAN))
    }

    /// `list[float]`; `null`-Einträge → NaN, `null` als ganze Liste → leer.
    pub fn de_vec<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<f64>, D::Error> {
        let v = Option::<Vec<Option<f64>>>::deserialize(d)?.unwrap_or_default();
        Ok(v.into_iter().map(|x| x.unwrap_or(f64::NAN)).collect())
    }

    /// `Optional[list[float]]`; `null` → `None`, `null`-Einträge → NaN.
    pub fn de_opt_vec<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<f64>>, D::Error> {
        let v = Option::<Vec<Option<f64>>>::deserialize(d)?;
        Ok(v.map(|v| v.into_iter().map(|x| x.unwrap_or(f64::NAN)).collect()))
    }

    /// `dict[str, list[float]]` mit NaN-fähigen Reihen.
    pub fn de_map_vec<'de, D: Deserializer<'de>>(d: D) -> Result<OrderedMap<Vec<f64>>, D::Error> {
        let m = Option::<OrderedMap<Vec<Option<f64>>>>::deserialize(d)?.unwrap_or_default();
        Ok(OrderedMap(m.0.into_iter().map(|(k, v)| (k, v.into_iter().map(|x| x.unwrap_or(f64::NAN)).collect())).collect()))
    }

    /// `Optional[dict[str, list[float]]]` mit NaN-fähigen Reihen.
    pub fn de_opt_map_vec<'de, D: Deserializer<'de>>(d: D) -> Result<Option<OrderedMap<Vec<f64>>>, D::Error> {
        let m = Option::<OrderedMap<Vec<Option<f64>>>>::deserialize(d)?;
        Ok(m.map(|m| OrderedMap(m.0.into_iter().map(|(k, v)| (k, v.into_iter().map(|x| x.unwrap_or(f64::NAN)).collect())).collect())))
    }
}

/// Serde-Helfer für Zeitpunkte im Pydantic-JSON-Format (`2026-11-10T10:00:00+01:00`,
/// Mikrosekunden nur wenn ≠ 0, Versatz 0 als `Z`).
pub mod pydt {
    use super::*;

    /// Python-Zeitpunkt aus JSON lesen (ISO 8601 mit Versatz oder `Z`; ohne Versatz als UTC).
    pub fn parse(text: &str) -> Result<DateTime<FixedOffset>, String> {
        let t = text.trim();
        if let Ok(dt) = DateTime::parse_from_rfc3339(t) {
            return Ok(dt);
        }
        for fmt in ["%Y-%m-%dT%H:%M:%S%.f%:z", "%Y-%m-%dT%H:%M%:z", "%Y-%m-%d %H:%M:%S%.f%:z"] {
            if let Ok(dt) = DateTime::parse_from_str(t, fmt) {
                return Ok(dt);
            }
        }
        for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"] {
            if let Ok(n) = NaiveDateTime::parse_from_str(t.trim_end_matches('Z'), fmt) {
                return Ok(Utc.from_utc_datetime(&n).fixed_offset());
            }
        }
        Err(format!("invalid datetime: {t}"))
    }

    pub fn serialize<S: Serializer, Z: TimeZone>(dt: &DateTime<Z>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&crate::solution::format_pydantic(dt))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<FixedOffset>, D::Error> {
        let s = String::deserialize(d)?;
        parse(&s).map_err(D::Error::custom)
    }

    pub mod opt {
        use super::*;

        pub fn serialize<S: Serializer>(dt: &Option<DateTime<FixedOffset>>, s: S) -> Result<S::Ok, S::Error> {
            match dt {
                Some(dt) => s.serialize_str(&crate::solution::format_pydantic(dt)),
                None => s.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DateTime<FixedOffset>>, D::Error> {
            match Option::<String>::deserialize(d)? {
                Some(s) => super::parse(&s).map(Some).map_err(D::Error::custom),
                None => Ok(None),
            }
        }
    }

    /// `dict[str, list[DateTime]]`.
    pub mod map_vec {
        use super::*;

        pub fn serialize<S: Serializer>(m: &OrderedMap<Vec<DateTime<FixedOffset>>>, s: S) -> Result<S::Ok, S::Error> {
            let conv = OrderedMap(
                m.0.iter().map(|(k, v)| (k.clone(), v.iter().map(crate::solution::format_pydantic).collect::<Vec<_>>())).collect(),
            );
            conv.serialize(s)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<OrderedMap<Vec<DateTime<FixedOffset>>>, D::Error> {
            let m = Option::<OrderedMap<Vec<String>>>::deserialize(d)?.unwrap_or_default();
            let mut out = OrderedMap::new();
            for (k, v) in m.0 {
                let list = v.iter().map(|s| super::parse(s)).collect::<Result<Vec<_>, _>>().map_err(D::Error::custom)?;
                out.insert(k, list);
            }
            Ok(out)
        }
    }
}

/// Aliasse auflösen wie Pydantic (`validation_alias=AliasChoices(neu, alt)`): ist der neue Name
/// da, fliegt der alte (im Dump ein `computed_field`) raus, sonst wird der alte umbenannt.
pub(crate) fn normalize_aliases(obj: &mut Map<String, Value>, pairs: &[(&str, &str)]) {
    for (canonical, alias) in pairs {
        if obj.contains_key(*canonical) {
            obj.shift_remove(*alias);
        } else if let Some(v) = obj.shift_remove(*alias) {
            obj.insert((*canonical).to_string(), v);
        }
    }
}

/// `parameters` aus einem Python-Dump lesen: die `computed_field`s (`pv_akku`, `eauto`, deutsche
/// `ems`-Namen) würden mit den serde-Aliassen in `params.rs` als doppelte Felder kollidieren.
fn de_parameters<'de, D: Deserializer<'de>>(d: D) -> Result<GeneticOptimizationParameters, D::Error> {
    let mut v = Value::deserialize(d)?;
    if let Value::Object(top) = &mut v {
        normalize_aliases(top, &[("pv_battery", "pv_akku"), ("ev", "eauto")]);
        if let Some(Value::Object(ems)) = top.get_mut("ems") {
            normalize_aliases(
                ems,
                &[
                    ("pv_forecast_wh", "pv_prognose_wh"),
                    ("electricity_price_per_wh", "strompreis_euro_pro_wh"),
                    ("feed_in_tariff_per_wh", "einspeiseverguetung_euro_pro_wh"),
                    ("price_per_wh_battery", "preis_euro_pro_wh_akku"),
                    ("total_load", "gesamtlast"),
                ],
            );
        }
    }
    GeneticOptimizationParameters::deserialize(v).map_err(D::Error::custom)
}

/// Serialisiert `parameters` in Python-Form, aber ohne `computed_field`s und ohne Zeitzonen-
/// Umrechnung (die macht [`super::parameters_json`] mit dem Kontext).
fn ser_parameters<S: Serializer>(p: &GeneticOptimizationParameters, s: S) -> Result<S::Ok, S::Error> {
    super::parameters_json(p, None, false).serialize(s)
}

/// `GeneticSimulationResult` aus einem Python-Dump: alte deutsche Namen auflösen.
fn de_result<'de, D: Deserializer<'de>>(d: D) -> Result<GeneticSimulationResult, D::Error> {
    let mut v = Value::deserialize(d)?;
    if let Value::Object(m) = &mut v {
        normalize_aliases(m, RESULT_ALIASES);
    }
    GeneticSimulationResult::deserialize(v).map_err(D::Error::custom)
}

/// (neuer Name, alter deutscher Name) von `GeneticSimulationResult`, in der Reihenfolge der
/// `computed_field`s im Python-Modell (so erscheinen sie auch im Dump).
pub(crate) const RESULT_ALIASES: &[(&str, &str)] = &[
    ("load_wh_per_hour", "Last_Wh_pro_Stunde"),
    ("ev_soc_per_hour", "EAuto_SoC_pro_Stunde"),
    ("revenue_per_hour", "Einnahmen_Euro_pro_Stunde"),
    ("total_losses", "Gesamt_Verluste"),
    ("total_balance", "Gesamtbilanz_Euro"),
    ("total_revenue", "Gesamteinnahmen_Euro"),
    ("total_costs", "Gesamtkosten_Euro"),
    ("home_appliance_wh_per_hour", "Home_appliance_wh_per_hour"),
    ("costs_per_hour", "Kosten_Euro_pro_Stunde"),
    ("grid_consumption_wh_per_hour", "Netzbezug_Wh_pro_Stunde"),
    ("grid_feed_in_wh_per_hour", "Netzeinspeisung_Wh_pro_Stunde"),
    ("losses_per_hour", "Verluste_Pro_Stunde"),
    ("battery_soc_per_hour", "akku_soc_pro_stunde"),
    ("electricity_price", "Electricity_price"),
    ("feed_in_tariff", "Feed_in_tariff"),
];

fn default_interval_seconds() -> i64 {
    3600
}
fn default_continuation_mode() -> String {
    "FIXED".into()
}

// --------------------------------------------------------------------------- Lösung

/// `GeneticSolution` – Ergebnis eines GENETIC-Laufs (Antwort von `POST /v1/optimize`).
///
/// Alle Steuerreihen (`ac_charge`, `dc_charge`, `discharge_allowed`, `battery_grid_export_*`,
/// `ev_charge_hours_float`) haben ein Element je Slot (`interval_seconds`). Bei
/// `controls_start_at_now == true` (heutiger GENETIC-Lauf) beginnen sie beim Slot von
/// `start_solution_datetime`, sonst (alte Nutzlasten) um Mitternacht des Starttags.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeneticSolution {
    /// Eingabeparameter des Laufs, wie sie der Optimierer am Ende hält (Python ersetzt im Lauf
    /// z. B. die Prognosereihen durch die ab „jetzt“ und füllt `time_windows` der Geräte).
    #[serde(deserialize_with = "de_parameters", serialize_with = "ser_parameters")]
    pub parameters: GeneticOptimizationParameters,
    /// AC-Laden (aus dem Netz) je Slot als Anteil der Ladeleistung 0.0–1.0.
    #[serde(deserialize_with = "nan::de_vec")]
    pub ac_charge: Vec<f64>,
    /// DC-Laden (PV) je Slot, Anteil 0–1 (heute 0.0/1.0 = gesperrt/erlaubt).
    #[serde(deserialize_with = "nan::de_vec")]
    pub dc_charge: Vec<f64>,
    /// Entladen für die Hauslast erlaubt (1) oder nicht (0), je Slot.
    pub discharge_allowed: Vec<i64>,
    /// E-Auto-Ladefaktor je Slot (0.0–1.0); `None` ohne E-Auto oder wenn es schon voll genug ist.
    #[serde(default, deserialize_with = "nan::de_opt_vec")]
    pub ev_charge_hours_float: Option<Vec<f64>>,
    /// Simulationsergebnis der besten Lösung.
    #[serde(deserialize_with = "de_result")]
    pub result: GeneticSimulationResult,
    /// E-Auto-Zustand nach der Simulation (`Battery.to_dict()`), `None` ohne E-Auto.
    #[serde(default)]
    pub ev_obj: Option<ElectricVehicleResult>,
    /// Stunde des Laufbeginns (Ortszeit, `ems.start_datetime.hour`).
    #[serde(default)]
    pub start_hour: i64,
    /// Bestes Genom (Warmstart für den nächsten Lauf); Python: `list[float]`.
    #[serde(default, deserialize_with = "nan::de_opt_vec")]
    pub start_solution: Option<Vec<f64>>,
    /// Veraltet: Startslot des einzigen Geräts (nur stündlich mit genau einem Gerät), sonst `None`.
    #[serde(default)]
    pub washingstart: Option<i64>,
    /// Kennzahlen der Endpopulation: `bilanz`, `verluste`, `nebenbedingung` (je Individuum).
    #[serde(default, deserialize_with = "nan::de_opt_map_vec")]
    pub extra_data: Option<OrderedMap<Vec<f64>>>,
    /// Verlauf der Fitness je Generation und Laufstatistik.
    #[serde(default)]
    pub fitness_history: Option<FitnessHistory>,
    /// Fester Seed des Laufs (`None` = zufällig).
    #[serde(default)]
    pub fixed_seed: Option<i64>,
    /// Steuerreihen beginnen beim Laufzeitpunkt statt um Mitternacht (heute immer `true`).
    #[serde(default)]
    pub controls_start_at_now: bool,
    /// Akku-Export ins Netz erlaubt (1) je Slot; leer ohne Direktvermarktung.
    #[serde(default)]
    pub battery_grid_export_allowed: Vec<i64>,
    /// Endwert der Restenergie im Akku (mit Kurve); `None` nur bei sehr alten Lösungen.
    #[serde(default)]
    pub terminal_value: Option<TerminalValueResult>,
    /// Akku-Exportstufe je Slot als Anteil der Entladeleistung; leer ohne Direktvermarktung.
    #[serde(default, deserialize_with = "nan::de_vec")]
    pub battery_grid_export_factor: Vec<f64>,
    /// Beginn des Slots, den Gen 0 von `start_solution` steuert (Python: Slot 0 des Laufs, in
    /// der Zeitzone `general.timezone`).
    #[serde(default, with = "pydt::opt")]
    pub start_solution_datetime: Option<DateTime<FixedOffset>>,
    /// Geplante Startzeitpunkte je Gerät (`device_id`), Ortszeit `general.timezone`.
    #[serde(default, with = "pydt::map_vec")]
    pub appliance_starts: OrderedMap<Vec<DateTime<FixedOffset>>>,
    /// Je Gerät mit `deadline_datetime`: Frist verfehlt (oder gar nicht eingeplant).
    #[serde(default)]
    pub appliance_deadline_missed: OrderedMap<bool>,
    /// Slotlänge der Ergebnis- und Steuerreihen in Sekunden (900 oder 3600).
    #[serde(default = "default_interval_seconds")]
    pub interval_seconds: i64,
}

/// `GeneticSimulationResult` – Reihen der Simulation je Slot ab Laufbeginn (trotz der Namen
/// `*_per_hour` je Slot, Energie in Wh je Slot, Geld in Währung je Slot).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeneticSimulationResult {
    /// Gesamtlast [Wh/Slot].
    #[serde(deserialize_with = "nan::de_vec")]
    pub load_wh_per_hour: Vec<f64>,
    /// SoC des E-Autos [%] je Slot (0 ohne E-Auto).
    #[serde(deserialize_with = "nan::de_vec")]
    pub ev_soc_per_hour: Vec<f64>,
    /// Einspeiseerlös [Währung/Slot].
    #[serde(deserialize_with = "nan::de_vec")]
    pub revenue_per_hour: Vec<f64>,
    /// Summe der Verluste [Wh].
    #[serde(deserialize_with = "nan::de_f64")]
    pub total_losses: f64,
    /// Erlöse minus Kosten [Währung] (Python: `total_balance`).
    #[serde(deserialize_with = "nan::de_f64")]
    pub total_balance: f64,
    /// Summe der Erlöse [Währung].
    #[serde(deserialize_with = "nan::de_f64")]
    pub total_revenue: f64,
    /// Summe der Kosten [Währung].
    #[serde(deserialize_with = "nan::de_f64")]
    pub total_costs: f64,
    /// Energie aller Haushaltsgeräte [Wh/Slot]; `None`/NaN erlaubt.
    pub home_appliance_wh_per_hour: Vec<Option<f64>>,
    /// Netzbezugskosten [Währung/Slot].
    #[serde(deserialize_with = "nan::de_vec")]
    pub costs_per_hour: Vec<f64>,
    /// Netzbezug [Wh/Slot].
    #[serde(deserialize_with = "nan::de_vec")]
    pub grid_consumption_wh_per_hour: Vec<f64>,
    /// Netzeinspeisung [Wh/Slot].
    #[serde(deserialize_with = "nan::de_vec")]
    pub grid_feed_in_wh_per_hour: Vec<f64>,
    /// Verluste [Wh/Slot].
    #[serde(deserialize_with = "nan::de_vec")]
    pub losses_per_hour: Vec<f64>,
    /// SoC des Hausakkus [%] am Slotbeginn.
    #[serde(deserialize_with = "nan::de_vec")]
    pub battery_soc_per_hour: Vec<f64>,
    /// Verwendeter Bezugspreis [Währung/Wh] je Slot.
    #[serde(deserialize_with = "nan::de_vec")]
    pub electricity_price: Vec<f64>,
    /// D (#1531): AC-Energie [Wh/Slot], die der Akku in gehaltenen Slots (`discharge_allowed = 0`)
    /// für den Bezug über `max_grid_import_power_w` lieferte; 0 ohne Kappung, `None` ohne Grenze.
    #[serde(default, deserialize_with = "nan::de_opt_vec")]
    pub peak_shaving_wh_per_hour: Option<Vec<f64>>,
    /// Energie je Gerät (`device_id`) [Wh/Slot].
    #[serde(default, deserialize_with = "nan::de_map_vec")]
    pub home_appliance_energy_wh: OrderedMap<Vec<f64>>,
    /// Verwendete Einspeisevergütung [Währung/Wh] je Slot.
    #[serde(default, deserialize_with = "nan::de_vec")]
    pub feed_in_tariff: Vec<f64>,
    /// Belegung je Gerät (läuft im Slot, auch in Phasen ohne Leistung).
    #[serde(default)]
    pub home_appliance_running: OrderedMap<Vec<bool>>,
}

/// `ElectricVehicleResult` – `ev_obj`, aus `Battery.to_dict()` des simulierten E-Autos.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElectricVehicleResult {
    pub device_id: String,
    /// Länge der Simulationsreihen in Slots (Python: `prediction_hours`, trotz des Namens Slots).
    pub hours: i64,
    /// Ladefaktor je Slot.
    #[serde(deserialize_with = "nan::de_vec")]
    pub charge_array: Vec<f64>,
    /// Entladen je Slot (0/1).
    pub discharge_array: Vec<i64>,
    pub discharging_efficiency: f64,
    /// Kapazität [Wh] (Python `int`).
    pub capacity_wh: i64,
    pub charging_efficiency: f64,
    /// Maximale Ladeleistung [W] (Python `int`; ein Wert mit Nachkommaanteil wäre dort ein
    /// Validierungsfehler).
    pub max_charge_power_w: i64,
    /// Energieinhalt am Ende der Simulation [Wh].
    #[serde(deserialize_with = "nan::de_f64")]
    pub soc_wh: f64,
    /// SoC zu Beginn [%].
    pub initial_soc_percentage: i64,
}

/// `fitness_history` (Python `dict[str, Any]`, Werte aus dem DEAP-Logbuch).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitnessHistory {
    /// Generationsnummern (0 = Startpopulation).
    #[serde(rename = "gen")]
    pub generation: Vec<i64>,
    #[serde(deserialize_with = "nan::de_vec")]
    pub avg: Vec<f64>,
    #[serde(deserialize_with = "nan::de_vec")]
    pub max: Vec<f64>,
    #[serde(deserialize_with = "nan::de_vec")]
    pub min: Vec<f64>,
    #[serde(deserialize_with = "nan::de_vec")]
    pub diversity: Vec<f64>,
    pub stagnation: Vec<i64>,
    pub immigrants: Vec<i64>,
    /// 1 in Generationen mit weichem Neustart.
    pub restart: Vec<i64>,
    pub fitness_cache: FitnessCacheStats,
    /// Leer (`{}`), wenn die adaptive Evolution abbrach.
    #[serde(default)]
    pub adaptive_evolution: AdaptiveEvolutionMetrics,
    pub local_search: LocalSearchStats,
    /// Weitere/künftige Schlüssel unverändert durchreichen.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitnessCacheStats {
    pub hits: i64,
    pub misses: i64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub hit_rate: f64,
    pub keys: i64,
}

/// `_adaptive_evolution_metrics`; alle Felder fehlen, wenn Python `{}` liefert.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AdaptiveEvolutionMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_restarts: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub immigrants: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_diversity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_diversity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_stagnation: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalSearchStats {
    pub evaluations: i64,
    pub improvements: i64,
    /// NaN ohne lokale Suche (JSON `null`).
    #[serde(deserialize_with = "nan::de_f64")]
    pub initial_fitness: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub final_fitness: f64,
}

// --------------------------------------------------------------------------- Endwert

/// `TerminalValueCurve` – stückweise lineare Wertkurve der Restenergie (auch für
/// `TailValueCurve`: das Feld ist als `TerminalValueCurve` deklariert, Pydantic serialisiert
/// nur diese Felder).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TerminalValueCurve {
    /// Stützstellen der nutzbaren AC-Energie [Wh].
    #[serde(default, deserialize_with = "nan::de_vec")]
    pub energy_wh: Vec<f64>,
    /// Kumulierter Wert je Stützstelle [EUR].
    #[serde(default, deserialize_with = "nan::de_vec")]
    pub value_euro: Vec<f64>,
    /// Anteil Tail-Betrieb je Stützstelle [EUR]; leer bei der Proxy-Kurve.
    #[serde(default, deserialize_with = "nan::de_vec")]
    pub operating_value_euro: Vec<f64>,
    /// Anteil Fortsetzungswert je Stützstelle [EUR]; leer bei der Proxy-Kurve.
    #[serde(default, deserialize_with = "nan::de_vec")]
    pub continuation_value_euro: Vec<f64>,
    /// Grenzwert des Segments ab jeder Stützstelle [EUR/kWh].
    #[serde(default, deserialize_with = "nan::de_vec")]
    pub marginal_euro_per_kwh: Vec<f64>,
    /// Knick: bis hier durch Restlast gedeckt [Wh].
    #[serde(default, deserialize_with = "nan::de_f64")]
    pub residual_energy_wh: f64,
    /// Anzahl der Slots, aus denen die Kurve abgeleitet ist.
    #[serde(default)]
    pub window_slots: i64,
}

/// `TailDiagnostics` – Prognosezusammenfassung der deterministischen Tail-Optimierung.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TailDiagnostics {
    #[serde(default)]
    pub slots: i64,
    #[serde(default)]
    pub slot_hours: f64,
    #[serde(default)]
    pub soc_grid_points: i64,
    #[serde(default)]
    pub min_import_price_euro_per_kwh: f64,
    #[serde(default)]
    pub max_import_price_euro_per_kwh: f64,
    #[serde(default)]
    pub min_feed_in_tariff_euro_per_kwh: f64,
    #[serde(default)]
    pub max_feed_in_tariff_euro_per_kwh: f64,
    #[serde(default)]
    pub negative_import_price_slots: i64,
    #[serde(default)]
    pub positive_battery_export_slots: i64,
}

/// `TailPlanSlot` – ein Diagnose-Slot des optimalen Tail-Pfads (nie Steuerbefehl).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TailPlanSlot {
    pub slot: i64,
    pub hour_from_start: f64,
    pub action: String,
    #[serde(default)]
    pub alternative_action: String,
    #[serde(default, deserialize_with = "nan::de_f64")]
    pub decision_margin_euro: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub soc_start_percentage: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub soc_end_percentage: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub pv_wh: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub load_wh: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub grid_import_wh: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub grid_export_wh: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub battery_charge_wh: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub battery_discharge_wh: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub import_price_euro_per_kwh: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub feed_in_tariff_euro_per_kwh: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub slot_value_euro: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub remaining_value_euro: f64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub ac_charge_factor: f64,
    pub dc_charge_allowed: i64,
    pub discharge_allowed: i64,
    #[serde(deserialize_with = "nan::de_f64")]
    pub battery_grid_export_factor: f64,
}

/// `TerminalValueResult` – was der Optimierer für die Restenergie gutgeschrieben hat.
///
/// Hinweis: Python deklariert die ersten vier Felder als `float = 0` (Ganzzahl-Vorgabe). Setzt
/// der Lauf sie nicht, schreibt Python `0` statt `0.0`. Der GENETIC-Lauf setzt sie immer; hier
/// sind sie stets `f64`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerminalValueResult {
    #[serde(default)]
    pub control_horizon_hours: f64,
    #[serde(default)]
    pub requested_tail_hours: f64,
    #[serde(default)]
    pub effective_tail_hours: f64,
    #[serde(default)]
    pub tail_end_hour: f64,
    /// `FIXED` oder `AUTO`.
    #[serde(default = "default_continuation_mode")]
    pub continuation_mode: String,
    /// `TAIL`, `AUTO` oder `FIXED`.
    pub mode: String,
    /// Nutzbare AC-Energie im Akku am Horizontende [Wh].
    #[serde(default, deserialize_with = "nan::de_f64")]
    pub battery_energy_wh: f64,
    /// Gutschrift auf die Bilanz [EUR].
    #[serde(default, deserialize_with = "nan::de_f64")]
    pub credited_euro: f64,
    #[serde(default, deserialize_with = "nan::de_f64")]
    pub tail_operating_euro: f64,
    #[serde(default, deserialize_with = "nan::de_f64")]
    pub continuation_value_euro: f64,
    /// Kombinierte Kurve (Tail + Fortsetzung); `None` im FIXED-Modus.
    #[serde(default)]
    pub curve: Option<TerminalValueCurve>,
    /// AUTO-Proxy am Tail-Ende.
    #[serde(default)]
    pub continuation_curve: Option<TerminalValueCurve>,
    #[serde(default)]
    pub tail_diagnostics: Option<TailDiagnostics>,
    #[serde(default)]
    pub tail_plan: Vec<TailPlanSlot>,
    /// Begründung des Modus (leer bei AUTO/TAIL).
    #[serde(default)]
    pub reason: String,
}

impl GeneticSolution {
    /// Python-JSON tolerant einlesen, auch mit nur den alten Namen `eautocharge_hours_float`/
    /// `eauto_obj` (Pydantic-`AliasChoices`). Die abgeleitete serde-Variante liest den
    /// Python-Dump direkt (die alten Namen sind dort zusätzliche `computed_field`s und werden
    /// ignoriert), kennt aber keine Aliasse, weil serde bei beiden Namen zugleich
    /// „duplicate field“ melden würde.
    pub fn from_value(mut v: Value) -> Result<Self, serde_json::Error> {
        if let Value::Object(m) = &mut v {
            normalize_aliases(m, &[("ev_charge_hours_float", "eautocharge_hours_float"), ("ev_obj", "eauto_obj")]);
        }
        serde_json::from_value(v)
    }
}
