# SOFAR HYD — Anzeige, Abregelung und Akku-Steuerung (Beta)

Stand 18.11.2026. Herstellerprofil `sofar` zum Lesen und Abregeln.

**Anzeige, Abregelung und Akku-Steuerung — Akku-Steuerung am Gerät ungeprüft (Beta)** (Stand 06.12.2026). DVhub
liest die Anlage, regelt für Direktvermarktung und Negativpreis-Schutz ab (Rückspeisebegrenzung AntiReflux
0x1023/0x1024 auf 0 %) und setzt den Netz-Sollwert aus EOS, Plan und Handeingabe über den Passiv-Modus des
Wechselrichters um (0x1110 = 3, Passiv-Block 0x1187–0x118C). Vor jedem ersten Write liest DVhub die Werte am Gerät und
sichert sie (übersteht Neustarts); die Freigabe schreibt genau diese Werte zurück. Ladestrom, Min-SoC und Entladegrenze
schreibt DVhub nicht. Es ist `"beta": true`: auf „stable“ und „dev“ wählbar, in
der Liste mit „(Beta)“ gekennzeichnet und an keinem Gerät getestet.

**Für die Akku-Steuerung gibt es bei diesem Profil keinen eigenen Schalter.** Wer das Profil wählt, erlaubt DVhub, den
Akku zu steuern, sobald ein Plan, eine Zeitplan-Regel oder eine Handeingabe anliegt.

## Akku-Steuerung (Beta, am Gerät ungeprüft)

Quelle: SOFAR „Modbus Protocol – General“ für HYD 5…20K-3PH und HYD3…6K-EP, Stand 23.11.2020, S. 1 (nur FC 0x10,
32 Bit High-Wort zuerst), S. 13 (0x1110) und S. 15 (Passiv-Modus). Code: `dvhub/services/inverter/actuators/sofar.js`.

| Register | Inhalt | DVhub schreibt |
|---|---|---|
| 0x1110 (4368) Energy_Storage_Mode_Control | 0 Self-use, 1 Time of Use, 2 Timing, 3 Passive, 4 Peak Shaving | 3 beim Eintritt, gesicherter Modus bei der Freigabe |
| 0x1184 (4484) Passive_Timeout | s, 0 = aus | 120 beim Eintritt, gesicherter Wert bei der Freigabe |
| 0x1185 (4485) Passive_Timeout_Action | 0 Standby, 1 vorheriger Modus | 1 beim Eintritt, gesicherter Wert bei der Freigabe |
| 0x1187 (4487) Gdes | I32 W, + = Netz → Anlage | Netz-Sollwert |
| 0x1189 (4489) Blo / 0x118B (4491) Bup | I32 W, + = Laden, − = Entladen | beide = Akku-Leistung (fest vorgegeben) |

Eintritt:
- Nur wenn 0x1110 auf Self-use (0) steht.
- Erst Rückfall setzen (0x1184/0x1185 = 120 s, vorheriger Modus), dann den Passiv-Block, dann 0x1110 = 3. Jeder
  Block geht per FC 16 raus und wird zurückgelesen.

Im Betrieb:
- DVhub regelt am SOFAR-Zähler nach: Akku-Leistung jetzt + 0,7 × (Sollwert − Netz).
- Ein neuer Passiv-Block kommt bei einer Änderung ab 100 W, sonst als Lebenszeichen alle 45 s.
- Schweigt DVhub 120 s, kehrt das Gerät selbst in den vorherigen Modus zurück. Das ist ein geräteeigener Rückfall.

Freigabe:
- Erst 0x1110 auf den gesicherten Modus, dann 0x1184/0x1185 und den Passiv-Block auf die gesicherten Werte.
- Auslöser sind: Sollwert im Band ±300 W, Sollwert 2 min nicht aufgefrischt, Not-Halt (einmal), Tor-Absage, Beenden,
  Neustart nach eigener Steuerung.

Keine Übernahme:
- In Time of Use, Timing und Peak Shaving: Das sind Kunden-Abläufe.
- Bei Passiv ohne DVhub: Dann steuert ein anderes EMS.
- Hat jemand den Modus umgestellt, endet DVhubs Steuerung ohne Rückschreiben.
- Hat das Gerät selbst auf den Kundenmodus zurückgeschaltet (Rückfall), lässt DVhub den Modus stehen. Es stellt nur
  0x1184/0x1185 und den Passiv-Block zurück, wo sie abweichen, und setzt beim nächsten frischen Sollwert neu an.
- Vor jeder Freigabe liest DVhub das Gerät neu und stellt nur zurück, was noch in DVhubs Passiv-Betrieb steht.

Bewusst nicht geschrieben:
- **0x118D Gdzup / 0x118F Gdzlo:** Die Doku nennt keine Vorgabe und keine Wechselwirkung mit Blo/Bup.
- **0x1104 Remote_On_Off, Zeitpläne, SoC-Grenzen.**

Ob 0x1110 und der Passiv-Block im Flash landen, sagt die Doku nicht. Deshalb schreibt DVhub höchstens alle 45 s.

Mit der eingebauten Peak-Shaving-Funktion (0x1110 = 4) kommt sich das nicht in die Quere: Peak Shaving läuft bei
diesem Profil über die Akku-Steuerung (Hebel „Netz-Sollwert“).

**Feldtest Akku-Steuerung:**
1. Am Gerät muss „Self-use“ stehen.
2. Im Leitstand −2000 W als Netz-Sollwert setzen (Handeingabe, Entladen ins Netz erlaubt). Am Netzpunkt müssen etwa
   2000 W Einspeisung stehen. Im Protokoll steht `battery_actuator_write`.
3. Die Handeingabe löschen. Das Gerät muss wieder auf Self-use stehen (`battery_actuator_release`).
4. DVhub stoppen, während es steuert. Nach spätestens 120 s muss das Gerät selbst auf Self-use zurück sein.
5. Ergebnis melden.

## Abregelung (Beta)

| Register | Inhalt | Sperren | Freigeben |
|---|---|---|---|
| 0x1024 = 4132 AntiReflux_Power | U16, % der Nennleistung ([SPEC] General) | 0 % | gesicherter Kundenwert |
| 0x1023 = 4131 AntiReflux_Control | 0/1 | 1 | gesicherter Kundenwert |

SOFAR nimmt nur FC 16 an; DVhub schreibt jedes Register einzeln mit FC 16. Ob das Gerät die beiden Register einzeln
annimmt oder nur als Block, ist ungeprüft — lehnt es ab, meldet DVhub einen Fehler statt „gesperrt“. Die Register sind
laut Doku Installateur-Einstellungen.

**Feldtest (Beta, bitte mit Rückmeldung):**

1. Vorher am Gerät bzw. in der App notieren, was unter Anti-Reflux / Einspeisebegrenzung (Ein/Aus und %) steht.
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

**Gerätekennung (Plausibilitätsprüfung):** SOFAR hat kein Kennungsregister. Vor dem ersten Write prüft DVhub, ob 0x0484
(Frequency_Grid, 0,01 Hz) 47–53 oder 57–63 Hz zeigt. Ein fremdes Gerät liefert dort so gut wie nie eine Netzfrequenz.
Steht das Gerät still (0 Hz), schreibt DVhub nichts und liest jede Minute neu, gemeldet wird das einmal
(`inverter_not_supported`). Die Prüfung erkennt den Hersteller, nicht Familie oder Firmware.

## Geräte

SOFAR-Hybrid-Wechselrichter mit der Registerkarte **„SOFAR Modbus Protocol – General“** (Register ab 0x0400):
HYD 5…20K-3PH, HYD 3…6K-EP, HYD-KTL-3PH/-PRO.

**Nicht abgedeckt:** ME3000SP und HYD 3…6K-ES. Sie nutzen eine ältere Karte (ab 0x0200) und teils den Funktionscode
0x42, den DVhub nicht kennt. Woran man die Karte erkennt, steht unten im Feldtest.

## Anschluss

- Am Wechselrichter: RS485, 9600 8N1, Slave-ID 1.
- Empfohlen: **RS485-Ethernet-Gateway** (z. B. Waveshare RS485 TO ETH) im Modus **Modbus TCP**,
  Port 502. In DVhub ist die Anlagenadresse die IP des Gateways.
- Ein Solarman-WLAN-Stick (V5-Protokoll) geht nicht. Laut Community sperrt er teils auch Funktionscodes.
- Ein RS485-Gateway im **Durchreiche-Modus** (transparent, „RTU over TCP“) geht seit E12: im Profil
  (`/etc/dvhub/hersteller/sofar.json`) unter `victron` `"framing": "rtu-over-tcp"` und `"port"` = Port des Gateways
  ergänzen. Dann darf nur DVhub am Gateway fragen (keine zweite Verbindung, kein zweiter Master am Bus). Am Gerät
  ungeprüft; Einzelheiten in `docs/HERSTELLERPROFIL-MIGRIEREN.md` §6.
- Lesen mit Funktionscode 3, alle Werte 16 bit.

## Was gelesen wird

Leistungen meldet SOFAR in 0,01 kW. Das Profil rechnet mit `scale: 10` in Watt um.

| Wert | Register | Typ | Vorzeichen | Beleg |
|---|---|---|---|---|
| Netz | 0x0488 (1160) | I16, 0,01 kW | + = Einspeisung → im Profil gedreht (`sign: -1`) | [SPEC]; Plexlog × −10 |
| Netz je Phase | 0x0493 / 0x049E / 0x04A9 | I16, 0,01 kW | wie die Summe angenommen | [SPEC]; [COMM] |
| PV | 0x0586 + 0x0589 (PV1 + PV2) | U16, 0,01 kW | — | [SPEC]; Plexlog × 10 |
| Akku-Leistung | 0x0606 (Akku 1) | I16, 0,01 kW | + = Laden, unverändert | [SPEC] |
| SoC | 0x0608 (Akku 1) | U16, % | — | [SPEC] |
| Hauslast | 0x04AF (1199) | U16, 0,01 kW | — | [SPEC]; [COMM] „Active Power Load Sys“ |
| Max. Ladestrom | 0x104B (4171) | U16, 0,01 A | — | [SPEC] Installateur-Wert; [COMM] |
| Max. Entladestrom | 0x104C (4172) | U16, 0,01 A | — | [SPEC] Installateur-Wert; [COMM] |

Belege:
- **[SPEC]** SOFAR „Modbus Protocol – General, valid for HYD 5…20K-3PH and HYD3…6K-EP“ (Stand 23.11.2020).
- **Plexlog** SOFAR-Treiber (nur gelesen): liest 0x0488 × −10, PV1 0x0586 × 10, PV2 0x0589 × 10.
- **[COMM]** wills106 `solax_modbus` (`plugin_sofar.py`).

Hinweise:
- **PV** kommt aus zwei getrennten Registern (`combine`). Die Gesamt-PV 0x05C4 hat nur 0,1 kW Auflösung und ist in der
  Herstellerkarte nicht bestätigt.
- **Hauslast** ist 0x04AF. 0x0504 ist laut Community die Off-Grid-/EPS-Leistung, nicht die Hauslast.
- **Akku:** Das Profil liest Akku 1. 0x0485/0x0487 haben in der Herstellerkarte widersprüchliche Vorzeichen und werden
  nicht verwendet.
- **Stromgrenzen** sind die am Wechselrichter eingestellten Werte, keine Live-Grenzen des BMS. DVhub zeigt sie nur an.

## Was fehlt

| Lücke | Folge | Braucht |
|---|---|---|
| Gdzup/Gdzlo im Passiv-Modus | DVhub lässt die erlaubte Einspeisung/den erlaubten Bezug wie vorgefunden; begrenzt das Gerät den Netzaustausch damit, wirkt der Sollwert nur teilweise | Beleg vom Hersteller bzw. Feldtest |
| PV3 und folgende (0x058C ff.) | bei Geräten mit mehr als 2 MPPT fehlt PV; ein fehlendes Register ließe die ganze PV-Summe ausfallen | Adressmaske lesen (E10) |
| Akku 2 ff. (0x060D ff.) bzw. Akku gesamt 0x0667/0x0668 | bei mehreren Akku-Eingängen fehlen die weiteren in Leistung und SoC | Gerätetest, dann ggf. 0x0667/0x0668 |
| Kartenerkennung / Adressmasken | Die Plausibilitätsprüfung (Netzfrequenz 0x0484) sieht nur, dass an der Stelle ein Wert der Karte „General“ steht; Adressmasken prüft DVhub nicht | Kennungsprobe (E10) |
| Legacy-Karte (ME3000SP, HYD-ES) | nicht unterstützt | eigenes Profil, ggf. FC 0x42 |
| Solarman-V5 | geht nicht | eigener Transport (Solarman V5) |

## Am Gerät prüfen (Feldtest)

Für den ersten Test zusätzlich `DVHUB_READ_ONLY=1` setzen. Das sperrt jeden Modbus-Write im Prozess, unabhängig vom
Profil.

1. **Karte:** Mit dem Register-Scan der Diagnose-Seite (oder `POST /api/meter/scan`) lesen: Host = IP des Gateways,
   Unit-ID 1, FC 3, Start = Ende = 1028 (0x0404), Menge 1. Ein Wert 0–7 (SysState, 2 = am Netz) heißt: Karte
   „General“. Kommt ein Fehler, ist es vermutlich die Legacy-Karte; dann passt dieses Profil nicht.
2. **Netz:** Bezug muss positiv erscheinen. Mit dem Netzzähler vergleichen, auch die Phasen.
3. **Akku-Vorzeichen:** Akku laden lassen → DVhub muss die Akku-Leistung **positiv** zeigen.
4. **Mehrere Akkus:** Hat das Gerät mehr als einen Akku-Eingang belegt, per Scan 1639–1641 (0x0667–0x0669) lesen
   und mit 0x0606/0x0608 vergleichen. Bitte melden, dann stellt das Profil auf die Gesamtwerte um.
5. **PV:** Mit dem Display vergleichen. Hat das Gerät mehr als 2 MPPT, fehlt deren Leistung.
6. **Hauslast:** 0x04AF mit der Last im Display vergleichen.

Ergebnisse bitte an info@bikinibottom.capital.
