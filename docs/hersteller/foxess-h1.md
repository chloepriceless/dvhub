# FoxESS H1 (AC1 nur lesend) — Anzeige und Akku-Steuerung (Beta, am Gerät ungeprüft)

Stand 21.12.2026. Herstellerprofile `foxess-h1` (nur Anzeige, unverändert) und `foxess-h1-steuerung` (Anzeige und Akku-Steuerung). **Die Akku-Steuerung ist neu, nur Rust und an keinem Gerät getestet.**
Das Steuerprofil ist `"beta": true` (auf „stable“ und „dev“ wählbar, in der Liste mit „(Beta)“ gekennzeichnet) und **ab Werk aus**: DVhub schreibt nur, wenn der Betreiber das Profil `foxess-h1-steuerung` wählt **und beide Schalter** setzt: „Akku-Steuerung einschalten“ (`foxess.controlEnabled`) und „Ich bestätige: Kein anderes Energiemanagement steuert diesen Akku.“ (`foxess.alleinigerSteuerer`). Nur ein echtes JSON-`true` zählt (`"true"` oder `1` werden beim Laden zu `false`), beide werden direkt vor jedem Write geprüft. Eine Bestandsanlage mit dem lesenden Profil `foxess-h1` bleibt nach einem Update genau wie vorher nur lesend; ältere Releases kennen das lesende Profil weiter (Rückweg). Gebaut nach
foxess_modbus (nathanmarlor) und der FoxESS-Spec; ob ein echter H1 so reagiert, zeigt erst der Feldtest unten.

## Was DVhub tut

- **Anzeige** wie bisher: Netz, PV (MPPT 1+2), Akku-Leistung, SoC und Hauslast aus dem Holding-Block 31000.
- **Akku-Steuerung** über den Netz-Sollwert (EOS-Pläne, Netzladen, Halten, Entladesperre, Peak Shaving): DVhub regelt alle 10 s
  auf den Netzpunkt und gibt dem Wechselrichter die Fernsteuer-Leistung vor.
- **Keine Abregelung** (Direktvermarktung, Negativpreise). Dafür gibt es kein belegtes Register: Plexlog drosselt nur binär über
  44002 = 0 (Bedeutung von 41014 unklar), und es wäre derselbe Block wie die Akku-Steuerung. `dvControl` bleibt aus.

## Die Fernsteuerung (Register 44000–44002)

| Register | Bedeutung | Schreiben |
|---|---|---|
| 44000 | Remote Enable (1 = Fernsteuerung an, 0 = aus) | FC 06, nur wenn nicht schon 1; bei der Rückgabe einmal 0 |
| 44001 | Timeout Set (Watchdog in s) | FC 06, nur wenn abweichend; DVhub setzt **40 s** |
| 44002 | Active Power (I16, W) | FC 16, in jedem Regelschritt (alle 10 s) |

**Active Power ist die Leistung am AC-Anschluss des Wechselrichters**, nicht die Akku-Leistung: `+` = Ausgabe (Haus/Netz),
`−` = Aufnahme aus dem Netz. Die Akku-Leistung ist PV − Active Power; bei 0 W geht die PV-Leistung in den Akku und die Hauslast
aus dem Netz. DVhub bildet den Sollwert darum aus dem Akku-Befehl des Reglers und der **frisch gelesenen PV** (31002 + 31005):

| Befehl des Reglers | Wirkleistung (44002) |
|---|---|
| Entladen mit P | PV + P |
| Laden mit P | PV − P (nachts negativ = Aufnahme aus dem Netz) |
| Akku ruht | PV |

Gerundet auf ganze Watt, begrenzt auf −32768 … 32767. Verluste und PV-Schwankungen gleicht der Regler am Netzpunkt aus.

**Ein Vertrag für die Umrechnung** (`foxess_h1::ac_word`, Entwurf `docs/entwurf/foxess-ac-sollwert.md`): Der Regler bildet seinen Befehl an der
Telemetrie, die PV-Register sind frischer. Das Wort hält immer: **I1** Richtung (Ladebefehl lädt, Entladebefehl entlädt, Stop = PV), **I2**
Betrag (nie mehr Akku-Leistung als befohlen), **I3** Laden nur aus dem Überschuss (Ziel ≤ 0, Netzladen gesperrt: Ladung ≤ PV − Last), **I4** Entladen nur
für die Last (Ziel ≥ 0, Einspeisung/Laden gesperrt, **Grid-Share-Sperre**: Entladung ≤ Last − PV), **I5** Netzdecke (Anschluss-Grenze und, bei aktiver §14a-Dimmung, der Akku-Anteil am Budget; Bezug ≤ Decke, nur durch kleinere
Ladung, nie als Zwang zur Entladung). **Fehlt eine Information (Last, Decke), schreibt DVhub nie mehr, als der Regler ohne sie erlaubt hätte: im
Zweifel Stop.** Ein Eigenschaftstest prüft I1–I5 über ein Raster aus PV, Last, Decke und Leistung.

**Watchdog:** Nur ein Write auf 44002 startet den Timer (Timeout Set) neu, nicht der Write auf Enable. DVhub schreibt 44002 deshalb in **jedem**
Regelschritt (10 s) mit der frisch gelesenen PV. Läuft der Timer ab, fällt der Wechselrichter in seinen Work-Mode (meist Eigenverbrauch)
zurück: Stürzt DVhub ab oder reißt die Verbindung, ist er nach spätestens 40 s wieder autonom. Engere Grenzen (§14a, Netzstrom-Sperre,
Anschluss-Grenze) wirken beim nächsten Regelschritt, auch wenn sich das Ziel nicht geändert hat.

### Ablauf

1. **Prüfen** (vor der Übernahme): Netzfrequenz 31009 muss 47–53 oder 57–63 Hz zeigen, sonst antwortet die Karte nicht (andere Familie,
   Netz weg): DVhub schreibt nichts (`foxess-h1_device_not_supported`). Ohne lesbare PV (31002/31005) und Fernsteuer-Register kein Write.
2. **Schreiben:** Timeout 44001 = 40 s und Enable 44000 = 1, jeweils nur bei Abweichung, zuletzt Active Power 44002. Jeder Write wird
   zurückgelesen. Scheitert die Übernahme nach einem angenommenen Write, schaltet DVhub die Fernsteuerung wieder aus.
3. **Rückgabe** (Plan-Ende, Band, ausbleibender Sollwert, Schalter aus, Herunterfahren, Not-Halt): **Enable 0, einmal.** Danach schreibt
   DVhub nichts mehr. Timeout und Active Power bleiben stehen; ohne Enable sind sie wirkungslos.
4. **Neustart:** DVhub merkt sich nichts. Liegt ein Sollwert an, tritt es neu ein; liegt keiner an, schreibt es nichts, der Timeout des
   Geräts räumt auf.

**Not-Halt** sperrt neue Writes sofort; die einzige Ausnahme ist die Rückgabe (Enable 0).
**`DVHUB_READ_ONLY=1`** sperrt jeden Write im Prozess (das Tor lehnt ab), auch die Rückgabe.

**Nie geschrieben** (Flash, Verschleiß): Work-Mode 41000, Max-SoC 41010, Ladefenster 41001–41006.

## Bekannte Grenzen

Christin, 21.12.2026: Kann ein Gerät nicht belegen, von wem ein Wert stammt, vertraut DVhub darauf, dass der Kunde keine andere
Steuerung betreibt. Das ist die Aussage des zweiten Schalters.

- **PV bricht zwischen zwei Schritten ein** (Wolke, bis ~10 s): 44002 ist eine feste AC-Leistung. Der Akku gleicht den Einbruch aus und
  kann in dieser Zeit entladen, auch bei „Halten“, Entladeboden oder Netzstrom-Sperre (bis hin zum Export aus dem Akku). Der nächste
  Schritt korrigiert.
- **Alter Sollwert beim Wiedereintritt:** Nach der Rückgabe bleibt 44002 stehen. Schaltet DVhub wieder ein und lehnt das Gerät den neuen
  Sollwert ab, kann bis zur Rücknahme kurz der alte wirken.
- Lehnt das Gerät 44002 dreimal in Folge ab, pausiert DVhub 5 Minuten.
- **AC1:** Steuerung ungeprüft, nur lesend verwenden (Profil `foxess-h1`).
- **Fremde Steuerung wird nicht erkannt.** Ein App-Zeitplan, Home Assistant, evcc oder ein anderes EMS am selben Gerät wird
  überschrieben, sein Enable beim nächsten Schritt wieder eingeschaltet. Wer selbst von Hand steuern will, schaltet vorher einen der zwei
  Schalter aus.
- **Ein bereits eingereihter Write geht noch hinaus.** Die Schalter werden direkt vor dem Absenden geprüft; was das Schreibtor schon
  angenommen hat, wird nicht zurückgeholt.
- **Schalter aus** verhindert Steuer-Writes sofort; die Rückgabe (Enable 0) folgt beim nächsten Regelschritt (bis ~10 s). Geht sie
  verloren, räumt der 40-s-Timer auf.
- Scheitert die Übernahme vor dem ersten Write, kann bei der späteren Freigabe trotzdem einmal Enable 0 geschrieben werden (Werkszustand: Enable 1).
- Ohne beide Schalter ist der Netz-Sollwert nicht konfiguriert: DVhub zeigt und plant ihn nicht.
- §14a: Der Akku-Anteil am Budget begrenzt die Ladung nur, soweit Hauslast und PV gemessen sind (ohne Last: keine Ladung).

## Voraussetzungen am Gerät

- **FoxESS-App-Zeitplan (Strategiezeiträume) ausschalten.** Die App nutzt dieselbe Fernsteuer-Maschinerie und übersteuert DVhub.
  Umgekehrt: Schaltet DVhub Enable aus, während ein App-Zeitraum läuft, endet auch dieser.
- **Kein anderes System** (Home Assistant foxess_modbus, evcc, EMS) im Fernsteuer-Betrieb am selben Gerät.
- Anschluss wie bisher: Modbus TCP (LAN-Anschluss oder RS485-Gateway im Modus Modbus TCP), Slave-ID 247 (manche 1). Der
  Cloud-Dongle belegt den COM-Port.
- Maximale Lade-/Entladeleistung kommt aus `optimizer.maxChargeW`/`maxDischargeW` (oder dem Netzanschluss-Limit). Ohne Wert
  regelt DVhub nicht (`power_limit_unknown`).

## Grenzen

| Grenze | Folge |
|---|---|
| **Max-SoC wird in der Fernsteuerung nicht eingehalten** (Community, foxess_modbus) | Laden kann über das in der App eingestellte Max-SoC hinaus gehen; der Plan/EOS muss das Laden begrenzen. Min-SoC und der maximale Lade-/Entladestrom des Geräts gelten. |
| Ein Write auf 44002 in einem App-Ladefenster bricht den Rest des Fensters ab | App-Zeitplan aus (siehe oben) |
| Fällt der Timer während eines App-Ladefensters ab, kehrt der Wechselrichter nicht ins Laden zurück | dito |
| PV aus 31002/31005 | Nur Karte H1_LAN/H1_G1. H1 G2 hat PV an 39280/39282 und teilt die Netzfrequenz 31009 mit H1_G1: DVhub kann G2 **nicht sicher erkennen**. Bei G2 bleiben die alten PV-Register gültig oder leer; ist der Wert falsch, wäre die Wirkleistung falsch. **G2 nicht verwenden**; vor dem Einschalten Modell und PV-Werte am Gerät gegenprüfen (Feldtest 1). |
| H3, H3 Pro/Smart, KH, H1 G2 | **kein Profil, nicht gebaut:** andere Register für Netz/Akku/PV; bei H3 belegt Active Power zwei Register (44003/44002, hohes Wort bei 44002), bei H3 Pro/Smart 46001–46004 |
| S-Serie / FOX Commercial | **nur nach Plexlog-Beleg anders:** kein Watchdog, Freigabe 51800, Limit in % 51801, Secure-Stop 51802. Nicht gebaut; bleibt ohne Profil |

## Am Gerät prüfen (Feldtest, Reihenfolge einhalten)

Immer zuerst mit `DVHUB_READ_ONLY=1` (nur Lesen), dann ohne.

1. **Lesen:** Netz-Vorzeichen (Bezug positiv), Akku-Vorzeichen (Laden positiv), PV, Last wie in der bisherigen Anleitung. Netzfrequenz
   31009 (÷ 100) lesen, sie muss ~50 Hz zeigen.
2. **Fernsteuer-Register lesbar?** 44000, 44001, 44002 einzeln lesen (Holding, FC 3). Einige H1 über LAN lesen 44xxx schlecht
   (foxess_modbus #529). Kommt ein Fehler, ist keine Übernahme möglich (kein Write, `read_error`).
3. **Bedeutung von 44002** (wichtigster Punkt): Fernsteuerung von Hand einschalten (44001 = 40, 44000 = 1, dann 44002 = −1000 bei
   bewölktem Himmel/nachts). Erwartung: Der Wechselrichter nimmt ~1000 W aus dem Netz und lädt den Akku. Dann 44002 = +1000:
   Akku entlädt, ~1000 W Ausgabe. Dreht sich das Vorzeichen um oder zählt die Leistung anders (Akku statt AC), **melden und nicht
   freigeben**.
4. **Watchdog:** Nach dem Test 44002 nicht mehr schreiben. Nach ~40 s muss der Wechselrichter in den Eigenverbrauch zurückfallen. Danach (Enable steht noch auf 1) einen Wert auf 44002 schreiben: Die Fernsteuerung muss ohne neues Enable wieder wirken. DVhub verlässt sich darauf, wenn es nach einer Pause nur 44002 schreibt.
5. **Freigabe:** Enable 44000 = 0 muss die Vorgabe sofort beenden.
6. Erst dann DVhub mit EOS-Steuerung: Beobachten, dass 44002 alle 10 s geschrieben wird, die Akku-Leistung dem Sollwert folgt und
   nach „Steuerung aus“/Not-Halt Enable 0 steht und nichts mehr geschrieben wird.

7. **PV-Einbruch:** Bei „Halten“ und Sonne die PV abschalten oder eine Wolke abwarten: Entlädt der Akku länger als ~10 s? Wie stark?
8. **Alter Sollwert:** Nach Entladen die Steuerung aus- und mit Laden wieder einschalten: Kommt beim Einschalten kurz wieder Entladen?

Ergebnisse bitte an info@bikinibottom.capital.

## Quellen (abgerufen 21.12.2026)

- nathanmarlor/foxess_modbus, `remote_control_manager.py`, `modbus_remote_control_config.py`, `remote_control_description.py`:
  Bedeutung Active Power (+ = Ausgabe, − = Eingangsleistung), Schreibweise FC 06/FC 16, Reihenfolge, Werkswerte, H1 LAN ohne Work-Mode.
- https://github.com/nathanmarlor/foxess_modbus/discussions/513: Timer wird nur durch 44002 neu gestartet, Reason-Codes, Max-SoC.
- `.planning/docs/research/2026-11-15-foxess-modbus-control-spec.md` §5–6 (Register, Flash/Volatil), Matrix `2026-11-15-vendor-control-entscheidungsmatrix.md`.
- Plexlog-Gegenprobe (nur gelesen): Block stimmt, Nutzung binär.
- Merkel: „FoxESS H1 Remote-Control 44000-44002: Bedeutung Active Power, Timer, Schreibweise“ (21.12.2026).
