//! Zwei gleichzeitige Öffnungen dürfen nur einen Prozess starten.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::support_tunnel::{SupportTunnel, TunnelSys};
use dvhub_ops::vpn_manager::Child;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Sys {
    spawns: Arc<AtomicUsize>,
}
#[async_trait::async_trait]
impl TunnelSys for Sys {
    fn bin_exists(&self, p: &str) -> bool {
        p == "/usr/bin/ssh"
    }
    fn read_proc(&self, _p: &str) -> Option<String> {
        None
    }
    fn spawn(&self, _b: &str, _a: &[String]) -> Result<Child, String> {
        self.spawns.fetch_add(1, Ordering::SeqCst);
        // Das Zeitfenster zwischen „kein Prozess“ und „Prozess gemerkt“ weit aufmachen.
        std::thread::sleep(std::time::Duration::from_millis(150));
        let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Ok(Child { pid: Some(4242), events: rx, kill: Arc::new(|_s: &str| {}) })
    }
    async fn systemctl(&self, _a: &str) -> Result<(), String> {
        Err("nicht im Prozess-Modus".into())
    }
    fn unit_mode(&self) -> bool {
        false
    }
    fn is_alive(&self, _p: i64) -> bool {
        false
    }
    fn boot_id(&self) -> Option<String> {
        None
    }
    fn run_dir(&self) -> Option<PathBuf> {
        None
    }
    fn in_container(&self) -> bool {
        false
    }
    fn sshd_ready(&self) -> bool {
        false
    }
    async fn sleep(&self, _ms: u64) {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gleichzeitiges_oeffnen_startet_nur_einen_prozess() {
    let dir = std::env::temp_dir().join(format!("dvhub-betrieb-tun-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let sup = dir.join("support");
    std::fs::create_dir_all(&sup).unwrap();
    std::fs::write(dir.join("appliance-id"), "Box-0001\n").unwrap();
    std::fs::write(sup.join("relay_id_ed25519"), "ATTRAPPE\n").unwrap();
    std::fs::write(
        sup.join("relay.json"),
        r#"{"host":"support.dvhub.de","port":47821,"user":"dvhub-support","shellPort":49001,"webPort":49002}"#,
    )
    .unwrap();
    let mut l = dvhub_core::empty_config(dir.join("config.json"));
    l.raw_config = json!({});
    l.effective_config = json!({});
    let mut paths = Paths::for_tests(&dir);
    paths.data_dir = dir.clone();
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(1_796_726_400_000)), paths);
    let spawns = Arc::new(AtomicUsize::new(0));
    let tun = SupportTunnel::new(ctx, Arc::new(Sys { spawns: spawns.clone() }));
    let a = json!({ "actor_ip": "10.0.0.1" });
    let (t1, t2) = (tun.clone(), tun.clone());
    let (a1, a2) = (a.clone(), a.clone());
    let h1 = tokio::spawn(async move { t1.open(&json!(30), Some(&a1)).await });
    let h2 = tokio::spawn(async move { t2.open(&json!(30), Some(&a2)).await });
    let (r1, r2) = (h1.await.unwrap(), h2.await.unwrap());
    assert_eq!(spawns.load(Ordering::SeqCst), 1, "{r1} {r2}");
    let open_ok = |r: &Value| r["ok"] == json!(true);
    assert!(open_ok(&r1) && open_ok(&r2), "{r1} {r2}");
    let _ = std::fs::remove_dir_all(&dir);
}
