//! `services/inverter/actuators/growatt-sph.js` @84694cce — Growatt SPH über Prioritäts-Zeitfenster.
//!
//! Meldet das Gerät Growatts VPP-Protokoll (Holding 30099 = 2xx, Rust-Zusatz), steuert DVhub zuerst darüber: flüchtiger Befehl
//! mit Dauer (30407 an, 30408 Minuten, 30409 Leistung ±%), Freigabe 30100 und Netzladen 30410 (Growatt „VPP Communication
//! Protocol“ V2.03). Bleibt die Erneuerung aus, endet der Befehl im Gerät. Sonst wie folgt:
//!
//! Kein Leistungsregister, kein Watchdog: DVhub setzt Fenster 1 von „Battery First“ (1090 Rate/Stopp-SoC/Netzladen,
//! 1100–1102 Fenster) bzw. „Grid First“ (1070, 1080–1082) auf den ganzen Tag. Eigene Entscheidung (`decide`) mit
//! Haltezeit; jeder Schreibversuch wird vorher gemerkt (`persistCommand`/`noteAttempt`), damit die Freigabe nach einem
//! Neustart weiß, was DVhub geschrieben haben kann (H-8: nur DVhubs eigene Werte zurück).

use crate::a_util::{coded, exception_12, f, fc16, modbus_exception};
use crate::battery_core::{AMethod, DriverA, Io, IoWrite, Lv};
use crate::js::{JsError, JsResult, get, is_true, js_truthy, math_round, num, obj};
use crate::p_util::n2s;
use async_trait::async_trait;
use serde_json::{Map, Value};
use std::sync::atomic::{AtomicBool, Ordering};

pub const FREQ_INPUT: u32 = 37;
pub const GRID_PARAMS: u32 = 1070;
pub const GRID_SLOT1: u32 = 1080;
pub const BAT_PARAMS: u32 = 1090;
pub const BAT_SLOT1: u32 = 1100;
pub const SLOTS_4_6: u32 = 1017;
pub const WHOLE_DAY: [u16; 2] = [0x0000, (23 << 8) | 59];
/// VPP: Protokollversion (nur gelesen, 201 = V2.01).
pub const VPP_VERSION: u32 = 30099;
/// VPP: Freigabe der Fernsteuerung (dauerhaft gespeichert).
pub const VPP_AUTHORITY: u32 = 30100;
/// VPP: Fernsteuerung an, Dauer in Minuten, Leistung in % (+ Laden); alle drei nicht gespeichert.
pub const VPP_REMOTE: u32 = 30407;
pub const VPP_MINUTES: u32 = 30408;
pub const VPP_PERCENT: u32 = 30409;
/// VPP: Laden aus dem Netz erlaubt (dauerhaft gespeichert).
pub const VPP_AC_CHARGE: u32 = 30410;
/// VPP: Leistung, der das Gerät gerade folgt (nur gelesen).
pub const VPP_ACTUAL: u32 = 30474;
/// Abstand unter der Ladegrenze, ab dem wieder geladen wird (VPP-Betrieb).
const CHARGE_RESUME_PCT: f64 = 3.0;
/// Dauer je Befehl und Abstand der Erneuerung.
const VPP_DURATION_MIN: u16 = 5;
const VPP_RENEW_MS: u64 = 120_000;

fn is_vpp(v: Option<&Value>) -> bool {
    v.and_then(|v| get(v, "vpp")).is_some_and(|x| js_truthy(Some(x)))
}

fn vpp_percent(cmd: &Value) -> u16 {
    let r = f(cmd, "ratePct") as i16;
    (if mode_of(cmd) == Some("batFirst") { r } else { -r }) as u16
}

async fn single(io: &Io, point: &str, address: u32, value: u16, kind: Option<&str>, action: Option<&str>) -> JsResult<()> {
    let w = IoWrite {
        fc: Some(6),
        address,
        words: vec![value],
        value: Some(f64::from(value as i16)),
        kind: kind.map(Into::into),
        action: action.map(Into::into),
        ..IoWrite::default()
    };
    io.write(point, w).await.map(|_| ())
}

/// VPP-Befehl setzen (und damit erneuern): Dauer und Leistung vor dem Einschalten.
async fn vpp_command(io: &Io, cmd: &Value, kind: Option<&str>) -> JsResult<()> {
    single(io, "growattVppMinutes", VPP_MINUTES, VPP_DURATION_MIN, kind, kind).await?;
    single(io, "growattVppPower", VPP_PERCENT, vpp_percent(cmd), kind, kind).await?;
    single(io, "growattVppRemote", VPP_REMOTE, 1, kind, kind).await
}

async fn vpp_write(io: &Io, cmd: &mut Value) -> JsResult<()> {
    let mode = mode_of(cmd).unwrap_or_default().to_string();
    if let Value::Object(m) = cmd {
        m.insert("vpp".into(), true.into());
    }
    if io.read(3, VPP_AUTHORITY, 1).await?[0] != 1 {
        single(io, "growattVppAuthority", VPP_AUTHORITY, 1, None, None).await?;
    }
    if mode == "batFirst" && io.read(3, VPP_AC_CHARGE, 1).await?[0] == 0 {
        single(io, "growattVppAcCharge", VPP_AC_CHARGE, 1, None, None).await?;
    }
    vpp_command(io, cmd, None).await
}

/// Fernsteuerung aus, dann die Freigabe auf den gesicherten Wert (Reihenfolge: Freigabe zuletzt).
async fn vpp_off(io: &Io, saved: &Value) -> JsResult<()> {
    let (k, a) = (Some("neutralize"), Some("haltNeutralize"));
    single(io, "growattVppRemote", VPP_REMOTE, 0, k, a).await?;
    if get(&saved["vpp"], "authority").and_then(Value::as_u64) == Some(0) && io.read(3, VPP_AUTHORITY, 1).await?[0] == 1 {
        single(io, "growattVppAuthority", VPP_AUTHORITY, 0, k, a).await?;
    }
    Ok(())
}

/// Nach der Rücknahme: gesicherte Werte, die DVhub geändert hat.
async fn vpp_restore(io: &Io, saved: &Value) -> JsResult<()> {
    let v = &saved["vpp"];
    for (point, address, key, ours) in
        [("growattVppAuthority", VPP_AUTHORITY, "authority", 1), ("growattVppAcCharge", VPP_AC_CHARGE, "ac", 1)]
    {
        let Some(want) = get(v, key).and_then(Value::as_u64).map(|x| x as u16) else { continue };
        if want != ours && io.read(3, address, 1).await?[0] == ours {
            single(io, point, address, want, Some("restore"), Some("autoRestore")).await?;
        }
    }
    Ok(())
}

/// VPP nutzbar? `Ok(None)`: Gerät meldet es nicht (Zeitfenster wie bisher).
async fn vpp_probe(io: &Io) -> JsResult<Option<[u16; 2]>> {
    // Schon die Version bleibt aus (Ausnahme oder Schweigen): Das Gerät kennt sie nicht, es gelten die Zeitfenster. Ein einzelner
    // Aussetzer zählt nicht, sonst liefe der Schutz vor einer fremden Fernsteuerung ins Leere: bis zu zweimal nachfragen.
    let mut version = io.read(3, VPP_VERSION, 1).await;
    for _ in 0..2 {
        if version.as_ref().is_err_and(|e| !modbus_exception(&e.message)) {
            version = io.read(3, VPP_VERSION, 1).await;
        }
    }
    if !version.is_ok_and(|r| (200..300).contains(&r[0])) {
        return Ok(None);
    }
    let read = async {
        let authority = io.read(3, VPP_AUTHORITY, 1).await?[0];
        let remote = io.read(3, VPP_REMOTE, 4).await?;
        io.read(3, VPP_ACTUAL, 1).await?;
        if remote[0] != 0 {
            return Err(coded(
                "foreign_control",
                "Growatt: VPP-Fernsteuerung ist schon aktiv — eine andere Steuerung führt den Wechselrichter.".into(),
            ));
        }
        Ok(Some([authority, remote[3]]))
    }
    .await;
    match read {
        Err(e) if modbus_exception(&e.message) => Ok(None),
        other => other,
    }
}

fn fin(v: Option<&Value>) -> bool {
    v.is_some_and(|x| !x.is_null()) && crate::js::js_num(v).is_finite()
}
fn rate10(w: f64, max: f64) -> f64 {
    (math_round((w / max) * 10.0) * 10.0).clamp(10.0, 100.0)
}

struct Slots {
    grid: Vec<u16>,
    bat: Vec<u16>,
    extra: Option<Vec<u16>>,
    grid_params: Vec<u16>,
    bat_params: Vec<u16>,
}

async fn read_all(io: &Io) -> JsResult<Slots> {
    let grid = io.read(3, GRID_SLOT1, 9).await?;
    let bat = io.read(3, BAT_SLOT1, 9).await?;
    let extra = match io.read(3, SLOTS_4_6, 18).await {
        Ok(r) => Some(r),
        Err(e) if exception_12(&e.message) => None,
        Err(e) => return Err(e),
    };
    let grid_params = io.read(3, GRID_PARAMS, 2).await?;
    let bat_params = io.read(3, BAT_PARAMS, 3).await?;
    Ok(Slots { grid, bat, extra, grid_params, bat_params })
}

fn enables(a: &Slots) -> Vec<u16> {
    let mut v = vec![a.grid[2], a.grid[5], a.grid[8], a.bat[2], a.bat[5], a.bat[8]];
    if let Some(x) = &a.extra {
        v.extend([x[2], x[5], x[8], x[11], x[14], x[17]]);
    }
    v
}

fn mode_of(cmd: &Value) -> Option<&str> {
    get(cmd, "mode").and_then(Value::as_str)
}

/// `paramsOf(cmd)`.
fn params_of(cmd: &Value) -> Vec<Value> {
    let r = get(cmd, "ratePct").cloned().unwrap_or(Value::Null);
    let s = get(cmd, "stopSocPct").cloned().unwrap_or(Value::Null);
    if mode_of(cmd) == Some("batFirst") { vec![r, s, 1.into()] } else { vec![r, s] }
}

/// `wroteList(v)`.
fn wrote_list(v: Option<&Value>) -> Vec<Value> {
    match v {
        Some(Value::Array(a)) => {
            if matches!(a.first(), Some(Value::Array(_))) {
                a.clone()
            } else {
                vec![Value::Array(a.clone())]
            }
        }
        _ => Vec::new(),
    }
}

fn same_params(p: &Value, params: &[Value]) -> bool {
    p.as_array().is_some_and(|a| a.len() == params.len() && a.iter().zip(params).all(|(x, y)| x == y))
}

/// `addWrote(wrote, mode, params)`.
fn add_wrote(wrote: Option<&Value>, mode: &str, params: Vec<Value>) -> Value {
    let mut list: Vec<Value> = wrote_list(wrote.and_then(|w| get(w, mode))).into_iter().filter(|p| !same_params(p, &params)).collect();
    list.push(Value::Array(params));
    let mut m = wrote.and_then(Value::as_object).cloned().unwrap_or_default();
    m.insert(mode.into(), Value::Array(list));
    Value::Object(m)
}

fn words(v: &Value) -> Vec<u16> {
    crate::js::words_of(v)
}

async fn write_mode(io: &Io, cmd: &mut Value, prev: &Value) -> JsResult<()> {
    let mode = mode_of(cmd).unwrap_or_default().to_string();
    let wrote = add_wrote(get(prev, "wrote"), &mode, params_of(cmd));
    if let Value::Object(m) = cmd {
        m.insert("wrote".into(), wrote);
    }
    let rate = (f(cmd, "ratePct") as i64 & 0xffff) as u16;
    let stop = (f(cmd, "stopSocPct") as i64 & 0xffff) as u16;
    if mode == "batFirst" {
        fc16(io, "growattBatFirstParams", BAT_PARAMS, vec![rate, stop, 1], None, None).await?;
        fc16(io, "growattBatFirstSlot", BAT_SLOT1, vec![WHOLE_DAY[0], WHOLE_DAY[1], 1], None, None).await?;
    } else {
        fc16(io, "growattGridFirstParams", GRID_PARAMS, vec![rate, stop], None, None).await?;
        fc16(io, "growattGridFirstSlot", GRID_SLOT1, vec![WHOLE_DAY[0], WHOLE_DAY[1], 1], None, None).await?;
    }
    Ok(())
}

/// Fenster 1 aus: Start, Stopp unverändert, Enable 0 — als Block (FC 16).
async fn disable(io: &Io, mode: &str, neutralize: bool) -> JsResult<()> {
    let bat = mode == "batFirst";
    let address = if bat { BAT_SLOT1 } else { GRID_SLOT1 };
    let r = io.read(3, address, 2).await?;
    let (k, a) = if neutralize { (Some("neutralize"), Some("haltNeutralize")) } else { (None, None) };
    fc16(io, if bat { "growattBatFirstEnable" } else { "growattGridFirstEnable" }, address, vec![r[0], r[1], 0], k, a).await.map(|_| ())
}

fn eq_words(want: &Value, have: &[u16]) -> bool {
    want.as_array()
        .is_some_and(|w| w.iter().enumerate().all(|(i, x)| have.get(i).is_some_and(|h| crate::js::js_num(Some(x)) == f64::from(*h))))
}

async fn write_blocks(io: &Io, blocks: Vec<(&str, u32, Value, Vec<u16>)>) -> JsResult<()> {
    for (point, address, want, have) in blocks {
        if !want.is_array() || eq_words(&want, &have) {
            continue;
        }
        fc16(io, point, address, words(&want), Some("restore"), Some("autoRestore")).await?;
    }
    Ok(())
}

async fn restore(io: &Io, saved: &Value) -> JsResult<()> {
    if !js_truthy(Some(saved)) {
        return Ok(());
    }
    let now = read_all(io).await?;
    let g = |k: &str| get(saved, k).cloned().unwrap_or(Value::Null);
    write_blocks(
        io,
        vec![
            ("growattGridFirstParams", GRID_PARAMS, g("gridParams"), now.grid_params.clone()),
            ("growattGridFirstSlot", GRID_SLOT1, g("gridSlot"), now.grid[..3].to_vec()),
            ("growattBatFirstParams", BAT_PARAMS, g("batParams"), now.bat_params.clone()),
            ("growattBatFirstSlot", BAT_SLOT1, g("batSlot"), now.bat[..3].to_vec()),
        ],
    )
    .await
}

async fn cleanup(io: &Io, saved: &Value, cmd: &Value) -> JsResult<()> {
    if !js_truthy(Some(saved)) || !(js_truthy(get(cmd, "mode")) || js_truthy(get(cmd, "wrote"))) {
        return Ok(());
    }
    let now = read_all(io).await?;
    let wrote = match get(cmd, "wrote").filter(|w| js_truthy(Some(w))) {
        Some(w) => w.clone(),
        None => {
            let mut m = Map::new();
            m.insert(mode_of(cmd).unwrap_or_default().into(), Value::Array(params_of(cmd)));
            Value::Object(m)
        }
    };
    let mut blocks = Vec::new();
    for mode in ["batFirst", "gridFirst"] {
        let mine = wrote_list(get(&wrote, mode));
        if mine.is_empty() {
            continue;
        }
        let bat = mode == "batFirst";
        let have_params = if bat { now.bat_params.clone() } else { now.grid_params.clone() };
        let have_slot = (if bat { &now.bat } else { &now.grid })[..3].to_vec();
        if mine.iter().any(|p| eq_words(p, &have_params)) {
            blocks.push((
                if bat { "growattBatFirstParams" } else { "growattGridFirstParams" },
                if bat { BAT_PARAMS } else { GRID_PARAMS },
                get(saved, if bat { "batParams" } else { "gridParams" }).cloned().unwrap_or(Value::Null),
                have_params,
            ));
        }
        if have_slot[0] == WHOLE_DAY[0] && have_slot[1] == WHOLE_DAY[1] && have_slot[2] == 0 {
            blocks.push((
                if bat { "growattBatFirstSlot" } else { "growattGridFirstSlot" },
                if bat { BAT_SLOT1 } else { GRID_SLOT1 },
                get(saved, if bat { "batSlot" } else { "gridSlot" }).cloned().unwrap_or(Value::Null),
                have_slot,
            ));
        }
    }
    write_blocks(io, blocks).await
}

/// `createGrowattSphDriver()`.
#[derive(Default)]
pub struct GrowattSph {
    hold_logged: AtomicBool,
    /// Beim letzten Entscheiden war die eigene Ladegrenze erreicht (für den ersten VPP-Befehl, vor dem `info` feststeht).
    charge_full: AtomicBool,
    /// Dass das Gerät keine Leistung meldet, steht schon im Protokoll.
    idle_logged: AtomicBool,
}

impl GrowattSph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ladebefehl bei erreichter Grenze: 0 %. Der nächste Takt gibt dann frei.
    fn cap_full(&self, cmd: &mut Value) {
        if self.charge_full.load(Ordering::SeqCst)
            && mode_of(cmd) == Some("batFirst")
            && let Value::Object(m) = cmd
        {
            m.insert("ratePct".into(), 0.into());
        }
    }
}

fn self_cmd(reason: &str, urgent: Option<bool>) -> Value {
    let mut m = Map::new();
    m.insert("kind".into(), "self".into());
    m.insert("reason".into(), reason.into());
    if let Some(u) = urgent {
        m.insert("urgent".into(), u.into());
    }
    Value::Object(m)
}

#[async_trait]
impl DriverA for GrowattSph {
    fn label(&self) -> String {
        "Growatt SPH".into()
    }
    fn defaults(&self) -> Value {
        serde_json::json!({"minModeDwellMs": 600000, "chargeStopSocPct": 100, "regulateEveryMs": 30000})
    }
    fn has(&self, m: AMethod) -> bool {
        let _ = m;
        true
    }
    fn update_refreshes_watchdog(&self) -> bool {
        true
    }
    fn keepalive_every_ms(&self, _opts: &Value) -> JsResult<Value> {
        Ok(VPP_RENEW_MS.into())
    }
    /// Erneuert den VPP-Befehl. Das Einschalten (30407 = 1) gehört dazu; ausgeschaltet wird dafür nie.
    async fn keepalive(&self, io: &Io, _ctx: Value) -> JsResult<Value> {
        let cmd = io.last_command();
        if !is_vpp(Some(&cmd)) {
            return Ok(Value::Null);
        }
        vpp_command(io, &cmd, Some("keepalive")).await?;
        // Nur melden: Bei vollem Akku oder an seiner Grenze ist 0 W richtig, neu eingeschaltet wird deshalb nicht.
        let idle = vpp_percent(&cmd) != 0 && io.read(3, VPP_ACTUAL, 1).await.is_ok_and(|r| r[0] == 0);
        if idle && !self.idle_logged.swap(true, Ordering::SeqCst) {
            io.log(
                "growatt_vpp_not_following",
                obj([("text", "Growatt: Das Gerät meldet keine Leistung, obwohl der VPP-Befehl aktiv ist.".into())]),
                Lv::Undef,
            );
        } else if !idle {
            self.idle_logged.store(false, Ordering::SeqCst);
        }
        Ok(Value::Null)
    }
    fn persist_command(&self) -> bool {
        true
    }
    fn verify_needs_command(&self) -> bool {
        true
    }
    async fn read_info(&self, io: &Io, _ctx: Value) -> JsResult<Value> {
        let fr = io.read(4, FREQ_INPUT, 1).await?[0];
        let hz = f64::from(fr) / 100.0;
        if fr != 0 && !((47.0..=53.0).contains(&hz) || (57.0..=63.0).contains(&hz)) {
            return Err(coded(
                "device_not_supported",
                format!(
                    "Growatt SPH: Netzfrequenz {} Hz (Input 37) unplausibel — vermutlich kein Growatt SPH, DVhub schreibt nichts.",
                    n2s(hz)
                ),
            ));
        }
        if fr == 0 {
            return Err(JsError::new("Growatt SPH: keine Netzfrequenz (Input 37 = 0) — Gerät im Stillstand?"));
        }
        Ok(obj([("freqHz", num(hz)), ("ratedW", Value::Null)]))
    }
    async fn probe(&self, io: &Io, _ctx: Value) -> JsResult<Value> {
        if !io.persistent() {
            return Ok(obj([
                ("ok", false.into()),
                ("error", "no_persistence".into()),
                ("text", "Growatt SPH: ohne gespeicherte Sicherung (kein Watchdog im Gerät) tritt DVhub nicht ein.".into()),
            ]));
        }
        let a = match read_all(io).await {
            Ok(a) => a,
            Err(e) => {
                if exception_12(&e.message) {
                    return Ok(obj([
                        ("ok", false.into()),
                        ("error", "storage_block_unsupported".into()),
                        ("text", "Growatt: Register 1070–1108 fehlen — kein SPH-Speicher-Block (MIN/MOD-XH haben andere Register).".into()),
                    ]));
                }
                return Ok(obj([("ok", false.into()), ("readError", true.into()), ("error", format!("read_slots: {}", e.message).into())]));
            }
        };
        if enables(&a).iter().any(|x| *x != 0) {
            return Ok(obj([
                ("ok", false.into()),
                ("error", "customer_time_slots_active".into()),
                (
                    "text",
                    "Growatt: am Gerät ist ein Prioritäts-Zeitfenster (Battery/Grid First) aktiv — DVhub überschreibt keine Kundenpläne. Fenster am Gerät abschalten, dann übernimmt DVhub."
                        .into(),
                ),
            ]));
        }
        let vpp = match vpp_probe(io).await {
            Ok(v) => v,
            Err(e) if e.code_is("foreign_control") => {
                return Ok(obj([("ok", false.into()), ("error", "foreign_control".into()), ("text", e.message.into())]));
            }
            Err(e) => {
                return Ok(obj([("ok", false.into()), ("readError", true.into()), ("error", format!("read_vpp: {}", e.message).into())]));
            }
        };
        let wj = crate::js::words_json;
        let mut saved = obj([
            ("gridParams", wj(&a.grid_params)),
            ("gridSlot", wj(&a.grid[..3])),
            ("batParams", wj(&a.bat_params)),
            ("batSlot", wj(&a.bat[..3])),
        ]);
        if let Some([authority, ac]) = vpp {
            saved = obj([("vpp", obj([("authority", authority.into()), ("ac", ac.into())]))]);
        }
        Ok(obj([("ok", true.into()), ("info", obj([("ratedW", Value::Null), ("vpp", vpp.is_some().into())])), ("saved", saved)]))
    }
    fn decide(&self, io: &Io, args: Value) -> JsResult<Value> {
        let s = f(&args, "setpointW");
        let (tel, lim, opts, target, prev) = (&args["tel"], &args["lim"], &args["opts"], &args["target"], &args["prev"]);
        let since_cmd = f(&args, "sinceCmdMs");
        let since_rel = f(&args, "sinceReleaseMs");
        let dwell = {
            let d = f(opts, "minModeDwellMs");
            if d.is_nan() { 0.0 } else { d }
        };
        let has_prev = js_truthy(Some(prev));
        let keep = |want: Value| -> Value {
            let wk = get(&want, "kind").and_then(Value::as_str) == Some("self");
            if has_prev && (wk || get(&want, "mode") != get(prev, "mode")) && since_cmd < dwell && !is_true(get(&want, "urgent")) {
                return prev.clone();
            }
            if !has_prev && !wk && since_rel < dwell {
                return self_cmd("dwell", None);
            }
            want
        };
        if js_truthy(get(target, "noGridCharge")) {
            if !self.hold_logged.swap(true, Ordering::SeqCst) {
                io.log(
                    "growatt_hold_not_supported",
                    obj([("text", "Growatt SPH: „Akku halten“ ist mit den Registern der Doku nicht belegt — der Wechselrichter bleibt im Eigenverbrauch.".into())]),
                    Lv::Undef,
                );
            }
            return Ok(keep(self_cmd("hold_not_supported", Some(true))));
        }
        let have_load = fin(get(tel, "loadW")) && fin(get(tel, "pvW"));
        let band = f(opts, "bandW");
        let min_p = f(opts, "minPowerW");
        if s > band {
            if js_truthy(get(target, "noCharge")) {
                return Ok(keep(self_cmd("charge_blocked", Some(true))));
            }
            let mc = f(lim, "maxChargeW");
            if mc.is_nan() || mc <= 0.0 {
                return Ok(keep(self_cmd("power_limit_unknown", Some(true))));
            }
            let need = if have_load { s - (f(tel, "loadW") - f(tel, "pvW")) } else { s };
            if need < min_p {
                return Ok(keep(self_cmd("pv_covers", None)));
            }
            let st = f(opts, "chargeStopSocPct");
            let stop = math_round(if st.is_nan() || st == 0.0 { 100.0 } else { st }).clamp(10.0, 100.0);
            // Im VPP-Betrieb kennt das Gerät die Grenze nicht: DVhub beendet das Laden selbst. Bei 100 % stoppt der Akku von sich aus.
            // Wieder geladen wird erst deutlich darunter, sonst pendelt ein schwankender Ladestand und schreibt dauerhaft Gespeichertes.
            let was_full = self.charge_full.load(Ordering::SeqCst);
            let soc = f(tel, "socPct");
            let full = stop < 100.0 && fin(get(tel, "socPct")) && (soc >= stop || was_full && soc > stop - CHARGE_RESUME_PCT);
            self.charge_full.store(full, Ordering::SeqCst);
            if full && (is_vpp(get(&args, "info")) || is_vpp(Some(prev))) {
                return Ok(keep(self_cmd("charge_stop_soc", Some(true))));
            }
            return Ok(keep(obj([
                ("kind", "mode".into()),
                ("mode", "batFirst".into()),
                ("ratePct", num(rate10(need.min(mc), mc))),
                ("stopSocPct", num(stop)),
            ])));
        }
        if s < -band {
            let md = f(lim, "maxDischargeW");
            if md.is_nan() || md <= 0.0 {
                return Ok(keep(self_cmd("power_limit_unknown", Some(true))));
            }
            let fl = f(lim, "floorSocPct");
            let floor = (if fl.is_nan() { 0.0 } else { fl }).ceil().clamp(0.0, 100.0);
            if fin(get(tel, "socPct")) && f(tel, "socPct") <= floor {
                return Ok(keep(self_cmd("discharge_floor", Some(true))));
            }
            if js_truthy(get(target, "dischargeLoadOnly")) {
                return Ok(keep(self_cmd("discharge_load_only", Some(true))));
            }
            let need = if have_load { (f(tel, "loadW") - f(tel, "pvW")) - s } else { -s };
            if need < min_p {
                return Ok(keep(self_cmd("pv_exports", None)));
            }
            return Ok(keep(obj([
                ("kind", "mode".into()),
                ("mode", "gridFirst".into()),
                ("ratePct", num(rate10(need.min(md), md))),
                ("stopSocPct", num(floor)),
            ])));
        }
        Ok(keep(self_cmd("band", Some(mode_of(prev) == Some("batFirst")))))
    }
    fn change_due(&self, next: &Value, prev: &Value, ctx: Value) -> JsResult<Value> {
        if !js_truthy(Some(prev)) || get(prev, "mode") != get(next, "mode") {
            return Ok(true.into());
        }
        if f(prev, "stopSocPct") != f(next, "stopSocPct") {
            return Ok(true.into());
        }
        if (f(prev, "ratePct") - f(next, "ratePct")).abs() < 20.0 {
            return Ok(false.into());
        }
        if f(next, "ratePct") < f(prev, "ratePct") {
            return Ok(true.into());
        }
        let d = f(&ctx["opts"], "minModeDwellMs");
        Ok((f(&ctx, "sinceMs") >= if d.is_nan() { 0.0 } else { d }).into())
    }
    fn note_attempt(&self, known: &Value, decision: &Value) -> JsResult<Value> {
        let mut m = known.as_object().cloned().unwrap_or_default();
        m.insert("wrote".into(), add_wrote(get(known, "wrote"), mode_of(decision).unwrap_or_default(), params_of(decision)));
        Ok(Value::Object(m))
    }
    async fn enter(&self, io: &Io, decision: &mut Value, ctx: Value) -> JsResult<Value> {
        let lk = get(&ctx, "lastKnown").cloned().unwrap_or(Value::Null);
        if is_vpp(get(&ctx, "saved")) {
            self.cap_full(decision);
            vpp_write(io, decision).await?;
        } else {
            write_mode(io, decision, &lk).await?;
        }
        Ok(Value::Null)
    }
    async fn update(&self, io: &Io, decision: &mut Value, prev: Value, ctx: Value) -> JsResult<Value> {
        if is_vpp(get(&ctx, "saved")) {
            self.cap_full(decision);
            vpp_write(io, decision).await?;
            return Ok(obj([("written", true.into())]));
        }
        let mode = mode_of(decision).unwrap_or_default().to_string();
        let other = if mode == "batFirst" { "gridFirst" } else { "batFirst" };
        let lk = get(&ctx, "lastKnown").filter(|v| !v.is_null()).cloned();
        let known = lk.or_else(|| js_truthy(Some(&prev)).then(|| prev.clone())).unwrap_or(Value::Null);
        if js_truthy(Some(&prev)) && mode_of(&prev) != Some(mode.as_str()) {
            disable(io, other, false).await?;
        } else if !js_truthy(Some(&prev)) && (!js_truthy(Some(&known)) || js_truthy(get(&known["wrote"], other))) {
            let slot = io.read(3, if other == "batFirst" { BAT_SLOT1 } else { GRID_SLOT1 }, 3).await?;
            if slot[0] == WHOLE_DAY[0] && slot[1] == WHOLE_DAY[1] && slot[2] != 0 {
                disable(io, other, false).await?;
            }
        }
        write_mode(io, decision, &known).await?;
        Ok(obj([("written", true.into())]))
    }
    async fn exit(&self, io: &Io, ctx: Value) -> JsResult<Value> {
        if is_vpp(get(&ctx, "saved")) {
            let saved = ctx["saved"].clone();
            vpp_off(io, &saved).await?;
            if js_truthy(get(&ctx, "halt")) {
                return Ok(obj([(
                    "pendingRestore",
                    obj([("cleanup", true.into()), ("saved", saved), ("cmd", obj([("vpp", true.into())]))]),
                )]));
            }
            vpp_restore(io, &saved).await?;
            return Ok(obj([]));
        }
        let cmd = io.last_command();
        let lk = io.last_known_command();
        let known = if lk.is_null() { cmd.clone() } else { lk };
        let modes: Vec<String> = match mode_of(&cmd) {
            Some(m) if !m.is_empty() => vec![m.to_string()],
            _ => vec!["batFirst".into(), "gridFirst".into()],
        };
        for m in &modes {
            disable(io, m, true).await?;
        }
        let saved = get(&ctx, "saved").cloned().unwrap_or(Value::Null);
        let pending = if js_truthy(Some(&known)) {
            obj([("cleanup", true.into()), ("saved", saved.clone()), ("cmd", known.clone())])
        } else {
            Value::Null
        };
        if js_truthy(get(&ctx, "halt")) {
            return Ok(obj([("pendingRestore", pending)]));
        }
        if !pending.is_null() {
            cleanup(io, &saved, &known).await?;
        }
        Ok(obj([]))
    }
    async fn exit_own(&self, io: &Io, ctx: Value) -> JsResult<Value> {
        let modes: Vec<String> = match mode_of(&ctx["cmd"]) {
            Some(m) if !m.is_empty() => vec![m.to_string()],
            _ => vec!["batFirst".into(), "gridFirst".into()],
        };
        for m in &modes {
            disable(io, m, true).await?;
        }
        Ok(Value::Null)
    }
    async fn restore(&self, io: &Io, pr: Value) -> JsResult<Value> {
        restore(io, &pr).await?;
        Ok(Value::Null)
    }
    async fn cleanup(&self, io: &Io, saved: Value, cmd: Value) -> JsResult<Value> {
        if is_vpp(Some(&saved)) {
            vpp_restore(io, &saved).await?;
        } else {
            cleanup(io, &saved, &cmd).await?;
        }
        Ok(Value::Null)
    }
    async fn verify(&self, io: &Io, expected: Value, _ctx: Value) -> JsResult<Value> {
        if is_vpp(Some(&expected)) {
            let authority = io.read(3, VPP_AUTHORITY, 1).await?[0];
            let r = io.read(3, VPP_REMOTE, 3).await?;
            if authority == 0 || r[0] == 0 {
                return Ok(obj([
                    ("state", "idle".into()),
                    ("text", "Growatt: VPP-Fernsteuerung ist aus (Dauer abgelaufen oder Neustart).".into()),
                ]));
            }
            let want = vpp_percent(&expected);
            if r[2] != want {
                let (got, want) = (r[2] as i16, want as i16);
                return Ok(obj([
                    ("state", "mismatch".into()),
                    ("got", got.into()),
                    ("text", format!("Growatt: VPP-Leistung {got} % statt {want} %.").into()),
                ]));
            }
            return Ok(obj([("state", "ours".into())]));
        }
        let a = read_all(io).await?;
        let bat = mode_of(&expected) == Some("batFirst");
        let own = if bat { &a.bat } else { &a.grid };
        if own[2] == 0 {
            return Ok(obj([("state", "idle".into()), ("text", "Growatt: DVhubs Zeitfenster ist aus (Cloud/App oder Neustart?).".into())]));
        }
        let own_index = if bat { 3 } else { 0 };
        let own_intact = own[0] == WHOLE_DAY[0] && own[1] == WHOLE_DAY[1];
        if enables(&a).iter().enumerate().any(|(i, x)| i != own_index && *x != 0) {
            return Ok(obj([
                ("state", "foreign".into()),
                ("releaseOwn", own_intact.into()),
                ("text", "Growatt: ein weiteres Prioritäts-Fenster ist aktiv.".into()),
            ]));
        }
        if !own_intact {
            return Ok(obj([
                ("state", "foreign".into()),
                ("text", "Growatt: DVhubs Zeitfenster wurde geändert — es gehört jetzt dem Kunden.".into()),
            ]));
        }
        let params: Vec<u16> = if bat { a.bat_params[..3].to_vec() } else { a.grid_params[..2].to_vec() };
        let want = params_of(&expected);
        if !want.iter().enumerate().all(|(i, w)| params.get(i).is_some_and(|p| crate::js::js_num(Some(w)) == f64::from(*p))) {
            let pj: Vec<String> = params.iter().map(ToString::to_string).collect();
            let wj: Vec<String> = want.iter().map(|w| crate::js::to_js_string(Some(w))).collect();
            return Ok(obj([
                ("state", "mismatch".into()),
                ("got", crate::js::words_json(&params)),
                ("text", format!("Growatt: Raten/SoC {} statt {}.", pj.join("/"), wj.join("/")).into()),
            ]));
        }
        Ok(obj([("state", "ours".into())]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn schreibliste() {
        let w = add_wrote(None, "batFirst", vec![50.into(), 100.into(), 1.into()]);
        assert_eq!(w, json!({"batFirst": [[50, 100, 1]]}));
        let w = add_wrote(Some(&w), "batFirst", vec![60.into(), 100.into(), 1.into()]);
        let w = add_wrote(Some(&w), "batFirst", vec![50.into(), 100.into(), 1.into()]);
        assert_eq!(w, json!({"batFirst": [[60, 100, 1], [50, 100, 1]]}));
        assert_eq!(wrote_list(Some(&json!([50, 100, 1]))), vec![json!([50, 100, 1])], "alter Store: ein Wert");
        assert_eq!(rate10(2500.0, 5000.0), 50.0);
        assert_eq!(rate10(1.0, 5000.0), 10.0);
    }
}
