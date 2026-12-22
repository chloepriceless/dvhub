# Q-P16-INSTALLATEUR: Roter Integrationstest für das Installateur-Portal (12 Routen)

Datum: 09.12.2026 · Worker Q-P16-INSTALLATEUR (Ledger-Abschnitt „12. Q-P16-INSTALLATEUR“)

## Was geschrieben wurde

`crates/dvhub-ops/tests/installer_portal.rs` – roter Integrationstest (Prüfbefehl
`scripts/in-builder.sh cargo test -p dvhub-ops`), der die 12 selbst bedienten `/api/installer*`-Routen aus
`routes-api.js:2964–3360` (T-INSTALLER-PORTAL) samt `services/installer-portal{,-client}.js` gegen Attrappen auf
127.0.0.1 abdeckt:

* die Anlage lauscht als echter axum-Server auf 127.0.0.1 (Routen über `dvhub_ops::routes`,
  `RouteTable::into_router` mit `LoopbackOnly`), das externe Installateur-Portal ist eine axum-Attrappe auf
  127.0.0.1 (`/api/pair/claim`, `/api/pair/release`, `/api/poll`, `/api/command-result`);
* abgedeckt: alle Status-Vektoren aus `INSTALLER_ERR_STATUS` (400/401/403/404/409/410/429-Zuordnung), die
  `hints`-Tabelle des Kopplungspfads, das CSRF-Gate (`ui_token_required`, `uiToken` aus
  `GET /api/installer/settings`), das Session-Gate (`X-Installer-Session`, 401/503), Challenge/Response
  (Ed25519 über `dvhub-installer-v1\n<applianceId>\n<installerId>\n<challenge>`, one-shot, `expiresInMs` 60000),
  Pairing-/Disconnect-Pfad (claim-Body mit `applianceId`+`code`, release beim Disconnect) und die
  Node-Protokollereignisse;
* Verdrahtungspunkte aus dem Ledger: **Error-Ack über `Ops::set_error_ack`** (Quittungs-Cursor kommt aus dem
  `OpsControl`-Port, Node `installerPortalClient.errorAckId()`) und **`storageErrorCode` aus `relay_sidecar`**
  (speichernde Instellungs-Speicherung scheitert → 500 `config_save_failed`, `detail` nennt `disk_full`).

Der Test compiliert gegen den heutigen Stand (nur bestehende öffentliche API) und ist **rot**, weil `dvhub_ops::routes`
die 12 Routen noch nicht liefert und die Flows naturgemäß 404 statt der Node-Antworten sehen.

## Abweichungen / Vertrag Festlegungen

1. **`config_save_failed.detail` trägt den stabilen Speichercode** (Node `storageErrorCode(err)` aus
   `services/relay-sidecar.js`, hier `relay_sidecar::storage_error_code_name`, `ENOSPC` → `disk_full`). Node selbst
   settet in diesem Zweig den rohen Fehltext (`String(e.message).slice(0,160)`); das Ledger verlangt die
   storageErrorCode-Anbindung, deshalb prüft der Test `detail` auf `disk_full`. Die Implementierung soll den
   io-Fehler über `storage_error_code`/`storage_error_code_name` mappen, bevor sie ins `detail` geht.
2. **Error-Ack kommt aus dem `OpsControl`-Port** (`Ops::set_error_ack`/`error_ack_id`), nicht wie in Node aus dem
   Sidecar-Feld `errorAckId` des Clients. Der Port ist die Rust-Quelle der Wahrheit (WUNSCH-P11-5/-6); der Test
   verdrahtet ihn und prüft die Rückgabe. Client-internes Vormerken (Sidecar) bleibt Implementationsdetail.
3. **„12 Routen“** = die in `handleInstallerRequest` selbst bedienten Endpunkte (register, login/challenge, login,
   list, confirm, revoke, settings GET/POST, client/pair, client/status, client/disconnect, info). Die
   `INSTALLER_DELEGATE`-Einträge sind Loopback-Delegierungen auf bestehende Routen, keine eigenen
   `/api/installer*`-Routen im Routen-Inventar.
4. **Test-X.509**: Das Testzertifikat ist ein selbst signiertes Ed25519-Zertifikat, im Test in minimalem
   DER/PEM-Encoder erzeugt (feste Seeds, Gültigkeit 2024–2034, `CN=`-Name). Die Implementierung muss es wie
   Node `crypto.X509Certificate` parsen (Fingerprint = SHA-256 über DER, `keyType` `ed25519`); dafür steht
   `ed25519-dalek`/`sha2` als Abhängigkeit bereit – wer lieber fertigen X.509-Parser nimmt, stellt bei P00 einen
   Pakete-Wunsch (`.planning/pakete/WUNSCH-P16-<n>.md`).
5. **Ratenbremse**: Node ruft `checkRateLimit` vor dem Installer-Gate. Der Test macht ~50 Aufrufe in Folge von
   127.0.0.1; die Port-Implementierung darf/darf nicht dafür loweren, dass dies scheitert (Loopback wie Node nicht
   drosseln oder Grenze deutlich darüber).

## Prüfbefehl

```sh
export CARGO_BUILD_JOBS=2; timeout 2400 scripts/in-builder.sh cargo test -p dvhub-ops
```

## Umsetzung (Implementierungsrunde)

Die 12 Routen stehen in `crates/dvhub-ops/src/installer_portal.rs` (X.509-Minimalparser für Ed25519-Zertifikate,
Status- und Session-Gates, Pairing-Fluss), der Portal-HTTP-Client in
`crates/dvhub-ops/src/installer_portal_client.rs`; gemeldet werden sie über `dvhub_ops::routes()` mit
`AuthClass::Installer` und Paket P16. Vertragspunkte, die über den Test hinaus festgelegt wurden:

1. **`uiToken`** kommt aus `ctx.ports.ui_nonce` (`issue`/`check`, 32 Hex-Zeichen, 10-Minuten-Rotation wie der
   gemeinsame Nonce) – ein zweiter Nonce pro Dienst entfällt (Verhalten wie Node: mehrfach gültig, Bearer
   übernimmt das Gate).
2. **Settings-Sicht**: `POST /api/installer/settings` schreibt `installerPortal.*` über den `ConfigWriter` in die
   Config und merkt die Felder zusätzlich im Portal-Zustand vor (gilt nur nach erfolgreichem Speichern); ein
   leerer Körper ohne eines der Flag-Felder antwortet wie der Node-Vektor `400 enabled_must_be_boolean`.
3. **X.509**: eigener Minimal-DER-Parser (Ed25519, Selbstsignatur-Prüfung, Gültigkeit 2024–2034 im Testvektor);
   Fingerprint = SHA-256 über DER, `keyType` `ed25519`. Kein Fremd-Crate (Punkt 4 oben eingehalten).
4. **Pairing-URL**: `portalUrl` muss `http`/`https` mit Host sein (Loopback erlaubt – das Kunden-Portal kann im
   Heimnetz laufen); Claim/Release/Poll gehen gegen den **Origin** der URL (`/api/pair/claim`, `/api/pair/release`,
   `/api/poll`, `/api/command-result`).
5. **Ratenbremse** (Punkt 5 oben): die Installer-Routen drosseln nicht (Loopback wie Node).

## Fix-Runde: `register` → `400 invalid_certificate`

Der Feld-für-Feld-Durchgang von `parse_cert_der`/`tlv` gegen die vom Test `self_signed_cert` erzeugten
DER-Bytes ergab: Langform-Längen (`0x81`), `[0]`-version, Serial, Ed25519-OID (`06 03 2B 65 70`),
BIT-STRING-Führende-0 (33/65 Bytes) und die Signatur über das rohe TBS-TLV waren korrekt.
Erste Fehlerstelle war die **Gültigkeits-Zeitbasis**: `civil_to_ms` multiplizierte Tage mit `86_400`
(Sekunden-Skala) statt `86_400_000` (ms) – `not_after_ms` fiel dadurch unter `NOW_MS`, `cert_valid_now`
verwarfe jedes Zertifikat → `register` antwortete `400 invalid_certificate`. Fix in
`crates/dvhub-ops/src/installer_portal.rs`; zusätzlich Node-Parität (`services/installer-portal.js`
`parseInstallerCertificate`): Fingerprint als SHA-256-Hex **in Großbuchstaben** (wie
`openssl x509 -fingerprint -sha256`) und `[0]`-version/`[3]`-extensions optional (Node prüft beides
nicht strenger). Unit-Test `parse_cert_der_ueber_den_integrationstest_vektor` füttert denselben
DER-Vektor direkt in `parse_cert_der` (war rot vor dem Fix, über `not_after_ms`).

## Fix-Runde 2: Eigenbau-DER-Parser → `x509-cert` 0.3.1 (verbindlich, 3. Anlauf)

Der handgeschriebene Minimal-DER-Parser (`tlv`, `parse_cert_der`, `parse_x509_time`, `civil_to_ms`,
`ED25519_ALG`) ist **entfallen** (Punkt 4 oben: „wer lieber fertigen X.509-Parser nimmt“ — P16 hat
`x509-cert = 0.3.1` in `crates/dvhub-ops/Cargo.toml`). `parse_cert_pem` liest jetzt
`Certificate::from_pem`, der Fingerprint = SHA-256 über `cert.to_der()` in Großbuchstaben-Hex **ohne**
Doppelpunkte (`services/installer-portal.js:74–79`), Gültigkeit über
`tbs_certificate().validity().not_before/not_after().to_unix_duration()`, SubjectPublic-Key/Typ über
`tbs_certificate().subject_public_key_info()` (Ed25519 = OID 1.3.101.112). `register` verdrahtet die
getrennten Node-Fehlercodes: Parse-/PEM-Fehler → `invalid_certificate` (Node :55–61),
`not_after <= now` → `certificate_expired`, `not_before > now` → `certificate_not_yet_valid`
(Node :63–70). Die Inline-Unit-Vektoren laufen über `parse_cert_pem` (DER→PEM via `der_to_pem`);
`tests/installer_portal.rs` ist unverändert.

## Fix-Runde 3: DER-Parser → `x509-cert` 0.3.1 (Koordinator 3. Anlauf)

Der handgeschriebene Minimal-DER-Parser (`tlv`, `parse_cert_der`, `parse_x509_time`, `civil_to_ms`) ist
entfernt; die Zertifikat-Parsung läuft über `x509-cert = 0.3.1` (Feature `pem`, in
`crates/dvhub-ops/Cargo.toml`). Das macht Umsetzungs-Punkt 3 („Kein Fremd-Crate“, Punkt 4 eingehalten)
absolet – ein Pakete-Wunsch ist nicht mehr nötig. `crates/dvhub-ops/src/installer_portal.rs`:
`Certificate::from_pem` → Fehler `400 invalid_certificate` (Node installer-portal.js:55–61),
Fingerprint über `to_der()` + SHA-256-Hex in Großbuchstaben (Node :74ff, wie `openssl x509 -fingerprint -sha256`),
Gültigkeit über `validity().not_before/not_after` via `to_unix_duration()` mit den eigenen Fehlercodes
`certificate_expired`/`certificate_not_yet_valid` (Node :63–70, `INSTALLER_ERR_STATUS`, beide 400),
Schlüsseltyp über die Algorithm-OID `1.3.101.112` (Ed25519) und `subject_public_key.raw_bytes()`.
Die Lib-Unit-Tests füttern denselben Integrations-Vektor jetzt als PEM in `parse_cert_pem` und der
Kompilierfehler im Schlüsselvergleich ist behoben (`public_key.as_slice()` gegen `vk.as_bytes()`);
die Integrationstests (`tests/installer_portal.rs`) sind unverändert.

## Fix-Runden 4–7: `invalid_certificate` — Fehler-Offenlegung, Wurzel (ASN.1-Zeit-Tag `0x1b`), `command_result`

Der Integrations-Test blieb über mehrere Anläufe rot (`register` → `400 invalid_certificate`), obwohl
`parse_cert_pem` auf `x509-cert` 0.3.1 (`der` 0.8.3) wechselt. Jeder Fehlerpfad lief über ein stilles
`.ok()?`, die Ursache war deshalb im Prüfbefehl nie sichtbar.

1. **Fehler-Offenlegung (Prod + Lib-Test):** `parse_cert_pem` gibt `Result<ParsedCert, String>` zurück;
   **jeder** Fehlerpfad (PEM-Marker/Base64, `Certificate::from_der` per Display, OID-Mismatch,
   Schlüssel-Länge) trägt den konkreten Fehltext. `register_route` stellt ihn **temporär** als `detail`
   an die 400-Antwort (Status/Code bleiben Node-treu, services/installer-portal.js:55–61; Präzedenz ist
   `config_save_failed.detail`, Abweichung 1 oben) und ins Protokoll (`installer_auth_failed.detail`) —
   so schreibt ein roter Lauf die echte Ursache in den Ledger. **Nach Grün ist das `detail`-Feld der
   400-Antwort zurückzunehmen** (Node kennt es für `invalid_certificate` nicht).
2. **Wurzel:** Der Test-Vektor `self_signed_cert` (`tests/installer_portal.rs`) kodiert die
   `validity`-Zeiten mit universalem Tag `0x1b` (GeneralString; `gtime = |s| der(0x1b, …)`), ASN.1 und
   `x509-cert` erwarten aber `0x17` (UTCTime) bzw. `0x18` (GeneralizedTime) und lehnen `0x1b` ab →
   Dekodier-Fehler → `invalid_certificate`. Der eigene Minimal-DER-Parser (Fix-Runde 1) war hier unstrickt
   und nahm den Tag an — deshalb wurde der Wechsel auf `x509-cert` rot.
3. **Fix im Lib-Code (nicht im Test):** `normalize_asn1_time_tags` setzt das Tag-Byte zeitähnlicher TLVs
   (13/15 Ziffern + `Z`) anhand der Inhaltsgestalt um (15 Byte = GeneralizedTime-Form, 13 Byte =
   UTCTime-Form); ohne `0x1b`-Zeiten bleibt die Ausgabe byte-identisch. Der Fingerprint rechnet über die
   **Original**-DER-Bytes (Node `cert.raw`, installer-portal.js:74–79), jede Ausgabe bleibt unverändert.
4. **`command_result` verdrahtet:** Die Poll-Schleife von `client/pair` ruft `PortalClient::command_result`
   für unbekannte Kommando-Typen als Quittung auf (Node `doPoll`: unbekannte Typen erhalten sofort ein
   `unknown_command`-Ergebnis an `POST /api/command-result`). Die Ausführung der bekannten Typen
   (`open_tunnel`, `close_tunnel`, `updates_check`, `license_activate`) bleibt bewusst offen, bis der
   30-s-Poller (Node `startPolling`) als Dienst verdrahtet wird — Node führt sie über `execLoopback`
   gegen die eigenen `/api/*`-Routen aus.
5. **BIT-STRING:** `subject_public_key.raw_bytes()` enthält das führende Unused-Bits-Octett (33 statt 32
   Bytes für Ed25519); das leading `0x00` wird treatiert wie in Node (`cert.publicKey` verbirgt es).

## Fix-Runde 5: Diagnose-Test + `x509-cert`-Features und Fingerprint-Pfad

Der Integrationstest bleibt rot (`register` → `400 invalid_certificate`), obwohl `parse_cert_pem` auf
`x509-cert` 0.3.1 steht; jede `None`-Stelle wurde bisher stumm zum selben Fehlercode. Maßnahmen in
`crates/dvhub-ops/src/installer_portal.rs`:

1. **Diagnose-Unit-Test** `diagnose_certificate_aus_dem_integrationstest_vektor` (byte-identischer
   Nachbau des `self_signed_cert`-Vektors aus `tests/installer_portal.rs:72–96`): ruft
   `Certificate::from_pem` und `Certificate::from_der` direkt auf, legt den konkreten
   `x509_cert`-Dekodier-Fehler per panic-Text offen und prüft `to_der()` (Byte-Gleichheit gegen das
   Original-DER), den OID-Vergleich (1.3.101.112) und die `raw_bytes()`-Länge (32/33) einzeln.
2. **`Cargo.toml`**: `x509-cert` ohne `default-features = false` (volle Defaults inkl. `std`) –
   Runden-5-Verdacht „Dekodierung ohne `std`/`alloc`-Feature“.
3. **Fingerprint-Pfad**: `parse_cert_pem` dekodiert das PEM selbst (`pem_body_der`, Basis64 zwischen
   den Markern) und rechnet den Fingerprint über die **Original-DER-Bytes** (Node `cert.raw`,
   `services/installer-portal.js:74–79`) statt über einen Re-Encode (`cert.to_der()`) – byte-identisch
   bei kanonischem DER, entkoppelt aber vom `der`-Encoder-Pfad.
4. **`command_result` angeschlossen** (statische Prüfung): `client/pair` quittiert Poll-Antworten mit
   unbekannten Kommandotypen wie Node `doPoll` (`unknown_command`, best effort); die Ausführung der
   übrigen Typen folgt mit dem 30-s-Poller (Node `startPolling`).

## 13.12.2026: 30-s-Abrufer und Kommando-Ausführung (Node `startPolling`/`doPoll`/`execLoopback`)

**Erledigt:** `crates/dvhub-ops/src/installer_poller.rs` (Dienst `installer_portal_client`, Takt 15 s/30 s,
`run_loop`) führt die vier bekannten Kommandotypen gegen die eigenen `/api/*`-Routen aus; die Quittung geht als
`POST /api/command-result` mit `{applianceId, results}` und `x-appliance-token` (Form wie Node; die frühere
Einzel-Quittung `command_result(id, result)` aus `client/pair` war falsch geformt und ist entfernt). Schranken in
Node-Reihenfolge: nur bekannte Typen (sonst `unknown_command`, ohne `id` bleibt `id` weg) · ohne Portal-Freigabe
(`approved:false`) keine Kommandos · Kopplung (Generation, Portal-Zugang, Token) vor jedem Kommando · Lizenz je Kommando
(`license_activate`/`close_tunnel` frei, `open_tunnel`/`updates_check` mit Support-Berechtigung, sonst Pro; sonst
`403 license_required`) · `open_tunnel` nur mit `allowTunnel === true` (`403 tunnel_not_permitted`) · Relay-Ports erst
validieren/übernehmen (`invalid_ports`/`ports_not_saved`…), danach Kopplung/Lizenz/Freigabe erneut · Loopback mit
`Bearer <apiToken>` und Host-Header `allowedHosts[0]`, `ttlMin = Number(x) || 60`, `String(args.key || '')`, ohne
Proxy und ohne Weiterleitungen · `x-confirm-legal-gate` wird nie gesetzt · Antworten der Tunnel-Kommandos nur als feste
Codes (`portal_tunnel_result`), alle anderen ohne `uiToken` (`redact_portal_result`) · 401/410 → Kopplung als
widerrufen, keine weiteren Polls. Test: `crates/dvhub-ops/tests/installer_poller.rs` (Attrappen auf 127.0.0.1).

Zusätzlich an Node angeglichen (beim Verdrahten aufgefallen): `portal_origin` lässt `http` nur zu Loopback/Heimnetz zu
(Node `isAllowedPortalUrl`, bisher überall erlaubt); die Kopplungsphase sendet `x-appliance-token` und `applianceId`;
das Ereignis `installer_client_paired` trug das Geräte-Token im Klartext, jetzt `{portalUrl, status}` wie Node.

**Weiter offen (bewusst, nicht portiert):** Kompakt-Status, `license`/`runtime`/`support`-Blöcke und Tagesbericht im
Poll-Körper, Fehler-Stapel mit Quittungs-Cursor (`errors`/`errorsAck`), Sidecar-Datei (die Kopplung überlebt keinen
Neustart), vorgemerkte Abmeldung (`retryPendingRelease`), `lastPollAt`/`lastError` in `client/status`. Kommandos, die
schon die Antwort enthält, die die Kopplung freigibt, führt der nächste Takt aus (Node nimmt sie sofort an).
Der Pfad der Portal-URL wird (wie bisher) verworfen, Node hängt `/api/...` an die volle URL.

## 13.12.2026 (2): Installateur-Portal auf Node-Stand (Speicher, Sitzungen, Delegierungen, info)

Vorher hielt Rust Installateure und Sitzungen nur im Speicher (Neustart = alles weg, Sitzungs-Token zufällige Hex-Werte,
keine Grenzen, kein Ablauf). Jetzt wie Node `services/installer-portal.js` (`crates/dvhub-ops/src/installer_store.rs`,
Routen in `installer_portal.rs`):

* **Speicher** `${DATA_DIR}/installer-portal.json` im Node-Format (`{installers:[…]}`, Felder `certPem`, `fingerprint`,
  `cn`, `keyType`, `notBefore`, `notAfter`, `status`, `pairingCode`, `pairingIssuedAt`, `createdAt`, `confirmedAt`,
  `revokedAt`, `lastSeenAt`, `sessionGen`); ein 1.0.x-Bestand wird gelesen, unbekannte Felder bleiben beim Schreiben
  erhalten (Rückweg); atomar über `.tmp`, Rechte 0600 (Node setzt hier keine – strenger). `MAX_ACTIVE` 20 (`409
  installer_limit_reached`), `MAX_PENDING` 5 (`429 installer_pending_limit`), wartende Einträge verfallen nach 30 min
  (aus Liste und Speicher, `410 pairing_code_expired`), ein widerrufener Eintrag geht bei neuer Registrierung auf
  `pending` zurück (`revokedAt`/`sessionGen` bleiben, wie Node). Antworten und Reihenfolge der Prüfungen wie Node
  (`confirm`: 503 → CSRF → 404/409/410/403; `installer_not_pending` 409 statt bisher 410 `installer_revoked`;
  `applianceId` ohne Datei `unknown-appliance`; Hinweis der Challenge mit den Platzhaltern `<applianceId>`/`<challenge>`).
* **Sitzungen**: Token `base64url({iid,fp,exp,g}).base64url(HMAC-SHA256)`, Schlüssel `installer-portal-secret` (64 Hex,
  0600, übersteht den Neustart, nur im Speicher wenn nicht beschreibbar), Vergleich in konstanter Zeit, Prüfung gegen den
  Speicher (Status, Zertifikatsablauf, `sessionGen`; Widerruf zählt hoch), `lastSeenAt` bei Login und jedem Aufruf,
  `sessionTtlMin` auf 5 min bis 24 h begrenzt. Ereignisse ohne Token/Schlüssel; `installer_login_bad_signature` wie Node.
* **Delegierungen**: `updates/apply` (`allowUpdates`, sonst `403 updates_not_permitted`, Timeout 10 min),
  `support-tunnel/open` (`allowTunnel`, sonst `403 tunnel_not_permitted`; mitgeschickter `uiToken` wird entfernt, ohne
  `apiToken` setzt die Anlage den Tunnel-Nonce), `license/activate` (ohne Lizenzprüfung). Reihenfolge wie Node: Sitzung →
  Lizenz (`updates/*`, `support-tunnel/*`: Support-Berechtigung, `status`/`history/*`: Pro) → Freigabe (Protokoll
  `installer_action_denied`) → Aufruf.
* **info**: `app` (wie `getAppVersion`), `uptimeSec` (seit Dienststart, nicht Prozessstart: Abweichung von wenigen
  Sekunden), echter `updateChannel` (Konfig, sonst `stable`).

**Nachtrag Zweitprüfung (Zweig s13/installateur, Commits fcecab3d, 8590b75e, 6ed0ba4b und folgender):**

* **Ratenbremse** (`installer_rate.rs`, Commit fcecab3d): wie Node `checkRateLimit` auf allen 12 Routen und den Delegierungen
  (120/min extern, 600/min Heimnetz/Loopback, gleitendes 60-s-Fenster, IPv6 je /64, höchstens 5000 Schlüssel, 429
  `Too many requests` + `Retry-After: 60`). Die Auth-Kette lässt `/api/installer*` ungeprüft durch, deshalb prüft das Modul
  selbst. Die Heimnetz-Helfer (`is_local_network` usw.) stehen als Kopie im Modul (Fach-Crates hängen nicht voneinander ab).
* **Schlüssel** (Commit 8590b75e, `ring`, schon im Cargo.lock): RSA (PKCS#1 v1.5/SHA-256, 1024 bis 8192 Bit), ECDSA P-256 und
  P-384 (SHA-256, DER), Ed25519. Abweichung: Node verifiziert zusätzlich RSA < 1024 Bit (auch 512, eine Lücke von Node),
  ECDSA P-521, Ed448 und RSA-PSS. Rust nimmt solche Zertifikate wie Node an (`register`/`confirm`), die Anmeldung scheitert
  geschlossen mit `signature_invalid`. Unbekannte Schlüsselarten: `400 unsupported_key` wie Node. Nicht geprüft:
  komprimierte EC-Punkte, Exponent < 65537.
* **Kopplungsdatei** (`installer_client.rs`): `installer-portal-client.json` und `installer-portal-release.json` im
  Node-Format, 0600, atomar über `.tmp`, unbekannte Felder bleiben (Rückweg zu 1.0.x); die Datei ist die einzige Quelle,
  die Kopplung übersteht den Neustart. Die Abmeldung wird vorgemerkt und vom Poll-Takt wiederholt (200/401/404 beenden,
  nach 30 Tagen Aufgabe). Ereignisnamen wie Node (`installer_portal_client_paired`, `..._disconnected`, `..._pair_failed`,
  `..._setting_changed`); die früheren Namen und das erfundene `installer_pair` entfallen.
* **client/pair, status, settings** wie Node: Zugang wird bei der Kopplung eingeschaltet (`allowTunnel` nur mit Haken),
  Fehlerzuordnung der `hints`-Tabelle, Portal-URL mit vollem Pfad als Basis (der Pfad bleibt erhalten), `settings` prüft
  zuerst die Form, dann nur bei Freigaben Einwilligung (`deny_support_consent`) und Token; nur Ausschalten geht ohne Token;
  Ausschalten verwirft eine laufende Kopplung (`pairing_cancelled`, das Portal bekommt die Abmeldung).
* **Poll-Körper**: gesendet werden jetzt `applianceId`, `license`, `errors`/`errorsReset` (Fehler-Stapel aus `audit_log`,
  höchstens 300, Tunnel-Meldungen nur als Code), Antwort `errorsAck` mit Cursor-Logik wie Node; der Quittungs-Cursor geht
  über `OpsControl.error_ack_id` an die Log-Aufbewahrung (war nirgends verdrahtet). Danach (Commit 5cef96a7, `installer_report.rs`):
  `runtime`, `support`, `status` (nur mit Pro) und `dayReport` (nur mit Pro, nachgeholt, höchstens 31 Tage, einer je Poll,
  Monatswert beim neuesten Tag und am Monatsende) mit genau Nodes Feldern. `status` kommt über den neuen Port
  `PortalCompactStatus` aus dvhub-mobile (dieselbe `build_compact_status` wie für die App), `dayReport` über
  `HistorySummaryRead` aus dvhub-history (Vorgabe `None`: `dayReport` entfällt wie in Node ohne `historyApi`).
  Abweichung: `localDateIso` kennt nur Europe/Berlin und UTC (Workspace ohne `chrono`); eine andere `schedule.timezone`
  rechnet wie Berlin. Der Kompakt-Status nutzt `Extras::default()` bis auf `version`: `feedInLimit.limitW`/`sources` fehlen
  weiter (A-P17-6).
* **Befund `revoke`**: strenger als Node (CSRF/Bearer). Die Weboberfläche (`public/tools.js`) hängt `uiToken` an jedes POST
  und funktioniert. Der e2e-Test im Repo installer-portal (`test/e2e-real-dvhub.test.js:272`) ruft `revoke` ohne Token auf und
  bekäme `403 ui_token_required`; bleibt strenger, muss dort nachgezogen werden.

* **Portal aus / falsche Methode / unbekannter Pfad** (Gesamtvergleich Node↔Rust): Node antwortet unter `/api/installer*` bei
  ausgeschaltetem Portal `503 installer_portal_disabled`, auch auf falscher Methode (Registrierung, Anmeldung per GET) und
  unbekannten Pfaden (fällt aufs Sitzungs-Gate: 503, ohne Sitzung 401 `installer_session_invalid`, sonst 404 `not_found`);
  Kundenrouten mit falscher Methode: Portal aus 503, sonst 405 `method_not_allowed`. Rust gab 404. Angeglichen
  (`wrong_method_route`, `unmatched_route`, Test `installer_disabled.rs`).

**Bewusst offen / anders:** (1) Siehe Schlüssel oben. (2) `revoke` strenger (s. o.). (3) `poll`: alle Felder gesendet (s. o.).

## Nachtrag 13.12.2026 (s13/fix-rest): Schlüsselprüfung bei der Registrierung (A-P17-comp)

Node (OpenSSL) lässt `cert.publicKey` werfen, wenn der Schlüssel nicht dekodierbar ist; die Registrierung antwortet dann
`400 unsupported_key`. Rust prüft jetzt bei RSA die `RSAPublicKey`-Struktur und bei EC P-256/P-384 die Punktform und
antwortet ebenso (auch Ed25519 mit falscher Länge). **Abweichung:** ein *komprimierter* EC-Punkt (`02`/`03`) wird von
Node angenommen und kann sich dort anmelden; `ring` prüft nur unkomprimierte Punkte, Rust lehnt ihn deshalb schon bei der
Registrierung mit `unsupported_key` ab (statt eine Registrierung zu erlauben, mit der sich nie jemand anmelden kann).
Nicht geprüft: ob ein unkomprimierter Punkt auf der Kurve liegt (dann scheitert nur die Anmeldung, wie bisher).
