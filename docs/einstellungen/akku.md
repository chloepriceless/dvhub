# Akku und Reserve

Die Einstellungen dieser Seite stehen in den Einstellungen in der Karte **„Akku-Grenzen“**. Sie wirken auf den Planer
(EOS mit dem Kern OHMRAKEL42), also darauf, wann der Akku lädt und entlädt.

Zurück zur [Übersicht](README.md).

## Reserve für ungeplanten Verbrauch

Der Planer kennt nur den Verbrauch, den er vorhersagt. Kocht jemand am Abend, läuft die Sauna oder lädt ein Gast sein
Auto, ist der Akku sonst womöglich schon leer. Die Reserve hält dafür einen Teil des Akkus zurück.

<a id="optimizer.eosReserveMode"></a>
### Reserve für ungeplanten Verbrauch (Art)

- **Konfig-Pfad:** `optimizer.eosReserveMode`, zusammen mit `optimizer.eosReserveSocPct`
- **Werte:**
  - **Aus:** Der Planer darf den Akku bis zur unteren Akku-Grenze verplanen.
  - **Weich** (`soft`): Der Planer versucht, die Reserve zu halten. Kommt unerwarteter Verbrauch, darf der Akku sie
    nutzen. Nachgeladen wird zu günstigen Tarifzeiten oder Börsenpreisen. Bei einem konstanten Preis lädt die
    Automatik dafür nur Solarüberschuss.
  - **Fest** (`window`): Der Planer plant den Akku nie unter die Reserve. Ist sie erreicht, kommt der geplante
    Verbrauch aus dem Netz, auch wenn der Strom gerade teuer ist.
- **Vorgabe:** Aus. Steht eine Höhe, aber keine Art, gilt **Weich**.

**Wann welche Art?** Weich passt für die meisten Anlagen: Die Reserve kostet wenig, weil der Planer selbst abwägt.
Fest lohnt sich, wenn ein leerer Akku am Abend wirklich stört, etwa weil er bei einem Stromausfall das Haus
versorgen soll.

<a id="optimizer.eosReserveSocPct"></a>
### Höhe der Reserve (% Ladestand)

- **Konfig-Pfad:** `optimizer.eosReserveSocPct`
- **Werte:** 0 bis 100 % Ladestand. Leer heißt: keine Reserve.
- **Vorgabe:** leer.
- **Beispiel:** 40 % im Winter. Bei einem Akku mit 20 kWh bleiben so am Abend rund 8 kWh für Unvorhergesehenes.

Die Höhe gilt in jedem Zeitfenster, das keinen eigenen Prozentwert hat (siehe unten).

<a id="optimizer.eosReserveValueCtKwh"></a>
### Wert der Reserve (ct/kWh)

- **Konfig-Pfad:** `optimizer.eosReserveValueCtKwh`
- **Werte:** eine Zahl ab 0. Nur bei der weichen Reserve.
- **Vorgabe:** leer, dann rechnet die Automatik.
- **Bedeutung:** So viel kostet es im Plan, wenn eine kWh Reserve fehlt. Je höher der Wert, desto eher lädt der
  Planer die Reserve nach, notfalls auch aus dem Netz.

**Nicht anfassen**, solange die Automatik tut, was du willst. Ein hoher Wert kann auch bei einem konstanten Tarif
Netzladen auslösen.

<a id="optimizer.eosReserveWindows"></a>
### Zeitfenster der Reserve

- **Konfig-Pfad:** `optimizer.eosReserveWindows`, eine Liste von Fenstern
- **Vorgabe:** ohne eigene Fenster gilt die Reserve täglich von 6 bis 22 Uhr.

Das Fenster legt fest, **wann** der Akku nicht unter die Reserve fallen soll. Außerhalb aller Fenster gilt keine
Reserve. Laden zu günstigen Zeiten verhindert ein Fenster nie.

Jedes Fenster hat:

| Teil | Bedeutung |
|---|---|
| Beginn, Ende | Uhrzeit, z. B. 06:00 bis 22:00. Ende vor oder gleich Beginn heißt: bis zum nächsten Tag. 00:00 bis 00:00 ist der ganze Tag. |
| Wochentag | optional, ein Tag von Montag bis Sonntag |
| Monat | optional, ein Monat von Januar bis Dezember |
| Datum | optional, ein einzelner Tag, z. B. 2027-02-20. Ein Datum gilt nur in seinem Jahr. |
| Prozent | optional, eigener Wert für dieses Fenster. Ohne ihn gilt die Höhe oben. |

Wochentag, Monat und Datum beziehen sich auf den Tag, an dem das Fenster beginnt.

**Reihenfolge zählt.** Gelten zur selben Zeit mehrere Fenster, zählt nur das oberste, auch wenn ein unteres mehr
Prozent hätte. Mit den Pfeilen verschiebst du ein Fenster nach oben.

**Schnelleingabe.** Die Schnelleingabe legt je gewähltem Monat ein Fenster an, oder je Tag eines Zeitraums ein
Fenster mit Datum. Monatsfenster kommen vor das erste Fenster ohne Monat und Datum, Tagesfenster ganz nach oben.
Gibt es noch keine eigenen Fenster, legt sie zusätzlich das Fenster 6 bis 22 Uhr als unterstes an. So gilt die
Reserve auch in den übrigen Monaten weiter. Abgelaufene Tagesfenster räumt sie dabei weg.

#### Beispiel: Reserve nach Jahreszeit

Im Winter reicht die Sonne nicht, im Sommer füllt sie den Akku jeden Tag. Eine Staffel könnte so aussehen:

| Monate | Reserve |
|---|---|
| November bis Februar | 40 % |
| März bis September | 10 % |
| Oktober | 30 % |

So legst du sie an: Höhe oben auf 40 % stellen. In der Schnelleingabe März bis September mit 10 % anlegen, dann
Oktober mit 30 %. Für die übrigen Monate gilt das unterste Fenster 6 bis 22 Uhr mit den 40 % von oben.

Soll die Reserve schon ab Mitte oder Ende Februar sinken, legst du für diesen Zeitraum Tagesfenster an, z. B. vom
20.02. bis 28.02. mit 20 %. Sie stehen ganz oben und gehen dem Februar-Wert vor. Tagesfenster gelten nur in ihrem
Jahr. Du legst sie also jedes Jahr neu an.

#### Beispiel: Reserve nur außerhalb der günstigen Zeiten

Bei einem Zeitzonen-Tarif wie Octopus Heat ist der Strom von 02 bis 06 und von 12 bis 16 Uhr billig. Soll die
Reserve nur dann gelten, wenn der Strom teuer ist, legst du zwei Fenster an: 06:00 bis 12:00 und 16:00 bis 02:00.
Das zweite Fenster geht über Mitternacht; das ist erlaubt.

Kommt eine Netzentgelt-Zeitzone dazu (z. B. Modul 3 nach § 14a EnWG mit einer günstigen Zeit am Mittag),
kürzt du die Fenster um diese Zeit.

**Nicht nötig**, wenn du nur nicht willst, dass die Reserve das Laden blockiert: Das tut sie ohnehin nicht.

<a id="optimizer.eosChargeEqualizeCtKwh"></a>
## Netzladen gleichmäßig verteilen (ct/kWh)

- **Konfig-Pfad:** `optimizer.eosChargeEqualizeCtKwh`
- **Werte:** 0 bis 5 ct/kWh. Leer oder 0 heißt aus.
- **Vorgabe:** aus. Vorschlag: 0,5 ct/kWh.

Lädt der Akku aus dem Netz, sucht der Planer die billigsten Viertelstunden. Liegen die Preise nur wenige Zehntel Cent
auseinander, kommt dabei oft ein Wechsel aus voller Leistung und Pause heraus, z. B. 24 kW, 0, 21,6 kW, 0. Das ist im
Plan ein paar Zehntel Cent billiger, belastet aber Akku, Wechselrichter und Netzanschluss stärker.

Mit dieser Einstellung verteilt DVhub das Netzladen gleichmäßig über Viertelstunden, deren Preise höchstens um den
eingetragenen Wert auseinanderliegen. Je geladener kWh wird es dadurch höchstens um diesen Wert teurer.

**Beispiel:** Ein Akku soll vor 6 Uhr rund 13 kWh aus dem Netz laden, die Preise liegen zwischen 33,1 und 33,6 ct.
Ohne Einstellung plant DVhub 24 / 0 / 4,8 / 0 / 21,6 / 0 / 0 / 2,4 kW. Mit 0,5 ct sind es sieben Viertelstunden
mit 7,2 kW, dann 2,4 kW. Das kostet knapp 2 Cent mehr.

Die Einstellung **wirkt nicht**:

- mit dem Planer GENETIC, nur mit OHMRAKEL42,
- bei einem Planungsschritt von einer Stunde, nur bei 15 oder 30 Minuten,
- mit mehr als einem Akku,
- in Viertelstunden, für die es noch keine echten Preise gibt.

Reserve, Akku-Grenzen, Netzgrenze und Peak Shaving bleiben dabei immer eingehalten. Laden aus PV, Entladen, E-Auto
und Wärmepumpe fasst die Einstellung nicht an.
