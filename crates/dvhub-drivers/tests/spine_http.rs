//! SPiNE-HTTP-Netzzähler (EnergyLink One) wie `pollMeter()` in polling.js @ 84694cce: `GET /rpc/EM.GetStatus`,
//! gelesen über den echten Poll-Takt gegen eine HTTP-Attrappe auf 127.0.0.1.

use dvhub_config::EffectiveConfig;
use dvhub_drivers::plan::build_plan;
use dvhub_drivers::poller::{Poller, RegisterSource};
use dvhub_io::modbus::ReadRequest;
use dvhub_types::FakeClock;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Clone, Default)]
struct Fake;

impl RegisterSource for Fake {
    #[allow(clippy::manual_async_fn)]
    fn read(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        async move { Ok(vec![1; usize::from(req.quantity)]) }
    }
}

/// Eine Antwort je Verbindung: (Status, Körper) oder `None` = nie antworten. Gibt Adresse und Pfadliste zurück.
async fn attrappe(antworten: Vec<Option<(u16, String)>>) -> (String, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", l.local_addr().expect("addr"));
    let pfade = Arc::new(Mutex::new(Vec::new()));
    let p2 = pfade.clone();
    tokio::spawn(async move {
        let mut i = 0;
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            let a = antworten.get(i.min(antworten.len() - 1)).cloned().flatten();
            i += 1;
            let p3 = p2.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let kopf = String::from_utf8_lossy(&buf[..n]).to_string();
                p3.lock().expect("lock").push(kopf.lines().next().unwrap_or("").to_string());
                match a {
                    Some((st, body)) => {
                        let r = format!(
                            "HTTP/1.1 {st} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = s.write_all(r.as_bytes()).await;
                        let _ = s.shutdown().await;
                    }
                    None => tokio::time::sleep(std::time::Duration::from_secs(30)).await,
                }
            });
        }
    });
    (base, pfade)
}

fn cfg(base: &str, means: &str, timeout_ms: Option<u64>) -> EffectiveConfig {
    let mut prof: serde_json::Value = serde_json::from_str(include_str!("../../../testdata/hersteller/victron.json")).expect("p");
    prof["victron"]["host"] = "192.0.2.1".into();
    prof["manufacturer"] = "victron".into();
    prof["meterPollMs"] = 2000.into();
    prof["gridPositiveMeans"] = means.into();
    prof["meter"] = serde_json::json!({ "readType": "spine-http", "baseUrl": format!("{base}/") });
    if let Some(t) = timeout_ms {
        prof["meter"]["timeoutMs"] = t.into();
    }
    EffectiveConfig::new(prof)
}

fn poller(c: &EffectiveConfig) -> Poller<Fake, FakeClock> {
    Poller::new(build_plan(c).expect("plan"), Fake, FakeClock::new(5_000))
}

const EM: &str = r#"{"total_act_power":1234.6,"a_act_power":400.4,"b_act_power":-0.2,"c_act_power":"434.5","a_voltage":231.26,"b_voltage":0,"c_voltage":229.9,"freq":0,"b_freq":50.014}"#;

#[tokio::test]
async fn liefert_werte_bezug_positiv_und_netzspannung() {
    let (base, pfade) = attrappe(vec![Some((200, EM.into()))]).await;
    let mut p = poller(&cfg(&base, "grid_import", None));
    p.poll_once().await;
    p.settle().await;
    assert!(p.meter.ok, "{:?}", p.meter.error);
    assert_eq!(p.meter.grid_total_w, Some(1235.0));
    assert_eq!(p.meter.grid_l1_w, Some(400.0));
    assert_eq!(p.meter.grid_l2_w, Some(0.0));
    assert!(p.meter.grid_l2_w.is_some_and(|x| x.is_sign_positive()), "kein -0");
    assert_eq!(p.meter.grid_l3_w, Some(435.0));
    assert_eq!(p.meter.raw, vec![Some(1234.6), Some(400.4), Some(-0.2), Some(434.5)]);
    assert_eq!(p.meter.updated_at, Some(5_000));
    assert_eq!(p.meter.consecutive_errors, 0);
    assert_eq!(p.dv_regs[0], 1235);
    assert_eq!(pfade.lock().expect("lock")[0], "GET /rpc/EM.GetStatus HTTP/1.1");
    let gv = p.victron.grid_voltage.clone().expect("Netzspannung aus dem Zähler");
    assert_eq!((gv.l1, gv.l2, gv.l3), (Some(231.3), None, Some(229.9)));
    assert_eq!(gv.frequency_hz, Some(50.01));
    assert_eq!(gv.source.as_deref(), Some("spine_http"));
    assert_eq!(gv.updated_at, Some(5_000));
}

#[tokio::test]
async fn einspeise_konvention_kehrt_das_vorzeichen_um() {
    let (base, _) = attrappe(vec![Some((200, EM.into()))]).await;
    let mut p = poller(&cfg(&base, "feed_in", None));
    p.poll_once().await;
    assert_eq!(p.meter.grid_total_w, Some(-1235.0));
    assert_eq!(p.meter.grid_l1_w, Some(-400.0));
    assert_eq!(p.meter.grid_l2_w, Some(0.0));
    assert!(p.meter.grid_l2_w.is_some_and(|x| x.is_sign_positive()), "−0 wird zu 0");
    assert_eq!(p.dv_regs[0], 0xFB2D, "u16(-1235)");
    assert_eq!(p.dv_regs[1], 0xffff);
}

#[tokio::test]
async fn http_fehler_und_fehlende_summe_sind_zaehlerfehler_mit_backoff() {
    let (base, _) = attrappe(vec![
        Some((200, EM.into())),
        Some((503, "{}".into())),
        Some((200, r#"{"a_act_power":5}"#.into())),
        Some((200, "null".into())),
    ])
    .await;
    let mut p = poller(&cfg(&base, "grid_import", None));
    p.poll_once().await;
    assert!(p.meter.ok);
    p.poll_once().await;
    assert!(!p.meter.ok);
    assert_eq!(p.meter.error.as_deref(), Some("spine meter: HTTP 503"));
    assert_eq!(p.meter.consecutive_errors, 1);
    // der alte Wert bleibt stehen (Node ändert die Werte im Fehlerzweig nicht)
    assert_eq!(p.meter.grid_total_w, Some(1235.0));
    p.poll_once().await;
    assert_eq!(p.meter.error.as_deref(), Some("spine meter: total power missing/NaN"));
    assert_eq!(p.meter.consecutive_errors, 2);
    p.poll_once().await;
    assert_eq!(p.meter.error.as_deref(), Some("spine meter: total power missing/NaN"));
    assert_eq!(p.meter.consecutive_errors, 3);
    // Erfolg setzt Fehlerzähler zurück
    let (base2, _) = attrappe(vec![Some((200, EM.into()))]).await;
    let mut q = poller(&cfg(&base2, "grid_import", None));
    q.meter.consecutive_errors = 4;
    q.poll_once().await;
    assert_eq!(q.meter.consecutive_errors, 0);
    assert!(q.meter.next_retry_at.is_some());
}

#[tokio::test]
async fn keine_antwort_nach_timeout_und_verbindung_verweigert() {
    let (base, _) = attrappe(vec![None]).await;
    let mut p = poller(&cfg(&base, "grid_import", Some(150)));
    p.poll_once().await;
    assert!(!p.meter.ok);
    assert_eq!(p.meter.error.as_deref(), Some("This operation was aborted"));
    assert_eq!(p.meter.consecutive_errors, 1);

    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let tot = format!("http://{}", l.local_addr().expect("addr"));
    drop(l);
    let mut q = poller(&cfg(&tot, "grid_import", None));
    q.poll_once().await;
    assert_eq!(q.meter.error.as_deref(), Some("fetch failed"));
    assert_eq!(q.meter.consecutive_errors, 1);
}

/// Befund P1 03-aktoren: `total_act_power: null` (oder Bool/Text ohne Zahl) ist ein Lesefehler, kein Bezug von 0 W
/// (`Number(null)` = 0 ließ die Bezugsbegrenzung und die DV-Register auf 0 laufen).
#[tokio::test]
async fn summe_null_oder_ohne_zahl_ist_zaehlerfehler() {
    for roh in [
        r#"{"total_act_power":null,"a_act_power":4200}"#,
        r#"{"total_act_power":true}"#,
        r#"{"total_act_power":""}"#,
        r#"{"total_act_power":[]}"#,
    ] {
        let (base, _) = attrappe(vec![Some((200, EM.into())), Some((200, roh.into()))]).await;
        let mut p = poller(&cfg(&base, "grid_import", None));
        p.poll_once().await;
        assert!(p.meter.ok);
        p.poll_once().await;
        assert!(!p.meter.ok, "{roh}");
        assert_eq!(p.meter.error.as_deref(), Some("spine meter: total power missing/NaN"), "{roh}");
        assert_eq!(p.meter.grid_total_w, Some(1235.0), "{roh}: alter Wert bleibt");
    }
    // Zahl als Text bleibt gültig (Number("12") = 12).
    let (base, _) = attrappe(vec![Some((200, r#"{"total_act_power":"12"}"#.into()))]).await;
    let mut p = poller(&cfg(&base, "grid_import", None));
    p.poll_once().await;
    assert!(p.meter.ok);
    assert_eq!(p.meter.grid_total_w, Some(12.0));
}

/// Befund P1 03-aktoren (Sungrow-SoC-Schutz): Der Prüfzustand des Master-Ladestands gehört dem Dienst, nicht dem je
/// Konfig neu gebauten Poller (Node: ein Poller, `ctx.sungrowSocGuard`). Nur die Verdrahtung ist hier geprüft; den Ablauf
/// über zwei Poller prüft `sungrow_soc_schutz_neuaufbau.rs`.
#[tokio::test]
async fn soc_pruefzustand_laesst_sich_ueber_pollerwechsel_teilen() {
    let guard: std::sync::Arc<std::sync::Mutex<dvhub_drivers::sungrow::SocGuard>> = Default::default();
    guard.lock().expect("lock").check("master", Some(10.0), 1_000.0);
    let (base, _) = attrappe(vec![]).await;
    let mut p = poller(&cfg(&base, "grid_import", None));
    p.share_soc_guard(guard.clone(), std::time::Instant::now());
    assert!(std::sync::Arc::ptr_eq(&p.soc_guard_handle(), &guard));
    // Der Sprung 10 % → 90 % binnen einer Sekunde bleibt für den geteilten Zustand unplausibel.
    let chk = p.soc_guard_handle().lock().expect("lock").check("master", Some(90.0), 2_000.0);
    assert!(chk.uncertain);
}

/// Befund P2 03-aktoren: Eine riesige Antwort des Zählers wird nicht ganz in den Speicher gelesen (Obergrenze 1 MiB),
/// sondern ist ein Zählerfehler.
#[tokio::test]
async fn riesige_antwort_ist_zaehlerfehler() {
    let gross = format!(r#"{{"total_act_power":5,"pad":"{}"}}"#, "x".repeat(2_000_000));
    let (base, _) = attrappe(vec![Some((200, EM.into())), Some((200, gross))]).await;
    let mut p = poller(&cfg(&base, "grid_import", None));
    p.poll_once().await;
    assert!(p.meter.ok);
    p.poll_once().await;
    assert!(!p.meter.ok);
    assert_eq!(p.meter.error.as_deref(), Some("spine meter: Antwort zu groß"));
    assert_eq!(p.meter.grid_total_w, Some(1235.0));
}
