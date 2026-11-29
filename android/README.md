# DVhub für Android

Native App (Kotlin, Jetpack Compose, Material 3) mit dem Umfang der iPhone-App in [`../ios`](../ios/README.md).
Anlagendaten laufen Ende zu Ende verschlüsselt, im Heimnetz direkt zur Box und unterwegs über das Relay. Das
Protokoll steht in [`../docs/HANDY-APP-PROTOKOLL.md`](../docs/HANDY-APP-PROTOKOLL.md), Referenz ist der Node-Code.

**Stand 29.11.2026:** Verbindungsbibliothek fertig und getestet, Rest im Bau. Status je Bereich:
✔ fertig und getestet · ◐ im Bau · ○ geplant.

## Aufbau

| Modul | Inhalt | Android-Abhängigkeit | Status |
|---|---|---|---|
| `:link` | Protokoll, Verschlüsselung, QR-Code, Kopplung, Verbindung, Briefkasten, Einzelabruf | keine | ✔ |
| `:plant` | Auswertung (Leitstand, Historie, Markt, Steuerung, E-Auto) und Beispielanlage der Demo | keine | ◐ |
| `:shared` | Android Keystore, Zugangsdaten, Einstellungen, letzter Stand; für App und Widgets | ja | ○ |
| `:widgets` | Startbildschirm-Widgets | ja | ○ |
| `:app` | Oberfläche, Kurzbefehle, Schnelleinstellungs-Kachel, Hintergrundabruf | ja | ○ |

Ob hinter einer Ansicht eine Anlage oder die Demo steckt, entscheidet sich wie auf iOS nur dort, wo die Verbindung
entsteht (`PlantConnection`). In den Ansichten gibt es keine Demo-Zweige.

**Texte:** Ausgangssprache ist Deutsch. `tr("Text %@", wert)` nutzt den deutschen Wortlaut als Schlüssel, wie die
String-Kataloge der iPhone-App. Eine Übersetzung lässt sich so später aus diesen Katalogen übernehmen. Was Android
selbst anzeigt (App-Name, Widget- und Kurzbefehl-Namen), steht in `strings.xml`.

## Umfang: iPhone und Android

| iPhone | Android | Abweichung | Status |
|---|---|---|---|
| Koppeln per Kamera, Link `dvhub://` oder Text, Vergleichscode, Freigabe in DVhub | gleich; CameraX mit ZXing | Kein Google-Dienst nötig, läuft auch ohne Play-Dienste. Ein Link koppelt wie auf iOS erst nach Bestätigung. | ◐ |
| Heimnetz zuerst (2,5 s), dann Relay (8 s), alle 30 s Wechsel zurück, Abstand 1 … 30 s | gleich | Zusätzlich WebSocket-Ping alle 20 s: erkennt tote Verbindungen | Bibliothek ✔, App ○ |
| Ende-zu-Ende-Verschlüsselung, Ticket, Briefkasten | gleich, bitgenau | – | ✔ |
| Geräteschlüssel in der Secure Enclave | Android Keystore, StrongBox wenn vorhanden | siehe Sicherheitsmodell | ○ |
| Bestätigung mit Touch ID, Face ID oder Code | BiometricPrompt: Fingerabdruck, Gesicht oder Gerätesperre | Ohne eingerichtete Sperre wird nicht geschaltet | ○ |
| Leitstand: Energiefluss mit Partikeln, Karten „heute“, Erlös und Kosten, Preis, Meldungen, Details | gleich mit Compose Canvas | Mit „Animationen entfernen“ stehen Pfeile | ○ |
| Markt: Tageskarten mit Ampel und Lage (Residuallast), Preise, Prognose | gleich | – | ○ |
| Historie: Tag, Woche, Monat, Jahr; Pro-Hinweis | gleich | – | ○ |
| Nachrichten mit Quellenfilter, Vorschau und Artikel im eingebauten Browser | gleich | Artikel öffnen sich im Browser (Custom Tab, wenn vorhanden) | ○ |
| Fahrplan: EOS-Plan (lesend), Regeln, Grundwerte, Börsenautomatik, „Neu planen“ | gleich | – | ○ |
| E-Auto: Zustand, Sofort laden/stoppen, Planung, Einmal-Ziel, Wochenplan | gleich | – | ○ |
| Integrationen (Sicht ohne Adressen), System, Not-Halt, Darstellung, Über | gleich | – | ○ |
| Mehrere Anlagen | gleich | – | ○ |
| Demo mit Band, ohne Netz | gleich | Dieselbe Beispielanlage, auf Kotlin übertragen | ◐ |
| Widgets „Anlage“ und „Heute“, auch auf dem Sperrbildschirm | Glance-Widgets auf dem Startbildschirm | **Keine Widgets auf dem Sperrbildschirm:** Auf Handys gibt es sie nicht auf allen Geräten. Wann Widgets neu laden, entscheidet Android mit. | ○ |
| Aktualisierung im Hintergrund | WorkManager, frühestens alle 15 Minuten | Läuft nur bei entsperrtem Gerät, weil der Schlüssel sonst gesperrt ist | ○ |
| Not-Halt im Kontrollzentrum | Kachel in den Schnelleinstellungen | Öffnet wie auf iOS nur die Rückfrage in der App und schaltet nie selbst | ○ |
| Kurzbefehle und Siri | Kurzbefehle am App-Symbol (Überblick, Akkustand, Tagesverdienst, Not-Halt mit Rückfrage) | **Keine Sprachabfrage:** Für freie Sprachbefehle bräuchte es Google-Dienste (App Actions). Das ist eine Entscheidung für später. | ○ |
| Live-Aktivität bei Not-Halt | Dauerhafte Benachrichtigung mit laufender Dauer, abschaltbar | Keine Push-Meldungen, wie auf iOS ohne eigenen Push-Server | ○ |
| iPhone Duo, iPad, Falz | Navigation unten (schmal) oder als Seitenleiste (breit), zwei Spalten ab 540 dp, Rücksicht auf den Falz | Regel `FoldRule` aus der iPhone-App | Regel ✔, App ○ |
| Dynamic Type, VoiceOver | Schriftvergrößerung, TalkBack, Textbeschreibung für jedes Diagramm | Kein Audiograph, den gibt es auf Android nicht | ○ |
| Deutsch und Englisch | Deutsch | Englisch kann später aus den iOS-Katalogen kommen | ○ |
| Ersatz-Seitenleiste fürs iPhone Duo | entfällt | Auf iOS nur ein Rückfall für ältere SDKs | – |

### Neue Punkte vom 29.11.2026 (beide Apps)

Vorlage und Testdaten liefert der iOS-Zweig in `ios/docs/ANSICHTEN.md`. Beide Apps prüfen gegen dieselben Werte.

1. „Heute bisher“ mit eigener Kachel für den **Netzbezug**.
2. **Preis-Kachel:** Börsenpreis, Bezugspreis und Energie im Tagesverlauf in einem Diagramm.
3. **EOS-Plan (Leistung)** im Leitstand.
4. **Markt:** derselbe Diagramm-Baustein wie in Punkt 2 für „Einspeisung und Bezug“. Die Preisprognose der Folgetage
   bleibt eine eigene Karte. *Annahme, zu 85 % safe, Christin genannt.*
5. **Historie:** durchschnittlicher Bezugspreis mit dem dynamischen Tarif und was er gebracht hat.
6. **E-Auto:** Ladeplan von EOS.

Dazu kommt die **Prognose des Bezugspreises** (`GET /api/price/outlook`) in der Karte der Preisprognose. Die
Server-Freigabe entsteht in einem eigenen Zweig. Ohne sie antwortet die Box mit 403, und die Karte bleibt wie bisher.

## Warum minSdk 28 (Android 9)

Geprüft an `api-versions.xml` der installierten Plattform 35:

| Was | ab API |
|---|---|
| Schlüssel nur bei entsperrtem Gerät nutzbar (`setUnlockedDeviceRequired`), StrongBox | **28** |
| `java.time` ohne Nachrüsten | 26 |
| X25519-Klassen der Plattform (`XECPublicKeySpec`) | 33 |
| ChaCha20-Parameter der Plattform (`ChaCha20ParameterSpec`) | 35 |

Der Schutz „nur bei entsperrtem Gerät“ soll wie auf iOS immer gelten, deshalb ist 28 die Untergrenze. X25519,
HKDF-SHA256 und ChaCha20-Poly1305 kommen auf allen Versionen aus **Bouncy Castle**. So läuft überall derselbe Code,
den auch die JVM-Tests gegen die Node-Prüfwerte prüfen. ECDSA P-256, SHA-256, HMAC und Zufallszahlen kommen von der
Plattform (JCA), der private Schlüssel aus dem Keystore. Eigene Verschlüsselungsverfahren gibt es nicht. Auch die
Umrechnung der Signaturen (DER ↔ r‖s) und die Punktprüfung übernimmt Bouncy Castle.

## Sicherheitsmodell

Geräteschlüssel, Speicherung, Bestätigung und Network Security Config sind geplant, der Rest ist in `:link` gebaut.

- **Geräteschlüssel:** ECDSA P-256 im Android Keystore, nicht exportierbar, je Kopplung ein eigener, in StrongBox, wenn
  das Gerät sie hat. Auf Geräten ohne Hardware-Keystore schützt nur die Software. Die App zeigt an, welcher Schutz gilt.
- **Zugangsdaten** (Ticket, Briefkasten-Schlüssel, Adressen): mit AES-256-GCM verschlüsselt im App-Speicher, der
  Schlüssel liegt ebenfalls im Keystore und ist nur bei entsperrtem Gerät nutzbar. `allowBackup=false` und
  Ausschlussregeln für Sicherung und Geräteumzug. Unverschlüsselt liegen nur Anzeigewerte für die Widgets vor.
- **Nichts im Protokoll:** Fehlermeldungen und `toString` enthalten keine Schlüssel, Tickets, Adressen oder
  Nachrichteninhalte. Fremde Texte vom Relay zeigt die App nie an.
- **Kein Klartext außerhalb des Heimnetzes:** Im Heimnetz spricht die Box nur `ws://`, die Anlagendaten darin sind
  trotzdem Ende zu Ende verschlüsselt. Android kann Klartext nicht auf Adressbereiche begrenzen und muss ihn deshalb
  grundsätzlich zulassen. Darum prüft `:link` bei jeder `ws://`-Verbindung direkt am Socket die Adresse, zu der
  wirklich verbunden wird, egal wie das Ziel geschrieben ist (auch `134744072` statt `8.8.8.8`). Erlaubt sind nur
  private, lokale und VPN-Adressen (100.64/10), ohne Proxy. Für `dvhub.online` und `dvhub.de` verbietet die Network
  Security Config Klartext zusätzlich. Während der Verbindung sieht jemand im selben Netz Kennungen und das Ticket.
  Ohne den Geräteschlüssel ist das Ticket nutzlos.
- **Schlüssel nach Gebrauch löschen:** Sitzungsschlüssel, das gemeinsame Geheimnis und das Kopplungsgeheimnis werden
  überschrieben. Das ist nur bestmöglich, denn Kopien der Laufzeitumgebung und Felder in Bouncy Castle erreicht es nicht.
- **Steuern** nur mit der Freigabe „Steuern“, immer mit Rückfrage und Bestätigung am Gerät. Anfragen gehen genau einmal
  hinaus und werden nie automatisch wiederholt, auch nicht nach Abbruch oder neuem Verbinden (getestet). Nach einer
  Zeitüberschreitung ist offen, ob die Box geschaltet hat. Die App sagt das und liest den Zustand neu.
- **Bekannte Grenzen:** Das Kopplungs-Token geht an die Gegenstelle, bevor sie sich ausweist (Protokoll, Abschnitt
  „Kopplung“). Ein Relay könnte sehr große Rahmen schicken. Die App verwirft sie ab 2 MiB, OkHttp hat sie dann aber
  schon im Speicher.

## Bauen

Voraussetzungen: JDK 25 sowie ein Android-SDK mit `platforms;android-35` und `build-tools;35.0.0`. Das Projekt lädt
weder SDK-Pakete noch ein JDK nach (`android.builder.sdkDownload=false`,
`org.gradle.java.installations.auto-download=false`).

```bash
export JAVA_HOME=/opt/homebrew/opt/openjdk@25 ANDROID_HOME=~/Library/Android/sdk
cd android && ./gradlew :app:assembleDebug   # sobald das Modul :app da ist
```

**Versionen:** Fest eingetragen sind Gradle 9.5.1, Android-Gradle-Plugin 8.13.2 und Kotlin 2.3.21. Diese Kombination
baut mit Java 25 und android-35, ein Probebau mit Compose lief durch. Gradle 9.6 und neuer geht mit AGP 8.13 nicht,
weil dort eine Schnittstelle fehlt. Neuere AndroidX-Versionen verlangen nach heutigem Stand android-36 (Annahme, zu
85 % safe). Deshalb bleiben sie auf dem Stand für android-35.

**Herkunft:** Gradle kommt nur von services.gradle.org, Wrapper und Distribution sind per SHA-256 geprüft.
Bibliotheken kommen nur von Google Maven und Maven Central, Plugins zusätzlich vom Gradle Plugin Portal. Die
Prüfsummen aller Bibliotheken kommen in `gradle/verification-metadata.xml`, sobald alle Module stehen (○).

| Bibliothek | Wofür | Lizenz |
|---|---|---|
| Kotlin, Coroutines, kotlinx.serialization (nur JSON-Baum) | Sprache, Nebenläufigkeit, JSON | Apache 2.0 |
| OkHttp, Okio | WebSocket, HTTPS | Apache 2.0 |
| Bouncy Castle (`bcprov-jdk18on`) | X25519, HKDF, ChaCha20-Poly1305 | Bouncy Castle Licence (MIT-Art) |
| AndroidX (Compose, Material 3, Activity, Lifecycle, Biometric, WorkManager, Glance, CameraX) | Oberfläche und Android-Dienste | Apache 2.0 |
| ZXing Core | QR-Code lesen | Apache 2.0 |
| Nur Tests: JUnit 4, AndroidX Test | Tests | EPL 1.0, Apache 2.0 |

Die Lizenzen prüfe ich vor dem Abschluss noch einmal an den POM-Dateien (○). Symbole sind Material Symbols
(Apache 2.0) oder eigene Vektoren, nichts von Apple.

## Tests

```bash
cd android && ./gradlew :link:test
```

- `VectorTest` prüft bitgenau gegen `dvhub/test/fixtures/mobile-link-vectors.json` aus dem Node-Code. Dazu kommen
  Manipulation, Wiederholung, vertauschte Rahmen, falsche Schlüssel, ungültige Kurvenpunkte und Ablaufzeiten.
- `ConnectionTest` prüft Fristen, Abbrüche, fremde Boxen, parallele Anfragen, „genau einmal senden“ und die
  Klartext-Sperre.
- `InteropTest` spricht mit dem echten Relay und dem echten Box-Agenten aus `ios/interop/harness.mjs`. Die
  Anlagenwerte dahinter sind nachgebildet. Der Test verbindet sich nur mit 127.0.0.1. Ohne
  `DVHUB_INTEROP_QR_FILE` wird er übersprungen:

```bash
HARNESS_RELAY_PORT=29787 HARNESS_LAN_PORT=29788 HARNESS_PERMS=read,control \
  HARNESS_QR_FILE=/pfad/qr.txt node ios/interop/harness.mjs &
DVHUB_INTEROP_QR_FILE=/pfad/qr.txt DVHUB_INTEROP_HARNESS_PID=$! ./gradlew :link:test
```

- `BoxTest` spricht mit einem **vollständigen echten DVhub-Server** und einem echten Relay auf localhost: Kopplung mit
  Vergleichscode über Heimnetz und Relay, Lesen, gesperrte Pfade, „Nur anzeigen“ schaltet nichts, Not-Halt auslösen
  und aufheben, keine erfundenen Werte ohne Wechselrichter. Er braucht `DVHUB_BOX_QR_FILE` (aktueller QR-Text, dazu
  `<Datei>.code` mit dem Vergleichscode der Box) und `DVHUB_BOX_LAN_URL`, sonst wird er übersprungen. Ein kleines
  Hilfsprogramm außerhalb des Repos startet Server und Relay und gibt die Kopplungen frei.

**Beim Nachbauen wichtig:** In der `config.json` der Testbox muss `mobileLink.relayUrl` auf das lokale Relay zeigen,
sonst nimmt sie `relay.dvhub.de`. DVhub lauscht auf allen Schnittstellen. Deshalb erzwingt im Testaufbau ein Preload
127.0.0.1 für jeden Listener. Eine `sandbox-exec`-Regel für eingehende Verbindungen reicht dafür nicht: Die Box war
trotzdem über die LAN-Adresse des Macs erreichbar. Modbus zeigt auf freie lokale Ports, und es wird keine Lizenz kopiert.

Stand 29.11.2026: 62 Tests grün, keiner übersprungen (52 ohne Netz, 7 Interop, 3 gegen die echte Box), alles mit
gesperrtem Internetzugang (`sandbox-exec`, ausgehend nur localhost). Im Emulator lief davon noch nichts (○).

## CI (nur ein Vorschlag, nicht eingerichtet)

Eigener Workflow, der nur bei Änderungen unter `android/**` und den Prüfwerten läuft, mit Leserechten und ohne
Geheimnisse. Schritte: Wrapper-Prüfsumme prüfen, JDK einrichten, `./gradlew :link:test :plant:test :app:lintDebug
:app:assembleDebug`, Testberichte hochladen. Das SDK-Image des Runners muss android-35 und Build-Tools 35.0.0
enthalten. Emulator-Tests kosten viel Zeit und laufen deshalb besser nur nächtlich oder vor einem Release.

## Vor der ersten Veröffentlichung zu entscheiden

1. **Anwendungs-ID:** vorerst `capital.bikinibottom.dvhub` wie auf iOS. Nach der ersten Veröffentlichung im Play Store
   lässt sie sich nicht mehr ändern.
2. **targetSdk:** zurzeit 35. Google Play verlangt voraussichtlich mindestens 36 (Annahme, zu 90 % safe, vorher
   nachsehen). Dann braucht es `platforms;android-36` und passende Build-Tools. Größe und Lizenz nenne ich vor dem
   Laden, installiert wird erst nach Christins Ja.
3. **Release-Schlüssel und Play-Konto:** nicht angelegt. Es gibt nur Debug-Builds.
4. **Exportkontrolle:** Die App bringt eigene Verschlüsselung mit. Die Angaben dazu wie auf iOS prüfen.
5. **Sprachbefehle** über Google-Dienste: ja oder nein.

## Zeitplan in KI-Stunden

Laufzeit von Agenten und Builds. Geschätzt und wegen der hohen Last auf dem Mac unsicher (zu 60 % safe).

| Schritt | Dauer | Stand |
|---|---|---|
| Plan und Verbindungsbibliothek | 1–2 h | ✔ |
| Auswertung und Demo (`:plant`, ein eigener Agent) | 2–3 h | ◐ |
| Keystore, Grundgerüst, Kopplung, Leitstand, Demo, erste Screenshots | 3–4 h | ○ |
| Markt, Historie, E-Auto, Steuerung, Nachrichten, Einstellungen | 4–6 h | ○ |
| Sechs neue Punkte und Bezugspreis-Prognose (nach der Vorlage) | 2–3 h | ○ |
| Widgets, Kachel, Kurzbefehle, Not-Halt-Benachrichtigung | 2 h | ○ |
| UI-Tests, Screenshots, Barrierefreiheit, Lint, Codex-Befunde | 3–4 h | ○ |

Christins Zeit: 15–30 Minuten für die Screenshots und die Entscheidungen oben. Danach kommt ein Test auf einem echten
Gerät. Keystore mit StrongBox, Biometrie, Kamera und Akkuverhalten lassen sich im Emulator nur teilweise prüfen.
