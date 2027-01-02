# Growatt SPH (Speicher-Block 1000+) — Anzeige, Abregelung und eingeschränkte Akku-Steuerung (Beta)

Stand 01.01.2027. Profil `growatt-sph` (`dvhub/hersteller/growatt-sph.json`).

**Anzeige, Abregelung und eingeschränkte Akku-Steuerung — Akku-Steuerung am Gerät ungeprüft (Beta)** (Stand
06.12.2026). DVhub liest die Anlage, regelt für Direktvermarktung und Negativpreis-Schutz ab und schaltet für den Akku
die Betriebsart um (siehe [Akku-Steuerung](#akku-steuerung-eingeschränkt-beta)): Netzladen und Entladen ins Netz nach
EOS-Plan gehen, eine Regelung auf den Netz-Sollwert und „Akku halten“ nicht. Ladestrom, Min-SoC und Entladegrenze
schreibt DVhub nicht. Es ist `"beta": true`: auf „stable“ und „dev“ wählbar, in
der Liste mit „(Beta)“ gekennzeichnet und an keinem Gerät getestet.

**Für die Akku-Steuerung gibt es bei diesem Profil keinen eigenen Schalter.** Wer das Profil wählt, erlaubt DVhub, den
Akku zu steuern, sobald ein Plan, eine Zeitplan-Regel oder eine Handeingabe anliegt.

## Abregelung (Beta)

Bei einer Sperre (Direktvermarkter, Negativpreis-Schutz) schaltet DVhub die PV nicht hart ab, sondern regelt die
Wechselrichterleistung so, dass am Netzpunkt etwa 50 W bezogen werden: Haus und Akku bleiben versorgt, eingespeist wird
nichts. Der Regler greift, sobald trotz Sperre eingespeist wird (drei Messungen in Folge) oder der Akku fast voll ist
(SoC ≥ 95 %). Vor dem ersten Write liest DVhub den Wert, der am Gerät steht, und sichert ihn (übersteht Neustarts).
Eine Grenze des Kunden (z. B. 70 %) bleibt die Obergrenze des Reglers. Bei der Freigabe, nach einem Neustart ohne
Sperre und beim Not-Halt stellt DVhub genau den gesicherten Wert zurück. Geschrieben wird nur bei einer Änderung ab 1 %
oder spätestens alle 5 Minuten, damit der Gerätespeicher geschont wird. Die feste Einspeisegrenze aus „Meine Anlage“
läuft bei diesem Profil nicht über diesen Regler.

| Register | Inhalt | Regler | Freigeben |
|---|---|---|---|
| Holding 3 Active Power Rate | 0–100 %, 255 = unbegrenzt, FC 06 ([SPEC]/[DECOMP]) | 1–100 % | gesicherter Kundenwert |

Belegt nur aus Referenzimplementierung und Community. Die ShineWiFi-Cloud kann Werte zurücksetzen; dann regelt DVhub
im nächsten Takt nach.

**Feldtest (Beta, bitte mit Rückmeldung):**

1. Vorher am Gerät bzw. in der App notieren, was als Wirkleistungsgrenze eingestellt ist.
2. „Aktive Anlagensteuerung (DV-Schnittstelle)“ muss an sein (Werkseinstellung des Profils). Im Leitstand
   (erweiterte Ansicht) unter „Abregelung testen (Feldtest)“ eine Dauer wählen (z. B. 5 min) und „Direktvermarkter
   testen“ drücken. Der Test läuft über den echten Abregel-Weg und endet nach der Zeit von selbst.
3. Prüfen: Die Einspeisung am Netzpunkt geht gegen 0 W, Haus und Akku laufen weiter. Im Protokoll stehen
   `zero_feedin_saved` (Kundenwert gesichert) und die Regler-Writes. `zero_feedin_save_failed` heißt: der Kundenwert war
   nicht lesbar, DVhub regelt dann gar nicht.
4. Nach Testende: `zero_feedin_restored`, und am Gerät steht wieder der Wert aus Schritt 1.
5. Zusätzlich einmal während des Tests DVhub neu starten: Nach dem Start stellt DVhub den Kundenwert zurück
   (`restored_after_restart`).

**Schwächste Beleglage aller Beta-Profile:** Für den Speicher-Block gibt es keine Herstellerdoku. Alle Register
stammen aus einer Referenzimplementierung (Plexlog) und aus Community-Integrationen (evcc, Node-RED).

**Gerätekennung (Plausibilitätsprüfung):** Growatt hat kein Kennungsregister. Vor dem ersten Write prüft DVhub wie
Plexlog, ob an der erwarteten Stelle etwas Sinnvolles steht: Input 37 (Netzfrequenz, 0,01 Hz) muss 47–53 oder 57–63 Hz
zeigen. Ein fremdes Gerät liefert dort so gut wie nie eine Netzfrequenz. Steht das Gerät still (0 Hz), schreibt DVhub
nichts und liest jede Minute neu, gemeldet wird das einmal (`inverter_not_supported`). Die Prüfung erkennt den
Hersteller, nicht Familie oder Firmware.

## Geräte

Growatt hat drei Registerfamilien, die nicht vermischt werden dürfen. Darum trägt die Profil-ID die Familie.

| Geräte | Registerfamilie | Passt? |
|---|---|---|
| SPH 3000–6000TL BL-UP (1-phasig), SPH 4000–10000TL3 BH-UP (3-phasig) | Speicher-Block 1000+ | ja |
| SPA (AC-gekoppelt) | laut Community derselbe Block | ungeprüft; PV-Wert dort 0 |
| MIN TL-XH, MOD/MID TL3-XH | Block 3000+ | **nein**, eigenes Profil nötig |
| MIN TL-XH2, WIT | Block 30000+ | **nein**, eigenes Profil nötig |
| Growatt-Zähler/CT am Netzanschluss | — | Pflicht für Netz und Hauslast |

## Anschluss

- Der Wechselrichter spricht Modbus RTU (RS485, 9600 Baud, 8N1). Empfohlen: ein **RS485-Ethernet-Gateway
  im Modus „Modbus TCP“**, Port **502**, Unit-ID = Modbus-Adresse des Wechselrichters
  (Werkseinstellung **1**).
- Anlagenadresse in DVhub = IP des Gateways.
- Shine-Sticks (ShineWiFi, ShineLAN) senden an die Growatt-Cloud und bieten in der Regel kein lokales Modbus TCP (je
  Modell und Firmware verschieden, ungeprüft). Ein Stick mit fremder Firmware, die Modbus TCP spricht, geht ebenso.
- Teilt sich das Gateway den RS485-Bus mit einem anderen Master (z. B. Datenlogger), kann es Kollisionen geben.
- Ein RS485-Gateway im **Durchreiche-Modus** (transparent, „RTU over TCP“) geht seit E12: im Profil
  (`/etc/dvhub/hersteller/growatt-sph.json`) unter `victron` `"framing": "rtu-over-tcp"` und `"port"` = Port des
  Gateways ergänzen. Dann darf nur DVhub am Gateway fragen (keine zweite Verbindung, kein zweiter Master am Bus). Am
  Gerät ungeprüft; Einzelheiten in `docs/HERSTELLERPROFIL-MIGRIEREN.md` §6.

## Was gelesen wird

Alle Register FC 04 (Input), 32-bit-Werte High-Wort zuerst, Leistungen in 0,1 W.

| Wert | Register | Typ | Umrechnung in DVhub | Beleg |
|---|---|---|---|---|
| Netz | 1021–1022 „AC power to user“ minus 1029–1030 „AC power to grid“ | je U32, 0,1 W | Differenz × 0,1 (+ = Bezug) | [DECOMP] Plexlog, [COMM] evcc (1021 × 0,1 und 1029 × −0,1) |
| PV gesamt | 1–2 „Ppv“ | U32, 0,1 W | × 0,1 | [COMM] evcc; Growatt-Protokoll V1.24 (Auszug); Plexlog summiert stattdessen die MPPT |
| Akku-Leistung | 1011–1012 „Charge power“ minus 1009–1010 „Discharge power“ | je U32, 0,1 W | Differenz × 0,1 (+ = Laden) | [DECOMP] Plexlog, [COMM] evcc (1009 × 0,1 − 1011 × 0,1 bei + = Entladen) |
| SoC | 1014 | U16, 1 % | unverändert | [DECOMP] Plexlog, [COMM] evcc |
| Hauslast | 1037–1038 „Total power to load“ | U32, 0,1 W **angenommen** | × 0,1; ohne Wert Energiebilanz | [COMM] Node-RED-Registerliste; nicht in Plexlog, nicht in evcc |

Vorzeichen in DVhub: Netz + = Bezug, Akku + = Laden. Growatt liefert Netz und Akku als zwei vorzeichenlose Beträge;
das Vorzeichen entsteht erst aus der Differenz. Fehlt einer der beiden Werte, ist die Differenz unbekannt.

**Hauslast mit Rückfall:** DVhub liest 1037. Liefert das Register einen Fehler oder „kein Wert“, rechnet DVhub die
Last in diesem Takt aus der Energiebilanz (PV + Bezug − Einspeisung − Akku). Die Skala 0,1 W ist eine Annahme (wie
alle übrigen Leistungen des Blocks); eine ESPHome-Konfiguration liest das Register ohne Faktor. Holding-Register 1037
(FC 03) ist der CT-Modus, nicht die Last.

**„Kein Wert“:** Growatt nennt keinen Sentinel. DVhub behandelt vorsorglich U32 0xFFFFFFFF und U16 0xFFFF als „kein
Wert“. Beim Netz gilt das als Zählerfehler; die Hauslast wird dann nicht gerechnet.

Quellen (abgerufen 18.11.2026): evcc
[growatt-hybrid.yaml](https://github.com/evcc-io/evcc/blob/master/templates/definition/meter/growatt-hybrid.yaml),
[8none1/growatt_sph_nodered registers.md](https://github.com/8none1/growatt_sph_nodered/blob/main/registers.md),
Growatt „Modbus RTU Protocol II“ V1.24 (Spiegel im Repo [johanmeijer/grott](https://github.com/johanmeijer/grott)),
Plexlog-Treiber `GrowattProtocollA` als Strukturhinweis (nur gelesen, kein Code übernommen).

## Akku-Steuerung (eingeschränkt, Beta)

### Erster Weg: VPP-Fernsteuerung (befristet)

Meldet das Gerät in Holding 30099 das VPP-Protokoll (200–299), steuert DVhub darüber. **Am Gerät ungeprüft.**

| Register | Inhalt | Gespeichert | DVhub schreibt | Freigabe |
|---|---|---|---|---|
| 30100 Freigabe | 0/1 | ja | 1, nur wenn es anders steht | gesicherter Wert |
| 30407 Fernsteuerung | 0/1 | nein | 1 | 0 |
| 30408 Dauer | Minuten | nein | 5, alle 2 min erneuert | — |
| 30409 Leistung | −100…+100 % (+ Laden) | nein | Rate wie unten | — |
| 30410 Netzladen | 0/1 | ja | 1, nur zum Laden und wenn es 0 ist | gesicherter Wert |

- **Rückfall:** Bleibt DVhub weg, endet der Befehl nach höchstens 5 Minuten. 30100 (und ggf. 30410) bleiben dann auf 1. Bei einem
  anderen Growatt-Modell (MIN TL-XH) ruhte der Akku mit 30100 = 1 ohne Befehl fast ganz, bis 30100 wieder 0 war. Ob der SPH das auch tut,
  ist offen. DVhub räumt beim nächsten Start auf.
- Ob erneutes Schreiben die Dauer neu startet, belegt keine Quelle. Jede Erneuerung schreibt Dauer, Leistung und 30407 = 1; ist die
  Fernsteuerung aus, geht sie dadurch wieder an. DVhub schaltet sie dafür nie aus.
- Ladegrenze (`chargeStopSocPct` unter 100): Die VPP-Befehle kennen sie nicht. DVhub gibt beim Erreichen frei; die PV kann den
  Akku danach im Eigenverbrauch weiter laden. Ist DVhub weg, gilt nur der Rückfall nach 5 Minuten. Wieder geladen wird erst 3 % unter der Grenze.
- Antwortet das Gerät auf 30099 gar nicht (auch nach zweimal Nachfragen) oder mit einem Fehler, gelten die Zeitfenster.
- Eine aktive Fernsteuerung (30407 ≠ 0) gehört einem anderen: DVhub übernimmt dann nicht. Kunden-Zeitfenster sperren die Übernahme
  wie unten.

Quellen (abgerufen 01.01.2027): Growatt „VPP Communication Protocol“ V2.03,
[0xAHA/Growatt_ModbusTCP](https://github.com/0xAHA/Growatt_ModbusTCP),
[wills106/homeassistant-solax-modbus](https://github.com/wills106/homeassistant-solax-modbus).

### Sonst: Zeitfenster

**Am Gerät ungeprüft.** Quelle ist allein die Herstellerdoku Growatt „Inverter Modbus RTU Protocol II“ V1.24 (Spiegel
<https://github.com/johanmeijer/grott/raw/master/documentatie/Growatt-Inverter-Modbus-RTU-Protocol-II-V1-24-English-new.pdf>),
S. 6/7 (FC 03/06/16) und S. 29–33 (Speicher-Block). Die Betriebsart (Holding 1044) ist dort nur lesbar; umgeschaltet
wird über Zeitfenster. Einen Leistungs-Sollwert in W und einen Watchdog gibt es nicht. Deshalb steuert DVhub mit
Betriebsarten statt einer Regelung auf den Netzpunkt:

| Sollwert | Betriebsart | Register (FC 16) |
|---|---|---|
| über +300 W (Netzladen) | Battery First mit Netzladen | 1090 Laderate %, 1091 Stop-SoC (100), 1092 AC charge = 1; Fenster 1100–1102 = 00:00–23:59, an |
| unter −300 W (Entladen ins Netz) | Grid First | 1070 Entladerate %, 1071 Stop-SoC = Entlade-Boden; Fenster 1080–1082 = 00:00–23:59, an |
| dazwischen, „Akku halten“ | Load First (Eigenverbrauch) | eigenes Fenster aus (Block 1100–1102 bzw. 1080–1082, letztes Register = 0) |

- **Raten in 10-%-Schritten**, gerechnet gegen `optimizer.maxChargeW`/`maxDischargeW` (die Doku nennt die Bezugsgröße
  nicht). Eine Betriebsart bleibt mindestens 10 Minuten, eine Rate ändert sich erst ab 20 Prozentpunkten — die
  Register liegen vermutlich im dauerhaften Speicher.
- **Übernahme nur ohne Kunden-Zeitfenster:** ist am Gerät irgendein Battery-First- oder Grid-First-Fenster (1–6) aktiv,
  schreibt DVhub nichts und meldet es. Vor dem ersten Write sichert DVhub Fenster 1 beider Listen und die Raten; die
  Freigabe schaltet das eigene Fenster aus und stellt genau die gesicherten Werte zurück. Die Sicherung liegt in
  `battery_actuator_growatt-sph.json` und übersteht Neustarts.
- **Kein geräteeigener Rückfall:** fällt DVhub aus, bleibt das Fenster aktiv, bis DVhub wieder läuft (dann gibt es frei,
  sobald kein Sollwert mehr kommt). Not-Halt schaltet das eigene Fenster sofort aus; die gesicherten Raten folgen nach
  dem Not-Halt.
- **Nicht möglich:** „Akku halten“ (EOS: Netz deckt die Last, Akku ruht) — der Wechselrichter bleibt im Eigenverbrauch.
  Peak Shaving über den Akku wirkt nur so grob wie die Betriebsarten; die eingebaute Peak-Shaving-Grenze (3307/3310)
  schreibt DVhub mit Akku-Steuerung nicht.

## Was fehlt

| Lücke | Folge | Braucht |
|---|---|---|
| Familienwahl (Holding 88 Protokollversion, 30099 VPP-Version) | Die Plausibilitätsprüfung (Netzfrequenz Input 37) erkennt ein Growatt-Gerät, nicht die Familie; ein MIN/MOD liefert im Block 1000+ Fehler oder Unsinn | Kennungsprobe mit Familienwahl (E10) |
| RS485 direkt, Solarman-Stick | nicht erreichbar | Gateway (Modus Modbus TCP oder Durchreiche-Modus mit `framing`); Solarman V5 fehlt |
| Netz je Phase | Phasenwerte bleiben leer | Phasenregister in einer belastbaren Quelle |
| PV je MPPT (Input 5–6, 9–10, …) | nur die Summe | ginge heute per `combine` |
| Gerätegrenzen (max. Lade-/Entladeleistung) | nicht angezeigt | Register in einer Quelle |

## Am Gerät prüfen (Feldtest)

Für den ersten Test zusätzlich `DVHUB_READ_ONLY=1` setzen. Das sperrt jeden Modbus-Write im Prozess, unabhängig vom
Profil.

1. **Familie:** Zeigt DVhub nur Fehler oder Unsinn, ist das Gerät vermutlich kein SPH (MIN/MOD/WIT). Mit Holding 88
   und 30099 (Register-Scan, unten) die Familie bestimmen und melden.
2. **Netz:** Bei Netzbezug (abends, Akku leer) muss DVhub Bezug zeigen, bei Einspeisung negativ. Mit dem Zähler bzw.
   der ShinePhone-App vergleichen. Zeigt DVhub den zehnfachen oder zehnten Teil, stimmt die Skala nicht.
3. **Akku:** Akku sichtbar laden lassen. DVhub muss die Akku-Leistung **positiv** zeigen, beim Entladen negativ.
4. **Hauslast (Skala):** Die Last aus 1037 mit der ShinePhone-App vergleichen. Ist sie zehnmal zu groß oder zu klein,
   in `/etc/dvhub/hersteller/growatt-sph.json` bei `selfConsumptionW` `"scale"` auf `1` bzw. `0.01` setzen und
   melden. Weicht sie stark von PV + Bezug − Einspeisung − Akku ab, bitte beide Werte melden.
5. **PV:** Input 1 mit der Summe der MPPT in der App vergleichen.
6. **Akku-Steuerung (erst ohne `DVHUB_READ_ONLY`):** in der ShinePhone-App prüfen, dass kein Battery-First- oder
   Grid-First-Zeitfenster aktiv ist. Im Leitstand +3000 W (Netzladen) vorgeben: erwartet Battery First mit Netzladen,
   der Akku lädt aus dem Netz. Mit welcher Leistung bei 40 % Rate geladen wird, notieren (Bezugsgröße der Rate). Dann
   −2000 W: nach 10 Minuten Grid First. Dann Sollwert weg (oder Not-Halt): das Fenster ist aus, die App zeigt die
   vorigen Werte.

Einzelne Register lassen sich mit dem Register-Scan prüfen (`POST /api/meter/scan` mit
`{"host":"<IP>","port":502,"unitId":1,"fc":4,"start":1037,"end":1037,"step":1,"quantity":2,"onlyNonZero":false}`,
Ergebnis per `GET /api/meter/scan`).

Ergebnisse bitte an info@bikinibottom.capital.
