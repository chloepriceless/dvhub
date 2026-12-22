# SMA in DVhub 1.1

Stand 22.12.2026. **Beta, am Gerät ungeprüft.** DVhub hat kein SMA-Gerät im Haus. Alles hier stützt sich auf SMA-Dokumente, evcc-Vorlagen und Feldberichte (Quellen unten).

## Übersicht

| Gerätefamilie | Profil | Lesen | Akku steuern | Abregeln |
|---|---|---|---|---|
| Speedwire: Sunny Boy Storage 3.7–6.0, Sunny Tripower Smart Energy, SB/STP mit Energy Meter | `sma-speedwire` (nur Anzeige) | ja | nein | nein |
| Sunny Boy Storage 3.7–6.0 | `sma-speedwire-steuerung` | ja | **Beta, ab Werk aus, zwei Schalter** | nein (siehe unten) |
| Sunny Tripower Smart Energy | beide Speedwire-Profile | ja | nein, am Gerätetyp gesperrt (siehe „Belege“) | nein |
| Sunny Boy Storage 1.5–2.5 | beide Speedwire-Profile | ja | nein, am Gerätetyp gesperrt (40149/40151 wirken laut Feldberichten nicht) | nein |
| ennexOS: Sunny Tripower X, Sunny Tripower Storage X, Sunny Boy Smart Energy | `sma-ennexos` (nur Anzeige) | ja | nein (siehe unten) | nein |
| Sunny Island 4.4M / 6.0H / 8.0H (-12, -13) | `sma-sunny-island` (nur Anzeige) | nur SoC | nein, nie | nein |

## Belege: BMS-Block oder 40149/40151 (Stand 22.12.2026, Entscheidung offen)

**Richtigstellung:** Der heute gebaute Weg über `40149`/`40151` ist **nicht** der von evcc für Sunny Boy Storage und Smart Energy. evcc schreibt dort den BMS-Block. `40149`/`40151` nutzt evcc nur beim Sunny Island. Für den Sunny Tripower Smart Energy ist unser Weg außerdem falsch gerechnet: `40149` ist dort die AC-Leistung des ganzen Wechselrichters (PV und Akku), der Treiber behandelt sie als Akku-Leistung. **Darum steuert DVhub den Smart Energy nicht:** Er wird am Gerätetyp erkannt und bleibt nur lesend, auch mit eingeschalteten Schaltern. Welcher Weg künftig gilt, ist noch nicht entschieden.

### Was belegt ist

| Register | Bedeutung | Typ | SBS 3.7–6.0 (SMA-Liste) | STP Smart Energy (SMA-Liste) |
|---|---|---|---|---|
| `40236` `CmpBMS.OpMod` | Betriebsart: 303 aus, 308 ein, 1438 Automatik, 2289 laden, 2290 entladen, 2424 Voreinstellung | U32 | ja, WO | **fehlt** |
| `40793` `BatChaMinW` | Laden min, W | U32 | ja, WO | **fehlt** |
| `40795` `BatChaMaxW` | Laden max, W | U32 | ja, WO | ja, WO |
| `40797` `BatDschMinW` | Entladen min, W | U32 | ja, WO | **fehlt** |
| `40799` `BatDschMaxW` | Entladen max, W | U32 | ja, WO | ja, WO |
| `40801` `GridWSpt` | Sollwert Netzaustausch, W | S32 | ja, WO | **fehlt** |
| `40149` / `40151` | Wirkleistungsvorgabe / Freigabe | S32 / U32 | ja, WO | ja, WO |
| `41195` | Zeitlimit der externen Wirkleistungsvorgabe | U32 | 1–1800 s, Werk 600 s | 5–32400 s, Werk 600 s |

Für den **SBS 1.5/2.0/2.5** liegt uns keine SMA-Liste vor. Ein Nutzer berichtet, die sechs Register stammten aus der offiziellen Liste und `40149`/`40151` wirkten dort nicht (mehr) (evcc #15294, #15881).

- **Zyklisches Schreiben:** Beim SBS 3.7–6.0 tragen alle sechs Register und `40149`/`40151` das Zeichen „Anlagensteuerobjekt“; die SMA-TI erlaubt dafür zyklisches Ändern. Beim STP fehlt den gelisteten Registern die Warnung vor zyklischem Beschreiben. Ein ausdrückliches Zeichen gibt es in dieser Liste nicht. Hinweise auf Abnutzung fanden sich nicht.
- **Vorzeichen `40801`:** + = Einspeisen, − = Beziehen/Laden. Einzige Quelle ist ein Forumsnutzer mit STP 10.0-SE.
- **evcc schreibt** bei jedem Moduswechsel und danach regelmäßig alle sechs Register, `40801` immer 0. Es kennt nur normal, Entladen sperren, Laden mit fester Leistung und beim Hybrid Laden sperren, keinen freien Leistungs-Sollwert.

### Was gegen den Umbau spricht

1. **Rückfallzeit nicht belegt.** Keine SMA-Quelle sagt, wann und worauf das Gerät zurückfällt, wenn der BMS-Block nicht mehr aufgefrischt wird. Im Forum steht als Auskunft von SMA „alle Werte innerhalb von 10 s, spätestens alle 300 s neu“. Beobachtet wurden wenige Sekunden (SBS 2.5) bis etwa 5,5 Minuten (STP). `41195` gilt laut Liste für die externe Wirkleistungsvorgabe; dass es auch für den BMS-Block gilt, steht nirgends.
2. **Zwei Zeitregeln widersprechen sich.** Alle sechs Register sollen in 10 s gesetzt sein, die SMA-TI verlangt aber mindestens 10 s zwischen zwei Transfers. Einzeln dauern sechs Writes etwa 60 s. `40793`–`40802` ließen sich als ein Block schreiben, das hat aber keine gefundene Quelle erprobt.
3. **Laden (2289) ist am STP unzuverlässig.** Eine Messung am STP 10.0 SE (evcc #17115, 03.07.2026) zeigt rund 5,5 Minuten Stillstand, dann **ungeregeltes Laden mit voller PV-Leistung über dem gesetzten Höchstwert**. Andere Nutzer melden, dass es geht (PR #17393).
4. **Min/Max sind Grenzen, keine Sollwerte.** Eine Leistungsvorgabe ginge nur über `40801`, und dafür fehlen Messungen.

Dieselbe Messung beschreibt `40149`/`40151` am STP als zuverlässig; für diesen Weg ist das Zeitlimit `41195` dokumentiert.

### Quellen dieses Abschnitts (abgerufen 22.12.2026)

- SMA-Listen SBS und STP sowie SMA-Modbus-TI: siehe „Quellen“ unten
- evcc: `sma-sbs-modbus.yaml`, `sma-sbs-15-25-modbus.yaml`, `sma-hybrid.yaml`, `sma-si-modbus.yaml`; PR https://github.com/evcc-io/evcc/pull/17393; Issues https://github.com/evcc-io/evcc/issues/11580, https://github.com/evcc-io/evcc/issues/17115, https://github.com/evcc-io/evcc/issues/15294, https://github.com/evcc-io/evcc/issues/15881
- 10 s / 300 s und Vorzeichen `40801`: https://www.photovoltaikforum.com/thread/206718-sma-stp10-0-3se-40-welcher-modbus-register-zum-laden-der-batterie/?pageNo=23
- Rückfall am SBS 2.5: https://www.photovoltaikforum.com/thread/156613-sbs-manuelle-steuerung-durch-modbus/
- Messungen am STP 10.0 SE: https://github.com/Optic00/ha-modbus-akku-adapter/blob/main/docs/modbus-register-referenz.md

## Speedwire: Akku-Steuerung (`sma-speedwire-steuerung`)

DVhub schreibt die externe Wirkleistungsvorgabe, ohne sie zurückzulesen. SMA lässt die beiden Steuerregister und ihre zweiten Adressen `44425`/`44427` nur schreiben (laut SMA-Modbusliste „WO“). DVhub kann darum nicht sehen, ob ein anderes Energiemanagement denselben Akku steuert. Den Nachweis ersetzen eine ausdrückliche Bestätigung des Betreibers und eine Plausibilitätsprüfung der gemessenen Akku-Leistung (Entscheidung 21.12.2026).

### Einschalten

1. Am Gerät (Installateur):
   - Modbus TCP einschalten.
   - **Zeitlimit** `TmsOut` (41195) auf **360 s** stellen, mindestens 318 s (Rechnung unten). DVhub liest den Wert nur. Die Werkseinstellung von 600 s geht auch, aber dann wirkt der letzte Sollwert bis zu **10 Minuten** nach, falls DVhub ausfällt.
   - **Rückfallverhalten** `CtlComMssMod` (41193) auf „Rückfallwerte“ (2507) stellen. **Pflicht:** Bei „Werte halten“ (2506) übernimmt DVhub nicht, denn dann liefe der letzte Sollwert nach einem Ausfall endlos weiter.
   - Im Sunny Portal bzw. Sunny Home Manager die Batteriesteuerung und das prognosebasierte Laden ausschalten, ebenso evcc und Automatiken der Hersteller-App.
2. In DVhub das Profil „SMA Speedwire … Anzeige und Akku-Steuerung (Beta)“ wählen.
3. In der Gruppe „SMA-Akkusteuerung (Beta)“ **beide** Schalter setzen, ab Werk sind beide aus:
   - „Akku-Steuerung einschalten“ (`sma.controlEnabled`),
   - „Ich bestätige: Kein anderes Energiemanagement (z. B. Sunny Home Manager, evcc, Hersteller-App-Automatik) steuert diesen Akku.“ (`sma.alleinigerSteuerer`).

   Nur ein echtes `true` zählt (`strictBoolean`, keine Wandlung von „ja“, 1 oder Text). Ohne beide liest DVhub nur.

### Wie DVhub steuert

- **Unit-ID 3, Big Endian.** Die externe Wirkleistungsvorgabe des Batterie-Wechselrichters hat zwei Register:
  - `40149` `WSpt`: Sollwert in W, S32, **+ = Entladen, − = Laden**.
  - `40151` `WCtlComAct`: 802 = Vorgabe aktiv, 803 = aus. Bei 803 regelt das Gerät selbst.
- **Gerätetyp:** Vor jeder Freigabe liest DVhub `30051` (Geräteklasse) und `30053` (Gerätetyp) in einem Transfer. Gesteuert wird nur die Klasse 8007 (Batterie-Wechselrichter) mit einem dieser Typen aus der SMA-Liste: 9356 (SBS3.7-10), 9358 (SBS5.0-10), 9359 (SBS6.0-10), 9360 bis 9362 (SBS3.8/5.0/6.0-US-10).
  - Alles andere bleibt nur lesend, auch mit beiden Schaltern: Smart Energy (Klasse 8009), SBS 1.5–2.5, unbekannte Typen, ein leeres oder nicht lesbares Typenschild (`sma_device_not_supported` bzw. `sma_device_unreadable` im Status).
  - Steht noch eine Freigabe aus einem früheren Lauf, gibt DVhub sie einmal zurück (803).
- **Vor der Übernahme** liest DVhub außerdem `41193..41196` in einem Transfer und schreibt dort nie (Flash):
  - Ist `41195` nicht lesbar oder kürzer als 318 s, übernimmt DVhub nicht (`sma_timeout_unreadable` bzw. `sma_timeout_too_short`).
  - Steht `41193` auf „Werte halten“ (2506), übernimmt DVhub nicht (`sma_fallback_hold`) und nennt die nötige Einstellung (2507).
  - Dieselbe Prüfung läuft vor jeder neuen Freigabe, also auch nach dem Band und nach einem Neustart von DVhub.
  - Über 360 s meldet DVhub `device_timeout_long` mit der Nachwirkzeit.
  - Beide Werte stehen im Status unter `device` (`timeoutS`, `fallbackMode`, `minTimeoutS`, `deviceClass`, `deviceType`).
  - Einen Ist-Zustand der Steuerregister gibt es nicht zu sichern: Sie sind nicht lesbar, neutral ist 803.
- **Reihenfolge:** zuerst der Sollwert `40149`, dann die Freigabe 802. So wirkt nie ein alter Sollwert aus dem Gerät.
- **Freigabe nur beim Wechsel (Flash-Regel):**
  - 802 schreibt DVhub einmal je Übernahme. Nach einem Neustart von DVhub schreibt es 802 einmal neu, weil der Zustand des Geräts dann unbekannt ist.
  - 803 schreibt DVhub einmal bei der Rückgabe.
  - Die Tagesgrenze liegt bei 96 Freigabe-Writes (`configWritesPerDay`, 802 und 803 zusammen). Eine Freigabe gibt es nur, wenn auch das spätere 803 noch hineinpasst. Das 803 selbst hält die Grenze nie auf.
  - Bleibt die Antwort auf 802 aus, ist der Ausgang unklar: DVhub zählt den Write, wiederholt ihn nicht und lässt die Plausibilität entscheiden. Wurde 802 sicher nicht ausgeführt (gesperrt, abgelehnt), zählt er nicht.
- **Zyklisch nur der Sollwert `40149`**, in jeder Regelrunde. Er trägt wie `40151` das SMA-Zeichen „Device Control Object“, ist also für zyklisches Schreiben freigegeben.
- **Vor jedem Write** prüft der Treiber neu, nicht nur zu Beginn des Schritts: Not-Halt, das Profil (führt es die SMA-Steuerung noch?), beide Schalter und eine Sperre (siehe unten). Zwischen zwei Transfers liegen mindestens 10 s.
- **Plausibilität statt Rücklesen:**
  - DVhub vergleicht die gemessene Akku-Leistung (`31393` − `31395`) mit dem eigenen Sollwert.
  - Gezählt werden nur Messungen, die mindestens 30 s nach der Freigabe bzw. nach einem Richtungswechsel entstanden sind (`followReactionMs`, Zeitstempel der Messung).
  - Geprüft wird nur ab 500 W Sollwert (`followMinW`) und nicht an den SoC-Grenzen: Laden ab 97 %, Entladen bis 3 Prozentpunkte über `optimizer.hardFloorSocPct`.
  - Als „folgt“ gilt, wenn der Akku in der befohlenen Richtung mindestens ein Viertel der Leistung bringt (`followRatio` 0,25). So zählt auch ein Akku, der an seiner Leistungsgrenze steht.
  - Weicht er 5 Minuten ununterbrochen ab (`followTimeoutMs`), gibt DVhub ihn zurück (einmal `40151` = 803). Wie es weitergeht, hängt vom Verhalten ab:
    - **Zu wenig Leistung** (eigene Reserve des Geräts, Kälte, fast voller Akku): DVhub wartet 15 Minuten (`followRetryMs`) und versucht es neu, bei jedem weiteren Fehlschlag nach der doppelten Pause (30, 60, dann höchstens alle 120 Minuten, `followRetryMaxMs`). Eine dauerhafte Sperre gibt es dafür nicht. Die Pause gilt **je Richtung**: Ein leerer Akku darf trotzdem laden. Status `kept` und `blockedReason` zeigen die Pause, das Ereignis heißt `follow_pause`. Folgt der Akku wieder, zählt diese Richtung von vorn.
    - **Die ganze Zeit in die Gegenrichtung** (mindestens 500 W): Sperre mit der Meldung **„Akku folgt nicht – anderes Energiemanagement?“** (Ereignis `not_following`, Status `lockout`). Erst wenn einer der beiden Schalter aus- und wieder eingeschaltet wurde, übernimmt DVhub wieder.
    - Pause und Sperre sind vor dem 803 gespeichert, gelten also auch nach einem Absturz oder Neustart. Schalter aus beendet beide.
  - Auch ein Gerät, das von selbst zurückgefallen ist (Neustart des Wechselrichters, Zeitlimit abgelaufen), zeigt sich so. DVhub setzt 802 nicht auf Verdacht neu.
- **Rückgabe:** einziger Write ist `40151` = 803, ohne Rücklesen davor, und nur, wenn DVhub die Freigabe gesetzt hat.
  - **Not-Halt** („als ob die Kiste aus ist“): einmal 803, sonst nichts. Kommt es nicht an, wiederholt DVhub es höchstens fünfmal. Nimmt das Gerät 803 an, zeigt DVhub „Abschaltbefehl angenommen, Bestätigung ist bei SMA nicht möglich“ (Feld `outcome: "accepted"`), kommt 803 nicht an, „nicht zurückgesetzt, Befehl kam nicht an“ (`notDelivered`). In beiden Fällen bleibt der Akku als offen stehen: bitte am Gerät oder in der SMA-App nachsehen. Ein erneuter Druck sendet es noch einmal, ebenso das Aufheben des Not-Halts, wenn dann kein Plan ansteht.
  - **Schalter aus** (einer der beiden): beim nächsten Sekundentakt 803, danach Ruhe.
  - **Herunterfahren:** 803 als erster Write, wenn DVhub gerade steuert. Die Bestätigung deckt das: Es gibt keinen zweiten Steuerer, dessen Befehl DVhub löschen könnte.
- **Abgelehnte Rückgabe:** Nimmt das Gerät ein 803 nicht an, wiederholt DVhub es alle 45 s, nicht in jedem Takt. Not-Halt und Herunterfahren warten darauf nicht.
- **Ein Nachregeln je Messung:** Netz und Akku werden 20–30 s auseinander gelesen. DVhub rechnet nur mit einem Paar, bei dem beide mindestens 30 s nach der letzten Änderung am Gerät gemessen sind. Bis dahin gilt das letzte passende Paar weiter (höchstens 10 Minuten, `pairMaxAgeMs`), der Befehl bleibt also stehen. Ein neuer Sollwert wirkt trotzdem sofort, gerechnet aus diesem Paar.
- **Grenzen wirken voll, Lockern gedämpft:** Was über den Sollwert hinaus bezogen oder eingespeist wird, nimmt DVhub mit dem nächsten Write ganz zurück (§14a, Netzanschluss, Einspeisegrenze, Lade- und Einspeiseverbote). Zeigt eine neue Messung eine Überschreitung oder kommt eine Sperre dazu, wartet DVhub nicht auf den Regeltakt. Lockert sich eine Grenze oder fehlt noch Leistung bis zum Sollwert, nimmt jeder Schritt 70 % der Abweichung.
- **Dauernd wechselnder Sollwert:** Jeder geänderte Write macht die Messung davor unbrauchbar. Je Messpaar folgt der Akku darum nur einer Änderung und bleibt danach bei seinem Befehl, bis ein neues Paar da ist. Engere Grenzen und Verbote wirken auch dann sofort, ein gelockerter Sollwert erst mit dem neuen Paar (nach etwa 2 bis 5 Minuten).
- **Bekannte Grenze, immer engere Vorgabe:** Wird die Vorgabe über 10 Minuten in kleinen Schritten (etwa 100 W) stetig enger, zum Beispiel beim Peak Shaving, geht der Akku für 2 bis 9 Minuten auf 0 W. In dieser Zeit deckt das Netz den Verbrauch. Beim Peak Shaving mit SMA deshalb Reserve einplanen; die Verbesserung folgt nach 1.1.1.
- **Ohne passendes Messpaar** (nichts seit der letzten Änderung, das letzte älter als 10 Minuten) ist die Hauslast unbekannt. Dann lädt und entlädt DVhub mit 0 W; steuert es noch nicht, übernimmt es gar nicht erst.
- **Band:** Kleine Sollwerte (auch 0 W und die üblichen −40 W) lässt DVhub das Gerät selbst regeln.
  - Übernahme erst über ±300 W (`bandW`). Darunter schreibt DVhub ohne Übernahme nichts.
  - Rückgabe (einmal 803) erst unter ±150 W (`bandExitW`) und frühestens 15 Minuten nach der Freigabe (`minModeDwellMs`). Bis dahin regelt DVhub den kleinen Sollwert selbst. So kostet ein pendelnder Sollwert höchstens 8 Freigabe-Writes je Stunde statt 96. Pendelt er über 12 Stunden ohne Pause, ist die Tagesgrenze trotzdem erreicht.
  - Not-Halt, Schalter aus, fehlende Messwerte und ein abgelaufener Sollwert geben sofort zurück.
- **Fehlende PV- und Lastwerte beim SBS:** Der SBS hat keine PV-Eingänge, `30773` und `30961` fehlen in seiner Liste. PV und Hauslast bleiben in DVhub leer. „Nur PV laden“ und „nur Last decken“ gelten trotzdem: Der Treiber rechnet Überschuss und Restlast aus Netz und Akku (Last − PV = Netz − Akku), nur aus einem passenden Messpaar (siehe oben). Ohne ein solches Paar lädt bzw. entlädt er mit 0 W. Ändern sich Sonne oder Last, passt der Akku erst nach der nächsten Messrunde. Netz (`30865`/`30867`) braucht einen SMA Energy Meter oder Sunny Home Manager. Funktionen außerhalb des Treibers, die PV- oder Lastwerte brauchen (etwa die Planung), haben mit einem SBS allein keine Daten.
- **Ablauf ohne Warten:** `applySetpoint` merkt den Sollwert nur vor und kehrt sofort zurück. Auch während eines laufenden Transfers wartet er nicht, ebenso wenig die Rücknahme eines abgewiesenen Sollwerts. Den Schritt macht der Sekundentakt. Bei ausgeschaltetem Schalter oder Sperre meldet `applySetpoint` „gesperrt, vorgemerkt“ (`blocked`, `deferred`), keinen Schreibfehler.
- **Nur-Lesen-Modus** (`DVHUB_READ_ONLY=1`): Das Tor lehnt jeden Write ab. DVhub schreibt nichts. Ein nie gesendeter Write zählt nicht gegen die Tagesgrenze und hinterlässt keine fällige Rücknahme.
- **Leistungsgrenzen:** Der Treiber liest keine Gerätegrenzen. Ohne `optimizer.maxChargeW`/`maxDischargeW` regelt DVhub nicht („power_limit_unknown“) und lässt das Gerät selbst regeln.
- **Abschalten im Fehlerfall:** Der Dienst gibt jedem Aktor beim Herunterfahren nur 5 s je Schritt. Bei 10 s Taktung reicht das nicht immer für 803. Dann fällt das Gerät erst nach `41195` auf seine Rückfallwerte (`41215`, Werk 0 W).

### Takt und das 10-Sekunden-Budget

SMA verlangt **mindestens 10 s zwischen zwei Modbus-Transfers** je Gerät. Lesen und Schreiben teilen sich dieses Budget auf derselben Verbindung. Poller und Akku-Senke laufen über denselben Bus (`tor_senken.rs`, `SharedBus::plant`), eine Warteschlange in Reihenfolge (`dvhub-io/src/modbus.rs`). Der Poller stellt alle Lesungen eines Durchlaufs auf einmal in diese Schlange (`poll_points`). Ein Sollwert kann darum schlimmstenfalls hinter allen fünf stehen.

| Was | Transfers |
|---|---|
| Poller-Takt (Netz, SoC, Akku, PV A, PV B) | 5, also etwa 50 s je Satz Messwerte |
| Sollwert je Regelrunde | 1 (ohne Rücklesen) |
| Freigabe bei Übernahme bzw. Rückgabe | 1 |
| Prüfung vor der Übernahme (`30051..30054`, `41193..41196`) | 2 |

Der Regler läuft darum langsam:
- Takt 50 s, Auffrischen 45 s. Jede Runde schreibt also einen Sollwert, üblich etwa alle 45 s.
- Messwerte dürfen bis 4 min alt sein (`telemetryMaxAgeMs`).
- Damit das Auffrischen keine Runde verpasst, zählt DVhub die 45 s ab Beginn des Schritts, nicht ab dem Ende des Writes, der bis zu 90 s in der Schlange stehen kann.
- Scheitert ein Schritt, versucht DVhub es nach 45 s erneut, nicht jede Sekunde.

Der schlechteste Abstand zweier Sollwerte am Gerät:

| Anteil | Dauer |
|---|---|
| Auffrischen | 45 s |
| Host-Takt | 1 s |
| fünf Lesungen des Pollers und der Write selbst, je 10 s Abstand + 5 s Antwortzeit | 90 s |
| **Summe** | **136 s** |

Bei üblicher Antwortzeit (SMA-TI: etwa 100 ms) sind es etwa 107 s. DVhub verlangt ein Zeitlimit `41195`, das auch **zwei verlorene Sollwerte in Folge** übersteht. Jede Wiederholung kostet schlimmstenfalls 91 s (Host-Takt und volle Schlange): 136 + 2 × 91 = **318 s**. Darunter lehnt DVhub ab; empfohlen sind 360 s. Die Rechnung steht in `refresh_worst_case_ms` und `min_device_timeout_s`; ein Test zählt die Lesungen am ausgelieferten Profil nach. Andere Aktoren auf demselben Bus gibt es bei diesem Profil nicht; käme einer dazu, gälte die Rechnung nicht mehr. Einzelne Lesungen außerhalb des Pollers (Register-Lesen in der Oberfläche) zählen nicht mit.

### Bekannte Grenzen

Diese Punkte sind bewusst so:

1. **Schalter aus, während ein Write wartet:** Ein schon eingereihter Sollwert oder eine eingereihte Freigabe 802 geht noch hinaus. Neue Writes gibt es nicht, und das 803 kommt danach als letzter Write. Bis das 803 am Gerät ist, vergehen schlimmstenfalls **181 s** (90 s für den wartenden Transfer, 1 s Takt, 90 s für das 803), bei üblicher Antwortzeit etwa 2 Minuten.
2. **Herunterfahren, während 802 wartet:** Auch hier ist 803 der letzte Write in der Schlange. DVhub wartet beim Beenden aber nur 5 s je Schritt. Endet der Prozess vor dem 803, wirkt der letzte Sollwert weiter, bis das Zeitlimit `41195` abläuft (empfohlen 360 s, Werk 600 s).
3. **Not-Halt während eines laufenden Schritts:** Das Tor sperrt neue Writes sofort und verwirft wartende. Nur das eine 803 kann sich verzögern, weil der laufende Schritt zuerst endet: schlimmstenfalls ebenfalls **181 s**. Der Aufruf `/api/control/stop` wartet darauf nicht: Er antwortet nach höchstens 0,7 s, der Akku steht so lange als „läuft“ in der Anzeige.

**Fremde Steuerung:** DVhub erkennt nicht, ob ein anderes System denselben Akku führt oder dessen Sollwert überschreibt. Es verlässt sich auf die Bestätigung des Betreibers. Die Plausibilität meldet nur, wenn der Akku dem Sollwert nicht folgt.

**Zweiter Akku im Haus:** DVhub sieht beim SBS keine PV, nur „Netz − Akku“. Entlädt ein zweiter Akku (oder speist ein anderer Erzeuger ein), sieht das wie PV-Überschuss aus: „Nur PV laden“ lädt den SBS dann aus dem zweiten Akku. Mit einem zweiten Akku, den DVhub nicht kennt, diese Betriebsart nicht verwenden.

**Reaktionszeit auf neue Grenzen (auch §14a):** Der SMA-Akku reagiert langsam. Wer eine schnelle Drosselung braucht, darf sich nicht auf ihn verlassen.

Schlimmste Zeiten aus 40 Versätzen zum Bus, wenn DVhub schon steuert. „Eingehalten“ heißt auf 300 W genau.

| | übliche Antwortzeit (0,1 s) | ungünstig (5 s je Transfer) |
|---|---|---|
| Neue Grenze (Bezug oder Einspeisung 5000 → 1000 W, Netzladen verboten, Einspeisung gesperrt): erste Wirkung und zugleich eingehalten | bis etwa 70 s | bis etwa 105 s |
| Hauslast steigt um 1500 W, während die Grenze schon gilt: wieder eingehalten | bis etwa 140 s | bis etwa 220 s |
| Hauslast steigt wenige Sekunden nach der neuen Grenze: eingehalten | bis etwa 215 s | bis etwa 340 s |

Gerechnet sind bis zur ersten Wirkung höchstens 181 s möglich (ein wartender Transfer 90 s, Takt 1 s, der Write 90 s). Eine gestiegene Hauslast sieht DVhub erst mit der nächsten Messung von Netz und Akku; so lange liegt der Bezug um den Anstieg über der Grenze.

Steuert DVhub noch nicht, kommen die Prüfungen vor der Übernahme und die Freigabe dazu. Die Zahlen stammen aus einem nachgebildeten Bus (`tests/sma_bus.rs`), nicht vom Gerät.

### Beim Kundentest am Gerät zu prüfen

1. **Vorzeichen von `40149`** (nur aus der Community belegt): Sollwert −1000 W muss Laden ergeben. Ablesen an `31393` (Laden) bzw. am Sunny Portal. Ist es umgekehrt, tritt DVhub nach 5 min mit „Akku folgt nicht“ zurück. Das ist eine sichere Folge, aber ein Fehler im Treiber.
2. **Rückfallverhalten:** DVhub stoppen (oder das Netzwerk trennen) und messen, wann das Gerät auf `41215` zurückfällt. Soll: nach `41195`. Dazu prüfen, ob nach dem Rückfall ein neuer Sollwert ohne neue Freigabe 802 wirkt oder ob DVhub dann (wie gebaut) zurücktritt.
3. **Folgezeit der Akku-Leistung:** Zeit vom Write bis zur gemessenen Änderung an `31393`/`31395`. DVhub rechnet mit höchstens 30 s plus Messabstand und 5 min Geduld. Liegt die Folgezeit deutlich darüber, `followReactionMs`/`followTimeoutMs` anheben.
4. Braucht `40149` zusätzlich die Betriebsart `WMod` = 1079?
5. Lehnt das Gerät `44425`/`44427` beim Lesen wirklich ab (Exception), wie die Liste sagt?

### Warum über dieses Profil nicht abgeregelt wird

SMA führt `41255` `WNomPrc` (S16, %) als zyklisch beschreibbares Steuerobjekt. Die SBS-Liste bildet darauf auch SunSpec M123 `WMaxLimPct` ab.

Zwei Punkte belegt keine Quelle:
- ob es nur mit der Betriebsart `WMod` = 1079 wirkt (Grid Guard, `40210` ist ein Flash-Register),
- ob es die Freigabe `40151` = 802 braucht. Diese setzt der Akku-Treiber bei der Rückgabe auf 803.

SunSpec `WMaxLim_Ena` liegt auf demselben Flash-Register `40210`. Zyklisch darf DVhub es nicht schreiben, eine Rückfallzeit (`RvrtTms`) gibt es nicht. Solange das ungeklärt ist, baut DVhub keine Abregelung, die womöglich nichts tut oder den Akku mit abschaltet.

Die Abregelung ist im Profil **hart aus** (`dvControl.locked`). Auch ein früher gespeichertes `dvControl.enabled = true` (etwa aus einem anderen Profil) schaltet sie über dieses Profil nicht ein. Der Negativpreis-Schutz bleibt, wie er eingestellt ist; über dieses Profil kann er nur den Akku-Sollwert vorgeben, nicht abregeln.

## ennexOS (`sma-ennexos`): nur Anzeige

DVhub liest die Werte des Sunny Tripower X, Sunny Tripower Storage X und Sunny Boy Smart Energy. Es nutzt dieselben Register wie das Speedwire-Profil, auf Unit-ID 3:
- Netz `30865` − `30867`
- PV `30773` + `30961`
- Akku `31393` − `31395`
- SoC `30845`

ennexOS erlaubt einen Transfer je Sekunde. Darum ist die Taktung 1 s statt 10 s. Den Modbus-Server muss man am Gerät einschalten, das als System Manager arbeitet.

Steuern baut DVhub hier bewusst nicht, weil die Belege fehlen oder sich widersprechen:

| Gerät | Belegt | Warum nicht |
|---|---|---|
| Sunny Tripower Storage X | SMA-Anleitung mit Beispiel: `44449`/`44451` (max./min. Akkuleistung in %, zyklisch) | Voraussetzungen setzt nur der Installateur: Betriebsart `40210` = 1079, Rückfall `41193`, Zeitlimit `41195`, Rampen aus `44029`, Rückfallwerte 0, Energiemanagement des System Managers aus. Am Gerät ungeprüft. |
| Sunny Boy Smart Energy | SBSE-Liste: `41467`/`41469` als „Device Control Object“ | Laut Feldbericht überschreibt das SMA-Energiemanagement diese Werte binnen 1–20 s. Netzladen lehnt das Gerät mit Exception 3 ab. Der evcc-PR dazu ist ungetestet. |
| Sunny Tripower X | keine Registerliste beschafft | Alles wäre übertragen, also geraten. |

Abregeln: Infrage kämen `44039` (SBSE, Feldbericht), `40016` oder SunSpec M704 `WMaxLimPct` über Unit 126. Für den STP X ist keiner dieser Wege belegt, die Signalquelle muss außerdem im System Manager auf Modbus stehen.

Sobald eine Anlage zum Testen da ist, ist der Sunny Tripower Storage X der erste Kandidat.

## Sunny Island: nur Anzeige (`sma-sunny-island`), nie schreiben

Der Sunny Island hat nur das SMA-Profil (kein SunSpec) auf Unit-ID 3. Im Cluster antwortet nur der Master. Quelle ist SMA SI-Modbus-BA-en-12. Sie gilt ausdrücklich für die Generation -13 ab FW 3.30.12.R, die Generation -12 nennt sie nicht.

Belegt lesbar sind:
- SoC `30845`
- Akkustrom `30843` und -spannung `30851`
- Betriebszustand `33003`
- Generatorstatus `30917`

Netz und PV kommen beim Sunny Island nicht aus dem Gerät, sondern vom Sunny Home Manager bzw. vom PV-Wechselrichter. Das Profil hat darum **keinen Netzzähler** (`meter.absent`): DVhub liest keinen Zähler, die Netzwerte bleiben leer, und das ist kein Fehler je Takt. Alles, was Netzwerte braucht (Netzgrenzen, Peak Shaving, Eigenverbrauch, DV-Antworten), hat mit diesem Profil keine Daten.

Gelesen wird nur der SoC `30845` (Unit-ID 3, ≥ 10 s je Anfrage). Die Akkuleistung fehlt bewusst: Sie ist nicht belegt: `31393`/`31395` stehen nur im openHAB-Forum, das Vorzeichen von `30775` fehlt, und Strom × Spannung kann die Lese-Engine nicht rechnen.

DVhub schreibt **nie** an den Sunny Island:
- **Inselnetz:** Im Backup-, Insel- oder Generatorbetrieb (Betriebszustand `33003` = 1463 / 2677 / 3664) schließt SMA Leistungsvorgaben aus. Ein Write dort kann das Inselnetz gefährden.
- **Netzparallel** (`33003` = 235): SMA beschreibt die Steuerung über `44039`/`44041` (max./min. Wirkleistung in %, zyklisch) mit `40210` = 1079 (Grid Guard). Was „Halten“ dort bedeutet, ist widersprüchlich belegt (Handbuch gegen HA-Feldbericht). Worauf sich die Prozente beziehen, ist nicht geklärt.
- `40149`/`40151` sind laut SMA nur für Inselbetrieb mit Netz gedacht. Ein Feldbericht an 3× SI 8.0H-13 zeigt dort keine proportionale Wirkung.

Ein späterer Treiber dürfte nur bei eindeutig gelesenem `33003` = 235 schreiben und müsste bei jedem anderen Wert oder Lesefehler sofort aufhören.

## Quellen (abgerufen 21.12.2026)

- SMA-Modbusliste SBS3.7–6.0-10, FW 3.12.33.R: https://files.sma.de/downloads/MODBUS-HTML_SBS3.7-6.0-10_GG10-V13.zip
- SMA-Parameterliste STP5.0–10.0-3SE-40, FW 3.01.09.R: https://files.sma.de/downloads/PARAMETER-HTML_STPxx-3SE-40_30109R_V11.zip
- SMA-Modbus-TI (10 s, Zugriffsarten, NaN): https://files.sma.de/downloads/SMA-Modbus-general-TI-en-10.pdf
- SMA-SunSpec-TI (zyklisch erlaubte Punkte): https://files.sma.de/downloads/SunSpecModbus-TI-en-11.pdf
- evcc `sma-sbs-modbus.yaml`, `sma-hybrid.yaml` (schreiben den BMS-Block, siehe „Belege“): https://github.com/evcc-io/evcc/tree/master/templates/definition/meter
- Vorzeichen 40149: https://community.home-assistant.io/t/modbus-write-register-settings-sma-battery-invertor-using-service-modbus-write-register/325668/13
- SBS 2.5 ohne 40149/40151: https://github.com/evcc-io/evcc/issues/15294
- SMA ennexOS-TI: https://files.sma.de/downloads/SMAModbus-ennexOS-TI-en-14.pdf
- SMA STPS X / SI X TI (Akku über Modbus): https://files.sma.de/downloads/SMAModbus-STPS-X-SI-X-TI-en-11.pdf
- SBSE-Parameterliste und Feldbericht: https://github.com/evcc-io/evcc/issues/35018, PR https://github.com/evcc-io/evcc/pull/36550
- SMA SI-Modbus-BA (Sunny Island): https://files.sma.de/downloads/SI-Modbus-BA-en-12.pdf
- evcc `sma-si-modbus.yaml`, Diskussion https://github.com/evcc-io/evcc/discussions/10805
- Sunny-Island-Feldbericht: https://community.home-assistant.io/t/sma-sunny-island-grid-charging-the-house-battery-field-report-and-four-pieces-of-feedback-on-sem/1023646
- openHAB Sunny Island: https://community.openhab.org/t/read-out-values-from-sma-sunny-island/102766
- Merkel: `sma-speedwire-steuerregister-belegt-40149-40151-wo-rueckfall-41193-41195-abregel`, `sma-ennexos-stp-x-stps-x-sbse-modbus-lesen-belegt-steuern-nur-stps-x-anleitung-s`, `sma-sunny-island-modbus-sma-profil-unit-3-steuern-netzparallel-44039-44041-nicht`
