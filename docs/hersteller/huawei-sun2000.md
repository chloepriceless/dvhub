# Huawei SUN2000 + LUNA2000 (direkt) — Anzeige, Abregelung, Akku (Beta)

Stand 06.12.2026. Profil `huawei-sun2000` (`dvhub/hersteller/huawei-sun2000.json`).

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
| 40125 Active Power Percentage Derating | I16, Gain 10 (50,0 % = 500), FC 06 ([SPEC]/[DECOMP]) | 1–100 % | gesicherter Kundenwert |

Ob 40125 im Flash landet, ist offen. Manche Firmware verlangt für Writes eine Installateur-Anmeldung; dann lehnt das
Gerät ab und DVhub meldet den Fehler.

**Gerätekennung:** Vor dem ersten Write liest DVhub den Modell-String ab 30000. Beginnt er nicht mit „SUN2000“, schreibt
DVhub nichts (`inverter_not_supported`).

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

## Akku-Steuerung (Beta, am Gerät ungeprüft)

Quelle: Huawei „Solar Inverter Modbus Interface Definitions“, **Issue 05, 2023-02-16**, Kapitel 3, Energiespeicher-
Register S. 60–67. Huawei gibt das Dokument nur über Partner/Support (support.huawei.com, Anmeldung) heraus; gelesen wurde
die unveränderte Huawei-PDF aus dem ioBroker-Forum
(https://forum.iobroker.net/assets/uploads/files/1699119419919-solar-inverter-modbus-interface-definitions-v5.pdf).

DVhub nutzt das **Zwangsladen/-entladen für eine Dauer** („Forcible charge/discharge“):

| Register | Inhalt (Issue 05) | DVhub schreibt | Freigabe |
|---|---|---|---|
| 47100 Forcible charge/discharge | U16 RW, 0 Stop / 1 Charge / 2 Discharge (S. 64) | 1 bzw. 2, im Band 0 | 0 (Stop) |
| 47247 Forcible charge power | U32 RW, kW mit Gain 1000 = W, [0, max. Ladeleistung] (S. 67) | Ladeleistung (Halten = 0 W) | — |
| 47249 Forcible discharge power | U32 RW, W, [0, max. Entladeleistung] (S. 67) | Entladeleistung | — |
| 47083 Forced charging and discharging period | U16 RW, Minuten, [0, 1440], „The value is not stored.“ (S. 61) | 5 min, jede Minute erneuert | — |
| 47246 Forcible charge/discharge setting mode | U16 RW, 0 = Duration (S. 67) | 0, nur wenn es anders stand | gesicherter Kundenwert |

Reihenfolge je Befehl: Leistung → Dauer → Befehl. Sollwert bis ±300 W: 47100 = 0, der Wechselrichter fährt seinen
eigenen Arbeitsmodus. **Rückfall:** Bleibt DVhub weg, endet das Zwangsladen nach höchstens 5 Minuten, danach gilt der
Arbeitsmodus des Kunden (47086, unberührt). 47246 stellt DVhub nur zurück, solange dort noch DVhubs 0 steht. Scheitert
der Write auf 47246 beim Eintritt, nimmt DVhub sofort zurück und startet kein Zwangsladen ohne Dauer-Modus.

Vor dem ersten Write prüft DVhub: Gerätekennung (30000 „SUN2000“), kein fremdes Zwangsladen (47100 = 0, sonst
`huawei_foreign_control`), Wortreihenfolge der U32-Register. Das Dokument nennt sie nicht; DVhub ermittelt sie aus 47075
(Maximum charging power): genau eine Lesart muss 100 W … 100 kW ergeben, sonst schreibt DVhub nichts
(`huawei_word_order_unknown`).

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

**Netzladen (47087):** Hast du Netzladen erlaubt und steht das Register auf 0, setzt DVhub es beim Laden auf 1 und bei der
Freigabe zurück auf den gesicherten Wert. Ohne Erlaubnis schreibt DVhub es nie.

**Bewusst nicht geschrieben:** 47086 Arbeitsmodus, 47088 Netzlade-Grenz-SoC, 47242/47244 Netzladeleistung
(Kunde/Installateur), 47075/47077
(maximale Leistung, nur gelesen), 47081/47082 Lade-/Entlade-Abschaltkapazität = Min-/Max-SoC (Kundenwerte, H-8),
47084 (I32 „Do not store“: das Dokument sagt nicht, welcher Befehl ihn nutzt). Ladestrom hat kein Register.

**Offen am Gerät:** ob Zwangsladen mit 0 W den Akku wirklich hält; ob 47247/47249 im Flash landen (DVhub schreibt sie
nur bei einer Änderung ab 100 W); ob Zwangsladen aus dem Netz ohne 47087 = 1 lädt; ob ein neuer Write auf 47083 die
Dauer neu startet; Wortreihenfolge (erwartet High-Wort zuerst).

## Geräte

| Klasse | Geräte | Passt? |
|---|---|---|
| Residential 1-phasig | SUN2000-2…6KTL-L1 | ja |
| Residential 3-phasig | SUN2000-3…10KTL-M1, M5-Reihe | ja |
| C&I 3-phasig | SUN2000-12…25K-MB0 / -MAP0, direkt angeschlossen | ja (PV-Stringzählung anders, hier nicht gelesen) |
| Akku | LUNA2000-S0 und -S1 (am Wechselrichter) | ja |
| Netzzähler | Huawei Smart Power Sensor DTSU666-H / DDSU666-H am Wechselrichter | Pflicht für den Netzwert |
| SmartLogger3000 | Anlagen mit mehreren WR | **nein**, eigene Registerwelt |
| EMMA | neuere Anlagen mit EMMA-Gerät | **nein**, eigene Registerkarte (ungeprüft, ob der WR dahinter erreichbar bleibt) |

## Anschluss

- Modbus TCP, Port **502**, Unit-ID **1** (SDongle). Manche Firmware antwortet am internen WLAN-/FE-Port nur auf
  Unit-ID 0; dann `victron.unitId` in `/etc/dvhub/hersteller/huawei-sun2000.json` auf `0` stellen und melden.
- Anlagenadresse in DVhub = IP des SDongle (bzw. des Wechselrichters).
- **Modbus TCP am Gerät freigeben:** mit Installateur-Zugang in der FusionSolar-App, Kommunikationseinstellungen des
  SDongle, „Modbus TCP“ uneingeschränkt freigeben. Zum Lesen ist kein Installateur-Login über Modbus nötig. Der genaue
  Menüpfad hängt von App und Firmware ab (ungeprüft).
- **Nur ein Modbus-Client.** Läuft schon Home Assistant, evcc oder ein zweites DVhub am selben Gerät, kappt jede neue
  Verbindung die alte. Den anderen Client vorher abschalten.
- Zeitlimit je Anfrage 5 s (wie evcc). Huawei antwortet langsamer als andere Geräte.

## Was gelesen wird

Alle Register FC 03 (Holding), 32-bit-Werte High-Wort zuerst.

| Wert | Register | Typ | Umrechnung in DVhub | Beleg |
|---|---|---|---|---|
| Netz gesamt | 37113 | I32, 1 W | `sign −1` (Annahme: Rohwert + = Einspeisung) | Register [SPEC]; Vorzeichen [COMM] evcc `scale −1`, [DECOMP] Plexlog invertiert; Spec selbst [GERÄT] |
| PV gesamt (DC) | 32064 „Input power“ | I32, 1 W | unverändert | [SPEC], evcc ebenso |
| Akku-Leistung | 37765 | I32, 1 W | unverändert (Annahme: Rohwert + = Laden) | Register [SPEC]; Vorzeichen [COMM] evcc `scale −1` bei + = Entladen, [DECOMP]; Spec [GERÄT] |
| SoC | 37760 | U16, 0,1 % | `scale 0.1` | [SPEC], evcc ebenso |
| Hauslast | — | — | Energiebilanz: PV + Bezug − Einspeisung − Akku | kein Lastregister in der Spec |
| Max. Ladeleistung | 47075 | U32, 1 W | nur Anzeige, einmal je Minute | [SPEC], Plexlog liest es |
| Max. Entladeleistung | 47077 | U32, 1 W | nur Anzeige, einmal je Minute | [SPEC], Plexlog liest es |

Vorzeichen in DVhub: Netz + = Bezug, Akku + = Laden.

**„Kein Wert“:** Huawei meldet einen fehlenden Messwert mit dem Höchstwert des Typs (I32 0x7FFFFFFF, U16 0xFFFF,
U32 0xFFFFFFFF; wlcrs). evcc behandelt bei I32 zusätzlich 0x80000000 so. DVhub zeigt dann keinen Wert statt
−2 147 483 647 W oder 6553,5 %. Beim Netz gilt das als Zählerfehler; die Hauslast wird dann nicht gerechnet.

Quellen (abgerufen 18.11.2026): Huawei „Solar Inverter Modbus Interface Definitions“ über die Registerkarte
[wlcrs/huawei-solar-lib](https://github.com/wlcrs/huawei-solar-lib), evcc
[huawei-sun2000-hybrid.yaml](https://github.com/evcc-io/evcc/blob/master/templates/definition/meter/huawei-sun2000-hybrid.yaml),
Zusammenfassung in `.planning/docs/research/2026-11-15-huawei-modbus-control-spec.md` §2–3.

## Was fehlt

| Lücke | Folge | Braucht |
|---|---|---|
| Netz je Phase (37132/37134/37136) | Phasenwerte bleiben leer. Die Register sind nur bei dreiphasigem Zähler belegt und kosten je eine Anfrage mehr am Ein-Client-Gerät | ginge heute als `meter.phases`, erst nach dem Gerätetest |
| Zweiter Wechselrichter / SmartLogger | nicht abgebildet | eigenes Profil |

## Am Gerät prüfen (Feldtest)

Für den ersten Test zusätzlich `DVHUB_READ_ONLY=1` setzen. Das sperrt jeden Modbus-Write im Prozess, unabhängig vom
Profil.

1. **Verbindung:** Laufen Netz, PV und SoC durch? DVhub wartet nach jedem Verbindungsaufbau 1 s, bevor es liest
   (wie evcc; `victron.requestPacing.connectDelayMs`). Fehler direkt nach dem Verbindungsaufbau (Start, nach einem
   Abbruch) trotzdem bitte melden. Häufen sich Zeitüberschreitungen im laufenden
   Betrieb, „Poll Intervall (ms)“ (Einstellungen → Grundsystem, `meterPollMs`) auf 5000 stellen und melden.
2. **Netz-Vorzeichen:** Bei Netzbezug (abends, Akku leer oder nicht entladend) muss DVhub Bezug zeigen. Zeigt es
   Einspeisung, in `/etc/dvhub/hersteller/huawei-sun2000.json` bei `meter` die Zeile `"sign": -1` entfernen und
   melden. Mit dem Netzzähler bzw. der FusionSolar-App vergleichen.
3. **Akku-Vorzeichen:** Akku sichtbar laden lassen. DVhub muss die Akku-Leistung **positiv** zeigen. Ist sie
   negativ, bei `batteryPowerW` `"sign": -1` ergänzen und melden.
4. **Hauslast:** Die abgeleitete Last mit der Verbrauchsanzeige der FusionSolar-App vergleichen. Abweichungen um die
   Wandlerverluste (einige Prozent) sind erwartet.
5. **Ohne Akku:** Liefert 37765 einen Fehler (Diagnose zeigt `batteryPowerW`-Fehler), rechnet DVhub keine Hauslast.
   Dann `batteryPowerW`, `soc` und die beiden Grenzen auf `"enabled": false` stellen und melden.
6. **Unit-ID:** Antwortet nichts, Unit-ID 0 probieren (siehe Anschluss).

Einzelne Register lassen sich mit dem Register-Scan prüfen (`POST /api/meter/scan` mit
`{"host":"<IP>","port":502,"unitId":1,"fc":3,"start":37113,"end":37113,"step":1,"quantity":2,"onlyNonZero":false}`,
Ergebnis per `GET /api/meter/scan`). **Achtung:** Der Scan öffnet eine zweite Verbindung. Bei Huawei kann das die
Sitzung von DVhub kurz unterbrechen; danach baut DVhub sie neu auf.

Ergebnisse bitte an info@bikinibottom.capital.

### Akku-Steuerung prüfen (Beta, bitte mit Rückmeldung)

1. Vorher notieren, was am Gerät eingestellt ist (Arbeitsmodus, 47246).
2. Im Leitstand einen Netz-Sollwert von z. B. +2000 W (Netzladen) setzen, falls Netzladen erlaubt ist, sonst −1500 W
   (Einspeisen aus dem Akku). Im Protokoll stehen `battery_huawei_sun2000_takeover` und `battery_huawei_sun2000_command`; der Akku folgt
   innerhalb von 10–20 s, der Netzpunkt nähert sich dem Sollwert.
3. `battery_huawei_sun2000_blocked` nennt den Grund, wenn DVhub nicht übernimmt (z. B. `huawei_foreign_control`, `huawei_word_order_unknown`).
4. Sollwert löschen: nach spätestens 2 min `battery_huawei_sun2000_released`, am Gerät steht wieder der Wert aus Schritt 1.
5. Not-Halt auslösen: genau eine Rücknahme, danach kein Write mehr (Protokoll prüfen).
