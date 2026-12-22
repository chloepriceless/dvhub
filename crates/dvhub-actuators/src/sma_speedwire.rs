//! SMA Speedwire (Sunny Boy Storage 3.7–6.0): Akku über die externe Wirkleistungsvorgabe des Batterie-Wechselrichters
//! (Vertrag P). Beta, am Gerät ungeprüft (kein SMA-Gerät im Haus, Stand 22.12.2026).
//!
//! Nur die Typen aus [`CONTROLLED_TYPES`] werden gesteuert (30051/30053, vor jeder Freigabe gelesen). Beim Sunny Tripower
//! Smart Energy ist 40149 die AC-Leistung des ganzen Wechselrichters (PV und Akku), der SBS 1.5–2.5 kennt den Weg nach
//! Feldberichten nicht: Beide bleiben wie alles Unbekannte nur lesend, auch mit eingeschalteten Schaltern.
//!
//! Register nach den SMA-Listen SBS3.7–6.0-10 (FW 3.12.33.R, `MODBUS-HTML_SBS3.7-6.0-10_GG10-V13.zip`) und
//! STP5.0–10.0-3SE-40 (FW 3.01.09.R, `PARAMETER-HTML_STPxx-3SE-40_30109R_V11.zip`), Unit 3:
//! - 40151 `WCtlComCfg.WCtlComAct` U32, nur schreibbar: 802 = Vorgabe aktiv, 803 = aus (Gerät regelt selbst).
//! - 40149 `WCtlComCfg.WSpt` S32 W, nur schreibbar. Vorzeichen (+ = Entladen, − = Laden) nur aus der Community belegt.
//! - 44425/44427 tragen dieselben Objekte, laut SMA-Liste ebenfalls nur schreibbar: DVhub liest nichts davon zurück.
//! - 41193 `CtlComMssMod` (2506 Werte halten / 2507 Rückfallwerte), 41195 `TmsOut` in s: nur gelesen, geprüft und
//!   angezeigt (Flash, stellt der Installateur ein). Bei 2506 oder zu kurzem Zeitlimit übernimmt DVhub nicht.
//!
//! Steuern mit Bestätigung (Entscheidung Christin 21.12.2026; evcc nutzt am SBS andere Register, siehe docs/SMA.md):
//! Weil sich die Steuerobjekte nicht zurücklesen lassen, sieht
//! DVhub nicht, ob ein anderes Energiemanagement denselben Akku führt. Darum steuert DVhub nur, wenn der Betreiber beide
//! Schalter echt eingeschaltet hat (`sma.controlEnabled` und die Bestätigung `sma.alleinigerSteuerer`), und prüft vor
//! jedem Write beide neu. Statt eines Besitznachweises prüft der Treiber die Plausibilität: Die gemessene Akku-Leistung
//! (31393/31395) muss dem Sollwert folgen. Weicht sie `followTimeoutMs` lang ab, schreibt DVhub einmal 803. Lief der Akku
//! die ganze Zeit in die Gegenrichtung, meldet DVhub [`NOT_FOLLOWING`] und übernimmt erst wieder, nachdem einer der Schalter aus- und wieder eingeschaltet wurde. Bringt er
//! nur zu wenig Leistung (eigene Reserve, Kälte, fast voll), wartet DVhub für diese Richtung
//! `followRetryMs`, bei jedem weiteren Fehlschlag doppelt so lang (höchstens `followRetryMaxMs`), und versucht es neu;
//! gesperrt wird dann nie.
//!
//! Flash-Regel: Die Freigabe 802 geht nur beim Wechsel (Übernahme) und mit Tagesgrenze, 803 nur bei der Rückgabe; in
//! jeder Regelrunde geht nur der Sollwert 40149 (laut Liste zyklisch erlaubtes Steuerobjekt). SMA verlangt ≥ 10 s
//! zwischen zwei Modbus-Transfers (`victron.requestPacing`); Poller und Senke teilen sich die Verbindung (gemeinsamer
//! Bus, FIFO, der Poller stellt alle Lesungen eines Durchlaufs auf einmal ein). Darum ist der Treiber `deferred`: `applySetpoint` merkt nur vor, der
//! Sekundentakt schreibt.

use crate::battery_core::{DriverP, Lv, PCtx, WriteSpec};
use crate::battery_words::{WordOrder, decode32, encode32, s32_words};
use crate::js::{JsError, JsResult, get, js_num, math_round, path};
use crate::p_util::{blocked, ok, refuse, saved_num, saved_true};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::LazyLock;

pub const NAME: &str = "sma-speedwire";

pub const WSPT: u32 = 40149;
pub const WCTL_ACT: u32 = 40151;
pub const FALLBACK_MODE: u32 = 41193;
pub const DEVICE_TIMEOUT: u32 = 41195;

/// `Nameplate.MainModel` (Geräteklasse) und direkt dahinter `Nameplate.Model` (Gerätetyp), je U32.
pub const DEVICE_CLASS: u32 = 30051;
/// 8007 = Batterie-Wechselrichter (8009 = Hybrid-Wechselrichter, Smart Energy).
pub const CLASS_BATTERY_INVERTER: u32 = 8007;
/// Gerätetypen, für die 40149/40151 belegt sind (SMA-Liste SBS3.7–6.0-10): SBS 3.7/5.0/6.0-10 und 3.8/5.0/6.0-US-10.
pub const CONTROLLED_TYPES: [u32; 6] = [9356, 9358, 9359, 9360, 9361, 9362];

pub const ACT_ON: u32 = 802;
pub const ACT_OFF: u32 = 803;
pub const FALLBACK_HOLD: u32 = 2506;
pub const FALLBACK_VALUES: u32 = 2507;
const NAN_U32: u32 = 0xffff_ffff;

/// Meldung beim Rücktritt, wenn der Akku dem Sollwert nicht folgt.
pub const NOT_FOLLOWING: &str = "Akku folgt nicht – anderes Energiemanagement?";

/// So viele Sollwerte dürfen in Folge verloren gehen, ohne dass das Zeitlimit des Geräts (41195) abläuft.
pub const LOST_WRITES: f64 = 2.0;
/// Takt des Akku-Hosts (`service.rs`: jede Sekunde `tick`).
const HOST_TICK_MS: f64 = 1000.0;
/// Mindestabstand, wenn das Profil keinen nennt (SMA-Modbus-TI: ≥ 10 s).
const DEFAULT_GAP_MS: f64 = 10_000.0;
/// Antwortzeit je Transfer, wenn das Profil keine nennt (`victron.timeoutMs`).
const DEFAULT_RESPONSE_MS: f64 = 5000.0;
/// Lesungen des Pollers, die schlimmstenfalls vor einem Write in der Schlange stehen: ein ganzer Poll-Durchlauf. Der
/// Poller stellt alle Punkte eines Durchlaufs gleichzeitig ein (`dvhub-drivers` `poll_points`), der nächste Durchlauf
/// beginnt erst danach. Beim Profil `sma-speedwire-steuerung` sind das Netz (ein Block), SoC, Akku (ein Block), PV A
/// und PV B. `profil_simulator.rs` zählt das am ausgelieferten Profil nach.
pub const QUEUED_READS_MAX: f64 = 5.0;
/// Empfohlenes Zeitlimit 41195 (s); darüber warnt DVhub, dass ein Ausfall lange nachwirkt.
pub const RECOMMENDED_TIMEOUT_S: u32 = 360;
/// Tagesgrenze: Eine Freigabe braucht Platz für 802 und das spätere 803.
const ENABLE_WITH_RESERVE: f64 = 2.0;

/// Kennung dieses Prozesses: Eine Freigabe aus einem früheren Lauf gilt als unbekannt (das Gerät kann inzwischen
/// zurückgefallen sein) und wird einmal neu gesetzt.
static RUN_ID: LazyLock<String> = LazyLock::new(|| {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{}-{t}", std::process::id())
});

/// Schlechtester Abstand zweier Sollwerte am Gerät: Auffrischen + Host-Takt + alle Lesungen eines
/// Poll-Durchlaufs und der Write selbst ([`QUEUED_READS_MAX`] + 1), je Mindestabstand + Antwortzeit.
pub fn refresh_worst_case_ms(opts: &Value, gap_ms: f64, response_ms: f64) -> f64 {
    js_num(get(opts, "renewEveryMs")) + HOST_TICK_MS + (QUEUED_READS_MAX + 1.0) * (gap_ms + response_ms)
}

/// Kürzestes Zeitlimit 41195 (s), bei dem DVhub übernimmt: schlechtester Abstand plus [`LOST_WRITES`] Wiederholungen.
/// Ein gescheiterter Write kam frühestens nach einer vollen Schlange zurück oder wird `renewEveryMs` nach Beginn seines
/// Schritts wiederholt; der nächste ist höchstens einen Host-Takt und eine volle Schlange später am Gerät.
pub fn min_device_timeout_s(opts: &Value, gap_ms: f64, response_ms: f64) -> f64 {
    let queue = (QUEUED_READS_MAX + 1.0) * (gap_ms + response_ms);
    let retry = HOST_TICK_MS + queue.max(js_num(get(opts, "renewEveryMs")));
    ((refresh_worst_case_ms(opts, gap_ms, response_ms) + LOST_WRITES * retry) / 1000.0).ceil()
}

fn cfg_ms(cfg: &Value, p: &str, d: f64) -> f64 {
    let g = js_num(path(cfg, p));
    if g.is_finite() && g > 0.0 { g } else { d }
}

fn timing(cfg: &Value) -> (f64, f64) {
    (cfg_ms(cfg, "victron.requestPacing.minRequestGapMs", DEFAULT_GAP_MS), cfg_ms(cfg, "victron.timeoutMs", DEFAULT_RESPONSE_MS))
}

fn u32_at(regs: &[u16], i: usize) -> Option<u32> {
    decode32(regs.get(i..i + 2)?, WordOrder::Be, false).map(|v| v as u32)
}

/// Beide Schalter des Betreibers (ab Werk aus): `sma.controlEnabled` und die Bestätigung `sma.alleinigerSteuerer`,
/// je nur ein ausdrückliches `true`.
pub fn control_enabled(cfg: &Value) -> bool {
    path(cfg, "sma.controlEnabled") == Some(&Value::Bool(true)) && path(cfg, "sma.alleinigerSteuerer") == Some(&Value::Bool(true))
}

/// Direkt vor jedem Write (außer der Rückgabe): Not-Halt, Profil, beide Schalter und eine Sperre jetzt, nicht beim Beginn des
/// Schritts (zwischen zwei Transfers liegen ≥ 10 s).
fn guard(ctx: &PCtx) -> JsResult<()> {
    if ctx.restoring() {
        return Ok(());
    }
    if ctx.halted() {
        return Err(JsError::coded("emergency_stop_active", "emergency_stop_active"));
    }
    let cfg = ctx.live_cfg();
    let target = path(&cfg, "controlWrite.gridSetpointW");
    if target.and_then(|t| get(t, "enabled")) != Some(&Value::Bool(true))
        || target.and_then(|t| get(t, "emulate")).and_then(Value::as_str) != Some(NAME)
    {
        return Err(blocked("sma_not_configured: Das Profil führt die SMA-Akku-Steuerung nicht mehr"));
    }
    if !control_enabled(&cfg) {
        return Err(blocked("sma_control_disabled: Schalter sma.controlEnabled oder Bestätigung sma.alleinigerSteuerer ist aus"));
    }
    if let Some(r) = ctx.locked() {
        return Err(blocked(&r));
    }
    Ok(())
}

fn sma_watts(cmd: &Value) -> f64 {
    let p = js_num(get(cmd, "powerW"));
    let p = math_round(if p.is_nan() { 0.0 } else { p.abs() });
    match get(cmd, "kind").and_then(Value::as_str) {
        Some("charge") => -p,
        Some("discharge") => p,
        _ => 0.0,
    }
}

async fn write_act(ctx: &PCtx, act: u32) -> JsResult<()> {
    let words = encode32(f64::from(act), WordOrder::Be)?;
    ctx.write(WriteSpec::new("smaWCtlComAct", WCTL_ACT, words.to_vec()).value(f64::from(act)).no_readback()).await.map(|_| ())
}

/// Freigabe 802 schreiben, ohne Rücklesen (WO).
async fn write_on(ctx: &PCtx) -> JsResult<()> {
    guard(ctx)?;
    write_act(ctx, ACT_ON).await
}

/// Rückgabe 803 schreiben: auch unter Sperre und bei ausgeschaltetem Schalter erlaubt (sie nimmt nur zurück). Den
/// Not-Halt prüft der Kern (`write_reg`) außerhalb der Freigabe.
async fn write_off(ctx: &PCtx) -> JsResult<()> {
    let r = write_act(ctx, ACT_OFF).await;
    ctx.note_give_back(r.is_err());
    r
}

/// Hat das Gerät den Write sicher nicht ausgeführt? Maßgeblich ist die Zustellung, die das Tor meldet (`notSent`,
/// `rejected`); ohne sie Sperren vor dem Draht und die Modbus-Ausnahmen 1–3 (wie `dvhub-gate` `delivery.rs`). Alles
/// andere, etwa eine Zeitüberschreitung, ist unklar.
fn not_executed(e: &JsError) -> bool {
    if let Some(d) = e.extra.get("delivery").and_then(Value::as_str) {
        return matches!(d, "notSent" | "rejected");
    }
    crate::battery_core::is_blocked_error(e)
        || matches!(e.code.as_deref(), Some("blocked" | "config_unsafe" | "endpoint_changed"))
        || ["modbus exception 1", "modbus exception 2", "modbus exception 3"].contains(&e.message.as_str())
}

/// Sollwert schreiben, ohne Rücklesen (WO).
async fn write_wspt(ctx: &PCtx, w: f64, keepalive: bool) -> JsResult<()> {
    guard(ctx)?;
    let mut spec = WriteSpec::new("smaWSpt", WSPT, s32_words(w).to_vec()).value(w).no_readback();
    if keepalive {
        spec = spec.keepalive();
    }
    ctx.write(spec).await.map(|_| ())
}

fn clear_follow(ctx: &PCtx) {
    for k in ["enableOn", "enableRun", "enableAt", "lastWSpt", "followFrom", "mismatchSince", "mismatchWeak"] {
        ctx.saved_remove(k);
    }
}

fn opt_or(ctx: &PCtx, k: &str, d: f64) -> f64 {
    let v = ctx.opt(k);
    if v.is_finite() && v >= 0.0 { v } else { d }
}

/// Dauerhaft abgewichen: Messwerte für das Protokoll und ob der Akku die ganze Zeit in die Gegenrichtung lief.
struct Mismatch {
    data: Value,
    opposite: bool,
    dir: &'static str,
}

/// Folgt der Akku? Gemessen wird nur, was nach dem Befehl (plus Reaktionszeit) gemessen wurde, bei genug Leistung und
/// abseits der SoC-Grenzen. `Some`: dauerhaft abgewichen, zurücktreten.
fn check_follow(ctx: &PCtx) -> Option<Mismatch> {
    let last = saved_num(ctx, "lastWSpt");
    let from = saved_num(ctx, "followFrom");
    if !last.is_finite() || !from.is_finite() {
        return None;
    }
    let t = ctx.telemetry();
    let bw = js_num(get(&t, "batteryW"));
    let at = {
        let a = js_num(get(&t, "batteryAt"));
        if a.is_finite() { a } else { js_num(get(&t, "at")) }
    };
    let soc = js_num(get(&t, "socPct"));
    // DVhub-Vorzeichen (+ = Laden); SMA 40149: + = Entladen.
    let expected = -last;
    let floor = {
        let f = js_num(path(&ctx.cfg, "optimizer.hardFloorSocPct"));
        if f.is_finite() { f } else { 5.0 }
    };
    let min_w = opt_or(ctx, "followMinW", 500.0);
    let checkable = expected.abs() >= min_w
        && bw.is_finite()
        && at.is_finite()
        && at >= from
        && !(expected > 0.0 && soc >= opt_or(ctx, "followSocFullPct", 97.0))
        && !(expected < 0.0 && soc <= floor + opt_or(ctx, "followSocMarginPct", 3.0));
    if !checkable {
        // Gezählt wird nur ununterbrochene Abweichung.
        ctx.saved_remove("mismatchSince");
        return None;
    }
    let follows = bw * expected.signum() >= opt_or(ctx, "followRatio", 0.25) * expected.abs();
    if follows {
        ctx.saved_remove("mismatchSince");
        // Fehlschläge zählen nur in Folge.
        keep_fail(ctx, dir_of(expected), None);
        return None;
    }
    let opposite = bw * expected.signum() <= -min_w;
    let now = ctx.now();
    let since = saved_num(ctx, "mismatchSince");
    if !since.is_finite() {
        ctx.saved_set("mismatchSince", json!(now));
        ctx.saved_set("mismatchWeak", json!(!opposite));
        ctx.log("follow_mismatch", json!({"expectedW": expected, "batteryW": bw, "socPct": soc}), Lv::Warn);
        return None;
    }
    if !opposite {
        ctx.saved_set("mismatchWeak", json!(true));
    }
    (now - since >= opt_or(ctx, "followTimeoutMs", 300_000.0)).then(|| Mismatch {
        data: json!({"expectedW": expected, "batteryW": bw, "socPct": soc, "sinceMs": now - since}),
        opposite: !saved_true(ctx, "mismatchWeak"),
        dir: dir_of(expected),
    })
}

/// Richtung einer Akku-Leistung (+ = Laden), Namen wie die Befehle des Kerns.
fn dir_of(battery_w: f64) -> &'static str {
    if battery_w > 0.0 { "charge" } else { "discharge" }
}

/// Fehlschläge je Richtung festhalten (`Some`) oder löschen (`None`): Ein leerer Akku darf trotzdem laden.
fn keep_fail(ctx: &PCtx, dir: &str, v: Option<Value>) {
    let mut m = ctx.kept().as_object().cloned().unwrap_or_default();
    let changed = match v {
        Some(v) => {
            m.insert(dir.into(), v);
            true
        }
        None => m.shift_remove(dir).is_some(),
    };
    if changed {
        ctx.set_kept(if m.is_empty() { Value::Null } else { Value::Object(m) });
        ctx.persist();
    }
}

/// Pause dieser Richtung (`charge`/`discharge`) nach einem Fehlschlag: Restzeit in ms, solange sie läuft. Nach einer
/// rückwärts gestellten Uhr gilt sie als beendet.
fn pause_left_ms(ctx: &PCtx, dir: &str) -> Option<f64> {
    let k = ctx.kept();
    let k = get(&k, dir)?;
    let (at, pause) = (js_num(get(k, "failedAt")), js_num(get(k, "pauseMs")));
    let el = ctx.now() - at;
    (el >= 0.0 && el < pause).then_some(pause - el)
}

fn pause_text(left_ms: f64) -> String {
    format!("sma_follow_pause: Akku folgte dem Sollwert nicht (zu wenig Leistung), neuer Versuch in {} min", (left_ms / 60_000.0).ceil())
}

pub struct SmaSpeedwire;

impl SmaSpeedwire {
    fn budget(ctx: &PCtx) -> f64 {
        opt_or(ctx, "configWritesPerDay", 96.0)
    }

    /// Gerät regelt selbst: einmal 803, nur wenn DVhub die Freigabe (vielleicht) gesetzt hat. `enableWritten` bleibt
    /// stehen, bis das 803 angekommen ist; sonst holt der nächste Takt es nach.
    async fn to_device(ctx: &PCtx) -> JsResult<()> {
        if saved_true(ctx, "enableWritten") {
            write_off(ctx).await?;
            ctx.count_config_write();
            ctx.saved_remove("enableWritten");
        }
        clear_follow(ctx);
        ctx.persist();
        Ok(())
    }

    /// Ist die Freigabe in diesem Lauf gesetzt? Eine aus einem früheren Lauf zählt nicht (Zustand unbekannt).
    fn enabled_now(ctx: &PCtx) -> bool {
        saved_true(ctx, "enableOn") && ctx.saved_get("enableRun").as_ref().and_then(Value::as_str) == Some(RUN_ID.as_str())
    }

    /// Darf DVhub dieses Gerät steuern? Nur die Typen der Positivliste; alles andere, auch ein nicht lesbares oder leeres
    /// Typenschild, bleibt nur lesend. Liefert Klasse und Typ für die Anzeige.
    async fn check_type(ctx: &PCtx) -> Result<(Option<u32>, Option<u32>), String> {
        let regs = ctx.read(DEVICE_CLASS, 4, 3).await.map_err(|e| {
            format!("sma_device_unreadable: Gerätetyp 30051/30053 nicht lesbar ({}), das Gerät bleibt nur lesend", e.message)
        })?;
        let val = |i| u32_at(&regs, i).filter(|v| *v != NAN_U32);
        let (class, typ) = (val(0), val(2));
        if class == Some(CLASS_BATTERY_INVERTER) && typ.is_some_and(|t| CONTROLLED_TYPES.contains(&t)) {
            return Ok((class, typ));
        }
        let s = |v: Option<u32>| v.map_or("ohne Wert".to_string(), |v| v.to_string());
        Err(format!(
            "sma_device_not_supported: Geräteklasse 30051 = {}, Gerätetyp 30053 = {}: DVhub steuert nur den Sunny Boy Storage 3.7–6.0, dieses Gerät bleibt nur lesend",
            s(class),
            s(typ)
        ))
    }

    /// Darf DVhub die Freigabe setzen? Pause, Tagesgrenze (mit Reserve für das 803), Gerätetyp und Geräteeinstellungen
    /// 41193/41195.
    async fn check_takeover(ctx: &PCtx) -> Result<(), String> {
        if let Some(left) = pause_left_ms(ctx, &ctx.planned()) {
            return Err(pause_text(left));
        }
        if ctx.config_writes_left(Self::budget(ctx)) < ENABLE_WITH_RESERVE {
            return Err("sma_config_write_budget: Tagesgrenze der Freigabe-Writes erreicht (Reserve für 803)".into());
        }
        let (class, typ) = Self::check_type(ctx).await?;
        let info = |tms: Option<u32>, mss: Option<u32>, min_s: f64| json!({"deviceClass": class, "deviceType": typ, "timeoutS": tms, "fallbackMode": mss, "minTimeoutS": min_s, "readAt": ctx.now()});
        let (gap, resp) = timing(&ctx.cfg);
        let min_s = min_device_timeout_s(&ctx.opts, gap, resp);
        let regs = match ctx.read(FALLBACK_MODE, 4, 3).await {
            Ok(r) => r,
            Err(e) => {
                ctx.set_device_info(info(None, None, min_s));
                return Err(format!("sma_timeout_unreadable: Zeitlimit 41195 nicht lesbar ({})", e.message));
            }
        };
        let mss = u32_at(&regs, 0).filter(|v| *v != NAN_U32);
        let tms = u32_at(&regs, 2).filter(|v| *v != NAN_U32 && *v > 0);
        ctx.set_device_info(info(tms, mss, min_s));
        let Some(tms) = tms else {
            return Err("sma_timeout_unreadable: Zeitlimit 41195 ohne Wert".into());
        };
        if f64::from(tms) < min_s {
            return Err(format!(
                "sma_timeout_too_short: Zeitlimit 41195 = {tms} s, nötig sind mindestens {min_s} s (empfohlen {RECOMMENDED_TIMEOUT_S} s)"
            ));
        }
        if mss == Some(FALLBACK_HOLD) {
            return Err(format!(
                "sma_fallback_hold: Rückfallverhalten 41193 steht auf „Werte halten“ ({FALLBACK_HOLD}). Fällt DVhub aus, liefe der letzte Sollwert endlos weiter. Der Installateur muss „Rückfallwerte“ ({FALLBACK_VALUES}) einstellen"
            ));
        }
        if tms > RECOMMENDED_TIMEOUT_S {
            ctx.log(
                "device_timeout_long",
                json!({"timeoutS": tms, "afterEffectMin": f64::from(tms) / 60.0, "recommendedS": RECOMMENDED_TIMEOUT_S}),
                Lv::Warn,
            );
        }
        Ok(())
    }

    /// Freigabe 802, nur beim Wechsel; Voraussetzungen hat [`Self::check_takeover`] in diesem Schritt geprüft.
    async fn enable(ctx: &PCtx) -> JsResult<()> {
        guard(ctx)?;
        // Aus einem früheren Lauf kann das Gerät schon freigegeben sein: dann bleibt die Rücknahme in jedem Fall fällig.
        let earlier = saved_true(ctx, "enableWritten");
        ctx.intend("enableWritten")?;
        if let Err(e) = write_on(ctx).await {
            if not_executed(&e) {
                if !earlier {
                    ctx.saved_remove("enableWritten");
                    ctx.persist();
                }
                return Err(e);
            }
            // Ausgang unklar: zählt als geschrieben, wird nicht blind wiederholt. Ob der Akku folgt, zeigt die Messung.
            ctx.log("enable_uncertain", json!({"error": e.message}), Lv::Warn);
        }
        ctx.count_config_write();
        ctx.saved_set("enableOn", Value::Bool(true));
        ctx.saved_set("enableRun", Value::String(RUN_ID.clone()));
        ctx.saved_set("enableAt", json!(ctx.now()));
        ctx.saved_set("followFrom", json!(ctx.now() + opt_or(ctx, "followReactionMs", 30_000.0)));
        ctx.saved_remove("mismatchSince");
        ctx.persist();
        Ok(())
    }

    /// Der Akku folgt nicht: Sperre bis Aus/Ein oder Pause festhalten (gespeichert, bevor das 803 bis zu 90 s in der
    /// Schlange steht), dann einmal 803, melden.
    async fn step_back(ctx: &PCtx, m: Mismatch) -> JsResult<()> {
        if m.opposite {
            ctx.log("not_following", json!({"message": NOT_FOLLOWING, "check": m.data}), Lv::Error);
            ctx.set_kept(Value::Null);
            if !ctx.lock_out(NOT_FOLLOWING) {
                ctx.log("lockout_store_failed", json!({}), Lv::Error);
            }
            Self::to_device(ctx).await?;
            return Err(blocked(NOT_FOLLOWING));
        }
        let fails = {
            let n = js_num(path(&ctx.kept(), &format!("{}.fails", m.dir)));
            if n.is_finite() { n + 1.0 } else { 1.0 }
        };
        let pause = (opt_or(ctx, "followRetryMs", 900_000.0) * 2f64.powf(fails - 1.0)).min(opt_or(ctx, "followRetryMaxMs", 7_200_000.0));
        ctx.log("follow_pause", json!({"check": m.data, "direction": m.dir, "fails": fails, "pauseMs": pause}), Lv::Warn);
        keep_fail(ctx, m.dir, Some(json!({"fails": fails, "failedAt": ctx.now(), "pauseMs": pause})));
        Self::to_device(ctx).await?;
        Err(blocked(&pause_text(pause)))
    }
}

#[async_trait]
impl DriverP for SmaSpeedwire {
    fn name(&self) -> String {
        NAME.into()
    }
    fn defaults(&self) -> Value {
        json!({
            "bandW": 300, "stepW": 200, "minPowerW": 100,
            // Jede Regelrunde frischt auf (renew < regulate): schlimmstenfalls 45 + 1 + 6 × 15 = 136 s zwischen zwei
            // Sollwerten am Gerät, mit zwei verlorenen Writes 318 s.
            "regulateEveryMs": 50000, "renewEveryMs": 45000, "targetMaxAgeMs": 300000,
            "telemetryMaxAgeMs": 240000, "deviceRecheckMs": 300000, "configWritesPerDay": 96,
            // Plausibilität: ab `followMinW` muss die gemessene Leistung mindestens `followRatio` des Sollwerts in
            // derselben Richtung erreichen; Messungen erst `followReactionMs` nach der Freigabe bzw. einem
            // Richtungswechsel; Rücktritt nach `followTimeoutMs` ununterbrochener Abweichung.
            "followTimeoutMs": 300000, "followReactionMs": 30000, "followMinW": 500, "followRatio": 0.25,
            "followSocFullPct": 97, "followSocMarginPct": 3,
            // Zu wenig Leistung: zurückgeben, 15 min warten (je weiterem Fehlschlag doppelt so lang, höchstens 2 h), neu
            // versuchen; je Richtung, nie eine dauerhafte Sperre.
            "followRetryMs": 900000, "followRetryMaxMs": 7200000,
            // So lange gilt das letzte zusammenpassende Messpaar aus Netz und Akku, bis nach einer Änderung ein neues da
            // ist. Bei 5 s Antwortzeit: Messung bis Veröffentlichung 45 s + eine freie und zwei engere Änderungen, je bis
            // 90 s in der Schlange + Einschwingen 30 s + neue Messung bis 165 s = 510 s, dazu Reserve.
            "pairMaxAgeMs": 600000,
            // Band: Übernahme über `bandW`, Rückgabe erst unter `bandExitW` und frühestens 15 min nach der Freigabe.
            "bandExitW": 150, "minModeDwellMs": 900000
        })
    }
    fn self_native(&self) -> bool {
        true
    }
    fn has_inspect(&self) -> bool {
        false
    }
    fn has_cleanup(&self) -> bool {
        false
    }
    fn has_limits(&self) -> bool {
        false
    }
    fn control_enabled(&self, cfg: &Value) -> bool {
        control_enabled(cfg)
    }
    fn deferred(&self) -> bool {
        true
    }

    fn engaged_ms(&self, ctx: &PCtx) -> Option<f64> {
        if !Self::enabled_now(ctx) {
            return None;
        }
        let el = ctx.now() - saved_num(ctx, "enableAt");
        // Zurückgestellte Uhr oder fehlender Zeitpunkt: Mindestdauer gilt als erfüllt.
        Some(if el >= 0.0 { el } else { f64::INFINITY })
    }

    /// Vor der Übernahme: Pause, Tagesgrenze, Gerätetyp, Zeitlimit 41195 und Rückfallverhalten 41193 (nur lesen).
    /// Kein Ist-Zustand zu
    /// sichern: die Steuerobjekte sind nicht lesbar, neutral ist 803.
    async fn prepare(&self, ctx: &PCtx) -> JsResult<Value> {
        if let Err(e) = Self::check_takeover(ctx).await {
            return Ok(refuse(e));
        }
        // Gilt genau für die Freigabe dieses Schritts; `apply` verbraucht den Merker.
        ctx.saved_set("checkedRun", Value::String(RUN_ID.clone()));
        Ok(ok())
    }

    async fn apply(&self, cmd: &Value, ctx: &PCtx, prev: &Value, renew: bool) -> JsResult<()> {
        guard(ctx)?;
        if get(cmd, "kind").and_then(Value::as_str) == Some("self") {
            ctx.saved_remove("checkedRun");
            return Self::to_device(ctx).await;
        }
        let enabled = Self::enabled_now(ctx);
        let kind = get(cmd, "kind").and_then(Value::as_str).unwrap_or("");
        if enabled && let Some(left) = pause_left_ms(ctx, kind) {
            // Diese Richtung pausiert (Wechsel aus der anderen), oder das 803 vor der Pause ging verloren: zurückgeben,
            // nicht als weiteren Fehlschlag zählen.
            Self::to_device(ctx).await?;
            return Err(blocked(&pause_text(left)));
        }
        if enabled && let Some(m) = check_follow(ctx) {
            return Self::step_back(ctx, m).await;
        }
        if !enabled {
            // Wiedereintritt nach dem Band oder Neustart von DVhub: Einstellungen des Geräts neu prüfen, bevor
            // irgendetwas geschrieben wird. Steht noch eine Freigabe aus dem früheren Lauf, dann zurückgeben.
            let checked = ctx.saved_get("checkedRun").as_ref().and_then(Value::as_str) == Some(RUN_ID.as_str());
            ctx.saved_remove("checkedRun");
            if !checked && let Err(e) = Self::check_takeover(ctx).await {
                Self::to_device(ctx).await?;
                return Err(blocked(&e));
            }
        }
        let w = sma_watts(cmd);
        let last = saved_num(ctx, "lastWSpt");
        let keepalive = renew && crate::battery_core::same_cmd(cmd, prev, 1.0);
        // Erst der Sollwert, dann die Freigabe: so wirkt nie ein alter Sollwert aus dem Gerät.
        write_wspt(ctx, w, keepalive).await?;
        ctx.saved_set("lastWSpt", json!(w));
        if !enabled {
            return Self::enable(ctx).await;
        }
        // 0 W hat keine Richtung (`0.0.signum()` wäre +1, also Entladen).
        let dir = |x: f64| if x == 0.0 { 0.0 } else { x.signum() };
        if last.is_finite() && dir(last) != dir(w) {
            ctx.saved_set("followFrom", json!(ctx.now() + opt_or(ctx, "followReactionMs", 30_000.0)));
            ctx.saved_remove("mismatchSince");
        }
        Ok(())
    }

    /// Ohne (vielleicht) gesetzte Freigabe wirkt am Gerät nichts von DVhub.
    fn entry_unused(&self, ctx: &PCtx) -> bool {
        !saved_true(ctx, "enableWritten")
    }

    /// Rückgabe (Schalter aus, Band, Not-Halt, Herunterfahren): 803 als einziger Write, nur wenn DVhub die Freigabe
    /// gesetzt hat; kein Rücklesen davor. Im Not-Halt bleibt `enableWritten` stehen ([`DriverP::release_unproven`]).
    async fn release(&self, ctx: &PCtx, _reason: &str, halt: bool) -> JsResult<()> {
        if saved_true(ctx, "enableWritten") {
            write_off(ctx).await?;
            ctx.count_config_write();
            if !halt {
                ctx.saved_remove("enableWritten");
            }
        }
        clear_follow(ctx);
        Ok(())
    }

    /// 803 ist nur schreibbar: ob es wirkt, zeigt kein Register.
    fn release_unproven(&self, ctx: &PCtx) -> bool {
        saved_true(ctx, "enableWritten")
    }
    fn unproven_text(&self) -> &'static str {
        "Abschaltbefehl angenommen, Bestätigung ist bei SMA nicht möglich"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vorzeichen_und_kodierung() {
        assert_eq!(s32_words(-1400.0), [0xffff, 0xfa88]);
        assert_eq!(encode32(802.0, WordOrder::Be).expect("802"), [0, 802]);
        assert_eq!(sma_watts(&json!({"kind": "charge", "powerW": 1100})), -1100.0, "− = Laden");
        assert_eq!(sma_watts(&json!({"kind": "discharge", "powerW": 900.4})), 900.0, "+ = Entladen");
        assert_eq!(sma_watts(&json!({"kind": "stop"})), 0.0);
    }

    #[test]
    fn beide_schalter_nur_echtes_true() {
        assert!(control_enabled(&json!({"sma": {"controlEnabled": true, "alleinigerSteuerer": true}})));
        for c in [
            json!({"sma": {"controlEnabled": true}}),
            json!({"sma": {"alleinigerSteuerer": true}}),
            json!({"sma": {"controlEnabled": true, "alleinigerSteuerer": "true"}}),
            json!({"sma": {"controlEnabled": 1, "alleinigerSteuerer": true}}),
            json!({}),
        ] {
            assert!(!control_enabled(&c), "{c}");
        }
    }

    #[test]
    fn schlechtester_abstand() {
        let o = SmaSpeedwire.defaults();
        assert_eq!(refresh_worst_case_ms(&o, 10_000.0, 5000.0), 136_000.0);
        assert_eq!(min_device_timeout_s(&o, 10_000.0, 5000.0), 318.0);
    }
}
