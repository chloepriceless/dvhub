//! `relay.json` gegen Node @84694cce (`tools/node-vectors/relay-sidecar.mjs`): gleiche Anfangsdateien in einem
//! Wegwerf-Ordner, gleiches Ergebnis, gleicher Inhalt und gleiche Rechte danach, keine Zwischendateien übrig.

use dvhub_ops::relay_sidecar as rs;
use serde_json::{Value, json};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

fn vectors() -> Value {
    let t = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/relay-sidecar-vectors.json")).expect("vektoren");
    serde_json::from_str(&t).expect("json")
}

const OK: &str = "{\n  \"host\": \"support.dvhub.de\",\n  \"port\": 47821,\n  \"user\": \"dvhub-support\",\n  \"shellPort\": 49101,\n  \"webPort\": 49102\n}\n";

fn setup(start: &Value, n: usize) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("p16-relay-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let file = dir.join("relay.json");
    match start {
        Value::Null => {}
        Value::String(s) => {
            std::fs::write(&file, s).expect("w");
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).expect("chmod");
        }
        Value::Object(o) if o.contains_key("dir") => std::fs::create_dir(&file).expect("mkdir"),
        Value::Object(o) if o.contains_key("link") => {
            std::fs::write(dir.join("echt.json"), OK).expect("w");
            std::os::unix::fs::symlink("echt.json", &file).expect("ln");
        }
        Value::Object(_) => std::fs::write(&file, format!("{{\"host\":\"a\",\"pad\":\"{}\"}}", "x".repeat(70000))).expect("w"),
        other => panic!("{other}"),
    }
    (dir, file)
}

fn after(dir: &Path, file: &Path) -> Value {
    let st = std::fs::symlink_metadata(file).ok();
    let kind = match &st {
        None => "missing",
        Some(m) if m.file_type().is_symlink() => "link",
        Some(m) if m.is_dir() => "dir",
        Some(_) => "file",
    };
    let text = (kind == "file" && st.as_ref().is_some_and(|m| m.size() < 65536)).then(|| std::fs::read_to_string(file).expect("r"));
    let mode = (kind == "file").then(|| st.as_ref().map_or(0, |m| m.mode() & 0o777));
    let left = std::fs::read_dir(dir).expect("rd").flatten().filter(|e| e.file_name().to_string_lossy().contains(".tmp-")).count();
    let _ = std::fs::remove_dir_all(dir);
    json!({ "kind": kind, "text": text, "mode": mode, "tmpLeft": left })
}

#[test]
fn relay_json_wie_node() {
    let v = vectors();
    assert_eq!(rs::relay_defaults(), v["defaults"]);
    let starts = v["starts"].as_object().expect("starts");
    let mut n = 0;
    let mut checked = 0;
    for c in v["read"].as_array().expect("read") {
        n += 1;
        let (dir, file) = setup(&starts[c["name"].as_str().expect("n")], n);
        let r = rs::read_relay_state(&file);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            (r.state, Value::Object(r.data), r.text.map(Value::String).unwrap_or(Value::Null)),
            (c["state"].as_str().expect("s"), c["data"].clone(), c["text"].clone()),
            "lesen {}",
            c["name"]
        );
        checked += 1;
    }
    for c in v["ensure"].as_array().expect("ensure") {
        n += 1;
        let (dir, file) = setup(&starts[c["start"].as_str().expect("s")], n);
        let r = rs::ensure_relay_file(&file, &c["relayIn"]);
        assert_eq!((r, after(&dir, &file)), (c["r"].clone(), c["after"].clone()), "ensure {} {}", c["start"], c["relay"]);
        checked += 1;
    }
    for c in v["assign"].as_array().expect("assign") {
        n += 1;
        let (dir, file) = setup(&starts[c["start"].as_str().expect("s")], n);
        let r = rs::assign_relay_file_ports(&file, &c["portsIn"]);
        assert_eq!((r, after(&dir, &file)), (c["r"].clone(), c["after"].clone()), "assign {} {}", c["start"], c["ports"]);
        checked += 1;
    }
    for c in v["put"].as_array().expect("put") {
        n += 1;
        let start = match c["name"].as_str().expect("n") {
            "neu" | "neu_666" => Value::Null,
            "gleich_gleiche_rechte" | "gleich_andere_rechte" | "anders" => json!("abc"),
            "leer_zu_text" => json!(""),
            "verweis" => json!({ "link": true }),
            "ordner" => json!({ "dir": true }),
            _ => json!({ "big": true }),
        };
        let (dir, file) = setup(&start, n);
        let mode = u32::try_from(c["mode"].as_u64().expect("m")).expect("m");
        let r = rs::put_file_if_changed(&file, c["text"].as_str().expect("t"), mode);
        assert_eq!((r, after(&dir, &file)), (c["r"].clone(), c["after"].clone()), "put {}", c["name"]);
        checked += 1;
    }
    for c in v["codes"].as_array().expect("codes") {
        assert_eq!(rs::storage_error_code_name(c["code"].as_str()), c["out"].as_str().expect("o"));
    }
    assert_eq!(checked, 29 + 43 + 45 + 9);
}

#[test]
fn schreibfehler_mit_code() {
    // Nur-Lese-Ordner: Node meldet `write_failed` mit `permission_denied` (als root im Container greift das nicht).
    let dir = std::env::temp_dir().join(format!("p16-relay-ro-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
    if std::fs::write(dir.join("probe"), "x").is_ok() {
        let _ = std::fs::remove_dir_all(&dir);
        return; // root
    }
    let r = rs::ensure_relay_file(&dir.join("relay.json"), &rs::relay_defaults());
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(r, json!({ "ok": false, "error": "write_failed", "detail": "permission_denied", "state": "missing" }));
}
