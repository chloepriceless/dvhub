# PV-Prognose

Die Einstellungen dieser Seite stehen in den Einstellungen unter **Meine Anlage → PV-Anlage**. Die PV-Prognose sagt dem
Planer, wie viel Sonnenstrom in den nächsten Tagen zu erwarten ist.

Zurück zur [Übersicht](README.md).

<a id="forecast.pv.fogMode"></a>
## Nebelmodus

- **Konfig-Pfad:** `forecast.pv.fogMode`
- **Werte:**
  - **Automatisch** (`auto`): Ist für mindestens 3 Stunden zwischen 8 und 17 Uhr Nebel gemeldet, senkt DVhub die
    PV-Prognose für diesen Tag.
  - **Aus** (`off`): Die Prognose bleibt, wie die Prognosedienste sie liefern.
- **Vorgabe:** Automatisch

An Tagen mit Nebel oder Hochnebel sagen alle Prognosedienste zu viel voraus. Der Akku ist dann abends leerer als geplant.
Der Nebelmodus rechnet das vorher ein.

**Wie stark wird gesenkt?** Im Winter anfangs um etwa die Hälfte. Im Frühherbst weniger, weil sich der Nebel dann meist
auflöst, und im Sommer gar nicht. Danach lernt DVhub aus den letzten Nebeltagen deiner Anlage. Ist deine Einspeisung auf
weniger als die Hälfte der PV-Leistung begrenzt (auch bei Nulleinspeisung), lernt DVhub nicht: Bei vollem Akku wird die PV
dann gedrosselt, und die Messwerte sind zu niedrig.

DVhub kennt dafür nur die Grenze, die in DVhub eingetragen ist (**Einspeisegrenze der Anlage**). Ist die Einspeisung nur im
Wechselrichter begrenzt oder abgeschaltet, trag die Grenze auch in DVhub ein. Sonst lernt der Nebelmodus aus gedrosselten
Messwerten und senkt die Prognose zu stark.

**Und wenn doch die Sonne kommt?** DVhub vergleicht am laufenden Tag Prognose und Messung. Liefert die Anlage mehr als
erwartet, wird die Senkung verringert oder ganz zurückgenommen.

**Beispiel:** Für morgen sind 6 Stunden Nebel gemeldet. Im Leitstand steht bei der PV-Tagesprognose „Nebel erwartet:
PV-Prognose für morgen um 45 % gesenkt“. Statt 20 kWh plant DVhub mit 11 kWh.

**Was wird dafür gebraucht?** Der Standort der Anlage und die Datenbank. Fehlt eines davon oder das Wetter, bleibt die
Prognose unverändert.

**Wann ausschalten?** Wenn deine Anlage oft über dem Nebel liegt, zum Beispiel am Berg.

## Die Prognose lernt von deiner Anlage

Das läuft ab Werk von selbst. Zwei Teile lassen sich abschalten (siehe unten).

- **Je Prognosedienst:** DVhub vergleicht die letzten 14 Tage. Lag ein Dienst dauerhaft zu hoch oder zu niedrig, wird seine
  Prognose entsprechend umgerechnet (höchstens halbiert, höchstens um 30 % angehoben). Dafür braucht es 5 auswertbare Tage.
- **Gewichte der Mischung:** Ab 7 Tagen zählen die Fehler der letzten 28 Tage. Der genaueste Dienst wiegt am meisten.
- **Am laufenden Tag:** Kommt in den letzten 90 Minuten weniger an als vorhergesagt (ab 10 % Abweichung), kürzt DVhub die
  Prognose im selben Verhältnis, höchstens auf ein Fünftel. Nach oben wird nie korrigiert. Die Kürzung wird mit jeder Stunde in
  die Zukunft schwächer (nach 2 Stunden halb).
- **Bei Schnee:** Liegt Schnee und kommt weniger als 70 % an, bleibt die Kürzung für den ganzen Tag und gilt auch am nächsten
  (höchstens 48 Stunden).

Die Kürzung und der Schnee-Übertrag stehen nur im Speicher: Nach einem Neustart rechnet DVhub sie neu aus den letzten 90 Minuten,
der Übertrag vom Vortag ist dann weg. Viertelstunden, die DVhub nur teilweise erfasst hat, zählen nicht mit.

Zeiten, in denen die Erzeugung begrenzt war, lernt DVhub nicht mit: Börsenpreis bei null oder darunter, Abregelung durch den
Direktvermarkter oder Netzbetreiber, Einspeisegrenze, voller Akku, Wechselrichter oder Laderegler an der Leistungsgrenze (auch ein einzelner Regler, wenn es Werte je Regler
gibt).

Kürzt DVhub gerade, steht das im Leitstand bei der PV-Tagesprognose.

**Prognose-Korrektur** (Einstellungen, Reiter „Prognose-Daten“, Kasten „PV-Provider“) zeigt je Dienst:

- **Faktor:** Damit wird seine Prognose umgerechnet. 0,90 heißt, er lag zuletzt rund 10 % zu hoch. „–“ heißt, dieser Teil
  ist abgeschaltet.
- **Gewicht:** sein Anteil an der Mischung. Nach einem Update, das die Rechnung eines Dienstes ändert, beginnt er neu: Bis
  7 Tage zusammen sind, steht dort 0 %, sofern andere Dienste schon länger gelernt sind.
- **Daten seit:** der erste Tag, der für diesen Dienst zählt.

<a id="forecast.pv.correction.biasEnabled"></a>
## PV-Prognose am Ertrag nachführen

- **Konfig-Pfad:** `forecast.pv.correction.biasEnabled`
- **Werte:** An oder Aus
- **Vorgabe:** An

Die Umrechnung je Prognosedienst aus den letzten 14 Tagen (oben „Je Prognosedienst“).

<a id="forecast.pv.correction.longWeightsEnabled"></a>
## Prognosedienste länger bewerten

- **Konfig-Pfad:** `forecast.pv.correction.longWeightsEnabled`
- **Werte:** An oder Aus
- **Vorgabe:** An

Die Gewichte im Ensemble aus den letzten 28 Tagen. Aus: Es gelten die Gewichte aus der kurzen Bewertung.

<a id="forecast.pv.correction.nowcastBoostEnabled"></a>
## pvnode am laufenden Tag bevorzugen

- **Konfig-Pfad:** `forecast.pv.correction.nowcastBoostEnabled`
- **Werte:** An oder Aus
- **Vorgabe:** Aus

In den nächsten 6 Stunden zählt pvnode in der Mischung mindestens zu 60 %, die anderen Dienste teilen sich den Rest. Nur
wenn pvnode und mindestens ein weiterer Dienst liefern. Ob das auf deiner Anlage besser ist, hat DVhub nicht geprüft.

<a id="forecast.pv.inverterAcKw"></a>
## AC-Grenze der PV (kW)

- **Konfig-Pfad:** `forecast.pv.inverterAcKw`
- **Werte:** Zahl in kW, leer = keine Grenze
- **Vorgabe:** leer

Höchste Wechselstrom-Leistung, die deine PV-Anlage abgeben kann (Summe der PV-Wechselrichter). Die örtliche
pvlib-Prognose kappt die Summe aller Dachflächen darauf.

<a id="forecast.pv.systemLossPct"></a>
## Systemverlust pvlib (%)

- **Konfig-Pfad:** `forecast.pv.systemLossPct`
- **Werte:** 0 bis 50
- **Vorgabe:** 14

Verluste durch Kabel, Verschmutzung und Abweichungen der Module in der örtlichen pvlib-Prognose. Dazu rechnet pvlib den
Verlust bei schrägem Lichteinfall am Glas.

<a id="forecast.pv.vintages.retentionDays"></a>
## Prognosestände aufbewahren (Tage)

- **Konfig-Pfad:** `forecast.pv.vintages.retentionDays`
- **Werte:** 30 bis 60
- **Vorgabe:** 45

DVhub hebt je Prognosedienst auf, was er Tage und Stunden vor einer Viertelstunde gesagt hat (nur Tageslicht, etwa
0,1 MB bleibender Platz je Tag; geschrieben wird mehr, weil sich die Werte im Lauf des Tages ändern, neu geschrieben werden nur
geänderte Viertelstunden). Damit lässt sich die Güte je Vorlauf messen.
