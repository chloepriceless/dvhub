# S13 Geräte: Korrekturrunde „Codex über ganz 1.1“ (gegenüber Node 84694cce)

| # | Stelle | Node | Rust | Grund |
|---|---|---|---|---|
| S13-G1 | Wallbox-Status `vehicleSocPct` (`wallbox_charger_status.rs`) | `Number(null)` = 0, also 0 % bei unbekanntem Ladestand | `null`, fehlend und leere Zeichenkette bleiben `null` (unbekannt) | Eine Box ohne Ladestand verdrängte sonst einen echten Wert aus MQTT oder evcc und gab EOS einen leeren Akku vor (Befund 10 P1) |
| S13-G2 | Wallbox-Status nach Typwechsel | Fehlerzweig übernimmt den alten Datensatz samt `ok: true` | Datensatz einer anderen Box wird verworfen, Fehlerstand beginnt leer | Sonst galten Leistung und Fahrzeugzustand der alten Box 90 s als Messung der neuen (10 P2) |
| S13-G3 | CHARX Ladepunkt 66 bis 99 | 16-Bit-Feld lehnt Adresse über 65535 ab | gleiche Ablehnung (`CHARX: Register N außerhalb des Bereichs`), vor jedem Schreiben | Rust-Überlauf schrieb in falsche Register (10 P1) |
| S13-G4 | HTTP-Antwort der Gegenstellen (`CtxIo`) | evcc 5 Mio., übrige 1 Mio. Zeichen | eine feste Grenze von 5 MiB, schrittweise gelesen, Fehler `Antwort zu groß` | Speicher kleiner Geräte (10 P1) |
| S13-G5 | openWB-MQTT-Felder | alle Felder gespeichert, jedes frischt den Zeitstempel auf | nur die 13 ausgewerteten Felder gespeichert; jede Nachricht frischt weiter auf wie Node | Speichergrenze (10 P2) |
| S13-G6 | `GET /api/vehicle-evcc` bei unbekannter Vorlage | Parameter samt Geheimnissen im Klartext | keine Parameter (`params` leer) | Alte oder importierte Konfiguration gab Zugangsdaten preis (10 P2) |

## Bekannter Fehler: kurzer Netzbezug trotz Verbot (Huawei, SolarEdge, Kostal)

Stand 22.12.2026, eigenes Paket nach 1.1.1. DVhub liest Netz und Akku kurz nacheinander. Ändert sich der Akku dazwischen, passen die Werte nicht zusammen, und DVhub rechnet mit einem zu hohen PV-Überschuss. Nach einem Wechsel von Entladen auf „Nur PV laden“ lädt der Akku dann kurz aus dem Netz, obwohl das verboten ist.

Gemessen im Simulator (`profil_simulator.rs`, `messung_messversatz_und_grenze_andere_hersteller`), nicht am Gerät: bis 3000 W (Kostal bis 5000 W), meist 5 bis 18 s. Bei 5-s-Abfrage und schnell folgendem Akku wiederholt, zusammen etwa 40 s in zwei Minuten. Bei SMA behoben (`measured_pair` in `battery_core.rs`).
