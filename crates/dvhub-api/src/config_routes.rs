//! `routes/config-routes.js` @84694cce: `/api/config` lesen (geschwärzt) und speichern, Export (mit und ohne
//! verschlüsselte Geheimnisse), Import (auch Geräte-Tausch). Dazu `saveAndApplyConfig` aus `server.js`
//! (Geheimnisse zurück, Anlagengröße führen, speichern, neu laden, geänderte Pfade, Neustart-Bedarf).
//!
//! Was Node nach dem Speichern in anderen Diensten anstößt (Lizenz-Abgleich, anzulegende Werte, EOS-Abgleich und
//! Neuplan, SMA-Regeln, Zeitplan-Regeln von Hand), geht über die Ports in `ctx.ports` (`config_saved`, `schedule_rules`, `eos_replan`, `market_values`, `market_automation`) und `ctx.license.kwp()` – die Entscheidung, *ob*, fällt hier.

use crate::auth::{actor_context, derive_client_ip, infer_severity, socket_ip};
use crate::config_redaction::{REDACTED, all_redacted_paths, is_redacted_path, redact_config, restore_access_url, restore_redacted};
use crate::config_secrets_crypto::{self as sc, CryptoError, MigrationDirs};
use crate::host_address::{HostKind, classify_host, is_allowed_outbound_url, is_internal_host, is_private_or_loopback_host};
use crate::server_utils::{download_json, json, read_json_body};
use crate::{config_base_merge, config_model, config_protected_keys as pk, setup, wurl};
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use http::{Method, StatusCode};
use serde_json::{Map, Value, json};

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    vec![
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/config"), AuthClass::LanOrToken, handler(get_config)).lan_group("status"),
        RouteDef::new("P15", Method::POST, PathMatch::Exact("/api/config"), AuthClass::LanOrToken, handler(post_config)),
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/config/export"), AuthClass::LanOrToken, handler(export_plain))
            .lan_group("status"),
        RouteDef::new("P15", Method::POST, PathMatch::Exact("/api/config/export"), AuthClass::TokenOnly, handler(export_encrypted)),
        RouteDef::new("P15", Method::POST, PathMatch::Exact("/api/config/import"), AuthClass::LanOrToken, handler(post_import)),
    ]
}

/// `pushLog(event, details, actorContext(req))`: Akteur flach in die Details (Abweichung: Node schreibt ihn in
/// eigene Audit-Spalten).
pub fn push(ctx: &Ctx, event: &str, details: Value, actor: &Value) {
    push_sev(ctx, event, details, actor, infer_severity(event));
}

fn push_sev(ctx: &Ctx, event: &str, details: Value, actor: &Value, sev: dvhub_core::Severity) {
    crate::server_utils::push_log(ctx, event, details, Some(actor), Some(sev));
}

fn basename(p: &std::path::Path) -> Value {
    p.file_name().map_or(Value::Null, |n| Value::String(n.to_string_lossy().into_owned()))
}

/// `configMetaPayload()`.
pub fn config_meta_payload(ctx: &Ctx) -> Value {
    let c = ctx.config.current();
    json!({
        "path": c.path.display().to_string(),
        "exists": c.exists,
        "valid": c.valid,
        "parseError": c.parse_error,
        "needsSetup": c.needs_setup,
        "broken": c.broken,
        "brokenCopy": c.broken_copy_path.as_deref().map_or(Value::Null, basename),
        "warnings": c.warnings,
        "review": crate::config_violations::open_fields(&c),
    })
}

/// Issue #60: eingestellter Hersteller samt Name aus seinem Profil (`null`, wenn es fehlt oder nicht lädt).
pub(crate) fn plant(ctx: &Ctx) -> Value {
    let c = ctx.config.current();
    let label = c.manufacturer_profile.as_ref().and_then(|p| p.get("label")).filter(|l| l.is_string());
    json!({ "manufacturer": c.manufacturer, "label": label })
}

/// Hinweis zu Profilen mit `beta: true`, im Assistenten und in den Einstellungen.
pub(crate) const BETA_HINT: &str = "Beta: noch nicht an echter Hardware getestet. Manche dieser Profile steuern auch den Akku, sobald ein Plan oder eine Regel gilt. Bitte nach dem Speichern prüfen, ob die Werte stimmen.";

/// `listManufacturerProfiles(ctx)`: `hersteller/*.json` neben der Config. Anders als Node auch auf stable alle Profile (#59);
/// Beta steht im Namen.
pub fn list_manufacturer_profiles(ctx: &Ctx) -> Vec<Value> {
    let c = ctx.config.current();
    let dir = c.path.parent().map(|p| p.join("hersteller")).unwrap_or_default();
    let current = c.manufacturer.as_str();
    let mut list: Vec<Value> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        for f in names {
            if f.starts_with('.') || !f.to_lowercase().ends_with(".json") {
                continue;
            }
            let id = &f[..f.len() - 5];
            if !dvhub_config::load::is_manufacturer_id(id) {
                continue;
            }
            let mut chars = id.chars();
            let mut label = chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default();
            let mut beta = false;
            if let Ok(t) = std::fs::read_to_string(dir.join(&f))
                && let Ok(v) = dvhub_config::load::parse_json_text(&t)
            {
                if let Some(l) = v.get("label").and_then(Value::as_str).map(dvhub_config::js::trim).filter(|s| !s.is_empty()) {
                    // Lange Namen ganz; ein „(Beta)“ aus der Datei hängt unten genau einmal wieder an.
                    label = dvhub_config::js::utf16_prefix(
                        l.strip_suffix(" (Beta)").filter(|_| v.get("beta") == Some(&json!(true))).unwrap_or(l),
                        128,
                    );
                }
                beta = v.get("beta") == Some(&json!(true));
            }
            if beta {
                label.push_str(" (Beta)");
            }
            let mut entry = json!({ "value": id, "label": label, "beta": beta });
            // Issue #59: nicht ladbare Profile nicht anbieten; das eingestellte bleibt sichtbar, mit Fehler.
            if id != "victron"
                && let Some(e) = dvhub_config::load::profile_load_error(dir.join(&f))
            {
                if id != current {
                    continue;
                }
                entry["label"] = json!(format!("{label} (Profil fehlerhaft)"));
                entry["error"] = json!(e);
            }
            list.push(entry);
        }
    }
    if !list.iter().any(|x| x["value"] == "victron") {
        list.insert(0, json!({ "value": "victron", "label": "Victron", "beta": false }));
    }
    // Eingestellt, aber ohne Datei: trotzdem zeigen, sonst sähe es nach Victron aus.
    if dvhub_config::load::is_manufacturer_id(current) && !list.iter().any(|x| x["value"] == current) {
        let error = c.manufacturer_profile_error.as_deref().unwrap_or("Profil fehlt");
        list.push(json!({ "value": current, "label": format!("{current} (Profil fehlerhaft)"), "beta": false, "error": error }));
    }
    list
}

fn definition_with_manufacturer_options(ctx: &Ctx) -> Value {
    let mut d = config_model::config_definition();
    if let Some(Value::Array(fields)) = d.get_mut("fields") {
        let opts = Value::Array(list_manufacturer_profiles(ctx));
        for f in fields.iter_mut() {
            let Some(m) = f.as_object_mut() else { continue };
            match m.get("path").and_then(Value::as_str).unwrap_or_default() {
                "manufacturer" => {
                    m.insert("options".into(), opts.clone());
                    m.insert("betaHint".into(), json!(BETA_HINT));
                }
                // Verbindungsfelder des Assistenten (je Profil: public/connection-setup.js); die Einstellungen lesen `setup` nicht.
                "victron.mqtt.broker" => {
                    m.insert("setup".into(), json!({ "stepId": "transport", "order": 30 }));
                }
                "victron.mqtt.topicPrefix" => {
                    m.insert("setup".into(), json!({ "stepId": "transport", "order": 31 }));
                }
                _ => {}
            }
        }
    }
    d
}

async fn with_schedule_rules(ctx: &Ctx, mut exported: Value) -> Value {
    if let Some(rules) = ctx.ports.schedule_rules.get().manual_rules().await
        && let Some(m) = exported.as_object_mut()
    {
        let mut sched = match m.get("schedule") {
            Some(Value::Object(s)) => s.clone(),
            _ => Map::new(),
        };
        sched.insert("rules".into(), Value::Array(rules));
        m.insert("schedule".into(), Value::Object(sched));
    }
    exported
}

/// `configApiPayload()`.
pub fn config_api_payload(ctx: &Ctx) -> Value {
    let c = ctx.config.current();
    json!({
        "ok": true,
        "meta": config_meta_payload(ctx),
        "config": redact_config(&c.raw_config),
        "effectiveConfig": redact_config(&c.effective_config),
        "definition": definition_with_manufacturer_options(ctx),
        "referenceData": { "applicableValues": ctx.ports.market_values.get().applicable_value_status() },
    })
}

/// `configBrokenBody(e)`.
pub fn config_broken_body(broken_copy: &Value) -> Value {
    let detail = match broken_copy.as_str() {
        Some(b) => format!(
            "Die config.json auf der Box ist kaputt und wurde nicht überschrieben. Ihr Stand ist als {b} gesichert. Speichern ersetzt sie durch die Vorgaben plus deine Eingabe — nur nach ausdrücklicher Bestätigung."
        ),
        None => "Die config.json auf der Box ist kaputt und konnte nicht gesichert werden — sie wird nicht überschrieben.".into(),
    };
    json!({ "ok": false, "error": "config_broken", "brokenCopy": broken_copy, "detail": detail })
}

/// Ergebnis von [`save_and_apply`].
#[derive(Debug, Clone)]
pub struct SaveResult {
    pub changed_paths: Vec<String>,
    pub restart_required: bool,
    pub restart_required_paths: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum SaveFailure {
    /// Node `CONFIG_BROKEN`: fertige 409-Antwort + Dateiname der Sicherung.
    Broken {
        body: Box<Value>,
        broken_copy: Box<Value>,
    },
    /// Ungültige Werte: fertige 400-Antwort, nichts gespeichert.
    Invalid(Box<Value>),
    Other(String),
}

impl SaveFailure {
    /// Fehlertext für Aufrufer, die nur einen Text weitergeben.
    pub fn message(&self) -> String {
        match self {
            Self::Broken { .. } => "CONFIG_BROKEN".to_string(),
            Self::Invalid(b) => b["detail"].as_str().unwrap_or_default().to_string(),
            Self::Other(m) => m.clone(),
        }
    }
}

/// `ctx.saveAndApplyConfig(incoming, { overwriteBroken })`: Geheimnisse zurück (`restoreRedacted`), Anlagengröße
/// führen (`keepLastPlantSize`), speichern, neu laden, geänderte Pfade + Neustart-Bedarf, Folge-Dienste anstoßen.
///
/// Speichern nacheinander (Node ist einfädig): die gemeinsame Sperre `ConfigHandle::with_edit_lock`. Wer `incoming` aus dem
/// aktuellen Stand ableitet, legt auch das Lesen und Zusammenführen hinein (Wiedereintritt ist erlaubt).
pub async fn save_and_apply(ctx: &Ctx, incoming: Value, overwrite_broken: bool) -> Result<SaveResult, SaveFailure> {
    match ctx
        .config
        .with_edit_lock(save_and_apply_locked(ctx, incoming, dvhub_config::SaveOptions { overwrite_broken, ..Default::default() }, None))
        .await
    {
        Ok((result, _)) => Ok(result),
        Err(ImportFailure::Save(e)) => Err(e),
        Err(ImportFailure::Files(e)) => Err(SaveFailure::Other(e)),
    }
}

enum ImportFailure {
    Save(SaveFailure),
    Files(String),
}

async fn save_and_apply_locked(
    ctx: &Ctx,
    incoming: Value,
    opts: dvhub_config::SaveOptions,
    files: Option<Map<String, Value>>,
) -> Result<(SaveResult, Option<Vec<String>>), ImportFailure> {
    let prev = ctx.config.current();
    let mut next = restore_redacted(&incoming, &prev.raw_config);
    dvhub_config::pv_plants::keep_last_plant_size(&mut next, &prev.raw_config);
    // Vor den Zusatzdateien eines Geräte-Tauschs: entweder alles oder nichts.
    if let Some(body) = invalid_values(&next) {
        return Err(ImportFailure::Save(SaveFailure::Invalid(body)));
    }
    let path = prev.path.clone();
    let prev_raw = prev.raw_config.clone();
    let dirs = migration_dirs(ctx);
    // Ein blockierender Auftrag hält die Rücknahme bis zum Ergebnis des Config-Schreibens.
    // Bis dahin werden weder neue Regeln noch Änderungen an Dienste veröffentlicht.
    let (mut loaded, written) = tokio::task::spawn_blocking(move || {
        let migration = files.map(|f| sc::Migration::prepare(&f, &dirs)).transpose().map_err(|e| ImportFailure::Files(e.to_string()))?;
        keep_box_commands(&path, &prev_raw, &mut next);
        let loaded = dvhub_config::save_config_file_with(&path, &next, dvhub_config::load::now_ms(), opts).map_err(|e| {
            ImportFailure::Save(match e {
                dvhub_config::SaveError::ConfigBroken { broken_copy_path, .. } => {
                    let bc = broken_copy_path.as_deref().map_or(Value::Null, basename);
                    SaveFailure::Broken { body: Box::new(config_broken_body(&bc)), broken_copy: Box::new(bc) }
                }
                e => SaveFailure::Other(e.to_string()),
            })
        })?;
        Ok((loaded, migration.map(sc::Migration::commit)))
    })
    .await
    .map_err(|e| ImportFailure::Save(SaveFailure::Other(e.to_string())))??;
    let changed = config_model::collect_changed_paths(Some(&prev.raw_config), Some(&loaded.raw_config), "");
    // Node `applyLoadedConfig`: eine Zeitzone für alles (`applySystemTimeZone(cfg)` auf die effektive Config).
    dvhub_config::system_timezone::apply_system_time_zone(&mut loaded.effective_config, dvhub_config::system_timezone::process_time_zone());
    ctx.config.publish(loaded);
    crate::support_audit::record_changed_paths(&changed);
    let (restart_required, restart_required_paths) = config_model::detect_restart_required(&changed);
    let effective = ctx.config.effective();
    for svc in ctx.ports.config_saved.all() {
        svc.after_save(&changed, &effective);
    }
    Ok((SaveResult { changed_paths: changed, restart_required, restart_required_paths }, written))
}

/// `dvhub token new|open` ändert nur die Datei, der laufende Dienst hat noch den alten Stand. Was dieses Speichern selbst
/// nicht ändert, darf das nicht zurücknehmen.
fn keep_box_commands(path: &std::path::Path, running: &Value, next: &mut Value) {
    let Some(disk) = std::fs::read_to_string(path).ok().and_then(|t| dvhub_config::load::parse_json_text(&t).ok()) else { return };
    let token = disk.get("apiToken").filter(|t| t.as_str().is_some_and(|t| !t.is_empty()));
    if let Some(t) = token
        && running.get("apiToken") != Some(t)
        && next.get("apiToken") == running.get("apiToken")
    {
        next["apiToken"] = t.clone();
    }
    let trust = |v: &Value| v.pointer("/security/lanTrust").cloned();
    if trust(&disk) != Some(json!("open")) || trust(next) != trust(running) {
        return;
    }
    let old = running.get("security");
    let Some(sec) = next.get_mut("security").and_then(Value::as_object_mut) else { return };
    for key in ["lanTrust", "lanCidrs", "trustedClientIps"] {
        if sec.get(key) == old.and_then(|s| s.get(key)) {
            match disk.get("security").and_then(|s| s.get(key)) {
                Some(v) => sec.insert(key.into(), v.clone()),
                None => sec.remove(key),
            };
        }
    }
}

/// Ungültige Werte in `cfg` als fertige 400-Antwort; ein Normalisierungsfehler fällt beim Speichern selbst auf.
fn invalid_values(cfg: &Value) -> Option<Box<Value>> {
    violations_body(dvhub_config::load::save_violations(cfg, dvhub_config::load::now_ms()).unwrap_or_default(), cfg)
}

fn violations_body(v: Vec<dvhub_config::Violation>, cfg: &Value) -> Option<Box<Value>> {
    (!v.is_empty()).then(|| Box::new(crate::config_violations::invalid_values_body(&v, cfg)))
}

/// Leer im Sinn des Netz-Standards: `null` oder ein leerer Text.
fn blank_setpoint(x: &Value) -> bool {
    x.is_null() || x.as_str().is_some_and(|s| s.trim().is_empty())
}

/// Was aus einem Import ohne Netz-Standard wurde.
#[derive(Clone, Copy)]
enum GridDefault {
    /// Der Wert dieser Box bleibt.
    Box,
    /// Die Box hat keinen eigenen, die Sicherung einen leeren: Es gilt die Werksvorgabe.
    Factory,
}

/// Import ohne Netz-Standard (R2-2-5, R3-2-4): Bringt die Sicherung keinen mit, weil das Feld fehlt oder leer ist, bleibt der
/// Eintrag dieser Box, wie er ist: ihr eigener Wert, ihr leerer Bestand oder keiner (dann gilt die Werksvorgabe). So bleibt eine
/// Sicherung ohne ihn einspielbar, etwa beim Geräte-Tausch auf eine frische Box, und ein Import ändert den Sollwert, der ohne
/// aktive Regel gilt, nur mit einem ausdrücklichen Wert. Geleert wird der Netz-Standard so nie (D1-7).
fn keep_grid_default(config: &mut Map<String, Value>, raw_cur: &Value) -> Option<GridDefault> {
    const KEY: &str = "defaultGridSetpointW";
    let imported = config.get("schedule").and_then(|s| s.get(KEY));
    if imported.is_some_and(|x| !blank_setpoint(x)) {
        return None;
    }
    let blank = imported.is_some();
    let Some(own) = raw_cur.pointer("/schedule/defaultGridSetpointW") else {
        // Die Box hat keinen Eintrag: Fehlt das Feld, ändert sich nichts. Ein leerer Wert der Sicherung weicht der Werksvorgabe.
        if !blank {
            return None;
        }
        config.get_mut("schedule")?.as_object_mut()?.remove(KEY);
        return Some(GridDefault::Factory);
    };
    config.entry("schedule").or_insert_with(|| json!({})).as_object_mut()?.insert(KEY.into(), own.clone());
    (!blank_setpoint(own)).then_some(GridDefault::Box)
}

/// Hinweis an den Kunden zu [`keep_grid_default`], mit dem Wert, der jetzt gilt.
fn grid_default_hint(kind: GridDefault, effective: &Value) -> String {
    let now = effective.pointer("/schedule/defaultGridSetpointW").and_then(Value::as_f64).map(crate::config_violations::de_number);
    let value = now.map_or_else(String::new, |n| format!(": {n} W"));
    match kind {
        GridDefault::Box => format!("In der Sicherung fehlt der Netz-Standard. Der Wert dieser Box bleibt{value}."),
        GridDefault::Factory => format!(
            "In der Sicherung fehlt der Netz-Standard. Es gilt die Werksvorgabe{value}. Du kannst ihn im Leitstand unter „Standards“ ändern (Feld „Grid“)."
        ),
    }
}

/// Ablehnung ungültiger Werte. Importierte Handregeln gehen einen eigenen Weg; geprüft wird alles zusammen, damit nichts
/// halb ankommt.
fn refuse_invalid(ctx: &Ctx, actor: &Value, config: &Value, raw_cur: &Value, rules: Option<&[Value]>) -> Option<Response> {
    let mut checked = config.clone();
    if let Some(rules) = rules {
        checked["schedule"]["rules"] = Value::Array(rules.to_vec());
    }
    let mut v = dvhub_config::load::save_violations(&checked, dvhub_config::load::now_ms()).unwrap_or_default();
    // Wie `POST /api/schedule/config`: der Netz-Standard lässt sich ändern, aber nicht leeren. Ein Bestand ohne Standard
    // bleibt speicherbar (der Takt nimmt den Sollwert dann selbst zurück). Ein Import kommt hier nie leer an
    // ([`keep_grid_default`]).
    let grid = |c: &Value| c.pointer("/schedule/defaultGridSetpointW").cloned();
    if grid(&checked).is_some_and(|x| blank_setpoint(&x)) && !grid(raw_cur).is_some_and(|x| blank_setpoint(&x)) {
        v.push(dvhub_config::Violation {
            path: "schedule.defaultGridSetpointW".into(),
            value: None,
            reason: crate::config_violations::REQUIRED.into(),
            protected: false,
        });
    }
    let body = violations_body(v, &checked)?;
    let paths: Vec<&Value> = body["fields"].as_array().into_iter().flatten().map(|f| &f["path"]).collect();
    push(ctx, "config_save_refused_invalid", json!({ "paths": paths }), actor);
    Some(json(StatusCode::BAD_REQUEST, &body))
}

fn migration_dirs(ctx: &Ctx) -> MigrationDirs {
    let data = std::env::var_os("DV_DATA_DIR").map(std::path::PathBuf::from).unwrap_or_else(|| ctx.paths.data_dir.clone());
    MigrationDirs { data_dir: Some(data), config_dir: ctx.config.current().path.parent().map(std::path::Path::to_path_buf) }
}

async fn get_config(_req: Request, ctx: Ctx) -> Response {
    json(StatusCode::OK, &config_api_payload(&ctx))
}

fn header<'a>(h: &'a http::HeaderMap, k: &str) -> Option<&'a str> {
    h.get(k).and_then(|v| v.to_str().ok())
}

fn export_actor(req_headers: &http::HeaderMap, ctx: &Ctx, raw_ip: &str) -> (Value, Value) {
    let actor = header(req_headers, "x-actor").filter(|s| !s.is_empty()).unwrap_or("admin").to_string();
    let ip = derive_client_ip(raw_ip, req_headers, &ctx.config.effective());
    (Value::String(actor), Value::String(ip))
}

async fn export_plain(req: Request, ctx: Ctx) -> Response {
    let actor = actor_context(&req);
    let (who, ip) = export_actor(req.headers(), &ctx, &socket_ip(&req));
    push_sev(
        &ctx,
        "config_exported",
        json!({ "actor": who, "actorIp": ip, "redactedKeyCount": all_redacted_paths().count() }),
        &actor,
        dvhub_core::Severity::Info,
    );
    download_json("dvhub-config.json", &with_schedule_rules(&ctx, redact_config(&ctx.config.current().raw_config)).await)
}

async fn export_encrypted(req: Request, ctx: Ctx) -> Response {
    let actor = actor_context(&req);
    let raw_ip = socket_ip(&req);
    let (parts, body) = match read_json_body(req).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let password = body.get("password").and_then(Value::as_str).unwrap_or("").to_string();
    if password.is_empty() {
        return bad("password_required");
    }
    if dvhub_config::js::utf16_len(&password) < 8 {
        return bad("password_too_short");
    }
    let raw = ctx.config.current().raw_config.clone();
    let token = raw.get("apiToken").filter(|v| dvhub_config::js::truthy(Some(v))).and_then(Value::as_str).map(str::to_string);
    let dirs = migration_dirs(&ctx);
    let raw2 = raw.clone();
    // PBKDF2 mit 210 000 Runden: nicht im Reaktor-Faden.
    let bundle = tokio::task::spawn_blocking(move || {
        let files = sc::collect_migration_files(&dirs);
        sc::encrypt_secrets(&raw2, &password, Some(&files), token.as_deref())
    })
    .await
    .unwrap_or_else(|e| Err(CryptoError::Other(e.to_string())));
    let bundle = match bundle {
        Ok(b) => b,
        Err(e) => return bad(&e.to_string()),
    };
    let mut out = with_schedule_rules(&ctx, redact_config(&raw)).await;
    let count = bundle.as_ref().and_then(|b| b["paths"].as_array().map(Vec::len)).unwrap_or(0);
    if let (Some(b), Some(m)) = (bundle, out.as_object_mut()) {
        m.insert("_encryptedSecrets".into(), b);
    }
    // Eine Sicherung, die der eigene Import ablehnen würde, gar nicht erst als Erfolg ausgeben.
    if serde_json::to_vec(&out).map_or(0, |v| v.len()) > dvhub_core::http::MAX_IMPORT_BODY_BYTES {
        return json(StatusCode::PAYLOAD_TOO_LARGE, &json!({ "ok": false, "error": "export_too_large" }));
    }
    let (who, ip) = export_actor(&parts.headers, &ctx, &raw_ip);
    push_sev(
        &ctx,
        "config_exported",
        json!({ "actor": who, "actorIp": ip, "redactedKeyCount": all_redacted_paths().count(), "encryptedSecretCount": count }),
        &actor,
        dvhub_core::Severity::Info,
    );
    json(StatusCode::OK, &out)
}

async fn post_config(req: Request, ctx: Ctx) -> Response {
    save_route(req, ctx, false).await
}

async fn post_import(req: Request, ctx: Ctx) -> Response {
    save_route(req, ctx, true).await
}

/// `hasValidBearer(req)`.
pub(crate) fn has_valid_bearer(h: &http::HeaderMap, cfg: &Value) -> bool {
    dvhub_core::http::has_valid_bearer(h, cfg)
}

/// `rejectedMigrationVpnFiles(files)`.
pub fn rejected_migration_vpn_files(files: &Map<String, Value>) -> Vec<Value> {
    let mut out = Vec::new();
    for (key, b64) in files {
        let Some(b64) = b64.as_str() else { continue };
        if !key.starts_with("config/vpn/profiles/") {
            continue;
        }
        let name = key.rsplit('/').next().unwrap_or("");
        let content = String::from_utf8_lossy(&sc::node_b64_decode(b64)).into_owned();
        let errors = vpn_dangerous_errors(name, &content);
        if !errors.is_empty() {
            out.push(json!({ "file": key, "errors": errors }));
        }
    }
    out
}

const OVPN_DANGEROUS: &[&str] = &[
    "up",
    "down",
    "route-up",
    "route-pre-down",
    "ipchange",
    "client-connect",
    "client-disconnect",
    "learn-address",
    "tls-verify",
    "auth-user-pass-verify",
    "management-external-key",
    "plugin",
    "script-security",
    "iproute",
    "tls-crypt-v2-verify",
    "management",
    "management-client-auth",
    "management-client-user",
    "management-client-group",
];
const OVPN_CERT_TAGS: &[&str] = &["ca", "cert", "key", "tls-auth", "tls-crypt", "dh", "extra-certs", "pkcs12"];

/// `/^(\w+)\s*=/` → Schlüssel.
fn kv_key(line: &str) -> Option<String> {
    let end = line.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(line.len());
    if end == 0 {
        return None;
    }
    let rest = line[end..].trim_start_matches(dvhub_config::js::is_js_space);
    rest.starts_with('=').then(|| line[..end].to_string())
}

/// `/^<([a-z0-9-]+)>$/i` bzw. `/^<\/([a-z0-9-]+)>$/i` → Name klein.
fn ovpn_tag(line: &str, close: bool) -> Option<String> {
    let inner = line.strip_prefix(if close { "</" } else { "<" })?.strip_suffix('>')?;
    (!inner.is_empty() && inner.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).then(|| inner.to_lowercase())
}

fn word_then_space(t: &str, w: &str) -> bool {
    t.strip_prefix(w).is_some_and(|r| r.starts_with(dvhub_config::js::is_js_space))
}

/// `validateVpnProfileFile(name, content, { dangerousOnly: true }).errors` (vpn-manager.js): nur, was Code mit
/// Root-Rechten ausführen kann.
pub fn vpn_dangerous_errors(name: &str, content: &str) -> Vec<String> {
    let n = name.to_lowercase();
    let lines: Vec<&str> = content.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let trim = dvhub_config::js::trim;
    let mut errors = Vec::new();
    if n.ends_with(".ovpn") {
        let mut in_cert: Option<String> = None;
        for raw in lines {
            // validateStoredOvpn: die erzwungene Zeile `script-security 0` (`/^\s*script-security\s+0\s*$/`) ist erlaubt.
            let t = trim(raw);
            if word_then_space(t, "script-security") && trim(&t["script-security".len()..]) == "0" {
                continue;
            }
            if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
                continue;
            }
            let open = ovpn_tag(t, false);
            let close = ovpn_tag(t, true);
            if let Some(o) = &open
                && OVPN_CERT_TAGS.contains(&o.as_str())
            {
                in_cert = Some(o.clone());
                continue;
            }
            if close.is_some() && in_cert == close {
                in_cert = None;
                continue;
            }
            if in_cert.is_some() {
                continue;
            }
            if open.as_deref() == Some("connection") || close.as_deref() == Some("connection") {
                continue;
            }
            let directive = t.split(dvhub_config::js::is_js_space).next().unwrap_or("").to_lowercase();
            if OVPN_DANGEROUS.contains(&directive.as_str()) {
                errors.push(format!("Blocked dangerous directive: {directive}"));
            }
        }
    } else if n == "ipsec.conf" {
        errors.extend(lines.into_iter().filter_map(dvhub_config::ipsec_profile::line_error));
    } else if n == "ipsec.secrets" {
        errors.extend(lines.into_iter().filter_map(dvhub_config::ipsec_profile::secrets_line_error));
    } else if n.ends_with(".conf") {
        for raw in lines {
            let t = trim(raw);
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            if let Some(k) = kv_key(t)
                && ["postup", "preup", "postdown", "predown"].contains(&k.to_lowercase().as_str())
            {
                errors.push(format!("Blocked dangerous WireGuard directive: {k}"));
            }
        }
    }
    errors
}

/// `getByPath` mit hasOwnProperty.
fn get_own<'a>(obj: &'a Value, dot: &str) -> Option<&'a Value> {
    let mut o = obj;
    for k in dot.split('.') {
        o = match o {
            Value::Object(m) => m.get(k)?,
            Value::Array(a) => a.get(k.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(o)
}

fn legal_gate_on(p: &str, v: Option<&Value>) -> bool {
    if p == "optimizer.mispel.mode" {
        matches!(v.and_then(Value::as_str), Some("pauschal" | "abgrenzung"))
    } else {
        v == Some(&Value::Bool(true))
    }
}

fn js_str(v: Option<&Value>) -> String {
    dvhub_config::js::to_js_string(v)
}

/// `isAllowedVehicleUrl(raw)` (services/vehicle-pull).
pub fn is_allowed_vehicle_url(raw: &str) -> bool {
    let Some(u) = wurl::parse(dvhub_config::js::trim(raw)) else { return false };
    if u.scheme != "http" && u.scheme != "https" {
        return false;
    }
    if !u.username.is_empty() || !u.password.is_empty() {
        return false;
    }
    let host = u.hostname.to_lowercase();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return false;
    }
    let v4: Option<Vec<u32>> = {
        let p: Vec<&str> = host.split('.').collect();
        (p.len() == 4 && p.iter().all(|x| (1..=3).contains(&x.len()) && x.bytes().all(|b| b.is_ascii_digit())))
            .then(|| p.iter().map(|x| x.parse().unwrap_or(999)).collect::<Vec<u32>>())
            .filter(|n| n.iter().all(|x| *x <= 255))
    };
    let local = if let Some(v) = v4 {
        if v[0] == 0 || v[0] >= 224 || (v[0] == 169 && v[1] == 254) {
            return false;
        }
        v[0] == 127 || v[0] == 10 || (v[0] == 172 && (16..=31).contains(&v[1])) || (v[0] == 192 && v[1] == 168)
    } else if host.contains(':') {
        if host == "::" || ["fe8", "fe9", "fea", "feb", "ff"].iter().any(|p| host.starts_with(p)) {
            return false;
        }
        host == "::1" || host.starts_with("fc") || host.starts_with("fd")
    } else {
        host == "localhost" || host.ends_with(".local")
    };
    if u.scheme == "http" {
        return local;
    }
    true
}

/// `isAllowedRemoteEndpoint(raw)` = `isTrustedProofEndpoint(raw)` (eos-remote.js; `TRUSTED_PROOF_DOMAIN` dvhub.de,
/// `DVHUB_EOS_REMOTE_TRUSTED_HOSTS`).
pub fn is_allowed_remote_endpoint(raw: &str) -> bool {
    let Some(u) = wurl::parse(dvhub_config::js::trim(raw)) else { return false };
    if u.scheme != "https" || !u.username.is_empty() || !u.password.is_empty() {
        return false;
    }
    if !matches!(classify_host(&u.hostname), HostKind::Public | HostKind::Name) {
        return false;
    }
    let host = u.hostname.to_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host);
    if host == "dvhub.de" || host.ends_with(".dvhub.de") {
        return true;
    }
    std::env::var("DVHUB_EOS_REMOTE_TRUSTED_HOSTS")
        .unwrap_or_default()
        .split(',')
        .map(|h| {
            let h = dvhub_config::js::trim(h).to_lowercase();
            h.strip_suffix('.').map(str::to_string).unwrap_or(h)
        })
        .any(|h| !h.is_empty() && h == host)
}

/// `supportTunnelKeptConfigRoots()` (support-tunnel-policy.js).
const SUPPORT_KEPT_ROOTS: &[&str] = crate::support_audit::KEPT_CONFIG_ROOTS;

/// `isSupportTunnelKeptMigrationFile(rel)`.
fn is_support_kept_migration_file(rel: &str) -> bool {
    rel == "data/datenspende.json" || rel.starts_with("data/support/")
}

fn bad(code: &str) -> Response {
    json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": code }))
}

async fn save_route(req: Request, ctx: Ctx, is_import: bool) -> Response {
    let actor = actor_context(&req);
    let support = req.extensions().get::<crate::auth::SupportTunnel>().is_some();
    let limit = if is_import { dvhub_core::http::MAX_IMPORT_BODY_BYTES } else { dvhub_core::http::MAX_BODY_BYTES };
    let (parts, body) = match dvhub_core::http::read_json_body_limit(req, limit).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let headers = parts.headers;
    if !body.get("config").is_some_and(Value::is_object) {
        return bad("config object required");
    }
    // Lesen des aktuellen Stands, Zusammenführen, Prüfen, Schreiben und Veröffentlichen unter einer Sperre
    // (Befund V-API1): ein gleichzeitiger zweiter Speichervorgang sieht erst den fertigen Stand des ersten.
    ctx.config.clone().with_edit_lock(save_route_locked(ctx, actor, support, headers, body, is_import)).await
}

async fn save_route_locked(ctx: Ctx, actor: Value, support: bool, headers: http::HeaderMap, mut body: Value, is_import: bool) -> Response {
    let Some(b) = body.as_object_mut() else { return bad("config object required") };
    let imported_rules =
        if is_import { b["config"].get("schedule").and_then(|s| s.get("rules")).and_then(Value::as_array).cloned() } else { None };
    for k in ["config", "base"] {
        if let Some(Value::Object(s)) = b.get_mut(k).and_then(|c| c.get_mut("schedule")) {
            s.remove("rules");
        }
    }
    let raw_cur = ctx.config.current().raw_config.clone();
    if !is_import
        && b.get("base").is_some_and(Value::is_object)
        && let Some(r) = merge_against_base(b, &raw_cur)
    {
        return r;
    }
    let migrate = b.get("migrate") == Some(&json!(true));
    if migrate && let Some(r) = check_migrate_auth(&ctx, &headers, &actor, &raw_cur) {
        return r;
    }
    let password = b.get("password").and_then(Value::as_str).unwrap_or("").to_string();
    let overwrite_broken = b.get("confirmOverwriteBrokenConfig") == Some(&json!(true));
    // Ersatzwerte von Schutzgrenzen, die der Kunde ausdrücklich übernimmt; ein Import gilt als Ganzes.
    let confirmed = if is_import {
        dvhub_config::Confirmed::All
    } else {
        let f = b.get("confirmFields").and_then(Value::as_array).into_iter().flatten();
        dvhub_config::Confirmed::Fields(f.filter_map(Value::as_str).map(String::from).collect())
    };
    let Some(Value::Object(config)) = b.get_mut("config") else { return bad("config object required") };
    let mut config = std::mem::take(config);
    let grid_default = if is_import { keep_grid_default(&mut config, &raw_cur) } else { None };
    let carried = pk::protect_own_route_keys(&mut config, &raw_cur, is_import);
    let mut migration_files: Option<Map<String, Value>> = None;
    if let Err(r) = import_encrypted_secrets(&ctx, &actor, &mut config, &password, migrate, &carried, &mut migration_files).await {
        return r;
    }
    if !config.contains_key("apiToken") && raw_cur.get("apiToken").is_some() {
        config.insert("apiToken".into(), json!(REDACTED));
    }
    if support {
        for key in SUPPORT_KEPT_ROOTS {
            match raw_cur.get(*key) {
                None => {
                    config.remove(*key);
                }
                Some(v) => {
                    config.insert((*key).into(), v.clone());
                }
            }
        }
        if let Some(files) = migration_files.as_mut() {
            let kept: Vec<String> = files.keys().filter(|f| is_support_kept_migration_file(f)).cloned().collect();
            for f in &kept {
                files.remove(f);
            }
            if !kept.is_empty() {
                push(&ctx, "support_tunnel_migration_files_kept", json!({ "files": kept }), &actor);
            }
        }
    }
    if let Some(Value::String(t)) = config.get("apiToken")
        && !t.is_empty()
        && t != REDACTED
        && let Err(code) = config_model::validate_api_token_strength(t)
    {
        return bad(code);
    }
    if let Some(r) = check_token_chars(&config, &raw_cur) {
        return r;
    }
    if let Some(r) = check_token_change(&ctx, &headers, &actor, &config, &raw_cur) {
        return r;
    }
    if let Some(r) = check_backup_target_change(&ctx, &headers, &actor, &config, &raw_cur) {
        return r;
    }
    if let Some(r) = check_security_change(&ctx, &headers, &actor, &config, &raw_cur) {
        return r;
    }
    if let Some(r) = check_lock_out(&ctx, &headers, &actor, &config, &raw_cur) {
        return r;
    }
    keep_setup_completed(&mut config, &raw_cur);
    let unknown: Vec<&String> = config.keys().filter(|k| !config_model::is_allowed_config_root(k)).collect();
    if !unknown.is_empty() {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "unknown_config_paths", "paths": unknown }));
    }
    let mut config_v = Value::Object(config);
    if !is_import {
        config_v = dvhub_config::load::freeze_closed_periods(&raw_cur, &config_v, dvhub_config::load::now_ms());
    }
    if let Some(e) = dvhub_config::pv_plants::pv_plant_set_save_error(&config_v, &raw_cur) {
        return bad(&e);
    }
    if let Some((code, detail)) = config_model::ev_cars_save_error(&config_v) {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": code, "detail": detail }));
    }
    if let Some(r) = validate_config_urls(&config_v, &raw_cur) {
        return r;
    }
    let eff = ctx.config.effective();
    let setting_token = matches!(config_v.get("apiToken"), Some(Value::String(s)) if !s.is_empty() && s != REDACTED);
    let setup_phase = !dvhub_config::js::truthy(eff.get("apiToken")) && setting_token;
    if setup_phase && let Err(r) = setup::require_bootstrap_token(&ctx, &headers, &actor) {
        return r;
    }
    if let Some(r) = check_legal_gates(&ctx, &headers, &actor, &config_v, &eff) {
        return r;
    }
    if let Some(r) = refuse_invalid(&ctx, &actor, &config_v, &raw_cur, imported_rules.as_deref()) {
        return r;
    }
    let api_token_after = config_v.get("apiToken").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let (result, written) =
        match save_and_apply_locked(&ctx, config_v, dvhub_config::SaveOptions { overwrite_broken, confirmed }, migration_files).await {
            Ok(r) => r,
            Err(ImportFailure::Save(SaveFailure::Broken { body, broken_copy })) => {
                push(&ctx, "config_save_refused_broken", json!({ "brokenCopy": broken_copy }), &actor);
                return json(StatusCode::CONFLICT, &body);
            }
            Err(ImportFailure::Files(e)) => {
                push(&ctx, "config_import_migration_error", json!({"error":e}), &actor);
                return json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({"ok":false,"error":"migration_files_failed","migration":{"error":e}}),
                );
            }
            Err(ImportFailure::Save(SaveFailure::Invalid(body))) => return json(StatusCode::BAD_REQUEST, &body),
            Err(ImportFailure::Save(SaveFailure::Other(e))) => {
                // Node: unbehandelter Fehler → äußerer Fang von handleRequest.
                tracing::error!("config speichern: {e}");
                return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e }));
            }
        };
    let mut rules_unsaved = false;
    if let Some(rules) = imported_rules
        && let Some(r) = ctx.ports.schedule_rules.get().replace_manual_rules(&rules).await
    {
        push(&ctx, "config_import_schedule_rules", json!({ "count": r.count, "persisted": r.persisted }), &actor);
        rules_unsaved = !r.persisted;
    }
    let migration = written.map_or(Value::Null, |files| {
        push(&ctx, "config_import_migration_files", json!({"files":files}), &actor);
        json!({"files":files,"apiToken":api_token_after})
    });
    if setup_phase {
        setup::consume_bootstrap_token(&ctx);
        push(&ctx, "setup_bootstrap_consumed", json!({}), &actor);
    }
    crate::support_audit::set_explicit_changes(result.changed_paths.clone(), migrate);
    push(
        &ctx,
        "config_saved",
        json!({
            "changedPaths": result.changed_paths,
            "pathCount": result.changed_paths.len(),
            "restartRequired": result.restart_required,
            "source": if is_import { "import" } else { "settings" },
        }),
        &actor,
    );
    if result.changed_paths.iter().any(|p| p.starts_with("schedule.smallMarketAutomation")) {
        ctx.ports.market_automation.get().regenerate_forced();
    }
    if config_model::config_change_needs_eos_replan(&result.changed_paths) {
        ctx.ports.eos_replan.get().request_replan("config");
    }
    let license_cap_warning = license_cap_warning(&ctx);
    let c = ctx.config.current();
    let migrated_files = migration.get("files").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
    let mut out = json!({
            "ok": true,
            "meta": config_meta_payload(&ctx),
            "config": redact_config(&c.raw_config),
            "effectiveConfig": redact_config(&c.effective_config),
            "changedPaths": result.changed_paths,
            "restartRequired": result.restart_required || migrated_files,
            "restartRequiredPaths": result.restart_required_paths,
            "licenseCapWarning": license_cap_warning,
            "migration": migration,
            "referenceData": { "applicableValues": ctx.ports.market_values.get().applicable_value_status() },
    });
    if let Some(kind) = grid_default {
        out["hint"] = json!(grid_default_hint(kind, &c.effective_config));
    }
    if rules_unsaved {
        out["persisted"] = json!(false);
        out["notice"] = json!(
            "Die importierten Zeitplan-Regeln sind aktiv, ließen sich aber nicht speichern und gelten nur bis zum Neustart. Bitte freien Speicherplatz und Schreibrechte prüfen."
        );
    }
    json(StatusCode::OK, &out)
}

/// Dreiwege-Zusammenführung gegen den Stand, den die Oberfläche geladen hat; bei Konflikten 409, sonst ersetzt das Ergebnis `config`.
fn merge_against_base(b: &mut Map<String, Value>, raw_cur: &Value) -> Option<Response> {
    let (merged, conflicts) = config_base_merge::merge_against_base_with_conflicts(&b["config"], &b["base"], &redact_config(raw_cur));
    let conflicts: Vec<Value> = conflicts
        .into_iter()
        .filter(|c| {
            let p = c["path"].as_str().unwrap_or("");
            !pk::OWN_ROUTE_KEYS.iter().any(|k| p == *k || p.starts_with(&format!("{k}.")))
        })
        .collect();
    if !conflicts.is_empty() && b.get("overwriteConflicts") != Some(&json!(true)) {
        let shown: Vec<Value> = conflicts
            .into_iter()
            .map(|c| if is_redacted_path(c["path"].as_str().unwrap_or("")) { json!({ "path": c["path"], "secret": true }) } else { c })
            .collect();
        return Some(json(StatusCode::CONFLICT, &json!({ "ok": false, "error": "config_conflict", "conflicts": shown })));
    }
    b.insert("config".into(), merged);
    None
}

/// Ein vorhandenes API-Token ersetzt oder löscht nur, wer es kennt (SI-1): sonst wären alle Routen mit Tokenpflicht mit
/// einem Speichervorgang umgangen.
fn check_token_change(
    ctx: &Ctx,
    headers: &http::HeaderMap,
    actor: &Value,
    config: &Map<String, Value>,
    raw_cur: &Value,
) -> Option<Response> {
    let cur = raw_cur.get("apiToken").and_then(Value::as_str).filter(|t| !t.is_empty())?;
    let next = config.get("apiToken")?;
    if next == REDACTED || next == cur || has_valid_bearer(headers, &ctx.config.effective()) {
        return None;
    }
    push(ctx, "config_token_change_denied", json!({ "reason": "token_required" }), actor);
    Some(crate::auth::token_required(if header(headers, "authorization").is_none() { "bearer_missing" } else { "bearer_invalid" }))
}

/// Ein neues Token muss unverändert in einen HTTP-Kopf passen: Leerzeichen am Rand schneidet der Browser ab, Umlaute
/// kommen nicht oder verfälscht an. Gespeichert wäre so ein Token eine Aussperrung.
fn check_token_chars(config: &Map<String, Value>, raw_cur: &Value) -> Option<Response> {
    let next = config.get("apiToken")?.as_str().filter(|t| *t != REDACTED)?;
    if raw_cur.get("apiToken").and_then(Value::as_str) == Some(next) || next.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return None;
    }
    Some(json(
        StatusCode::BAD_REQUEST,
        &json!({
            "ok": false,
            "error": "token_invalid_chars",
            "detail": "Das API-Token darf nur Buchstaben ohne Umlaute, Ziffern und Satzzeichen enthalten, keine Leerzeichen.",
        }),
    ))
}

/// Verlangt diese Zugriffsstufe vom Heimnetz ein Token?
pub(crate) fn lan_needs_token(cfg: &Value) -> bool {
    matches!(cfg.pointer("/security/lanTrust").and_then(Value::as_str), Some("restricted" | "strict"))
}

/// Keine Speicherung hinterlässt eine Box, deren Heimnetz ein Token braucht, das es nicht gibt: Aus dieser Lage führt in
/// der Oberfläche kein Weg zurück.
fn check_lock_out(ctx: &Ctx, headers: &http::HeaderMap, actor: &Value, config: &Map<String, Value>, raw_cur: &Value) -> Option<Response> {
    let cur_token = raw_cur.get("apiToken").and_then(Value::as_str).unwrap_or("");
    let next_token = match config.get("apiToken").and_then(Value::as_str) {
        Some(t) if t == REDACTED => cur_token,
        t => t.unwrap_or(""),
    };
    if !next_token.is_empty() {
        return None;
    }
    let next = Value::Object(config.clone());
    let detail = if lan_needs_token(&next) && !(cur_token.is_empty() && lan_needs_token(&ctx.config.effective())) {
        "Nichts gespeichert: Ohne API-Token käme danach niemand mehr in die Oberfläche. Erst unter System → Zugang \u{201e}Token neu erzeugen\u{201c}, dann den Zugriffsschutz umstellen. Soll das Token weg, stelle den Zugriffsschutz auf \u{201e}Offen\u{201c}."
    } else if shuts_out_caller(ctx, actor, headers, &next, !cur_token.is_empty()) {
        "Nichts gespeichert: Dein Gerät läge danach nicht mehr im Heimnetz, und ein API-Token gibt es nicht. Erst unter System → Zugang \u{201e}Token neu erzeugen\u{201c}."
    } else {
        return None;
    };
    push(ctx, "config_lock_out_refused", json!({}), actor);
    Some(json(
        StatusCode::BAD_REQUEST,
        &json!({
            "ok": false,
            "error": "access_would_lock_out",
            "detail": detail,
        }),
    ))
}

/// Liegt der Aufrufer nach den Heimnetz-Listen (`lanCidrs`, `trustedClientIps`) von `next` draußen? Gefragt wird, wenn sich
/// die Listen ändern oder das Token wegfällt (`token_goes`). Der Rechner selbst bleibt immer drin.
pub(crate) fn shuts_out_caller(ctx: &Ctx, actor: &Value, headers: &http::HeaderMap, next: &Value, token_goes: bool) -> bool {
    let eff = ctx.config.effective();
    let list = |cfg: &Value, key: &str| -> Vec<String> {
        let a = cfg.pointer(&format!("/security/{key}")).and_then(Value::as_array);
        a.into_iter().flatten().filter_map(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string).collect()
    };
    let (cidrs, trusted) = (list(next, "lanCidrs"), list(next, "trustedClientIps"));
    let changed = cidrs != list(&eff, "lanCidrs") || trusted != list(&eff, "trustedClientIps");
    if !(changed || token_goes && (!cidrs.is_empty() || !trusted.is_empty())) {
        return false;
    }
    let ip = derive_client_ip(actor["actor_ip"].as_str().unwrap_or(""), headers, &eff);
    let ip = ip.strip_prefix("::ffff:").unwrap_or(&ip);
    if ip.is_empty() || crate::auth::is_loopback_ip(ip) {
        return false;
    }
    outside_lists(ip, &cidrs, &trusted, &dvhub_config::ip_access::own_ipv6_prefixes())
}

/// Liegt `ip` außerhalb der Listen? Leere `cidrs` = private Adressen und das eigene IPv6-Präfix (`own_v6`), wie beim Zugriff.
fn outside_lists(ip: &str, cidrs: &[String], trusted: &[String], own_v6: &[([u16; 8], u32)]) -> bool {
    let in_range = if cidrs.is_empty() {
        dvhub_config::ip_access::is_default_private_addr(ip, own_v6)
    } else {
        cidrs.iter().any(|c| dvhub_config::ip_access::ip_matches_cidr(ip, c))
    };
    !in_range || (!trusted.is_empty() && !trusted.iter().any(|t| t.strip_prefix("::ffff:").unwrap_or(t) == ip))
}

#[cfg(test)]
mod netz_tests {
    use super::*;

    /// Wer eine Liste leert und aus dem eigenen IPv6-Netz kommt, bleibt drin.
    #[test]
    fn eigenes_ipv6_netz_zaehlt_bei_leerer_liste() {
        let own = [([0x2001, 0x0db8, 1, 2, 0, 0, 0, 1], 64)];
        let lan = "2001:db8:1:2::5";
        assert!(!shuts_out(lan, &own));
        assert!(shuts_out("2001:db8:9:9::5", &own), "fremdes Netz");
    }

    fn shuts_out(ip: &str, own: &[([u16; 8], u32)]) -> bool {
        outside_lists(ip, &[], &[], own)
    }
}

/// Wohin die automatische Sicherung geht und womit sie sich dort anmeldet.
const BACKUP_TARGET_PATHS: &[&str] = &[
    "dbBackup.targetType",
    "dbBackup.destinationDir",
    "dbBackup.smb.host",
    "dbBackup.smb.share",
    "dbBackup.smb.path",
    "dbBackup.smb.username",
    "dbBackup.smb.password",
];

/// Die Sicherung enthält die ganze Datenbank: Hat die Box ein Token, legt nur ein neues Ziel fest, wer es kennt. Leeren
/// (die Sicherung läuft dann nirgendwohin), Zeitplan und Umfang bleiben frei; Vorgabewerte aus dem Formular sind keine
/// Änderung.
fn check_backup_target_change(
    ctx: &Ctx,
    headers: &http::HeaderMap,
    actor: &Value,
    config: &Map<String, Value>,
    raw_cur: &Value,
) -> Option<Response> {
    raw_cur.get("apiToken").and_then(Value::as_str).filter(|t| !t.is_empty())?;
    let eff = ctx.config.effective();
    if has_valid_bearer(headers, &eff) {
        return None;
    }
    let next = json!({ "dbBackup": config.get("dbBackup")? });
    let next = restore_redacted(&next, raw_cur);
    let text = |v: Option<&Value>| match v {
        None | Some(Value::Null) => String::new(),
        v => js_str(v),
    };
    let changed: Vec<&str> = BACKUP_TARGET_PATHS
        .iter()
        .copied()
        .filter(|p| {
            let n = text(get_own(&next, p));
            !n.is_empty() && n != text(get_own(raw_cur, p)) && n != text(get_own(&eff, p))
        })
        .collect();
    if changed.is_empty() {
        return None;
    }
    push(ctx, "config_backup_target_change_denied", json!({ "reason": "token_required", "paths": changed }), actor);
    Some(change_needs_token(headers, "dbBackup", "Das Ziel der automatischen Sicherung ändert"))
}

/// 401 für eine Änderung, die das Token braucht; `path` sagt der Oberfläche, wonach sie fragt.
fn change_needs_token(headers: &http::HeaderMap, path: &str, what: &str) -> Response {
    let falsch = header(headers, "authorization").is_some();
    json(
        StatusCode::UNAUTHORIZED,
        &json!({
            "ok": false,
            "error": "token_required",
            "reason": if falsch { "bearer_invalid" } else { "bearer_missing" },
            "path": path,
            "detail": format!(
                "{}{what} nur, wer das API-Token dieser DVhub-Box kennt. Es wurde nichts gespeichert. {}",
                if falsch { "Das eingegebene API-Token stimmt nicht. " } else { "" },
                crate::auth::TOKEN_REQUIRED_HINT
            ),
        }),
    )
}

/// Wer ohne Token zugreifen darf (Heimnetz, Proxy, Namen der Box, fremde Webseiten).
const ACCESS_ROOTS: &[&str] = &["security", "allowedHosts", "trustProxy", "trustedProxyIps", "corsAllowedOrigins"];

/// Hat die Box ein Token, ändert nur den Zugriffsschutz, wer es kennt. Verglichen wird, was gilt (mit Vorgaben und
/// umgewandelten Schaltern): Weglassen setzt auf die Vorgabe zurück und ist auch eine Änderung, ausgefüllte Vorgaben nicht.
fn check_security_change(
    ctx: &Ctx,
    headers: &http::HeaderMap,
    actor: &Value,
    config: &Map<String, Value>,
    raw_cur: &Value,
) -> Option<Response> {
    raw_cur.get("apiToken").and_then(Value::as_str).filter(|t| !t.is_empty())?;
    if has_valid_bearer(headers, &ctx.config.effective()) {
        return None;
    }
    let cur = raw_cur.as_object()?;
    let effective = |m: &Map<String, Value>| {
        let part: Map<String, Value> = ACCESS_ROOTS.iter().filter_map(|k| Some(((*k).to_string(), m.get(*k)?.clone()))).collect();
        dvhub_config::normalize::normalize_config_input(&Value::Object(part), dvhub_config::load::now_ms()).ok().map(|n| n.effective_config)
    };
    let (old, new) = (effective(cur), effective(config));
    let get = |v: &Option<Value>, k: &str| v.as_ref().and_then(|v| v.get(k)).cloned();
    let changed: Vec<&str> =
        ACCESS_ROOTS.iter().copied().filter(|k| config.get(*k) != cur.get(*k) && (new.is_none() || get(&old, k) != get(&new, k))).collect();
    if changed.is_empty() {
        return None;
    }
    push(ctx, "config_security_change_denied", json!({ "reason": "token_required", "paths": changed }), actor);
    Some(change_needs_token(headers, "security", "Den Zugriffsschutz (wer ohne API-Token zugreifen darf) ändert"))
}

/// Eine eingerichtete Box bleibt eingerichtet: Das Speichern der Konfiguration öffnet das Einrichtungsfenster nicht wieder.
fn keep_setup_completed(config: &mut Map<String, Value>, raw_cur: &Value) {
    if raw_cur.get("setupCompleted") == Some(&json!(false)) || config.get("setupCompleted").is_none_or(|v| v == &json!(true)) {
        return;
    }
    config.insert("setupCompleted".into(), json!(true));
}

/// Geräte-Tausch (`migrate`) braucht das API-Token der Box bzw. ihr Setup-Token.
fn check_migrate_auth(ctx: &Ctx, headers: &http::HeaderMap, actor: &Value, raw_cur: &Value) -> Option<Response> {
    if dvhub_config::js::truthy(raw_cur.get("apiToken")) {
        if !has_valid_bearer(headers, &ctx.config.effective()) {
            push(ctx, "config_import_migrate_denied", json!({ "reason": "token_required" }), actor);
            return Some(json(
                StatusCode::UNAUTHORIZED,
                &json!({ "ok": false, "error": "migrate_token_required", "detail": "Ein Geräte-Tausch braucht das API-Token dieser Box." }),
            ));
        }
    } else {
        if header(headers, "x-bootstrap-token").is_none_or(str::is_empty) {
            push(ctx, "config_import_migrate_denied", json!({ "reason": "setup_token_required" }), actor);
            return Some(json(
                StatusCode::UNAUTHORIZED,
                &json!({ "ok": false, "error": "migrate_setup_token_required", "detail": "Diese Box hat kein API-Token — für den Geräte-Tausch das Setup-Token eingeben." }),
            ));
        }
        if let Err(r) = setup::require_bootstrap_token(ctx, headers, actor) {
            return Some(r);
        }
    }
    None
}

/// Entschlüsselt `_encryptedSecrets` aus dem Import und setzt sie in `config` ein; bei Geräte-Tausch auch Token und Dateien.
async fn import_encrypted_secrets(
    ctx: &Ctx,
    actor: &Value,
    config: &mut Map<String, Value>,
    password: &str,
    migrate: bool,
    carried: &Map<String, Value>,
    migration_files: &mut Option<Map<String, Value>>,
) -> Result<(), Response> {
    if let Some(blob) = config.remove("_encryptedSecrets")
        && (blob.is_object() || blob.is_array())
    {
        if password.is_empty() {
            return Err(bad("secrets_password_required"));
        }
        let pw = password.to_string();
        let res = tokio::task::spawn_blocking(move || sc::decrypt_secrets(&blob, &pw))
            .await
            .unwrap_or_else(|e| Err(CryptoError::Other(e.to_string())));
        let secrets = match res {
            Ok(s) => s,
            Err(e) => {
                let code = match e {
                    CryptoError::InvalidPassword => "secrets_password_invalid",
                    CryptoError::Unsupported => "secrets_format_unsupported",
                    _ => "secrets_decrypt_failed",
                };
                push(ctx, "config_import_secrets_failed", json!({ "reason": code }), actor);
                return Err(bad(code));
            }
        };
        *config = sc::apply_secrets(&Value::Object(std::mem::take(config)), &secrets).as_object().cloned().unwrap_or_default();
        if migrate {
            if let Some(t) = secrets.get("__apiToken").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                config.insert("apiToken".into(), Value::String(t.into()));
            }
            *migration_files = secrets.get("__files").and_then(Value::as_object).cloned();
            let rejected = migration_files.as_ref().map(rejected_migration_vpn_files).unwrap_or_default();
            if !rejected.is_empty() {
                push(
                    ctx,
                    "config_import_vpn_rejected",
                    json!({ "files": rejected.iter().map(|r| r["file"].clone()).collect::<Vec<_>>() }),
                    actor,
                );
                return Err(json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "ok": false, "error": "migration_vpn_profile_rejected", "files": rejected }),
                ));
            }
            let carried_applied = pk::apply_carried_keys(config, carried);
            if !carried_applied.is_empty() {
                push(ctx, "config_import_switches_carried", json!({ "keys": carried_applied }), actor);
            }
        }
        push(
            ctx,
            "config_import_secrets_restored",
            json!({
                "count": secrets.keys().filter(|k| !k.starts_with("__")).count(),
                "migrate": migrate,
                "files": migration_files.as_ref().map_or(0, Map::len),
            }),
            actor,
        );
    }
    Ok(())
}

/// Adressen in der Konfiguration: nur zulässige Ziele (EPEX, EOS-Proxy, Fahrzeug-URLs, ntfy).
fn validate_config_urls(config_v: &Value, raw_cur: &Value) -> Option<Response> {
    let set = |p: &str| get_own(config_v, p).filter(|v| dvhub_config::js::truthy(Some(v)));
    if let Some(u) = set("epex.priceApiUrl")
        && !wurl::parse(&js_str(Some(u))).is_some_and(|u| u.scheme == "https" && !is_internal_host(&u.hostname))
    {
        return Some(bad("invalid_epex_price_api_url"));
    }
    let norm_ep = |v: Option<&Value>| {
        let s = if matches!(v, None | Some(Value::Null)) { String::new() } else { js_str(v) };
        dvhub_config::js::trim(&s).trim_end_matches('/').to_string()
    };
    // Issue #58: ein unveränderter Altwert (z. B. http://eos:8503) steuert nichts mehr und hat kein Feld in der Oberfläche.
    if let Some(u) = set("optimizer.eosProxy.url")
        && norm_ep(Some(u)) != norm_ep(get_own(raw_cur, "optimizer.eosProxy.url"))
        && !wurl::parse(&js_str(Some(u))).is_some_and(|u| {
            u.scheme == "https" || (u.scheme == "http" && (is_private_or_loopback_host(&u.hostname) || u.hostname == "localhost"))
        })
    {
        return Some(bad("invalid_eos_proxy_url"));
    }
    for (key, err) in [("optimizer.evHttpUrl", "invalid_ev_http_url"), ("optimizer.evHaUrl", "invalid_ev_ha_url")] {
        if let Some(u) = set(key)
            && !is_allowed_vehicle_url(&js_str(Some(u)))
        {
            return Some(bad(err));
        }
    }
    if let Some(ep) = set("optimizer.eosProxy.remote.endpoint")
        && norm_ep(Some(ep)) != norm_ep(get_own(raw_cur, "optimizer.eosProxy.remote.endpoint"))
        && !is_allowed_remote_endpoint(&js_str(Some(ep)))
    {
        return Some(bad("invalid_eos_remote_endpoint"));
    }
    if let Some(n) = set("notifications.providers.ntfy.topicUrl") {
        let stored = get_own(raw_cur, "notifications.providers.ntfy.topicUrl");
        let stored_s = if matches!(stored, None | Some(Value::Null)) { String::new() } else { js_str(stored) };
        // D1-3: Die Oberfläche schickt die gespeicherte Adresse geschwärzt zurück – geprüft wird, was gespeichert würde.
        // Ein Platzhalter ohne passende Adresse wird beim Speichern geleert.
        let next = restore_access_url(&js_str(Some(n)), &stored_s).unwrap_or_default();
        if !next.is_empty() && dvhub_config::js::trim(&next) != dvhub_config::js::trim(&stored_s) && !is_allowed_outbound_url(&next) {
            return Some(bad("invalid_ntfy_topic_url"));
        }
    }
    None
}

/// Rechtliche Freigaben dürfen nur mit ausdrücklicher Bestätigung (Header) von aus auf an gestellt werden.
fn check_legal_gates(ctx: &Ctx, headers: &http::HeaderMap, actor: &Value, config_v: &Value, eff: &Value) -> Option<Response> {
    const LEGAL: &[&str] =
        &["optimizer.allowGridCharge", "optimizer.allowGridDischarge", "optimizer.gridChargeWithoutMispel", "optimizer.mispel.mode"];
    // Freigaben gegen den Stand prüfen, der wirklich gespeichert wird (`"true"`/`1` werden beim Speichern zu `true`).
    let gate_v = dvhub_config::load::normalized_raw_for_save(config_v, ctx.clock.now_ms()).unwrap_or_else(|_| config_v.clone());
    let flipped: Vec<&str> =
        LEGAL.iter().copied().filter(|p| legal_gate_on(p, get_own(&gate_v, p)) && !legal_gate_on(p, get_own(eff, p))).collect();
    if !flipped.is_empty() && header(headers, "x-confirm-legal-gate") != Some("true") {
        push(ctx, "legal_gate_flip_rejected", json!({ "paths": flipped }), actor);
        return Some(json(
            StatusCode::FORBIDDEN,
            &json!({
                "ok": false,
                "error": "legal_gate_flip_requires_confirmation",
                "paths": flipped,
                "hint": "Add header x-confirm-legal-gate: true after reading EEG/§14a compliance documentation",
            }),
        ));
    }
    if !flipped.is_empty() {
        push(ctx, "legal_gate_flipped", json!({ "paths": flipped }), actor);
    }
    None
}

/// Warnung, wenn die konfigurierte PV-Leistung über dem Lizenz-Tarif liegt.
fn license_cap_warning(ctx: &Ctx) -> Value {
    match ctx.license.kwp() {
        Some((max, sys)) if max.is_finite() && max > 0.0 && sys.is_finite() && dvhub_config::pv_plants::clean_kwp(sys).floor() > max => {
            let f = dvhub_config::js::number_to_string;
            json!({
                "maxKwp": dvhub_config::js::num(max),
                "systemKwp": dvhub_config::js::num(sys),
                "message": format!(
                    "Konfigurierte PV-Leistung ({} kWp) übersteigt den Lizenz-Tarif ({} kWp). Solange das so ist, sind die Pro-Funktionen aus, auch die Steuerung durch EOS. Anzeige und Prognose rechnen mit {} kWp.",
                    f(sys), f(max), f(max)
                ),
            })
        }
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vpn_gefaehrliches() {
        assert_eq!(
            vpn_dangerous_errors("a.ovpn", "client\nscript-security 0\nup /bin/sh\n<ca>\nup x\n</ca>\n"),
            vec!["Blocked dangerous directive: up"]
        );
        assert_eq!(
            vpn_dangerous_errors("wg0.conf", "[Interface]\nPostUp = rm -rf /\n"),
            vec!["Blocked dangerous WireGuard directive: PostUp"]
        );
        assert_eq!(
            vpn_dangerous_errors("ipsec.conf", "include /etc/x\nconn a\n  leftupdown=/x\n"),
            vec!["Blocked dangerous IPSec directive: include (top-level)", "Blocked dangerous IPSec directive: leftupdown"]
        );
        assert!(vpn_dangerous_errors("ca.crt", "up x").is_empty());
    }

    #[test]
    fn fahrzeug_und_fernadressen() {
        assert!(is_allowed_vehicle_url("http://192.168.1.5/x"));
        assert!(!is_allowed_vehicle_url("http://example.com/"));
        assert!(is_allowed_vehicle_url("https://example.com/"));
        assert!(!is_allowed_vehicle_url("http://169.254.169.254/"));
        assert!(is_allowed_remote_endpoint("https://eos.dvhub.de/"));
        assert!(!is_allowed_remote_endpoint("https://eos.example/"));
    }
}
