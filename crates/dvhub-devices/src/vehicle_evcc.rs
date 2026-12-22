//! Ladestand des E-Autos über evccs Fahrzeug-Treiber (Node `services/vehicle-evcc/index.js` @84694cce). Nur lesend.
//!
//! DVhub liefert evcc nicht mit; eingeschaltet lädt es das Programm einmalig (feste Version, Prüfsumme) ins
//! Datenverzeichnis und fragt damit nur das Auto ab: `evcc vehicle dvhub --config <evcc.yaml> --database <evcc.db>`.
//! Marken und Felder stehen in `evcc-vehicle-catalog.json` (Kopie von Node `catalog.json`).
//!
//! Abweichung (A-P08-21): Programm laden und starten über [`EvccRunner`]; am echten System [`ProcessRunner`]
//! (Download über `ctx.http.internet` mit von Hand verfolgten Weiterleitungen, je Sprung neu geprüft).

use async_trait::async_trait;
use dvhub_config::js::{num, number_to_string, to_js_string, to_number, trim, utf16_prefix};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub const EVCC_VERSION: &str = "0.317.2";
pub const VEHICLE_NAME: &str = "dvhub";
pub const DEFAULT_INTERVAL_MIN: f64 = 15.0;
const UNPLUGGED_INTERVAL_MIN: f64 = 60.0;
pub const RUN_TIMEOUT_MS: u64 = 150_000;
pub const TICK_MS: u64 = 60_000;
const OUTPUT_LIMIT: usize = 256 * 1024;

/// Liest einen Strom bis zum Ende, behält höchstens [`OUTPUT_LIMIT`] Bytes und verwirft den Rest sofort.
async fn read_limited<R: tokio::io::AsyncRead + Unpin>(r: Option<R>) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let Some(mut r) = r else { return Vec::new() };
    let mut keep = Vec::new();
    let mut buf = [0u8; 8192];
    while let Ok(n) = r.read(&mut buf).await {
        if n == 0 {
            break;
        }
        let room = OUTPUT_LIMIT.saturating_sub(keep.len());
        keep.extend_from_slice(&buf[..n.min(room)]);
    }
    keep
}

const ASSETS: [(&str, &str, &str); 3] = [
    ("arm64", "linux-arm64", "f683d209429712517630099081b39c9aa103013ab80f0b474f155d919f3d64a8"),
    ("x64", "linux-amd64", "79dbcf0c8221a61f0aa033d355f99f6582ab3148b2314bdcaadc4c2f5b4b43d2"),
    ("arm", "linux-armv6", "eeb500923192b6034ac7c5de060ab661e4232ecf185bb9658dced8b4590ed908"),
];

/// Node `evccAsset(platform, arch)` (Node-Namen: `linux`, `arm64`/`x64`/`arm`) → `{file, sha256, url}`.
pub fn evcc_asset(platform: &str, arch: &str) -> Option<Value> {
    if platform != "linux" {
        return None;
    }
    let (_, name, sha) = ASSETS.iter().find(|(a, _, _)| *a == arch)?;
    let file = format!("evcc_{EVCC_VERSION}_{name}.tar.gz");
    let url = format!("https://github.com/evcc-io/evcc/releases/download/{EVCC_VERSION}/{file}");
    Some(json!({"file": file, "sha256": sha, "url": url}))
}

/// Node-Name von Plattform/Architektur dieses Prozesses.
pub fn node_platform_arch() -> (&'static str, &'static str) {
    let p = if cfg!(target_os = "linux") { "linux" } else { std::env::consts::OS };
    let a = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        "arm" => "arm",
        o => o,
    };
    (p, a)
}

/// Node `loadCatalog()`.
pub fn load_catalog() -> &'static Value {
    static C: OnceLock<Value> = OnceLock::new();
    C.get_or_init(|| serde_json::from_str(include_str!("evcc-vehicle-catalog.json")).unwrap_or(Value::Null))
}

fn template_of<'a>(catalog: &'a Value, name: Option<&Value>) -> Option<&'a Value> {
    let name = name?.as_str()?;
    catalog.get("templates")?.as_array()?.iter().find(|t| t.get("template").and_then(Value::as_str) == Some(name))
}

fn tparams(t: Option<&Value>) -> &[Value] {
    t.and_then(|t| t.get("params")).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// Node `str(v)`: `null`/`undefined` → `''`, sonst `String(v)`.
fn s(v: Option<&Value>) -> String {
    if dvhub_config::js::nullish(v) { String::new() } else { to_js_string(v) }
}

fn params_of(v: &Value) -> Map<String, Value> {
    match v.get("params") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    }
}

/// Node `validateVehicleSettings(v)` → `{ok, errors}`.
pub fn validate_vehicle_settings(v: &Value) -> Value {
    let Some(t) = template_of(load_catalog(), v.get("template")) else {
        return json!({"ok": false, "errors": [format!("Vorlage „{}“ ist nicht verfügbar", s(v.get("template")))]});
    };
    let params = params_of(v);
    let mut errors = Vec::new();
    for p in tparams(Some(t)) {
        let name = p["name"].as_str().unwrap_or_default();
        if p.get("required") == Some(&Value::Bool(true)) && trim(&s(params.get(name))).is_empty() {
            errors.push(format!("{} ({name}) fehlt", s(p.get("label"))));
        }
    }
    json!({"ok": errors.is_empty(), "errors": errors})
}

/// JSON-Text eines Strings wie `JSON.stringify`.
fn js_str(x: &str) -> String {
    serde_json::to_string(x).unwrap_or_default()
}

/// Node `buildEvccYaml(v)`; `Err("unknown template")` wie Node.
pub fn build_evcc_yaml(v: &Value) -> Result<String, String> {
    let t = template_of(load_catalog(), v.get("template")).ok_or("unknown template")?;
    let params = params_of(v);
    let mut lines = vec![
        "vehicles:".to_string(),
        format!("  - name: {VEHICLE_NAME}"),
        "    type: template".into(),
        format!("    template: {}", js_str(t["template"].as_str().unwrap_or_default())),
    ];
    for p in tparams(Some(t)) {
        let name = p["name"].as_str().unwrap_or_default();
        let raw = params.get(name);
        if dvhub_config::js::nullish(raw) || trim(&s(raw)).is_empty() {
            continue;
        }
        let typ = p.get("type").and_then(Value::as_str).unwrap_or("");
        let n = to_number(raw);
        let val = if matches!(typ, "int" | "float" | "number") && n.is_finite() {
            number_to_string(n)
        } else if typ == "bool" {
            (if raw == Some(&Value::Bool(true)) || raw == Some(&json!("true")) { "true" } else { "false" }).to_string()
        } else {
            js_str(&s(raw))
        };
        lines.push(format!("    {name}: {val}"));
    }
    Ok(lines.join("\n") + "\n")
}

struct Field {
    label: &'static str,
    key: &'static str,
    re: &'static str,
}

const FIELDS: [Field; 6] = [
    Field { label: "Soc", key: "socPct", re: r"^(-?[\d.]+)%$" },
    Field { label: "Limit Soc", key: "limitSocPct", re: r"^(-?[\d.]+)%$" },
    Field { label: "Capacity", key: "capacityKwh", re: r"^([\d.]+)kWh$" },
    Field { label: "Charge status", key: "status", re: r"^([A-F])$" },
    Field { label: "Range", key: "rangeKm", re: r"^([\d.]+)km$" },
    Field { label: "Odometer", key: "odometerKm", re: r"^([\d.]+)km$" },
];

fn re(p: &str) -> regex_lite::Regex {
    regex_lite::Regex::new(p).unwrap_or_else(|_| regex_lite::Regex::new("$^").unwrap_or_else(|_| unreachable!()))
}

/// Node `parseVehicleOutput(text)` → `{values, errors}`.
pub fn parse_vehicle_output(text: &str) -> Value {
    let line_re = re(r"^([A-Za-z][A-Za-z ]*?):\s+(.*?)\s*$");
    let dur_re = re(r"\s{2,}\S+$");
    let mut values = Map::new();
    let mut errors = Map::new();
    for raw_line in text.split('\n') {
        let line = raw_line.trim_start_matches(|c: char| c == '.' || c.is_whitespace());
        let Some(m) = line_re.captures(line) else { continue };
        let label = m.get(1).map_or("", |x| x.as_str());
        let Some(f) = FIELDS.iter().find(|f| f.label == label) else { continue };
        let v = m.get(2).map_or("", |x| x.as_str());
        let v = dur_re.replace(v, "");
        let v = trim(&v);
        match re(f.re).captures(v) {
            Some(hit) => {
                let h = hit.get(1).map_or("", |x| x.as_str());
                let val = if f.key == "status" { json!(h) } else { num(dvhub_config::js::string_to_number(h)) };
                values.insert(f.key.into(), val);
            }
            None => {
                errors.insert(f.key.into(), json!(utf16_prefix(v, 300)));
            }
        }
    }
    json!({"values": values, "errors": errors})
}

/// Node `scrubEvccError(text, v)`: Geheimnisse und persönliche Angaben aus evccs Meldungen schwärzen.
pub fn scrub_evcc_error(text: Option<&Value>, v: &Value) -> String {
    let mut out = if dvhub_config::js::truthy(text) { to_js_string(text) } else { String::new() };
    let params = params_of(v);
    let t = template_of(load_catalog(), v.get("template"));
    let sensitive = |name: &str| {
        ["user", "email", "vin", "pin"].contains(&name)
            || tparams(t).iter().any(|p| p["name"] == json!(name) && dvhub_config::js::truthy(p.get("secret")))
    };
    for (name, val) in &params {
        let sv = s(Some(val));
        if dvhub_config::js::utf16_len(&sv) >= 3 && sensitive(name) {
            out = out.split(sv.as_str()).collect::<Vec<_>>().join("***");
        }
    }
    let q = re(r#"(?i)([?&;](?:password|passwd|pwd|pin|token|access_token|refresh_token|secret|client_secret|code|key|apikey)=)[^&\s"']+"#);
    let out = q.replace_all(&out, "${1}***");
    utf16_prefix(&out, 300)
}

/// Node `maskVehicleSettings(v)`: Geheimnisse leer, nur „gesetzt“ melden.
pub fn mask_vehicle_settings(v: &Value) -> Value {
    let t = template_of(load_catalog(), v.get("template"));
    // Abweichung von Node (Befund 10 P2): ohne gefundene Vorlage gehen keine Parameter hinaus,
    // damit gespeicherte Zugangsdaten einer unbekannten Vorlage nie im Klartext zurückkommen.
    let mut params = if t.is_some() { params_of(v) } else { Map::new() };
    let mut secrets = Map::new();
    for p in tparams(t) {
        if dvhub_config::js::truthy(p.get("secret")) {
            let name = p["name"].as_str().unwrap_or_default();
            secrets.insert(name.into(), Value::Bool(!s(params.get(name)).is_empty()));
            params.insert(name.into(), json!(""));
        }
    }
    let iv = to_number(v.get("intervalMin"));
    json!({
        "enabled": v.get("enabled") == Some(&Value::Bool(true)),
        "template": s(v.get("template")),
        "params": params,
        "secretsSet": secrets,
        "intervalMin": if iv.is_nan() || iv == 0.0 { num(DEFAULT_INTERVAL_MIN) } else { num(iv) },
    })
}

/// Node `mergeVehicleSettings(stored, input)`: Geheimnis leer/„***“ = unverändert (bei gleicher Vorlage).
pub fn merge_vehicle_settings(stored: &Value, input: &Value) -> Value {
    let t = template_of(load_catalog(), input.get("template"));
    let same = dvhub_config::js::strict_eq(stored.get("template"), input.get("template"));
    let mut params = Map::new();
    for p in tparams(t) {
        let name = p["name"].as_str().unwrap_or_default();
        let val = input.get("params").and_then(|x| x.get(name));
        if dvhub_config::js::truthy(p.get("secret"))
            && (dvhub_config::js::nullish(val) || val == Some(&json!("")) || val == Some(&json!("***")))
        {
            if let Some(old) = stored.get("params").and_then(|x| x.get(name)).filter(|o| same && !o.is_null()) {
                params.insert(name.into(), old.clone());
            }
            continue;
        }
        if !dvhub_config::js::nullish(val) && !trim(&s(val)).is_empty() {
            params.insert(name.into(), json!(utf16_prefix(trim(&s(val)), 4096)));
        }
    }
    let interval = to_number(input.get("intervalMin"));
    let stored_iv = to_number(stored.get("intervalMin"));
    json!({
        "enabled": match input.get("enabled") {
            None => stored.get("enabled") == Some(&Value::Bool(true)),
            e => e == Some(&Value::Bool(true)),
        },
        "template": t.map_or(json!(""), |t| t["template"].clone()),
        "params": params,
        "intervalMin": if interval.is_finite() {
            num(crate::device_heater_load_reservation::js_round(interval).clamp(5.0, 240.0))
        } else if stored_iv.is_nan() || stored_iv == 0.0 {
            num(DEFAULT_INTERVAL_MIN)
        } else {
            num(stored_iv)
        },
    })
}

/// Ergebnis eines evcc-Laufs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutput {
    pub code: i32,
    pub out: String,
    pub err: String,
}

/// Laden und Starten des evcc-Programms (Node `install()`, `run(args)` samt Schreiben der `evcc.yaml`).
#[async_trait]
pub trait EvccRunner: Send + Sync {
    /// Programm bereitstellen; `progress` meldet `downloading` (Node `st.install`).
    async fn install(&self, progress: &(dyn Fn(&str) + Send + Sync)) -> Result<(), String>;
    /// `evcc.yaml` schreiben und `evcc vehicle dvhub …` ausführen.
    async fn run(&self, yaml: &str) -> Result<RunOutput, String>;
}

#[derive(Clone, Debug)]
struct St {
    v: Map<String, Value>,
    install_state: String,
    install_error: Option<String>,
    running: bool,
    /// Zu welchem Fahrzeug (Vorlage und Zugangsdaten) die Werte in `v` gehören.
    ident: Option<String>,
}

type Log = Arc<dyn Fn(&str, Value, bool) + Send + Sync>;

/// Node `createVehicleEvcc(ctx, deps)`.
pub struct VehicleEvcc {
    cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    runner: Arc<dyn EvccRunner>,
    now: Arc<dyn Fn() -> f64 + Send + Sync>,
    plugged: Arc<dyn Fn() -> Option<bool> + Send + Sync>,
    log: Log,
    st: Arc<Mutex<St>>,
    last_attempt_ms: Mutex<f64>,
}

const FIELD_KEYS: [&str; 6] = ["socPct", "rangeKm", "odometerKm", "capacityKwh", "limitSocPct", "status"];

impl VehicleEvcc {
    pub fn new(
        cfg: Arc<dyn Fn() -> Value + Send + Sync>,
        runner: Arc<dyn EvccRunner>,
        now: Arc<dyn Fn() -> f64 + Send + Sync>,
        plugged: Arc<dyn Fn() -> Option<bool> + Send + Sync>,
        log: Log,
    ) -> Self {
        let mut v = Map::new();
        for k in FIELD_KEYS.iter().chain(&["at", "lastAttemptAt", "error"]) {
            v.insert((*k).into(), Value::Null);
        }
        Self {
            cfg,
            runner,
            now,
            plugged,
            log,
            st: Arc::new(Mutex::new(St { v, install_state: "none".into(), install_error: None, running: false, ident: None })),
            last_attempt_ms: Mutex::new(0.0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn settings(&self) -> Value {
        (self.cfg)().get("vehicleEvcc").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or_else(|| json!({}))
    }

    /// Fahrzeugkennung der Einstellungen: der erzeugte evcc-Eintrag (Vorlage, Zugangsdaten, VIN).
    fn identity(v: &Value) -> String {
        build_evcc_yaml(v).unwrap_or_else(|_| v.to_string())
    }

    /// Gilt die Fahrzeug-Konfiguration von eben noch (angeschaltet, dieselbe Kennung)?
    fn same_vehicle(&self, ident: &str) -> bool {
        let v = self.settings();
        v.get("enabled") == Some(&Value::Bool(true)) && Self::identity(&v) == ident
    }

    fn set_error(&self, e: String) {
        self.lock().v.insert("error".into(), json!(e));
    }

    async fn install(&self) -> Result<(), String> {
        let st = Arc::clone(&self.st);
        let progress = move |s: &str| {
            let mut g = st.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            g.install_state = s.into();
            g.install_error = None;
        };
        match self.runner.install(&progress).await {
            Ok(()) => {
                let mut g = self.lock();
                g.install_state = "ready".into();
                g.install_error = None;
                Ok(())
            }
            Err(e) => {
                let mut g = self.lock();
                g.install_state = "error".into();
                g.install_error = Some(e.clone());
                Err(e)
            }
        }
    }

    fn fail(&self, v: &Value, msg: &str, reason: &str) -> Value {
        let e = scrub_evcc_error(Some(&json!(msg)), v);
        self.set_error(e.clone());
        (self.log)(
            "vehicle_evcc_error",
            json!({"template": v.get("template").cloned().unwrap_or(Value::Null), "error": e, "reason": reason}),
            true,
        );
        json!({"ok": false, "error": e})
    }

    /// Node `refresh(reason)`.
    pub async fn refresh(&self, reason: &str) -> Value {
        let v = self.settings();
        if v.get("enabled") != Some(&Value::Bool(true)) {
            return json!({"skipped": "disabled"});
        }
        let valid = validate_vehicle_settings(&v);
        if valid["ok"] != json!(true) {
            let e = valid["errors"]
                .as_array()
                .map(|a| a.iter().map(|x| x.as_str().unwrap_or_default().to_string()).collect::<Vec<_>>().join("; "))
                .unwrap_or_default();
            self.set_error(e.clone());
            return json!({"ok": false, "error": e});
        }
        let t = (self.now)();
        {
            let mut g = self.lock();
            if g.running {
                return json!({"skipped": "busy"});
            }
            g.running = true;
            g.v.insert("lastAttemptAt".into(), dvhub_types::tz::iso_string(t).map_or(Value::Null, Value::String));
        }
        *self.last_attempt_ms.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = t;
        let r = self.refresh_inner(&v, reason).await;
        self.lock().running = false;
        r
    }

    async fn refresh_inner(&self, v: &Value, reason: &str) -> Value {
        if let Err(e) = self.install().await {
            return self.fail(v, &e, reason);
        }
        let yaml = match build_evcc_yaml(v) {
            Ok(y) => y,
            Err(e) => return self.fail(v, &e, reason),
        };
        let res = match self.runner.run(&yaml).await {
            Ok(r) => r,
            Err(e) => return self.fail(v, &e, reason),
        };
        let parsed = parse_vehicle_output(&res.out);
        let vals = &parsed["values"];
        // Wurde das Fahrzeug während der Abfrage gewechselt oder der Treiber abgeschaltet, gehört das Ergebnis dem
        // alten Fahrzeug und wird verworfen.
        let ident = Self::identity(v);
        if !self.same_vehicle(&ident) {
            return json!({"skipped": "stale"});
        }
        if vals.get("socPct").and_then(Value::as_f64).is_some_and(f64::is_finite) {
            let mut g = self.lock();
            g.ident = Some(ident);
            for k in FIELD_KEYS {
                g.v.insert(k.into(), vals.get(k).cloned().unwrap_or(Value::Null));
            }
            g.v.insert("at".into(), dvhub_types::tz::iso_string((self.now)()).map_or(Value::Null, Value::String));
            g.v.insert("error".into(), Value::Null);
            return json!({"ok": true, "socPct": vals["socPct"], "reason": reason});
        }
        let msg = match parsed["errors"].get("socPct").and_then(Value::as_str) {
            Some(e) => e.to_string(),
            None if res.code != 0 => last_error_line(if res.err.is_empty() { &res.out } else { &res.err }),
            None => "evcc lieferte keinen Ladestand".into(),
        };
        self.fail(v, &msg, reason)
    }

    /// Node `tick()`: ist die Abfrage fällig (angesteckt: `intervalMin`, sonst höchstens stündlich)?
    pub fn due(&self) -> bool {
        let v = self.settings();
        if v.get("enabled") != Some(&Value::Bool(true)) {
            return false;
        }
        let base = match to_number(v.get("intervalMin")) {
            x if x.is_nan() || x == 0.0 => DEFAULT_INTERVAL_MIN,
            x => x,
        };
        let interval = if (self.plugged)() == Some(false) { base.max(UNPLUGGED_INTERVAL_MIN) } else { base };
        let last = *self.last_attempt_ms.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (self.now)() - last >= interval * 60_000.0
    }

    /// Node `getState()`.
    pub fn state(&self) -> Value {
        let cur = self.settings();
        let g = self.lock();
        let mut m = g.v.clone();
        // Werte eines früheren Fahrzeugs (Kennung geändert) oder bei abgeschaltetem Treiber gelten nicht.
        if cur.get("enabled") != Some(&Value::Bool(true)) || g.ident.as_deref() != Some(Self::identity(&cur).as_str()) {
            for k in FIELD_KEYS.iter().chain(&["at"]) {
                m.insert((*k).into(), Value::Null);
            }
        }
        m.insert("running".into(), Value::Bool(g.running));
        m.insert("install".into(), json!({"state": g.install_state, "error": g.install_error}));
        Value::Object(m)
    }
}

/// Node `lastErrorLine(text)`.
pub fn last_error_line(text: &str) -> String {
    let word = re(r"\b(ERROR|FATAL|fatal|error)\b");
    let lines: Vec<&str> = text.split('\n').map(trim).filter(|l| !l.is_empty()).collect();
    let bad = lines.iter().rev().find(|l| word.is_match(l));
    utf16_prefix(bad.or(lines.last()).copied().unwrap_or("unbekannter Fehler"), 300)
}

/// Der echte Lauf: Programm unter `<data>/evcc/evcc-<Version>`, Download nur auf Anforderung.
pub struct ProcessRunner {
    ctx: dvhub_core::Ctx,
    dir: PathBuf,
    binary: Option<PathBuf>,
}

impl ProcessRunner {
    pub fn new(ctx: dvhub_core::Ctx, data_dir: &Path, binary: Option<PathBuf>) -> Self {
        Self { ctx, dir: data_dir.join("evcc"), binary }
    }

    fn bin(&self) -> PathBuf {
        self.binary.clone().unwrap_or_else(|| self.dir.join(format!("evcc-{EVCC_VERSION}")))
    }

    async fn download(&self, url: &str) -> Result<Vec<u8>, String> {
        let mut url = url.to_string();
        for _ in 0..5 {
            let res = self
                .ctx
                .http
                .internet(reqwest::Method::GET, &url)
                .map_err(|e| e.to_string())?
                .send()
                .await
                .map_err(|e| dvhub_core::outbound::error_text(&e))?;
            if res.status().is_redirection() {
                let loc = res.headers().get("location").and_then(|l| l.to_str().ok()).ok_or("Weiterleitung ohne Ziel")?;
                url = reqwest::Url::parse(&url).and_then(|b| b.join(loc)).map_err(|e| e.to_string())?.to_string();
                continue;
            }
            if !res.status().is_success() {
                return Err(format!("Download HTTP {}", res.status().as_u16()));
            }
            return res.bytes().await.map(|b| b.to_vec()).map_err(|e| dvhub_core::outbound::error_text(&e));
        }
        Err("zu viele Weiterleitungen".into())
    }
}

/// Node `fs.mkdirSync(dir, { recursive: true, mode: 0o700 })`: neu angelegte Verzeichnisse nur für den Besitzer.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    dvhub_core::disk::blocking(|| {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(dir)
    })
}

/// Node `fs.writeFileSync(f, text, { mode: 0o600 })` + `chmodSync(f, 0o600)`: die Datei trägt Zugangsdaten und
/// entsteht gleich mit 0600 (nicht erst nach dem Schreiben, sonst lesen andere sie im Zwischenstand).
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    dvhub_core::disk::blocking(|| {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            o.mode(0o600);
            let mut f = o.open(path)?;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            f.write_all(text.as_bytes())
        }
        #[cfg(not(unix))]
        {
            o.open(path)?.write_all(text.as_bytes())
        }
    })
}

#[async_trait]
impl EvccRunner for ProcessRunner {
    async fn install(&self, progress: &(dyn Fn(&str) + Send + Sync)) -> Result<(), String> {
        if self.binary.is_some() || self.bin().exists() {
            return Ok(());
        }
        let (p, a) = node_platform_arch();
        let asset = evcc_asset(p, a).ok_or_else(|| format!("kein evcc-Programm für {p}/{a}"))?;
        private_dir(&self.dir).map_err(|e| e.to_string())?;
        progress("downloading");
        let bytes = self.download(asset["url"].as_str().unwrap_or_default()).await?;
        let sum = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
        if sum != asset["sha256"].as_str().unwrap_or_default() {
            return Err("Prüfsumme des evcc-Programms stimmt nicht".into());
        }
        let tgz = self.dir.join(asset["file"].as_str().unwrap_or("evcc.tar.gz"));
        let tmp = self.dir.join(format!("x-{}", std::process::id()));
        let (dir, bin) = (self.dir.clone(), self.bin());
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            std::fs::write(&tgz, &bytes).map_err(|e| e.to_string())?;
            std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
            let ok = std::process::Command::new("tar")
                .arg("-xzf")
                .arg(&tgz)
                .arg("-C")
                .arg(&tmp)
                .arg("evcc")
                .status()
                .map_err(|e| e.to_string())?;
            let r = if ok.success() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(tmp.join("evcc"), std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
                }
                std::fs::rename(tmp.join("evcc"), &bin).map_err(|e| e.to_string())
            } else {
                Err(format!("tar: {ok}"))
            };
            let _ = std::fs::remove_dir_all(&tmp);
            let _ = std::fs::remove_file(&tgz);
            r?;
            let keep = bin.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            for e in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
                let f = e.file_name().to_string_lossy().into_owned();
                if f.starts_with("evcc-") && f.as_bytes().get(5).is_some_and(u8::is_ascii_digit) && f != keep {
                    let _ = std::fs::remove_file(e.path());
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?
    }

    async fn run(&self, yaml: &str) -> Result<RunOutput, String> {
        private_dir(&self.dir).map_err(|e| e.to_string())?;
        let yaml_file = self.dir.join("evcc.yaml");
        write_private(&yaml_file, yaml).map_err(|e| e.to_string())?;
        let child = tokio::process::Command::new(self.bin())
            .args(["vehicle", VEHICLE_NAME, "--config"])
            .arg(&yaml_file)
            .arg("--database")
            .arg(self.dir.join("evcc.db"))
            .args(["--timeout", "60s"])
            .env("HOME", &self.dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => return Ok(RunOutput { code: -1, out: String::new(), err: e.to_string() }),
        };
        // Beide Ströme gleichzeitig lesen, aber nur die ersten OUTPUT_LIMIT Bytes behalten; der Rest wird verworfen,
        // damit das Kind nie an einem vollen Rohr hängt und der Speicher nie wächst (Node begrenzt beim Empfang).
        let (so, se) = (child.stdout.take(), child.stderr.take());
        let lauf = async { tokio::join!(read_limited(so), read_limited(se), child.wait()) };
        match tokio::time::timeout(std::time::Duration::from_millis(RUN_TIMEOUT_MS), lauf).await {
            Ok((o, e, Ok(st))) => {
                let cut = |b: Vec<u8>| String::from_utf8_lossy(&b).into_owned();
                Ok(RunOutput { code: st.code().unwrap_or(-1), out: cut(o), err: cut(e) })
            }
            Ok((_, _, Err(e))) => Ok(RunOutput { code: -1, out: String::new(), err: e.to_string() }),
            Err(_) => Ok(RunOutput { code: -1, out: String::new(), err: "SIGKILL".into() }),
        }
    }
}
