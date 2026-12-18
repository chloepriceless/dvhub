//! Nachweis V: Krypto-Prüfwerte der Handy-Kopplung aus Node 84694cce.
//! * `testdata/mobile/mobile-link-vectors.json` = `test/fixtures/mobile-link-vectors.json` (`scripts/mobile-link-vectors.mjs`),
//!   gegen die auch die iPhone-App testet.
//! * `testdata/mobile/fixtures/vektoren-extra.json` = `tools/p17/vektoren-extra.mjs` (PEM, QR, Rechte, Relay-URL).
#![allow(clippy::unwrap_used)]

use dvhub_mobile::crypto::*;
use dvhub_mobile::permissions::{Check, check_request, normalize_perms};
use dvhub_mobile::qr::*;
use serde_json::{Value, json};

fn load(name: &str) -> Value {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/mobile").join(name);
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_else(|| panic!("{k} fehlt"))
}

fn signers(v: &Value) -> (Signer, Signer) {
    let k = &v["keys"];
    let b = Signer::from_scalar(&from_b64u(s(k, "boxPrivateRaw"), Some(32)).unwrap()).unwrap();
    let d = Signer::from_scalar(&from_b64u(s(k, "devPrivateRaw"), Some(32)).unwrap()).unwrap();
    (b, d)
}

#[test]
fn schluessel_und_kennungen() {
    let v = load("mobile-link-vectors.json");
    let (b, d) = signers(&v);
    assert_eq!(b64u(b.public_raw()), s(&v["keys"], "boxPub"));
    assert_eq!(b.id, s(&v["keys"], "boxId"));
    assert_eq!(b64u(d.public_raw()), s(&v["keys"], "devPub"));
    assert_eq!(d.id, s(&v["keys"], "devId"));
}

#[test]
fn framed_und_transkript() {
    let v = load("mobile-link-vectors.json");
    let parts = [Part::S("abc"), Part::S(""), Part::S("Grüße"), Part::N(1_792_674_389)];
    assert_eq!(hex::encode(framed(&parts).unwrap()), s(&v["framed"], "framedHex"));
    assert_eq!(hex::encode(transcript(&parts).unwrap()), s(&v["framed"], "transcriptHex"));
}

#[test]
fn relay_anmeldung_und_ticket() {
    let v = load("mobile-link-vectors.json");
    let (b, d) = signers(&v);
    let r = &v["relayAuth"];
    let bd = relay_auth_data("box", s(r, "challenge")).unwrap();
    let dd = relay_auth_data("device", s(r, "challenge")).unwrap();
    assert_eq!(hex::encode(&bd), s(r, "boxDataHex"));
    assert_eq!(hex::encode(&dd), s(r, "deviceDataHex"));
    // Node-Signaturen (zufällig) prüfen; eigene müssen ebenso durchgehen.
    assert!(verify_sig_val(b.public_raw(), &bd, r.get("boxSig")));
    assert!(verify_sig_val(d.public_raw(), &dd, r.get("deviceSig")));
    assert!(!verify_sig_val(d.public_raw(), &bd, r.get("boxSig")));
    assert!(verify_sig(b.public_raw(), &bd, &b.sign(&bd)));
    // Ticket aus Node: gültig bis 2100, danach nicht; eigene Tickets prüft dieselbe Funktion.
    let t = &v["ticket"];
    assert_eq!(verify_ticket(Some(t), 1_800_000_000), Some((b.id.clone(), d.id.clone())));
    assert_eq!(verify_ticket(Some(t), 4_102_444_800), None);
    let mut bad = t.clone();
    bad["exp"] = json!(4_102_444_801_i64);
    assert_eq!(verify_ticket(Some(&bad), 1), None);
    let own = issue_ticket(&b, &d.id, 4_102_444_800);
    assert_eq!(own["box"], t["box"]);
    assert_eq!(verify_ticket(Some(&own), 1), Some((b.id.clone(), d.id.clone())));
}

#[test]
fn kopplungs_token() {
    let v = load("mobile-link-vectors.json");
    let p = &v["pairToken"];
    let secret = from_b64u(s(p, "secret"), Some(32)).unwrap();
    let tok = pair_relay_token(&secret);
    assert_eq!(b64u(&tok), s(p, "token"));
    assert_eq!(pair_token_hash(&tok), s(p, "tokenHash"));
}

fn seed(b: u8) -> [u8; 32] {
    [b; 32]
}

#[test]
fn handshake_geraet_und_box() {
    let v = load("mobile-link-vectors.json");
    let (b, d) = signers(&v);
    let h = &v["deviceHandshake"];
    // Geräteseite mit festen Schlüsseln: hs1 bit-gleich.
    let mut dev = DeviceHandshake::new(b.public_raw(), &d, Some(Ephemeral::from_seed(seed(1))), Some([3; 16]));
    assert_eq!(dev.hello(), h["hs1"]);
    // Node-hs2 (Box-Signatur aus Node) annehmen → Transkript und Sitzung wie Node.
    let r = dev.on_hs2(&h["hs2"]).unwrap();
    assert_eq!(hex::encode(r.th), s(h, "transcriptHex"));
    let mut ds = r.session;
    for m in h["deviceToBox"].as_array().unwrap() {
        let pt: Value = serde_json::from_str(s(m, "plaintext")).unwrap();
        assert_eq!(ds.seal(&pt), s(m, "d"));
    }
    // Boxseite: hs1 aus Node, hs3 aus Node (Gerätesignatur) → Sitzung, die Node-Rahmen öffnet und gleich versiegelt.
    let mut bx = BoxHandshake::new(Some(Ephemeral::from_seed(seed(2))), Some([4; 16]));
    let dpub = d.public_raw().to_vec();
    let hs2 = bx.on_hs1(&b, &h["hs1"], &|id| (id == d.id).then(|| dpub.clone())).unwrap();
    assert_eq!(hs2["e"], h["hs2"]["e"]);
    assert_eq!(hs2["n"], h["hs2"]["n"]);
    let rb = bx.on_hs3(&h["hs3"]).unwrap();
    assert_eq!(rb.dev_id, d.id);
    assert_eq!(hex::encode(rb.th), s(h, "transcriptHex"));
    let mut bs = rb.session;
    let m0 = &h["deviceToBox"][0];
    assert_eq!(bs.open(s(m0, "d")).unwrap(), serde_json::from_str::<Value>(s(m0, "plaintext")).unwrap());
    // Doppelter Rahmen (Replay) scheitert, der nächste in Reihenfolge geht.
    assert_eq!(bs.open(s(m0, "d")), Err(CryptoError("decrypt_failed")));
    assert!(bs.open(s(&h["deviceToBox"][1], "d")).is_ok());
    let b0 = &h["boxToDevice"][0];
    assert_eq!(bs.seal(&serde_json::from_str(s(b0, "plaintext")).unwrap()), s(b0, "d"));
    // Falsche Box-Signatur / unbekanntes Gerät / zweites hs3.
    let mut dev2 = DeviceHandshake::new(d.public_raw(), &d, Some(Ephemeral::from_seed(seed(1))), Some([3; 16]));
    assert_eq!(dev2.on_hs2(&h["hs2"]).err(), Some(CryptoError("box_signature_invalid")));
    let mut bx2 = BoxHandshake::new(None, None);
    assert_eq!(bx2.on_hs1(&b, &h["hs1"], &|_| None).err(), Some(CryptoError("unknown_device")));
    assert_eq!(bx.on_hs3(&h["hs3"]).err(), Some(CryptoError("handshake_state")));
    let mut wrong = h["hs1"].clone();
    wrong["v"] = json!(2);
    assert_eq!(BoxHandshake::new(None, None).on_hs1(&b, &wrong, &|_| Some(dpub.clone())).err(), Some(CryptoError("version_unsupported")));
}

#[test]
fn kopplung_mit_qr_geheimnis() {
    let v = load("mobile-link-vectors.json");
    let (b, d) = signers(&v);
    let p = &v["pairHandshake"];
    let secret = from_b64u(s(p, "secret"), Some(32)).unwrap();
    let dev = PairDevice::new(b.public_raw(), &secret, &d, Some(Ephemeral::from_seed(seed(5))), Some([7; 16]));
    assert_eq!(dev.hello(), p["p1"]);
    // Box mit festen Schlüsseln: p2 (ohne Signatur) wie Node; Node-p3 öffnen und prüfen; p_wait bit-gleich.
    let mut pb = PairBox::new(&secret, Some(Ephemeral::from_seed(seed(6))), Some([8; 16]));
    let (p2, mut bs) = pb.on_p1(&b, &p["p1"]).unwrap();
    assert_eq!((&p2["e"], &p2["n"]), (&p["p2"]["e"], &p["p2"]["n"]));
    let p3 = bs.open(s(p, "p3d")).unwrap();
    let cand = pb.verify_p3(&p3).unwrap();
    assert_eq!(cand.dev_id, d.id);
    assert_eq!(cand.code, s(p, "code"));
    assert_eq!((cand.name.as_str(), cand.model.as_str()), ("Chrissis iPhone", "iPhone Duo"));
    let w = &p["boxToDevice"][0];
    assert_eq!(bs.seal(&serde_json::from_str(s(w, "plaintext")).unwrap()), s(w, "d"));
    // Geräteseite gegen Node-p2.
    let mut dev = PairDevice::new(b.public_raw(), &secret, &d, Some(Ephemeral::from_seed(seed(5))), Some([7; 16]));
    let out = dev.on_p2(&p["p2"], "Chrissis iPhone", "iPhone Duo").unwrap();
    assert_eq!(hex::encode(out.th), s(p, "transcriptHex"));
    assert_eq!(out.code, s(p, "code"));
    let mut ds = out.session;
    assert_eq!(ds.open(s(w, "d")).unwrap(), json!({"t": "p_wait"}));
    // Falsches Geheimnis: Box kann das p3 nicht öffnen.
    let mut pb2 = PairBox::new(&[0u8; 32], Some(Ephemeral::from_seed(seed(6))), Some([8; 16]));
    let (_, mut bs2) = pb2.on_p1(&b, &p["p1"]).unwrap();
    assert_eq!(bs2.open(s(p, "p3d")).err(), Some(CryptoError("decrypt_failed")));
}

#[test]
fn briefkasten_und_aead() {
    let v = load("mobile-link-vectors.json");
    let m = &v["mailbox"];
    let key = from_b64u(s(m, "key"), Some(32)).unwrap();
    let got = open_mailbox(&key, s(m, "devId"), s(m, "d")).unwrap();
    assert_eq!(got, serde_json::from_str::<Value>(s(m, "plaintext")).unwrap());
    assert!(open_mailbox(&key, "anderes", s(m, "d")).is_err());
    // Gleiche Nonce wie Node (vorne im Block) → gleicher Block.
    let raw = from_b64u(s(m, "d"), None).unwrap();
    let nonce: [u8; 12] = raw[..12].try_into().unwrap();
    assert_eq!(seal_mailbox(&key, s(m, "devId"), &got, Some(nonce)).unwrap(), s(m, "d"));
    let x = load("fixtures/vektoren-extra.json");
    let mx = &x["mailbox"];
    let k2 = from_b64u(s(mx, "key"), Some(32)).unwrap();
    let o2 = open_mailbox(&k2, s(mx, "devId"), s(mx, "d")).unwrap();
    assert_eq!(o2, mx["obj"]);
    let raw2 = from_b64u(s(mx, "d"), None).unwrap();
    assert_eq!(
        seal_mailbox(&k2, s(mx, "devId"), &o2, Some(raw2[..12].try_into().unwrap())).unwrap(),
        s(mx, "d"),
        "JSON.stringify-Text (1e21, 1.5, Umlaute)"
    );
    let a = &v["aead"];
    let sealed = aead_seal(&from_b64u(s(a, "key"), None).unwrap(), &hex::decode(s(a, "nonceHex")).unwrap(), b"hallo", b"aad").unwrap();
    assert_eq!(hex::encode(sealed), s(a, "sealedHex"));
}

#[test]
fn pem_aus_node() {
    let x = load("fixtures/vektoren-extra.json");
    let p = &x["pem"];
    let a = Signer::from_pem(s(p, "pkcs8")).unwrap();
    assert_eq!(a.id, s(p, "id"));
    assert_eq!(a.export_pem(), s(p, "pkcs8"), "Rust schreibt dieselbe PEM wie Node (Rückweg 1.0.x liest sie)");
    assert_eq!(Signer::from_pem(s(p, "sec1")).unwrap().id, s(p, "id"));
    assert!(
        Signer::from_pem(&format!(
            "{}\nAAAA\n{}\n",
            concat!("-----BEGIN ", "PRIVATE", " KEY-----"),
            concat!("-----END ", "PRIVATE", " KEY-----")
        ))
        .is_err()
    );
}

#[test]
fn qr_inhalt_und_bild() {
    let v = load("mobile-link-vectors.json");
    let (b, _) = signers(&v);
    let secret = [0x5a_u8; 32];
    let lan = vec!["192.168.1.60:8080".to_string(), "dvhub.local".to_string()];
    let text = build_pair_payload(&PairPayload {
        box_public_raw: b.public_raw(),
        secret: &secret,
        name: "DVhub Test",
        lan: &lan,
        relay: Some("wss://relay.dvhub.de/v1/ws"),
        exp_sec: 4_102_444_800,
    });
    assert_eq!(text, s(&v, "qrExample"));
    let pp = parse_pair_payload(&text).unwrap();
    let e = &v["qrExampleParsed"];
    assert_eq!(b64u(&pp.box_public_raw), s(e, "box"));
    assert_eq!(b64u(&pp.secret), s(e, "secret"));
    assert_eq!(pp.name, s(e, "name"));
    assert_eq!(json!(pp.lan), e["lan"]);
    assert_eq!(pp.relay.as_deref(), Some(s(e, "relay")));
    assert_eq!(pp.exp_sec, 4_102_444_800);
    let x = load("fixtures/vektoren-extra.json");
    for q in x["qr"].as_array().unwrap() {
        let a = &q["args"];
        let lan: Vec<String> = a["lan"].as_array().unwrap().iter().map(|h| h.as_str().unwrap().to_string()).collect();
        let t = build_pair_payload(&PairPayload {
            box_public_raw: b.public_raw(),
            secret: &secret,
            name: s(a, "name"),
            lan: &lan,
            relay: a["relay"].as_str(),
            exp_sec: a["expSec"].as_i64().unwrap(),
        });
        assert_eq!(t, s(q, "text"));
    }
    for q in x["qrSvg"].as_array().unwrap() {
        let (n, dark) = qr_matrix(s(q, "text")).unwrap();
        assert_eq!(n, q["n"].as_u64().unwrap() as usize);
        let rows: Vec<String> = (0..n).map(|y| (0..n).map(|xx| if dark[y * n + xx] { '1' } else { '0' }).collect()).collect();
        assert_eq!(json!(rows), q["rows"], "QR-Matrix wie qrcode-generator");
        assert_eq!(qr_svg(s(q, "text")), s(q, "svg"));
    }
    assert_eq!(parse_pair_payload("dvhub://x").err(), Some(CryptoError("not_a_pairing_code")));
}

#[test]
fn rechte_pruefung_wie_node() {
    let x = load("fixtures/vektoren-extra.json");
    let mut n = 0;
    for c in x["perms"].as_array().unwrap() {
        let perms: Vec<String> = c["perms"].as_array().unwrap().iter().map(|p| p.as_str().unwrap().to_string()).collect();
        let got = match check_request(&perms, s(c, "m"), s(c, "p")) {
            Check::Ok { path, search } => json!({"ok": true, "path": path, "search": search}),
            Check::Denied { status, error } => json!({"ok": false, "status": status, "error": error}),
        };
        assert_eq!(got, c["out"], "{} {} {:?}", s(c, "m"), s(c, "p"), perms);
        n += 1;
    }
    assert!(n >= 190);
    for c in x["normalizePerms"].as_array().unwrap() {
        assert_eq!(json!(normalize_perms(Some(&c["in"]))), c["out"]);
    }
}
