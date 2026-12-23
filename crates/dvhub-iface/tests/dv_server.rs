//! DV-Modbus-Server gegen Node `modbus-server.js` @84694cce über echtes TCP auf 127.0.0.1.
//! Szenarien: `tools/dv-server-scenarios.mjs` (Seed 777, 140 Läufe). Je Schritt verglichen: Antwort-Bytes, Verbindung
//! zu, Aufrufe an den Kern, Protokoll, dvRegs, keepalive, Systemwarnungen, dvUnknown, dvLuox, forcedOff, Lauschen.
//! Der Client-Port ist zufällig und wird zu `R` gleichgesetzt.

use dvhub_iface::modbus_server::{DvEnv, DvReject, DvServer, DvStep};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const DATA: &str = include_str!("data/dv_server.jsonl");
const SENTINEL_TID: u16 = 0xbeef;

struct Fake {
    cfg: Mutex<Value>,
    t: Mutex<f64>,
    paused: Mutex<bool>,
    forced_off: Mutex<bool>,
    state: Value,
    calls: Mutex<Vec<Value>>,
    logs: Mutex<Vec<Value>>,
    warnings: Mutex<Vec<Value>>,
}

#[async_trait::async_trait]
impl DvEnv for Fake {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.cfg.lock().expect("Sperre").clone().into()
    }
    fn now_ms(&self) -> f64 {
        *self.t.lock().expect("Sperre")
    }
    fn state_view(&self) -> Value {
        self.state.clone()
    }
    fn writes_paused(&self) -> bool {
        *self.paused.lock().expect("Sperre")
    }
    fn forced_off(&self) -> Value {
        json!(*self.forced_off.lock().expect("Sperre"))
    }
    async fn commit(&self, steps: &[DvStep], _until: Instant) -> Result<Value, DvReject> {
        for st in steps {
            let c = match st {
                DvStep::ForcedOff(r) => json!(["setForcedOff", r]),
                DvStep::ForcedOn(r) => json!(["clearForcedOff", r]),
                DvStep::WatchdogRefresh => json!(["luoxWatchdogRefresh"]),
                DvStep::LimitPct { pct, reason } => json!(["setDvLimitPct", pct, reason]),
            };
            self.calls.lock().expect("Sperre").push(c);
            match st {
                DvStep::ForcedOff(_) => *self.forced_off.lock().expect("Sperre") = true,
                DvStep::ForcedOn(_) => *self.forced_off.lock().expect("Sperre") = false,
                _ => {}
            }
        }
        Ok(self.forced_off())
    }
    fn log(&self, event: &str, data: Value, level: Option<&str>) {
        self.logs.lock().expect("Sperre").push(json!([event, data, level]));
    }
    fn set_warning(&self, id: &str, message: Option<String>) {
        let mut w = self.warnings.lock().expect("Sperre");
        let i = w.iter().position(|x| x["id"] == json!(id));
        match (message, i) {
            (None, Some(i)) => {
                w.remove(i);
            }
            (None, None) => {}
            (Some(m), Some(i)) => w[i] = json!({"id": id, "message": m}),
            (Some(m), None) => w.push(json!({"id": id, "message": m})),
        }
    }
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex")).collect()
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn sentinel() -> Vec<u8> {
    let mut b = SENTINEL_TID.to_be_bytes().to_vec();
    b.extend([0, 0, 0, 6, 1, 4, 0, 0, 0, 1]);
    b
}

/// Client-Port gleichsetzen: `127.0.0.1:<zahl>` → `R`.
fn norm(v: &Value) -> Value {
    match v {
        Value::String(s) => {
            let mut out = String::new();
            let mut rest = s.as_str();
            while let Some(i) = rest.find("127.0.0.1:") {
                out.push_str(&rest[..i]);
                let tail = &rest[i + 10..];
                let n = tail.bytes().take_while(u8::is_ascii_digit).count();
                if n > 0 {
                    out.push('R');
                    rest = &tail[n..];
                } else {
                    out.push_str("127.0.0.1:");
                    rest = tail;
                }
            }
            out.push_str(rest);
            Value::String(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, x)| (norm(&Value::String(k.clone())).as_str().unwrap_or(k).to_owned(), norm(x))).collect())
        }
        Value::Number(n) => n.as_f64().map_or(v.clone(), dvhub_config::js::num),
        x => x.clone(),
    }
}

/// Bewusste Abweichungen (P18-13, P18-16, P18-18) auf beiden Seiten herausnehmen: Die abgelaufene Frist nimmt der Kern
/// selbst zurück (kein Aufruf je Rahmen), Merker, die nichts mehr unterdrücken (älter als 1 h), wirft Rust weg. Der
/// Systemhinweis zu unbekannten Befehlen sowie Stufe und Herkunft seines Protokolls sind neu geregelt
/// (eigene Tests unten).
fn bewusst_anders(mut v: Value, jetzt: f64) -> Value {
    if let Some(c) = v["calls"].as_array_mut() {
        c.retain(|c| c[0] != "expireLeaseIfNeeded");
    }
    if let Some(w) = v["warnings"].as_array_mut() {
        w.retain(|w| w["id"] != "dv_unknown_command");
    }
    if let Some(logs) = v["logs"].as_array_mut() {
        for l in logs.iter_mut().filter(|l| l[0] == "dv_unknown_command") {
            l[1].as_object_mut().expect("Daten").remove("foreign");
            l[2] = Value::Null;
        }
    }
    if let Some(seen) = v["dvUnknown"]["seen"].as_object_mut() {
        seen.retain(|_, at| jetzt - at.as_f64().expect("Zeit") < 3_600_000.0);
    }
    v
}

fn freier_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").expect("Port").local_addr().expect("Adresse").port()
}

/// Schickt die Stücke und den Abschluss-Rahmen; liest bis zur Abschluss-Antwort, Ende oder 2 s.
async fn tausch(sock: &mut tokio::net::TcpStream, chunks: &[Vec<u8>]) -> (String, bool) {
    for c in chunks {
        if sock.write_all(c).await.is_err() {
            return (String::new(), true);
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    if sock.write_all(&sentinel()).await.is_err() {
        return (String::new(), true);
    }
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let ende = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let r = tokio::time::timeout_at(ende, sock.read(&mut chunk)).await;
        match r {
            Err(_) => return (to_hex(&buf), false),
            Ok(Ok(0)) | Ok(Err(_)) => return (to_hex(&buf), true),
            Ok(Ok(n)) => {
                buf.extend_from_slice(&chunk[..n]);
                let l = buf.len();
                if l >= 11 && u16::from_be_bytes([buf[l - 11], buf[l - 10]]) == SENTINEL_TID && buf[l - 4] == 4 {
                    buf.truncate(l - 11);
                    return (to_hex(&buf), false);
                }
            }
        }
    }
}

async fn lauf(n: usize, case: &Value) -> Option<String> {
    let sc = &case["sc"];
    let port = freier_port();
    let mut cfg = json!({
        "modbusListenPort": port, "modbusListenHost": "127.0.0.1",
        "gridPositiveMeans": if sc["gridImport"] == json!(true) { "grid_import" } else { "feed_in" },
        "dvInterface": {"profile": sc["profile"], "luox": {}},
    });
    if !sc["refW"].is_null() {
        cfg["dvInterface"]["luox"]["referencePowerW"] = sc["refW"].clone();
    }
    if !sc["allow"].is_null() {
        cfg["modbusAllowedClients"] = sc["allow"].clone();
    }
    if !sc["tz"].is_null() {
        cfg["timeZone"] = sc["tz"].clone();
    }
    let env = Arc::new(Fake {
        cfg: Mutex::new(cfg),
        t: Mutex::new(1_796_000_000_000.0),
        paused: Mutex::new(sc["paused"] == json!(true)),
        forced_off: Mutex::new(false),
        state: json!({"meter": {"grid_total_w": sc["gridW"]}, "victron": {"pvTotalW": sc["pvW"]}}),
        calls: Mutex::default(),
        logs: Mutex::default(),
        warnings: Mutex::default(),
    });
    let srv = DvServer::new(env.clone());
    srv.start().await;
    let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.ok();
    tokio::time::sleep(Duration::from_millis(30)).await;
    let mut zu = false;
    let mut fehler = None;
    for (k, (st, want)) in sc["steps"].as_array().expect("steps").iter().zip(case["out"].as_array().expect("out")).enumerate() {
        match st["do"].as_str().unwrap_or_default() {
            "advance" => *env.t.lock().expect("Sperre") += st["ms"].as_f64().expect("ms"),
            "pause" => *env.paused.lock().expect("Sperre") = st["on"] == json!(true),
            "profile" => env.cfg.lock().expect("Sperre")["dvInterface"]["profile"] = st["profile"].clone(),
            _ => {}
        }
        let mark = (env.calls.lock().expect("Sperre").len(), env.logs.lock().expect("Sperre").len());
        let (resp, closed) = match (&mut sock, st["do"].as_str()) {
            (Some(s), Some("send")) if !zu => {
                let all: Vec<u8> = st["frames"].as_array().expect("frames").iter().flat_map(|h| hex(h.as_str().expect("hex"))).collect();
                let mut chunks = Vec::new();
                if let Some(split) = st["split"].as_array() {
                    let mut i = 0;
                    for n in split {
                        let n = n.as_u64().expect("n") as usize;
                        let e = (i + n).min(all.len());
                        chunks.push(all[i..e].to_vec());
                        i = e;
                    }
                    if i < all.len() {
                        chunks.push(all[i..].to_vec());
                    }
                } else {
                    chunks.push(all);
                }
                chunks.retain(|c| !c.is_empty());
                let r = tausch(s, &chunks).await;
                zu = r.1;
                r
            }
            _ => (String::new(), true),
        };
        let sh = srv.shared();
        let got = json!({
            "resp": resp, "closed": closed,
            "calls": env.calls.lock().expect("Sperre")[mark.0..].to_vec(),
            "logs": env.logs.lock().expect("Sperre")[mark.1..].to_vec(),
            "dvRegs": sh.dv_regs_json(),
            "keepalive": sh.last_query.clone().map_or(json!({}), |q| json!({"modbusLastQuery": q})),
            "warnings": env.warnings.lock().expect("Sperre").clone(),
            "dvUnknown": sh.dv_unknown.clone().unwrap_or(Value::Null),
            "dvLuox": sh.dv_luox.clone().unwrap_or(Value::Null),
            "forcedOff": *env.forced_off.lock().expect("Sperre"),
            "listen": sh.listen.as_ref().map_or(Value::Null, |l| json!({"ok": l["ok"], "fallback": l["fallback"]})),
        });
        let jetzt = env.now_ms();
        let (g, w) = (bewusst_anders(norm(&got), jetzt), bewusst_anders(norm(want), jetzt));
        if g != w {
            let mut diff = Vec::new();
            for (key, wv) in w.as_object().expect("obj") {
                if &g[key] != wv {
                    diff.push(format!("  {key}:\n    Rust {}\n    Node {wv}", g[key]));
                }
            }
            fehler = Some(format!("Szenario {n} Schritt {k} {st}:\n{}", diff.join("\n")));
            break;
        }
    }
    drop(sock);
    srv.close();
    fehler
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dv_server_wie_node() {
    let cases: Vec<Value> = DATA.lines().map(|l| serde_json::from_str(l).expect("Zeile")).collect();
    let schritte: usize = cases.iter().map(|c| c["out"].as_array().map_or(0, Vec::len)).sum();
    assert!(cases.len() >= 140 && schritte >= 1800, "Vektoren fehlen ({} Läufe, {schritte} Schritte)", cases.len());
    let nur: Option<usize> = std::env::var("DV_SZENARIO").ok().and_then(|s| s.parse().ok());
    let mut fehler = Vec::new();
    for (n, c) in cases.iter().enumerate() {
        if nur.is_some_and(|x| x != n) {
            continue;
        }
        if let Some(f) = lauf(n, c).await {
            fehler.push(f);
        }
    }
    assert!(fehler.is_empty(), "{} von {} Szenarien weichen ab, erste:\n{}", fehler.len(), cases.len(), fehler[0]);
}

/// Belegter Port: Ersatzport, Zustand und Protokoll wie Node (`modbus_listen_fallback`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn belegter_port_weicht_auf_ersatz_aus() {
    struct E(Fake, u16);
    #[async_trait::async_trait]
    impl DvEnv for E {
        fn cfg(&self) -> dvhub_core::SharedConfig {
            self.0.cfg()
        }
        fn now_ms(&self) -> f64 {
            self.0.now_ms()
        }
        fn state_view(&self) -> Value {
            Value::Null
        }
        fn writes_paused(&self) -> bool {
            false
        }
        fn forced_off(&self) -> Value {
            json!(false)
        }
        async fn commit(&self, _: &[DvStep], _: Instant) -> Result<Value, DvReject> {
            Err(DvReject::Kern)
        }
        fn log(&self, event: &str, data: Value, level: Option<&str>) {
            self.0.log(event, data, level);
        }
        fn set_warning(&self, _: &str, _: Option<String>) {}
        fn on_listen(&self, requested: u16, port: u16, fallback: bool) {
            self.0.calls.lock().expect("Sperre").push(json!(["onModbusListen", requested, port, fallback]));
        }
        fn fallback_port(&self) -> Option<u16> {
            Some(self.1)
        }
    }
    let belegt = std::net::TcpListener::bind("127.0.0.1:0").expect("Port");
    let port = belegt.local_addr().expect("Adresse").port();
    let ersatz = freier_port();
    let fake = Fake {
        cfg: Mutex::new(json!({"modbusListenPort": port, "modbusListenHost": "127.0.0.1"})),
        t: Mutex::new(5.0),
        paused: Mutex::new(false),
        forced_off: Mutex::new(false),
        state: Value::Null,
        calls: Mutex::default(),
        logs: Mutex::default(),
        warnings: Mutex::default(),
    };
    let env = Arc::new(E(fake, ersatz));
    let srv = DvServer::new(env.clone());
    srv.start().await;
    let l = srv.shared().listen.expect("Zustand");
    assert_eq!(l["ok"], true);
    assert_eq!((l["port"].clone(), l["requestedPort"].clone(), l["fallback"].clone()), (json!(ersatz), json!(port), json!(true)));
    assert_eq!(l["code"], "EADDRINUSE");
    assert_eq!(l["error"], json!(format!("listen EADDRINUSE: address already in use 127.0.0.1:{port}")));
    assert_eq!(*env.0.calls.lock().expect("Sperre"), vec![json!(["onModbusListen", port, ersatz, true])]);
    let logs = env.0.logs.lock().expect("Sperre").clone();
    assert_eq!(logs[0][0], "modbus_listen_fallback");
    // Zweites start() lauscht nicht doppelt.
    srv.start().await;
    assert_eq!(env.0.calls.lock().expect("Sperre").len(), 1);
    // Ersatz auch belegt: Fehler gemeldet, kein Lauschen.
    srv.close();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let belegt2 = std::net::TcpListener::bind(("127.0.0.1", ersatz)).expect("Ersatz belegen");
    let srv2 = DvServer::new(env.clone());
    srv2.start().await;
    let l2 = srv2.shared().listen.expect("Zustand");
    assert_eq!((l2["ok"].clone(), l2["code"].clone(), l2["port"].clone()), (json!(false), json!("EADDRINUSE"), json!(port)));
    let last = env.0.logs.lock().expect("Sperre").last().cloned().expect("Protokoll");
    assert_eq!(last[0], "modbus_listen_failed");
    assert_eq!((last[1]["fallbackPort"].clone(), last[1]["fallbackCode"].clone()), (json!(ersatz), json!("EADDRINUSE")));
    drop((belegt, belegt2));
}

/// Ein Sender mit immer neuen unbekannten Befehlen füllt den Speicher nicht (Node behält jede Beschreibung).
#[tokio::test]
async fn merker_unbekannter_befehle_bleiben_begrenzt() {
    let fake = Arc::new(Fake {
        cfg: Mutex::new(json!({})),
        t: Mutex::new(1_796_000_000_000.0),
        paused: Mutex::new(false),
        forced_off: Mutex::new(false),
        state: Value::Null,
        calls: Mutex::default(),
        logs: Mutex::default(),
        warnings: Mutex::default(),
    });
    let srv = DvServer::new(fake.clone());
    let frame = |addr: u16| {
        let mut f = vec![0, 1, 0, 0, 0, 6, 1, 6];
        f.extend(addr.to_be_bytes());
        f.extend([0, 7]);
        f
    };
    let merker = || srv.shared().dv_unknown.expect("angelegt")["seen"].as_object().expect("Objekt").len();
    for a in 100..700 {
        *fake.t.lock().expect("Sperre") += 1.0;
        srv.process_frame(&frame(a), "R").await;
    }
    assert_eq!(merker(), 200);
    let logs = fake.logs.lock().expect("Sperre").len();
    srv.process_frame(&frame(699), "R").await;
    assert_eq!(fake.logs.lock().expect("Sperre").len(), logs + 1, "bekannt: nur modbus_fc6, keine neue Warnung");
    *fake.t.lock().expect("Sperre") += 3_600_000.0;
    srv.process_frame(&frame(700), "R").await;
    assert_eq!(merker(), 1, "abgelaufene weg");
}

/// Plexlog: Betrag (Register 0) und Richtung (Register 1) kommen immer aus derselben Messung.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn netzwert_stammt_aus_einer_messung() {
    let fake = Arc::new(Fake {
        cfg: Mutex::new(json!({})),
        t: Mutex::new(1.0),
        paused: Mutex::new(false),
        forced_off: Mutex::new(false),
        state: Value::Null,
        calls: Mutex::default(),
        logs: Mutex::default(),
        warnings: Mutex::default(),
    });
    let srv = DvServer::new(fake);
    srv.set_poll_regs([2000, 0, 0, 0, 0]);
    let (s2, ende) = (srv.clone(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let e2 = ende.clone();
    let t = std::thread::spawn(move || {
        while !e2.load(std::sync::atomic::Ordering::Relaxed) {
            s2.set_poll_regs([0u16.wrapping_sub(2000), 0xffff, 0, 0, 0]);
            s2.set_poll_regs([2000, 0, 0, 0, 0]);
        }
    });
    for _ in 0..20_000 {
        let r = srv.process_frame(&[0, 1, 0, 0, 0, 6, 1, 3, 0, 0, 0, 2], "R").await.expect("Antwort");
        let v = (u16::from_be_bytes([r[9], r[10]]), u16::from_be_bytes([r[11], r[12]]));
        assert!(v == (2000, 0) || v == (63536, 0xffff), "gemischt: {v:?}");
    }
    ende.store(true, std::sync::atomic::Ordering::Relaxed);
    t.join().expect("Thread");
}

// ---- Fremde Gegenstellen (P18-18) ---------------------------------------------------------------------------------

const T0: f64 = 1_796_000_000_000.0;
const H2: f64 = 7_200_000.0;
const DV: &str = "10.12.0.13:40001";
const FREMD: &str = "192.168.1.137:50000";

fn anlage() -> (Arc<Fake>, Arc<DvServer>) {
    let fake = Arc::new(Fake {
        cfg: Mutex::new(json!({})),
        t: Mutex::new(T0),
        paused: Mutex::new(false),
        forced_off: Mutex::new(false),
        state: Value::Null,
        calls: Mutex::default(),
        logs: Mutex::default(),
        warnings: Mutex::default(),
    });
    let srv = DvServer::new(fake.clone());
    (fake, srv)
}

/// Rahmen mit Adresse und zweitem Wort (FC3/4: Anzahl, FC6: Wert).
fn rahmen(fc: u8, addr: u16, wort: u16) -> Vec<u8> {
    let mut f = vec![0, 1, 0, 0, 0, 6, 1, fc];
    f.extend(addr.to_be_bytes());
    f.extend(wort.to_be_bytes());
    f
}

impl Fake {
    fn warte(&self, ms: f64) {
        *self.t.lock().expect("Sperre") += ms;
    }
    fn warnung(&self) -> Option<String> {
        let w = self.warnings.lock().expect("Sperre");
        w.iter().find(|x| x["id"] == "dv_unknown_command").map(|x| x["message"].as_str().expect("Text").to_owned())
    }
    /// `(Daten, Stufe)` aller `dv_unknown_command`.
    fn unbekannt(&self) -> Vec<(Value, Value)> {
        let l = self.logs.lock().expect("Sperre");
        l.iter().filter(|e| e[0] == "dv_unknown_command").map(|e| (e[1].clone(), e[2].clone())).collect()
    }
}

/// Gültige Lesungen im Abstand `schritt_ms`.
async fn gueltig(env: &Fake, srv: &DvServer, remote: &str, anzahl: usize, schritt_ms: f64) {
    for i in 0..anzahl {
        if i > 0 {
            env.warte(schritt_ms);
        }
        srv.process_frame(&rahmen(3, 0, 2), remote).await;
    }
}

/// Vorfall 23.12.2026: Gerätesuche aus dem Heimnetz mit zwölf Lesungen auf fremde Adressen.
#[tokio::test]
async fn fremde_lese_abfragen_ohne_systemmeldung() {
    let (env, srv) = anlage();
    let suche: [(u8, u16); 12] =
        [(3, 129), (3, 7), (3, 2305), (3, 2818), (4, 10), (4, 12), (4, 55), (4, 64001), (4, 1056), (4, 32768), (4, 32771), (4, 33024)];
    for (fc, addr) in suche {
        env.warte(80.0);
        srv.process_frame(&rahmen(fc, addr, 1), FREMD).await;
    }
    assert_eq!(env.warnung(), None);
    let logs = env.unbekannt();
    assert_eq!(logs.len(), 12);
    for (d, stufe) in logs {
        assert_eq!((d["remote"].clone(), d["foreign"].clone(), stufe), (json!(FREMD), json!(true), json!("info")));
    }
}

#[tokio::test]
async fn erkannter_direktvermarkter_bekommt_systemmeldung_mit_absender() {
    let (env, srv) = anlage();
    gueltig(&env, &srv, DV, 3, 30_000.0).await;
    srv.process_frame(&rahmen(4, 33024, 1), DV).await;
    assert_eq!(
        env.warnung().expect("Meldung"),
        "Der Direktvermarkter (10.12.0.13) hat etwas gesendet, das nicht zum Profil „Plexlog“ passt: Lesen FC4 ab Adresse 33024, 1 Register (außerhalb der Belegung) (30.11.2026, 01:54:20). DVhub hat es nicht umgesetzt. Bitte mit dem Direktvermarkter klären."
    );
    let (d, stufe) = env.unbekannt().remove(0);
    assert_eq!((d.get("foreign"), stufe), (None, json!("warn")));
}

#[tokio::test]
async fn suchlauf_mit_gueltigen_adressen_ist_kein_direktvermarkter() {
    let (env, srv) = anlage();
    gueltig(&env, &srv, FREMD, 30, 30.0).await;
    srv.process_frame(&rahmen(4, 33024, 1), FREMD).await;
    assert_eq!(env.warnung(), None);
}

#[tokio::test]
async fn schwelle_braucht_drei_abfragen_und_60_sekunden() {
    for (anzahl, schritt, erkannt) in [(2, 120_000.0, false), (3, 29_999.0, false), (3, 30_000.0, true)] {
        let (env, srv) = anlage();
        gueltig(&env, &srv, DV, anzahl, schritt).await;
        srv.process_frame(&rahmen(3, 129, 1), DV).await;
        assert_eq!(env.warnung().is_some(), erkannt, "{anzahl} × {schritt}");
    }
}

#[tokio::test]
async fn fremder_schreibversuch_meldet_mit_absender() {
    let (env, srv) = anlage();
    srv.process_frame(&rahmen(6, 100, 7), FREMD).await;
    assert_eq!(
        env.warnung().expect("Meldung"),
        "Ein Gerät im Netz (192.168.1.137) wollte per Modbus etwas schreiben, das nicht zum Profil „Plexlog“ passt: Adresse 100 mit Wert 7 (30.11.2026, 01:53:20). DVhub hat es nicht umgesetzt. Es ist nicht der Direktvermarkter."
    );
    let (d, stufe) = env.unbekannt().remove(0);
    assert_eq!((d["foreign"].clone(), stufe), (json!(true), json!("warn")));
}

#[tokio::test]
async fn meldung_verschwindet_nach_zwei_stunden_trotz_nur_gueltiger_abfragen() {
    let (env, srv) = anlage();
    srv.process_frame(&rahmen(6, 100, 7), FREMD).await;
    env.warte(H2 - 1.0);
    gueltig(&env, &srv, DV, 1, 0.0).await;
    assert!(env.warnung().is_some(), "noch keine zwei Stunden");
    // Fremde Lesungen verlängern die Frist nicht.
    srv.process_frame(&rahmen(3, 129, 1), "192.168.1.140:1").await;
    env.warte(2.0);
    gueltig(&env, &srv, DV, 1, 0.0).await;
    assert_eq!(env.warnung(), None);
}

#[tokio::test]
async fn port_der_gegenstelle_zaehlt_nicht_auch_bei_ipv6() {
    for (ip, anzeige) in [("10.12.0.13", "10.12.0.13"), ("fd00::13", "fd00::13"), ("::ffff:10.12.0.13", "10.12.0.13")] {
        let (env, srv) = anlage();
        for port in [1001, 1002, 1003] {
            gueltig(&env, &srv, &format!("{ip}:{port}"), 1, 0.0).await;
            env.warte(31_000.0);
        }
        srv.process_frame(&rahmen(3, 129, 1), &format!("{ip}:1004")).await;
        let m = env.warnung().expect("Meldung");
        assert!(m.starts_with(&format!("Der Direktvermarkter ({anzeige}) ")), "{m}");
    }
}

/// Nach dem Protokoll einer fremden Lesung bekommt dieselbe Abfrage des Direktvermarkters ihren eigenen Eintrag.
#[tokio::test]
async fn fremder_eintrag_unterdrueckt_den_des_direktvermarkters_nicht() {
    let (env, srv) = anlage();
    gueltig(&env, &srv, DV, 3, 30_000.0).await;
    srv.process_frame(&rahmen(3, 129, 1), FREMD).await;
    srv.process_frame(&rahmen(3, 129, 1), DV).await;
    assert_eq!(env.unbekannt().iter().map(|x| x.1.clone()).collect::<Vec<_>>(), vec![json!("info"), json!("warn")]);
}

/// Höchstens 16 Gegenstellen; wer regelmäßig fragt, bleibt, der am längsten stille fliegt raus.
#[tokio::test]
async fn gemerkte_gegenstellen_sind_begrenzt() {
    let (env, srv) = anlage();
    gueltig(&env, &srv, DV, 3, 30_000.0).await;
    for i in 0..15 {
        env.warte(10.0);
        gueltig(&env, &srv, &format!("192.168.1.{i}:1"), 1, 0.0).await;
    }
    env.warte(10.0);
    gueltig(&env, &srv, DV, 1, 0.0).await;
    env.warte(10.0);
    gueltig(&env, &srv, "192.168.3.1:1", 1, 0.0).await; // 17.: verdrängt 192.168.1.0
    srv.process_frame(&rahmen(3, 129, 1), DV).await;
    assert!(env.warnung().is_some(), "der Direktvermarkter bleibt gemerkt");
    // 20 weitere, ohne dass er fragt: dann ist er vergessen.
    env.warnings.lock().expect("Sperre").clear();
    for i in 0..20 {
        env.warte(10.0);
        gueltig(&env, &srv, &format!("192.168.4.{i}:1"), 1, 0.0).await;
    }
    srv.process_frame(&rahmen(3, 130, 1), DV).await;
    assert_eq!(env.warnung(), None);
}
