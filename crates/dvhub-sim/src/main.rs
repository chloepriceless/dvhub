//! Modbus-TCP-Simulator mit dem Registerbild eines Victron GX (Unit 100) für den Messbetrieb.
//! Werte ändern sich langsam (Sinus), damit Dekodierung und Ableitungen nicht auf Konstanten laufen.
//! FC 3/4 lesen; FC 6/16 werden **abgelehnt** (Ausnahme 1) und gezählt – im Messbetrieb darf
//! nichts schreiben. Optional künstliche Antwortzeit je Anfrage (`--delay-us`), wie ein belasteter GX.
//! `--freeze-t-s T` friert die Zeit der Formeln auf `T` Sekunden ein (Vergleichsbank `dvhub-replay`: zwei Instanzen lesen
//! dieselben Wörter, egal wann sie fragen; gleiche Werte wie `tools/parity/sim.mjs`, Standard dort 1234,5 s).
//!
//!   dvhub-sim --listen 127.0.0.1:5020 [--delay-us 3000] [--stats-every-s 60] [--freeze-t-s 1234.5]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct Stats {
    reads: AtomicU64,
    writes_rejected: AtomicU64,
    conns: AtomicU64,
}

fn reg(addr: u16, t: f64) -> u16 {
    let s = (t / 600.0).sin();
    let c = (t / 97.0).cos();
    let i16w = |v: f64| (v.round() as i32 as i16) as u16;
    match addr {
        820..=822 => i16w(-1200.0 * s + 150.0 * f64::from(addr - 820)),
        842 => i16w(2500.0 * c),
        843 => (50.0 + 30.0 * s).round() as u16,
        850 => (3000.0 + 2000.0 * s).max(0.0).round() as u16,
        808..=813 => (800.0 + 300.0 * c).round() as u16,
        817..=819 => (600.0 + 200.0 * s).round() as u16,
        2716 => 0xffff,
        2717 => (65536.0 - 40.0) as u16,
        2901 => 100,
        2903 => 150,
        2704 => 0xffff,
        2714 => 40,
        2707 => 1,
        2708 => 0,
        2616 | 2618 | 2620 => (2300.0 + 20.0 * s).round() as u16,
        2644 => 5000,
        // GoodWe-Kennung (Modellname „GW10K-ET", 35011–35015, ASCII): damit schaltet das Profil goodwe-et die Schreibwege frei.
        35011 => 0x4757,
        35012 => 0x3130,
        35013 => 0x4b2d,
        35014 => 0x4554,
        // GoodWe „EMS Fallback Mode“: ohne 3 oder 10 steuert DVhub nicht.
        47505 => 10,
        _ => 0,
    }
}

/// Eine Zeile je abgelehntem Schreibversuch (Bank: Register, Werte, Reihenfolge); Format gleich `tools/parity/sim.mjs`.
fn write_log_line(fc: u8, unit: u8, pdu: &[u8]) -> String {
    let hex: String = pdu.iter().map(|b| format!("{b:02x}")).collect();
    format!("SCHREIBVERSUCH fc={fc} unit={unit} pdu={hex}")
}

async fn serve(mut sock: tokio::net::TcpStream, st: Arc<Stats>, start: Instant, delay: Duration, freeze: Option<f64>) {
    let _ = sock.set_nodelay(true);
    let mut buf = [0u8; 260];
    loop {
        let mut head = [0u8; 7];
        if sock.read_exact(&mut head).await.is_err() {
            return;
        }
        let len = usize::from(u16::from_be_bytes([head[4], head[5]]));
        if !(2..=254).contains(&len) || sock.read_exact(&mut buf[..len - 1]).await.is_err() {
            return;
        }
        let fc = buf[0];
        let (tid, unit) = ([head[0], head[1]], head[6]);
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let mut out = Vec::with_capacity(260);
        out.extend_from_slice(&tid);
        out.extend_from_slice(&[0, 0]);
        if fc == 3 || fc == 4 {
            let addr = u16::from_be_bytes([buf[1], buf[2]]);
            let qty = u16::from_be_bytes([buf[3], buf[4]]).min(125);
            let t = freeze.unwrap_or_else(|| start.elapsed().as_secs_f64());
            out.extend_from_slice(&(3 + 2 * qty).to_be_bytes());
            out.extend_from_slice(&[unit, fc, (2 * qty) as u8]);
            for i in 0..qty {
                out.extend_from_slice(&reg(addr.wrapping_add(i), t).to_be_bytes());
            }
            st.reads.fetch_add(1, Ordering::Relaxed);
        } else {
            out.extend_from_slice(&3u16.to_be_bytes());
            out.extend_from_slice(&[unit, fc | 0x80, 1]);
            if matches!(fc, 5 | 6 | 15 | 16 | 22 | 23) {
                st.writes_rejected.fetch_add(1, Ordering::Relaxed);
                eprintln!("{}", write_log_line(fc, unit, &buf[..len - 1]));
            }
        }
        if sock.write_all(&out).await.is_err() {
            return;
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let mut listen = "127.0.0.1:5020".to_string();
    let mut delay_us = 0u64;
    let mut every = 60u64;
    let mut freeze: Option<f64> = None;
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        match k.as_str() {
            "--listen" => listen = a.next().unwrap_or(listen),
            "--delay-us" => delay_us = a.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            "--stats-every-s" => every = a.next().and_then(|v| v.parse().ok()).unwrap_or(60),
            "--freeze-t-s" => match a.next().and_then(|v| v.parse::<f64>().ok()).filter(|t| t.is_finite()) {
                Some(t) => freeze = Some(t),
                None => {
                    eprintln!("dvhub-sim: --freeze-t-s braucht eine endliche Zahl (Sekunden)");
                    std::process::exit(2);
                }
            },
            _ => {
                eprintln!("dvhub-sim --listen HOST:PORT [--delay-us N] [--stats-every-s N] [--freeze-t-s T]");
                std::process::exit(2);
            }
        }
    }
    let l = TcpListener::bind(&listen).await?;
    match freeze {
        Some(t) => eprintln!("dvhub-sim lauscht auf {listen}, Antwortzeit {delay_us} µs, Zeit eingefroren auf {t} s"),
        None => eprintln!("dvhub-sim lauscht auf {listen}, Antwortzeit {delay_us} µs"),
    }
    let st = Arc::new(Stats { reads: AtomicU64::new(0), writes_rejected: AtomicU64::new(0), conns: AtomicU64::new(0) });
    let start = Instant::now();
    let st2 = st.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_secs(every.max(1)));
        iv.tick().await;
        loop {
            iv.tick().await;
            println!(
                "{{\"t_s\":{},\"reads\":{},\"writes_rejected\":{},\"conns\":{}}}",
                start.elapsed().as_secs(),
                st2.reads.load(Ordering::Relaxed),
                st2.writes_rejected.load(Ordering::Relaxed),
                st2.conns.load(Ordering::Relaxed)
            );
        }
    });
    loop {
        let (s, _) = l.accept().await?;
        st.conns.fetch_add(1, Ordering::Relaxed);
        tokio::spawn(serve(s, st.clone(), start, Duration::from_micros(delay_us), freeze));
    }
}

#[cfg(test)]
mod tests {
    use super::{reg, write_log_line};

    #[test]
    fn schreibzeile_mit_pdu_hex() {
        assert_eq!(write_log_line(6, 100, &[6, 0x0a, 0x8c, 0xff, 0xd8]), "SCHREIBVERSUCH fc=6 unit=100 pdu=060a8cffd8");
    }

    /// Gleiche Wörter wie `tools/parity/sim.mjs` `reg(addr, 1234.5)` (Node 22, 08.12.2026).
    #[test]
    fn eingefrorene_zeit_wie_sim_mjs() {
        let node: [(u16, u16); 16] = [
            (820, 64475),
            (821, 64625),
            (822, 64775),
            (842, 2468),
            (843, 77),
            (850, 4768),
            (808, 1096),
            (817, 777),
            (2616, 2318),
            (2716, 65535),
            (2717, 65496),
            (2901, 100),
            (2644, 5000),
            (35011, 0x4757),
            (35014, 0x4554),
            (999, 0),
        ];
        for (addr, want) in node {
            assert_eq!(reg(addr, 1234.5), want, "Register {addr}");
        }
    }
}
