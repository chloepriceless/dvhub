//! Parquet-Schreiber für `/api/history/raw/export.parquet` – Node `PARQUET_SCHEMA` (ts_utc, series_key UTF8 Pflicht;
//! value DOUBLE, unit UTF8 optional) und `PARQUET_WRITER_OPTS` (32 768 Zeilen je Gruppe, ohne Statistik, ohne
//! Seitenindex, unkomprimiert wie parquetjs). Schreibt in einen Puffer, den der Aufrufer nach jeder vollen Gruppe leert
//! – so bleibt der Speicher bei Millionen Zeilen klein (wie Node).

use crate::raw_export::PARQUET_ROW_GROUP;
use parquet::basic::Compression;
use parquet::data_type::{ByteArray, ByteArrayType, DoubleType};
use parquet::file::properties::{EnabledStatistics, WriterProperties};
use parquet::file::writer::SerializedFileWriter;
use parquet::schema::parser::parse_message_type;
use std::io::Write;
use std::sync::{Arc, Mutex};

const SCHEMA: &str = "message root {
  REQUIRED BYTE_ARRAY ts_utc (UTF8);
  REQUIRED BYTE_ARRAY series_key (UTF8);
  OPTIONAL DOUBLE value;
  OPTIONAL BYTE_ARRAY unit (UTF8);
}";

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Vec<u8>>>);

impl Shared {
    fn take(&self) -> Vec<u8> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

impl Write for Shared {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Zeilen sammeln, je volle Gruppe schreiben.
pub struct Writer {
    buf: Shared,
    w: Option<SerializedFileWriter<Shared>>,
    rows: Vec<(String, String, Option<f64>, Option<String>)>,
    error: Option<String>,
}

impl Default for Writer {
    fn default() -> Self {
        Self::new()
    }
}

impl Writer {
    pub fn new() -> Self {
        let buf = Shared::default();
        let props = WriterProperties::builder()
            .set_statistics_enabled(EnabledStatistics::None)
            .set_write_page_header_statistics(false)
            .set_offset_index_disabled(true)
            .set_dictionary_enabled(false)
            .set_compression(Compression::UNCOMPRESSED)
            .set_max_row_group_row_count(Some(PARQUET_ROW_GROUP))
            .build();
        let made = parse_message_type(SCHEMA)
            .map_err(|e| e.to_string())
            .and_then(|s| SerializedFileWriter::new(buf.clone(), Arc::new(s), Arc::new(props)).map_err(|e| e.to_string()));
        let (w, error) = match made {
            Ok(w) => (Some(w), None),
            Err(e) => (None, Some(e)),
        };
        Self { buf, w, rows: Vec::with_capacity(PARQUET_ROW_GROUP), error }
    }

    pub fn push(&mut self, ts: String, key: String, value: Option<f64>, unit: Option<String>) {
        self.rows.push((ts, key, value, unit));
    }

    fn write_group(&mut self, n: usize) -> Result<(), String> {
        let w = self.w.as_mut().ok_or_else(|| self.error.clone().unwrap_or_default())?;
        let rows: Vec<_> = self.rows.drain(..n).collect();
        let e = |x: parquet::errors::ParquetError| x.to_string();
        let mut rg = w.next_row_group().map_err(e)?;
        let mut i = 0;
        while let Some(mut col) = rg.next_column().map_err(e)? {
            match i {
                0 | 1 => {
                    let v: Vec<ByteArray> =
                        rows.iter().map(|r| ByteArray::from(if i == 0 { r.0.as_str() } else { r.1.as_str() })).collect();
                    col.typed::<ByteArrayType>().write_batch(&v, None, None).map_err(e)?;
                }
                2 => {
                    let def: Vec<i16> = rows.iter().map(|r| i16::from(r.2.is_some())).collect();
                    let v: Vec<f64> = rows.iter().filter_map(|r| r.2).collect();
                    col.typed::<DoubleType>().write_batch(&v, Some(&def), None).map_err(e)?;
                }
                _ => {
                    let def: Vec<i16> = rows.iter().map(|r| i16::from(r.3.is_some())).collect();
                    let v: Vec<ByteArray> = rows.iter().filter_map(|r| r.3.as_deref().map(ByteArray::from)).collect();
                    col.typed::<ByteArrayType>().write_batch(&v, Some(&def), None).map_err(e)?;
                }
            }
            col.close().map_err(e)?;
            i += 1;
        }
        rg.close().map_err(e)?;
        w.flush().map_err(|x| x.to_string())?;
        Ok(())
    }

    /// Alle vollen Gruppen schreiben und die bis dahin fertigen Bytes abgeben (am Anfang samt `PAR1`).
    pub fn take_full_groups(&mut self) -> Result<Vec<u8>, String> {
        while self.rows.len() >= PARQUET_ROW_GROUP {
            self.write_group(PARQUET_ROW_GROUP)?;
        }
        Ok(self.buf.take())
    }

    /// Rest schreiben, Fuß anhängen, letzte Bytes abgeben.
    pub fn finish(mut self) -> Result<Vec<u8>, String> {
        let mut out = self.take_full_groups()?;
        if !self.rows.is_empty() {
            let n = self.rows.len();
            self.write_group(n)?;
        }
        let w = self.w.take().ok_or_else(|| self.error.clone().unwrap_or_default())?;
        w.close().map_err(|e| e.to_string())?;
        out.extend(self.buf.take());
        Ok(out)
    }
}
