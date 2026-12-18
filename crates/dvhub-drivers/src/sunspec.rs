//! SunSpec-Scan (`services/inverter/sunspec.js` @ 84694cce): Modellkette eines Geräts lesen und `sunspec`-deklarierte
//! Einträge auf echte Registeradressen auflösen – die einzige zulässige Adressquelle für SunSpec-Punkte. Nur lesen.

use crate::point_read::Conf;
use dvhub_config::js::{number_to_string, to_js_string, to_number};
use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;

const SUNS_MARKER: [u16; 2] = [0x5375, 0x6e53];
pub const SUNSPEC_BASE_ADDRESSES: [u16; 3] = [40000, 50000, 0];
const END_MODEL_ID: u16 = 0xffff;
const MAX_MODELS: usize = 32;

/// Ein Modell der Kette: Kopf bei `header_address`, Daten ab `address`, `length` Register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Model {
    pub id: u16,
    pub length: u16,
    pub header_address: u32,
    pub address: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scan {
    pub base: u16,
    pub models: Vec<Model>,
    pub by_id: BTreeMap<u16, Vec<Model>>,
}

/// `scanSunspecModels(readRegisters)`: Marker „SunS“ an der ersten lesbaren Basis (40000, 50000, 0), dann je Modell
/// Kopf `[id, length]` bis 0xFFFF; höchstens 32 Modelle. Fehlertexte wie Node.
pub async fn scan_sunspec_models<F, Fut>(read: F) -> Result<Scan, String>
where
    F: Fn(u32, u16) -> Fut,
    Fut: Future<Output = Result<Vec<u16>, String>>,
{
    let mut base = None;
    for cand in SUNSPEC_BASE_ADDRESSES {
        if let Ok(m) = read(u32::from(cand), 2).await
            && m.len() >= 2
            && m[0] == SUNS_MARKER[0]
            && m[1] == SUNS_MARKER[1]
        {
            base = Some(cand);
            break;
        }
    }
    let Some(base) = base else {
        return Err(format!(
            "SunSpec marker \"SunS\" not found at base addresses {}",
            SUNSPEC_BASE_ADDRESSES.map(|b| b.to_string()).join("/")
        ));
    };
    let mut models = Vec::new();
    let mut by_id: BTreeMap<u16, Vec<Model>> = BTreeMap::new();
    let mut cursor = u32::from(base) + 2;
    for _ in 0..MAX_MODELS {
        let header = read(cursor, 2).await?;
        if header.len() < 2 {
            return Err(format!("SunSpec model chain truncated at address {cursor}"));
        }
        let id = header[0];
        if id == END_MODEL_ID {
            return Ok(Scan { base, models, by_id });
        }
        let length = header[1];
        if length == 0 {
            return Err(format!("SunSpec model {id} reports zero length at address {cursor}"));
        }
        let m = Model { id, length, header_address: cursor, address: cursor + 2 };
        models.push(m);
        by_id.entry(id).or_default().push(m);
        cursor += 2 + u32::from(length);
    }
    Err(format!("SunSpec model chain exceeds {MAX_MODELS} models — aborting scan"))
}

impl Scan {
    /// Eintrag `sunspec: { model, instance }` (Instanz `Number(instance) || 0`).
    pub fn entry(&self, sunspec: Option<&Value>) -> Option<Model> {
        let model = to_number(sunspec.and_then(|s| s.get("model")));
        let inst = to_number(sunspec.and_then(|s| s.get("instance")));
        let inst = if inst.is_nan() || inst == 0.0 { 0.0 } else { inst };
        if model.fract() != 0.0 || !(0.0..=65535.0).contains(&model) || inst.fract() != 0.0 || inst < 0.0 {
            return None;
        }
        self.by_id.get(&(model as u16))?.get(inst as usize).copied()
    }
}

/// `resolveSunspecAddresses` für einen Eintrag: Adresse = Modellbasis + `offset`; fehlt das Modell (oder ist der
/// Offset keine Zahl) → `enabled: false`, `address: null` und `Err(model)` (Node `missing`).
pub fn resolve_sunspec(conf: &Conf, scan: &Scan) -> Result<Conf, (Conf, f64)> {
    let Some(ss @ Value::Object(_)) = conf.get("sunspec") else { return Ok(conf.clone()) };
    let offset = to_number(ss.get("offset"));
    let mut out = conf.clone();
    match scan.entry(Some(ss)) {
        Some(e) if offset.is_finite() => {
            out.insert("address".into(), dvhub_config::js::num(f64::from(e.address) + offset));
            Ok(out)
        }
        _ => {
            out.insert("enabled".into(), Value::Bool(false));
            out.insert("address".into(), Value::Null);
            Err((out, to_number(ss.get("model"))))
        }
    }
}

/// `withSunspecScaleFactor(conf, scan)` (polling.js, E5): `sunspec.sfOffset` → `sfAddress` im selben Modell
/// (0 ≤ sfOffset < Modelllänge, ganze Zahl), sonst ein Text, der beim Lesen zum Lesefehler wird.
pub fn with_sunspec_scale_factor(conf: Conf, scan: &Scan) -> Conf {
    let ss = conf.get("sunspec");
    let sf_offset = ss.and_then(|s| s.get("sfOffset"));
    if dvhub_config::js::nullish(conf.get("address")) || dvhub_config::js::nullish(sf_offset) {
        return conf;
    }
    let entry = scan.entry(ss);
    let in_model = match (sf_offset.and_then(Value::as_f64), entry) {
        (Some(o), Some(e)) => o.fract() == 0.0 && o >= 0.0 && o < f64::from(e.length),
        _ => false,
    };
    let sf_address = if in_model {
        dvhub_config::js::num(f64::from(entry.map_or(0, |e| e.address)) + sf_offset.and_then(Value::as_f64).unwrap_or(0.0))
    } else {
        Value::String(format!(
            "sunspec.sfOffset {} (außerhalb von Modell {}, Länge {})",
            to_js_string(sf_offset),
            to_js_string(ss.and_then(|s| s.get("model"))),
            entry.map_or("?".to_string(), |e| number_to_string(f64::from(e.length)))
        ))
    };
    let mut out = conf;
    out.insert("sfAddress".into(), sf_address);
    out
}

// --- Model 160 (Multiple MPPT, `parseM160Modules`, 84694cce) ------------------------------------------------------

const M160_SF_DCA: usize = 0;
const M160_SF_DCV: usize = 1;
const M160_SF_DCW: usize = 2;
const M160_SF_DCWH: usize = 3;
const M160_N_OFFSET: usize = 6;
const M160_MODULE_BASE: usize = 8;
const M160_MODULE_STRIDE: usize = 20;
const M160_MOD_ID: usize = 0;
const M160_MOD_DCA: usize = 9;
const M160_MOD_DCV: usize = 10;
const M160_MOD_DCW: usize = 11;
const M160_MOD_DCWH: usize = 12;
const M160_NOT_IMPL_I16: i32 = -32768;
const M160_NOT_IMPL_U16: u16 = 0xffff;
/// Obergrenze gegen Müll-N (`opts.maxModules`, Standard 16).
pub const M160_MAX_MODULES: u16 = 16;

/// Ein DC-Modul aus Model 160 (`None` = nicht implementiert oder Skalenfaktor unbekannt).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct M160Module {
    pub module: u16,
    pub id: Option<u16>,
    pub dcw: Option<f64>,
    pub dcv: Option<f64>,
    pub dca: Option<f64>,
    pub dcwh: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct M160Parsed {
    pub n: u16,
    pub dcw_sf: Option<i32>,
    pub modules: Vec<M160Module>,
}

fn m160_scale(raw: Option<f64>, sf: Option<i32>) -> Option<f64> {
    Some(raw? * crate::point_read::pow10(sf?))
}

/// `parseM160Modules(regs, { maxModules })`: Datenbereich ab `model.address` (ohne Kopf). Skalenfaktoren bei 0–3
/// (int16, 0x8000 → unbekannt), N bei +6 (0xFFFF → 0, höchstens `max_modules`), Modul m ab 8 + (m−1)·20: ID +0,
/// DCA +9, DCV +10, DCW +11 (uint16, 0xFFFF → unbekannt), DCWH +12/+13 (acc32). Reicht der Block nicht bis DCW, endet
/// die Liste dort.
pub fn parse_m160_modules(regs: &[u16], max_modules: Option<u16>) -> M160Parsed {
    let mut out = M160Parsed::default();
    if regs.len() < M160_MODULE_BASE {
        return out;
    }
    let max = max_modules.filter(|m| *m > 0).unwrap_or(M160_MAX_MODULES);
    let sf = |i: usize| Some(i32::from(regs[i] as i16)).filter(|v| *v != M160_NOT_IMPL_I16);
    let (dca_sf, dcv_sf, dcw_sf, dcwh_sf) = (sf(M160_SF_DCA), sf(M160_SF_DCV), sf(M160_SF_DCW), sf(M160_SF_DCWH));
    out.dcw_sf = dcw_sf;
    let n_raw = regs[M160_N_OFFSET];
    out.n = if n_raw == M160_NOT_IMPL_U16 { 0 } else { n_raw.min(max) };
    let u16_or_none = |w: u16| (w != M160_NOT_IMPL_U16).then_some(w);
    for m in 1..=out.n {
        let base = M160_MODULE_BASE + usize::from(m - 1) * M160_MODULE_STRIDE;
        if regs.len() < base + M160_MOD_DCW + 1 {
            break;
        }
        let has_wh = regs.len() >= base + M160_MOD_DCWH + 2;
        let f = |off: usize| u16_or_none(regs[base + off]).map(f64::from);
        out.modules.push(M160Module {
            module: m,
            id: u16_or_none(regs[base + M160_MOD_ID]),
            dcw: m160_scale(f(M160_MOD_DCW), dcw_sf),
            dcv: m160_scale(f(M160_MOD_DCV), dcv_sf),
            dca: m160_scale(f(M160_MOD_DCA), dca_sf),
            dcwh: if has_wh {
                let acc = u32::from(regs[base + M160_MOD_DCWH]) * 0x10000 + u32::from(regs[base + M160_MOD_DCWH + 1]);
                m160_scale(Some(f64::from(acc)), dcwh_sf)
            } else {
                None
            },
        });
    }
    out
}

/// `m160ModuleDcw(parsed, n)`: DCW des Moduls `n` oder `None`.
pub fn m160_module_dcw(parsed: &M160Parsed, module: f64) -> Option<f64> {
    parsed.modules.iter().find(|x| f64::from(x.module) == module).and_then(|x| x.dcw)
}

/// Ein PV-String aus [`m160_pv_strings`].
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct M160String {
    pub module: u16,
    pub w: f64,
    pub v: Option<f64>,
    pub a: Option<f64>,
    pub wh: Option<f64>,
}

/// `m160PvStrings(parsed, exclude)`: alle Module außer `exclude` mit gültigem DCW.
pub fn m160_pv_strings(parsed: &M160Parsed, exclude: &[f64]) -> Vec<M160String> {
    parsed
        .modules
        .iter()
        .filter(|m| !exclude.contains(&f64::from(m.module)))
        .filter_map(|m| Some(M160String { module: m.module, w: m.dcw?, v: m.dcv, a: m.dca, wh: m.dcwh }))
        .collect()
}
