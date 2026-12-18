//! `PydanticDateTimeDataFrame.from_dataframe(df)` als JSON (`core/pydantic.py`).
//!
//! Python baut einen pandas-DataFrame mit `DatetimeIndex` (`pd.date_range(start, periods,
//! freq="<interval>s")`) und serialisiert ihn als
//! `{"data": {<index>: {<spalte>: <wert>}}, "dtypes": {...}, "tz": ..., "datetime_columns": [...]}`:
//!
//! * Zeilenschlüssel: pendulum-Format in der **Serverzone**. `from_dataframe` formatiert sie
//!   zwar in `tz`, aber der Feld-Validator von `data` formatiert sie erneut mit
//!   `info.data.get("tz")` – und `tz` ist zu dem Zeitpunkt noch nicht validiert (Feldreihenfolge),
//!   also `None` → `pendulum.local_timezone()`. Aus demselben Grund bleibt die `date_time`-Spalte
//!   ein `pd.Timestamp` in `tz` (Pydantic-Format).
//! * `date_time`-Spalte: pendulum-`DateTime` → Pydantic-Format,
//! * Zahlen: `float64`, NaN → `null`; eine Spalte nur aus `None` hat dtype `object`,
//! * dtype der Zeitspalte: `datetime64[us, <tz>]` (pandas 3 nimmt Mikrosekunden für
//!   `datetime`-Startwerte),
//! * Spaltenreihenfolge = Einfügereihenfolge; erneutes Setzen ersetzt an Ort und Stelle.

use chrono::DateTime;
use chrono_tz::Tz;
use serde_json::{Map, Value};

use super::{SolutionError, err, format_pendulum, format_pydantic, num};

pub(crate) enum Column {
    DateTime(Vec<DateTime<Tz>>),
    Float(Vec<f64>),
    /// Python-Liste mit `None` (z. B. `temperature_forecast`).
    OptFloat(Vec<Option<f64>>),
}

impl Column {
    fn len(&self) -> usize {
        match self {
            Column::DateTime(v) => v.len(),
            Column::Float(v) => v.len(),
            Column::OptFloat(v) => v.len(),
        }
    }

    fn dtype(&self, tz: Tz) -> String {
        match self {
            Column::DateTime(_) => format!("datetime64[us, {}]", tz.name()),
            Column::Float(_) => "float64".into(),
            Column::OptFloat(v) => {
                if !v.is_empty() && v.iter().all(Option::is_none) {
                    "object".into()
                } else {
                    "float64".into()
                }
            }
        }
    }

    fn value(&self, i: usize) -> Value {
        match self {
            Column::DateTime(v) => Value::String(format_pydantic(&v[i])),
            Column::Float(v) => num(v[i]),
            Column::OptFloat(v) => v[i].map_or(Value::Null, num),
        }
    }
}

pub(crate) struct Frame {
    tz: Tz,
    key_tz: Tz,
    index: Vec<DateTime<Tz>>,
    columns: Vec<(String, Column)>,
}

impl Frame {
    /// Rahmen mit Index und der Spalte `date_time` (= Index).
    /// `tz`: Zone des Index (`general.timezone`), `key_tz`: Serverzone für die Zeilenschlüssel.
    pub(crate) fn new(tz: Tz, key_tz: Tz, index: Vec<DateTime<Tz>>) -> Self {
        let columns = vec![("date_time".to_string(), Column::DateTime(index.clone()))];
        Frame { tz, key_tz, index, columns }
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.columns.iter().any(|(n, _)| n == name)
    }

    /// `df[name] = values`; falsche Länge ist in pandas ein `ValueError`.
    pub(crate) fn set(&mut self, name: impl Into<String>, data: Column) -> Result<(), SolutionError> {
        let name = name.into();
        if data.len() != self.index.len() {
            return err(format!(
                "Length of values ({}) does not match length of index ({}) for column '{name}'",
                data.len(),
                self.index.len()
            ));
        }
        if let Some(slot) = self.columns.iter_mut().find(|(n, _)| *n == name) {
            slot.1 = data;
        } else {
            self.columns.push((name, data));
        }
        Ok(())
    }

    pub(crate) fn set_floats(&mut self, name: impl Into<String>, data: Vec<f64>) -> Result<(), SolutionError> {
        self.set(name, Column::Float(data))
    }

    pub(crate) fn to_json(&self) -> Value {
        let mut data = Map::new();
        for (i, ts) in self.index.iter().enumerate() {
            let mut row = Map::new();
            for (name, col) in &self.columns {
                row.insert(name.clone(), col.value(i));
            }
            data.insert(format_pendulum(&ts.with_timezone(&self.key_tz)), Value::Object(row));
        }
        let mut dtypes = Map::new();
        let mut datetime_columns = Vec::new();
        for (name, col) in &self.columns {
            dtypes.insert(name.clone(), Value::String(col.dtype(self.tz)));
            if matches!(col, Column::DateTime(_)) {
                datetime_columns.push(Value::String(name.clone()));
            }
        }
        let mut m = Map::new();
        m.insert("data".into(), Value::Object(data));
        m.insert("dtypes".into(), Value::Object(dtypes));
        m.insert("tz".into(), Value::String(self.tz.name().to_string()));
        m.insert("datetime_columns".into(), Value::Array(datetime_columns));
        Value::Object(m)
    }
}
