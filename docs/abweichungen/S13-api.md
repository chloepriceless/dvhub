# S13-api: bewusste Abweichungen von Node 84694cce (Codex voll 14-api / 16-preise-config, 14.12.2026)

## V-API2: Netzladen/Netzentladung ohne Bestätigung (auch in Node)

Node prüft `x-confirm-legal-gate` gegen die rohe Eingabe (`routes/config-routes.js:351–355,379–387`) und erkennt nur echtes `true`.
`1`, `"true"`, `"ja"` werden erst beim Speichern zu `true` (`coerceBoolean`), die Freigabe käme ohne Bestätigung durch.
Rust prüft gegen den Stand, der wirklich gespeichert wird (`dvhub_config::load::normalized_raw_for_save`,
`crates/dvhub-api/src/config_routes.rs`, Stelle „Freigaben gegen den Stand prüfen“). Die Oberfläche in Node (`public/settings.js`)
bleibt, wie sie ist; sie sendet echte Booleans.

## V-API1: Gleichzeitiges Speichern (nur Rust)

Node ist einfädig: Lesen, Zusammenführen, Speichern und Übernehmen laufen ohne Unterbrechung. Rust hat dafür die gemeinsame Sperre
`ConfigHandle::with_edit_lock` (`crates/dvhub-core/src/config.rs`); jeder Speicherweg legt Lesen bis Veröffentlichen hinein.

## V-PREIS1: Aktueller Preis für den Regeltakt (Rust-eigener Fehler)

Node nimmt für Anzeige und Regelung dasselbe `epexNowNext().current`. Rust nutzte im Regeltakt `price_slots()` (nur Abschnitte, die „jetzt“
überdecken, `ok` ignoriert). Neu: `PriceSource::current_price` mit der Semantik von `epexNowNext` (letzter Wert vor „jetzt“, höchstens 1 h alt; ein gescheiterter Abruf ändert daran nichts, siehe A-P14-21);
`RuntimePriceSource` setzt es um, `Kern::price_now` ruft es.

## V-API4: evcc-Ladepunkt 11 bis 64 (auch in Node)

Node und Rust nahmen in der Integrationsroute 1..64 an, der Sanierer (`fields.json`/`config-definition.json`) erlaubte nur 1..10 und entfernte
größere Werte; es galt still Ladepunkt 1. `optimizer.evEvccLoadpoint` gilt jetzt überall 1..64.

## V-API3/V-API5: Mehrfahrzeug-Zuordnung (nur Rust, Node kennt nur ein Auto)

Ein Eintrag in `optimizer.evCars` mit eigenem `evEvccLoadpoint` ungleich `loadpoint` wird beim Speichern abgelehnt (`ev_cars_loadpoint_conflict`).
Die evcc-Integrationsroute prüft vor dem Speichern dieselbe Zuordnung (`ev_cars_loadpoint_is_first` usw.). Offen in `crates/dvhub-ev/src/cars.rs`
(gehört rs-v-auto): `opt.extend(car.settings)` überschreibt weiter vor dem Setzen der Nummer; Reihenfolge dort umkehren.

## V-API6: Wechsel der Vorzeichenkonvention (auch in Node)

Node (`routes-api.js:6157–6161`, `server.js:638–641`, `polling.js:1137`) aktualisiert Konfiguration und Messwert getrennt. Rust: der Poller-Dienst
(`crates/dvhub-read/src/poller_service.rs`) setzt bei einem Wechsel von `gridPositiveMeans` den Zähler sofort auf `ok:false`
(„waiting for a new measurement“), auch während eines laufenden Abrufs, und verwirft einen Abruf, der unter der alten Konvention begann. Alle Regler
lesen den Zähler nur mit `ok:true`. Restfenster: die Zeit zwischen Veröffentlichung der Konfiguration und dem Aufwachen der Aufgabe (Mikrosekunden bis
Millisekunden); nicht auf null gebracht.

## V-API7: Metrik-Reihen begrenzt (auch in Node)

`dvhub_http_*`: höchstens 256 verschiedene (Methode, Pfad)-Reihen, weitere Pfade zählen unter `/other`, unbekannte Methoden unter `OTHER`.

## V-API8: PBKDF2 mit langem Passwort (nur Rust)

Der HMAC-Schlüssel (> 64 Byte) wird einmal vor der Schleife gehasht (mathematisch gleiches Ergebnis wie `crypto.pbkdf2Sync`).

## V-API9: Einrichtung bei vorhandenem Token (auch in Node)

`POST /api/setup/complete` bleibt bei offenem Einrichtungsfenster möglich wie in Node, gibt ein schon gespeichertes `apiToken` aber
nur mit Bearer-Nachweis zurück (sonst leerer Text).

Seit 1.1.1 gilt das nur noch für schon eingerichtete Boxen (z. B. verlorenes Herstellerprofil). Bei der Ersteinrichtung
(`setupCompleted: false`) bekommt der Browser das vom Paket vorab erzeugte Token einmal; sonst fehlte es für alle Aufrufe mit
Tokenpflicht (siehe V-SI1).

## V-API10: Token-Rotation ohne Token (bewusst wie Node)

Der Befund wollte für das erste Token das Bootstrap-Token verlangen. Nicht übernommen: Die Oberfläche kennt dieses Token nicht; nach
„API-Token zurückziehen“ könnte der Kunde sonst nie wieder ein Token erzeugen. Der Weg bleibt wie in Node auf das Heimnetz begrenzt.

Seit 1.1.1 gilt das nur, solange die Box kein Token hat. Ein vorhandenes Token dreht oder löscht nur, wer es kennt (V-SI1).

## V-SI1: Aufrufe mit Tokenpflicht (abweichend von Node, 1.1.1)

Diese Aufrufe brauchen immer das API-Token, auch im Heimnetz und auf der Box selbst, unabhängig von `security.lanTrust`
(Klasse `TokenOnly` in `schema/routes.json`): `POST /api/config/export`, `POST /api/db/restore`, `POST /api/admin/token/rotate`,
`POST /api/admin/token/revoke`, `POST /api/vpn/config/upload`, `GET /api/db/backup` (gehört bei `restricted` auch nicht mehr zur
Gruppe `history`; ein Link im Browser zeigt den Satz als Text). Ohne gültiges Token: 401 `token_required` mit `detail` (deutscher
Satz) und `reason` (`bearer_missing`/`bearer_invalid`); ohne eingerichtetes Token: 503 `api_token_not_configured` mit `detail`.

`POST /api/config` und `/api/config/import` ändern oder löschen ein vorhandenes `apiToken` nur mit Token und stellen
`setupCompleted` einer eingerichteten Box nicht zurück.

## V-SI3: VPN-Gegenstellen sind nicht im Heimnetz (abweichend von Node, 1.1.1)

Wer über eine VPN-Schnittstelle der Box kommt (TUN/TAP, WireGuard, PPP, IP-Tunnel, strongSwan-Tabelle 220), zählt nicht als
Heimnetz und braucht das API-Token, auch bei `lanTrust: open` und auch wenn `security.lanCidrs` das Netz nennt. Entschieden wird
nach der Schnittstelle, über die die Antwort geht (`dvhub_config::vpn_iface`). Ein VPN, das auf dem Router endet, zählt weiter als
Heimnetz. Der Modbus-Zugang des Direktvermarkters hat eigene Regeln und bleibt unverändert.

## V-PREIS2: Prognose-Verlängerung (auch in Node)

`real_price_coverage` ignoriert Zeitstempel-Abstände unter 15 Minuten für die Slot-Länge; die Verlängerung erzeugt höchstens 14 Tage Viertelstunden.

## V-PREIS3: ZIP-Offsets auf ARMv7 (nur Rust)

`xlsx_lite::read_zip_entries` rechnet Offsets mit `saturating_add`. Auf dem 64-Bit-Mac war der Fehler nicht auslösbar (Test grün vorher und nachher).

## V-SI4: Uptime-Kuma-Adresse und ntfy-Thema (nur Rust)

Beide Adressen sind selbst der Zugang. `GET /api/config`, der Export ohne Kennwort und – ohne API-Token – die drei Leserouten der
Benachrichtigungen (`/api/integrations/uptime-kuma`, `/api/integrations/notification-providers`, `/api/notifications/providers/ntfy`) zeigen
nur den Server (`https://ntfy.sh/***`, `redact_access_url`). Kommt der Platzhalter zurück, gilt die gespeicherte Adresse; ein Platzhalter ohne
passende Adresse wird abgelehnt bzw. beim Import leer. Mit Token zeigen die drei Leserouten den Klartext. Die verschlüsselte Sicherung nimmt die
Originale mit.

## V-SI5: Ziel der automatischen Sicherung (nur Rust)

Hat die Box ein API-Token, nehmen `POST /api/config` und `/import` ein neues Ziel (`BACKUP_TARGET_PATHS`: Art, Ordner, Adresse, Freigabe, Pfad,
Anmeldung) nur mit Token an, sonst 401 `token_required` mit `path: "dbBackup"`; gespeichert wird dann nichts. Zeitplan, Umfang, Ein/Aus und Leeren
bleiben frei. Ohne Token auf der Box wie bisher.

## V-SI6: Download-Schein für die Datenbank (nur Rust)

`POST /api/db/backup/ticket?scope=…` (Klasse `TokenOnly`) gibt eine Adresse `/api/db/backup/file?ticket=…` (Klasse `Ticket`) aus: einmal gültig,
zwei Minuten, nur im Speicher, ungültig nach Wechsel des Tokens. Grund: Ein Browser schreibt mehrere GB nur über einen gewöhnlichen Link direkt auf
die Platte und kann dabei keinen `Authorization`-Kopf mitgeben. `GET /api/db/backup` mit Token bleibt für Skripte.

## V-CFG1: Schreibweise von Zeitzonen (auch in Node-Nähe, Rust-Rechner)

`dvhub_config::system_timezone::effective_time_zone` gibt die kanonische Schreibweise aus `timezones.json` weiter (`europe/london` → `Europe/London`).
Node löst die Schreibweise über `Intl` auf; Rust-Rechner vergleichen exakt.

## V-API11: Zugangsdaten in URL-/Hostfeldern (auch in Node)

`evcc.url` und die Victron-Broker-Adresse erscheinen in Integrationsantworten (`/api/integrations/status`, `/victron`), MID-URL und -Host in
`/api/integrations/mid` nur noch mit geschwärzten Zugangsdaten (`***:***@…`); `redact_config` (Config-GET, Sicherung ohne Passwort) schwärzt auch `evcc.url`.
Kommt der geschwärzte Wert unverändert zurück (`/api/integrations/evcc`, `/mid`, `restore_redacted`), gilt der gespeicherte. Die verschlüsselte Sicherung
legt das Original aller dieser Felder (`URL_CRED_PATHS`) in den Geheimteil und stellt es beim Import wieder her (`collect_secrets`/`apply_secrets`).

## V-API12: Größe der Sicherung (auch in Node)

Der Import (`POST /api/config/import`) nimmt bis 1 MiB (`MAX_IMPORT_BODY_BYTES`), alle anderen Routen weiter 256 KiB. Der verschlüsselte Export
meldet 413 `export_too_large`, wenn die Sicherung über der Import-Grenze läge, statt eine unbrauchbare Datei auszugeben.

## V-API13: Geräte-Tausch mit fehlgeschlagener Schlüsseldatei (auch in Node)

Die Konfiguration ist dann schon übernommen; die Antwort lautet aber 500 `migration_files_failed` (`ok:false`, sonst gleicher Inhalt) statt 200/`ok:true`.
Nicht umgesetzt: Dateien vor der Konfiguration vorbereiten und alles zurückrollen (größerer Umbau).

## V-API14: Update-Anfrage mit kaputtem Körper (auch in Node)

`/api/admin/system/updates/apply` und `/api/admin/update/apply` antworten bei ungültigem JSON mit 400 `invalid_json_body`, bei zu großem Körper mit 413,
statt auf `upgrade-all`/`latest` zurückzufallen. Leerer Körper bleibt `{}` wie in Node (die Oberfläche sendet immer gültiges JSON oder nichts).

## V-API15: Kanalwechsel (auch in Node)

Die Zuordnung des Release-Helfer-Auftrags zur Wechselnotiz vergleicht auf volle Sekunden (der Helfer schreibt keine Millisekunden).
`resume_channel_watch` wird beim Start in `serve` aufgerufen (Node: beim Anlegen der Routen).

## V-API16: Prometheus (auch in Node bis auf den Weg)

`dvhub_meter_poll_duration_seconds`/`dvhub_meter_poll_errors_total` werden aus der Victron-Probe des Pollers gespeist (`serve::P15IntegrationHealthSink`;
Dauer = ganzer Takt, wie bei der Gesundheitsprobe), `dvhub_telemetry_freeze_active` beim Abruf aus `state.victron.freeze.active`.

## V-PREIS4: EOS-Marktprämie (nur Rust)

`RuntimeMarketValues::weighted_applicable_value_ct` war nicht umgesetzt (immer `None`, Prämie 0). Jetzt wie Node `resolveApplicableValueCtKwh`:
Handwert > 0, sonst nach kWp gewichteter anzulegender Wert; fehlt Inbetriebnahme, Größe oder Monatswert, `None` (Prämie 0).

## V-PREIS5: Akku-Ausbaustufen im Betrieb (nur Rust)

`ConfigHandle::refresh_derived_battery_capacity`, stündlich aus `serve` (Node `server.js:3273,3285`); ändert nur die wirksame Konfiguration.

## V-PREIS6: Langsame Datenbank bei Anbieterpreisen (nur Rust)

Die Abfrage aller Anbieterpreise läuft als eigene Aufgabe weiter, wenn ein Aufrufer nur begrenzt wartet (Node begrenzt auch nur das Warten).

## V-PREIS7: Wochenplan, XLSX, Marktwert (Wochenplan/XLSX auch in Node)

`legacy_from_departures`: übrige Abfahrten ohne Platz werden in einer Schleife statt per Rekursion abgehandelt (gleiches Ergebnis). XLSX: höchstens
2 Mio. angelegte Zellen je Tabelle (LUOX), BNetzA-Archiv: 32 MiB je Eintrag und 64 MiB insgesamt entpackt. Marktwert: nach Erwerb der Sperre erneut
prüfen, ob das Jahr noch abzurufen ist (Node teilt den laufenden Abruf).

## Nicht geändert (Node rechnet gleich, Grund im Bericht)

Tibber Netto (`total` als Netto), LUOX Netto/Brutto-Wechsel, verspäteter Anbieterabruf, Anbieterpreise nach Neustart, OAuth-Umleitung 307/308,
Anbieterspeicher ohne Obergrenze. Der Export der Sicherung braucht seit 1.1.1 das Token (V-SI1).

## V-SI7: Zugriffsschutz in den Einstellungen (nur Rust)

Hat die Box ein API-Token, nehmen `POST /api/config` und `/import` Änderungen an `security`, `allowedHosts`, `trustProxy`, `trustedProxyIps`
und `corsAllowedOrigins` nur mit Token an, sonst 401 `token_required` mit `path: "security"`; gespeichert wird dann nichts. Verglichen wird der
wirksame Stand: Weglassen (zurück auf die Vorgabe) ist eine Änderung, ausgefüllte Vorgaben sind keine. Ohne Token auf der Box wie bisher.

Weiterleitungs-Köpfe nehmen nur Rechte weg: Nennt `x-forwarded-for` oder `x-real-ip` eine Adresse außerhalb des Heimnetzes, gilt die Anfrage
nicht als Heimnetz und nicht als Aufruf vom Gerät selbst, auch wenn `trustProxy` aus ist oder der Zwischenserver nicht eingetragen ist
(30.12.2026; Node zählte dann den Zwischenserver selbst). Test `zwischenserver_macht_das_internet_nicht_zum_heimnetz`.

`POST /api/admin/token/rotate` und `/revoke` prüfen das Token unter der Schreibsperre noch einmal: Beim gleichzeitigen Erzeugen des ersten Tokens
bekommt genau ein Aufruf eins, die übrigen 401.

## R2-2-5: Import einer Sicherung ohne Netz-Standard (nur Rust)

`POST /api/config` lehnt das Leeren von `schedule.defaultGridSetpointW` ab (400, D1-7). Beim Import (`/api/config/import`) gilt ein Wert, der in
der Datei fehlt oder leer ist (`null` oder leerer Text), als nicht vorhanden (R3-2-4: auch das fehlende Feld und der fehlende Abschnitt
`schedule`). Sonst ließe sich die Sicherung einer alten Box ohne Netz-Standard beim Geräte-Tausch nicht einspielen, und ein Import ohne
ausdrücklichen Wert ersetzte still den Sollwert, der ohne aktive Regel gilt. Der Eintrag der Box bleibt dann, wie er ist: Hat sie einen
eigenen Wert, bleibt er; steht bei ihr selbst `null` (Bestand), bleibt es dabei; hat sie keinen Eintrag, gilt die Werksvorgabe. Die Antwort
nennt im Feld `hint` den Wert, der jetzt gilt, wenn der Wert der Box bleibt oder wenn ein leerer Wert der Datei der Werksvorgabe weicht.
Fehlt das Feld und hat die Box keinen Eintrag, ändert sich nichts, also auch kein `hint`.
`hint` ist kein Fehler
(anders als `notice` mit `persisted: false`); Einstellungen und Assistent zeigen ihn gelb, der Assistent wartet damit 9 s vor der Weiterleitung.
Stelle: `keep_grid_default` in `crates/dvhub-api/src/config_routes.rs`. Tests: `ungueltige_werte.rs`, `settings-save-rejected.test.js`,
`setup-wizard.test.js`.
