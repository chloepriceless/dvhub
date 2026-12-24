# Not-Halt mit Vorrang

Bindend sind die Entscheidungen vom 06.11., 10.11., 29.11. und 21.12.2026: „als ob die Kiste aus ist“, eigene Vorgaben
genau einmal zurück, danach keine Writes; kommt die Rücknahme nachweislich nicht an, begrenzt wiederholen und groß anzeigen.

## Sperre
* Jeder Auslöser (Leitstand, App über das Relay, MQTT, Fassade, interne Aufrufe) endet in `CommandBus::call/send` mit
  `scheduler/emergency_stop`. Der Bus führt für diesen Befehl einen **Eingangshaken** aus, bevor irgendetwas wartet:
  `gate.request_halt()` schließt das Tor. Sperre und Antwort warten nicht auf die Platte: gespeichert wird daneben, beim Beenden
  spätestens vor dem Ende. Ist es bei der Antwort noch nicht bestätigt, steht dort `persisted: null`.
* Eine laufende Schrittfolge (PV-Abregelung) bricht nach dem Druck ab, wenn die folgende Freigabe alle ihre Punkte zurücknimmt.
* `emergency_stop` und `emergency_resume` haben ein eigenes, unbegrenztes Postfach mit eigener Aufgabe. Ein volles
  Postfach, ein hängendes Gerät oder ein langer Takt halten weder die Sperre noch die Annahme auf.
* MQTT: `emergency_stop ON` läuft beim Empfang, nicht in der Befehlsreihe.
* Die Antwort kommt nach höchstens **0,7 s**: `ok: true` heißt nur „gesperrt“. Läuft die Rücknahme noch, steht
  `releasePending: true` dabei und `neutralize: {ok:false, pending:true}`; ältere Apps melden so keinen Erfolg.

## Reihenfolge
* Das Tor zählt die Not-Halt-Drücke. Jeder Befehl trägt die Zahl von seinem **Eintreffen** (MQTT: Empfang).
* Eine Freigabe hebt nur auf, wenn seither kein Not-Halt kam (Vergleich und Öffnen unter einer Sperre), sonst 409
  `newer_emergency_stop`. Wartet niemand mehr auf ihre Antwort, verfällt sie; geprüft wird das
  unmittelbar vor dem Öffnen, nach jedem Warten.
* Steuerbefehle aus der Zeit vor dem letzten Druck verfallen, auch nach dem Aufheben. Einstellungen und Regeln bleiben.
* Der Neustart lädt den Halt wie bisher. Gespeichert wird schon beim Druck, nicht erst nach dem Warten auf den Takt.

## Rücknahme je Gerät
`running → released | retrying → released | failed`

**Ein Eintrag je Ziel** mit Wert, Zustand und Versuchszähler (`halt_retry::Entry`), sonst kein Merkstand. Ziele: Akku, Netz-Sollwert,
Wallbox, Heizstab, Geräte, EEBUS, PV-Abregelung (2707), Nulleinspeise-Deckel, feste Einspeisegrenze, Einspeisegrenze des
Direktvermarkters, zweites Victron-GX.
* Er entsteht **vor** dem Write und verschwindet erst mit dem Nachweis, dass dort nichts mehr von DVhub steht. Ausnahme: Was die
  Geräte-Dienste steuern (Akku-Treiber, Wallbox, Heizstab, Geräte, EEBUS, zweites GX), wissen nur sie; ihr Eintrag entsteht beim Druck.
* Einspeisegrenze: Endet ein Write ohne Nachweis, gilt der Stand des Begrenzers als unbekannt. Der Not-Halt nimmt die Grenze dann immer
  zurück. Nur wenn nachweislich nichts am Gerät ankam, bleibt der alte Stand gültig.
* Im Normalbetrieb steht er nur im Speicher (kein Write auf die SD-Karte je Sollwert), ab dem Druck in `control_state.json`.
* Der Zustand des Regeltakts (`_zfi`, `_fic`, `_lastDvFeedIn`) bleibt wie in Node; daraus wird der Eintrag nur abgeleitet.
  `dv_seq_saved.json` wird beim Start gelesen und beim Zurücklesen verglichen (Kundenwert), nicht als Stand der Rücknahme geführt.
* Alle Geräte nehmen **gleichzeitig** zurück: keines wartet auf ein anderes. Nur die Grenzen am Wechselrichter (PV-Abregelung, Deckel,
  Einspeisegrenzen) laufen unter der Kern-Sperre, weil ihre Schrittfolgen im Zustand des Regeltakts liegen.
* Ein Durchgang zur Zeit: ein zweiter Druck währenddessen startet keine zweite Rücknahme.
* Erster Versuch wie bisher sofort nach der Sperre. Gelingt er, ist Schluss: genau eine Rücknahme.
* Nur bei Misserfolg bis zu **5 Wiederholungen nach 5, 10, 20, 35 und 50 s** (zusammen 2 min), außerhalb der Kern-Sperre.
  Der Zähler gehört zum Eintrag; je Gruppe läuft eine Schleife, die niemand neu startet. Nur ein erneuter Druck beginnt bei null.
  Jeder Treiber liest zuerst zurück: schon neutral oder fremd → kein Write. So wird auch die unklare Antwort
  (Zeitüberschreitung) entschieden; nicht lesbar gilt als nicht angekommen.
* „Offen“ hängt nicht am Besitz: Gibt ein Treiber ihn schon bei der Annahme ab, meldet er `release: "unconfirmed"` (gesendet,
  nicht bestätigt) oder `"not_applied"` (nachgelesen, nicht übernommen). Zahl und Abstand begrenzt allein diese Schicht.
* Ausschließlich der Abschaltbefehl des Treibers, nur an Geräten mit offener Rücknahme. Aufheben beendet die Wiederholung, erneuter
  Druck beginnt sie neu.
* **Neustart:** Alle noch nicht zurückgesetzten Einträge stehen in `control_state.json`. Danach
  schreibt DVhub nichts von selbst. Erst ein erneuter Druck liest zurück und nimmt nur zurück, was noch den eigenen Wert zeigt. Meldet
  ein Treiber dann „gehört mir nicht“, bleibt das Gerät offen: das ist kein Nachweis (Ausnahme Wallbox `not_dvhub_state`: die Box wurde
  gefragt). Eine halb zurückgestellte Schrittfolge nimmt nur den Rest zurück; hat jemand anderes einen Teil verstellt, wird nur angezeigt.
* **Aufheben** wartet auf einen laufenden Versuch, aber höchstens 50 ms auf die Platte und nie unter der Kern-Sperre. Eine offene feste
  Einspeisegrenze, die keine Quelle mehr verlangt, wird danach einmal zurückgestellt; misslingt das, bleibt sie angezeigt.
  Ein offener Netz-Sollwert bleibt eigene Vorgabe, bis der erste neue Write bestätigt ist (Netz-Standard, Regel oder 0 W); danach gilt
  der alte Nachweis nicht mehr.
* **Frist für den Takt:** PV-Abregelung und Deckel nimmt der nächste Takt zurück. Tut er es nach 60 s (mindestens zwei Takten) nicht, etwa
  weil die Einstellung inzwischen aus ist, zählt das als Fehlschlag: wiederholen und anzeigen wie bei allen anderen.
* **Tagesbudget** für Schrittfolgen: gilt nicht für die Rücknahme im Not-Halt, sonst unverändert.
* Eine Schicht für alle: `BatteryActuator::emergency_stop_retry()` liefert dasselbe Format wie `emergency_stop()`. Ein
  Treiber im gemeinsamen Rahmen braucht nichts Eigenes.
* Netz-Sollwert am Wechselrichter (Victron, NH1 b): einmal 0 W, nur wenn das Gerät noch DVhubs letzten Wert zeigt.
* Wallbox: dieselbe Wiederholung. OCPP beendet nur eigene Vorgänge und löscht das eigene Ladeprofil (auch 0 A), die Box ist danach
  wie ohne DVhub. Kann ein Treiber nicht nachweisen, dass die Ladung von DVhub stammt, geht nichts hinaus; die Anzeige sagt das.
  Eine von DVhub gesteuerte Ladung bekommt an den übrigen Boxen genau einmal „aus“, danach schreibt DVhub nichts mehr (Christin,
  06.11.2026); die Box bleibt aus. Ob sich eine WARP danach ohne DVhub wieder freigeben lässt (ihr Steuerplatz für DVhub bleibt mit
  0 A belegt), ist am Gerät zu prüfen: offen bis zum Gerätetest.

## Anzeige
`emergencyStop.release = {open, pending?, devices:[{device,label,kind,state,…}]}`; `retrying`/`failed` zusätzlich mit
`attempts, maxAttempts, nextAttemptAt, error`. Bei offenem Gerät dazu ein
Systemhinweis und im Banner „Akku nicht zurückgesetzt – bitte am Gerät selbst abschalten“.

## Grenzen
Min-SoC und Ladestrom fasst der Not-Halt nie an; deshalb wird Peak Shaving, das im Wechselrichter weiterläuft (mit Akku-Reserve), nur angezeigt. Kein §14a-, §51-, DV- oder Wächter-Write. Ein Write, der beim Druck schon
auf der Leitung ist, lässt sich nicht zurückholen; die Rücknahme folgt ihm.
