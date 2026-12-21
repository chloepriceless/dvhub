//! Zweite Ablage des Tages-Schreibzählers in `/run` (P07-10, Node `createWriteDayMirror`,
//! `services/inverter/sungrow-forced-guard.js` @84694cce Zeilen 168–213) und ihre Verdrahtung in `service::build_pair`.
//! Hier gibt es kein Binär- oder Protokollformat (JSON-Datei + POSIX-Modi), die Tests schreiben die Datei deshalb mit
//! `serde_json` + Standardbibliothek. `tempfile` steht nicht im Workspace: die Testordner liegen unter
//! `std::env::temp_dir()` mit Prozess-ID + Zähler und werden am Ende entfernt.

use std::collections::BTreeMap;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dvhub_sungrow::sungrow::ems::{BusError, Conn, EmsBus, WriteDayMirror};
use dvhub_sungrow::write_day_mirror::FileWriteDayMirror;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Wanduhr der Test-Uhr (wie `tests/common`).
const T0: i64 = 1_000_000;

static N: AtomicUsize = AtomicUsize::new(0);

/// Eigener Testordner unter `temp_dir()` (Prozess-ID + Zähler); am Ende mit `remove_dir_all` wieder entfernen.
fn mkcase(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("dvhub-p07-wd-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    mkdir755(&root);
    root
}

/// Ordner anlegen, wie der echte `/run`-Ordner: nur der Eigentümer darf schreiben (`load` lehnt `mode & 0o022` ab).
fn mkdir755(p: &Path) {
    std::fs::create_dir_all(p).expect("Ordner");
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).expect("Modus");
}

fn fixed_boot(id: &'static str) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
    let id = id.to_string();
    Arc::new(move || Some(id.clone()))
}

/// Erwarteter Dateiname: `writeday-<sha256(realpath)[0..12]>.json` (Node `instanceId`).
fn expect_name(data: &Path) -> String {
    let real = std::fs::canonicalize(data).expect("realpath");
    let mut h = Sha256::new();
    h.update(real.as_os_str().as_bytes());
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("writeday-{}.json", &hex[..12])
}

fn regs() -> BTreeMap<String, u64> {
    BTreeMap::from([("0".to_string(), 0), ("1".to_string(), 7), ("99999".to_string(), 9_007_199_254_740_991)])
}

/// (a) save→load gibt dieselben Register zurück.
#[test]
fn save_und_load_liefern_dieselben_register() {
    let root = mkcase("a");
    let data = root.join("daten");
    let run = root.join("run");
    mkdir755(&data);
    mkdir755(&run);
    let m = FileWriteDayMirror::with(data.clone(), run.clone(), fixed_boot("b1"));
    let regs = regs();
    assert!(m.save("ep", "tag", &regs));
    assert_eq!(m.load("ep", "tag"), regs);
    let _ = std::fs::remove_dir_all(&root);
}

/// (b) Anderer bootId, anderer endpointKey oder anderer key → leer. Ohne boot_id oder leerem endpointKey: save `false`.
#[test]
fn fremde_boot_kennung_endpoint_oder_schluessel_gibt_leer() {
    let root = mkcase("b");
    let data = root.join("daten");
    let run = root.join("run");
    mkdir755(&data);
    mkdir755(&run);
    let m = FileWriteDayMirror::with(data.clone(), run.clone(), fixed_boot("b1"));
    assert!(m.save("ep1", "k1", &regs()));
    assert!(m.load("ep2", "k1").is_empty(), "anderer endpointKey zählt nicht");
    assert!(m.load("ep1", "k2").is_empty(), "anderer Tag (key) zählt nicht");
    let m2 = FileWriteDayMirror::with(data.clone(), run.clone(), fixed_boot("b2"));
    assert!(m2.load("ep1", "k1").is_empty(), "anderer Systemstart zählt nicht");
    // Node `save`: `if (!file || !b || !endpointKey) return false`.
    let kein_boot: Arc<dyn Fn() -> Option<String> + Send + Sync> = Arc::new(|| None);
    let m3 = FileWriteDayMirror::with(data.clone(), run.clone(), kein_boot);
    assert!(!m3.save("ep1", "k1", &regs()));
    assert!(!m.save("", "k1", &regs()), "leerer endpointKey schreibt nichts");
    let _ = std::fs::remove_dir_all(&root);
}

/// (c) Datei mit Modus 0o666 bzw. Ordner 0o777 → leer (nur dvhub-Beschreibung zählt, Node).
#[test]
fn fremd_beschreibbare_datei_oder_ordner_gibt_leer() {
    let root = mkcase("c");
    let data = root.join("daten");
    let run = root.join("run");
    mkdir755(&data);
    mkdir755(&run);
    let m = FileWriteDayMirror::with(data.clone(), run.clone(), fixed_boot("b1"));
    let regs = regs();
    assert!(m.save("ep", "tag", &regs));
    let file = run.join(expect_name(&data));
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).expect("Modus");
    assert!(m.load("ep", "tag").is_empty(), "für Gruppe/Andere beschreibbare Datei zählt nicht");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("Modus");
    assert_eq!(m.load("ep", "tag"), regs, "0o600 zählt wieder");
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o777)).expect("Modus");
    assert!(m.load("ep", "tag").is_empty(), "für Gruppe/Andere beschreibbarer Ordner zählt nicht");
    let _ = std::fs::remove_dir_all(&root);
}

/// (d) Ungültige Register (Schlüssel „abc"/„123456", negativer, gebrochener und zu großer Wert) fallen raus, gültige bleiben.
#[test]
fn ungueltige_register_fallen_raus_gueltige_bleiben() {
    let root = mkcase("d");
    let data = root.join("daten");
    let run = root.join("run");
    mkdir755(&data);
    mkdir755(&run);
    let m = FileWriteDayMirror::with(data.clone(), run.clone(), fixed_boot("b1"));
    let file = run.join(expect_name(&data));
    let payload = json!({
        "bootId": "b1", "endpointKey": "ep", "key": "tag",
        "regs": { "abc": 1, "123456": 1, "1": -1, "2": 1.5, "3": 7, "4": 9_007_199_254_740_992_u64, "00007": 9 }
    });
    std::fs::write(&file, format!("{payload}\n")).expect("Datei");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("Modus");
    assert_eq!(
        m.load("ep", "tag"),
        BTreeMap::from([("00007".to_string(), 9), ("3".to_string(), 7)]),
        "nur /\\d{{1,5}}$/-Schlüssel mit sicherer, nicht-negativer ganzer Zahl bleiben"
    );
    // kaputte Hülle (regs kein Objekt) → leer.
    std::fs::write(&file, json!({ "bootId": "b1", "endpointKey": "ep", "key": "tag", "regs": "x" }).to_string()).expect("Datei");
    assert!(m.load("ep", "tag").is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

/// Node `Number.isSafeInteger(n) && n >= 0` (sungrow-forced-guard.js:219): ganzzahlige JSON-Werte mit
/// Dezimalpunkt (z. B. `2.0`) zählen wie `2`; `1.5`, negative und ≥ 2^53-Werte fallen raus. Leere Boot-Kennung:
/// save `false` (Doc-Kommentar: „fehlt sie oder ist sie leer, gilt 'kein Boot'“). Vor der Behebung rot: `as_u64`
/// verwirft `2.0` und `Some("")`-boot_id wurde geschrieben.
#[test]
fn ganzzahlige_float_werte_zaehlen_leere_boot_kennung_schreibt_nicht() {
    let root = mkcase("safeint");
    let data = root.join("daten");
    let run = root.join("run");
    mkdir755(&data);
    mkdir755(&run);
    let m = FileWriteDayMirror::with(data.clone(), run.clone(), fixed_boot("b1"));
    let file = run.join(expect_name(&data));
    let payload = json!({
        "bootId": "b1", "endpointKey": "ep", "key": "tag",
        "regs": {
            "7": 2.0,
            "11": 9_007_199_254_740_991_u64,
            "8": 1.5,
            "9": -1,
            "10": 9_007_199_254_740_992_u64,
            "0": 0
        }
    });
    std::fs::write(&file, format!("{payload}\n")).expect("Datei");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("Modus");
    assert_eq!(
        m.load("ep", "tag"),
        BTreeMap::from([("0".to_string(), 0), ("11".to_string(), 9_007_199_254_740_991), ("7".to_string(), 2)]),
        "Number.isSafeInteger zählt 2.0 wie 2, wirft aber 1.5, negatives und 2^53 weg"
    );
    // Leere Boot-Kennung wie Node `!b` (sungrow-forced-guard.js:197): save `false`, nichts geschrieben.
    let leer: Arc<dyn Fn() -> Option<String> + Send + Sync> = Arc::new(|| Some(String::new()));
    let m2 = FileWriteDayMirror::with(data.clone(), run.clone(), leer);
    assert!(!m2.save("ep", "tag", &regs()), "leere boot_id schreibt nichts");
    let _ = std::fs::remove_dir_all(&root);
}

/// (e) Dateiname = `writeday-<sha256(realpath)[0..12]>.json`, gleich für Pfad mit Schrägstrich am Ende und über Symlink.
#[test]
fn dateiname_aus_realpfad_gleich_fuer_schraegstrich_und_symlink() {
    let root = mkcase("e");
    let data = root.join("daten");
    let run = root.join("run");
    mkdir755(&data);
    mkdir755(&run);
    let name = expect_name(&data);
    let regs = regs();
    let m1 = FileWriteDayMirror::with(data.clone(), run.clone(), fixed_boot("b1"));
    assert!(m1.save("ep", "tag", &regs));
    let link = root.join("link");
    std::os::unix::fs::symlink(&data, &link).expect("Symlink");
    let m2 = FileWriteDayMirror::with(format!("{}/", data.display()), run.clone(), fixed_boot("b1"));
    assert!(m2.save("ep", "tag", &regs));
    let m3 = FileWriteDayMirror::with(link.clone(), run.clone(), fixed_boot("b1"));
    assert!(m3.save("ep", "tag", &regs));
    let entries: Vec<String> =
        std::fs::read_dir(&run).expect("read_dir").map(|e| e.expect("Eintrag").file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(entries, vec![name.clone()], "Schrägstrich am Ende und Symlink ergeben denselben Namen");
    let id = name.strip_prefix("writeday-").and_then(|s| s.strip_suffix(".json")).expect("Format");
    assert_eq!(id.len(), 12);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    // Datenordner fehlt → kein Pfad → save `false` / load leer.
    let fehlt = root.join("fehlt");
    let m4 = FileWriteDayMirror::with(fehlt, run.clone(), fixed_boot("b1"));
    assert!(!m4.save("ep", "tag", &regs));
    assert!(m4.load("ep", "tag").is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

/// (f) Die gespeicherte Datei hat Modus 0o600 (Node `fs.chmodSync(tmp, 0o600)`), die `.tmp` bleibt nicht liegen.
#[test]
fn gespeicherte_datei_hat_modus_0600() {
    let root = mkcase("f");
    let data = root.join("daten");
    let run = root.join("run");
    mkdir755(&data);
    mkdir755(&run);
    let m = FileWriteDayMirror::with(data.clone(), run.clone(), fixed_boot("b1"));
    assert!(m.save("ep", "tag", &regs()));
    let file = run.join(expect_name(&data));
    let md = std::fs::symlink_metadata(&file).expect("Statistik");
    assert_eq!(md.permissions().mode() & 0o777, 0o600);
    let tmp = run.join(format!("{}.tmp", file.file_name().expect("Name").to_string_lossy()));
    assert!(!tmp.exists(), "nach dem Rename liegt keine .tmp-Datei");
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------------------------------------------------
// (g) Verdrahtung

/// Bus, den niemand zum Lesen braucht (der Mirror ist reines Datei-I/O).
struct StubBus;

#[async_trait::async_trait]
impl EmsBus for StubBus {
    async fn read(&self, _: &Conn, _: u8, _: u16, _: u16) -> Result<Vec<u16>, BusError> {
        Err(BusError::new("nie gelesen"))
    }
}

/// (g) `build_pair` setzt beim Master einen Mirror: ein korrekt geschriebenes `/run`-File senkt beim Master den
/// Tages-Budget um die gezählten Mode-Writes, beim Slave nicht (der bekommt keinen Mirror). Ohne echtes Gerät prüfbar:
/// der Mirror ist nur Datei-I/O, der Aktuator rechnet ohne Verbindungsroundtrip. Vor der Verdrahtung rot: der
/// Master-Budget bliebe 20. Benötigt `/proc/sys/kernel/random/boot_id` (Linux, wie der Produktivpfad Node
/// `readBootClock`); die `/run`-Ablage läuft über `DVHUB_SUNGROW_RUN_DIR` (Node: „nur für Tests da“).
#[tokio::test]
async fn build_pair_setzt_beim_master_einen_mirror() {
    use dvhub_core::{Clock, Ctx};
    use dvhub_types::FakeClock;

    let root = mkcase("g");
    let data = root.join("daten");
    let run = root.join("run");
    mkdir755(&data);
    mkdir755(&run);
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("DVHUB_SUNGROW_RUN_DIR", &run);
    }
    // Konfig mit Herstellerprofil und victron-Host, wie `tests/service.rs`.
    std::fs::create_dir_all(root.join("hersteller")).expect("Ordner");
    let src = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/hersteller/sungrow.json");
    std::fs::copy(src, root.join("hersteller/sungrow.json")).expect("Profil");
    let cfg_json = json!({ "manufacturer": "sungrow", "updateChannel": "dev", "victron": { "host": "192.0.2.50" } });
    std::fs::write(root.join("config.json"), cfg_json.to_string()).expect("config");
    let l = dvhub_config::load::load_config_file_at(root.join("config.json"), T0).expect("laden");
    assert_eq!(l.manufacturer_profile_error, None);
    let paths = dvhub_core::paths::Paths {
        config: root.join("config.json"),
        data_dir: data.clone(),
        public_dir: root.clone(),
        profiles_dir: root.join("hersteller"),
    };
    let clock = FakeClock::new(T0);
    let ctx = Ctx::for_tests(l, Arc::new(clock) as Arc<dyn Clock>, paths);
    let env = dvhub_sungrow::service::CtxEmsEnv::new(ctx.clone());
    let (master, slave) = dvhub_sungrow::service::build_pair(&ctx, env, Arc::new(StubBus));

    // Boot-Kennung wie der Produktivpfad (Node `readBootClock`: Inhalt von `/proc/sys/kernel/random/boot_id`, getrimmt).
    let bid = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .expect("Test braucht Linux (/proc/sys/kernel/random/boot_id)")
        .trim()
        .to_string();
    assert!(!bid.is_empty());
    let ek = dvhub_sungrow::sungrow::endpoint_key_of(ctx.config.effective().pointer("/victron").unwrap_or(&Value::Null));
    let day = dvhub_sungrow::sungrow::ems::local_day_key(T0);
    // Schlüssel „13049“ = Draht-Adresse von Doku-Register 13050 (`EMS_MODE_ADDR`), wie `count_write` ihn zählt.
    let payload = json!({ "bootId": bid, "endpointKey": ek, "key": day, "regs": { "13049": 3 } });
    let file = run.join(expect_name(&data));
    std::fs::write(&file, format!("{payload}\n")).expect("Datei");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("Modus");

    let st = master.status().await;
    assert_eq!(st.pointer("/writesToday/mode13050"), Some(&json!(3)), "Master übernimmt den Zähler aus /run: {st}");
    assert_eq!(st.pointer("/modeBudgetLeft"), Some(&json!(17)), "Budget 20 − 3: {st}");
    let sl = slave.status().await;
    assert_eq!(sl.pointer("/modeBudgetLeft"), Some(&json!(20)), "Slave hat keinen Mirror: {sl}");

    #[allow(unsafe_code)]
    unsafe {
        std::env::remove_var("DVHUB_SUNGROW_RUN_DIR");
    }
    let _ = std::fs::remove_dir_all(&root);
}
