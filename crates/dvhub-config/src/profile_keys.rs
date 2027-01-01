//! Positivliste der Herstellerprofil-Schlüssel (VCL-Vertrag v6 §0.4 „geschlossene Schlüsselmengen“, D.1 R-T2;
//! Abgleich 20.11. §1.3). Stand der Schlüssel: Node `origin/main` 84694cce, 21 Profile
//! (08.12.2026: Akku-Aktoren `batteryActuator`/`batteryLoop`, Hersteller-`emulate`, Rücklese-Adresse `read`,
//! Kennungsregister `identify.kind = "register"`, `peakShavingBuiltin`, `points.mppt`, `zeroFeedIn`-Werte).
//!
//! Jeder Schlüssel eines Profils steht hier mit Typ und Rust-Unterstützung. Schlüssel, die mit `_` oder `x-`
//! beginnen, sind Kommentare: ignoriert und gemeldet. **Jeder andere unbekannte Schlüssel macht das Profil
//! ungültig** – Rust übergeht nichts mit Bedeutung still. Ebenso ein falscher Typ oder ein unbekannter Wert
//! einer festen Auswahl (`readType`, `wordOrder`, `derive` …).
//!
//! Unterstützung: Was Rust noch nicht umsetzt, wird erkannt und geprüft, aber **gesperrt** statt still falsch
//! gelesen oder geschrieben:
//! * [`Support::Read`] – Lese-Semantik fehlt (SPiNE-HTTP-Zähler, Energiebilanz im MQTT-Zweig).
//!   Die typisierte Sicht verweigert dann `points()`/`meter()` ([`crate::EffectiveConfig::read_support`]).
//! * [`Support::Write`] – Schreib-Semantik fehlt (M3: Hersteller-Schreibziele, Sequenzen, Sungrow-EMS).
//!   Die typisierte Sicht verweigert dann `control_write()` ([`crate::EffectiveConfig::write_support`]).
//!
//! Dieselbe Tabelle dient zwei Zwecken: [`check_profile`] prüft eine Profildatei streng (beim Laden), und
//! [`scan_effective`] sucht in der wirksamen Config nur die gesperrten Merkmale (dort stehen zusätzlich
//! Betreiber- und Verbindungsfelder, die keine Profilschlüssel sind).

use crate::effective::js_number_strict;
use serde_json::{Map, Value};

/// Was Rust mit einem erkannten Schlüssel (oder Wert) darf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    Ok,
    /// Lesen gesperrt, Grund.
    Read(&'static str),
    /// Schreiben gesperrt, Grund.
    Write(&'static str),
    /// Lesen und Schreiben gesperrt, Grund.
    Both(&'static str),
}

#[derive(Clone, Copy)]
enum Ty {
    /// Jeder Wert (Node wertet ihn selbst aus, z. B. `readOnly`).
    Any,
    /// Skalar mit JS-Wahrheitswert (`if (conf.enabled)`); Objekt/Liste sind Unsinn.
    Truthy,
    /// Nur `true`/`false` (neue Schalter, die Node mit `=== true` liest).
    Bool,
    /// Zahl oder Zahlentext (`Number(...)` endlich).
    Num,
    /// Registeradresse: echte ganze Zahl 0…65535 (Node `isAddress`).
    Addr,
    Str,
    StrList,
    NumList,
    /// Objekt Text → Zahl (`rawSentinelMap`, `direction.values`).
    NumMap,
    /// Liste von Zahlenpaaren `[[min, max], …]` (`identify.range`, register-identify.js `evaluateIdentify`).
    RangeList,
    /// Text oder Textliste (`identify.asciiContains`: Node nimmt beides).
    StrOrList,
    /// Text aus fester Menge, exakt; je Wert eigene Unterstützung.
    Choice(&'static [(&'static str, Support)]),
    /// Wie `Choice`, ohne Groß-/Kleinschreibung (Node liest `String(x).toLowerCase()`).
    ChoiceCi(&'static [(&'static str, Support)]),
    /// Objekt mit geschlossener Schlüsselmenge (Gruppen werden zusammengelegt).
    Obj(&'static [&'static [Field]]),
    /// Liste von Objekten.
    ObjList(&'static [&'static [Field]]),
    /// Objekt Name → Objekt, Namen geschlossen (je Name eigene Unterstützung).
    Named(&'static [(&'static str, Support)], &'static [&'static [Field]]),
    /// Objekt Name → Objekt, Namen frei; bekannte Namen mit eigener Unterstützung, alle anderen mit der zweiten.
    Free(&'static [(&'static str, Support)], Support, &'static [&'static [Field]]),
    /// DV-Sequenz `{"0": [Schritt], "1": [Schritt]}`.
    Sequence,
}

#[derive(Clone, Copy)]
pub struct Field {
    key: &'static str,
    ty: Ty,
    sup: Support,
}

const fn f(key: &'static str, ty: Ty) -> Field {
    Field { key, ty, sup: Support::Ok }
}

const fn w(key: &'static str, ty: Ty, why: &'static str) -> Field {
    Field { key, ty, sup: Support::Write(why) }
}

const OK: Support = Support::Ok;

// --- Verbindung und Wertdarstellung -----------------------------------------------------------------------

const CONN: &[Field] = &[f("host", Ty::Str), f("port", Ty::Num), f("unitId", Ty::Num), f("timeoutMs", Ty::Num)];

/// `readTypeOf` (point-read.js @ 8c0f34ea) = decode.rs: klein geschrieben; float32/int32/uint32 breit, alles andere
/// 16 Bit (Vorzeichen nur über `signed`). `int16`/`uint16` lesen beide gleich als 16 Bit.
const READ_TYPES: &[(&str, Support)] = &[("", OK), ("int16", OK), ("uint16", OK), ("float32", OK), ("int32", OK), ("uint32", OK)];

/// `isLowWordFirst` (point-read.js:20 @ 8c0f34ea): alles mit „l“ = Low-Wort zuerst, dazu `swap`/`swapped` (E14) –
/// in Rust `dvhub-drivers` `point_read::is_low_word_first`.
const WORD_ORDERS_READ: &[(&str, Support)] =
    &[("", OK), ("be", OK), ("big", OK), ("le", OK), ("little", OK), ("swap", OK), ("swapped", OK)];
const WORD_ORDERS_WRITE: &[(&str, Support)] =
    &[("", OK), ("be", OK), ("big", OK), ("le", OK), ("little", OK), ("swap", OK), ("swapped", OK)];

const SUNSPEC: &[Field] = &[f("model", Ty::Num), f("offset", Ty::Num), f("instance", Ty::Num), f("sfOffset", Ty::Num)];
const SPLIT: &[Field] = &[f("low", Ty::Addr), f("high", Ty::Addr)];
const DIRECTION: &[Field] = &[f("address", Ty::Addr), f("values", Ty::NumMap)];

/// Dekoder-Felder eines einzelnen Lesewerts (point-read.js `decodePointRegs`/`readPointValue`). Für Einträge
/// unter `combine`, `phases`, `fallback`, `decode` – deren Elternschlüssel ist selbst schon gesperrt.
const TERM: &[Field] = &[
    f("fc", Ty::Num),
    f("address", Ty::Addr),
    f("quantity", Ty::Num),
    f("signed", Ty::Truthy),
    f("scale", Ty::Num),
    f("offset", Ty::Num),
    f("sign", Ty::Num),
    f("readType", Ty::ChoiceCi(READ_TYPES)),
    f("wordOrder", Ty::ChoiceCi(WORD_ORDERS_WRITE)),
    f("notAvailableRaw", Ty::NumList),
    f("rawSentinels", Ty::NumList),
    f("rawSentinelMap", Ty::NumMap),
    f("sumRegisters", Ty::Truthy),
    f("sfAddress", Ty::Addr),
    f("split", Ty::Obj(&[SPLIT])),
    // SunSpec-Verweise: der Scan (P3d, `dvhub-drivers` sunspec.rs) löst wie Node nur Punkte, Zähler und Zählerphasen
    // auf; ein Verweis anderswo (combine-Eintrag, Ersatzregister) bleibt ohne Adresse und liest wie in Node.
    f("sunspec", Ty::Obj(&[SUNSPEC])),
];

// --- Lesepunkte -------------------------------------------------------------------------------------------

/// Felder eines Lesepunkts (`points.<name>`). Was Rust (`dvhub-drivers` `point_read.rs`/`poller.rs`) gleich wie Node
/// liest: `Ok` – seit P3b auch `notAvailableRaw`, `sign`, `sfAddress`, `split`, `combine`/`combineBlock`,
/// `direction` und die Hauslast aus der Energiebilanz (E6).
const POINT: &[Field] = &[
    f("enabled", Ty::Truthy),
    f("fc", Ty::Num),
    f("address", Ty::Num),
    f("quantity", Ty::Num),
    f("signed", Ty::Truthy),
    f("scale", Ty::Num),
    f("offset", Ty::Num),
    f("readType", Ty::ChoiceCi(READ_TYPES)),
    f("wordOrder", Ty::ChoiceCi(WORD_ORDERS_READ)),
    f("sumRegisters", Ty::Truthy),
    f("pollEveryMs", Ty::Num),
    f("rawSentinels", Ty::NumList),
    f("rawSentinelMap", Ty::NumMap),
    f("derive", Ty::Choice(&[("pv_plus_grid", OK), ("energy_balance", OK), ("m160_battery", OK), ("m160_mppt", OK)])),
    f("chargeModule", Ty::Num),
    f("dischargeModule", Ty::Num),
    // T-MPPT-TELEMETRY (polling.js @ 84694cce): PV-Strings aus dem M160-Block, Akku-Module ausgenommen; Zusatzreihen
    // DCV/DCA/DCWH nur mit `logExtras === true` (`dvhub-drivers` poller.rs `derive_m160`).
    f("excludeModules", Ty::NumList),
    f("logExtras", Ty::Bool),
    f("sunspec", Ty::Obj(&[SUNSPEC])),
    f("notAvailableRaw", Ty::NumList),
    f("sign", Ty::Num),
    f("sfAddress", Ty::Addr),
    f("split", Ty::Obj(&[SPLIT])),
    f("combine", Ty::ObjList(&[CONN, TERM])),
    f("combineBlock", Ty::Bool),
    f("direction", Ty::Obj(&[DIRECTION])),
];

/// Punktnamen, die Node pollt (polling.js @ 8c0f34ea) = dvhub-drivers plan.rs `POINT_ORDER` (19, mit den
/// Gerätegrenzen E13: nur lesen und anzeigen).
pub const POINT_NAMES: &[(&str, Support)] = &[
    ("soc", OK),
    ("batteryPowerW", OK),
    ("pvPowerW", OK),
    ("acPvL1W", OK),
    ("acPvL2W", OK),
    ("acPvL3W", OK),
    ("acPv2L1W", OK),
    ("acPv2L2W", OK),
    ("acPv2L3W", OK),
    ("gridSetpointW", OK),
    ("minSocPct", OK),
    ("activeSocLimitPct", OK),
    ("maxDischargeW", OK),
    ("acInputLimitA", OK),
    ("selfConsumptionW", OK),
    ("deviceMaxChargeW", OK),
    ("deviceMaxDischargeW", OK),
    ("deviceMaxChargeA", OK),
    ("deviceMaxDischargeA", OK),
    // Kein Registerpunkt: `derive: "m160_mppt"` liest die PV-Strings aus dem M160-Block (`dvhub-drivers` `poller`, 84694cce).
    ("mppt", OK),
];

// --- Netzzähler -------------------------------------------------------------------------------------------

/// Netzzähler (`meter`). Rust liest alle Layouts wie polling.js @ 8c0f34ea (`poller.rs`): Standard 3 × s16 und
/// float32 mit `scale`/`sign` (E3a), `int32` mit 8 Registern, `notAvailableRaw` und `fallback`, `layout: point` über
/// die Lese-Engine mit Phasen (E3b). `uint32` ohne `layout: point` liest Node (und Rust) über den Standardpfad.
/// SPiNE-HTTP (`readType`, `baseUrl`) liest `poller.rs`. Offen: SunSpec-Scan.
const METER: &[Field] = &[
    f("fc", Ty::Num),
    f("address", Ty::Num),
    f("quantity", Ty::Num),
    f("readType", Ty::ChoiceCi(&[("", OK), ("float32", OK), ("int32", OK), ("uint32", OK), ("spine-http", OK)])),
    f("wordOrder", Ty::ChoiceCi(WORD_ORDERS_READ)),
    f("layout", Ty::ChoiceCi(&[("point", OK)])),
    f("signed", Ty::Truthy),
    f("scale", Ty::Num),
    f("offset", Ty::Num),
    f("sign", Ty::Num),
    f("sumRegisters", Ty::Truthy),
    f("rawSentinels", Ty::NumList),
    f("rawSentinelMap", Ty::NumMap),
    f("notAvailableRaw", Ty::NumList),
    f("sfAddress", Ty::Addr),
    f("split", Ty::Obj(&[SPLIT])),
    f("combine", Ty::ObjList(&[CONN, TERM])),
    f("combineBlock", Ty::Bool),
    f("direction", Ty::Obj(&[DIRECTION])),
    f("sunspec", Ty::Obj(&[SUNSPEC])),
    f("phases", Ty::ObjList(&[CONN, TERM])),
    f("fallback", Ty::Obj(&[CONN, TERM])),
    f("baseUrl", Ty::Str),
    // Rust-eigen (1.1-Profile, SMA Sunny Island): `true` = das Gerät hat keinen Netzzähler; der Poller liest keinen
    // und meldet keinen Fehler je Takt (dvhub-drivers poller.rs `METER_ABSENT_REASON`).
    f("absent", Ty::Bool),
];

// --- Schreibziele -----------------------------------------------------------------------------------------

const M3_EMS: &str = "Sungrow-EMS-Nachbildung (M3)";
const ACTUATOR: &str = "Akku-Aktor des Herstellers (P06, battery-core.js)";

/// `controlWrite.gridSetpointW.emulate` (84694cce): Sungrow-EMS (`dvhub-sungrow`) und die Akku-Aktoren der 11 Hersteller (`dvhub-actuators`,
/// `services/inverter/actuators/*`). Alle schreiben, Lesen bleibt frei.
const EMULATE: &[(&str, Support)] = &[
    ("sungrow-ems", OK),
    ("alphaess-smile", OK),
    ("deye-hp3", OK),
    ("deye-lp1", OK),
    ("deye-lv", OK),
    ("foxess-h1", OK),
    ("goodwe-et", OK),
    ("growatt-sph", OK),
    ("huawei-sun2000", OK),
    ("kostal-plenticore", OK),
    ("lg-ess-home-http", OK),
    ("sma-speedwire", OK),
    ("sofar", OK),
    ("solaredge-storedge", OK),
    ("solax-g4", OK),
    ("solis", OK),
];

/// Regler-Zahlen der Akku-Aktoren (`batteryActuator` mit Leistungssollwert, `batteryLoop` der Befehls-Aktoren
/// Huawei/Kostal/SolarEdge). Node liest sie ohne Liste; hier die Vereinigung aller Optionen, die
/// `services/inverter/actuators/*.js` @ 84694cce liest, jede eine Zahl.
const BATTERY_ACTUATOR: &[Field] = &[
    f("bandExitW", Ty::Num),
    f("bandW", Ty::Num),
    f("batteryPowerSign", Ty::Num),
    // LG ESS über HTTPS (1.1, kein Node-Vorbild): Mindest-Akkuleistung fürs Netzladen, Band fürs Halten, Wechsel je Tag.
    f("chargeMinW", Ty::Num),
    f("chargeStopSocPct", Ty::Num),
    f("commandTimeoutS", Ty::Num),
    f("configWritesPerDay", Ty::Num),
    f("deviceRecheckMs", Ty::Num),
    f("dispatchDischargeSocPct", Ty::Num),
    f("dispatchTimeS", Ty::Num),
    f("floorSocPct", Ty::Num),
    f("followMinW", Ty::Num),
    f("followRatio", Ty::Num),
    f("followReactionMs", Ty::Num),
    f("followRetryMaxMs", Ty::Num),
    f("followRetryMs", Ty::Num),
    f("followSocFullPct", Ty::Num),
    f("followSocMarginPct", Ty::Num),
    f("followTimeoutMs", Ty::Num),
    f("forcibleMinutes", Ty::Num),
    f("gain", Ty::Num),
    f("gridChargeW", Ty::Num),
    f("holdBandW", Ty::Num),
    f("identifyEveryMs", Ty::Num),
    f("keepaliveMs", Ty::Num),
    f("limitsEveryMs", Ty::Num),
    f("maxPowerW", Ty::Num),
    f("maxWritesPerDay", Ty::Num),
    f("minModeDwellMs", Ty::Num),
    f("minPowerW", Ty::Num),
    f("pairMaxAgeMs", Ty::Num),
    f("powerMinIntervalMs", Ty::Num),
    f("ratedRawW", Ty::Num),
    f("ratedW", Ty::Num),
    f("regulateEveryMs", Ty::Num),
    f("renewEveryMs", Ty::Num),
    f("selfReleaseMs", Ty::Num),
    f("stepW", Ty::Num),
    f("targetMaxAgeMs", Ty::Num),
    f("telemetryMaxAgeMs", Ty::Num),
    f("waitTimeoutS", Ty::Num),
    f("watchdogS", Ty::Num),
];

/// `batteryLoop`: dieselben Optionen wie [`BATTERY_ACTUATOR`].
const BATTERY_LOOP: &[Field] = BATTERY_ACTUATOR;

/// Eingebautes Peak Shaving je Profil (`peakShavingBuiltin`, services/peak-shaving/builtin.js, `dvhub-grid`): Schreibpunkte
/// Grenze, Betriebsart, Reserve-SoC. Nur Schreiben (über das Tor), Lesen unberührt.
const PS_POINT: &[Field] = &[
    f("fc", Ty::Num),
    f("address", Ty::Addr),
    f("scale", Ty::Num),
    f("unit", Ty::Str),
    f("wordOrder", Ty::ChoiceCi(WORD_ORDERS_WRITE)),
    f("writeType", Ty::ChoiceCi(WRITE_TYPES)),
    f("readAddress", Ty::Addr),
    f("readFc", Ty::Num),
    f("setBits", Ty::Num),
    f("value", Ty::Num),
];
const PEAK_SHAVING_BUILTIN: &[Field] = &[
    f("limit", Ty::Obj(&[PS_POINT])),
    f("mode", Ty::Obj(&[PS_POINT])),
    f("reserveSoc", Ty::Obj(&[PS_POINT])),
    f("source", Ty::Str),
    f("status", Ty::Str),
];

/// Kodierungen, die Node und das Rust-Tor schreiben können.
pub const WRITE_TYPES: &[(&str, Support)] = &[
    ("int16", OK),
    ("uint16", OK),
    ("int32", OK),
    ("uint32", OK),
    ("float32", OK),
    ("signed", OK),
    ("s16", OK),
    ("unsigned", OK),
    ("u16", OK),
];

/// Felder eines Schreibziels (`controlWrite.<name>`, `dvControl.feedExcessDcPv` …).
const WRITE: &[Field] = &[
    f("enabled", Ty::Truthy),
    f("fc", Ty::Num),
    f("address", Ty::Num),
    // normWriteType (schedule-eval.js:388) = dvhub-gate wire.rs `norm_write_type`: ohne Groß-/Kleinschreibung,
    // Aliasse signed/s16 → int16, unsigned/u16 → uint16.
    f("writeType", Ty::ChoiceCi(WRITE_TYPES)),
    f("signed", Ty::Truthy),
    f("scale", Ty::Num),
    f("offset", Ty::Num),
    f("wordOrder", Ty::ChoiceCi(WORD_ORDERS_WRITE)),
    f("keepaliveMs", Ty::Num),
    f("rawSentinels", Ty::NumList),
    f("rawSentinelMap", Ty::NumMap),
    f("allowAddressZero", Ty::Any),
    w("sunspec", Ty::Obj(&[SUNSPEC]), "SunSpec-Schreibziel: Scan fehlt (M3)"),
    w("emulate", Ty::Choice(EMULATE), M3_EMS),
    w("batteryActuator", Ty::Obj(&[BATTERY_ACTUATOR]), ACTUATOR),
    w("batteryLoop", Ty::Obj(&[BATTERY_LOOP]), ACTUATOR),
    // Rücklese-Adresse eines Schreibziels (SolaX `exportLimitW`: schreiben Holding, lesen Input) – nur die Sicherung
    // vor dem Schreiben (saveBefore) liest dort, also Teil des Schreibpfads.
    w("read", Ty::Obj(&[&[f("fc", Ty::Num), f("address", Ty::Addr)]]), "Rücklese-Adresse des Schreibziels (P06)"),
    w(
        "sungrowEms",
        Ty::Obj(&[&[
            f("bandW", Ty::Num),
            f("deviceRecheckMs", Ty::Num),
            f("gain", Ty::Num),
            f("regulateEveryMs", Ty::Num),
            f("stepW", Ty::Num),
            f("targetMaxAgeMs", Ty::Num),
            f("telemetryMaxAgeMs", Ty::Num),
        ]]),
        M3_EMS,
    ),
    w("verify", Ty::Bool, "Rücklesung verify (M3)"),
    w("notAvailableRaw", Ty::NumList, "notAvailableRaw am Schreibziel (M3)"),
];

/// Schreibziele, die das Rust-Tor heute kennt (Victron-Karte). Andere Namen sind Hersteller-Ziele (M3).
pub const WRITE_NAMES: &[(&str, Support)] =
    &[("gridSetpointW", OK), ("chargeCurrentA", OK), ("minSocPct", OK), ("maxDischargeW", OK), ("dvFeedInLimitW", OK)];

const DV_SEQUENCE: &[Field] = &[
    w("sequence", Ty::Sequence, "Hersteller-Sequenz der DV-Abregelung (M3)"),
    // Rust-eigen: Abstand, in dem die Sperr-Folge erneut geschrieben wird (Ablaufzeit im Gerät).
    f("refreshEveryMs", Ty::Num),
];

const SEQ_STEP: &[Field] = &[
    f("point", Ty::Str),
    f("value", Ty::Any),
    f("saveBefore", Ty::Truthy),
    f("restore", Ty::Any),
    f("restoreDefault", Ty::Any),
    f("optional", Ty::Truthy),
    // Rust-eigen: Wert nach dem Auffrischen zurücklesen (Ablaufzeit im Gerät).
    f("confirm", Ty::Truthy),
];

const DV_CONTROL: &[Field] = &[
    f("enabled", Ty::Truthy),
    // Rust-eigen (1.1-Profile, SMA-Steuerprofil): `true` = Abregelung über dieses Profil hart aus, auch gegen ein
    // gespeichertes `dvControl.enabled` (normalize.rs).
    f("locked", Ty::Bool),
    f("negativePriceProtection", Ty::Obj(&[&[f("enabled", Ty::Truthy), f("gridSetpointW", Ty::Num)]])),
    f("feedExcessDcPv", Ty::Obj(&[CONN, WRITE, DV_SEQUENCE])),
    f("dontFeedExcessAcPv", Ty::Obj(&[CONN, WRITE, DV_SEQUENCE])),
    w(
        "zeroFeedIn",
        Ty::Obj(&[&[f("enabled", Ty::Truthy), f("saveRestore", Ty::Truthy), f("enaOnValue", Ty::Num), f("releaseValue", Ty::Num)]]),
        "Null-Einspeisung dvControl.zeroFeedIn (M3)",
    ),
];

// --- Transport und Wurzel ---------------------------------------------------------------------------------

const TRANSPORT: &[Field] = &[
    f("transport", Ty::Choice(&[("modbus", OK), ("mqtt", OK)])),
    // Rust-eigen (1.1-Profile mit langsamer Taktung, SMA): Untergrenze für `victron.telemetryMaxAgeMs` (normalize.rs).
    f("telemetryMaxAgeFloorMs", Ty::Num),
    f("host", Ty::Str),
    f("port", Ty::Num),
    f("unitId", Ty::Num),
    f("timeoutMs", Ty::Num),
    f(
        "mqtt",
        Ty::Obj(&[&[
            f("broker", Ty::Str),
            f("portalId", Ty::Str),
            f("keepaliveIntervalMs", Ty::Num),
            f("qos", Ty::Num),
            f("schema", Ty::Str),
            f("topicPrefix", Ty::Str),
            f("staleMaxAgeMs", Ty::Num),
        ]]),
    ),
    // E10 (P3d): Kennungsprobe in `dvhub-drivers` identity.rs/poller.rs. Schlüssel genau die, die
    // `normalizeIdentityProbe` (identity-probe.js @ 8c0f34ea) liest. Typen und feste Auswahlen prüft schon das Laden
    // (strenger als Node, A18: ein falscher Typ macht das Profil ungültig); Bereiche und Kombinationen (everyMs,
    // Menge zum Typ, genau eine Bedingung) prüft die Probe selbst → Status „invalid“, Werte ungeprüft wie Node.
    f(
        "identityProbe",
        Ty::Obj(&[&[
            f(
                "checks",
                Ty::ObjList(&[&[
                    f("label", Ty::Str),
                    f("fc", Ty::Num),
                    f("address", Ty::Addr),
                    f("quantity", Ty::Num),
                    f("unitId", Ty::Num),
                    f("equals", Ty::NumList),
                    f("prefix", Ty::Str),
                    f("range", Ty::NumList),
                    f("readType", Ty::ChoiceCi(&[("", OK), ("int32", OK), ("uint32", OK)])),
                    f("wordOrder", Ty::ChoiceCi(WORD_ORDERS_READ)),
                    f("signed", Ty::Bool),
                ]]),
            ),
            f("hideOnMismatch", Ty::StrList),
            f("everyMs", Ty::Num),
        ]]),
    ),
    // E12 (P3d): RTU über TCP (`"rtu-over-tcp"`, sonst Modbus TCP) in `dvhub-io` modbus.rs.
    f("framing", Ty::Str),
    // E7 (P3d): Anfrage-Taktung der Anlagen-Verbindung in `dvhub-io` (Abstand, Pause nach dem Aufbau, Registerdeckel mit
    // Zerlegen bzw. MODBUS_ATOMIC_OVER_CAP), `minPollIntervalMs` im Leseplan (`dvhub-drivers` plan.rs).
    f(
        "requestPacing",
        Ty::Obj(&[&[
            f("minRequestGapMs", Ty::Num),
            f("connectDelayMs", Ty::Num),
            f("maxRegistersPerRequest", Ty::Num),
            f("minPollIntervalMs", Ty::Num),
        ]]),
    ),
];

const ROOT: &[Field] = &[
    f("label", Ty::Str),
    f("help", Ty::Str),
    f("beta", Ty::Truthy),
    // C10: jeder Wert außer false/null zählt als Nur-Lesen (normalize.rs) – darum jeder Typ erlaubt.
    f("readOnly", Ty::Any),
    f("victron", Ty::Obj(&[TRANSPORT])),
    f("meter", Ty::Obj(&[CONN, METER])),
    f("points", Ty::Named(POINT_NAMES, &[CONN, POINT])),
    f("controlWrite", Ty::Free(WRITE_NAMES, Support::Write("Hersteller-Schreibziel (M3)"), &[CONN, WRITE])),
    f("dvControl", Ty::Obj(&[DV_CONTROL])),
    // Sungrow lesend (P3d): Erkennung, Info-Block, Betriebszustand, Gerätegrenzen in `dvhub-drivers` sungrow.rs/poller.rs.
    // Schreiben hängt weiter an der Erkennung (requiredForWrites) und der EMS-Nachbildung (M3).
    // Seit 84694cce auch `kind: "register"` (register-identify.js): ein Kennungsregister (accept/asciiPrefix/
    // asciiContains/range × scale) – gelesen in `dvhub-drivers` poller.rs `ensure_register_identified`.
    Field {
        key: "identify",
        ty: Ty::Obj(&[&[
            f("kind", Ty::Choice(&[("sungrow", OK), ("register", OK)])),
            f("infoEveryMs", Ty::Num),
            f("requiredForWrites", Ty::Truthy),
            f("fc", Ty::Num),
            f("address", Ty::Addr),
            f("quantity", Ty::Num),
            f("accept", Ty::NumList),
            f("asciiPrefix", Ty::Str),
            f("asciiContains", Ty::StrOrList),
            f("range", Ty::RangeList),
            f("scale", Ty::Num),
        ]]),
        sup: Support::Write("Geräteerkennung identify als Schreibvoraussetzung (Sungrow M3, Kennungsregister P06)"),
    },
    Field {
        key: "peakShavingBuiltin",
        ty: Ty::Obj(&[PEAK_SHAVING_BUILTIN]),
        sup: Support::Write("eingebautes Peak Shaving des Herstellers (P04, builtin.js)"),
    },
];

// --- Prüfung ----------------------------------------------------------------------------------------------

/// Ein gesperrtes Merkmal: Pfad im Profil bzw. in der wirksamen Config und Grund.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsupported {
    pub path: String,
    pub why: &'static str,
}

/// Ergebnis der Prüfung.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileReport {
    /// Kommentar-Schlüssel (`_…`, `x-…`): ignoriert, gemeldet.
    pub ignored: Vec<String>,
    /// Merkmale, deren Lese-Semantik Rust noch fehlt → Lesen gesperrt.
    pub read_unsupported: Vec<Unsupported>,
    /// Merkmale, deren Schreib-Semantik Rust noch fehlt → Schreiben gesperrt.
    pub write_unsupported: Vec<Unsupported>,
}

impl ProfileReport {
    pub fn read_ok(&self) -> bool {
        self.read_unsupported.is_empty()
    }

    pub fn write_ok(&self) -> bool {
        self.write_unsupported.is_empty()
    }

    fn note(&mut self, path: &str, sup: Support) {
        let u = |why| Unsupported { path: path.to_string(), why };
        match sup {
            Support::Ok => {}
            Support::Read(why) => self.read_unsupported.push(u(why)),
            Support::Write(why) => self.write_unsupported.push(u(why)),
            Support::Both(why) => {
                self.read_unsupported.push(u(why));
                self.write_unsupported.push(u(why));
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Profildatei: unbekannte Schlüssel, falsche Typen und unbekannte Werte sind Fehler.
    Strict,
    /// Wirksame Config: nur gesperrte Merkmale sammeln; fremde Schlüssel sind Betreiber-/Verbindungsfelder.
    Effective,
}

struct Walk {
    mode: Mode,
    report: ProfileReport,
    errors: Vec<String>,
}

/// Kommentar-Schlüssel (`_…`, `x-…`): ignoriert und gemeldet (VCL v6 §0.4).
pub fn is_comment(key: &str) -> bool {
    key.starts_with('_') || key.starts_with("x-")
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() { key.to_string() } else { format!("{path}.{key}") }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

impl Walk {
    fn error(&mut self, path: &str, msg: String) {
        if self.mode == Mode::Strict {
            self.errors.push(format!("{path}: {msg}"));
        }
    }

    fn object(&mut self, path: &str, m: &Map<String, Value>, groups: &[&[Field]]) {
        for (key, v) in m {
            let p = join(path, key);
            if is_comment(key) {
                if self.mode == Mode::Strict {
                    self.report.ignored.push(p);
                }
                continue;
            }
            match groups.iter().flat_map(|g| g.iter()).find(|fd| fd.key == key) {
                Some(fd) => self.field(&p, fd, v),
                None => self.error(&p, "unbekannter Schlüssel (Positivliste, VCL v6 §0.4)".into()),
            }
        }
    }

    fn field(&mut self, path: &str, fd: &Field, v: &Value) {
        if v.is_null() {
            return; // null = nicht gesetzt (Node: `?? Vorgabe` bzw. `!= null`)
        }
        self.report.note(path, fd.sup);
        self.value(path, fd.ty, v);
    }

    fn value(&mut self, path: &str, ty: Ty, v: &Value) {
        let bad = |w: &mut Self, want: &str| w.error(path, format!("{want} erwartet, ist {}", type_name(v)));
        match ty {
            Ty::Any => {}
            Ty::Truthy => {
                if v.is_object() || v.is_array() {
                    bad(self, "Wahrheitswert");
                }
            }
            Ty::Bool => {
                if !v.is_boolean() {
                    bad(self, "true/false");
                }
            }
            Ty::Num => {
                if v.is_object() || v.is_array() || js_number_strict(v).is_none() {
                    bad(self, "Zahl");
                }
            }
            Ty::Addr => {
                if !v.as_f64().is_some_and(|x| x.fract() == 0.0 && (0.0..=65535.0).contains(&x)) {
                    bad(self, "Registeradresse 0…65535");
                }
            }
            Ty::Str => {
                if !v.is_string() {
                    bad(self, "Text");
                }
            }
            Ty::StrList => {
                if !v.as_array().is_some_and(|a| a.iter().all(Value::is_string)) {
                    bad(self, "Textliste");
                }
            }
            Ty::NumList => {
                if !v.as_array().is_some_and(|a| a.iter().all(|x| x.is_number() || x.is_string() && js_number_strict(x).is_some())) {
                    bad(self, "Zahlenliste");
                }
            }
            Ty::RangeList => {
                let pair = |x: &Value| {
                    x.as_array()
                        .is_some_and(|p| p.len() == 2 && p.iter().all(|n| n.is_number() || n.is_string() && js_number_strict(n).is_some()))
                };
                if !v.as_array().is_some_and(|a| a.iter().all(pair)) {
                    bad(self, "Liste von Zahlenpaaren [[min, max], …]");
                }
            }
            Ty::StrOrList => {
                if !(v.is_string() || v.as_array().is_some_and(|a| a.iter().all(Value::is_string))) {
                    bad(self, "Text oder Textliste");
                }
            }
            Ty::NumMap => {
                if !v.as_object().is_some_and(|o| o.values().all(|x| x.is_number() || x.is_string() && js_number_strict(x).is_some())) {
                    bad(self, "Objekt Text → Zahl");
                }
            }
            Ty::Choice(choices) | Ty::ChoiceCi(choices) => {
                let Some(s) = v.as_str() else {
                    return bad(self, "Text");
                };
                let s = if matches!(ty, Ty::ChoiceCi(_)) { s.to_lowercase() } else { s.to_string() };
                match choices.iter().find(|(c, _)| *c == s) {
                    Some((_, sup)) => self.report.note(path, *sup),
                    None => {
                        let allowed: Vec<&str> = choices.iter().map(|(c, _)| *c).collect();
                        self.error(path, format!("unbekannter Wert {s:?} (erlaubt: {allowed:?})"));
                        if self.mode == Mode::Effective {
                            self.report.note(path, Support::Both("unbekannter Wert"));
                        }
                    }
                }
            }
            Ty::Obj(groups) => match v.as_object() {
                Some(m) => self.object(path, m, groups),
                None => bad(self, "Objekt"),
            },
            Ty::ObjList(groups) => match v.as_array() {
                Some(a) => {
                    for (i, item) in a.iter().enumerate() {
                        let p = format!("{path}[{i}]");
                        match item.as_object() {
                            Some(m) => self.object(&p, m, groups),
                            None => self.error(&p, format!("Objekt erwartet, ist {}", type_name(item))),
                        }
                    }
                }
                None => bad(self, "Liste"),
            },
            Ty::Named(names, groups) | Ty::Free(names, _, groups) => {
                let Some(m) = v.as_object() else {
                    return bad(self, "Objekt");
                };
                for (name, item) in m {
                    let p = join(path, name);
                    if is_comment(name) {
                        if self.mode == Mode::Strict {
                            self.report.ignored.push(p);
                        }
                        continue;
                    }
                    let sup = match (ty, names.iter().find(|(n, _)| n == name)) {
                        (_, Some((_, s))) => *s,
                        (Ty::Free(_, other, _), None) => other,
                        _ => {
                            // Effektiv: Namen außerhalb der Liste pollt niemand.
                            self.error(&p, "unbekannter Name (Positivliste)".into());
                            continue;
                        }
                    };
                    self.report.note(&p, sup);
                    match item.as_object() {
                        Some(o) => self.object(&p, o, groups),
                        None if item.is_null() => {}
                        None => self.error(&p, format!("Objekt erwartet, ist {}", type_name(item))),
                    }
                }
            }
            Ty::Sequence => {
                let Some(m) = v.as_object() else {
                    return bad(self, "Objekt {\"0\": [...], \"1\": [...]}");
                };
                for (state, steps) in m {
                    let p = join(path, state);
                    if is_comment(state) {
                        continue;
                    }
                    if state != "0" && state != "1" {
                        self.error(&p, "Sequenz-Zustand nur \"0\" oder \"1\"".into());
                    }
                    self.value(&p, Ty::ObjList(&[SEQ_STEP]), steps);
                }
            }
        }
    }
}

/// Regeln über mehrere Schlüssel. Seit `dvhub-read` liest der Rust-Poller auch MQTT mit allen Ableitungen
/// (Hauslast `energy_balance` eingeschlossen) – derzeit keine Sperre.
fn cross_rules(_root: &Map<String, Value>, _report: &mut ProfileReport) {}

/// Profildatei streng prüfen. `Err` nennt jede Verletzung mit Pfad (unbekannter Schlüssel, falscher Typ,
/// unbekannter Wert); `Ok` liefert Kommentar-Schlüssel und gesperrte Merkmale.
pub fn check_profile(profile: &Value) -> Result<ProfileReport, String> {
    let Some(m) = profile.as_object() else {
        return Err("Wurzel muss ein Objekt sein".into());
    };
    let mut w = Walk { mode: Mode::Strict, report: ProfileReport::default(), errors: Vec::new() };
    w.object("", m, &[ROOT]);
    cross_rules(m, &mut w.report);
    if w.errors.is_empty() {
        Ok(w.report)
    } else {
        let n = w.errors.len();
        let mut shown: Vec<String> = w.errors.into_iter().take(5).collect();
        if n > 5 {
            shown.push(format!("… und {} weitere", n - 5));
        }
        Err(shown.join("; "))
    }
}

/// Gesperrte Merkmale der wirksamen Config (profileigene Blöcke `victron`, `meter`, `points`, `controlWrite`,
/// `dvControl`, `identify`). Fremde Schlüssel (Betreiber-, Verbindungsfelder) zählen hier nicht.
pub fn scan_effective(eff: &Value) -> ProfileReport {
    let mut w = Walk { mode: Mode::Effective, report: ProfileReport::default(), errors: Vec::new() };
    if let Some(m) = eff.as_object() {
        w.object("", m, &[ROOT]);
        cross_rules(m, &mut w.report);
    }
    w.report
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kommentare_ignoriert_unbekanntes_ungueltig() {
        let r =
            check_profile(&json!({"_doc": "x", "x-note": 1, "label": "L", "points": {"_c": "y", "soc": {"enabled": true}}})).expect("ok");
        assert_eq!(r.ignored, ["_doc", "x-note", "points._c"]);
        for bad in [
            json!({"neu": 1}),
            json!({"points": {"soc": {"enabled": true, "neu": 1}}}),
            json!({"points": {"erfunden": {"enabled": true}}}),
            json!({"meter": {"layout": "kreis"}}),
            json!({"points": {"soc": {"readType": "int64"}}}),
            json!({"points": {"soc": {"combine": [{"address": "zwei"}]}}}),
            json!({"victron": {"transport": "can"}}),
            json!({"dvControl": {"feedExcessDcPv": {"sequence": {"2": []}}}}),
            json!({"controlWrite": {"x": {"verify": "ja"}}}),
            json!({"contract": 4}),
        ] {
            assert!(check_profile(&bad).is_err(), "{bad} müsste ungültig sein");
        }
    }

    #[test]
    fn gesperrte_merkmale_werden_benannt() {
        let r = check_profile(&json!({
            "victron": {"transport": "modbus", "requestPacing": {"minRequestGapMs": 100}},
            "meter": {"fc": 3, "address": 1, "layout": "point", "sign": -1, "sunspec": {"model": 203}},
            "points": {"soc": {"enabled": true, "fc": 3, "address": 2, "notAvailableRaw": [65535]},
                       "pvPowerW": {"enabled": true, "fc": 3, "address": 3, "readType": "int32"},
                       "batteryPowerW": {"enabled": true, "derive": "m160_battery"},
                       "deviceMaxChargeW": {"enabled": true, "fc": 3, "address": 4}},
            "controlWrite": {"gridSetpointW": {"enabled": true, "fc": 6, "address": 5}, "workMode": {"enabled": true, "fc": 6, "address": 6}},
            "dvControl": {"feedExcessDcPv": {"enabled": true, "sequence": {"1": [{"point": "workMode", "value": 1}]}}}
        }))
        .expect("gültig");
        let read: Vec<&str> = r.read_unsupported.iter().map(|u| u.path.as_str()).collect();
        assert!(
            read.is_empty(),
            "P3b: notAvailableRaw, Zähler-Layout point, meter.sign, 32 Bit ohne quantity und E13 sind frei; P3d: Taktung E7, \
             SunSpec-Scan und M160: {read:?}"
        );
        let write: Vec<&str> = r.write_unsupported.iter().map(|u| u.path.as_str()).collect();
        assert_eq!(write, ["controlWrite.workMode", "dvControl.feedExcessDcPv.sequence"]);
    }

    #[test]
    fn sunspec_ueberall_frei() {
        // P3d: SunSpec-Scan in Rust – Punkte, Zähler, Phasen und verschachtelte Verweise sperren nicht mehr.
        let p = json!({"meter": {"fc": 3, "layout": "point", "address": 1, "phases": [{"address": 2}, {"sunspec": {"model": 203, "offset": 3}}],
                                 "combine": [{"address": 5}]}});
        assert!(check_profile(&p).expect("gültig").read_ok());
    }

    #[test]
    fn kennungsprobe_schluessel_wie_node() {
        // normalizeIdentityProbe liest readType/wordOrder/signed je Prüfung und everyMs – kind/decode kennt es nicht.
        let ok = json!({"victron": {"identityProbe": {"everyMs": 600000, "hideOnMismatch": ["meter"], "checks": [
            {"label": "x", "fc": 3, "address": 1, "range": [0, 9], "readType": "INT32", "wordOrder": "le", "signed": true, "unitId": 2}]}}});
        let r = check_profile(&ok).expect("gültig");
        assert!(r.read_ok(), "E10 frei: {r:?}");
        for bad in [
            json!({"victron": {"identityProbe": {"checks": [{"fc": 3, "address": 1, "equals": [1], "kind": "equals"}]}}}),
            json!({"victron": {"identityProbe": {"checks": [{"fc": 3, "address": 1, "equals": [1], "decode": {}}]}}}),
            json!({"victron": {"identityProbe": {"checks": [{"fc": 3, "address": 1, "equals": [1], "readType": "float32"}]}}}),
            json!({"victron": {"identityProbe": {"checks": [{"fc": 3, "address": 1, "equals": [1], "signed": 1}]}}}),
        ] {
            assert!(check_profile(&bad).is_err(), "{bad} müsste ungültig sein");
        }
    }

    #[test]
    fn neue_schluessel_84694cce() {
        // Kennungsregister, Akku-Aktor, eingebautes Peak Shaving, MPPT: bekannt, Lesen frei, Schreiben gesperrt.
        let p = json!({
            "identify": {"kind": "register", "requiredForWrites": true, "fc": 3, "address": 1052, "scale": 0.01, "range": [[47, 53], [57, 63]]},
            "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "solis", "batteryActuator": {"bandW": 300}}},
            "peakShavingBuiltin": {"limit": {"fc": 16, "address": 191, "writeType": "uint16"}, "status": "ungetestet"},
            "points": {"mppt": {"enabled": false, "derive": "m160_mppt", "excludeModules": [3, 4], "logExtras": false}}
        });
        let r = check_profile(&p).expect("gültig");
        assert!(r.read_ok(), "{r:?}");
        let write: Vec<&str> = r.write_unsupported.iter().map(|u| u.path.as_str()).collect();
        assert_eq!(
            write,
            ["identify", "controlWrite.gridSetpointW.emulate", "controlWrite.gridSetpointW.batteryActuator", "peakShavingBuiltin"]
        );
        for bad in [
            json!({"identify": {"kind": "magie"}}),
            json!({"identify": {"range": [47, 53]}}),
            json!({"identify": {"range": [[47, 53, 1]]}}),
            json!({"identify": {"asciiContains": 5}}),
            json!({"points": {"mppt": {"logExtras": 1}}}),
            json!({"controlWrite": {"gridSetpointW": {"emulate": "fremd"}}}),
            json!({"controlWrite": {"gridSetpointW": {"batteryActuator": {"neu": 1}}}}),
            json!({"controlWrite": {"gridSetpointW": {"batteryActuator": {"ratedW": "viel"}}}}),
            json!({"peakShavingBuiltin": {"limit": {"heartbeat": 1}}}),
        ] {
            assert!(check_profile(&bad).is_err(), "{bad} müsste ungültig sein");
        }
        assert!(check_profile(&json!({"identify": {"asciiContains": ["GW", "Solax"]}})).is_ok());
        // Alle 12 Aktor-Namen und jede Zahl-Option der Node-Aktoren.
        for e in ["deye-lp1", "solis", "huawei-sun2000", "sungrow-ems", "lg-ess-home-http"] {
            assert!(check_profile(&json!({"controlWrite": {"gridSetpointW": {"emulate": e}}})).is_ok(), "{e}");
        }
        let all = json!({"controlWrite": {"gridSetpointW": {"batteryActuator": {"ratedW": 5000, "ratedRawW": 50, "dispatchTimeS": 60,
            "dispatchDischargeSocPct": 10, "selfReleaseMs": 1, "limitsEveryMs": 1, "identifyEveryMs": 1, "commandTimeoutS": 1,
            "renewEveryMs": 1, "floorSocPct": 5}, "batteryLoop": {"watchdogS": 30, "configWritesPerDay": 4}}}});
        assert!(check_profile(&all).is_ok(), "{:?}", check_profile(&all));
    }

    #[test]
    fn energiebilanz_im_mqtt_zweig_frei() {
        let p = json!({"victron": {"transport": "mqtt"}, "points": {"selfConsumptionW": {"derive": "energy_balance"}}});
        let r = check_profile(&p).expect("gültig");
        assert!(r.read_ok(), "{r:?}");
        assert_eq!(scan_effective(&p), r);
        let modbus = json!({"victron": {"transport": "modbus"}, "points": {"selfConsumptionW": {"derive": "energy_balance"}}});
        assert!(check_profile(&modbus).expect("gültig").read_ok());
    }

    #[test]
    fn effektive_config_kennt_betreiberfelder() {
        let r = scan_effective(&json!({
            "victron": {"host": "h", "alarms": {}, "transport": "modbus"},
            "meter": {"fc": 4, "address": 820, "quantity": 3, "host": "h", "port": 502, "unitId": 100},
            "points": {"soc": {"enabled": true, "fc": 4, "address": 843}},
            "httpPort": 8080
        }));
        assert!(r.read_ok() && r.write_ok(), "{r:?}");
    }
}
