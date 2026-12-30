# SolarEdge StorEdge (SunSpec + Akku) — Anzeige, Abregelung, Akku (Beta)

Stand 06.12.2026. Profil `solaredge-storedge` (`dvhub/hersteller/solaredge-storedge.json`).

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
| 0xF001 = 61441 Active Power Limit | U16, 0–100 %, dynamisch ([SPEC]) | 1–100 % | gesicherter Kundenwert |

**Voraussetzung (einmalig, Installateur):** erweiterte Leistungssteuerung an (F142 = 1, F104 = 4, Commit F100). DVhub
schreibt diese Einstellungen nicht; ohne sie wirkt 0xF001 nicht. Der Regler geht nie unter 1 %, weil 0 % das
AC-Relais öffnen kann.

**Abgleich mit Plexlog und Community (06.12.2026):** Plexlog schreibt in seinem SolarEdge-Treiber die Zahl 61442, legt
aber vorher einen Registerversatz von −1 an (`new ModBusRTU(-1, …)`, ebenso in der TCP-Fassung) — auf dem Draht ist das
0xF001, dasselbe Register wie bei DVhub. Ein zweiter Plexlog-Weg (Versatz 0) schreibt nach 0xF100 einen 32-Bit-Block ab
0xF002; das ist eine andere Steuerart, die DVhub nicht nutzt. Die Community (Home-Assistant-Integration
solaredge-modbus-multi, evcc) schreibt die Wirkleistungsgrenze ebenfalls auf 0xF001.

**Gerätekennung:** Vor dem ersten Write liest DVhub den SunSpec-Common-Block (Hersteller ab 40004). Steht dort nicht
„SolarEdge“, schreibt DVhub nichts (`inverter_not_supported`).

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

Quelle: SolarEdge „Technical Note – Power Control Protocol for SolarEdge Inverters“, **Version 1.3, Nov. 2017**,
„StorEdge Control and Status Block“ S. 16–18, „Battery Status and Information Block“ S. 19–20, Appendix B S. 26. Das
Original (https://knowledge-center.solaredge.com/sites/kc/files/application_note_power_control_configuration.pdf) liegt
hinter einer Cloudflare-Prüfung, die DVhub-Entwicklung nicht umgeht; gelesen wurde die unveränderte SolarEdge-PDF
(Autor „SolarEdge Ltd.“) aus https://github.com/nmakel/solaredge_modbus/tree/master/documents.

DVhub nutzt **Remote Control** des StorEdge-Blocks:

| Register | Inhalt (v1.3) | DVhub | Freigabe |
|---|---|---|---|
| 0xF142 / 0xF104 | Advanced Power Control = 1 / Reactive Power Config = 4 (S. 16) | liest, Installateur | — |
| 0xE000 Export Control Mode | muss für Remote Control aus sein (App. B) | liest; eine Einspeisebegrenzung schaltet DVhub nie ab | — |
| 0xE004 Storage Control Mode | 1 Eigenverbrauch, 2 TOU, 3 Backup, 4 Remote | 4 (vorher gesichert; stand schon 4 → fremder Regler, keine Übernahme) | gesicherter Kundenwert |
| 0xE00A Remote Control Default Mode | Rückfall nach Ablauf des Zeitlimits | 7 (Kunde fuhr Eigenverbrauch) bzw. 1 (nur PV-Überschuss, Empfehlung App. B) | gesicherter Kundenwert |
| 0xE005 AC Charge Policy | 1 = Netzladen immer erlaubt | liest; ohne 1 lädt DVhub nur aus PV | — |
| 0xE00B Command Timeout | Uint32, s (0–86400) | 60 s, alle 20 s erneuert | — |
| 0xE00E / 0xE010 Charge / Discharge Limit | Float32, W | Leistung des Befehls | — |
| 0xE00D Command Mode | 0 Off, 2 PV zuerst, 3 PV + Netz, 4 max. Export, 5 nur Last, 7 Eigenverbrauch | je Befehl | 7 |

Reihenfolge je Befehl: Zeitlimit → Grenze → Modus. Sollwert bis ±300 W: Modus 7 (Eigenverbrauch des Geräts). Akku
halten: Modus 0. **Rückfall:** Bleibt DVhub weg, fällt das Gerät nach 60 s auf 0xE00A zurück. **Freigabe:** Modus 7,
dann 0xE004 und 0xE00A genau auf die gesicherten Kundenwerte — jeweils nur, solange dort noch DVhubs eigener Wert
steht (hat der Kunde einen davon inzwischen geändert, bleibt seiner). Scheitert ein Write beim Eintritt, nimmt DVhub
sofort zurück, was es schon gesetzt hat, und versucht es im nächsten Takt neu. Stellt der Kunde oder ein anderer Regler
0xE004 von 4 weg, schickt DVhub keinen Befehl mehr und stellt nur seinen Rückfallwert 0xE00A zurück. Konfig-Writes
(0xE004/0xE00A) höchstens 20 je Tag.

Wortreihenfolge der 32-bit-Register: v1.3 nennt sie nicht. DVhub ermittelt sie aus 0xE144 (Battery 1 Max Charge
Continuous Power, Float32): genau eine Lesart muss 100 W … 100 kW ergeben, sonst schreibt DVhub nichts
(`solaredge_word_order_unknown`); dieselbe Reihenfolge gilt für 0xE00B/0xE00E/0xE010 und die Lesungen 0xF142/0xF104.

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

**Bewusst nicht geschrieben:** 0xE005/0xE006/0xE008 (AC-Lade-Politik, -Grenze, Backup-Reserve: Kundenwerte),
0xE000–0xE002 Export Control, 0xF142/0xF104/0xF100 (Installateur). Min-SoC hat kein Register (0xE008 gilt nur Backup-
Geräten), Ladestrom keins; die Entladegrenze 0xE010 wirkt nur im Remote-Befehl.

**Offen am Gerät:** Wortreihenfolge (Profil-Lesepunkte nehmen Low-Wort zuerst an); ob 0xE004/0xE00A im Flash landen
(darum Tagesgrenze); Vorrang einer Leistungsbegrenzung (laut v1.3 haben „advanced power limits“ höheren Vorrang).

## Geräte

| Geräte | Passt? |
|---|---|
| SolarEdge-WR mit StorEdge-Akku: SE…K-RWS (3-phasig), HD-Wave StorEdge (1-phasig), Akku BYD/LG RESU oder SolarEdge Home Battery | ja |
| SolarEdge-Zähler (Export+Import) am Netzanschluss, 3-phasig Stern (SunSpec-Modell 203) | Pflicht für den Netzwert |
| 1-phasiger Zähler (Modell 201) oder Dreieck (204) | erst nach Umstellung im Profil (siehe Feldtest) |
| Synergy-WR (mehrere Leistungsteile) | ja, der Zähler wird per Scan gefunden |
| Home Hub / 48-V-Home-Battery | **ungeprüft**: Foren berichten, dass die Akkudaten per Modbus fehlen |
| SolarEdge-WR ohne Akku | **nein**: die Akku-Bank fehlt, und neuere Firmware hängt bei unbekannten Registern |

## Anschluss

- Modbus TCP, Port **1502**, Unit-ID **1**. In der SetApp unter Kommunikation → LAN → Modbus/TCP einschalten. Die
  erste Verbindung muss laut Community innerhalb von zwei Minuten kommen, sonst Modbus aus- und wieder einschalten.
- Anlagenadresse in DVhub = IP des Wechselrichters.
- **Nur eine Modbus-Verbindung.** Läuft schon Home Assistant, evcc oder ein Proxy am Gerät, weist der Wechselrichter
  DVhub ab. Den anderen Client vorher abschalten.
- **Akkudaten:** Sie sind nicht auf jedem System per Modbus offen; teils schaltet sie erst der SolarEdge-Support frei.
  Ohne sie zeigt DVhub weder Akku noch PV (siehe unten).
- Nach einem Firmware-Update hängt Modbus manchmal; dann Modbus in der SetApp aus- und wieder einschalten.

## Was gelesen wird

Alle Register FC 03 (Holding). SunSpec-Register High-Wort zuerst mit Skalenfaktor, den DVhub in jedem Takt in
derselben Anfrage wie den Wert liest. Die Akku-Bank (0xE100ff.) ist Float32 mit Low-Wort zuerst.

| Wert | Register | Typ | Umrechnung in DVhub | Beleg |
|---|---|---|---|---|
| Netz gesamt | SunSpec-Zähler 203, W (Offset 16) mit W_SF (Offset 20); ohne Synergy 40206/40210 | I16 × 10^SF | `sign −1` (Annahme: Rohwert + = Einspeisung) | Register [SPEC]; Vorzeichen [COMM] evcc `203:W` mit `scale −1`; Spec nennt keine Richtung |
| PV | 40100 DCW mit DCW_SF 40101, plus Akku 0xE174 | I16 × 10^SF + Float32 | PV = DC-Leistung + Akku-Leistung (+ = Laden) | DCW [SPEC]; Rechenweg [COMM] evcc |
| Akku-Leistung | 0xE174 = 57716 | Float32, W | unverändert (Annahme: Rohwert + = Laden) | Register [SPEC]; Vorzeichen [COMM] evcc `scale −1` bei + = Entladen, [DECOMP] Plexlog ×(−1) |
| Ladestand | 0xE184 = 57732 „State of Energy“ | Float32, % | unverändert | [SPEC]; evcc und Plexlog lesen ihn als SoC |
| Hauslast | — | — | Energiebilanz: PV + Bezug − Einspeisung − Akku | kein Lastregister |
| Max. Ladeleistung (dauerhaft) | 0xE144 = 57668 | Float32, W | nur Anzeige, einmal je Minute | [SPEC] |
| Max. Entladeleistung (dauerhaft) | 0xE146 = 57670 | Float32, W | nur Anzeige, einmal je Minute | [SPEC] |

Vorzeichen in DVhub: Netz + = Bezug, Akku + = Laden.

**Warum PV = DC + Akku:** Bei StorEdge sitzt der Akku am DC-Bus. Die DC-Leistung des Wechselrichters (40100) sinkt
beim Laden und steigt beim Entladen. Die reine PV-Leistung ist deshalb DC-Leistung plus Akku-Leistung (Laden
positiv); evcc rechnet genauso. Daraus folgt für die Hauslast PV + Netz − Akku = DC-Leistung + Netz. Die Hauslast
hängt damit nicht vom Akku-Vorzeichen ab, wohl aber die PV-Anzeige.

**Skalenfaktoren:** SolarEdge ändert W_SF und DCW_SF je nach Leistungsbereich. DVhub liest Wert und Faktor in einer
Anfrage (Zähler 40206–40210, PV 40100–40101), damit beide zur selben Messung gehören.

**Warum der Zähler per Scan, PV fest:** Der Wechselrichterblock liegt laut SolarEdge immer ab 40069, der Zähler 1 ab
40121. Bei Synergy-Geräten steht dort aber erst das MPPT-Modell 160, und der Zähler rutscht um 50 oder 70 Register
nach hinten. Den Zähler sucht DVhub darum per SunSpec-Scan. PV bleibt auf der festen Adresse, weil DVhub je Punkt nur
ein SunSpec-Modell suchen kann und der Wechselrichter je nach Phasenzahl 101 oder 103 meldet.

**„Kein Wert“:** SunSpec meldet „nicht implementiert“ als 0x8000 (Wert und Skalenfaktor), die Akku-Bank als Float-NaN
(0xFFFFFFFF). DVhub zeigt dann keinen Wert. Beim Netz gilt das als Zählerfehler. Fehlt ein PV-Summand (DC-Leistung
oder Akku), ist auch PV unbekannt; die Hauslast wird dann nicht gerechnet.

Quellen (abgerufen 18.11.2026): SolarEdge „SunSpec Implementation Technical Note“ v2.4 und „Power Control Protocol
for SolarEdge Inverters“ v1.3 (Kopien im Repo [nmakel/solaredge_modbus](https://github.com/nmakel/solaredge_modbus)),
evcc [solaredge-hybrid.yaml](https://github.com/evcc-io/evcc/blob/master/templates/definition/meter/solaredge-hybrid.yaml),
[WillCodeForCats/solaredge-modbus-multi](https://github.com/WillCodeForCats/solaredge-modbus-multi) (Known Issues),
Zusammenfassung in `.planning/docs/research/2026-11-15-solaredge-modbus-control-spec.md` §1–2.

**Kennungsprobe:** DVhub liest vor dem ersten Wert und danach alle 10 Minuten den Hersteller im SunSpec-Common-Modell
(40004, 16 Register). Beginnt er nicht mit „SolarEdge“, zeigt DVhub keinen Wert an — Akku-Bank, PV-Rechenweg und
Zähler-Vorzeichen gelten nur für SolarEdge — und nennt den Grund als Hinweis im Leitstand. Die Akku-Bank liest DVhub
an einem fremden Gerät dann gar nicht erst (neuere SolarEdge-Firmware hängt an unbekannten Registern, andere Geräte
womöglich auch).

## Was fehlt

| Lücke | Folge | Braucht |
|---|---|---|
| Mehrere SunSpec-Modelle je Punkt (Zähler 201/203/204) | ein 1-phasiger oder Dreieck-Zähler bleibt unaufgelöst (Zählerfehler) | Modell-Liste je Punkt in der Engine; bis dahin Profil anpassen |
| Netz je Phase (Modell 203 WphA–C) | Phasenwerte bleiben leer; je eine Anfrage mehr am Ein-Client-Gerät | ginge heute als `meter.phases` mit `sunspec`, erst nach dem Gerätetest |
| Akku ohne Modbus-Freigabe | Akku, SoC, PV und Hauslast leer | Freischaltung durch SolarEdge; ein „PV ohne Akku“-Rückfall fehlt in der Engine |
| Akku 2 und 3 (0xE200, 0xE300) | nicht gelesen | weitere Punkte |
| Status 40107 (5 = abgeregelt) | nicht angezeigt | Statuspunkt |

## Am Gerät prüfen (Feldtest)

Für den ersten Test zusätzlich `DVHUB_READ_ONLY=1` setzen. Das sperrt jeden Modbus-Write im Prozess, unabhängig vom
Profil.

1. **Verbindung und Scan:** Im Log muss `sunspec_scan_ok` mit den Modellen `1, 101/103, 1, 203` stehen. Fehlt 203
   (`missing: meter`), meldet der Zähler 201 oder 204: in `/etc/dvhub/hersteller/solaredge-storedge.json` bei
   `meter.sunspec` `"model": 203` durch die gemeldete Zahl ersetzen und melden.
2. **Netz-Vorzeichen:** Bei Netzbezug (abends, Akku leer) muss DVhub Bezug zeigen. Zeigt es Einspeisung, bei `meter`
   die Zeile `"sign": -1` entfernen und melden.
3. **Akku-Vorzeichen:** Akku sichtbar laden lassen. DVhub muss die Akku-Leistung **positiv** zeigen. Ist sie negativ,
   bei `batteryPowerW` `"sign": -1` ergänzen **und** beim zweiten Eintrag von `pvPowerW.combine` ebenso, dann melden.
4. **PV:** Mit der SolarEdge-App vergleichen, am besten während der Akku lädt. Liegt DVhub um die doppelte
   Ladeleistung daneben, stimmt das Akku-Vorzeichen nicht (Punkt 3).
5. **Akkudaten fehlen:** Zeigt die Diagnose bei `batteryPowerW` keinen Wert, sind die Akkudaten nicht freigeschaltet.
   Dann bitte melden (mit Wechselrichter- und Akkutyp).
6. **Hauslast:** Mit dem Verbrauch in der SolarEdge-App vergleichen. Die Wandlerverluste zählen hier zur Last;
   einige Prozent Abweichung sind erwartet.

Einzelne Register lassen sich mit dem Register-Scan prüfen. **Vorsicht:** SolarEdge erlaubt nur eine Verbindung,
und neuere Firmware hängt bei unbekannten Registern. Nur bekannte Adressen lesen, z. B. `POST /api/meter/scan` mit
`{"host":"<IP>","port":1502,"unitId":1,"fc":3,"start":40206,"end":40210,"step":1,"quantity":1,"onlyNonZero":false}`
(Ergebnis per `GET /api/meter/scan`), und DVhub dafür kurz anhalten.

Ergebnisse bitte an info@bikinibottom.capital.

### Akku-Steuerung prüfen (Beta, bitte mit Rückmeldung)

1. Vorher notieren, was am Gerät eingestellt ist (Storage Control Mode, Default Mode, AC Charge Policy).
2. Im Leitstand einen Netz-Sollwert von z. B. +2000 W (Netzladen) setzen, falls Netzladen erlaubt ist, sonst −1500 W
   (Einspeisen aus dem Akku). Im Protokoll stehen `battery_solaredge_storedge_takeover` und `battery_solaredge_storedge_command`; der Akku folgt
   innerhalb von 10–20 s, der Netzpunkt nähert sich dem Sollwert.
3. `battery_solaredge_storedge_blocked` nennt den Grund, wenn DVhub nicht übernimmt (z. B. `solaredge_export_control_active`, `solaredge_foreign_control`).
4. Sollwert löschen: nach spätestens 2 min `battery_solaredge_storedge_released`, am Gerät steht wieder der Wert aus Schritt 1.
5. Not-Halt auslösen: genau eine Rücknahme, danach kein Write mehr (Protokoll prüfen).
