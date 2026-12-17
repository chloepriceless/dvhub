//! Kreuztest Tor (P1-T5): Rust-Tor gegen Node-Tor `services/gate/index.js` @ `feat/vcl-tor` 8c0f34ea.
//!
//! Die `createGate`-Sitzungen der Node-Testsuite (Golden-Vektoren aus P2, `services.gate.index.jsonl`) laufen durch das
//! Rust-Tor: dieselben Operationen (`GateOp::from_json`), dieselben Senken-Antworten, dieselbe Uhr, derselbe Verlauf
//! von Not-Halt und Lese-Modus, dieselbe Zeitleiste (Beginn, Erledigung der Senken-Zusagen, Ende). Verglichen werden
//! jedes Methodenergebnis (`SubmitResult` in Node-Form, `setRelease`, `leaseEpoch`, `pickupVerdict` …), jedes Ereignis
//! (`dvhub.write/2`, Bedeutungs-Ebene, ganzes Objekt), die Argumente an Senke und Prüfer und dass Rust genau dort
//! schreibt und prüft, wo Node es tat.
//!
//! Abbildung:
//! * Not-Halt: Node fragt `isHalted()`, Rust hat einen Zustand. Zeigt die erste Lesung eines Aufrufs (bzw. die erste
//!   nach einer Senken-Antwort) einen Wechsel, tritt das Rust-Tor vorher ein (`enter_halt`) bzw. hebt auf (`resume`).
//! * Lese-Modus: Lesung `true` → `force_read_only` (in Rust einseitig).
//! * Uhr: `FakeClock` auf den ersten aufgezeichneten Uhrwert des Aufrufs.
//! * Senke: liefert zur `opId` die aufgezeichnete Antwort; Fehler nach Node `classifyModbusError` als `SinkError`;
//!   eine Zusage (`$promise`) erledigt sich erst an ihrer Marke.
//! * Prüfer (Vorprüfung 7): liefert das aufgezeichnete Urteil zur selben Operation; ein geworfener Fehler wird zur
//!   Panik (Rust: `checker_error` wie Node).
//!
//! Vom `SubmitResult` zählt alles außer Nodes `result` (Rückgabewert der Senke, prozessintern; die Rust-Senke liefert
//! keinen) – vom Fehler der Senke die Meldung.
//!
//! Zugelassen sind nur benannte Abweichungen (`docs/ABWEICHUNGEN.md`):
//! * ganze Sitzung, vor dem Abspielen an der Form erkannt: A16/A17 (Nicht-Boolean-Zustände, unbekannter
//!   Freigabezustand), A17 (Lese-Modus
//!   wird wieder aus), A12 (eine Sperre für alle Geräte: Node schließt eine Operation an Gerät B ab, während an
//!   Gerät A ein Write unterwegs ist), T5-2 (Zielklassen getypt), T5-3 (eigene Einordner der Senke);
//! * einzelne Operationen: A10 (das Rust-Tor fährt den Not-Halt-Durchgang selbst: seine Ereignisse und Writes haben
//!   kein Node-Gegenstück; danach `neutralize_done`; Folgen am selben Punkt), A11 (`release_unconfirmed` nach dem
//!   Durchgangs-Write), A14 (nach dem Aufheben gilt nichts als bestätigt);
//! * immer: T5-1 (Ereignisse der Draht-Ebene gibt es nur in Rust – nicht verglichen);
//! * P03-1 (`docs/abweichungen/P03.md`): ein Not-Halt, den Node schon wieder aufhebt, während das Rust-Tor ihn noch
//!   eintritt (Durchgang wartet auf die Sperre): Absichten, die dabei warten, sehen in Rust `not_halt` statt Node
//!   `fenced` (gleicher Ausgang `blocked_nothalt`), ihre Ereignisse `state_flags.not_halt = true`.
//!
//! * P03-12/P03-14/P03-15 (`docs/abweichungen/P03.md`): Legacy-Writes (Roh-Register-Weg, `submit_legacy`) stehen in Rust
//!   nicht im Besitz-Register (`owned` in Sitzungen mit Legacy-Pfaden); eine Legacy-Operation ohne Senke an einem Punkt
//!   ohne `targetKind` hat in Rust trotzdem eine Zielart. P03-16: eine Adresse außerhalb 16 Bit prüft Rust vor der Senke.
//!
//! Legacy-Modus (`dvhub-gate`-Nachzug, Node `services/gate/legacy.js` + `admitLegacyRun`): `submit` mit `legacy` geht an
//! `Gate::submit_legacy` (der Aufruf aus `legacy.args[0]`), `admitLegacyRun` an `Gate::admit_legacy_run`, ein
//! `{ run: { $ref } }` an die Zulassung dieses Aufrufs; `attachSink` meldet der Test-Senke, welche Senke welche
//! Legacy-Funktion anbietet (Rust `Sink::legacy_offered`, Node `no_sink`).
//!
//! Vektoren @84694cce (`dvhub-gate`): `{"$undefined": true}` (vom Hook festgehaltenes `undefined`) ist ein fehlendes Feld;
//! ein synchroner Senken-Aufruf ohne Zusage gilt als am Ende seines `submit` erledigt – die Lesungen danach (Not-Halt
//! für das Ereignis) wirken dann wie bei einer Zusage vor dem Ende.
//!
//! Alles andere lässt den Test scheitern. Unreine Sitzungen (versteckter Eingang) sind kein Soll.

use dvhub_gate::policy::js_value;
use dvhub_gate::{
    DEFAULT_ORDER, EventOut, Gate, GateOp, LegacyCall, LegacyFn, LegacyRun, NeutralPolicy, PointPolicy, Policies, ReadBack, ReleaseState,
    Settings, Sink, SinkAck, SinkError, TargetClass, WireOp,
};
use dvhub_record::write::{EngValue, Impl, Layer, Loop, Mode, TargetKind, Tick, WriteEvent};
use dvhub_types::{Clock, FakeClock};
use dvhub_vectors::{Event, Ext, Outcome as Aus, Vector, as_f64, diff, is_undefined, load_fn, read_module_file, same};
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Wake, Waker};

const MODUL: &str = "services/gate/index.js";
/// Takt des Rust-eigenen Not-Halt-Durchgangs (kommt in keiner Node-Sitzung vor).
const DURCHGANG_SEQ: u64 = 999_999_999;

const A10: &str = "A10 Durchgang im Tor";
const A11: &str = "A11 Rücklesung nach dem Durchgangs-Write";
const A12: &str = "A12 eine Sperre für alle Geräte";
const A14: &str = "A14 nach dem Aufheben nichts bestätigt";
const P03_12: &str = "P03-12 Legacy ohne Besitz-Register";
const P03_16: &str = "P03-16 Adresse außerhalb 16 Bit vor der Senke geprüft";
/// Legacy-Operation ohne angeschlossene Senke an einem Punkt ohne `targetKind`: Node schreibt `target.kind: null`, Rust
/// hat immer eine Zielart (`PointPolicy::target_kind`, hier aus der Senke der Richtlinie).
const T5_5: &str = "P03-15 Zielart in Rust immer gesetzt";
const A16_GETYPT: &str = "A16/A17 Zustände getypt";
const A17_EINSEITIG: &str = "A17 Lese-Modus einseitig";
const T5_2: &str = "T5-2 Zielklassen getypt";
const T5_3: &str = "T5-3 eigene Einordner der Senke";
const T5_4: &str = "T5-4 Senke kein Teil der Rust-Richtlinie";
const NICHT_DARSTELLBAR: &str = "Richtlinie in Rust nicht darstellbar";
const P03_1: &str = "P03-1 Not-Halt endet nach dem Durchgang";

#[derive(Debug, Clone, PartialEq)]
enum Urteil {
    Gleich,
    Zugelassen(BTreeSet<&'static str>),
    Abweichend(Vec<String>),
    Unrein,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// --- Werte -----------------------------------------------------------------------------------------------------------

/// Ohne die Hook-Markierung `{"$undefined": true}` (ein Feld mit `undefined` gibt es in JSON nicht; Node prüft `!==
/// undefined`). In Listen bleibt sie (dort wäre es `null`) – kommt in Tor-Vektoren nicht vor.
fn ohne_undefined(v: &J) -> J {
    match v {
        J::Object(m) => J::Object(m.iter().filter(|(_, x)| !is_undefined(x)).map(|(k, x)| (k.clone(), ohne_undefined(x))).collect()),
        J::Array(a) => J::Array(a.iter().map(ohne_undefined).collect()),
        x => x.clone(),
    }
}

fn eng(v: &J) -> Option<EngValue> {
    match v {
        J::Bool(b) => Some(EngValue::Bool(*b)),
        J::String(s) => Some(EngValue::Text(s.clone())),
        _ => as_f64(v).map(EngValue::Number),
    }
}

fn klasse(s: &str) -> Option<TargetClass> {
    Some(match s {
        "display" => TargetClass::Display,
        "heater" => TargetClass::Heater,
        "devices" => TargetClass::Devices,
        "wallbox" => TargetClass::Wallbox,
        "battery_grid" => TargetClass::BatteryGrid,
        "dv_curtail" => TargetClass::DvCurtail,
        "p14a" => TargetClass::P14a,
        _ => return None,
    })
}

fn klassen(v: &J) -> Option<BTreeSet<TargetClass>> {
    v.as_array().map_or(Some(BTreeSet::new()), |a| a.iter().map(|c| c.as_str().and_then(klasse)).collect())
}

fn freigabe(s: &str) -> Option<ReleaseState> {
    ReleaseState::ALL.into_iter().find(|r| r.as_str() == s)
}

/// Zielart des Ereignisses wie Node `EVENT_TARGET_KIND[sinkKind] ?? pol.targetKind`.
fn zielart(pol: &J, senken: &BTreeMap<String, String>) -> TargetKind {
    let aus_senke = pol["sink"].as_str().and_then(|s| senken.get(s)).and_then(|k| match k.as_str() {
        "modbus" => Some(TargetKind::Modbus),
        "mqtt" => Some(TargetKind::Mqtt),
        "http" | "pickup" => Some(TargetKind::Http),
        _ => None,
    });
    aus_senke.or_else(|| serde_json::from_value(pol["targetKind"].clone()).ok()).unwrap_or(TargetKind::Modbus)
}

/// Node-Richtlinien (`{ Gerät: { Punkt: PointPolicy } }`) als Rust-`Policies`. `Err(T5_2)` = Zielklasse, die Rust
/// nicht kennt; `Err(NICHT_DARSTELLBAR)` = andere Form (wäre eine echte Lücke – der Test scheitert dann).
fn richtlinien(p: &J, senken: &BTreeMap<String, String>) -> Result<Policies, &'static str> {
    let p = &ohne_undefined(p);
    let mut out = Policies::default();
    for (dev, punkte) in p.as_object().into_iter().flatten() {
        for (punkt, pol) in punkte.as_object().ok_or(NICHT_DARSTELLBAR)? {
            let werte = pol.get("neutralValues").and_then(J::as_array);
            let lit = |v: &J| eng(v).ok_or(NICHT_DARSTELLBAR);
            let neutral = match pol["neutral"]["kind"].as_str() {
                None | Some("never") => NeutralPolicy::Never,
                Some("fixed") if werte.is_none() => NeutralPolicy::Fixed(lit(&pol["neutral"]["value"])?),
                Some("sequence") => NeutralPolicy::Sequence { literals: werte.into_iter().flatten().map(lit).collect::<Result<_, _>>()? },
                Some("restoreBefore") if werte.is_none() => NeutralPolicy::RestoreBefore {
                    fallback: match pol["neutral"].get("fallback") {
                        None => None,
                        Some(f) => Some(lit(f)?),
                    },
                },
                _ => return Err(NICHT_DARSTELLBAR),
            };
            out.insert(
                dev,
                punkt,
                PointPolicy {
                    class: klasse(pol["class"].as_str().ok_or(NICHT_DARSTELLBAR)?).ok_or(T5_2)?,
                    resource: pol["resource"].as_str().unwrap_or_default().to_string(),
                    order: DEFAULT_ORDER,
                    neutral,
                    tolerance: 0.0,
                    unit: pol["unit"].as_str().map(str::to_string),
                    target_kind: zielart(pol, senken),
                    write: None,
                    floor: false,
                },
            );
        }
    }
    Ok(out)
}

// --- Senke, Prüfer, Ereignisse -----------------------------------------------------------------------------------------

#[derive(Clone)]
struct SenkenRuf {
    args: J,
    aus: Aus,
    erledigt: Option<u64>,
    /// Senkenart (`modbus`, `mqtt`, `http`, `pickup`) für die Einordnung des Erfolgs (Node `classifySinkResult`).
    art: String,
    /// Legacy-Aufruf (`sinks[name].legacy[fn](...args)`): `args` sind die schon kodierten Argumente.
    legacy: bool,
}

#[derive(Default)]
struct Stand {
    /// `opId` → aufgezeichneter Senken-Aufruf.
    senke: BTreeMap<String, SenkenRuf>,
    /// Erledigte Marken (Zusagen der Senke).
    marken: BTreeSet<u64>,
    wecker: Vec<Waker>,
    /// `opId`s, die Rust an die Senke gab.
    geschrieben: BTreeSet<String>,
    /// (Gerät, Punkt), die der Rust-eigene Durchgang schrieb (A10).
    durchgang: BTreeSet<(String, String)>,
    /// Aufgezeichnete Prüfer-Aufrufe: (Operation, Urteil, verbraucht).
    pruefer: Vec<(J, Aus, bool)>,
    /// Abweichungen an Senke und Prüfer mit Ort (Gerät, Punkt) und `opId` bzw. ihrer Grundform
    /// (`loop-seq-device-point-step`) – für die Zuordnung zu A10/T5-4.
    fehler: Vec<(Ort, String, String)>,
    /// Legacy-Senken: Name → (Art, angebotene Funktionen) aus `sinks` und `attachSink` (Node `own(sinks, name).legacy`).
    legacy_senken: BTreeMap<String, (String, BTreeSet<String>)>,
    /// Node-Funktionsname der Legacy-Operation, die gerade eingereicht wird (Rust kennt nur die Modbus-Funktionen).
    ruf_fn: Option<String>,
}

type Ort = (String, String);

#[derive(Clone, Default)]
struct Senke(Arc<Mutex<Stand>>);

/// Fehler der Senke wie Node `classifyModbusError` (Rust-Gegenstück: `modbus_sink::classify`, geprüft in
/// `gate_delivery.rs`).
fn senkenfehler(e: &J) -> SinkError {
    let m = e["$error"]["message"].as_str().unwrap_or_default().to_string();
    if let Some(c) = m.strip_prefix("modbus exception ").and_then(|c| c.trim().parse::<u8>().ok()) {
        return SinkError::ModbusException(c);
    }
    let nie_gesendet =
        ["modbus queue full", "modbus connect timeout", "modbus write multiple: empty values", "modbus write multiple: too many values"];
    if nie_gesendet.contains(&m.as_str())
        || m.starts_with("modbus write verworfen")
        || m.starts_with("unsafe modbus write address blocked: ")
    {
        return SinkError::NotSent(m);
    }
    SinkError::Unknown(m)
}

/// Erfolg der Senke wie Node `classifySinkResult(kind, result)`.
fn erfolg(art: &str, r: &J) -> SinkAck {
    match art {
        "pickup" => SinkAck::pickup_pending(),
        "mqtt" if r["pushOnly"] == true => SinkAck::pickup_pending(),
        "mqtt" if r["acked"] == true => SinkAck::acked(),
        "mqtt" => SinkAck::no_ack(),
        _ => SinkAck::acked(),
    }
}

impl Sink for Senke {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        self.write_ack(op).await.map(|_| ())
    }

    async fn write_ack(&self, op: &WireOp) -> Result<SinkAck, SinkError> {
        let ruf = {
            let mut s = lock(&self.0);
            if op.op_id.starts_with(&format!("event-{DURCHGANG_SEQ}-")) {
                s.durchgang.insert((op.device.clone(), op.point.clone()));
                return Ok(SinkAck::acked());
            }
            s.geschrieben.insert(op.op_id.clone());
            let Some(ruf) = s.senke.get(&op.op_id).cloned() else {
                s.fehler.push(((op.device.clone(), op.point.clone()), op.op_id.clone(), format!("Rust schreibt {}, Node nicht", op.op_id)));
                return Ok(SinkAck::acked());
            };
            // Argumente wie Node `wireOp` (kind, step, lease braucht die Rust-Senke nicht); Legacy: der kodierte Aufruf,
            // soweit Node ihn hatte (die Test-Pfade geben oft nur `{}`).
            let n = &ruf.args[0];
            let (node, rust) = if ruf.legacy {
                let w = &op.wire;
                let einzel = w.values.as_ref().and_then(|v| (v.len() == 1).then(|| v[0]));
                let r = json!({ "host": w.host, "port": w.port, "unitId": w.unit_id, "address": w.address,
                                "value": einzel, "values": w.values });
                // P03-16: eine nicht ganzzahlige oder zu große Adresse kann ein Rust-Pfad nicht bilden (`u16`; Node `assertWireAddress`/Transport in der
                // Senke): die Senke antwortet wie aufgezeichnet, die Adresse wird nicht verglichen.
                let nur = |k: &str| {
                    n.get(k).is_some_and(|x| {
                        !x.is_null() && !is_undefined(x) && (k != "address" || x.as_u64().is_some_and(|a| a <= u64::from(u16::MAX)))
                    })
                };
                let keys = ["host", "port", "unitId", "address", "value", "values"];
                let pick = |j: &J| J::Object(keys.iter().filter(|k| nur(k)).map(|k| (k.to_string(), j[*k].clone())).collect());
                (pick(n), pick(&r))
            } else {
                (
                    json!({ "opId": n["opId"], "device": n["device"], "point": n["point"], "value": n["value"],
                            "action": n["action"], "remainingMs": n["remainingMs"] }),
                    json!({ "opId": op.op_id, "device": op.device, "point": op.point, "value": js_value(&op.value),
                            "action": op.action.as_str(), "remainingMs": op.remaining_ms }),
                )
            };
            if !same(&node, &rust) {
                let d = diff(&node, &rust).unwrap_or_default();
                s.fehler.push((
                    (op.device.clone(), op.point.clone()),
                    op.op_id.clone(),
                    format!("{}: Senke bekommt anderes ({d})", op.op_id),
                ));
            }
            ruf
        };
        if let Some(m) = ruf.erledigt {
            std::future::poll_fn(|cx| {
                let mut s = lock(&self.0);
                if s.marken.contains(&m) {
                    Poll::Ready(())
                } else {
                    s.wecker.push(cx.waker().clone());
                    Poll::Pending
                }
            })
            .await;
        }
        match &ruf.aus {
            Aus::Returns(v) => match v.get("$promise").map(|p| (p.get("rejected"), p.get("resolved"))) {
                Some((Some(e), _)) => Err(senkenfehler(e)),
                Some((None, r)) => Ok(erfolg(&ruf.art, r.unwrap_or(&J::Null))),
                None => Ok(erfolg(&ruf.art, v)),
            },
            Aus::Throws(e) => Err(senkenfehler(e)),
            Aus::Pending => Ok(SinkAck::acked()),
        }
    }

    async fn read_back(&self, _: &str, _: &str) -> ReadBack {
        // Node liest im Tor nicht zurück; Rust-eigene Rücklesungen (A2/A11) bekommen „nicht lesbar“.
        ReadBack::Unsupported
    }

    fn legacy_offered(&self, sink: &str, func: LegacyFn) -> bool {
        // Wie eine echte Rust-Senke: Modbus-Funktionen und `mqttWrite`, und nur, wenn die
        // Node-Senke die genannte Funktion hatte.
        let s = lock(&self.0);
        let Some(f) = s.ruf_fn.as_deref() else { return false };
        LegacyFn::from_node_name(f) == Some(func) && s.legacy_senken.get(sink).is_some_and(|(_, fns)| fns.contains(f))
    }

    fn legacy_kind(&self, sink: &str) -> Option<TargetKind> {
        let s = lock(&self.0);
        s.legacy_senken.get(sink).and_then(|(k, _)| match k.as_str() {
            "modbus" => Some(TargetKind::Modbus),
            "mqtt" => Some(TargetKind::Mqtt),
            "http" | "pickup" => Some(TargetKind::Http),
            _ => None,
        })
    }
}

impl Senke {
    fn marke(&self, m: u64) {
        let w = {
            let mut s = lock(&self.0);
            s.marken.insert(m);
            std::mem::take(&mut s.wecker)
        };
        w.into_iter().for_each(Waker::wake);
    }
}

#[derive(Default)]
struct Sammler(Mutex<Vec<WriteEvent>>);
impl EventOut for Sammler {
    fn emit(&self, ev: &WriteEvent) {
        lock(&self.0).push(ev.clone());
    }
}

/// Operation so, wie `GateOp::to_json` sie schreibt: ohne die ignorierten `x-`/`_`-Schlüssel, ohne `legacy: null`
/// und ohne Grenzen `null` in `constraints.set` (gleichbedeutend mit „nicht gesetzt“).
fn ohne_zusatz(op: &J) -> J {
    let Some(o) = op.as_object() else { return op.clone() };
    let mut o: serde_json::Map<String, J> = o
        .iter()
        .filter(|(k, v)| !k.starts_with("x-") && !k.starts_with('_') && !(k.as_str() == "legacy" && v.is_null()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if let Some(set) = o.get_mut("constraints").and_then(|c| c.get_mut("set")).and_then(J::as_object_mut) {
        set.retain(|_, v| !v.is_null());
    }
    J::Object(o)
}

// --- Ablaufsteuerung ohne Laufzeit ----------------------------------------------------------------------------------------

struct Flagge(AtomicBool);
impl Wake for Flagge {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

type Aufgabe<'a> = Pin<Box<dyn Future<Output = J> + 'a>>;

/// Mehrere Aufgaben im selben Faden: `ruhig()` pollt, bis keine mehr vorankommt (alle warten auf Marke oder Sperre).
struct Lauf<'a> {
    offen: Vec<(u64, Option<Aufgabe<'a>>)>,
    fertig: BTreeMap<u64, J>,
    flagge: Arc<Flagge>,
}

impl<'a> Lauf<'a> {
    fn new() -> Self {
        Self { offen: Vec::new(), fertig: BTreeMap::new(), flagge: Arc::new(Flagge(AtomicBool::new(false))) }
    }

    fn starte(&mut self, id: u64, f: impl Future<Output = J> + 'a) {
        self.offen.push((id, Some(Box::pin(f))));
        self.ruhig();
    }

    fn ruhig(&mut self) {
        let waker = Waker::from(self.flagge.clone());
        let mut cx = Context::from_waker(&waker);
        for _ in 0..10_000 {
            self.flagge.0.store(false, Ordering::SeqCst);
            let mut weiter = false;
            for (id, slot) in &mut self.offen {
                if let Some(f) = slot
                    && let Poll::Ready(v) = f.as_mut().poll(&mut cx)
                {
                    self.fertig.insert(*id, v);
                    *slot = None;
                    weiter = true;
                }
            }
            if !weiter && !self.flagge.0.load(Ordering::SeqCst) {
                return;
            }
        }
        panic!("Ablauf kommt nicht zur Ruhe");
    }
}

// --- Lesungen von Not-Halt, Lese-Modus, Uhr ------------------------------------------------------------------------------

#[derive(Default, Debug)]
struct Lesung {
    halt: Option<bool>,
    ro: Option<bool>,
    uhr: Option<i64>,
}

fn ist_halt(x: &Ext) -> Option<&Aus> {
    match x {
        Ext::Callback { label, outcome, .. } if label == "0.isHalted" => Some(outcome),
        _ => None,
    }
}

fn ist_ro(x: &Ext) -> Option<&Aus> {
    match x {
        Ext::Callback { label, outcome, .. } if label == "0.isReadOnly" => Some(outcome),
        Ext::Call { target, outcome, .. } if target == "read-only-guard.js#isReadOnlyMode" => Some(outcome),
        _ => None,
    }
}

fn als_bool(a: &Aus) -> Option<bool> {
    match a {
        Aus::Returns(J::Bool(b)) => Some(*b),
        _ => None,
    }
}

fn ist_senke(x: &Ext) -> bool {
    matches!(x, Ext::Callback { label, .. } if (label.starts_with("0.sinks.") && label.ends_with(".write")) || label.contains(".legacy."))
}

fn lesung(ext: &[Ext]) -> Lesung {
    let mut l = Lesung::default();
    for x in ext {
        if let Some(a) = ist_halt(x) {
            l.halt = l.halt.or(als_bool(a));
        }
        if let Some(a) = ist_ro(x) {
            l.ro = l.ro.or(als_bool(a));
        }
        let uhrwert = match x {
            Ext::Clock { value, .. } => Some(value),
            Ext::Callback { label, outcome: Aus::Returns(value), .. } if label == "0.now" => Some(value),
            _ => None,
        };
        if let Some(v) = uhrwert {
            l.uhr = l.uhr.or(as_f64(v).map(|v| v as i64));
        }
    }
    l
}

/// Lesungen bis zum Senken-Aufruf (Zulassung und Prüfung) bzw. danach (Fortsetzung nach der Antwort).
fn vor_und_nach_senke(ext: &[Ext]) -> (Lesung, Lesung) {
    match ext.iter().position(ist_senke) {
        Some(i) => (lesung(&ext[..i]), lesung(&ext[i + 1..])),
        None => (lesung(ext), Lesung::default()),
    }
}

/// Stand des Abspielens, den [`zustand`] fortschreibt.
#[derive(Default)]
struct Verlauf {
    /// Zähler für Rust-eigene Aufgaben (Not-Halt-Eintritt, Aufheben).
    sonder: u64,
    /// Der Not-Halt wurde mindestens einmal aufgehoben (A14).
    aufgehoben: bool,
    /// Aufgabe des letzten Not-Halt-Eintritts (P03-1: läuft er beim Aufheben noch?).
    eintritt: Option<u64>,
}

/// Rust-Tor auf den Stand der Node-Lesungen bringen (Uhr, Lese-Modus, Not-Halt). `true`: Node hebt den Not-Halt auf,
/// während das Rust-Tor ihn noch eintritt (P03-1).
fn zustand<'g>(gate: &'g RustTor, senke: &Senke, uhr: &FakeClock, l: &Lesung, lauf: &mut Lauf<'g>, v: &mut Verlauf) -> bool {
    if let Some(t) = l.uhr {
        // Node nimmt eine eingespielte Wanduhr auch als monotone Uhr (`pickMonoNow`): beide laufen gleich weit; ein
        // Rücksprung stellt nur die Wanduhr (eine monotone Uhr läuft nie zurück).
        let d = t - uhr.now_ms();
        if d > 0 { uhr.advance(d) } else { uhr.set(t) }
    }
    if l.ro == Some(true) && !gate.is_read_only() {
        gate.force_read_only();
    }
    match l.halt {
        Some(true) if !gate.is_halted() => {
            v.sonder += 1;
            v.eintritt = Some(v.sonder);
            lauf.starte(v.sonder, async move {
                gate.enter_halt("kreuztest", Tick { loop_: Loop::Event, seq: DURCHGANG_SEQ }).await;
                J::Null
            });
            false
        }
        Some(false) if gate.is_halted() => {
            let kurz = v.eintritt.is_some_and(|id| !lauf.fertig.contains_key(&id));
            v.sonder += 1;
            v.aufgehoben = true;
            // Das A10-Fenster endet mit dem Aufheben (Review 0983fa8 P2) – erst wenn es abgeschlossen ist: `resume`
            // wartet auf einen noch laufenden Durchgang, dessen Writes sonst danach wieder eintrügen (Review 6f2ed31 P3).
            let senke = senke.clone();
            lauf.starte(v.sonder, async move {
                gate.resume("kreuztest").await;
                lock(&senke.0).durchgang.clear();
                J::Null
            });
            kurz
        }
        _ => false,
    }
}

type RustTor = Gate<Senke, FakeClock>;

fn beginn(e: &Event) -> u64 {
    e.start.unwrap_or(e.i)
}

// --- Vorprüfung der Sitzung --------------------------------------------------------------------------------------------

/// Operation im Legacy-Modus (D.2): `legacy`-Aufruf an die Senke (Rust `submit_legacy`).
fn ist_legacy_op(e: &Event) -> bool {
    e.method == "submit" && e.args.first().and_then(|a| a.get("legacy")).is_some_and(|l| !l.is_null())
}

/// Sitzung mit Legacy-Pfaden (`legacy`-Operationen, `admitLegacyRun`, `attachSink`).
fn ist_legacy(evs: &[Event]) -> bool {
    evs.iter().any(|e| matches!(e.method.as_str(), "admitLegacyRun" | "attachSink") || ist_legacy_op(e))
}

/// Gründe, eine Sitzung nicht abzuspielen.
fn vorab(opts: &J, evs: &[Event]) -> Option<&'static str> {
    let senken = opts["sinks"].as_object();
    if senken.is_some_and(|m| m.values().any(|s| s.get("classifyResult").is_some() || s.get("classifyError").is_some())) {
        return Some(T5_3);
    }
    let mut senken_art: BTreeMap<String, String> =
        senken.into_iter().flatten().map(|(k, v)| (k.clone(), v["kind"].as_str().unwrap_or_default().to_string())).collect();
    for e in evs.iter().filter(|e| e.method == "attachSink") {
        if let (Some(n), Some(k)) = (e.args.first().and_then(J::as_str), e.args.get(1).and_then(|a| a["kind"].as_str())) {
            senken_art.insert(n.to_string(), k.to_string());
        }
    }
    let mut pol = vec![opts["policies"].clone()];
    let mut kl = vec![&opts["released"]];
    for e in evs {
        match e.method.as_str() {
            "setPolicies" => pol.extend(e.args.first().cloned()),
            "setDevicePolicies" => {
                pol.push(json!({ e.args.first().and_then(J::as_str).unwrap_or_default(): e.args.get(1).cloned().unwrap_or(J::Null) }))
            }
            "setReleased" => kl.extend(e.args.first()),
            _ => {}
        }
    }
    if pol.iter().any(|p| matches!(richtlinien(p, &senken_art), Err(g) if g == T5_2)) || kl.iter().any(|k| klassen(k).is_none()) {
        return Some(T5_2);
    }
    let mut ro_an = false;
    let mut nach_beginn: Vec<&Event> = evs.iter().collect();
    nach_beginn.sort_by_key(|e| beginn(e));
    for e in &nach_beginn {
        if e.method == "setRelease" && e.args.get(1).and_then(J::as_str).and_then(freigabe).is_none() {
            return Some(A16_GETYPT);
        }
        for x in &e.ext {
            if ist_halt(x).is_some_and(|a| als_bool(a).is_none()) {
                return Some(A16_GETYPT);
            }
            if let Some(a) = ist_ro(x) {
                match als_bool(a) {
                    None => return Some(A16_GETYPT),
                    Some(true) => ro_an = true,
                    Some(false) if ro_an => return Some(A17_EINSEITIG),
                    Some(false) => {}
                }
            }
        }
    }
    // A12: an Gerät B endet eine Operation, während an Gerät A ein Write unterwegs ist (nur Vertragsoperationen: Legacy
    // wird weder in Node noch in Rust eingereiht).
    let subs: Vec<(&str, u64, u64)> = evs
        .iter()
        .filter(|e| e.method == "submit" && !ist_legacy_op(e))
        .filter_map(|e| Some((e.args.first()?.get("device")?.as_str()?, beginn(e), e.end?)))
        .collect();
    if subs.iter().any(|a| subs.iter().any(|b| a.0 != b.0 && a.1 < b.1 && b.2 < a.2)) {
        return Some(A12);
    }
    None
}

// --- Abspielen ---------------------------------------------------------------------------------------------------------

/// „Aufruf abgelehnt“: Node wirft (`TypeError`), Rust gibt einen Fehler zurück – gleichwertig, die Meldung zählt nicht.
fn wirft() -> J {
    json!({ "$wirft": true })
}

/// Node-Ereignis in die Form, die Rust schreibt: Kennung `dvhub.write/2` (Node 8c0f34ea schreibt noch `/1`, Inhalt
/// gleich), `impl` rust.
fn node_ereignis(ev: &J) -> J {
    let mut e = ev.clone();
    e["schema"] = json!("dvhub.write/2");
    e["impl"] = json!("rust");
    e
}

/// Node-`SubmitResult` in Vergleichsform: `result` (Rückgabewert der Senke, prozessintern) fällt weg – die Rust-Senke
/// liefert keinen Wert, Node reicht ihn nur für Legacy-Aufrufer durch (D.2); vom Fehler der Senke zählt die Meldung.
fn node_ergebnis(r: &J) -> J {
    let mut r = r.clone();
    if let Some(o) = r.as_object_mut() {
        o.remove("result");
        if let Some(e) = o.get_mut("error") {
            *e = json!({ "$error": { "message": e["$error"]["message"] } });
        }
    }
    r
}

/// Rust-`SubmitResult` in Vergleichsform: Node-Form (`node_json`) plus die Meldung der Senke wie Node `error`.
fn rust_ergebnis(r: &dvhub_gate::SubmitResult) -> J {
    rust_ergebnis_trust(r, false)
}

fn rust_ergebnis_trust(r: &dvhub_gate::SubmitResult, legacy: bool) -> J {
    let mut j = r.node_json_trust(legacy);
    if let Some(m) = &r.error {
        j["error"] = json!({ "$error": { "message": m } });
    }
    j
}

/// Geräte, deren Richtlinien sich zwischen `alt` und `neu` nur im Senkennamen unterscheiden, bei gleicher Senkenart.
fn nur_senke_gewechselt(alt: &J, neu: &J, senken: &BTreeMap<String, String>) -> BTreeSet<String> {
    let ohne_senke = |p: &J| {
        let mut p = p.clone();
        if let Some(o) = p.as_object_mut() {
            o.remove("sink");
        }
        p
    };
    let art = |p: &J| p["sink"].as_str().and_then(|s| senken.get(s)).cloned();
    let mut out = BTreeSet::new();
    for (dev, punkte) in neu.as_object().into_iter().flatten() {
        let Some(alte) = alt.get(dev).and_then(J::as_object) else { continue };
        let Some(punkte) = punkte.as_object() else { continue };
        if alte.len() != punkte.len() {
            continue;
        }
        let mut senke_anders = false;
        let mut sonst_gleich = true;
        for (k, p) in punkte {
            let Some(q) = alte.get(k) else {
                sonst_gleich = false;
                break;
            };
            sonst_gleich &= same(&ohne_senke(p), &ohne_senke(q)) && art(p) == art(q);
            senke_anders |= p["sink"] != q["sink"];
        }
        if senke_anders && sonst_gleich {
            out.insert(dev.clone());
        }
    }
    out
}

/// Zuordnung einer Abweichung an einer Operation zu einer benannten Ausnahme.
/// `a10`/`t5_4`: Node-opIds der Operationen, die nach einem Write des Rust-Durchgangs an ihrem Punkt begannen bzw.
/// beim reinen Senkenwechsel ihres Geräts schon eingereicht waren.
fn zuordnen(op: &J, node: &J, rust: &J, a10: &BTreeSet<String>, t5_4: &BTreeSet<String>, aufgehoben: bool) -> Option<&'static str> {
    let id = node["opId"].as_str().unwrap_or_default();
    if rust["detail"] == "neutralize_done" || a10.contains(id) {
        return Some(A10);
    }
    if t5_4.contains(id) {
        return Some(T5_4);
    }
    if op["action"] == "haltNeutralize" && node["outcome"] == "ok" && rust["outcome"] == "ok" && rust["detail"] == "release_unconfirmed" {
        return Some(A11);
    }
    if aufgehoben && node["outcome"] == "skipped_unchanged" && rust["outcome"] == "ok" {
        return Some(A14);
    }
    None
}

/// Node-opIds der eingereichten, noch nicht fertigen Operationen.
fn offen(erwartet: &BTreeMap<u64, &Event>, lauf: &Lauf<'_>) -> Vec<String> {
    erwartet
        .iter()
        .filter(|(i, e)| e.method == "submit" && !lauf.fertig.contains_key(*i))
        .filter_map(|(_, e)| match &e.outcome {
            Aus::Returns(r) => r["opId"].as_str().map(str::to_string),
            _ => None,
        })
        .collect()
}

/// Was verglichen wurde (für den Bericht).
#[derive(Debug, Default, Clone, Copy)]
struct Zahlen {
    /// Methodenergebnisse (`SubmitResult`, `setRelease`, `leaseEpoch`, `pickupVerdict` …).
    ergebnisse: usize,
    /// Ereignisse `dvhub.write/2` (Bedeutungs-Ebene).
    ereignisse: usize,
}

fn abspielen(v: &Vector) -> Urteil {
    abspielen_mit_zahlen(v).0
}

fn abspielen_mit_zahlen(v: &Vector) -> (Urteil, Zahlen) {
    let mut zahlen = Zahlen::default();
    if !v.replayable() {
        return (Urteil::Unrein, zahlen);
    }
    let evs = v.events.as_deref().unwrap_or(&[]);
    let opts = v.args.first().cloned().unwrap_or(J::Null);
    let legacy = ist_legacy(evs);
    if let Some(grund) = vorab(&opts, evs) {
        return (Urteil::Zugelassen([grund].into()), zahlen);
    }
    let mut senken: BTreeMap<String, String> = opts["sinks"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), v["kind"].as_str().unwrap_or_default().to_string()))
        .collect();
    let pol = match richtlinien(&opts["policies"], &senken) {
        Ok(p) => p,
        Err(g) => return (Urteil::Abweichend(vec![g.to_string()]), zahlen),
    };
    let settings = Settings {
        implementation: Impl::Rust,
        mode: Mode::Live,
        read_only: false,
        released: klassen(&opts["released"]).unwrap_or_default(),
        state_path: None,
        config_rev: opts["configRev"].as_str().map(str::to_string),
        license_pro: opts["licensePro"] == true,
    };
    // Senkenarten: aus den Optionen und jedem `attachSink` (Node: der erste Anschluss gilt, ein zweiter wirft).
    let mut arten = senken.clone();
    for e in evs.iter().filter(|e| e.method == "attachSink") {
        if let (Some(n), Some(k)) = (e.args.first().and_then(J::as_str), e.args.get(1).and_then(|a| a["kind"].as_str())) {
            arten.entry(n.to_string()).or_insert_with(|| k.to_string());
        }
    }
    // Aufgezeichnete Senken-Aufrufe je opId und Prüfer-Urteile.
    let senke = Senke::default();
    {
        let mut s = lock(&senke.0);
        for (n, spec) in opts["sinks"].as_object().into_iter().flatten() {
            if let Some(l) = spec["legacy"].as_object() {
                let art = spec["kind"].as_str().unwrap_or_default().to_string();
                s.legacy_senken.insert(n.clone(), (art, l.keys().cloned().collect()));
            }
        }
        for e in evs.iter().filter(|e| e.method == "submit") {
            let Aus::Returns(r) = &e.outcome else { continue };
            let Some(id) = r["opId"].as_str() else { continue };
            let legacy_senke = e.args.first().and_then(|o| o["legacy"]["sink"].as_str()).unwrap_or_default().to_string();
            for x in &e.ext {
                if let Ext::Callback { label, args, outcome, settled, .. } = x {
                    if ist_senke(x) {
                        // Synchron (ohne Zusage): erledigt am Ende des `submit` – dazwischen liegt in Node der
                        // `await` auf die Senke, danach liest das Tor den Not-Halt für das Ereignis.
                        let legacy = label.contains(".legacy.");
                        let name = if legacy {
                            legacy_senke.clone()
                        } else {
                            label.strip_prefix("0.sinks.").and_then(|l| l.strip_suffix(".write")).unwrap_or_default().to_string()
                        };
                        let art = arten.get(&name).cloned().unwrap_or_default();
                        s.senke.insert(
                            id.to_string(),
                            SenkenRuf { args: J::Array(args.clone()), aus: outcome.clone(), erledigt: settled.or(e.end), art, legacy },
                        );
                    } else if label == "0.checkConstraints" {
                        // Der Prüfer sieht in Node die ganze Operation samt `legacy`; Rust reicht `GateOp` (ohne den
                        // Aufruf) – verglichen wird die Operation.
                        let mut o = ohne_zusatz(&ohne_undefined(&args[0]));
                        if let Some(m) = o.as_object_mut() {
                            m.remove("legacy");
                        }
                        s.pruefer.push((o, outcome.clone(), false));
                    }
                }
            }
        }
    }
    let uhr = FakeClock::new(0);
    let aus = Arc::new(Sammler::default());
    let gate = Gate::new(senke.clone(), uhr.clone(), aus.clone(), settings, pol);
    if opts.get("checkConstraints").is_some() {
        let st = senke.0.clone();
        gate.set_constraint_checker(Arc::new(move |op: &GateOp, _: &PointPolicy| -> Result<(), String> {
            let j = op.to_json();
            let urteil = {
                let mut s = lock(&st);
                let treffer = s.pruefer.iter_mut().find(|(o, _, used)| !*used && same(o, &j)).map(|(_, a, used)| {
                    *used = true;
                    a.clone()
                });
                if treffer.is_none() {
                    let ort = (op.device.clone(), op.point.clone());
                    let lp = serde_json::to_value(op.tick.loop_).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
                    let grund = format!("{lp}-{}-{}-{}-{}", op.tick.seq, op.device, op.point, op.step);
                    s.fehler.push((ort, grund, format!("Rust prüft {}/{} (Vorprüfung 7), Node nicht", op.device, op.point)));
                }
                treffer
            };
            match urteil {
                Some(Aus::Returns(r)) if r["ok"] == true => Ok(()),
                Some(Aus::Returns(r)) => Err(r["reason"].as_str().unwrap_or("constraint").to_string()),
                Some(Aus::Throws(_)) => panic!("Prüfer wirft (wie aufgezeichnet)"),
                _ => Ok(()),
            }
        }));
    }
    if let Some(n) = opts["opIdTicks"].as_u64() {
        gate.set_op_id_ticks(n as usize);
    }

    let mut fehler: Vec<String> = Vec::new();
    let mut ausnahmen: BTreeSet<&'static str> = BTreeSet::new();
    // Operationen (Node-opId), die eingereicht, aber nicht fertig waren, als die Richtlinie ihres Geräts nur den
    // Senkennamen wechselte (gleiche Senkenart) – in Rust ohne Gegenstück (T5-4).
    let mut t5_4: BTreeSet<String> = BTreeSet::new();
    // Operationen (Node-opId), die begannen, nachdem der Rust-Durchgang an ihrem Punkt geschrieben hatte (A10).
    let mut a10: BTreeSet<String> = BTreeSet::new();
    let mut pol_json = opts["policies"].clone();
    let mut lauf = Lauf::new();
    let mut verlauf = Verlauf { sonder: 1_000_000, ..Verlauf::default() };
    // P03-1: Node-opIds der Operationen, die eingereicht und nicht fertig waren, als Node den Not-Halt aufhob, während
    // der Rust-Eintritt noch lief.
    let mut p03_1: BTreeSet<String> = BTreeSet::new();
    // Lauf-Zulassungen je Aufruf (Node `{ run: { $ref: i } }`) und Node-opIds der Legacy-MQTT-Operationen (P03-14).
    let mut laeufe: BTreeMap<u64, LegacyRun> = BTreeMap::new();
    let mut adr_ops: BTreeSet<String> = BTreeSet::new();
    let gate = &gate;
    // Erwartete Ergebnisse asynchroner Aufrufe (Ereignis-Nr. → Node-Ergebnis).
    let mut erwartet: BTreeMap<u64, &Event> = BTreeMap::new();
    let ende = evs.iter().flat_map(|e| [Some(beginn(e)), e.end].into_iter().flatten()).max().unwrap_or(0);
    let marken: Vec<(u64, &Event)> = evs
        .iter()
        .flat_map(|e| {
            e.ext.iter().filter_map(move |x| match x {
                Ext::Callback { settled: Some(m), .. } => ist_senke(x).then_some((*m, e)),
                // Synchroner Senken-Aufruf: Marke = Ende des `submit`.
                Ext::Callback { settled: None, .. } if e.method == "submit" => ist_senke(x).then_some(()).and(e.end).map(|m| (m, e)),
                _ => None,
            })
        })
        .collect();
    let ende = ende.max(marken.iter().map(|(m, _)| *m).max().unwrap_or(0));
    for t in 1..=ende {
        for e in evs.iter().filter(|e| beginn(e) == t) {
            let (vor, _) = vor_und_nach_senke(&e.ext);
            if zustand(gate, &senke, &uhr, &vor, &mut lauf, &mut verlauf) {
                p03_1.extend(offen(&erwartet, &lauf));
            }
            let node = match &e.outcome {
                Aus::Returns(r) => r.clone(),
                Aus::Throws(_) => wirft(),
                Aus::Pending => J::Null,
            };
            let a = |k: usize| e.args.get(k).cloned().unwrap_or(J::Null);
            let s = |k: usize| a(k).as_str().unwrap_or_default().to_string();
            let sofort: Option<J> = match e.method.as_str() {
                // Besitz in Legacy-Sitzungen stammt aus Legacy-Writes – in Rust nicht im Register (P03-12).
                "owned" if legacy => {
                    ausnahmen.insert(P03_12);
                    None
                }
                "attachSink" => {
                    // Node: ein zweiter Anschluss unter demselben Namen wirft und ändert nichts.
                    let n = s(0);
                    if !n.is_empty() && !senken.contains_key(&n) {
                        let art = a(1)["kind"].as_str().unwrap_or_default().to_string();
                        senken.insert(n.clone(), art.clone());
                        if let Some(l) = a(1)["legacy"].as_object() {
                            lock(&senke.0).legacy_senken.insert(n, (art, l.keys().cloned().collect()));
                        }
                    }
                    None
                }
                "admitLegacyRun" => {
                    let in_halt = a(1)["inHalt"].as_str().map(str::to_string);
                    Some(match gate.admit_legacy_run(&s(0), in_halt.as_deref()) {
                        Ok(r) => {
                            let j = r.node_json();
                            laeufe.insert(e.i, r);
                            j
                        }
                        Err(_) => wirft(),
                    })
                }
                "submit" if ist_legacy_op(e) => {
                    let roh = ohne_undefined(&a(0));
                    let l = roh["legacy"].clone();
                    let mut ohne = roh.clone();
                    if let Some(o) = ohne.as_object_mut() {
                        o.remove("legacy");
                    }
                    match GateOp::from_json(&ohne) {
                        Ok(op) => {
                            // Form von `legacy` wie Node `validateOp`; eine kaputte Form trägt Rust als leere Senke ein.
                            let text = |k: &str| l[k].as_str().filter(|x| !x.is_empty());
                            let form_ok = l.as_object().is_some_and(|o| o.keys().all(|k| matches!(k.as_str(), "sink" | "fn" | "args")))
                                && text("sink").is_some()
                                && text("fn").is_some()
                                && l["args"].is_array();
                            if !form_ok {
                                // Wie eine an der JSON-Grenze ungültige Form: Node meldet `legacy` (Rust: leere Senke,
                                // `Gate::submit_legacy`, Einzeltest); die `invalid-n` zählen die Tore verschieden weit.
                                zahlen.ergebnisse += 1;
                                if !(node["detail"] == "invalid_op" && node["reason"] == "legacy" && node["outcome"] == "blocked_gate") {
                                    fehler.push(format!("#{} submit Form legacy: Node {node}", e.i));
                                }
                                continue;
                            }
                            let node_fn = l["fn"].as_str().unwrap_or_default().to_string();
                            let a0 = &l["args"][0];
                            if a0["address"].as_i64().is_some_and(|a| !(0..=65_535).contains(&a)) {
                                adr_ops.extend(node["opId"].as_str().map(str::to_string));
                            }
                            let words: Vec<u16> = match a0.get("values").and_then(J::as_array) {
                                Some(v) => v.iter().map(|x| as_f64(x).unwrap_or(0.0) as u16).collect(),
                                None => a0.get("value").and_then(as_f64).map(|x| vec![x as u16]).unwrap_or_default(),
                            };
                            let call = LegacyCall {
                                sink: if form_ok { text("sink").unwrap_or_default().to_string() } else { String::new() },
                                func: LegacyFn::from_node_name(&node_fn).unwrap_or(LegacyFn::WriteSingle),
                                host: a0["host"].as_str().map(str::to_string),
                                port: a0["port"].as_u64().map(|x| x as u16),
                                unit_id: a0["unitId"].as_u64().map(|x| x as u8),
                                // P03-16: eine Adresse außerhalb 0…65535 oder ohne Zahl kann kein Rust-Pfad bilden (u16); die Senke
                                // antwortet wie aufgezeichnet, die Adresse wird nicht verglichen.
                                address: a0["address"].as_i64().unwrap_or(0),
                                words,
                                timeout_ms: None,
                            };
                            // `{ run }`: Zulassung dieses Tors (Verweis) oder ein nachgebautes Objekt (nie ausgegeben).
                            let run = match e.args.get(1).map(|o| ohne_undefined(&o["run"])) {
                                Some(r) if r.get("$ref").is_some() => r["$ref"].as_u64().and_then(|i| laeufe.get(&i).cloned()),
                                Some(r) if r.is_object() => Some(LegacyRun {
                                    device: r["device"].as_str().unwrap_or_default().to_string(),
                                    halted: r["halted"] == true,
                                    unknown: r["unknown"] == true,
                                    in_halt: r["inHalt"].as_str().map(str::to_string),
                                    serial: u64::MAX,
                                }),
                                _ => None,
                            };
                            if lock(&senke.0).durchgang.contains(&(op.device.clone(), op.point.clone())) {
                                a10.extend(node["opId"].as_str().map(str::to_string));
                            }
                            lock(&senke.0).ruf_fn = Some(node_fn);
                            erwartet.insert(e.i, e);
                            lauf.starte(e.i, async move { rust_ergebnis_trust(&gate.submit_legacy(op, call, run.as_ref()).await, true) });
                            None
                        }
                        Err(grund) => {
                            zahlen.ergebnisse += 1;
                            if !(node["detail"] == "invalid_op" && node["reason"] == grund.as_str() && node["outcome"] == "blocked_gate") {
                                fehler.push(format!("#{} submit Form: Rust {grund}, Node {node}", e.i));
                            }
                            continue;
                        }
                    }
                }
                "submit" => match GateOp::from_json(&ohne_undefined(&a(0))) {
                    Ok(op) => {
                        if lock(&senke.0).durchgang.contains(&(op.device.clone(), op.point.clone())) {
                            a10.extend(node["opId"].as_str().map(str::to_string));
                        }
                        erwartet.insert(e.i, e);
                        lauf.starte(e.i, async move { rust_ergebnis(&gate.submit(op).await) });
                        None
                    }
                    // Form schon an der JSON-Grenze ungültig: Node meldet denselben Grund.
                    Err(grund) => {
                        zahlen.ergebnisse += 1;
                        if !(node["detail"] == "invalid_op" && node["reason"] == grund.as_str() && node["outcome"] == "blocked_gate") {
                            fehler.push(format!("#{} submit Form: Rust {grund}, Node {node}", e.i));
                        }
                        continue;
                    }
                },
                "setPolicies" | "setDevicePolicies" => {
                    // Node-Stand der Richtlinien nachführen (setDevicePolicies ersetzt nur das eine Gerät; mit leerem
                    // Gerätenamen wirft Node und ändert nichts).
                    let geraet = (e.method == "setDevicePolicies").then(|| s(0));
                    let neu = match &geraet {
                        None => a(0),
                        Some(d) if d.is_empty() => pol_json.clone(),
                        Some(d) => {
                            let mut n = if pol_json.is_object() { pol_json.clone() } else { json!({}) };
                            n[d.as_str()] = a(1);
                            n
                        }
                    };
                    let geraete = nur_senke_gewechselt(&pol_json, &neu, &senken);
                    // Betroffen sind nur eingereihte Operationen: eingereicht, noch nicht an der Senke.
                    let an_senke = lock(&senke.0).geschrieben.clone();
                    for (id, ev) in &erwartet {
                        let dev = ev.args.first().and_then(|o| o["device"].as_str()).unwrap_or_default();
                        let Aus::Returns(r) = &ev.outcome else { continue };
                        let node_id = r["opId"].as_str().unwrap_or_default();
                        if ev.method == "submit" && !lauf.fertig.contains_key(id) && geraete.contains(dev) && !an_senke.contains(node_id) {
                            t5_4.insert(node_id.to_string());
                        }
                    }
                    pol_json = neu.clone();
                    // setDevicePolicies über die Tor-Methode (Node `setDevicePolicies`), setPolicies über `set_policies`.
                    let quelle = match &geraet {
                        Some(d) => json!({ d.as_str(): a(1) }),
                        None => neu,
                    };
                    let p = match richtlinien(&quelle, &senken) {
                        Ok(p) => p,
                        Err(g) => return (Urteil::Abweichend(vec![format!("#{} {}: {g}", e.i, e.method)]), zahlen),
                    };
                    erwartet.insert(e.i, e);
                    match geraet {
                        Some(d) => {
                            let punkte: BTreeMap<String, PointPolicy> =
                                p.device_points(&d).into_iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
                            lauf.starte(e.i, async move {
                                match gate.set_device_policies(&d, punkte).await {
                                    Ok(()) => json!({ "$undefined": true }),
                                    Err(_) => wirft(),
                                }
                            });
                        }
                        None => lauf.starte(e.i, async move {
                            gate.set_policies(p).await;
                            json!({ "$undefined": true })
                        }),
                    }
                    None
                }
                "setRelease" => {
                    let r = gate.set_release(&s(0), freigabe(&s(1)).expect("vorab geprüft"));
                    Some(json!({ "changed": r.changed, "generation": r.generation }))
                }
                "leaseEpoch" => Some(json!(gate.lease_epoch(&s(0), &s(1)))),
                "advanceLeaseEpoch" => Some(json!(gate.advance_lease_epoch(&s(0), &s(1)))),
                "releaseGeneration" => Some(json!(gate.release_generation(&s(0)))),
                "releaseState" => Some(json!(gate.release_state(&s(0)).as_str())),
                "pickupVerdict" => Some(gate.pickup_verdict(&s(0)).map_or_else(|_| wirft(), |v| v.node_json())),
                "setReleased" => {
                    gate.set_released(klassen(&a(0)).expect("vorab geprüft"));
                    Some(json!({ "$undefined": true }))
                }
                // Node-Sperrmarke ohne Not-Halt: Rust zäunt beim Eintritt selbst (A13); die Wirkung (`fenced`) zeigt
                // sich an späteren Operationen und wird dort verglichen.
                "fence" => None,
                m => {
                    fehler.push(format!("#{} {m}: keine Abbildung", e.i));
                    None
                }
            };
            if let Some(r) = sofort {
                zahlen.ergebnisse += 1;
                if !same(&node, &r) {
                    fehler.push(format!("#{} {}: Node {node}, Rust {r}", e.i, e.method));
                }
            }
        }
        for (m, e) in marken.iter().filter(|(m, _)| *m == t) {
            let (_, nach) = vor_und_nach_senke(&e.ext);
            if zustand(gate, &senke, &uhr, &nach, &mut lauf, &mut verlauf) {
                p03_1.extend(offen(&erwartet, &lauf));
            }
            senke.marke(*m);
            lauf.ruhig();
        }
        for e in evs.iter().filter(|e| e.end == Some(t)) {
            if erwartet.contains_key(&e.i) && !lauf.fertig.contains_key(&e.i) {
                fehler.push(format!("#{} {} endet in Node an Marke {t}, in Rust noch nicht", e.i, e.method));
            }
        }
    }
    lauf.ruhig();
    let (st_fehler, geschrieben, pruefer_offen) = {
        let s = lock(&senke.0);
        (s.fehler.clone(), s.geschrieben.clone(), s.pruefer.iter().filter(|p| !p.2).map(|p| p.0.clone()).collect::<Vec<_>>())
    };
    let passt = |menge: &BTreeSet<String>, id: &str| menge.iter().any(|x| x == id || x.split('~').next() == Some(id));
    for (_, id, f) in st_fehler {
        if passt(&a10, &id) {
            ausnahmen.insert(A10);
        } else if passt(&t5_4, &id) {
            ausnahmen.insert(T5_4);
        } else {
            fehler.push(f);
        }
    }
    for p in pruefer_offen {
        fehler.push(format!("Node prüft {}/{} (Vorprüfung 7), Rust nicht", p["device"], p["point"]));
    }
    // Ereignisse je opId (ohne Durchgang des Rust-Tors – A10 – und ohne Draht-Ebene – T5-1).
    let mut rust_ev: BTreeMap<String, Vec<J>> = BTreeMap::new();
    for ev in lock(&aus.0).iter() {
        if ev.tick.seq == DURCHGANG_SEQ && ev.tick.loop_ == Loop::Event {
            continue;
        }
        if ev.layer == Layer::Semantic {
            rust_ev.entry(ev.op_id.clone()).or_default().push(serde_json::to_value(ev).expect("json"));
        }
    }
    let mit_ereignis = opts.get("onEvent").is_some();
    let mut node_ids: BTreeSet<String> = BTreeSet::new();
    for (i, e) in &erwartet {
        let Some(rust) = lauf.fertig.get(i) else {
            fehler.push(format!("#{i} {} in Rust nicht fertig", e.method));
            continue;
        };
        let node = match &e.outcome {
            Aus::Returns(r) => node_ergebnis(r),
            Aus::Throws(_) => wirft(),
            Aus::Pending => J::Null,
        };
        zahlen.ergebnisse += 1;
        if e.method != "submit" {
            if !same(&node, rust) {
                fehler.push(format!("#{i} {}: Node {node}, Rust {rust}", e.method));
            }
            continue;
        }
        let op = e.args.first().cloned().unwrap_or(J::Null);
        let id = node["opId"].as_str().unwrap_or_default().to_string();
        node_ids.insert(id.clone());
        let mut stellen: Vec<String> = Vec::new();
        if !same(&node, rust) {
            stellen.push(format!("Ergebnis {}", diff(&node, rust).unwrap_or_default()));
        }
        if mit_ereignis {
            let n_ev: Vec<J> = e
                .ext
                .iter()
                .filter_map(|x| match x {
                    Ext::Callback { label, args, .. } if label == "0.onEvent" => Some(node_ereignis(&args[0])),
                    _ => None,
                })
                .collect();
            let mut r_ev = rust_ev.get(rust["opId"].as_str().unwrap_or_default()).cloned().unwrap_or_default();
            // T5-5: Legacy-Operation, Node ohne Zielart (keine Senke, Richtlinie ohne `targetKind`).
            let ohne_art = op.get("legacy").is_some_and(|l| !l.is_null())
                && pol_json[op["device"].as_str().unwrap_or_default()][op["point"].as_str().unwrap_or_default()]
                    .get("targetKind")
                    .is_none();
            if ohne_art {
                for (r, n) in r_ev.iter_mut().zip(&n_ev) {
                    if n["target"]["kind"].is_null() && !r["target"]["kind"].is_null() {
                        r["target"]["kind"] = J::Null;
                        ausnahmen.insert(T5_5);
                    }
                }
            }
            zahlen.ereignisse += n_ev.len().min(r_ev.len());
            if n_ev.len() != r_ev.len() {
                stellen.push(format!("Ereignisse Node {} / Rust {}", n_ev.len(), r_ev.len()));
            } else if let Some(d) = n_ev.iter().zip(&r_ev).find_map(|(a, b)| diff(a, b)) {
                stellen.push(format!("Ereignis {d}"));
            }
        }
        let node_schreibt = lock(&senke.0).senke.contains_key(&id);
        if node_schreibt != geschrieben.contains(&id) {
            // P03-16: Adresse außerhalb 0…65535 – Node wirft im Transport (Senke aufgerufen), Rust prüft vor der Senke;
            // Ergebnis und Ereignis müssen trotzdem gleich sein (dann ist dies die einzige Stelle).
            if stellen.is_empty() && adr_ops.contains(&id) && node_schreibt {
                ausnahmen.insert(P03_16);
            } else {
                stellen.push(format!("Senke: Node {node_schreibt}, Rust {}", geschrieben.contains(&id)));
            }
        }
        if !stellen.is_empty() {
            let kurz = p03_1.contains(&id) && {
                // P03-1 eng: gleich bis auf `fenced`→`not_halt` (gleicher Ausgang) und `state_flags.not_halt`.
                let mut r = rust.clone();
                if node["detail"] == "fenced" && r["detail"] == "not_halt" && node["outcome"] == r["outcome"] {
                    r["detail"] = node["detail"].clone();
                }
                let n_ev: Vec<J> = e
                    .ext
                    .iter()
                    .filter_map(|x| match x {
                        Ext::Callback { label, args, .. } if label == "0.onEvent" => Some(node_ereignis(&args[0])),
                        _ => None,
                    })
                    .collect();
                let r_ev: Vec<J> = rust_ev
                    .get(rust["opId"].as_str().unwrap_or_default())
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .zip(&n_ev)
                    .map(|(mut x, n)| {
                        x["state_flags"]["not_halt"] = n["state_flags"]["not_halt"].clone();
                        if n["detail"] == "fenced" && x["detail"] == "not_halt" {
                            x["detail"] = n["detail"].clone();
                        }
                        x
                    })
                    .collect();
                same(&node, &r)
                    && (!mit_ereignis || (n_ev.len() == r_ev.len() && n_ev.iter().zip(&r_ev).all(|(a, b)| diff(a, b).is_none())))
                    && node_schreibt == geschrieben.contains(&id)
            };
            if kurz {
                ausnahmen.insert(P03_1);
                continue;
            }
            match zuordnen(&op, &node, rust, &a10, &t5_4, verlauf.aufgehoben) {
                Some(a) => {
                    ausnahmen.insert(a);
                }
                None => fehler.push(format!("#{i} submit {}/{}: {}", op["device"], op["point"], stellen.join("; "))),
            }
        }
    }
    for id in rust_ev.keys().filter(|id| !node_ids.contains(*id)) {
        if mit_ereignis {
            fehler.push(format!("Rust-Ereignis {id} ohne Node-Gegenstück"));
        }
    }
    let urteil = if !fehler.is_empty() {
        Urteil::Abweichend(fehler)
    } else if !ausnahmen.is_empty() {
        Urteil::Zugelassen(ausnahmen)
    } else {
        Urteil::Gleich
    };
    (urteil, zahlen)
}

// --- Tests ---------------------------------------------------------------------------------------------------------------

fn sitzungen() -> Vec<Vector> {
    load_fn(MODUL, "createGate").expect("Vektoren")
}

#[derive(Default, Debug)]
struct Bilanz {
    gleich: usize,
    zugelassen: BTreeMap<&'static str, usize>,
    zugelassen_sitzungen: usize,
    /// Zugelassene Sitzungen (zur Nachprüfung im Bericht).
    zugelassen_liste: Vec<(String, BTreeSet<&'static str>)>,
    abweichend: Vec<(String, Vec<String>)>,
    unrein: usize,
    /// Verglichene Ergebnisse/Ereignisse: in Sitzungen ohne und mit Legacy-Pfaden (seit dem `dvhub-gate`-Nachzug voll abgespielt).
    voll: Zahlen,
    teil: Zahlen,
    teil_sitzungen: usize,
}

fn bilanz() -> Bilanz {
    let mut b = Bilanz::default();
    for v in sitzungen() {
        let (u, z) = abspielen_mit_zahlen(&v);
        let legacy = ist_legacy(v.events.as_deref().unwrap_or(&[]));
        let ziel = if legacy { &mut b.teil } else { &mut b.voll };
        ziel.ergebnisse += z.ergebnisse;
        ziel.ereignisse += z.ereignisse;
        if legacy && z.ergebnisse > 0 {
            b.teil_sitzungen += 1;
        }
        match u {
            Urteil::Gleich => b.gleich += 1,
            Urteil::Zugelassen(g) => {
                b.zugelassen_sitzungen += 1;
                for x in &g {
                    *b.zugelassen.entry(x).or_default() += 1;
                }
                b.zugelassen_liste.push((v.src.clone(), g));
            }
            Urteil::Abweichend(f) => b.abweichend.push((v.src.clone(), f)),
            Urteil::Unrein => b.unrein += 1,
        }
    }
    b
}

#[test]
fn kreuztest_rust_tor_gegen_node_tor() {
    let b = bilanz();
    eprintln!(
        "Kreuztest Tor: {} gleich, {} zugelassen {:?}, {} abweichend, {} unrein",
        b.gleich,
        b.zugelassen_sitzungen,
        b.zugelassen,
        b.abweichend.len(),
        b.unrein
    );
    eprintln!(
        "  verglichen: ohne Legacy {} Ergebnisse + {} Ereignisse; mit Legacy in {} Sitzungen {} Ergebnisse + {} Ereignisse",
        b.voll.ergebnisse, b.voll.ereignisse, b.teil_sitzungen, b.teil.ergebnisse, b.teil.ereignisse
    );
    for (src, g) in &b.zugelassen_liste {
        eprintln!("  ~ {src}: {g:?}");
    }
    for (src, f) in &b.abweichend {
        eprintln!("  ✗ {src}");
        for x in f.iter().take(6) {
            eprintln!("      {x}");
        }
    }
    assert!(b.abweichend.is_empty(), "{} Sitzungen weichen ab (siehe oben)", b.abweichend.len());
    // Stand der Vektoren @ 84694cce (testdata/vectors/PIN.txt, Neuzug 08.12.2026 mit aufgezeichnetem
    // `performance.now`, `max: 300`): 309 createGate-Sitzungen, davon nur noch 9 unrein (vorher 50, fast alle
    // „mocked:performance.now“). Damit sind gate-dv-parity, gate-control-target-parity, gate-golden-*, gate-legacy-*
    // rein und laufen voll durchs Rust-Tor; 0 Abweichungen. Tor-Zweig 08.12.: `mqttWrite` (10 Sitzungen,
    // vorher P03-14) läuft jetzt gleich durchs Rust-Tor; die Adresse 70000 (gate-control-target-parity) kommt als Absicht
    // am Tor an, gleicher Ausgang und Text, nur ruft Rust die Senke nicht (P03-16).
    // A16/A17 14 statt 16: Folge des Neuzugs (andere Sitzungsauswahl); die zwei fehlenden nicht einzeln gesichtet.
    assert_eq!((b.gleich, b.zugelassen_sitzungen, b.unrein), (275, 25, 9), "Sitzungen gleich/zugelassen/unrein");
    let soll: BTreeMap<&str, usize> = [
        (A10, 2),
        (A12, 1),
        (A16_GETYPT, 14),
        (A17_EINSEITIG, 1),
        (P03_1, 1),
        (P03_12, 1),
        (P03_16, 1),
        (T5_2, 1),
        (T5_4, 1),
        (T5_5, 2), // P03-15
    ]
    .into_iter()
    .collect();
    assert_eq!(b.zugelassen, soll, "Gründe der zugelassenen Sitzungen");
    assert_eq!((b.voll.ergebnisse, b.voll.ereignisse), (702, 126), "ohne Legacy verglichen: Ergebnisse, Ereignisse");
    // `dvhub-gate`-Nachzug Legacy (08.12.2026): Sitzungen mit Legacy-Pfaden laufen voll durch das Rust-Tor (vorher A16,
    // Teilvergleich ohne Operationen).
    assert_eq!(
        (b.teil_sitzungen, b.teil.ergebnisse, b.teil.ereignisse),
        (207, 2874, 677),
        "mit Legacy verglichen: Sitzungen, Ergebnisse, Ereignisse"
    );
}

/// Eine Sitzung mit einer Änderung an der Aufzeichnung abspielen.
fn mit_aenderung(src_teil: &str, nr: usize, f: impl Fn(&mut J)) -> Urteil {
    let text = read_module_file(MODUL).expect("Datei");
    let mut treffer = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<J>(l).expect("json"))
        .filter(|j| j["fn"] == "createGate" && j["src"].as_str().is_some_and(|s| s.contains(src_teil)));
    let mut j = treffer.nth(nr).expect("Sitzung");
    f(&mut j);
    abspielen(&Vector::parse(&j.to_string()).expect("Vektor"))
}

fn submit_mit_write(j: &J) -> usize {
    j["events"].as_array().expect("events").iter().position(|e| e["m"] == "submit" && e["result"]["outcome"] == "ok").expect("submit ok")
}

#[test]
fn gegenprobe_verfaelschte_sitzung_wird_rot() {
    // Die unverfälschte Sitzung ist gleich (sonst taugt sie nicht als Gegenprobe).
    let finde = || {
        let text = read_module_file(MODUL).expect("Datei");
        let lines: Vec<J> = text.lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).expect("json")).collect();
        let gs: Vec<&J> = lines.iter().filter(|j| j["fn"] == "createGate" && j["src"] == "test/gate-halt.test.js").collect();
        (0..gs.len())
            .find(|&n| {
                let has_ok =
                    gs[n]["events"].as_array().is_some_and(|a| a.iter().any(|e| e["m"] == "submit" && e["result"]["outcome"] == "ok"));
                has_ok && abspielen(&Vector::parse(&gs[n].to_string()).expect("v")) == Urteil::Gleich
            })
            .expect("gleiche Sitzung mit Write in gate-halt")
    };
    let nr = finde();
    let rot = |name: &str, f: &dyn Fn(&mut J)| {
        let u = mit_aenderung("gate-halt.test.js", nr, f);
        assert!(matches!(u, Urteil::Abweichend(_)), "{name}: verfälscht, aber {u:?}");
    };
    rot("Ergebnis-Ausgang", &|j| {
        let k = submit_mit_write(j);
        j["events"][k]["result"]["outcome"] = json!("error");
    });
    rot("Ergebnis-opId", &|j| {
        let k = submit_mit_write(j);
        j["events"][k]["result"]["opId"] = json!("eval-7-x-y-0");
    });
    rot("Ereignis-Feld", &|j| {
        let k = submit_mit_write(j);
        for x in j["events"][k]["ext"].as_array_mut().expect("ext") {
            if x["cb"] == "0.onEvent" {
                x["args"][0]["lease"]["epoch"] = json!(42);
            }
        }
    });
    rot("Senken-Antwort", &|j| {
        let k = submit_mit_write(j);
        for x in j["events"][k]["ext"].as_array_mut().expect("ext") {
            if x["cb"].as_str().is_some_and(|c| c.ends_with(".write")) {
                x.as_object_mut().expect("obj").remove("result");
                x["throws"] = json!({ "$error": { "message": "modbus exception 2", "name": "Error" } });
            }
        }
    });
    rot("Uhr", &|j| {
        // Jede Uhr-Lesung des Aufrufs: die erste (Zulassung) ist ohne Frist unsichtbar, die Zeit des Ereignisses
        // stammt aus der letzten (seit 84694cce wirken die Lesungen nach einer synchronen Senke).
        let k = submit_mit_write(j);
        for x in j["events"][k]["ext"].as_array_mut().expect("ext") {
            if x["cb"] == "0.now" {
                x["result"] = json!(1_700_000_000_001i64);
            }
        }
    });
    rot("Not-Halt-Lesung", &|j| {
        let k = submit_mit_write(j);
        for x in j["events"][k]["ext"].as_array_mut().expect("ext") {
            if x["cb"] == "0.isHalted" {
                x["result"] = json!(true);
            }
        }
    });
}

/// Erste Sitzung aus `src`, deren Urteil `pruefe` erfüllt – als JSON.
fn sitzung_mit(src: &str, pruefe: impl Fn(&Urteil) -> bool) -> J {
    let text = read_module_file(MODUL).expect("Datei");
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<J>(l).expect("json"))
        .filter(|j| j["fn"] == "createGate" && j["src"] == src)
        .find(|j| pruefe(&abspielen(&Vector::parse(&j.to_string()).expect("v"))))
        .unwrap_or_else(|| panic!("keine passende Sitzung in {src}"))
}

fn verfaelscht(mut j: J, f: impl Fn(&mut J)) -> Urteil {
    f(&mut j);
    abspielen(&Vector::parse(&j.to_string()).expect("Vektor"))
}

fn nur(g: &'static str) -> impl Fn(&Urteil) -> bool {
    move |u| matches!(u, Urteil::Zugelassen(x) if x.len() == 1 && x.contains(g))
}

#[test]
fn gegenprobe_ausnahmen_bleiben_eng_und_teilvergleich_wird_rot() {
    // A10 (gate-halt, Durchgang im Tor): das erste Ergebnis liegt vor jedem Durchgang – verfälscht muss es rot werden.
    let a10 = sitzung_mit("test/gate-halt.test.js", nur(A10));
    let u = verfaelscht(a10, |j| {
        let k = j["events"].as_array().expect("e").iter().position(|e| e["m"] == "submit").expect("submit");
        j["events"][k]["result"]["detail"] = json!("expired");
    });
    assert!(matches!(u, Urteil::Abweichend(_)), "A10-Sitzung schluckt fremde Abweichung: {u:?}");
    // T5-4 (gate-epoch, Senkenwechsel): der erste Write war vor dem Wechsel fertig – verfälscht muss er rot werden.
    let t54 = sitzung_mit("test/gate-epoch.test.js", nur(T5_4));
    let u = verfaelscht(t54.clone(), |j| {
        let k = j["events"].as_array().expect("e").iter().position(|e| e["m"] == "submit").expect("submit");
        j["events"][k]["result"]["delivery"] = json!("unknown");
    });
    assert!(matches!(u, Urteil::Abweichend(_)), "T5-4-Sitzung schluckt fremde Abweichung: {u:?}");
    // …und ohne den Senkenwechsel ist dieselbe Sitzung eine echte Abweichung (die Ausnahme greift nur dort).
    let u = verfaelscht(t54, |j| {
        let k = j["events"].as_array().expect("e").iter().position(|e| e["m"] == "setPolicies").expect("setPolicies");
        let alt = j["args"][0]["policies"].clone();
        j["events"][k]["args"][0] = alt;
    });
    assert!(matches!(u, Urteil::Abweichend(_)), "ohne Senkenwechsel kein T5-4: {u:?}");
    // Legacy-Teilvergleich: eine verfälschte Epoche in einer Legacy-Sitzung wird rot. Seit 84694cce sind die Sitzungen
    // aus gate-dv-parity unrein („mocked:performance.now“, Hook) – dieselbe Probe an einer Sungrow-Legacy-Sitzung.
    let leg = sitzung_mit("test/gate-sungrow-parity.test.js", |u| *u == Urteil::Gleich);
    let u = verfaelscht(leg, |j| {
        let k = j["events"].as_array().expect("e").iter().position(|e| e["m"] == "setRelease").expect("setRelease");
        j["events"][k]["result"]["generation"] = json!(7);
    });
    assert!(matches!(u, Urteil::Abweichend(_)), "Legacy-Teilvergleich: {u:?}");
}

#[test]
fn gegenprobe_a10_endet_mit_dem_aufheben_und_fehlermeldung_zaehlt() {
    // Review 0983fa8 P2: In der A10-Sitzung schreibt der Rust-Durchgang beim zweiten Not-Halt; ein Write an denselben
    // Punkt nach dem Aufheben ist kein A10 mehr. Angehängt: der Befehl aus derselben Sitzung (ohne Not-Halt) noch
    // einmal, mit der opId, die beide Tore vergeben würden – unverfälscht gleich, mit verfälschter Zustellung rot.
    let a10 = sitzung_mit("test/gate-halt.test.js", nur(A10));
    let anhaengen = |verfaelschen: bool| {
        verfaelscht(a10.clone(), |j| {
            let evs = j["events"].as_array_mut().expect("events");
            let befehl = evs.iter().rev().find(|e| e["m"] == "submit" && e["args"][0]["action"] == "command").cloned().expect("Befehl");
            let alt = befehl["result"]["opId"].as_str().expect("opId").to_string();
            let n = evs
                .iter()
                .filter(|e| {
                    e["m"] == "submit"
                        && e["result"]["opId"].as_str().is_some_and(|x| x.starts_with(alt.split('~').next().unwrap_or_default()))
                })
                .count();
            let neu_id = format!("{}~{}", alt.split('~').next().unwrap_or_default(), n + 1);
            let mut neu: J =
                serde_json::from_str(&befehl.to_string().replace(&format!("\"{alt}\""), &format!("\"{neu_id}\""))).expect("json");
            let marke = evs.iter().flat_map(|e| [e["start"].as_u64(), e["end"].as_u64()]).flatten().max().unwrap_or(0);
            let i = evs.iter().filter_map(|e| e["i"].as_u64()).max().unwrap_or(0);
            neu["i"] = json!(i + 1);
            neu["start"] = json!(marke + 1);
            neu["end"] = json!(marke + 2);
            neu["yield"] = json!(true);
            if verfaelschen {
                neu["result"]["delivery"] = json!("unknown");
            }
            evs.push(neu);
        })
    };
    assert_eq!(anhaengen(false), Urteil::Zugelassen([A10].into()), "angehängter Befehl unverfälscht gleich");
    let u = anhaengen(true);
    assert!(matches!(u, Urteil::Abweichend(_)), "nach dem Aufheben kein A10 mehr: {u:?}");
    // Review 0983fa8 P3: die Meldung der Senke im Ergebnis wird verglichen.
    let node = node_ergebnis(&json!({ "opId": "x", "error": { "$error": { "message": "modbus exception 2", "name": "Error" } } }));
    let rust = json!({ "opId": "x", "error": { "$error": { "message": "modbus exception 3" } } });
    assert!(!same(&node, &rust), "andere Meldung muss auffallen");
    assert!(same(&node, &json!({ "opId": "x", "error": { "$error": { "message": "modbus exception 2" } } })));
}

/// Synthetische Sitzung (Review 6f2ed31 P3): Not-Halt, während ein Write unterwegs ist – der Durchgang wartet auf die
/// Sperre –, dann sofort Aufheben (wartet auf den Durchgang). Danach ein Befehl an den Punkt, den der Durchgang
/// schrieb: kein A10 mehr. `delivery` des letzten Befehls bei `falsch` verfälscht.
fn halt_waehrend_write(falsch: bool) -> Urteil {
    let wire = |id: &str| {
        json!({ "opId": id, "device": "sungrow-master", "point": "emsCmd", "value": 170, "kind": "write",
                                  "action": "command", "step": 0, "lease": { "resource": "batteryControl", "epoch": 1 }, "remainingMs": null })
    };
    let op = json!({ "device": "sungrow-master", "point": "emsCmd", "value": 170, "source": "rule:test", "kind": "write",
                     "action": "command", "lease": { "resource": "batteryControl", "epoch": 1 },
                     "constraints": { "set": {}, "caps": {}, "enforcedBy": [] }, "validUntilMs": null,
                     "tick": { "loop": "eval", "seq": 7 }, "step": 0 });
    let ok = |id: &str, delivery: &str| {
        json!({ "opId": id, "outcome": "ok", "delivery": delivery, "trust": "contract",
                                                "delivered": delivery == "acked", "pickup": false, "possiblyEffective": true, "result": {} })
    };
    let lesen = |halt: bool| {
        vec![json!({ "cb": "0.isHalted", "args": [], "result": halt }), json!({ "cb": "0.isReadOnly", "args": [], "result": false })]
    };
    let mut ext_a = lesen(false);
    ext_a.push(json!({ "cb": "0.now", "args": [], "result": 1_700_000_000_000i64 }));
    ext_a.push(
        json!({ "cb": "0.sinks.inv.write", "args": [wire("eval-7-sungrow-master-emsCmd-0"), { "isCurrent": { "$fn": "isCurrent" } }],
                       "result": { "$promise": { "resolved": {} } }, "settled": 6 }),
    );
    let mut ext_c = lesen(false);
    ext_c.push(json!({ "cb": "0.now", "args": [], "result": 1_700_000_000_000i64 }));
    ext_c.push(
        json!({ "cb": "0.sinks.inv.write", "args": [wire("eval-7-sungrow-master-emsCmd-0~2"), { "isCurrent": { "$fn": "isCurrent" } }],
                       "result": {} }),
    );
    let v = json!({
        "v": 1, "modul": MODUL, "fn": "createGate", "src": "synthetisch", "result": {},
        "args": [{
            "isHalted": { "$cb": "0.isHalted" }, "isReadOnly": { "$cb": "0.isReadOnly" }, "now": { "$cb": "0.now" },
            "released": ["battery_grid"], "sinks": { "inv": { "kind": "modbus", "write": { "$cb": "0.sinks.inv.write" } } },
            "policies": { "sungrow-master": { "emsCmd": { "class": "battery_grid", "neutral": { "kind": "sequence", "use": "release" },
                                                          "neutralValues": [204], "resource": "batteryControl", "sink": "inv" } } }
        }],
        "events": [
            { "i": 1, "m": "setRelease", "args": ["sungrow-master", "open"], "result": { "changed": true, "generation": 1 }, "start": 1 },
            { "i": 2, "m": "leaseEpoch", "args": ["sungrow-master", "batteryControl"], "result": 1, "start": 2 },
            { "i": 3, "m": "submit", "args": [op], "result": ok("eval-7-sungrow-master-emsCmd-0", "acked"), "async": true, "start": 3, "end": 7, "ext": ext_a },
            { "i": 4, "m": "releaseState", "args": ["sungrow-master"], "result": "open", "start": 4, "ext": lesen(true) },
            { "i": 5, "m": "releaseState", "args": ["sungrow-master"], "result": "open", "start": 5, "ext": lesen(false) },
            { "i": 6, "m": "submit", "args": [op], "result": ok("eval-7-sungrow-master-emsCmd-0~2", if falsch { "unknown" } else { "acked" }),
              "async": true, "start": 8, "end": 9, "yield": true, "ext": ext_c }
        ]
    });
    abspielen(&Vector::parse(&v.to_string()).expect("Vektor"))
}

#[test]
fn gegenprobe_a10_endet_erst_nach_dem_aufheben() {
    // Unverfälscht gleich (der Durchgang schreibt nur in Rust, sein Write hat eine eigene opId).
    assert_eq!(halt_waehrend_write(false), Urteil::Gleich);
    let u = halt_waehrend_write(true);
    assert!(matches!(u, Urteil::Abweichend(_)), "Durchgang lief noch beim Aufheben – danach kein A10: {u:?}");
}

#[test]
fn gegenprobe_ablehnung_zaehlt_wie_ein_ergebnis() {
    // P1-T5b: `setDevicePolicies('', {})` – Node wirft, Rust lehnt ab: gleich. Wirft Node bei einem gültigen Gerät
    // (verfälscht), oder wirft Node nicht, wo Rust ablehnt (verfälscht), ist es eine Abweichung.
    let s = sitzung_mit("test/gate-legacy-run.test.js", |u| !matches!(u, Urteil::Abweichend(_) | Urteil::Unrein));
    let mit_leerem = |j: &J| {
        j["events"]
            .as_array()
            .expect("e")
            .iter()
            .position(|e| e["m"] == "setDevicePolicies" && e["args"][0] == "" && e.get("throws").is_some())
    };
    let s = if mit_leerem(&s).is_some() {
        s
    } else {
        let text = read_module_file(MODUL).expect("Datei");
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<J>(l).expect("json"))
            .find(|j| j["fn"] == "createGate" && mit_leerem(j).is_some())
            .expect("Sitzung mit setDevicePolicies('')")
    };
    let k = mit_leerem(&s).expect("Ereignis");
    assert!(!matches!(abspielen(&Vector::parse(&s.to_string()).expect("v")), Urteil::Abweichend(_)), "unverfälscht nicht abweichend");
    let u = verfaelscht(s.clone(), |j| {
        let e = j["events"][k].as_object_mut().expect("obj");
        e.remove("throws");
        e.insert("result".into(), json!({ "$undefined": true }));
    });
    assert!(matches!(u, Urteil::Abweichend(_)), "Node nimmt an, Rust lehnt ab: {u:?}");
    let u = verfaelscht(s, |j| {
        j["events"][k]["args"][0] = json!("sungrow-master");
        j["events"][k]["args"][1] = json!({});
    });
    assert!(matches!(u, Urteil::Abweichend(_)), "Node wirft, Rust nimmt an: {u:?}");
}

#[test]
fn gegenprobe_p03_1_bleibt_eng() {
    // P03-1 (Not-Halt kurz an und wieder aus, während ein Write hängt): unverfälscht zugelassen; jede andere
    // Abweichung an denselben Operationen bleibt rot.
    let s = sitzung_mit("test/gate-halt.test.js", nur(P03_1));
    let gesperrt = |j: &J| {
        j["events"].as_array().expect("e").iter().position(|e| e["m"] == "submit" && e["result"]["detail"] == "fenced").expect("fenced")
    };
    let k = gesperrt(&s);
    for (name, f) in [
        ("Ausgang", Box::new(move |j: &mut J| j["events"][k]["result"]["outcome"] = json!("blocked_gate")) as Box<dyn Fn(&mut J)>),
        ("Grund", Box::new(move |j: &mut J| j["events"][k]["result"]["detail"] = json!("expired"))),
        (
            "Ereignis-Feld",
            Box::new(move |j: &mut J| {
                for x in j["events"][k]["ext"].as_array_mut().expect("ext") {
                    if x["cb"] == "0.onEvent" {
                        x["args"][0]["point"] = json!("emsX");
                    }
                }
            }),
        ),
    ] {
        let u = verfaelscht(s.clone(), f);
        assert!(matches!(u, Urteil::Abweichend(_)), "P03-1 schluckt {name}: {u:?}");
    }
}

#[test]
fn gegenprobe_lesung_nach_synchroner_senke_zaehlt() {
    // 84694cce, gate-epoch „Sperrmarke für alle Senken“: die Senke antwortet synchron, danach liest das Tor den
    // Not-Halt (an) für das Ereignis. Unverfälscht gleich; behauptet Node für das Ereignis „kein Not-Halt“, ist es rot.
    let s = sitzung_mit("test/gate-epoch.test.js", |u| *u == Urteil::Gleich);
    let s = if s["events"].as_array().is_some_and(|a| a.iter().any(|e| e["m"] == "advanceLeaseEpoch")) {
        s
    } else {
        let text = read_module_file(MODUL).expect("Datei");
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<J>(l).expect("json"))
            .find(|j| {
                j["src"] == "test/gate-epoch.test.js"
                    && j["events"].as_array().is_some_and(|a| a.iter().any(|e| e["m"] == "advanceLeaseEpoch"))
                    && j["events"].as_array().is_some_and(|a| {
                        a.iter().any(|e| {
                            e["ext"].as_array().is_some_and(|x| {
                                x.iter().any(|c| c["cb"] == "0.onEvent" && c["args"][0]["state_flags"]["not_halt"] == true)
                            })
                        })
                    })
            })
            .expect("Sitzung Sperrmarke")
    };
    assert_eq!(abspielen(&Vector::parse(&s.to_string()).expect("v")), Urteil::Gleich, "unverfälscht gleich");
    let u = verfaelscht(s, |j| {
        for e in j["events"].as_array_mut().expect("e") {
            for x in e.get_mut("ext").and_then(J::as_array_mut).into_iter().flatten() {
                if x["cb"] == "0.onEvent" && x["args"][0]["state_flags"]["not_halt"] == true {
                    x["args"][0]["state_flags"]["not_halt"] = json!(false);
                }
            }
        }
    });
    assert!(matches!(u, Urteil::Abweichend(_)), "Not-Halt-Lesung nach der Senke wird nicht verglichen: {u:?}");
}

#[test]
fn gegenprobe_undefined_ist_kein_wert() {
    // `confirmedBy: undefined` = fehlt → `force_release_unconfirmed` wie Node. Mit einem echten Text bestätigt.
    let text = read_module_file(MODUL).expect("Datei");
    let s = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<J>(l).expect("json"))
        .find(|j| j["fn"] == "createGate" && j.to_string().contains(r#""confirmedBy":{"$undefined":true}"#))
        .expect("Sitzung mit confirmedBy undefined");
    assert_eq!(abspielen(&Vector::parse(&s.to_string()).expect("v")), Urteil::Gleich, "unverfälscht gleich");
    let u = verfaelscht(s, |j| {
        for e in j["events"].as_array_mut().expect("e") {
            if e["args"][0]["confirmedBy"] == json!({ "$undefined": true }) {
                e["args"][0]["confirmedBy"] = json!("christin");
            }
        }
    });
    assert!(matches!(u, Urteil::Abweichend(_)), "bestätigt statt fehlend muss auffallen: {u:?}");
}

#[test]
fn gegenprobe_legacy_wird_rot() {
    // `dvhub-gate`-Nachzug Legacy: eine gleiche Sitzung mit Lauf-Zulassung und Legacy-Write; jede Verfälschung an Zulassung,
    // Ergebnis, Ereignis oder Senken-Antwort muss rot werden.
    let hat = |j: &J, m: &str| j["events"].as_array().is_some_and(|a| a.iter().any(|e| e["m"] == m));
    let text = read_module_file(MODUL).expect("Datei");
    let s = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<J>(l).expect("json"))
        .filter(|j| j["fn"] == "createGate" && hat(j, "admitLegacyRun"))
        .find(|j| {
            j["events"].as_array().is_some_and(|a| {
                a.iter().any(|e| e["m"] == "submit" && e["args"][1]["run"].get("$ref").is_some() && e["result"]["outcome"] == "ok")
            }) && abspielen(&Vector::parse(&j.to_string()).expect("v")) == Urteil::Gleich
        })
        .expect("gleiche Sitzung mit Zulassung und Legacy-Write");
    let lauf_write = |j: &J| {
        j["events"]
            .as_array()
            .expect("e")
            .iter()
            .position(|e| e["m"] == "submit" && e["args"][1]["run"].get("$ref").is_some() && e["result"]["outcome"] == "ok")
            .expect("Write")
    };
    let rot = |name: &str, f: &dyn Fn(&mut J)| {
        let u = verfaelscht(s.clone(), f);
        assert!(matches!(u, Urteil::Abweichend(_)), "{name}: verfälscht, aber {u:?}");
    };
    rot("Zulassung halted", &|j| {
        let k = j["events"].as_array().expect("e").iter().position(|e| e["m"] == "admitLegacyRun").expect("Zulassung");
        let h = j["events"][k]["result"]["halted"] == true;
        j["events"][k]["result"]["halted"] = json!(!h);
    });
    rot("Ergebnis-Ausgang", &|j| {
        let k = lauf_write(j);
        j["events"][k]["result"]["outcome"] = json!("blocked_nothalt");
    });
    rot("Vertrauensklasse", &|j| {
        let k = lauf_write(j);
        j["events"][k]["result"]["trust"] = json!("contract");
    });
    rot("Senken-Antwort", &|j| {
        let k = lauf_write(j);
        for x in j["events"][k]["ext"].as_array_mut().expect("ext") {
            if x["cb"].as_str().is_some_and(|c| c.contains(".legacy.")) {
                x.as_object_mut().expect("obj").remove("result");
                x.as_object_mut().expect("obj").remove("settled");
                x["throws"] = json!({ "$error": { "message": "modbus exception 2", "name": "Error" } });
            }
        }
    });
    // Zulassung im Not-Halt mit Regel (`inHalt`): ohne sie sperrte das Tor den Write – der Lauf muss zählen.
    let ziel = |e: &J, zul: &[u64]| {
        e["m"] == "submit"
            && e["result"]["outcome"] == "ok"
            && !matches!(e["args"][0]["action"].as_str(), Some("haltNeutralize" | "manualForceRelease"))
            && e["args"][1]["run"]["$ref"].as_u64().is_some_and(|r| zul.contains(&r))
    };
    let im_halt = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<J>(l).expect("json"))
        .filter(|j| j["fn"] == "createGate")
        .find(|j| {
            let a = j["events"].as_array().cloned().unwrap_or_default();
            let zul: Vec<u64> = a
                .iter()
                .filter(|e| e["m"] == "admitLegacyRun" && e["result"]["halted"] == true && e["result"]["inHalt"].is_string())
                .filter_map(|e| e["i"].as_u64())
                .collect();
            a.iter().any(|e| ziel(e, &zul)) && abspielen(&Vector::parse(&j.to_string()).expect("v")) == Urteil::Gleich
        })
        .expect("gleiche Sitzung mit Zulassung im Not-Halt");
    let u = verfaelscht(im_halt, |j| {
        let a = j["events"].as_array().expect("e");
        let zul: Vec<u64> = a
            .iter()
            .filter(|e| e["m"] == "admitLegacyRun" && e["result"]["halted"] == true && e["result"]["inHalt"].is_string())
            .filter_map(|e| e["i"].as_u64())
            .collect();
        let k = a.iter().position(|e| ziel(e, &zul)).expect("Write");
        j["events"][k]["args"][1] = json!({});
    });
    assert!(matches!(u, Urteil::Abweichend(_)), "Lauf übergangen: verfälscht, aber {u:?}");
}
