# DVhub 1.1.0-rc.1 · Lokale Prüfung vom 17. Dezember 2026

Der Kandidat liegt auf `release/1.1.0-rc.1` im Worktree `~/.worktrees/rs-rc1`. Geprüfter Commit ist `f0e49a0621b26c65573d9ac6cbe82fd9225e6099`. Der Branch geht direkt vom öffentlichen `origin/main` bei `4721101a` aus. Die private Rust-Vorlage auf `dev/1.1` hat den Stand `ce0fdab2`. Die gemeinsamen Node-Dateien und EEBUS stammen aus dem festgelegten Referenzstand `84694cce`. Beide lokalen Hauptzweige blieben unverändert. Kein Push, kein Tag und keine Veröffentlichung.

## Entscheidung

Der RC ist für kontrollierte Tests vorgesehen. Vor einer stabilen Veröffentlichung stehen die Erprobung auf den Zielgeräten, ein Dauerlauf sowie die endgültige Signierung und Verteilungsprüfung aus. Die lokale Prüfung ersetzt keinen Lauf auf den GitHub-Runnern.

## Was ein späterer Merge ändert

- Rust liegt unter `rust/`. Das bisherige Node-Layout bleibt für 1.0.x und den Rückweg verfügbar. Der Import enthält keine private Git-Historie, keine internen Planungen und keine Review-Rohdaten. Der öffentliche Prüfmodus des Secret-Scans lief auf dem gesamten Kandidaten.
- Der bisherige Node-Containerbau reagiert auf stabile Tags der Reihe 1.0.x. Sein bisheriger automatischer dev-Versand von main entfällt. Der manuelle Ablauf ist an den Wartungszweig `v1.0-dev` und die Node-CI gebunden. Beim Abgleich am 17. Dezember war dieser Zweig auf dem Server nicht vorhanden. Für weitere Node-Vorabimages müsste er angelegt oder ein anderer Wartungszweig gewählt werden.
- Die neue Rust-CI läuft für Pull Requests und Branches. Bei manueller Auslösung und 1.1-Tags baut sie zusätzlich lokal im Runner für AMD64 und ARM64. Sie besitzt keine Veröffentlichungsschritte. Die drei geänderten Workflows bestanden actionlint 1.7.7 ohne die optionalen externen ShellCheck- und Pyflakes-Prüfungen. Auch die 24 bestehenden Node-Tests zu Workflows, Images und Versionsvorgaben bestanden.
- Ein späterer Abgleich muss vom dann aktuellen Stand von `origin/main` ausgehen. Nach einer Änderung des Commit-Hashes die Pakete neu bauen und prüfen.

## Zuordnung der Läufe

Alle Lieferdateien wurden auf `f0e49a06` neu gebaut und geprüft. Die lokale Rust-CI mit `scripts/ci.sh schnell` begann auf `5b3ebec2`. Danach änderte sich ausschließlich `rust/docker/energylink/build.sh`. Ein Linux-Nutzer konnte beim zweiten Bau die vom Container angelegten Verzeichnisse nicht löschen. Jetzt legt der aufrufende Nutzer sie vor dem Containerstart an. Die Gegenprobe reproduzierte den Berechtigungsfehler. Mit der Änderung gelangen drei Durchläufe. Der Programmcode, alle Rust-Tests und die Workflows sind gegenüber `5b3ebec2` unverändert.

Der erste Lauf auf `cc7daacb` zeigte ein Zeitproblem im MQTT-Test unter hoher Last. Der Test wartet jetzt auf Bestätigungen des Brokers. Auch der TLS-Test orientiert sich an Ereignissen. Die zehn betroffenen Fälle liefen nativ und unter QEMU erneut. Der Warteschlangentest bestand zusätzlich 36 Wiederholungen. Die Referenzvergleiche, die Zusatzläufe mit Datenbank und die erste Lastmessung liefen vor dieser reinen Teständerung.

## Ergebnisse

| Bereich | Befund |
|---|---|
| Rust | 3.035 Tests bestanden, kein Fehler, 23 im Standardlauf übersprungen. 471 Testprogramme mit ausgeführten Tests. Von den 23 wurden 20 zusätzlich aufgerufen, darunter zwei reine Messungen. Zwei Ausgaben zur manuellen Auswertung und ein vom übergeordneten Test gestarteter Hilfsprozess zählen nicht als eigenständige Nachweise. |
| Zusatzprüfungen | Abregelung mit PostgreSQL, Node-Relay mit Rust-Box und Node-Client, sieben Historienläufe mit 96.384 synthetischen Messwerten. Diese Läufe bestätigen die Ausführung mit der Testdatenbank. Sie belegen keine vollständige Übereinstimmung mit einem Produktionsbestand. |
| Planung | Der große OHMRAKEL-Kernvergleich und acht zusätzliche Referenztests gegen den Stand d461b80d bestanden. Die weiche Reserve aus EOS-PR 1689 wurde nativ mit Tagesprofilen geprüft. OHMRAKEL wechselt bei einem Fehler nicht selbsttätig auf GENETIC. Der Altcode bleibt für die ausdrückliche Auswahl und Vergleiche erhalten. Der Tarifcache durchlief dreimal 35.040 Viertelstunden mit identischer Preissumme. |
| ARMv7 | 2.838 bestandene Fälle aus 463 Programmen unter QEMU nach den unten aufgeführten Wiederholungen. 14 ignoriert, neun Tagesfälle der weichen Reserve nur nativ geprüft. |
| Lieferkette | Format, Clippy, Architekturregeln, Cross-Checks für drei Ziele, cargo deny, cargo audit und der öffentliche Secret-Scan bestanden. Die Abhängigkeitsliste umfasst 402 Pakete. Hinzu kamen die Tests der Oberfläche, 8 Python-Tests zur Einbindung, 10 zum Schattenvergleich, 21 Node-Werkzeugtests, 189 Replay-Prüfungen und 4 Pfadprüfungen. |
| Linux-Programme | Statische Builds mit musl. ARM64 28.003.304 Byte, AMD64 32.443.328 Byte und ARMv7 28.712.352 Byte. Alle liegen unter 32 MiB. Zig meldet beim Linken einen veralteten C-Prototyp in musl. |
| Last | Das Speicherbudget wurde eingehalten. 10.416 KiB RSS im Normallauf, 10.864 KiB Spitze unter Stress. Die separate fünfminütige Simulation erreichte 161.922 Zyklen bei null Fehlern und funktionierendem Zähler. Ein zweiter Lauf über zehn Minuten erreichte 15.995 Zyklen ohne Fehler und ohne blockierte Schreibversuche. |
| Container auf ARM64 | 31 Grundprüfungen, 26 Prüfungen des Rückwegs mit 486.470 Messwerten und 19 Compose-Prüfungen mit 55.700 Messwerten bestanden. Der Ablauf wechselte von 1.0.13 zu Rust und wieder zurück und erneut zu Rust. |
| Zusätzliche Containerfälle | 35 Sonderfälle, 9 Prüfungen beim Austausch unter Last und 14 Prüfungen zu Fehlerbehandlung und Wiederanlauf bestanden. |
| Native Installation | Der Wechsel von der Node-Referenz `1.0.13-dev.20261207095231.84694cce` ohne EEBUS auf den RC und zurück einschließlich Neuinstallation bestand alle 13 Prüfungen unter systemd. Der zweite Test in einem frischen, isolierten Debian-System bestand 93 Prüfungen. Darunter waren ungültige Signaturen, ein simuliertes Update auf RC 2 und die automatische Rückkehr bei einem nicht startfähigen RC 3 sowie ein Abbruch vor Bestätigung des Starts. |
| Debian | 25 Paketprüfungen bestanden. Das lokale APT-Archiv verifizierte mit dem Testschlüssel. APT lud beide Pakete bytegleich aus dev. Der Stable-Bau und das Stable-Verzeichnis verweigerten den RC. Auf ARM64 liefen Installation, Neustart, Entfernen und Neuinstallation mit systemd, gleichbleibender Geräte-ID und funktionierender Datenbank. |
| evcc | Mit dem per SHA-256 geprüften evcc 0.317.2 lief das synthetische Fahrzeug in beiden ARM64-Containern und im entpackten Debian-Dateisystem als Dienstnutzer. Alle drei meldeten 67 % und 64 kWh. Die isolierte Umgebung hat keine Multicast-Schnittstelle für Zeroconf. Ein physisches Auto, Cloud-Login und eine reale Wallbox wurden nicht geprüft. |

## Wiederholungen und Einschränkungen

Die Cross-Builds, die ARMv7-Läufe und die Speicherprüfung wurden einzeln ausgeführt. Die Testzahlen zählen erneute Läufe nur einmal. Unter QEMU fehlte im ersten Durchlauf von zehn Testprogrammen die Verbindung zur Testdatenbank. Alle betroffenen Fälle wurden mit isolierter TimescaleDB erfolgreich nachgeholt. Die beiden MQTT-Testprogramme wurden vollständig ersetzt und erneut geprüft. Bei den langen Simulationen lief jede der zwölf unveränderten Prüfungen von `schreibrate` in einem eigenen QEMU-Prozess mit optimiertem Build. Alle 25 Läufe mit jeweils vier simulierten Stunden erfüllten ihre Grenzen. Die sieben Planungsvergleiche einschließlich Wärme liefen gemeinsam mit aktivierten Debug-Prüfungen im optimierten Build durch. Die redundanten längeren Prozesse wurden nach dem jeweils vollständigen Ergebnis beendet.

### Bestehendes Node-System 1.0.13

Auf dem Mac mit Node 22 bestanden im Git-Klon 10.835 Tests des Hauptlaufs. 62 wurden übersprungen, einer scheiterte am belegten Port 8787. Der Server in `dvhub/services/mobile-link/relay-server.js` setzt bei `RELAY_PORT=0` den Standardport ein. Der Test erwartet die Zuweisung eines freien Ports. Der laufende Dienst blieb unangetastet. Alle 56 Tests der beiden Dateien für Mobile Link und die npm-Installationsregeln bestanden anschließend in einem isolierten Node-22-Container. Ein erster Versuch aus einem reinen Dateiexport hatte keinen eigenen Git-Index. Die Prüfung der versionierten Shell-Skripte bestand im echten Klon.

Die 84 SQLite-Tests bestanden. Nach dem Abbruch von npm test liefen die folgenden Schritte der Testkette separat. Die Prüfungen der Oberfläche, der API und der sudo-Regeln sowie 153 weitere Tests bestanden. Im zusätzlichen Durchlauf im abgeschotteten Debian-Container scheiterten 27 Fälle, die im macOS-Lauf bestanden. Vier betrafen die Containererkennung beim Zeitabgleich, 22 die Git-Eigentümerprüfung in den EOS-Testverzeichnissen und einer die fehlende Netzwerkroute im Timeout-Test. Somit liegt kein durchgehend grüner Node-Komplettlauf in einer einzigen Umgebung vor. Vor einem Merge die reguläre Node-CI mit PostgreSQL und den Browser-Tests auf dem Zielrunner prüfen. Für künftige lokale Tests sollte der Relay-Test einen freien Port zuverlässig anfordern können.

Beim ersten Probelauf fehlte dem Test für die frische Installation das lokale Basisimage. Im ersten evcc-Durchlauf auf `5b3ebec2` fehlte dem isolierten Debian-Dateisystem das aufrufende Testskript. Beides betraf den lokalen Testaufbau. Die vollständigen Wiederholungen verwenden die korrigierte Umgebung.

### Formatierung beim Import

`git diff --check origin/main HEAD` beanstandet Leerzeichen am Zeilenende und leere Abschlusszeilen in 43 übernommenen Dateien. Betroffen sind unter anderem Fremdcode, Testdaten, Lizenztexte, eine SQL-Datei und zwei Aufnahmeskripte. Die Dateien blieben beim Import unverändert. Der letzte Commit besteht die Einzelprüfung.

## Artefakte und Grenzen

Die Pakete liegen im öffentlichen Worktree unter `rust/bench-out/rc1/f0e49a0621b26c65573d9ac6cbe82fd9225e6099/` außerhalb der Versionsverwaltung. Dort stehen die Prüfsummen, lokalen Image-IDs und Hinweise zu den Testschlüsseln. Die Laufprotokolle liegen unter `~/.worktrees/rs-00/target/release-rc1/`. Die abschließenden Paketprüfungen liegen im Unterverzeichnis `rebuild/`, die Rust-CI-Protokolle im Release-Worktree unter `rust/target/`. Diese Rohprotokolle bleiben lokal.

Die drei nativ installierbaren Archive enthalten jeweils 156 geprüfte Manifesteinträge. Die Prüfschlüssel im Archiv entsprechen dem Node-Pin. Alle 156 Dateieinträge je Architektur stimmen auch mit den Paketen vor der Linux-Baukorrektur überein. Nur die separaten Kopien für den isolierten Update-Test erhielten eigene Vertrauensanker. Die Programme DVhub und EEBUS stimmen pro Architektur zwischen Archiv, Kombi- und App-Image sowie bei ARM64 und AMD64 auch dem Debian-Paket überein. Alle sechs Images tragen den geprüften Commit. Die ARMv7-Bauumgebung benötigte QEMU als temporären Mount für die Docker-Bauschritte. Die Installationstests liefen auf ARM64. Für AMD64 und ARMv7 fehlt der vollständige Betrieb auf der jeweiligen Zielhardware.

Vor einer stabilen Freigabe die Gerätesteuerung mit realen Grenzen und Not-Halt, evcc und EEBUS sowie Backup und Rückweg auf einer freigegebenen Anlage prüfen. Dafür nur eine schreibende Instanz betreiben. Die kurzen Simulatorläufe reichen für eine Langzeitaussage nicht aus. Die hier erzeugten Testsignaturen und die lokale APT-Quelle sind ausschließlich zur Prüfung bestimmt.
