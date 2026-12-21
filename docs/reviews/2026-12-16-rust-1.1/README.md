# DVhub 1.1 · Review des Rust-Branches vom 16.12.2026

**Ausgangsstand** · `dvhub-rs` · `dev/1.1` · `77abf1c24876416e50095bc04bda2c06da9f8d09` · `1.1.0-dev`

## Aktueller Stand

Der [Prüfbericht zu 1.1.0-rc.1](release-rc1.md) dokumentiert die lokal gebauten Pakete, die Update- und Rückwegtests sowie die offenen Prüfungen vor einer stabilen Freigabe.

Die [weiche Reserve aus PR #1689](weiche-reserve.md) ist für zeitvariable und dynamische Tarife dokumentiert.

Der [OHMRAKEL-Nachtrag vom 17. Dezember](restpunkte.md) prüft den Netzspeicher ohne PV, verschobene Preisfenster und das Verhalten bei einem Planungsfehler.

Die [zweite Nachprüfung](restpunkte.md) dokumentiert die übrigen hohen und mittleren Befunde, die Tests der Release-Builds und die offenen Prüfungen auf Hardware.

## Erste Nachprüfung der Änderungen auf `dev/1.1`

Die P1- und P2-Befunde aus der Tabelle sind im Arbeitsstand nach `77abf1c2` behoben. Die Messwerte in den folgenden Abschnitten und in [ergebnisse.json](ergebnisse.json) dokumentieren weiterhin den ursprünglichen Stand. Der aktuelle [Regressionstest](../../../crates/dvhub/tests/review_11.rs) gehört zum regulären Workspace.

| Bereich | Ergebnis nach der Korrektur |
|---|---|
| Rohdaten | 18 HTTP-Vergleiche mit TimescaleDB bestanden. Die Seiten enthalten bei den Limits 1, 2 und 3 alle 8 bzw. 14 Zeilen, bei 499, 500 und 1.000 alle 1.536, 1.537 bzw. 1.543 Zeilen. Der [Datenbanktest](../../../crates/dvhub-history/tests/raw_export_abbruch_wegwerf.rs) deckt unterschiedliche Auflösungen und Mikrosekunden derselben Messreihe ab. Clients müssen `next_cursor` unverändert zurücksenden. |
| Tagesbilanz | Nach zwei Stunden Messausfall entstehen 0 Wh Bezug und 7.200 fehlende Sekunden. Ab dem nächsten vollständigen Messpaar zählt die Bilanz wieder. Der Tarifwechsel ergibt 0,20 € bzw. 0,003 €. Bei 1 kWh Einspeisung ohne gültigen Preis erscheinen 1.000 Wh als unbewertet. |
| Preise | Fehlende Eingaben, reale Null- und Negativpreise, Festpreisband ohne Marktdaten, unvollständiger Folgetag, Preiszonenwechsel, erneuter Versuch nach Fehler und einmaliger Planungsstart geprüft. Die Regel aus A-P14-21 zur Überbrückung kurzer Lücken bleibt bestehen. |
| Integrationen | 96 Einträge in jeder EOS- und EMHASS-Liste. ISO-Zeiten bleiben lesbar. Ein fehlender Preis entfällt. |
| VRM | PostgreSQL und Rust ordnen die Tagessummen der Anlagenzone zu. Bei der Zeitumstellung in Helsinki am 25. und 26. Oktober ergeben sich 25 und 24 Stunden. |
| Status | Beide Felder für die Akku-Aktuatoren stimmen überein. `/api/spine/devices` ist Teil von 1.1 gemäß A-P08-35. Beide Prüfstände melden `feed_in_cap_unset`. Nur der Node-Prüfstand meldet zusätzlich `openvpn`, `tun` und `tls`. Die Meldungen bleiben sichtbar. |
| OHMRAKEL | Acht externe Tests bestanden. Alle 96 Szenarien stimmen mit Python `d461b80d` für einen Thread und automatische Threadwahl bitgenau überein. 323 Kernaufgaben, 500.566 Planwerte und 113.258 Einzelfunktionswerte ohne Abweichung. Alle 97 SHA-256-Prüfsummen wurden mit einem zweiten Generierungslauf bestätigt. |
| Werkzeuge | Einheitliches Builder-Tag `m1`, fehlerfreies `pg-down`, geschlossene Testdateien und getrennte Namen für die Schema-Beispiele. 21 Werkzeugtests und 189 Replay-Prüfungen bestanden. |

Die Korrekturen betreffen künftige Berechnungen. Historische Fehlbeträge lassen sich aus einem Messausfall allein nicht rekonstruieren. Das unvollständige Intervall erscheint nach der ersten gültigen Messung im Status.

**Testumfang nach der Korrektur** · Über Workspace und Nachläufe sind 3.014 reguläre Tests bestanden, jedes Testprogramm nur einmal gezählt. Der erste Workspace-Aufruf endete mit Code 101. Während eines parallelen Neubaus konnten drei Programme nicht starten (`Permission denied`). Alle 32 regulären Tests darin liefen anschließend erfolgreich. Die erneute Auswahl mit diesen drei Programmen bestand 100 Tests. Der abschließende Lauf der sieben in [nachpruefung.json](nachpruefung.json) genannten Pakete bestand 649 Tests. Diese Zahlen überschneiden sich. Die neun externen EOS-Prüfungen aus den 23 regulär ignorierten Tests sind separat gezählt. Formatierung und Clippy nach den Regeln der lokalen CI bestanden.

Die Korrekturen wurden lokal mit Testdaten geprüft. Die Angaben zu QEMU, Cross-Builds, Lastmessung und vollständiger Node-Vergleichsbank weiter unten gelten für den ursprünglichen Stand. Eine echte Anlage wurde nicht angesteuert.

### Nachprüfung wiederholen

```sh
scripts/in-builder.sh cargo test --locked -p dvhub --test review_11
scripts/in-builder.sh cargo test --locked -p dvhub-history --test raw_export --test raw_export_abbruch_wegwerf
scripts/in-builder.sh cargo test --locked -p dvhub-forecast --test codex_prognose
bash tools/ohm-orakel/nachzug-d461b80d/parity.sh
```

Der [externe Vergleich](../../../tools/ohm-orakel/nachzug-d461b80d/parity.sh) prüft vor dem Start das [Manifest](../../../tools/ohm-orakel/nachzug-d461b80d/parity.sha256) gegen `target/ohm-d461b80d`. Ohne lokalen Bestand benötigt er die Generatoren und Fälle aus `OHM_BENCH` (Vorgabe `~/Projects/eos-bench/ohmrakel42`) und das Image `eos-main:d461b80d` auf `OHM_DOCKER_HOST` (Vorgabe Colima `eos-test`). Der alte Datensatz bleibt unverändert.

Für die reine Rust-Prüfung beim unten beschriebenen P20-Aufbau `node docs/reviews/2026-12-16-rust-1.1/rohwerte.mjs --rust-only` verwenden. Der normale Aufruf prüft zusätzlich die ältere Node-Version, bei der der Seitenfehler weiterhin auftritt.

## Ursprüngliches Review für `77abf1c2`

**Empfehlung für die Freigabe** · Erst die drei P1-Befunde beheben und die zugehörigen Grenzfälle als Pflichtprüfungen aufnehmen. Ein reiner Vergleich mit Node übersieht gemeinsame Fehler. Bei der Seitennavigation und den Preisexporten verhalten sich beide Implementierungen gleich und liefern trotzdem unvollständige Ergebnisse.

| Priorität | Beobachtung | Nächster Schritt |
|---|---|---|
| P1 | Beim Blättern überspringt die Rohdaten-API Zeilen, auch bei der Standardgröße. | Eindeutige Sortierung und einen Cursor für die gesamte Sortierposition einführen. |
| P1 | Die Tagesbilanz bewertet Ausfälle und verspätete Messungen wie reale Energie. | Messzeit nur vorwärts bewegen und ungültige Intervalle ausweisen. |
| P1 | Preisdienst und Tagesbilanz widersprechen sich. Ein fehlender Preis kann zu 0 ct werden. | Gültigkeit an einer Stelle entscheiden, fehlende Werte und echte Nullpreise trennen. |
| P2 | Ein kürzerer Preisabruf verdrängt 95 bekannte Werte. Nach Fehlern kann der nächste Versuch mehr als sechs Stunden ausbleiben. | Vollständigkeit je Tag prüfen und Fehler separat nachholen. |
| P2 | Die erste Zeitlücke verändert die Auflösung für alle Preissamples. | Auflösung aus Anbieterangabe oder dem regulären Raster ableiten. |
| P2 | Beim Tarifwechsel gilt der neue Preis rückwirkend für das gesamte Messintervall. | Intervalle an Preisgrenzen aufteilen. |
| P2 | EOS und EMHASS bekommen leere Preislisten. | Den dokumentierten Kompatibilitätsfehler gezielt korrigieren. |
| P2 | Ältere OHMRAKEL-Prüfdaten passen nicht zum aktuellen Rechenkern. | Referenzstand, Aufzeichnungen und Erwartungen gemeinsam versionieren. |

P1 betrifft unbemerkte Fehlbeträge oder fehlende Daten und sollte die Freigabe blockieren. P2 sollte vor der breiten Nutzung der betroffenen Funktion geklärt sein. Das Review ändert weder Produktcode noch bestehende Tests.

## 1 · Rohdaten fehlen beim Seitenwechsel

**HTTP-Nachweis mit echter TimescaleDB und zwei isolierten Instanzen.** `GET /api/history/raw` liefert für einen festen Zeitraum in einem Abruf mehr Zeilen als beim vollständigen Durchlaufen aller Seiten. Node `84694cce` und Rust zeigen dieselben Zahlen. Ein erneuter Abruf ohne Seitenteilung liefert alle Werte. In der Datenbank bleiben sie erhalten.

| Prüfdaten | Limit | Referenz in einem Abruf | Über alle Seiten | Fehlend |
|---|---:|---:|---:|---:|
| 1. Dezember, 00–01 Uhr UTC, zwei Signale pro Viertelstunde | 1 | 8 | 4 | 4 |
| Gleiche Stunde | 2 | 8 | 8 | 0 |
| Gleiche Stunde | 3 | 8 | 6 | 2 |
| 24. November bis 2. Dezember UTC, Ende exklusiv | 499 | 1.536 | 1.533 | 3 |
| Gleicher Zeitraum | 1.000 | 1.536 | 1.536 | 0 |
| Gleicher Zeitraum mit einem zusätzlichen Signal um 23:45 UTC am 1. Dezember | 1.000 | 1.537 | 1.536 | 1 |

[raw_export.rs](../../../crates/dvhub-history/src/raw_export.rs) sortiert in Zeile 112 nur nach `ts_utc DESC`. Zeile 197 gibt nur den Zeitstempel der letzten Zeile zurück. Zeile 110 schließt in der Folgeseite sämtliche Zeilen mit diesem Zeitstempel aus. [raw_export.rs im Testordner](../../../crates/dvhub-history/tests/raw_export.rs) prüft in Zeilen 44–52 und 98–111 die SQL-Form und einzelne Seiten. Die Vollständigkeit über mehrere Seiten fehlt.

**Abnahme** · Nach dem Zeitstempel muss ein stabiler, tatsächlich eindeutiger Schlüssel für die zusammengeführten Messreihen folgen. Ein blindes Hinzufügen einer ID scheidet aus, da [ältere Tabellen](../../../crates/dvhub-sql/src/live_sql.rs) keine besitzen. Den gesamten Sortierschlüssel im Cursor mitführen und Vergleich und Reihenfolge identisch definieren. Ein Wechsel zu `<=` würde Zeilen wiederholen. Die [HTTP-Probe](rohwerte.mjs) muss bei jedem Limit einschließlich mehrfach vorkommender Zeitstempel dieselben Zeilen und Häufigkeiten wie der Gesamtabruf liefern. Die gestreamten CSV- und Parquet-Exporte verwenden ein eigenes Datenbankportal.

## 2 · Tagesbilanz nach Messausfall und Zeitrücksprung

In [energy_costs.rs](../../../crates/dvhub-history/src/energy_costs.rs) verwirft `after_poll` ab Zeile 262 ungültige Messungen. Der nächste gültige Wert wird in Zeilen 185–214 auf den gesamten Abstand angewandt. Die Prüfung auf Gleichheit deckt rückwärts laufende Zeitstempel nicht ab. Auch wenn der negative Abstand auf null begrenzt wird, springt `last_ts` zurück.

- `luecke_waehrend_des_betriebs` schickt 0 W, zwei ungültige Messungen und nach zwei Stunden 5 kW durch den echten Poll-Listener. Ergebnis sind 10 kWh und 3,00 € bei 30 ct/kWh. Die tatsächliche Energie in der Lücke ist unbekannt.
- `ruecksprung_zaehlt_nicht_doppelt` schickt 3,6 kW zu den Zeitpunkten 0, 4, 2 und 6 Sekunden. Die Bilanz meldet 8 Wh für sechs Sekunden. Bei 0, 4, 4 und 6 liefert die Kontrollprobe korrekt 6 Wh.
- **Bereits verbessert gegenüber 1.0.12** · Nach einem Neustart bleibt der gespeicherte Zähler erhalten. Zeile 121 setzt den letzten Messzeitpunkt zurück. Die separate Neustartprobe bleibt bei 1 kWh und 0,30 €.

**Abnahme** · Alte oder doppelte Messungen dürfen den letzten gültigen Zeitstempel nicht verschieben. Nach einem Ausfall erst mit dem nächsten gültigen Messpaar integrieren oder einen belastbaren Zählerstand zur Rekonstruktion nutzen. Die Grenze für eine Messpause am konfigurierten Abfrageintervall ausrichten und die fehlende Abdeckung im Status ausweisen. Ein Sprung über Mitternacht gehört ebenfalls in die Tests.

## 3 · Unbekannte Preise, echte Nullpreise und widersprüchliche Erlöse

**Heute eingespeist, mit morgen bewertet.** Die Probe `kein_erloes_mit_morgigem_preis` lädt genau einen Preis für den Folgetag von 180 €/MWh. [epex_fetch.rs](../../../crates/dvhub-prices/src/epex_fetch.rs) ab Zeile 499 und [runtime.rs](../../../crates/dvhub-prices/src/runtime.rs) ab Zeile 332 liefern für heute korrekt `None`. Die eigene Suche in [energy_costs.rs](../../../crates/dvhub-history/src/energy_costs.rs) Zeilen 48–65 startet dagegen mit der ersten Zeile und lässt auch alte Preise unbegrenzt gelten. Über Zeilen 196, 214 und 228 entstehen bei konstant 4 kW Einspeisung in 15 Minuten 1 kWh, `priceNowCtKwh = 18` und `revenueEur = 0.18`.

**Fehlender Preis wird zu null.** Bei der simulierten DVhub-API-Antwort `price: null` wird die betreffende Zeile mit `eur_mwh = 0` und `ct_kwh = 0` gespeichert. Ursache ist die Zahlenumwandlung in [epex_fetch.rs](../../../crates/dvhub-prices/src/epex_fetch.rs) Zeile 222. Die zweite Quelle in Zeile 239 verwendet dieselbe Konvertierung. Die Probe belegt den DVhub-Pfad. Ein echter Wert von 0 sowie −50 €/MWh werden in der Kontrollprobe korrekt zu 0 und −5 ct/kWh.

**Abnahme** · Eine gemeinsame Preisentscheidung zum Messzeitpunkt verwenden. Ohne gültigen Börsenpreis die Energiemenge weiterzählen und den offenen Betrag kennzeichnen. Festpreise müssen unabhängig vom Börsenpreis funktionieren. Fehlende, leere und ungültige Eingaben vor der Konvertierung ausschließen. Die derzeitige Obergrenze von einer Stunde im zentralen Dienst und die bewusst überbrückten kurzen Lücken sind in [A-P14-21](../../abweichungen/P14.md) beschrieben.

## 4 · Preisabruf und Tagesvollständigkeit

Die folgenden Tests nutzen die echte Abruflogik mit simulierten Antworten am 16. Dezember um 14:05 Uhr in Berlin. Der Standardanbieter ist DVhub. Für LUOX existieren eigene Regeln.

| Probe | Beobachtung |
|---|---|
| `teilantwort_verliert_keine_bekannten_preise` | Zuerst 192 Viertelstunden, dann 97. Danach enthält der aktive Stand 97. 95 bekannte Werte für morgen fehlen. |
| `ein_morgenwert_reicht_nicht` | Die Funktion `day_complete` meldet für morgen unvollständig. Trotzdem ist beim nächsten Viertelstundentakt kein Abruf fällig. |
| `erneuter_versuch_nach_ausfall` | Ein fehlgeschlagener Abruf nach 192 Werten setzt `ok=false`. Der aktuelle Preis entfällt. Nach 15 Minuten und genau sechs Stunden ist kein Abruf fällig, nach 6 h 15 min schon. |

In [epex_fetch.rs](../../../crates/dvhub-prices/src/epex_fetch.rs) Zeilen 44–69 reicht ein einzelner Folgetagswert. Im Standardpfad ersetzen Zeilen 396–425 die vorhandene Liste. Ab Zeile 437 kann schon ein Wert den Ereignishandler für neue Folgetagspreise auslösen. Ab Zeile 449 aktualisiert auch ein Fehler `updatedAt`. Das reguläre Intervall beträgt [15 Minuten](../../../crates/dvhub-prices/src/lib.rs). Der Zeitpunkt des nächsten Versuchs folgt aus der Entscheidung über die Fälligkeit. Andere Auslöser wie manuelle Abrufe können früher eingreifen.

**Abnahme** · Letzten Erfolg und letzten Versuch getrennt speichern. Unvollständige Tage mit begrenzter Wartezeit erneut abrufen. Eine vollständige Reihe nur durch ebenso vollständige Daten für dieselbe Zone ersetzen. Planungsereignisse beim Übergang zu einem nutzbaren Horizont auslösen. Die vorhandene Funktion `day_complete` erkennt auch 92 und 100 Viertelstunden an den beiden Berliner Zeitumstellungen 2026 korrekt.

## 5 · Falsches Zeitraster und zwei Lücken an der Preisschnittstelle

- Fehlt bei Viertelstunden nur 00:15, tragen **alle 190 Telemetrieeinträge** für 95 Zeitpunkte die Auflösung 1.800 statt 900 Sekunden. [epex_fetch.rs](../../../crates/dvhub-prices/src/epex_fetch.rs) Zeilen 411–420 verwendet den ersten Abstand. Die [Preisdauerlinie](../../../crates/dvhub-history/src/aggregator/cards_b.rs) liest diesen Wert und summiert Stunden. Eine falsche Auflösung kann daher auch diese Auswertung verfälschen.
- Zwei Werte im Abstand von sechs Stunden ergeben in `slots` einen sechs Stunden langen, als bestätigt markierten Abschnitt. Zwei Stunden nach dem ersten Wert meldet `current_price` korrekt keinen Preis. Zeilen 565–575 fallen bei zu großem Abstand auf eben diesen ersten Abstand zurück.
- Beim festen Zeitband 14–15 Uhr ohne Börsenpreis kennen Status und Kostenrechnung den Preis von 10 ct/kWh. `slot_price` liefert `None`, weil [runtime.rs](../../../crates/dvhub-prices/src/runtime.rs) Zeilen 339–352 vor der Tarifauswertung eine Marktzeile verlangt.

Die letzten beiden Punkte belegen widersprüchliche Schnittstellen. Eine konkrete falsche Geräteentscheidung über diese beiden Methoden wurde nicht nachgewiesen. Die Auflösung sollte aus dem gelieferten Raster oder mehreren regulären Abständen folgen. Mehrstündige Lücken müssen erkennbar bleiben. Für feste Bänder sollte dieselbe Preislogik wie im Status gelten.

## 6 · Neuer Zeitbandtarif an der Preisgrenze

In [energy_costs.rs](../../../crates/dvhub-history/src/energy_costs.rs) Zeilen 185–214 wird der Bezugspreis am Ende des Messintervalls bestimmt und mit der gesamten Energiemenge multipliziert. [Der bestehende Live-Test](../../../crates/dvhub-history/tests/zeitzonen_historie.rs) ab Zeile 260 prüft das Treffen eines Bandes, aber keinen geteilten Zeitraum.

| Konstante Leistung, 30 ct vor 14 Uhr, danach 10 ct | Soll nach Zeitanteil | Tagesbilanz |
|---|---:|---:|
| 6 kW von 13:55 bis 14:05, je 0,5 kWh | 0,20 € | 0,10 € |
| 18 kW von 13:59:58 bis exakt 14:00, insgesamt 10 Wh | 0,003 € | 0,001 € |

Die zehn Minuten vergrößern den sichtbaren Effekt. Die zweite Probe zeigt ihn auch bei normalem Zwei-Sekunden-Takt. Die Beträge gelten für die gewählten Beispiele. Aus ihnen lässt sich keine Jahresabweichung ableiten. Für gültige Intervalle den vorherigen Tarif bis zur Grenze anwenden und erst den Rest zum neuen Tarif berechnen. Dasselbe Prinzip für die Tagesgrenze testen.

## 7 · Leere Integrationsantworten

`export_von_96_viertelstunden` führt die beiden echten GET-Handler mit 96 numerischen Millisekunden-Zeitstempeln aus. Der zentrale Dienst meldet beim Abruf −5 ct/kWh. Beide Handler antworten mit HTTP 200. Bei EOS ist `prices` leer, bei EMHASS sind `load_cost_forecast`, `price_timestamps` und `prod_price_forecast` leer.

[Die gemeinsame Umwandlung](../../../crates/dvhub-optimizer/src/routes.rs) in Zeilen 550–570 lässt Zahlen durch die Text-Datumsprüfung fallen. Das Verhalten ist in [A-P09-22](../../abweichungen/P09.md) ausdrücklich von Node übernommen. Betroffen sind die externen Endpunkte `/api/integration/eos` und `/api/integration/emhass`. Daraus folgt kein Ausfall des internen Optimierers.

**Abnahme** · Epoch-Millisekunden und ISO-Strings akzeptieren. Reihenfolge, Zeitstempel und Einheiten separat prüfen. Bei −50 €/MWh müssen im EMHASS-Export −0,05 €/kWh ankommen. Die Abweichung vom bisherigen Node-Verhalten dokumentieren.

## 8 · Welche Optimierertests aussagekräftig sind

Die sieben Tests in [ohm_planning_fixtures.rs](../../../crates/dvhub-optimizer/tests/ohm_planning_fixtures.rs), die beiden Tests in `ohm_thermal_suche.rs` und der Test in `ohm_nachzug_loesung.rs` liefen erfolgreich. Die branchinternen Daten enthalten 13 Planungs- und acht Ausgabeaufnahmen mit `n1699` im Namen.

Zusätzlich liefen die sonst ignorierten [acht externen Vergleiche](../../../crates/eos-ohmrakel/tests/parity.rs) im Test- und Release-Profil. Beide Male waren fünf grün und drei rot. Der untersuchte externe Datensatz unter `ohmrakel42/rust-release/fixtures` nennt `5ac39467`. [A-P09-48](../../abweichungen/P09.md) beschreibt bereits den neueren Stand `d461b80d`. Die [Modulbeschreibung](../../../crates/eos-ohmrakel/src/lib.rs) nennt noch die alte Version.

- Die 96 Szenarien wurden jeweils mit einem Thread und mit automatischer Threadwahl gerechnet. Die **Endurteile** stimmen zwischen den beiden Modi und beiden Profilen überein. 76 ergeben eine bitgleiche Suche, drei denselben Plan mit anderem Zielwert und 17 einen anderen Plan. Die [Ergebnisdatei](ergebnisse.json) nennt jedes Szenario. Das ist ein Vergleich zum älteren Stand. Für die Qualität der neuen Pläne fehlt hier eine aktuelle unabhängige Referenz.
- Auch bei bitgleicher Suche können Zwischenstufen abweichen. `noev` hat in Python elf Akkuspalten und in Rust zwölf. [objective.rs](../../../crates/eos-ohmrakel/src/objective.rs) Zeilen 211–212 ergänzt das Haltefenster. Das überlagert in `changed_search_results_change_the_verdict` die absichtlich manipulierte Planposition. Der andere Fehlertest erwartet in Zeile 125 einen inzwischen unpassenden Fehlertext für Wärmedaten.
- Der weitere externe Kerntest `large_comparison` akzeptiert 323 Aufgaben. 12.074 von 500.566 verglichenen Werten im Abschnitt Planläufe unterscheiden sich. Er bricht dort ab. Die große Referenzdatei ist ebenfalls aus `rust-release`. Dieses Ergebnis bleibt bis zum Vergleich mit dem passenden Stand offen.

**Maßnahme** · Die erwartete Python-Revision und Prüfsummen neben dem Test festhalten. Bei Versionskonflikt vor der Auswertung eine verständliche Meldung ausgeben. Die alten Fälle für die Migrationsprüfung behalten und insbesondere Reserve, Spitzenkappung und Endwert gegen die neue Referenz rechnen. Die Tests sollen Strukturänderungen getrennt von Planabweichungen melden.

## 9 · Prüfstand und Testlücken

Die [Vergleichsbank](../../../tools/parity/bank.sh) nutzt die im Projekt vorgegebene Node-Version **1.0.13 bei 84694cce**. Das frühere Review im separaten Node-Repo betraf 1.0.12. Die drei Stände sind bei der Zuordnung von Fehlern zu unterscheiden.

| Vergleich | Anfragen | Gleich | Innerhalb der Toleranz | Abweichend |
|---|---:|---:|---:|---:|
| Node gegen Rust | 322 | 254 | 38 | 30 |
| Node gegen Node mit derselben Revision | 322 | 278 | 41 | 3 |

Jeder Lauf mit 322 Anfragen umfasst 312 Einzelprüfungen und zehn Schritte der Schreibfolge mit Kontrollabfragen. Der Simulator hat auf jeder Seite **35 Modbus-Schreibversuche abgewiesen und protokolliert**. Funktion, Einheit, Register, Wert und Reihenfolge stimmen überein. Es wurde keine reale Anlage angesteuert.

Die 30 roten Vergleiche enthalten Wiederholungen und erwartete Unterschiede. Die [Feldliste](ergebnisse.json) führt jede Abweichung ohne Antwortinhalte auf.

- Beim Kontrolllauf schwanken Datenalter, Bytezahl, Victron-Heartbeat und die Anzahl der Logeinträge. Für die Tagesbilanz künftig dieselbe Testuhr und Messfolge auf beiden Seiten verwenden. Die 3 Abweichungen pauschal von 30 abzuziehen wäre falsch.
- Die Dauerlinie liefert für drei Viertelstunden 0,75 statt 3 Stunden. Das entspricht der [dokumentierten Korrektur](../../abweichungen/V-KARTEN.md). Das Maximum des evcc-Ladepunkts steigt in [fields.json](../../../crates/dvhub-config/data/fields.json) Zeile 1359 von 10 auf 64. Prozessart, Versionskennung und externe Fehlertexte hängen von Build und Testumgebung ab.
- Die binären Parquet-Dateien unterscheiden sich. Mit `@dsnp/parquetjs` dekodiert stimmen Schema und alle Zeilen in drei Abfragen überein. Geprüft wurden der Gesamtexport mit 2.880 Zeilen, die leere gefilterte Abfrage der Bank und ein Abschnitt mit 1.536 Zeilen. Beim letzten Abschnitt änderte sich nur die Reihenfolge innerhalb gleicher Zeitstempel.
- Offen bleiben unter anderem das fehlende verschachtelte `ctrl.batteryActuators` gegenüber `null` in Node, `systemWarnings` und `/api/spine/devices` mit 404 gegenüber 200. Die [vorhandenen Statusprüfungen](../../../crates/dvhub-api/tests/status_battery_actuators.rs) konzentrieren sich auf das Feld auf oberster Ebene. Vor einer Toleranzregel die genutzten Clientfelder und die erwartete Route festlegen.
- Der Standardlauf der Werkzeugtests scheitert lokal an zwei Container-Vorgaben. [in-builder.sh](../../../scripts/in-builder.sh) Zeile 17 wählt `m1`, [rust-serve.sh](../../../tools/pruefstand/rust-serve.sh) Zeile 29 erwartet `m0`. Hier war nur `m1` vorhanden. Mit `DVHUB_RS_BUILDER=dvhub-rs-builder:m1` bestehen alle vier Pfadprüfungen. Auch der [manuell auslösbare Workflow](../../../.github/workflows/ci.yml) baut noch `m0`. Eine gemeinsame Vorgabe und ein expliziter Schritt für den Node-Referenzstand würden die Reproduktion vereinfachen.
- Beim Aufräumen wirft `node tools/parity/stack.mjs pg-down` nach dem Entfernen der Testdatenbank einen `TypeError`. [stack.mjs](../../../tools/parity/stack.mjs) Zeile 348 ruft `.then()` auf dem Rückgabewert der synchronen Funktion `pgDown` aus Zeile 81 auf. Den Aufruf mit `await` innerhalb von `try/catch` behandeln. Die Anleitung unten ruft die exportierte Funktion direkt auf.
- Cargo warnt bei `dvhub-record` und `dvhub-config` vor dem gemeinsamen Beispieldateinamen `gen-schema`. Einen der beiden Namen ändern. Das Python-Skript `scripts/test-ui-einhaengen.py` erzeugt unter anderem in Zeile 35 Warnungen wegen nicht geschlossener Dateien. Kontextmanager verwenden.

### VRM und der Befund aus dem 1.0-Review

[vrm_forecast.rs](../../../crates/dvhub-forecast/src/vrm_forecast.rs) Zeilen 345–351 leitet die Abfragegrenzen aus der konfigurierten Anlagenzone ab. Der gespeicherte Schlüssel bleibt das UTC-Datum der lokalen Mitternacht. [Der bestehende Test](../../../crates/dvhub-forecast/tests/vektoren_vrm.rs) erwartet für den 8. Dezember in Berlin ausdrücklich den 7. Dezember. [A-P13-32](../../abweichungen/P13.md) begründet dies mit der Bestandsdatenbank. Ich werte den Schlüssel allein deshalb nicht als neuen Produktfehler. Für Anlagen außerhalb Berlins bleibt ein Test offen. Tagessummen und SQL verwenden in Zeilen 281–284 und 432–441 weiterhin fest Berlin. Bei der Abnahme eine zweite Zone mit abweichender Ortsmitternacht prüfen.

## 10 · Umfang und Wiederholung

Die Prüfung lief in einer isolierten Kopie des Commits auf Linux/ARM64 im vorgesehenen Docker-Builder mit Rust und Cargo 1.99.1, Node 22.23.5 sowie separaten PostgreSQL-17-/TimescaleDB-Testdatenbanken. Die CI-Stufen wurden einzeln ausgeführt. Die ergänzenden Testdateien liegen bewusst außerhalb der automatisch erkannten Rust-Tests.

| Prüfung | Ergebnis |
|---|---|
| Nativer Workspace einschließlich EOS | 2.988 bestanden, 0 fehlgeschlagen, 23 ignoriert. Cargo-Exitcode 0 und die Prüfung auf bekannte Fehler sind grün. |
| Zusätzliche Rust-Grenzfälle | 17 ausgeführt, vier Kontrollen grün, 13 verletzte Erwartungen. Mehrere betreffen dieselbe Ursache. |
| Struktur und Wartung | 275 Routen und 54 Statusbereiche auf Schema und Zuordnung geprüft. Abhängigkeitsregeln, Schreibzugriffsregel, Format und Clippy im Projektumfang grün. |
| Abhängigkeiten | `cargo deny` und `cargo audit --deny warnings` mit den Repo-Ausnahmen grün. Prüfung auf eingecheckte Zugangsdaten grün, Paketliste mit 402 Einträgen erzeugt. |
| UI und Werkzeuge | Sechs Python-UI-Tests, 31 JavaScript-Prüfungen, zehn Python-Vergleichstests, 21 Prüfstandstests und 189 Replay-Prüfungen bestanden. |
| Zusätzliche Datenbanktests | Sieben Historienläufe und ein Test der Abregelungsablage bestanden. Synthetische Daten, teils leere PV-Reihen und unzureichende Messdaten für Wirkungsgradkurven. Kein Vergleich mit einer Kundenanlage. |
| Mobile Link | Lokaler Node-Relay, Rust-Box und Clients in Rust und Node einschließlich Kopplung, Status und Briefkasten bestanden. |
| ARMv7 unter QEMU | 57 Tests aus acht Programmen zu Preis, Tarif und Historie bestanden. Die dort ignorierte Jahresmessung lief separat nativ. |
| Cross-Checks und Release | Drei statische musl-Builds bestanden. DVhub belegt 27.947.208 Byte auf AArch64, 28.651.152 auf ARMv7 und 32.386.784 auf x86_64. Alle liegen unter 32 MiB. Zig meldet beim Linken eine Warnung zum C-Funktionsprototyp in musl. |
| Lastmessung | Bestanden auf AArch64. Normalbetrieb mit 20 Takten und maximal 9.796 KiB RSS. Stresslauf mit 8.184 Takten und 10.288 KiB Spitzenwert. In beiden Läufen traten keine Poll-Fehler auf. |

Von den 23 ignorierten Prüfungen liefen 19 zusätzlich. 15 bestanden, vier scheiterten mit den älteren OHMRAKEL-Daten. Die beiden Profile derselben Prüfung zählen dabei einmal. Die externen OHMRAKEL-Tests, die Datenbanktests, die Jahresmessung und der Relay-Test stammen aus den regulär ignorierten Prüfungen. Die drei optionalen Reserve-Übersichten bzw. Laufzeitmessungen wurden ausgelassen. Ein weiterer Test ist als Kindprozess des übergeordneten Tests vorgesehen.

**Nicht abgedeckt** · Vollständiger QEMU-Lauf aller Testprogramme, echte Wechselrichter, öffentliche Relays, produktive Preis- und Wetterdienste, tatsächliche Anlagenhistorie, komplette Browserbedienung sowie Installation, Update und Rollback auf Zielhardware. Für die nächste Freigabe zuerst die P1-Nachweise automatisieren und anschließend eine repräsentative Historie sowie Update und Wiederanlauf am Testgerät prüfen.

### Native Tests und zusätzliche Rust-Proben

Aus dem Stamm einer separaten Kopie von `77abf1c2` im für den Builder freigegebenen Verzeichnis ausführen. Die regulären Tests zuerst starten. Nach dem Kopieren der Probe erwartet Cargo auf dem geprüften Stand 13 rote Zusatztests und Exitcode 101.

```sh
export DVHUB_RS_BUILDER=dvhub-rs-builder:m1
scripts/in-builder.sh cargo test --locked --workspace --no-fail-fast -- -q
test ! -e crates/dvhub/tests/review_11.rs && cp docs/reviews/2026-12-16-rust-1.1/review_11.rs crates/dvhub/tests/review_11.rs
scripts/in-builder.sh cargo test --locked -p dvhub --test review_11 -- --nocapture --test-threads=1
```

### HTTP-Probe auf dem lokalen Prüfstand

Die im Repo vorgesehene Node-Referenz mit installierten Abhängigkeiten, Docker und freie P20-Ports werden benötigt. In einer eigenen Testkopie ohne laufende P20-Instanzen starten. Der Test greift nur lesend auf beide API-Instanzen zu und endet auf diesem Stand mit Status 1.

```sh
export NODE_REF_DIR="$HOME/.worktrees/node-84694cce/dvhub"
export DVHUB_RS_BUILDER=dvhub-rs-builder:m1
export PARITY_RUN_DIR="$PWD/target/review-p20"
export PARITY_PG_CONTAINER="review-p20-$$"
export PARITY_PG_SOCK_VOL="review-p20-sock-$$"
scripts/in-builder.sh cargo build --locked -p dvhub -p dvhub-sim
(
  set -e
  node tools/parity/stack.mjs seed
  cleanup_review_stack() {
    node tools/parity/stack.mjs down
    node --input-type=module -e 'import {pgDown} from "./tools/parity/stack.mjs"; pgDown()'
  }
  trap cleanup_review_stack EXIT
  node tools/parity/stack.mjs up --b rust --settle-s 10 >/dev/null
  node docs/reviews/2026-12-16-rust-1.1/rohwerte.mjs
)
```

Für die Variante mit 1.537 Zeilen wurde vor dem Lesevergleich in den beiden temporären Datenbanken `parity_a` und `parity_b` je eine zusätzliche Reihe `review_extra` mit 42 W zum Zeitpunkt `2026-12-01T23:45:00Z` eingefügt. Der Grundfehler ist bereits mit dem unveränderten Seed sichtbar.

### Externe OHMRAKEL-Aufnahmen

Diese Befehle setzen den lokal vorliegenden, älteren Referenzdatensatz voraus. Seine Dateien werden schreibgeschützt eingehängt.

```sh
OHM="$HOME/Projects/eos-bench/ohmrakel42/rust-release"
DVHUB_RS_DOCKER_ARGS="-v $OHM/fixtures:/fixtures:ro" \
  scripts/in-builder.sh cargo test --release --locked -p eos-ohmrakel --test parity -- --ignored
DVHUB_RS_DOCKER_ARGS="-v $OHM/raw/kern/gross.json:/gross.json:ro -e KERN_SOLL=/gross.json" \
  scripts/in-builder.sh cargo test --locked -p eos-ohmrakel --lib large_comparison -- --ignored --nocapture
```

Die [maschinell auswertbaren Ergebnisse](ergebnisse.json) enthalten unter `ci-test` den Workspace, unter `arm` die QEMU-Auswahl, unter `act` und `history2` die zusätzlichen Datenbankprüfungen, unter `ohm`, `ohmrel` und `gross` die alten Vergleichsdaten sowie unter `probes2` die [17 Rust-Proben](review_11.rs).
