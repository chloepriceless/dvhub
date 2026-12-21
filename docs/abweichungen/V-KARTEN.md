# V-KARTEN: Historie-Karten aus SQL gegen Node an einer Datenbank (Stand 14.12.2026)

Test `crates/dvhub-history/tests/viz_db_vergleich.rs` (Wegwerf-Datenbank, erfundene feste Füllung `tests/fixtures/viz-db-fuellung.sql`):
1371 eingefrorene Node-Antworten (`tests/data/viz-db-node.json.gz`, 373 KB, aufgenommen mit `tests/fixtures/viz-db-node.mjs` an Node
84694cce) gegen die Rust-Routen `/api/history/viz/*`: alle 16 Karten, Tag/Woche/Monat/Jahr/Alle, 19 Ankerdaten (Zeitumstellungen,
Monats-/Jahreswechsel, ganz negativer Monat und Woche, fehlender Tag, Schaltjahr 2028, leerer Zeitraum), ungültige Eingaben
(`view`/`date` fehlend, falsch, 13. Monat, 30. Februar …), unbekannte Karten, Heatmap-Granularität.

Ergebnis: außer den hier und in `S13-historie.md` (H9–H12) dokumentierten Abweichungen **keine** Unterschiede (Zahlen 1e-9,
Reihenfolge, null/fehlend, Fehlertexte, Status). Es wurde nichts in Rust geändert.

| Karte | Abweichung | Prüfung im Test |
|---|---|---|
| Preisdauerlinie (`duration`) | `hoursBelow…/hoursAbove…` = Summe der Dauer statt Zeilenzahl (H10) | eigene SQL-Rechnung: Node = Zeilenzahl, Rust = Σ`resolution_seconds`/3600 (auf 3 Stellen) |
| Preis-Heatmap (`pheat`) | negative Mittel bleiben, `domain.min` = kleinster Wert (H11) | SQL-Mittel je Wochentag×Stunde: Node = max(0, Mittel), Rust = Mittel; Wertebereich entsprechend |
| Negativpreiskalender (`neg-price`, Monat und Jahr) | Grenzen = Berliner Mitternacht statt UTC (H12) | SQL mit UTC-Grenzen = Node, mit Berliner Grenzen (von Postgres gerechnet) = Rust, je Zelle und Wertebereich |
| Stapelkarte Monat (`stack`) | Felder = Tage des Monats statt fest 30 (H9) | bis `min(Tage, 29)` Felder gleich; Länge/`buckets` = Tage des Monats |

Lange Listen (> 1000 Einträge, nur die Preisdauerlinie ab Monat/Jahr) liegen in der Aufnahme als Länge + SHA-256 des JSON-Textes
(Zahlen bitgleich zu JS `JSON.stringify`).

Hinweis zur Füllung: alle Werte sind Vielfache von 1/1024 (binär exakt). Mit Dezimalwerten hängt `AVG(double)` von der Reihenfolge ab,
in der Postgres die Zeilen liest; bei Gleichständen auf der dritten Stelle (4 Viertelstunden je Stunde) kippte die Rundung zwischen
zwei sonst gleichen Abfragen um 0,001.

Neu aufnehmen (nur von Hand): `VK_NUR_DB=1 cargo test -p dvhub-history --test viz_db_vergleich` legt die Datenbank `vk_viz` an; dann
`node tests/fixtures/viz-db-node.mjs <node-dvhub> <pg-url> <anfragen.json> <aus.json>` (Node 22, Container im Netz `rs-wegwerf`).

Nicht abgedeckt: `ledger` (Node liest `opt.plan_slots`/`shared.market_price_slots`, tote Abfrage, immer leer), Konfiguration
mit `allowGridCharge` an, laufender Betrieb mit Zwischenspeicher (5 min) und Lesen einer von Node geschriebenen Monatsablage.
