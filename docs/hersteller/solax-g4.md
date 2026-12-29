# SolaX X1/X3-Hybrid G4 — Anzeige, Abregelung und Akku-Steuerung (Beta)

Stand 18.11.2026. Profil `solax-g4` (`dvhub/hersteller/solax-g4.json`).

**Anzeige, Abregelung und Akku-Steuerung — Akku-Steuerung am Gerät ungeprüft (Beta)** (Stand 06.12.2026). DVhub liest
die Anlage, regelt für Direktvermarktung und Negativpreis-Schutz ab und steuert den Akku über die VPP-Fernsteuerung des
SolaX-Protokolls (siehe [Akku-Steuerung](#akku-steuerung-beta)): EOS-Pläne, Netzladen, Akku halten und Peak Shaving
wirken. Ladestrom, Min-SoC und Entladegrenze schreibt DVhub nicht ins Gerät. Es ist `"beta": true`: auf „stable“ und „dev“ wählbar, in
der Liste mit „(Beta)“ gekennzeichnet und an keinem Gerät getestet.

**Für die Akku-Steuerung gibt es bei diesem Profil keinen eigenen Schalter.** Wer das Profil wählt, erlaubt DVhub, den
Akku zu steuern, sobald ein Plan, eine Zeitplan-Regel oder eine Handeingabe anliegt.

## Abregelung (Beta)

Bei einer Sperre (Direktvermarkter, Negativpreis-Schutz) schaltet DVhub die Modbus-Schreibfreigabe frei
(Werks-Passwort 2014) und setzt das Export-Limit auf 0 W: Haus und Akku bleiben versorgt, eingespeist wird nichts. Vor
dem Sperren liest DVhub den Wert, der am Gerät steht, und sichert ihn (übersteht Neustarts); die Freigabe schreibt genau
diesen Wert zurück.

| Register | Inhalt | Sperren | Freigeben |
|---|---|---|---|
| 0x00 Freischaltung | Werks-Passwort 2014 ([COMM]), nach WR-Neustart wieder gesperrt | 2014 (vor jedem Schritt) | 2014 |
| 0x42 = 66 Export control User_Limit | U16, 0–60000 W, EEPROM, FC 16 ([SPEC]); Rücklesen über Input 0xB6 = 182 | 0 W | gesicherter Kundenwert |

0x42 liegt im EEPROM: DVhub schreibt es nur beim Wechsel Sperren/Freigeben. Die Freigabe zählt gegen das
Tages-Schreibbudget; eine Sperre hält das Budget nie auf. Lehnt das Gerät den Sperrwert ab (Rücklesung weicht ab),
versucht DVhub es nach drei Absagen nur noch alle 10 Minuten (`dv_lock_refused_hold`). Hat der Installateur das
Passwort geändert, scheitert die Freischaltung — dann schreibt DVhub nichts und meldet den Fehler.

**Feldtest (Beta, bitte mit Rückmeldung):**

1. Vorher am Gerät bzw. in der App notieren, was unter „Export Control“ (User Limit) steht.
2. „Aktive Anlagensteuerung (DV-Schnittstelle)“ muss an sein (Werkseinstellung des Profils). Im Leitstand
   (erweiterte Ansicht) unter „Abregelung testen (Feldtest)“ eine Dauer wählen (z. B. 5 min) und „Direktvermarkter
   testen“ drücken. Der Test läuft über den echten Abregel-Weg und endet nach der Zeit von selbst.
3. Prüfen: Einspeisung am Netzpunkt geht gegen 0 W, Haus und Akku laufen weiter. Im Protokoll steht
   `dv_victron_write`. `dv_victron_write_error` oder `dv_seq_readback_mismatch` heißt: das Gerät hat den Wert nicht
   angenommen.
4. Nach Testende steht am Gerät wieder der Wert aus Schritt 1.
5. Zusätzlich einmal während des Tests DVhub neu starten: Nach dem Start stellt DVhub den Kundenwert zurück.

**Gerätekennung:** Vor dem ersten Write liest DVhub den Herstellernamen ab 0x0007 (7 Register). Enthält er nicht „SolaX“
(Groß-/Kleinschreibung und Leerzeichen egal; so prüft auch Plexlog), schreibt DVhub nichts (`inverter_not_supported`).
Die Prüfung erkennt den Hersteller, nicht die Generation.

## Geräte

| Geräte | Passt? |
|---|---|
| X1-Hybrid G4 (1-phasig, 3–7,5 kW), X3-Hybrid G4 (3-phasig, 5–15 kW) | ja |
| Speicher Triple Power T-BAT H 5.8, T-BAT-SYS-HV, T58 | ja (nur Akku-Stapel 1) |
| Zähler am WR-COM (Chint DTSU666 oder Eastron SDM) | Pflicht für den Netzwert |
| X1/X3-Hybrid G3 | wahrscheinlich (evcc liest dieselben Register), ungeprüft |
| G5, X3-Ultra, IES | **nein**, abweichende Registerdetails |
| Geräte mit 3 MPPT (z. B. X3-Ultra) | PV3 fehlt in der Summe |

## Anschluss

- Der Wechselrichter spricht Modbus RTU (RS485 am COM-Port). Empfohlen sind zwei Wege mit Modbus TCP:
  - **RS485-Ethernet-Gateway** (z. B. Waveshare) im Modus **Modbus TCP**, nicht transparent. Baudrate am Gateway
    wie am Wechselrichter (je Firmware 9600 bis 115200, oft 19200 bei G4), 8N1. Bei X3-Hybrid G4 laut Community
    Pin 4 = A, Pin 5 = B.
  - **PocketWiFi 3.0 ab Firmware V3.004.03**, Port 502. Ältere PocketWiFi/PocketLAN können es nicht; neuere
    Dongle-Firmware sperrt den lokalen Zugang teils wieder.
- Ein RS485-Gateway im **Durchreiche-Modus** (transparent, „RTU over TCP“) geht seit E12: im Profil
  (`/etc/dvhub/hersteller/solax-g4.json`) unter `victron` `"framing": "rtu-over-tcp"` und `"port"` = Port des Gateways
  ergänzen. Dann darf nur DVhub am Gateway fragen (keine zweite Verbindung, kein zweiter Master am Bus). Am Gerät
  ungeprüft; Einzelheiten in `docs/HERSTELLERPROFIL-MIGRIEREN.md` §6.
- Unit-ID **1** (Feldberichte nennen auch 15). Anlagenadresse in DVhub = IP des Gateways bzw. des PocketWiFi.
- Modbus muss am Wechselrichter eingeschaltet sein (Installateur-Menü). Zum Lesen ist das Entsperren über Register
  0x00 nicht nötig; DVhub schreibt es nicht.
- **Nur eine Modbus-Verbindung.** Läuft schon Home Assistant oder evcc am selben Gerät, stören sich die Clients.

## Was gelesen wird

Alle Register sind Input-Register (FC 04). 32-bit-Werte Low-Wort zuerst.

| Wert | Register | Typ | Umrechnung in DVhub | Beleg |
|---|---|---|---|---|
| Netz am Anschlusspunkt | 0x46 = 70 `feedin_power` | int32, 1 W | `sign −1` (Gerät: + = Einspeisung) | [SPEC] „positiv = Einspeisung“; evcc `int32s`, `scale −1` [COMM] |
| PV | 0x0A + 0x0B = 10 + 11 `Powerdc1/2` | je U16, 1 W | summiert | [SPEC], evcc ebenso |
| Akku-Leistung | 0x16 = 22 `Batpower_Charge1` | int16, 1 W | unverändert (Annahme: + = Laden) | Register [SPEC], [DECOMP]; Vorzeichen [COMM] evcc `scale −1` bei + = Entladen; Spec nennt die Richtung nur über 0x19 |
| SoC | 0x1C = 28 `Battery Capacity` | U16, 1 % | unverändert | [SPEC], [DECOMP], evcc ebenso |
| Hauslast | — | — | Energiebilanz: PV + Bezug − Einspeisung − Akku | kein Lastregister in der Spec |
| Max. Ladestrom (BMS) | 0x24 = 36 | U16, 0,1 A | `scale 0.1`, nur Anzeige, einmal je Minute | [SPEC] |
| Max. Entladestrom (BMS) | 0x25 = 37 | U16, 0,1 A | `scale 0.1`, nur Anzeige, einmal je Minute | [SPEC] |

Vorzeichen in DVhub: Netz + = Bezug, Akku + = Laden. Für „kein Wert“ nennt die Spec keinen Sentinel; DVhub
behandelt vorsorglich die Extremwerte jedes Typs (int32 0x7FFFFFFF/0x80000000, int16 0x7FFF/0x8000, U16 0xFFFF)
als „kein Wert“, weil sie als Messwert unmöglich sind.

Quellen (abgerufen 18.11.2026): SolaX „Hybrid-X1X3-G4-ModbusTCP/RTU“ V3.21 (06/2022, public version,
[PDF](https://www.gbc-solino.cz/files/uploads/FAQ%20SolaX/Hybrid-X1X3-G4-ModbusTCPRTU-V3.21-English_0622-public-version.pdf)),
evcc [solax.yaml](https://github.com/evcc-io/evcc/blob/master/templates/definition/meter/solax.yaml), Zusammenfassung in
`.planning/docs/research/2026-11-15-solax-modbus-control-spec.md` §1, §3.

## Akku-Steuerung (Beta)

**Am Gerät ungeprüft.** Quelle ist allein die Herstellerdoku SolaX „Energy Storage Inverter MODBUS Communication
protocols“ V001.02 (2026-02-10; Spiegel
<https://community.symcon.de/uploads/short-url/ecxNpsZsby8yDD7kHPxv4Gz6ENS.pdf>), dazu für das Rücklesen auf älterer
Firmware „Hybrid-X1X3-G4-ModbusTCP/RTU“ V3.21. DVhub bildet den Netz-Sollwert (+ = Bezug) nach wie beim Sungrow-EMS:
Es misst Netz (0x46), Akku, PV und SoC und gibt dem Akku je Takt eine Leistung in W vor.

| Schritt | Register | Wert |
|---|---|---|
| Gerät prüfen | FC 03 0x0015 Gerätetyp | 0x0E (X3-Hybrid G4) oder 0x0F (X1-Hybrid G4); 0 (ältere Firmware) wird angenommen, alles andere nicht |
| Freischalten | FC 03 0x00E1 lesen, FC 06 0x0000 schreiben | Advance Password des Geräts (Abschn. 3.5.1/3.5.8); der Wert geht in kein Protokoll |
| Übernehmen, Nachführen | FC 16 0x7C–0x8A (ein Block) | 0x7C = 4 (Push Power), 0x7D = 1 (sofort), 0x88 WaitTimeout = 30 s, 0x89/0x8A BatWTarget in W (S32, Low-Wort zuerst, + = Entladen) |
| Lebenszeichen | derselbe Block | alle 10 s |
| Freigeben, Not-Halt | FC 16 0x7C | 0 (VPP aus) |
| Rücklesen | FC 03 0x01A0 ff. (V001.02), sonst FC 04 0x0100 (V3.21) | Modus und BatWTarget |

- **Übernahme nur aus dem Grundzustand:** steht der VPP-Modus schon auf einem Wert ≠ 0 (eine andere Steuerung),
  schreibt DVhub nichts.
- **Fällt DVhub aus**, verlässt der Wechselrichter den VPP-Modus nach WaitTimeout (30 s) von selbst und arbeitet in
  seinem eingestellten Arbeitsmodus weiter. Die VPP-Register sind laut Doku keine Speicher-Register (kein ★).
- **Nach einem Neustart des Wechselrichters** ist die Freischaltung weg; lehnt das Gerät den Block ab, schaltet DVhub
  einmal neu frei und wiederholt.
- **Bewusst nicht geschrieben:** Arbeitsmodus 0x1F und Manual-Modus 0x20 (dauerhafter Speicher), Export-Limit 0x42
  (nur Abregelung), Min-SoC, Ladeströme. Die eingebaute Peak-Shaving-Betriebsart (0x1F = 4) schreibt DVhub nicht mehr:
  Peak Shaving läuft über den Akku-Sollwert.

## Was fehlt

| Lücke | Folge | Braucht |
|---|---|---|
| Richtungs-Flag 0x19 `BDCStatus` (0 = Entladen, 1 = Laden) | DVhub liest 0x16 als vorzeichenbehafteten Wert (wie evcc). Liefert ein Gerät nur Beträge, erscheint Entladen als Laden | E8 (`direction`) gibt es; bewusst nicht eingeschaltet, weil keine Integration 0x19 nutzt und unbelegt ist, ob es im Ruhezustand weitere Werte meldet (dann wären Akku und Hauslast leer). Nach dem Gerätetest einschalten |
| PV3 0x124 (3 MPPT) | PV zu niedrig auf 3-MPPT-Geräten. Ins Profil genommen, legte ein fehlendes Register auf 2-MPPT-Geräten die ganze PV lahm | ginge heute per `combine`, je Gerät nach Test |
| Zweiter Akku-Stapel (0x129/0x12D) | zweiter Akku fehlt | eigener Punkt bzw. `combine` |
| Netz je Phase | Phasenwerte bleiben leer; 0x70–0x75 sind WR-Werte, nicht der Zähler | — |
| Generation | Die Gerätekennung prüft „SolaX“, aber nicht, ob ein G4 antwortet | Kennungsprobe (E10) |
| RS485 direkt (serielle Schnittstelle am DVhub-Gerät) | geht nicht, nur über ein Gateway | — |

## Am Gerät prüfen (Feldtest)

Für den ersten Test zusätzlich `DVHUB_READ_ONLY=1` setzen. Das sperrt jeden Modbus-Write im Prozess, unabhängig vom
Profil.

1. **Verbindung und Unit-ID:** Antwortet nichts, Unit-ID 15 probieren (`victron.unitId` in
   `/etc/dvhub/hersteller/solax-g4.json`) und die Baudrate am Gateway prüfen.
2. **Netz-Vorzeichen:** Bei Netzbezug muss DVhub Bezug zeigen. Mit dem Zähler bzw. der SolaxCloud-App vergleichen.
   Zeigt DVhub Einspeisung, bei `meter` die Zeile `"sign": -1` entfernen und melden.
3. **Akku-Vorzeichen:** Akku sichtbar laden lassen, dann entladen lassen. Laden muss **positiv**, Entladen
   **negativ** erscheinen. Laden negativ: bei `batteryPowerW` `"sign": -1` ergänzen. Beide positiv: das Gerät
   liefert nur Beträge — bei `batteryPowerW` `"direction": { "address": 25, "values": { "0": -1, "1": 1 } }`
   ergänzen (Vorzeichen aus BDCStatus 0x19) und melden. Vorher 0x19 per Register-Scan beim Laden, Entladen und im
   Ruhezustand lesen: nur 0 und 1 dürfen vorkommen.
4. **PV:** Summe mit der App vergleichen. Bei 3 MPPT fehlt PV3.
5. **Hauslast:** Die abgeleitete Last mit der App vergleichen. Abweichungen um die Wandlerverluste (einige
   Prozent) sind erwartet.
6. **Akku-Steuerung (erst ohne `DVHUB_READ_ONLY`):** im Leitstand einen Netz-Sollwert von −2000 W vorgeben. Erwartet:
   VPP-Modus 4, der Akku entlädt, am Zähler etwa 2 kW Einspeisung. Dann +2000 W (Netzladen), dann Not-Halt: 0x7C = 0.
   DVhub beenden: nach spätestens 30 s verlässt das Gerät den VPP-Modus. Lehnt das Gerät die Freischaltung ab
   (Modbus-Ausnahme an 0x0000) oder ist 0x00E1 nicht lesbar, steuert DVhub nicht — bitte melden.

Register-Scan: `POST /api/meter/scan` mit
`{"host":"<IP>","port":502,"unitId":1,"fc":4,"start":22,"end":25,"step":1,"quantity":1,"onlyNonZero":false}`
(0x16–0x19: Akku-Leistung, BMS-Status, Temperatur, Richtung), Ergebnis per `GET /api/meter/scan`.
**Achtung:** Der Scan öffnet eine zweite Verbindung und kann DVhubs Sitzung kurz stören.

Ergebnisse bitte an info@bikinibottom.capital.
