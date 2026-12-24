# DVhub für Android

Native App (Kotlin, Jetpack Compose, Material 3) mit dem Umfang der iPhone-App in [`../ios`](../ios/README.md).
Anlagendaten laufen Ende zu Ende verschlüsselt, im Heimnetz direkt zur Box und unterwegs über das Relay. Das
Protokoll steht in [`../docs/HANDY-APP-PROTOKOLL.md`](../docs/HANDY-APP-PROTOKOLL.md), Referenz ist der Node-Code.

**Stand 22.12.2026:** Die App folgt der neuen Struktur der iPhone-App (Vorlage: `ios/docs/ANSICHTEN.md`). Fertig sind
alle fünf Reiter (Überblick mit Detailseiten, Plan mit Zeitplan, Historie, Markt, Nachrichten),
das E-Auto, Steuern, Integrationen, System und Über. Es fehlen Widgets, Kurzbefehle und die Aktualisierung im
Hintergrund. Status je Bereich: ✔ fertig und getestet · ◐ im Bau · ○ geplant.

## Aufbau

| Modul | Inhalt | Android-Abhängigkeit | Status |
|---|---|---|---|
| `:link` | Protokoll, Verschlüsselung, QR-Code, Kopplung, Verbindung, Briefkasten, Einzelabruf | keine | ✔ |
| `:plant` | Auswertung (Leitstand, Historie, Markt, Steuerung, E-Auto) und Beispielanlage der Demo | keine | ✔, Demo gegen iOS verglichen (`demo-ios.json`) |
| `:shared` | Android Keystore, Zugangsdaten, Einstellungen, letzter Stand; für App und Widgets | ja | ✔ |
| `:widgets` | Startbildschirm-Widgets | ja | ○ |
| `:app` | Oberfläche, Kurzbefehle, Schnelleinstellungs-Kachel, Hintergrundabruf | ja | ◐ Kopplung, Überblick, Historie, Plan, Markt, Nachrichten, E-Auto, Steuern, Integrationen, System, Anlagen, Darstellung, Über, Demo |

Ob hinter einer Ansicht eine Anlage oder die Demo steckt, entscheidet sich wie auf iOS nur dort, wo die Verbindung
entsteht (`PlantConnection`). In den Ansichten gibt es keine Demo-Zweige.

**dvhub.online** (`core/Online.kt`): Börsenpreise, Prognose und Nachrichten holt die App direkt per HTTPS, ohne Cookies,
Kennung oder Anlagendaten. In der Demo rechnet sie `DemoMarket` im Gerät, ohne Netz. Es braucht dafür kein Handy-Recht
auf der Anlage. Bilder der Meldungen kommen wie auf iOS direkt von den Redaktionen, nur über HTTPS.

**Navigation** (`ui/Navigation.kt`): Reiter Überblick · Plan · Historie · Markt · Nachrichten. „Mehr“ ist ein
Knopf oben auf jeder Reiterseite. Ab 600 dp steht links eine Leiste mit den Reitern und darunter direkt Steuern,
Anlagen und Darstellung, dann entfällt „Mehr“. „Steuern“ gibt es nur mit der Freigabe dazu. Zurück führt immer
dorthin, wo man herkam.

**Ändern** (`core/PlantWrites.kt`, `ui/WriteDesk.kt`): Jede Änderung am E-Auto und am Zeitplan wird am Gerät bestätigt und geht höchstens
einmal hinaus. Was noch nicht übergeben ist, verfällt beim Wechsel der Anlage, beim Verlassen der App und nach 15 s.
Danach liest die App den Stand der Anlage neu, nur der wird angezeigt. Für den Not-Halt gelten eigene Fristen
(`core/EmergencyStop.kt`).

**Zahlen** rechnet nur `:plant` nach den Formeln der Weboberfläche (`HistoryFigures`, `PlanSteps`, `PlantSentence`).
Statussatz und Schrittliste nehmen den Grund aus derselben Funktion. Die Ansichten rechnen nichts selbst. Was fehlt,
steht als „–“ da.

**Texte:** Ausgangssprache ist Deutsch. `tr("Text %@", wert)` nutzt den deutschen Wortlaut als Schlüssel, wie die
String-Kataloge der iPhone-App. Eine Übersetzung lässt sich so später aus diesen Katalogen übernehmen. Was Android
selbst anzeigt (App-Name, Widget- und Kurzbefehl-Namen), steht in `strings.xml`.

## Umfang: iPhone und Android

| iPhone | Android | Abweichung | Status |
|---|---|---|---|
| Koppeln per Kamera, Link `dvhub://` oder Text, Vergleichscode, Freigabe in DVhub | gleich; CameraX mit ZXing | Kein Google-Dienst nötig, läuft auch ohne Play-Dienste. Ein Link koppelt wie auf iOS erst nach Bestätigung. | ✔, Kamera-Scan ungeprüft |
| Heimnetz zuerst (2,5 s), dann Relay (8 s), alle 30 s Wechsel zurück, Abstand 1 … 30 s | gleich | Zusätzlich WebSocket-Ping alle 20 s: erkennt tote Verbindungen | ✔ |
| Ende-zu-Ende-Verschlüsselung, Ticket, Briefkasten | gleich, bitgenau | – | ✔ |
| Geräteschlüssel in der Secure Enclave | Android Keystore, StrongBox wenn vorhanden | siehe Sicherheitsmodell | ✔, StrongBox ungeprüft |
| Bestätigung mit Touch ID, Face ID oder Code | BiometricPrompt: Fingerabdruck, Gesicht oder Gerätesperre | Ohne eingerichtete Sperre wird nicht geschaltet | ✔ mit PIN, Biometrie ungeprüft |
| Überblick: Statussatz, Energiefluss, Heute, Strompreis, E-Auto, Not-Halt; Detailseiten | gleich mit Compose Canvas | Kennt die Anlage keinen eigenen Tarif, steht der Börsenpreis von dvhub.online da. Mit „Animationen entfernen“ stehen Pfeile. | ✔ |
| Markt: Tageskarten mit Ampel und Lage (Residuallast), Preise, Prognose | gleich | – | ✔ in der Demo |
| Historie: Tag, Woche, Monat, Jahr mit Zahlenkarten, Vergleich, Arbeitspreis, Pro-Hinweis | gleich | Neu laden per Knopf statt Herunterziehen | ✔ |
| Nachrichten mit Quellenfilter, Vorschau und Artikel im eingebauten Browser | gleich | Eine Meldung öffnet immer als Seite, der Artikel im Browser (Custom Tab, wenn vorhanden) | ✔ in der Demo, echte Bilder und Browser ungeprüft |
| Plan: nächste Schritte, EOS-Plan, Akku und Preis | gleich | – | ✔ |
| Zeitplan bearbeiten: Regeln, Grundwerte, Börsenautomatik, „Neu planen“ | gleich | Wechselt eine Regel zwischen Netz-Sollwert (W) und Ladestrom (A), fängt der Betrag leer an. | ✔ in der Demo |
| E-Auto: Zustand, Ladeplan, Sofort laden/stoppen, Planung, Einmal-Ziel, Wochenplan | gleich | Ergebnisse stehen in der Karte, in der man getippt hat. Ändert sich der Stand der Anlage bei offenem Entwurf, folgt alles außer den eigenen Änderungen. | ✔ in der Demo |
| Steuern: Not-Halt mit Zustand je Gerät (`emergencyStopRelease`) | gleich | – | ✔ in der Demo |
| Integrationen (Sicht ohne Adressen), System, Über | gleich | Nur zum Ansehen. Zustände, die die App nicht kennt, heißen „unbekannt“. | ✔ in der Demo |
| Mehrere Anlagen | gleich | – | ✔ in JVM-Tests, im Emulator noch nicht |
| Demo mit Band, ohne Netz | gleich | Dieselbe Beispielanlage, auf Kotlin übertragen | ✔ für die fertigen Ansichten |
| Widgets „Anlage“ und „Heute“, auch auf dem Sperrbildschirm | Glance-Widgets auf dem Startbildschirm | **Keine Widgets auf dem Sperrbildschirm:** Auf Handys gibt es sie nicht auf allen Geräten. Wann Widgets neu laden, entscheidet Android mit. | ○ |
| Aktualisierung im Hintergrund | WorkManager, frühestens alle 15 Minuten | Läuft nur bei entsperrtem Gerät, weil der Schlüssel sonst gesperrt ist | ○ |
| Not-Halt im Kontrollzentrum | Kachel in den Schnelleinstellungen | Öffnet wie auf iOS nur die Rückfrage in der App und schaltet nie selbst | ○ |
| Kurzbefehle und Siri | Kurzbefehle am App-Symbol (Überblick, Akkustand, Tagesverdienst, Not-Halt mit Rückfrage) | **Keine Sprachabfrage:** Für freie Sprachbefehle bräuchte es Google-Dienste (App Actions). Das ist eine Entscheidung für später. | ○ |
| Live-Aktivität bei Not-Halt | Dauerhafte Benachrichtigung mit laufender Dauer, abschaltbar | Keine Push-Meldungen, wie auf iOS ohne eigenen Push-Server | ○ |
| iPhone Duo, iPad, Falz | Navigation unten (schmal) oder als Seitenleiste (breit), zwei Spalten ab 540 dp, Rücksicht auf den Falz | Regel `FoldRule` aus der iPhone-App | ✔ Leiste und Spalten, Falz-Regel in der App ○ |
| Dynamic Type, VoiceOver | Schriftvergrößerung, TalkBack, Textbeschreibung für jedes Diagramm | Kein Audiograph, den gibt es auf Android nicht | ◐ 130 % und 200 % im Bild geprüft, TalkBack nicht |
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

- **Geräteschlüssel:** ECDSA P-256 im Android Keystore, nicht exportierbar, je Kopplung ein eigener, in StrongBox, wenn
  das Gerät sie hat. Nur bei entsperrtem Gerät nutzbar. Ohne Bildschirmsperre wird nicht gekoppelt (ein Knopf führt zur
  Einstellung). Schützt das Gerät den Schlüssel nur per Software, geht es nur mit „Trotzdem koppeln“ weiter. Gefragt
  wird, bevor die App sich verbindet.
- **Kopplung verloren?** Ist das Gerät gesperrt, ändert die App nichts und liest beim nächsten Öffnen neu. Lassen sich
  die Daten wirklich nicht mehr öffnen oder fehlt der Geräteschlüssel, erklärt sie das und bietet genau „Neu koppeln“
  an. Auf Android 15 übersteht die Kopplung eine geänderte und eine entfernte PIN (im Emulator geprüft). Auf Android 9
  bis 14 ist das ungeprüft. Nach meinem Wissen können ältere Versionen solche Schlüssel beim Entfernen der Sperre
  verwerfen (zu 70 % safe).
- **Zugangsdaten** (Ticket, Briefkasten-Schlüssel, Adressen): mit AES-256-GCM verschlüsselt im App-Speicher, der
  Schlüssel liegt ebenfalls im Keystore und ist nur bei entsperrtem Gerät nutzbar. `allowBackup=false` und
  Ausschlussregeln für Sicherung und Geräteumzug. Unverschlüsselt liegen nur Anzeigewerte für die Widgets vor.
- **Änderungen an Zugangsdaten** laufen nur über `CredentialRepository`: unter einer Sperre neu lesen, mit dem Stand beim
  Verbinden vergleichen, Ticket prüfen, als Ganzes schreiben. Eine entkoppelte oder neu gekoppelte Anlage kommt so nie
  zurück. Bisher läuft laut Manifest im APK alles in einem Prozess. Mit den Widgets prüfe ich das noch einmal.
- **Nichts im Protokoll:** Fehlermeldungen und `toString` enthalten keine Schlüssel, Tickets, Adressen oder
  Nachrichteninhalte. Fremde Texte vom Relay zeigt die App nie an.
- **Kopplungsgeheimnis:** Sobald ein Code erkannt ist, zeigt die App nur noch Name, Kennung und Wege der Anlage, nicht
  mehr den Text. Er landet auch nicht im gespeicherten Zustand der Ansicht. Die Kopplungsseite und der Scanner
  verbieten Bildschirmfotos und die Vorschau in der App-Übersicht (`FLAG_SECURE`). Die Zwischenablage leert die App
  nicht ungefragt.
- **Frist für den Code:** Nur ohne Bildschirmsperre bleibt der erkannte Code nach einer Meldung im Arbeitsspeicher, damit
  man nach dem Einrichten weitermachen kann. Er wird spätestens 5 Minuten nach dem Erkennen überschrieben, auch im
  Hintergrund und unabhängig von der Uhrzeit (`elapsedRealtime`). Sofort verfällt er bei Erfolg, Abbruch, Ablehnung,
  beim Verlassen der Seite (auch während der Frage zum Schlüssel und beim Verbinden) und bei einem anderen Code. Sobald der Vergleichscode erscheint, wird das Geheimnis
  überschrieben. **Grenze:** Solange das Gerät schläft oder Android den Prozess anhält, kann die App nichts
  überschreiben. Sie holt es nach, bevor der Code noch einmal benutzt werden könnte.
- **Kein Klartext außerhalb des Heimnetzes:** Im Heimnetz spricht die Box nur `ws://`, die Anlagendaten darin sind
  trotzdem Ende zu Ende verschlüsselt. Android kann Klartext nicht auf Adressbereiche begrenzen und muss ihn deshalb
  grundsätzlich zulassen. Darum prüft `:link` bei jeder `ws://`-Verbindung direkt am Socket die Adresse, zu der
  wirklich verbunden wird, egal wie das Ziel geschrieben ist (auch `134744072` statt `8.8.8.8`). Erlaubt sind nur
  private, lokale und VPN-Adressen (100.64/10), ohne Proxy. Mehrdeutige Schreibweisen (hex, oktal, gekürzt) lehnt sie
  schon vor dem Verbinden ab, auch bei privaten Adressen. Für `dvhub.online` und `dvhub.de` verbietet die Network
  Security Config Klartext zusätzlich. Während der Verbindung sieht jemand im selben Netz Kennungen und das Ticket.
  Ohne den Geräteschlüssel ist das Ticket nutzlos.
- **Schlüssel nach Gebrauch löschen:** Sitzungsschlüssel, das gemeinsame Geheimnis und das Kopplungsgeheimnis werden
  überschrieben. Das ist nur bestmöglich, denn Kopien der Laufzeitumgebung und Felder in Bouncy Castle erreicht es nicht.
- **Steuern** nur mit der Freigabe „Steuern“, immer mit Rückfrage und Bestätigung am Gerät. Anfragen gehen genau einmal
  hinaus und werden nie automatisch wiederholt, auch nicht nach Abbruch oder neuem Verbinden (getestet). Nach einer
  Zeitüberschreitung ist offen, ob die Box geschaltet hat. Die App sagt das und liest den Zustand neu.
- **Letzte Grenze beim Schalten:** Ein unteilbarer Riegel (`SendGate`) sitzt direkt vor der Übergabe an OkHttp. Bis
  dahin lässt sich der Befehl sicher verwerfen („nicht gesendet“), danach nicht mehr („ohne Antwort“). Solange ein
  übergebener Befehl unbeantwortet ist, trennt die App hart und verwirft Gepuffertes (`cancel` und `SO_LINGER 0`), auch
  wenn die Verbindung von selbst endet. Sonst wird normal getrennt, auch nach Abfragen ohne Antwort. Danach liest die
  App den Zustand auf einer neuen Verbindung, das Ergebnis bleibt „ohne Antwort“.
- **Not-Halt:** Auslösen und Aufheben warten nach der Bestätigung höchstens 15 s auf die Verbindung und gehen genau
  einmal an die bestätigte Anlage. So lange steht dort „noch nicht ausgelöst“ oder „noch nicht aufgehoben“. Frist,
  „Abbrechen“, andere Anlage, App im Hintergrund, neu gekoppelt oder entfernt: Der Befehl wird verworfen und nie
  nachgeholt. Gespeichert wird er nirgends. „Aktiv“ zeigt die App erst, wenn die Anlage es bestätigt.
- **Schon übergeben und unbeantwortet, und man verlässt die Anlage oder die App:** Beim **Auslösen** wartet die App
  höchstens 5 s ab der Übergabe auf die Antwort. Dabei geht auf der Verbindung sonst nichts mehr hinaus, auch keine
  Pings des eigenen Protokolls (die WebSocket-Pings von OkHttp laufen weiter). Danach wird hart getrennt. **Aufheben** und
  alle anderen Befehle trennen sofort hart, denn ein verspätetes Aufheben ist gefährlicher. Die Frist zählt mit
  `elapsedRealtime`. Meldet das Relay die Anlage ab, wird immer sofort hart getrennt. Wird die Anlage währenddessen
  entfernt oder neu gekoppelt, sind Zugangsdaten und Schlüssel trotzdem sofort gelöscht. Die neue Kopplung verbindet
  sich erst, wenn die alte Verbindung zu ist, und übernimmt nie deren Ergebnis.
- **Zustand nachlesen:** nur auf derselben Anlage, sonst beim nächsten Öffnen, nach dem Entfernen gar nicht. Jeder
  Versuch ist ein eigenes Objekt. Eine späte Rückmeldung ändert nie einen anderen Versuch oder eine andere Anlage.
- **Im Hintergrund** hält ein interner Empfänger (`ProcessHold`, `goAsync`) die App für diese Frist am Laufen, ohne
  zusätzliche Berechtigung. **Grenzen:** Im Ruhezustand wird erst nach dem Aufwachen getrennt. Wird der Prozess
  beendet, kann durch `SO_LINGER 0` auch ein übergebener Not-Halt verloren gehen. Die App zeigt dann nie „ausgelöst“,
  sondern beim nächsten Öffnen den gelesenen Zustand. *Im Emulator noch nicht geprüft.*
- **Was sich nicht zurückholen lässt:** Was das Handy verlassen hat, kann noch ankommen, auch wenn es beim Relay
  liegt. Befehle haben im Protokoll keine Frist, die Box führt sie aus, sobald sie ankommen. Deshalb sagt die App nach
  einem Befehl ohne Antwort, dass er noch verspätet ankommen kann. Umgekehrt kann das harte Trennen auch einen Befehl
  verwerfen, der schon übergeben war. Auch dann bleibt es bei „ohne Antwort“.
- **Bekannte Grenzen:** Das Kopplungs-Token geht an die Gegenstelle, bevor sie sich ausweist (Protokoll, Abschnitt
  „Kopplung“). Ein Relay könnte sehr große Rahmen schicken. Die App verwirft sie ab 2 MiB, OkHttp hat sie dann aber
  schon im Speicher.

## Bauen

Voraussetzungen: JDK 25 sowie ein Android-SDK mit `platforms;android-35` und `build-tools;35.0.0`. Das Projekt lädt
weder SDK-Pakete noch ein JDK nach (`android.builder.sdkDownload=false`,
`org.gradle.java.installations.auto-download=false`).

```bash
export JAVA_HOME=/opt/homebrew/opt/openjdk@25 ANDROID_HOME=~/Library/Android/sdk
cd android && ./gradlew :app:assembleDebug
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
| AndroidX (Compose, Material 3, Activity, Lifecycle, Biometric, WorkManager, Glance, CameraX) | Oberfläche und Android-Dienste | Apache 2.0; CameraX Core zusätzlich BSD |
| ZXing Core | QR-Code lesen | Apache 2.0 |
| Nur Tests: JUnit 4, AndroidX Test | Tests | EPL 1.0, Apache 2.0 |

An den POM-Dateien geprüft sind Bouncy Castle 1.87, OkHttp, Okio, die Kotlin-Bibliotheken, JUnit und ausgewählte
AndroidX-Pakete. ZXing nennt die Lizenz nur im Eltern-POM, der noch aussteht. Die vollständige Liste samt
indirekter Abhängigkeiten kommt mit den Prüfsummen (○). Symbole sind Material Symbols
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

**Stand 22.12.2026:** 382 JVM-Tests, keiner rot: `:link` 82 (darunter 7 Interop und 3 gegen die echte Box), `:plant` 164,
`:shared` 9, `:app` 127. Die 7 Interop-Tests liefen gegen die Gegenstelle auf 127.0.0.1. Die 3 Tests gegen die echte Box
waren in diesem Lauf übersprungen, zuletzt liefen sie am 29.11. gegen DVhub 1.0. Das Internet war dabei gesperrt
(`sandbox-exec`, ausgehend nur localhost).

**Stand 23.12.2026:** Markt zeigt Netzbezug und Einspeisung als zwei eigene Werte. 386 JVM-Tests (Debug), keiner rot:
`:link` 82 (davon 10 übersprungen: Gegenstelle und echte Box), `:plant` 164, `:shared` 9, `:app` 131.

**Ansichten im Emulator (22.12., Demo, Debug-Build):** Überblick, Detailseiten, Historie, Plan mit Zeitplan, Markt, Nachrichten, E-Auto, Steuern, Integrationen, System und Über auf einem
Handy mit 1080 × 2400, Überblick und Historie dazu in Hell, mit 200 % Schrift, aufgeklappt und breit. Der Überblick passt bei
normaler Schrift auf einen Bildschirm (411 × 914 dp). Bei 360 × 720 dp muss man etwas rollen.

Die Prüfungen der folgenden Liste stammen vom 29.11. und wurden nach dem Umbau nicht wiederholt.

**Emulator (Android 15, ohne Internet, Debug-Build):**
- `KeystoreTest` mit dem echten Keystore: 6 Tests. Ohne Bildschirmsperre läuft einer, mit PIN laufen fünf. Die jeweils
  anderen werden absichtlich übersprungen.
- **Kopplung** über einen Link mit der Gegenstelle aus `ios/interop`: Der Link allein koppelt nicht. Vor der Zustimmung
  zum schwächeren Schlüssel gab es keine Verbindung, und der Vergleichscode stimmte mit dem der Box überein. In den
  App-Daten war keiner der gesuchten Begriffe im Klartext zu finden. Das Protokoll der App war frei davon, und das des
  Systems enthielt den Geheimnisteil des Links nicht.
- **Not-Halt:** Auslösen und Aufheben kamen jeweils erst nach Rückfrage und PIN an, jeweils genau einmal. Nach dem
  Abbrechen der Rückfrage oder der PIN-Abfrage und ohne Bildschirmsperre kam nichts an. „Aktiv“ zeigt die App erst,
  wenn die Anlage es bestätigt.
- Ansichten auf Handy, kleinem Handy mit 200 % Schrift, Foldable und Tablet, hell und dunkel (nicht jede Kombination).

**Beta 0.1.0 (24.12.2026), verkleinert mit R8 und mit dem Release-Schlüssel signiert, im Emulator mit Android 15:** alle fünf
Reiter der Demo, Kopplung per Link, Live-Werte im Heimnetz und nur über das Relay, Neustart ohne neue Kopplung,
Not-Halt mit PIN (genau ein Aufruf an der Testanlage). Lint: 0 Fehler, 7 Warnungen. APK: 5,8 MB.

**Noch nicht geprüft:** echte Geräte, Android 9 bis 14, StrongBox, Biometrie, Kamera-Scan, TalkBack, Compose-Tests,
Akkuverbrauch und Geschwindigkeit. Im überlasteten Emulator dauerte der erste Start der Demo über
10 Sekunden, auf dem Mac 0,4 bis 1 Sekunde. R8 ist für Release-Builds eingestellt, die Größe damit ist aber noch nicht gemessen.
Das Debug-APK ist ohne R8 37,5 MB groß.

### Emulator und echte Geräte

`avdmanager` scheitert hier mit „null“ (vermutlich wegen Java 25). Das AVD habe ich deshalb von Hand angelegt, im
eigenen `ANDROID_AVD_HOME`. Tests laufen nur mit festem `adb -s emulator-5584` und eigenem adb-Server, nie mit
`connectedAndroidTest`, das alle verbundenen Geräte verwendet. Im Debug-Build starten `--ez demo true` die Demo und
`--ei demoShiftHours -2` verstellt ihre Uhr. Mit `--ez demoRelease true` bleiben im Not-Halt Geräte offen.

Für einen Test auf einem echten Gerät braucht es Christins Ja, USB-Debugging und eine Bildschirmsperre. Der Debug-Schlüssel
liegt nur auf diesem Mac, er und das APK werden nicht weitergegeben. Zum Koppeln braucht es eine Testbox im selben Netz
oder ein Relay. Die echte Anlage nur, wenn Christin das ausdrücklich möchte. Eine später mit anderem Schlüssel signierte
App lässt sich nicht darüber installieren. Dann muss man sie vorher entfernen und neu koppeln.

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
3. **Release-Schlüssel:** seit 24.12.2026 angelegt, liegt nie im Repo. Bau der Beta:
   `./gradlew :app:assembleRelease -Pdvhub.signieren=<Datei mit storeFile, keyAlias, passwortDatei>`. Ohne die Angabe
   bleibt das APK unsigniert. Beta-Dateien stehen als Vorabversion `android-v…` bei den GitHub-Releases.
   **Play-Konto:** nicht angelegt.
4. **Exportkontrolle:** Die App bringt eigene Verschlüsselung mit. Die Angaben dazu wie auf iOS prüfen.
5. **Sprachbefehle** über Google-Dienste: ja oder nein.

## Zeitplan in KI-Stunden

Laufzeit von Agenten und Builds. Geschätzt und wegen der hohen Last auf dem Mac unsicher (zu 60 % safe).

| Schritt | Dauer | Stand |
|---|---|---|
| Plan und Verbindungsbibliothek | 1–2 h | ✔ |
| Auswertung und Demo (`:plant`, ein eigener Agent) | 2–3 h | ✔, Abgleich mit der iOS-Demo offen |
| Keystore, Grundgerüst, Kopplung, Leitstand, Demo, erste Screenshots | 3–4 h | ✔ |
| Neue Struktur: Überblick, Detailseiten, Historie, Plan, Steuern | – | ✔ 22.12. |
| Markt, Nachrichten, E-Auto, Zeitplan bearbeiten, Integrationen, System, Über | – | ✔ 22.12. |
| Widgets, Kachel, Kurzbefehle, Not-Halt-Benachrichtigung | 2 h | ○ |
| UI-Tests, Screenshots, Barrierefreiheit, Lint, Codex-Befunde | 3–4 h | ○ |

Christins Zeit: 15–30 Minuten für die Screenshots und die Entscheidungen oben. Danach kommt ein Test auf einem echten
Gerät. Keystore mit StrongBox, Biometrie, Kamera und Akkuverhalten lassen sich im Emulator nur teilweise prüfen.
