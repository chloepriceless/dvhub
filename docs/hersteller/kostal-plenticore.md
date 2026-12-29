# Kostal PLENTICORE / PIKO IQ — Anzeige, Abregelung, Akku (Beta)

Stand 06.12.2026. Profil `kostal-plenticore` (`dvhub/hersteller/kostal-plenticore.json`).

**Anzeige, Abregelung und Akku-Steuerung — Akku-Steuerung am Gerät ungeprüft (Beta)** (Stand 06.12.2026). DVhub liest
die Anlage, regelt für Direktvermarktung und Negativpreis-Schutz ab und steuert seit 06.12.2026 den Akku über einen
nachgebildeten Netz-Sollwert (wie beim Sungrow-EMS): EOS-Pläne, Netzladen, Halten, Entladesperre und Peak Shaving
wirken über diesen einen Sollwert. Ladestrom, Min-SoC und Entladegrenze schreibt DVhub nicht. Es ist `"beta": true`: auf „stable“ und „dev“ wählbar, in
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
| 533 (0x215) Active power setpoint | U16, 1–100 %, FC 06, flüchtig ([SPEC] §3.3/§6.2) | 1–100 % | 100 % |

533 ist flüchtig und nicht lesbar zu sichern: Die Freigabe schreibt deshalb 100 %. Eine Grenze, die der Installateur
im Gerät fest eingestellt hat, liegt woanders und bleibt davon unberührt.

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

**Gerätekennung:** Vor dem ersten Write liest DVhub den Wechselrichter-Hersteller ab 0x217 = 535 (16 Register). Enthält
er nicht „KOSTAL“, schreibt DVhub nichts (`inverter_not_supported`).

## Akku-Steuerung (Beta, am Gerät ungeprüft)

Quelle: KOSTAL „Interface description MODBUS (TCP) & SunSpec — PIKO IQ / PLENTICORE, with control information“,
**Revision 2.10, Release 12.11.2026** (ab PLENTICORE G2 SW 02.22, G3 SW 3.07.10), §3.4 „External battery management“
S. 25–26
(https://www.kostal-solar-electric.com/fileadmin/downloadcenter/kse/BA/Protokollbeschreibung/BA_KOSTAL_Interface_MODBUS-TCP_SunSpec_with_Control.pdf),
und die KOSTAL-Online-Betriebsanleitung „External battery control via Modbus (TCP)“
(https://documents.kostal.com/PLENTICORE-MP-G3/BA/en-GB/66838283.html).

**Einschalten (Installateur):** Webserver → Service-Menü → Batterieeinstellungen → „Extern über Protokoll (Modbus TCP)“,
dort auch die Zeit, nach der der Wechselrichter ohne Signal zur internen Steuerung zurückkehrt (muss über 5 s liegen).

| Register | Inhalt (Rev. 2.10) | DVhub |
|---|---|---|
| 0x05 = 5 MODBUS Byte Order | 0 = CDAB (Werk), 1 = ABCD | liest, muss 0 sein |
| 0x438 = 1080 Battery management mode | U8 RO, 0x02 = extern über MODBUS (Note 5) | liest, muss 2 sein |
| 0x40A = 1034 Battery charge power (DC) setpoint, absolute | Float RW, W, FC 0x10; „Negative values will charge the battery, positive values will discharge the battery“ (Note 2) | schreibt −Laden / +Entladen, alle 5 s |

Kostal hat keinen „Eigenverbrauch auf Abruf“: Solange ein Sollwert da ist, regelt DVhub immer (Sollwert 0 W =
Eigenverbrauch durch DVhub). **Freigabe:** einmal 0 W, danach nichts — nach der Rückfallzeit aus dem Webserver regelt
der Wechselrichter wieder selbst. Konfigurationswerte schreibt DVhub keine, darum gibt es nichts zurückzustellen.

Der Regler liest Netz (Zähler am Gerät), Akku, PV und SoC aus den Messwerten des Pollers und rechnet wie der
Sungrow-EMS: Akku-Leistung = jetzige Akku-Leistung + 0,7 × (Sollwert − Netz), begrenzt durch die Lade-/Entladegrenze
des Geräts und der Anlage (`optimizer.maxChargeW`/`maxDischargeW`). Netzladen nur, wenn der Sollwert Bezug verlangt und
Netzladen erlaubt ist; Einspeisen aus dem Akku nur, wenn der Sollwert Einspeisung verlangt und die Einspeisung nicht
gesperrt ist. Jeder Write geht über das Schreibtor (Gerät `battery-<profil>`) und wird zurückgelesen; weicht der
gelesene Wert ab, meldet DVhub `readback_mismatch` und schreibt im nächsten Takt neu. Ohne frischen Sollwert (2 min),
ohne Messwerte oder beim Beenden gibt DVhub das Gerät zurück. **Not-Halt:** DVhub nimmt seine eigenen Vorgaben genau
einmal zurück (unten „Freigabe“) und schreibt danach nichts mehr. Besitz und gesicherte Kundenwerte übersteht einen
Neustart; ohne Sollwert stellt der neue Prozess sie zurück. Regler-Einstellungen stehen im Profil unter
`controlWrite.gridSetpointW.batteryLoop`.

**Bewusst nicht geschrieben:** 0x402 AC-Sollwert (laut Note 8 nur einzelne Modelle; der DC-Sollwert gilt für alle),
0x40E/0x410 maximale Lade-/Entladeleistung und 0x412/0x414 Min-/Max-SoC (RW, aber das Dokument sagt nicht, ob sie nach
dem Rückfall weiter gelten oder gespeichert werden — H-8), 0x408 DC-Ladestrom (ein Sollwert, keine Grenze),
0x500–0x508 Batteriebegrenzung (nur G3 ab SW 03.05).

**Offen am Gerät:** Der DC-Sollwert ist in Dänemark dauerhaft und in Österreich im Gradientenfall gesperrt (Note 9) —
das Gerät lehnt dann ab, DVhub meldet `write_error`. Lage des U8 in 0x438 (DVhub nimmt beide Bytes an). Akku-Vorzeichen
von 582 (Anzeige).

## Geräte

| Geräte | Passt? |
|---|---|
| PLENTICORE plus (G1), PLENTICORE G2, PLENTICORE G3 (Hybrid) | ja |
| PLENTICORE MP G3, PLENTICORE BI G3 | ja |
| PIKO IQ (ohne Akku) | ja, Akku-Werte bleiben 0 (siehe Feldtest) |
| KOSTAL-Zähler (KSEM, KEM) an Position 2 = Netzanschluss | Pflicht für den Netzwert |
| PIKO CI 30–100 | **nein**, eigene Registerkarte (0x3000ff.), kein Akku |
| PIKO MP plus | **nein**, in keinem Register-Dokument |

## Anschluss

- Modbus TCP, Port **1502** (nicht 502), Unit-ID **71**.
- Anlagenadresse in DVhub = IP des Wechselrichters.
- **Modbus am Gerät freischalten:** im Web-UI des Wechselrichters unter Modbus/SunSpec (TCP) aktivieren (Register
  0x02 = 1). DVhub schreibt dieses Register nicht. Ob das Lesen ohne Freischaltung geht, ist ungeprüft.
- **Byte-Reihenfolge auf der Werkseinstellung lassen:** Register 0x05 = 0 = CDAB („little-endian“). Alle Float-Werte
  im Profil sind so gelesen. Wer für eine andere Software auf ABCD (big-endian) umgestellt hat, bekommt in DVhub
  unsinnige Netz- und PV-Werte.
- **Zählerposition:** Der KOSTAL-Zähler muss am Netzanschluss sitzen (Position 2). Bei Position 1 (Hausverbrauch)
  misst 252 den Verbrauch statt des Netzes.
- KOSTAL empfiehlt eine Zykluszeit über 1 s. DVhub fragt je Takt (Standard 2 s, mindestens 1 s) alle Werte
  nacheinander ab.

## Was gelesen wird

Alle Register FC 03. Float = 2 Register, Low-Wort zuerst (CDAB).

| Wert | Register | Typ | Umrechnung in DVhub | Beleg |
|---|---|---|---|---|
| Netz gesamt | 0xFC = 252 „Total active power (powermeter)“ | Float, W | unverändert (+ = Bezug, − = Einspeisung) | [SPEC] |
| PV gesamt | 0x42A = 1066 „Total DC power (Summe aller PV-Eingänge)“ | Float, W | unverändert | [SPEC]; Schneider Wiser KNX und TapHome lesen PV ebenso aus 1066 [COMM] |
| Akku-Leistung | 0x246 = 582 „Actual battery charge/discharge power“ | S16, W | `sign −1` (Annahme: Rohwert + = Entladen) | Register [SPEC]; Vorzeichen nicht in der Spec, abgeleitet aus KOSTALs sonstiger Zählweise (Akkustrom 0xC8, Anlagen-Akkuleistung 0x60D, Akku-Sollwerte: − = Laden) [ANN] |
| SoC | 0x202 = 514 „Battery actual SOC“ | U16, 1 % | unverändert | [SPEC] |
| Hauslast | — | — | Energiebilanz: PV + Bezug − Einspeisung − Akku | die Spec nennt nur den Anteil aus dem Netz (0x6C) |
| Max. Ladeleistung (vom Akku) | 0x434 = 1076 | Float, W | nur Anzeige, einmal je Minute | [SPEC] |
| Max. Entladeleistung (vom Akku) | 0x436 = 1078 | Float, W | nur Anzeige, einmal je Minute | [SPEC] |

Vorzeichen in DVhub: Netz + = Bezug, Akku + = Laden. Float-NaN gilt als „kein Wert“. Für die beiden
Ganzzahl-Register nennt die Spec keinen solchen Wert; DVhub behandelt vorsorglich SoC 0xFFFF und Akku 0x7FFF/0x8000
(±32 767 W) als „kein Wert“, weil sie als Messwert unmöglich sind.

**Warum 1066 statt 0x64 (100) für PV?** Beide heißen „Total DC power“. 1066 ist ausdrücklich die Summe der
PV-Eingänge. Ob 0x64 bei einem Akku am DC-Eingang 3 die Akkuleistung mitzählt, belegt keine Quelle; dann wäre die
Hauslast aus der Bilanz falsch. Firmware ohne 1066 meldet einen PV-Lesefehler statt eines falschen Werts.

**Warum 514 statt 0xD2 (210) für den SoC?** 514 ist ein Ganzzahl-Register und hängt nicht an der Byte-Reihenfolge.
210 (Float) ist die Gegenprobe im Feldtest.

Quellen (abgerufen 18.11.2026): KOSTAL „Interface description MODBUS (TCP) & SunSpec — PIKO IQ / PLENTICORE
(hybrid), with control information“ Rev. 2.9
([PDF](https://www.kostal-solar-electric.com/fileadmin/downloadcenter/kse/BA/Protokollbeschreibung/BA_KOSTAL_Interface_MODBUS-TCP_SunSpec_with_Control.pdf)),
evcc [kostal-plenticore-gen2.yaml](https://github.com/evcc-io/evcc/blob/master/templates/definition/meter/kostal-plenticore-gen2.yaml)
(Port, Unit, CDAB als Standard), [TapHome](https://taphome.com/en/compatibility/plentycoreinverter/) und
[Schneider Wiser KNX](https://www.productinfo.schneider-electric.com/wiser-knx/0000956364-wiser-knx-aug/English/Wiser_KNX_app_0001139974.xml/$/KOSTALPlenticore-1675FA57)
(PV aus 1066), Zusammenfassung in `.planning/docs/research/2026-11-15-kostal-modbus-control-spec.md` §1–2, §4.

**Byte-Reihenfolge:** DVhub liest vor dem ersten Wert und danach alle 10 Minuten Register 0x05 (Kennungsprobe). Steht
es nicht auf 0 (CDAB, Werkseinstellung), wären alle Float-Werte falsch: DVhub zeigt dann Netz, PV, die beiden
Leistungsgrenzen und die daraus gerechnete Hauslast nicht an und nennt den Grund als Hinweis im Leitstand. Akku-Leistung
und Ladestand sind 16-bit-Werte und bleiben sichtbar.

## Was fehlt

| Lücke | Folge | Braucht |
|---|---|---|
| Netz je Phase | Phasenwerte bleiben leer; die Spec führt keine Phasenregister auf | — |
| Gesamt-Hauslast als Register | Last kommt aus der Bilanz | — |

## Am Gerät prüfen (Feldtest)

Für den ersten Test zusätzlich `DVHUB_READ_ONLY=1` setzen. Das sperrt jeden Modbus-Write im Prozess, unabhängig vom
Profil.

1. **Byte-Reihenfolge:** Die Kennungsprobe liest Register 5 selbst; meldet der Leitstand „Kennungsprobe passt
   nicht“, steht es auf 1 (ABCD) — in der Wechselrichter-Einstellung auf CDAB (0) zurückstellen. Netz und PV müssen
   plausibel sein (keine Werte wie 1e-40 oder 1e+30).
2. **Zählerposition und Netz-Vorzeichen:** Bei Netzbezug muss DVhub Bezug zeigen, bei Einspeisung (mittags, Akku
   voll) Einspeisung. Bleibt das Netz auch beim Einspeisen positiv und folgt dem Hausverbrauch, sitzt der Zähler auf
   Position 1 (Hausverbrauch) — dann bitte melden.
3. **Akku-Vorzeichen:** Akku sichtbar laden lassen. DVhub muss die Akku-Leistung **positiv** zeigen. Ist sie
   negativ, in `/etc/dvhub/hersteller/kostal-plenticore.json` bei `batteryPowerW` die Zeile `"sign": -1` entfernen
   und melden.
4. **PV:** Mit dem Web-UI vergleichen. Meldet DVhub einen PV-Lesefehler, kennt die Firmware Register 1066 nicht;
   dann 100 und 1066 per Scan lesen und melden.
5. **SoC:** 514 mit 210 (Float) und dem Web-UI vergleichen.
6. **PIKO IQ ohne Akku:** Liefert 582 einen Fehler, rechnet DVhub keine Hauslast. Dann `batteryPowerW`, `soc` und
   die beiden Grenzen auf `"enabled": false` stellen und melden.

Register-Scan: `POST /api/meter/scan` mit
`{"host":"<IP>","port":1502,"unitId":71,"fc":3,"start":5,"end":5,"step":1,"quantity":1,"onlyNonZero":false}`,
Ergebnis per `GET /api/meter/scan`. Float-Werte zeigt der Scan als zwei Rohwörter (Low-Wort zuerst).

Ergebnisse bitte an info@bikinibottom.capital.

### Akku-Steuerung prüfen (Beta, bitte mit Rückmeldung)

1. Vorher notieren, was am Gerät eingestellt ist (Batteriesteuerung „Extern über Modbus“ und Rückfallzeit).
2. Im Leitstand einen Netz-Sollwert von z. B. +2000 W (Netzladen) setzen, falls Netzladen erlaubt ist, sonst −1500 W
   (Einspeisen aus dem Akku). Im Protokoll stehen `battery_kostal_plenticore_takeover` und `battery_kostal_plenticore_command`; der Akku folgt
   innerhalb von 10–20 s, der Netzpunkt nähert sich dem Sollwert.
3. `battery_kostal_plenticore_blocked` nennt den Grund, wenn DVhub nicht übernimmt (z. B. `kostal_battery_management_not_modbus`).
4. Sollwert löschen: nach spätestens 2 min `battery_kostal_plenticore_released`, am Gerät steht wieder der Wert aus Schritt 1.
5. Not-Halt auslösen: genau eine Rücknahme, danach kein Write mehr (Protokoll prüfen).
