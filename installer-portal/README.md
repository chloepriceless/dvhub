# DVhub Installateurs-Portal (lokal)

Zero-Dependency Node-App (nur `node:`-Builtins + `openssl`), die die
`/api/installer/*`-Funktionen betreibt. **Pull-Modell:** Kunden sitzen hinter
NAT/Firewall — deshalb meldet sich die **Anlage ausgehend** beim Portal.

## Kopplungs-Ablauf (Pull-Modell)

1. **Appliance-ID holen** — beim Kunden unter Einstellungen → Status →
   „Installateurs-Portal“ (steht auch in `DATA_DIR/appliance-id`).
2. **Code erzeugen** — Installateur trägt die ID im Portal ein und bekommt
   einen 6-stelligen Kopplungs-Code.
3. **Anlage koppeln** — zurück zur DVhub-Oberfläche: Portal-URL + Code in
   dieselbe Kachel eintragen → „Kopplung starten“. Die Anlage ruft das Portal
   ausgehend an (`POST /api/pair/claim`) und erhält ein Appliance-Token.
4. **Freigeben** — die Anfrage erscheint im Portal, einmal „Annehmen“.
5. **Betrieb** — die Anlage pollt das Portal alle 30 s und liefert ihren
   Kompakt-Status (SoC, Batterie, PV, Grid-Setpoint, Alarme, Not-Halt…).
   Kommandos vom Portal (Support-Tunnel öffnen/schließen, Update-Check)
   führt die Anlage gegen ihre eigenen Loopback-Endpunkte aus und meldet
   das Ergebnis zurück.

### Kopplung im Alltag (seit 2026-10-15)

- **Updates** lassen die Kopplung stehen: Sie liegt im Datenordner der Anlage
  (`DATA_DIR`, im Container das Volume `dvhub-data`). Ohne Volume bekommt ein
  Container eine neue Appliance-ID und erscheint als neue Anlage.
- **Offline / verwaist**: Die Karte zeigt „offline“, wenn sich die Anlage seit
  5 Minuten nicht gemeldet hat, und „verwaist“ nach 30 Tagen. Verwaiste
  Anlagen entfernt der Installateur mit „Entfernen“; das Portal löscht nichts
  von selbst.
- **Trennen auf der Anlage** meldet sie beim Portal ab. Ist das Portal dabei
  nicht erreichbar, merkt sich die Anlage die Abmeldung
  (`DATA_DIR/installer-portal-release.json`) und wiederholt sie im Poll-Takt,
  höchstens 30 Tage lang.
- **Neu koppeln**: Hat die Anlage ihre Kopplung verloren (Neuinstallation), kann
  der Installateur sie mit derselben Appliance-ID neu koppeln. Das Portal
  fragt nach; Name, Kunde, Größe und Ertragsverlauf bleiben. Die Anlage eines
  anderen Installateurs lässt sich so nicht übernehmen.
- **Kommandos**: Dasselbe Kommando wird nicht doppelt eingereiht; „Tunnel
  schließen“ verwirft ein noch nicht abgeholtes „Öffnen“ und umgekehrt.
  Schließen geht auch ohne aktive Pro-Lizenz.
- **Lizenz**: Live-Werte und Tagesberichte schickt die Anlage nur mit aktivem
  Pro. Fern-Support und Update-Suche gehen mit jeder gültigen Lizenz, auch wenn
  die Anlage größer ist als die Lizenz (seit 2026-11-29). Das Portal richtet
  sich nach `supportEligible` aus der Meldung der Anlage, DVhub prüft beim
  Ausführen noch einmal. Bei älteren Boxen fehlt das Feld. Ist Pro dort
  gesperrt, lehnen sie beides selbst ab. Das Portal antwortet dann mit
  `dvhub_update_erforderlich`, wenn die Box ihre Lizenz noch als aktiv meldet:
  DVhub zuerst direkt auf der Box aktualisieren. In allen anderen Fällen heißt
  es `lizenz_erforderlich`.

Kein Portforwarding, kein DNS, kein öffentlicher Endpunkt beim Kunden.
Authentisierung Anlage→Portal: Appliance-Token (beim Claim vergeben),
Transport: HTTPS (http:// nur für lokale Tests im LAN).

## Starten

```bash
cd installer-portal
npm start            # → http://localhost:8700
```

Variablen:

| Variable | Default | Zweck |
|---|---|---|
| `PORT` | 8700 | Portal-Port |
| `DATA_DIR` | `./data` | Konten, Schlüssel, Kopplungen |
| `SESSION_TTL_H` | 12 | Lebensdauer der Browser-Session |
| `ADMIN_ACCOUNTS` | `admin` | Admin-Kontonamen (Komma-getrennt) — für die Registrierung reserviert |
| `ADMIN_SETUP_TOKEN` | — | nötig, um ein Admin-Konto anzulegen bzw. auf frischem Portal ein Backup zu importieren. Nach dem Einrichten wieder entfernen. |
| `WEBAUTHN_ORIGIN` | — | z. B. `https://portal.example.de` — fest erwartete Origin + rpId für Passkeys. **Online setzen.** |
| `WEBAUTHN_RP_ID` | Host aus `WEBAUTHN_ORIGIN` | abweichende rpId (selten nötig) |
| `COOKIE_SECURE` | — | `1` = Session-Cookie nur über HTTPS. **Online setzen.** |
| `APPLIANCE_RATE_PER_MIN` | 30 | Drossel je Anlage für `/api/poll` und `/api/command-result` (die Box pollt alle 30 s) |

## Fern-Support über das Relay (seit 2026-10-14)

Die Anlage meldet beim Poll ihren **öffentlichen** Relay-Schlüssel, ob der Kunde
Fern-Support erlaubt hat, den Tunnel-Zustand und worauf sie läuft (Container
oder Betriebssystem, Version). „Fern-Support öffnen" (`POST
/api/pairings/<id>/support-open`) trägt die Anlage beim ersten Mal beim Relay
ein und reiht „Tunnel öffnen" mit Ports und Dauer ein.

Das Eintragen macht ein root-Dienst auf dem Relay-Server
(`support-relay/enroll-from-portal.py`, siehe `support-relay/README.md`). Das
Portal legt dafür nur einen Auftrag ab und liest das Ergebnis:

| Variable | Zweck |
|---|---|
| `RELAY_REQUEST_DIR` | Auftragsordner (schreibbar), z. B. `/relay/requests` |
| `RELAY_RESULT_DIR` | Ergebnisordner (nur lesbar), z. B. `/relay/results` |
| `RELAY_ENROLL_WAIT_MS` | Wartezeit aufs Relay, Standard 20000 |

Ohne beide Ordner bleibt die Freischaltung aus; schon eingetragene Anlagen
lassen sich trotzdem öffnen. Geräteschlüssel speichert das Portal nur als
SHA-256-Prüfwert.

## Kunden-Kontrolle auf der Anlage

- **Opt-in:** `installerPortal.enabled` ist ab Werk `false`. „Kopplung starten“
  in der DVhub-Oberfläche schaltet ihn ein; „aus“ sperrt sofort alles (WAN-
  Endpunkte UND den ausgehenden Poll).
- **Freigaben:** Die Kopplung erlaubt nur Lesen + Update-*Prüfung*. Support-
  Tunnel öffnen (`allowTunnel`) und Updates einspielen (`allowUpdates`) braucht
  je einen eigenen Haken des Kunden. Tunnel *schließen* geht immer.
- **CSRF:** Koppeln/Bestätigen/Freigeben verlangen einen UI-Nonce (aus
  `GET /api/installer/settings`) oder einen Bearer — eine fremde Webseite im
  Browser des Kunden kann nichts koppeln. Ausschalten geht ohne Nonce.
- `installerPortal.*` ist nur über `/api/installer/settings` änderbar; ein
  allgemeines Settings-Speichern oder ein Config-Import überschreibt es nicht.

## Tests

```bash
npm test   # beide E2E-Suites
```

- `test/e2e-real-dvhub.test.js` — **echter** DVhub-Prozess (`dvhub/server.js`,
  ohne Postgres/Hardware) ↔ echter Portal-Prozess, Pull + Push, je einmal mit
  und ohne `apiToken` (~9 s). Poll-Takt über `DV_INSTALLER_POLL_MS=400`.
  `KEEP_RIG=1` lässt das Test-Verzeichnis samt Logs stehen.
- `test/e2e.test.js` — schneller Pull-Durchlauf gegen den Routen-Code im Prozess.

## Typische lokale Verkabelung

| Komponente | Adresse |
|---|---|
| Portal (Browser des Installateurs) | http://localhost:8700 |
| DVhub-Anlage im selben Netz | http://192.168.x.x:8080 — nur für den Browser des Kunden; die ANLAGE wählt ihrerseits das Portal aus (http im LAN erlaubt) |
| DVhub am selben Rechner (Dev) | http://127.0.0.1:8080 |

**Hinweis URL-Validierung:** Die Anlage akzeptiert als Portal-URL nur
`https://…` (online) oder `http://` zu Loopback/RFC1918 (LAN-Test) — ein
anonymes `http://portal.example.de` wird abgewiesen (SSRF-Bremse).

## Sicherheit / Online-Betrieb (TODO vor dem Online-Release)

1. **TLS:** Online MUSS das Portal hinter HTTPS laufen (der Private-Key-Swap
   ist zwar signaturgesichert, aber Kunden-/Sessiondaten verdienen TLS).
   Testweise funktioniert es auch mit http:// im Kunden-LAN.
2. **Reverse-Proxy:** z. B. nginx/caddy mit `proxy_pass http://127.0.0.1:8700`
   + Let's Encrypt. Im reinen LAN tut es auch http://.
3. **Datensicherung:** `data/keys/` enthält die Private Keys — mit
   Lastbackup sichern, bei Verlust ist die Kopplung tot (neu registrieren).
4. **Registrierung:** Kontoanlage ist offen (rate-limited). Für den Online-
   Betrieb Registrierung einschränken (Einladung/Freischaltung durch Betreiber).
5. **Push-Modell online:** `POST /api/appliances` lässt das Portal eine vom
   Installateur angegebene Adresse anrufen (nur Schema/Host/Port, feste Pfade).
   Online hinter einer Egress-Firewall betreiben, die interne Netze sperrt.

## Zwei-Faktor & Passkeys (Konto-Login)

- **TOTP-2FA** (RFC 6238, Authenticator-App): in „Zugang & Sicherheit“
  einrichten (Secret manuell in der App anlegen — QR-Entfall bewusst, kein
  QR-Renderer als Dependency). Der Code wird erst nach korrektem Passwort
  abgefragt; Deaktivieren nur mit gültigem Code.
- **Passkeys** (WebAuthn, Touch-ID/Windows Hello/FIDO2-Key): gleichfalls in
  „Zugang & Sicherheit“ registrierbar (max. 10). Login/Login ganz ohne
  Passwort. Verifiziert wird mit eingebautem Minimal-CBOR-Parser
  (`webauthn.js`): clientDataJSON (Typ/Challenge/Origin) + rpIdHash +
  ECDSA-P-256-Signatur. Attestation „none“ — die Sicherheitsaussage kommt
  aus der Signatur, nicht vom Attest-Zertifikat.
- **Zweite Bestätigung** (seit 2026-11-01): Passkey anlegen und 2FA einrichten
  verlangen das Passwort, bei aktiver 2FA einen frischen 2FA-Code (gleiche
  Sperre und gleicher Replay-Schutz wie beim Login). Nach dem Anlegen eines
  Passkeys sind alle anderen Sitzungen beendet; Konto-Seite und Anlagen-Ansicht
  zeigen „Neuer Passkey angelegt“, das Server-Log schreibt `[sicherheit] …`.
- **Abmelden** beendet die Sitzung serverseitig (Sitzungskennung auf einer
  Sperrliste in `DATA_DIR/revoked-sessions.json`); „Überall abmelden“ auf der
  Konto-Seite beendet alle Sitzungen des Kontos.
- **Backup:** TOTP-Secret und Passkeys hängen am Konto — der Admin-Export
  nimmt alles mit, ein wiederhergestelltes Portal hat 2FA/Passkeys sofort
  wieder aktiv.
- **rpId-Bindung:** Standard ist der Hostname, unter dem das Portal
  aufgerufen wird. Hinter einem Proxy mit anderer externer Domain
  `WEBAUTHN_RP_ID=portal.example.com` setzen. Auf `http://localhost`
  funktionieren Passkeys (Secure Context); für LAN-IPs HTTP braucht es
  https oder die Chrome-Flag `unsafely-treat-insecure-origin-as-secure`.

## Grenzen des lokalen Aufbaus (bewusst schlank)

- Ein Installateur = ein Konto mit EINEM Key-Paar (mehrgeräte okay).
- Anlagenliste ist pro Konto global (keine Teams/Rollen).
- Status-Anzeige: kompakte Chips (SoC, Batterie, PV, Grid-Setpoint, Min-SoC,
  Alarme) + Roh-JSON für Historie/Updates.
