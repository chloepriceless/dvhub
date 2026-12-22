# DVhub 1.1 · Zweite Nachprüfung vom 16. Dezember 2026

Geprüft wurde der lokale Arbeitsstand auf `dev/1.1` ab `77abf1c2` mit der Oberfläche des Node-Stands `84694cce`. Der [Erstbericht](README.md) bleibt als Vergleich erhalten.

## Nachtrag vom 17. Dezember 2026 · OHMRAKEL42

**Der Standardplaner OHMRAKEL42 braucht keinen automatischen Wechsel zu GENETIC.** Der [Planerdienst](../../../crates/dvhub-optimizer/src/eos_service.rs) wählt GENETIC ausschließlich bei `optimizer.eosProxy.mode = "local-native"`. Ohne explizite Wahl und mit `local` läuft OHMRAKEL42. Fehlt ein gültiger EOS-Plan, kann die [kleine Börsenautomatik](../../../crates/dvhub-iface/src/market_automation_builder.rs) übernehmen. Mit `optimizer.eosFallbackSma = false` bleibt diese Ersatzfunktion aus.

Zwei neue [Regressionstests](../../../crates/dvhub/tests/review_11.rs) prüfen drei simulierte Erststarts über den Optimiererdienst bis zur Übergabe an den Zeitplaner. Eingaben waren 96 Viertelstundenpreise, 10 kWh Speicher bei 50 % Ladestand und 70 W Ruhebedarf. Der Prognosedienst lieferte ausschließlich Preise. Bei `gridStorageOnly = true` enthielt der Plan 0 Wh PV und 17,5 Wh Verbrauch je Viertelstunde. Das günstige Fenster kostete −10 ct/kWh, alle übrigen Zeiten 30 ct/kWh.

| Preisfenster in Berlin | Netzladen freigegeben | Ergebnis |
|---|---|---|
| 15–16 Uhr | Ja | Vier Ladesollwerte ausschließlich im Preisfenster |
| 18–19 Uhr | Ja | Alle vier Ladesollwerte wandern ins neue Preisfenster |
| 15–16 Uhr | Nein | Keine Netzladung im Plan und keine Laderegel |

Jeder Ladesollwert betrug 5.070 W am Netzanschluss, davon 5.000 W für den Speicher. Es gab keine Einspeisung zu negativen Preisen. Alle drei Pläne wurden von OHMRAKEL42 freigegeben. GENETIC führte keinen Lauf aus.

Der [Fehlertest](../../../crates/dvhub-optimizer/tests/eos_dienst.rs) provozierte eine nicht unterstützte Konfiguration. Der Dienst meldete HTTP 501 und wartete ohne neue EOS-Regeln. GENETIC blieb unkonfiguriert und unbenutzt. Nach Behebung der Ursache rechnete OHMRAKEL42 wieder. Auch die gemeinsame Planung zweier Autos bestand. Die Einschränkung auf ein Auto betrifft ausschließlich den optionalen GENETIC-Modus.

**Prüfumfang** · 82 ausgewählte native Tests bestanden, einschließlich 29 Review-Tests. Der erste Lauf des Datenbanktests scheiterte an der fehlenden Testdatenbank. Die Wiederholung mit isolierter TimescaleDB bestand vollständig. Auch Rustfmt und Clippy für den ergänzten Test bestanden. Die folgenden Prüfsummen und Gesamtergebnisse vom 16. Dezember beziehen sich auf den vorherigen Stand. Der Nachtrag ändert ausschließlich Tests und Dokumentation.

```sh
scripts/in-builder.sh cargo test --locked --workspace --test review_11 --test eos_dienst --test zeitzonen_eos --test mehrere_autos --test mehrere_autos_abwesend --test builder_vectors
```

## Behobene Fehler

| Priorität | Bereich | Verhalten und Nachweis |
|---|---|---|
| Hoch | Gerätewechsel | Schlüsseldateien werden vorab im jeweiligen Zielverzeichnis vorbereitet. Scheitert ein Austausch oder das anschließende Speichern, werden bestehende Dateien zurückgesetzt und neu angelegte entfernt. Erst danach wird bei Erfolg die Konfiguration veröffentlicht. [Importtest](../../../crates/dvhub-api/tests/config_routes.rs) mit blockierter Schlüsseldatei, blockiertem Konfigurationsschreiben und erfolgreichem Wiederholungsversuch. |
| Hoch | Monatswechsel | Der Monatsstand speichert die zuletzt geprüfte Negativpreisstunde. Die Historie berechnet alte Monatsstände für stundenbasierte Regeln neu. [Januar/Februar mit Lücke](../../../crates/dvhub-history/tests/zeitzonen_historie.rs) prüft, dass getrennte Folgen getrennt bleiben. |
| Hoch | Mehrtägiger Zählerausfall | Freitag 23.30 Uhr bis Montag 00.15 Uhr ergibt 1.800 fehlende Sekunden am Freitag und 900 am Montag. Die vollständig fehlenden Tage meldet `energy_days_missing` mit zusammen 47 bzw. 49 Stunden an den Zeitumstellungen. Keine fiktive Energiemenge. |
| Mittel | EPEX | Teilantworten derselben Quelle, Zone, Auflösung und desselben Tages ergänzen sich. Für doppelte Zeitstempel gewinnt der neue Wert. Auch die Ersatzquelle bei LUOX darf einzelne fehlende Werte nachliefern. Ein bereits vollständiger Tag bleibt bei einer Teilantwort erhalten. |
| Mittel | Preisgrafik | Die API liefert für jede Zelle zusätzlich `hasData`. Die Grafik lässt unbelegte Zellen aus und färbt anhand von Minimum und Maximum. Ein leerer Zeitraum, echte Nullen und ausschließlich negative Preise sind unterscheidbar. [Datenbankvergleich](../../../crates/dvhub-history/tests/viz_db_vergleich.rs) und [UI-Tests](../../../scripts/test-ui-kosten.js). |
| Mittel | Tagesbilanz | Ein Hinweis nennt fehlende Messzeit und unbewertete Wh für Bezug und Einspeisung. Bei vollständigen Daten verschwindet er. Die Anwendung liefert weiterhin die berechneten Teilbeträge. |
| Mittel | GENETIC | Der [Speicher](../../../crates/eos-genetic/src/facade/store.rs) hält je Messreihe bis zu 2.000 Zeitpunkte innerhalb von zwei Tagen ab dem neuesten Wert. Die beiden Prognoseformate akzeptieren endliche Zahlen in Textform. Ein benutzerdefinierter Zykluszähler wird angeboten und an den Planer durchgereicht. Der [Integrationstest](../../../crates/dvhub-optimizer/tests/genetic_engine_eingaben.rs) prüft die Auswertung zum Planungszeitpunkt mit einem späteren Messwert und einer Korrektur. |

Die [übergreifenden Regressionstests](../../../crates/dvhub/tests/review_11.rs) enthalten die Fälle zum Zählerausfall, zum Nachladen der Preise und zum Erststart des Speichers.

## Zusatzprüfungen und Grenzen

- **Speicher ohne PV** · Der Test startet mit leerem Messverlauf, 96 simulierten Marktpreisen, 10 kWh Speicher und 70 W Ruhebedarf. Mit `optimizer.gridStorageOnly=true` erhält GENETIC eine Nullreihe für PV, den Ruhebedarf und positive wie negative Preise. Der erzeugte Plan enthält Batterieanweisungen. Im normalen PV-Modus meldet die Brücke bei fehlenden PV-Daten einen Importfehler. Eine fehlende Prognose wird dort nicht als tatsächliche Nullproduktion ausgegeben.
- **MQTT** · [Eingebetteter Broker](../../../crates/dvhub-read/tests/mqtt_broker.rs) mit TCP über Loopback und simuliertem GX. Ein frischer Wert von −40 W kommt an. Vor der Antwort sowie bei einem veralteten Messwert wird kein frischer Wert bestätigt. Externer Broker und physisches GX sind offen.
- **Mehrere Autos** · GENETIC plant weiterhin nur das erste konfigurierte Fahrzeug. Der [Ladepunkttest](../../../crates/dvhub-ev/tests/autos_befehle.rs) prüft die Zuordnungen 1/2, 2/1 und 3/2 bei drei angeschlossenen Autos. Nur der erste konfigurierte Ladepunkt erhält den Ladebefehl. Die unabhängige Planung mehrerer Autos bleibt eine Funktionsgrenze von GENETIC.
- **Installation und Rückweg** · Isolierter EnergyLink-Container ohne Netzwerk auf AArch64 mit dem gebauten Programm, der eingehängten Oberfläche und vorhandenem Basisimage. [Grundprüfung](../../../docker/energylink/test/grund.sh) und [Versionswechsel](../../../docker/energylink/test/rueckweg.sh) liefen mit eigenen Testvolumes. Erststart, Datenbankausfall, Prozessabbruch, geordneter Stopp und harter Containerabbruch wurden geprüft. Beim Wechsel 1.0.13 → 1.1 → 1.0.13 → 1.1 blieben die Testmesswerte, Geräte-ID und die gespeicherten Einstellungen erhalten.
- **Offen auf Hardware** · Eine native Installation und Rückkehr auf der Zielbox, reale Wallboxen, ein längerer Betrieb über mehrere Tage und der Neustart nach physischer Stromunterbrechung wurden nicht geprüft. Die Rücknahme beim Geräteimport deckt gemeldete Schreibfehler ab. Einen Stromausfall genau zwischen dem Austausch einzelner Dateien und dem Speichern der Konfiguration simuliert der Importtest nicht.

## Messergebnisse

Die [Messwerte und Prüfsummen](restpunkte.json) zählen jedes Testprogramm nur einmal. Für ein erneut geprüftes Programm zählt der letzte erfolgreiche Lauf. Nach der letzten Korrektur an der Ersatzquelle wurden die betroffenen Programme, alle drei Release-Builds, die Containerprüfungen und der Budgettest wiederholt.

- **Nativ** · 3.024 Tests in 481 Programmen bestanden, 23 vom Projekt als ignoriert markiert. Die neun langen Tagesläufe zur weichen Reserve liefen separat nativ. Alle 27 übergreifenden Regressionstests, die Formatprüfung und Clippy mit Warnungen als Fehler bestanden.
- **ARMv7 unter QEMU** · 2.830 Tests in 463 Programmen bestanden. 14 sind als ignoriert markiert. Die neun langen Tagesläufe laufen gemäß lokaler CI nur nativ. Der erste ARM-Durchlauf enthielt einen Grafiktest mit einer vor der API-Änderung gebauten Bibliothek. Der neu gebaute Datenbankvergleich bestand. Zwei Programme erreichten im ersten Lauf das gesetzte Zeitlimit von 600 Sekunden. Im optimierten Nachlauf bestanden alle sieben Wärmeplanungsprüfungen in 726 Sekunden und alle zwölf Prüfungen der Schreibfrequenz in 1.669 Sekunden. Die Laufzeiten unter Emulation sind kein Leistungsmaß für ein reales Gerät.

| Prüfstand | Ergebnis |
|---|---|
| EnergyLink | 31 Grundprüfungen und 26 Prüfungen des Versionswechsels bestanden. 486.470 Testmesswerte in der Ausgangsdatenbank. |
| Debian-Paket | Alle 25 [Paketprüfungen](../../../packaging/test/deb.sh) bestanden, auch im zweiten Lauf mit dem Dateibaum des getesteten EnergyLink-Images. Die Prüfsumme des installierten Programms, `dvhub version` im Paket und die neue UI-Datei wurden zusätzlich geprüft. Echtes `apt` und `dpkg`, simulierte Docker- und systemd-Abfragen. Die Versionsnummern der Pakettests sind Testdaten. |
| Oberfläche | 8 Tests der Einbindung einschließlich einer Kopie des festgelegten Node-Stands. Alle vier JavaScript-Testskripte bestanden. Die eingebundenen Funktionen wurden zusätzlich mit vier Dashboard-Zuständen und vier Preisreihen mit einem Chart-Testdouble ausgeführt. |
| Cross-Builds | Statisch gelinkte musl-Programme für ARMv7, AArch64 und x86_64. Die Größen der drei DVhub-Programme betragen 28.698.736, 27.985.328 und 32.432.320 Byte. Alle liegen unter 32 MiB. Zig meldete eine Warnung zum C-Prototyp in musl. |
| Lasttest | Der [Budgettest](../../../scripts/budget-gate.sh) bestand auf AArch64 mit 9.852 KiB maximal gemessenem RSS im Normallauf und 10.340 KiB Spitzenwert unter Last. Beide Läufe ohne Abfragefehler. Ein zusätzlicher 300-Sekunden-Lauf vor der letzten Änderung an der LUOX-Ersatzquelle ergab 158.878 Zyklen, null Abfragefehler und maximal 10.436 KiB gemessenen RSS. |

### Reproduktion

Die lokale [CI](../../../scripts/ci.sh) enthält die regulären Prüfschritte. Für die Wiederholung der neuen Fälle im Linux-Builder genügen die folgenden Befehle im Rust-Repository. `NODE_PUBLIC` kann auf den Ordner `dvhub/public` der Referenz gesetzt werden.

```sh
scripts/in-builder.sh cargo test --locked --workspace --test review_11 --test config_routes --test zeitzonen_historie --test viz_db_vergleich --test mqtt_broker --test autos_befehle --test genetic_engine_eingaben
scripts/in-builder.sh cargo test --locked -p eos-genetic --lib
python3 -I scripts/test-ui-einhaengen.py
node scripts/test-ui-kosten.js
```
