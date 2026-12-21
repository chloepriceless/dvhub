# DVhub mit einer Deye-Anlage über Node-RED verbinden

**Integrationsanleitung: Node-RED als „virtueller Victron-GX" (MQTT-Bridge)**

Stand: 2026-11-30 | Zielgruppe: Betreiber mit Deye-Hybrid-Wechselrichter

> **Am einfachsten: den fertigen Flow importieren.** Für 3-phasige Niedervolt-Geräte (LP3) gibt es
> [node-red/dvhub-deye.json](node-red/dvhub-deye.json). Importieren, ein Formular ausfüllen, fertig. Weiter mit
> [Teil A](#teil-a--fertiger-flow-importieren-und-ausfüllen). [Teil B](#teil-b--eigene-bridge-bauen) braucht nur, wer
> selbst eine Bridge baut (Node-RED-Kenntnisse nötig).

> Ohne Node-RED: Für Deye HP3 (Hochvolt, 3-phasig) und Deye LP1 (1-phasig) gibt es die Profile `deye-hp3` und
> `deye-lp1` (Beta, Anzeige + Abregelung, keine Akku-Steuerung), siehe [DEYE-NUR-ANZEIGE.md](DEYE-NUR-ANZEIGE.md).
> Für Deye LP3 (Niedervolt, 3-phasig) gibt es das Profil `deye-lv`.

---

## Teil A — Fertiger Flow: importieren und ausfüllen

> **Beta – noch an keinem echten Deye getestet.** Wir haben selbst kein LP3-Gerät. Getestet haben wir mit echtem
> Node-RED (4.1 und 5.0), echtem DVhub, dem MQTT-Broker Mosquitto und einem **simulierten** Deye. Die Register stammen aus
> den Quellen in [A.11](#a11-woher-die-registerangaben-stammen). Deshalb ist nach dem Import nur die Anzeige an. Beim
> ersten Steuern bitte dabeibleiben (A.6).
>
> **Tester gesucht:** Du hast ein LP3? Schon eine Rückmeldung aus dem Anzeigemodus hilft uns, bitte mit Modell und
> Firmware an support@dvhub.de.

### A.1 Passt mein Gerät?

| Gerät | Werte anzeigen | Akku steuern |
|---|---|---|
| **Deye LP3** (3-phasig, 48-V-Akku, z. B. SUN-5…12K-SG04LP3, SG05LP3) | ja | **ja**, mit Fernsteuer-Funktion (Register 1100, laut einem Nutzertest etwa ab Firmware 1151). Der Flow prüft das selbst. |
| **Deye HP3** (3-phasig, Hochvolt-Akku) | ja; mit mehr als 4 PV-Eingängen ist die PV-Leistung zu niedrig | nein |
| **Deye LP1** (1-phasig) | nein, siehe [DEYE-NUR-ANZEIGE.md](DEYE-NUR-ANZEIGE.md) | nein |

Der Flow erkennt das Gerät selbst. Nicht geeignet ist er für **mehrere Deye im Verbund** (Master/Slave) und für den
**Inselbetrieb**: Dort wirkt die Fernsteuerung nicht.

### A.2 Was du brauchst

- **Ein RS485-Ethernet-Gateway** (z. B. Waveshare RS485 TO ETH) am Anschluss **„Modbus/COM“** des Deye, nicht an
  „BMS“. Einstellungen im Gateway: **9600 Baud, 8N1**, Betriebsart **Modbus TCP**. Der WLAN-Stick reicht nicht.
- **Den CT oder Zähler am Hausanschluss**, der am Deye angeschlossen ist. Ohne ihn zeigt der Flow keine Netzwerte und
  steuert nicht.
- **Node-RED 4.1 oder neuer**, dauerhaft eingeschaltet. Zusatzpakete sind nicht nötig.
- **Einen MQTT-Broker** im Heimnetz mit Benutzer und Passwort. Wenn du noch keinen hast, hilft [A.3](#a3-mqtt-broker-einrichten).
- **Nur eine Steuerung am Deye.** Andere Programme dürfen ihn nicht gleichzeitig fernsteuern (z. B. evcc mit
  Akku-Steuerung oder Home-Assistant-Automationen).

### A.3 MQTT-Broker einrichten

Über den MQTT-Broker tauschen Node-RED und DVhub Werte und Befehle aus. Beide müssen ihn im Heimnetz erreichen. Wenn du
schon einen hast, lege dort nur einen neuen Benutzer an.

> **Wer Zugriff auf den Broker hat, kann den Akku steuern.** Deshalb immer mit Passwort, nur im Heimnetz und **nie aus dem
> Internet erreichbar**. Der Broker, den DVhub selbst mitbringt, reicht nicht, wenn Node-RED auf einem anderen Gerät
> läuft: Er ist nur auf dem DVhub-Gerät selbst erreichbar.

**Mit Home Assistant (ohne Kommandozeile):**

1. Im Add-on-Store (in neueren Versionen „Apps“) **„Mosquitto broker“** installieren und starten.
2. In Home Assistant einen eigenen Benutzer anlegen, z. B. `dvhub`, mit einem Passwort, das du sonst nirgends nutzt.
   Mit diesen Daten melden sich Node-RED und DVhub am Broker an.
3. Broker-Adresse ist die IP-Adresse von Home Assistant, Port `1883`.

**Mit Debian oder Raspberry Pi OS:**

```bash
sudo apt install mosquitto
sudo mosquitto_passwd -c /etc/mosquitto/dvhub.passwd dvhub
sudo chown mosquitto: /etc/mosquitto/dvhub.passwd
sudo chmod 600 /etc/mosquitto/dvhub.passwd
sudo tee /etc/mosquitto/conf.d/dvhub.conf >/dev/null <<'EOF'
listener 1883
allow_anonymous false
password_file /etc/mosquitto/dvhub.passwd
EOF
sudo systemctl restart mosquitto
```

Der zweite Befehl fragt nach dem neuen Passwort. **Nur für einen neuen Broker:** Nutzt du Mosquitto schon, können sich
diese Einstellungen mit deinen überschneiden. Dann nur einen Benutzer in deiner vorhandenen Passwortdatei anlegen, **ohne
`-c`**. Mit `-c` würde die Datei überschrieben.

**Läuft DVhub auf demselben Gerät?** Ist dort DVhubs eingebauter MQTT-Broker an, belegt er schon den Port `1883`, und
Mosquitto startet nicht. Nimm in diesem Fall `1884`: oben bei `listener`, in Node-RED (A.4) und in der Broker-Adresse in DVhub.

Broker-Adresse ist die IP-Adresse dieses Geräts, Port `1883` (oder `1884`, siehe oben). Damit sie gleich bleibt, vergib im Router eine feste
IP-Adresse.

### A.4 Flow einrichten

1. **Datei herunterladen:** [dvhub-deye.json](node-red/dvhub-deye.json) öffnen und oben rechts auf „Download raw file“
   klicken.
2. **Importieren:** In Node-RED oben rechts im Menü **Import** wählen, die Datei auswählen und importieren. Es
   erscheint der Reiter **„DVhub ⇄ Deye“**.
3. **Ausfüllen:** Doppelklick auf den Baustein **„DVhub ⇄ Deye“**:

   | Feld | Was hinein gehört |
   |---|---|
   | **Deye-IP-Adresse** | **Pflicht:** die Adresse des RS485-Gateways, z. B. `192.168.1.50` |
   | Deye-Port / Modbus-ID | meist `502` und `1` |
   | Netzmessung | Standard lassen. Stimmen die Netzwerte nicht (A.7), „immer externer CT oder Zähler“ ausprobieren. |
   | DVhub darf den Akku steuern | **zuerst aus lassen** |
   | Max. Laden / Max. Entladen (W) | Grenzen deines Akkus. Leer heißt: Nennleistung des Deye. |
   | Untergrenze (%) | Darunter wird der Akku nicht entladen, ab Werk `10`, mindestens `5`. Ist die Grenze in DVhub höher, gilt die höhere. |
   | Max. Einspeisen (W) | Grenze deines Netzbetreibers, falls es eine gibt. Leer heißt: keine Grenze durch den Flow. |
   | MQTT-Adresse / -Port / -Benutzer / -Passwort | Zugang zu deinem MQTT-Broker. Siehe A.3. `127.0.0.1` passt nur, wenn er auf demselben Gerät läuft wie Node-RED (bei Docker meist nicht). |
   | Portal-ID | `dvhub` lassen |

   **Zahlen immer ohne Punkt, Komma und Einheit**, also `5000`, nicht `5.000` oder `5000 W`. Sonst steht eine Meldung unter
   dem Baustein, und gesteuert wird nicht.

4. Auf **Fertig** und dann oben rechts auf **Übernahme (Deploy)** klicken.
5. **In DVhub:** *Einstellungen → Anlage verbinden → Anlagenprofil*: Hersteller **„Universal (MQTT-Bridge)“** wählen.
   Unter *MQTT-Bridge (Universal)* die Broker-Adresse mit Benutzer und Passwort eintragen:
   `mqtt://user:pass@192.168.1.10:1883` (`user` und `pass` durch deinen Benutzer und dein Passwort ersetzen). Die Portal-ID bleibt leer. „Bedeutung positiver Netzwerte“ auf
   **„Positiv bedeutet Netzbezug“** stellen und DVhub neu starten.

> **Passwort:** Wer die DVhub-Einstellungen öffnen kann, kann es in der Broker-Adresse lesen. Lege deshalb auf dem
> Broker **einen eigenen Benutzer nur dafür** an und nutze dieses Passwort nirgendwo sonst. Nimm nur Buchstaben und
> Ziffern, denn Zeichen wie `@`, `:` oder `/` stören in der Adresse.

### A.5 Werte prüfen (Steuern ist noch aus)

Unter dem Baustein steht „Nur Anzeige – Netz … W, Akku … %“. Vergleiche in DVhub mit dem Display des Deye und mit dem
Stromzähler:

- **Netz:** Bezug ist positiv, Einspeisung negativ. **Schalte einen großen Verbraucher ein (z. B. einen Wasserkocher)**,
  wenn der Akku nicht ausgleicht: Der Netzwert muss um dessen Leistung steigen.
- **Akku:** Laden ist positiv, Entladen negativ.
- **PV, Verbrauch und Ladestand** passen zum Display.

**Stimmt etwas nicht, das Steuern nicht einschalten.** Zum Netzwert hilft A.7 weiter.

### A.6 Steuern einschalten

1. **Grenzen im Deye setzen:** Lade- und Entladestrom sowie die Abschaltgrenze des Akkus auch im Deye passend
   einstellen. Laut einem Nutzer wirken sie in der Fernsteuerung vielleicht nicht. Ein Schutz des Akkus (BMS) ist
   deshalb Pflicht.
2. Im Baustein **„DVhub darf den Akku steuern“** einschalten, dann **Fertig** und **Übernahme**. Sobald DVhub einen
   Sollwert sendet, prüft der Flow den Watchdog im Deye. Das dauert höchstens 15 Sekunden, der Akku ruht dabei. Danach
   steht unter dem Baustein **„Steuert: Sollwert …“**.
3. **Dabeibleiben und testen:** Gibt DVhub gerade Eigenverbrauch vor (Sollwert nahe 0 W, ab Werk `-40`), einen großen
   Verbraucher ein- und wieder ausschalten, z. B. einen Wasserkocher. Der Akku muss ihn ausgleichen, solange er dafür
   genug Leistung und Ladung hat. Nach etwa einer halben Minute steht der Stromzähler wieder nahe 0 W. Größere
   Sollwerte nimmt DVhub nur an, wenn Netzladen oder Einspeisen aus dem Akku dort freigegeben ist. Beim ersten Mal mit
   kleinen Werten anfangen und am Zähler mitlesen.
4. **Ausfall testen:** Node-RED anhalten. Nach spätestens etwa 30 Sekunden muss der Deye wieder selbst regeln. Je nach
   Firmware steht „Remote Mode“ im Display und muss dann verschwinden. Wenn nicht: Node-RED wieder starten, das Steuern
   ausschalten und uns Bescheid geben.
5. Den ersten Tag öfter nachsehen.

**Rückmeldungen** mit Gerät, Firmware und Ergebnis bitte an support@dvhub.de.

### A.7 Was unter dem Baustein steht

| Anzeige | Bedeutung |
|---|---|
| **Nur Anzeige** | DVhub bekommt die Werte, gesteuert wird nicht. |
| **Steuert: Sollwert …** | DVhub steuert. |
| **Steuert: Einspeisung gesperrt …** | Der Deye speist nichts ein und drosselt dafür bei Bedarf seine PV. |
| **Deye regelt selbst (DVhub gibt nichts vor)** | DVhub sendet seit 90 Sekunden keinen Sollwert, z. B. im Not-Halt. Es gelten die Einstellungen im Deye. Im Dauerbetrieb muss die Sollwert-Wiederholung in DVhub (`schedule.controlKeepaliveMs`, ab Werk 5000) an sein. |
| **DVhub meldet sich nicht (MQTT prüfen)** | Adresse, Benutzer und Passwort des Brokers in Node-RED **und** DVhub prüfen, ebenso die Portal-ID. |
| **Keine Verbindung zum Deye** / **Deye antwortet nicht** | Adresse und Port prüfen, dann Modbus-ID, RS485-Kabel (A/B vertauscht?), „Modbus TCP“ und 9600 Baud im Gateway. |
| **Antwort ist kein Modbus TCP** | Das Gateway steht auf „transparent“ oder einer anderen Betriebsart. |
| **Netzmessung liefert keine Werte** | CT oder Zähler prüfen, danach die andere „Netzmessung“ ausprobieren. |
| **Die Messwerte vom Deye stehen still** | Deye, Gateway und RS485-Kabel prüfen. Gesteuert wird erst wieder mit neuen Werten. |
| **… nur als ganze Zahl eintragen** | Im Formular steht eine Zahl mit Punkt, Komma oder Einheit. |
| **Schreibbefehle kommen beim Deye nicht an** | Lesen klappt, Schreiben nicht. Prüfen, ob das Gateway Schreibbefehle erlaubt und kein anderes Programm denselben Anschluss nutzt. Der Flow versucht es weiter. |
| **Vorgabe vom Deye noch nicht bestätigt** | Steht das nur ein paar Sekunden da, ist alles in Ordnung. |
| **Firmware ohne Fernsteuerung** | Beim Deye-Support nach einem Update fragen. Die Anzeige funktioniert weiter. |
| **Eine andere Steuerung hält den Deye …** | Ein anderes Programm nutzt die Fernsteuerung. Dort ausschalten. |
| **Der Watchdog im Deye zählt nicht** / **… ist stehen geblieben** | Ohne Watchdog wird nicht gesteuert. Neuer Versuch nach 10 Minuten. Firmware prüfen. |
| **Der Akku läuft entgegen der Vorgabe** | Die Steuerung bleibt aus, auch nach einem Neustart. Bitte melden. Erst wenn die Ursache behoben ist: Steuern ausschalten, **Übernahme**, eine Minute warten, wieder einschalten, **Übernahme**. |
| **EINSPEISESPERRE NICHT AKTIV** | DVhub will die Einspeisung sperren, der Flow kann das aber gerade nicht. Der Grund steht dahinter. |

### A.8 So schützt der Flow deine Anlage

- **Er ändert keine gespeicherten Einstellungen im Deye**, nur den Fernsteuer-Block (Register 1100–1115). Der liegt laut
  Nutzerberichten im flüchtigen Speicher (RAM).
- **Er schreibt nur mit Funktionscode 16** (mehrere Register auf einmal). Einzelregister-Schreiben (FC 6) nehmen nicht
  alle Deye-Firmwares an.
- **Er steuert nur, wenn der Watchdog im Deye nachweislich läuft.** Fällt Node-RED oder die Verbindung aus, regelt der
  Deye nach etwa 30 Sekunden wieder selbst.
- **Er frischt den Watchdog nur auf**, wenn alle Messwerte frisch sind und alle Befehle angekommen sind.
- **Untergrenze und Deckel prüft er selbst.** Beim Entladen gibt er dem Deye die Untergrenze zusätzlich vor.
- **Er schaltet die Steuerung aus**, wenn er einen Ausfall der Netzmessung erkennt, alle Messwerte stehen bleiben oder
  der Akku der Vorgabe entgegenläuft.
- **Er merkt sich Einspeisesperre, Deckel und Untergrenze** in einer Datei und auf dem Broker, auch über einen Neustart
  hinweg. Den Sollwert merkt er sich bewusst nicht.
- **Fällt DVhub aus,** bleibt eine aktive Einspeisesperre samt Deckeln und Untergrenze bestehen. Ohne Sperre regelt der
  Deye nach 90 Sekunden wieder selbst. Dann gelten nur noch die Einstellungen im Deye.
- **Er meldet DVhub nur, was beim Deye angekommen ist.** Bis dahin bleibt der alte Wert stehen. Läuft die
  Fernsteuerung nicht, meldet er „kein Wert“.

**Grenzen:**
- **Fällt Node-RED während einer Einspeisesperre ganz aus, endet auch die Sperre.** Dann gelten die Einstellungen im
  Deye. Wer nie einspeisen darf, muss das im Deye selbst einstellen.
- **Auch beim Einschalten, bei einer Störung oder im Modus „Nur Anzeige“** kann der Flow die Sperre nicht zuverlässig
  umsetzen. Die Anzeige unter dem Baustein zeigt, ob sie gerade aktiv ist.
- **Gesperrt und gedrosselt wird nur die PV am Deye.** Andere PV-Anlagen im Haus regelt der Flow nicht.
- **Im Netz-Modus regelt der Deye selbst** (Einspeisesperre oder Einspeisegrenze). Der Flow prüft dann Untergrenze und
  Entladedeckel nur alle paar Sekunden. Reicht es nicht anders, darf der Akku dort auch mit mehr als dem eingestellten
  Ladedeckel laden, damit nichts eingespeist wird. Deshalb muss der Ladestrom auch im Deye begrenzt sein.
- **Der Flow regelt etwa alle 3 Sekunden.** Kurze Sprünge im Verbrauch gehen so lange ins Netz oder kommen von dort.

### A.9 Aktualisieren oder entfernen

- **Aktualisieren:** Die eigenen Einträge notieren, den alten Reiter und den Subflow „DVhub ⇄ Deye“ löschen, die neue
  Datei importieren, wieder ausfüllen und **Übernahme** klicken.
- **Entfernen:** Zuerst in DVhub eine aktive Einspeisesperre aufheben. Dann „DVhub darf den Akku steuern“ ausschalten,
  **Übernahme** klicken und eine Minute warten. Danach den Reiter und den Subflow löschen und noch einmal
  **Übernahme** klicken.

### A.10 Welche MQTT-Nachrichten der Flow nutzt

Zur Fehlersuche kannst du sie mit einem Programm wie MQTT Explorer ansehen. `dvhub` ist dabei die Portal-ID. **Bitte nur
lesen:** Nachrichten unter `W/` sind Steuerbefehle.

| Nachricht (Topic) | Richtung | Inhalt |
|---|---|---|
| `N/dvhub/system/0/…` | Node-RED → DVhub | Messwerte, etwa alle 3 Sekunden als `{"value": 1234}`. `null` heißt „kein Wert“, nicht 0. |
| `N/dvhub/settings/0/…` | Node-RED → DVhub | Vorgaben, die der Deye bestätigt hat, sonst `null` |
| `W/dvhub/settings/0/…` | DVhub → Node-RED | Vorgaben, z. B. Sollwert, Entladegrenze und Einspeisesperre |
| `R/dvhub/keepalive` | DVhub → Node-RED | Lebenszeichen, normalerweise alle 30 Sekunden |
| `dvhub-deye/dvhub/merker` | Node-RED → Broker | gemerkte Sperre, Deckel und Untergrenze für den nächsten Neustart (auf dem Broker gespeichert, „retained“) |

Befehle, die der Broker als „retained“ noch einmal sendet, führt der Flow nicht aus. Die genaue Beschreibung steht in
[Teil B, Kapitel 3](#3-der-schnittstellen-vertrag).

**DVhub zeigt keine Werte?**
- **Keine `N/`-Nachrichten:** Adresse, Benutzer, Passwort und Portal-ID in Node-RED prüfen.
- **Kein `R/dvhub/keepalive`:** In DVhub die Broker-Adresse, den Hersteller „Universal (MQTT-Bridge)“ und die Portal-ID
  prüfen. Danach DVhub neu starten.
- **Beides ist da:** Steht bei den Messwerten `null`, liest Node-RED den Deye nicht richtig. Der Grund steht unter dem
  Baustein (A.7).

### A.11 Woher die Registerangaben stammen

- **Messwerte:** Deye-Protokoll V105. Das Akku-Vorzeichen (Register 590: + = Entladen) und die Netzregister 622–624 sind
  mit anderen Projekten abgeglichen. Die Nennleistung (Register 20/21) stammt aus
  [ha-solarman](https://github.com/davidrapan/ha-solarman).
- **Watchdog:** [Test an einem SUN-12K-SG04LP3](https://github.com/davidrapan/ha-solarman/pull/978) vom 23.11.2026. Er
  zählt nur nach `1100 = 0 → 1101 → 1100 = 1`.
- **Vorzeichen der Vorgaben:** ein übersetztes EMS-Dokument und Messbilder eines SUN-12K-SG04LP3 im
  [Akkudoktor-Forum](https://akkudoktor.net/t/remote-control-mode-von-deye-hybrid-wr-modbusregister-1100ff/38182):
  1109 + = Entladen, 1111 + = Netzbezug. Dort steht auch, dass 1115 nicht über 999 liegen darf.

Quelltext: [node-red/src/kern.js](node-red/src/kern.js), geprüft mit `dvhub/test/deye-nodered-flow.test.js`.

---

## Teil B — Eigene Bridge bauen

Für alle, die ihren Deye schon über Node-RED steuern oder ein Gerät nutzen, das der fertige Flow nicht unterstützt.
Teil B beschreibt die Schnittstelle zu DVhub und was eine eigene Bridge können muss.

---

## 1. Funktionsprinzip

DVhub steuert Speichersysteme normalerweise über einen Victron-GX (MultiPlus/Ekrano). Neben
Modbus spricht DVhub dafür auch das **Venus-OS-MQTT-Protokoll**: Messwerte kommen als
`N/...`-Topics herein, Steuerbefehle gehen als `W/...`-Topics hinaus, ein Keepalive läuft über
`R/...`-Topics.

Genau diese Schnittstelle bildet deine Node-RED-Instanz nach. DVhub „denkt", es spricht mit
einem GX — tatsächlich übersetzt Node-RED alles von und zur Deye:

```
+------------+  MQTT (Venus-Konvention)   +------------+    Modbus o. ä.     +-----------+
|   DVhub    | - W/deye1/... (Befehle) -> |  Node-RED  | ----- Befehle ----> |   Deye    |
| EOS / DV / | <- N/deye1/... (Werte) --- |  (Bridge)  | <--- Messwerte ---- | Hybrid-WR |
| Leitstand  | - R/deye1/keepalive -----> |            |                     |  + Akku   |
+------------+ (über euren MQTT-Broker)   +------------+                     +-----------+
```

**Was danach funktioniert:** der komplette DVhub-Funktionsumfang — Leitstand, Historie/
Auswertungen, PV-/Last-Prognosen, EOS-Optimierung und Direktvermarktungs-Steuerung (Pro) —
ohne eine Zeile Änderung an DVhub.

**Was du dafür baust** (ohne den fertigen Flow aus Teil A): einen Node-RED-Flow mit fünf Bausteinen (Kapitel 5). Der anspruchsvollste
Teil ist die Übersetzung des Netz-Sollwerts in Deye-Befehle (Kapitel 6) — dort steckt die
eigentliche Ingenieursarbeit.

---

## 2. Voraussetzungen

- **DVhub** ab Version 1.0 (installiert nach Standard-Anleitung)
- **MQTT-Broker** im LAN (z. B. Mosquitto; kann auf demselben Host wie Node-RED laufen)
- **Node-RED** mit funktionierender Deye-Anbindung: du kannst heute schon
  - SoC, Batterie-Leistung, PV-Leistung und **Netz-Leistung je Phase** auslesen und
  - Lade-/Entladeleistung der Deye aktiv vorgeben (z. B. über die Modbus-Register eures Modells)
- **Netz-Messung am Hausanschluss** (Deye-CT/-Meter) — ohne Messung am Netzverknüpfungspunkt
  kann der Sollwert-Regler (Kapitel 6) nicht arbeiten
- Für EOS-Optimierung und DV-Steuerung: **DVhub-Pro-Lizenz** (Anzeige/Historie laufen auch ohne)

---

## 3. Der Schnittstellen-Vertrag

### 3.1 Grundregeln

- **Payload-Format:** immer JSON `{"value": <Zahl>}` — z. B. `{"value": 57.4}`. Nackte Zahlen
  (`57.4`) liest DVhub ebenfalls — vertraut wird aber auf das JSON-Format, denn nur es kann
  `null` (= „kein Wert", nicht „0 W") eindeutig übertragen. Alles andere (leer, `unavailable`,
  Text) wird ignoriert **und im Log gemeldet** (`[MQTT] Payload für <topic> nicht verwertbar`),
  statt stillschweigend zu verschwinden.
- **Portal-ID:** frei wählbar, in dieser Anleitung `deye1` (in DVhub und Node-RED identisch!)
- **Frische-Regel (wichtig!):** DVhub verwirft Werte, die älter als **90 Sekunden** sind
  (3 x Keepalive-Intervall). Publiziere jeden Messwert daher **mindestens alle 30 s**,
  besser **alle 5-10 s** oder bei Änderung.
- **Kein `retain` nötig:** DVhub ignoriert vom Broker wiederholte Retained-Nachrichten
  bewusst (ein Replay alter Werte ist kein Beweis, dass die Anlage lebt). Die Startwerte
  nach einem DVhub-Neustart kommen automatisch über das Keepalive: DVhub sendet sofort
  `R/deye1/keepalive`, deine Bridge antwortet mit einer Voll-Publikation (3.5).
  Gesetztes `retain` schadet nicht — es bringt nur nichts.
- **QoS:** 0 genügt.

### 3.2 Messwerte: Node-RED an DVhub (Pflicht-Topics)

| Topic | Bedeutung | Einheit | Vorzeichen |
|---|---|---|---|
| `N/deye1/system/0/Dc/Battery/Soc` | Akku-Ladestand | % (0-100) | — |
| `N/deye1/system/0/Dc/Battery/Power` | Akku-Leistung | W | **positiv = Laden**, negativ = Entladen |
| `N/deye1/system/0/Dc/Pv/Power` | PV-Leistung (DC/MPPT) | W | immer >= 0 |
| `N/deye1/system/0/Ac/Grid/L1/Power` | Netzleistung Phase 1 | W | **positiv = Netzbezug**, negativ = Einspeisung |
| `N/deye1/system/0/Ac/Grid/L2/Power` | Netzleistung Phase 2 | W | wie L1 |
| `N/deye1/system/0/Ac/Grid/L3/Power` | Netzleistung Phase 3 | W | wie L1 (einphasig: L2/L3 = 0 publizieren) |
| `N/deye1/system/0/Ac/Consumption/L1/Power` | Hausverbrauch Phase 1 | W | immer >= 0 |
| `N/deye1/system/0/Ac/Consumption/L2/Power` | Hausverbrauch Phase 2 | W | immer >= 0 |
| `N/deye1/system/0/Ac/Consumption/L3/Power` | Hausverbrauch Phase 3 | W | immer >= 0 |

Optional (nur wenn AC-gekoppelte PV existiert): `N/deye1/system/0/Ac/PvOnGrid/L1..L3/Power`.
**Tipp:** Ohne AC-PV diese drei Topics einfach mit `0` publizieren — sonst tauchen (harmlose,
aber verwirrende) Lesefehler für die AC-PV-Punkte im DVhub-Status auf.

### 3.3 Einstellungs-Spiegel: Node-RED an DVhub (Readback)

DVhub liest seine eigenen Sollwerte zur Kontrolle zurück. Publiziere nach **jedem** empfangenen
Schreibbefehl (3.4) den angenommenen Wert auf dem zugehörigen `N/`-Topic zurück — und beim
Start einmal die Ist-Werte:

| Topic | Spiegel von |
|---|---|
| `N/deye1/settings/0/Settings/CGwacs/AcPowerSetPoint` | Netz-Sollwert |
| `N/deye1/settings/0/Settings/CGwacs/BatteryLife/MinimumSocLimit` | SoC-Untergrenze |

### 3.4 Steuerbefehle: DVhub an Node-RED (diese Topics abonnieren)

| Topic | Bedeutung | Wertebereich / Semantik |
|---|---|---|
| `W/deye1/settings/0/Settings/CGwacs/AcPowerSetPoint` | **Netz-Sollwert** — das zentrale Steuersignal | W. **Positiv = gewünschter Netzbezug, negativ = gewünschte Einspeisung** am Hausanschluss. Beispiel: `-2000` = „speise 2 kW ins Netz ein". Siehe Kapitel 6. |
| `W/deye1/settings/0/Settings/CGwacs/MaxDischargePower` | Entladeleistungs-Deckel | W. `0` = Entladen gesperrt, größer `0` = Deckel in W, `-1` = unbegrenzt |
| `W/deye1/settings/0/Settings/CGwacs/BatteryLife/MinimumSocLimit` | SoC-Untergrenze | % (z. B. `20` = nicht unter 20 % entladen) |
| `W/deye1/settings/0/Settings/SystemSetup/MaxChargeCurrent` | Ladestrom-Deckel | A. `-1` = unbegrenzt. Bei der Deye ggf. in Ladeleistung umrechnen (A mal Batteriespannung) |
| `W/deye1/settings/0/Settings/CGwacs/OvervoltageFeedIn` | DC-PV-Überschuss einspeisen (DV-Vermarktung) | `0/1` — optional; wenn nicht abbildbar: annehmen + zurückspiegeln |
| `W/deye1/settings/0/Settings/CGwacs/PreventFeedback` | AC-PV-Einspeisung unterbinden | `0/1` — optional; wie oben |

### 3.5 Keepalive und Nachforderung: DVhub an Node-RED

| Topic | Verhalten deiner Bridge |
|---|---|
| `R/deye1/keepalive` (alle 30 s, leerer Payload) | Antwort: **alle** `N/`-Topics einmal frisch publizieren — **einschließlich der Settings-Readbacks aus 3.3** (sie sind Teil der Voll-Publikation; nur bei Bridge-Start zu publizieren reicht nicht). Zusätzlich: **Watchdog füttern** (Kapitel 7) |
| `R/deye1/<beliebiger N-Pfad>` | DVhub fordert genau diesen Wert nach: das entsprechende `N/`-Topic sofort publizieren |

---

## 4. DVhub konfigurieren

**Schritt 1 — Herstellerprofil „Universal (MQTT-Bridge)" wählen.** In den DVhub-Einstellungen
unter *Anlage verbinden → Anlagenprofil* den Hersteller auf **„Universal (MQTT-Bridge)"**
stellen (Profil `hersteller/bridge-mqtt.json` — die offizielle Universal-Schnittstelle für
alle nicht nativ unterstützten Wechselrichter). In der Gruppe *MQTT-Bridge (Universal)*
konfigurieren:

- **Portal-ID (Topic-Namensraum):** `deye1` — muss exakt der Portal-ID entsprechen, unter der
  deine Bridge publiziert. Leer gelassen gilt der Profil-Standard `dvhub`; dann müssen die
  Topics deiner Bridge `N/dvhub/…` heißen.
- **MQTT-Broker-URL:** z. B. `mqtt://192.168.x.x:1883`. Leer gelassen wird
  `mqtt://<Anlagenadresse>:1883` verwendet — dann trägst du im Feld „Anlagenadresse" die
  Broker-IP ein.

Ein Datei-Edit ist nicht mehr nötig. (Bestands-Setups, die den früheren Weg — `victron.json`
mit `"transport": "mqtt"` — nutzen, laufen unverändert weiter; für Neueinrichtungen ist das
Universal-Profil der offizielle Weg.)

**Schritt 2 — Vorzeichen-Konvention setzen.** In den DVhub-Einstellungen
(*Grundsystem: „Bedeutung positiver Netzwerte"*) auf **„Positiv bedeutet Netzbezug"**
(`grid_import`) stellen — passend zur Tabelle 3.2.

**Schritt 3 — DVhub neu starten** (Einstellungen: Neustart, oder
`systemctl restart dvhub`). Im Log erscheint `Transport initialisiert: mqtt` und
`[MQTT] Verbunden mit mqtt://...`.

---

## 5. Der Node-RED-Flow — fünf Bausteine

1. **Werte-Publisher.** Ein Inject-Node (alle 5-10 s) triggert das Publizieren aller Topics aus
   3.2 aus deinen vorhandenen Deye-Reads. Function-Node formt `{"value": ...}`, MQTT-out mit
   `retain: true`.
2. **Keepalive-Responder.** MQTT-in auf `R/deye1/#`: bei `keepalive` alle Werte publizieren,
   bei anderen `R/`-Pfaden das jeweilige `N/`-Topic. Jede empfangene Keepalive-Nachricht
   setzt außerdem den Watchdog-Timer zurück (Baustein 5).
3. **Befehls-Handler.** MQTT-in auf `W/deye1/#`: JSON parsen, nach Topic verzweigen
   (Switch-Node), Wert an die Deye-Steuerlogik übergeben **und sofort auf das
   `N/`-Spiegel-Topic zurückpublizieren** (3.3).
4. **Sollwert-Regler.** Die Übersetzung `AcPowerSetPoint` in Deye-Lade-/Entladebefehle
   (Kapitel 6).
5. **Watchdog.** Trigger-Node: wenn **90 s** weder Keepalive noch ein `W/`-Befehl ankam:
   Failsafe auslösen (Kapitel 7).

---

## 6. Der Sollwert-Regler (das Herzstück)

`AcPowerSetPoint` ist **kein** Batteriebefehl, sondern ein **Regelziel am Hausanschluss**:
„Sorge dafür, dass am Netzverknüpfungspunkt genau X Watt fließen." Ein Victron regelt das
intern — deine Bridge muss es für die Deye nachbilden:

**Regelschleife (alle 2-5 s):**

```
Netz_Ist      = L1 + L2 + L3                 (aus der Deye-CT-Messung, positiv = Bezug)
Fehler        = Netz_Ist - Setpoint          (positiv = zu viel Netzbezug)
Batterie_Soll = Batterie_Ist + Fehler        (positiv = mehr entladen bzw. weniger laden)
```

`Batterie_Soll` größer 0: Entladeleistung vorgeben (bis zum aktuellen
`MaxDischargePower`-Deckel). `Batterie_Soll` kleiner 0: Ladeleistung vorgeben. Danach
begrenzen (Sättigung): Wechselrichter-Nennleistung, `MaxDischargePower`, `MinimumSocLimit`
(SoC an der Untergrenze bedeutet Entladen = 0), Ladeschluss bei 100 %.

**Beispiel:** Setpoint `-2000` (2 kW einspeisen), Haus verbraucht 800 W, PV liefert 1.200 W.
Die Batterie muss zusätzlich rund 1.600 W entladen, damit am Zähler -2.000 W stehen.

**Praxis-Tipps:**

- Sanft nachführen (z. B. nur 50-70 % des Fehlers pro Zyklus aufschalten) — verhindert
  Aufschwingen gegen die Deye-interne Regelung.
- Totband von +/- 25 W, damit der Regler bei Messrauschen nicht zappelt.
- Typische Werte im Betrieb: DVhub schreibt den Setpoint zyklisch neu (auch unverändert —
  das ist das Keepalive-Verhalten des Steuerpfads); beim Negativpreis-Schutz z. B. `-40`
  (nahe Null-Einspeisung), im Arbitrage-Betrieb auch große negative Werte.

---

## 7. Sicherheit — Pflichtprogramm

1. **Watchdog (MUSS):** 90 s ohne Keepalive **und** ohne `W/`-Befehl: Deye in den sicheren
   Eigenverbrauchs-Modus schalten (Selbstverbrauch, keine erzwungene Netzeinspeisung/-ladung).
   DVhubs eigene Schutzmechanismen (Not-Halt, Watchdogs) enden an der Bridge — dieser
   Fallback ersetzt sie auf der Anlagenseite.
2. **Backstop-Limits im Wechselrichter (MUSS):** Maximale Lade-/Entladeleistung und absolute
   SoC-Untergrenze **zusätzlich in der Deye selbst** konfigurieren. Ein Fehler im Flow darf
   physikalische Grenzen nie erreichen.
3. **Jeden Befehl umsetzen oder ehrlich spiegeln:** Was die Bridge nicht abbilden kann
   (z. B. `OvervoltageFeedIn`), nimmt sie an und spiegelt es zurück — aber dokumentiere für
   dich, dass es wirkungslos ist. Niemals Befehle stillschweigend verwerfen, die die
   Batteriesteuerung betreffen.
4. **Netzbetreiber-Vorgaben** (Einspeiselimit am Anschluss) gehören als hartes Limit in den
   Regler (Kapitel 6), nicht nur in DVhub.

---

## 8. Inbetriebnahme und Abnahme

**Reihenfolge: erst beobachten, dann steuern.**

1. **Bridge-Werte prüfen** (vor der DVhub-Umstellung):
   `mosquitto_sub -h <broker> -t 'N/deye1/#' -v` — alle Pflicht-Topics erscheinen, Werte
   plausibel, Vorzeichen laut 3.2 (Netzbezug positiv! Akku-Laden positiv!).
2. **DVhub umstellen** (Kapitel 4) und neu starten. Leitstand öffnen: SoC, PV, Netz- und
   Akku-Leistung erscheinen und bewegen sich live.
3. **Frische-Test:** Bridge 3-4 Minuten pausieren. DVhub behandelt die Werte nach 90 s intern
   als veraltet (Fehlerzähler steigt) und meldet die Verbindung nach spätestens ~3 Minuten
   als gestört. Bridge wieder starten: erholt sich von selbst, ohne DVhub-Neustart.
4. **Erster Steuer-Smoke-Test (harmlos):** In DVhub die SoC-Untergrenze ändern. Der Befehl
   kommt auf `W/.../MinimumSocLimit` in Node-RED an, die Deye übernimmt, der Readback
   erscheint in DVhub.
5. **Sollwert-Test (beaufsichtigt!):** Manuell einen moderaten Setpoint schreiben (z. B.
   `-500`) und am Zähler prüfen, dass sich der Netzfluss auf etwa -500 W einregelt. Danach
   `0` (Null-Austausch) prüfen.
6. **Watchdog-Test:** DVhub stoppen. Nach 90 s muss die Deye im Eigenverbrauchs-Fallback sein.
7. **24-h-Beobachtung** mit aktivierter Optimierung, bevor die Anlage unbeaufsichtigt läuft.

---

## 9. Fehlersuche

| Symptom | Wahrscheinliche Ursache |
|---|---|
| DVhub zeigt keine Werte | Portal-ID stimmt nicht überein (Profil vs. Topics); Broker-Adresse falsch; im Log fehlt `[MQTT] Verbunden...` |
| Werte erscheinen, frieren aber ein | Bridge publiziert seltener als alle 30 s — die Frische-Regel schlägt zu; Publisher-Intervall verkürzen |
| Netzleistung mit falschem Vorzeichen / Autarkie unsinnig | Vorzeichen-Konvention: Topics müssen „positiv = Bezug" liefern **und** DVhub muss auf „Positiv bedeutet Netzbezug" stehen |
| Steuerbefehle kommen nicht an | `W/deye1/#` nicht abonniert; DVhub-Steuerung noch nicht aktiv (Pro-Lizenz? Steuerpfad in den Einstellungen aktiviert?) |
| Setpoint wird geschrieben, Anlage reagiert kaum | Der Regler aus Kapitel 6 begrenzt zu früh (MaxDischargePower? SoC-Grenze? Deye-interne Limits?) |
| Anlage pendelt / schwingt | Regelzyklus zu aggressiv — Dämpfung erhöhen, Totband einführen |

---

## 10. Grenzen dieser Anbindung

- **Victron-Gerätealarme** (VE.Bus-/BMS-Alarmregister) gibt es hier nicht — Deye-Alarme können
  stattdessen als **MQTT-Kacheln** ins Family-Dashboard geholt werden (Einstellungen:
  Integrationen, MQTT-Kacheln).
- **Geräte-Discovery/Meter-Scan** in DVhub sind Modbus-Funktionen und bleiben ungenutzt.
- Die Qualität der Regelung (Kapitel 6) bestimmt die Qualität der Optimierung: EOS plant
  viertelstundengenau — ein träger oder stark gedeckelter Regler verschenkt Erlöse.
- Diese Anleitung ist **end-to-end getestet** (2026-07-04, DVhub 1.0 auf Debian-13-LXC gegen
  eine vertragskonforme Bridge-Simulation): Messwerte, Steuerbefehle inkl. Readback,
  Keepalive/Nachforderung, Frische-Erkennung (Verbindung nach ~3 min als gestört gemeldet)
  und Selbst-Erholung. Die Deye-seitige Befehlsumsetzung hängt vom Modell
  (z. B. SUN-...K-SG0xLP3) und eurer bestehenden Node-RED-Basis ab.

---

*Fragen oder Unterstützung beim Bridge-Flow: support@dvhub.de*
