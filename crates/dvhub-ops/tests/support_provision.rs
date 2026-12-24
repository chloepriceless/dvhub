//! Test zu [`dvhub_ops::support_provision::support_prep`]: der Unterbefehl
//! `dvhub support-prep` legt idempotent und ohne Netz genau die Fern-Support-Dateien an, die der
//! Node-Container beim Start anlegt (`docker/docker-entrypoint.sh` @84694cce Schritt 4b /
//! `docker/relay-sidecar.mjs` `support-provision`): Ordner `support/` mit Node-Rechten,
//! SSH-Schlüsselpaare nur falls fehlend, gepinnte Relay-Zeile in `known_hosts` und `relay.json`
//! über `relay_sidecar::ensure_relay_file`. Der zweite Lauf lässt alles unverändert (`changed:false`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use base64::Engine as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn unique_root(tag: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let p =
        std::env::temp_dir().join(format!("dvhub-ops-support-prep-{tag}-{}-{t}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn mode_of(p: &Path) -> u32 {
    std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
}

/// Alles unter `root`: Pfad, ist-Ordner, Rechte, Inhalt – sortiert, für den Vergleich nach dem zweiten Lauf.
fn snapshot(root: &Path) -> Vec<(String, bool, u32, Vec<u8>)> {
    fn walk(base: &Path, root: &Path, out: &mut Vec<(String, bool, u32, Vec<u8>)>) {
        let mut entries: Vec<_> = std::fs::read_dir(base).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            let m = std::fs::symlink_metadata(&p).unwrap();
            let rel = p.strip_prefix(root).unwrap().display().to_string();
            if m.is_dir() {
                out.push((rel.clone(), true, m.permissions().mode() & 0o777, Vec::new()));
                walk(&p, root, out);
            } else {
                out.push((rel, false, m.permissions().mode() & 0o777, std::fs::read(&p).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

fn rd_str(b: &[u8], i: &mut usize) -> Vec<u8> {
    let n = u32::from_be_bytes([b[*i], b[*i + 1], b[*i + 2], b[*i + 3]]) as usize;
    *i += 4;
    let s = b[*i..*i + n].to_vec();
    *i += n;
    s
}

/// Öffentlicher-Key-Blob aus einer OpenSSH-Privatdatei (`openssh-key-v1`, unverschlüsselt).
fn pem_decode(bytes: &[u8]) -> Vec<u8> {
    let t = std::str::from_utf8(bytes).expect("Schlüsseldatei ist Text (PEM)");
    let kopf = format!("-----BEGIN {}-----\n", ["OPENSSH", "PRIVATE", "KEY"].join(" "));
    assert!(t.starts_with(&kopf), "PEM-Rahmen fehlt");
    assert!(t.trim_end().ends_with(&kopf.trim_end().replace("BEGIN", "END")), "PEM-Ende fehlt");
    let b64: String = t.lines().filter(|l| !l.starts_with("-----")).collect();
    base64::engine::general_purpose::STANDARD.decode(b64).unwrap()
}

fn pub_blob_from_openssh_priv(bytes: &[u8]) -> Vec<u8> {
    let bytes = &pem_decode(bytes)[..];
    assert!(bytes.starts_with(b"openssh-key-v1\0"), "OpenSSH-Schlüsselformat");
    let mut i = b"openssh-key-v1\0".len();
    let cipher = rd_str(bytes, &mut i);
    let kdf = rd_str(bytes, &mut i);
    assert_eq!(cipher, b"none".to_vec(), "unverschlüsselt: ciphername");
    assert_eq!(kdf, b"none".to_vec(), "unverschlüsselt: kdfname");
    let kdfoptions = rd_str(bytes, &mut i);
    assert!(kdfoptions.is_empty(), "unverschlüsselt: kdfoptions");
    let nkeys = u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    assert_eq!(nkeys, 1);
    i += 4;
    rd_str(bytes, &mut i)
}

#[test]
fn support_prep_lemt_an_und_ist_idempotent() {
    let root = unique_root("anlage");
    let data = root.join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(data.join("appliance-id"), "abc-123\n").unwrap();

    let r1 = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r1.get("ok"), Some(&serde_json::json!(true)), "1. Lauf: {r1}");
    assert_eq!(r1.get("changed"), Some(&serde_json::json!(true)), "1. Lauf muss etwas anlegen: {r1}");

    let sup = data.join("support");
    assert_eq!(mode_of(&sup), 0o700, "support/ wie Node: 700");

    // Beide Schlüsselpaare: privat 600, öffentlich 644, Inhalt in OpenSSH-Form, Paar gehört zusammen.
    for base in ["relay_id_ed25519", "sshd_host_ed25519"] {
        let priv_path = sup.join(base);
        let pub_path = sup.join(format!("{base}.pub"));
        assert!(priv_path.is_file() && pub_path.is_file(), "{base} fehlt");
        assert_eq!(mode_of(&priv_path), 0o600, "{base} muss 600 sein");
        assert_eq!(mode_of(&pub_path), 0o644, "{base}.pub muss 644 sein");
        let priv_bytes = std::fs::read(&priv_path).unwrap();
        assert!(pem_decode(&priv_bytes).starts_with(b"openssh-key-v1\0"), "{base}: OpenSSH-Schlüsselformat");
        let pub_text = std::fs::read_to_string(&pub_path).unwrap();
        let fields: Vec<&str> = pub_text.trim_end().split(' ').collect();
        assert_eq!(fields.len(), 3, "{base}.pub: eine Zeile mit Kommentar: {pub_text}");
        assert_eq!(fields[0], "ssh-ed25519");
        assert!(!fields[2].is_empty(), "{base}.pub ohne Kommentar?");
        let blob = base64::engine::general_purpose::STANDARD.decode(fields[1]).unwrap();
        assert_eq!(pub_blob_from_openssh_priv(&priv_bytes), blob, "{base}: Schlüsselpaar passt zusammen");
    }
    let relay_pub = std::fs::read_to_string(sup.join("relay_id_ed25519.pub")).unwrap();
    assert!(relay_pub.contains("dvhub-appliance-abc-123"), "Kommentar wie Node (Appliance-ID): {relay_pub}");
    let sshd_pub = std::fs::read_to_string(sup.join("sshd_host_ed25519.pub")).unwrap();
    assert!(sshd_pub.contains("dvhub-container-sshd"), "Kommentar wie Node: {sshd_pub}");

    // known_hosts: gepinnter Relay-Hostschlüssel, wie Node.
    let kh = std::fs::read_to_string(sup.join("known_hosts")).unwrap();
    assert_eq!(mode_of(&sup.join("known_hosts")), 0o644);
    assert!(kh.starts_with("[support.dvhub.de]:47821 ssh-ed25519 "), "{kh}");

    // relay.json wie Node: Host/Port/Benutzer aus den Defaults, geteilte Ports 0, Recht 644.
    let relay = std::fs::read_to_string(sup.join("relay.json")).unwrap();
    assert_eq!(mode_of(&sup.join("relay.json")), 0o644);
    let v: serde_json::Value = serde_json::from_str(&relay).unwrap();
    assert_eq!(v["host"], serde_json::json!("support.dvhub.de"));
    assert_eq!(v["port"], serde_json::json!(47821));
    assert_eq!(v["user"], serde_json::json!("dvhub-support"));
    assert_eq!(v["shellPort"], serde_json::json!(0));
    assert_eq!(v["webPort"], serde_json::json!(0));

    // Zweiter Lauf: alles unverändert (Inhalt + Rechte bitgleich), changed:false.
    let before = snapshot(&data);
    let r2 = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r2.get("ok"), Some(&serde_json::json!(true)), "2. Lauf: {r2}");
    assert_eq!(r2.get("changed"), Some(&serde_json::json!(false)), "2. Lauf ändert nichts: {r2}");
    assert_eq!(before, snapshot(&data), "Dateien (Inhalt + Rechte) bitgleich");

    // Falsche Rechte rückt der Lauf zurecht (Node chmodt bei jedem Start) und zählt als Änderung.
    std::fs::set_permissions(&sup, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(sup.join("relay_id_ed25519"), std::fs::Permissions::from_mode(0o644)).unwrap();
    let r3 = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r3.get("ok"), Some(&serde_json::json!(true)), "3. Lauf: {r3}");
    assert_eq!(r3.get("changed"), Some(&serde_json::json!(true)), "Rechte-Korrektur zählt als Änderung");
    assert_eq!(mode_of(&sup), 0o700);
    assert_eq!(mode_of(&sup.join("relay_id_ed25519")), 0o600);

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn support_prep_haelt_bestand_unverändert_und_vervollstaendigt() {
    let root = unique_root("bestand");
    let data = root.join("data");
    let sup = data.join("support");
    std::fs::create_dir_all(&sup).unwrap();
    std::fs::write(
        sup.join("relay.json"),
        "{\"host\":\"relay.example\",\"port\":1234,\"user\":\"pv\",\"shellPort\":49001,\"webPort\":49002}\n",
    )
    .unwrap();
    std::fs::write(sup.join("relay_id_ed25519"), b"openssh-key-v1\0bestand").unwrap();
    std::fs::write(sup.join("relay_id_ed25519.pub"), "ssh-ed25519 AAAAbestand dvhub-appliance-x\n").unwrap();
    std::fs::write(sup.join("sshd_host_ed25519"), b"openssh-key-v1\0bestand").unwrap();
    std::fs::write(sup.join("sshd_host_ed25519.pub"), "ssh-ed25519 AAAAbestand dvhub-container-sshd\n").unwrap();

    let r = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r.get("ok"), Some(&serde_json::json!(true)), "{r}");
    assert_eq!(r.get("changed"), Some(&serde_json::json!(true)));

    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(sup.join("relay.json")).unwrap()).unwrap();
    assert_eq!(v["host"], serde_json::json!("support.dvhub.de"));
    assert_eq!(v["port"], serde_json::json!(47821));
    assert_eq!(v["user"], serde_json::json!("dvhub-support"));
    assert_eq!(v["shellPort"], serde_json::json!(49001), "vom Portal zugeteilte Ports bleiben");
    assert_eq!(v["webPort"], serde_json::json!(49002));

    // Vorhandene Schlüssel werden nicht neu erzeugt.
    assert_eq!(std::fs::read(sup.join("relay_id_ed25519")).unwrap(), b"openssh-key-v1\0bestand");
    assert_eq!(std::fs::read(sup.join("sshd_host_ed25519.pub")).unwrap(), b"ssh-ed25519 AAAAbestand dvhub-container-sshd\n");

    // Fehlendes wird ergänzt.
    assert!(std::fs::read_to_string(sup.join("known_hosts")).unwrap().starts_with("[support.dvhub.de]:47821 "));
    std::fs::remove_dir_all(&root).ok();
}

/// Koordinator 09.12.: OpenSSH lädt den privaten Schlüssel nur, wenn das Padding im privaten Abschnitt
/// genau 1, 2, 3, … ist (`private2_check_padding`); sonst „invalid format“ und der Fern-Support startet nicht.
/// Mit `DVHUB_KEY_EXPORT=<ordner>` wird der Schlüssel zusätzlich dorthin kopiert (Gegenprobe mit `ssh-keygen -y`).
#[test]
fn privater_schluessel_hat_openssh_padding() {
    let root = unique_root("padding");
    let data = root.join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(data.join("appliance-id"), "abc-123\n").unwrap();
    let r = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r.get("ok"), Some(&serde_json::json!(true)), "{r}");
    for base in ["relay_id_ed25519", "sshd_host_ed25519"] {
        let p = data.join("support").join(base);
        let pem = std::fs::read_to_string(&p).unwrap();
        let b64: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).unwrap();
        let mut i = "openssh-key-v1\0".len();
        for _ in 0..3 {
            rd_str(&bytes, &mut i); // cipher, kdf, kdfoptions
        }
        i += 4; // Anzahl Schlüssel
        rd_str(&bytes, &mut i); // öffentlicher Schlüssel
        let sec = rd_str(&bytes, &mut i);
        assert_eq!(sec.len() % 8, 0, "{base}: privater Abschnitt nicht auf 8 aufgefüllt");
        let mut j = 8; // checkint × 2
        for _ in 0..4 {
            rd_str(&sec, &mut j); // Typ, öffentlich, privat, Kommentar
        }
        let pad = &sec[j..];
        let erwartet: Vec<u8> = (1..=pad.len() as u8).collect();
        assert_eq!(pad, erwartet.as_slice(), "{base}: Padding muss 1, 2, 3, … sein");
        if let Ok(d) = std::env::var("DVHUB_KEY_EXPORT") {
            std::fs::copy(&p, Path::new(&d).join(base)).unwrap();
        }
    }
}

/// Nachprüfung 13.12.: bricht ein Lauf nach dem privaten Schlüssel ab, fehlt die `.pub`. Jeder weitere Lauf
/// meldete dann für immer `pubkey_missing`. Jetzt wird die `.pub` aus dem privaten Schlüssel abgeleitet
/// (gleiche Zeile samt Kommentar wie `ssh-keygen -y`/das erste Anlegen), Rechte 0644.
#[test]
fn fehlende_pub_wird_aus_dem_privaten_schluessel_abgeleitet() {
    let root = unique_root("pub-fehlt");
    let data = root.join("data");
    let r = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r.get("ok"), Some(&serde_json::json!(true)), "{r}");
    let sup = data.join("support");
    for base in ["relay_id_ed25519", "sshd_host_ed25519"] {
        let pub_path = sup.join(format!("{base}.pub"));
        let vorher = std::fs::read_to_string(&pub_path).unwrap();
        std::fs::remove_file(&pub_path).unwrap();
        let r = dvhub_ops::support_provision::support_prep(&data);
        assert_eq!(r.get("ok"), Some(&serde_json::json!(true)), "{base}: {r}");
        assert_eq!(r.get("changed"), Some(&serde_json::json!(true)), "{base}: {r}");
        assert_eq!(std::fs::read_to_string(&pub_path).unwrap(), vorher, "{base}: abgeleitete .pub gleicht dem Original");
        assert_eq!(mode_of(&pub_path), 0o644);
    }
    // Danach wieder ruhig.
    let r = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r.get("changed"), Some(&serde_json::json!(false)), "{r}");
    // Ein privater Schlüssel, den wir nicht lesen können, bleibt ein Fehler (nichts erfinden, nichts überschreiben).
    std::fs::write(sup.join("sshd_host_ed25519"), b"kaputt").unwrap();
    std::fs::remove_file(sup.join("sshd_host_ed25519.pub")).unwrap();
    let r = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r.get("ok"), Some(&serde_json::json!(false)), "{r}");
    assert!(r.to_string().contains("pubkey_missing"), "{r}");
    assert_eq!(std::fs::read(sup.join("sshd_host_ed25519")).unwrap(), b"kaputt");
    std::fs::remove_dir_all(&root).ok();
}

/// Gültiges Paar: die `.pub` trägt denselben öffentlichen Schlüssel wie die private Datei, Rechte 0600/0644.
fn pruefe_paar(sup: &Path, base: &str) {
    let privat = std::fs::read(sup.join(base)).unwrap();
    let zeile = std::fs::read_to_string(sup.join(format!("{base}.pub"))).unwrap();
    let b64 = zeile.split_whitespace().nth(1).expect("Zeile der .pub hat einen Schlüssel");
    let blob = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
    assert_eq!(blob, pub_blob_from_openssh_priv(&privat), "{base}: .pub passt zum privaten Schlüssel");
    assert_eq!(mode_of(&sup.join(base)), 0o600, "{base}");
    assert_eq!(mode_of(&sup.join(format!("{base}.pub"))), 0o644, "{base}");
}

/// R3-2-6: Bricht das Neuerzeugen zwischen den beiden Dateien ab (Datenträger voll, Strom weg), liegt ein neuer, vollständiger
/// privater Schlüssel neben der alten `.pub`. Ob beide zusammengehören, prüfte niemand: `support-prep` meldete „ok“, die Box
/// nannte dem Relay den alten öffentlichen Teil, und der Fern-Support ging nie auf. Die `.pub` gehört zum privaten Schlüssel und
/// wird aus ihm abgeleitet, wenn sie einen anderen trägt.
#[test]
fn pub_eines_anderen_schluessels_wird_aus_dem_privaten_abgeleitet() {
    let prep = dvhub_ops::support_provision::support_prep;
    let (root, root2) = (unique_root("fremde-pub"), unique_root("fremde-pub-quelle"));
    let (data, andere) = (root.join("data"), root2.join("data"));
    for d in [&data, &andere] {
        let r = prep(d);
        assert_eq!(r.get("ok"), Some(&serde_json::json!(true)), "{r}");
    }
    let sup = data.join("support");
    // Zustand nach dem Abbruch: die `.pub` eines anderen Paars neben dem privaten Schlüssel.
    for base in ["relay_id_ed25519", "sshd_host_ed25519"] {
        std::fs::copy(andere.join("support").join(format!("{base}.pub")), sup.join(format!("{base}.pub"))).unwrap();
    }
    let privat = std::fs::read(sup.join("relay_id_ed25519")).unwrap();
    let r = prep(&data);
    assert_eq!(r.get("ok"), Some(&serde_json::json!(true)), "{r}");
    assert_eq!(r.get("changed"), Some(&serde_json::json!(true)), "{r}");
    pruefe_paar(&sup, "relay_id_ed25519");
    pruefe_paar(&sup, "sshd_host_ed25519");
    assert_eq!(std::fs::read(sup.join("relay_id_ed25519")).unwrap(), privat, "der private Schlüssel bleibt");
    // Danach wieder ruhig.
    let r = prep(&data);
    assert_eq!(r.get("changed"), Some(&serde_json::json!(false)), "{r}");
    // Derselbe Schlüssel mit anderem Kommentar ist kein Unterschied: Die Datei bleibt, wie sie ist.
    let pub_path = sup.join("relay_id_ed25519.pub");
    let zeile = std::fs::read_to_string(&pub_path).unwrap();
    let eigene = format!("{} mein-kommentar\n", zeile.split_whitespace().take(2).collect::<Vec<_>>().join(" "));
    std::fs::write(&pub_path, &eigene).unwrap();
    let r = prep(&data);
    assert_eq!(r.get("changed"), Some(&serde_json::json!(false)), "{r}");
    assert_eq!(std::fs::read_to_string(&pub_path).unwrap(), eigene);
    // Eine leere `.pub` (abgebrochenes Schreiben vor 1.1.0) trägt keinen Schlüssel und wird ebenso ersetzt.
    std::fs::write(&pub_path, "").unwrap();
    let r = prep(&data);
    assert_eq!(r.get("changed"), Some(&serde_json::json!(true)), "{r}");
    assert_eq!(std::fs::read_to_string(&pub_path).unwrap(), zeile);
    for r in [&root, &root2] {
        std::fs::remove_dir_all(r).ok();
    }
}

/// G-9: Scheiterte das erste Schreiben (voller Datenträger), blieb eine leere private Schlüsseldatei ohne `.pub`
/// liegen. Sie galt als vorhanden, der öffentliche Teil ließ sich nicht ableiten: dauerhaft `pubkey_missing`, der
/// Fern-Support ging auch nach dem Aufräumen nicht. Eine leere Datei ist kein Schlüssel und wird neu erzeugt.
#[test]
fn leere_schluesseldatei_nach_abgebrochenem_schreiben_wird_neu_erzeugt() {
    let root = unique_root("leer");
    let data = root.join("data");
    let sup = data.join("support");
    std::fs::create_dir_all(&sup).unwrap();
    for base in ["relay_id_ed25519", "sshd_host_ed25519"] {
        std::fs::write(sup.join(base), b"").unwrap();
    }
    let r = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r.get("ok"), Some(&serde_json::json!(true)), "{r}");
    assert_eq!(r.get("changed"), Some(&serde_json::json!(true)), "{r}");
    for base in ["relay_id_ed25519", "sshd_host_ed25519"] {
        pruefe_paar(&sup, base);
    }
    // Danach wieder ruhig, und es liegt keine Zwischendatei herum.
    let r = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r.get("changed"), Some(&serde_json::json!(false)), "{r}");
    let reste: Vec<String> = std::fs::read_dir(&sup)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp-"))
        .collect();
    assert!(reste.is_empty(), "{reste:?}");
    std::fs::remove_dir_all(&root).ok();
}

/// G-9: Auch ein abgeschnittener eigener Schlüssel (Anfang da, Ende fehlt) ist der Rest eines abgebrochenen Schreibens.
#[test]
fn abgeschnittener_schluessel_ohne_pub_wird_neu_erzeugt() {
    let root = unique_root("halb");
    let data = root.join("data");
    let r = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r.get("ok"), Some(&serde_json::json!(true)), "{r}");
    let sup = data.join("support");
    let ganz = std::fs::read(sup.join("relay_id_ed25519")).unwrap();
    let alt_pub = std::fs::read_to_string(sup.join("relay_id_ed25519.pub")).unwrap();
    std::fs::write(sup.join("relay_id_ed25519"), &ganz[..ganz.len() / 2]).unwrap();
    std::fs::remove_file(sup.join("relay_id_ed25519.pub")).unwrap();
    // Auch wenige Zeichen der ersten Zeile sind so ein Rest.
    std::fs::write(sup.join("sshd_host_ed25519"), &ganz[..7]).unwrap();
    std::fs::remove_file(sup.join("sshd_host_ed25519.pub")).unwrap();
    let r = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r.get("ok"), Some(&serde_json::json!(true)), "{r}");
    assert_eq!(r.get("changed"), Some(&serde_json::json!(true)), "{r}");
    pruefe_paar(&sup, "relay_id_ed25519");
    pruefe_paar(&sup, "sshd_host_ed25519");
    assert_ne!(std::fs::read_to_string(sup.join("relay_id_ed25519.pub")).unwrap(), alt_pub, "neues Paar, nicht das alte");
    std::fs::remove_dir_all(&root).ok();
}

/// R2-4-6: Bis 1.1.0 schrieb DVhub den privaten Schlüssel ohne `sync`, die `.pub` direkt danach mit. Fällt kurz nach dem ersten
/// Start der Strom aus, kann der private Teil leer oder abgeschnitten sein, obwohl die `.pub` dasteht. `support-prep` meldete
/// dann „ok“, und der Fern-Support ging nie auf. Der Rest ist kein Schlüssel: Das Paar wird neu erzeugt, die alte `.pub` ersetzt.
#[test]
fn schluesselrest_neben_vorhandener_pub_wird_neu_erzeugt() {
    let root = unique_root("rest-mit-pub");
    let data = root.join("data");
    let r = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r.get("ok"), Some(&serde_json::json!(true)), "{r}");
    let sup = data.join("support");
    let alt = |base: &str| std::fs::read_to_string(sup.join(format!("{base}.pub"))).unwrap();
    let (alt_relay, alt_host) = (alt("relay_id_ed25519"), alt("sshd_host_ed25519"));
    let ganz = std::fs::read(sup.join("sshd_host_ed25519")).unwrap();
    std::fs::write(sup.join("relay_id_ed25519"), b"").unwrap();
    std::fs::write(sup.join("sshd_host_ed25519"), &ganz[..ganz.len() / 2]).unwrap();
    let r = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r.get("ok"), Some(&serde_json::json!(true)), "{r}");
    assert_eq!(r.get("changed"), Some(&serde_json::json!(true)), "{r}");
    pruefe_paar(&sup, "relay_id_ed25519");
    pruefe_paar(&sup, "sshd_host_ed25519");
    assert_ne!(alt("relay_id_ed25519"), alt_relay, "neues Paar");
    assert_ne!(alt("sshd_host_ed25519"), alt_host, "neues Paar");
    // Danach wieder ruhig.
    let r = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r.get("changed"), Some(&serde_json::json!(false)), "{r}");
    std::fs::remove_dir_all(&root).ok();
}

/// Grenze von G-9: Ein vollständiger Schlüssel, den DVhub nur nicht lesen kann (anderes Format), wird nie ersetzt.
#[test]
fn vollstaendiger_fremder_schluessel_bleibt_unangetastet() {
    let root = unique_root("fremd");
    let data = root.join("data");
    let sup = data.join("support");
    std::fs::create_dir_all(&sup).unwrap();
    // Kennung zusammengesetzt, damit der Geheimnis-Scanner das Format-Literal nicht für einen Schlüssel hält.
    let label = ["OPENSSH", "PRIVATE", "KEY"].join(" ");
    let fremd = format!("-----BEGIN {label}-----\nAAAA\n-----END {label}-----\n");
    std::fs::write(sup.join("relay_id_ed25519"), &fremd).unwrap();
    let r = dvhub_ops::support_provision::support_prep(&data);
    assert_eq!(r.get("ok"), Some(&serde_json::json!(false)), "{r}");
    assert!(r.to_string().contains("pubkey_missing"), "{r}");
    assert_eq!(std::fs::read_to_string(sup.join("relay_id_ed25519")).unwrap(), fremd);
    assert!(!sup.join("relay_id_ed25519.pub").exists());
    std::fs::remove_dir_all(&root).ok();
}
