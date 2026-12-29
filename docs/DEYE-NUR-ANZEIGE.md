# Deye HP3 und LP1 — Anzeige, Abregelung und Akku-Steuerung HP3 (Beta)

Stand 18.11.2026. Zwei Herstellerprofile zum Lesen und Abregeln:

| Profil | Geräte | Registerkarte |
|---|---|---|
| `deye-hp3` | SUN-5K…50K-SG01HP3 (Hochvolt-Akku, 3-phasig) | 3-phasig, Deye-Protokoll V105 (Hersteller) |
| `deye-lp1` | SUN-…K-SG01/03/04/05LP1 (48-V-Akku, 1-phasig), baugleich Sunsynk | 1-phasig, nur Community-Quellen |

**HP3: Anzeige, Abregelung und Akku-Steuerung — Akku-Steuerung am Gerät ungeprüft (Beta)** (Stand 06.12.2026).
**LP1: Anzeige und Abregelung, keine Akku-Steuerung, am Gerät ungeprüft.** DVhub liest die Anlage und schreibt die
Abregelung für Direktvermarktung und Negativpreis-Schutz (Work Mode: HP3 Register 142, LP1 Register 244, jeweils auf
„Zero Export“). Vor dem Sperren liest DVhub den Wert, der am Gerät steht, und sichert ihn (übersteht Neustarts); die
Freigabe schreibt genau diesen Wert zurück. Beim HP3 steuert DVhub zusätzlich den Akku über den Remote mode der
Deye-Doku (siehe [Akku-Steuerung HP3](#akku-steuerung-hp3-beta)); EOS-Pläne, Netzladen, Akku halten und Peak Shaving
wirken dort. Beim LP1 gibt es keine offizielle Registerkarte mit Steuerregistern, deshalb keine Akku-Steuerung
(siehe unten). Ohne funktionierenden CT/Zähler am
Netzpunkt regelt der Wechselrichter die Einspeisung nicht aus. LP1-Register 244 ist nur aus Community-Quellen belegt.
Beide Profile sind `"beta": true`: auf „stable“ und „dev“ wählbar, in der Liste mit „(Beta)“ gekennzeichnet und an keinem
Gerät getestet. **Für die Akku-Steuerung des HP3 gibt es keinen eigenen Schalter:** Wer das Profil wählt, erlaubt DVhub,
den Akku zu steuern, sobald ein Plan, eine Zeitplan-Regel oder eine Handeingabe anliegt. Für Deye LP3 (Niedervolt, 3-phasig) gibt es das Profil `deye-lv`: Anzeige, Abregelung und seit
06.12.2026 Akku-Steuerung über denselben Remote mode wie beim HP3 (siehe
[Deye LP3](#deye-lp3-deye-lv-akku-steuerung-und-korrigierte-messpunkte-06122026-beta)), am Gerät ungeprüft (Beta).

## Abregelung (Beta)

| Profil | Register | Sperren | Freigeben |
|---|---|---|---|
| `deye-hp3` | 142 „limit control function“, FC 16 (V105 [SPEC]) | 2 = Zero-Export-to-CT | gesicherter Kundenwert (Selling first 0 nur bei ausdrücklicher Freigabe ohne Sicherung) |
| `deye-lp1` | 244 „Load Limit“, FC 16 ([COMM] kellerza) | 2 = Zero Export | gesicherter Kundenwert (0 = Export erlaubt nur bei ausdrücklicher Freigabe ohne Sicherung) |

Wie bei `deye-lv` liegt das Register im EEPROM. DVhub schreibt es nur beim Wechsel Sperren/Freigeben. Lehnt das
Gerät den Sperrwert ab, versucht DVhub es nach drei Absagen nur noch alle 10 Minuten (`dv_lock_refused_hold`).

**Gerätekennung:** Vor dem ersten Write liest DVhub Register 0 (Gerätetyp). Das HP3-Profil schreibt nur bei 0x0600/0x0601
(HV 3-phasig), das LP1-Profil nur bei 0x0300 (1-phasig) — an einem anderen Deye bedeutet dieselbe Adresse etwas
anderes. Passt die Kennung nicht, steht `inverter_not_supported` im Protokoll und DVhub liest nur.

**Feldtest (Beta, bitte mit Rückmeldung):**

1. Vorher am Gerät bzw. in der App notieren, was als Work Mode (HP3: „Limit control“, LP1: „Load Limit“) steht.
2. „Aktive Anlagensteuerung (DV-Schnittstelle)“ muss an sein (Werkseinstellung des Profils). Im Leitstand
   (erweiterte Ansicht) unter „Abregelung testen (Feldtest)“ eine Dauer wählen (z. B. 5 min) und „Direktvermarkter
   testen“ drücken. Der Test läuft über den echten Abregel-Weg und endet nach der Zeit von selbst.
3. Prüfen: Einspeisung am Netzpunkt geht gegen 0 W, Haus und Akku laufen weiter. Im Protokoll steht
   `dv_victron_write`. `dv_victron_write_error` oder `dv_seq_readback_mismatch` heißt: das Gerät hat den Wert nicht
   übernommen.
4. Nach dem Testende muss am Gerät wieder genau der notierte Wert stehen.
5. DVhub während eines Tests neu starten: nach dem Start hebt DVhub die eigene Sperre auf (Sicherung in
   `dv_seq_saved.json`). Eine Sperre, die DVhub nicht selbst gesetzt hat, fasst es nicht an.

Ergebnis (auch „geht nicht“) bitte mit Firmware-Stand als Issue melden.

## Anschluss

Wie bei `deye-lv`: RS485-Ethernet-Gateway (z. B. Waveshare RS485 TO ETH) am Port „Modbus/COM“ des Wechselrichters,
9600 8N1, Slave-ID 1, Gateway im Modus **Modbus TCP**. In DVhub ist die Anlagenadresse die IP des Gateways.
Ein WLAN-Logger (Solarman-V5) geht nicht.

## Was gelesen wird

| Wert | HP3 | LP1 |
|---|---|---|
| Netz | 622–624 je Phase, S16, 1 W | 169, S16, 1 W |
| PV | 672–675 (MPPT 1–4) summiert, U16, **10 W** | 186–189 (MPPT 1–4) summiert, U16, 1 W |
| Akku-Leistung | 590, S16, **10 W**, Vorzeichen gedreht (`scale -10`) | 190, S16, 1 W, Vorzeichen gedreht (`scale -1`) |
| SoC | 588, 1 % | 184, 1 % |
| Hauslast | 653, S16, 1 W | 178, S16, 1 W |

Belege:
- **HP3:** Deye-Protokoll V105 (Hersteller), gegengelesen mit evcc `deye-hybrid-3p` und kellerza/sunsynk.
- **LP1:** nur Community (kellerza/sunsynk `single_phase.py`, evcc `deye-storage`). Das in der Deye-Spec verlinkte
  1-phasige „Hybrid Inverter Protocol (Without Control)“ ist ein Ginlong/Solis-Dokument, kein Deye-Protokoll.

**Netz bei HP3:** 622–624 „folgen der Einstellung intern/extern“ (V105). Das ist der Wert, mit dem der
Wechselrichter selbst regelt, und auch evcc und kellerza lesen ihn. 616–618 wäre nur der externe CT und zeigt ohne
externen CT 0 W.

**Netz bei LP1:** 169 ist der Wert, den evcc und kellerza als Netzleistung lesen. Er misst am Netzanschluss des
Wechselrichters. Hängen Verbraucher zwischen externem CT und Wechselrichter, fehlen sie darin. Dann wäre
172 (externer CT) richtig; der zeigt ohne CT aber 0 W.

## Akku-Steuerung HP3 (Beta)

**Am Gerät ungeprüft.** Quelle ist allein die Herstellerdoku Deye „MODBUS RTU 三相储能通信规约“ V105 (2025-01-13,
LP3 + HP3), S. 40–41 (Remote-Block 1100–1121) und S. 3 (Nennleistung 20/21). DVhub bildet den Netz-Sollwert (+ =
Bezug) nach wie beim Sungrow-EMS: Es misst Netz, Akku, PV und Last am Wechselrichter und gibt dem Akku je Takt eine
Leistung vor; Ziel ist der Sollwert am Deye-Zähler.

| Schritt | Register (FC 16) | Wert |
|---|---|---|
| Übernehmen | 1101 Watchdog | 60 (s) |
| | 1104–1105 Ausgabe-Seite / Akku-Modus | 1 (Akku-Seite) / 2 (Leistung) |
| | 1109 Akku-Leistung | 0,1 % der Nennleistung (20/21), + = Entladen (Annahme) |
| | 1100 Remote-Lock | 1 |
| Nachführen | 1109 | höchstens alle 10 s, erst ab 100 W Änderung |
| Lebenszeichen | 1101 | alle 20 s |
| Freigeben, Not-Halt | 1100 | 0 — der Wechselrichter regelt wieder selbst |

- **Übernahme nur aus dem Grundzustand:** steht 1100 schon auf 1–3 (eine andere Fernsteuerung), schreibt DVhub nichts.
  Fehlt der Remote-Block (Ausnahme 1/2, ältere Firmware), ebenso. Geschrieben wird nur bei Gerätetyp 0x0600/0x0601.
- **Jeder Write wird zurückgelesen** (1100–1109). Fällt das Gerät von selbst zurück (Watchdog, Neustart), übernimmt
  DVhub neu, höchstens 6-mal je Stunde.
- **Fällt DVhub aus**, beendet der Watchdog nach 60 s den Remote mode; der Wechselrichter arbeitet dann in seinem
  eingestellten Work Mode weiter.
- **Bewusst nicht geschrieben:** Work Mode 142 (nur Abregelung), Zeitplan 146–177 (TOU, dauerhafter Speicher),
  Ladeströme 108/109, Netzladen 128/130, SoC-Grenzen 115–120, 1115. Ladestrom, Min-SoC und Entladegrenze sind keine
  Geräte-Writes; DVhubs Entlade-Boden (`optimizer.hardFloorSocPct`) wirkt im Regler.
- **Annahmen, am Gerät zu prüfen:** V105 nennt kein Vorzeichen für 1109 (DVhub nimmt + = Entladen an; umkehrbar mit
  `controlWrite.gridSetpointW.batteryActuator.batteryPowerSign: -1`), die Bezugsgröße der Prozente (Nennleistung 20/21)
  und dass erneutes Schreiben von 1101 den Watchdog auffrischt.

## Keine Akku-Steuerung beim LP1

Die Remote-Register 1100 ff. stehen nur in der 3-phasigen Doku V105 (LP3/HP3). Für die 1-phasigen Geräte gibt es keine
Herstellerdoku mit Steuerregistern; das häufig verlinkte „Without Control“-PDF ist ein Solis-Dokument. Unbelegte
Register schreibt DVhub nicht. Der Aktuator `deye-lp1` ist angemeldet und lehnt jeden Akku-Sollwert ab.

## Was fehlt

| Lücke | Folge | Braucht |
|---|---|---|
| HP3 PV5–PV8 (727–730) | Bei HP3 mit mehr als 4 MPPT (20–50 kW) ist die PV-Leistung zu niedrig | Summe getrennter Register (E4) |
| HP3 Akku 2 (589/595) | Zweiter Akku fehlt in SoC und Leistung | E4 |
| High-Words 659 (Last), 687–689 (Netz) | Hauslast über 32 767 W falsch (nur 50-kW-Geräte); Netz je Phase bis ±32 767 W reicht | geteilte 32-bit-Register (E9) |
| BMS-Grenzen (HP3 212/213, LP1 314/315) | Keine Lade-/Entladegrenzen in DVhub | Lesepunkte für Gerätegrenzen (E13) |
| Gerätetyp Register 0 | DVhub prüft nicht, ob das gewählte Profil zum Gerät passt | Kennungsprobe (E10) |

## Am Gerät prüfen (Feldtest)

Für den ersten Test zusätzlich `DVHUB_READ_ONLY=1` setzen. Das sperrt jeden Modbus-Write im Prozess, unabhängig vom
Profil.

1. **Gerätetyp:** Register 0 mit dem Register-Scan der Diagnose-Seite lesen (oder `POST /api/meter/scan`): Host =
   IP des Gateways, Unit-ID 1, FC 3, Start = Ende = 0, Menge 1, „nur Werte ≠ 0“ aus. Die Vorgaben des Scans
   (Unit-ID 0, FC 4) passen nicht zu Deye. Erwartet: `0x0600`/`0x0601` (= 1536/1537) für HP3, `0x0300` (= 768) für
   LP1. Sonst ist das Profil falsch.
2. **Akku-Vorzeichen:** Akku sichtbar laden lassen (Display/App). DVhub muss die Akku-Leistung **positiv** zeigen.
   Ist sie negativ, `scale` in `/etc/dvhub/hersteller/deye-hp3.json` auf `10` (LP1: `1`) stellen und melden.
3. **HV-Skala (HP3):** PV- und Akku-Leistung mit dem Display vergleichen. Zeigt DVhub ein Zehntel oder das
   Zehnfache, stimmt die 10-W-Skala für diese Firmware nicht.
4. **Netz:** Bezug muss positiv erscheinen. Mit dem Netzzähler vergleichen. Bei LP1 zusätzlich 169 und 172 per
   Register-Scan lesen (Start 169, Ende 172, Schritt 1, Menge 1) und notieren, welcher zum Zähler passt. Der Scan
   zeigt Rohwörter; die Spalte `s16` ist der vorzeichenbehaftete Wert.
5. **Hauslast** mit der Last im Display vergleichen.
6. **Akku-Steuerung (HP3, erst ohne `DVHUB_READ_ONLY`):** im Leitstand einen Netz-Sollwert von −2000 W (Einspeisen)
   vorgeben. Erwartet: Register 1100 = 1, der Akku entlädt und am Zähler stehen etwa 2 kW Einspeisung. Lädt der Akku
   stattdessen, ist das Vorzeichen von 1109 umgekehrt: `batteryPowerSign: -1` setzen und melden. Danach +2000 W
   (Netzladen) prüfen, dann Not-Halt: 1100 muss sofort auf 0 stehen. DVhub beenden: nach spätestens 60 s steht 1100
   von selbst auf 0 (Watchdog).

Ergebnisse bitte an info@bikinibottom.capital.

## Deye LP3 (`deye-lv`): Akku-Steuerung und korrigierte Messpunkte (06.12.2026, Beta)

Das Protokoll V105 gilt für alle 3-phasigen Deye-Hybride: Gerätetyp 0x0500 = Niedervolt 3-phasig (LP3), 0x0600/0x0601 =
Hochvolt (HP3) (V105 S. 3). Der Remote mode 1100–1109 steht dort ohne Einschränkung auf HV (S. 40–41), und 1109 ist in
0,1 % der Nennleistung angegeben, skaliert also nicht mit LV/HV. Deshalb steuert DVhub den Akku beim LP3 genau wie beim
HP3 (Aktuator `deye-lv` = HP3-Ablauf, nur Gerätetyp 0x0500). Ein HV-Gerät am LP3-Profil und umgekehrt bekommt keinen
Write.

Dafür musste das Profil zwei Messpunkte richtig lesen, sonst hätte der Regler in die falsche Richtung gearbeitet:

- **Netz:** jetzt 622–624 statt 616–618. 616 ist laut V105 „Out-of-grid power“ (nur externer CT/Zähler) und liefert ohne
  externen CT 0 W. 622–624 folgen der Einstellung intern/extern; so lesen auch evcc, kellerza und der WR selbst. Mit
  externem CT ändert sich nichts.
- **Akku-Vorzeichen:** 590 jetzt mit `scale -1`. 590 heißt „Battery output power“ (+ = Entladen, so liest es evcc);
  DVhub zählt + = Laden. Vorher zeigte `deye-lv` Laden als Entladen.
- **Work Mode 142** wird jetzt per FC 16 geschrieben statt FC 6 (V105 Abschn. 3: nur 03H und 10H offen), wie beim HP3.

Wer die Akku-Leistung in der eigenen Konfiguration schon umgedreht hatte (`points.batteryPowerW.scale` = -1), behält
seinen Wert. Beide Vorzeichen bleiben am Gerät zu prüfen (Feldtest oben, Punkte gelten für LP3 genauso).
