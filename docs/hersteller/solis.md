# Solis Hybrid — Anzeige, Abregelung und Akku-Steuerung (Beta)

Stand 06.12.2026. Herstellerprofil `solis`.

**Anzeige, Abregelung und Akku-Steuerung, am Gerät ungeprüft.** DVhub liest die Anlage, regelt für Direktvermarktung
und Negativpreis-Schutz ab und steuert seit 06.12.2026 den Akku über die Solis-Fernsteuerung (Netz-Sollwert, damit
EOS-Pläne, Netzladen, Halten und Peak Shaving). Ladestrom, Min-SoC und Entladegrenze als eigene Werte schreibt DVhub
nicht. Es ist `"beta": true`: auf „stable“ und „dev“ wählbar, in
der Liste mit „(Beta)“ gekennzeichnet und an keinem Gerät getestet.

**Für die Akku-Steuerung gibt es bei diesem Profil keinen eigenen Schalter.** Wer das Profil wählt, erlaubt DVhub, den
Akku zu steuern, sobald ein Plan, eine Zeitplan-Regel oder eine Handeingabe anliegt.

## Akku-Steuerung (Beta, am Gerät ungeprüft)

Quelle: Solis „Communication Protocol for Energy Storage Inverters“ Ver 3.5 (Versionsstand V000B000D001 vom 08.07.2026),
<https://oss.soliscloud.com/file/RS485_MODBUS%28ESINV-33000ID%29%20Hybrid%20Inverter.pdf>, verlinkt auf der
Solis-Seite „Non-NDA Modbus table“. Fernsteuerung V0000 (S. 105–107), für Wohnhausgeräte unter 20 kW.

**Nur dreiphasig:** Solis gibt die Fernsteuerung für RHI-3P(3-10)K-HVES-5G und S6-EH3P frei (S. 113–114). Die
einphasigen EH1P stehen nicht in der Liste. Ob sie die Register trotzdem annehmen, ist offen: DVhub liest jeden Write
zurück und meldet einen Fehler, statt so zu tun, als hätte es geklappt.

DVhub regelt den Netzpunkt wie beim Sungrow-EMS: Es liest den Zähler, rechnet die nötige Akku-Leistung und schreibt

| Register | Inhalt (Holding, FC 06, zurückgelesen über FC 03) | Quelle |
|---|---|---|
| 43135 Modus | 0 = aus (lokaler Betrieb), 1 = Laden, 2 = Entladen | S. 55–56 |
| 43136 Ladeleistung | U16, 10 W, wirkt nur bei 43135 = 1 | S. 56 |
| 43129 Entladeleistung | U16, 10 W, wirkt nur bei 43135 = 2 | S. 54 |

- **Reihenfolge:** erst die Leistung, dann der Modus. Halten (Akku 0 W) ist Laden mit 0 W; die Doku erlaubt 0, ob das
  Gerät dabei auch nicht entlädt, ist ungeprüft.
- **Lebenszeichen:** Solis beendet die Fernsteuerung selbst, wenn innerhalb der Frist (43282, Werk 5 Minuten) kein neuer
  Befehl kommt. DVhub schreibt 43135 jede Minute neu. Fällt DVhub aus, kehrt das Gerät nach 5 Minuten von selbst in den
  Eigenverbrauch zurück. 43282 selbst schreibt DVhub nicht.
- **Übernahme nur aus dem Eigenverbrauch:** DVhub übernimmt nur, wenn 43135 = 0 und 43132 = 0 stehen. Steuert schon
  etwas anderes (App, anderes EMS, AC-Port-Regelung 43132 = 2), schreibt DVhub nichts und meldet
  `battery_actuator_foreign`.
- **Sichern und Zurückstellen:** Vor dem ersten Write sichert DVhub 43135, 43136 und 43129 (übersteht Neustarts). Bei
  der Freigabe, beim Not-Halt (einmal) und nach einem Neustart schreibt DVhub 43135 = 0 und danach nur die
  Leistungsregister, die vom gesicherten Wert abweichen.
- **Nicht geschrieben:** 43282 (Frist), 43132/43128 (AC-Port-Regelung), 43110 (Bitfeld), 43117/43118
  (Lade-/Entladestrom), SoC-Grenzen — das sind Kundeneinstellungen (H-8).
- **Peak Shaving:** Mit Akku-Steuerung regelt DVhub die Bezugsgrenze selbst am Zähler (Hebel „native“). Die eingebaute
  Solis-Funktion (43110 Bit 2048) setzt DVhub dann nicht. Während der Fernsteuerung ist das Gerät laut Doku nicht im
  lokalen Betrieb; ob die eingebaute Funktion dabei aussetzt, ist ungeprüft.

**Feldtest (Beta, bitte mit Rückmeldung):**

1. In der App notieren, was in „Remote Control“ bzw. Batterie-Modus steht.
2. Im Leitstand (erweiterte Ansicht) unter „Direkt schreiben“ einen Netz-Sollwert senden, z. B. −1000 W (Entladen ins
   Haus). Prüfen: Akku entlädt, Netz geht Richtung −1000 W; im Protokoll `battery_actuator_write` mit `entering: true`.
3. Einen positiven Wert senden (Netzladen, nur wenn erlaubt) — der Akku lädt.
4. Zurück auf den Standard (z. B. −40 W): `battery_actuator_release`, am Gerät steht 43135 wieder auf 0.
5. DVhub während einer Steuerung beenden: Nach spätestens 5 Minuten kehrt der Solis selbst in den Eigenverbrauch zurück.
6. Peak Shaving vergleichen: Lastspitze erzeugen und messen, wie schnell der Bezug wieder unter die Grenze geht.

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
| 43052 Leistungsbegrenzung | U16, 10000 = 100 %, FC 06 ([SPEC]) | 1–100 % | gesicherter Kundenwert |
| 43070 Begrenzer-Schalter | 0xAA = an, 0x55 = aus ([SPEC]) | 0xAA | gesicherter Kundenwert |

Stand der Schalter beim Kunden auf aus, ist die gesicherte Grenze keine Obergrenze: Der Regler darf bis 100 %.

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

**Gerätekennung (Plausibilitätsprüfung):** Solis hat kein belegtes Kennungsregister. Vor dem ersten Write prüft DVhub,
ob Input 33094 (Netzfrequenz, 0,01 Hz) 47–53 oder 57–63 Hz zeigt. Ein fremdes Gerät liefert dort so gut wie nie eine
Netzfrequenz. Steht das Gerät still (0 Hz), schreibt DVhub nichts und liest jede Minute neu, gemeldet wird das einmal
(`inverter_not_supported`). Die Prüfung erkennt den Hersteller, nicht Familie oder Firmware.

## Geräte

Solis-Hybrid-Wechselrichter (Ginlong) mit der Registerkarte ab 33000: S5-EH1P, S6-EH1P, S6-EH3P und die RHI-Serie.
Reine String-Wechselrichter (S5-GR, Mini) nutzen eine andere Karte (3000 ff.) und sind nicht abgedeckt.

## Anschluss

- Am Wechselrichter: RS485 (COM-Port), 9600 8N1, Slave-ID 1 (am Gerät 1–99 einstellbar).
- Empfohlen sind zwei Wege mit Modbus TCP:
  - **RS485-Ethernet-Gateway** (z. B. Waveshare RS485 TO ETH) im Modus **Modbus TCP**, Port 502. Empfohlen.
  - **Solis-Datenlogger**, der Modbus TCP spricht: laut Community der S2-WL-ST auf Port 502. Ob der DLS-LAN-Stick auf
    Port 8899 rohes Modbus TCP spricht, ist ungeprüft. Der S3-WIFI-ST geht laut Community nicht.
- Ein Solarman-WLAN-Stick (V5-Protokoll) geht nicht.
- Ein RS485-Gateway im **Durchreiche-Modus** (transparent, „RTU over TCP“) geht seit E12: im Profil
  (`/etc/dvhub/hersteller/solis.json`) unter `victron` `"framing": "rtu-over-tcp"` und `"port"` = Port des Gateways
  ergänzen. Dann darf nur DVhub am Gateway fragen (keine zweite Verbindung, kein zweiter Master am Bus). Am Gerät
  ungeprüft; Einzelheiten in `docs/HERSTELLERPROFIL-MIGRIEREN.md` §6.
- In DVhub ist die Anlagenadresse die IP des Gateways bzw. Datenloggers.
- Alle Werte sind Input-Register (Funktionscode 4). 32-bit-Werte liegen mit dem High-Wort zuerst.

## Was gelesen wird

| Wert | Register | Typ | Vorzeichen | Beleg |
|---|---|---|---|---|
| Netz | 33130–33131 | S32, 1 W | + = Export → im Profil gedreht (`sign: -1`) | [SPEC] 2018; solis-modbus |
| Netz je Phase | 33257/33259/33261 | S32, 1 W | + = Export → gedreht | [COMM] evcc, nur neuere Firmware |
| PV | 33057–33058 | U32, 1 W | — | [SPEC]; evcc |
| Akku-Leistung | 33149–33150 | S32, 1 W | **strittig**, Profil: + = Laden (wie evcc) | [SPEC] „mit 33135“; [COMM] evcc |
| SoC | 33139 | U16, % | — | [SPEC]; evcc |
| Hauslast | 33147 | U16, 1 W | — | [SPEC] |
| BMS-Ladestromgrenze | 33143 | U16, 0,1 A | — | [SPEC]; solis-modbus |
| BMS-Entladestromgrenze | 33144 | U16, 0,1 A | — | [SPEC]; solis-modbus |

Belege:
- **[SPEC]** Solis „RS485_MODBUS RTU energy storage grid-connected inverter communication protocol“ (Hybrid, 2018-11).
- **[COMM]** evcc `solis-hybrid.yaml`, solis-modbus (Registerliste), Plexlog-Solis-Treiber (nur gelesen).

**Netz:** Die Herstellerdoku 2018 kennt nur 33130. Neuere Firmware hat zusätzlich den Zählerblock 33250 ff. mit der
Summe 33263 und den Phasen; evcc und Plexlog lesen die Summe dort. Das Profil nimmt 33130, weil es auf alter und neuer
Firmware vorhanden ist, und liest die Phasen aus dem neuen Block. Fehlt der Block, bleiben L1–L3 leer und die Summe
gilt.

**Akku-Vorzeichen aus 33135:** Die Herstellerdoku sagt „Vorzeichen mit 33135“ (0 = Laden, 1 = Entladen). evcc liest
33149 als vorzeichenbehafteten Wert (Laden positiv), solis-modbus und Plexlog nehmen das Vorzeichen aus 33135. Ob 33149
ein Betrag ist, bleibt damit strittig. DVhub nimmt deshalb den Betrag von 33149 und das Vorzeichen aus 33135
(Richtungsregister, E8) — das stimmt in beiden Fällen. Beide Register kommen aus einer Anfrage (33135–33150). Meldet
33135 etwas anderes als 0 oder 1, bleibt die Akku-Leistung leer, und der Grund steht im Lesefehler.

## Was fehlt

| Lücke | Folge | Braucht |
|---|---|---|
| Modelltyp 33000 | Die Plausibilitätsprüfung (Netzfrequenz 33094) sieht einen Hybrid-Wert, prüft den Modelltyp aber nicht | Werte für 33000 aus einer Quelle; die Kennungsprobe (E10) gibt es, aber keine Quelle nennt sie |
| Backup-Last 33148 | nicht gelesen | — |
| Solarman-V5 | geht nicht | eigener Transport (Solarman V5) |

## Am Gerät prüfen (Feldtest)

Für den ersten Test zusätzlich `DVHUB_READ_ONLY=1` setzen. Das sperrt jeden Modbus-Write im Prozess, unabhängig vom
Profil.

1. **Akku-Vorzeichen (wichtigster Punkt):** Akku laden lassen → DVhub muss die Akku-Leistung **positiv** zeigen. Dann
   entladen lassen → **negativ**. Das Vorzeichen kommt aus 33135; ist es verkehrt herum, meldet das Gerät die
   Richtung anders als die Herstellerdoku — bitte melden. Bleibt die Akku-Leistung leer mit „Richtungsregister @33135
   meldet …“, kennt das Gerät einen weiteren Richtungswert (Wert notieren und melden).
   Gegenprobe mit dem Register-Scan der Diagnose-Seite (oder `POST /api/meter/scan`): Host = IP des Gateways,
   Unit-ID 1, **FC 4**, Start = Ende = 33149, Menge 2; dazu 33135 (Menge 1). Notieren, ob 33149 beim Entladen negativ
   ist (vorzeichenbehaftet) oder positiv (Betrag).
2. **Netz:** Bezug muss positiv erscheinen. Mit dem Netzzähler vergleichen. Per Scan 33130 und 33263 (je Menge 2)
   lesen und notieren, ob beide gleich sind.
3. **Phasen:** Erscheinen L1–L3 leer, kennt die Firmware den Block 33250 ff. nicht (Log `meter_phase_read_error`).
4. **Lesefehler:** DVhub hält 400 ms zwischen zwei Anfragen (Solis verlangt laut Community > 300 ms;
   `victron.requestPacing.minRequestGapMs`). Kommen im Log trotzdem regelmäßig Zeitüberschreitungen, den Wert in
   `/etc/dvhub/hersteller/solis.json` testweise auf 1000 stellen und melden.
5. **Hauslast:** mit der Solis-App vergleichen, dabei Backup-Verbraucher an- und abschalten.
6. **BMS-Grenzen:** mit dem Display vergleichen (bei Hochvolt-Akkus S6-EH3P besonders).

Ergebnisse bitte an info@bikinibottom.capital.
