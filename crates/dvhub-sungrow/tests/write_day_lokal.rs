//! Tages-Schreibbudget des Sungrow-EMS wechselt um Mitternacht Ortszeit des Prozesses (Node `writeDayBucket`,
//! sungrow.js:1769: `new Date(now()).toDateString()` = lokaler Tag der Prozess-Zeitzone (`TZ`), NICHT
//! `schedule.timezone`; Schlüssel z. B. `Mon Dec 14 2026`). Eigene Testdatei: setzt `TZ` und `DVHUB_SUNGROW_RUN_DIR`.

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use dvhub_core::{Clock, Ctx};
use dvhub_sungrow::sungrow::ems::{BusError, Conn, EmsBus};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

struct StubBus;

#[async_trait::async_trait]
impl EmsBus for StubBus {
    async fn read(&self, _: &Conn, _: u8, _: u16, _: u16) -> Result<Vec<u16>, BusError> {
        Err(BusError::new("nie gelesen"))
    }
}

fn mkdir755(p: &std::path::Path) {
    std::fs::create_dir_all(p).expect("Ordner");
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).expect("Modus");
}

/// Zähler laut `/run`-Datei mit dem Tagesschlüssel `key` bei der Uhrzeit `t` (ms); liefert `writesToday.mode13050`.
async fn zaehler_bei(t: i64, key: &str) -> Value {
    use std::os::unix::ffi::OsStrExt;
    let root = std::env::temp_dir().join(format!("dvhub-p07-lokal-{}-{t}-{}", std::process::id(), key.len()));
    let _ = std::fs::remove_dir_all(&root);
    let (data, run) = (root.join("daten"), root.join("run"));
    mkdir755(&root);
    mkdir755(&data);
    mkdir755(&run);
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("DVHUB_SUNGROW_RUN_DIR", &run);
    }
    std::fs::create_dir_all(root.join("hersteller")).expect("Ordner");
    let src = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/hersteller/sungrow.json");
    std::fs::copy(src, root.join("hersteller/sungrow.json")).expect("Profil");
    let cfg_json = json!({ "manufacturer": "sungrow", "updateChannel": "dev", "victron": { "host": "192.0.2.50" } });
    std::fs::write(root.join("config.json"), cfg_json.to_string()).expect("config");
    let l = dvhub_config::load::load_config_file_at(root.join("config.json"), t).expect("laden");
    let paths = dvhub_core::paths::Paths {
        config: root.join("config.json"),
        data_dir: data.clone(),
        public_dir: root.clone(),
        profiles_dir: root.join("hersteller"),
    };
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(t)) as Arc<dyn Clock>, paths);
    let env = dvhub_sungrow::service::CtxEmsEnv::new(ctx.clone());
    let (master, _slave) = dvhub_sungrow::service::build_pair(&ctx, env, Arc::new(StubBus));
    let bid = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").expect("Linux").trim().to_string();
    let ek = dvhub_sungrow::sungrow::endpoint_key_of(ctx.config.effective().pointer("/victron").unwrap_or(&Value::Null));
    let mut h = Sha256::new();
    h.update(std::fs::canonicalize(&data).expect("realpath").as_os_str().as_bytes());
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let file = run.join(format!("writeday-{}.json", &hex[..12]));
    let payload = json!({ "bootId": bid, "endpointKey": ek, "key": key, "regs": { "13049": 3 } });
    std::fs::write(&file, format!("{payload}\n")).expect("Datei");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("Modus");
    let st = master.status().await;
    let _ = std::fs::remove_dir_all(&root);
    st.pointer("/writesToday/mode13050").cloned().unwrap_or(Value::Null)
}

#[tokio::test]
async fn schreibbudget_wechselt_um_mitternacht_ortszeit() {
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("TZ", "Europe/Berlin");
    }
    // 2026-12-13 22:30 UTC = 23:30 MEZ (So 13.12.) und 23:30 UTC = 00:30 MEZ (Mo 14.12.).
    let (vor, nach) = (1_797_201_000_000_i64, 1_797_204_600_000_i64);
    assert_eq!(zaehler_bei(vor, "Sun Dec 13 2026").await, json!(3), "23:30 Ortszeit: noch der 13.12.");
    assert_eq!(zaehler_bei(nach, "Sun Dec 13 2026").await, json!(0), "00:30 Ortszeit: neuer Tag, Zähler beginnt neu");
    assert_eq!(zaehler_bei(nach, "Mon Dec 14 2026").await, json!(3), "00:30 Ortszeit: der 14.12.");
    // Sommerzeit (MESZ = UTC+2): 2026-07-14 22:30 UTC = 00:30 MESZ am Mi 15.07.
    assert_eq!(zaehler_bei(1_784_068_200_000, "Wed Jul 15 2026").await, json!(3));
    // Das Ereignis „schedule.timezone“ spielt keine Rolle: Node nimmt die Zone des Prozesses.
}
