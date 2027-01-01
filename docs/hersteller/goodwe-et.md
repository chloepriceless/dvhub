# GoodWe ET/EH/BT/BH (Hybrid) — Anzeige, Abregelung und Akku-Steuerung (Beta)

Stand 01.01.2027. Profil `goodwe-et` (`dvhub/hersteller/goodwe-et.json`).

**Anzeige, Abregelung und Akku-Steuerung — Akku-Steuerung am Gerät ungeprüft (Beta)** (Stand 06.12.2026). DVhub
liest die Anlage, regelt für Direktvermarktung und Negativpreis-Schutz ab (Einspeisebegrenzung 47509/47510 auf 0 W)
und setzt den Netz-Sollwert aus EOS, Plan und Handeingabe über den EMS-Modus des Wechselrichters um (47511/47512).
Vor jedem ersten Write liest DVhub die Werte am Gerät und sichert sie (übersteht Neustarts); die Freigabe schreibt
genau diese Werte zurück. Ladestrom, Min-SoC und Entladegrenze schreibt DVhub nicht. Es ist `"beta": true`: auf „stable“ und „dev“ wählbar, in
der Liste mit „(Beta)“ gekennzeichnet und an keinem Gerät getestet.

**Die Akku-Steuerung ist ab Werk aus.** Schalter: Einstellungen, „GoodWe-Akkusteuerung (Beta)“ →
„Akku-Steuerung einschalten“ (`goodwe.controlEnabled`). Wer vorher mit diesem Profil gesteuert hat, muss ihn nach dem
Update einmal setzen.

## Vor dem Einschalten lesen: Ohne laufendes DVhub kann das Gerät stehen bleiben

GoodWe lässt eine Frist laufen, sobald ein EMS den Wechselrichter über 47511 führt. Was nach ihrem Ablauf passiert,
steht in Register **47505 „EMS Fallback Mode“** (GoodWe-Protokoll „Third-Party EMS“ V0.1.13,
<https://tr.goodwe.com/Ftp/EN/Downloads/GW_Third-Party-EMS-Protocol_MODBUS-EN.pdf>):

| 47505 | 30 s ohne Befehl an 47511 (laut GoodWe) | DVhub |
|---|---|---|
| 2 | Wechselrichter schaltet ab, auch die PV | steuert nicht, Systemhinweis |
| 3 | zurück in den Eigenverbrauch (laut GoodWe derzeit nur EH/EHB/AES/ETG1) | steuert |
| 10 (Vorgabe) | der letzte Befehl bleibt stehen | steuert |
| anderer Wert oder nicht lesbar | unbekannt | steuert nicht |

DVhub liest 47505 vor dem ersten Befehl und bei jeder Kontrolle während der Steuerung. DVhub schreibt es nie. Ist es während
der Steuerung dreimal in Folge nicht lesbar, gibt DVhub den Akku zurück („Auto“); ein einzelner Lesefehler ändert nichts.

Ein Bericht aus dem Feld (<https://github.com/evcc-io/evcc/issues/36664>, GW15K-ET-20): 47511 sprang rund 40 s nach
**jedem einzelnen** Write auf 255, der Wechselrichter ging in den „Wait Mode“ (Akku und PV standen, einmal 1,5 Tage),
auch nach dem Zurückstellen auf „Auto“. Welchen Wert 47505 dort hatte, steht nicht im Bericht. Ein ESA behielt den Wert
stundenlang (dort im Kommentar).

Was DVhub dagegen tut, solange es läuft:
- Der eigene Befehl wird alle 10 s neu geschrieben.
- Nach der Rückgabe liest DVhub 47511 alle 5 s weiter. Bleibt „Auto“ stehen, schreibt es nichts.
- Steht 255 da, schreibt DVhub „Auto“ und frischt es von da an alle 10 s auf (Systemhinweis). Eine andere Betriebsart
  fasst es nicht an. Das gilt auch nach einem Update oder Neustart und bei ausgeschaltetem Schalter, sofern DVhub an
  dieser Anlage schon einmal gesteuert hat.
- **Not-Halt:** DVhub nimmt seinen Befehl einmal zurück. Fällt das Gerät danach auf 255, schreibt DVhub weiter „Auto“,
  und nur „Auto“. Ohne das bliebe die Anlage stehen. An Geräten ohne diesen Rückfall schreibt DVhub nach dem Not-Halt
  nichts mehr.

Was DVhub **nicht** verhindern kann (Ausfall: Stromausfall der Box, Absturz, Netzwerk weg; ebenso Beenden, Neustart,
Update): Auf einem betroffenen Gerät bleibt die Anlage rund 40 s nach dem letzten Write stehen, auch wenn dieser Write
„Auto“ war. Sie läuft erst wieder, wenn DVhub sie erreicht oder jemand den Wechselrichter neu startet. Das Auffrischen
endet erst durch: Akku-Steuerung ausschalten, DVhub stoppen, Wechselrichter neu starten, DVhub starten.

Ein Wechselrichter auf 255 gilt nach DVhubs Lesart als Rückfall. Wer ihn an einer Anlage, die DVhub steuert, bewusst über
Modbus auf „Stopped“ setzt, wird von DVhub wieder auf „Auto“ geholt.

## Akku-Steuerung (Beta, am Gerät ungeprüft)

Quelle: GoodWe „Modbus Protocol Hybrid — For Energy Storage Inverters“, Ver. 1.2 vom 02.02.2024
(<https://en.goodwe.com/Ftp/EN/Downloads/GW_Third-Party-EMS-Protocol_MODBUS-EN.pdf>), S. 133 und S. 164–165
(Tabelle 8-16). Code: `dvhub/services/inverter/actuators/goodwe-et.js`.

| Register | Inhalt | DVhub schreibt |
|---|---|---|
| 47511 EMS Power Mode | U16, Flash N (S. 133) | 0x000B Charge-BAT (Laden), 0x000C Discharge-BAT (Entladen), 0x0008 Battery standby (Halten), 0x0001 Auto (Rückgabe, Auffrischen) |
| 47512 EMS Power Set | U16, 0–10 000 W, Flash N (S. 133) | Akku-Leistung in W (0 bei Halten) |

Ablauf:
- DVhub regelt den Netz-Sollwert selbst nach. Grundlage ist der GoodWe-Zähler am Netzpunkt.
- Die Akku-Leistung rechnet DVhub so: Akku-Leistung jetzt + 0,7 × (Sollwert − Netz). Der Wert ist auf 10 000 W begrenzt.
- Geschrieben wird beides in einem Block (FC 16), danach liest DVhub zurück.
- Geschrieben wird, wenn der Befehl wechselt oder sich die Leistung um mindestens 100 W ändert, und sonst alle 10 s
  als Auffrischung.
- Sollwerte bis ±300 W heißen Eigenverbrauch. Dann stellt DVhub die gesicherten Werte zurück, das ist normalerweise
  „Auto“ (0x0001).

Wann DVhub übernimmt und wann nicht:
- DVhub übernimmt nur, wenn 47511 auf „Auto“ steht (oder auf 255, siehe oben) und 47505 auf 3 oder 10.
- Steht in 47511 etwas anderes (z. B. Import-AC aus der App), steuert etwas anderes. Dann schreibt DVhub nichts und meldet
  `battery_actuator_foreign`.
- Spätestens alle 30 s liest DVhub den Modus neu. Hat ihn jemand umgestellt, endet DVhubs Steuerung, ohne dass DVhub
  etwas zurückschreibt.

Zurück auf die gesicherten Werte geht es:
- wenn der Sollwert 2 min nicht aufgefrischt wurde,
- beim Not-Halt (einmal; Ausnahme 255, siehe oben),
- wenn der Schalter ausgeschaltet wird,
- wenn ein Tor den Sollwert ablehnt (z. B. Netzladen nicht erlaubt),
- beim Beenden,
- nach einem Neustart, wenn DVhub vorher gesteuert hat.

Bewusst nicht geschrieben:
- **47117/47118** (API Remote TimeOut): Was das Gerät bei Ablauf tut, beschreibt die Doku nicht.
- **42101**: ein Parameter der Gewerbe-Reihe.
- **47505 EMS Fallback Mode** (früher „Manufacturer Code“): nur gelesen. Er liegt im Flash. Andere EMS setzen ihn laut
  Quelltext auf 2; dann steuert DVhub nicht.
- **SoC-Grenzen und App-Modus 47000.**

Vor jeder Freigabe liest DVhub das Gerät neu und stellt nur zurück, was noch in DVhubs Betrieb steht. Unter dem
Entlade-Boden (`optimizer.hardFloorSocPct`, Vorgabe 5 %) hält DVhub den Akku, statt zu entladen.

**Bei 47505 = 10 gibt es keinen Rückfall:** Fällt DVhub aus, bleibt der letzte Befehl stehen (auch Netzladen), bis DVhub
wieder läuft oder der Wechselrichter neu startet. 47511 ist flüchtig.

**Verbindung ändern:** Erst die Akku-Steuerung ausschalten und warten, bis das Gerät auf „Auto“ steht, dann IP, Port oder
Unit-ID ändern. Sonst schreibt DVhub an die bisherige Verbindung nichts mehr: Bei ausgeschaltetem Schalter bleibt ein Gerät,
das auf 255 steht, so stehen.

**Feldtest Akku-Steuerung:**
1. In der App notieren, welcher Betriebsmodus eingestellt ist.
2. Im Leitstand einen Netz-Sollwert von −2000 W setzen (Handeingabe, Entladen ins Netz erlaubt). DVhub muss den Akku
   entladen, bis am Netzpunkt etwa 2000 W Einspeisung stehen. Im Protokoll steht `battery_actuator_write`.
3. Die Handeingabe löschen. Danach muss das Gerät wieder auf „Auto“ stehen, und im Protokoll steht
   `battery_actuator_release`. Danach zehn Minuten beim Gerät bleiben: Läuft es weiter? Steht der Systemhinweis zum
   Rückfall da?
4. Den Not-Halt auslösen, während DVhub steuert. Das Gerät muss sofort auf „Auto“ zurückgehen.
5. Ergebnis mit Firmware-Stand (ARM/DSP) melden, auch „Rücklesung weicht ab“.

## Abregelung (Beta)

| Register | Inhalt | Sperren | Freigeben |
|---|---|---|---|
| 47509 Feed Power Enable | 0/1, Flash | 1 (zuerst) | gesicherter Kundenwert |
| 47510 Feed Power Parameter | S16, 1 W, Flash ([SPEC] §3.1) | 0 W | gesicherter Kundenwert |

Reihenfolge beim Sperren: erst 47509 = 1, dann 47510 = 0 W — sonst greift die Grenze laut GoodWe-Protokoll nicht.
Beide liegen im Flash. DVhub schreibt sie nur beim Wechsel Sperren/Freigeben.
Die Freigabe zählt gegen das Tages-Schreibbudget der Abregelung; eine Sperre hält das Budget nie auf. Lehnt das Gerät
den Sperrwert ab (Rücklesung weicht ab), versucht DVhub es nach drei Absagen nur noch alle 10 Minuten und meldet
`dv_lock_refused_hold` — so wird der Gerätespeicher nicht alle paar Sekunden beschrieben. Bei einem
Verbindungsfehler versucht DVhub es weiter in jedem Takt. Über 30 kW oder im Parallelbetrieb gilt 42004 statt 47510 — dafür ist das Profil
nicht gedacht.

**Feldtest (Beta, bitte mit Rückmeldung):**

1. Vorher am Gerät bzw. in der App notieren, was unter „Export Power Limit“ (Ein/Aus und Watt) steht.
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

**Gerätekennung:** Vor dem ersten Write liest DVhub den Modellnamen ab 35011 (5 Register, z. B. „GW10K-ET“). Enthält er
nicht „GW“, schreibt DVhub nichts (`inverter_not_supported`). OEM-Geräte mit eigenem Modellnamen erkennt DVhub deshalb
nicht. Die Prüfung erkennt den Hersteller, nicht die Firmware.

## Geräte

| Geräte | Passt? |
|---|---|
| ET, EH, BT, BH (ARM205-Firmware-Familie), ET Plus, ESA, mit Lynx-Home-Speicher (F/U/C) | ja |
| GoodWe-Zähler am Wechselrichter | Pflicht für den Netzwert |
| Firmware vor ARM09 | Netz liegt dort nur in 36008 (S16), siehe Feldtest |
| Netzgeführte GoodWe-WR (DT-Serie) und ältere Familien mit eigener Karte | **nein** |
| Gerät im SunSpec-Modus (Register 45153 = 1) | **nein** (Werkseinstellung ist 0 = GoodWe-Karte) |

## Anschluss

- Modbus TCP, Port **502**, Slave-ID **247** (Werkseinstellung, Register 45127).
- Modbus TCP gibt es nur mit **LAN-Kit** (WiFi+LAN-Modul). Ohne geht nur RS485 (9600 8N1) über ein Gateway im Modus
  Modbus TCP.
- Anlagenadresse in DVhub = IP des LAN-Kits (bzw. des Gateways).
- Ohne DC und ohne AC (nachts dunkel und netzlos) antwortet das Gerät nicht. Dann meldet DVhub Lesefehler, bis es
  wieder antwortet.

## Was gelesen wird

Alle Register FC 03, 32-bit-Werte High-Wort zuerst.

| Wert | Register | Typ | Umrechnung in DVhub | Beleg |
|---|---|---|---|---|
| Netz gesamt | 36025 „Meter Total Active Power“ (ab ARM09; = Quelle von 10418) | S32, 1 W | `sign −1` (Annahme: Rohwert + = Einspeisung) | Register [SPEC]; Vorzeichen [COMM] evcc `scale −1`; Spec [GERÄT] |
| PV | 35105 + 35109 + 35113 + 35117 (PV1–PV4 Power) | je U32, 1 W | summiert (`combine`) | [SPEC], evcc liest dieselben vier |
| Akku-Leistung | 35182 „Battery1 Power“ (= Quelle von 10414) | S32, 1 W | `sign −1` (Annahme: Rohwert + = Entladen) | Register [SPEC]; Vorzeichen [COMM] evcc unverändert bei + = Entladen; Spec „BMS-Konvention“ [GERÄT] |
| SoC | 37007 „BMS1 SOC“ (= Quelle von 10472) | U16, 1 % | unverändert | [SPEC], evcc ebenso |
| Hauslast | — | — | Energiebilanz: PV + Bezug − Einspeisung − Akku | kein Lastregister in der Spec (10416 ist nur der Back-up-Ausgang) |

Vorzeichen in DVhub: Netz + = Bezug, Akku + = Laden. Meldet das Gerät „kein Wert“ (SoC 0xFFFF, PV-String
0xFFFFFFFF; so liest evcc diese Register), bleibt der Wert leer statt einer Zahl wie 6553 % oder 4,3 GW. Ein
String ohne Wert macht die PV-Summe unbekannt.

**Warum nicht der EMS-Block 10400ff.?** Die Spec empfiehlt den zusammengefassten Block (10412 PV, 10414 Akku,
10418 Netz, 10472 SoC). Er verweist auf genau die Rohregister oben. Die Rohregister stehen ebenso in der Spec und
werden von evcc im Feld gelesen; ob der 104xx-Block auf jeder ET-Firmware existiert, belegt keine Quelle. Er bleibt
die Alternative, falls ein Rohregister am Gerät fehlt.

Quellen (abgerufen 18.11.2026): GoodWe „Third-Party EMS Protocol — MODBUS“
([PDF](https://en.goodwe.com/Ftp/EN/Downloads/GW_Third-Party-EMS-Protocol_MODBUS-EN.pdf)), evcc
[goodwe-hybrid.yaml](https://github.com/evcc-io/evcc/blob/master/templates/definition/meter/goodwe-hybrid.yaml).

## Was fehlt

| Lücke | Folge | Braucht |
|---|---|---|
| Sicherer Rückfall auf jeder Firmware | siehe oben: Anlage steht bzw. letzter Befehl bleibt | Messung am Gerät, mit abgelesenem 47505 |
| Netz je Phase (10481/10483/10485 → 36127/36129/36131) | Phasenwerte bleiben leer | ginge heute als `meter.phases`, erst nach dem Gerätetest |
| Zweiter Speicher (35264/39005) | zweiter Akku fehlt | eigener Punkt bzw. `combine`, erst nach Gerätetest |
| Gerätegrenzen | die Spec nennt nur Energie (10476/10478 Wh), keine Lade-/Entladeleistung | — |
| Firmware-/Familienprüfung | Die Gerätekennung prüft „GW“ im Modellnamen, aber nicht, ob eine ET-Firmware ab ARM09 antwortet | Kennungsprobe (E10) |

## Am Gerät prüfen (Feldtest)

Für den ersten Test zusätzlich `DVHUB_READ_ONLY=1` setzen. Das sperrt jeden Modbus-Write im Prozess, unabhängig vom
Profil.

1. **Netz-Vorzeichen:** Bei Netzbezug muss DVhub Bezug zeigen. Zeigt es Einspeisung, in
   `/etc/dvhub/hersteller/goodwe-et.json` bei `meter` die Zeile `"sign": -1` entfernen und melden. Mit dem
   Netzzähler bzw. der SEMS-App vergleichen.
2. **Akku-Vorzeichen:** Akku sichtbar laden lassen. DVhub muss die Akku-Leistung **positiv** zeigen. Ist sie
   negativ, bei `batteryPowerW` die Zeile `"sign": -1` entfernen und melden.
3. **Netz bleibt 0 W bei älterer Firmware:** Dann liegt das Netz vermutlich nur in 36008 (S16). Per Register-Scan
   36008 und 36025 lesen und melden.
4. **PV:** Summe mit der SEMS-App vergleichen. Meldet DVhub einen PV-Lesefehler, fehlt einer der vier
   String-Register; bleibt PV leer, meldet ein unbelegter String „kein Wert“. In beiden Fällen 35105–35118 und
   10412 per Register-Scan lesen und melden.
5. **Hauslast:** Die abgeleitete Last mit der Verbrauchsanzeige der App vergleichen. Abweichungen um die
   Wandlerverluste (einige Prozent) sind erwartet.

Register-Scan: `POST /api/meter/scan` mit
`{"host":"<IP>","port":502,"unitId":247,"fc":3,"start":36008,"end":36025,"step":17,"quantity":2,"onlyNonZero":false}`,
Ergebnis per `GET /api/meter/scan` (Spalte `s16` = vorzeichenbehaftete Wörter).

Ergebnisse bitte an info@bikinibottom.capital.
