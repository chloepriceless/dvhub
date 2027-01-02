# Changelog

Alle nennenswerten Änderungen an DVhub werden in dieser Datei dokumentiert.

Das Format orientiert sich an [Keep a Changelog](https://keepachangelog.com/de/1.1.0/),
die Versionierung folgt [Semantic Versioning](https://semver.org/lang/de/).

CHANGELOG.md ist die Single Source of Truth für die Versionshistorie; der README
verweist hierher.

## [Unreleased]

### Bitte vor dem Update lesen
- **GoodWe ET/EH/BT/BH: Die Akku-Steuerung ist jetzt ab Werk aus.** Wer sie nutzt, schaltet sie unter „GoodWe-Akkusteuerung“ wieder ein. Vorher
  die Anleitung lesen (docs/hersteller/goodwe-et.md): Auf manchen Firmwareständen bleibt die Anlage stehen, wenn DVhub nicht läuft.
- **Zurück auf 1.1.1, Fronius:** vorher die Abregelung enden lassen. Sonst bleiben im Gerät 300 s Ablaufzeit statt Ihres eigenen Werts stehen; eine
  spätere Abregelung kann dann nach 5 min im Gerät enden. Das Geräteprofil darf liegen bleiben.
- **Zurück auf 1.1.1, GoodWe:** Steht in der Konfigurationsdatei ein Block `goodwe`, vorher die GoodWe-Akkusteuerung ausschalten, warten, bis der Akku
  wieder selbst regelt, und den Block löschen. 1.1.1 kennt ihn nicht und speichert sonst keine Einstellungen mehr. 1.1.1 steuert GoodWe ohne Schalter.
- **Zurück auf 1.1.1, Growatt SPH mit VPP:** vorher die Akku-Steuerung ausschalten. 1.1.1 kennt den gespeicherten Befehl nicht; im Gerät
  blieben die Freigaben 30100 und 30410 stehen.

### Zeitpläne und Regeln
- Deine Regel für den Netz-Sollwert geht auch dann vor, wenn EOS im selben Zeitfenster „PV einspeisen“ geplant hat.
- „PV einspeisen“ bei negativem Börsenpreis: Der zuletzt geschriebene Export bleibt nicht mehr stehen, es gilt wieder deine Regel oder der Netz-Standard.
- Darf eine Regel nicht ausgeführt werden (Netzladen oder Einspeisen aus dem Akku nicht erlaubt), gilt der Netz-Standard statt des vorigen Werts.
- Eine Netz-Sollwert- oder Ladestrom-Regel, die schon gelaufen ist, läuft nach einem Neustart nicht am nächsten Tag noch einmal.
- Eine Regel, die du aus- und wieder einschaltest, gilt als neu. Bisher konnte sie sofort wieder abgeschaltet werden.
- Neue oder geänderte Regeln, die nie wirken könnten (gleicher Beginn und Ende, ungültige Uhrzeit, fehlender oder unmöglicher Wert,
  unbekanntes Ziel), werden beim Speichern mit dem Grund abgelehnt.
- Eine Planstunde bei der Umstellung auf Winterzeit gilt wieder.

### Zähler kurz weg oder Werte veraltet
- Netzanschluss-Wächter: Fällt der Zähler aus, regelt DVhub ein ladendes Auto nicht mehr Schritt für Schritt bis zum Stopp herunter.
- „EOS Akku halten“ rechnet nicht mehr mit einem stehen gebliebenen PV-Wert: Der alte Wert zählt als 0 W, die frischen Teile der PV rechnen
  weiter, das Netz deckt den Rest und der Akku wird dabei nicht entladen. Rechnet DVhub die Hauslast selbst aus PV, Netz und Akku, hält es
  auch dann mit Zähler und Akkuleistung. Nur wenn der Verbrauch unbekannt ist (bei gerechneter Last: auch Zähler oder Akku veraltet), gilt wie
  bisher 0 W am Netz.
- Peak Shaving: Bei Zählern über MQTT zählt, wann der Wert ankam, nicht wann DVhub zuletzt nachgesehen hat.
  Zähler mindestens alle 10 s senden lassen: Kommt der Wert seltener als alle 15 s, setzt Peak Shaving zwischendurch aus.

### Solcast: „Resource ID“ (Issue #63)
- Das Feld heißt jetzt wie bei Solcast „Resource ID“ statt „Site-ID“.
- Eine Resource ID (xxxx-xxxx-xxxx-xxxx) lässt sich in den Integrationen speichern. Bisher verlangte das Feld dort eine UUID und lehnte sie ab.

### Zugang und API-Token (Issue #64)
- DVhub lässt dich nicht mehr aussperren: Ohne API-Token lässt sich der Zugriffsschutz nicht auf „Eingeschränkt“ oder „Strikt“ stellen, und bei
  diesen Stufen lässt sich das Token nicht leeren oder zurückziehen. Ohne Token lässt sich das Heimnetz auch nicht so eingrenzen, dass
  das eigene Gerät draußen wäre. Liegt es schon außerhalb der
  Heimnetz-Liste, lässt sich das Token nicht leeren oder zurückziehen. Ein Token mit Leerzeichen oder Umlauten wird nicht mehr gespeichert.
- Neuer Weg zurück auf der Box: `dvhub token` zeigt das Token, `dvhub token new` erzeugt ein neues, `dvhub token open` stellt auf „Offen“
  und hebt Eingrenzungen des Heimnetzes auf (Anleitung, Seite „Zugang und API-Token“). Ein Speichern in der Oberfläche vor dem Neustart nimmt
  beides nicht mehr zurück.
- „Kopieren“ meldet nur noch Erfolg, wenn wirklich kopiert wurde, auch über http im Heimnetz. Ein zweiter offener Tab zeigt nicht mehr das alte
  Token. Nach „Zurückziehen“ vergisst der Browser das Token.
- Der Export der Einstellungen gibt das Token nicht mehr in der Adresse mit.

### Abregelung
- Fronius: Das Zwangsladen beim Abregeln bekommt eine Ablaufzeit von 5 min im Gerät und wird alle 2 min erneuert. Fällt DVhub aus, soll es
  von selbst enden (am Gerät noch ungeprüft).
  Nimmt der Wechselrichter die Ablaufzeit nicht an, meldet DVhub das.

### Akku-Steuerung
- GoodWe: DVhub frischt Befehle alle 10 s auf und holt einen stehen gebliebenen Wechselrichter mit „Auto“ zurück. Vor dem Steuern liest DVhub
  den geräteeigenen Rückfall (47505) und steuert nicht, wenn das Gerät dann abschalten würde. Ist er während der Steuerung dreimal in Folge nicht
  lesbar, gibt DVhub den Akku zurück.
- Zeigt ein Gerät einen geschriebenen Wert erst verzögert, liest DVhub noch dreimal nach, bevor es einen Fehler meldet.
- Huawei: Das Zwangsladen wird nach 3 statt 1 Minute erneuert (weniger Schreibbefehle über den SDongle).
- Deye: Ist die Fernsteuerung nicht verfügbar, sagt DVhub das und schreibt nichts.
- Growatt SPH: Meldet das Gerät das VPP-Protokoll, steuert DVhub mit befristeten Befehlen statt mit Zeitfenstern (Beta, ungetestet). Die
  eingestellte Ladegrenze (unter 100 %) beendet das Laden auch dort, geladen wird erst wieder 3 % darunter.
- Schreibprotokoll: Auffrischungen ohne Wertwechsel stehen als eine Zeile je 15 Minuten mit Anzahl darin. Der erste Befehl und jede Änderung
  bleiben einzeln.

### EOS „Akku halten“
- Der Puffer ist ab Werk kleiner: Beim Halten trägt der Akku nur noch 50 W der Last statt 300 W. Eigene Werte bleiben.
  Bei Sungrow mit gesperrtem Netzladen bleibt der Sicherheitsabstand für alle anderen Sollwerte ohne eigenen Wert bei 300 W.
- Ist der Akku voll und die Einspeisung gesperrt (zum Beispiel bei negativen Preisen), lässt DVhub der PV mindestens 100 W
  Platz. Bisher konnte sie gedrosselt bleiben, obwohl das Haus sie gebraucht hätte.

### PV-Prognose und Wetter
- **Die Prognose aus Open-Meteo lag rund eine halbe Stunde zu spät.** Morgens war sie zu niedrig, nachmittags zu hoch. Betroffen waren pvlib und
  Open-Meteo, auch als Teil der Mischung.
- **Das Open-Meteo-Modell rechnet jetzt die Richtung deiner Dachflächen mit**, nicht nur die Neigung. Die Werte können sich deutlich ändern,
  bei Südflächen im Herbst und Winter nach oben.
- **Der Wind wurde 3,6-fach zu hoch gespeichert** (km/h als m/s, auch bei Wetter von Weather4Lox). Die Familienseite zeigte ihn entsprechend falsch.
- **Die Strahlung aus Weather4Lox lag eine Stunde zu spät.** Sie gilt für die Stunde vor dem Zeitstempel und wird jetzt so gespeichert.
- **Fehlende Einstrahlung zählt nicht mehr als Nacht.** DVhub behält die letzten Werte. Gibt es für eine Stunde keine, endet die Prognose dort
  und DVhub vermerkt es im Protokoll.
- **Wetter über MQTT ergab mit pvlib fast keine PV.** DVhub leitet Direkt- und Streulicht jetzt aus der Gesamtstrahlung ab.
- **Die Werte von pvnode lagen eine Viertelstunde zu spät.** pvnode stempelt eine Viertelstunde mit ihrem Ende.
- Die Ortsnetz-Funktion rechnet mit derselben Tagesprognose wie Planung und Anzeige.
- **Forecast.Solar mit nur einer Dachfläche** ergibt jetzt richtige Viertelstunden; vorher standen Augenblickswerte als Mittel da.
- **pvlib rechnet Verluste ein** (System ab Werk 14 %, schräger Lichteinfall, auf Wunsch eine AC-Grenze) und sagt deshalb weniger voraus.
- Neuer Schalter „pvnode am laufenden Tag bevorzugen“ (ab Werk aus).
- Stehen an Dachflächen noch alte, abweichende Neigungs- oder Richtungsangaben, sagt die Oberfläche das und bietet an, sie
  zu entfernen. Gerechnet wurde nie mit ihnen.
- **Vergangene Prognosewerte bleiben stehen.** Bisher überschrieb jeder Abruf auch abgelaufene Viertelstunden, die
  Nowcast-Güte von pvnode sah dadurch zu gut aus. DVhub hebt außerdem die Stände je Vorlauf auf.
- Das gespeicherte Wetter wird beim ersten Start einmal umgestellt, es geht nichts verloren. Gelernte Werte der Abregelung rechnet DVhub danach
  von selbst neu.
- **Liefert ein Prognose-Anbieter nur noch Stundenwerte**, bleiben keine alten Viertelstunden mehr dazwischen stehen.
- Neu: Im Prognose-Inspektor zeigt „Prognose-Korrektur“ je Dienst den gelernten Faktor, sein Gewicht und seit wann gelernt wird.
- **Die PV-Prognose lernt jetzt von deiner Anlage.** Je Dienst gleicht DVhub dauerhafte Abweichungen aus und gewichtet die
  Mischung nach den letzten 28 Tagen. Abgeregelte Zeiten zählen nicht mit.
- **Solcast und VRM lagen in der Mischung 8 bis 22 Minuten zu spät.** Ihre Halbstunden- und Stundenwerte gelten jetzt für ihren Zeitraum.
- **Kommt am laufenden Tag weniger an als vorhergesagt**, kürzt DVhub die nächsten Stunden; die Kürzung klingt über 2 h ab. Liegt
  Schnee, bleibt sie und gilt auch am nächsten Tag.

## [1.1.1] - 2026-12-30

### Bitte vor dem Update lesen
- **Neue Lizenz:** Die Pro-Prüfung darf nicht entfernt oder umgangen werden. Text: LICENSE.md unter github.com/chloepriceless/dvhub
- **VPN zum Direktvermarkter:** Profile mit eigenen Skripten (`leftupdown`) oder `include` werden abgeschaltet. Bitte vorher ein Profil ohne diese Zeilen hochladen.
- **Heikle Funktionen** wie Sicherung mit Zugangsdaten oder VPN-Profil hochladen fragen jetzt auch zu Hause nach dem API-Token deiner Box.
- **DVhub über einen eigenen Zwischenserver (z. B. nginx) im Internet?** Zugriffe von außen brauchen dort jetzt immer das API-Token deiner Box.
- **Standard-Ladestrom prüfen:** Frühere Versionen trugen ungefragt 100 A ein. Nicht löschen, sondern den Wert eintragen, den dein Akku verträgt.
- **Zurück auf 1.1.0?** SMA-, FoxESS- oder LG-Steuerung erst ausschalten, dann sma, foxess, lgEss aus der Konfiguration löschen. Sonst speichert 1.1.0 nichts.

### Sicherheit
- Das EEBUS-Hilfsprogramm ist mit Go 1.27.5 gebaut. Damit sind vier bekannte Sicherheitslücken in Go geschlossen. Betroffen waren Anlagen, auf denen EEBUS
  eingeschaltet ist (ab Werk aus).

### Leitstand
- **Kommt „Not-Halt“ oder „Fortsetzen“ nicht an, steht das jetzt direkt unter dem Knopf** und im roten Balken, mit der Bitte, noch einmal zu
  drücken. Bisher war die Meldung in der Ansicht „Einfach“ nicht zu sehen.
- Preiskurve: Aus einer Auswahl für morgen wird keine Regel mehr, die schon heute läuft. Zeitplan-Regeln kennen nur die Uhrzeit. DVhub sagt das
  jetzt; anlegen kannst du sie, sobald die Uhrzeit heute vorbei ist.
- „Forecast & Energiebilanz“: Am Diagramm lässt sich die Vorschau wählen: 24 h (Vorgabe), 48 h, 72 h, 120 h oder alles.
  Der Browser merkt sich die Wahl. Jede Linie endet dort, wo ihre Prognose endet; über mehrere Tage steht an
  Mitternacht der Wochentag an der Achse. Endet die Prognose vor dem gewählten Zeitraum, sagt ein Satz unter dem
  Diagramm, bis wann sie reicht. ([#54](https://github.com/chloepriceless/dvhub/issues/54))
- Die Kachel „Erwarteter Verbrauch“ und „ganzer Tag“ in der Bilanz zeigen die eigene Verbrauchsprognose von DVhub,
  nicht mehr die Tagessumme von VRM (die deutlich abweichen konnte, zum Beispiel durch altes Autoladen). Nach einem
  Neustart steht bis Mitternacht nur der Rest des Tages da („Rest heute“). Die VRM-Summe erscheint nur noch, wenn auch
  die Prognose selbst aus VRM kommt.

### Anzeige
- Integrationen: „Online“ steht nur noch bei frischen Werten. Neu ist „Veraltet“: Werte älter als 30 s, und seitdem ist eine Abfrage gescheitert. (#60)
- Leitstand und Integrationen nennen deinen eingestellten Hersteller statt immer „Victron“. (#60)
- Sperrt die fehlende Pro-Lizenz den EOS-Plan, sagt der EOS-Fahrplan im Leitstand das jetzt. (#60)
- Die Familienseite zeigt ohne Pro-Lizenz eine DVhub-Seite mit Hinweis statt Programmtext. (#60)
- Familienseite: Werte, die es bei deiner Vergütung nicht gibt (zum Beispiel der Marktwert), bleiben leer statt „0,00 ct“.
- Wallbox von evcc auf direkten Anschluss umgestellt: „Modus bei Stopp“ aus evcc-Zeiten verhindert das Stoppen nicht mehr (zum Beispiel openWB, OCPP).
- Wallbox mit OCPP: Nach dem Abstecken steht die Ladeleistung wieder auf 0. Bisher blieb der letzte Wert bis zur nächsten Ladung stehen.
- MQTT und Home Assistant: „DVhub Strompreis“ zeigt jetzt den laufenden Börsenpreis. Bisher war der Wert immer leer.

### Meldungen, Datenspende, Lizenz
- **Meldungen über ntfy, Telegram und Pushover kommen jetzt an.** Bisher klappte nur die Testnachricht, echte Meldungen blieben aus. Ein
  eingeschalteter Kanal genügt.
- **Datenspende:** Selbst vergebene Namen von Geräten, MQTT-Kacheln und Ladepunkten bleiben auf deiner Box, das Projekt sieht nur noch „Gerät 1“.
  Bisher gingen sie beim Anmelden mit, obwohl der Hinweis „keine Namen“ versprach. Schon angemeldete Namen kannst du beim Projekt löschen lassen.
- Datenspende: Wählst du eine Quelle ab, gehen auch ihre noch wartenden Werte nicht mehr hinaus.
- Nach dem Wechsel auf eine größere Lizenz gilt Pro sofort. Bisher konnte es bis zu 24 Stunden dauern, wenn zu viel PV-Leistung gemessen war.
- Hilfe zum anzulegenden Wert: Das Rechenbeispiel nannte einen zu kleinen Wert (7,08 statt 7,56 ct).

### Direktvermarkter (Modbus)
- Die Meldung „etwas gesendet, das nicht zum Profil passt“ erscheint nicht mehr, wenn ein anderes Gerät im Netz nur
  liest (zum Beispiel bei einer Gerätesuche). Das steht nur noch im Protokoll.
- Die Meldung nennt den Absender und sagt, ob DVhub den Befehl umgesetzt hat. Bisher stand dort immer „nicht umgesetzt“.
- Erkennt DVhub keinen Direktvermarkter und fragt ein Gerät regelmäßig Unpassendes ab, weist DVhub auf ein möglicherweise falsches Profil hin.
- Schaltet ein anderes Gerät im Netz die Abregelung, wirkt das wie bisher. DVhub zeigt es jetzt aber mit Absender an, fünf Minuten nach
  dem Befehl. Erkennt DVhub den Absender als Direktvermarkter, zum Beispiel kurz nach einem Neustart, entfällt der Hinweis.
- Eine Gerätesuche, die in Abständen über 20 Minuten wiederkommt (zum Beispiel täglich), gilt nicht mehr als Direktvermarkter. Unpassende
  Werte erscheinen nicht mehr als Netzleistung. Viele offene Verbindungen legen die Schnittstelle nicht mehr lahm.
- Die Meldung zum unpassenden Befehl verschwindet 2 Stunden nach dem letzten Vorkommen statt nach 24 Stunden.
- Kam eine Teilgrenze des Direktvermarkters nicht sicher beim Wechselrichter an, wird sie bei der Freigabe auf 100 % jetzt zurückgestellt. Bisher
  konnte die Anlage begrenzt bleiben.

### Strompreis
- **Direktvermarktung mit Marktprämie im Planer:** Im Januar rechnete DVhub bisher ohne Prämie, bis der amtliche Jahresmarktwert des
  Vorjahres veröffentlicht war. Jetzt gilt bis dahin der laufende Wert des Vorjahres.
- Fällt das Internet aus, gelten die schon bekannten Börsenpreise weiter. Bisher endeten dann Negativpreis-Schutz und Planung, bis ein Abruf gelang.
- Beim eigenen dynamischen Tarif gibt es das Feld „Aufschlag auf den Börsenpreis (%)“, für Tarife wie „Börsenpreis plus 3 %“, auch je
  Preiszeitraum. Ohne Eintrag rechnet DVhub wie bisher.
- Feste Einspeisevergütung: Der Satz ist jetzt einstellbar („Feste Einspeisevergütung (ct/kWh)“, zum Beispiel 28,74), mit „gilt ab“. Historie und
  „Erlös heute“ rechnen damit statt mit dem Börsenpreis, und nach einer Änderung rechnet die Historie die gespeicherten Monate neu. Ohne
  eingetragenen Satz und in der Direktvermarktung ändert sich nichts. Auch der Planer beachtet jetzt das Datum. Die Apps zeigen für fest
  vergütete Zeiträume „Einspeisevergütung“ statt „Direktvermarktung“. (#49)

### Not-Halt
- Sind nach dem Not-Halt noch Geräte nicht zurückgesetzt, steht beim EOS-Plan (auch in der einfachen Ansicht), in den Einstellungen und
  auf den Integrationen dieselbe Warnung wie im Leitstand statt „DVhub steuert nichts“. Alle Hinweise folgen dem laufenden Stand (#58).
- Der Not-Halt sperrt sofort, auch wenn ein Gerät nicht antwortet.
- Kommt das Zurücksetzen bei einem Gerät nicht an, versucht DVhub es zwei Minuten lang bis zu fünfmal erneut. Bis es geklappt hat, steht das
  Gerät deutlich als „nicht zurückgesetzt“ da.
- Der Not-Halt beendet auch eine Ladung, die über „Sofort laden“ in DVhub gestartet wurde. Mit Karte, am Gerät oder in der Hersteller-App
  gestartetes Laden läuft weiter.
- Nach einem Neustart im Not-Halt ändert DVhub nichts von selbst. Offene Geräte bleiben angezeigt, auch ein Akku, den DVhub noch führt.
- Hat DVhub früher einen Akku gesteuert, dessen Gerät inzwischen nicht mehr eingetragen ist, nennt der Not-Halt ihn als „nicht
  zurückgesetzt“, mit dem Hinweis, was am Gerät einzustellen ist. Bisher stand das nur im Protokoll, und der Not-Halt meldete nichts Offenes.
- Nicht zurückgesetzt werden: Peak Shaving, das im Wechselrichter selbst läuft (wird angezeigt), und nach einem Neustart von DVhub der Sollwert
  eines zweiten Victron-GX.
- Eine langsame oder hängende Speicherkarte hält das Zurücksetzen von Akku, Wallbox und Heizstab nicht mehr auf. Auch ein einzelnes Gerät, das
  hängt, hält die anderen nicht auf. Muss DVhub erst auf der Karte nachsehen, ob aus einem früheren Lauf noch ein Akku gesteuert wird, und
  sie antwortet nicht, setzt es zuerst zurück, was es kennt. Der Rest steht als offen da und wird wiederholt.
- Nach dem Not-Halt kommt keine schon wartende Einspeisevorgabe des Direktvermarkters mehr beim Wechselrichter an.
- Startet EEBUS beim Not-Halt gerade neu, bleibt das Gerät als „noch nicht zurückgesetzt“ sichtbar, und DVhub holt die Freigabe nach.
- Ein älteres Aufheben kann einen neueren Not-Halt nicht mehr aufheben.
- Antwortet evcc beim Not-Halt nicht, zeigt DVhub den Ladepunkt als „nicht zurückgesetzt“ und versucht es erneut. Bisher stand dort „erledigt“,
  obwohl der Ladepunkt aus oder die Phasen umgestellt blieben. Was bei evcc schon angekommen ist (Ladestrom oder Modus), schreibt der neue
  Versuch nicht noch einmal: Eine Einstellung, die du inzwischen selbst geändert hast, bleibt stehen.
- WARP und SmartEVSE: Scheitert das Zurücksetzen einmal, klappt es jetzt beim nächsten Versuch. Die SmartEVSE steht danach wieder in deinem
  Modus, zum Beispiel „Solar“. Stellst du sie inzwischen selbst um (auch auf Aus oder Pause), lässt DVhub deine Wahl beim Zurücksetzen stehen,
  auch wenn DVhub sie davor selbst gestoppt hatte. Meldet die Box ihren Modus nicht, schreibt DVhub keinen ungültigen Modus mehr.
- Eine Wallbox, die DVhub nicht zurücksetzen kann, verhindert nicht mehr den neuen Versuch bei einer anderen.
- Antwortet der Wechselrichter beim Setzen einer Einspeisegrenze nicht, nimmt DVhub die Grenze beim Not-Halt trotzdem zurück.
- Ein noch offener Netz-Sollwert bleibt nach dem Fortsetzen vorgemerkt, bis der Wechselrichter einen neuen Wert bestätigt hat.
- Bleibt die Rücknahme einer PV-Abregelung oder Nulleinspeisung aus, wiederholt DVhub sie nach etwa einer Minute und zeigt es an.
- Der Sollwert am zweiten Victron-GX wird auch nach vielen Schreibfehlern zurückgenommen. Bei EEBUS-Geräten bleibt die Grenze der
  Wallbox-Steuerung auch bei einer Wiederholung bestehen.
- Beim EOS-Fahrplan im Leitstand, in den EOS-Einstellungen und auf der EOS-Karte steht bei Not-Halt jetzt, dass DVhub nichts
  steuert und der Plan nur eine Anzeige ist (#58).

### Neue Akku-Steuerungen (Beta, ab Werk aus)
- FoxESS H1, LG ESS Home 8/10 und SMA Sunny Boy Storage. Sie sind noch an keinem echten Gerät erprobt. Zum Einschalten sind zwei Schalter nötig:
  Steuerung an, und die Bestätigung, dass kein anderes System diesen Akku steuert.
- Sie stehen auf „stable“ und „dev“ zur Wahl, mit „(Beta)“ gekennzeichnet. Wer eine davon eingerichtet hat und den Kanal wechselt, behält sie samt Schaltern.
- SMA kann das Abschalten nicht bestätigen. Nach einem Not-Halt steht dort: „Abschaltbefehl angenommen, Bestätigung ist bei SMA nicht möglich“. Bitte am
  Gerät oder in der SMA-App nachsehen. Bei LG dauert die Bestätigung etwa 20 Sekunden.
- Wurde das LG-Gerät getauscht und die Steuerung ausgeschaltet, zeigt der Not-Halt „nicht feststellbar“ statt „zurückgesetzt“.
- LG ESS: Neue IP-Adresse? Deine eigenen Akku-Einstellungen bleiben gesichert. DVhub verwechselt sie nicht mehr mit seinen eigenen.
  Das gilt auch, wenn deine Werte zufällig denen gleichen, die DVhub beim Halten setzt.
- LG ESS: Das Laden aus dem Netz bricht bei schwankendem Verbrauch oder einer kurzen Messlücke nicht mehr ab.
- LG ESS: Lehnt das Gerät einen Befehl ab, versucht DVhub es nach 10 Sekunden erneut, dann in wachsenden Abständen. Soll der Befehl
  das Laden aus dem Netz beenden, wartet DVhub nie länger als eine Minute. Ob am Gerät aus dem Netz geladen wird, liest DVhub vor
  dem Steuern; ist es aus, wächst der Abstand bis 5 Minuten, damit Ablehnungen das Tagesbudget nicht in 20 Minuten verbrauchen.
- LG ESS: Nach einem Absturz stellt DVhub deine Einstellungen auch dann zurück, wenn du das Profil gewechselt hast. Das gilt auch, wenn
  du den Not-Halt gleich nach dem Start drückst.
- SMA: Der Akku zählt erst als steuerbar, wenn beide Schalter an sind. Gleiche Warnungen stehen nur noch einmal im Protokoll.

### Zugriff
- Für heikle Funktionen brauchst du jetzt das API-Token deiner DVhub-Box, auch zu Hause: Sicherung mit Zugangsdaten, Datenbank herunterladen und
  wiederherstellen, VPN-Profil hochladen, Token ändern, Ziel der automatischen Sicherung, Zugriffsschutz. DVhub fragt einmal je Browser danach.
  Du findest es in dem Browser, mit dem du DVhub eingerichtet hast: Einstellungen → System → Zugang.
- Erreichst du DVhub über einen eigenen Zwischenserver (z. B. nginx) aus dem Internet, brauchen Zugriffe von außen immer das API-Token, auch wenn die
  Adresse des Zwischenservers nicht eingetragen ist. Zu Hause und über die Handy-App ändert sich nichts.
- Token vergessen? Auf der Box nachlesen: `sudo grep '"apiToken"' /etc/dvhub/config.json`, bei Docker
  `docker exec <Name des Containers> grep '"apiToken"' /etc/dvhub/config.json` (Kombi-Container: `/data/config/config.json`),
  beim Debian-Paket (`apt`) `sudo grep '"apiToken"' /var/lib/dvhub/config/config.json`.
- Nach einer Token-Änderung zeigt „Zugang“ das neue Token. Nach einem Geräte-Tausch hat die Box das Token der alten Box: Der Browser vergisst sein
  altes, sagt das beim Import und fragt bei Bedarf nach dem neuen.
- Box ohne Token: Der Hinweis nennt jetzt einen Weg, der bei eingeschränktem Heimnetz geht.

### Einrichtung
- VRM, Benachrichtigungen und Prognose-Anbieter zeigen nach dem Neuladen der Seite wieder deine Einstellungen. Bisher waren die Felder dann leer,
  und „Speichern“ löschte Kennungen und Adressen.
- EEBUS-Kopplung: Die gewählte Rolle und die getippte SKI bleiben stehen. Bisher setzte die Seite sie alle 5 Sekunden zurück; eine Steuerbox konnte
  so als normales Gerät gekoppelt werden. Hast du eine Steuerbox gekoppelt, prüfe unter „Gekoppelt“, ob dort „Steuerbox“ steht.
- „Portal-Kopplung getrennt“ steht nur noch da, wenn die Box das Trennen bestätigt hat.
- Der Einrichtungs-Assistent bietet alle Hersteller an, nicht mehr nur Victron. Noch nicht an Hardware getestete tragen „(Beta)“ und
  einen Hinweis. Bei den MQTT-Profilen fragt er nach der Broker-Adresse (#59).
- Auch die Einstellungen zeigen auf „stable“ alle Hersteller, mit derselben Kennzeichnung und demselben Hinweis. Wer im Assistenten
  ein Beta-Profil gewählt hat, findet es dort nach einem Wechsel wieder.
- **Vorsicht bei anderen Beta-Profilen mit Akku-Steuerung:** Sie haben keinen eigenen Schalter und sind an keinem echten Gerät erprobt.
- Das betrifft AlphaESS, Deye HP3, GoodWe, Growatt, Huawei, Kostal, SOFAR, SolarEdge, SolaX und Solis. Sie steuern, sobald Plan oder Regel anliegt.
- Auch die Ersteinrichtung auf einer neuen Box bietet alle Hersteller an. Die Anlagenadresse ist nur Pflicht, wenn kein Broker sie
  ersetzt; Broker-Adressen werden geprüft. Profile, die sich nicht laden lassen, stehen nicht mehr zur Wahl.

### Verbindungen
- Das VPN verbindet sich nach Stromausfall oder voller Platte von selbst wieder.
- VPN: Wer auf „Reconnect“ tippte und gleich die Seite verließ, konnte den Tunnel bis zum nächsten Neustart verlieren. Jetzt läuft der Aufbau zu Ende.
- **IPsec-Profile, die eigene Skripte starten (`leftupdown`, `rightupdown`) oder andere Dateien einbinden (`include`), werden beim Update abgeschaltet**, wenn
  DVhub direkt auf dem System installiert ist. Die Verbindung kommt dann nicht mehr zustande. Bitte vorher ein Profil ohne diese Zeilen hochladen. Alle
  anderen Profile laufen weiter.
- Große Nachrichten anderer Geräte am MQTT-Broker trennen DVhub nicht mehr.
- Integrationen: MQTT zeigt die tatsächliche Verbindung. Nach dem Wechsel von 1.0.x stand dort dauerhaft „Offline“ oder „keine Werte“, obwohl MQTT lief. Auch die Börsenpreise werden nicht mehr kurz nach jedem Abruf rot.
- Wallboxen an evcc zählen bei der Leistungsbegrenzung nach §14a mit. Ist eine Wallbox direkt und über evcc verbunden, fragt DVhub, ob es dieselbe
  ist. Bitte beantworte die Frage: ohne Antwort kann die Box während einer Begrenzung stehen bleiben.
- Eine Vorgabe des Direktvermarkters über LUOX gilt auch kurz vor Ablauf mindestens eine Minute.
- Die EEBUS-Verbindung kommt nach einem Absturz des Hilfsprogramms sauber zurück.
- EEBUS: Hängt das Hilfsprogramm schon beim Start, startet DVhub es neu.
- §14a: Ab zwei Wallboxen, davon mindestens eine über evcc, zählt PV-Überschuss während einer Begrenzung nicht mehr mit. Die Autos laden dann
  langsamer.
- Der Schutz des Hausanschlusses begrenzt Wärmepumpen und Heizstäbe an evcc nicht mehr, außer du hast das Gerät selbst als Auto gewählt.
  **Bitte prüfen**, wenn dein Anschluss knapp ist.
- E3/DC-Farm-Skript: Die Akkugröße darf ein Komma haben (13,5). Bei einer ungültigen Angabe nennt das Skript Name und Beispiel.
- Fern-Support: War der Speicher beim ersten Start voll, blieb ein leerer Schlüssel liegen und der Fern-Support ging danach nie mehr auf. DVhub legt so einen Rest jetzt von selbst neu an, auch wenn er nach einem Stromausfall neben dem öffentlichen Teil liegt. Passt der öffentliche Teil nicht zum Schlüssel (Abbruch mitten im Neuanlegen), schreibt DVhub ihn passend neu.

### PV-Prognose
- Forecast.Solar rechnet wieder mit bei Dächern, die in verschiedene Richtungen zeigen. DVhub fragt jede Fläche einzeln ab und addiert sie
  (höchstens vier Abfragen; fast gleich ausgerichtete Flächen zählen als eine). Es zählt nur eine vollständige Summe.
- DVhub hält die Grenze des kostenlosen Zugangs ein (12 Abfragen je Stunde), auch über Neustarts, und pausiert nach einer Ablehnung eine Stunde.
  Die Pause gilt auch dann weiter, wenn die Datenbank nach einem Neustart kurz nicht antwortet.
- Die Aktualisierung alle 6 Stunden fällt nicht mehr aus, wenn DVhub gerade Nebel oder neues Wetter auswertet. Vorher konnte die Prognose bis zu
  12 Stunden alt werden.

### Planung
- Eine früher gespeicherte Adresse eines EOS-Dienstes (z. B. http://eos:8503) verhindert das Speichern anderer Einstellungen nicht mehr.
- Die Texte zur Betriebsart des EOS-Planers nennen OHMRAKEL und GENETIC statt eines Python-Dienstes.
- Die Verbrauchsprognose berücksichtigt für jeden Tag den richtigen Wochentag. Von DVhub geplantes Laden von Auto und Heizstab zählt nicht mehr
  doppelt. Plant DVhub dein Auto, lässt die Prognose auch das Laden aus der Zeit vor dem Update weg (auffällig hoher Verbrauch).
- Startet ein Gerät nach dem Update mit falscher, alter Uhrzeit, wird die Verbrauchsprognose dadurch nicht mehr zu niedrig.
- Zeitplan: Ist nur die Lade- oder nur die Entladeleistung eingetragen, zeigt der Plan jetzt die richtige Leistung.
- EOS plant Laden und Entladen mit den jeweils eingestellten Leistungen. Ist „Akku ins Netz“ nicht erlaubt, plant EOS keinen Verkauf aus dem Akku.
- Liefert EOS länger keinen Plan, übernimmt die Kleine Börsenautomatik, auch wenn die Uhr verstellt wurde.
- Neu: Nebelmodus. Ist Nebel gemeldet, senkt DVhub die PV-Prognose für diesen Tag, weil alle Prognosedienste dann zu viel vorhersagen. DVhub lernt
  aus den letzten Nebeltagen deiner Anlage und nimmt die Senkung zurück, wenn doch die Sonne kommt. Ausschalten: Einstellungen →
  Meine Anlage → PV-Anlage → „Nebelmodus“.
- Mit pvnode speichert DVhub jetzt auch das Wetter von dort. Das kostet keinen zusätzlichen Abruf.
- Fehlen die Preise für morgen, holt DVhub sie am Nachmittag aus einer zweiten Quelle. Unmögliche Preise werden verworfen.
- DVhub übernimmt Preise für morgen erst, wenn der Preisserver sie bestätigt hat, und fragt bis dahin weiter nach. Ändern sich die Preise für
  morgen danach noch, gehen die neuen Preise sofort an den Planer; der nächste Planlauf rechnet damit. Bisher konnten
  vorläufige, falsche Preise stundenlang gelten; das betraf auch 1.1.0. Kommt bis 23 Uhr keine Bestätigung, gelten die vorläufigen Preise,
  damit um Mitternacht welche da sind.
- Vorläufige Börsenpreise ersetzen keine bestätigten mehr, auch nicht nach Mitternacht. Solange nur vorläufige Preise da sind, fragt DVhub alle
  15 Minuten nach. Kommen andere Preise, auch für heute, plant DVhub neu.
- Auch in Zeitzonen westlich von Deutschland plant DVhub neu, sobald die Preise für morgen da sind.
- Fällt die monatliche Prüfung der Marktwerte aus, holt DVhub sie am nächsten Tag nach.
- Reste des früheren EOS-Dienstes sind aus der Oberfläche entfernt: „EOSdash öffnen“, das eingebettete EOSdash-Fenster, das Feld
  „EOS-Endpunkt (URL)“ und der Reiter „EOS-Akkudoktor“ bei den Prognose-Anbietern. Der Planer ist in DVhub eingebaut (#58).
- Die wirkungslosen Einstellungen „Adresse des Optimierers“ und „Abbruch nach (ms)“ sind ausgeblendet. Gespeicherte Werte bleiben
  in der Config, falls du auf eine ältere Version zurückgehst.

### Schwache Geräte
- Die EOS-Planung rechnet mit niedriger Priorität und mit höchstens so vielen Threads, wie das Gerät Kerne hat. Regelung und Lesen der Geräte gehen
  vor, der Plan selbst bleibt gleich.
- DVhub braucht im Dauerbetrieb weniger Rechenzeit: Die Konfiguration wird beim Lesen nicht mehr jedes Mal kopiert.
- Der Leitstand fragt Historie und Prognose erst wieder ab, wenn die vorige Antwort da ist. Hängende Anfragen bricht er nach einer Minute ab.
- Nach dem ersten Start ist die PV-Prognose da, sobald die Wetterdaten geladen sind, und EOS plant gleich damit. Vorher blieb der Plan oft lange
  aus („Missing or invalid PV“).
- Die Monatsansicht der Historie öffnet abgeschlossene Monate beim nächsten Mal schneller: DVhub rechnet sie nur noch einmal. Ändern sich ihre
  Daten, rechnet es sie neu. Die Jahresansicht prüft jeden Monat einzeln, auf langsamen Geräten läuft das nicht mehr in die Zeitgrenze.
- Die Jahresansicht der Historie öffnet auf schwachen Geräten deutlich schneller, vor allem beim ersten Aufruf am Tag: DVhub rechnet die
  Abregelung abgeschlossener Monate nicht mehr täglich neu und liest weniger aus der Datenbank. Auch Tag und Monat kommen etwas schneller.
- Auswertungen der Historie, die länger als 20 Sekunden rechnen, können jetzt auch in der Handy-App ankommen: DVhub rechnet weiter, während die App
  wartet und nachfragt. Das hilft vor allem der Jahresansicht und braucht die nächste Version der App.
- Ist gerade keine Datenbankverbindung frei, warten Einträge des Ereignisprotokolls und werden nachgetragen, statt verloren zu gehen.
- Hängt die Speicherkarte, während du die Datenspende trennst, bleibt sie getrennt. Bisher konnte die alte Verknüpfung danach wieder auftauchen.
  Das gilt jetzt auch, wenn DVhub im selben Moment seinen Fortschritt speichert oder eine neue Verknüpfung anlegt.
- Kleinste Datenbank-Einstellung: Zwei gleichzeitig fällige Wartungsaufträge laufen beide, statt dass einer mit „out of background workers“
  verschoben wird.
- Installation ohne Container: Wird die Rechenzeit knapp, bekommt DVhub mehr davon als die Datenbank auf demselben Gerät (`CPUWeight`). Das gilt nach
  dem Update von selbst; eigene Vorgaben in systemd bleiben. Beim Debian-Paket und im Kombi-Container ändert sich nichts.
- Der LUOX-Abgleich über lange Zeiträume braucht viel weniger Speicher.

### Speicherplatz
- **Aus Platzmangel löscht DVhub alte Messwerte nur noch, wenn wirklich wenig Platz frei ist.** Bisher reichte eine Hochrechnung: Nach dem Umzug auf eine
  andere Box oder Karte, einer eingespielten Sicherung oder einer großen Kopie hielt DVhub den Sprung für tägliches Wachstum, meldete „Speicher kritisch“ und
  löschte alte 5-Sekunden-Werte, obwohl viel Platz frei war. Das betraf auch 1.1.0. Schon gelöschte 5-Sekunden-Werte kommen nicht zurück, die
  15-Minuten-Werte sind erhalten.
- Ein einmaliger Sprung zählt nicht mehr als Wachstum, auch nicht mit Nacharbeit an den Tagen danach und nicht in den ersten Tagen einer neuen
  Box. Hochgerechnet wird erst, wenn eine Woche Messpunkte da ist; bis dahin steht in der Speicherkarte „Wachstum wird noch gemessen“, und es zählt
  nur der freie Platz. Nach dem Update stimmt die Anzeige auf betroffenen Anlagen sofort wieder.
- Wächst die Datenbank wirklich schnell, warnt DVhub weiter: „bei gleichem Zuwachs voll in etwa N Tagen“. Rot wird die Meldung erst, wenn der Platz
  tatsächlich fehlt.
- Die Aufbewahrung nach dem gewählten Speicherprofil bleibt, wie sie war (zum Beispiel 365 Tage für 5-Sekunden-Werte bei „klein“).
- Ist die automatische Kompression mehrere Tage gescheitert, stößt DVhub sie höchstens einmal am Tag neu an, sofern genug Platz frei ist. Bisher konnte der Hinweis „Datenbank ohne
  Kompression“ noch lange stehen bleiben, obwohl die Ursache schon behoben war (#57).
- Ist TimescaleDB zu alt für deine PostgreSQL-Version (betroffen sind PostgreSQL 15.20, 16.16, 17.12 und 18.7), sagt der Hinweis das und nennt die
  Abhilfe. Von der Umstellung auf die Community-Edition ist nur noch die Rede, wenn wirklich die Apache-Edition läuft (#57).
- Springt die Uhr deines Geräts weit vor, löscht DVhub deine feinen Messwerte nicht mehr deshalb, weil sie plötzlich uralt aussehen. Das
  gilt jetzt auch für das Protokoll: Es wird dann nicht mehr zusammengefasst und gekürzt.
- Wächst deine Datenbank plötzlich schnell, rechnet DVhub das ab dem vierten Tag hoch. Bis dahin warnt es wie immer, sobald wirklich wenig
  Platz frei ist. Nach einem Uhrensprung funktioniert die Warnung vor vollem Speicher wieder von selbst.

### Historie und Protokoll
- Die Monats- und Jahresansicht merkt sich keine Beträge, die kurz nach einem Neustart ohne die Preise deines Stromanbieters gerechnet wurden.
  Hast du einen Anbieter-Tarif, rechnet DVhub die abgeschlossenen Monate nach dem Update einmal neu. So verschwinden auch solche Beträge, die
  sich 1.1.0 schon gemerkt hatte. Das erste Öffnen von Monat, Jahr und „Alle“ dauert deshalb einmal länger.
- Am Monatswechsel siehst du nachgetragene Werte auch im neuen Monat sofort.
- Im Protokoll steht bei jedem Eintrag die Zeit, zu der er passiert ist, auch wenn die Datenbank gerade beschäftigt war.

### Handy-App (iPhone)
- Die Historie zeigt den laufenden Monat und das laufende Jahr wieder aktuell, und der Vergleich zählt nur ganze Tage.
- Beim schnellen Blättern durch die Historie lädt die App nur noch den Zeitraum, bei dem du stehen bleibst.
- Der Ladekreis in der Historie verschwindet nicht mehr, während noch geladen wird.
- Bei zwei Akkus siehst du beim Börsenerlös jetzt beide zusammen.
- Ohne Verbindung zeigt dir der Überblick keinen veralteten Ladezustand deines E-Autos mehr an.
- Dauert die Historie auf deiner Anlage länger, bleiben Status, Plan und E-Auto trotzdem aktuell.
- iPhone- und Android-App beschreiben den Weg zum Koppeln richtig: Einstellungen → Reiter „Freigaben“ → „Handy-App“, dort zuerst
  „Handy-App erlauben“ einschalten und speichern (#56).
  Auch die übrigen App-Hinweise nennen diesen Weg, und die Karte in der Weboberfläche nennt iPhone und Android.

### Updates
- Zurück von der Testversion auf die stabile Version geht wieder, wenn du es in der Oberfläche bestätigst.
- Nach einem Release wird dir keine ältere Testversion mehr als Update angeboten.
- Ist der Speicher voll, bleiben beim Update die alten Startdateien erhalten.

### Speichern und Einstellungen
- Ungültige Eingaben werden mit Begründung abgelehnt, die bisherige Einstellung bleibt. Für eine ungültige alte Schutzgrenze gilt ein sicherer
  Ersatz, bis du sie änderst oder „Wert übernehmen“ drückst.
- Der Netz-Standard im Zeitplan kann nicht mehr leer sein. Fehlt er, geht der Sollwert nach einer Regel auf 0 W, auch nach einem normalen
  Neustart. Ausnahme: Bei Stromausfall oder Absturz bis zu einer Minute nach einer Änderung kann der letzte Sollwert stehen bleiben.
  Auch ein Import mit Regeln leert den Netz-Standard nicht. Fehlt er in einer Sicherung oder ist er dort leer, kommt sie trotzdem an, zum
  Beispiel beim Geräte-Tausch: Es bleibt der Wert der Box, und DVhub sagt dir das nach dem Import. Auf einer frischen Box gilt die
  Werksvorgabe von -40 W.
- Lassen deine Freigaben den Netz-Standard nicht zu (zum Beispiel 50 W ohne erlaubtes Netzladen), geht der Sollwert nach einer Regel auf 0 W. Bisher
  blieb der Wert der Regel stehen, der Akku speiste dann zum Beispiel weiter ein.
- **Bitte prüfen: Standard-Ladestrom.** Frühere Versionen haben beim Speichern ungefragt 100 A eingetragen. Trage den Wert ein, den dein Akku
  verträgt, statt ihn zu löschen. Leer heißt: DVhub setzt den Ladestrom nach einer Ladestrom-Regel nicht zurück, der letzte Wert bleibt im Gerät.
- Eine Ladestrom-Regel speichert der Leitstand nur noch, wenn unter „Standards“ ein Ladestrom steht, der danach wieder gilt.
- Kann DVhub nicht speichern (Platte voll), steht dabei: „gilt nur bis zum Neustart“. Nach einem Stromausfall bleiben keine leeren Dateien zurück.
- Abgelaufene Regeln werden beim Speichern nicht wieder eingeschaltet, Änderungen aus einem zweiten Fenster nicht ungefragt überschrieben.
- Rückfragen erscheinen auf Leitstand, Historie, Integrationen, Explorer und Familienseite wieder als Fenster in der Mitte (etwa „Zeitplan geändert“ oder „API-Token eingeben“). Vorher standen sie ungestaltet am Ende der Seite und waren leicht zu übersehen.
- Eine Sicherung wird ganz oder gar nicht wiederhergestellt, Gründe stehen im Klartext.
- Installation direkt auf Linux (ohne Docker): Sicherung herunterladen und zurückspielen geht jetzt auch, wenn die Datenbank unter `127.0.0.1`
  eingetragen ist. Bisher brach beides mit „no password supplied“ ab. „Jetzt sichern“ und die nächtliche Sicherung waren nicht betroffen.
- Fällt beim Zurückspielen einer vollständigen Sicherung genau beim Umschalten der Strom aus, gilt danach entweder die bisherige oder die
  zurückgespielte Datenbank. Bisher konnten in diesen wenigen Sekunden beide verloren gehen.
- Zeitplan: Wer eine Zeile mit Teileinspeisung bearbeitet, behält die Teileinspeisung. Schaltet die Box eine Regel ab, bleiben die anderen
  Regeln der Zeile an; die abgeschaltete ist mit „(aus)“ markiert. Wer eine solche Regel bearbeitet (Wert, Stop-SoC oder Zeitfenster), schaltet
  sie damit wieder ein.
- Eine alte ntfy-Adresse auf der Box selbst verhindert das Speichern nicht mehr.
- Warnungen zu einem ganzen Einstellungs-Abschnitt lassen sich mit „Wert übernehmen“ bestätigen.
- Die Schalter der Akku-Steuerung für SMA, FoxESS und LG nehmen nur true oder false an. Anderes wird abgelehnt.

**Bei Rückkehr auf 1.1.0:** vor dem erneuten Update die Tabelle `load_separation_since` löschen, sonst ist die Verbrauchsprognose bis zu 28 Tage ungenau.
Wer die Akku-Steuerung für SMA, FoxESS oder LG eingerichtet hat, entfernt diese Einrichtung **vor** der Rückkehr: Steuerung ausschalten, warten, bis der Akku
wieder selbst regelt, dann in der Konfigurationsdatei die Blöcke `sma`, `foxess` und `lgEss` löschen (bei LG samt Passwort). 1.1.0 kennt sie nicht und speichert
sonst keine Einstellungen mehr.

## [1.1.0] - 2026-12-21

DVhub 1.1 ist DVhub in Rust: ein Programm statt Node mit Hilfsprozessen, gleicher Funktionsumfang wie 1.0.12 und der
Stand danach (Node-Referenz `84694cce`). Gesteuert wird wie mit 1.0.x. Bewusste Abweichungen stehen mit Begründung in
[`docs/ABWEICHUNGEN.md`](docs/ABWEICHUNGEN.md) und [`docs/abweichungen/`](docs/abweichungen/).

### Neu
- **In Rust neu geschrieben.** Ein statisches Programm für arm64, amd64 und armv7 (je unter 32 MiB), kein Node und kein Python mehr. Rund 35 MB RAM für DVhub auf der Referenzanlage. Nur lesend läuft DVhub wie bisher allein mit `DVHUB_READ_ONLY=1` ([Prüfbericht](docs/reviews/2026-12-16-rust-1.1/release-rc1.md)).
- **Planer OHMRAKEL im Prozess.** Der EOS-Optimierer OHMRAKEL42 läuft als Rust-Port in DVhub selbst (`crates/eos-ohmrakel`, Stand EOS 0.4.2 mit PV-Ladegrenze #1692). Es gibt keinen EOS-Container und keinen EOS-Dienst mehr. Den Vergleich mit der Python-Vorlage beschreibt das [Review](docs/reviews/2026-12-16-rust-1.1/README.md).
- **Zeitvariable Tarife (Zeitzonen).** Festpreise mit Zeitbändern (etwa Octopus Heat oder Go, HT/NT): Uhrzeit, Wochentage und Monate je Band, höchstens 24 Bänder je Tarif; wirkt im Preis-Ausblick, im Leitstand, in der Historie und in der Preisreihe für den Planer ([A-P14-22/23](docs/abweichungen/P14.md)).
- **Reserve für ungeplanten Verbrauch: Aus / Weich / Fest** unter Einstellungen → Akku-Grenzen. „Weich“ ist ein Planungsziel, „Fest“ plant nie darunter ([weiche Reserve](docs/reviews/2026-12-16-rust-1.1/weiche-reserve.md)). Am echten Wechselrichter noch nicht gemessen.
- **Tagesbilanz schätzt Messlücken** aus der Leistung davor und danach und weist die geschätzten Viertelstunden aus; Lücken über 24 Stunden bleiben offen ([P12.md Nr. 39](docs/abweichungen/P12.md)).
- **Mehrere E-Autos** an weiteren evcc-Ladepunkten plant DVhub mit (`optimizer.evCars`), mit gemeinsamem Leistungsbudget ([mehrere-autos.md](docs/abweichungen/mehrere-autos.md)).
- **Preise: vollständige Tage, keine Nullpreise aus Lücken.** Der Day-Ahead-Abruf prüft die Vollständigkeit je Tag und Preiszone, ungültige Preise werden verworfen statt zu 0 ct ([A-P14-24/25](docs/abweichungen/P14.md)).
- **Lastprognose ohne Python.** pvlib ist als Teilmenge in Rust nachgebaut; StatsForecast entfällt, die Lastprognose nutzt das SQL-Wochentagsmittel ([A-P13-1/2](docs/abweichungen/P13.md)).
- **Debian-Paket und apt-Quelle** `https://apt.dvhub.de` (Kanal `stable`, arm64 und amd64): DVhub mit PostgreSQL/TimescaleDB, Planer und EEBUS, ohne Docker. Ältere Versionen bleiben für `apt install dvhub=<version>` in der Quelle.
- **Datenplatte am USB:** Die Datenbank lässt sich mit `dvhub-datenplatte` auf einen USB-Stick oder eine USB-SSD verlegen (beim .deb enthalten).

### Geändert
- **Docker mit zwei Containern** (DVhub und TimescaleDB) statt drei: `docker/compose.yml` ohne EOS-Container. Volumes, Namen und `.env` bleiben wie bei 1.0.x, Update und Rückweg sind ein Image-Tausch. Der Installer `docker/install.sh` entfernt einen alten EOS-Container (`--remove-orphans`); `--no-eos` ist ohne Wirkung.
- **Image `bikinibottomcapital/dvhub` ist ab 1.1.0 das Rust-Image** (`:1.1.0`, `:1.1`, `:latest`; amd64 und arm64). Für 1.0.x bleiben `:1.0.12` und `:1.0`.
- **Release-Pakete für native Installationen** (`dvhub-1.1.0-<arch>.tar.gz` für arm64, amd64, armhf) im bisherigen Format; der Kanal-Index `stable` nennt 1.1.0 als neueste Version.
- **`dvhub-release` ohne Node:** Auf 1.1-Boxen übernimmt ein bash-Helfer Prüfen, Installieren und Rückweg. Er ersetzt den Node-Helfer erst, wenn dieser fertig ist.
- **Kein EOS-Container-Image mehr:** `bikinibottomcapital/dvhub-eos` erhält keine neuen Stände.

### Update von 1.0.x
- **Paket-Installationen (Standard ab 1.0.9):** Die Oberfläche bietet 1.1.0 im Kanal stable als Update an. Zurück geht es mit „Vorige Version wiederherstellen“ bzw. `dvhub-release rollback`.
- **git-Installationen auf stable** stellen sich wie bisher beim nächsten Dienststart von selbst auf das neueste Paket um, also jetzt auf 1.1.0. Der Rückweg auf das neueste 1.0.x wird dabei angeboten.
- **Docker:** Installer erneut ausführen oder `DVHUB_TAG` leer bzw. `1.1.0` setzen; zurück mit `DVHUB_TAG=1.0.12`. Daten, Konfiguration und Geräte-ID bleiben in den Volumes.
- **apt/.deb ist kein Update-Weg von 1.0.x:** Auf einer Anlage mit DVhub aus `install.sh` oder Docker bricht die Paketinstallation mit Hinweis ab (gewollt).
- Einstellungen, die nur 1.1 kennt (Zeitbänder, mehrere Autos), ignoriert 1.0.x nach einem Rückweg bzw. verliert sie beim Speichern.

### Aus dem Node-Stand nach 1.0.12 übernommen
Diese Korrekturen standen im Node-Zweig nach 1.0.12 (bis `84694cce`) und sind in 1.1.0 enthalten.

#### Behoben
- **§ 14a: Erst wird die Wallbox gesenkt, dann bekommen die übrigen Geräte mehr (07.12.2026).** Teilt DVhub eine § 14a-Vorgabe neu auf und bekommt die Wallbox weniger, gab es den frei gewordenen Teil bisher sofort an die übrigen Geräte, etwa die Wärmepumpe. Kam die kleinere Grenze nicht an der Wallbox an (Box nicht erreichbar, Befehl gescheitert) oder erst mit dem nächsten Takt der Wallbox-Steuerung (bis zu 30 Sekunden), lud die Box mit der alten Grenze weiter. Zusammen konnten die Geräte dann über der Vorgabe des Netzbetreibers liegen. Jetzt meldet die Wallbox-Steuerung, welche Grenze an der Box nachweislich gilt (`gridCapBoundW`, aus dem Nachweis der Wallbox-Grenzen: der angefragte Strom nach der letzten eindeutigen Quittung, mit allen Phasen gerechnet, bei einem fest einphasigen evcc-Ladepunkt einphasig; gestoppt zählt als 0 W). Eine kleinere Grenze gilt erst, wenn die Box sie quittiert hat; solange ein Befehl unklar ist, gilt höchstens der größere von altem und neuem Strom. Ein Ladebefehl an evcc hebt ein nachgewiesenes „aus“ auf, auch wenn die Antwort verloren geht. Bis dahin teilen sich die übrigen Geräte nur, was neben der alten Grenze frei ist. Der kleinere Anteil der Wallbox geht trotzdem sofort raus, die Wallbox-Steuerung setzt ihn ohne auf ihren Takt zu warten. Ist an der Box nichts nachgewiesen (seit dem Start nicht erreichbar, Freigabe unklar, Wechsel der Wallbox), bleibt ihre volle Ladeleistung belegt, wie bei einem nicht erreichbaren EEBUS-Gerät. Nach dem Not-Halt geht die Grenze gleich wieder an die Box, auch wenn sie gerade nicht lädt. Zieht die Box mehr, als nachgewiesen ist (von Hand umgestellt, Rückfallstrom der Box, eingestellte Höchstleistung kleiner als die Box), zählt die gemessene Leistung (mit einer kleinen Toleranz gegen Messschwankungen). Ist laut Einstellung keine Wallbox eingerichtet, wird nur die Messung belegt; ist sie eingerichtet, aber gerade nicht auffindbar (Victron-Wallbox vor dem GX-Scan), bleibt ihre volle Leistung belegt. Die § 14a-Ansicht zeigt das an der Wallbox an, das Protokoll meldet `paragraph14a_wallbox_hold` und `paragraph14a_wallbox_hold_end`. Ist die Box erreichbar, dauert das meist wenige Sekunden. In dieser Zeit bekommen die übrigen Geräte weniger als bisher. Gilt für alle Wallboxen, die DVhub begrenzt, auch über evcc (dort `maxcurrent` bzw. „aus“). EEBUS-Geräte (Wärmepumpe) ändern sich nicht: Verlieren sie die Verbindung, fallen sie selbst auf ihren Failsafe-Wert, den DVhub schon belegt. (`services/paragraph14a/index.js`, `services/optimizer/eos-evcc-bridge.js`)
- **§ 14a: auch in der Gegenrichtung erst senken, dann anheben; Grund für den Rückhalt der Wallbox (07.12.2026).** Bekommt die Wärmepumpe (oder ein anderes EEBUS-Gerät) bei einer § 14a-Vorgabe weniger und ein anderes Gerät mehr, bekam dieses seinen größeren Anteil bisher sofort, auch wenn die Wärmepumpe ihre kleinere Grenze noch nicht umgesetzt hatte. Jetzt zählt, was ein Gerät messbar noch über seinem Anteil zieht (mit einer kleinen Toleranz gegen Messschwankungen), als belegt: Die übrigen Geräte (Wallbox, Speicher, weitere EEBUS-Geräte) bekommen es erst, wenn das Gerät gesunken ist; zurückgenommen wird zuerst, was sie gerade mehr bekommen hätten. Damit eine schwankende Messung die Anteile nicht springen lässt, gilt der Überhang, bis das Gerät 30 Sekunden lang darunter lag. Die § 14a-Ansicht zeigt das am Gerät an, das Protokoll meldet `paragraph14a_consumer_hold` und `paragraph14a_consumer_hold_end`. Der Speicher zählt dabei nicht, sein Messwert ist die Akkuleistung, nicht sein Netzbezug. Hat DVhub einen evcc-Ladepunkt selbst auf eine Phase gestellt und schaltet ihn wieder auf mehr Phasen, rechnet der Nachweis der Wallbox-Grenze dreiphasig, bis eine evcc-Abfrage nach dem Befehl vorliegt. Hält DVhub für die Wallbox Leistung zurück, nennen Ansicht und Protokoll (`reason`) jetzt den Grund: Grenze noch nicht bestätigt, Wallbox eingerichtet, aber gerade nicht steuerbar (z. B. Victron-Wallbox vor dem GX-Scan), oder sie zieht mehr als vorgegeben. (`services/paragraph14a/index.js`, `services/optimizer/eos-evcc-bridge.js`, `public/p14a-drawer.js`)
- **Planbare Geräte: Frist und frühester Start stimmen auch an der Zeitumstellung.** War die Uhrzeit heute schon vorbei, rechnete DVhub für morgen fest 24 h dazu; beim Start am Vortag zog es 24 h ab. An der Zeitumstellung lagen Frist und Start dadurch um eine Stunde daneben: „fertig bis 18:00“ wurde am 28.03.2026 abends zu 19:00, am 24.10.2026 zu 17:00. Im Herbst konnte ein Fenster von einer Stunde (06:00–07:00) auf null schrumpfen, EOS lehnt solche Gerätedaten ab. Jetzt gilt immer dieselbe Uhrzeit am nächsten bzw. vorigen Kalendertag. Eine Uhrzeit, die es im Frühjahr nicht gibt, liegt eine Stunde später (02:30 → 03:30). Gibt es sie im Herbst zweimal, gilt die zweite. Der Fehler trat bis Mitternacht vor der Umstellung auf und verschwand bei der nächsten Berechnung danach. (`services/optimizer/eos-devices.js`)
- **Nach einem EOS-Neustart schickt DVhub sofort wieder alle Werte, Sperren und Grenzen zuerst (29.11.2026).** DVhub sendet EOS nur geänderte Werte und merkt sich dafür bis zu 30 Minuten, was schon gesendet ist. Erkannte DVhub einen EOS-Neustart, lief zuerst der Abgleich, erst danach wurde dieser Merker geleert. Was DVhub in den letzten 30 Minuten gesendet hatte, fehlte im ersten Abgleich, auch Geräte, Netzlade-Sperre und Bezugsgrenze. Es kam erst mit dem nächsten Abgleich, je nach Einstellung bis zu 2 Stunden später. EOS lädt beim Start zwar seine gespeicherte Config, darin können die letzten Änderungen fehlen. Jetzt leert DVhub den Merker, sobald es den Neustart erkennt. Ein Abgleich, der vorher begonnen hat, bricht dann ab und gilt nicht als gesendet. Danach gehen zuerst raus: EOS' eigene Läufe aus (wenn DVhub sie anstößt), eine aktive Netzstrom-Sperre und der Wechselrichter mit Netzlade-Sperre und Bezugsgrenze (soweit EOS sie kennt). Im normalen Betrieb ändert sich nichts. Bis DVhub den Neustart erkennt, vergehen meist bis zu 30 Sekunden, bis zum Abgleich bis zu 90 Sekunden. In dieser Zeit kann EOS noch mit veralteten Werten rechnen.
- **EOS-Netzladen: bei der Ausführung gilt dieselbe Freigabe wie beim Planen (29.11.2026).** Beim Planen verlangte DVhub schon immer „Netzladen erlaubt“ und dazu die MiSpeL-Pauschal- oder Abgrenzungsoption, „Nur Netzspeicher“ oder „Netzladen auch ohne Pauschal-/Abgrenzungsoption“ (`isGridChargeLicensed`). Beim Ausführen prüfte es nur „Netzladen erlaubt“: Fiel die MiSpeL-Freigabe weg, lud eine bestehende EOS-Regel trotzdem mit voller Leistung weiter. Jetzt gilt die Freigabe auf jedem Weg, der EOS-Netzladen stellt: bestehende und nach einem Neustart wiederhergestellte Regeln, Regeln aus dem behaltenen EOS-Plan, der §14a-Deckel auf eine EOS-Regel, der vom Netzanschluss-Wächter erneut gesendete Sollwert, der im Sungrow-Aktuator gemerkte Sollwert (je Regeltakt) und `POST /api/integration/eos/apply`. Wird die Freigabe entzogen, endet ein laufendes EOS-Netzladen im nächsten Takt und es gilt wieder der Standard-Sollwert; ist keiner eingestellt, nimmt DVhub seinen eigenen Sollwert einmal mit 0 W zurück, bei Sungrow vergisst der Aktuator ihn (Protokoll `eos_setpoint_ended`). Zurückgenommen wird nur ein Wert, den DVhub aus diesem Plan selbst geschrieben hat: Zeigt die Rücklesung bei Modbus inzwischen einen anderen Wert, schreibt DVhub nichts (`eos_setpoint_superseded`). Vorgaben von Hand gehen vor, auch wenn sie während der Rücknahme kommen oder denselben Wert haben. Scheitert die Rücknahme, versucht DVhub es dreimal im Takt und danach höchstens einmal je Minute weiter. Bekannte Grenze Victron: Den Sollwert in Register 2716 schreibt DVhub regelmäßig neu. Was der GX tut, wenn das endet (Wert behalten, eigene Regelung oder Passthru), ist für 2716 nicht belegt und nicht an Geräten geprüft. Ohne Standard-Sollwert schreibt DVhub nach der einmaligen 0 W nicht weiter nach. Nach entzogener Freigabe oder abgelaufenem Plan ist das jetzt früher der Fall als bisher am Slot-Ende. Das ist gewollt: Ohne Freigabe oder gültigen Plan weiterzuladen wäre schlechter. Mit Standard-Sollwert (ab Werk −40 W) schreibt DVhub ihn weiter nach. Bekannte Grenze MQTT: Es gibt keine Quittung, ob die Gegenstelle die 0 W umsetzt. Andere Geräteeinstellungen schreibt es dabei nicht, im Not-Halt gar nichts. Bei Sungrow deckt der Sollwert wie bei ausgeschaltetem Netzladen höchstens die Hauslast, bis der nächste Plan da ist. Mit gültiger Freigabe ändert sich nichts. Vorgaben und Regeln von Hand, der eingebaute Planer, EMHASS und „Akku halten“ bleiben wie bisher.
- **Nach einem Neustart gelten abgelegte EOS-Regeln höchstens `eosPlanKeepHours` ab dem letzten Plan-Abruf (29.11.2026).** DVhub legt die Plan-Regeln für einen Neustart in `optimizer-rules.json` ab. Eine Altersgrenze gab es dort nicht: Nach einem Neustart galt auch eine 40 Stunden alte EOS-Regel wieder, solange ihr Slot lief. Für den gemerkten EOS-Plan selbst gilt `optimizer.eosPlanKeepHours` (Standard 12 Stunden). Jetzt trägt jede EOS-Regel den Zeitpunkt, zu dem ihr Plan zuletzt gültig war (`planAt`: letzter erfolgreicher Abruf, bei einem behaltenen Plan dessen alter Zeitpunkt); erneutes Speichern verjüngt sie nicht. Zu alte Regeln kommen nach dem Start nicht zurück. Wiederhergestellte Regeln, auch solche aus dem gemerkten Plan der Datei, prüft DVhub in jedem Takt weiter, denn ohne Preise ersetzt kein neuer Lauf sie (Protokoll `optimizer_rules_expired`). Läuft ihr Plan ab, endet mit der Regel auch ihr stehender Netz-Sollwert: mit dem Standard-Sollwert, ohne einen solchen einmal mit 0 W (`eos_setpoint_ended`). Mit `eosPlanKeepHours` 0 gilt nach einem Neustart keine EOS-Regel, bis ein frischer Plan da ist. Dateien älterer Versionen ohne `planAt`: Es gelten nur Regeln, die genau so im gemerkten EOS-Plan (`eos-last-plan.json`) stehen, und zwar ab dessen Zeitpunkt. So läuft der Plan auch nach dem Update sofort weiter; nur mit Planquelle „Beste“ (`best`), die keinen Plan merkt, wartet DVhub nach diesem Update einmalig auf den ersten Plan. Falsche Uhrzeit: Eine zurückgestellte Uhr verlängert nichts (zusätzlich zählt die Laufzeit seit dem Start). Liegt der Zeitpunkt mehr als 5 Minuten in der Zukunft, ruht die Regel, bis die Uhr stimmt, und verfällt spätestens nach der Haltedauer. Der eingebaute Planer, die Kleine Börsenautomatik und Regeln von Hand bleiben unverändert, ebenso frische EOS-Regeln im laufenden Betrieb. Bekannte Grenze: Gezählt wird ab dem letzten erfolgreichen Abruf, nicht ab der Berechnung in EOS. Liefert EOS dieselbe alte Lösung weiter aus, gilt sie nach jedem Abruf wieder als frisch; das verhindert diese Änderung nicht. Eine gemeinsame Regel nach Berechnungszeit, Planende und Uhrfehlern ist noch offen.
- **Einstellungen lassen sich nach dem Wechsel auf eine ältere Version wieder speichern.** Bei der Preisquelle „Öffentlich“ hat DVhub die Quelle der anzulegenden Werte automatisch mitgespeichert. Versionen bis 1.0.11 kennen dieses Feld nicht und lehnten dann jedes Speichern ab. Die Quelle gilt jetzt ohne Speichern, und die Einstellungen zeigen den wirksamen Wert. Eine eigene Wahl und schon gespeicherte Werte bleiben erhalten. Dort kann eine Version bis 1.0.11 das Speichern weiter ablehnen.
- **Wallbox: Leistungsgrenzen gelten für jeden Moduswechsel.** Die kleinste geltende Grenze (§14a, Netzanschluss, eingestellter Höchststrom) begrenzt jetzt auch „Schnell“ und „Automatisch“ in der Familienansicht und über MQTT, bei jeder direkt angebundenen Wallbox und über evcc. Reicht sie nicht zum Laden, meldet DVhub das; „Automatisch“ gilt bei vielen Boxen erst nach der Grenze. DVhub hält die Grenze auch nach Schreibfehlern, bei einem Wechsel der Wallbox und am Ende von „Sofort laden“ oder „Laden stoppen“. Kurz nach dem Start gibt DVhub erst Leistung frei, wenn die §14a-Vorgabe bekannt ist (höchstens 2 Minuten). Vorgaben von Hand für EEBUS-Geräte bleiben unter einer laufenden Grenze. Eine neue oder strengere §14a-Grenze gilt an der Wallbox sofort statt erst nach bis zu 30 Sekunden; lockerer wird sie im normalen Takt und bei schwankender Grenze (auch beim Netzanschluss) höchstens einmal pro Minute, das schont die Wallbox. Ohne Grenze bleibt alles wie bisher.

#### Hinzugefügt
- **EOS mit OHMRAKEL42 (Beta, wirkt nur mit OHMRAKEL42).** Läuft OHMRAKEL42, steht im Leitstand und in der Prognose-Ansicht immer „EOS mit OHMRAKEL42 (Beta)“. Mit jedem anderen EOS ändert sich daran nichts. DVhub erkennt das neue EOS nur an eigenen Merkmalen im Aufbau von `GET /v1/config`. Alte Felder wie `optimization.algorithm` oder `optimization.genetic.*` spielen dabei keine Rolle, und GENETIC-Einstellungen gehen nie an OHMRAKEL42. Passt nur ein Teil der Merkmale, schreibt DVhub nichts (auch keine Prognosen), startet keinen Lauf und übernimmt keinen neuen Plan. Plant OHMRAKEL42 über der Netzbezugsgrenze, kürzt DVhub den Plan schon beim Einlesen: zuerst das Netzladen des Akkus, dann das E-Auto. Beim E-Auto geht es nur nach unten auf eine ladbare Stufe. Passt keine, lädt es in diesem Slot nicht. Es gilt die strengere Grenze aus Lauf und aktueller Einstellung (Netzanschluss und Peak Shaving). Ist sie nicht sicher bekannt, lädt nach Plan weder das E-Auto noch der Akku aus dem Netz. Bleibt das E-Auto wegen der Grenze aus, stoppt DVhub es wirklich, auch wenn als Stopp-Modus „minpv“ eingestellt ist. Nach gekürztem Netzladen verkauft DVhub keinen Strom, bis EOS mit dem echten Ladestand neu gerechnet hat. Leitstand und Prognose-Ansicht nennen die Zahl der Slots, die Energiemenge und, wenn das E-Auto betroffen ist, dass es sein Ziel eventuell verfehlt. Ab dem ersten gekürzten Slot ist sein geplanter Ladestand unbekannt. „Sofort laden“ bleibt davon unberührt. Nur der Knopf „EOS abgleichen“ kann nach einem EOS-Tausch noch eine Anfrage in alter Form schreiben, bevor er den Wechsel an deren Antwort erkennt (Breitengrad oder `max_batteries`). Danach hört er damit auf. Sonst schreibt es alle Werte auf dessen Pfade: Akku, E-Auto und Wechselrichter über `profile_adjustment` und eigene Geräteprofile (`dvhub-battery`, `dvhub-ev`, `dvhub-inverter`, mit Wirkungsgraden und gemessener Kurve), die Netzbezugsgrenze und eine eingetragene Einspeisegrenze (`system.power.gridConnectionExportLimitW`) über `devices.grid_connection`, Netzladen höchstens mit der Wechselrichterleistung, Raster, Steuerzeitraum, Schwanz, Restwert und Strafen direkt unter `optimization`. Algorithmus, Generationen und Individuen entfallen. OHMRAKEL42 nimmt alte Gerätefelder mit HTTP 200 an und verwirft sie, auch die Netzlade-Sperre. Deshalb liest DVhub die Werte vor und nach jedem Lauf zurück und vergleicht zusätzlich die Werte, mit denen der Lauf gerechnet hat. Weicht etwas ab, startet kein Lauf, oder der Plan wird nicht übernommen; Leitstand und EOS-Inspektor nennen das Feld. Ein früher geprüfter Plan gilt weiter, ein ungeprüfter nicht. Bei einer Netzstrom-Sperre wechseln `direct_marketing_enabled` und `pv_charge_switchable` zusammen, und ein Plan mit Akku-Verkauf bleibt draußen. Im angebrochenen ersten Slot rechnet DVhub die Sollwerte über die Restzeit; unbekannte Werte (OHMRAKEL42 schickt NaN als `null`; auch Text, fehlende Felder und ungültiges JSON) gelten weder als 0 noch als Freigabe. Fehlt in einem Slot ein Wert (Netzfluss, PV, Last, Ladestand, Preis, Akku-Faktor), gibt es dort keine Regel und kein Autoladen, und das Etikett heißt „Unbekannt“. Ein unvollständiger Akkuplan bleibt ganz draußen. Was OHMRAKEL42 nicht abbilden kann, steht sichtbar dabei: die Netzbezugsgrenze nur als Strafe, keine Schwelle fürs Peak Shaving, beim E-Auto weder Ladestart noch Wertstufen, solange dieses OHMRAKEL42 die Felder nicht kennt, kein EOS-eigener Takt. Kennt es `charge_start_datetime` oder `soc_value_steps`, sendet DVhub genau dieses Feld mit und liest es zurück. Ohne Ladestart meldet DVhub das E-Auto bei OHMRAKEL42 nur an, wenn es sicher angesteckt ist. Sonst steht „Vorplanung braucht EOS mit Ladestart“ dabei. Der eingestellte Max-Ladestand gilt als Obergrenze. Für alle anderen EOS-Fassungen bleiben Anfragen und Planauswertung gleich (Vergleichstest mit Vorlage), mit einer bewussten Ausnahme beim Abgleich-Knopf (`POST /api/eos/sync-from-dvhub`): Solange DVhub die EOS-Fassung noch nicht kennt, liest der Knopf sie vor dem Schreiben (`GET /v1/config`, `GET /v1/health`). Ist EOS dabei nicht lesbar, schreibt er nichts und antwortet mit 503, denn es könnte OHMRAKEL42 sein. Sonst könnte er dort EOS-eigene Läufe einschalten. Die Schreibzugriffe an heutige Fassungen bleiben gleich, und mit schon erkannter Fassung kommt keine Anfrage dazu. Nach einem EOS-Neustart geht der Knopf wieder, sobald EOS antwortet. Steht hinter der Adresse eines schon erkannten EOS plötzlich OHMRAKEL42, bemerkt DVhub es an der Antwort auf den ersten Schreibzugriff (EOS schickt dabei ohnehin seine ganze Config zurück, also ohne neue Anfrage an heutige Fassungen). Abgleich und Knopf hören dann auf, alte Werte zu schreiben, und gleichen übersetzt neu ab. Der vorhandene Stopp am Max-Ladestand an der Wallbox gilt auch mit OHMRAKEL42.

#### Geändert
- **Victron-Wallbox:** Einrichtung und Systemhinweise zeigen jetzt, wenn sich die Wallbox mit dem eingestellten Wechselrichter nicht steuern lässt.
- **Updates: kein Wechsel auf eine Version, die das eingestellte Herstellerprofil nicht kennt.** Über die Oberfläche und mit `dvhub-release` lehnt DVhub so einen Wechsel ab und nennt den Grund. Lässt sich das nicht sicher prüfen (eigenes Profil oder unlesbare Config), geht nur eine sicher neuere Version. Nach einem gescheiterten Update geht DVhub weiter von selbst zurück. Einzige Ausnahme ist ein unterbrochenes Update, das erst später fortgesetzt wird: Kennt die vorige Version ein Nur-Lese-Profil nicht, bleibt die neue. **Bei Docker und einem git-Checkout von Hand prüft DVhub das nicht.** Dort bitte vorher selbst darauf achten, dass die ältere Version das Profil kennt. Sungrow gibt es zum Beispiel erst ab 1.0.10, also nicht in 1.0.9.

## [1.0.12] - 2026-12-06

### Entfernt
- **Sungrow: Kein Box-Watchdog mehr außerhalb des Schreibtors (SG-1, Entscheidung Christin 06.12.2026).** Der systemd-Timer `dvhub-sungrow-watchdog` und das `ExecStopPost`-Skript nahmen den Forced mode ohne DVhub-Prozess per Modbus zurück — als einziger Schreibweg außerhalb des Tors (Ausnahme D.1 #7, jetzt gestrichen). Für Sungrow gilt jetzt dasselbe wie für alle Hersteller: Freigabe, Not-Halt und Beenden stellen zurück, nach einem Absturz oder Neustart stellt DVhub beim Start als Erstes zurück (Besitz-Merker bleibt). Das Update entfernt Timer, Service und Drop-in auf jeder Box (`sungrow-provision.sh`); beide Skripte bleiben als wirkungslose Platzhalter, falls das Entfernen scheitert. Lebenszeichen, Rücknahme-Liste in `/run` und die Portal-Zeile „Sungrow Forced-Schutz“ entfallen. Restrisiko: Bleibt DVhub dauerhaft aus, bleibt der letzte Befehl stehen, bis der Wechselrichter ihn selbst beendet; BMS und Gerätegrenzen greifen weiter.

### Hinzugefügt

- **Akku-Steuerung für GoodWe ET, SOFAR HYD und AlphaESS SMILE (Beta, am Gerät ungeprüft).** Ein Rahmen für Akku-Aktuatoren weiterer Hersteller (`services/inverter/battery-actuators.js`): Ein Profil schaltet ihn mit `controlWrite.gridSetpointW.emulate` ein. DVhub setzt dann den Netz-Sollwert aus EOS, Plan und Handeingabe wie beim Sungrow-EMS um. Es regelt am Zähler des Geräts nach, sichert vor dem ersten Write die Werte am Gerät (übersteht Neustarts) und liest jeden Write zurück. Bei Freigabe, Not-Halt, Ablauf und Neustart schreibt es genau die gesicherten Werte zurück, nie etwas, das DVhub nicht selbst gesetzt hat. Steuert am Gerät gerade etwas anderes (App, Dispatch, anderes EMS), übernimmt DVhub nicht. Jeder Write geht über das Schreibtor; beim Not-Halt gibt es genau eine Rücknahme, danach nichts mehr. Je Hersteller nach offizieller Doku:
  - **GoodWe:** EMS-Modus 47511/47512, Protokoll Ver. 1.2, S. 133/164. Kein geräteeigener Rückfall.
  - **SOFAR:** Passiv-Modus 0x1110 = 3 mit Blo/Bup, Protokoll „General“ 2020, S. 13/15. Das Gerät fällt nach 120 s ohne DVhub selbst zurück.
  - **AlphaESS:** Dispatch-Block 0x0880 (Start, Leistung mit Offset 32000, Dauer, SoC, Modus 2) wie Alpha2MQTT, bestätigt an SMILE5/B3/T10/T30. Geräteeigener Rückfall über die Dauer (300 s, alle 60 s erneuert). Die offizielle V1.17 kennt denselben Dispatch nur bei 0x0722 ohne Dauer; solche Geräte bekommen keinen Write.

  Ladestrom, Min-SoC und Entladegrenze bleiben bei diesen Geräten aus. Peak Shaving läuft bei GoodWe und SOFAR jetzt über die Akku-Steuerung statt über die eingebaute Funktion. Test: `battery-actuator-framework.test.js`, `battery-actuators-vendors.test.js`.
- **Akku-Steuerung für Solis (Beta).** DVhub steuert den Akku eines Solis-Hybrids jetzt über die Fernsteuerung des Herstellers (Protokoll Ver 3.5, V0000): Laden über 43135 = 1 mit 43136, Entladen über 43135 = 2 mit 43129, Freigabe mit 43135 = 0. Den Netz-Sollwert regelt DVhub wie beim Sungrow-EMS am Zähler nach, damit wirken EOS-Pläne, Netzladen, Halten und Peak Shaving. Vor dem ersten Write sichert DVhub die Kundenwerte, jeder Write wird zurückgelesen. Jede Minute kommt ein Lebenszeichen; fällt DVhub aus, kehrt das Gerät nach 5 Minuten selbst in den Eigenverbrauch zurück. Steuert schon etwas anderes, übernimmt DVhub nicht. Laut Solis nur für die dreiphasigen RHI-3P und S6-EH3P. **Am Gerät ungeprüft.** Test: `solis-battery-actuator.test.js`.
- **Akku-Steuerung für Deye LP3 (`deye-lv`, Beta, am Gerät ungeprüft).** Das offizielle Deye-Protokoll V105 gilt für alle 3-phasigen Hybride (LP3 = Gerätetyp 0x0500); DVhub steuert den Akku deshalb wie beim HP3 über den Remote mode 1100–1109 mit Watchdog (60 s). Dabei korrigiert: Das Profil las das Netz an 616–618 („Out-of-grid power“, ohne externen CT 0 W) statt an 622–624 und zeigte Laden als Entladen (590 „Battery output power“, jetzt `scale -1`); der Work Mode 142 wird per FC 16 geschrieben (V105 öffnet nur 03H/10H). LP1 (1-phasig) bleibt ohne Akku-Steuerung, weil es dafür keine offizielle Registerkarte gibt. Test: `battery-actuator-deye-lv.test.js`.
- **Akku-Steuerung für Deye HP3, SolaX G4 und Growatt SPH (Beta, am Gerät ungeprüft).** Bisher konnten diese Geräte nur angezeigt und abgeregelt werden; EOS-Pläne, Netzladen, „Akku halten“ und Peak Shaving wirkten nicht. Jetzt steuert DVhub den Akku über den Rahmen für Akku-Aktuatoren (`controlWrite.gridSetpointW.emulate`), nur mit Registern aus der Herstellerdoku. **Deye HP3** über den Remote mode der Deye-Doku V105 (1100–1109, S. 40–41): DVhub regelt den Netz-Sollwert am Deye-Zähler nach wie beim Sungrow-EMS, Watchdog 60 s; das Vorzeichen von 1109 nennt die Doku nicht (umkehrbar mit `batteryPowerSign`). **SolaX X1/X3-Hybrid G4** über die VPP-Fernsteuerung des SolaX-Protokolls V001.02 (0x7C–0x8A, Modus 4 mit Akku-Leistung in W, Freischaltung mit dem Advance Password des Geräts); bleibt DVhub aus, verlässt das Gerät den VPP-Modus nach 30 s. **Growatt SPH** nur eingeschränkt: Protokoll V1.24 kennt keinen Leistungs-Sollwert, also schaltet DVhub Battery First mit Netzladen oder Grid First über ein ganztägiges Zeitfenster (Raten in 10-%-Schritten, mindestens 10 Minuten je Betriebsart); „Akku halten“ geht nicht, Kunden-Zeitfenster werden nie überschrieben, gesicherte Werte kommen bei der Freigabe zurück. Übernommen wird nur, wenn keine andere Steuerung aktiv ist; jeder Write geht durch das Schreibtor und wird zurückgelesen; Not-Halt nimmt genau einmal zurück. Ladestrom, Min-SoC und Entladegrenze schreibt DVhub bei keinem der drei ins Gerät. Deye LP1 bleibt ohne Akku-Steuerung: für die 1-phasigen Geräte gibt es keine offizielle Registerkarte. Mit Akku-Steuerung läuft Peak Shaving über den Akku, die eingebaute Funktion schreibt dann nichts. Test: `battery-actuator-deye-hp3.test.js`, `battery-actuator-solax-g4.test.js`, `battery-actuator-growatt-sph.test.js`, `battery-actuator-deye-lp1.test.js` (echter Modbus-TCP-Transport, echtes Schreibtor, echter Not-Halt, echter Evaluator).
- **Akku-Steuerung für Huawei, SolarEdge und Kostal (Beta, am Gerät ungeprüft).** Bisher regelten diese drei Profile nur ab; EOS-Pläne für den Akku wirkten nicht. Jetzt bildet DVhub den Netz-Sollwert wie beim Sungrow-EMS nach (Regelung auf den Netzpunkt mit dem Zähler des Geräts) und schreibt ihn über das offizielle Modbus-Protokoll des Herstellers: Huawei Zwangsladen/-entladen (47100, 47247/47249, Dauer 47083 = 5 min, Issue 05), SolarEdge Remote Control (Steuermodus 0xE004 und Rückfallmodus 0xE00A gesichert und zurück, Befehl 0xE00D mit Zeitlimit 0xE00B = 60 s und Grenze 0xE00E/0xE010, Power Control Protocol v1.3), Kostal DC-Sollwert 1034 (Batteriesteuerung „Extern über Modbus“ muss im Webserver an sein, Rev. 2.10). Damit wirken EOS-Pläne, Netzladen, Halten, Entladesperre und Peak Shaving. Jeder Write geht über das Schreibtor und wird zurückgelesen; ohne frischen Sollwert, ohne Messwerte und beim Beenden gibt DVhub das Gerät zurück, im Not-Halt genau einmal, danach kein Write. Bleibt DVhub weg, kehren die Geräte von selbst zurück (Huawei nach 5 min, SolarEdge nach 60 s, Kostal nach der Zeit aus dem Webserver). Nicht geschrieben werden Ladestrom, Min-SoC und Entladegrenze sowie alles, was der Kunde oder Installateur eingestellt hat; DVhub übernimmt nicht, wenn eine Einspeisebegrenzung im SolarEdge aktiv ist oder ein anderes EMS den Akku steuert. Die Wortreihenfolge der 32-bit-Register nennen Huawei und SolarEdge nicht — DVhub ermittelt sie am Gerät und schreibt sonst nichts. **Akku-Steuerung am Gerät ungeprüft (Beta)**, nur Bleeding Edge; Anleitung und Feldtest in `docs/hersteller/`. Test: `battery-actuator-{huawei,kostal,solaredge,b-e2e}.test.js` (echtes Modbus-TCP-Gerät, echtes Tor, echter Not-Halt).
- **Parquet-Export mit festem Speicher.** Auf einer Box mit 512 MB wurde DVhub beim Jahres-Export abgeschossen: Der Schreiber behielt je 4096 Zeilen Min/Max-Werte und einen Seitenindex bis zum Dateiende. Jetzt schreibt er ohne beides und in Blöcken von 32 768 Zeilen. Gemessen von 0,5 auf 8 Mio. Zeilen wächst der Speicher nur noch um 3 MB. pyarrow und DuckDB lesen die Datei unverändert. Test: `history-raw-parquet.test.js`.
- **Abregelung für fünf neue Hersteller (Beta).** Deye HP3, Deye LP1, GoodWe ET/EH/BT/BH, AlphaESS SMILE und SOFAR HYD waren bisher nur Anzeige. Jetzt regelt DVhub sie für Direktvermarktung und Negativpreis-Schutz ab: Deye über den Work Mode (HP3 142, LP1 244 auf Zero Export), GoodWe über die Einspeisebegrenzung 47509/47510, AlphaESS über „Feed into grid percent“ 0x0700, SOFAR über die Rückspeisebegrenzung 0x1023/0x1024. Vor dem Sperren liest DVhub den Wert am Gerät und sichert ihn (übersteht Neustarts), die Freigabe schreibt genau ihn zurück; jeder Write wird zurückgelesen. Akku-Steuerung gab es dabei für diese Geräte noch nicht (für GoodWe, SOFAR und AlphaESS siehe oben). Die Profile bleiben Beta (nur Bleeding Edge) und sind **an keinem echten Gerät getestet**; die Anleitungen beschreiben den Feldtest mit „Abregelung testen“ im Leitstand. Test: `curtailment-profile-rig.js` in den fünf Profil-Tests.
- **Abregelung für sechs weitere Hersteller (Beta).** Huawei SUN2000 (40125), Kostal PLENTICORE (533), Growatt SPH (Holding 3), SolarEdge StorEdge (0xF001, Installateur muss die erweiterte Leistungssteuerung einschalten) und Solis (43052 mit Schalter 43070) haben nur eine Wirkleistungsgrenze in Prozent. Eine Sperre auf 0 % würde auch das Haus von der PV trennen. Deshalb regelt DVhub bei einer Sperre wie bei Fronius: Am Netzpunkt bleiben etwa 50 W Bezug, Haus und Akku sind versorgt. Neu für Geräte ohne Rückfallzeit: DVhub sichert vor dem ersten Write den Wert am Gerät und stellt genau ihn bei Freigabe, nach einem Neustart und beim Not-Halt zurück (Kostal: flüchtiger Sollwert, zurück auf 100 %). Eine Kundengrenze wie 70 % bleibt die Obergrenze. Geschrieben wird nur bei Änderung ab 1 % oder alle 5 Minuten. SolaX G4 sperrt über das Export-Limit 0x42 (Freischaltung mit Werks-Passwort 2014, Rücklesen über 0xB6). E3/DC, FoxESS H1, LG ESS Home und SMA Speedwire bleiben bei „nur Anzeige“; die Gründe stehen in der jeweiligen Anleitung. Alle Profile sind **an keinem echten Gerät getestet**. Test: `zero-feed-in-profile-rig.js`, `curtailment-profile-rig.js`.
- **Abregelung nur am richtigen Gerät, abgelehnte Sperren schonen den Gerätespeicher (Gegenprüfung cb4ae2fc).** Deye HP3/LP1 (Register 0, Gerätetyp), Huawei (Modell-String 30000) und SolarEdge (SunSpec-Hersteller 40004) schreiben erst, wenn die Kennung passt. Ein LP1 hinter dem HP3-Profil bekommt also keinen Write. Lehnt ein Gerät den Sperrwert ab (Rücklesung weicht ab), versucht DVhub es nach drei Absagen nur noch alle 10 Minuten statt alle 15 Sekunden und meldet `dv_lock_refused_hold`. Ein Verbindungsfehler wird weiter in jedem Takt neu versucht. GoodWe schaltet die Begrenzung jetzt zuerst ein (47509) und setzt dann den Wert (47510), wie es das Protokoll verlangt. Der Peak-Shaving-Modus von SOFAR geht mit FC 16 raus, denn SOFAR nimmt kein FC 06 an. Test: `register-identify.test.js` und die Profil-Prüfstände.
- **Historie: Ladestand-Kurven im Jahr zeigen wieder den Tagesverlauf, alle Ansichten in deutscher Zeit.** Die Jahresansicht holte Tageswerte und sortierte sie nach Stunde ein — belegt war nur 0 Uhr, die übrigen 23 Stunden standen auf 0 % (Prod: alle Wochen). Jetzt Stundenmittel je Monat aus der Ablage (vorher 22 s je Öffnen). Woche und Monat ordneten nach UTC-Stunde, die Kurven lagen 1–2 Stunden verschoben; jetzt deutsche Stunde und deutsche Tage. Test: `history-viz-hourly-cache.test.js`.
- **Historie Jahr/Alle: Karten aus einer gemeinsamen Stundenablage.** Bisher las jede Jahreskarte (Energiefluss, Energie-Stapel, Heatmap, Autarkie-Kalender, Akku-Zyklen) das ganze Jahr Viertelstunden selbst (Prod: je 3–11 s, zusammen rund eine Minute Lesen auf der SD-Karte bei jedem Öffnen; die Kartenablage hielt im laufenden Jahr nur 45 s). Jetzt werden je Monat einmal Stundensummen aller Reihen gebildet (gleiche Quellen- und Akku-2-Regel wie Woche/Monat); abgeschlossene Monate liegen in der Ablage und werden nur bei geänderten Daten neu gelesen, frisch gelesen wird nur der laufende Monat — einmal für alle Karten. Ergebnisse unverändert (Prod November: Last und PV auf die Nachkommastelle gleich). Test: `history-viz-hourly-cache.test.js`.
- **Historie Jahr/Alle: Tarif-Streuung und Jahresansicht nutzen dieselbe Monatsablage.** Die Tarif-Streuung rechnete ohne die Solar-Marktwerte, die Zusammenfassung mit — die Prüfwerte passten nie zusammen. Beide rechneten deshalb bei jedem Aufruf alle Monate neu und überschrieben sich die Ablage gegenseitig (Prod: Streuung im Jahr 7 s, die Jahresansicht danach bis 67 s). Jetzt laden Zusammenfassung, Streuung und CSV-Export die Marktwerte gleich und lesen nur noch den laufenden Monat. Test: `history-summary-cache.test.js`.
- **Historie: „geschätzt“ nur noch für echte Lücken, Hinweiszeile verständlich.** Der Hinweis oben zählte jede Viertelstunde als „geschätzt“, in der DVhub die Akku-Leistung aus Entladen − Laden berechnet hatte (VRM-Import liefert sie nicht als eigene Zahl). Die Rechnung ist exakt; auf einer Prod-Anlage waren alle 7 600 „geschätzten“ Viertelstunden von 2026 nur das. Jetzt zählt sie nicht mehr, wenn Laden und Entladen aus derselben Quelle gemessen sind, auch bei schon gespeicherten Daten. „Geschätzt“ heißt nur noch: ein Grundwert fehlte und wurde aus der Energiebilanz aufgefüllt. Der Hinweis spricht von Viertelstunden statt Slots; die Quellenzeile sagt „mit eigenen Messwerten“ und „mit VRM-Daten“ (statt „lokal vorlaeufig“/„durch VRM bestaetigt“; gezählt wird, wofür eine Quelle vorliegt) und erklärt jede Zahl beim Darüberfahren. Test: `history-estimated-exact.test.js`, `history-page.test.js`, `sqlite/history-import.test.js`.
- **Historie: „Verbrauch → davon aus Akku → davon Netzstrom“.** Netzstrom, der über den Akku ins Haus ging (Netz → Akku → Haus), über das ganze Netzstrom-Protokoll summiert (Server, `/api/battery/grid-share?from=&to=`), höchstens so viel wie „davon aus Akku“. Beginnt der Zeitraum vor der Aufzeichnung (ab 02.11.2026), steht „seit …“ dabei. Test: `history-page.test.js`.
- **Historie: Netzbezug aufgeschlüsselt.** Die Karte „Netzbezug“ zeigt jetzt, wohin der bezogene Strom ging: Hauslast (dieselbe Zahl wie „Verbrauch → davon aus Netz“), in den Akku (Netzladen, beide Akkus) und übriger Netzbezug (Eigenverbrauch und Verluste der Geräte sowie der Teil, den die Aufteilung je Viertelstunde PV-Ladezeiten zuschreibt). Zusammen ergeben sie den Netzbezug am Zähler. Test: `history-page.test.js`.
- **Historie Jahr: Abregelung aus der Monatsablage wie die übrigen Kennzahlen.** Bisher rechnete die Jahresansicht die abgeregelte Energie bei jedem Aufruf über alle PV-Viertelstunden des Jahres neu (Prod: ~7 von ~11 s). Abgeschlossene Monate werden jetzt einmal gerechnet und abgelegt; neu gerechnet wird ein Monat nur, wenn sich PV, Preise, Wetterdaten (z. B. nachgereichtes Archiv), Kalibrierung, Anlagengröße oder Ort ändern. Test: `curtailment-month-cache.test.js`.
- **Historie: Karte „Direktvermarktung“ steht direkt unter den 8 Berechnungskarten** (vorher unter Arbeitspreis, Eigenverbrauch und Netzstrom im Akku), damit die Erlös- und Kostenzahlen beisammen sind. Test: `history-page.test.js`.
- **Historie „Netzstrom im Akku“: Tagesprotokoll und Erklärung jetzt in jeder Ansicht eingeklappt, auch am Tag.** Wer es aufklappt, behält es beim Blättern in derselben Ansicht offen. Test: `history-page.test.js`.
- **Abregelung: Gerätekennung für alle neuen Hersteller.** Vor dem ersten Write prüft DVhub jetzt auch bei SolaX, GoodWe, Kostal, Growatt, Solis, SOFAR und AlphaESS, ob das richtige Gerät antwortet. Wo es ein Kennungsregister gibt, muss der Text passen: SolaX 0x0007 enthält „SolaX“, GoodWe 35011 enthält „GW“, Kostal 535 enthält „KOSTAL“. Bei Growatt, Solis, SOFAR und AlphaESS gibt es keins. Dort prüft DVhub wie Plexlog, ob an der erwarteten Stelle eine Netzfrequenz steht (47–53 oder 57–63 Hz). Steht das Gerät still (0 Hz), liest DVhub jede Minute neu und schreibt bis dahin nichts. Passt die Kennung nicht, liest DVhub weiter, schreibt aber nichts (`inverter_not_supported`). Test: `register-identify.test.js` und die Profil-Prüfstände.
- **Abregelung: Sicherung und Gerätekennung fest an ihr Gerät gebunden (Codex 53531634).** Eine Gerätekennung gilt nur für das Profil, unter dem sie gelesen wurde. Wechselt man bei gleicher Adresse von Deye HP3 auf LP1, erkennt DVhub neu, bevor es schreibt. Eine gesicherte Leistungsgrenze trägt jetzt Hersteller, Verbindung und Register. Wechselt eins davon, schreibt DVhub sie nicht an das neue Gerät, sondern verwirft sie und meldet `zero_feedin_saved_discarded`. Steht am Wechselrichter eine Grenze unter 1 % (z. B. 0 %), regelt DVhub nicht und lässt sie stehen (`zero_feedin_customer_limit_below_min`). Vorher hätte der Regler sie angehoben.
- **Deye über Node-RED: fertiger Flow zum Importieren (Beta).** `docs/node-red/dvhub-deye.json` verbindet 3-phasige Deye-Hybrid-Wechselrichter mit dem Profil „Universal (MQTT-Bridge)“: Datei importieren, ein Formular ausfüllen, fertig. Zusatzpakete sind nicht nötig. Steuern ist ab Werk aus. Der Flow steuert nur Niedervolt-Geräte (LP3) mit Fernsteuer-Block (Register 1100–1115) und geprüftem Watchdog, gespeicherte Einstellungen im Deye ändert er nicht. HP3 nur Anzeige, LP1 nicht. Einspeisesperre, Entlade- und Ladedeckel sowie Untergrenze bleiben nach einem Node-RED-Neustart erhalten. Geprüft mit echtem Node-RED (4.1 und 5.0), echtem DVhub, dem MQTT-Broker Mosquitto und einem simulierten Deye, **noch an keinem echten Gerät. Rückmeldungen von LP3-Besitzern sind willkommen.** Anleitung mit MQTT-Broker-Einrichtung und Fehlersuche: `docs/DEYE-NODERED-BRIDGE.md`, Test: `deye-nodered-flow.test.js`.
- **PV-Anlage mit „Meine Anlage“ verknüpfen: Vorbereitung (M34, die Oberfläche folgt).** DVhub kann eine PV-Anlage künftig mit der Größe aus „Meine Anlage“ verknüpfen. Für LUOX und EEBUS zählt dann die aktuelle Größe, eigene Werte dort haben Vorrang. Bei offener Zubau-Frage rechnen anzulegender Wert und §51-Regel mit der bestätigten Größe. Beim ersten Verknüpfen ohne frühere feste Anlage ändern sich Lizenz und Prozent-Deckel nicht. War schon eine feste Anlage eingetragen, zählt dort künftig die ganze verknüpfte Anlage. Fehlt die Größe später, gelten für Lizenz, Deckel, LUOX und EEBUS die zuletzt eingetragenen Werte. Anzeigen und Prognosen erfinden keine. **Rückweg:** Auf älteren Versionen gelten nur die bisherigen PV-Anlagen. Marktprämie und §51-Regel neuer Anlagen fehlen dort bis zum nächsten Update, ein eingeschalteter EOS-Aufschlag daraus auch. Die neuen Angaben bleiben gespeichert. Wurde die alte Liste dort geändert, gilt sie nach dem Update. Beide Stände bleiben gespeichert, DVhub fragt dann nach (Oberfläche folgt). Geprüft ist der Rückweg auf 1.0.9, 1.0.10, 1.0.11 und dc4bc4b1 **nur mit Victron und der Standard-Preisquelle**. Andere Konfigurationen können auf älteren Versionen eigene Grenzen haben. Auf 1.0.9 lassen sich zum Beispiel mit Sungrow keine Einstellungen speichern, das liegt nicht an M34.
- **Handy-App: Prognose des Bezugspreises lesen (Christin 29.11.2026).** Gekoppelte Geräte dürfen jetzt `GET /api/price/outlook` lesen. Damit können die Apps hinter den festen Börsenpreisen auch den voraussichtlichen Bezugspreis zeigen. Die Freigabe gilt nur fürs Lesen und schon mit „Anzeigen“, Schreiben bleibt gesperrt.
- **SunSpec-Wechselrichter: Leistung je MPPT/String (Model 160).** Profile mit SunSpec Model 160 (mitgeliefert: Fronius; dieselbe Deklaration passt für Kostal, SolarEdge, SMA) können jeden PV-String als eigene Reihe `pv_mppt_<n>_w` loggen (`points.mppt`, `derive: m160_mppt`); Akku-Module (`excludeModules`) zählen nie als String. Die Reihen werden wie `pv_total_w` zu 15-min-kWh verdichtet, `GET /api/pv-strings/mppt` zeigt Abdeckung, Tageserträge und die Live-Leistung je String, `GET /api/pv-strings/mppt-export.csv?n=<n>` liefert den pvnode-Export (Bearer). Spannung/Strom/Zählerstand je String nur mit `logExtras: true`. Nebenbei liest die M160-Akku-Ableitung den DCW-Wert am richtigen Offset (Modul + 11 statt + 3). Am Gerät noch nicht gegengeprüft.
- **EOS-Status: DVhub-EOS-Bauidentität.** `/api/eos/status` zeigt jetzt die DVhub-EOS-Bauidentität (`dvhubEos`: Build-Tag + Rust-Kern aus eos-version.env). Der rohe `version`-String von EOS ist nur Upstreams Paketnummer (z. B. 0.3.0.dev…) und hinkt den Tags hinterher — die Anzeige nennt jetzt den tatsächlichen Stand.
- **Wechselrichter-Wirkungsgrad: zweite AC-PV-Position und veraltete Proben.** Der Tagesjob des Wechselrichter-Wirkungsgrads (`services/inverter-efficiency/daily.js`, auch Grundlage der Kurve für EOS) zog nur die AC-PV der ersten Position ab (`pv_ac_l1..l3_w`); eine zweite Position (`victron.acPvSource2`) hat keine eigenen Reihen und zählte als Wechselrichter-Leistung. Jetzt gilt AC-PV = PV gesamt − DC-PV. Proben aus einem fehlgeschlagenen Lesezyklus (`meta.stale`) und der Abstand danach zählen nicht mehr. Bereits berechnete Tage bleiben, neu gerechnet werden heute und gestern.
- **Historie: AC-PV in der Übersicht (`pvAcKwh`).** Die Historie liest die AC-gekoppelte PV aus der Reihe `pv_ac_w`, die bisher nur der VRM-Import schrieb — bei eigenen Messwerten stand dort 0 (Prod, November 2026: 0 statt 368 kWh). Die Live-Telemetrie schreibt `pv_ac_w` jetzt mit (beide AC-PV-Positionen, nur wo AC-PV-Punkte Werte liefern). Ein Hintergrundjob (`services/history-backfill/pv-ac.js`) trägt die eigenen Viertelstunden davor aus den Rohwerten nach (PV gesamt − DC-PV, gleiche Rechnung wie der Live-Pfad), ab den ersten eigenen Rohwerten, nur abgeschlossene Tage, je Lauf ein Tag mit Pause, idempotent. Die Quellwahl gegen VRM folgt der von PV gesamt im selben Slot.
- **Historie: eigene Werte auch im Altbestand, wo sie vollständig sind (T14, Christin 24.11.2026).** Viertelstunden aus der Zeit vor 1.0.10 trugen keine Abdeckung; für sie galt „VRM vor lokal“, auch wenn die eigenen Rohwerte lückenlos vorliegen. Im November 2026 kamen so bis zum 05.11. 14:00 die Akku-Mengen aus dem VRM-Import, die AC-seitig gemessen sind — der „Akku-Wirkungsgrad (DC)“ mischte DC und AC (93,4 % statt 97,6 %). Ein neuer Hintergrundjob (`services/history-backfill/coverage.js`) rechnet die Abdeckung dieser Zeilen aus den Rohwerten nach, genau wie der Live-Pfad sie beim Schreiben zählt (veraltete Proben 0 s, je Probe höchstens 90 s). Wo die Rohwerte den Slot ganz abdecken, gilt danach der eigene Wert; wo sie fehlen oder gelöscht sind, bleibt VRM vorn (Regel B vom 05.11. bleibt). Weil der Altbestand weder veraltete Proben kennzeichnete noch Probenabstände genau speicherte, zählt die Abdeckung aus den Zeitstempeln, und der eigene Wert gilt nur, wenn Netzbezug, Einspeisung und PV des Slots zum VRM-Import passen (Abweichung höchstens 0,02 kWh bzw. 5 %); sonst bleibt VRM. Je Lauf ein Tag (ein UPDATE, auf der Radxa A7S rund 12 s), alle 5 Minuten ab 6 Minuten nach dem Start, wiederaufnehmbar und idempotent; danach nur ein Kontroll-Scan am Tag. Die vorberechnete Jahres-Historie rechnet betroffene Monate von selbst neu.
- **Historie: Akku-Wirkungsgrad (DC) und Systemwirkungsgrad (AC) mit Verlusten in kWh und €.** Die Karte „Eigenverbrauch bewertet“ nennt den bisherigen Wert jetzt „Akku-Wirkungsgrad (DC)“ (DC am Akku rein → raus, entladen ÷ (geladen − Ladestand-Änderung); Rechnung im Tooltip). Neu darunter der Speicherweg mit Wandlung: Systemwirkungsgrad (AC) = Laden mit Wandlung × Akku (DC) × Entladen mit Wandlung, also nutzbare AC-Energie aus dem Akku ÷ eingesetzte Energie fürs Laden. Eingesetzt zählt beim Laden aus Netz oder AC-PV der AC-Eingang des Wechselrichters, bei DC-PV über den MPPT die DC-Energie, die ohne Wandlung in den Akku geht. Dazu die Verluste des Zeitraums: Akku (DC), Wandler beim Laden, Wandler beim Entladen und gesamt, in kWh und € mit den Preisen der Karte (Laden-Verlust zum Ø Preis der Netzladung, ohne Netzladung zur Ø Börse des PV-Stroms; Akku- und Entlade-Verlust zum Einstandspreis je geladener kWh) sowie der Wandlerverlust insgesamt mit Leerlauf und PV-Wandlung. Gemessen wird aus den Rohwerten: ein neuer Tagesjob (`services/inverter-efficiency/storage.js`, Tabelle `storage_efficiency_daily`, Migration 025) summiert je Tag Laden, Entladen, AC-Ein- und -Ausgang des Wechselrichters (AC = Last + Einspeisung − Bezug − AC-PV, Akku neben DC-PV anteilig) und den Ladestand, nur lesend, im Takt des Wechselrichter-Wirkungsgrads, und holt ältere Tage aus vorhandenen Rohwerten nach. Laden/Entladen zählen ab 100 W, damit der Leerlauf bei ruhendem Akku nicht als Speicherverlust zählt. Messbar bei Victron (am Prod-System geprüft), Sungrow (ein Wechselrichter) und Deye (beide noch nicht am Gerät gegengeprüft, die Karte sagt das). Nicht messbar und mit Grund angezeigt statt geraten: Fronius (PV-Leistung ist der AC-Ausgang), MQTT-Bridge und DVhub-MQTT (Bedeutung der Werte hängt an der Quelle), Profile mit abgeleiteter Hauslast, Sungrow mit zweitem Wechselrichter und Anlagen mit Akku einer zweiten GX-Anlage. `kpis.tariff.selfUse.battery.system` in `/api/history/summary`. Wo der Speicherweg gemessen ist, bewertet die Karte den Akku jetzt mit Wandlung (T13, Christin 24.11.2026): Entladung × η Entladen, Netzladung ÷ η Lader (beides aus dem Tagesjob), Hausverbrauch gemessen statt Flusssumme. Bisher zählten die Flüsse die DC-Leistung am Akku wie AC: der Entladeverlust galt als ans Haus geliefert, der Ladeverlust als Hausverbrauch aus dem Netz; Akku-Ergebnis und Vorteil waren zu hoch, der effektive Preis zu niedrig. Die Karte nennt die angewandten Wirkungsgrade und zum Vergleich die Werte ohne Wandlung (`selfUse.valuation`, `selfUse.flowsValuation`, `battery.acBasis`). Die gespeicherten Flüsse bleiben unverändert; ohne gemessenen Speicherweg rechnet die Karte wie bisher. Die vorberechnete Jahres-Historie wird einmal neu gerechnet (Ablage-Version 14).
- **Platz-Wache: eine fast volle Platte läuft nicht mehr voll (E2E „kleine Platte“ S4, 24.11.).** Auf einer 4-GB-Platte mit 45 Tagen Rohdaten und 93 MB frei lief die Platte bisher ganz voll: Die Wache durfte nur bis zum Stand der Datenstufen löschen, deren Rückfüllung war noch nicht fertig, sie schrieb selbst den letzten Platz voll, und das Komprimieren lief vor dem Löschen. Jetzt gilt bei „kritisch“ (und bei „wenig“, wenn nicht einmal Platz für zwei Blöcke ist) zuerst ein Notfall-Pfad: Den ältesten Block bzw. Tag verdichtet DVhub sofort zu 1-min- und 15-min-Werten und löscht dann seine Rohwerte, so lange, bis die Platte wieder Luft hat (die letzten 30 Tage bleiben). Erst danach wird komprimiert, Block für Block und nur mit Platz für den größten Block; ein schon vom Kompressions-Job komprimierter Block ist kein Fehler mehr. Die Rückfüllung der Datenstufen ruht bei kritisch voller Platte, auch bevor die Wache das erste Mal gemessen hat. Ist die Platte so voll, dass nicht einmal das Verdichten geht, löscht DVhub die Rohwerte des ältesten Tages nur, wenn dafür 15-min-Werte da sind, und meldet das laut (`storage_raw_without_1m_error`, auch ans Installateur-Portal). Preise und importierte Altdaten bleiben; bei fast voller Platte rettet DVhub sie im Speicher statt in einer Temp-Tabelle.
- **Ohne TimescaleDB kommt gelöschter Platz wieder in Gebrauch (E2E „kleine Platte“, 24.11.).** Auf reinem PostgreSQL löscht die Platz-Wache alte Rohwerte in Portionen; der Platz blieb danach aber belegt, und die Datenbank wuchs weiter (957 → 1038 MB). Jetzt folgt auf jedes portionsweise Löschen ein `VACUUM (ANALYZE)` der Tabelle (Rohwerte und 1-min-Stufe), neue Messwerte nutzen den Platz wieder. An die Festplatte zurück gibt ihn nur `VACUUM FULL`; das sperrt die Tabelle und braucht Platz für eine Kopie, darum läuft es nie automatisch — der Hinweis der Wache sagt das und verweist auf den Support.
- **Speicherprofil und Datenstufen arbeiten zusammen (Christin 24.11.).** 5-s-Rohwerte entfernt DVhub jetzt nur noch dort, wo die 1-min- und die 15-min-Werte für alle Reihen vollständig stehen (`aggregatedUntil` der Datenstufen), auch im Notfall bei „kritisch“; ohne Stand wird nichts gelöscht. Bisher galt dafür der letzte Slot der Energie-Tabelle `energy_slots_15m`. Die 1-min-Werte bleiben je Profil: groß und mittel für immer, klein 365 Tage, winzig 180 Tage; die 15-min-Werte immer für immer. Kann die Datenbank dauerhaft nicht komprimieren (keine TimescaleDB, Apache-Edition, Messwert-Tabelle keine Hypertable), gilt mindestens das Profil „winzig“ (Rohwerte 30 Tage, 1-min-Werte 90 Tage), solange das so ist; das gespeicherte Profil bleibt. Eine nur ausgeschaltete Kompression schaltet DVhub selbst ein (die Platz-Wache versucht es höchstens stündlich erneut, etwa nach einer Sperre beim Start); nach jedem Profilwechsel prüft die Wache die Kompression neu, bevor sie etwas löscht. Datenstufen: Ladezähler und Ja/Nein-Zustände ohne Einheit (TeslaMate) zählen als letzter Wert, eine gescheiterte Einrichtung der Stufen-Tabellen wird stündlich wiederholt, und der Endwert für die Akku-Korrektur der Historie kommt aus den Stufen, wenn sie spätere Werte haben als ein nachgeschriebener Rohwert. Die Karte „Speicher“ nennt die Aufbewahrung aller drei Stufen und die Größe der 1-min- und 15-min-Tabellen.
- **Platz-Grenzen außerhalb der Datenbank (Speicher-Konzept Schritt 6).** Docker: `compose.yml` begrenzt die Protokolle jedes Containers auf 3 × 10 MB (ohne `daemon.json` wuchsen sie auf fremden Hosts unbegrenzt; einstellbar über `DOCKER_LOG_MAX_SIZE`/`DOCKER_LOG_MAX_FILE`). `docker/install.sh` entfernt nach einem erfolgreichen Update die alten Images der Suite, sobald sie keinen Namen mehr haben; benannte Tags und laufende Images bleiben, abschaltbar mit `DVHUB_KEEP_OLD_IMAGES=1` oder einer Datei `.keep-old-images`. Nativ: neues `storage-limits.sh` (bei jedem Start und Update) begrenzt journald bei Profil „klein“ auf 200 MB und bei „winzig“ auf 100 MB, in einer eigenen Datei `/etc/systemd/journald.conf.d/90-dvhub-speicherprofil.conf` mit Kennzeile; bei größeren Profilen entfernt es nur diese eigene Datei, eine gleichnamige Datei ohne Kennzeile bleibt unangetastet. Geplante DB-Backups prüfen vorher, ob der Dump auf die Zielplatte passt (Datenbankgröße + 256 MB; ohne Messung kurz nach dem Start misst DVhub zuerst bzw. verschiebt das Backup), und halten auf der Platte der Datenbank höchstens so viele Dumps wie das Profil erlaubt (groß 14, mittel 7, klein 3; bei „winzig“ dort kein volles Backup, nur Umfang „15-min“ oder ein Netzziel). Kunden mit Docker bekommen die neue `compose.yml` mit dem nächsten Lauf des Installers.
- **Einstellungen → System: neue Karte „Speicher“ (Speicher-Konzept Schritt 4).** Sie zeigt die Stufe mit Reichweite („voll in etwa X Tagen“, Wachstum pro Tag), alle betroffenen Platten (Datenbank, DVhub-Ordner, System, Protokolle) mit Größe, freiem Platz und Stufe, das Speicherprofil mit Grund und seinen Werten, die Kompression (an/aus mit Grund) und die Aufteilung der Datenbank (Messwerte roh/komprimiert, 15-min-Werte, Protokolle, Optimierer-Läufe). Passt ein anderes Profil zur Plattengröße, steht dort „Vorschlag übernehmen“ (`POST /api/storage/profile` mit `choice` = `auto` oder ein Profilname; auch im getrennten Betrieb mit Runtime-Worker). Ist „Vollständig“ eingestellt, nennt sie die Mehrkosten und die Reichweite; im Docker-Betrieb steht ein Hinweis auf alte Images (`docker system df`, `docker image prune`). Ab „wenig“ meldet DVhub einen Stufenwechsel nach oben einmal per Push (Benachrichtigungen) und ans Installateur-Portal (`storage_space_error` über den Fehlerweg).
- **Speicherprofil nach Plattengröße (Speicher-Konzept Schritt 3).** Aus der Größe der Datenbank-Platte wählt DVhub ein Profil: **groß** (ab 64 GB), **mittel** (ab 24 GB), **klein** (ab 8 GB), **winzig** (darunter; Herstellerangaben, eine „64-GB“-Karte zählt als groß). Komprimiert wird auf allen Profilen; kleinere Profile komprimieren früher und öfter (groß: Tagesblöcke, nach 2 Tagen wie bisher; mittel: nach 1 Tag, Lauf alle 6 h; klein: 12-h-Blöcke, nach 12 h, alle 2 h; winzig: 6-h-Blöcke, nach 6 h, stündlich), halten weniger Schreibpuffer vor (`max_wal_size` 512/256/128 MB; groß unverändert) und bewahren 5-s-Rohwerte kürzer auf (klein 365 Tage, winzig 30 Tage; groß und mittel für immer). Rohwerte gehen dabei nur, wo es die verdichteten Werte dafür gibt; Preise und importierte Altdaten bleiben. Eine **Neuinstallation** bekommt das Profil automatisch. Eine **bestehende Box** bleibt beim bisherigen Verhalten („groß“); das passende Profil steht als Vorschlag bereit und gilt erst nach einem Klick. Wird der Platz **wenig** oder **kritisch**, stellt DVhub selbst eine Stufe härter, solange das anhält. Automatisch wird das Profil nur härter, weicher nur per Klick. Die Stufe richtet sich jetzt nach der Reichweite: **knapp** unter 180 Tagen, **wenig** unter 60, **kritisch** unter 14 Tagen oder unter der Reserve. Ohne zwei Tage Wachstum gelten feste Schwellen aus Prozent und MB (z. B. 12-GB-Platte 2,4 GB / 1,2 GB / 614 MB, 117-GB-Platte 10 / 5 / 2 GB statt 23 / 12 / 6 GB). Eine Stufe fällt erst zurück, wenn ihre Schwelle um 25 % überschritten ist. Notfall-Löschen der Rohwerte (365 → 180 → 90 → 30 Tage) gibt es nur noch bei „kritisch“. Bei „wenig“ und „kritisch“ ruht die Datenvorhaltung „Vollständig“, es gilt Standard, bis wieder genug Platz ist; die Einstellung selbst bleibt. Gespeichert wird das Profil in `storage-profile.json` im Datenverzeichnis. Nativ liest `pg-write-tuning.sh` daraus nur den Profilnamen (Schreibpuffer ab dem nächsten Update oder Neustart), im Container stellt DVhub ihn selbst ein.
- **Platz-Wache misst die richtige Platte (Speicher-Konzept Schritt 2).** Bisher maß sie nur das DVhub-Datenverzeichnis. Liegt die Datenbank auf einer eigenen Partition, sah sie die falsche Platte. Jetzt misst sie je Rolle: die Platte der Datenbank (nativ über `SHOW data_directory`, im Docker-Betrieb über das neu lesend eingehängte Volume `dvhub-db` unter `/run/dvhub-dbvol`, ohne diesen Mount die Platte der Docker-Wurzel), das DVhub-Datenverzeichnis, `/` und nativ `/var/log`. Dieselbe Platte zählt einmal. Maßnahmen richten sich nach der Datenbank-Platte; wird eine andere Platte knapp, erscheint ein eigener Hinweis („DVhub kann dort selbst nichts freigeben“). Einmal am Tag hält DVhub den belegten Platz in `storage-samples.json` im Datenverzeichnis fest und rechnet daraus das Wachstum in MB/Tag und die Reichweite in Tagen (freier Platz abzüglich Reserve für Update, WAL und einen Tag Rohwerte). Der Hinweis nennt „voll in etwa X Tagen“. `GET /api/storage/status` liefert `mounts`, `growthMbPerDay`, `daysLeft` und `reserveMb`. `docker/compose.yml` hängt dafür `dvhub-db` lesend in den DVhub-Container (Kunden bekommen das mit dem nächsten Lauf von `docker/install.sh`); DVhub kann die Datenbankdateien darin nicht lesen, nur den freien Platz.
- **Datenstufen: 1-Minuten- und 15-Minuten-Werte für jede aufgenommene Messreihe (Speicher-Überwachung, Schritt 5).** Bisher gab es 15-Minuten-Werte nur für die Energie-Reihen (`energy_slots_15m`); 26 von 43 Reihen – etwa die Netzphasen, der Netz-Sollwert, die AC-PV-Phasen, alle TeslaMate- und MQTT-Kachel-Reihen – lagen nur als 5-s-Rohwerte vor und wären beim Löschen alter Rohwerte ganz weg gewesen. Jetzt verdichtet DVhub alle 5 Minuten jede Reihe feiner als 15 Minuten (auch neue Reihen, ohne Liste) in die neuen Tabellen `timeseries_samples_1m` und `timeseries_samples_15m` (Migration 027), bis 30 Minuten vor jetzt. Je Minute bzw. Viertelstunde stehen Anzahl, abgedeckte Zeit, Summe, zeitgewichteter Mittelwert, Minimum, Maximum, erster und letzter Wert sowie der letzte Text. Beim Lesen gilt für Energie-Einheiten (Wh, kWh) und Zustände der letzte Wert, sonst der Mittelwert. Vorhandene Rohwerte füllt DVhub in Portionen von einer Stunde nach, je Lauf höchstens 60 Sekunden; nach einem Neustart geht es am gespeicherten Zeiger weiter, ohne Lücken und ohne doppelte Werte. Später geschriebene Rohwerte (z. B. aus dem Puffer nach einem Datenbank-Ausfall) werden nachverdichtet. Mit TimescaleDB sind beide Tabellen Hypertables und unter Community immer komprimiert; unter Apache und ohne TimescaleDB laufen sie als normale Tabellen. Fehlen in einem Zeitabschnitt die Rohwerte, liefern `/api/telemetry/series` (auch der Explorer-Strom), der Ladestand-Verlauf der Historie und die Randwerte der Akku-Verlustrechnung die 1-Minuten- bzw. 15-Minuten-Werte; solche Zeilen tragen `tier: "1m"` bzw. `"15m"`. Wo Rohwerte da sind, bleiben die Antworten unverändert, ebenso `energy_slots_15m`, Erlösrechnung, Preise und Exporte. Gemessen mit nachgebildeter Last wie auf Prod (56 Reihen): 1-Minuten-Werte ~1,4 MB, 15-Minuten-Werte ~0,2 MB je Tag komprimiert (ohne Kompression ~17,7 bzw. ~1,35 MB je Tag). Für die Aufbewahrung der Rohwerte meldet `aggregatedUntil()`, bis wann beide Stufen vollständig sind; gelöscht wird hier noch nichts. Nebenbei läuft der Ladestand-Verlauf der Historie (`queryBucketedSeries`) jetzt auch ohne TimescaleDB, weil er statt `time_bucket` das gleichwertige `date_bin` nutzt.
- **Peak Shaving (Beta): eingebaute Peak-Shaving-Funktion in jedem passenden Herstellerprofil (ungetestet).** Die Profile Deye LP3-LV und HP3 (Reg. 191, 1 W bzw. 10 W), GoodWe ET (47542–47543 Grenze, 47544 Reserve-SoC), Growatt SPH (3307 Import-Limit, 3310 Reserve-SoC; laut Quelle MOD/MIN, am SPH ungeprüft), Solis (43110 Bit 2048), Sofar (0x1110 = 4) und SolaX G4 (0x1F = 4) tragen den neuen Block `peakShavingBuiltin` mit Quelle und Kennzeichnung „ungetestet“ — bei den Nur-Lese-Profilen sind das die einzigen Schreibpunkte. Neuer Schalter „Eingebaute Peak-Shaving-Funktion nutzen (ungetestet)“ (`peakShaving.builtin.enabled`, ab Werk aus) für Profile ohne eigenen Akku-Hebel: DVhub liest und sichert die Ist-Werte, stellt dann die Bezugsgrenze (Grenze minus Abstand) bzw. die Betriebsart „Peak Shaving“ ein — nur über das Schreibtor (eigenes Gerät `ps-builtin`), nur bei aktivem Peak Shaving, nie andere Register — und schreibt die gesicherten Werte zurück, wenn Peak Shaving oder der Schalter aus ist (auch nach einem Neustart). Ohne lesbaren Ist-Wert kein Write. Reserve-SoC (`peakShaving.builtin.reserveSocPct`) nur mit eingetragenem Wert und nie zurück. Flash/EEPROM: nur bei Abweichung, höchstens alle 15 min, Grenze erst ab 500 W Unterschied. Not-Halt: dieser Pfad schreibt nichts. Die Leitstand-Kachel zeigt „ungetestet“. Deye LP1 bleibt ohne Block (keine belegte Adresse).
- **Peak Shaving (Beta) für Sungrow, MQTT-Bridge und DVhub-MQTT.** Bisher regelte Peak Shaving nur Victron. Jetzt zählt, was das Profil steuern kann (wie beim Netzanschluss): Profile mit schreibbarem Netz-Sollwert oder Entladegrenze fordern beim Netzanschluss-Wächter Akku-Hilfe an (Quelle „Peak Shaving“, höchster Netzbezug = Regelziel, im Budget-Modus die erlaubte Restleistung der Viertelstunde; je Zählerabfrage erneuert, läuft nach 30 s ab). Der Wächter senkt damit die Decke für positive Netz-Sollwerte bzw. hebt die Entladegrenze an — derselbe Weg wie bei §14a und der EOS-Schwelle, mit dessen Ladestand-, Frische- und Not-Halt-Regeln. Victron bleibt unverändert im Steuerpfad. Der Status nennt den Hebel (`peakShaving.lever`, `leverText`, `assist`).
- **Peak Shaving (Beta): Leistungsentgelt in €.** Neu unter Einstellungen → Peak Shaving: Abrechnung des Leistungspreises (Jahres- oder Monatsleistungspreis, `peakShaving.tariff.model`), Leistungs- und Arbeitspreis je Stufe unter/ab 2.500 h Benutzungsdauer und beim Monatsleistungspreis dessen Leistungs- und Arbeitspreis (netto aus dem Preisblatt; leer = unbekannt, DVhub rät keine Preise). Gerechnet wird nach StromNEV § 17: Leistungspreis × Jahresspitze (höchster 15-min-Mittelwert) + Arbeitspreis × Arbeit, Stufe nach Benutzungsdauer = Arbeit ÷ Spitze (im laufenden Jahr aufs Jahr hochgerechnet), effektives Netzentgelt = Arbeitspreis + Leistungspreis ÷ Benutzungsdauer. „Vermieden“ vergleicht mit der Spitze ohne Akku-Beitrag (je Viertelstunde Bezug + Akku-Entladung) bei gleicher Arbeit, samt Stufenwechsel — eine Obergrenze, denn entladen hätte der Akku auch ohne Peak Shaving. Die Leitstand-Kachel zeigt Leistungsentgelt, Benutzungsdauer, effektives Netzentgelt und vermiedene €, die Historie in Monat und Jahr die neue Karte „Leistungsentgelt (RLM)“ (Route `GET /api/history/peak-billing?view=month|year&date=`, Pro wie die Zusammenfassung). Datenquelle: `energy_slots_15m` (Netzbezug und Akku-Entladung je Viertelstunde, je Slot die größere Quelle). Nachgerechnet mit Netz Leipzig 2026 und dem NEW-Netz-Beispiel.
- **Peak Shaving (Beta): Schalter „Grenze an erreichte Jahresspitze anpassen“** (`peakShaving.adaptToReachedPeak`, ab Werk aus). Liegt die in diesem Jahr schon erreichte Viertelstunden-Spitze (bei Monatsleistungspreis die des Monats) über der eingestellten Grenze, richtet sich der Leistungspreis ohnehin nach ihr; mit Schalter regelt DVhub dann auf diese Spitze (auf 100 W abgerundet) minus Abstand statt auf die Grenze und spart Akku-Einsatz, mit dem neuen Jahr bzw. Monat gilt wieder die Grenze. EOS bekommt die angepasste Grenze (Neuabgleich bei Änderung, höchstens jede Minute). Die Leitstand-Kachel weist gut sichtbar auf den Schalter hin, sobald die Spitze über der Grenze liegt und er aus ist, und zeigt die angepasste Grenze, wenn er wirkt; `/api/status` liefert `peakShaving.adapt`.
- **Peak Shaving (Beta): EOS plant mit der kleineren Bezugsgrenze.** Ist Peak Shaving aktiv, bekommt EOS (`devices.inverters.<id>.max_grid_import_power_w`) die kleinere Grenze aus Netzanschluss und Peak Shaving (jeweils Grenze minus Abstand) statt nur der Netzanschluss-Grenze; ein EOS ohne diesen Schlüssel (Vanilla v0.4.0rc3) bekommt den Behelf über die AC-Ladeleistung ebenso mit der kleineren Grenze. Ohne Peak Shaving unverändert. Das EOS-Schwellen-Peak-Shaving fordert keine zweite Akku-Hilfe an, wenn Peak Shaving die Schwelle schon abdeckt (`coveredBy: 'peak-shaving'`) — sonst hebelte es das Viertelstunden-Budget aus.
- **Peak Shaving (Beta): Abrechnung nach 15-min-Mittelwert.** Der Leistungspreis bei RLM richtet sich nach dem höchsten Viertelstunden-Mittelwert, nicht nach einem Augenblickswert. Neu unter Einstellungen → Peak Shaving: „Abrechnung nach 15-min-Mittelwert“ (`peakShaving.billing15min`, Standard an). DVhub zählt je Viertelstunde (:00/:15/:30/:45 Ortszeit) die bezogene Energie aus den Zählerwerten mit (gemessene Abstände mit monotoner Uhr; Lücken zählen als Bezug mindestens an der Grenze), rechnet bis zum Ende der Viertelstunde hoch und greift erst ein, wenn der Mittelwert die Grenze minus Abstand reißen würde — dann mit genau der Leistung, die bis zum Ende fehlt. Kurze Spitzen nach ruhiger Zeit lösen so keinen Eingriff mehr aus, der Akku wird seltener gebraucht. Harte Absicherung: Kann der Akku nicht sicher liefern — Ladestand unbekannt oder weniger als 5 Prozentpunkte über dem Boden, Entladeleistung ausgeschöpft oder nicht eingetragen, Energie im Akku reicht nicht (mit eingetragener Kapazität), Messlücken über 60 s, Uhrsprung, Start mitten in der Viertelstunde, letzte Minute, Budget verbraucht —, gilt sofort der Deckel auf den Augenblickswert wie bisher. Das Budget lässt den Bezug nie weiter über Grenze minus Abstand, als der Akku zusätzlich entladen kann, damit dieser Rückfall immer machbar ist. Die Leitstand-Kachel zeigt die Viertelstunde (bezogen/Budget, Restzeit, erlaubte Leistung oder den Grund für den Augenblickswert), `/api/status` liefert `peakShaving.budget`. Aus = Verhalten wie bis 1.0.10.
- **Historie: §14a Modul 3 im Festpreis-Vergleich.** Wo in einem Zeitraum §14a Modul 3 aktiv war (Zeitraum bzw. Standard-Tarif mit „§14a Modul 3 aktiv“, nie vor „gilt ab“), rechnet der Festpreis-Vergleich die Zeitfenster immer mit: Festpreis plus Netzentgelt-Abweichung des Fensters (Fensterpreis − Netzentgelt × (1 + MwSt)), mit denselben Mengen. Zusätzlich steht da, was dynamisch und mit Festpreis ohne §14a angefallen wäre, und was §14a gespart hat (`kpis.tariff.p14a`, `kpis.tariff.fixedCompare.withoutP14a`, `ctKwhWithP14a`; auch je Zeile). „Ohne §14a“ steht auf derselben Basis wie der Vergleich darüber (mit Grundgebühr, wenn sie bekannt ist). Bekannt ist die Abweichung nur, wo DVhub das Netzentgelt selbst einrechnet (dynamischer Tarif, Anbieterpreis „nur Energiepreis“); beim Anbieter-Endpreis steckt Modul 3 schon im Preis, dort wird sie als unbekannt gezählt und nicht geraten – außer DVhub rechnet den fehlenden Anbieterpreis selbst nach der dynamischen Formel. Leere MwSt zählt wie im Preisrechner als 0 %. Die vorberechnete Jahres-Historie wird dafür einmal neu gerechnet (Ablage-Version 12).
- **Historie: dynamischer Tarif auf der Seite.** Die Karte „Arbeitspreis“ zeigt zusätzlich Ø Börse (mengengewichtet), Ø Aufschlag, Netz fürs Haus und in den Akku, Grundgebühr, Energiekosten mit Grundgebühr, den Festpreis-Vergleich mit Grundgebühr (mit Hinweis, dass man mit Festpreis zu anderen Zeiten verbraucht hätte), ab wann der dynamische Tarif zählt und woher das Datum stammt, sowie die Formel aus den Daten je Tarif und §14a-Fenster: fester Anteil, Faktor, Prozentaufschlag brutto und ohne MwSt, R², Aufschlag bei niedriger und hoher Börse, negative Börse getrennt. Geschätzte Anbieter-Endpreise zählen mit; ihr Anteil steht dabei, und ein Schalter „geschätzte Anbieterpreise mitzählen“ rechnet Ø, Vergleich, Formel und Monatstabelle ohne sie (die Wahl merkt sich der Browser). In Jahr und Alle zeigt „Monate im Vergleich“ je Monat Menge, Kosten (Arbeitspreis + Grundgebühr) oder Ø-Preis mit Ø Börse und Vergleichs-Festpreis als Linien; Monate im Festtarif sind grau. Woche bis Alle haben ein Streudiagramm „Endpreis gegen Börse“ mit Formel-Linie und der Linie „ohne Aufschlag“ (Woche/Monat jede Viertelstunde, Jahr/Alle Ø je 1 ct Börse mit Spanne). Neue Karte „Eigenverbrauch bewertet“ (Woche bis Alle) zusätzlich zum Schalter „Marktwert“: effektiver Strompreis je kWh Hausverbrauch mit und ohne entgangene Einspeisung, PV direkt, Akku-Ergebnis mit Einstands- und Nutzwert und Wirkungsgrad, Marktprämie getrennt. Die Bezugspreis-Linie im Leitstand bleibt unverändert.
- **Einstellungen → Strompreise: „Standard-Tarif gilt ab“, fester Bruttopreis davor, Grundgebühr je Tarif und Zeitraum, Vergleichs-Grundgebühr.**
- **Historie: Auswertung des dynamischen Tarifs (Server und API).** `/api/history/summary` liefert in Woche, Monat, Jahr und Alle unter `kpis.tariff` (je Zeile unter `rows[].tariff`): Ø-Bezugspreis mengengewichtet und je Viertelstunde, getrennt fürs Haus und für den Akku, Ø Börse mengengewichtet und Ø Aufschlag; die Formel Endpreis ≈ a + b × Börse aus den Daten (kleinste Quadrate) je Tarif bzw. Zeitraum und je §14a-Modul-3-Fenster, nur über Börse ≥ 0, mit Faktor, Prozentaufschlag brutto und netto, R², Spanne der Aufschläge und Aufschlag bei Börse P10/P90; negative Börsenpreise als eigene Gruppe. Dazu die Grundgebühr tageweise (Monatskosten mit Grundgebühr, Ø-Arbeitspreis ohne), den Festpreis-Vergleich mit denselben Mengen auch mit Grundgebühr und „Eigenverbrauch bewertet“ (`kpis.tariff.selfUse`): PV direkt, Akku-Ergebnis mit Lade-/Entladeverlusten und Ladestand-Ausgleich, Einstands- und Nutzwert je kWh, Wirkungsgrad, effektiver Preis je kWh Hausverbrauch mit und ohne entgangene Einspeisung. Bezug wird zum Endpreis des Slots bewertet, Einspeisung zur Börse; die Marktprämie bleibt wie bisher getrennt. Geschätzte Anbieter-Endpreise (Anbieterpreis fehlte) zählen mit, ihr Anteil steht dabei; mit `?estimated=exclude` rechnet DVhub Ø, Vergleich und Formel ohne sie. Jahr und Alle liefern `tariffMonthRows` für den Monatsvergleich. Neue Route `GET /api/history/tariff-scatter?view=week|month|year|all&date=` mit 1-ct-Klassen (Anzahl, kWh, Ø/Min/Max Endpreis) und in Woche/Monat bis zu 3000 Punkten; Pro wie die Zusammenfassung, auch für die Handy-App lesbar. Ohne „gilt ab“ leitet die Historie den Beginn ab (erster Anbieterpreis bzw. Tag nach dem letzten Festpreis-Zeitraum) und nennt die Quelle. Die vorberechnete Jahres-Historie wird einmal neu gerechnet (Ablage-Version 9).
- **Strompreise: „Standard-Tarif gilt ab“ und Grundgebühren.** Ein dynamischer Tarif oder Anbieterpreis im Standard-Tarif zählt erst ab dem eingestellten Tag (`userEnergyPricing.validFrom`, Einstellungen → Strompreise). Davor rechnet DVhub an Tagen ohne eigenen Zeitraum mit dem festen Bruttopreis des Standard-Tarifs, nie rückwirkend mit dem dynamischen Tarif; §14a-Modul-3-Fenster gelten davor nicht. Bei festem Standard-Tarif ändert sich nichts. Neu sind auch die Grundgebühr je Monat für den Standard-Tarif (`baseFeeEurMonth`), je Zeitraum (`periods[].baseFeeEurMonth`, wird nicht vom Standard-Tarif geerbt) und für den Vergleichs-Festpreis (`comparisonFixedBaseFeeEurMonth`; leer = Grundgebühr des Festpreis-Zeitraums, aus dem der Vergleichspreis stammt). Leer heißt unbekannt.
- **Historie: Ø Arbeitspreis und Vergleich mit einem Festpreis.** Neue Karte „Arbeitspreis“ in Woche, Monat, Jahr und
  Alle: Ø Arbeitspreis des Zeitraums (Bezugskosten ÷ Netzbezug, brutto, nur Arbeitspreis ohne Grundgebühr), beim
  dynamischen Tarif zusätzlich der Ø je Viertelstunde — der Abstand zeigt, was die Lastverschiebung gebracht hat — und
  „Mit Festpreis X ct hätte der Netzbezug Y € gekostet → Z € gespart / mehr bezahlt“. Gerechnet wird je Viertelstunde
  und nur dort, wo ein dynamischer oder Anbieter-Tarif galt; Monate mit Tarifwechsel stimmen so, Monate ganz im
  Festtarif zeigen „Festtarif“. Viertelstunden ohne Börsenpreis zählen nicht mit 0 ct. Die Jahresansicht hat eine
  Monatstabelle mit Jahreszeile. Der Vergleichspreis steht in Einstellungen → Strompreise („Vergleichs-Festpreis“);
  leer = automatisch der Festpreis des letzten Festpreis-Zeitraums vor dem dynamischen Tarif, sonst der feste
  Bruttopreis des Standard-Tarifs. Die Karte nennt die Quelle. Die vorberechnete Jahres-Historie wird dafür einmal neu
  gerechnet (Ablage-Version 7).
- **Anzulegende Werte zentral von dvhub.online, Quelle wählbar.** Bisher holte jede Box die anzulegenden Werte der Bundesnetzagentur selbst: bei jedem Start die Archivseite und alle verlinkten Dateien (heute 35), dazu bei jedem Historie-Aufruf für ein Jahr ohne Werte (z. B. 2021) noch einmal alles. Eine Feldbox bekam dabei ein HTTP 404 von der Bundesnetzagentur. Neu unter Einstellungen → Strompreise → Marktprämie: „Quelle der anzulegenden Werte“ (`referenceData.applicableValueSource`). „DVhub (dvhub.online)“ ist Standard: Die Box holt den fertigen, auf dem Server geprüften Stand mit einer kleinen Anfrage von `<Preis-API>/v1/pv/eeg-applicable-values` und rechnet die mitgelieferte Prüfsumme nach. Stimmt sie nicht oder ist dvhub.online nicht erreichbar, holt DVhub die Werte automatisch direkt bei der Bundesnetzagentur. „Direkt von der Bundesnetzagentur“ ist der bisherige Weg ohne dvhub.online; er lädt jetzt nur noch die Dateien, aus denen DVhub Werte liest (heute 7 von 35 Links: keine Wind-Ausschreibungen mehr und keine Dateien für Zeiträume vor 11/2022, die keine gerundeten Teil- und Volleinspeisungswerte enthalten). Wer seine Börsenpreise „Öffentlich (ohne dvhub.online)“ holt und die neue Einstellung nicht selbst setzt, bekommt auch hier „Direkt“. Geholt wird nur, wenn eine PV-Anlage mit Leistung und Inbetriebnahme eingetragen ist, denn alle Verbraucher (Historie, EOS-Marktprämie) rechnen je Anlage. Danach holt DVhub einmal pro Woche ohne Neustart, nach einem Fehlschlag frühestens nach 6 Stunden (ohne gespeicherten Stand nach 1 Stunde), und bei einer Anlage, deren Inbetriebnahme nach dem letzten bekannten Monat liegt. Ein neuer Stand, dem Monate fehlen, die der gespeicherte hat, wird verworfen. Ein Fehlschlag mit gültigem Stand steht nur noch als Warnung im Protokoll (`applicable_value_refresh_stale`); ein Fehler (`applicable_value_refresh_error`) ist es nur, wenn kein Stand da ist, aber eine PV-Anlage die Werte braucht. Unter der Einstellung stehen Quelle und Stand, z. B. „Anzulegende Werte: dvhub.online, Stand 19.11.2026 · Inbetriebnahme 07/2022 bis 12/2026“; `GET /api/config` liefert das unter `referenceData.applicableValues`. Der Parser ist auf dem Server bewusst kopiert; beide Seiten prüfen dieselben echten BNetzA-Dateien gegen dieselbe Erwartungsdatei (`test/fixtures/eeg-applicable-values`).
- **Herstellerprofile: Kennungsprobe (E10).** Ein Profil kann unter `victron.identityProbe` Register angeben, an denen DVhub prüft, ob das richtige Gerät in der richtigen Einstellung antwortet (Wert aus einer Liste, Bereich oder Textanfang, etwa „E3/DC-Kennung 0xE3DC“). Passt die Kennung nicht, erscheint ein Hinweis im Leitstand und im Log, und die Werte, deren Registerlage davon abhängt (`hideOnMismatch`), bleiben leer statt falsch — DVhub liest sie am fremden Gerät gar nicht erst. Ist die Kennung nicht lesbar, zeigt DVhub die Werte ungeprüft an und sagt das. Geprüft wird vor dem ersten Wert, danach alle 10 Minuten bzw. nach einer Abweichung jede Minute. Die Probe wirkt nur auf das Lesen: Schreibwege, Not-Halt-Freigabe und Schreibtor sind unberührt. Ohne den Block keine zusätzliche Anfrage (laut Vergleich gegen den Stand davor gleiche Anfragen und Werte für alle mitgelieferten Profile). Referenz: `docs/HERSTELLERPROFIL-MIGRIEREN.md` §6.
- **Herstellerprofile: Vorzeichen aus einem Richtungsregister (E8).** Ein Lesepunkt kann sein Vorzeichen aus einem zweiten Register nehmen: `direction: { address, values: { "<Rohwert>": 1 | -1 } }`. DVhub nimmt den Betrag des Werts und setzt das Vorzeichen der gemeldeten Richtung — richtig, ob das Gerät einen Betrag oder einen vorzeichenbehafteten Wert liefert. Wert und Richtung stammen aus einem Messzeitpunkt (eine Anfrage, wenn sie höchstens 16 Register auseinander liegen, sonst Richtung vor und nach dem Wert, nur gleiche Richtung zählt). Ein unbekannter Richtungswert lässt den Punkt leer, mit Grund im Lesefehler, statt ein Vorzeichen zu raten. Gilt für Lesepunkte, `combine`-Einträge und den Zähler mit `layout: "point"` (dort stehen dann alle Netzwerte leer statt des letzten Werts, ohne Wartezeit bis zur nächsten Lesung, weil das Gerät geantwortet hat). Ohne den Schlüssel liest jedes Profil unverändert (laut Vergleich gegen den Stand davor gleiche Anfragen und Werte für alle mitgelieferten Profile). Referenz: `docs/HERSTELLERPROFIL-MIGRIEREN.md` §6.
- **SMA lesen (nur Anzeige, Beta).** Neues Herstellerprofil `sma-speedwire` für die SMA-Speedwire-Plattform über das SMA-Modbus-Profil (Modbus TCP, Port 502, Unit-ID 3): Sunny Tripower Smart Energy liefert Netz, PV, Akku und Ladestand, ein Sunny Boy Storage Netz, Akku und Ladestand, Sunny Boy/Tripower mit Energy Meter Netz und PV. DVhub zeigt die Werte an, rechnet die Hauslast aus der Energiebilanz und schreibt nichts an das Gerät (`readOnly`), auch nicht mit eingeschalteter Anlagensteuerung. SMA erlaubt laut Herstellerunterlage höchstens eine Modbus-Anfrage je 10 Sekunden mit höchstens fünf Werten; DVhub hält das über die neue Anfrage-Taktung ein, darum erneuern sich die Werte etwa alle 50 Sekunden. Netz (Bezug − Einspeisung) und Akku (Laden − Entladen) kommen je aus einer Anfrage. Die Registeradressen stammen aus Community- und Integrationsquellen und sind an keinem Gerät geprüft; sichtbar nur im Kanal „Bleeding Edge“. Nicht abgedeckt: die ennexOS-Plattform (Sunny Tripower X, Data Manager M). Anleitung: `docs/hersteller/sma-speedwire.md`.
- **Herstellerprofile: RS485-Geräte über ein Gateway im Durchreiche-Modus (E12, RTU over TCP).** Ein Profil kann mit `victron.framing: "rtu-over-tcp"` Geräte erreichen, die nur Modbus RTU sprechen und an einem RS485-Ethernet-Gateway hängen, das nicht nach Modbus TCP übersetzt (transparent). DVhub schickt dann Lese- und Schreibanfragen als RTU-Rahmen (Unit-ID + Daten + CRC-16/Modbus) an die Anlagen-Verbindung und prüft jede Antwort streng gegen die Anfrage: falsche CRC, fremde Unit-ID, fremder Funktionscode, falsche Länge oder falsches Echo sind ein Fehler, nie ein Wert; danach baut DVhub die Verbindung neu auf und wartet eine Ruhezeit, damit eine späte Antwort keiner anderen Anfrage zugeordnet wird. Modbus-Ausnahmen kommen wie bisher als `modbus exception N` an. Zwischen zwei RTU-Anfragen liegen mindestens 50 ms (Stille am RS485-Bus), ein größerer Abstand aus der Anfrage-Taktung gilt stattdessen. Not-Halt-Sperre, Lese-Modus und Anfrage-Taktung wirken unverändert; ein Broadcast an Unit-ID 0 geht über RTU nie raus und zählt im Schreibtor als nicht gesendet. Kein mitgeliefertes Profil schaltet es ein; ohne Angabe läuft der Transport laut Byte-Vergleich gegen den Stand davor unverändert. Gedacht für AlphaESS-EMS AL200… (nur RS485) sowie Solis, SOFAR, SolaX und Growatt an einem solchen Gateway; Hinweise in den jeweiligen Anleitungen, am Gerät noch nicht geprüft. Solarman-V5-Logger gehen weiterhin nicht. Referenz: `docs/HERSTELLERPROFIL-MIGRIEREN.md` §6.
- **Herstellerprofile: Anfrage-Taktung je Modbus-Verbindung (E7).** Ein Profil kann unter `victron.requestPacing` einen Mindestabstand zwischen zwei Anfragen (`minRequestGapMs`, gemessen ab dem Ende der vorigen Antwort, auch über einen Verbindungsneuaufbau hinweg), eine Pause nach dem Verbindungsaufbau (`connectDelayMs`), höchstens so viele Register je Lese-Anfrage (`maxRegistersPerRequest`, längere Blöcke werden zerlegt) und einen Mindestabstand der Poll-Takte (`minPollIntervalMs`) verlangen. Das gilt für jede Anfrage an die Anlage, Lesen wie Schreiben, ohne die Reihenfolge zu ändern; die Not-Halt-Sperre verwirft weiter jeden vorher eingereihten Write, auch wenn er gerade auf seinen Abstand wartet, und der Lese-Modus lehnt Writes sofort ab. Neu ist außerdem `combineBlock`, das alle Teile eines kombinierten Punkts mit einer Anfrage liest (eine Differenz wie Bezug − Einspeisung stammt dann aus einem Messzeitpunkt). Gebraucht von SMA (≥ 10 s, ≤ 5 Werte je Anfrage); die Nur-Lese-Profile Solis (400 ms zwischen zwei Anfragen, höchstens 50 Register), AlphaESS SMILE (400 ms) und Huawei SUN2000 (1 s Pause nach dem Verbindungsaufbau) nutzen sie jetzt ebenfalls. Ohne Angabe — alle Stable-Profile, Victron, Sungrow, Fronius, Deye, MQTT — läuft der Transport unverändert: gleiche Reihenfolge, keine Wartezeit, laut Vergleich gegen den Stand davor identischer Draht. Referenz: `docs/HERSTELLERPROFIL-MIGRIEREN.md` §6.
- **Deye HP3 und Deye LP1 lesen (nur Anzeige, Beta).** Zwei neue Herstellerprofile für Deye-Hybrid-Wechselrichter am RS485-Ethernet-Gateway: `deye-hp3` (SUN-…SG01HP3, Hochvolt-Akku, 3-phasig) und `deye-lp1` (SUN-…LP1, 1-phasig, baugleich Sunsynk). DVhub zeigt Netz, PV (MPPT 1–4), Akku-Leistung, SoC und Hauslast an und schreibt nichts an den Wechselrichter (`readOnly`): keine Sollwerte, keine Abregelung, auch nicht mit eingeschalteter Anlagensteuerung. HP3 liest PV und Akku mit der Hochvolt-Skala 10 W, das Netz aus den Registern, die der Einstellung intern/extern folgen (622–624). Beide Profile sind am Gerät ungeprüft (Akku-Vorzeichen, HV-Skala, LP1-Netzmesspunkt) und erscheinen deshalb nur im Bleeding-Edge-Kanal. Nicht gelesen werden HP3-MPPT 5–8, ein zweiter Akku und Leistungen über 32 kW bei der Hauslast. Feldtest-Anleitung: `docs/DEYE-NUR-ANZEIGE.md`.
- **Acht weitere Hersteller lesen (nur Anzeige, Beta).** Neue Herstellerprofile für E3/DC S10 (`e3dc`), Solis Hybrid (`solis`), SOFAR HYD (`sofar`), FoxESS H1/AC1 (`foxess-h1`), Huawei SUN2000 + LUNA2000 (`huawei-sun2000`), GoodWe ET/EH/BT/BH (`goodwe-et`), Kostal PLENTICORE / PIKO IQ (`kostal-plenticore`) und SolaX X1/X3-Hybrid G4 (`solax-g4`). Sie lesen Netz, PV, Akku, Ladestand und Hauslast (wo kein Lastregister existiert, aus der Energiebilanz) und steuern nichts: `readOnly` schaltet alle Schreibziele und die Abregelung ab, auch wenn in der Konfiguration etwas anderes steht. Alle Register stammen aus Hersteller- und Community-Unterlagen und sind an keinem Gerät geprüft; die Vorzeichen von Netz und Akku sind je Hersteller der erste Prüfpunkt. Sichtbar nur im Kanal „Bleeding Edge“. Anleitung und offene Prüfpunkte je Hersteller in `docs/hersteller/`.
- **Vier weitere Hersteller lesen (nur Anzeige, Beta).** Neue Herstellerprofile für LG ESS Home 8/10 (`lg-ess-home`), SolarEdge StorEdge (`solaredge-storedge`), AlphaESS SMILE (`alphaess-smile`) und Growatt SPH (`growatt-sph`), wie die acht davor mit `readOnly` ohne jeden Schreibzugriff. SolarEdge liest Netz und PV mit den SunSpec-Skalenfaktoren des Geräts (Netzzähler per SunSpec-Suche, PV = DC-Leistung plus Akku), Growatt bildet Netz und Akku aus je zwei Beträgen (Bezug − Einspeisung, Laden − Entladen). LG liest zusätzlich Akku-Leistung und Ladestand aus dem SunSpec-Akkumodell 802 und rechnet daraus die Hauslast (Energiebilanz). Adressen, Skala und Akku-Vorzeichen stammen dort nur aus einer Referenzimplementierung, nicht aus einer Herstellerdoku, und sind der erste Prüfpunkt am Gerät; liefert das Gerät keinen Akkuwert, bleiben Akku und Hauslast leer. AlphaESS verlangt mehr als 300 ms zwischen zwei Anfragen; DVhub hält dort 400 ms ein (Anfrage-Taktung E7). AlphaESS liest das Netz aus Register 0x21 der aktuellen Registerliste, nicht aus 0x06 des Protokolls von 2020. Alle vier sind an keinem Gerät geprüft und nur im Kanal „Bleeding Edge“ sichtbar; Anleitung und offene Prüfpunkte in `docs/hersteller/`.
- **Herstellerprofile: Lese-Engine für neue Hersteller (nur lesend).** Ein Profil kann Netz, PV, Akku, SoC, Hauslast und Gerätegrenzen jetzt auch lesen, wenn das Gerät sie anders ablegt als Victron: Netzzähler mit `scale`/`sign` auf allen Modbus-Wegen und als gewöhnlicher Lesepunkt (`meter.layout: "point"`, Phasen einzeln adressiert oder leer statt fremder Register, SunSpec-Auflösung für den Zähler), kombinierte Punkte (`combine`: Summe/Differenz beliebiger Register mit eigenem Typ, Skala und Vorzeichen), SunSpec-Skalenfaktoren zur Laufzeit (`sfAddress` bzw. `sunspec.sfOffset`), 32-bit-Werte aus getrennten Low-/High-Registern (`split`, konsistent gelesen), der SunSpec-Scan auf Unit-ID/Port des Lesepunkts (SMA Unit 126, LG Port 6502) und Lesepunkte für Gerätegrenzen (`deviceMaxChargeW`/`deviceMaxDischargeW`/`deviceMaxChargeA`/`deviceMaxDischargeA`, nur Anzeige, keine Begrenzung). Die Hauslast aus der Energiebilanz (`energy_balance`) blieb auf Modbus nach dem ersten Takt stehen; sie folgt jetzt jedem Takt, dient auch als einzige Quelle ohne Lastregister, nutzt nur fehlerfreie Eingänge und altert wie diese. `wordOrder` `swap`/`swapped` gilt beim Lesen wie beim Schreiben. Kein mitgeliefertes Profil nutzt die neuen Schlüssel; Victron, Fronius, Sungrow, Deye und die MQTT-Profile lesen unverändert (dvhub-mqtt war vom Einfrieren nicht betroffen). Referenz mit Beispielen: `docs/HERSTELLERPROFIL-MIGRIEREN.md` §6.
- **Bezugspreis-Prognose in der Preiskurve.** Hinter den festen Börsenpreisen zeigt der Leitstand schon die Börsenpreis-Prognose. Jetzt läuft dort auch die Bezugspreis-Linie weiter: Sie zeigt, was der Strom aus dem Netz voraussichtlich kostet. DVhub rechnet dafür mit deinem eingestellten Tarif, genau wie für EOS: fester Preis, dynamischer Tarif mit allen Bestandteilen, §14a-Modul-3-Zeitfenster, Preis vom Stromanbieter und Preis-Zeiträume. Die Spanne steht als zwei dünne, blasse Linien über und unter der Bezugspreis-Linie. Der Tooltip nennt „Bezug (Prognose)“ mit Spanne neben dem Börsenwert. Bei festem Preis steht der genaue Preis da, denn er hängt nicht von der Börse ab; Spannen-Linien gibt es dann keine. Ohne eingestellten Bezugspreis bleibt die Linie leer. `/api/price/outlook` liefert die Werte je Viertelstunde unter `importSlots`.
- **EOS-Image im local-native-Modus (Rust-Fassade `dvhub-optimize serve`).** Neues Bau-Rezept `docker/eos-localnative/` fährt den EOS-Dienst mit dem eigenständigen Rust-Binär statt mit Python-EOS (−170…−230 MB RAM; `mem_limit` 160 statt 320 MB). Die DVhub-Seite bleibt unverändert (gleiche URL/Port). Einschalten über die Überlagerung `docker/compose.eos-localnative.yml`, Rückweg = Datei weglassen (Default bleibt Python-EOS). Healthcheck und Lauschport laufen einheitlich über `EOS_PORT` (Default 8503); die README nennt den korrekten Einzel-Architektur-`--load`-Weg. Für den Feldtest freigegeben, noch nicht Prod-bewährt.
- **Leitstand zeigt, womit EOS die Akkuladung am Planende bewertet (M17).** Unter „Laut EOS-Plan“ steht jetzt „EOS bewertet die Akkuladung am Planende mit X ct/kWh“. Der Wert kommt aus EOS’ eigenem Terminal-Wert (`terminal_value`, Grenzwert der Wertkurve bzw. im FIXED-Modus die Gutschrift je kWh) — keine DVhub-Preisannahme, keine Schwelle. Das beantwortet die Kundenfrage „warum tut EOS nichts“: Liegt der Einspeisewert darunter, lohnt Entladen nicht, und bei festem Bezugspreis kostet Halten ohne PV-Überschuss nichts.
- **Test-Knopf „Abregelung testen (X min)“ im Leitstand (Sungrow-Feldtest).** Zwei Auslöser (Negativpreis / Direktvermarkter) fahren die Abregelung über genau den Ernstfall-Pfad (priceNegative bzw. setForcedOff mit selbst-ablaufendem Lease, max. 60 min), optional „Akku nicht laden“. Ein 1-s-Protokoll direkt aus dem Regeltakt macht das Abregel-Verhalten sichtbar — feiner als /api/status.

- **Handy-App: „Sofort laden“, Zeitplan und Börsenautomatik vom Handy.** Die Freigabeliste der Handy-Kopplung kennt jetzt `/api/ev/override` (POST startet, DELETE beendet „Sofort laden“), den Zeitplan und die Börsenautomatik (nur benannte Felder, ohne Standort). Integrationen erscheinen in der App ohne Adressen und Zugangsdaten, und `/api/history/summary?lean=1` liefert eine schlanke Zusammenfassung. Vorher meldete die App beim E-Auto fälschlich „Dieses Gerät darf das nicht“, weil der Server-Teil nur auf dem App-Zweig lag.

### Geändert

- **Leitstand: Steuerung in der Mitte.** Die Karte „Steuerung“ steht jetzt zweispaltig unter dem Energiefluss statt als höchste Karte in der rechten Spalte. Neben ihr blieb die Mitte leer, und die Day-Ahead-Preise rutschten weit nach unten. Die Preise behalten die volle Breite und stehen etwa 500 px höher. Im Modus „Einfach“ bleibt nur der Not-Halt.
- **Historie: Negativpreis-Heatmap flacher.** Über die volle Breite füllte sie mit festem Seitenverhältnis einen ganzen Bildschirm. Jetzt hat sie eine feste Höhe (240–360 px).
- **Historie: „Netzstrom im Akku“ folgt dem gewählten Zeitraum.** Die Tabelle zeigte immer die letzten 31 Protokolltage, im Dezember also auch November. Das Diagramm zeigte immer den Tagesverlauf des gewählten Tags, kurz nach Mitternacht also fast nichts. Jetzt enthält die Tabelle nur Tage im Zeitraum. Das Diagramm zeigt im Monat Tageswerte und in Jahr und „Alle“ Monatssummen, als Balken mit dem Stand am Tages- bzw. Monatsende. Der Server liefert dafür die Protokolltage des Zeitraums mit (`GET /api/battery/grid-share?from=&to=` → `range.dayRows`). Test: `history-page.test.js`, `grid-share.test.js`.
- **Akku-Steuerung: ein Kern statt zwei (06.12.2026, ohne Verhaltensänderung).** Huawei, SolarEdge und Kostal laufen jetzt auf demselben Kern wie Deye, SolaX und Growatt (`services/inverter/actuators/battery-core.js`); der eigene Regelkern `battery-loop.js` entfällt, die 32-bit-Helfer stehen in `battery-words.js`. Ein Regelschritt, ein Schreibweg zum Tor, ein Besitz- und Speicherpfad; was die beiden Treiberverträge unterscheidet (Eintritt mit Konfig-Writes, Erneuern, Konfig-Budget je Tag, Merker vor dem Write, Protokollnamen, Status), bleibt wie bisher. Die gespeicherte Sicherung `battery_actuator_<name>.json` behält ihr Format: nach dem Update weiß DVhub weiter, was es gesetzt hat, und stellt es zurück; ältere Versionen lesen sie ebenso. Gleichheit geprüft mit allen bisherigen Akku-Tests und einem Vergleich alter gegen neuen Kern über 168 000 zufällige Schritte (0 Abweichungen). Test: `battery-core-ein-kern.test.js`.
- **Weniger Schreiblast: eigene 5-s-Messwerte als Minutenwerte und 15-min-Pakete (02.12.2026).** Bisher stand jeder 5-s-Wert der rund 40 eigenen Reihen einzeln in der Datenbank, mit fünf Indizes. Das waren rund 70 % des Schreibprotokolls. Jetzt bildet DVhub im RAM die Minutenwerte (Mittel, Min, Max, erster und letzter Wert) und schreibt sie alle 5 Minuten. Die 5-s-Werte selbst kommen nach jeder Viertelstunde als ein komprimiertes, verlustfreies Paket dazu und bleiben 7 Tage. Die 15-min-Energie entsteht wie bisher aus den 5-s-Werten. Jedes Schreiben hat eine Kennung, eine Wiederholung nach einem Fehler zählt deshalb nie doppelt. Die laufende Minute und die angefangene Viertelstunde stehen bis zum nächsten Schreiben nur im RAM, beim Beenden wird alles geschrieben. Bei einem Stromausfall fehlen also höchstens die letzten 5 Minuten. Bei den 5-s-Werten kann es bis zu 20 Minuten sein, ihre Minutenwerte sind dann aber da. Verlauf, Export und Datenspende-Nachlieferung lesen ab dem Wechsel die Minutenwerte, Zähler (Wh) und Zustände mit ihrem letzten Wert der Minute. Wo es für eine Minute Einzelzeilen gibt, gelten diese. Mittelwerte über mehrere Minuten zählen jede 5-s-Probe gleich. Die Wirkungsgrade (Wechselrichter, Speicherweg) rechnen weiter mit den echten 5-s-Werten, aus den Paketen. Die PV-Spitze für die Lizenzprüfung filtert kurze Spitzen weiter über die 5-s-Werte der Pakete. Für Tage ohne Paket nimmt sie das Minimum jeder Minute, eine kurze Spitze hebt den Wert also nie. Die Viertelstundenstufe dieser Reihen entsteht aus den Minutenwerten. Werte mit 15 min Auflösung oder mehr (nach einem Stillstand der Abfrage) und fremde Quellen (TeslaMate, Importe, Preise) bleiben Einzelzeilen. Ausschalten mit `telemetry.liveMinutes = false`, auch danach stimmen Verlauf und Stufen. Gilt nur mit Sammeln (`writeBatchSec` > 0) und PostgreSQL. Fehlen die neuen Tabellen (Migration gescheitert), schreibt und liest DVhub wie bisher und prüft alle 10 Minuten erneut. **Grenzen:** In der Minute des Wechsels fehlen in den Minutenwerten die Proben der alten Version, die Energie ist vollständig. Wirkungsgrade älter als 7 Tage lassen sich ab dem Wechsel nicht mehr neu rechnen (die Pakete sind dann weg). Tests: `live-minutes.test.js`, `live-minutes-pg.test.js` (mit TimescaleDB Community, Apache und ohne).
- **Datenbank schreibt deutlich weniger auf die Platte (schont SD-Karte und eMMC, Christin 01.12.2026).** Auf der Prod-Anlage (Docker, eMMC) schrieb das ganze System im Schnitt 5,9 GB pro Tag. Der größte Teil der Datenbankarbeit war überflüssig:
  - **VRM-Prognose:** Jeder Abruf von `/api/forecast` schrieb die ganze PV-Prognose noch einmal in `pv_forecasts` (rund 2 Mio. Zeilen-Änderungen pro Tag). Jetzt nur noch, was sich geändert hat, und höchstens einmal je Stunde alles.
  - **PV-Strings:** Alle 15 Minuten wurden die letzten 3 Stunden unverändert neu geschrieben. Solange ein Fronius nachts schläft, kam jedes Mal der ganze Vortag dazu. Weil jeder neu geschriebene Wert seine Viertelstunde als Nachzügler markiert, rechneten die Datenstufen dort alle Reihen neu. Jetzt werden unveränderte ältere Werte vor dem Schreiben aussortiert, komprimierte Blöcke bleiben dabei komprimiert. Datenquellen, die den Vortag schon geliefert haben, fragt DVhub nicht noch einmal ab.
  - **Datenstufen und VRM-Viertelstunden:** Gleiche Werte werden nicht mehr überschrieben. Ein `ON CONFLICT … WHERE` hätte nicht gereicht, weil es die Zeile sperrt und damit auch schreibt.
  - **Sammeln im RAM:** Live-Werte, MQTT-Kacheln, TeslaMate-Werte und das Protokoll der Steuerbefehle kommen alle 5 Minuten gebündelt in die Datenbank (vorher Live-Werte jede Minute, der Rest einzeln), die Messwerte zusätzlich direkt nach jeder vollen Viertelstunde. Ist der Puffer voll, wird sofort geschrieben. Auflösung und Zeitstempel bleiben gleich. `telemetry.writeBatchSec` gilt weiter (0 = Live-Werte sofort, höchstens 600). Beim geordneten Beenden wartet DVhub bis zu 5 Sekunden auf das letzte Speichern. **Bei Stromausfall oder Absturz fehlen dadurch bis zu etwa 5 Minuten Messwerte und Steuerprotokoll (vorher Live-Werte bis zu etwa 1 Minute).** Neue Werte erscheinen entsprechend später in der Historie. Live-Anzeige, Steuerung und alle anderen Ereignisse bleiben sofort.
  - **Checkpoints alle 30 statt 15 Minuten** (`docker/compose.yml`, `pg-write-tuning.sh`, `db-tuning.js`). Docker-Anlagen bekommen das erst mit der neuen `compose.yml`.

  Nachgemessen mit einer Kopie der Prod-Datenbank und DVhubs echtem Schreibcode, ein nachgespielter Wintertag mit 14 Stunden schlafendem Fronius, nur Datenbank: 6,5 GB → 0,9 GB geschrieben, 102.000 → 11.000 Schreibvorgänge, 36.700 → 1.500 Commits. Alle gespeicherten Werte waren identisch (Prüfsummen über Rohwerte, Minuten-, 15-Minuten- und Energiewerte sowie Steuerbefehle). Tests: `telemetry-tiers-pg.test.js`, `telemetry-store-pg-writeload.test.js`, `telemetry-batch-status.test.js`, `runtime-performance-batch.test.js`, `vrm-forecast.test.js`, `pv-strings.test.js`.
- **Komprimierte Messwerte brauchen weniger Platz.** TimescaleDB legte beim Komprimieren von selbst Bloom-Filter an, rund 29 % des komprimierten Platzes der 5-s-Werte. DVhub braucht sie nicht, weil es nach Reihe und Zeit sucht, und schaltet sie beim Start für seine Datenbank ab (`timescaledb.auto_sparse_indexes = off`, `db-tuning.js`). Das gilt für neu komprimierte Blöcke, auch im Hintergrund-Job. Vorhandene bleiben, wie sie sind, und lesbar, es wird nichts umgeschrieben. Mit einer Kopie der Prod-Datenbank gemessen: 27 % weniger Platz für komprimierte 5-s-Werte (6-Stunden-Blöcke, 2,7 → 2,0 GB pro Jahr), alle Werte gleich. Kann die TimescaleDB-Version die Einstellung nicht oder fehlt das Recht, läuft alles wie bisher. Tests: `db-tuning.test.js`.
- **EEBUS: Eine größere Anlage sperrt bei laufender Grenze sofort. Das gilt auch für feste PV-Anlagen und ohne M34.** Bisher prüfte DVhub die Einspeisesperre nur, wenn sich die Grenze der Steuerbox änderte. Wurde die Anlage während einer Grenze größer eingetragen, konnte eine jetzt nötige Sperre fehlen. Beispiel: Die Grenze ist 27 kW und die Anlage wächst von 24,2 auf 30 kWp. Jetzt sperrt DVhub sofort, wenn nur die Sperre die Grenze einhält, also ohne Begrenzer oder wenn er sich für diese Grenze nicht schreiben ließ. **DVhub kann dadurch während einer laufenden Grenze neu sperren.** Eine kleinere Größe lockert nichts. Das gilt auch nach einem Neustart, solange dieselbe Grenze weiterläuft. Erst eine andere Grenze wird neu bewertet. DVhub meldet der Steuerbox dabei nichts Neues, Nennleistung und Ausfallwert (Failsafe) ändern sich im Betrieb nicht. Ein Ausfallwert, den weder Steuerbox noch Einstellung vorgeben, löst keine zusätzliche Sperre aus.
- **Abgeregelte Energie: Die tägliche Kalibrierung hält DVhub nicht mehr an (M34).** Einmal am Tag gleicht DVhub die PV-Leistung der letzten 270 Tage mit der Sonneneinstrahlung ab. Bisher rechnete es das in einem Stück, und so lange reagierte DVhub auf nichts anderes, auch nicht auf Steuerung und Weboberfläche. Mit Testdaten gemessen: auf einem Mac 35–65 ms, auf seinen langsamen Kernen 120–250 ms, auf kleinen Boards vermutlich länger (dort nicht gemessen). Jetzt liest DVhub die Daten in Stücken von 14 Tagen und rechnet in kurzen Schritten (gemessen höchstens 12 bzw. 22 ms am Stück). Das Ergebnis ist gleich. Es läuft nie mehr als eine Kalibrierung gleichzeitig. Die Kalibrierung merkt sich jetzt die Anlagengröße. Ändert sich die Größe, kalibriert DVhub eine Minute später neu, höchstens alle 10 Minuten. Bis dahin zeigt die Historie die Schätzung aus PVGIS, statt mit der alten Größe zu rechnen. Im getrennten Betrieb mit eigenem Laufzeitprozess kennt dieser die neue Größe wie bisher erst nach seinem Neustart, bis dahin bleibt es bei PVGIS. Ältere Kalibrierungen ohne gespeicherte Größe gelten weiter. **Für `POST /api/curtailment/recalibrate` ändert sich:** Es rechnet nur noch der Laufzeitprozess. Dauert es länger als 9 s, kommt 202 mit `running: true`, und die Rechnung läuft weiter. Im getrennten Betrieb kommt 202 sofort, damit andere Befehle an den Laufzeitprozess nicht warten müssen. Das Ergebnis steht dann im Protokoll (`curtail_recalibrate`). Ist schon ein Lauf für einen anderen Zeitraum vorgemerkt, kommt 409 `recalibration_busy`. Antwortet der Laufzeitprozess nicht, kommt 503. Sonst bleibt die Antwort gleich, auch `inputsHash`. Tests: `curtailment-recalibrate.test.js`.
- **Nativer Optimierer (local-native) mit Schwellen-Spitzenkappung und E-Auto-Wertstufen, jetzt auch für armv7l.** Das Binär `dvhub-optimize` ist auf 0.2.0-dev2611211058 gepinnt (dvhub-rs a1c4434): Kern = EOS 0.4.0rc3 mit unseren Änderungen (Schwellen-Spitzenkappung #1531, E-Auto-Wertstufen #1532, #1518) und den Backports #1423/#1483, gegen die Python-Referenz geprüft (E2E 7/7 je Architektur). Damit meldet der Dienst Netzbezugsgrenze, Wertstufen und die Schwelle im Plan, und DVhub schickt beides mit — erkannt wie bisher am Inhalt von `GET /v1/config` und am Plan, ohne Sonderfall für die Betriebsart. Neu gepinnt ist auch armv7l (Boxen, deren `uname -m` armv7l meldet, z. B. Pi 2/3 mit 32-Bit-System; ein 64-Bit-Kernel mit 32-Bit-System nimmt das statische aarch64-Binär); Auswahl nach `uname -m`, statisch gebaut (musl), ein zweiter Bau ergibt dieselben Prüfsummen. Der Docker-Stack nimmt über `docker/compose.eos-localnative.yml` denselben Stand (Image-Tag 0.2.0-dev2611211058, amd64/arm64). Der Hilfetext der Betriebsart sagt nicht mehr „noch ohne Wirkung“, sondern was zusätzlich nötig ist: root-Freigabe `/etc/dvhub-release/eos-native-optin` bei der normalen Installation bzw. die Compose-Überlagerung im Docker-Stack. Ohne Freigabe oder ohne passendes Binär rechnet weiter Python-EOS. Die Binäre liegen samt signierter Prüfsummen am Release `dvhub-eos-0.3.0.dev2611110839161148-dvhub.2` des Forks; das Image `dvhub-eos-localnative` (amd64/arm64) baut und veröffentlicht der neue Workflow `container-eos-localnative.yml` (Signatur und sha256 geprüft, Rauchtest je Architektur, ein vorhandener Tag wird nicht überschrieben).
- **Sungrow mit zwei Wechselrichtern: Ist der Slave nicht bestätigt, regelt der Master nach einer Frist allein (Entscheidung Christin 21.11.).** Führt DVhub den Slave nicht selbst und lässt sich sein Befehl nicht auf Stopp bestätigen (Slave nicht erreichbar, Rücklesung scheitert), wartete der Eintritt des Masters bisher ohne Ende bzw. trat der Master zurück. Jetzt regelt der Master nach einer Frist allein weiter. Ein alter Befehl am Slave kann dann mitlaufen. Die Frist steht in der neuen Einstellung `sungrow.secondInverter.slaveUnconfirmedMasterAloneAfterMin` (Einstellungen → Sungrow-Akkusteuerung): Standard 30 Minuten, 0 = sofort, höchstens 1440. Sie läuft ab dem ersten Warten mit diesem Grund und wird wie die Nachprüfung am Slave mit einer monotonen Uhr gemessen, damit ein Sprung der Systemzeit sie weder verkürzt noch verlängert und die Prüfung nicht aussetzt. In Notladung des Slave wartet der Eintritt weiter und schreibt nichts; die Notladung zählt nicht zur Frist. Steht der Slave unter einem fremden EMS, regelt der Master wie bisher sofort allein. Regelt der Master einmal allein, bleibt er es, solange der Slave unbestätigt ist, auch nach einer Notladung oder einer Prüfpause, ohne Rücktritt und ohne neue Wartezeit. Das endet erst, wenn der Slave wieder antwortet und auf Stopp bestätigt ist, DVhub ihn wieder führt, im Not-Halt oder beim Wechsel der Master- oder Slave-Verbindung; danach beginnt die Frist neu. Im Not-Halt gibt es keinen Eintritt. Während der Master allein regelt, versucht DVhub den Slave im Lesetakt des Masters (60 s) erneut statt alle 10 s. Die Frist lebt nur im Speicher; nach einem Neustart beginnt sie neu. Die Frist gilt auch für die Übernahme eines gefundenen Modus 2 (H-9, Entscheidung Christin 21.11.): Bisher wartete die Übernahme dort endlos, jetzt übernimmt DVhub den Master nach der Frist mit eigenem Befehl und regelt allein. In Notladung des Slave wartet sie weiter. Steht der Slave unter einem fremden EMS (VPP), übernimmt DVhub den Master wie beim Eintritt sofort und regelt allein, ohne Wartezeit; den Slave schreibt DVhub dabei nicht (Entscheidung Christin 23.11., A16; vorher zählte das fremde EMS bei der Übernahme als unbestätigt und die Übernahme wartete bis zur Frist). Solange sie wartet, steht im Status `sungrowEms.decision.mode = adopt_wait` mit dem Zeitpunkt `masterAloneAt`, und die Warnung `sungrow_ems_adopt_deferred` kommt beim ersten Mal und alle 15 Minuten. Protokoll: `sungrow_ems_master_alone_slave_unconfirmed` (Warnung) beim Wechsel und alle 15 Minuten. Status: `sungrowEms.decision.masterAlone`, beim Warten `sungrowEms.decision.masterAloneAt`.
- **E3/DC, Kostal und SolarEdge (nur Anzeige): Kennungsprobe.** Die Profile `e3dc`, `kostal-plenticore` und `solaredge-storedge` prüfen jetzt vor dem ersten Wert und alle 10 Minuten, ob das passende Gerät in der passenden Einstellung antwortet (E10): E3/DC das Magicbyte 0xE3DC an Dok.-Register 40001 (sonst etwa SunSpec-Mode oder andere Registerbasis), Kostal die Byte-Reihenfolge in Register 0x05 (0 = CDAB, sonst wären alle Float-Werte falsch), SolarEdge den Hersteller „SolarEdge“ im SunSpec-Common-Modell. Passt es nicht, zeigt DVhub die betroffenen Werte nicht an (Kostal: Netz, PV, Leistungsgrenzen und Hauslast; E3/DC und SolarEdge: alle) und nennt den Grund im Leitstand. Die anderen Lese-Profile bekommen keine Probe, weil für ihre Kennungsregister keine Quelle die erwarteten Werte belegt (Deye: Herstellerdoku und kellerza widersprechen sich bei Register 0).
- **Solis (nur Anzeige): Akku-Vorzeichen aus dem Richtungsregister.** Das Profil `solis` nimmt die Akku-Leistung jetzt als Betrag aus 33149 und das Vorzeichen aus 33135 (0 = Laden, 1 = Entladen), wie es die Herstellerdoku beschreibt (Richtungsregister, E8). Ob 33149 selbst ein Vorzeichen trägt, ist in den Quellen strittig; so stimmt die Anzeige in beiden Fällen. Beide Register kommen aus einer Anfrage. Meldet 33135 einen anderen Wert, bleibt die Akku-Leistung leer statt geraten. SolaX G4 (`solax-g4`) liest den Akku weiter vorzeichenbehaftet: Dort nutzt keine Integration das Richtungs-Flag 0x19, und ob es im Ruhezustand weitere Werte meldet, ist unbelegt; die Anleitung nennt den Weg, falls ein Gerät nur Beträge liefert.
- **Sungrow-Writes laufen über das zentrale Schreibtor (Verhalten unverändert).** Jeder Register-Write des Sungrow-EMS — Master und Slave, Leistung 13052, Befehl 13051, Modus 13050, Herzschlag 13080, die Rücknahmen im Not-Halt und beim Beenden sowie die manuelle Freigabe — geht jetzt im Legacy-Modus über das eine Schreibtor des Prozesses (`services/gate`), das seine Vorprüfungen (Not-Halt, Lese-Modus, Schreibfreigabe, Ziel) davor legt; der Not-Halt meldet sich zusätzlich beim Tor. Auf dem Draht, in den Rückgaben, im Log und in der Statuskachel ändert sich nichts: die bisherigen Prüfungen bleiben vorerst bestehen, und ein Paritätstest fährt Normalbetrieb, Not-Halt (auch mitten in der Schreibfolge), manuelle Freigabe, Lese-Modus, ungültige Konfiguration, nicht erkanntes Gerät, Modbus-Ausnahmen und das Beenden im Forced-Split über alten und neuen Weg mit identischem Ergebnis. Ein Strukturtest verbietet ab jetzt neue direkte Sungrow-Writes am Tor vorbei.
- **Abregelung, Einspeisegrenze 2706 und Nulleinspeisung laufen über das zentrale Schreibtor (Verhalten unverändert).** Die Abregel-Sequenzen (Fronius, Deye, Sungrow), die Victron-Register 2707/2708 samt MQTT-Brücke, die Einspeisegrenze 2706 und der Nulleinspeise- bzw. feste Einspeisedeckel (SunSpec WMaxLimPct) schreiben jetzt im Legacy-Modus über das eine Schreibtor des Prozesses (`services/gate`, Gerät `inverter`). Die bestehenden Prüfungen — Schreibsicherheit, Geräte-Erkennung, Not-Halt, Tagesbudget, Sicherung der Kundenwerte — entscheiden weiter vorher und wie bisher; das Tor bekommt je Write die passende Aktionsklasse und je Lauf eine Zulassung direkt nach der Not-Halt-Prüfung. So schreibt eine vor dem Not-Halt begonnene Folge wie bisher zu Ende und die eine Freigabe einer eigenen Sperre geht im Not-Halt durch, ein Befehl oder Lebenszeichen bleibt im Not-Halt gesperrt. Draht, Rückgaben, Log und Merker-Dateien sind laut Paritätsnachweis gegen den Stand davor gleich — auch für den Fall, dass eine Pflicht-Klasse in `policy.js` im Not-Halt wieder eingeschaltet wird.
- **Netz-Sollwert und die übrigen Steuerziele laufen über das zentrale Schreibtor (Verhalten unverändert).** Der zentrale Steuerpfad (`applyControlTarget`) schreibt jetzt im Legacy-Modus über das eine Schreibtor des Prozesses (`services/gate`, Gerät `inverter`): Victron-Netz-Sollwert 2716 samt Lebenszeichen, Ladestrom 2705, Entladegrenze 2704, Mindest-SoC 2901, Einspeisegrenze 2706 und die Register anderer Profile über Modbus, dieselben Ziele über die MQTT-Brücke (Venus) und das DVhub-MQTT-Schema mit Broker sowie die HTTP-Abholung ohne Broker (Loxone, `GET /api/integration/loxone`). Alle bisherigen Prüfungen — Schreibsicherheit, Geräte-Erkennung, Not-Halt, Grenzwerte, EEG-/§14a-Tor, Einspeise-Puffer, Netzstrom-Deckel, Peak Shaving, Netzanschluss, Entlade-Boden, 2716-Schutz, Unverändert/Lebenszeichen — entscheiden weiter vorher und wie bisher; das Tor bekommt je Write die Aktionsklasse (Befehl, Lebenszeichen, Schutz-Begrenzung aus § 51/SoC-Boden/§ 14a/Netzanschluss, Rücknahme) und je Aufruf eine Zulassung direkt nach der Not-Halt-Prüfung. Im Not-Halt gehen wie bisher nur die eine Rücknahme der Entladegrenze (Peak Shaving, Netzanschluss) und eine wieder eingeschaltete Pflicht-Klasse durch. Draht, Rückgaben (auch `ok` der HTTP-Abholung), Log, Telemetrie und Zustand sind laut Paritätsnachweis gegen den Stand davor gleich.
- **Zweite Victron-GX schreibt über das zentrale Schreibtor (Verhalten unverändert).** Der Netz-Sollwert 2716/2717 der zweiten GX am selben Netzanschluss (`services/multi-gx`, 5-s-Takt, die eine 0 beim Abschalten) geht jetzt im Legacy-Modus über das eine Schreibtor des Prozesses (Gerät `gx2`, eigener Modbus-Pool als Senke). Schalter, Beta-Freigabe und Not-Halt prüft der Takt weiter selbst direkt vor dem Write; Draht, Status, Log und Verfügbarkeits-Meldungen sind laut Paritätsnachweis gegen den Stand davor gleich — auch im gemeinsamen Protokoll mit der Hauptanlage.
- **Netzstrom im Akku: Entladen ins Haus verbraucht zuerst den Netzstrom, EOS-„Halten“ läuft auch während der Sperre (Entscheidung Christin 20.11.).** Bisher senkte jede Entladung den Netzstrom-Zähler nur anteilig: Steckten 2 kWh Netzstrom in einem Akku mit 40 kWh Inhalt, zählte von 1 kWh Entladung ins Haus nur ein Zwanzigstel (50 Wh) als Netzstrom. Auf einer Anlage stand die Einspeise-Sperre so seit dem 05.11. ohne Unterbrechung: In einer Nacht gingen 12,9 kWh aus dem Akku ins Haus, der Netzstrom im Akku sank nur von 2,29 auf 1,63 kWh. Jetzt gilt „Netzstrom zuerst ins Haus“: Was der Akku ins Haus abgibt, zählt voll als Netzstrom, bis keiner mehr drin ist. Gibt der Akku etwas ins Netz ab, kommt das zuerst aus dem PV-Teil seines Inhalts; als Netzstrom zählt es erst, wenn kein PV mehr im Akku ist. So wird rechnerisch nie Netzstrom verkauft, und die Sperre fällt, sobald so viel ins Haus entladen ist, wie Netzstrom im Akku steckt. Gehen Haus und Netz in derselben Messung, zählt zuerst das Haus. Ohne sicheren Ladestand oder ohne eingetragene Akkukapazität bucht DVhub wie bisher nichts ab; Kappung am Inhalt, Boden-Reset, Schwellen und die Spalten des Protokolls bleiben gleich. Die Live-Werte „Akku→Haus/Netz aus Netzstrom“ folgen derselben Regel. EOS-„Halten“ setzt DVhub während der Sperre nicht mehr aus (bisher M8: Eigenverbrauch statt Halten, damit der Netzstrom im Haus verbraucht wird). Beim Halten kommt die Last aus dem Netz, aus dem Akku fließt nichts ins Netz; die Sperre hat dabei nichts zu verhindern. Auf der Anlage oben war Halten deshalb seit Tagen wirkungslos. Der Hinweis „EOS-Halten ausgesetzt“ im Leitstand, die Protokollzeile `eos_grid_hold_suspended` und `eosGridShareSuspend` in `/api/status` entfallen. Die Sperre selbst bleibt: Negative Netz-Sollwerte werden weiter auf den PV-Überschuss gedeckelt, und EOS plant ohne Einspeisung aus dem Akku.
- **Sungrow: Puffer über der Geräte-Untergrenze steht standardmäßig auf 0 (M24).** Der Puffer hält nur beim Entladen. Steht der Akku still, sinkt der Ladestand durch den Eigenverbrauch des Wechselrichters trotzdem bis zur Geräte-Untergrenze; das sagt jetzt auch der Hilfetext. Wer einen eigenen Wert eingetragen hat, behält ihn. Der Leitstand zeigt bei Puffer 0 „Minimum-SoC 10 % (Gerät)“, mit Puffer „(Gerät 10 % + Puffer 1 %)“.
- **Alle Hersteller-Treiber im Stable-Kanal (Beta entfernt).** Sungrow SH Hybrid, Fronius GEN24, Deye LV-3ph, die Universal-MQTT-Bridge und das DVhub-MQTT-Schema (HA/Loxone) tragen kein `beta`-Flag mehr und erscheinen damit nicht nur im Bleeding-Edge-, sondern im normalen (Stable-)Update-Kanal im Hersteller-Dropdown. Die Funktions-Beta-Gates (Peak-Shaving, Multi-GX, MQTT-Gegenprüfung u. a.) bleiben unberührt.
- **Loxone und Home Assistant bekommen im Not-Halt auch das Direktvermarkter-Signal nicht mehr.** Bisher gaben `GET /api/integration/loxone` und `/api/integration/home-assistant` im Not-Halt und im Lese-Modus zwar keine Sollwerte mehr heraus, das Signal des Direktvermarkters (`dvControlValue`, `forcedOff`) aber weiter — eine Loxone- oder HA-Logik, die damit die PV selbst abregelt, steuerte so weiter, obwohl DVhub „aus“ ist. Jetzt stehen beide Werte dann auf `null` (wie bei ausgeschaltetem DVhub); nach dem Aufheben kommt wieder der aktuelle Wert. DVhub selbst behält den Zustand der Abregelung samt Ablaufzeit. Bei ungültiger Konfiguration läuft das Signal bewusst weiter: DVhub kann dann selbst nicht abregeln, die Weitergabe ist der einzige Weg, der Abregelung zu folgen. Die Datenfluss-Übersicht zeigt „nicht weitergereicht“ mit Grund. Unverändert bleiben die MQTT-Plan-Topics (`dvhub/optimizer/plan`, `…/current`, `…/next`): Sie laufen im Not-Halt weiter, sind aber nur Information und dürfen von Automationen nicht als Steuerbefehl benutzt werden (docs/MQTT-SCHEMA.md). Die Direktvermarkter-Schnittstelle selbst (Modbus-Server, `/dv/control-value`) ist nicht betroffen. Doku: docs/LOXONE.md A.4.
- **Bei ungültigem Herstellerprofil laufen die Not-Halt-Rücknahme und die manuelle Sungrow-Freigabe wieder.** Ist das Herstellerprofil kaputt, fehlt es oder ist es leer (`writeSafety.ok=false`, Grund `manufacturer_profile_error`), sperrte DVhub bisher jeden Write — auch die eine Rücknahme beim Not-Halt und die manuelle Zwangsfreigabe des Sungrow (`POST /api/sungrow/release`). Eine eigene Einspeise-Sperre blieb dann im Not-Halt stehen. Jetzt gehen genau diese beiden Aktionen durch — im zentralen Schreibtor und in den Prüfungen der Schreibwege —, aber nur mit festen Werten Richtung Grundzustand: im Not-Halt einmal die eigene Einspeise-Sperre frei (Victron 2707 = 1, 2708 = 0), den Nulleinspeise-Deckel ab (WMaxLim_Ena = 0) und den Sungrow zurück in Self-consumption (13051 = 0xCC, 13050 = 0); die manuelle Sungrow-Freigabe auch außerhalb des Not-Halts. Gesperrt bleiben Rücknahmen auf einen gespeicherten Wert (Entladegrenze 2704, Einspeisegrenze 2706, Abregel-Sequenzen): Ihre Umrechnung steht im Herstellerprofil, das gerade ungültig ist — bei Victron gälten ersatzweise Vorgaben, die für 2704 um den Faktor 10 abweichen. Ebenso gesperrt bleibt alles andere (Sollwerte, Lebenszeichen, Sperren, automatische Freigaben, das Zurückgeben beim Beenden); Min-SoC und Ladestrom werden nie zurückgesetzt. Bei einem anderen Hersteller als Victron hat ein ungültiges Profil gar keine Schreibadressen: Dann geht auch die Rücknahme ins Leere, statt an eine Victron-Adresse. Ganz gesperrt bleibt eine kaputte `config.json`: Dort gelten Vorgaben ohne Geräteadresse, ein Write ginge an DVhub selbst (localhost, Port 502 der Direktvermarkter-Schnittstelle).
- **Direktvermarkter-Schnittstelle (Modbus-Server): Im Not-Halt bekommen Schreibbefehle eine Fehlermeldung statt einer Bestätigung (Entscheidung Christin 20.11.).** Bisher bestätigte DVhub einen Schreibbefehl des Direktvermarkters auch im Not-Halt mit Erfolg und merkte sich den Zustand (`forcedOff`, LUOX-Vorgabe, Watchdog), obwohl es die Abregelung im Not-Halt nicht ausführt. Der Direktvermarkter hielt seinen Befehl damit für umgesetzt. Jetzt antwortet der Server im Not-Halt auf jeden schreibenden Funktionscode (5, 6, 15, 16, 22, 23) mit der Modbus-Ausnahme 0x04 (Server Device Failure) und übernimmt nichts: kein Register, keine Abregelung, keine Freigabe, keine LUOX-Vorgabe, kein Watchdog. Damit geben auch Loxone, Home Assistant und MQTT nichts davon weiter. Jede Ablehnung steht im Protokoll (`modbus_write_rejected_nothalt`, auch im DV-Signal-Protokoll unter Werkzeuge). Lesen (FC3, FC4) bleibt unverändert. Nach dem Not-Halt gilt wieder das normale Verhalten. Eine Abregelung, die vor dem Not-Halt kam, bleibt mit ihrer Ablaufzeit gespeichert; eine Freigabe im Not-Halt hebt sie nicht auf, bis der Direktvermarkter sie nach dem Not-Halt erneut sendet oder die Ablaufzeit endet.
- **Sungrow: Ein gefundener Modus 2 wird übernommen statt stehen gelassen (H-9, Entscheidung Christin 17.11., bestätigt 20.11.).** Bisher galt ein Modus 2 (Forced), den DVhub nicht nachweislich selbst gesetzt hatte, bei Forced-Steuerung als fremdes EMS: DVhub schrieb nichts, und der unbekannte Lade- oder Entladebefehl lief weiter (Feldfall 16.11.: Merker verloren, Wechselrichter rund 10 Minuten fest). Jetzt übernimmt DVhub den Modus 2 und fährt ihn als eigenen weiter. Den Besitz stellt DVhubs erster Write her: der eigene Befehl (13051), bei Laden und Entladen auch die Leistung (13052), auch wenn das Gerät schon dasselbe zeigt. So läuft nie ein unbekannter Gerätewert unter DVhubs Besitz weiter. Der Modus 13050 bleibt 2, es gibt keinen zusätzlichen Moduswrite. Min- und Max-SoC (13058/13059) und die Gerätegrenzen (33047/33048) schreibt DVhub weiterhin nie. Das gilt auch für den Slave: Er übernahm den Besitz bisher ohne Write, wenn sein Zustand im Rahmen der Schreibschwelle passte (M12); jetzt einmal mit DVhubs Befehl. Führt DVhub den Slave gerade nicht (Strategie „nur Master“, Slave-Fehler, Slave-Werte fehlen), setzt es einen Slave, der noch einen fremden Befehl fährt, vor der Übernahme des Masters einmal auf Stopp; lässt sich das nicht bestätigen, übernimmt DVhub den Master in diesem Takt nicht und versucht es im nächsten wieder. Ein Slave in Notladung wird nie kommandiert; dafür liest DVhub vorher seinen Betriebszustand am Gerät. Führt DVhub ihn danach nicht wieder (Strategie „nur Master“, keine Slave-Werte), wartet die Übernahme des Masters, bis die Notladung vorbei ist. Im Not-Halt übernimmt DVhub nichts, auch nicht, wenn der Not-Halt mitten in der Übernahme kommt; die Rücknahme nach einem Fehler im Zwei-WR-Betrieb fasst nur einen eigenen Master an. Ein übernommener Modus 2 wird beim Not-Halt wie jeder eigene einmal zurückgenommen (Slave 0xCC, Master 0xCC und Modus 0). Notausgang für einen ungewollten Modus 2 bleibt „Sungrow freigeben“ (H-7, auch im Not-Halt). Protokoll: `sungrow_ems_forced_adopted` (Warnung) mit gefundenem Zustand und geschriebenem Befehl. Fremd bleiben VPP (Modus 4) und ein fremdes External EMS (Modus 3). Bei External-Steuerung ändert sich nichts: Einen gefundenen Modus 2 verlässt DVhub dort wie bisher mit bekannten Writes (Rückgabe 0xCC und Modus 0 bzw. Eintritt in Modus 3). Außerdem beansprucht DVhub keinen Besitz mehr für einen Write, den der Lese-Modus oder das Schreibtor sicher gesperrt hat. Sonst stünde ein Merker für einen Betrieb, den DVhub nie gesetzt hat, und Außen-Wächter oder Stopp-Skript könnten darauf schreiben.

### Behoben
- Sungrow mit zwei Wechselrichtern: Solange der Ladestand eines Wechselrichters unsicher ist, entlädt und lädt DVhub diesen nicht mehr über den gehaltenen Wert, und der Entlade-Boden nimmt den niedrigeren Wert. Der Netzstrom-Zähler gleicht sich auch bei gleichbleibender Lesung an, wenn keine Energie fließt. Ohne neue Master-Lesung gibt es keinen falschen Alarm mehr (M37/M36, Codex-Gegenprüfung).

- **Sungrow mit zwei Wechselrichtern: eine falsche 0 vom Slave verfälscht den Ladestand nicht mehr (M37, Feld 02.12.2026).** Rund um einen Verbindungsabbruch meldete ein WR einmal 0 %. Das System-Mittel fiel von 95,8 auf 48,1 %, und der Netzstrom-Zähler buchte 3,9 kWh Netzstrom für immer als Verlust. Jetzt prüft DVhub den Ladestand je WR: Ein Sprung, den ein echter Akku nicht schafft (mehr als 3 Punkte plus 4 Punkte je Minute, höchstens 40), gilt nicht. Dann zählt der letzte geprüfte Wert, als unsicher markiert (`sungrow_soc_implausible` im Protokoll). Erst ein Wert, der 5 Lesungen über 5 Minuten stabil bleibt, gilt als echt. Bei unsicherem Ladestand kappt der Netzstrom-Zähler nicht.
- **Netzstrom-Zähler: fehlt der Slave, wird nicht mehr auf den Master-Akku gekappt (M37).** Bisher rechnete der Zähler bei nicht erreichbarem Slave nur mit Kapazität und Ladestand des Masters und buchte den Netzstrom im Slave-Akku als Verlust. Jetzt bleibt die Systemkapazität, der Ladestand gilt als unbekannt (Grund `second_inverter_missing`): keine Kappung, keine Abbuchung, die Sperre bleibt im Zweifel an.
- **Netzstrom-Zähler zählt verkauften Netzstrom bei gestuftem Ladestand richtig (M36, Feld 30.11.2026, Zählweise 2).** Der Akku-Inhalt wurde bei jeder geänderten Lesung neu aus dem Ladestand berechnet. Bei Ladeständen in Stufen (der Slave meldet ganze Prozent) wurde dabei verkaufter Netzstrom zu „Verlust“ und es entstand PV-Strom, der nie geladen wurde: Am 30.11. zählte DVhub 0,72 kWh statt mindestens 2,2 kWh verkauften Netzstrom. Jetzt wird der Inhalt durchgehend fortgeschrieben; Lesungen innerhalb von 1 % der Kapazität (mindestens 100 Wh) ändern ihn nicht, größere Abweichungen gleichen sich über 15 Minuten an, ab 5 % sofort. Am Entlade-Boden fällt der Netzstrom weiter sofort auf 0 (M21). Tageszeilen im Protokoll tragen jetzt `countVersion` (2); ältere Zeilen ohne das Feld stammen aus Zählweise 1 und werden nicht umgeschrieben, ein angefangener Tag aus Zählweise 1 bleibt so gekennzeichnet.
- **Messwerte gehen bei einer kurzen Datenbankstörung nicht mehr verloren (01.12.2026).** DVhub sammelt Messwerte bis zu 5 Minuten im RAM. Scheiterte das Speichern (z. B. Neustart der Datenbank), war das ganze Paket weg, auch für die Energiewerte. Jetzt bleibt es im RAM (höchstens 20.000 Werte) und DVhub versucht es alle 30 Sekunden noch einmal, beim Beenden sofort. Energie zählt dabei nicht doppelt. Ungültige Daten werden gemeldet und nicht wiederholt. Test: `runtime-performance-batch.test.js`.
- **Kleine Platten: alte Rohwerte lassen sich auch nach Monaten noch löschen (30.11.2026).** Die Speicherprofile „klein“ und „winzig“ legen Blöcke von 12 bzw. 6 Stunden an. Preise und importierte Altdaten bleiben für immer und wurden nach jedem Löschen wieder in so kleine Blöcke geschrieben, bei „winzig“ rund 1.460 im Jahr. Im Test mit einem Jahr Daten scheiterten dann das Löschen alter Rohwerte und lange Historien-Abfragen mit „out of shared memory“. Auf einem Gerät würde die Platte volllaufen. Jetzt kommen aufbewahrte Werte in gemeinsame 30-Tage-Blöcke (rund 12 im Jahr). Gelöscht wird in Portionen von höchstens 40 Blöcken, jede ganz oder gar nicht. Solange eine Portion umgeschrieben wird, warten andere Schreibzugriffe kurz, damit kein gleichzeitig importierter Wert verloren geht. Nur bei fast voller Platte wird wie bisher ohne diese Sperre erst gelöscht und dann zurückgeschrieben. Scheitert das, hört DVhub auf zu löschen. Die normale Blocklänge gilt auch nach einem Fehler weiter. Viele kleine Blöcke ohne feine Rohwerte, z. B. nach einem VRM-Import, legt DVhub höchstens einmal am Tag ohne Verlust zusammen, wenn sie älter als 30 Tage sind. Vor jeder Portion prüft es den freien Platz, danach komprimiert es die neuen Blöcke sofort wieder (nicht bei der Apache-Edition, die kann das nicht). Das wartet nicht auf die Nachrechnungen, das Löschen schon. **Grenzen:** Bei „klein“ bleiben Rohwerte 365 Tage, dort liegen also bis zu rund 730 kleine Blöcke. Ob das auf kleinen Geräten reicht, ist nicht getestet. Bei „groß“ und „mittel“ wird nichts zusammengelegt. Nur das Löschen im Notfall läuft auch dort in Portionen und schreibt Preise und Importe in 30-Tage-Blöcke.
- **Einstellungen: Überschriften der Dachflächen stehen wieder über den Werten (#35).** Überschrift und Zeilen sind getrennte Raster. Die Spalte für den X-Knopf war in der Überschrift leer und 0 px breit, und die Zahlenfelder (mindestens 88 px) waren breiter als ihre Spalten (80 px). Die Werte standen dadurch meist 41 px zu weit links. Jetzt haben beide dieselben festen Spalten, die Felder füllen sie aus, und Namen stehen linksbündig. Bis 800 px sind die Dachflächen zweizeilig, vorher nur bis 600 px: Bei 601 px lief die Seite seitlich über. Test: `settings-layout-r110.test.js`.
- **Fern-Support geht auch bei voller Platte auf (M31b, Feld 21.11.).** Für das Öffnen schreibt DVhub nichts mehr auf die Platte. Anfrage, Ablaufzeit, Zustand und Protokoll des Tunnels liegen jetzt im Arbeitsspeicher unter `/run/dvhub-support`. Lassen sich die vom Portal zugeteilten Ports nicht in `relay.json` speichern (Platte voll, Datei unlesbar oder gerade gesperrt), gelten sie bis zum Neustart der Box nur dort, im Docker-Container bis zum Neustart von DVhub. Host, Port und Benutzer des Relays kommen dann aus der Bereitstellung, nie aus der Anfrage des Portals. Ports gelten nur im Bereich des Relays. Das Portal schickt die Ports bei jedem Öffnen mit, nach einem Neustart fehlt also nichts. Freigabe durch den Kunden, Lizenz, Ablaufzeit, Schlüssel und Dateirechte werden geprüft wie bisher. Die Einrichtung legt den Ordner bei jedem Start an (`0700`, Dienstbenutzer), `/etc/tmpfiles.d/dvhub-support.conf` nach jedem Boot. Benutzt wird er nur, wenn er auf tmpfs liegt, dem Dienstbenutzer gehört, die Rechte `0700` hat und kein Verweis ist, sonst gilt wie bisher `support/`. Scheitert das Anlegen, startet DVhub trotzdem. Das Tunnel-Protokoll ist auf 64 KB begrenzt, und ein Schreibfehler beendet den Tunnel nicht mehr. Das Portal zeigt bei Erfolg „Ports nur bis zum Neustart der Box gespeichert“ mit dem Grund. Bei vollem Speicher steht dort „Speicher der Box voll“, bei vollem `/run` „Arbeitsspeicher-Bereich der Box voll“. Ein älterer Tunnel-Fehler steht jetzt mit dem Beginn des Versuchs da, nur bei älteren Boxen noch mit „Zeitpunkt unbekannt“. **Bewusst nicht gebaut:** eine Notreserve auf der Platte. Postgres würde den frei gewordenen Platz sofort wieder belegen, und der Tunnel braucht nur wenige KB im Arbeitsspeicher. **Grenzen:** Ist auch `/run` voll, bleibt der Tunnel zu, mit klarem Code. Eine ältere Version findet nach einem Rückweg einen gerade offenen Tunnel nicht und zeigt ihn als geschlossen an. Schließen geht dort trotzdem, flüchtige Ports gehen verloren.
- **Fern-Support: eine volle Platte löscht die Relay-Einstellungen nicht mehr (M31a, Feld 21.11.).** Beide Einrichtungswege (nativ und Docker) schrieben `support/relay.json` bei jedem Start direkt neu. War die Platte voll, war die Datei danach leer. Die zugeteilten Ports fehlten, und der Fern-Support ließ sich nicht öffnen. In Docker brach außerdem der Start ab, und der Container startete immer wieder neu. Jetzt wird die Datei nur bei einer Änderung geschrieben, und zwar über eine Zwischendatei. Schlägt das Schreiben fehl, bleibt die alte unverändert. Ist sie leer oder kaputt, baut DVhub sie mit den mitgelieferten Relay-Angaben neu auf, sobald das Schreiben geht. Neue Ports kommen nur vom Portal, sie werden nie geraten. Eine Datei, die sich nicht lesen lässt, wird nie überschrieben. Einrichtung und DVhub schreiben nur noch nacheinander (Sperre auf dem Ordner `support/`). In Docker startet DVhub jetzt auch, wenn die Einrichtung des Fern-Supports scheitert. Der SSH-Zugang für den Support bleibt dann aus: Er wird nur freigegeben, wenn jede Prüfung beim Start geklappt hat. Ist die Config nicht lesbar, legt DVhub keinen Support-Login an. **Grenzen:** Fehlen die Ports und ist die Platte voll, lässt sich der Fern-Support weiterhin nicht öffnen. Nativ kann er auch mit gültigen Ports scheitern, solange die Platte voll ist. Versionen vor dieser Änderung kennen die Sperre nicht. Beim normalen Update schreiben alte und neue Version trotzdem nicht gleichzeitig: Solange DVhub läuft, lässt die neue Einrichtung die Datei in Ruhe und prüft sie erst beim Neustart. Geht man auf eine ältere Version zurück, kann deren Einrichtung gleichzeitig mit dem noch laufenden DVhub schreiben. Dabei können neu zugeteilte Ports wie bisher verloren gehen, sie kommen beim nächsten Öffnen über das Portal zurück. Fehlt auf dem Gerät das Programm `flock`, startet DVhub trotzdem, auch Updates laufen weiter. `relay.json` wird dann aber nicht geändert. In Docker bleibt außerdem der SSH-Zugang für den Support aus.
- **Installateursportal: Fehler kommen auch bei voller Platte weiter an (M31a).** Konnte DVhub seinen Stand zum Portal nicht speichern, schickte es immer wieder dieselben höchstens 300 Fehler, neuere kamen nicht an. Jetzt merkt sich DVhub den vom Portal bestätigten Stand zusätzlich im Speicher, aber nur für genau diese Kopplung und Anlage. Er rückt nur mit einer Bestätigung vor. Nach einem Neustart gilt wieder der gespeicherte Stand, dann können Fehler doppelt gesendet werden. Früher gelöscht wird weiterhin nur nach dem gespeicherten Stand. **Auch behoben:** Nach einer neuen Datenbank konnten Fehler als bestätigt gelten, die das Portal nie gespeichert hatte. Liegt die Bestätigung über der höchsten vorhandenen Fehlernummer, gilt nichts als bestätigt, und DVhub sendet alles neu. **Grenzen:** Ist die neue Datenbank schon über dem alten Stand, erkennt DVhub das so nicht. Das gilt auch, wenn die Datenbank oder das Portal aus einer alten Sicherung wiederhergestellt wurde. Und wie bisher fasst die Aufbewahrung Fehler nach 60 Tagen zusammen und löscht die einzelnen Einträge, auch wenn das Portal sie noch nicht bestätigt hat. Dafür sind zwei eigene Änderungen geplant.
- **Installateursportal: zeigt zu jeder Antwort den Befehl und den Grund (M31a).** Bisher stand im Portal nicht, welcher Befehl zu einer Antwort gehörte, und der Grund fehlte. Jetzt stehen dort Befehl, Uhrzeit und bei Fehlern des Fern-Supports ein verständlicher Grund, zum Beispiel „Kein Platz auf der Box oder keine weiteren Dateien möglich“. Antworten und Fehler des Fern-Supports enthalten nur noch feste Codes und bei Erfolg das Ende des Zugangs. Freie Fehlertexte mit Pfaden oder Adressen werden dafür nicht mehr gesendet oder angezeigt. Gespeicherte alte Texte entfernt das Portal bei der nächsten Meldung der Anlage. Einträge, die vorher im Fehlerprotokoll gelandet sind, bleiben dort unverändert. Bei einem älteren Tunnel-Fehler steht jetzt „Zeitpunkt unbekannt“. Er sieht nicht mehr aus wie ein neuer Fehler.
- **Börsenautomatik verliert keine Pläne und Regeln von Hand mehr (29.11.2026).** Die Kleine Börsenautomatik las die Regelliste, wartete auf ihre Rechnung und schrieb danach den alten Stand zurück. Änderte sich in dieser Zeit etwas, ging es verloren: Ein neuer Plan wurde durch den alten ersetzt, eine neue Regel von Hand verschwand, eine gelöschte kam zurück. Das stand danach auch auf der Platte. Am längsten war die Lücke, wenn DVhub den MILP-Löser zum ersten Mal lud. Sehr kurz gab es sie auch mit geladenem Löser und mit Greedy. Jetzt lädt DVhub zuerst den Löser. Danach laufen Plansperre, Rechnung, Tausch der eigenen Regeln und Speichern in einem Schritt, mit den dann aktuellen Regeln, Einstellungen, Preisen und der aktuellen Uhrzeit. Bis dahin gelten die bisherigen Regeln. Gleichzeitige Rechnungen laden den Löser nur einmal. Beginnt beim Laden ein Not-Halt, setzt dieser Aufruf keine Regeln, auch wenn der Not-Halt schon wieder vorbei ist. Ein erzwungenes Neuplanen wird einmal nachgeholt, sobald der Not-Halt vorbei ist, sofern die Automatik dann noch eingeschaltet ist. Sonst ist das Verhalten im Not-Halt unverändert, ebenso die Rangfolge der Regeln.
- **Scheitert das Speichern der Regeln, holt DVhub es nach (29.11.2026).** Ließen sich die Zeitplan- oder Planregeln nicht speichern, etwa bei voller Platte, blieb der alte Stand auf der Platte, bis wieder etwas anderes Regeln speicherte. Nach einem Neustart galt dann der alte Stand. Jetzt versucht es DVhub in jedem Regeltakt höchstens einmal mit den dann aktuellen Regeln, bis es klappt. Einstellungen (`config.json`) schreibt es dabei nicht, und jede Störung steht nur einmal im Protokoll. **Grenze:** Geht das Speichern bis zum Neustart nicht oder stürzt DVhub vor dem nächsten Regeltakt ab, gilt nach dem Start trotzdem der zuletzt gespeicherte Stand. Auch direkt nach dem Speichern kann ein Stromausfall die letzte Änderung kosten, weil DVhub die Datei wie bisher nicht sofort auf die Karte zwingt (kein `fsync`).
- **Sungrow Forced-Betrieb: Ein laufendes DVhub behält den Forced-Betrieb, wenn nur der Datenordner nicht beschreibbar ist, z. B. bei voller Platte (M30).** Der Box-Watchdog nimmt den Forced-Betrieb zurück, wenn DVhubs Lebenszeichen 120 s alt ist. Es lag nur im Datenordner. War die Platte voll, veraltete es, und der Watchdog nahm den Forced-Betrieb auch einem laufenden DVhub weg. Das ist im Test nachgestellt; ob es die Ursache der Sperre „Wiedereintritt zu oft“ am 21.11.2026 war, ist nicht belegt. DVhub schreibt das Lebenszeichen jetzt zusätzlich nach `/run/dvhub-sungrow` (Arbeitsspeicher). Der alte Pfad bleibt unverändert und wird zuerst geschrieben; ältere Versionen brauchen ihn auch beim Rückweg. Der Watchdog nimmt das jüngere der beiden Lebenszeichen. Nach `/run` schreibt DVhub nur, wenn es regulär schreiben darf (kein Lese-Modus, kein Not-Halt, Freigabe offen). Hängt DVhub wirklich und steht sein Besitz-Merker auf der Platte, nimmt der Watchdog weiter nach 120 s plus Timer-Takt zurück. Befehle an die Wechselrichter und der Not-Halt bleiben unverändert, einzustellen ist nichts.
  - **Ordner:** Der Watchdog (root) legt ihn an, auch schon vor dem Dienststart, und stellt ihn jede Minute wieder her. Der Besitzer kommt aus der echten DVhub-Unit. Angefasst wird nur ein echter Ordner von root oder diesem Nutzer, nie ein Verweis und nie rekursiv; er ist nie für alle beschreibbar. Passt etwas nicht (z. B. `DynamicUser`, unbekannter Nutzer, anderer Besitzer des Datenordners), zählt wie bisher nur der alte Pfad, und der Grund steht einmal im Journal. DVhub startet in jedem Fall.
  - **13050-Tageszähler:** DVhub speichert ihn bei jedem gezählten Moduswechsel zusätzlich in `/run/dvhub-sungrow`. Passt er nicht auf die Platte, bleibt er so über einen Dienst-Neustart erhalten, und DVhub versucht alle 60 s, ihn dort zu speichern. Beim Start zählt je Register der höhere Stand, wenn Systemstart, Verbindung und Tag übereinstimmen. Befehle an den Wechselrichter löst das nicht aus. Bei External EMS bleibt das Tagesbudget so auch bei voller Platte über einen Dienst-Neustart wirksam, sofern `/run` beschreibbar ist.
  - **Zähler des zweiten Wechselrichters (M37 Punkt 3, Feld 02.12.):** Der Slave las beim Start die 13050-Zählerdatei des Masters, weil seine Merker-Datei im selben Ordner liegt. Er zeigte deshalb dessen Moduswechsel (z. B. 29, Budget −9), obwohl er 13050 nicht schreibt. Jetzt führt nur der Master die Datei und ihren Spiegel in `/run`, der Slave zählt nur im Speicher. Das Budget im Forced mode ändert das nicht.
  - **Hinweis, wenn das Lebenszeichen nicht geschrieben werden kann:** Lässt es sich weder im Datenordner noch in `/run` schreiben, nimmt der Watchdog auch ein laufendes DVhub nach 120 s zurück. DVhub zeigt dann nach 60 s einen roten Systemhinweis mit Uhrzeit und schreibt das Fehlerereignis `sungrow_ems_heartbeat_write_failed` (alle 15 min wiederholt, kommt ins Installateursportal). Klappt es wieder, verschwindet der Hinweis, und es steht einmal `sungrow_ems_heartbeat_write_recovered` im Protokoll. Scheitert nur `/run`, kommt höchstens alle 15 min `sungrow_ems_heartbeat_run_error`. Ohne eingerichteten Watchdog gibt es den Hinweis nicht.
  - **Rücknahmen des Watchdogs sind in DVhub sichtbar:** Der Watchdog legt jede Rücknahme in `/run/dvhub-sungrow-watchdog/releases.json` ab, vor dem ersten Befehl an den Wechselrichter und danach mit dem Ergebnis (die letzten 20). Scheitert das Ablegen, nimmt er trotzdem zurück. DVhub liest die Liste alle 15 s und sofort, wenn es Modus 0 bemerkt, und meldet jede Rücknahme als `sungrow_watchdog_release` mit Alter des Lebenszeichens. Abgeliefert ist sie erst, wenn der Eintrag in der Datenbank steht, sonst versucht DVhub es alle 60 s erneut; doppelte Meldungen sind an der `id` erkennbar. Nach einem Neustart der Box ist die Liste leer, dann bleibt nur das Journal des Watchdogs.
  - **Hinweis nach einer Rücknahme:** roter Systemhinweis mit Uhrzeit und Alter des Lebenszeichens, bis DVhub den Forced mode wieder bestätigt fährt, danach 24 h gelb Ein Neustart von DVhub ändert daran nichts (Zustand in `/run`), ein Neustart der Box schon.
  - **Ursache beim Wiedereintritt:** `sungrow_ems_reentry` und `sungrow_ems_reentry_rate` nennen jetzt die Ursache: „vom Box-Watchdog zurückgenommen“ (passende Rücknahme mit geklapptem Modus-Write nach DVhubs letzter Bestätigung), „vermutlich vom Box-Watchdog“ (nur begonnen oder gescheitert) oder „Ursache unbekannt“. Die Sperre nennt die Aufteilung der letzten Stunde, gesperrte Takte eigens. „Fällt von selbst zurück“ steht dort nicht mehr. Grenze, Zählung und Wiedereintritt sind unverändert (gesperrte Takte zählen weiter mit).
  - **Installateursportal:** Rücknahmen (`sungrow_watchdog_release`) gehen jede in den Fehlerweg ans Portal, Wiedereintritte (`sungrow_ems_reentry`, `…_rate`) gedrosselt: die erste sofort, danach höchstens alle 15 min je Ereignis, mit der Zahl der dazwischen nur lokal protokollierten. Nur diese neuen Zeilen tragen `payload.portal = 1`; ältere Zeilen dieser Namen bleiben lokal und werden nicht gebündelt oder gelöscht (gegen echtes PostgreSQL geprüft). Ist die Datenbank eingeschaltet, aber nicht erreichbar, gilt eine Rücknahme nicht als gemeldet; DVhub versucht es weiter. Der kompakte Portalstatus trägt `sungrowForcedGuard` (Fassung 1, ohne Adressen, mit dem Zeitpunkt des Stands); das Portal zeigt daraus eine Zeile „Sungrow Forced-Schutz“, nie „OK“, und markiert einen Stand älter als 5 min als veraltet. Unbekannte Fassungen verwirft der Portal-Server.
  - **Nur nativ mit eingerichtetem Watchdog:** Docker und Installationen in LXC haben weiterhin keinen Box-Watchdog.
  - **Gewollt später bei voller Platte:** Nach einem echten Hänger gilt dort jetzt die volle Frist. Die Rücknahme kann bis zu 120 s später kommen als bisher, weil der Watchdog vorher auch ein laufendes DVhub zurücknahm. Ist der Datenordner beschreibbar, kommt sie nie später als bisher.
  - **Bekannte Grenzen: Eine volle Platte ist damit nicht vollständig abgesichert.**
    - **Besitz-Merker bei voller Platte:** Passt der Merker beim Eintritt in den Forced-Betrieb nicht auf die Platte, merkt DVhub sich den Besitz zusätzlich in `/run/dvhub-sungrow`, aber erst, wenn es Modus 2 nach dem eigenen Write am Gerät zurückgelesen hat. Der Eintrag gilt nur für genau diesen Prozess (PID und Startzeit), denselben Systemstart und dieselbe Verbindung. Hängt DVhub danach, nimmt der Watchdog nach 120 s plus Timer-Takt zurück. Den Merker auf der Platte versucht DVhub alle 60 s neu zu schreiben, solange es regulär schreiben darf. Bei voller Platte und ohne Merker auf der Platte bleiben drei Lücken:
      1. DVhub schreibt Modus 2 und hängt, bevor das Gerät ihn bestätigt hat. Dann gibt es keinen Eintrag, und der Watchdog nimmt nicht zurück.
      2. **DVhub stürzt ab:** `ExecStopPost` liest den Eintrag nicht und nimmt nie zurück, auch der Watchdog nicht, weil der Prozess nicht mehr lebt. Schutz gibt es erst wieder, wenn DVhub startet und Modus 2 übernimmt (H-9).
      3. Die Box startet neu, und `/run` ist leer. Auch dann schützt erst die Übernahme nach dem Start.
      Endet der Besitz, löscht DVhub seinen eigenen Eintrag; Einträge anderer oder beendeter Prozesse fasst niemand an. Musste der Watchdog den Ordner gerade reparieren (Rechte oder Besitzer), zählen Einträge in diesem Lauf nicht, weil DVhub dort vielleicht nicht löschen konnte. Eine Rücknahme nach einem Hänger kann dann einen Lauf (60 s) später kommen.
    - Ist weder `/run` noch der Datenordner beschreibbar, kann der Watchdog auch ein laufendes DVhub zurücknehmen. Das gilt ebenso, wenn der Ordner in `/run` nicht nutzbar ist und gleichzeitig die Platte voll ist.
    - Beim Rückweg auf eine ältere Version mit voller Platte kann deren Watchdog ein laufendes DVhub zurücknehmen.
    - Alte Lebenszeichen ohne Start-Kennung (bis v1.0.11), deren Zeit in der Zukunft liegt, können wie bisher einen Hänger verdecken. Die Vorgabe „eine alte Datei verdeckt nie einen Hänger“ ist dafür nicht erfüllt. Mit einer strengeren Regel könnte der Watchdog während eines Updates ein noch laufendes altes DVhub zurücknehmen.
    - Nutzen DVhub und Watchdog verschiedene Datenordner, findet der Watchdog wie bisher keinen Merker und nimmt nichts zurück. Liegt dort noch ein alter Merker, kann er ein laufendes DVhub zurücknehmen. Das gilt auch, wenn bei voller Platte das Ziel eines Verweises auf den Datenordner gewechselt hat.
    - Eine zweite Instanz im Lese-Modus mit demselben Datenordner frischt wie bisher das Lebenszeichen am alten Pfad auf und kann so einen Hänger verdecken. In `/run` geht das nicht.
    - Startet die Box neu, während die Platte voll ist, kann der 13050-Zähler verloren gehen. Bei External EMS sind dann nach jedem solchen Neustart am selben Tag bis zu 20 weitere vom Budget begrenzte Moduswechsel möglich. Im Forced mode ist das Budget derzeit nur eine Anzeige. Moduswechsel durch Watchdog und `ExecStopPost` zählt weiterhin niemand.
- **Marktprämie: Fehlende Werte zählen nicht mehr als 0 ct (M34).** Fehlte ein anzulegender Wert (AW) oder ein Marktwert, konnte DVhub mit 0 ct rechnen. Beim Abruf aus direkten Quellen, auch bei einem Ausfall von dvhub.online, konnte eine 0 sogar den richtigen laufenden Jahresmarktwert überschreiben. **Das kann sich ändern:** (1) Im Jahresmodus kann die angezeigte **Jahresprämie niedriger werden**, weil sie bisher den vollen AW enthalten konnte (Beispiel: AW 7, laufender Marktwert 5,784 → 1,22 statt 7 ct/kWh). (2) Ist der Aufschlag der Marktprämie für EOS eingeschaltet, kann er **sinken oder entfallen**, wenn der Jahresmarktwert des Vorjahres fehlt (bisher voller AW). Dadurch kann sich der **EOS-Plan ändern**. Fehlt der AW für den Monat der Inbetriebnahme, bleibt er jetzt unbekannt. Bisher rechnete die „Überschuss-Einspeisung“ dann mit −0,40 ct/kWh. **Alte Nullen:** Eine früher gespeicherte 0 gilt als fehlend, DVhub fragt sie höchstens einmal am Tag nach. Nennen netztransparenz oder dvhub.online für einen Monat oder dvhub.online für den laufenden Jahreswert wirklich 0, speichert DVhub das als bestätigt. Der Wert gilt dann und wird nicht wegen der 0 erneut abgefragt. Bei Energy-Charts und beim daraus übernommenen Jahreswert von dvhub.online gilt 0 weiter als fehlend.
- **Prognose: Der zweite Sungrow-Wechselrichter zählt nur einmal (M34).** Mit eingetragener PV am zweiten Wechselrichter rechnete DVhub in zwei Fällen doppelt: bei Dachflächen, wenn die Einstellung nicht auf „detailed“ stand, und bei festen PV-Anlagen ohne „Gesamt kWp“. Im Beispiel nutzt DVhub jetzt 24,2 statt 36,08 kWp. Davon abhängige PV-Prognosen können deutlich sinken (bei reinem kWp-Bezug um rund 33 %), auch der EOS-Plan kann sich ändern.
- **Marktprämie: eine Rechnung für alle Anzeigen, nie negativ (M34).** Bisher rechneten die linke Karte, „Tatsächlich (DV)“ und „Gesamteinnahmen“ der Historie teils verschieden. Der Browser holte dafür sogar die Jahresansicht ein zweites Mal und überschrieb die Zahl des Servers. Jetzt rechnet nur noch der Server, einmal je Zeitraum (`services/market-premium.js`), und alle Anzeigen, Zeilen und Diagramme, die Familienansicht und die Apps zeigen dieselbe Zahl. **Das kann sich ändern:** (1) **Keine negative Prämie mehr:** Liegt der Marktwert über dem anzulegenden Wert, ist die Prämie 0 statt negativ, je Anlage und Abrechnungszeitraum (EEG Anlage 1 Nr. 3.1.2 und 4.1.2 Satz 2). Beispiele: Monatsmodus, AW 7, Oktober-Marktwert 13,39 ct, 100 kWh → 0,00 € statt −6,39 €. Zwei Monate mit je 100 kWh, AW 7, Marktwerte 5 und 13,39 → 2,00 € statt −4,39 €. Zwei Anlagen mit je 10 kWp, AW 8 und 5, Marktwert 6, 1000 kWh → 10,00 € statt 5,00 €. (2) **Jahresmodus:** Alle Zeilen und Ansichten nutzen den Jahresmarktwert, bisher nutzten Zeilen und Wochen den Monatswert. Fehlt der amtliche Wert, gilt der laufende Wert von dvhub.online, als „vorläufig“ mit der Zahl der Monate gekennzeichnet. Beispiel: November, AW 7, laufend 5,784 ct → 1,216 ct (angezeigt 1,22), 83,69 kWh → 1,02 €, überall gleich. Ein Wert eines anderen Jahres wird nie verwendet. (3) **Monatsmodus:** Fehlt der Monatswert noch, gilt vorläufig der Jahreswert. (4) **Ohne laufenden Wert** (Preisquelle „Öffentlich“ oder dvhub.online nicht erreichbar) ersetzt DVhub ihn vorläufig durch die gespeicherten Monatswerte, gewichtet mit der gesetzlichen Monatstabelle aus § 51a Abs. 2 EEG. Bisher wurde mit der eigenen Einspeisung gewichtet, deshalb kann sich die Zahl leicht ändern. Nachgerechnet trifft das die amtlichen Werte gut, zum Beispiel für 2025 4,66 statt 4,508 ct. Ein vergangenes Jahr ohne amtlichen Wert bekommt so eine vorläufige Prämie statt keiner. (5) **„Alle“ und Wochen über Neujahr** rechnen jedes Jahr mit seinen eigenen Marktwerten. (6) Gerechnet wird mit den genauen Werten, gerundet erst zur Anzeige. **Unverändert:** Für 2012 bis 07/2014 und 01. bis 07/2021 ist die Null-Grenze oder die Formel nicht belegt. Dort rechnet DVhub wie bisher und kennzeichnet den Zeitraum als „nicht geprüft“ (`meta.marketPremium.unchecked`). Im Jahresmodus gilt das für das ganze Jahr. Ohne Inbetriebnahme oder AW bleibt die Prämie leer, der Marktwert ist trotzdem sichtbar und der Grund steht dabei (`meta.marketPremium.reason`, z. B. `commissioning_missing`). Der EOS-Aufschlag ändert sich nicht, er nutzt weiter den amtlichen Vorjahreswert und ist nie negativ. Die Zwischenspeicher der Jahresansicht bleiben gültig, weil die Prämie erst nach dem Laden der Summen gerechnet wird. Tests: `market-premium.test.js`, `market-premium-history.test.js`, EOS-Fälle in `eos-forecast-bridge.test.js`.
- **Inbetriebnahme in „Meine Anlage“, Marktwert-Modus nur noch einmal (M34).** Die Inbetriebnahme steht jetzt in „Meine Anlage → PV-Anlage“ neben „Gesamt kWp“, ohne Klick sichtbar, mit dem Hinweis, wofür DVhub sie braucht. Wer nur das Datum einträgt, bekommt eine Anlage, die ihre Größe immer aus „Meine Anlage“ nimmt (z. B. 24,2 kWp bei zwei Sungrow-Wechselrichtern, nie 36,08). Das Feld ist freiwillig, ohne Datum lässt sich speichern. Feste Anlagen aus früheren Versionen bleiben unverändert und stehen als Liste direkt unter der Karte. Bei genau einer festen Anlage gibt es „Aus Meine Anlage übernehmen“, vorher steht alte und neue Größe da (z. B. 24,2 kWp → 24,2 kWp). „Weitere PV-Anlage mit anderer Inbetriebnahme“ macht aus der Verknüpfung zwei feste Anlagen. Ändert sich die Größe einer verknüpften Anlage, fragt DVhub nach: „24,2 → 30 kWp: Ist das ein Zubau mit eigener Inbetriebnahme?“ Bei „Ja, Zubau“ entstehen 24,2 und 5,8 kWp, die zweite braucht ihr Datum. Bei „Nein, nur korrigiert“ rechnet die Prämie mit 30 kWp, auch für frühere Zeiträume. Bis zur Antwort bleibt die Prämie bei 24,2 kWp. Wurde die Liste in einer älteren Version geändert, gilt sie bis zur Antwort, und DVhub zeigt beide Stände. „Strompreise → Marktprämie“ behält Marktwert-Modus, Quelle, anzulegenden Wert von Hand und DV-Kosten und zeigt die Anlage als Zeile („24,2 kWp · Inbetriebnahme fehlt“ mit Link „In Meine Anlage eintragen“). Der Marktwert-Modus stand bisher zweimal da. Beim Speichern gewann die Auswahl der Anlagenliste, eine Änderung nur im Feld ging verloren. Jetzt gibt es ihn einmal. Links und die Suche springen zum Datumsfeld (`settings.html#plant/inbetriebnahme`). Der Hinweis zu den anzulegenden Werten sagt zuerst, warum sie noch nicht gebraucht werden („weil die Inbetriebnahme fehlt“). Auf älteren DVhub-Versionen gelten nur die früheren `pvPlants`: Marktprämie, § 51 und ein eingeschalteter EOS-Aufschlag für eine neu eingetragene Anlage fehlen dort bis zum erneuten Update, die Angaben bleiben gespeichert.
- **Historie: „—“ und ein Grund statt „0,00 €“, Kennzeichnung „vorläufig“ (M34).** Die Seite zeigt nur noch die Zahlen des Servers und lädt die Jahresansicht nicht mehr ein zweites Mal. Fehlt etwas, steht der Grund an der Stelle des Betrags: „Inbetriebnahme fehlt“ (mit Link „In Meine Anlage eintragen“), „kein Wert für 05/2024“, „Marktwert noch nicht veröffentlicht“. Die Volleinspeisung ohne anzulegenden Wert zeigt „Inbetriebnahme fehlt“ statt 0,00 €. Ein vorläufiger Marktwert trägt den Hinweis „Vorläufig: laufender Jahresmarktwert (10 Monate)“ unter der Karte, die Bezeichnung bleibt kurz („Jahresmarktwert“). Beträge mit Einheit brechen nicht mehr um (vorher z. B. „57,02“ und „€“ in zwei Zeilen). Ungeprüfte Zeiträume (2012 bis 07/2014, 01. bis 07/2021) tragen einen Hinweis. Die Familienansicht holt Monat und Jahr nach einer Änderung an Anlagen, Marktwert-Modus oder anzulegendem Wert beim nächsten Takt (höchstens 1 min) neu, statt bis zu 10 min den alten Stand zu zeigen. „Alle“ lädt Marktwerte nur für Jahre mit Daten. Ein laufender Jahresmarktwert von 0 oder darunter gilt als Wert und nicht als „fehlt“. Fehlt ein Wert (Inbetriebnahme, Anlagengröße, anzulegender Wert, Marktwert), steht in den Zellen ein neutrales „—“, die Marktprämie ist dann nicht grün; der Grund steht genau einmal im Hinweis darunter, bei fehlender Inbetriebnahme mit dem Link „In Meine Anlage eintragen“.
- **Fernsupport und Updates trotz zu großer Anlage (Christin 29.11.2026).** War Pro nur gesperrt, weil die Anlage größer ist als die Lizenz, lehnten Installateurs-Portal und DVhub auch „Fern-Support öffnen“ und „Updates prüfen“ ab. Ein Kunde mit gültiger Lizenz bekam so keine Hilfe. Jetzt reicht dafür eine gültige Lizenz. DVhub prüft sie wie für Pro (aktiv, Signatur, nicht an eine andere Box gebunden oder von dort kopiert, Online-Prüfung nicht zu alt), nur ohne die Größenregeln für eingetragene kWp und gemessene PV-Leistung. Das gilt auch für den direkten Zugang über `/api/installer/*`: Support-Tunnel, Update-Suche und „Update einspielen“ (weiter nur mit eigener Freigabe des Kunden). EOS, Steuerung, DV-Schnittstelle, Live-Werte, Historie und Tagesberichte bleiben gesperrt. Alle Freigaben des Kunden gelten unverändert, und ohne gültige Lizenz bleibt alles gesperrt wie bisher. DVhub meldet dem Portal dafür `supportEligible`. Fehlt das Feld bei einer älteren Box ohne aktives Pro, erklärt das Portal, dass DVhub zuerst direkt auf der Box aktualisiert werden muss. Portal und Einstellungen sagen jetzt auch, was bei einer zu großen Anlage noch geht.
- **Lizenz: Für die Anlagengröße zählt nur die Zahl vor dem Komma (Christin 29.11.2026).** Bisher passten Anlagen zwischen 24 und 25 kWp in keine Abo-Stufe: Pro XS endet bei 24 kWp, Pro XL beginnt bei 25 kWp. Eine Anlage mit 24,2 kWp verlor mit Pro XS sofort EOS und Steuerung. Jetzt gelten 24,2 und 24,99 kWp als 24, 25 kWp bleibt 25. Das gilt für alle Stufen, für die Pro-Freigabe, die Hinweise in den Einstellungen und beim Speichern sowie für Anzeige, Prognose und EOS-Planung (dort wird eine passende Anlage nicht mehr gekappt). Das Installateur-Portal prüft genauso und behält bei der Anlagengröße zwei Nachkommastellen (vorher wurde aus 24,99 dort 25,0). Rechenreste beim Zusammenzählen mehrerer PV-Felder verschieben die Grenze nicht. Die Prüfung der gemessenen PV-Spitze bleibt gleich.
- **EOS-Plan: „Halten“ heißt jetzt „Eigenverbrauch“, echtes Akku-Halten ist eigens benannt.** Die Plan-Vorschau (Einstellungen → DV-EOS, Familienansicht, App) nannte Slots ohne Netzbezug und ohne Einspeisung „Halten“. Dort versorgt aber der Akku das Haus und der SoC fällt (Prod 24.11.: 16:30–00:00 kein Netzbezug, Akku 69 % → 50 %) — das ist Eigenverbrauch und heißt jetzt so (`zeitplanLabel` „Eigenverbrauch“, `zeitplanAction` bleibt `hold`). Slots, in denen EOS den Akku wirklich hält (Entladen verboten, kein Netzladen, `batteryHold`), standen bisher als „Netzbezug“ da; sie heißen jetzt „Akku halten (Netz deckt Last)“ bzw. ohne nennenswerten Bezug „Akku halten“ (`zeitplanAction` `battery_hold`). „Netzbezug“ bleibt für Bezug bei erlaubtem Entladen (z. B. leerer Akku). Die Familienansicht zeigte eine EOS-Halte-Regel (`closedLoopHold`) außerdem als „Netzladen“; sie heißt jetzt ebenfalls „Akku halten (Netz deckt Last)“. Nur Beschriftung — gesteuert wird unverändert.
- **Platz-Wache: Notfall-Löschen nur mit Ersatz je Reihe.** Scheiterte bei „kritisch“ das Verdichten, galt jede 15-min-Zeile einer Viertelstunde als Ersatz für alle Rohwerte darin — auf einer aufgerüsteten Box mit vollständiger Energie-Tabelle, aber noch nicht nachgefüllten Datenstufen wären Spannungen, Netzphasen usw. ohne Ersatz gelöscht worden. Jetzt braucht jede Reihe ihren eigenen 15-min-Wert (bzw. ihren Energie-Slot); fehlt er, bleibt der Tag stehen und die Wache meldet das laut.
- **MPPT-Reihen nach einem Lesefehler.** Nach einem gescheiterten M160-Lesen behielt die Anzeige die alten String-Leistungen, die Telemetrie schrieb sie aber als neue Messung weiter (Energie je String wuchs). Jetzt werden `pv_mppt_*` nur mit frischer Lesung (höchstens 90 s, kein Fehler) geloggt; im getrennten Betrieb (Runtime-Worker) zeigt `/api/pv-strings/mppt` die Live-Werte aus dem Worker.
- **Datenstufen: Rückfüllung komprimiert selbst.** Die Rückfüllung alter Rohwerte schrieb die 1-min-Werte in unkomprimierte Blöcke, die erst die Kompressions-Regel (alle 12 h) packte — bei langem Altbestand mehrere GB auf Zeit. Jetzt komprimiert jeder Lauf die fertigen Blöcke, die die Regel ohnehin komprimieren würde (nur Community-TimescaleDB).
- **iPhone-App: Wechsel der Anlage während eines Abrufs.** Ein Abruf, der noch für die vorher gewählte Anlage lief, schrieb deren Stand in Widgets und Kontrollzentrum; er wird jetzt verworfen.
- **EEBUS-Failsafe (§14a) und Wallbox-Status laufen nach einem Sprung der Systemzeit richtig weiter (24.11., A28).** Die Failsafe-Dauer (z. B. 2 h), die 120-s-Frist ohne Heartbeat bis zum Failsafe, die Init-Frist und die Prüfung, ob eine Grenze der Steuerbox nach dem Failsafe-Beginn kam, rechneten mit der Systemuhr. Nach einem Sprung vorwärts (NTP, Hand-Einstellung) endete ein Failsafe vorzeitig und ein kurzer Heartbeat-Aussetzer galt sofort als Ausfall. Nach einem Rücksprung kam der Failsafe um die Sprungweite zu spät, dauerte entsprechend länger, und eine alte Grenze von vor dem Failsafe beendete ihn, sobald der Heartbeat zurückkam. Ebenso galt der Status einer direkt angebundenen Wallbox (90 s Frische, genutzt vom Netzanschluss-Wächter) nach einem Rücksprung zu lange als frisch. Jetzt misst DVhub diese Zeiten im laufenden Prozess monoton. Ein nach einem Neustart wiederhergestellter Failsafe wird wie bisher mit der Systemzeit geprüft und läuft danach monoton weiter. Angezeigte und gespeicherte Zeitpunkte bleiben Systemzeit. Ohne Uhrsprung ändert sich nichts.
- **Sungrow mit zwei Wechselrichtern: „Liefert nicht“ und die gemessene Lieferfähigkeit laufen nach einem Sprung der Systemzeit richtig weiter (Entscheidung Christin 24.11., A27).** Liefert ein WR seinen Anteil nicht, gibt DVhub ihn nach etwa 10 s an den anderen und probiert nach 60 s erneut; liefert er bestätigt weniger als befohlen, rechnet die Aufteilung mit dem Gemessenen. Diese Erkennung rechnete Befehlszeit, Messzeit, Einschwingzeit (1,5 s), Erkennungs- und Bestätigungsdauer, Probe-Frist und Verfall mit der Systemuhr. Nach einem Rücksprung (NTP, Hand-Einstellung) galt jede neue Messung als „vor dem Befehl“ und wurde nicht beurteilt; ein hängender WR behielt seinen Anteil um die Sprungweite länger, bei 3 h also drei Stunden, und eine laufende Probe-Frist verlängerte sich ebenso. Nach einem Sprung vorwärts begann die Messung neu. Jetzt misst DVhub diese Zeiten mit der monotonen Uhr, die Messzeit kommt aus dem monotonen Stempel von Poller und Begleitdienst (A24). Ohne Uhrsprung ändert sich nichts. Keine neuen Writes, keine Registeränderung.
- **Die übrigen Frische-Prüfungen, Fristen und Takte laufen nach einem Sprung der Systemzeit richtig weiter (Entscheidung Christin 24.11., A26).** Viele Stellen rechneten das Alter eines Messwerts, eine Frist oder einen Takt noch mit der Systemuhr. Sprang sie (NTP, Hand-Einstellung, Board ohne Hardware-Uhr), stimmten diese Zeiten um die Sprungweite nicht. Jetzt messen sie die Laufzeit des Prozesses, bei Messwerten mit dem monotonen Stempel des Erzeugers (A24). Betroffen waren:
  - **Netzstrom-Zähler:** Der Zählschritt rechnete die Zeit seit der letzten Abfrage mit der Systemuhr. Nach einem Sprung vorwärts buchte er bis zu 60 s Netzladung, die es nicht gab, nach einem Rücksprung verschluckte er einen Schritt. Auch die Frische der Akkuwerte, das Fenster der Netzladung und der Einspeise-Deckel bei gesperrtem Akku (Empfangsalter der MQTT-Werte) rechnen jetzt monoton.
  - **Keepalive des Netz-Sollwerts:** Nach einem Rücksprung schrieb DVhub denselben Sollwert um die Sprungweite nicht neu. Bei Register 2716 mit Venus-Watchdog hätte der Multi dann in Passthru fallen können. Nach einem Sprung vorwärts kam der Keepalive vorzeitig.
  - **Netzanschluss-Wächter:** Alter der Victron-Grenze 2714, der Phasenspannung, des Zählers, der Akkuwerte, der evcc-Antwort und des letzten Sollwerts, die Reihenfolge Rücklesung ↔ eigener Write der Entladegrenze, Ablauf der Akku-Hilfe-Anforderungen (§14a, EOS-Schwelle; auch mit `untilMs`), Wiederholung des Zurückschreibens, EOS-Abgleich und Rückfalltakt. `assist.since` und die Zeiten der Anforderungen bleiben Systemzeit.
  - **Einfrier-Wächter und Kreuzprobe MQTT ↔ Modbus:** Nach einem Sprung vorwärts konnten 30 s gleicher Werte als „eingefroren“ gelten, nach einem Rücksprung blieb das Erkennen um die Sprungweite aus. Zurückdatierte Stempel tragen jetzt die monotone Zeit des Ankers. Die Kreuzprobe misst Empfangsalter und Dauer eines Widerspruchs monoton.
  - **my-PV-Heizstab:** Regeltakt (sonst schaltet der Power-Timeout des Geräts ab), Lesetakt im Not-Halt, Wartezeit auf das Auto, Energie-Zeitschritt und Alter der Zählerwerte.
  - **TeslaMate und Lastbereinigung:** Live empfangene Felder tragen eine monotone Marke. Vorher galten nach einem Rücksprung frische Ladedaten drei Stunden lang als ungültig. Aus der Datenbank geladene Werte prüft DVhub wie bisher mit der Systemzeit.
  - **Historie:** „Messwert veraltet“ einer Live-Probe (`liveSnapshotStale`) und der Probenabstand (`resolution_seconds`) rechnen monoton. Nach einem Sprung vorwärts hätte eine einzelne Probe sonst Stunden gezählt. Die Zeit der Probe bleibt Systemzeit.
  - **Datenfluss-Anzeige:** Das Alter der Messpunkte stimmt nach einem Sprung.
  - **Halte- und Deckel-Signale** („EOS Akku halten“, Deckel von Peak Shaving und Netzanschluss) tragen eine monotone Marke, der Entlade-Wächter prüft ihre Frische damit (vorher Systemzeit, siehe A23 b).
  - **Zwischenspeicher:** MQTT-Alarmwerte und MQTT-Netzspannung, die Netzspannungs-Abfrage (Lesetakt und Suche des Netzzählers setzten nach einem Rücksprung aus), Neuverbinden bei stehendem Abo, Wiederholtakte der SunSpec-Suche und der Sungrow-Kennung, Rücklese-Prüfung (`controlWriteVerify`, Mindestabstand), Wartezeit nach gescheiterter DV-Freigabe und die 15 min des LUOX-Watchdogs bei einer Vorgabe nach dem Watchdog-Schreiben.
  Alle Zeitpunkte in Anzeige, Status, Protokoll, Datenbank und API bleiben Systemzeit. Die monotone Zeit wird nie gespeichert und gilt nur im laufenden Prozess. Ohne monotone Marke (nach einem Neustart, bei einem fremden Erzeuger, im Web-Prozess) gilt wie bisher die Systemzeit. Ohne Uhrsprung ändert sich nichts. Neue Schreibbefehle gibt es keine, Not-Halt und Register bleiben unverändert.
- **Messwerte tragen beim Erzeugen zusätzlich einen monotonen Zeitstempel; Frische und Reihenfolge überstehen einen Sprung der Systemzeit (Entscheidung Christin 23.11., A24).** Bisher bekam jeder Messwert nur die Uhrzeit der Systemuhr. Wer prüfte, ob ein Wert frisch ist oder ob er nach DVhubs eigenem Schreibbefehl kam, verglich deshalb Uhrzeit mit Uhrzeit – nach einem Sprung der Systemzeit (NTP, Hand-Einstellung, Board ohne Hardware-Uhr) konnte das falsch ausgehen. Jetzt merken sich der Poller (jeder Messpunkt, Zähler, abgeleitete Hauslast), der MQTT-Eingang (Empfang jeder Nachricht, auch HTTP-Push von Home Assistant/Loxone), der Begleitdienst des zweiten Sungrow-WR, der Schreibpfad und die Rücklesung von Peak Shaving zusätzlich die Laufzeit des Prozesses. Damit rechnen: die Frische der Messwerte (alle Hersteller; u. a. Entlade-Boden, Nulleinspeisung, Einspeise-Deckel des Netzstrom-Zählers), die Frische des MQTT-Zwischenspeichers, „Zähler frisch“ der Nulleinspeisung und der Einspeisegrenze, die Frische des zweiten Sungrow-WR, die Übergabe am Entlade-Boden an Akku 2 (Sperre bzw. Zurückschreiben gilt erst mit einem Messwert, der nach dem Schreiben empfangen wurde), der Entlade-Wächter (eigene Rücklesung gegen Poll-Punkt und Peak Shaving), Peak Shaving (ob eine gelesene Entladegrenze nach der eigenen Freigabe kam, also eine Änderung von außen ist), die Rücklese-Prüfung über MQTT und das Lease des Direktvermarkters (Plexlog-Lease und LUOX-Watchdog laufen nach ihrer Restzeit ab). Vorher konnte nach einem Rücksprung ein 0-Wert, der vor dem Sperr-Write im MQTT-Zwischenspeicher lag, die Sperre von Akku 1 bestätigen, obwohl sie nicht angekommen war; stehende Werte galten um die Sprungweite länger als frisch, und eine DV-Abregelung lief um die Sprungweite länger. Nach einem Sprung vorwärts verfielen frische Werte, Bestätigungen blieben aus, und eine DV-Abregelung endete vor ihrer Frist. Uhrzeiten in Anzeige, Status, Protokoll, Datenbank und API bleiben unverändert Systemzeit; die monotone Zeit ist unsichtbar, wird nie gespeichert und gilt nur im laufenden Prozess. Ohne monotonen Stempel (z. B. nach einem Neustart oder bei einem fremden Erzeuger) gilt wie bisher die Systemzeit. Im Normalbetrieb ändert sich nichts. Nebenbei misst der Poller den Lesetakt einzelner Punkte (`pollEveryMs`, z. B. Netzanschluss-Grenze 2714) und die Rückkehr vom Ersatzregister des Zählers monoton.

- **Platz-Wache: Boxen ohne Kompression laufen nicht mehr still voll (Christin 23.11., S12/S13).** Auf der Apache-Edition von TimescaleDB brach die Platz-Wache beim Komprimieren mit „compress_chunk is not supported under the current apache license“ ab: Sie löschte bei wenig Platz keine alten 5-s-Rohwerte und zeigte keinen Hinweis. Genau die Box, deren Datenbank am schnellsten wächst, blieb so ohne Warnung (Kundenfall: 12-GB-Platte voll). Jetzt komprimiert die Wache nur, wo es geht, und fängt Fehler einzeln ab; Löschstufe und Hinweis laufen immer. Alte Rohwerte entfernt sie auch unter Apache blockweise mit `drop_chunks`, ohne TimescaleDB wie bisher in Portionen. Preise, importierte Altdaten, Nicht-Live-Reihen und 15-min-Werte bleiben wie bisher. Neu ist der rote Hinweis **„Datenbank ohne Kompression“**, unabhängig vom freien Platz: wenn TimescaleDB fehlt, die Apache-Edition läuft, die Kompression ausgeschaltet oder nicht eingeplant ist, der Kompressions-Job seit Tagen scheitert oder das Komprimieren scheitert. Er erklärt, dass die Datenbank dann um etwa 110–230 MB pro Tag wächst, dass DVhub bei jedem Update und Neustart den Wechsel auf die Community-Edition versucht, nennt den letzten gescheiterten Versuch und verweist auf den Support. Das Ergebnis der TimescaleDB-Einstellung beim Start (`tuneTimescale`) wird nicht mehr verschluckt. Der Hinweis geht als Eintrag `storage_compression_failed` auch ans Installateur-Portal (bei jeder Änderung, sonst einmal am Tag). Die Karte „Datenbank-Engine“ in den Einstellungen zeigt nicht mehr grün „aktuell“, wenn nicht komprimiert wird, sondern rot mit Edition und „Kompression: an/aus“. `GET /api/storage/status` liefert zusätzlich `compression` und `timescaleTuning`, auch im getrennten Betrieb mit Runtime-Worker (Stand und Hinweise kommen über den Schnappschuss in den Web-Prozess). Ein pausierter Kompressions-Job zählt nicht als eingerichtet; ein gescheitertes Komprimieren verfällt, sobald wieder genug Platz ist. Rote Systemhinweise (`severity: "error"`) stehen im Leitstand vor den gelben, ein kritisch voller Speicher ist jetzt auch rot.
- **TimescaleDB-Nachrüstung meldet den Apache-Rückfall (S12 a1).** `timescale-provision.sh` versucht bei jedem Update und DVhub-Start erneut, auf die Community-Edition zu wechseln. Klappte das nicht und blieb die Apache-Edition, stand in `timescale-status.json` trotzdem „ok“. Jetzt steht dort `provision.result: "apache"` mit dem Grund (z. B. „packagecloud hat keine TimescaleDB-Pakete für debian forky“, „Community-Paket nicht herunterladbar“). Bleibt die Box ganz ohne TimescaleDB, scheitert der Postgres-Neustart oder fehlt das Konfigurationsverzeichnis, steht dort `failed` mit Grund. DVhub zeigt beides im roten Hinweis und auf der Karte. Der nächtliche Paket-Timer nimmt den Apache-Vermerk weg, sobald die Community-Edition läuft.
- **Migration 018: Größenangaben im Kommentar berichtigt.** „~50 KB pro Woche, 24.000:1“ war um den Faktor ~1000 zu optimistisch. Gemessen auf Prod sind es roh ~220 MB und komprimiert ~7,5 MB pro Tag (~29:1). Nur der Kommentar ist geändert; Migrationen werden über die Versionsnummer geführt, keine Box führt 018 deshalb erneut aus.
- **Sungrow: Die übrigen Zeitgeber der Akkusteuerung laufen nach einem Sprung der Systemzeit richtig weiter (Entscheidung Christin 23.11., A22).** Diese Zeiten rechneten mit der Wanduhr und wurden durch einen Sprung der Systemzeit (NTP, Hand-Einstellung) um die Sprungweite länger oder kürzer: das Alter des Sollwerts (Standard 120 s, danach Eigenverbrauch), die Herzschlag-Lücke im External-Betrieb, die Überbrückung mit Akku 0 W (15 min), die gemessene Zeit bis zum geräteeigenen Rückfall, die Wiedereintritts-Sperre nach einem Rückfall (10 s) samt Abkühlung nach mehr als 3 Rückfällen je Minute, das Leistungs-Lebenszeichen 13052, die Begrenzung auf 6 Wiedereintritte je Stunde im Forced-Betrieb und die Wartephase vor dem Eintritt (Warnung alle 15 min, neue Lage nach 5 min Pause). Nach einem Rücksprung um 60 Minuten galt etwa ein alter Sollwert eine Stunde länger, und ein Rückfall sperrte den Wiedereintritt eine Stunde lang. Nach einem Sprung vorwärts verfiel der Sollwert sofort und DVhub meldete eine Herzschlag-Lücke, die es nicht gab. Jetzt misst DVhub alle diese Zeiten mit derselben monotonen Uhr wie die Frist „Master allein“. Der Sollwert trägt keinen eigenen Zeitstempel; maßgeblich ist seine Empfangszeit im Aktuator. Status, Protokoll und Anzeige (`sungrowEms.target.at`, `lastHeartbeatAt`, `decision.since`) bleiben Wanduhrzeit.
- **Sungrow: Regeltakt und Lebenszeichen für den Box-Watchdog laufen nach einem Sprung der Systemzeit weiter (Entscheidung Christin 23.11., A21).** Der Takt, in dem DVhub bei gleichbleibendem Sollwert nachregelt (im Forced- und External-Betrieb höchstens alle 5 s, sonst `regulateEveryMs`), und die 5-s-Drossel der Lebenszeichen-Datei des Forced-Betriebs rechneten mit der Wanduhr. Sprang die Systemzeit zurück (NTP, Hand-Einstellung), regelte DVhub um die Sprungweite nicht nach, bei 60 Minuten also eine Stunde lang: kein Auffrischen, kein External-Herzschlag, die Lebenszeichen-Datei blieb alt. Nach einem Sprung vorwärts kam der Takt vorzeitig. Beides misst DVhub jetzt mit derselben monotonen Uhr wie die Frist „Master allein“, für alle Steuerwege (Forced und External, ein oder zwei Wechselrichter). In der Lebenszeichen-Datei steht weiter die Wanduhrzeit.
- **Sungrow: Der Gerätezustand des Masters wird nach einem Sprung der Systemzeit wieder im Lesetakt gelesen (Entscheidung Christin 23.11., A17).** DVhub merkt sich Modus, Befehl und Leistung des Masters (13050–13052) und liest sie spätestens nach `deviceRecheckMs` (Standard 60 s) neu, damit ein WR-Neustart oder ein Eingriff per App auffällt. Dieser Lesetakt rechnete mit der Wanduhr: Sprang die Systemzeit zurück (NTP, Hand-Einstellung), las DVhub den Master um die Sprungweite länger nicht neu, bei 60 Minuten also eine Stunde lang; nach einem Sprung vorwärts las er vorzeitig. Jetzt misst DVhub den Lesetakt mit derselben monotonen Uhr wie die Frist „Master allein“. Die Zeit im Status (`sungrowEms.device.at`) bleibt Wanduhrzeit.
- **Einstellungen: Grundgebühr eines Preis-Zeitraums ging beim Speichern verloren** (Codex 0e8cff4c). Der Zeitraum wird beim Speichern neu aufgebaut; `baseFeeEurMonth` bleibt jetzt erhalten, leer fällt weg.
- **Historie: Ø Bezugspreis über den Zeitraum bei kleinem Netzbezug.** Der mengengewichtete Ø wurde aus schon gerundeten Summen gerechnet: 0,054 kWh zu 30 ct ergaben 32,40 ct, unter 0,005 kWh gar keinen Ø. Jetzt aus den ungerundeten Summen (gilt auch für den Ø Börsenpreis der Zeilen).
- **Sungrow mit zwei Wechselrichtern: Ein gefundener Modus 2 läuft nicht mehr weiter, wenn der External-Eintritt wartet (Codex-Review 21.11.).** Ist External EMS eingestellt und steht der Master schon in Modus 2 (von einem anderen System, der App oder einem früheren Lauf), behandelte DVhub das wie einen Eintritt aus Modus 0. War der nicht geführte Slave dabei nicht auf Stopp bestätigt (nicht erreichbar, Notladung), wartete DVhub mit dem Eintritt, und der gefundene Lade- oder Entladebefehl des Masters lief ohne Ende weiter; im Status stand trotzdem Eigenverbrauch. Modus 2 hat keinen geräteeigenen Rückfall. Jetzt verlässt DVhub einen solchen Modus vor dem Warten mit bekannten Writes (Befehl Stopp, Modus 0), wie beim gewöhnlichen External-Eintritt, und tritt ein, sobald der Slave bestätigt ist. Das gilt mit Aufteilung und ohne Slave-Werte. Im Not-Halt schreibt DVhub weiterhin nichts. Außerdem gilt ein bestätigter Slave-Stopp nicht mehr, sobald DVhub den Slave unter einem fremden EMS (VPP) sieht: Bisher blieb die alte Bestätigung stehen, danach galt das 60-s-Intervall, und ein späterer Lesefehler zählte als „zuletzt Stopp“. Gab das VPP ab, bevor der Slave wieder lesbar war, konnte sein Befehl unbegrenzt neben dem Master laufen. Den fremd gesteuerten Slave schreibt DVhub weiterhin nicht. Protokoll: `sungrow_ems_slave_unconfirmed_stepback` mit `foundMode`.
- **§14a und Netzanschluss: Ein ungültiger Preset-Name fällt sicher auf die Vorgabe zurück.** Die Vorrang-Einstellung (`paragraph14a.priorityPreset`) und die Reihenfolge beim Zurücknehmen (`gridConnection.order`) wurden in einer Tabelle nachgeschlagen, die über den JavaScript-Prototyp auch Namen wie `constructor` oder `toString` „kannte“. Dann war die Vorrangliste bzw. Reihenfolge keine Liste, und die Zuteilung bzw. der Netzanschluss-Wächter scheiterte später mit einem Fehler. Ein Wert in Listenform wie `["heater_first"]` traf das Preset, blieb aber als Liste stehen. Jetzt zählen nur die echten Preset-Namen, und nur als Text; alles andere ergibt wie bisher die Vorgabe (Wärmepumpe zuerst bzw. Wallbox zuerst). Die auf der Einstellungsseite wählbaren Werte waren nicht betroffen.
- **§14a: Ein von Hand eingetragenes Gerät mit der ID `__proto__` hebt die Wallbox-Grenze nicht mehr auf (Entscheidung Christin 21.11.).** Die Geräte-IDs kommen auch über `PUT /api/p14a/devices`. DVhub schrieb Zuteilung, Reservierung und Anzeige mit der ID als Schlüssel in gewöhnliche Objekte. Bei der ID `__proto__` verschwand der Eintrag: Die Nennleistung eines solchen EMS-Geräts wurde nicht reserviert, das freie Budget wurde dadurch ungültig (NaN), kein steuerbares Gerät bekam einen Anteil, und die Wallbox stand ohne §14a-Grenze. Bei einer ID wie `constructor` ohne Reservierung zeigte die Geräteliste eine Funktion statt „keine“. Jetzt setzt DVhub eigene Einträge und liest nur eigene; für gewöhnliche IDs bleibt alles gleich.
- **Weitere Nachschlage-Tabellen nehmen nur ihre eigenen Einträge.** Dieselbe Lücke steckte an sieben Stellen, an denen eine Eingabe von außen als Schlüssel dient: Ein MQTT-Befehl `<prefix>/cmd/constructor` ging als Akku-Sollwert mit einer Funktion als Ziel an die Steuerung (die ihn als ungültiges Ziel ablehnte). Ein HTTP-Push-Feld `toString` wurde als Wert ohne Eingang angenommen statt als „unbekanntes Feld“ gemeldet. Ein TeslaMate-Topic `…/constructor` warf im Nachrichten-Handler einen Fehler. Ein Benachrichtigungs-Anbieter `constructor` in der Konfiguration wurde als Fabrik aufgerufen. Der pvnode-Plan `constructor` ergab einen Abfragetakt NaN und kein Kontingent. Der LUOX-Server `constructor` ergab eine Funktion als Adresse. Ein EOS-Prognose-Import `…/import/constructor` im Fernbetrieb legte einen Eintrag mit einer Funktion als Spalte an. Jetzt gilt überall: nur eigene Einträge, nur Texte, sonst wie bei einem unbekannten Wert. Die pvnode-Anzeige „Nowcast enthalten“ nimmt den Plan jetzt wie der Abruf selbst (Groß- und Kleinschreibung egal).
- **Sungrow mit zwei Wechselrichtern: Beim Eintritt des Masters wird kein alter Slave-Befehl mehr wirksam (Entscheidung Christin 21.11.).** Der Slave folgt dem Modus des Masters. Steht der Master in Modus 0 (Eigenverbrauch), ruht der Befehl im Slave (13051/13052). Tritt DVhub aus Modus 0 in den Steuermodus ein (13050 = 2 bzw. 3, auch der Wiedereintritt nach einem Neustart des Wechselrichters), wirkte dieser Befehl wieder. Führte DVhub den Slave dabei nicht selbst (Strategie „nur Master“, Slave-Fehler, keine Slave-Werte), lief ein alter Lade- oder Entladebefehl unbeaufsichtigt neben dem vollen Master-Anteil weiter, etwa einer aus der App oder aus einem früheren Lauf. Jetzt setzt DVhub einen solchen Slave vor dem Eintritt auf Stopp (nur 13051 = 0xCC) und liest das zurück. Steht er schon auf Stopp, wird nichts geschrieben. Lässt sich der Stopp nicht bestätigen, tritt DVhub in diesem Takt nicht ein: Der Master bleibt in Modus 0, der Sollwert bleibt, der nächste Takt versucht es wieder. Ein Slave in Notladung bekommt keinen Write; führt DVhub ihn danach nicht wieder, wartet der Eintritt bis nach der Notladung. Führt DVhub den Slave im selben Takt mit eigenem Anteil, ändert sich nichts. Neu ist dadurch: Ein Slave-Lesefehler genau im Eintrittstakt verschiebt den Eintritt, statt den Master allein eintreten zu lassen. Im laufenden Betrieb übernimmt der Master bei einem Slave-Fehler weiter den Anteil. Ist der zweite Wechselrichter dauerhaft nicht erreichbar, tritt DVhub nicht ein, bis er wieder antwortet oder aus der Einstellung entfernt ist. Dasselbe gilt im laufenden Betrieb: Hört DVhub auf, den Slave zu führen (Slave-Werte fallen weg, die Richtung wechselt auf „nur Master“, die Strategie wird umgestellt), und ist sein Stopp nicht bestätigt (etwa weil der Master bei Notladung des Slave mit führender Strategie eintrat, oder nach einem Neustart), setzt DVhub ihn jetzt auf Stopp. Gelingt das nicht, tritt der Master in Modus 0 zurück (0xCC und Modus 0), bis der Stopp bestätigt ist; der Sollwert bleibt. In Notladung bekommt der Slave keinen Write, und der Master tritt deshalb nicht zurück; DVhub stoppt den Slave nach der Notladung. Ein bestätigter Stopp gilt, bis DVhub dem Slave wieder einen Befehl gibt; führt DVhub den Slave nicht, liest es ihn im Lesetakt des Masters (60 s) nach (13000 und 13050–13052, zwei Anfragen je Minute) und stoppt einen inzwischen gesetzten Befehl, etwa aus der App, nach denselben Regeln. Ist der Slave dabei nicht lesbar, steuert der Master weiter. Den Betriebszustand 13000 liest DVhub mit derselben Wiederholung wie die EMS-Register, damit ein einzelner Lesefehler keinen Rücktritt auslöst. Der Merker lebt bewusst nur im Speicher: Nach einem Neustart prüft DVhub den Slave neu und tritt lieber zurück, als einen unbekannten Slave mitlaufen zu lassen. Für einen Slave mit DVhubs eigenem Befehl bleibt die bisherige Rücknahme zuständig (ein Slave-Fehler wirft nicht beide in Modus 0). Diese Rücknahme läuft bei fehlenden Slave-Werten jetzt auch bei External-Steuerung, nicht nur im Forced mode. Steht der Slave unter einem fremden EMS (VPP), fasst DVhub ihn weiterhin nicht an und steuert den Master allein (Meldung `sungrow_ems_slave_foreign`). Während des Wartens liest DVhub Master und Slave nur im gewöhnlichen Takt (Slave nach einem Fehlschlag frühestens nach 10 s wieder), und eine gescheiterte Rücknahme wird im selben Takt nicht wiederholt. Im Not-Halt gibt es weder Eintritt noch Slave-Write. 13050 am Slave, Min- und Max-SoC (13058/13059) und die Gerätegrenzen (33047/33048) schreibt DVhub weiterhin nie. Protokoll (je Warnung): `sungrow_ems_entry_slave_stopped` und `sungrow_ems_running_slave_stopped` (Befehl im Betrieb gefunden und gestoppt) höchstens einmal je gestopptem Befehl (scheitert die Rücklesung, keine Meldung); `sungrow_ems_entry_deferred` und `sungrow_ems_slave_unconfirmed_stepback` beim ersten Mal, bei neuem Grund und danach alle 15 Minuten, solange es wartet, statt eines `control_write_error` bei jeder Auswertung. Im Status steht das Warten unter `sungrowEms.decision` (Grund `entry_slave_unconfirmed`, seit `since`) und `sungrowEms.error`. `sungrow_ems_reentry` erscheint erst, wenn der Wiedereintritt geschrieben ist, und `sungrow_ems_split_slave_fallback` sagt nur dann „der Master steuert weiter“, wenn er es tut.
- **TimescaleDB (native Installation): DVhub wählt das Community-Paket, das zur installierten PostgreSQL-Version passt.** Timescale liefert jede Version in mehreren Bauten, je einen pro PostgreSQL-Unterversion (zum Beispiel für 18.6 und für 18.7). apt nimmt immer den höchsten Bau. Hat die Distribution die neuere PostgreSQL-Version noch nicht, ließ sich das Paket nicht installieren, und DVhub fiel auf das Apache-Paket ohne Komprimierung zurück (Ubuntu 26.04 seit 19.11.2026). Einrichtung, Nachrüstung und Paketpflege wählen jetzt den neuesten Bau, den die installierte PostgreSQL-Version erfüllt, und gehen dabei nie über die Version hinaus, die apt nach den Regeln der Box vorsieht. Einen Bau, den der Betreiber per apt-Pin mit negativer Priorität sperrt, wählen sie nie, denn eine ausdrücklich genannte Version installiert apt auch dann. Außerdem fragt die Einrichtung apt jetzt sprachunabhängig ab: Auf einer Box mit deutscher Systemsprache erkannte sie das Community-Paket bisher nicht und nahm das Apache-Paket.
- **Anzulegende Werte: Fehlt dem Stand von dvhub.online der Monat einer eingetragenen Anlage, sieht die Box zusätzlich direkt bei der Bundesnetzagentur nach.** Bisher nahm die Box einen gültigen, aber noch nicht aktuellen Stand von dvhub.online an und versuchte den direkten Weg nie. Eine Anlage mit Inbetriebnahme nach dem letzten Monat dieses Stands blieb dann ohne anzulegenden Wert, auch wenn die Bundesnetzagentur ihn schon veröffentlicht hatte. Jetzt fragt die Box in diesem Fall höchstens einmal am Tag zusätzlich direkt nach und übernimmt den Stand nur, wenn er weiter reicht.
- **Keine Prognose-Fehlerzeile mehr direkt nach dem Start (N2, Feld).** Kurz nach jedem Start stand einmal „forecast_historic_query_error: Cannot read properties of null (reading 'query')“ im Protokoll, in derselben Sekunde „vrm_forecast_persist_error“. Die Datenbank ist dann schon verbunden, der Prognose-Speicher aber erst, wenn der Prognose-Dienst startet. Kam in diesem Moment eine Anfrage an `/api/forecast` (Leitstand, Integration), las DVhub die frühere Prognose und spiegelte die VRM-Prognose über den noch nicht verbundenen Speicher. Jetzt wartet beides, bis der Speicher bereit ist. Die Antwort in diesem Moment hat noch keine frühere Prognose (wie bisher im Fehlerfall), die nächste Anfrage liefert sie, und der VRM-Spiegel folgt beim nächsten Lesen.
- **Sungrow mit zwei Wechselrichtern: Die Kachel zeigt den echten Takt des Slave (N3, Feld).** Beim Slave stand ein eigener „Regelzyklus“, den es nicht gibt: Der Wert kam aus einer Rechnung, die nichts taktet (im Feld meldete `/api/status` für den Slave 5000 ms). DVhub kommandiert den Slave in jeder Runde des Masters mit, sein Regelzyklus ist also der des Masters. Seine Messwerte (Ladestand, Akku, PV) liest DVhub aber nur alle 5 Sekunden. Die Kachel nennt jetzt beides, etwa „Regelzyklus 1000 ms (Master-Takt) · Lesetakt 5000 ms“. `sungrowEmsSlave.regulateEveryMs` in `/api/status` meldet jetzt den Master-Takt, neu ist `regulateFollowsMaster` (Slave `true`, Master `false`). Der Browser lädt die geänderte Kachel-Datei neu (neuer Cache-Schlüssel).
- **Sungrow: Eine gescheiterte „Sungrow freigeben“-Aktion wird wiederholt, bis sie klappt.** Schlug die manuelle Freigabe fehl (Modbus-Zeitüberschreitung, nur halb angekommen, nicht bestätigt), vergaß DVhub trotzdem, dass es den Zwangsbetrieb (Modus 2) selbst gesetzt hatte: Der Wechselrichter lief mit dem letzten Lade-/Entladebefehl weiter, DVhub hielt den eigenen Modus für ein fremdes EMS und schrieb nichts mehr, und auch Not-Halt, geordnetes Beenden, das Stopp-Skript und der Box-Watchdog nahmen ihn nicht mehr zurück. Jetzt bleibt die Freigabe als Auftrag stehen: DVhub behält den Betrieb als eigenen, regelt bis zur Bestätigung nicht weiter und wiederholt dieselbe Freigabe (Stopp an beide Wechselrichter, Master in Modus 0) im üblichen Regeltakt — nach drei Fehlschlägen in Folge alle 5 Minuten, wie bei der Freigabe nach „Abregelung testen“; ein erneuter Knopfdruck versucht es sofort. Das gilt auch im Not-Halt (nur diese Freigabe, sonst nichts). Meldet der Wechselrichter einen Fehler, hat den Wert aber übernommen, zählt das als erledigt. Kachel und Protokoll zeigen „Freigabe gescheitert, wird wiederholt“ und danach „Freigabe erledigt“, bei zwei Wechselrichtern je Master und Slave. Ein Modus, den nicht DVhub gesetzt hat (fremdes EMS, VPP), wird nicht wiederholt angefasst. DVhub schreibt dabei nur Befehl und Modus (13051/13050), nie Min-/Max-SoC oder Ladestrom. Vor jeder automatischen Wiederholung liest DVhub den Wechselrichter frisch: Hat inzwischen ein anderes System übernommen (VPP, fremdes EMS — beim Slave auch, wenn am Master ein anderes System steuert) oder hat der Not-Halt einen fremden Modus erkannt, verwirft DVhub die Freigabe, schreibt nichts mehr (auch im Not-Halt nicht) und zeigt „Freigabe verworfen“ in Kachel und Protokoll (`sungrow_ems_release_abandoned`). Ist der Zustand gerade nicht lesbar, schreibt DVhub nichts und zählt den Versuch als Fehlschlag; steht der Wechselrichter schon in Modus 0 mit Stopp, gilt die Freigabe ohne erneuten Write als erledigt. Der Hinweis in der Kachel gehört immer zur letzten Anfrage: Ein „Freigabe erledigt“ von früher überdeckt keinen späteren Fehlschlag mehr.
- **„Sungrow freigeben“ meldet nicht mehr „freigegeben“, wenn gar nichts gesendet wurde.** War das Herstellerprofil ungültig (dann hat DVhub für den Wechselrichter keine Schreibadressen) oder ist keine Sungrow-Steuerung eingerichtet, antwortete `POST /api/sungrow/release` trotzdem mit `ok: true`, und die Kachel zeigte „freigegeben (Modus 0)“ — am Wechselrichter änderte sich nichts. Jetzt antwortet die API mit HTTP 409, `ok: false`, `sent: false` und dem Grund (`config_unsafe_manufacturer_profile_error` bzw. `sungrow_ems_not_configured`), und die Kachel zeigt „Nicht gesendet: Herstellerprofil/Konfiguration ungültig — kein Schreibweg“. Steht noch eine gescheiterte Freigabe aus, bleibt sie als Auftrag stehen; solange der Schreibweg fehlt, zeigen Kachel und Status „Nicht gesendet … (Freigabe steht aus)“ statt „wird wiederholt“, und mit gültigem Profil geht die Wiederholung weiter. Ein vom Status gemeldeter Freigabe-Hinweis verschwindet aus der Kachel, sobald er nicht mehr gilt (etwa nach einer erfolgreichen Freigabe aus einem anderen Browserfenster); das Ergebnis des eigenen Knopfdrucks bleibt stehen, auch wenn während der Anfrage eine Status-Aktualisierung kam, und „läuft…“ wird bis zur Antwort nicht von einem alten Hinweis verdrängt. Dasselbe Muster beim Not-Halt: Steht DVhubs Besitz-Merker noch, ist die Konfiguration aber ungültig, meldet der Not-Halt die Sungrow-Rücknahme jetzt als gescheitert (`emergency_stop_neutralize_failed`) statt „nicht von DVhub gesetzt“. Das Stopp-Skript (ExecStopPost) und der Box-Watchdog schreiben in diesem Fall weiterhin nichts, melden aber laut „Konfiguration ungültig — … NICHTS zurückgenommen“ statt „nichts zu tun“.
- **PV-Prognose: Nur eingerichtete Dienste kommen ins Ensemble.** Bisher fragte der Ensemble-Modus Solcast und pvnode auch ohne API-Key ab, „Solcast aktiv = aus“ wirkte nicht, VRM lief schon mit dem Token allein (ohne Portal-ID oder bei ausgeschaltetem Import mischten alte Werte mit), und „Nur Solcast“, „Nur pvnode“ und „Nur pvlib“ mischten VRM bei. Jetzt entscheidet eine Regel je Dienst (`services/forecast/pv-provider-setup.js`), ob er eingerichtet ist: Solcast braucht API-Key und Site-ID und darf nicht ausgeschaltet sein; pvnode einen API-Key und dazu eine Standort-ID oder Standort und PV-Fläche; pvlib die lokale Python-Umgebung, einen Standort und die kWp; VRM Token, Portal-ID und „History Import aktiv“; Forecast.Solar und Open-Meteo Standort und kWp (Forecast.Solar nicht bei Dachflächen in verschiedene Richtungen). Was nicht eingerichtet ist, wird nicht abgefragt, nicht gewichtet und meldet sich nicht mehr bei jedem Lauf im Protokoll. Wird ein Dienst ausgetragen, fällt er spätestens nach 15 Minuten aus dem Ensemble, nicht erst nach bis zu 6 Stunden. „Nur X“ nutzt jetzt wirklich nur X; ist X nicht eingerichtet, rechnet DVhub wie „Automatisch“ und meldet das einmal als Warnung. Bei „Nur Solcast“ landeten die Solcast-Werte bisher als 0 W in der Prognose-Tabelle (falsches Feld); jetzt stehen dort die echten Werte. Ist gar kein Dienst mehr eingerichtet, geht keine alte PV-Prognose mehr an EOS; DVhub steht dann wie eine Anlage ohne Prognosedienst da. Die Leitstand-Karte „PV-Forecast-Provider“ zählt bei „N Modelle“ nur die Dienste im Ensemble. Vorher zählte sie alle Modelle mit Werten, auch das Ensemble selbst und alte Zeilen, und zeigte so z. B. „6 Modelle“ statt 4. Jetzt steht je Dienst „im Ensemble · Gewicht“ oder der Grund, warum nicht. Alte Werte nicht eingerichteter Dienste erscheinen weder als Zahl noch als Kurve. Der Prognose-Inspektor in den Einstellungen zählt genauso und listet, wer nicht im Ensemble ist und warum. Der Schalter „Solcast aktiv“ wirkt jetzt. Das Integrationen-Fenster hatte ihn beim Speichern bisher still auf „aus“ gesetzt; diese Anlagen behalten Solcast (einmalige Umstellung, danach gilt der Schalter). `/api/forecast/inspector/pv-providers` liefert zusätzlich `providerStatus`, `ensembleMembers`, `meta.ensembleMemberCount`, `pvModel` und `modelFallback`.
- **Leitstand: Badges ragen nicht mehr über den Kachelrand (M19).** In schmalen Kacheln wie „Netzanschluss · Bezugsgrenze“ und „Peak Shaving · Bezugsgrenze“ schob der einzeilige Titel das Badge („Bereit“) bis zu gut 30 Pixel über den Rand. Jetzt bricht ein langer Titel in zwei Zeilen um, das Badge bleibt immer in der Kachel. Das gilt für alle Kacheln, auch für die E-Auto-Kachel mit langem Fahrzeugnamen.
- **Keine roten Dauermeldungen mehr zum Geräte-Verlauf und zu pvnode (M23, Feld).** Nach dem Update stand jede Minute „Relation »device_readings« existiert nicht“ im Systemprotokoll. Die Tabelle für den Verlauf der Smart-Plugs legte bisher nur der Geräte-Dienst an, und der startet oft, bevor die Datenbank bereit ist. Dann fehlte die Tabelle, gespeichert wurde trotzdem. Jetzt legt eine Datenbank-Migration (024) die Tabelle beim Start an, auf jeder Installation. Der Dienst legt sie notfalls selbst an, auch wenn sie später verschwindet, speichert auch, wenn die Datenbank erst nach ihm bereit ist, und meldet einen Speicherfehler einmal als Warnung statt jede Minute. Bei pvnode heißt ein HTTP 404: pvnode kennt die eingetragene Site-ID nicht (gelöscht, vertippt oder anderes Konto). Das ist eine Einstellung, kein Programmfehler. DVhub wiederholt den Abruf dann nicht mehr dreimal und meldet einmal eine Warnung mit Hinweis (`pvnode_site_not_found`). Auch die Probe-Anfrage in den Einstellungen nennt die Site-ID als Ursache. Andere pvnode-Fehler stehen einmal je Episode im Protokoll.
- **Netzstrom im Akku ist nie mehr größer als der Akku-Inhalt (M21, Feld).** Auf zwei Anlagen stand mehr Netzstrom im Akku, als überhaupt drin war: 0,93 kWh bei 0,77 kWh Inhalt (Sungrow) und 1,9 kWh bei 1,0 kWh (Kundenanlage). Die Einspeise-Sperre hielt deshalb stundenlang. Bisher durfte der Zähler 1 % der Kapazität über dem Inhalt liegen und wurde erst nach 60 Sekunden gekappt. Jetzt gilt bei jeder Messung: Netzstrom höchstens so viel wie der Inhalt über der Entlade-Grenze, der Rest wird als Verlust gebucht (Entscheidung Christin: „wie im Feld gemessen“). Größere Kappungen stehen als `grid_share_capped` im Protokoll. Ist der Ladestand unsicher (Lesefehler, veraltet, eingefroren) oder fehlt die Akkukapazität, wird wie bisher nicht gekappt. Gezählt wird an der Gleichstromseite des Akkus; der Wandlungsverlust des Wechselrichters steckt also nicht im Netzstrom-Zähler, Verluste im Akku nimmt die Kappung heraus.
- **Regeln für die DC-Einspeisung lassen sich wieder löschen (M20, Feld).** Eine Zeitplan-Regel für die DC-Einspeisung (Ziel `feedExcessDcPv`, im Feld „abregel-sperre“) blieb nach dem Löschen stehen. Der Leitstand zeigte sie als Zeile mit „—“, schickte sie beim Speichern aber nicht mit, und der Server behielt DC-Regeln immer dann, wenn keine mitkam. Die letzte ließ sich so nie entfernen. Jetzt zeigt die Zeile, was sie tut („DC-Einspeisung aus“ bzw. „erlaubt“), Aktiv-Schalter und Zeitfenster der Zeile gelten auch für die DC-Regel, und eine gelöschte Zeile löscht sie. Leitstand und JSON-Editor in den Einstellungen schicken dazu `replaceDcFeedRules: true` an `POST /api/schedule/rules`: Dann ist die gesendete Liste auch für DC-Regeln vollständig, leer heißt „alle löschen“. Ohne das Kennzeichen bleibt es wie bisher, damit eigene Skripte keine DC-Regeln verlieren.
- **Fehlerprotokoll im Installateurs-Portal zählt keine Info-Meldungen mehr.** Als Fehler galt bisher auch jede Meldung, die mit „[MQTT]“ beginnt — also auch „[MQTT] Connected to …“. Jetzt zählen [MQTT]-Meldungen erst ab Warnung. Die Liste mit „OK“-Einträgen unter dem Knopf ist kein Fehlerprotokoll, sondern die Ergebnisse der letzten Befehle (Fern-Support, Updates, Lizenz); sie hat jetzt eine eigene Überschrift und zeigt das Neueste zuerst. Das Token der Box-Oberfläche geht nicht mehr mit diesen Ergebnissen ans Portal. Fehler in MQTT-Empfangsroutinen werden ausdrücklich als Fehler protokolliert, und reine MQTT-Info-Meldungen werden wie anderes Rauschen nach 60 Tagen zu Tageszählern verdichtet.
- **Installateurs-Portal zeigt den Netz-Sollwert auch bei Sungrow und DVhub-MQTT.** Das Portal zeigte bisher nur den Sollwert, den das Gerät zurückmeldet. Sungrow und das DVhub-MQTT-Schema melden keinen zurück, dort stand deshalb „–“. Jetzt zeigt das Portal dann den Wert, den DVhub zuletzt gesendet hat (ebenso beim Min-SoC); `gridSetpointSource`/`minSocSource` sagen, woher der Wert kommt.
- **DVhub-MQTT-Schema: kein Neuverbinden alle 90 s mehr, wenn nur ein Eingang fehlt.** Schickte Home Assistant oder Loxone einen Wert (z. B. den Ladestand) nicht mehr regelmäßig, trennte DVhub die MQTT-Verbindung alle rund 92 Sekunden und baute sie neu auf. Das half nicht (im DVhub-Schema gibt es kein Nachfordern, gespeicherte Altwerte verwirft DVhub), füllte aber das Protokoll mit „getrennt/verbunden“ (Kundenanlage: 57-mal in 1,5 Stunden). Jetzt verbindet DVhub nur neu, wenn gar kein Eingang mehr frisch ankommt. Der fehlende Wert gilt weiter als unbekannt.
- **Leitstand zeigt, wenn der Netzstrom-Zähler wegen unsicherer Akkuwerte nichts abbucht.** Sind Ladestand oder Akkuleistung veraltet oder nicht lesbar, bucht DVhub beim Entladen keinen Netzstrom ab; die Einspeise-Sperre kann dann nicht fallen. Auf einer Kundenanlage stand das fast 10 Stunden so, ohne dass es zu sehen war. Die Netzstrom-Zeile nennt jetzt „Akkuwerte unsicher (Ladestand): keine Abbuchung“, und `/api/status` liefert unter `gridShare.uncertain` Beginn und Gründe.
- **EOS-Netzladen läuft auch bei gesperrtem Netzstrom-Anteil (M8).** Solange zu viel Netzstrom im Akku steckt, sperrt DVhub die Akku-Einspeisung und setzt EOS-„Halten“ aus. Bisher setzte es dabei auch EOS-Netzladen aus. Die Sperre soll aber nur verhindern, dass Netzstrom aus dem Akku ins Netz verkauft wird; Laden aus dem Netz ist gewollt. Auf einer Kundenanlage mit fast leerem Akku entstand so ein Stillstand: Die Sperre fiel nicht, weil nichts zu verbrauchen war, und EOS durfte nicht nachladen (rund 11 Stunden kein Netzladen). Jetzt läuft Netzladen immer nach Plan, und auch „Halten“ wird während der Sperre nicht mehr ausgesetzt (siehe „Geändert“: Netzstrom zuerst ins Haus).
- **Eingebaute Victron-Vorgabe für die Entladegrenze 2704 rechnet wie das Profil.** Fehlt `victron.json` oder ist es kaputt, nimmt DVhub eingebaute Vorgaben. Dort stand 2704 mit Faktor 1 statt 10 (Victron zählt 10-W-Schritte) und ohne die Sonderwerte 0 (Entladung sperren) und −1 (unbegrenzt, geht als 32767): eine Entladegrenze wäre 10-fach falsch geschrieben und angezeigt worden, „unbegrenzt“ hätte Victron verworfen. Mit gültigem Profil änderte sich nie etwas. Ein Test gleicht jetzt jedes Register der Vorgaben mit dem mitgelieferten Profil ab.
- **Loxone, Home Assistant und der MQTT-Spiegel bekommen im Not-Halt keinen Sollwert mehr.** Wer DVhubs Vorgaben selbst abholt — Loxone über `GET /api/integration/loxone`, Home Assistant über `/api/integration/home-assistant` oder die retained Topics `dvhub/control/*`, auch beim DVhub-MQTT-Schema ohne Broker —, bekam im Not-Halt und bei ungültiger Konfiguration (`writeSafety.ok=false`) weiter den letzten Netz-Sollwert, Ladestrom, Mindest-SoC und die Entladegrenze und setzte sie um. Not-Halt hieß dort also nicht „als ob DVhub aus ist“. Jetzt steht in diesen Feldern im Not-Halt, bei ungültiger Konfiguration und im Lese-Modus (`DVHUB_READ_ONLY=1`) „keine Vorgabe“ — dieselbe Form wie ohne jeden Sollwert: `null`, Herkunft `none`, Regel und Zeitpunkt `null`, `scheduleActive` je Ziel `null`. Den Grund nennt die neue Zeile `dvhub_control_suspended` (`not_halt`, `read_only`, `config_unsafe`), die es nur in diesem Fall gibt; die Datenfluss-Übersicht unter „Raus — Sollwerte“ zeigt ihn ebenfalls. Die §14a-/EEBUS-Grenzen zum Nachfolgen (`dvhub_control_grid_limit_*`, `dvhub/control/grid_limit/*`) zeigen im Not-Halt und im Lese-Modus „keine Grenze“, bei ungültigem Herstellerprofil laufen sie weiter. Messwerte und Status — Netz, SoC, Akku, PV, die Rücklesungen `gridSetpointW`/`minSocPct`, `dvhub_control_paused`, `forcedOff`, das Direktvermarkter-Signal — laufen unverändert weiter. Nach dem Aufheben bzw. mit gültiger Konfiguration geht der aktuelle Sollwert wieder hinaus; im Normalbetrieb ist jede Antwort und jedes Topic byte-gleich zu vorher. Wer eine Loxone- oder HA-Logik am Sollwert hängen hat, sollte sie bei `null` auf den eigenen Grundzustand fallen lassen statt den letzten Wert zu halten (`docs/LOXONE.md`, `docs/MQTT-SCHEMA.md`).
- **Zweite Victron-GX schreibt bei ungültiger Konfiguration nichts mehr (C2).** Ist die wirksame Konfiguration ungültig (kaputte config.json oder kaputtes/fehlendes Herstellerprofil, `writeSafety.ok=false`), sperren alle Schreibwege — nur die zweite GX (`services/multi-gx`) schrieb ihren Netz-Sollwert 2716 an `multiGx.host` weiter, weil sie nur ihren Schalter, die Beta-Freigabe und den Not-Halt prüfte. Jetzt schreibt auch sie nichts (auch nicht die eine 0 beim Abschalten) und meldet einmal je Grund laut `multi_gx_write_blocked_config_unsafe`; gelesen wird weiter, die Anlage bleibt verfügbar statt offline/online zu flattern, und im Status steht kein Sollwert, solange keiner geschrieben wird. Der Regler steht dabei wie im Not-Halt und beginnt nach der Erholung bei 0 statt mit einem aufgelaufenen Wert; die Kachel „Zweite Anlage“ zeigt „Gesperrt: Konfiguration ungültig“. Das Schreibtor führt die zweite GX dann als `profileInvalid`.
- **Sungrow: Akku-Leistung rundet nicht mehr über eine harte Grenze.** Der Regler rundet die Leistung auf 10 W. Lag der Wert an einer harten Grenze — PV-Überschuss bei verbotenem Netzladen, Netto-Last bei „keine Einspeisung“, Lade- und Entladegrenze —, konnte die Rundung die Grenze um bis zu 5 W überschreiten: bei 156 W Überschuss 160 W Laden (4 W aus dem Netz), bei 156 W Netto-Last 160 W Entladen (4 W ins Netz). Jetzt wird nach dem Runden gegen die Grenze geprüft und dann abgerundet (150 W). Freie Regelwerte runden wie bisher.
- **Schreibtor sperrt bei unklarem Not-Halt- oder Lese-Modus-Zustand.** Lieferte die Abfrage etwas anderes als ja/nein, ließ das Tor Befehle durch. Heute liefern alle Abfragen ja/nein, die Lücke war nicht erreichbar; jetzt gilt ein unklarer Zustand als Not-Halt bzw. Lese-Modus.
- **`readOnly` im Herstellerprofil auf der sicheren Seite.** Jeder gesetzte Wert außer ausdrücklich `false` macht ein Profil zum Nur-Lese-Profil (vorher nur das Boolean `true`; ein `"true"` als Text ließ die Schreibblöcke des Profils aktiv). Alle mitgelieferten Nur-Lese-Profile nutzen das Boolean.
- **Kein Register-Write mehr ohne gültige Adresse.** Ein Steuerziel, dessen Konfiguration keine eigene Register-Adresse trägt (etwa Deyes `dontFeedExcessAcPv`, ein Punkt der Abregel-Sequenz), ging über den zentralen Steuerpfad als Einzelregister-Write mit fehlender Adresse hinaus, die der Transport als Register 0 kodiert — der Schutz prüfte nur eine ausdrücklich eingetragene 0. Jetzt lehnt der Pfad jeden Modbus-Write ab, dessen Adresse keine ganze Zahl ≥ 0 ist (fehlend, leer, Text, negativ, gebrochen), mit klarer Meldung; eine echte Adresse 0 erlaubt weiter `allowAddressZero`. Kein Aufrufer im Betrieb sendet ein solches Ziel heute (die Steuer-API nimmt nur Netz-Sollwert, Ladestrom, Mindest-SoC, Einspeise-Flagge und Entladegrenze an) — im Feld ändert sich nichts. Dieselbe Prüfung sitzt jetzt auch in der Modbus-Senke des Schreibtors und gilt damit für alle Modbus-Pfade: DV-Direktregister 2707/2708, Abregel-Sequenzen samt 2706 und die Nulleinspeisung schrieben eine fehlende, leere oder Text-Adresse bisher still an Register 0 und meldeten die Abregelung als erledigt; jetzt sehen sie einen Modbus-Fehler. Das Tor zählt so einen abgelehnten Write als nicht gesendet und merkt sich den Wert nicht als womöglich angekommen. Alle ausgelieferten Profile tragen ganzzahlige Adressen, betroffen wäre nur ein eigenes oder beschädigtes Profil.
- **„PV-Anbindung: Nur AC“ schaltete bei Fronius, Sungrow und Deye die PV-Messung ab.** Die Einstellung und die AC-PV-Position (`acPvSource`, Register 808–816) beschreiben ein Victron-System, wirkten aber auf jedes Herstellerprofil: Mit „Nur AC“ las DVhub bei diesen Profilen kein PV-Register mehr (PV 0 W, Hauslast und Flüsse falsch), und ein Fremdprofil mit eigenen AC-PV-Punkten hätte Register 808 am fremden Gerät gelesen. Beides gilt jetzt nur noch für das Victron-Profil und die MQTT-Profile; andere Profile behalten ihre eigenen PV- und AC-PV-Register.
- **EOS-Selbstheilung feuert jetzt in Prod: 503-Antwort bei Datenmangel wird erkannt.** Eine EOS-Antwort mit Fehlerstatus (z. B. HTTP 503 „Missing or invalid PV within the control horizon“) hängt ihren Body/`detail` jetzt an die Fehlermeldung (`EOS returned HTTP <status>: <body>`) — erst dadurch erkennt die Selbstheilung die heilbare Datenmangel-Signatur, leert den Config-Sync-Cache (`invalidateSentConfig`) VOR dem Reconcile und fährt EOS mit frischer Konfiguration wieder an. Die 404-Erkennung des Prognose-Inspektors prüft zudem gezielt den Statuscode (`/HTTP 404\b/`) statt eine nackte „404“ irgendwo im Fremd-Body.
- **Victron-Einspeisefreigabe nach teilweise gescheiterter Sperre: PV blieb fälschlich abgeregelt (A11).** Nach einer nur teilweise durchgelaufenen Sperre (`_dvPartialBlock`) gab der Chokepoint-Frühskip „unverändert“ zurück und ließ 2707 sperrend stehen; ein gemeinsames Unverändert-Prädikat (`dvFeedInUnchanged`) lässt die Freigabe jetzt an beiden Skip-Stellen durch. Direktregister-Writes planen ihr Rücklese-Verify sauber mit.
- **feedExcessDcPv nur noch über EINEN Schreibweg; Handfreigabe hebt keine Pflicht-Sperre auf (C1/A10).** Der Chokepoint delegiert Sequenz-Dialekt UND Victron-Direktregister an den kanonischen Aktuator (`applyDvVictronControl`), statt den Direktfall separat zu schreiben (zwei Schreiber auf dasselbe Flag). Eine manuelle Freigabe wird abgelehnt, solange eine Pflicht-Abregelung (§51 Negativpreise, DV-forcedOff, §14a-Produktionssperre) steht.
- **Hartes Schreib-Tor bei ungültiger Konfiguration (C2).** Ist die wirksame Konfiguration ungültig (kaputte config.json oder kaputtes/fehlendes Herstellerprofil), markiert `loadConfigFile` sie mit `writeSafety.ok=false`; jeder Hardware-Schreibweg (zentraler Chokepoint, Abregel-/Freigabe-Write, Nulleinspeisung) sperrt dann und meldet laut — kein Write an ein womöglich fremdes Gerät über Default-Register.
- **Neues, fehlendes oder leeres Herstellerprofil schreibt keine Victron-Register mehr an ein fremdes Gerät (E1/E2).** Bisher galt für das Feld „Hersteller“ eine feste Liste: eine andere ID (etwa ein neu in `hersteller/` abgelegtes Profil) wurde beim Laden still auf Victron zurückgesetzt, und DVhub schrieb an die eingetragene Anlagenadresse die Victron-Register (Netz-Sollwert 2716, Ladestrom 2705, Min-SoC 2901, Entladegrenze 2704, Einspeisegrenze 2706, DV-Abregelung 2707/2708) — bei einer Konfiguration, die als gültig galt. Ebenso erbte ein Profil ohne eigene `controlWrite`-, `dvControl`-, `meter`- oder `points`-Blöcke die Victron-Register. Jetzt lädt jede Profildatei in `hersteller/` als sie selbst, und das Hersteller-Feld bietet nur Dateien an, die geladen werden können. Fehlt das Profil, ist die Datei leer oder kaputt, sperrt DVhub alle Geräte-Writes (wie beim Hartes-Schreib-Tor-Fall), und für einen anderen Hersteller als Victron liest es auch keine Victron-Register mehr. Fehlende Blöcke bleiben bei anderen Herstellern leer; nur Victron behält seine eingebauten Werte. Das neue Profil-Feld `"readOnly": true` schaltet alle Schreibziele und die DV-Abregelung ab, auch wenn „Aktive Anlagensteuerung“ eingeschaltet ist. An den mitgelieferten Profilen ändert sich nichts.
- **Sungrow 13050-Schreibzähler persistiert, Release-Skript liest den Live-Modus vor dem Schreiben (A2/A3-2).** Der Tageszähler der Forced-Writes übersteht jetzt einen Neustart; das Release-Skript liest den real gefahrenen Modus, bevor es schreibt.
- **Entlade-Boden nutzt den echten SoC (floorSocPct).** An den beiden Entlade-Boden-Stellen rechnet `floorSocPct` den bei Sungrow fensterrelativ gemeldeten SoC je WR korrekt in den echten Wert um (niedrigerer der beiden WR), statt eines ungerechneten Rohwerts.
- **Sungrow: Modbus-Fehler stehen je Wechselrichter im Protokoll (M22).** Jeder Fehler beim Lesen oder Schreiben wird eine Zeile `sungrow_modbus_error` mit Wechselrichter (Master/Slave), Fehlerart, Code, Funktion, Register und Wert. Häufen sich Fehler, steht nur der erste einzeln da, der Rest als eine Zeile, etwa „12 Fehler in 60 s, Master, ECONNREFUSED“; hält die Störung an, kommt diese Zeile seltener (bis alle 15 Minuten). So läuft das Protokoll nicht über. Eine abgelehnte Verbindung heißt jetzt „abgelehnt“ und nicht mehr fälschlich „Timeout“. Bricht DVhub die Aufteilung ab oder fällt der Slave heraus, nennt das Protokoll das Register (Doku-Nummer, z. B. 13052 für die Leistung) und den Wert.
- **Sungrow: Während einer Abregelung entlädt der Akku nur für das Haus (M25).** Ist die Einspeisung gesperrt (Negativpreis, Direktvermarkter, §14a, Test-Knopf), entlädt DVhub höchstens so viel, wie das Haus gerade braucht (Last minus PV). Das gilt auch, wenn EOS oder eine Regel gerade einspeisen möchte. Bisher konnte dann der zweite Wechselrichter an der Einspeisegrenze vorbei ins Netz entladen. Außerdem lehnt der Master unter der Einspeisegrenze zu große Entladebefehle ab (Modbus-Ausnahme 4), was die Steuerung abbrechen ließ. Ohne Sperre bleibt alles wie bisher.
- **Test-Knopf „Akku nicht laden“ sperrt nur noch das Laden (M25).** Bisher hielt die Option beide Akkus ganz an. Im Feld kam die Hauslast dann aus dem Netz, obwohl die Akkus noch 13 bis 15 % hatten. Jetzt laden die Akkus nicht, entladen aber weiter für das Haus, auf beide Wechselrichter verteilt. Wäre Laden nötig, stehen sie still; der Modus bleibt dabei gleich. Fallen während des Tests die Messwerte aus, bleiben die Akkus angehalten, statt dem Wechselrichter die Regelung zurückzugeben (der würde sonst laden).
- **Sungrow mit zwei Wechselrichtern: Was einer nicht liefert, übernimmt der andere (M28, Grundsatz 0).** DVhub rechnet die Aufteilung jetzt mit dem, was jeder Wechselrichter wirklich liefert, nicht nur mit dem Befehl. Liefert einer nach etwa 2 bis 4 Sekunden spürbar weniger als befohlen, bekommt der andere das Fehlende dazu, bis zu dessen eigener Grenze. Wer nur teilweise liefert, trägt weiter, was er schafft. Im Feld (12:31) lieferte der Master 0 von 389 W und der Slave 602 von 731 W: Da konnten beide nicht mehr, und Netzbezug ist dann richtig. DVhub schiebt in so einem Fall nichts hin und her. Die Kachel zeigt etwa „Master liefert nur 300 von 600 W, Slave übernimmt den Rest“.
- **Sungrow mit zwei Wechselrichtern: Ein leerer Wechselrichter gibt seinen Anteil ab, der andere springt ein (M28, Feldtest).** Im Feld sollte der Master 416 W entladen, lieferte aber nichts, weil sein Akku fast leer war (10,6 % bei 10 % Grenze). Der Slave lieferte nur seine 784 W, und 552 W kamen aus dem Netz, 15 Sekunden lang. Jetzt gilt: Liefert ein Wechselrichter etwa 10 Sekunden lang weniger als die Hälfte seines Anteils, bekommt der andere diesen Anteil — aber nur, wenn der andere das, was der erste noch liefert, auch übernehmen kann; steht er schon an seiner Leistungsgrenze, behält der erste seinen Anteil (sonst ginge seine Restlieferung verloren und käme aus dem Netz). Etwa jede Minute probiert DVhub, ob er wieder liefert. Außerdem bekommt ein Akku, der weniger als einen Prozentpunkt über seiner Entladegrenze steht, keinen Entlade-Anteil mehr; Laden bleibt erlaubt. Die Wechselrichter-Kachel zeigt dann „Master an der Grenze, Slave übernimmt“ (bzw. umgekehrt), das Protokoll `sungrow_ems_share_stalled` und `sungrow_ems_share_recovered`.
- **Sungrow mit zwei Wechselrichtern: Bei einer Abregelung arbeiten beide Akkus weiter (M27, ersetzt M16).** Bisher hielt DVhub bei einer Sperre (Negativpreis, Direktvermarkter, Test-Knopf) den zweiten Wechselrichter an. Im Feld kam dann die Hauslast aus dem Netz, sobald der Akku des ersten leer war. Jetzt laden und entladen beide weiter wie sonst auch, nach ihrem Ladestand verteilt. DVhub regelt die Summe auf den Sollwert, bei Negativpreis auf −40 W. Die Einspeisegrenze steht weiter nur am ersten Wechselrichter (Master), Register 31222 wird dabei mitgeführt. Kurze Netzspitzen bei Lastsprüngen sind möglich. Bekannte Lücke: Die PV des zweiten Wechselrichters wird nicht mit abgeregelt.
- **Manuelle Zeitplan-Regeln behalten Vorrang vor der Automatik (M15, Feldtest).** Nach einem EOS-Lauf überstimmte eine Plan-Regel eine laufende manuelle Regel; manuelle Regeln schlagen jetzt EOS/Börsenautomatik unabhängig von der Einfüge-Reihenfolge.
- **Börsenchart markiert EOS-Regeln über die ganze Stunde (M18).** Der violette Balken erscheint jetzt über die gesamte Regeldauer statt nur im ersten 15-min-Slot.
- **Schreibbudget für die Sungrow-Einspeise-Register (13074/13087/13088/31222, M14b).** Ein Tageszähler begrenzt die Abregel-Sequenzen; bei Erschöpfung wird gehalten und gemeldet, der Zähler steht in der WR-Kachel.
- **M14b-Schreibbudget hielt auch Sperren zurück — Compliance-Loch geschlossen (Fable-Review, verifiziert).** Das Tagesbudget für die Einspeise-Abregelung (20 Sequenzen) griff vor *jedem* Write, auch vor einer §51-/Negativpreis-/DV-Sperre und vor einem ausdrücklichen API-Befehl. Nach 20 Sequenzen (z. B. mehrfaches „Abregelung testen") hätte eine echte Sperre nicht mehr geschrieben und die Anlage trotz Negativpreis/DV weiter eingespeist. Der Hold gilt jetzt NUR noch für die automatische Wieder-Freigabe (sichere Richtung: bleibt abgeregelt); Sperre und ausdrücklicher Befehl schreiben immer — genau wie der M14-Backoff. Schreiben zählt weiter gegen das Budget, nur der Hold entfällt. Regressionstests sichern die drei Fälle (Sperre schreibt, Befehl schreibt, automatische Freigabe wird gehalten).
- **Forecast.Solar meldete eine viel zu hohe Tagessumme (M13b, Feldtest).** Zwei zusammenwirkende Ursachen: Der Prognose-Inspektor leitete die Zahl der Teil-Slots aus dem Abstand des *ersten* Slots ab — bei Forecast.Solar (nur Tageslicht-Zeilen) wurde daraus die ganze Nachtspanne, jeder Stundenwert vielfach vervielfältigt und die Energiesumme explodierte (im Test 93 statt 13 kWh bei korrektem Peak). Zusätzlich landete die Energie je Periode (`watt_hours_period`) fälschlich im Leistungsfeld. DVhub bildet die Teil-Slots jetzt über den Median-Abstand (Deckel ≤ 4) und liest die mittlere Leistung (`watts`). Der Inspektor-Fix verbessert zugleich den Forward-Fill aller stündlichen Prognosequellen. Bei gespreizten Detail-Anlagen (Azimut > 45° bzw. Neigung > 15° auseinander) fällt der nicht koplanare Teil aus dem Forecast.Solar-Ensemble, statt eine verzerrte Einflächen-Prognose einzuspeisen.
- **Sungrow Negativpreis-/DV-Abregelung: Freigabe hing in „modbus exception 4“ und blockierte jede weitere Abregelung (M14, Feldtest).** Nahm der Wechselrichter einen Restore-Write an bzw. stellte ihn selbst wieder her, meldete aber trotzdem eine Modbus-Ausnahme, wiederholte DVhub die Freigabe endlos (alle 15 s) und hielt sich fälschlich für gesperrt — eine neue Sperre schrieb dann nichts mehr. DVhub liest den Punkt nach einer Modbus-Ausnahme jetzt zurück; steht der Zielwert schon am Gerät, gilt der Schritt als erledigt (keine Wiederholung, Zustand konsistent). Echte Fehlschläge bekommen Backoff (nach 3× nur alle 5 min, nur die automatische Freigabe) und ein Log mit Punkt/Register/Wert. Die Einspeisequote (Register 13088, Vorrang vor der Watt-Grenze) wird beim Sperren jetzt verpflichtend auf 0 gesetzt statt optional übersprungen.
- **Sungrow Forced-Betrieb: Der Box-Watchdog misst das Alter des Lebenszeichens mit der Laufzeit seit Systemstart (Entscheidung Christin 23.11., A23 b).** Der unabhängige Watchdog (`scripts/sungrow-forced-watchdog.mjs`, systemd-Timer) nimmt einen verwaisten Forced-Betrieb zurück, wenn das Lebenszeichen von DVhub älter als 120 s ist. Er verglich dazu die Wanduhrzeit in der Datei mit der eigenen Wanduhr. Nach einem Rücksprung der Systemzeit (NTP, Hand-Einstellung) hielt er ein hängendes DVhub um die Sprungweite länger für lebendig, bei 60 Minuten also eine Stunde lang mit laufendem Lade- oder Entladebefehl; nach einem Sprung vorwärts nahm er den Forced-Betrieb eines lebenden DVhub zurück. Jetzt schreibt DVhub zusätzlich die Laufzeit seit Systemstart (`bootMs`, aus `/proc/uptime`) und die Start-Kennung (`bootId`) in `sungrow_forced_heartbeat.json`, und der Watchdog vergleicht diese. Stammt das Lebenszeichen aus einem früheren Systemstart, gilt es als alt. Alte Dateien ohne die neuen Felder und Systeme ohne `/proc` (macOS) beurteilt er wie bisher mit der Wanduhr; ein älterer Watchdog liest die neue Datei unverändert (`at` bleibt Wanduhrzeit). Damit ein lebendes DVhub die Datei auch nach einem Rücksprung weiter schreibt, laufen der Regeltakt und die 5-s-Drossel der Datei ebenfalls monoton (A21, dieselbe Änderung wie in „Regeltakt und Lebenszeichen für den Box-Watchdog“).
- **Sungrow: Modbus-Gesundheit und Lesetakt des zweiten Wechselrichters laufen nach einem Sprung der Systemzeit richtig weiter (Entscheidung Christin 23.11., A23 b).** Die Kennzahlen der WR-Kachel (Anfragen/s im 10-s-Fenster, Modbus-Fehler der letzten 24 h, Antwortzeit samt 60-s-Startphase, Sammelfenster der Fehlermeldungen im Protokoll) und der 15-s-Takt, in dem DVhub die Geräte- und Grenzwerte des Slave neu liest, rechneten mit der Wanduhr. Nach einem Rücksprung der Systemzeit (NTP, Hand-Einstellung) wertete DVhub um die Sprungweite keine Antwortzeit (der adaptive Regeltakt blieb beim Startwert), las die Grenzwerte des Slave nicht neu und fasste Fehler nicht zusammen; nach einem Sprung vorwärts zählten Fehler und Anfragen sofort nicht mehr, und eine Anfrage, während der die Uhr sprang, ergab eine falsche Antwortzeit. Jetzt misst DVhub diese Abstände mit der monotonen Uhr. Die Zeit des letzten Fehlers (`health.lastError.at`) und `sungrowSecond.updatedAt` bleiben Wanduhrzeit.
- **Schreibtor: Die Frist einer Schreiboperation läuft nach einem Sprung der Systemzeit richtig ab (Entscheidung Christin 23.11., A23 b).** Eine Operation mit Frist (`validUntilMs`) prüfte das Tor gegen die Wanduhr, auch nachdem sie in der Warteschlange ihres Geräts gewartet hatte. Nach einem Rücksprung der Systemzeit hätte eine längst abgelaufene Operation noch geschrieben werden können, nach einem Sprung vorwärts verfiel eine gültige sofort. Jetzt rechnet das Tor die Frist beim Einreichen einmal in eine Restzeit um und misst sie mit der monotonen Uhr; auch die an die Senke gemeldete Restzeit (`remainingMs`) ist monoton. `validUntilMs` bleibt laut Vertrag ein Wanduhr-Zeitpunkt, Ereigniszeit und opId bleiben unverändert. Heute setzt kein DVhub-Pfad eine Frist (alle `null`); die Änderung betrifft künftige Vertragsoperationen.
- **Einspeisegrenze: Überwachung, Rücklesung und Zählerfrische laufen nach einem Sprung der Systemzeit richtig weiter (Entscheidung Christin 23.11., A23 b).** Die Meldung „Einspeisung über der Grenze“ (nach 60 s über Grenze und Toleranz, Entwarnung nach 30 s darunter), die Rücklesung der Grenze am Victron-GX alle 10 Minuten und die Prüfung, ob der Zählerwert höchstens 15 s alt ist, rechneten mit der Wanduhr. Nach einem Rücksprung der Systemzeit (NTP, Hand-Einstellung) kam eine Überschreitung um die Sprungweite zu spät, die Rücklesung blieb aus, und ein stehender Zählerwert galt so lange als frisch, sodass Überwachung und Regelschleife (Weg „loop“, Fronius/SunSpec) mit alten Werten weiterarbeiteten. Nach einem Sprung vorwärts meldete DVhub eine Überschreitung sofort. Jetzt misst DVhub diese Zeiten mit der monotonen Uhr; beim Zählerwert merkt es sich, wann ein neuer Stempel ankam. Beginn und Ende einer Überschreitung und die Zeit der Rücklesung bleiben Wanduhrzeit.
- **Zweite Victron-GX: Rampe, Frische, Gnadenfrist und Wiederholungen laufen nach einem Sprung der Systemzeit richtig weiter (Entscheidung Christin 23.11., A23 b).** Der Regler der zweiten Anlage rechnete die Zeit seit dem letzten Takt mit der Wanduhr: Nach einem Sprung vorwärts (NTP, Hand-Einstellung) sprang der Sollwert 2716 in einem Takt auf das Ziel, an der Rampe (`multiGx.rampWPerS`) vorbei. Auch die Frische der Akkuwerte (Hauptanlage 30 s, zweite Anlage 15 s bzw. 20 s für Energiefluss und Planung, Entladegrenze und Ladestand der Hauptanlage 90 s) und bei der Übergabe am Entlade-Boden die Gnadenfrist ohne neue Einspeise-Anfrage, und die Wartezeit vor einem neuen Sperr- oder Rückschreibversuch rechneten mit der Wanduhr. Nach einem Rücksprung galten stehende Werte um die Sprungweite länger als frisch. Jetzt misst DVhub diese Zeiten mit der monotonen Uhr; bei den Zeitstempeln des Pollers merkt es sich, wann ein neuer Stempel ankam. Unverändert mit der Wanduhr prüft die Übergabe, ob ein Messwert nach dem eigenen Schreiben kam: eine erst beim Lesen geschätzte Empfangszeit könnte nach einem Rücksprung einen älteren Messwert als Bestätigung der Sperre werten. So bleibt die Bestätigung nach einem Rücksprung höchstens aus, und der Entlade-Boden hält (seit A24 monoton mit den Stempeln des Erzeugers, siehe dort). `multiGx.updatedAt` und `multiGxHandoff.since` bleiben Wanduhrzeit.
- **Entlade-Wächter („Speicher entlädt nicht“) rechnet nach einem Sprung der Systemzeit richtig weiter (Entscheidung Christin 23.11., A23 b).** Das 10-Minuten-Fenster, die Lückenprüfung, die Erinnerung (alle 3 h), die Entwarnung (2 min), die Frische der Messwerte (60 s) und der 30-s-Takt der eigenen Rücklesung der Entladegrenze rechneten mit der Wanduhr. Nach einem Rücksprung (NTP, Hand-Einstellung) blieb ein echter Alarm um die Sprungweite aus, stehende Messwerte galten als frisch, und die Rücklesung pausierte; nach einem Sprung vorwärts verwarf der Wächter die Vorgeschichte als Lücke, und „Seit X Minuten“ in der Meldung stimmte nicht. Jetzt misst er diese Zeiten mit der monotonen Uhr; bei den Zeitstempeln des Pollers merkt er sich, wann ein neuer Stempel ankam. „Seit“ im Status (`victron.setpointFollow.since`) bleibt Wanduhrzeit. Unverändert mit der Wanduhr geprüft werden die Halte-Signale aus dem Regeltakt (EOS „Akku halten“, Deckel von Peak Shaving und Netzanschluss) und die Rücklesung von Peak Shaving; sie werden in jedem Takt neu gestempelt, ein Sprung wirkt dort höchstens einen Takt (Rücklesung von Peak Shaving und Reihenfolge der Rücklesungen seit A24 monoton, siehe dort).
- **Test-Knopf „Abregelung testen (X min)“ endet nach X Minuten Laufzeit, auch wenn die Systemzeit springt (Entscheidung Christin 23.11., A23 b).** Ob der Test läuft, die Restzeit, „Akku nicht laden“ und die Zeitachse der Abtastung rechneten mit der Wanduhr. Nach einem Rücksprung (NTP, Hand-Einstellung) lief der Test, und damit die Abregelung, um die Sprungweite länger; nach einem Sprung vorwärts endete er sofort. Jetzt misst DVhub die Zeitbegrenzung mit der monotonen Uhr, auch für den Negativpreis-Pfad im Regeltakt und für „Akku nicht laden“ im Sungrow-Aktuator. Läuft ein Direktvermarkter-Test so ab, nimmt DVhub sein eigenes Lease mit zurück (wie beim Stoppen von Hand; ein inzwischen eingetroffenes echtes DV-Signal bleibt unberührt), auch wenn vor der nächsten Abtastung schon ein neuer Test gestartet wird. Nach einem Sprung vorwärts endet das DV-Lease über den Lease-Ablauf früher als der Test, die Abregelung also eher kürzer. `startedAt`, `until` und `stoppedAt` bleiben Wanduhrzeit.

## [1.0.11] - 2026-11-16

### Behoben

- **Nativer EOS: PermissionError nach Umstieg auf das Paket-Format (Tester 1.0.10, Pi 4B).** Nach dem
  Umstieg gehört der EOS-Checkout `/opt/dvhub/eos` root; eine dort liegengebliebene `EOS.config.json`
  wurde von EOS als Treffer im Arbeitsverzeichnis genommen (weder `EOS_CONFIG_DIR` noch die App-`EOS_DIR`
  waren gesetzt) und scheiterte beim Autosave/Migrieren jede Minute mit `PermissionError`. Die
  Provisionierung setzt jetzt immer einen beschreibbaren `EOS_CONFIG_DIR` (XDG `net.akkudoktor.eos`,
  bzw. `EOS_HOME`) in der eos.service-Unit, legt ihn dem Dienstbenutzer gehörend an und migriert eine
  liegengebliebene Konfig aus dem Checkout dorthin (sonst defensiv `.bak`). Der Fix greift auch beim
  **Update** einer Bestandsbox: fehlt der Unit `EOS_CONFIG_DIR`, zieht `post-update.sh` ihn entkoppelt
  und leichtgewichtig nach (nur Ordner, Migration und Unit — kein git/pip), ohne den vorhandenen
  Rust-Kern-Schalter oder einen eigenen Datenordner (`EOS_DIR`) zu verlieren. Regressionstests decken
  die Fehlerklasse ab.
- **Update-Seite: Klick bei bereits neuester Version wirkt nicht mehr tot.** Ein Update-Auftrag startete
  auch dann, wenn schon die neueste Version lief, tat nichts und endete nach ~1 s ohne sichtbare
  Rückmeldung. DVhub prüft die Zielversion jetzt vor dem Start und meldet „Bereits auf der neuesten
  Version", ohne einen leeren Auftrag zu starten.
- **Sungrow zwei WR: PV-Prognose zählte den zweiten WR doppelt (M13, Feldtest).** Sind die PV-Strings im
  Detail-Modus konfiguriert, decken sie bereits beide WR ab — `sungrow.secondInverter.pvKwp` wurde
  trotzdem noch dazugerechnet (z. B. 24,2 + 11,88 = 36,08 statt 24,2 kWp, 50 % zu hoch). DVhub addiert
  den zweiten WR jetzt nur noch im einfachen/Standard-Modus. Zusätzlich nutzt Forecast.Solar im
  Detail-Modus die Neigung und Ausrichtung des größten Strings statt pauschal Süd (35°/180°), der
  Open-Meteo-Log zeigt die wirklich gerechnete Summe, und der Feld-Hilfetext erklärt die Nicht-Addition.
- **Sungrow zwei WR: Last 0 bei Netzbezug deckelt den Sollwert nicht mehr auf 0.** Eine Hauslast von 0 W
  bei nennenswertem Netzbezug ist unplausibel (sie entsteht kurz, während der Master-Akku umschaltet oder
  ein Slave-Wert fehlt). DVhub behandelt sie jetzt als unbekannt (das Netzlade-Tor lehnt dann ab statt auf
  0 zu deckeln) und hält im Poller den letzten gültigen Lastwert bis `telemetryMaxAgeMs`.
- **Sungrow Dauerbetrieb (Forced): kein hängender Zwangsbefehl mehr (Bug 1/F1a, Feldtest).** Im
  dauerhaften Forced-Split-Betrieb blieb ein einmal gesetzter Lade-/Entladebefehl stehen, wenn die
  Vorgabe wegfiel; DVhub nimmt den EMS-Sollwert jetzt sofort zurück (Eigenverbrauch) und schreibt im
  selben Takt Stopp (0xCC).
- **Sungrow: echter SoC statt fensterrelativem SoC (M1, kritisch).** Der Sungrow meldet den SoC
  fensterrelativ (gemeldet 0 % = reale Geräte-Untergrenze). DVhub rechnet den gemeldeten SoC jetzt über
  das Geräte-Fenster (Min-/Max-SoC 13059/13058) in den **echten** SoC um — für Anzeige, SoC-Boden und
  EOS. „Gemeldet 1 %" entspricht real ~11 %.
- **Sungrow: eigener EMS-Modus nach Neustart nicht als fremd fehlgedeutet (M2, kritisch).** Ging der
  Besitz-Merker verloren (Neustart im Forced-Betrieb), hielt DVhub den selbst gesetzten Modus 2 für eine
  Fremdsteuerung und gab ab. Der Merker wird jetzt beim Wiedereintritt sicher gesetzt.
- **Sungrow: Wettlauf nach „clear" — EMS-Sollwert sofort zurücknehmen.** Nach dem Löschen einer Vorgabe
  wird der Sollwert sofort zurückgenommen, statt kurz weiterzuwirken.
- **Support-Tunnel: im Portal gewählte Dauer gilt (M6).** Die im Installateur-Portal gewählte Laufzeit
  wurde fälschlich auf `autoCloseMin` gedeckelt; jetzt gilt die gewählte Dauer. Zusätzlich nullt der
  timergetriebene Auto-Close `openedAt` sauber (kein Doppel-Schließen-Log) und protokolliert externes
  Schließen mit Grund plus Ablaufwarnung.
- **Automationsplan zeigt lokale Zeit statt UTC (GH #20).** Die Plan-Zusammenfassung rechnete in UTC;
  jetzt in lokaler Zeit.
- **Sungrow: Netzstrom-Anteil im Akku bleibt bei leerem Akku nicht mehr stehen (M10).** Der
  Netzstrom-Zähler rechnet jetzt mit dem **echten** SoC und deckelt den Netzanteil auf den nutzbaren
  Inhalt **über** dem wirksamen Boden ((real − Boden) × Kapazität). Erreicht der Akku die Entladegrenze
  (Split 0/0), wird der Anteil auf 0 gesetzt, der Rest als Verlust gebucht und die Einspeisesperre
  **gelöst** — damit greift auch EOS-„Halten" (M8) wieder, statt dauerhaft ausgesetzt zu bleiben.
- **Sungrow: Akku-Kachel zeigte den gemeldeten statt des echten SoC, Felder leer (M9).** Die Kachel
  zeigt jetzt den echten System-SoC groß (gemeldeten klein daneben), eine echte 0–100-%-Skala mit Marken,
  je Akku Master/Slave, und füllt Grid-Setpoint (aus dem Sungrow-Steuerpfad), wirksame Minimum-SoC-Grenze
  und Max-Entladung statt „—".
- **Sungrow: Regeltakt „Automatisch" hing auf 5 s (M7b).** Die gemessene Antwortzeit wird jetzt laufend
  als gleitender Median geführt (Startphase übersprungen) statt mit dem eingefrorenen Startwert; die
  Master-Modbus-Gesundheit zählt Poll **und** EMS zusammen, und es gibt eine „Antwort"-Zahl plus
  separaten „Regelzyklus".
- **Leitstand-Layout: Spaltenverhältnis zurück, WR-Kachel kompakt (M5b).** Das Spaltenverhältnis
  (`300px 1fr 320px`) ist wiederhergestellt; die Wechselrichter-Kachel sitzt kompakt in der Mittelspalte
  unter dem Energiefluss statt als volle Reihe mit Leerfläche.

### Geändert

- **Sungrow zwei WR: PV-Größe des zweiten WR zählt zur Prognose.** `sungrow.secondInverter.pvKwp` fließt
  jetzt an einer zentralen Stelle in die PV-Gesamtgröße ein (Prognose pvlib/Open-Meteo/Forecast.Solar/
  pvnode, MiSpeL-kWp, Plausibilitätsprüfung) — Feldbox 12,32 + 11,88 = 24,2 kWp. (Bei String-genauer
  Prognose „detailliert" gehört der Slave als eigener String in die Liste.)


- **Sungrow External EMS: Herzschlag 13080 per FC 16, Diagnose-Anzeige, lösbare Sperre
  (sicherheitskritisch, Feldtest).** Der Master (SH10RT-20) übernahm 13080 per FC 06 (Write Single)
  nicht (geschrieben 30, gelesen 600). DVhub versucht den Herzschlag jetzt automatisch erst per FC 06 und
  bei Nichtübernahme einmal per **FC 16** (Write Multiple) und merkt sich je Verbindung die funktionierende
  Schreibfunktion (`sungrow.heartbeatWriteFc` erzwingt 6 oder 16). Nimmt der Wechselrichter gar keinen
  Wert an, bricht DVhub External EMS sicher ab; als letzter Ausweg fährt `sungrow.acceptDeviceHeartbeatS`
  (Opt-in, ≤600 s) mit der geräteeigenen Frist. Nach einem Abbruch zeigt die Oberfläche jetzt sofort
  Eigenverbrauch statt ~20 s den alten Zwangsbefehl, und eine geänderte Herzschlag-Einstellung löst die
  External-EMS-Sperre ohne Neustart. Status zeigt Schreibfunktion (Soll/erkannt) und die wirksame Frist.
- **Sungrow External EMS: Herzschlag 13080 wird jetzt nach dem Moduswechsel geschrieben — und bei
  Nichtübernahme sicher abgebrochen (sicherheitskritisch).** Am Gerät übernahm der Wechselrichter den
  Herzschlag-Wert nicht (geschrieben 30 s, gelesen 600 s), weil DVhub ihn VOR dem Moduswechsel schrieb
  und der Wechselrichter 13080 beim Eintritt in External EMS selbst setzt. Damit griff der
  Rückfall-Schutz (Wechselrichter geht bei Ausfall von DVhub nach der Frist in Eigenverbrauch) nicht.
  Jetzt schreibt DVhub den Herzschlag **nach** dem Moduswechsel (Doku V1.1.11: „set mode 3, then deliver
  the heartbeat value"; abschaltbar über `sungrow.heartbeatAfterMode`). Stimmt die Herzschlag-Rücklesung
  trotzdem nicht, neutralisiert DVhub **sofort im selben Durchlauf** zurück in Eigenverbrauch (der Akku
  deckt die Last autonom, kein kurzer voller Netzbezug), gibt die Steuerung ab, verwirft den Sollwert
  und schaltet External EMS für diese Verbindung ab (`sungrow_ems_heartbeat_unsupported`) — kein
  irreführendes `control_write_error`.
- **Sungrow: Kontroll-Lesefehler getrennt gemeldet, kurzer Wiederholversuch.** Schlägt das reine Lesen
  der EMS-Register 13050–13052 fehl (es wurde nichts geschrieben), meldet DVhub das als
  `sungrow_ems_read_error` (Warnung) statt als irreführendes `control_write_error`. Bei „modbus
  exception 4" oder `ECONNRESET` liest DVhub einmal nach 300 ms neu; häufen sich die Abbrüche, weist ein
  einmaliger Hinweis auf einen möglichen zweiten Modbus-Client hin (WiNet-S erlaubt meist nur einen).
- **Weniger Log-Rauschen.** Dauerfehler werden gedrosselt: `storage_guard_error` (TimescaleDB nicht
  erreichbar) höchstens einmal je Stunde, `eosdash_proxy_error` (EOSdash :8504) je Phase einmal je
  5 min, wiederkehrende MQTT-Verbindungsfehler (z. B. `EHOSTUNREACH`) einmal je Minute.
- **Netzlade-Tor: Netzbezug bis zur Hauslast ist kein Netzladen (Sungrow).** Bei abgeschaltetem
  Netzladen (`allowGridCharge=false`) wird ein positiver Netz-Sollwert nicht mehr pauschal abgelehnt,
  sondern auf die Live-Netto-Last (`Last − PV − Puffer`) gedeckelt und dem Sungrow-EMS-Regler mit
  `noGridCharge` übergeben — so deckt der Bezug nur die Hauslast, der Akku lädt nie aus dem Netz (der
  Regler begrenzt das Laden auf den PV-Überschuss, auch wenn die Last unter den Bezug fällt). Sind Last
  oder PV unbekannt/veraltet, wird wie bisher abgelehnt; gedeckelt unter dem Ruheband gilt
  Eigenverbrauch. Positive Optimizer-Regeln werden bei Sungrow nicht mehr pauschal verworfen, sondern
  laufen durch dieses Tor. Für Victron (Sollwert geht direkt ans ESS, Bezug ≤ Last nicht garantiert)
  bleibt die Ablehnung. Neues Log `grid_charge_capped_to_load`.
- **Sungrow zwei WR: Anlagendaten und Leistungsgrenzen je WR.** Für den zweiten WR lassen sich jetzt
  max. Lade-/Entladeleistung, Akkukapazität und PV-Größe getrennt eintragen. Die Regler-Leistungsgrenze
  ist der kleinste Wert aus Summe der Lade-/Entladeleistungen beider WR, Summe der Nennleistungen und
  `sungrow.maxPowerW` — Laden und Entladen getrennt; ist der Slave offline, zählt nur der Master-Anteil.
  EOS plant mit der Summe aus Kapazität und Leistung beider WR. PV-Prognose über die vorhandene
  String-Liste (Summe), Ist-Ertrag je WR aus Register 5017.
- **Sungrow zwei WR: Akku, PV und SoC sind jetzt durchgängig die Systemsumme.** Bei aktiver Aggregation
  (`aggregateTelemetry`) setzt der Poller `batteryPowerW`, `pvPowerW`/`pvTotalW` und `soc` auf die Summe
  beider WR, bevor daraus Lade-/Entladeleistung, Energieflüsse und Hauslast abgeleitet werden; die
  Master-Rohwerte bleiben in `sungrowMaster*` erhalten. Der **SoC** ist das kapazitätsgewichtete Mittel
  beider Akkus (ohne hinterlegte Kapazität das einfache Mittel), beide Einzel-SoC sind sichtbar
  (`sungrowMasterSocPct`, `sungrowSecond.socPct`, auch im Installateur-Portal). Der **SoC-Boden**
  (Entlade-Boden und `manual_override_soc_floor`) nutzt den **niedrigeren** der beiden SoC
  (`socFloorPct`), damit der schwächere Akku nicht unter den Boden entladen wird. Der Akku-Regler zählt
  den zweiten WR dadurch **nicht mehr selbst** dazu (keine Doppelzählung) — er liest die bereits
  aggregierten Systemwerte und nutzt vom zweiten WR nur noch die BDC-Nennleistung für die
  System-Leistungsgrenze. Ohne zweite Verbindung/Aggregation unverändert.
- **Sungrow: Dauer-Forced-Split als Betriebsart (Beta).** Der Wechselrichter bleibt dauerhaft im
  External-EMS-Modus 2; DVhub regelt den Eigenverbrauch selbst und verteilt Lade-/Entladevorgaben im
  Split auf beide WR. Der Slave folgt dem Master-Modus und bekommt nur Befehl (13051) und Leistung
  (13052). Ein Übergangs-Prinzip überbrückt kurze Löcher in External EMS; Keepalive hält die echte
  Rückfallfrist; der Wiedereintritt ist ratenbegrenzt.
- **Sungrow: SoC-Aufteilung im Split verfeinert.** Die Reglerleistung wird nach Kapazitäts-Grundanteil
  plus Totband und proportionalem Gegensteuern auf beide WR verteilt (Entladen → WR mit mehr Reserve
  mehr, Laden → WR mit mehr freiem Platz mehr; ein WR an der Grenze bekommt 0, der andere übernimmt). Je
  WR werden Min-/Max-SoC (13059/13058) eingehalten, Notladung erkannt (Running-State-Bit) und der SoC
  angeglichen; der SoC-Boden je WR schützt den schwächeren Akku.
- **Sungrow: Schreibdrossel und adaptiver Regeltakt je WR.** Writes werden je WR gedrosselt und nur bei
  echtem Schreibvorgang geloggt; je Register gilt ein Schreibbudget. Der Regeltakt ist einstellbar
  (Auto/0,25/1/2/5 s, Slave separat) und streckt sich im Auto-Modus nach Antwortzeit.
- **Sungrow: EOS-„Halten"/„Netzladen" aussetzen bei gesperrtem Netzanteil (M8).** Solange Netzstrom im
  Akku gesperrt ist (`gridShare.locked`), setzt DVhub Halten und Netzladen aus und verbraucht erst den
  Netzanteil im Haus (Eigenverbrauch), bis die Sperre fällt; danach greift Halten wieder.
- **Netzlade-Verbot universell am Aktuator (rechtlich).** Das Verbot des Netzladens greift jetzt zentral
  im Aktuator für alle Quellen (EOS, Regeln, §14a, Netzanschluss, Hand-Sollwert).
- **Sungrow: Slave-Fehler im Split → Master-only statt Modus 0 (Absicherung C6).** Scheitert der Slave
  im Split (Herzschlag/Rücklesen/Telemetrie), steuert DVhub nur noch den Master weiter, statt beide auf
  Modus 0 zu zwingen; bei Telemetrie-Ausfall wird der Slave angehalten.

### Hinzugefügt

- **Wechselrichter-Kachel für zwei Sungrow-WR (Leitstand).** Neue Kachel mit einer Zeile je WR (Rolle
  Master – gesteuert / Slave – gelesen bzw. gesteuert bei Vorgaben, Modell/SN, Akku/PV/SoC/BDC,
  EMS-Modus/Befehl/Besitz/Herzschlag inkl. erkannter Schreibfunktion) und einer Summenzeile. Die Daten
  stehen jetzt vollständig in `/api/status` (`sungrowEms`, `sungrowEmsSlave`, Master-Rohwerte und
  System-Summen) — ohne LAN-IP (die steht nur in der Konfiguration).
- **Netzspannung und -frequenz für Sungrow.** DVhub liest am Sungrow-Hybrid (Master) alle 30 s die
  Phasenspannungen L1–L3 (Register 5019–5021) und die Netzfrequenz (5036) und behandelt sie wie eine
  normale Netzspannung (Quelle `sungrow-inverter`) — bisher blieb das Feld bei Sungrow leer. Ortsnetz,
  Datenspende und Leitstand nutzen sie wie die Victron-/EnergyLink-Werte.
- **Sungrow zwei WR: Vorgaben einzeln auf beide WR aufteilen (Split-Steuerung, Beta).** Neue Einstellung
  „Steuerung des zweiten WR": „Nur im Eigenverbrauch" (Standard = wie bisher, der Master verteilt) oder
  „Vorgaben aufteilen". Im Split-Modus teilt DVhub bei Lade-/Entlade-Vorgaben die Reglerleistung nach
  Akku-Leistung und SoC auf (Entladen → WR mit mehr Reserve mehr, Laden → WR mit mehr freiem Platz mehr;
  ein WR an seiner Grenze bekommt 0, der andere übernimmt) und steuert beide WR einzeln — jeder mit
  eigenem EMS-Modus, Befehl, Herzschlag und Rücklesen. Sicherheit je WR: scheitert einer (Herzschlag,
  Rücklesen, fremder EMS-Modus), gehen **beide** sofort in Eigenverbrauch zurück; Not-Halt setzt beide
  zurück und schreibt dann nichts mehr; jeder WR hat einen eigenen Besitz-Merker. Der Schreibpfad zum
  Slave nutzt denselben Modbus-Pool wie die Leseabfrage (ein Modbus-Client je WR). Ist der Slave offline,
  steuert DVhub nur den Master.
- **Fern-Support-Shell: openssh-server wird installiert, Verfügbarkeit ehrlich gemeldet.** Die
  Installation und die Updates (`install.sh`, `post-update.sh`, `stack-update.sh`) ziehen jetzt
  `openssh-server` mit; die Installation aktiviert den SSH-Dienst (`enable --now ssh`). Der
  Support-Tunnel prüft nativ ehrlich, ob ein sshd auf Port 22 lauscht (über `/proc/net/tcp`), statt sich
  auf die Einstellung zu verlassen; ein neues Feld `shellReason` (`sshd_not_listening`,
  `local_user_disabled`, …) sagt im Installateur-Portal, warum keine Fern-Shell möglich ist.
- **Sungrow: Betreiber-Leistungsgrenze `sungrow.maxPowerW`.** Neue Beta-Einstellung („Maximale
  Akku-Leistung") begrenzt die von DVhub vorgegebene Lade-/Entladeleistung für ALLE Quellen (EOS,
  Regeln, §14a, Netzanschluss, Hand-Sollwert) — sie wirkt im Aktuator als Kleinstwert aus
  Geräte-Nennleistung (bei zwei WR die Summe beider BDC), Profil-Grenze und Betreiber-Vorgabe. Leer/0 =
  die Geräte-Nennleistung gilt. Nützlich zur vorsichtigen Inbetriebnahme.
- **Sungrow zwei WR: Netzstrom-im-Akku-Zähler und Akkukapazität für beide Akkus.** Der Netzstrom-Zähler
  rechnet bei aktiver Aggregation mit der **Systemkapazität = Summe beider Akkus** (Hauptanlage +
  `sungrow.secondInverter.batteryCapacityWh`) und dem System-SoC; ist die Zweit-Kapazität nicht
  eingetragen, gilt die Summe als unbekannt (keine Kappung, nichts abbuchen — Sperre bleibt im Zweifel
  an). Neue Einstellungen unter „Sungrow-Akkusteuerung" (Beta): Adresse des zweiten WR, „Werte zur
  Systemsumme zusammenzählen" und die Akkukapazität des zweiten WR. DVhub liest die Akkukapazität beider
  WR aus Register 5639 und zeigt sie als **Vorschlag** (Leitstand/Installateur-Portal) an — sie wird
  nicht automatisch gesetzt.
- **Sungrow: zwei WR im Master/Slave-Parallelbetrieb (Beta).** Laut Sungrow-Doku V1.1.9/V1.1.11
  (Energy-Management sowie Einspeise-/Wirkleistungsbegrenzung) werden die Steuerregister
  (EMS-Modus 13050, Befehl 13051, Leistung 13052, Herzschlag 13080) im Parallelbetrieb **nur an den
  Master** geschrieben; der Master verteilt Laden/Entladen intern auf den Slave. DVhub steuert daher
  weiterhin ausschließlich den Master (Verbindung `victron.*` = der WR mit dem Smart Meter). Ein
  zweiter Schreibpfad würde gegen die Master-Koordination arbeiten und ist bewusst nicht gebaut.
  Optional lässt sich der zweite WR über `sungrow.secondInverter.host` (Port 502, Unit-ID 1)
  **nur lesend** anbinden (eigener Modbus-Pool, kein Schreibzugriff); Netz und Last liefert der
  einzige Zähler am Master als System-Werte. Erst wenn am Gerät bestätigt ist, dass der Master die
  System-Summen *nicht* meldet, zählt `sungrow.secondInverter.aggregateTelemetry` PV, Akku-Leistung
  und Leistungsgrenze beider WR für den Regler zusammen. Standard aus — ohne zweite Verbindung
  arbeitet der Einzel-WR-Pfad unverändert wie bisher. Der Kundentest (1.0.11-dev) bestätigte: der
  Master meldet **nicht** die System-Summen (Slave trug 2,1–2,4 kW, Master-Akku 0 W), daher ist die
  Aggregation bei zwei WR nötig und richtig. Mit aktiver Aggregation zeigt `/api/status` jetzt die
  Slave-Werte (ohne LAN-IP) und die System-Summen (`sungrowSystemPvW/BatteryW/LoadW`), und die
  angezeigte/telemetrische **Hauslast** wird auf die System-Last korrigiert
  (`Last_System = Last_Master + Slave-PV − Slave-Akku`), weil der einzige Zähler am Master die
  Slave-Leistung nicht als Hausverbrauch sieht.
- **Sungrow: Absicherung gegen hängenden Zwangsbetrieb (M3/M3a, sicherheitskritisch).** Auf Paket-Boxen
  provisioniert DVhub ein externes Not-Aus (`ExecStopPost` → gibt den Forced-Modus beim geordneten
  Dienst-Stop sicher frei) und einen Box-Watchdog-Timer (alle 60 s), der bei eingefrorenem DVhub den
  Wechselrichter freigibt. Das systemd-Drop-in wird zuverlässig angelegt (Allowlist erweitert,
  `daemon-reload` läuft mit) und die Absicherungs-Skripte liegen im Paket. Zusätzlich Merker-Start-Reset
  nach Neustart im Forced-Modus (C3).
- **Sungrow: Block-Reads statt Einzel-Lesungen je Takt (N3).** Register werden blockweise gelesen statt
  einzeln — deutlich weniger Modbus-Anfragen je Regeltakt.
- **Sungrow: Gerätegrenzen 33047/33048/33049 lesen (nur lesend, B3/H).** Max. Lade-/Entladeleistung je
  WR werden aus den Geräteregistern gelesen (Laden ≠ Entladen) und als GUI-Vorschlag angezeigt — kein
  Schreibzugriff auf diese Register.
- **Leitstand: Regeltakt-Einstellung und Modbus-Gesundheit je WR (M7).** Neue Einstellung „Regeltakt"
  (`sungrow.regulateEveryMs`, Slave separat) und eine Modbus-Zeile (Takt · Antwort · Fehler 24 h) je WR
  in der Wechselrichter-Kachel; je WR eigener Anteil, Akku-Richtung und wirksame Grenze.
- **Box-Uhr: NTP beim Provisionieren aktivieren (Aufgabe 11).** Die Provisionierung aktiviert
  `systemd-timesyncd` und meldet den Zustand.
- **Installateur-Portal: Steuerungs-Report.** Zeigt Provider, Netzzähler, Steuermodus und Topologie auf
  einen Blick.

## [1.0.10] - 2026-11-13

Release nach gut einer Woche; genau dieser Stand lief vorher im Echtbetrieb auf der eigenen Anlage. Überblick nach
Themen — die Einzelheiten stehen in den Einträgen darunter:

- **EOS:** DVhub liefert das DVhub-EOS aus (Akkudoktor-EOS `main` plus die offenen PRs, die DVhub braucht) statt
  Vanilla v0.4.0rc3, **immer mit aktivem Rust-Kern** — die Optimierung rechnet bitgleich, aber rund 25-mal schneller,
  auch auf kleinen Geräten. EOS plant mit der Netzanschlussgrenze (Schwellen-Peak-Shaving), der Steuerzeitraum kann
  „automatisch“ bis zur nächsten Frist reichen, Generationen sind eine Auswahl (Standard 200), das E-Auto-Ziel gilt
  erst zur Abfahrt. Der EOS-Fernbetrieb (Rechendienst) entfällt.
- **Netzanschluss:** DVhub hält die Bezugsgrenze des Hausanschlusses ein (ab Werk aus). Zuerst gibt die
  Akku-Netzladung nach und der Akku deckt mit — jetzt auch ohne Victron —, erst dann werden Wallbox, Heizstab und
  EEBUS-Geräte gekürzt. Mit Victron gilt zusätzlich die Eingangsgrenze aus dem GX (Reg. 2714), die strengere gewinnt.
- **Not-Halt „als ob DVhub aus ist“:** DVhubs eigene Vorgaben werden einmal zurückgenommen, danach schreibt DVhub
  nichts mehr — auch nicht §51, Direktvermarkter-Abregelung, §14a oder SoC-Boden. Der Netz-Sollwert bleibt, wie er
  ist.
- **§14a:** Aufteilung nach aktuellem Bedarf statt nach Nennleistung, der Hausspeicher deckt zuerst, EEBUS-Geräte
  laufen nach Neustart oder Störung wieder an.
- **E-Auto:** Wochenplan mit Mindest- und Max-Ladestand, eine Zeile je Abfahrtstag, neue Bedienung (Karten, Blatt,
  „Pendeln Mo–Fr“); Einmal-Ziel als Knopf mit Dialog, auch ohne Wochenplan; einphasiges Laden; der Heimweg zählt
  nicht mehr.
- **Neu:** LUOX/Lumenaza als Datenquelle (Day-Ahead aus dem Kundenportal, Abgleich der Direktvermarktung), Sungrow
  SH Hybrid (Beta, nur Bleeding Edge), Netzspannung und -frequenz zentral (Kachel „Netz · Zähler“, Datenspende nur
  mit eigener Zustimmung), zweite Victron-Anlage: Einspeisen aus Akku 2 (Beta); die Oberfläche lädt nach einem Update
  selbst neu.
- **Updates und Lizenz:** Bleeding Edge auch für Paket-Installationen; ein Lizenz-Umzug auf eine andere Box wird
  gemeldet, ein kopierter Lizenzzustand bindet nicht mehr von selbst.
- **Historie:** eigene Messwerte zuerst, der VRM-Import füllt nur auf.
- **Robustheit:** Modbus (Zeitüberschreitungen, zu kurze Antworten, Lese-Anfragen), kaputte `config.json` wird
  gesichert statt überschrieben, der Lese-Modus schreibt wirklich nichts; dazu die Befunde mehrerer Prüfrunden
  (Abschnitt „Behoben“).

### Neu

- **1.0.11: Preisschwanz für EOS aus der Residuallast-Prognose von dvhub.online.** Hinter den festen
  Börsenpreisen rechnet EOS jetzt mit der Preisprognose von dvhub.online (`/v1/residual-load/outlook`). Die
  Prognose entsteht aus Wetter, Wind, Sonne und Verbrauch. Sie liefert fünf Tage hinter dem letzten bekannten
  Börsentag je Stunde P10/P50/P90 für DE-LU, im Rückblick mit Fehler 19–28 statt 26–39 €/MWh.
  - DVhub nimmt P50, je Viertelstunde den Stundenwert. Feste Day-Ahead-Preise haben immer Vorrang.
  - Bezug und Einspeisung entstehen auf demselben Weg wie für feste Preise: Tarif, Anbieterpreis, Netzentgelte,
    Marktprämie.
  - Abruf 10 min nach den vier täglichen Läufen, mit Frist. Die Kennung enthält nur Programm und Version.
  - Die letzte gültige Prognose liegt auf der Platte (`price_outlook_cache.json`) und gilt bis 48 h nach ihrer
    Ausgabe weiter, auch nach einem Neustart. Danach gibt es keinen Schwanz mehr: EOS plant nur über die festen
    Preise. Der Steuerzeitraum bleibt dabei gleich, und der Lauf geht.
  - Leitstand und Integrationen zeigen „Preisprognose nicht verfügbar seit …“.
  - Nur Preiszone DE-LU. Andere Zonen haben keinen Schwanz mehr (siehe Geändert).
  - Eigener Schalter „Preisprognose von dvhub.online“ (Einstellungen → EPEX, `epex.priceOutlook`), unabhängig von der
    Preisquelle. Standard „automatisch“: an bei DVhub und LUOX, aus bei „Öffentlich (Energy-Charts)“. Nutzer von
    „Öffentlich“ können die Prognose einschalten, alle anderen sie ausschalten. Configs ohne das Feld verhalten sich wie
    bisher. Abruf nur bei an; Umschalten löst einen neuen EOS-Lauf aus. Leitstand und DV-EOS-Karte zeigen „aus
    (Preisquelle Öffentlich) — einschaltbar …“ bzw. „ausgeschaltet …“.

  Neue Lese-Schnittstelle `GET /api/price/outlook`. `GET /api/eos/plan` liefert zusätzlich `priceTail` und je
  Zeile `priceSource`. Ausführlich: `docs/PREISPROGNOSE-EOS.md`.

- **1.0.11: Tage im Voraus planen.**
  - Den EOS-Prognosehorizont gibt es zusätzlich mit 96, 120 und 144 h. DVhub fordert dann bei EOS den passenden
    Schwanz an (`tail_horizon_hours`) und verlängert die Lastprognose mit.
  - Neu beim Steuerzeitraum ist „Bis in die Preisprognose“: EOS plant bis 120 h Slot für Slot, so weit Preise, PV
    und Last reichen. Umgesetzt wird nur, was auf festen Preisen liegt.
  - Gemessene Rechenzeit (Rust-Kern) beim Steuerzeitraum 72 / 96 / 120 h: 2,2- / 3,1- / 3,6- bis 4-mal so lang wie
    bei 30 h. Ein längerer Schwanz kostet fast nichts.
  - Die EOS-Karte zeigt, wie weit EOS vorausschaut und ob PV-, Verbrauchs- oder Preisprognose das begrenzt.
  - Standards bleiben: Prognosehorizont automatisch 72 h, Steuerzeitraum ganzer bekannter Preiszeitraum.
  - Hinweis statt Umstellen (Christin 12.11.2026): Ist die Preisprognose an (DE-LU), steht unter dem EOS-Fahrplan
    und in den Einstellungen beim Steuerzeitraum, wie weit EOS mit „Bis in die Preisprognose“ planen könnte (bis
    120 h, kürzer, wenn die PV-Prognose früher endet) und wie lange ein Lauf dann **auf diesem Gerät** etwa dauert.
    Die Dauer kommt aus den gemessenen letzten Läufen und wird linear mit dem Steuerzeitraum hochgerechnet
    (`eosRun.secPerControlHour`, neu je Lauf gemessen). Über 10 min wird der Hinweis zur Warnung. Neu in
    `/api/eos/plan` und `/api/price/outlook`: `horizonHint`.

- **1.0.11: Preisprognose in der Leitstand-Preiskurve.** Hinter den festen Börsenpreisen erscheint bis jetzt + 36 h
  eine gestrichelte „Preisprognose“ mit einem hellen Band P10–P90 und dem Bereich „Prognose“. Der Tooltip zeigt ganze
  Cent mit Spanne. Prognose-Slots lassen sich nicht für Zeitpläne auswählen. Im EOS-Fahrplan und unter „Laut
  EOS-Plan“ heißt der Bereich hinter den festen Preisen jetzt „Preisprognose“ statt „Preise geschätzt“.

- **Oberfläche lädt nach einem Update selbst neu.** Eine offene Seite — besonders die Home-Screen-Webapp — erkennt
  eine neue DVhub-Version und lädt neu, statt bis zum Schließen den alten Stand zu zeigen (Anlass: nach einem Update
  fehlte in der offenen Webapp der E-Auto-Wochenplan). Der Server hängt an jede JSON-Antwort die Build-Kennung der
  Oberfläche (`X-DVhub-Build`, Hash aus Version und Inhalt von `public/`); die vorhandenen Status-Abfragen reichen,
  beim Zurückkehren in die Webapp prüft die Seite einmal `/health`. Wird nichts bearbeitet, lädt sie nach kurzem
  Hinweis neu; ist ein Dialog oder eine Seitenleiste offen, stehen ungespeicherte Einstellungen oder ein Entwurf der
  E-Auto-Kachel an oder wurde ohne Speichern etwas eingegeben, erscheint „Neue DVhub-Version installiert — neu laden“
  mit Knopf, und sie lädt nach dem Speichern bzw. Schließen von selbst. Kein Endlos-Neuladen: je Kennung höchstens
  einmal in 10 min, überhaupt höchstens einmal je Minute, sonst nur der Hinweis. Wirkt ab dem ersten Update nach
  dieser Version (eine schon offene ältere Seite kennt den Mechanismus noch nicht).

- **Sungrow SH Hybrid als Beta-Hersteller (nur Bleeding Edge).** Neues Herstellerprofil `sungrow` für SH3.0–10RS,
  SH5.0–10RT (inkl. -20/-V112/-V122), SH5T–SH25T und MG5/6RL über Modbus TCP (LAN-Port oder WiNet-S/S2, Port 502,
  Unit-ID 1), Register nach Sungrow-Protokoll V1.1.9. DVhub erkennt das Gerät am Typcode und schreibt nur an einen
  erkannten Hybrid-Wechselrichter (ein String-WR der SG-Serie wird gelesen, aber nicht gesteuert). Liest SoC,
  Akku-, PV-, Haus- und Netzleistung (Smart Meter 5601–5608, ältere Firmware: Einspeiseleistung 13010), dazu
  Seriennummer, SoH, Akkutemperatur und Tageswerte. Steuert den Akku über den Netz-Sollwert: nahe 0 W bleibt der
  Wechselrichter in Self-consumption, sonst Forced mode mit Laden/Entladen und Leistung (13050–13052), alle 10 s aus
  Netz- und Akku-Messung nachgeführt — ohne Bezugs-Wunsch nie Laden aus dem Netz, ohne Einspeise-Wunsch nie Entladen
  ins Netz; ohne frische Messwerte oder Sollwert zurück in Self-consumption. Abregelung (Direktvermarkter, §51) über
  die Einspeisebegrenzung am Netzpunkt (13088/13074/13087), vorher gesichert und bei Freigabe zurückgeschrieben.
  Jeder Write mit Rücklesen; Holding-Register werden nicht zyklisch gelesen (WiNet-S). Steuermodus einstellbar
  (Einstellungen → Anlage verbinden → „Sungrow-Akkusteuerung“, Beta): **External EMS** (Standard) mit Herzschlag 13080
  alle 10 s, Frist 30 s (20–300 s) — fällt DVhub aus, kehrt der Wechselrichter selbst in Self-consumption zurück;
  ohne das Register (alte Firmware) steuert DVhub den Akku nicht und meldet das. Alternativ **Forced mode** (ohne
  Rückfall). Ein Moduswechsel geht erst über Self-consumption. Not-Halt nimmt einen von DVhub gesetzten
  Zwangs-/EMS-Betrieb einmal zurück, danach auch kein Herzschlag. Ein fremdes EMS (Modus External/VPP) wird nicht übersteuert. Noch nicht an
  echter Hardware geprüft — Anleitung für den Test: `docs/SUNGROW-BETA.md`. Allgemein neu dafür: Profil-Punkte mit
  `notAvailableRaw` (Gerät meldet „kein Wert“ → leer statt Zahl), Zähler mit 4×int32 (`meter.readType: 'int32'`,
  Ersatzregister `meter.fallback`), Sequenzschritte mit `optional` (Register fehlt → Schritt übersprungen) und
  Steuerpunkte mit `verify` (Rücklesen nach jedem Write).

- **LUOX/Lumenaza als Datenquelle (Einstellungen → Strompreise → „LUOX / Lumenaza“).** Mit den eigenen Zugangsdaten
  des LUOX-Kundenportals (inoffizielle Portal-Schnittstelle, nur lesende Abrufe; Token 0600 im Datenverzeichnis,
  gebunden an E-Mail und Passwort, Refresh mit Rotation, sonst neue Anmeldung; abgelehnte Zugangsdaten sperren den
  Abruf 6 h): **Preisquelle „LUOX-Kundenportal“** holt die Day-Ahead-Viertelstundenpreise direkt bei LUOX statt über
  öffentliche Preisanbieter — fehlt ein Tag, füllt dvhub.online/Energy-Charts ihn auf, und DVhub fragt bis 20 Uhr
  weiter bei LUOX nach. **Anbieter „LUOX Dynamisch“** im Strompreis „Vom Stromanbieter“: als Energiepreis netto den
  Spot je Viertelstunde, als Endpreis (vorbereitet, ungeprüft bis zur ersten Abrechnung, eigener Schalter) (Spot + 3 %
  vom Betrag) × MwSt + Netzentgelt, Umlagen, Stromsteuer und Herkunftsnachweise laut Produktangaben im Portal.
  **Direktvermarktung täglich abgleichen**: Abrechnungsschein (Einspeisung × Day-Ahead → Vergütung, 15 min, XLSX ohne
  neue Abhängigkeit gelesen) und Tagessummen der Einspeisung des Erzeugervertrags in die Datenbank, Bericht neben
  DVhubs eigener Einspeisung × Day-Ahead — nur zum Abgleich, DVhub steuert nicht danach. **Lumenaza-Partner-API**
  (OAuth2 Client Credentials) vorbereitet und ab Werk aus; eingeschaltet mit Zugangsdaten geht sie bei Preisen und
  Einspeisung vor dem Portal. LUOX liefert nur die Preiszone DE-LU; bei einer anderen Zone gilt die öffentliche Quelle.
- **EOS-Schwellen-Peak-Shaving: Akku deckt in gehaltenen Slots den Bezug über der Netzanschlussgrenze.** Liefert der
  EOS-Plan an seinen Akku-Instruktionen `peak_shaving_threshold_w` (unser EOS mit der Netzbezugs-Grenze, PR D; Vanilla
  v0.4.0rc3 kennt das Feld nicht), deckelt DVhub in Slots, in denen der Plan den Akku hält („Akku halten“) oder aus dem
  Netz lädt, den positiven Netz-Sollwert auf diese Schwelle (`ctx.batteryAssist`, Quelle `eos-threshold`): Victron und
  jedes Profil mit schreibbarem Netz-Sollwert holen den Bezug über der Schwelle aus dem Akku, der Rest bleibt gehalten.
  Freigegebene Slots, Slots ohne Schwelle und Anlagen ohne steuerbaren Akku bleiben unverändert; ohne das Feld verhält
  sich DVhub wie bisher. Deckt der Netzanschluss-Wächter dieselbe (oder eine strengere) Grenze schon, stellt die
  EOS-Schwelle keine zweite Anforderung. Strengstes Ziel gewinnt (§14a, Netzanschluss, Peak Shaving), im Not-Halt keine
  Akku-Hilfe, Victron-Register 2714/2715 bleiben unberührt. Solange eine Schwelle wirkt, sperrt die Einspeisung aus
  Akku 2 den Akku 1 nicht. Leitstand (Kachel „Netzanschluss“): „EOS: Akku deckt über X kW“. Wirkt nur mit
  eingeschaltetem „Akku halten“ (`optimizer.eosGridHoldEnabled`) und einem EOS, das PR D enthält.
- **E-Auto: Wochenplan mit Mindest- und Max-Ladestand.** Je Wochentag steht im Wochenplan jetzt, wie voll das Auto bei
  der Abfahrt **mindestens** sein muss und wie viel Ladestand die **Fahrt** danach etwa braucht — beides in %, nicht
  mehr in km. Dazu ein **Max-Ladestand, wenn günstig** (Standard 80 %, leer = aus): Ist Laden günstig (billige Nacht,
  PV-Überschuss), lädt EOS über das Mindestziel bis dorthin. Was eine zusätzliche kWh wert ist, schätzt DVhub aus Preisen
  und PV der nächsten 7 Tage (was sie später an Ladekosten spart, minus 1 ct Sicherheitsabschlag) und gibt es EOS als
  Wertstufen mit. Ist der Max-Ladestand erreicht, beendet DVhub das Laden an der Wallbox; eine Ladegrenze im Auto kann
  zusätzlich bestehen. Dafür zählt nur ein Ladestand, der nach dem zuletzt gesehenen Abstecken gelesen wurde — ein
  Wert von vor der Fahrt (TeslaMate, Fahrzeugtreiber) stoppt die Box nicht mehr (Fable R5 P3-2). „Sofort laden“ von Hand und der Not-Halt bleiben unberührt.
  - **Vorausschauend:** Das Mindestziel rechnet DVhub über die Fahrten der nächsten 8 Tage — reicht die Zeit zwischen
    zwei Fahrten nicht zum Nachladen (z. B. Samstag 09:00 und 13:00), steigt das Ziel der ersten Abfahrt.
  - **Einmal-Ziel:** „Morgen längere Strecke“ = einmal z. B. 75 % bis 08:00 (Leitstand-Kachel und Integrationen →
    evcc). Der Wochenplan bleibt, wie er ist; nach der Abfahrt ist das Ziel vorbei. Eine vorgezogene Einmal-Abfahrt
    lässt die ersetzte reguläre Abfahrt danach nicht wieder aufleben. Das Einmal-Ziel ersetzt höchstens die eine
    Abfahrt, zu der es gehört (dasselbe Fenster bzw. die nächste Abfahrt bis 24 h); Wochenplan-Abfahrten davor bleiben
    mit Mindestziel und Frist und kommen zuerst — auch bei einem Ziel in Wochen. Welche Abfahrt ersetzt ist, hängt
    nicht davon ab, wann man nachsieht.
    **Bedienung in der Kachel (11.11.2026):** statt dauerhafter Felder der Knopf **„Einmalige Abfahrt planen“** mit
    Dialog (Abfahrt als Datum + Uhrzeit, mindestens %, unter „Erweitert“ Verbrauch der Fahrt und einmal „zuhause ab“;
    am Handy als Blatt von unten). Solange es gilt, zeigt die Kachel **„Einmalig: Fr 14.11. 07:30 · mind. 80 %“**
    mit „Ändern“/„Beenden“ und was es bewirkt (ersetzte Wochenplan-Abfahrt, welche davor noch gilt, wann es endet).
    **Ende von selbst:** zur Abfahrt (10 min Vorlauf) bzw. beim Abstecken in der halben Stunde davor; danach räumt
    DVhub das Einmal-Ziel (und eine vergangene einmalige Ankunft) aus der Konfiguration, sobald es an der Planung
    nichts mehr ändert — ein vergangenes Ziel wirkt nie still weiter, und der Knopf erscheint wieder. Neue Termine in
    der Vergangenheit lehnt DVhub ab; Hinweise im Dialog, wenn die Abfahrt vor der erwarteten Ankunft liegt oder das
    Mindestziel über „Max, wenn günstig“. **Gleiche Bedienung überall:** Leitstand-Kachel, Family-Ansicht (E-Auto-Panel)
    und Integrationsseite (Einstellungen → E-Auto, statt der alten Dauerfelder) nutzen denselben Baustein; gespeichert
    wird sofort über `/api/ev` (Anmeldung + Pro, wie die übrige E-Auto-Planung). **Wirkt auch bei ausgeschaltetem
    Wochenplan:** dann ist das Einmal-Ziel die einzige Abfahrt (Frist und Ziel an EOS, Wertstufen, Vorplanung), der
    Wochenplan bleibt aus, nach der Abfahrt plant DVhub wieder keine.
  - **Zeile = Tag der Abfahrt, Bedienung neu (T-0427, Christin 11.11.2026):** Jede Zeile des Wochenplans ist jetzt der
    Tag, an dem man losfährt — „Dienstag 08:30 mit 80 %“ steht bei Dienstag; vorher war es der Tag der Ankunft, und
    man musste in die Montagszeile eine Ankunft erfinden. Statt eines Rasters aus Zeitfeldern: oben die
    **Standardwerte** (Wochenplan an/aus, „Standard: mindestens bei Abfahrt“, „Wenn günstig laden bis“), darunter je
    Tag eine **Karte in Klartext** („Di · 08:30 · mind. 80 %“) mit Schalter „fahre an diesem Tag“; Antippen öffnet ein
    **Blatt** wie beim Einmal-Ziel: Abfahrt, mindestens (Knöpfe 50–100 % oder frei), unter „Erweitert“ optional
    **„zuhause ab“** (am Vortag oder am selben Tag) und **„Verbrauch dieser Fahrt ≈ … %“** mit „→ bei Ankunft ≈ X %“
    (leer = 0, nicht mehr in jeder Zeile). Dazu **„Pendeln Mo–Fr einrichten“**, „Wie Montag“ und „Woche leeren“.
    Oben in Klartext, was DVhub daraus macht (nächste Abfahrt, ab wann geladen wird, Ladestand bei Ankunft); die
    Technik (EOS-Ziele, Wertstufen) eingeklappt unter „Details zur Ladeplanung“. Breit stehen die Tage als
    Wochenleiste nebeneinander. Gleich in Leitstand-Kachel, Family-Ansicht und Integrationsseite; das Einmal-Ziel
    steht als eigene Karte („Einmalig: Fr 13.11. 06:30 · mind. 85 %“) über der Woche und nutzt dieselben Begriffe.
    **Geplant wird genau wie vorher** (Äquivalenztest über Zufallspläne und zwei Wochen). **Alte Pläne werden beim
    Laden einmal umgerechnet:** Hilfs-Ankünfte (am Vormittag knapp nach der Abfahrtszeit, nur eingetragen, damit die
    Abfahrt auf den Folgetag rutscht) fallen weg, zwei Abfahrten an einem Tag bleiben beide; der Plan zeigt einmal
    „Wochenplan umgestellt — bitte prüfen“ mit der Liste der Änderungen, der alte Plan bleibt in der Konfiguration
    gesichert. **Rückweg auf 1.0.9:** der Plan wird zusätzlich im alten Format mitgeschrieben; ändert eine ältere
    Version ihn, gilt deren Stand nach dem nächsten Update. `/api/ev`: neues Feld `weeklyDepartures`, das alte
    `weeklyPlan` wird weiter angenommen.
  - **Ohne passendes EOS wie bisher:** Kennt EOS die Wertstufen nicht (Vanilla v0.4.0rc3), lädt EOS nur bis zum
    Mindestziel, Max-Ladestand und Wallbox-Grenze ruhen; das Mindestziel bleibt vorausschauend. Die Oberfläche sagt es.
  - **Einphasig laden,** wenn die Wallbox umschalten kann (evcc meldet es je Ladepunkt): kleine Leistungen 1,4–3,7 kW
    statt erst ab 4,1 kW dreiphasig. EOS bekommt nur noch Ladestufen, die die Wallbox wirklich fahren kann.
    **Einphasig höchstens 20 A** (4,6 kVA Schieflast nach VDE-AR-N 4100; evcc selbst deckelt einphasig nicht): bei
    einer 22-kW-Box mit Mindeststrom 10 A stellte DVhub sonst bis zu 30 A auf eine Phase. Zwischen 4,6 kW und der
    dreiphasigen Mindestleistung gibt es keine Stufe; liegt der Mindeststrom über 20 A, lädt DVhub nur dreiphasig.
    Gilt auch für Autos, die nur einphasig laden. Ein kleinerer Wert ist einstellbar
    (`optimizer.evOnePhaseMaxCurrentA`), ein größerer gilt nicht.
    Im Not-Halt und im Lese-Modus schaltet DVhub keine Phasen und stoppt nicht am Max-Ladestand — auch nicht, wenn
    der Not-Halt mitten in einem Befehl („erst Strom, dann Phasen“) oder während des Plan-Abrufs kommt.
    **Von Hand umgestellt bleibt umgestellt:** Stellt jemand die Phasen in evcc um (App, auch auf „automatisch“),
    erkennt DVhub das an der eingestellten Phasenzahl und schaltet die Phasen für diesen Ladevorgang nicht mehr — bis
    zum Abstecken; der Ladestrom passt sich der gewählten Phasenzahl an, der Netzanschluss-Wächter begrenzt weiter.
    Vorher galt der Befehl bei gleichem Strom als unverändert, und das Auto lud dreiphasig mit z. B. 8,3 kW statt
    2,75 kW. Damit kurz veraltete evcc-Meldungen nicht als Änderung gelten, zählen sie erst eine Minute nach DVhubs
    eigenem Befehl, nur aus Abfragen danach und erst in der zweiten Abfrage; evccs eigene Umschaltung (aktive Phasen)
    zählt nie. Status: `GET /api/integration/evcc/eos` → `phasesByCustomer`.
    **Danach wieder wie vorher:** Hat DVhub für sein eigenes Laden die Phasen umgestellt (z. B. evcc auf „automatisch“
    → einphasig), stellt es nach seiner Ladung den Wert von vorher wieder her — „automatisch“ bzw. fest 1 oder 3. Danach
    heißt: Plan ohne Ladung, Max-Ladestand erreicht, „Laden stoppen“, Abstecken; immer erst nach dem Stopp, damit
    „Sofort laden“ nicht kurz mit allen Phasen lädt. Abgesteckt stellt DVhub keine Phasen ein. Der Not-Halt nimmt die
    eigene Phasen-Vorgabe beim Aktivieren genau einmal zurück (nur wenn evcc noch auf DVhubs Phasen steht und DVhubs
    Ladung gestoppt ist), danach kein Befehl. Von außen umgestellt: nichts zurückstellen; Lese-Modus: nichts schreiben.
    Der Wert von vorher übersteht einen Neustart (`ev_owned.json`); Status `phasesRestoreTo`. Ob DVhub umschalten muss,
    entscheidet die in evcc eingestellte Phasenzahl (nicht die gerade aktiven Phasen, die nach einer Umschaltung bis zur
    nächsten Abfrage nachhängen) — sonst lud ein einphasiger Slot auf „automatisch“ kurz dreiphasig. Nach einem
    Phasenbefehl setzt eine ältere, später ankommende evcc-Antwort die Phasenzahl nicht zurück; überholte Antworten
    einer evcc-Abfrage gelten generell nicht mehr. Stellt jemand die
    Phasen kurz vor dem Not-Halt um, gilt das als Änderung von außen.
  - **Wertstufen frisch zum Lauf:** Vor jedem von DVhub angestoßenen EOS-Lauf gehen nach dem Prognose-Push auch die
    Wertstufen des Autos an EOS — vorher rechnete ein Lauf mit den Stufen des letzten Abgleichs (nach dem Start leer).
  - **Start-Ladestand des Autos an EOS abgerundet** statt gerundet — EOS plant nie mit mehr, als drin ist.
  - **Übernahme:** Bestehende Wochenpläne werden beim Start einmal umgerechnet — Ziel in kWh/km in %. Status unter
    `GET /api/ev` (`targets`: Mindestziel, Max, Wertstufen; `maxStop`). Kaputte alte Werte (z. B. ein leeres Ziel `[]`)
    gelten als „nicht gesetzt“ statt als Mindest-Ladestand 0 %.
  - **Der Heimweg zählt nicht mehr:** Geplant wird nur mit dem je Abfahrt eingetragenen Verbrauch der Fahrt in %
    („Fahrt %“). Ein alter Heimweg in km — allgemein oder je Tag — wird weder in Fahrten umgerechnet noch vom
    erwarteten Ladestand bei Ankunft abgezogen; der Heimweg ist jedes Mal anders, und DVhub weiß nicht, ob das Auto
    auf dem Heimweg ist oder noch woanders hinfährt. Der Wochenplan-Editor weist auf einen alten allgemeinen Heimweg
    hin.
- **§14a: Hausspeicher deckt zuerst (Schnittstelle).** Verlangt der Netzbetreiber eine Reduzierung, berechnet DVhub
  die benötigte Akku-Hilfe (Bedarf der steuerbaren Verbraucher über der Grenze plus Haushalt ohne Speicher) und fordert
  sie über eine schmale Schnittstelle bei der Akku-Steuerung an (`ctx.batteryAssist.request({ source: 'p14a', coverW,
  untilMs })`). Gekürzt wird weiter nach dem gemessenen Netzbezug am Anschlusspunkt — liefert der Speicher, steigen
  die Anteile, sonst bleibt es bei der Kürzung. Angefordert wird nur mit gültigem, frischem Zählerwert (höchstens
  30 s alt); Anfragen gehen nacheinander raus, eine Freigabe wird wiederholt, bis die Akku-Steuerung sie bestätigt.
  Solange er hilft, lädt der Speicher nicht aus dem Netz; im Not-Halt keine Akku-Hilfe. Einstellung „Hausspeicher deckt zuerst (Akku-Hilfe)“ (System → §14a, ab Werk an). Wirksam erst
  mit der Akku-Steuerung, die die Anforderung umsetzt (eigener Zweig); bis dahin ändert sich nichts.
- **Bleeding Edge auch für Paket-Installationen.** Native Boxen mit signierten Paketen können wieder auf Bleeding Edge
  wechseln, sobald ein Bleeding-Edge-Paket veröffentlicht ist (signierter Index `channels/index-dev.json`). Gibt es
  keins, bleibt die Box auf Stabil und die Oberfläche sagt: „Für Paket-Installationen ist derzeit kein
  Bleeding-Edge-Paket veröffentlicht.“ Rückschritt-Prüfung und Kanal-Rückfall bei einem gescheiterten Wechsel gelten
  wie bisher; ein älteres stabiles Paket erscheint nicht mehr als „Update“. Die Bleeding-Edge-Pakete werden vorerst
  von Hand aus `main` gebaut, nur aus Commits, die auf `origin/main` liegen (`docs/release-pakete.md`).
- **Version 1.0.10 auf main.** Bleeding-Edge-Pakete aus `main` heißen `1.0.10-dev.…` und sortieren damit nach 1.0.9.
- **Lizenz-Umzug wird gemeldet.** Bindet eine andere Box die Lizenz an sich, schaltete die bisherige Box die
  Pro-Funktionen bisher still ab. Jetzt kommt einmal je Umzug eine Benachrichtigung über die eingerichteten Kanäle
  (auch im Betrieb mit getrenntem Runtime-Prozess), und der Leitstand zeigt „Deine Lizenz ist jetzt auf einer anderen
  Box …“ mit dem Weg zurück (Einstellungen → Lizenz → „An diese Box binden“).
- **Netzspannung und Netzfrequenz zentral.** Der Poller liest L1–L3-Spannung und Netzfrequenz des Netzzählers mit
  und legt sie in den Live-Zustand (`/api/status`: `victron.gridVoltage` roh, `gridVoltage` mit Frische-Prüfung).
  Der Leitstand zeigt sie in der neuen Kachel „Netz · Zähler“: L1–L3 in V (eine Nachkommastelle), Frequenz in Hz
  (zwei Nachkommastellen), „–“ ohne Werte, „veraltet“ bei Werten älter als 2 min; gelb markiert, wenn eine Phase
  außerhalb 207–253 V oder die Frequenz außerhalb 49,8–50,2 Hz liegt. Quellen: Victron per Modbus (alle 30 s, nur
  lesend), Victron per MQTT (Grid-Topics) und der SPiNE EnergyLink (aus derselben Abfrage wie die Netzleistung).
  Andere Profile definieren keine Spannungsfelder, dort bleibt der Wert leer.
- **Netzzähler-Unit wird gesucht (GH #33).** Victron per Modbus fragt zuerst die konfigurierte bzw. System-Unit
  (Standard 100; ein Zähler mit DeviceInstance 0, etwa am VE.Can, liegt dort). Antwortet sie mit einer
  Modbus-Ausnahme (z. B. 10) oder ohne Spannung, sucht DVhub einmalig die Unit des Netzzählers
  (`com.victronenergy.grid`, erst 30–49, dann 1–247; z. B. 40 beim VM-3P75CT per Ethernet oder 31 beim EM540),
  merkt sie und nennt sie im Log (`victron_grid_meter_found`). Eine Zeitüberschreitung löst keine Suche aus.
- **Datenspende: Netzspannung je Phase.** Liefert die Anlage Spannungen, spendet DVhub sie als `voltage`-Messwert
  (V) — je Phase ein eigener Zähler „Netzspannung L1/L2/L3“, wie ein Spannungs-Sensor in der Home-Assistant-
  Integration. Jede Messung (alle 30 s, über MQTT/SPiNE häufiger) geht einmal hinaus, nur frische Werte. Neue Quelle
  „Netzspannung (L1–L3)“ in der Datenspende-Kachel, **ab Werk aus und nur mit eigener Zustimmung**: Wer bisher
  spendet, hat nur Leistungswerten zugestimmt — die Spannung geht erst hinaus, wenn man das Kästchen anhakt und die
  Nachfrage bestätigt (auch bei neuen Verknüpfungen; über den Support-Tunnel nicht einschaltbar). Bestehende Zähler
  und Spenden bleiben unverändert; die drei Zähler werden erst nach der Zustimmung beim ersten Wert registriert
  (Fable-Prüfung R3, P2-3).
- **EOS-Steuerzeitraum „automatisch“.** Neue Auswahl unter Einstellungen → EOS-Optimierung → „EOS Steuerzeitraum
  höchstens“: mindestens 6 h und bis zur Abfahrt des E-Autos (solange es bei EOS angemeldet ist) bzw. bis zum
  Fensterende eines planbaren Geräts, das heute noch nicht gelaufen ist (ohne Fensterende: frühester Start plus
  Laufzeit), höchstens so weit, wie Börsenpreise bekannt sind. Dahinter bewertet EOS die Restladung wie bisher über
  den Prognose-Schwanz. Gemessen auf 305 Tagen echter Daten gleichauf mit dem ganzen Preiszeitraum, bei etwa einem
  Viertel der Rechenzeit (mit 100 Generationen). Der bisherige Standard (ganzer bekannter Preiszeitraum) bleibt
  Standard. Das Protokoll `eos_control_horizon` nennt jetzt Modus, Grund und Frist.
- **EOS-Generationen als Auswahl.** „EOS Generationen“ bietet jetzt „200 (Standard)“, „100 (schwache Hardware,
  z. B. A55-Boards)“ und „Eigener Wert (50–1000)“. Der Leitstand zeigt am EOS-Fahrplan die mittlere Laufzeit der
  letzten acht Läufe; dauern sie im Mittel länger als 10 Minuten, schlägt er 100 Generationen und den Steuerzeitraum
  „automatisch“ vor. Umgestellt wird nichts von selbst.
- **E-Auto-Ziel erst zur Abfahrt, nicht schon um Mitternacht.** Steckte das Auto vormittags an (Börsenpreise für
  morgen noch nicht da) und lag die Abfahrt am nächsten Morgen, endete der EOS-Steuerzeitraum um Mitternacht — und
  EOS verlangte das Ladeziel schon dort, lud also am Abend teuer statt nachts. Jetzt reicht der Steuerzeitraum in
  genau diesem Fall bis zur Abfahrt; hinter den echten Preisen rechnet EOS mit den geschätzten. Sobald die echten
  Preise kommen, rechnet EOS neu. Der Leitstand kennzeichnet das am EOS-Fahrplan („Preise geschätzt“, mit Abfahrt)
  und unter „Laut EOS-Plan“. Aus Slots mit geschätzten Preisen setzt DVhub keine Akku-Regeln um; für den Hausakku
  allein bleibt es dabei, dass im Steuerzeitraum nur echte Preise liegen. Eine feste Grenze (6/12/24 h) bleibt fest.
  Mit „EOS rechnet nach eigenem Takt“ (dort schickt DVhub keine Schätzwerte) schneidet DVhub die Akku-Regeln nicht
  mehr an der alten Mitternacht ab, sobald seit über drei Stunden keine Schätzwerte mehr in EOS liegen — vorher
  fielen zwischen etwa 13 und 16 Uhr die Regeln für die Nacht weg, obwohl die Preise für morgen da waren. Nach einem
  Neustart von DVhub bleibt es bis zu drei Stunden beim vorsichtigen Schnitt (Fable-Prüfung R3, P3-2).
- **Netzanschluss: DVhub hält die Bezugsgrenze des Hausanschlusses ein.** Neue Einstellung „Netzanschluss maximal
  (kW)“ unter Netz & Recht, stabil (kein Beta), ab Werk leer = aus. Anlass: EOS plante 34,4 kW Netzbezug (Akku 27 kW +
  E-Auto 11 kW + Haus) an einem 29-kW-Anschluss. Der Wächter läuft bei jeder Zählerabfrage (Prod alle 2 s):
  - Jeder positive Netz-Sollwert (EOS, Kleine Börsenautomatik, Zeitplan, Handeingabe, Netzladen, §14a, „Akku halten“)
    wird auf Grenze − Sicherheitsabstand gedeckelt (Victron). Die Akku-Ladung aus dem Netz gibt damit immer zuerst nach.
  - Reicht das nicht, nimmt DVhub die steuerbaren Lasten zurück, Reihenfolge einstellbar (Standard Wallbox → Heizstab
    → EEBUS-Geräte). Die Wallbox regelt erst den Ladestrom bis zum Mindeststrom herunter und pausiert dann.
  - Die Pause ist hart: evcc geht auf „aus“, eine direkte Wallbox bekommt stop(), egal welcher Stopp-Modus
    eingestellt ist. Das gilt auch für „Sofort laden“ und für die §14a-Pause. Bisher lud evcc bei „minpv“ weiter.
    Senkt der Wechselrichter seine Akku-Ladung nicht binnen 10 s, kürzt DVhub die Geräte trotzdem.
  - Wieder frei gibt DVhub erst mit Rückschalt-Abstand: 30 s Luft, frühestens 60 s nach dem Eingriff, ein Gerät je
    Schritt. Optional gilt eine Grenze je Phase (A), weil Sicherungen je Phase auslösen.
  - Fail-safe: Ist der Zähler gestört oder sein Wert älter als 90 s, gibt DVhub keine neue Last frei. Der Akku-Sollwert
    sinkt dann auf Grenze − Abstand − geschätzte Grundlast − laufende Geräte.
  - Die Wallbox überwacht der Wächter IMMER, solange eine Grenze gilt (Christin 07.11.2026): mit oder ohne
    EOS-Weitergabe, bei „Sofort laden“, wenn evcc im eigenen Modus (pv/minpv/now) lädt und bei Handstart — und jeden
    ladenden evcc-Ladepunkt, nicht nur den eingestellten. Ein evcc-Ladepunkt, den DVhub nicht selbst steuert, wird nur
    über maxcurrent begrenzt (Modus bleibt); unter dem Mindeststrom geht er auf „aus“ und kehrt in seinen Modus zurück,
    sobald der Deckel den Mindeststrom wieder erlaubt; ohne Deckel bekommt er seinen Ursprungsstrom zurück. Zieht ein
    Gerät trotz Deckel deutlich mehr (z. B. von Hand wieder gestartet), sendet DVhub den Deckel erzwungen neu, höchstens
    alle 30 s. Eine Box, die beim Deckeln nichts zog (z. B. Fail-safe), gibt DVhub ganz frei statt sie per Ladebefehl
    zu starten.
  - Leitstand-Kachel „Netzanschluss“ und Protokoll-Ereignisse, z. B. „Netzanschluss: begrenzt Akku-Ladung auf 28,0 kW“.
  - Peak Shaving, §14a und Netzanschluss nutzen denselben Kern (`services/import-limit/core.js`): Sollwert-Deckel und
    „kleinste gilt“ je Gerät.
  - Grenze der Physik: Nicht steuerbare Verbraucher wie Herd oder Durchlauferhitzer kann DVhub nicht abschalten. Es
    nimmt alle steuerbaren schnell zurück und meldet, wenn nichts mehr übrig ist.
- **Netzanschluss: Akku zuerst auch ohne Victron.** Bisher galt der Akku nur bei Victron als Hebel (der Multi deckt
  über seiner AC-Eingangsgrenze selbst aus dem Akku); andere Anlagen drosselten sofort Wallbox & Co. Jetzt regelt
  DVhub „Akku zuerst“ selbst, je nachdem, was das Herstellerprofil schreiben kann — nicht nach dem Herstellernamen,
  eigene Profile zählen genauso:
  - **Netz-Sollwert** (z. B. Universal MQTT-Bridge, Universal HA/Loxone): dieselbe Sollwert-Decke wie bei Victron —
    auch „Akku halten“ von EOS wird auf Grenze − Abstand gedeckelt, der Speicher deckt den Rest aus dem Akku.
  - **Entladegrenze**: Hält sie den Akku fest (z. B. 0 = „Entladung sperren“) oder deckelt sie ihn zu tief, hebt DVhub
    sie um den Überschuss + 200 W Regelabstand an, höchstens bis zur Entladeleistung des Akkus bzw. der
    Wechselrichter-Nennleistung, nur mit frischem Ladestand über der Untergrenze (Sicherheit bzw. Mindest-Ladestand
    im Wechselrichter). Je Phase gerechnet, wenn der Zähler Phasenwerte liefert.
  - Der Akku bekommt 10 s, um zu folgen; erst dann (oder wenn er leer bzw. an seiner Leistungsgrenze ist) drosselt
    DVhub die Lasten wie bisher — und nur um den Rest, den der Akku nicht schafft.
  - Zurück in Stufen: Reicht weniger, sinkt die Entladegrenze nach 30 s mit Rückschalt-Abstand; liegt der Bezug auch
    ohne Hilfe mit Abstand unter dem Ziel, schreibt DVhub nach 30 s (frühestens 60 s nach dem letzten Anheben) die
    Entladegrenze davor zurück. Setzt eine andere Quelle (Handeingabe, MQTT) währenddessen eine kleinere
    Entladegrenze, hält DVhub die Hilfe und schreibt danach diesen jüngsten Wunsch zurück; eine größere gilt sofort.
  - Zähler gestört: die Hilfe bleibt stehen (kein Anheben, kein Zurücknehmen), außer der Akku ist leer. Ein Merker
    (`grid_connection_assist.json`) sorgt dafür, dass nach einem Neustart die Entladegrenze davor zurückkommt.
  - Not-Halt: DVhub nimmt die eigene Anhebung einmal zurück und greift danach nicht mehr ein. Victron unverändert.
  - Profile ohne Netz-Sollwert und ohne Entladegrenze (Fronius GEN24, Deye LV) zeigen „Akku nicht steuerbar — DVhub
    drosselt direkt die Lasten“; dort regelt der Wechselrichter seinen Eigenverbrauch selbst.
  - Leitstand-Kachel „Netzanschluss“: neue Zeilen „Akku“ (Hebel) und „Akku-Hilfe“ (was der Akku gerade zusätzlich
    abgibt, mit Entladegrenze vorher/jetzt); Zustand „Akku hilft“, solange nur der Akku eingreift.
  - **Mehrere Quellen, auch §14a:** Derselbe Regelkreis nimmt Anforderungen anderer Dienste an (`ctx.batteryAssist`).
    §14a fragt je Takt `request({ source: 'p14a', coverW, untilMs })` an: `coverW` ist die gesamte Abgabe des Akkus,
    `untilMs` der Ablauf der Vorgabe, `coverW: 0` gibt frei (auch im Not-Halt); Antwort `{ ok, acceptedW }`, zugesagt
    höchstens die Entladeleistung. Daneben `request({ source, maxImportW })`, `release(source)` und `status(source)`
    (gemessene Entladung in W) — gedacht auch für das EOS-Schwellen-Peak-Shaving (`eos-threshold`). Das strengste Ziel
    gewinnt, mit oder ohne eingetragene Netzanschluss-Grenze; bei Victron wirkt es als Decke des positiven
    Netz-Sollwerts. Die Hilfe wird aus Messwerten gerechnet (Bezug + Entladung − Ladung), nie aus dem angefragten
    Sollwert. Im Not-Halt und bei Profilen ohne steuerbaren Akku wird eine Anforderung abgelehnt; ohne `untilMs`
    verfällt sie nach 2 min ohne Erneuerung. Die Leitstand-Kachel „Netzanschluss“ erscheint auch ohne Grenze, solange
    §14a Akku-Hilfe anfordert („keine eingetragen“, „Akku hilft … · für §14a“).
- **EOS plant mit der Bezugsgrenze.** Kennt das EOS den Schlüssel `max_grid_import_power_w` am Wechselrichter (unser
  EOS), bekommt es Grenze − Abstand und kürzt selbst. Ist die Grenze in DVhub entfernt, schickt DVhub 1 GW statt null,
  weil ein null per PUT den Wert in EOS nicht zurücksetzt. Vanilla v0.4.0rc3 kennt den Schlüssel nicht. Dort plant EOS
  als Behelf höchstens Grenze − Abstand − Grundlast − E-Auto (falls EOS es plant) als Ladeleistung aus dem Netz, über
  `max_ac_charge_power_w`. Die Entladegrenze und das PV-Laden bleiben dabei unberührt.
- **Zweite Victron-Anlage: Einspeisen aus Akku 2, wenn Akku 1 leer ist (Beta).** Neuer Schalter unter der zweiten
  Victron-Anlage (ab Werk aus). Steht der Akku der Hauptanlage am harten Boden, sperrt DVhub sein Entladen (ESS „max.
  Entladeleistung“ 0, alter Wert wird gesichert und übersteht einen Neustart) und lässt die geplante Einspeisung aus
  Akku 2 laufen, statt sie ganz zu streichen. Der alte Wert kommt zurück, sobald Akku 1 drei Punkte über dem Boden
  liegt; fällt Akku 2 aus, bleibt Akku 1 gesperrt und das Haus bezieht aus dem Netz. Gilt für geplante Einspeisung ab
  1 kW (Zeitplan, EOS, Handvorgabe; keine dauerhafte Handvorgabe unter ihrer Mindest-Ladung), nicht für den
  DC-PV-Export. Steht die max. Entladeleistung an der GX schon auf 0, bleibt alles wie bisher. Dafür liest das
  Victron-Profil Register 2704 jetzt mit (Hashes neu); über Modbus prüft DVhub Sperre und Werkseinstellung „unbegrenzt“
  (2704 zeigt beide als 0) zusätzlich mit Register 2720 — ohne 2720 (Venus vor 3.50) bleibt der Schalter wirkungslos.
  Gesichert wird nur ein Messwert von nach dem letzten Schreiben der Entladegrenze. Zusammenspiel: im Not-Halt nimmt DVhub die Sperre einmal zurück, sobald der Ladestand über dem
  harten Boden liegt, und schreibt danach nichts mehr; braucht der Netzanschluss den Akku (Lasten gekürzt, §14a fordert
  Akku-Hilfe an), sperrt DVhub nicht bzw. gibt Akku 1 schon über dem harten Boden wieder frei; nicht, solange Peak
  Shaving eine Sperre aufgehoben hat; nur bei Victron.

### Geändert

- **1.0.11: Holt-Winters-Fortschreibung für den EOS-Schwanz entfällt.** Der Preisschwanz kommt nur noch aus der
  Residuallast-Prognose (siehe Neu). **Folge für andere Preiszonen als DE-LU und für die Preisquelle „Öffentlich
  (Energy-Charts)“:** Diese Anlagen hatten bis 1.0.10 einen geschätzten Schwanz. Andere Zonen haben jetzt keinen.
  EOS plant dort nur so weit, wie Börsenpreise feststehen, wie vor dem 01.11.2026. Bei „Öffentlich“ ist die
  Preisprognose ab Werk aus und lässt sich einschalten. Die Hilfe zu Preiszone, Preisquelle und Preisprognose sagt
  das.

- **1.0.11: Holt-Winters ist ganz entfallen, auch für das E-Auto** (Christin 12.11.2026). Die Wertgrundlage für
  „Max-Ladestand wenn günstig“ nimmt jetzt die festen Börsenpreise und dahinter die Preisprognose, so weit sie reicht
  (meist ~5 Tage), unabhängig vom eingestellten EOS-Schwanz. Bis 1.0.10 schrieb DVhub die Preise dafür per Holt-Winters
  bis 9,5 Tage voraus fort.
  - Das Bewertungsfenster (bis 7 Tage über die Abfahrt) endet am Ende der Preise.
  - Reicht es nicht einen Tag über die Abfahrt hinaus, gibt es keine Wertstufen. EOS lädt dann nur bis zum Mindestziel,
    der Max-Ladestand bleibt die Obergrenze. Das betrifft ohne Prognose (andere Preiszone, Prognose aus, Ausfall über
    48 h) vor allem Abfahrten nach Mitternacht.
  - `price-estimate.js` und das Laden der Preis-Historie dafür (29 Tage aus der Datenbank, stündlich) sind entfernt.
    Konfigurationsfelder gab es dafür nicht.

- **EOS: DVhub-EOS statt Vanilla v0.4.0rc3** (T-0415, Christin 11.11.2026). DVhub liefert nativ und im Docker-Image das
  DVhub-EOS aus: Akkudoktor-EOS `main` plus die offenen PRs, die DVhub braucht (Netzbezugsgrenze und
  Schwellen-Peak-Shaving #1531, E-Auto-Ladestart und Wertstufen #1532, bitgleiche Pläne #1518, optionaler Rust-Kern
  #1520), je Release im Fork `chloepriceless/EOS` neu gebaut, bis alles upstream ist. Pin
  `dvhub-eos-0.3.0.dev2611110839161148-dvhub.2` (`eos-version.env`), Image
  `bikinibottomcapital/dvhub-eos:0.3.0.dev2611110839161148-dvhub.2` (`EOS_IMAGE_TAG` in `docker/.env.example`;
  Git-Tag ohne Präfix, weil Docker-Tags kein `+` kennen). **Immer mit aktivem Rust-Kern** (Christin 11.11.2026):
  `akkudoktoreos-native` 0.2.0 rechnet die GENETIC-Optimierung bitgleich zu Python, aber rund 25-mal schneller (echte Prod-Tage, 1 Worker: 0,4–0,6 s statt 11–16 s), und ist
  für genau diesen Stand zertifiziert. Die Wheels liegen als Release-Assets am Fork-Tag; `eos-version.env` pinnt
  Dateiname und sha256 je Architektur (x86_64, aarch64, armv7l). Nativ holt `eos-provision.sh` das zur Box passende
  Wheel (Auswahl über die Plattform-Tags des EOS-venv, also auch Raspberry Pi OS 32 Bit mit 64-Bit-Kernel richtig),
  prüft die Prüfsumme, setzt `EOS_OPTIMIZATION__GENETIC__BACKEND=native` in `eos.service` und lässt
  `scripts/eos-native-smoke.py` einen kurzen Lauf rechnen; gilt nur „GENETIC native run“ ohne Rückfall. Scheitert
  das, läuft EOS zwar (in Python), aber die Installation endet mit Fehler, der Marker `.eos-native` sagt `failed`, und
  `post-update.sh` zieht beim nächsten Start nur den Kern nach (ohne git/venv). Plattformen ohne Wheel (z. B. armv6l:
  Raspberry Pi 1/Zero) rechnen ausdrücklich in Python, mit Warnung. Docker: die CI baut `dvhub-eos` mit
  `docker/eos-native` (Wheel aus denselben Pins, Backend `native`, nativer Probelauf als Bau-Stufe — für amd64 und
  arm64, sonst roter Job); `dvhub-eos-slim` setzt das Backend neu und prüft ebenfalls nativ. Notfall:
  `EOS_OPTIMIZATION__GENETIC__BACKEND=python` in `/etc/dvhub/eos.env` bzw. der Container-Umgebung. **Update von 1.0.9:** nativ zieht `post-update.sh` den neuen
  Stand (anderes Repo, anderer Tag) entkoppelt nach, sichert vorher die EOS-Daten und baut das venv neu; im Docker
  gleicht der Installer `EOS_REPO`, `EOS_TAG` und neu `EOS_IMAGE_TAG` mit der Vorgabe ab (eigene Stände weiter mit
  `DVHUB_PIN_VERSIONS=1`) und behält dabei die Rechte 600 der `.env`. Die Versionsnummer von `main` (`0.3.0.dev…`) ist
  der Zahl nach kleiner als `0.4.0rc3` — DVhub vergleicht EOS-Stände deshalb nur auf Gleichheit und erkennt EOS an
  seiner Konfiguration. Die CI baut das Image für amd64 und arm64 aus dem Fork-Tag; das schlanke `dvhub-eos-slim`
  trägt denselben Docker-Tag und prüft den neuen Namen des Healthcheck-Moduls (`containerhealthcheck`).
- **EOS-Fernbetrieb (DVhub-Rechendienst) entfällt** (Christin 11.11.2026): Mit dem Rust-Kern rechnet DVhub-EOS auch
  auf schwacher Hardware schnell genug lokal. „Wo rechnet EOS?“ und die Rechendienst-Felder sind aus den
  Einstellungen verschwunden; eine gespeicherte Betriebsart `remote` wird beim Laden zu `local` (EOS unter
  `optimizer.eosProxy.url`), mit Hinweis im Protokoll (`[config]`) und in der Warnungszahl der Einstellungen —
  übernommen wird sie mit dem nächsten Speichern; Adresse und Token des Dienstes bleiben stehen. Der Code
  (`services/optimizer/eos-remote.js`) ruht statt gelöscht zu werden: `eosRemoteActive()` ist immer `false`,
  `resolveEosProxy()` kennt nur noch `local`.
- **Not-Halt „als ob DVhub aus ist“** (Christin 06./07./10.11.2026). Der Not-Halt nimmt jede eigene Vorgabe von
  DVhub genau einmal zurück — nur, wo DVhub gerade selbst vorgibt; im Zweifel sendet er nichts — und schreibt danach
  nichts mehr an die Anlage, ohne Wiederholung. Messwerte, Protokoll und Status laufen weiter. Neu ausgesetzt sind
  auch die **§51-Abregelung bei negativen Preisen, die Abregelung durch den Direktvermarkter (inkl. Teilvorgabe auf
  2706), die Einspeisegrenze der Steuerbox, die feste Einspeisegrenze als Regelschleife und die Sicherheits-Nullung
  am SoC-Boden**: Eine von DVhub gesetzte PV-Sperre wird einmal aufgehoben, danach ist der Betreiber selbst
  verantwortlich. Der Leitstand nennt im Not-Halt-Banner, was ausgesetzt ist. Jede dieser Klassen lässt sich in
  `services/emergency-stop/policy.js` einzeln wieder einschalten.
  - **Netz-Sollwert bleibt unverändert** (Christin 10.11.2026: „Netz-Sollwert – das was in Victron drinsteht – nichts
    ändern.“). Der Eintritt schreibt den Netz-Sollwert nicht mehr — bisher einmal 0 W auf Victron 2716 (bzw. 2700),
    die MQTT-Brücke und jedes andere Profil mit schreibbarem Netz-Sollwert. Es bleibt, was im Gerät steht, wie bei
    ausgeschaltetem DVhub: der flüchtige Victron-2716 wird nicht nachgeführt und läuft nach der Venus-Frist ab, ein
    persistenter 2700 behält den zuletzt geschriebenen Wert. Auch die frühere Quelle `emergency_stop` kommt im
    Not-Halt nicht mehr durch das Tor. Leitstand-Knopf, Rückfrage und Meldung versprechen keinen „Sollwert 0“ mehr;
    `POST /api/control/stop` meldet `neutralize: { skipped: true, reason: "setpoint_unchanged" }`. Beim Fortsetzen
    schreibt DVhub den geplanten Sollwert im nächsten Takt neu, auch wenn er sich nicht geändert hat (im Gerät kann
    inzwischen etwas anderes stehen); alte Schreibfehler der zweiten GX lassen sie im Not-Halt nicht mehr flattern.
  - **§14a im Not-Halt ausgesetzt:** Die von DVhub gesetzten EEBUS-Grenzen gehen einmal auf „frei“, danach kein
    Herzschlag, kein Auffrischen, kein Wiederanlauf-„frei“ und keine Verdichter-Planung mehr. Die Geräte gehen nach
    ihrer Frist in ihren eigenen Failsafe, genau wie bei ausgeschaltetem DVhub. Die Vorgabe des Netzbetreibers wird
    weiter angezeigt und protokolliert; Leitstand und §14a-Ansicht zeigen „§14a im Not-Halt ausgesetzt“. Beim
    Aufheben nimmt DVhub jedes verbundene Gerät wie beim Anmelden wieder auf. Neuer Befehl `device_heartbeat` für
    dvhub-eebus (Go und C); ein Hilfsprozess ohne den Befehl wird neu gestartet.
  - **Zweite GX:** kein Sollwert-Write, auch keine 0 W, nur Lesen (vorher alle 5 s 0 W); auch das Abschalten der
    zweiten Anlage im Not-Halt schreibt nichts. Ohne Nachführen läuft ihr 2716 wie bei ausgeschaltetem DVhub ab
    (laut Code-Kommentar nach etwa 10 s Passthru). Die Einspeisung aus Akku 2 schreibt die gesicherte
    Entladegrenze nur beim Eintritt zurück, wenn der SoC-Boden es dann zulässt; sonst erst nach dem Not-Halt.
  - **Still im Not-Halt:** die Lebenszeichen von Salia, Nexblue, Schneider und openWB (die Box geht in ihren eigenen
    Failsafe), das Nachprüfen der Einspeisegrenze 2706, Wallbox-Modus und Relais über Familie oder MQTT (Antwort
    409 `emergency_stop_active`) sowie die 0 W an einen Heizstab, der im Not-Halt aus der Konfiguration entfernt wird.
    Peak Shaving, Netzanschluss und die Einspeisung aus Akku 2 haben je höchstens eine Rücknahme pro Not-Halt.
  - **Kaputte `control_state.json` → Start im Not-Halt.** Ist die Datei da, aber unlesbar, startet DVhub im Not-Halt.
    Der Leitstand und das Protokoll warnen deutlich, bis der Betreiber den Not-Halt bewusst aufhebt; die kaputte Datei
    bleibt als `.broken-<Zeit>` liegen. Vorher startete DVhub dann normal. Fehlt die Datei (Erstinstallation), startet
    DVhub wie bisher normal.

- **§14a: Aufteilung nach Bedarf statt nach Nennleistung.** Während einer Dimmung bekam jedes Gerät bisher Leistung
  bis zu seiner Nennleistung (Vorrang) bzw. nach Nennleistung (anteilig). Eine Wärmepumpe mit 5,5 kW Nennleistung, die
  1,5 kW zog, hielt so 5,5 kW fest, während der Wallbox Leistung fehlte. Jetzt bekommt jedes Gerät zuerst seinen
  aktuellen Bedarf (Messwert plus Reserve zum Hochfahren: max(500 W, 10 %), auf 100 W aufgerundet; Wallbox mindestens
  die Ladestufe 6 A, ohne Auto nichts; stehende Wärmepumpe/Klima eine Anlaufreserve von max(1 kW, 30 %); Speicher der
  Netzbezug, den der Plan gerade will), der Rest geht zuerst an Geräte, die
  an ihrer Grenze laufen, dann nach der eingestellten Reihenfolge bis zur Nennleistung — es verfällt nichts. Steigt
  der Bedarf, gibt es den Anteil im nächsten Takt (5 s) zurück; sinkender Bedarf zählt erst nach 60 s. Geräte ohne
  Messwert bekommen wie bisher ihre volle Leistung. Neue Einstellung „Zuerst nach aktuellem Bedarf verteilen“
  (System → §14a, ab Werk an, auch für bestehende Konfigurationen); Vorrang-Reihenfolgen und „anteilig“ bleiben
  wählbar. Integrationen → §14a zeigt je Gerät Bedarf und Messwert. Anlass: Praxistest im pv magazine (09.11.2026);
  die BNetzA (BK6-22-300, Ziffer 4.5.2) lässt die Aufteilung ausdrücklich dem Betreiber.
- **Hinweis zum VRM-Feld** (Issue #32): Bei mehreren Anlagen im VRM-Konto ist die Site-ID der sichere Weg; mit der
  Portal-ID sucht DVhub die passende Anlage selbst (Integrationen → VRM-Cloud und Einstellungen → Historie-Import).
- **Kopierter Lizenzzustand bindet nicht mehr von selbst.** Startet eine Box mit dem Lizenzzustand einer anderen Box
  (z. B. ein Test-Aufbau mit kopierter `license_state.json`), nimmt sie der anderen Box die Lizenz nicht mehr
  automatisch weg. Sie zeigt „Lizenz von anderer Box übernommen – an diese Box binden?“; gebunden wird erst über
  „An diese Box binden“ oder einen hier neu eingegebenen Schlüssel. Erkannt wird das am Machine-File einer anderen
  Box und, ab diesem Stand, an der Herkunft, die DVhub im Lizenzzustand vermerkt. Normale Boxen merken davon nichts:
  ihr Zustand gilt beim ersten Start weiter als eigener, ein neu eingegebener Schlüssel bindet wie bisher sofort.
- **Ortsnetz-Auslastung nutzt die zentralen Netzwerte (GH #33).** Die eigene Modbus-Leseverbindung (fest Unit 100)
  ist entfernt; gesendet wird, was der Poller liest, und nur, wenn die Werte höchstens 2 min alt sind. Damit läuft
  die Teilnahme auch auf Anlagen mit dem Netzzähler an einer anderen Unit (bisher „modbus exception 10“), über
  Victron MQTT und mit dem SPiNE EnergyLink. Ohne Spannungswerte meldet die Karte „Keine Spannungswerte“, bei alten
  Werten „veraltet“. Die Gültigkeitsregeln (150–300 V, 45–55 Hz) bleiben.
- **Datenspende: Schlüssel aus dem Datenportal als empfohlener Weg (GH #31).** Erste Option der Einrichtung: im
  COMSYS-Datenportal Haushalt und Schlüssel (Typ „Victron Energy“) anlegen, in DVhub nur den Schlüssel eintragen.
  DVhub prüft ihn mit `GET /clients` und meldet danach nur noch die Zähler an — kein Konto, kein Haushalt. Mit Link
  und Schritt-für-Schritt-Hilfe; das Schlüsselformat ist nicht mehr auf `A–Z a–z 0–9 _ -` beschränkt (geprüft wird
  beim Projekt).
- **Datenspende: Hilfetexte.** E-Mail ist freiwillig, je E-Mail gibt es nur ein Konto (verständliche Meldung bei
  `taken_email`); mehrere Anlagen gehören in EIN Konto („Vorhandenes Konto verwenden“ legt je Anlage einen Haushalt
  an); scheitert die Einrichtung nach dem Haushalt, weist DVhub auf den möglicherweise leeren Haushalt hin, der sich
  im Datenportal löschen lässt.
- **EOS-Standard 200 statt 400 Generationen.** Ohne eigenen Wert rechnete EOS bisher mit 400 Generationen; gemessen
  bringt das gegenüber 200 praktisch nichts, kostet aber die doppelte Rechenzeit. Wer ausdrücklich einen Wert
  eingetragen hat, behält ihn.
- **Historie: eigene Messwerte zuerst, der VRM-Import füllt nur auf.** Liegen für eine Viertelstunde eigene,
  lokal gemessene Werte und ein VRM-Import vor, gilt jetzt je Reihe der eigene Wert. Den VRM-Import nimmt DVhub
  nur, wenn eigene Werte fehlen oder die Viertelstunde nicht vollständig abdecken (z. B. Neustart von DVhub
  mitten in der Viertelstunde). Beide Quellen werden nie gemittelt oder gemischt. Bis 1.0.9 hatte der VRM-Import
  immer Vorrang, und der Rohdaten-Ausweichpfad konnte beide Werte mitteln. Gilt für Historie, Historie-Diagramme
  und den Bestandsnachversand der Datenspende.
  - *Vollständig* heißt: die gespeicherten Live-Proben decken die Viertelstunde bis auf höchstens 15 s
    (bzw. anderthalb Probenabstände) ab. Proben aus einer fehlgeschlagenen oder veralteten Abfrage (alte Werte,
    eingefrorene Live-Werte) zählen nicht, und eine Pause von über 90 s zwischen zwei Proben macht die Viertelstunde
    unvollständig. DVhub merkt sich die Abdeckung dafür ab 1.0.10 je Viertelstunde und Reihe.
  - Der Probenabstand wird in ganzen Sekunden gespeichert; den Rundungsrest nimmt DVhub in die nächste Probe mit,
    sodass die Summe der echten Zeit folgt. Ohne das galt bei Abfragezyklen ab etwa 5 s (z. B. 5,3 s → 5 s) keine
    Viertelstunde je als vollständig, und die Energie lag dort einige Prozent zu niedrig (bzw. bei 5,6 s → 6 s zu
    hoch, was Lücken verdecken konnte). Fable-Prüfung R3, P2-1.
  - **Bereits gespeicherte Viertelstunden ändern sich nicht:** Für Viertelstunden von vor dem Update ist die
    Abdeckung unbekannt, dort bleibt es bei VRM vor eigenen Werten. Die neue Regel gilt für alle Viertelstunden ab
    dem Update. Die Jahres-/Gesamtansicht rechnet einmal neu (gleiches Ergebnis für die alten Daten).
- **Einfrier-Wächter und Schreib-Verifikation sind keine Beta-Funktionen mehr.** Beide stehen jetzt auch im
  Kanal Stabil in den Einstellungen (bei den selten gebrauchten Feineinstellungen) und wirken dort, wenn sie
  eingeschaltet sind. Ab Werk sind beide aus; wer sie schon eingeschaltet hatte, behält die Einstellung — bisher
  wirkte sie nur im Kanal Bleeding Edge, jetzt in jedem Kanal.
  - Solange der Einfrier-Wächter aus ist, erkennt DVhub eingefrorene Live-Werte trotzdem und bucht dann nichts vom
    Netzstrom im Akku ab (nur ein Protokolleintrag, kein Alarm, kein Eingriff in die Regelung). In 1.0.9 war das so
    gedacht, lief mit der Standardeinstellung aber nie. Ist der Wächter an, meldet nur er — kein zweiter Hinweis.
- **E-Auto-Wochenplan ohne Beta-Kennzeichen.** Die Übersicht zu 1.0.9 führte ihn als Beta, gesperrt war er nie.
- **Not-Halt hört mit allen DVhub-Steuerungen auf (Christin 06.11.2026).** Beim Aktivieren bekommen Wallbox und
  Heizstab EINMAL „aus“ bzw. 0 W — aber nur, wo DVhub den aktuellen Zustand selbst gesetzt hat (eigener Ladebefehl
  und evcc noch im DVhub-Modus, eigene Heizstab-Vorgabe über 0). Eine von Hand gestartete Ladung oder ein von selbst
  laufender Heizstab bleibt unberührt. Danach schreibt DVhub nichts mehr an Wallbox, Heizstab oder Geräte, auch
  „Laden stoppen“ hält nicht mehr gegen eine Handladung. Der Netzanschluss-Wächter greift im Not-Halt nicht ein.
  Fehlschläge werden geloggt und nicht wiederholt. Nach dem Aufheben übernimmt die normale Steuerung. Verschiebbare
  Geräte (Geschirrspüler) bleiben unberührt.
- **„Sofort laden“-Ende bei Not-Halt oder Leistungsgrenze.** Endet „Sofort laden“ (evcc, EOS-Weitergabe aus), kehrt
  evcc sofort in den Modus von vorher zurück; den Strom begrenzt danach der Wächter über maxcurrent (kein Warten auf
  Luft für die volle Leistung). Nur im Not-Halt oder unter einem Deckel unter dem Mindeststrom bleibt evcc aus bzw.
  unverändert; zurückgestellt wird nach dem Aufheben bzw. sobald der Deckel den Mindeststrom erlaubt — aber nur, wenn
  evcc frisch abgefragt noch auf DVhubs „aus“ steht (sonst hat man selbst umgestellt). Der E-Auto-Status zeigt, was
  aussteht. Ist eine Grenze aktiv, heißt ein Stopp immer „aus“. Scheitert der harte Stopp beim Ende, bleibt die Wallbox als
  „Laden stoppen“ aus, bis man ihn beendet oder absteckt. Die Wallbox-Brücke führt je Gerät genau einen Datensatz
  (Geräte-Identität, letzter Befehl, quittiert ja/nein, Grenz-Vorgabe, ausstehende Rückkehr) in `ev_owned.json`.
- **Not-Halt und direkt angebundene Wallboxen:** DVhub stoppt eine direkte Box nur, wenn sie frisch gelesen noch in
  DVhubs Zustand steht (go-e/Wattpilot, OpenEVSE, Victron-EVCS, openWB). Boxen, deren Zustand sich nicht lesen lässt,
  bekommen im Not-Halt keinen Befehl („im Zweifel nicht senden“). Ist inzwischen ein anderes Gerät eingetragen
  (Adresse, Connector), fasst DVhub es nicht an.
- **Netzanschluss-Grenze aus dem Victron-GX.** Mit dem Victron-Profil liest DVhub zusätzlich die Begrenzung des
  AC-Bezugs aus dem GX (Unit 100, Reg. 2714 /Settings/CGwacs/AcInputLimit, A je Phase; MQTT
  settings/0/Settings/CGwacs/AcInputLimit), nur lesend und alle 60 s. Ein Wert über 0 gilt als Grenze je Phase und
  als Gesamtgrenze (A × Summe der gemessenen Phasenspannungen, frisch; sonst 230 V je Phase). Steht in DVhub
  zusätzlich ein Wert, gilt der strengere. Stammt die Grenze aus Victron, regelt DVhub ohne Sicherheitsabstand genau
  auf sie (der GX hat schon einen Puffer); gewinnt die DVhub-Einstellung, bleibt deren Abstand. Je Phase gilt der
  Strom: Grenze = A × Spannung dieser Phase. -1/0 oder nicht lesbar → nur die DVhub-Werte (nicht lesbar: Log und
  Hinweis, kein Fail-safe). Die Leitstand-Kachel zeigt, woher die geltende Grenze kommt, und „kein Abstand
  (Victron-Grenze)“; EOS bekommt den wirksamen Wert. Andere Hersteller-Profile unverändert.
- **§14a im Not-Halt:** Die Vorgabe des Netzbetreibers (EEBUS-LPC, Steuerbox) gilt auch im Not-Halt weiter — sie ist
  keine DVhub-Steuerung, sondern eine gesetzliche Vorgabe.
- **Lizenz-Link zeigt auf dvhub.de.** „Noch keine Lizenz? Jetzt bestellen.“ in den Einstellungen führt jetzt auf
  https://dvhub.de/#preise statt auf den abgeschalteten Test-Shop shop.dvhub.de. Das README nennt dieselbe Adresse und
  führt die Wallbox-Steuerung (Ladeplan nach EOS, „Sofort laden“) als Pro-Funktion, wie sie im Code schon gesperrt ist.
- **README und Bilder erneuert.** Oben Free & Pro mit Preisen und Links auf dvhub.de, Funktionen mit Free/Pro, neue
  Bilder (hell und dunkel, synthetische Daten), neues Logo; das alte Logo ist entfernt.

### Behoben

- **Grenze an direkt angebundenen Wallboxen nur als Obergrenze, nicht als Ladebefehl.** Begrenzt §14a oder der
  Netzanschluss-Wächter eine Wallbox, die DVhub gerade nicht selbst steuert, setzte DVhub bisher einen Ladebefehl
  (go-e/Wattpilot `frc=2`, OpenEVSE-Auftrag „aktiv“): eine von Hand gestoppte Box lud los, und der nächste
  Grenz-Schritt startete sie wieder. Jetzt setzt DVhub bei go-e und Wattpilot nur den Strom (`amp`), bei OpenEVSE
  einen eigenen Auftrag nur mit `max_current` — ob geladen wird, entscheidet weiter die Box. Ist die Grenze weg,
  stellt DVhub den Strom von vorher wieder her (übersteht einen Neustart); der Not-Halt nimmt die eigene Obergrenze
  einmal zurück, wenn sie frisch gelesen noch steht. Unter dem Mindeststrom stoppt DVhub wie bisher. Boxen ohne reine
  Strom-Obergrenze (u. a. Victron-EVCS, KEBA, OCPP) bekommen die Grenze weiter als Ladebefehl (Log
  `paragraph14a_wallbox_capped`, `mode: charge`). (Fable R1 P2-5)
- **E-Auto-Wochenplan: einzelnen Tag am Handy leeren.** Am iPhone öffnet ein Tipp ins Zeitfeld sofort den
  Zeit-Picker, und Safari schreibt dabei schon die aktuelle Uhrzeit ins leere Feld. „Zurücksetzen“ im Picker leert
  nur dieses eine Feld: Der Picker bleibt offen und zeigt weiter eine Zeit, und Safari zeigt auch im geleerten Feld
  eine Schein-Uhrzeit an. Ankunft, Mind. % und Fahrt % bleiben stehen, und eine Ankunft ohne Abfahrt lässt sich nicht
  speichern. Ein Tag ließ sich so nicht leeren. Jetzt hat jede Tageszeile einen Knopf „✕ Leeren“ (auf Touch und in
  schmalen Spalten mindestens 44 px), der Ankunft, Abfahrt, Mindest-Ladestand und Fahrt auf „nicht gesetzt“ stellt,
  ohne dass man ein Feld antippt. Danach steht in der Zeile „kein Termin“, und leere Zeitfelder zeigen keine
  Schein-Uhrzeit mehr. Dasselbe gibt es fürs Einmal-Ziel und für „Nur nächste Ankunft“, auf der Leitstand-Kachel, im
  Family-Panel und auf der Integrationsseite. Gespeichert wird der Tag als nicht gesetzt (leere Zeit, `null` %), nicht
  als 00:00 oder 0 %, und er erzeugt keine Abfahrt. Der Knopf für alle Tage heißt jetzt „Alle Tage leeren“. In
  schmalen Spalten, etwa auf der Leitstand-Kachel am Desktop, ist die Zeile jetzt zweizeilig (Container-Abfrage).
  Tests: `dvhub/test/ev-tag-leeren.test.js` sowie Playwright `tests/visual-parity/ev-wochenplan-leeren-{iphone,desktop}.spec.mjs`
  (WebKit mit iPhone 15 und Chromium).
- **Geheimnis-Prüfung vor dem Push findet wieder private Schlüssel.** In `scripts/check-secrets.sh` ging das Muster
  `-----BEGIN … PRIVATE KEY-----` ohne `-e` an `git grep` und wurde als Option gelesen; der Fehler wurde verschluckt,
  die Prüfung meldete nie etwas. Jetzt mit `-e`, und ein scheiterndes `git grep` sperrt, statt als „sauber“ zu gelten.
  Probe im Wegwerf-Repo (`test/check-secrets.test.js`). Paritätsvergleich mit dem Rust-Neubau.
- **Kaputte config.json wird nicht mehr still überschrieben.** War die config.json kein gültiges JSON (oder kein
  Objekt), lief DVhub mit Vorgaben, und das nächste Speichern – Einstellungen, Setup-Assistent oder eine Automatik –
  ersetzte die Datei; die echte Konfiguration war weg, sobald die Sicherung aus der Aufbewahrung fiel. Jetzt sichert
  DVhub den kaputten Stand als `config.json.broken-<Zeit>` (je Inhalt einmal, Modus 0600, wird nie gelöscht).
  Gespeichert wird darüber nur nach ausdrücklicher Bestätigung: Einstellungen, Setup-Seite und Einrichtungsassistent
  zeigen eine deutliche Warnung mit dem Namen der Sicherung und fragen vor dem Ersetzen nach (HTTP 409
  `config_broken`, Bestätigung `confirmOverwriteBrokenConfig`). Automatische Speichervorgänge schreiben in dieser Lage
  nicht. Paritätsvergleich mit dem Rust-Neubau.
- **Falscher Typ für `schedule` bringt DVhub nicht mehr zum Absturz.** `"schedule": 5` (oder ein Text, `true`, eine
  Liste) ließ das Laden der Config mit „Cannot create property 'rules'“ werfen – DVhub startete nicht. Jetzt gibt es
  eine Warnung (`schedule: must be an object …`), und es gelten die Vorgaben für diesen Abschnitt. Die
  Config-Migrationen werfen auch bei einer Wurzel `null` nicht mehr. Paritätsvergleich mit dem Rust-Neubau.
- **Alte Preis-Adresse `api.dvhub.de` wird ohne Fehlwarnung umgestellt.** Die Umstellung auf `https://dvhub.online`
  griff nie, weil die Feldprüfung den alten Wert vorher als „invalid option“ verwarf (Ergebnis gleich, aber mit
  Warnung bei jedem Laden). Paritätsvergleich mit dem Rust-Neubau.
- **Modbus: eine Zeitüberschreitung lässt nicht mehr den Rest des Poll-Takts scheitern.** Nach einer
  Zeitüberschreitung baute DVhub die Verbindung neu auf, aber das Schließen des alten Sockets brach danach die neue
  Verbindung ab: alle weiteren Anfragen des Takts scheiterten mit „connection closed“. Jetzt gilt jedes
  Socket-Ereignis nur für seinen eigenen Socket; nur die betroffene Anfrage scheitert. Paritätsvergleich mit dem
  Rust-Neubau (A4).
- **Not-Halt: schon eingereihte Modbus-Writes gehen nicht mehr raus.** Ein Sollwert, der vor dem Not-Halt in der
  Warteschlange einer Modbus-Verbindung stand, wurde danach noch gesendet. Jetzt setzt der Not-Halt beim Eintritt eine
  Schreib-Sperre: alles, was vorher eingereiht war, wird unmittelbar vor dem Senden verworfen; die eine Rücknahme
  danach geht raus. Gilt für alle Modbus-Verbindungen (Haupt-GX, zweite GX, Register-Scan, Heizstab).
  Paritätsvergleich mit dem Rust-Neubau (A7).
- **Modbus: Lese-Anfragen können nicht mehr schreiben, übergroße Rahmen und volle Warteschlangen sind Fehler.** Eine
  Lese-Anfrage mit Schreib-Funktionscode (z. B. FC 6 aus einem Messpunkt oder dem Register-Scan) wäre ein gültiger
  Write gewesen – die Menge als Wert. Jetzt nimmt die Lese-Anfrage nur FC 1–4. Ein Rahmen mit Längenfeld über 254
  (mehr als 260 Byte) gilt sofort als ungültig, statt auf bis zu 64 KiB zu warten; die Warteschlange je Verbindung
  ist auf 256 Anfragen begrenzt. Paritätsvergleich mit dem Rust-Neubau (A6, A8).
- **Modbus: zu kurze Antworten sind ein Lesefehler statt 0 W.** Lieferte ein Gerät weniger Register als angefragt,
  wurden die fehlenden Wörter zu 0 und der Netzzähler galt als „ok“ mit 0 W – Netzanschluss-Wächter und
  §14a-Budget rechneten damit. Jetzt meldet DVhub `modbus short response (x von y Registern)`, der Wert gilt als
  ungültig und der Zähler als gestört (`meter.ok=false`). Paritätsvergleich mit dem Rust-Neubau (A5).
- **Preis-Abruf und Kuma-Push prüfen Adressen in Ziffern auch beim Verbinden.** Für `epex.priceApiUrl` und den
  Uptime-Kuma-Push löst DVhub Namen beim Verbinden auf und prüft jede Adresse. Adressen in Ziffern
  (`127.0.0.1`, `[::ffff:127.0.0.1]`, `2130706433`, `127.1`) prüfte nur das Speichern; eine von Hand geänderte Config
  verband trotzdem dorthin. Jetzt gilt beim Verbinden dieselbe Regel wie beim Speichern: nur Adressen im Internet.
  Fable-Prüfung R3, P3-1.

- **Paket-Veröffentlichung: Vorgänger bleibt im Kanal-Index, Index und Signatur gehen gemeinsam hoch.** Scheiterte in
  `scripts/release/publish-release.sh` der Abruf des bisherigen Index aus einem anderen Grund als „gibt es nicht“
  (Netz, Anmeldung), baute das Skript ohne Vorgänger — im stabilen Index hätte nur die neue Version gestanden, der
  Rückweg auf die vorige gefehlt. Jetzt bricht es ab, bevor etwas hochgeladen wird. Index und Signatur gehen unter
  Zwischennamen hoch und werden dann umbenannt (erst Signatur, dann Index); scheitert das Hochladen, bleibt der alte,
  gültige Stand stehen. Fable-Prüfung R3, P3-6.

- **§14a: Budget nur mit gültigem, frischem Zählerwert (Fable R2 P1-1).** Beim Start (Zähler noch nicht gelesen,
  `grid_total_w` = 0) oder mit eingefrorenem Zählerwert rechnete DVhub die laufende Leistung der Geräte als
  „PV-Überschuss“ — nachgestellt: 4,2 kW Vorgabe, 21,2 kW verteilt. Jetzt zählt der Überschuss nur mit gültigem Wert
  (höchstens 30 s alt), sonst gilt die Vorgabe ohne Zuschlag. Ebenso an die Steuerbox (MGCP): nur frische Werte.
- **§14a: Gerät von Hand „über DVhub (EMS)“ ist belegt (P2-1).** Es zählte für Pmin,14a und hob die Relais-Grenze,
  bekam aber keinen Anteil und war nicht belegt — die ganze Vorgabe ging an die steuerbaren Geräte, das Gerät zog
  dazu (10,5 kW Vorgabe → 16,5 kW). Jetzt ist seine Nennleistung belegt (BK6-22-300 Ziffer 4.5.2: die Vorgabe gilt
  für alle SteuVE hinter dem EMS); Hinweis in Integrationen → §14a.
- **§14a: veraltete Gerätemesswerte blähen das Budget nicht mehr auf (P2-5).** evcc-Stand nur ohne Abfragefehler
  und höchstens 60 s (bzw. drei Abfragen) alt, EEBUS-Leistung nur aus der laufenden Verbindung und höchstens 5 min
  alt; sonst unbekannt (strenger).
- **§14a: Neustart während einer Dimmung (P2-4).** Eine gespeicherte, noch gültige EEBUS-Grenze gilt gleich beim
  Start (vorher bis zu 120 s keine Grenze). Der Relais-Zustand wird gespeichert und gilt nach dem Neustart weiter,
  bis das Relais neu meldet (vorher: keine Dimmung bis zum nächsten Schalten) — eine gespeicherte Dimmung höchstens
  24 h nach der letzten Meldung, danach frei mit Warnung `paragraph14a_relay_restored_expired` (Fable R5 P3-1:
  Boxen, die nur bei einem Wechsel senden, hielten Wallbox und Wärmepumpe sonst tagelang auf 4,2 kW).
- **EEBUS: Wiederanlauf auch ohne Steuerbox (P2-3).** Hat DVhub einem Gerät je eine Vorgabe geschrieben
  (Netzanschluss-Deckel, von Hand), nimmt es das Gerät nach einem Neustart oder dem Ende des Not-Halts wieder auf
  („frei“ beendet dessen Failsafe); gespeichert in `eebus/controlled.json`. Eine noch gültige eigene Vorgabe
  (Wallbox-Stopp, Grenze von Hand) wird dabei neu geschrieben statt freigegeben.
- **Lese-Modus: EEBUS startet nicht, evcc und OCPP schalten nichts (P2-2, P2-9, P3-17).** Vorher plante die
  Lese-Instanz Verdichterläufe, quittierte Steuerbox-Vorgaben und schickte Herzschlag/Messwerte; der Familien-Knopf
  schaltete den evcc-Modus um; OCPP-Boxen bekamen beim Anmelden ihre Mess-Konfiguration. Jetzt: EEBUS-Status
  „Lese-Modus“, evcc `setMode`/`setMaxCurrent` und OCPP-Befehle (außer Abfragen) gesperrt.
- **Not-Halt: Neustart und Beenden schreiben nichts (P2-7, P2-8, P3-17).** Der Not-Halt wird geladen, bevor der
  erste Dienst startet (vorher schrieb der Einspeisebegrenzer 2706 einmal). Beim Beenden bekommt ein Heizstab 0 W
  nur, wenn DVhub ihm gerade Leistung vorgibt — nie im Not-Halt oder Lese-Modus. OCPP-Boxen bekommen im Not-Halt
  keine Mess-Konfiguration.
- **Not-Halt: Stopp und Aufheben nacheinander (P3-2), Speicherfehler sichtbar (P3-7).** Ein Aufheben während der
  laufenden Neutralisierung wartet, bis sie fertig ist (vorher gab die Stopp-Schleife danach noch Grenzen frei).
  Lässt sich `control_state.json` nicht speichern, meldet DVhub das als Systemwarnung.
- **Not-Halt: Hinweis zu EEBUS-Geräten (P2-6, so gewollt).** Der Leitstand sagt, dass EEBUS-Geräte nach kurzer Zeit
  in ihren eigenen Rückfallbetrieb gehen — wie bei ausgeschaltetem DVhub. Heizstab-Messwerte laufen im Not-Halt
  weiter (P3-8); scheitert „Herzschlag aus“, startet der EEBUS-Hilfsprozess neu (P3-11).
- **EEBUS: Failsafe-Vorgabe folgt der Geräteliste (P3-5),** keine Fehlalarme aus Rückmeldungen der vorigen Verbindung (P3-4), nicht erreichbare EEBUS-Hauptwallbox
  ist belegt statt „ohne Grenze“ (P3-3).
- **Netzanschluss: Wallbox wird nicht mehr unnötig gekürzt, wenn der Akku aus dem Netz lädt (Fable-Prüfung R1).**
  Das Einregeln des Multi um den Sollwert (bis 300 W) gilt nicht mehr als „Akku hängt“, auch über der harten Grenze
  nicht; größere Abweichungen zählen erst nach 10 s über der harten Grenze bzw. 30 s im Sicherheitsabstand. „Hängt“
  endet, sobald eine gekürzte Last nachweislich in den Akku floss (bisher: 15 min eingerastet, die Wallbox wurde
  Schritt für Schritt bis zur Pause gekürzt, während der Akku weiter aus dem Netz lud). Die Sollwert-Decke für die
  Akku-Ladung hält dafür die Einregel-Toleranz (300 W) unter der harten Grenze, wenn der Abstand kleiner ist (Victron-
  Grenze ohne Abstand) — die Lasten dürfen weiter bis zur Victron-Grenze. Ein Gerät ohne Leistungsmeldung (Wallbox aus
  oder ohne Zähler, evcc nicht erreichbar) zählt nicht mehr mit angenommenen 22 kW als Puffer: Die nächste Last wird im
  selben Takt gekürzt (bisher bis zu Minuten über der Grenze). Im Fail-safe (Zähler gestört) stoppt DVhub eine Wallbox
  ohne Leistungsmeldung nicht mehr, sondern lässt ihre Grenze stehen. Ein Heizstab, der von selbst läuft (DVhub gibt
  ihm 0 W vor), zählt nicht als steuerbar. Merker des Wächters gehen beim Zurücksetzen mit.
- **Not-Halt „als ob aus“ auch für DVhubs Wallbox-Begrenzungen (Fable-Prüfung R1).** Hat DVhub eine von Hand
  gestartete Ladung nur begrenzt (Netzanschluss, §14a), hebt der Not-Halt die eigene Begrenzung einmal auf statt die
  Ladung zu stoppen: direkte Box `release()` (openWB: voller Strom), evcc den ursprünglichen Ladestrom (maxcurrent) und
  — falls DVhub „aus“ gesetzt hat und evcc noch darauf steht — den Modus davor. Danach schreibt DVhub nichts mehr.
  Von DVhub gestartete Ladungen („Sofort laden“, EOS-Plan) stoppt der Not-Halt wie bisher.
- **Not-Halt nach Neustart: angehobene Entladegrenze geht zurück (Fable-Prüfung R1).** Startet DVhub mit
  angehobener Entladegrenze (Akku-Hilfe, Nicht-Victron) direkt im Not-Halt, ließ das Tor die eine Rücknahme nicht
  durch, weil der eigene letzte Write fehlte. Beleg ist jetzt auch der Merker der Akku-Hilfe oder eine frische
  Rücklesung.
- **Netzanschluss: Victron-Grenze fail-safe und stabil (Fable-Prüfung R1).** Ein einzelner Lesefehler von Reg. 2714
  hebt die Victron-Grenze nicht mehr auf: Der zuletzt gelesene Wert gilt bis 5 min nach der letzten erfolgreichen
  Lesung weiter, danach die DVhub-Einstellung — Deckel und Sollwert-Decke bleiben stehen (bisher: alle Deckel sofort
  weg, Ziel sprang z. B. von 27,6 auf 33,5 kW). Liegt die Victron-Grenze knapp unter der DVhub-Grenze, gilt das
  strengere Ziel aus „Victron ohne Abzug“ und „DVhub minus Abstand“ (29 kW mit 1 kW Abstand und 42 A: 28 000 W statt
  28 980 W), je Phase genauso. Die aus Ampere und gemessener Spannung gerechnete Grenze ist auf 100 W abgerundet und
  folgt der Spannung nach unten sofort, nach oben erst ab 200 W — keine neuen Sollwert-Writes und keine
  EOS-Wechselrichter-PUTs mehr bei jeder Spannungsschwankung (auch Fable R3 P2-2). Victron-Werte unter 6 A meldet
  DVhub statt sie still zu verwerfen; die Kachel sagt bei nicht lesbarer Victron-Grenze ohne DVhub-Wert „nicht lesbar“
  statt „Grenze ungültig“; der Hilfetext zur Phasengrenze nennt die gemessene Spannung.
- **EOS-Behelf (Vanilla rc3) zieht die Auto-Ladeleistung nur ab, wenn das Auto bei EOS angemeldet ist (Fable R3
  P3-3).** Bisher immer mit „E-Auto mitoptimieren“ — bei 3 × 16 A und 11-kW-Wallbox blieb dem Akku dauerhaft 0 W
  Netzladen im Plan.
- **Lese-Modus gilt auch für EEBUS-Geräte.** Mit `DVHUB_READ_ONLY=1` schrieb DVhub §14a-Anteile weiter als
  Verbrauchsgrenze an gekoppelte EEBUS-Geräte (Wärmepumpe, Wallbox). Jetzt blockiert der Lese-Modus auch diese
  Vorgaben (Eintrag `[READ-ONLY]` im Konsolen-Log).
- **§14a: Wiederanlauf der EEBUS-Geräte und deutliche Warnung bei Störung.** Nach einem Neustart von DVhub oder des
  EEBUS-Hilfsprozesses (Update, Stromausfall) schrieb DVhub einem Gerät ohne laufende Begrenzung nichts — der
  Herzschlag zum Gerät startete nicht, das Gerät fiel nach 120 s in seinen Failsafe und blieb dort bis zur nächsten
  Vorgabe (mindestens 2 h). Jetzt nimmt DVhub die Kopplung beim Anmelden jedes Geräts selbst wieder auf (laufende
  Grenze sofort neu, sonst „frei“; das beendet den Failsafe), sofern es nach § 14a steuert (Steuerbox oder Relais).
  Ist ein gesteuertes Gerät länger als 60 s nicht erreichbar, meldet das Gerät eine andere Grenze als die Vorgabe
  (DVhub schreibt sie dann erneut), zieht es 60 s deutlich mehr als erlaubt oder lehnt es die Vorgabe ab, zeigt der
  Leitstand „§14a gestört“ mit Gerät und Uhrzeit, Integrationen → §14a ebenso, dazu ein Protokolleintrag
  (`paragraph14a_device_issue`, Warnung) und eine Benachrichtigung über die eingerichteten Kanäle. Bewertet wird nur,
  was das Gerät meldet — ohne Rückmeldung keine „hat nicht reagiert“-Meldung. Eine Freigabe der Wallbox-Steuerung
  bleibt überwacht, bis das Gerät sie umsetzt; befristete Vorgaben (auch von Hand) nur bis zu ihrem Ende. Ein nicht erreichbares Gerät zählt
  weiter für die Mindestleistung; sein eigener Failsafe-Wert (ohne Angabe die Nennleistung) gilt während einer
  Begrenzung als belegt, damit die übrigen Geräte die Grenze nicht allein ausschöpfen.
- **§14a: EEBUS-Wallbox zählt richtig.** Eine EEBUS-Wallbox lief in der §14a-Geräteliste als Wärmepumpe (falsche
  Fallgruppe für Vorrang und Mindestleistung); war sie als Hauptwallbox eingetragen, zählte sie zusätzlich als
  „Wallbox“ — zwei SteuVE statt einer, also eine zu hohe Mindestleistung Pmin,14a (Relais-Grenze, automatischer
  Failsafe-Wert) und doppelt verteiltes Budget. Jetzt ist eine EEBUS-Box mit Auto-Meldung oder als Hauptwallbox ein
  Ladepunkt und zählt einmal (mit ihrer Nennleistung laut Gerät); ihr Anteil geht zusätzlich direkt als Watt-Grenze
  (LPC) an die Box. Ohne gestecktes Auto hat sie keinen Bedarf.
- **§14a: Summe der Anteile nie über der Vorgabe.** Die Glättung (Änderungen unter 300 W werden nicht
  weitergegeben) konnte die Summe der Geräte-Anteile über die Grenze des Netzbetreibers heben, wenn mehrere Anteile
  gleichzeitig leicht sanken (z. B. 7500 W bei 7200 W Vorgabe). Jetzt gilt in dem Fall der neue Anteil.
- **Kanalwechsel nach langem Stromausfall.** Fiel bei einem Kanalwechsel auf einer Paket-Box der Strom nach dem
  Umschalten länger als 90 Minuten aus, setzte DVhub den Kanal zurück, bevor die Box den Auftrag nach dem Neustart
  abschließen konnte. Jetzt gilt ein stiller Auftrag nur vor dem Umschalten als abgebrochen; danach entscheidet die
  Fortsetzung nach dem Neustart.
- **Relay: Sperrliste entkoppelter Handys.** Mit Anfragen aus wenigen IPv6-/48-Netzen ließ sich die Liste der
  entkoppelten Handys über die Gesamtgrenze treiben und damit leeren — ein entkoppeltes Handy kam dann wieder herein,
  solange die Box offline war. Jetzt verdrängt die Gesamtgrenze den ältesten Eintrag des /48 mit den meisten Einträgen.
- **Preis-API und Uptime-Kuma prüfen Namen beim Verbinden.** Wie schon beim ntfy-Kanal löst DVhub den Namen der
  eingestellten Preis-Adresse (`epex.priceApiUrl`, auch Nachimport und Marktwerte) und der Uptime-Kuma-Push-Adresse
  beim Verbinden auf und verbindet nicht, wenn er auf die Box selbst, eine Link-local- oder 0-Adresse zeigt. Vorher
  wurde beim Speichern nur eine Adresse in Ziffern geprüft. Umleitungen folgen diese Abrufe nicht mehr.
- **Datenspende-Einrichtung scheiterte an „Client anlegen“ (GH #31).** DVhub meldete sich mit dem Client-Typ
  `dvhub` an, den der COMSYS-Server nicht kennt (`400 bad_request: Invalid input format: null`). Standard ist jetzt
  `victron`, der Typ, den das Datenportal selbst für Victron-Anlagen anlegt; ein gespeichertes `dvhub` wird beim
  Laden gehoben. Schon verknüpfte Spenden bleiben unberührt (der Typ zählt nur beim Anlegen).

## [1.0.9] - 2026-11-04

Release nach knapp zwei Wochen. Überblick nach Themen — die Einzelheiten stehen in den Einträgen darunter:

- **Updates:** native Installationen im Kanal Stabil bekommen Updates künftig als fertige, signierte Pakete statt
  per git; die Umstellung läuft beim ersten Update auf 1.0.9 von selbst, mit Rückweg. Bleeding Edge bleibt git.
- **EOS:** Preise über den Day-Ahead hinaus fortgeschrieben, Steuerzeitraum über den ganzen bekannten Preiszeitraum
  (einstellbar), Prognosehorizont einstellbar, Speicherkosten ohne doppelten Verlustaufschlag, „Laut EOS-Plan“ im
  Leitstand, EOS im Fernbetrieb (Beta).
- **Strompreise:** Bezugspreis vom Stromanbieter (Tibber, LichtBlick) mit Protokoll und Auswertung, Hinweis vor dem
  Ende des Preiszeitraums.
- **Netzladen und Direktvermarktung:** Netzstrom im Akku wird mitgezählt; solange mehr als 0,1 kWh darin stecken,
  speist der Akku nicht ins Netz ein (bis auf den Regelpuffer von höchstens 100 W).
- **Neu (Beta):** Peak Shaving für Gewerbeanschlüsse, zweite Victron-Anlage am selben Anschluss, Handy-App.
- **Neu:** E-Auto-Wochenplan.
- **Leitstand:** Energiebilanz mit dem echten Akku, klarere Beschriftungen; Entlade-Wächter ohne Fehlalarme.
- **VRM und Datenspende:** VRM-Portal-ID oder Site-ID im selben Feld (Nachimport scheiterte mit Portal-ID an
  „HTTP 404“), verständliche Fehlermeldungen bei der Datenspende-Einrichtung.
- **Sicherheit:** zahlreiche Härtungen nach einer Sicherheitsprüfung (Abschnitt „Sicherheit“).

### Neu

- **Netzstrom im Akku wird gezählt, Akku-Einspeisung gesperrt, solange welcher darin steckt**: Lädt der Akku an einer
  PV-Anlage in der Direktvermarktung aus dem Netz (dynamischer Tarif, §14a Modul 3, „Netzladen auch ohne
  Pauschal-/Abgrenzungsoption“), darf dieser Strom nie mit Marktprämie verkauft werden. DVhub führt einen
  rechnerischen Zähler: Netz → Akku erhöht den Netzstrom-Anteil (höchstens der gemessene Netzbezug), Entladung und
  Verluste senken ihn anteilig. Gezählt wird jede tatsächliche Netzladung — gleich, ob EOS, eine Handeingabe, ein
  Zeitplan oder eine fremde Steuerung sie auslöst und ob Netzladen oder eine MiSpeL-Option freigegeben ist.
  Regelpendeln und kurze Regelvorgänge zählen nicht: Netzladung gilt, wenn innerhalb von 30 s im Mittel mindestens
  150 W und mindestens 10 s lang 150 W oder mehr fließen — dann zählt die ganze Ladung, auch wenn sie kurz stockt;
  das Tagesprotokoll weist Verworfenes aus. Über 0,1 kWh Netzstrom ist die Einspeisung aus dem Akku gesperrt (frei erst wieder
  unter 0,05 kWh; ein Regelpuffer von höchstens 100 W bleibt) — PV-Überschuss geht weiter hinaus, gemessen an PV- und
  Lastwerten, die höchstens 90 s alt sind (auch über MQTT; ältere zählen nicht, dann nur der Puffer); EOS plant dann
  keinen Akku-Verkauf. Leitstand „davon Netzstrom X kWh (Y %)“, Historie mit Verlauf
  und Tagesprotokoll (CSV), `/api/battery/grid-share`. Der Zähler übersteht Neustart und Update; ein ausdrückliches
  Zurücksetzen wird protokolliert. Bei unsicheren Akkuwerten (Lesefehler, veraltet, eingefroren) wird nichts
  abgebucht; das Tagesprotokoll nennt die Minuten. Abgebucht wird nur mit eingetragener Akkukapazität
  (Einstellungen → Meine Anlage → Akku-Grenzen bzw. Ausbaustufen) — ohne sie rechnet DVhub mit keiner Ersatzzahl,
  die Sperre bleibt, und Leitstand und Historie melden „Akkukapazität fehlt“. Der Zähler läuft ab der ersten Abfrage
  nach dem Start, nicht erst, wenn die Datenbank bereit ist.

- **Signierte Update-Pakete für native Installationen**: Statt eines git-Checkouts mit `npm install` auf der Box
  holt `dvhub-release` je Version und Architektur (arm64, armhf, amd64) ein fertiges Paket von GitHub, prüft
  Prüfsumme und Ed25519-Signatur (Vertrauensanker `/etc/dvhub-release/allowed_signers`), entpackt es nach
  `/opt/dvhub/releases/<version>`, schaltet um und prüft die Gesundheit — sonst geht es automatisch zurück.
  Im Update-Bereich der Einstellungen zeigt die Oberfläche den Fortschritt; „Vorige Version wiederherstellen“ geht
  ohne Download.
  git-Installationen im Kanal Stabil stellen sich beim ersten Update auf 1.0.9 nach etwa zwei Minuten selbst um (der
  alte Checkout bleibt bis zum nächsten Update als Rückweg liegen); eigene Forks und lokal geänderte Dateien bleiben
  auf git. Pakete gibt es nur für den Kanal Stabil: Boxen auf Bleeding Edge bleiben git-Installationen und holen
  `main` wie bisher — ohne Umstellungsversuch. Eine Paket-Installation kann nicht auf Bleeding Edge wechseln; die
  Oberfläche meldet „Bleeding Edge gibt es nur für git-Installationen. Paket-Installationen bleiben auf Stabil.“
  Scheitert ein Kanalwechsel auf einer Paket-Box (Index, Download, Signatur, Gesundheit, Rücknahme) oder startet
  der Auftrag gar nicht, setzt DVhub den Kanal selbst auf den alten Wert zurück (Protokoll
  `update_channel_reverted`). Docker-Images ändern sich nicht. Einzelheiten: `docs/release-pakete.md`.

- **EOS bekommt Preise über die bekannten hinaus**: Vormittags enden die Day-Ahead-Preise um Mitternacht. EOS
  kürzte dann seinen Prognose-Schwanz auf eine halbe Stunde („Tail forecast shortened … effective 0.5 h“) und bewertete
  die Restladung im Akku fast nur zum Einspeisewert — mittags wurde PV für ~28 ct eingespeist statt für Nacht und
  Morgen gespeichert. DVhub schreibt die Börsenpreise jetzt bis zum Ende der PV-/Lastprognose (höchstens 72 h) fort,
  nach der Methode von EOS' eigenen Preisquellen: exponentielle Glättung mit Wochenmuster aus der gespeicherten
  Day-Ahead-Historie (ab zwei Wochen, sonst Tagesmuster ab zwei Tagen; weniger Historie → keine Schätzung). Bezugspreis
  und Einspeisewert entstehen daraus wie bei echten Preisen (fester Preis, Börse + Bestandteile, Anbieterpreis über die
  Ausgleichsgerade, Börse + Marktprämie). Echte Preise haben Vorrang und ersetzen die Schätzung beim nächsten Push; der
  Steuerzeitraum richtet sich weiter nur nach echten Preisen. Anzahl und Beginn der geschätzten Slots stehen im Log
  (`eos_forecast_bridge`) und unter `state.optimizer.lastEosPush.priceEstimate`. Schätzwerte liegen nie im
  Steuerzeitraum: Vor jedem Lauf schickt DVhub die Prognose frisch und löscht in EOS alles dahinter. Fehlen nach einem
  Neustart die Preise, weil der Abruf gestört ist, nimmt DVhub die gespeicherten echten Preise. Der Lauf fällt aus
  (Log `eos_run_skipped`, mit Grund), wenn der Preis-Import scheitert, Preise, PV oder Last jetzt nicht abdecken, der
  Steuerzeitraum sich nicht setzen lässt oder nicht ganz in echten Preisen liegt — in diesen Fällen brach EOS früher
  meist ohnehin ab. Mit „EOS rechnet nach eigenem Takt“ (Einstellungen → Betriebsart → EOS-Optimierung) oder solange
  kein EOS 0.4 erkannt ist, wird nicht geschätzt.

- **Bezugspreis vom Stromanbieter (Tibber, LichtBlick)**: neue Preislogik „Vom Stromanbieter“ unter Einstellungen →
  Strompreise, auch je Zeitraum (z. B. ab Lieferbeginn). DVhub holt mit den eigenen Zugangsdaten des Kunden die
  Viertelstundenpreise des eigenen Vertrags — Tibber über die offizielle Schnittstelle (persönlicher
  Zugangsschlüssel), LichtBlick „ÖkoStrom Dynamic“ über das Backend der LichtBlick-App (inoffiziell, nach
  github.com/chloepriceless/Lichtblick-Lokal-Preis). Live-Kosten, Preisvergleich, Historie, interner Optimierer und
  EOS rechnen dann mit dem Preis, den der Kunde bezahlt. Abruf stündlich und ab Veröffentlichung der Preise für morgen
  (Tibber ~13 Uhr, LichtBlick ~15:20 Uhr) alle 15 min; kommen sie an, plant EOS sofort neu. Die Preise liegen in der
  Datenbank (`tariff_import_ct_kwh`) und sind nach einem Neustart wieder da. Fehlt ein Slot, schätzt DVhub aus einer
  Ausgleichsgeraden Anbieterpreis ↔ Börsenpreis der letzten sieben Tage. Wahlweise ist der Anbieterpreis der Endpreis
  oder nur der Energiepreis (dann kommen Netzentgelt, Umlagen, MwSt und §14a Modul 3 wie beim dynamischen Tarif
  dazu). Zugangsdaten gehen nie zurück und stehen in keinem Log; abgelehnte Zugangsdaten sperren den Abruf 6 h,
  damit der Anbieter das Konto nicht sperrt. Ungeprüft bis zum ersten LichtBlick-Liefertag: Schrittweite und ob der
  App-Preis brutto mit Netzentgelt ist.

- **Anbieterpreise mitloggen und auswerten**: Die Preise vom Stromanbieter (Tibber, LichtBlick) bleiben je
  Viertelstunde dauerhaft in der Datenbank, neben dem Day-Ahead-Preis — mit Abrufzeit, Lesart und bei einer Änderung
  dem vorigen Preis. Ein wiederholter Abruf schreibt nur neue oder geänderte Preise. Unter Einstellungen →
  Strompreise → „Vom Stromanbieter“ zeigt eine kleine Auswertung (7, 30, 90 oder 365 Tage) den mittleren
  Anbieterpreis, den mittleren Day-Ahead-Preis, die Formel netto ≈ a + b × Börsenpreis und die mittlere Abweichung
  davon — bei LichtBlick (IDA1 × Risikofaktor + Umlagen) wird so der Faktor sichtbar. Schnittstelle:
  `GET /api/tariff-provider/stats?days=30`. Aufbewahrung wie die Börsenpreise (weder Log-Verdichtung noch Platz-Wache
  entfernen sie; ~35 000 Zeilen je Jahr).

- **Peak Shaving – Bezugsgrenze für Gewerbeanschlüsse (Beta, #28)**: Bei Leistungsmessung (RLM) richtet sich der
  Leistungspreis nach der höchsten Viertelstunden-Bezugsleistung im Jahr. Mit eingetragener Grenze deckelt DVhub
  eigene Netz-Sollwerte (Netzladen, EOS-„Akku halten“, manuelle Werte) auf Grenze minus Sicherheitsabstand, sodass der
  Akku Spitzen abdeckt; ist die Entladung gesperrt (Max Entladung = 0), gibt DVhub sie bei Bezug über der Grenze um den
  Überschuss frei und setzt die Sperre mit Rückschalt-Abstand wieder. Not-Halt, §14a, Netzlade-Verbot und
  Mindest-Ladestand haben Vorrang. Den Akku zieht der Deckel nur bei frischem Ladestand über dem Boden heran; sonst
  deckelt er höchstens bis zur gemessenen Netto-Last (kein Entladen), ist auch die Last unbekannt, gar nicht. Ohne
  frischen Zähler oder Ladestand hebt DVhub keine Sperre auf und setzt eine selbst aufgehobene wieder — sobald die
  Rücklesung von 2704 bestätigt, dass dort noch DVhubs Freigabe steht; wurde sie am GX geändert, bleibt sie. Der
  Leitstand zeigt Grenze, Eingriff und die höchste Viertelstunde im Monat und im Jahr. Bisher nur Victron; andere Hersteller nur Anzeige.
  Einstellungen → Netz & Recht → Erweitert; nur im Bleeding-Edge-Kanal. EOS kennt keine Bezugsgrenze und plant ohne sie.

- **E-Auto: Wochenplan mit Ankunft und Abfahrt**: je Wochentag Ankunft, Abfahrt, eigenes Ziel und Heimweg statt
  einer Abfahrtszeit für ausgewählte Tage (bestehende Einstellungen werden übernommen, die Anlage rechnet wie bisher).
  DVhub schätzt den Ladestand bei Ankunft — live vom Auto oder aus dem letzten Wert minus Heimweg — und meldet das
  Auto bei EOS schon vor der Ankunft an, wenn EOS den Ladestart kennt. Ladestand von jeder Marke: neben TeslaMate,
  Wallbox, evcc und MQTT jetzt auch per HTTP-Abruf (JSON-Pfad, optional Token) und Home Assistant; http nur im eigenen
  Netz, Tokens geschwärzt. Der Editor in Kachel und Wallbox-Schublade zeigt, welche Abfahrt DVhub daraus macht
  („Ankunft Mi 20:00 → Abfahrt Do 05:00“) und was an EOS geht; Vorschau beim Bearbeiten über `POST /api/ev/preview`.

- **„Laut EOS-Plan“ im Leitstand (#27)**: unter dem Day-Ahead-Chart für heute ab jetzt und morgen, was EOS plant —
  Einspeisung und Netzbezug in kWh, Stunden, höchster Leistung, dem niedrigsten Einspeisewert der geplanten
  Einspeise-Slots (mit Grundlage, z. B. „Börse + Marktprämie“) und dem höchsten Bezugspreis der geplanten Bezugs-Slots —
  beides keine Schwellen, die Erklärung steht am Info-Zeichen und an den Zeilen; mit Bezugsgrenze die Slots darüber.
  Der EOS-Fahrplan zeigt zusätzlich geplante Last und Netzbezug.

- **Hinweis, wenn der Strompreis-Zeitraum ohne Nachfolger endet**: 14 Tage vor dem Ende des heute gültigen Zeitraums
  erscheint oben im Leitstand eine gelbe Warnung, wenn am Folgetag kein anderer beginnt — sonst rechnet DVhub danach
  still mit dem Grundtarif (z. B. bei neuen Netzentgelten zum Jahreswechsel). Ein neu gespeicherter Zeitraum nimmt
  den Hinweis sofort weg.

- **EOS im Fernbetrieb (Beta, Client-Modus)**: „Wo rechnet EOS?“ = „Im DVhub-Rechendienst“
  (`optimizer.eosProxy.mode` = `remote`, bei eingeschaltetem EOS) lässt den EOS-Plan von einem Rechendienst rechnen,
  für Boxen mit schwacher Hardware (Pro-Lizenz). DVhub startet dafür eine EOS-Fassade auf 127.0.0.1, das
  Regelverhalten bleibt gleich; fällt der Dienst aus, bleibt der letzte Plan, optional rechnet das lokale EOS. Ab Werk
  `local` (unverändert). Einstellungen → Betriebsart → EOS; nur im Bleeding-Edge-Kanal.

- **Zweite Victron-Anlage am selben Hausanschluss (Beta)**: eine zweite GX-Anlage ohne PV und ohne eigenen Zähler,
  z. B. die der anderen Haushälfte. Die Anlage mit Zähler regelt den Anschluss wie bisher; die zweite übernimmt träge
  einen Teil der Akkuleistung, verteilt nach nutzbarer Energie, sodass sich die Ladestände angleichen. EOS plant beide
  Akkus als einen (Kapazität und Leistung addiert, Ladestand gewichtet). Not-Halt setzt die zweite Anlage sofort auf 0,
  bei Abregelung oder negativem Preis speist sie nicht ins Hausnetz; ist sie nicht erreichbar, rechnet EOS ohne sie.
  Einstellungen → Meine Anlage → Erweitert; nur im Bleeding-Edge-Kanal.
  Die Historie zeigt den Akku der zweiten Anlage getrennt („Akku 2“): eigene Zeilen in der Energiebilanz, eigene
  Segmente in den Tagesflüssen, eigener Knoten im Sankey, eigene Spalten in Tabelle und CSV, seine Einspeisung mit
  eigenem Börsenerlös — PV, Verbrauch und Einspeisung gehen damit wieder auf.
- **Handy-App koppeln (Beta)**: Einstellungen → Freigaben → Handy-App. Ein QR-Code koppelt die DVhub-App mit der
  Anlage; erst nach „Freigeben“ in der Oberfläche ist das Handy eingetragen, wahlweise nur zum Anzeigen oder auch zum
  Steuern (Not-Halt, Auto, Regeln). Die Verbindung ist Ende zu Ende verschlüsselt — die Schlüssel tauschen Anlage und
  Handy nur über den QR-Code aus. Im Heimnetz spricht das Handy direkt mit der Anlage, unterwegs über ein Relay, das nur
  verschlüsselte Daten weiterleitet und nichts auf der Platte speichert. Voreingestellt ist `relay.dvhub.de`, ein
  eigenes Relay lässt sich eintragen (`relay/README.md`, Docker-Compose mit TLS). Ab Werk aus; Entkoppeln trennt
  sofort. Protokoll: `docs/HANDY-APP-PROTOKOLL.md`.

- **Entlade-Wächter in den Einstellungen, für alle Hersteller**: Einstellungen → Meine Anlage → „Entlade-Wächter“
  (Standard an) schaltet die Meldung „Speicher entlädt nicht“ ein und aus; unter „Erweitert“ stehen Dauer bis zur
  Meldung (Minuten), Mindest-Netzbezug und Mindest-Abweichung vom Sollwert (W). Der Wächter meldet nur (Protokoll,
  Notifications, Remote-Überwachung) und steuert nichts. Die Einstellung liegt jetzt herstellerneutral unter
  `monitoring.setpointWatchdog`; ein vorhandenes `victron.setpointWatchdog` zieht beim Laden dorthin um — vorher kam
  es unter einem aktiven Herstellerprofil gar nicht an. Er arbeitet bei Victron und Universal MQTT (Bridge und
  DVhub-Schema); Profile ohne Netz-Sollwert (Fronius, Deye) bleiben still. Victron-Register (aktive SoC-Grenze 2903,
  Entladegrenze 2720) liest er nur am Victron; meldet eine MQTT-Quelle keinen Mindest-Ladestand, gilt DVhubs
  „Untergrenze Sicherheit“.

### Geändert

- **EOS-Steuerzeitraum = ganzer bekannter Preiszeitraum, einstellbar**: Der Steuerzeitraum war fest auf 24 h gekappt;
  nachmittags (Preise bis Mitternacht des Folgetags) plante EOS den nächsten Abend deshalb nicht Slot für Slot. Jetzt
  reicht er standardmäßig so weit wie echte Preise (gut 30 h, höchstens 48 h). Neu unter Einstellungen → EOS-Optimierung:
  „EOS Steuerzeitraum höchstens“ (ganzer Preiszeitraum, 6, 12 oder 24 h — für schwache Boards; die Rechenzeit wächst
  mit dem Steuerzeitraum) und „EOS Prognosehorizont“ (`prediction.hours`, bisher fest 48 h; automatisch
  Steuerzeitraum + 48 h Schwanz, höchstens 72 h, oder fest 48/60/72 h). Die Preis-Fortschreibung endet am
  Prognosehorizont; hinter dem Steuerzeitraum bleiben immer mindestens 12 h Schwanz, sonst wird der Steuerzeitraum
  gekürzt. DVhub sendet beide Werte bei jedem Prognose-Push (beim Senken erst den Steuerzeitraum); nach dem Speichern
  rechnet EOS erst neu, wenn der Abgleich durch ist. Im Fernbetrieb nimmt der Rechendienst den Prognosehorizont noch
  nicht an und rechnet mit 48 h; DVhub plant dort mit 48 h und höchstens 36 h Steuerzeitraum, damit der Schwanz
  bleibt.

- **Leitstand, Kachel „Überschuss / Defizit“**: Die Hauptzahl ist jetzt der Rest heute (erwartete PV ab jetzt bis
  Mitternacht minus erwarteter Verbrauch im selben Zeitraum), darunter klein der ganze Tag; „Verfügbar“ = Rest heute +
  nutzbarer Akku. Akkugröße, Ladestand und Untergrenze kommen neu aus `/api/status` (`energyBalance.battery`, so wie
  EOS den Akku sieht, mit zweiter GX-Anlage beide) — bisher griffen Ersatzwerte 43 kWh / 5 %, auf einer 77-kWh-Anlage
  zeigte 43 % Ladestand dann 18,5 statt 33,1 kWh. „Rest heute“ zählt nur noch Slots ab jetzt (den laufenden anteilig).

- **EOS bekommt den Akku-Basispreis ohne Verlustaufschlag**: Als Speicherkosten (`levelized_cost_of_storage`) geht
  nur noch „Akku-Basispreis“ an EOS, nicht mehr Basispreis × (1 + Verlustaufschlag). EOS rechnet Lade- und
  Entladeverluste über den Akku-Wirkungsgrad selbst; mit dem Aufschlag zählten sie doppelt. DVhubs Preisvergleich und
  Historie rechnen weiter mit Aufschlag; die Hilfetexte sagen das.

### Behoben

- **Entlade-Wächter ohne Fehlalarme bei „Akku halten“, an der SoC-Grenze und bei Laststößen.** Die Meldung
  „Speicher entlädt nicht“ kam, obwohl alles richtig lief: während EOS „Akku halten“ (z. B. beim E-Auto-Laden), wenn
  der Akku an der aktiven SoC-Grenze des Victron stand (BatteryLife, Register 2903 — DVhub kannte nur die
  Mindestgrenze 2901) und wenn kurze Laststöße (Wallbox schaltet) sich zu „zehn Minuten“ summierten. Der Wächter
  liest jetzt die aktive SoC-Grenze mit, wertet ein Halten durch DVhub und eine Entlade-Sperre als gewollt und
  meldet nur, wenn die Störung ein ganzes Zehn-Minuten-Fenster prägt (mindestens 80 % der Messpunkte, auch im
  Mittel Netzbezug über dem Sollwert) und gerade anliegt. Bei Verdacht liest er die Entlade-Sperre selbst nach
  (Register 2720, auf älteren GX 2704), auch nach einem Neustart. Eine Sperre, die ein Poll-Punkt aus Register 2720
  liest, gilt als gewollt, auch wenn DVhub sie nicht selbst gesetzt hat. Während eines gewollten Haltens gibt es keine falsche Entwarnung mehr; „entlädt
  wieder“ meldet er nur, wenn der Akku wirklich entladen hat; lädt der Akku während des Haltens bei kaum Netzbezug,
  kommt „wieder unauffällig“, statt dass der Alarm stundenlang stehen bleibt. Das Protokoll nennt Anteil und
  Mittelwerte. Neuer Schalter `monitoring.setpointWatchdog.minSuspectShare` (Standard 0,8). Der Uptime-Kuma-Puls
  bleibt während eines Alarms auf „down“ — auch bei „Live-Daten eingefroren“ und „Anlagendaten widersprüchlich“, nicht
  nur beim Entlade-Wächter.

- **Peak Shaving sperrt den Akku nicht mehr versehentlich.** Victron zeigt die Werkseinstellung „Entladung
  unbegrenzt“ (−1 W) im Register 2704 als 0 an — genau wie eine Sperre. Peak Shaving hätte deshalb eine Sperre
  angenommen, bei einer Bezugsspitze „freigegeben“ (und damit den Akku auf wenige kW gedeckelt) und danach 0
  zurückgeschrieben — dann war der Akku wirklich gesperrt. Peak Shaving liest die Entladegrenze jetzt wie der
  Entlade-Wächter aus Register 2720 (eindeutig, Venus ≥ 3.50); eine 0 aus 2704 zählt nur noch, wenn DVhub selbst
  zuletzt 0 geschrieben hat.

- **VRM-Nachimport mit Portal-ID scheiterte mit „HTTP 404“ (#32).** Die VRM-Schnittstelle erwartet die numerische
  Site-ID, DVhub setzte aber den Inhalt des Feldes unverändert ein — und Oberfläche und Hilfetext verlangten genau
  die Hex-Portal-ID, die numerische Site-ID ließ sich gar nicht speichern. Jetzt heißt das Feld „VRM-Portal-ID oder
  Site-ID“ und nimmt beides: eine Zahl wird wie bisher direkt genutzt (bestehende Einrichtungen ändern sich nicht),
  eine Portal-ID löst DVhub mit dem Token über das VRM-Konto in die Site-ID auf und merkt sie sich. Gilt für Historie,
  VRM-Prognose und PV-Strings. Steht die Portal-ID nicht im Konto, sagt die Meldung das (mit Anzahl der Anlagen im
  Konto); ein 404 nennt die Site-ID. „Historie importieren“ meldet Fehler jetzt mit Grund statt „internal server
  error“, der Import mitgelieferter Zeilen wird wieder abgewartet, und die VRM-Prognose schreibt einen
  abgelehnten Abruf ins Log statt ihn still zu übergehen. VRM-Abrufe der Historie warten bei Netz- oder
  Serverfehlern jetzt wirklich zwischen den Versuchen (die Pausen waren wirkungslos) und haben ein Zeitlimit;
  scheitert der automatische Nachimport beim Start (z. B. Internet noch nicht da), steht das im Log
  (`history_auto_backfill_error`) und DVhub versucht es nach 5, 15 und 60 Minuten erneut — auch wenn schon die
  Lückensuche scheitert (Datenbank noch nicht bereit). Eine gespeicherte
  Portal-/Site-ID oder ein neues Token gilt für Historien-Import und Nachimport sofort, nicht erst nach einem
  Neustart.

- **Datenspende-Einrichtung: Fehler ohne erkennbaren Schritt (#31).** Scheiterte die Einrichtung (z. B. mit
  „400 bad_request: Invalid input format: null“), stand weder im Log noch in der Oberfläche, ob Konto, Haushalt,
  Client oder API-Key betroffen war. Jetzt nennen Log (`datenspende_link_failed`) und Meldung den Schritt, den
  HTTP-Status und die Meldung des Projekt-Servers, bei Verbindungsfehlern den Grund (z. B. `ETIMEDOUT`,
  `ENOTFOUND`); Passwort, Anmelde-Schlüssel und API-Key werden herausgefiltert. Jede ID wird direkt nach ihrem
  Schritt geprüft — fehlt sie, bricht die Einrichtung dort ab und protokolliert nur die Namen der Felder der Antwort,
  statt im nächsten Schritt einen leeren Wert zu schicken. IDs werden zusätzlich aus einer Antwort der Form
  `{household: {id}}`, `{client: {id}}` bzw. `{apiKey: {key}}` gelesen. Das Feld „Anmelde-Schlüssel“ hat eine
  Kurzhilfe und erscheint nur noch beim Anlegen eines neuen Kontos.

### Sicherheit

Nach einer Sicherheitsprüfung gehärtet; Einzelheiten zu den Befunden veröffentlichen wir nicht. Spürbar sind:

- **Support-Tunnel:** Der Fern-Support kann über den Tunnel weiter alles, was zur Reparatur nötig ist — auch
  API-Token, Kopplungen (Handy-App, EEBUS, Installateurs-Portal), VPN und Sicherheitseinstellungen. Er läuft über
  einen eigenen Zugang und gilt wie ein Gerät im Heimnetz. Einwilligungen erteilt nur der Kunde selbst: Datenspende
  und Ortsnetz-Daten einschalten, den Tunnel öffnen oder verlängern, den Support-Login einschalten und dem
  Installateurs-Portal Zugang geben geht über den Fern-Support nicht, auch nicht über eine eingespielte Sicherung;
  Datenspende, Ortsnetz und Portal-Zugang ausschalten und den Tunnel schließen geht. **Jede Änderung über den
  Fern-Support wird protokolliert** (mit Kennzeichen „Fern-Support“, Aufruf und geänderten Feldern, ohne Werte); der
  Kunde sieht sie unter Einstellungen → Fern-Support und im Tunnel-Hinweis, bei Token-, Kopplungs- und
  Sicherheitsänderungen kommt zusätzlich eine Benachrichtigung (sofern eingerichtet). Ein Sicherungs-Import ohne
  API-Token lässt das Token der Box stehen; das Token übernimmt ein Import nur ausdrücklich oder beim Geräte-Tausch.
- **Geräte-Tausch:** Der Import einer Sicherung auf eine neue Box verlangt das API-Token der Box.
- **Zugangsdaten folgen der Adresse:** Ändert sich die Adresse eines Dienstes (z. B. Benachrichtigungen, E-Auto,
  Wallbox) auf einen anderen Rechner, muss das Passwort bzw. Token neu eingegeben werden.
- **Lizenz:** Pro-Lizenzen werden an die jeweilige Box gebunden; Schlüssel ohne Signatur gelten nur bis 14 Tage nach
  der letzten erfolgreichen Online-Prüfung. Lizenz-Einstellungen lassen sich nicht mehr über die Konfiguration ändern;
  EOS im Fernbetrieb schickt seinen Lizenznachweis nur an dvhub.de.
- **Zugangsdaten folgen auch dem Port:** Ein anderer Port gilt wie eine andere Adresse.
- **Updates:** Ein Kanalwechsel, der auf eine ältere Fassung zurückstufen würde, fragt nach; Installations- und
  Update-Skripte folgen im Konfigurationsordner keinen Verweisen mehr und führen beim Installieren keine
  Paket-Skripte aus. Eigene Zertifikate unter `tls/` dürfen weiter Verweise sein (z. B. `cert.pem` und `key.pem`
  auf certbot unter `/etc/letsencrypt/live/…`); sie bleiben bei jedem Start erhalten, ein selbstsigniertes
  Zertifikat entsteht nur, wenn dort gar keins liegt. Der Dienstbenutzer braucht Leserecht auf die Ziele (bei
  certbot z. B. per deploy-hook); fehlt es, warnt das Start-Protokoll. Lässt sich bei Paket-Installationen die
  installierte Version nicht feststellen, installiert ein Update nicht. Die Update-Anzeige erkennt den laufenden
  Auftrag auch, wenn die Uhren von Browser und Box abweichen.
- **Benachrichtigungen (ntfy):** Adressen werden beim Senden aufgelöst und geprüft; Namen, die auf die Box selbst
  zeigen, gehen nicht.
- **Protokoll „Netzstrom im Akku“:** Der CSV-Download nutzt das API-Token.
- **Weitere Härtungen** an der Adressprüfung ausgehender Verbindungen (auch IPv6), an statischen Dateien, an
  Telemetrie-Abfragen, an der EOS-Oberfläche, am Installateurs-Portal und am Handy-App-Relay (Speicher- und
  Verbindungsgrenzen; ein volles Relay weist neue Boxen und Handys nicht mehr pauschal ab).

## [1.0.8] - 2026-10-21

Release nach knapp zwei Wochen, 110 Commits seit 1.0.7. Überblick nach Themen — die Einzelheiten
stehen in den Einträgen darunter:

- **Wallboxen:** rund 20 neue Typen direkt angebunden (u. a. KEBA, ABL, Heidelberg/Amperfied, Elli,
  Mennekes/Bender, Phoenix Contact, Hardy Barth, openWB, Victron EVCS, Nexblue, Peblar, NRGkick, SmartEVSE,
  Schneider EVlink, DaheimLaden, EM2GO, TinkerForge WARP, EEBUS-Wallboxen), OCPP-1.6J-Zentrale, Ladestand
  vom Auto über evccs Fahrzeug-Treiber, eine Hauptwallbox für alles.
- **EEBUS in Go:** `dvhub-eebus` auf Basis von eebus-go, nativ und im Container, mit E-Auto an der Wallbox;
  Geräte am Victron GX (Venus OS 3.80) werden angezeigt.
- **EOS:** das offizielle Akkudoktor-EOS unverändert (v0.4.0rc3), DVhub stößt jeden Lauf selbst an;
  EOS-Wache und „EOS neu starten“ auch im Docker-Betrieb; Planung mit der echten Wechselrichterleistung
  und dem Mindest-Ladestand.
- **Netz und Recht:** Einspeisegrenze der Anlage (60 %, 70 %, eigener Wert), MiSpeL-Option und
  -Übersicht, Netzladen ohne Option, Grenzen des Netzbetreibers per MQTT, Plexlog nach der offiziellen
  LUOX/Lumenaza-Tabelle, amtlicher Marktwert Solar von dvhub.online.
- **Fern-Support:** aus dem Installateurs-Portal öffnen, auch im Container, überlebt einen Neustart;
  Datenfluss-Übersicht.
- **Datenbank:** TimescaleDB auf Ubuntu (#24), Nachrüstung Apache → Community repariert bestehende
  Datenbanken, Kompression danach eingeschaltet.
- **Sicherheit:** Node.js 22.23.4 (Sicherheits-Release vom Oktober 2026), Schutz gegen Befehle fremder
  Webseiten, VPN-Hooks, Import-Rechenaufwand, Modbus-Schreibbestätigung, Geräteschlüssel im Portal.

### Neu

- **Schneider EVlink Pro AC als Wallbox** (Modbus TCP nach dem „EVlink Pro AC Modbus Connectivity Guide“
  GEX1969300–06): Ladestrom 6–32 A, Stopp über Vorgabe 0, Lebenszeichen (Lifebit) — ohne DVhub gilt der in eSetup
  eingestellte Ersatzstrom; Zustand, Leistung, Strom, Zählerstand. Je nach Firmware Holding- oder Input-Register.

- **DaheimLaden als Wallbox** (Smart V1+V2, Touch, Smart/Touch/Business PRO; Modbus TCP nach der
  „DaheimLader Modbus/TCP-Spezifikation“ vom 28.07.2026): gleiche Belegung wie EM2GO, Unit-ID 255. Smart und Touch
  fallen ohne DVhub nach 10 min auf 6 A zurück; die PRO-Modelle kennen keinen Rückfall, DVhub lädt dort ohne.

- **EEBUS nativ in Go.** Native Installationen (Debian/Raspberry Pi OS) bauen dvhub-eebus jetzt wie das
  Container-Image aus der Go-Fassung (eebus-go) und kennen damit auch das E-Auto an der EEBUS-Wallbox. Der nächste
  Neustart ersetzt eine vorhandene C-Fassung; Zertifikat und Kopplungen bleiben. Die Go-Werkzeugkette kommt von
  go.dev mit fest eingetragener Prüfsumme und liegt nur während des Baus auf dem Gerät. Zurück zur C-Fassung mit
  `/var/lib/dvhub/.eebus-impl-c`.

- **Phoenix Contact EV Charge Control als Wallbox** (Wallbe, Compleo Pro, E3/DC Easy Connect, ESL Walli; Modbus TCP
  nach Phoenix-Handbuch 108191_de_04): Ladestrom über Holding 528, Freigabe über Coil 400 (DIP 10 an), Zustand,
  Leistung, Strom, Energie. Dafür kann der Modbus-Transport jetzt Coils schreiben (FC5).

- **EM2GO (EM011/EM022 OCPP/ONC, Pro Power) als Wallbox** (Modbus TCP nach EM2GO-Leitfaden V5): Strombegrenzung,
  Rückfall 6 A nach 10 min, Start/Stopp über Ladebefehl; Zustand, Leistung, Strom, Zählerstand.

- **SmartEVSE v3 als Wallbox** (REST nach SmartEVSE-3-Doku und -Quellcode, MIT): Strom über `override_current`
  in NORMAL, Stopp über OFF, „Automatisch“ stellt den vorherigen Modus wieder her; Leistung, Strom, Energie und
  (mit Modem) SoC.

- **Nexblue (Edge 2, Edge Max, Point 2, Delta) als Wallbox** (Modbus TCP nach Nexblue-Doku, 32-Bit-Werte DCBA):
  Strom 1000 als Lebenszeichen alle 15 s, Rückfall 6 A nach 5 min; Zustand, Leistung, Energie.

- **EVSE-WiFi / smartWB als Wallbox** (HTTP-API nach Doku vom 27.05.2022): `setCurrent`, `setStatus`; im Modus Always
  Active Stopp über Strom 0. Kein Watchdog.

- **ABL eM4 Single/Twin als Wallbox** (Modbus TCP nach ABL-Beschreibung R01, 12/2023): EMS-Vorgabe Icmax (0,1 A, 0 = aus,
  höchstens Idefault), Status, Leistung, Energie, Ströme; Twin: Ladepunkt links/rechts. Kein Watchdog dokumentiert.

- **NRGkick Gen2 als Wallbox** (lokale JSON-API, SmartModule ≥ 4.0): `current_set`, `charge_pause`, Status/Leistung/Energie
  aus `/values`; BasicAuth optional (geschwärzt). Kein Watchdog.

- **Peblar Home / Home Plus als Wallbox** (Modbus TCP nach Peblars offiziellem Client): Ladestrom 40000 (mA, 0 =
  Pause), Leistung, Energie, Ströme, CP-Zustand. Kein dokumentierter Watchdog.
- **Mennekes AMTRON 4You 500 / 4Business 700** als Variante des Bender-Treibers (Strom über Register 2000).

- **Hardy Barth Salia (cPH2/cPμ2) als Wallbox** (Modbus TCP nach docs.echarge.de, MapVersion 2.1.0): Modus MANUAL,
  Strom 201, Start/Stopp 202, Failsafe 203/205 (5 min, 6 A) mit Lebenszeichen 207 bei jeder Abfrage; Leistung und
  Energie als Float32.

- **Bender-Laderegler als Wallbox** — ein Treiber für Mennekes AMTRON Professional/AMEDIO, SMA EV Charger Business,
  Webasto Live, Optec, Ebee, CUBOS, Ensto (Modbus TCP, Registersatz OMCCI nach bender.de): HEMS-Stromgrenze 1000
  (0 = Pause), Rückfall 131/132, Zustand 122, Leistung/Energie/Ströme 212–221.

- **Amperfied/Heidelberg connect und Elli Gen 2 (VW ID. Charger 2, Cupra/Škoda Charger 2) als Wallbox** — gleiches
  Modbus-TCP-Layout (Amperfied 04/2025, Elli v1.0 vom 15.10.2025): Strom 261 in 0,1 A (0 = Stopp), Watchdog 257,
  Rückfallstrom 262; Zustand, Ströme, Leistung, Energie aus den Input-Registern.

- **KEBA KeContact P30/P40 als Wallbox** (Modbus TCP nach KEBA-Guide V1.07): Strom 5004, Freigabe 5014 (P40: Stopp
  über Strom 0), Failsafe 6 A nach 5 min ohne Verbindung; schreibt nur bei Änderung (KEBA: höchstens alle 5 s).

- **OCPP-1.6J-Zentrale und OCPP-Wallbox.** DVhub kann selbst OCPP-Zentrale sein (ab Werk aus, Port 8889 — 8887 nutzt evcc, nur
  Heimnetz, optional Passwort nach Sicherheitsprofil 1). Wallboxen mit OCPP (z. B. Alfen, ABL, Wallbox, Zaptec,
  Bender-basierte) verbinden sich mit `ws://<DVhub>:8889/<Ladepunkt-ID>`. Steuerung über Ladeprofile in Ampere
  (`SetChargingProfile`), Stopp = 0 A, „Automatisch“ löscht das Profil; Fernstart, wenn das Auto steckt und kein
  Vorgang läuft. Messwerte (Leistung, Energie, Strom) und Status aus `MeterValues`/`StatusNotification`.
  An/aus und Port wirken ohne Neustart. `GET /api/ocpp/status`.

- **Phoenix Contact CHARX als Wallbox** (auch Veton, LadeFoxx): Modbus TCP nach Handbuch 109999_en_04 (Anhang B 3),
  Ladestrom x301, Freigabe x300, Status x299, Leistung/Energie; Watchdog — meldet sich DVhub 5 min nicht, fällt die
  Box auf 6 A zurück.
- **TinkerForge WARP als Wallbox**: HTTP-API (docs.warp-charger.com) über den Ladeslot „Externe Steuerung“
  (`evse/external_current` in mA), Status aus `evse/state`, Leistung aus `meter/values`.

- **EEBUS-Wallbox (Elli / VW ID. Charger, Cupra, Audi, Škoda, Porsche, Kontron/Steca/ghostONE).** Unter
  Integrationen → EEBUS koppeln, dann als Wallbox wählen. DVhub steuert die Box über ihre Verbrauchsgrenze (LPC):
  Laden = Strom × 230 V × Phasen, Stopp = 0 W, Automatisch = Grenze aufheben. Die Vorgabe gilt zusammen mit einem
  §14a-Anteil — der kleinere. Ob ein Auto steckt, erkennt DVhub nur, solange es lädt. Ungeprüft an einer echten Box.

- **openWB als Wallbox.** Zwei Wege: openWB Pro / series2 Satellit direkt über deren HTTP-Schnittstelle
  (`connect.php`: Ladestrom, Stopp, Messwerte, Ladestand), oder openWB series2/Duo im Modus „Nur Ladepunkt“ —
  DVhub steuert dann wie eine übergeordnete openWB per MQTT (Port 1883); bleibt DVhubs Lebenszeichen 80 s aus,
  stoppt die Box selbst. Steuerung wie bei allen Wallboxen nur mit Pro-Lizenz (EOS-Weitergabe, Lademodus).
- **Eine Liste der Wallbox-Typen** (`services/wallbox/types.js`) statt fünf Stellen — neue Wallboxen müssen nur
  noch dort und im Adapter eingetragen werden.
- **EEBUS-Knoten in Go (enbility eebus-go) mit E-Auto an der Wallbox.** `dvhub-eebus` gibt es neu in Go
  (`dvhub/eebus/go/`, eebus-go/ship-go/spine-go, MIT); das Container-Image nutzt diese Fassung, nativ bleibt
  vorerst die C-Bridge auf openeebus. Gleiches Protokoll mit DVhub, gleiche Zertifikate und SKI (Kopplungen
  bleiben), gleiche Rollen (CS LPC/LPP zur Steuerbox, EG LPC/LPP, MA MPC, CEM OHPCF, GCP MGCP). Neu als CEM:
  Auto an/ab und Fahrzeugdaten (EVCC), Strom/Leistung/Energie je Phase (EVCEM), Ladestand (EVSOC, falls das
  Auto ihn sendet), Ladestrom je Phase setzen (OPEV/OSCEV, `setEvCurrentLimits`), Ladeplan lesen (CEVC); Stand
  je Wallbox unter `device.ev`. Gegenüberstellung und Abweichungen: `dvhub/eebus/go/PROTOKOLL.md`. Gegen die
  openeebus-Referenzprogramme 27/27 Prüfungen wie die C-Bridge; mit echter Steuerbox, Wärmepumpe oder
  Wallbox noch ungeprüft. Rückweg im Image: `--build-arg EEBUS_IMPL=c`.
  Die EEBUS-Wallbox (Wallbox-Typ „EEBUS“) nutzt das: steckt ein Auto und meldet die Box OPEV, gibt DVhub den
  Ladestrom je Phase direkt vor (Stopp = 0 A) und zeigt Ladestand, Leistung und Strom vom Auto; sonst wie bisher
  über die Verbrauchsgrenze (LPC).

- **Ladestand vom Auto über evccs Fahrzeug-Treiber.** Integrationen → Wallbox → „Ladestand vom Auto“: Marke
  wählen (46 Vorlagen aus evcc 0.317.2, z. B. VW, Kia, Hyundai, Renault, Mercedes, Škoda, Tesla mit Tokens),
  Zugangsdaten der Hersteller-App eintragen. DVhub lädt das offizielle evcc-Programm erst beim Einschalten
  (gepinnte Version und SHA-256, nicht im Image) und fragt damit nur das Auto ab (`evcc vehicle`), alle 15 min
  solange es steckt, sonst stündlich. Neue Ladestand-Quelle „Fahrzeug über evcc-Treiber“. Zugangsdaten werden
  nie zurückgegeben und in Fehlermeldungen geschwärzt. Nicht dabei: Marken mit Browser-Anmeldung (BMW, Ford,
  Porsche, Volvo) und Tronity (evcc-Sponsor-Pflicht). evcc: MIT, Hinweis in THIRD-PARTY-LICENSES.md.

- **Einspeisegrenze der Anlage (60 %, 70 %, eigener Wert oder keine).** Neu unter Einstellungen → Netz & Recht.
  Ab Werk ist nichts gesetzt: bis der Betreiber gewählt hat (auch „keine Grenze“), zeigt DVhub einen Hinweis.
  Victron: DVhub setzt die Grenze im GX (Reg. 2706, gilt auch ohne DVhub) und prüft sie alle 10 min nach;
  Direktvermarkter und Steuerbox können nur tiefer begrenzen, danach gilt wieder diese Grenze. Fronius/SunSpec:
  DVhub regelt den Wechselrichter im 5-s-Takt so, dass die Einspeisung knapp unter der Grenze bleibt (die Grenze
  muss zusätzlich im Wechselrichter stehen). Liegt die Einspeisung länger als 60 s darüber, meldet DVhub das.
  `GET /api/feed-in-cap/status`.
- **Victron EV Charging Station als Wallbox.** Über den Modbus-TCP-Server des GX: Laden (Modus Manuell, Strom,
  Start), Stopp, „Automatisch“ gibt an Victrons Automatik zurück. Die Unit-ID sucht DVhub selbst.
- **Geräte am Victron GX.** Seit Venus OS 3.80 koppelt der GX EEBUS-Wärmepumpen und -Wallboxen selbst. DVhub
  findet sie (dazu Victron-Wallbox und AC-Lasten) über den Modbus des GX und zeigt sie im EEBUS-Fenster —
  nur lesend. `GET /api/victron/devices`, `POST /api/victron/devices/scan`.
- **Warnung bei unbekannten Befehlen des Direktvermarkters.** Schickt der Direktvermarkter etwas, das nicht zum
  gewählten Profil passt (z. B. einen Zwischenwert im Plexlog-Profil), meldet DVhub das im Protokoll
  (`dv_unknown_command`) und als Systemwarnung, statt es still zu ignorieren.

### Geändert (Direktvermarkter)

- **Plexlog-Profil liest nach der offiziellen LUOX/Lumenaza-Tabelle (02.06.2026).** Input-Register FC4: Einspeisung
  (volles i32, auch über 32,7 kW richtig), Produktion, Netzbetreiber-Vorgabe 100 %, Referenzleistung. Steuern
  bleibt wie bisher. Bei „Positiv bedeutet Netzbezug“ gilt jetzt das offizielle Vorzeichen (+ = Einspeisung).
  Freigabe über Adresse 0 = 255, 255 (so schaltet LUOX tatsächlich frei) wirkt jetzt auch.

- **EOS-Wache auch im Docker-Betrieb.** Hängt ein EOS-Lauf (Standard: länger als 90 min) oder drückt man „EOS neu
  starten“, startet DVhub jetzt auch den EOS-Container neu. Dafür läuft im EOS-Container ein kleiner Wächter
  (`docker/compose.yml`, `configs: dvhub-eos-watch`), der DVhub jede Minute über `127.0.0.1` fragt und EOS bei einer
  Anforderung beendet; Docker startet den Container dann neu. Mit einer älteren `compose.yml` ohne Wächter bleibt es
  beim Hinweis, den Container von Hand neu zu starten. Startet EOS 10 min nach der Anforderung nicht neu, meldet
  DVhub den Neustart als gescheitert.
- **MiSpeL-Übersicht in der Historie, Rumpfjahre in den Einstellungen.** Ist eine MiSpeL-Option gewählt, rechnet
  DVhub aus den eigenen Messwerten nach der Festlegung der BNetzA (Beschluss 618-25-02 vom 01.10.2026) mit:
  Pauschaloption je Kalender- bzw. Rumpfjahr (förderfähige Menge P1, Erstattungsschwelle P4, Einspeisung P7,
  saldierte Menge P10, voll belasteter Netzbezug P11, förderfähige Einspeisung P15), bei der Abgrenzungsoption
  zusätzlich Formelsatz A1 je Monat. Die Historie zeigt das als Karte für das gewählte Jahr
  (`GET /api/history/mispel?year=`). In den Einstellungen (Netz → Rechtliche Schalter) erscheinen mit der Option:
  „MiSpeL-Option gilt seit“ (im ersten Jahr ein Rumpfjahr ab diesem Tag), PV-Leistung und installierte
  Speicherkapazität für MiSpeL und die Liste der Rumpfjahre — jede Änderung an Speicher, Solaranlage, Ladepunkt,
  Messkonzept oder Zuordnung teilt das Jahr; Akku-Ausbaustufen werden als Rumpfjahr vorgeschlagen. Die Werte sind
  eine Auswertung der Anlage, keine Abrechnung; den Speicherzähler nähert DVhub aus der Akku-Leistung.
- **Feld für die MiSpeL-Option (Pauschal- oder Abgrenzungsoption).** Unter Rechtliche Schalter lässt sich jetzt
  wählen, ob für den Speicher die Pauschal- oder die Abgrenzungsoption gilt (`optimizer.mispel.mode`). Vorher ging
  das nur per Handeintrag in der `config.json`. Die Wahl einer Option gibt Netzladen mit PV-Anlage frei und muss
  deshalb bestätigt werden wie die anderen rechtlichen Schalter.

- **EOS hängt nicht mehr still — Wache und Knopf „EOS neu starten“.** Feldfall: EOS antwortete, rechnete aber
  seit dem Vorabend nicht mehr (ein Rechenprozess hing, jeder weitere Lauf wartete bis zum Timeout von 3 h); die
  Oberfläche zeigte „online“ und den alten Plan, ein Neustart von DVhub half nicht. Jetzt startet DVhub EOS selbst
  neu, wenn ein Lauf länger als 90 min rechnet (`optimizer.eosStallRestartMin`, 0 = aus; höchstens alle 2 h). Unter
  Prognose → EOS weist die Karte auf einen veralteten Plan (> 2 h) oder hängenden Lauf hin und bietet „EOS neu
  starten“ an (`POST /api/eos/restart`). Neue sudoers-Regel nur für `systemctl restart eos.service` (ohne Wildcard,
  auch mit sudo-rs gültig); sie kommt mit dem nächsten Update automatisch auf die Box. Gilt für das EOS auf derselben
  Box, nicht im Container und nicht für ein entferntes EOS.
- **Datenfluss-Übersicht: was kommt rein, was geht raus.** Unter Integrationen → „Datenfluss“ (und aus den
  Bereichen Loxone und Home Assistant) zeigt DVhub, welche Werte gerade ankommen (Feld/Topic, Wert, Alter, frisch
  oder veraltet), wie DVhub sie versteht (Netz, PV, Akku, Ladestand, Hausverbrauch) und welche Sollwerte über
  welchen Kanal hinausgehen (Loxone-HTTP mit Größe und Position der Sollwerte, Home Assistant, MQTT,
  Direktvermarkter-Modbus mit letzter Abfrage). Prüfhinweise melden typische Zuordnungsfehler: PV über 120 % der
  eingetragenen kWp, Ladestand außerhalb 0–100 %, Akku-Leistung weit über der Grenze, Energiebilanz geht nicht auf
  (Vorzeichen, doppelt gezählte Werte), veraltete oder fehlende Pflichtwerte. `GET /api/integrations/dataflow`.
- **Netzladen auch ohne Pauschal-/Abgrenzungsoption.** Neuer rechtlicher Schalter: Wer den Speicher bewusst mit
  Netzstrom laden will (z. B. im Winter mit dynamischem Tarif oder §14a Modul 3), kann die MiSpeL-Sperre aufheben,
  solange die Optionen noch nicht verfügbar sind. Bestätigung wie bei den anderen rechtlichen Schaltern; wirkt nur
  zusammen mit „Netzladen erlaubt“. Hinweis auf das EEG-Risiko für eingespeiste Mischmengen im Hilfetext.
- **Fern-Support über das Portal öffnen.** Im Installateurs-Portal öffnet „Fern-Support öffnen" den
  Tunnel zur Anlage — ohne Schlüsselaustausch per Chat, ohne Terminal beim Kunden und ohne Handarbeit
  am Relay. Die Anlage meldet ihren öffentlichen Relay-Schlüssel ans Portal; beim ersten Öffnen trägt
  ein Dienst auf dem Relay-Server sie ein und vergibt die Ports. Der Kunde erlaubt das einmal mit
  einem Haken im Kopplungsdialog, wird bei jeder Öffnung benachrichtigt und kann jederzeit schließen.
  Hinein kommt weiterhin nur der hinterlegte Support-Schlüssel.
- **Fern-Support auch im Docker-Container.** Das Image enthält jetzt ssh, autossh und einen sshd. Der
  sshd läuft nur, solange ein Tunnel offen ist, nur auf 127.0.0.1 und lässt nur den Support-Schlüssel
  herein (Benutzer `dvhub`); hat der Kunde den Support-Login abgeschaltet, geht nur die Weboberfläche
  durch den Tunnel. Schlüssel, gepinnter Relay-Hostschlüssel und `relay.json` legt der Entrypoint im
  Daten-Volume an. Der Tunnel leitet die Weboberfläche auf den eingestellten `httpPort` statt fest auf
  Port 80.
- **Container oder Betriebssystem neben der Version.** DVhub zeigt unter Einstellungen → System und
  im Portal an, ob es als Docker-Container läuft (Update = neues Image) oder nativ, und auf welchem
  Betriebssystem.

- **Eine Hauptwallbox für alles.** Unter Integrationen → Wallbox steht die Wahl jetzt ganz oben:
  über evcc, OpenEVSE, go-e Charger oder Fronius Wattpilot. Diese Wallbox gilt überall —
  Leitstand und Familien-Dashboard (Zustand und Lademodus), MQTT/Home Assistant (`ev/mode`),
  Ladestand und Steckzustand für EOS, Datenspende, §14a und der Auto-Vorrang des Heizstabs.
  Vorher fragten einige Stellen evcc, obwohl eine Box direkt angebunden war, und die Auswahl
  versteckte sich im EOS-Abschnitt. Ist eine Box direkt gewählt, wird evcc nicht mehr ersatzweise
  gefragt; die evcc-Felder erscheinen nur noch bei „über evcc". Eine direkte Box hat drei
  Lademodi: Aus, Automatisch (die Box bzw. der EOS-Plan entscheidet) und Schnell.
- **Fronius Wattpilot als Wallbox.** Neben OpenEVSE und go-e lässt sich jetzt ein Fronius
  Wattpilot direkt ansteuern (Integrationen → evcc → „Steuern über: Fronius Wattpilot direkt",
  Adresse und das Passwort aus der Wattpilot-App). DVhub spricht die Box über dieselbe lokale
  WebSocket-Schnittstelle wie die App an — Anmeldung und signierte Befehle wie im erprobten
  Ohmpilot-Übersetzer — und kann damit den EOS-Ladeplan, „Sofort laden", §14a und den Steckzustand
  genauso nutzen wie bei den anderen Boxen. Der Ladestrom bleibt unter der Grenze der Box.
- **my-PV-Heizstab direkt (AC THOR / ELWA 2).** Planbare Verbraucher kennen den Endpunkt
  „my-PV direkt": DVhub schreibt die Heizleistung per Modbus TCP (Register 1000) und liest
  Leistung, Temperatur, Status und Steuerungsart zurück. Ein eigener schneller Regler (alle 5 s
  statt 30 s) übernimmt die Regel aus dem Ohmpilot-Übersetzer: Überschuss am Netzanschlusspunkt
  minus Mindest-Einspeisung, langsam hoch, zügig herunter, bei Netzbezug sofort, nie aus dem Akku
  oder dem Netz; mit Einschaltschwelle, Mindest-Akkustand und Auto-Vorrang (wartet ein
  angestecktes Auto auf den Ladestart, bleibt der Stab aus; lädt es, bekommt er nach einer
  Wartezeit den Rest). Bei go-e und Wattpilot unterscheidet DVhub dafür jetzt „wartet" und
  „fertig". Der Verbrauch fließt in die Last-Vorhaltung für EOS ein.
- **CI-Ergebnis wird nach jedem Push geprüft.** `scripts/ci-check.py` fragt den Stand der GitHub-CI
  für einen Commit ab und wartet auf Wunsch darauf; Git-Hooks (`scripts/git-hooks/`) prüfen vor
  Commit und Push Secret-Scan und ESLint, und Claude-Code-Sitzungen warten nach einem Push auf
  das Ergebnis (`scripts/ci-hook.py`). Anlass: die CI war Anfang Oktober eine Woche unbemerkt rot.
- **Vorab-Image `dev` in der Registry.** Nach jedem Push auf `main` mit grüner CI baut GitHub
  `bikinibottomcapital/dvhub:dev` (auch `ghcr.io/chloepriceless/dvhub:dev`) für amd64 und arm64.
  `latest` bleibt das letzte Release. Hebt `main` den EOS-Stand an, wird das passende EOS-Image
  mitgebaut. Das Image trägt seinen Commit: die Versionsanzeige nennt ihn (z. B. `v1.0.7+4c066da`).
- **Leitstand: Ansicht „Einfach" oder „Erweitert".** Der Leitstand zeigt alles, was DVhub weiß und
  stellen kann — für Einsteiger zu viel auf einmal. Ein Umschalter oben rechts wechselt zwischen
  beiden Ansichten. „Einfach" lässt Energiefluss, PV, Akku, Kosten, Börsenpreis, E-Auto, die
  Tagesprognose und den Not-Halt stehen und blendet Sollwerte, Direktvermarkter-Signale, §14a-Karte,
  VPN, Zeitplan, Kleine Börsenautomatik, Prognose-Diagramme und das Systemprotokoll aus. Die Wahl
  gilt je Browser. Ohne eigene Wahl startet ein neuer Browser einfach; wer DVhub schon nutzt,
  behält die erweiterte Ansicht.
- **Grenzen des Netzbetreibers per MQTT.** Die Bezugsgrenze nach §14a (EEBUS-Steuerbox oder
  Dimm-Eingang) und die Einspeisegrenze wirkten bisher nur auf Speicher, Wallbox und
  Einspeisebegrenzer und waren sonst nur über die API lesbar. DVhub veröffentlicht sie jetzt
  unter `dvhub/control/grid_limit/*` (aktiv, Quelle, Bezugsgrenze, Einspeisegrenze, Sperre, dazu
  die Aufteilung je Gerät als JSON), mit Home-Assistant-Erkennung und als
  `dvhub_control_grid_limit_*`-Zeilen für Loxone. Damit kann auch ein Gerät ohne EEBUS — etwa
  eine Wärmepumpe über Home Assistant — der Grenze folgen.

### Geändert

- **Node.js 22.23.4.** Das Container-Image baut auf Node 22.23.4 (Sicherheits-Release vom Oktober 2026); native
  Installationen bekommen es mit dem nächsten DVhub-Update aus NodeSource.

- **EOS ist jetzt das offizielle Akkudoktor-EOS, unverändert.** Der eigene Fork (DV-EOS) wird nicht
  mehr gebraucht: Wirkungsgradkurve, parallele Bewertung, Fertig-Meldung und die Laufzeit- und
  RAM-Verbesserungen sind dort aufgenommen. Ausgeliefert wird `v0.4.0rc2` aus
  `github.com/Akkudoktor-EOS/EOS` (nativ und als Image `bikinibottomcapital/dvhub-eos:v0.4.0rc2`).
  Boxen mit dem Fork wechseln beim nächsten Update von selbst; EOS übernimmt seine Konfiguration.
- **EOS-Image: das offizielle, sobald es eines gibt.** Die Pipeline entscheidet anhand von
  `docker/.env.example` (`scripts/eos-image-plan.sh`): Zeigt der Pin auf ein offizielles Image
  (`akkudoktor/eos:<Version>`, neu `EOS_IMAGE` und `EOS_IMAGE_TAG`), baut sie kein EOS-Image mehr.
  Nur für Vorab-Stände, die Akkudoktor nicht als Image veröffentlicht (wie `v0.4.0rc2`), baut sie
  weiter `dvhub-eos`. Gibt es zum Pin ein offizielles Image, das noch nicht eingetragen ist, weist
  der Lauf auf `main` darauf hin und ein Release bricht ab.
- **DVhub stößt jeden EOS-Lauf selbst an.** Was bisher nur der Fork konnte, macht DVhub jetzt über
  die offizielle Schnittstelle (`POST /v1/optimize`): Der Lauf startet zur vollen Viertelstunde, der
  Ladestand von Akku und Auto reist im Aufruf mit, und ändert sich der Steuerzeitraum, passt DVhub
  die Startlösung selbst an, damit EOS nicht bei null beginnt. EOS' eigene Läufe sind dafür aus
  (`ems.mode = DISABLED`). Fehlt nach einem EOS-Neustart der Plan, rechnet EOS sofort statt erst
  zur nächsten Viertelstunde. „EOS rechnet nach eigenem Takt" in den Einstellungen stellt auf das
  alte Verhalten zurück.

### Behoben

- **„Auf Karte wählen“ übernahm den Standort nicht.** Seit der Suche in den Einstellungen trägt auch die Zeile
  eines Feldes dessen Pfad; der Karten-Picker traf die Zeile statt des Eingabefelds, „Übernehmen“ wirkte nicht,
  und die Karte öffnete immer in Deutschland-Mitte. Jetzt landen die Koordinaten in Breiten- und Längengrad, die
  Speichern-Leiste erscheint, und die Karte öffnet am eingetragenen Standort. Steht dort noch nichts (oder 0/0),
  zeigt sie Deutschland im Überblick, und „Übernehmen“ geht erst nach einem Klick auf das Haus. Feldfall: Standort
  0/0 ergab einen abendlichen PV-Peak in der Prognose.

- **TimescaleDB nach der Nachrüstung Apache → Community.** Auf nativen Boxen, deren Erweiterung noch auf der alten
  Apache-Version stand, fehlte nach dem Paketwechsel die passende Bibliothek: jede Datenbank-Sitzung scheiterte
  an der ersten Anweisung, spätere Schreibvorgänge landeten unsichtbar in der Elterntabelle. Die Nachrüstung hebt
  die Erweiterung jetzt als erste Anweisung an, holt solche Zeilen in die Hypertable zurück, protokolliert nach
  `timescale-provision.log` im Datenverzeichnis und meldet Fehler in Einstellungen → System, statt still „aktuell“
  zu zeigen. Danach schaltet DVhub die Kompression ein, die unter Apache nicht eingerichtet werden konnte (sonst
  wuchs die Datenbank ungebremst); ist die Tabelle gerade belegt, beim nächsten Start.

- **Historie: versteckte Rechenzeilen blieben sichtbar.** „Förderverlängerung (§51a)“ stand mit „-“ da, obwohl
  sie ausgeblendet sein sollte.

- **Marktwert Solar amtlich und deutschlandweit**: DVhub holte die Monatsmarktwerte nur von Energy-Charts, das der
  amtlichen Veröffentlichung hinterherhinkt (im Oktober fehlte der September, für Mai 2026 stand 3,163 statt
  3,296 ct/kWh). Jetzt kommen Monatswerte, Jahresmarktwert und der laufende Jahresmarktwert zentral von dvhub.online
  (amtliche Werte der Übertragungsnetzbetreiber von netztransparenz.de), zusammen mit den Börsenpreisen. Der laufende
  Jahresmarktwert ist der deutschlandweite (gewichtet mit der bundesweiten Solarerzeugung), nicht mehr nach der
  eigenen Einspeisung gewichtet. Ist dvhub.online nicht erreichbar oder die Börsenpreise kommen von der öffentlichen
  Quelle, holt DVhub die amtlichen Monatswerte direkt. Bereits gespeicherte Werte werden einmal amtlich nachgeholt.
- **TimescaleDB auf Ubuntu** ([#24](https://github.com/chloepriceless/dvhub/issues/24)): Der Installer trug auch auf
  Ubuntu die Debian-Paketquelle von Timescale ein; auf Ubuntu 26.04 gibt es die nicht, jedes `apt update` meldete
  einen Fehler und DVhub nahm die Apache-Fassung ohne Kompression. Jetzt die passende Quelle (auch für Ableger wie
  Mint); eine falsche wird beim nächsten Update ersetzt, eine Quelle ohne Pakete wieder entfernt.
- **Auswahllisten im Dark Theme** ([#23](https://github.com/chloepriceless/dvhub/issues/23)): Die aufgeklappte
  Liste war weiß mit weißer Schrift (z. B. Integrationen → Victron Wechselrichter). Jetzt dunkel im Dark Theme,
  hell im Light Theme.
- **Wallbox-Adapter behalten ihren Zustand:** DVhub baute für jeden Befehl und jede Statusabfrage einen neuen
  Adapter — Nexblue verlor das Lebenszeichen, EM2GO/SmartEVSE den gemerkten Modus, die EEBUS-Wallbox ihre
  LPC-Grenze, die Schreib-Entprellung (KEBA, Heidelberg, …) griff nie. Jetzt ein Adapter je Typ und Einstellung.
- **EEBUS-Wallbox:** OPEV nur mit lesbaren, änderbaren Grenzen; Stopp per OPEV nur, wenn der Standardwert der Box
  0 A ist (sonst LPC 0 W); Box ohne LPC, aber mit OPEV-Auto gilt als eingerichtet. Go-Bridge: Entitäten-Abgleich
  ohne gleichzeitigen Map-Zugriff. SmartEVSE: „Automatisch“ lässt SMART/SOLAR stehen. EM2GO: kein Startbefehl
  alle 15 s, wenn das Laden beendet ist (Auto voll).
- **Modbus-Wallboxen bei MQTT-angebundener Anlage:** KEBA, Heidelberg, Bender & Co. bekamen dort den MQTT-Transport
  und meldeten nur „Modbus nicht verfügbar“; sie nutzen jetzt eine eigene Modbus-Verbindung.
- **Unvollständige Datenbank-Migrationen werden angezeigt.** Eine gescheiterte Migration stand bisher nur im
  Journal, der Status meldete trotzdem „ok“. Jetzt erscheint unter System-Gesundheit „Datenbank-Stand“ mit den
  betroffenen Dateien, `/health` meldet `telemetry.migrationsOk`, und das Log bekommt einen Warneintrag.
- **Release nur mit grünen Tests desselben Commits.** Der Container-Release ruft jetzt die volle Testsuite für
  genau den Tag-Commit auf, bevor gebaut wird.

- **Benachrichtigungen fielen bei eingeschalteter Schreib-Rücklesung aus.** Der Timer der Rücklesung
  (`schedule.controlWriteVerify`) lag im gemeinsamen Zustand; solange eine Rücklesung anstand, scheiterte jede
  Benachrichtigungsprüfung mit „Converting circular structure to JSON“ (eHive: rund 1 600-mal je Stunde). Der
  Timer liegt jetzt außerhalb des Zustands.

- **VPN-Profile: Hooks in jeder Schreibweise blockiert, Prüfung auch beim Geräte-Tausch und vor jedem Start.**
  WireGuard-Hooks (`PreUp`, `PostUp`, …) wurden nur in genau dieser Schreibweise abgelehnt; `wg-quick` führt sie
  auch als `preup` aus. Ein Geräte-Tausch-Paket konnte VPN-Profile ohne Inhaltsprüfung einspielen. Jetzt prüft
  DVhub Upload, Import und jeden Start gleich; ein Paket mit gefährlichem Profil wird ganz abgelehnt, bevor etwas
  gespeichert ist. Bestehende Profile (auch OpenVPN mit DVhubs `script-security 0`) laufen unverändert weiter.
- **Import von Sicherungen: Rechenaufwand begrenzt.** Ein präpariertes Paket konnte über die Schlüsselableitung den
  ganzen Dienst (auch die Steuerung) minutenlang blockieren. Werte außerhalb 100 000–1 000 000 Iterationen werden
  sofort abgelehnt; alle echten Exporte nutzen 210 000.
- **Modbus: Schreibbestätigung wird mit dem Auftrag verglichen.** Bestätigt ein Gerät eine andere Adresse oder
  Registeranzahl, gilt der Schreibvorgang als fehlgeschlagen. Ein abweichender zurückgemeldeter Wert wird nur
  protokolliert, damit Geräte, die Bits maskieren, weiter funktionieren.

- **IPsec-VPN auf Ubuntu 26.04 (sudo-rs).** sudo-rs lehnt Platzhalter mitten im Argument ab und übersprang deshalb
  die vier sudoers-Regeln, mit denen DVhub die IPsec-Profile nach `/etc/ipsec.d` verlinkt — IPsec ging auf solchen
  Boxen nicht, und die Warnung landete in fremden Fehlermeldungen. Das übernimmt jetzt das root-eigene Hilfsskript
  `/usr/local/libexec/dvhub-ipsec-link` (prüft Profilnamen und lehnt `leftupdown`/`include` ab). Die sudoers-Datei
  wird vor dem Einspielen mit `visudo -c` geprüft; schlägt das fehl, bleiben die bisherigen Regeln aktiv. Kommt mit
  dem nächsten Update von selbst auf die Box. Mit sudo-rs 0.2.13 auf Ubuntu 26.04 geprüft.
- **MQTT-Kachel „Instabil“ mit tausenden Fehlern, obwohl MQTT aus ist.** Der MQTT-Publisher zählte bei
  ausgeschaltetem MQTT jeden 5-s-Takt als Fehler (Feldfall: 17 242 in 24 h bei reinem HTTP-Push). Jetzt keine
  Gesundheitsprobe, wenn MQTT aus ist; die Kachel zeigt „Inaktiv“.
- **Steuer-Log nennt die HTTP-Abholung.** Ohne Broker (Loxone holt die Sollwerte per HTTP ab) stand im Steuer-Log
  `writeType: mqtt`; jetzt `http_pickup` („HTTP-Abholung“).
- **Netzladen-Schalter sagt, wenn er nicht wirkt.** Mit PV-Anlage braucht Netzladen zusätzlich eine MiSpeL-Option
  oder „Netzladen auch ohne Pauschal-/Abgrenzungsoption“; der Schalter stand sonst auf „an“ ohne Wirkung. Ein
  Hinweis am Schalter nennt jetzt den Grund (und umgekehrt an den Freigaben, wenn der Hauptschalter fehlt).
- **Dachflächen lassen sich wieder eintragen.** Die Eingabe der PV-Dachflächen erschien nur bei
  `forecast.pv.configLevel = detailed`, für das es kein Feld gab. Sie steht jetzt immer unter Meine Anlage und
  weist darauf hin, dass ohne Fläche alle Prognosen mit 35° nach Süden rechnen; wer eine Fläche anlegt, schaltet
  die Prognose damit auf die Flächen um.
- **Strompreis: welcher Satz gilt heute?** Der Standard-Tarif hieß „immer gültig“, obwohl ein Preis-Zeitraum ihn
  vollständig ersetzt. Die Überschrift sagt jetzt „gilt an Tagen ohne eigenen Zeitraum“, und ein Hinweis nennt den
  heute gültigen Zeitraum bzw. den nächsten.
- **Anlagenadresse bei Universal (HA/Loxone) ausgeblendet.** Das Profil hat keine Geräteverbindung; das Feld war
  wirkungslos und lud zu Tippfehlern ein.
- **MiSpeL-Wirtschaftlichkeit folgt der Option ohne Neustart.** Die Umstellung der Option wirkte im Planer erst
  nach einem Neustart.

- **Loxone: Sollwerte stehen jetzt oben in der Antwort.** `GET /api/integration/loxone` gibt Zeitstempel und
  `dvhub_control_*` zuerst aus, JSON-Blöcke am Ende. Vorher stand allein `userEnergyPricing` mit über 40 KB vor den
  Sollwerten — Loxone liest große Antworten womöglich nicht bis dorthin. Alle Schlüssel bleiben erhalten.
- **EOS plante mit 10 kW Wechselrichterleistung, egal wie groß die Anlage ist.** Für die
  Wechselrichter-Nennleistung gab es kein Eingabefeld; eine Änderung direkt in EOS überschrieb DVhub
  beim nächsten Abgleich wieder. Jetzt gibt es unter „Akku-Grenzen“ das Feld
  „Wechselrichter-Nennleistung (W)“, leer gelten 10.000 W. Der Wert gilt überall gleich: in EOS, in
  der EOS-Vorschau, beim Begrenzen der Einspeisung im Zeitplan und bei der Null-Einspeisung. Vorher
  rechneten einige Stellen ohne Eintrag mit 29 kW, andere mit 10 oder 24 kW. Die kWp aus der
  MiSpeL-Pauschaloption verstellen die EOS-Planung nicht mehr. Die Null-Einspeisung rechnete
  außerdem immer mit 10 kW statt mit dem eingetragenen Wert.
- **Installateurs-Portal: Karteileichen und „verbunden“ ohne Verbindung.** Die Karte zeigte jede
  gekoppelte Anlage als „verbunden“, auch wenn sie sich seit Wochen nicht meldete. Jetzt steht dort
  „offline · zuletzt vor …“ nach 5 Minuten ohne Meldung und „verwaist“ nach 30 Tagen. Trennt der
  Kunde, während das Portal nicht erreichbar ist, holt die Anlage die Abmeldung nach, statt einen
  Eintrag zurückzulassen. Eine eigene Anlage, die ihre Kopplung verloren hat, lässt sich neu koppeln,
  ohne Name, Kunde und Ertragsverlauf zu verlieren. Doppelte Kommandos (Doppelklick auf „Tunnel
  schließen“) werden zusammengefasst, und Schließen verwirft ein noch nicht abgeholtes Öffnen.
- **Fern-Support ließ sich ohne aktive Lizenz nicht aus dem Portal schließen.** Lief die Lizenz bei
  offenem Tunnel ab, lehnte die Anlage auch „Tunnel schließen“ ab. Schließen geht jetzt immer, wie
  der Knopf auf der Box. Außerdem meldete die Anlage nach dem Schließen die Info-Zeile des Tunnels
  („Tunnel: Relay …, Ports …“) als Fehler ans Portal; das tut sie nicht mehr.
- **VPN-Bereich zeigte nie, ob der Direktvermarkter abfragt.** Das Feld für die letzte
  Modbus-Aktivität blieb immer leer, ein funktionierender Zugang sah tot aus. Der VPN-Status in den
  Einstellungen und in der VPN-Diagnose zeigt jetzt „Letzte Modbus-Abfrage: vor … von …“. Lauscht
  DVhub nicht auf Port 502, weist er darauf hin, dass Direktvermarkter wie LUOX meist 502 abfragen.
- **Open-Meteo-PV-Prognose lag auf manchen Boxen 2 Stunden zu spät.** DVhub holte die Wetterdaten
  in Ortszeit ohne Zeitzonen-Angabe. Läuft die Datenbank in UTC (z. B. Ubuntu-Server oder
  Container), wurden sie um die Zeitverschiebung zu spät gespeichert, die Prognose sagte die
  Erzeugung bis nach Sonnenuntergang voraus und zog die Mischprognose mit. Jetzt holt DVhub
  eindeutige UTC-Zeitpunkte. Künftige Stunden korrigiert der nächste Abruf, ältere Werte bleiben
  verschoben.
- **EOS durfte den Akku bis 0 % planen, wenn das Gerät keinen Mindest-Ladestand meldet.** Profile
  ohne Live-Mindest-SoC (z. B. die Universal-MQTT-Anbindung) liefern keinen Wert; DVhub schickte EOS
  dann 0 % statt der eingestellten „Untergrenze Sicherheit“, und der Plan entlud bis 3 %. Jetzt
  bekommt EOS den höheren aus Live-Wert und Untergrenze, ohne beide 5 %. Gilt auch für „Mit
  DVhub-Werten synchronisieren“. Die Hilfetexte zu Entladeleistung und Wechselrichter-Nennleistung
  erklären, wie EOS die volle Nennleistung einspeist.
- **Kurze Messfehler-Sprünge lösten die Lizenz-Prüfung aus.** Für den Abgleich mit dem Tarif nahm
  DVhub das rohe Tagesmaximum der PV-Leistung. Springt der PV-Wert für einige Sekunden um 20 kW (so
  bei einer Loxone-Anbindung), lag die Anlage gemessen weit über ihrem Tarif. Jetzt zählt je
  5-Minuten-Fenster das 75-%-Perzentil: Sprünge bis gut eine Minute fallen heraus, eine dauerhaft
  größere Anlage zählt weiter voll. Auf einer Anlage ohne Messfehler liegt der Wert etwa 7 % unter
  dem bisherigen.
- **Lizenz-Hinweis bei falsch zugeordneter PV-Messung irreführend.** Misst DVhub deutlich mehr
  PV-Leistung, als eingetragen ist (über das 1,3-Fache der kWp), nennt der Hinweis in der
  Lizenz-Sektion jetzt beide möglichen Ursachen: die PV-Messung ist falsch zugeordnet (meist), oder
  die eingetragene Leistung ist zu niedrig. Vorher stand dort nur „mehr als Ihr Tarif abdeckt“. Die
  Kulanzfrist läuft unverändert, denn eine zu niedrig eingetragene Anlage sieht in den Messwerten
  genauso aus.
- **Lastprognose im Kaltstart war nicht zu erkennen.** Solange weniger als 7 Stunden mit gemessenem
  Hausverbrauch vorliegen, rechnet die Prognose mit einer Konstanten (Standard 800 W), in EOS also
  200 Wh je Viertelstunde. Die Kachel „Erwarteter Verbrauch“ im Leitstand zeigt jetzt „Lernt noch –
  vorläufig konstant 800 W“ und wie viele Stunden schon gemessen sind. Bleibt das länger als einen
  Tag so, kommt kein Verbrauchswert an, und die Kachel sagt das. Der alte Hinweis „Flat 800W“
  verschwand, sobald die Nachtkorrektur einzelne Werte änderte.
- **EOS-„Akku halten“ fiel jede Viertelstunde für einige Minuten aus.** Die Plan-Regeln von EOS
  standen in der Konfiguration. Beim Speichern zur Viertelstunde gingen ihre Kennzeichen verloren
  (`optimizer`, `closedLoopHold` u. a.), die Bereinigung hielt sie dann für verbotenes Netzladen und
  löschte sie bis zum nächsten Plan. Jetzt leben Plan-Regeln nur im Speicher; für einen Neustart
  liegen sie vollständig in `optimizer-rules.json` im Datenverzeichnis und werden beim Start sofort
  wieder eingesetzt, bis der nächste Lauf neu plant. In der Konfiguration stehen nur noch Regeln,
  die jemand selbst eingestellt hat. Nebenbei entfällt das Speichern der Konfiguration zu jeder
  Viertelstunde samt Sicherungskopie.
- **Support-Tunnel überlebt einen Neustart von DVhub.** Er läuft jetzt als eigener Dienst
  (`dvhub-support-tunnel.service`) statt als Kindprozess von DVhub; vorher riss jeder
  `systemctl restart dvhub` die Verbindung des Supports ab. Im Docker-Container bleibt es beim
  Kindprozess.
- **Portal: Geräteschlüssel besser geschützt.** Das Portal speichert die Schlüssel der Anlagen nur
  noch als Prüfwert, vergleicht sie in konstanter Zeit und legt seine Dateien nur für sich lesbar ab
  (0600). Hinter dem Proxy zählt die Begrenzung der Kopplungsversuche je Absender statt für alle
  gemeinsam. Auf der Anlage ist die Kopplungsdatei mit dem Schlüssel ebenfalls nur für DVhub lesbar.
- **Support-Bundle ohne Token im Heimnetz.** Der Knopf unter Tools antwortete mit „unauthorized",
  weil das Bundle als eine von drei Stellen immer den API-Token verlangte — den hat im Browser kein
  Kunde. Support-Bundle, Datenbank-Wiederherstellung und TimescaleDB-Upgrade folgen jetzt der
  normalen Heimnetz-Regel: im Heimnetz ohne Token, von außen und in den strengeren Stufen mit.
- **Heimnetz auch über IPv6.** Wer DVhub über IPv6 erreichte (z. B. per Namen hinter einer
  Fritzbox), galt als „nicht im Heimnetz" und bekam überall „unauthorized". Als Heimnetz zählen
  jetzt auch die lokalen IPv6-Adressen (`fe80::`, `fd00::`) und das Präfix, das der Router der
  Anlage zugeteilt hat. Mit eigenen Netzen unter „Als Heimnetz zählende Netze" gilt weiter nur die
  Liste.
- **Dateiname des Support-Bundles** trägt wieder die Versionsnummer statt „objectObject".
- **Fremde Webseiten können der Anlage nichts befehlen.** Da im Heimnetz kein Token nötig ist, prüft
  DVhub bei schreibenden Aufrufen aus dem Browser, ob sie von der eigenen Oberfläche kommen. Eine
  fremde Seite, die jemand zu Hause öffnet, wird abgewiesen. Vorher griff das nur mit gefüllter
  Liste „corsAllowedOrigins". Für die Bedienung ändert sich nichts; Skripte und Home Assistant
  sind nicht betroffen.
- **EOS antwortet zwischen den Läufen wieder.** DVhub schrieb den Ladestand jede Minute in EOS'
  Messwertspeicher. EOS kürzt diesen Speicher nie und verarbeitet bei jedem Schreiben die ganze
  Reihe — nach einigen Tagen war der EOS-Prozess damit dauerhaft ausgelastet, Plan und Status
  kamen nur noch mit Zeitüberschreitung (eHive, 11.10.2026). Der Ladestand wird nicht mehr als
  Messwert geschrieben; nur der Zähler planbarer Geräte bleibt, alle 15 Minuten.
- **Prognosedaten zeigen den EOS-Fahrplan auch, während EOS rechnet.** Die Seite Einstellungen →
  Prognosedaten fragte EOS bei jedem Aufruf selbst — alle 30 Sekunden schickte sie sämtliche
  Prognosen hin und holte Plan und Lösung mit 5 Sekunden Frist. Rechnete EOS gerade oder war es
  ausgelastet, blieb der Fahrplan leer, obwohl DVhub ihn längst übernommen hatte, und die Abrufe
  bremsten EOS zusätzlich. Jetzt liest die Seite aus DVhubs zentraler Ablage: den zuletzt
  übernommenen Plan, die zuletzt abgeholte Lösung und das Ergebnis der letzten echten
  Übertragung, jeweils mit Uhrzeit. An EOS geht dafür kein Aufruf mehr.
- **EOS: Wirkungsgradkurve bei fast leerem Akku (DV-EOS rc1.19).** Kann der Akku in einem
  Zeitschritt weniger liefern als angefragt — fast leer oder an der Leistungsgrenze —, rechnete
  EOS die Umwandlung in Wechselstrom mit dem Wirkungsgrad der angefragten, höheren Last. Bei einer
  hinterlegten Wechselrichter-Kurve kam so etwas mehr Strom heraus, als der Wechselrichter bei der
  kleinen Last wirklich liefert. Jetzt gilt der Wirkungsgrad bei der tatsächlich gelieferten
  Leistung. Ohne Kurve und in allen Schritten mit voller Lieferung ändert sich nichts. Derselbe
  Fix liegt upstream in Akkudoktor-EOS #1375.
- **Nach jedem Update blieb eine lokale Änderung zurück.** `package-lock.json` nannte für DVhub
  noch Node ≥ 18, `package.json` verlangt ≥ 22. `npm install` schrieb die Datei deshalb auf der
  Anlage um; der nächste Update-Lauf musste sie erst beiseitelegen. Beide stimmen jetzt überein.

## [1.0.7] - 2026-10-08

Sammel-Release nach fünf Wochen, 220 Commits seit 1.0.6. Überblick nach Themen — die Einzelheiten
stehen in den Einträgen darunter:

- **E-Auto und Wallbox:** Wallbox nach EOS-Plan steuern über evcc, OpenEVSE oder go-e; Abfahrtszeit
  und Ladeziel; „Sofort laden“; Anstecken direkt an der Wallbox erkannt; Ladestand aus TeslaMate,
  evcc oder einem MQTT-Topic; §14a begrenzt die Wallbox; Heizstab und planbare Verbraucher.
- **EOS 0.4:** nur noch EOS 0.4 (DV-EOS `dvhub-v0.4.0rc1.18`), Läufe in fünf Schritten deutlich
  schneller bei identischem Ergebnis (Raspberry Pi 4: 136 s statt 333 s), zwei Kerne, Start zur
  Viertelstunde, sofortige Neuberechnung bei geänderter Grundlage, gemessener
  Wechselrichter-Wirkungsgrad, Netzladen, Betriebsart „Nur Netzspeicher“, Kleine Börsenautomatik
  als Rückfallebene.
- **MQTT, Home Assistant, Loxone:** Sollwerte und EOS-Plan nach außen, Profil „Universal“ für
  Messwerte aus Home Assistant/Loxone (MQTT oder HTTP-Push), MQTT-Hub steuern und debuggen,
  MQTT-Explorer hört nur bei Bedarf mit.
- **Netz und Direktvermarktung:** EEBUS-Steuerbox nach §14a (wirkt auf Speicher, Wallbox und
  Einspeisebegrenzer; Weitergabe an EEBUS-Geräte nur gegen Referenzprogramme geprüft), §14a nach BNetzA-Festlegung,
  Direktvermarkter-Schnittstelle Plexlog oder LUOX/Lumenaza, Börsenerlös je Einspeisequelle.
- **Geschwindigkeit und kleine Geräte:** Historie Jahr/Alle aus Monatsständen, weniger
  Arbeitsspeicher (jemalloc), Schonung von SD-Karte und eMMC, gestufte Log-Aufbewahrung.
- **Docker:** offizielle Images für amd64 und arm64 (`bikinibottomcapital/dvhub`,
  `bikinibottomcapital/dvhub-eos`), Container-Suite mit TimescaleDB und EOS in ≤ 704 MB.
- **Oberfläche:** Einstellungen nach Aufgabe gegliedert, Integrationen mit Liste und Mittelteil,
  Historie mit Tag/Monat/Jahr, Leitstand und Familien-Dashboard überarbeitet, eine Zeitzone für alles.
- **Betrieb:** Meldung bei verweigerter Entladung, Datenspende, Installateurs-Portal,
  Ortsnetz-Auslastung, voller Export für den Geräte-Tausch, Prüfung der Systemuhr.

### Neu

- **Meldung, wenn der Speicher trotz Sollwert nicht entlädt.** Am 07.10. gab ein Wechselrichter ab
  dem Nachmittag nichts mehr aus dem Akku ab, obwohl DVhub den Sollwert korrekt schrieb — der
  Abendverkauf fiel aus und niemand bekam es mit. Ein Wächter erkennt jetzt Netzbezug über dem
  Sollwert bei stehendem, gefülltem Akku und meldet es nach zehn Minuten per Push (Pushover,
  Telegram, ntfy) und im Protokoll (`setpoint_not_followed`, Entwarnung `setpoint_followed_again`);
  solange es anhält, erinnert er alle drei Stunden. Er meldet nur und steuert nichts. Gegen 22 Tage
  Messdaten geprüft: kein Fehlalarm. Abschaltbar über `victron.setpointWatchdog.enabled`.
- **Familien-Dashboard im Bild des Leitstands, Tablets richtig skaliert.** Farben, Karten und
  Beschriftungen wie im Leitstand (Netz pink, ein Glas, gesperrte Kartenköpfe), Zahlen mit
  Dezimalkomma, Systemschrift statt nachgeladener Google Fonts. Auf Touch-Geräten skaliert der
  Browser die Seite selbst: ein iPad 10,2" zeigt damit so viel wie ein großer Bildschirm
  (Voreinstellung automatisch, pro Gerät über die Uhr einstellbar). Vorher ließ der Zoom beim
  Verkleinern unten einen schwarzen Streifen und verschob die Flusslinien.
- **Beschriftungen der Preis-Einstellungen aus einer Quelle.** Die handgebauten Editoren holen ihre
  Beschriftungen samt Einheiten aus der zentralen Felddefinition (Beitrag von @elschman, #22, #21).

### Behoben

- **Zugangsdaten für Push-Dienste gingen als „***" verloren.** Die Oberfläche bekommt Geheimnisse
  nur maskiert. Gab es beim Speichern keinen echten Wert zum Zurückholen, blieb der Platzhalter als
  Wert in der Config stehen: die Oberfläche zeigte „gesetzt", jeder Versand scheiterte. Der
  Platzhalter wird jetzt nie mehr gespeichert, leere Felder gelten nicht als gesetzt, und schon
  gespeicherte Platzhalter werden beim Laden entfernt (die Zugangsdaten müssen dann einmal neu
  eingetragen werden).
- **Jahr im Datumsfeld nicht tippbar (#18).** Datumsfelder der PV-Anlagen, Akku-Stufen und
  Preiszeiträume wurden schon nach der ersten Ziffer des Jahres übernommen und neu gezeichnet
  („0002"). Sie werden jetzt erst beim Verlassen oder mit Enter übernommen.
- **„Version wird geprüft…" blieb stehen (#19).** In den Einstellungen wurde die Update-Prüfung nie
  von selbst ausgelöst. Sie startet jetzt, sobald die Software-Karte sichtbar wird.
- **Leitstand aufgeräumt.** Steuerungs-Karte einspaltig mit den Standardwerten nebeneinander,
  E-Auto-Karte ohne leere Fläche, Seitenname neben dem Logo nur noch bei eingeklapptem Menü,
  Zeitstempel von heute nur als Uhrzeit, Klartext statt Fehlercode beim EOS-Fahrplan; am Handy
  brechen Kartenköpfe sauber um und die Zeitachse im Preis-Diagramm ist lesbar.

### Entfernt

- **ML-Prognose-Korrektur (LightGBM) komplett entfernt.** Die Korrektur war seit Mai abgeschaltet
  und hatte keine Oberfläche mehr, lief im Hintergrund aber weiter mit: Der Standardwert
  `ml.mlEnabled` stand auf „an“, DVhub startete deshalb bei jedem Start einen dauerhaften
  Python-Prozess (`ml_server.py`). Fehlten der Python-Umgebung Pakete, stürzte er sofort ab, und das
  Protokoll lief danach mit `python_heartbeat_fail` / `python_heartbeat_kill` voll (im Feld: 225 von
  381 Einträgen in knapp drei Stunden). Entfallen sind der ML-Dienst samt Training, der dauerhafte
  Python-Prozess mit Heartbeat, die Endpunkte `/api/ml/*` und `/api/forecast/inspector/ml-correction`,
  der ausgeblendete Einstellungs-Tab „Machine Learning“, die Kurve „ML-korrigiert“ und das ML-Abzeichen
  im Leitstand sowie die Python-Pakete `lightgbm`, `scikit-learn` und `joblib`. PV-Prognose (pvlib,
  Anbieter-Ensemble) und Lastprognose (StatsForecast) arbeiten unverändert. In `/api/forecast`
  entfallen `meta.mlActive`, `meta.mlModel` und `meta.mlSanityFallback`; `rawPv` bleibt und ist
  gleich `pv`. Bestehende Konfigurationen laden weiter, die alten `ml.*`-Schlüssel der Korrektur
  werden ignoriert.
- **Update räumt die Python-Umgebung auf.** Pakete, die ein früheres Lockfile installiert hat und
  die das aktuelle nicht mehr enthält, werden beim nächsten Update aus `/opt/dvhub/forecast-venv`
  deinstalliert (bisher blieb alles liegen). Die Umgebung gehört allein DVhub; EOS hat seine eigene.
  Das Verzeichnis `/opt/dvhub/ml-models` wird nur entfernt, wenn es leer ist.

### Behoben

- **Familienseite ohne Hintergrundbild.** Die Seite lud `/assets/family-scene.png`, das im Paket nie
  enthalten war (404) — zu sehen war nur ein dunkler Verlauf. Sie zeigt jetzt dieselben Bilder wie
  der Energiefluss im Leitstand: nachts das Nachtbild, zwischen Sonnenauf- und -untergang am
  Anlagenstandort das Tagbild, weich übergeblendet.
- **Prognose-Python ohne Pakete blieb unbemerkt.** Scheiterte die Paket-Installation (im Feld auf
  einer Anlage seit Wochen: `ModuleNotFoundError: No module named 'pvlib'`), blieb eine Python-Umgebung
  ohne Pakete zurück. DVhub prüfte nur, ob der Interpreter existiert, meldete „Python vorhanden“ und
  ließ jedes Prognose-Skript in den Fehler laufen; die Installation wurde bei jedem Dienststart neu
  versucht. Jetzt: `forecast-provision.sh` prüft die Python-Version vorab (das Lockfile braucht
  Python ≥ 3.11 — Ubuntu 22.04 bringt 3.10 mit und kann die Pakete nicht installieren), probiert
  nach der Installation den Import, schreibt den Grund eines Fehlschlags nach
  `forecast-venv-status.json` im Datenverzeichnis und versucht denselben Fehlschlag frühestens nach
  24 Stunden erneut (`--force` sofort). DVhub prüft Interpreter **und** Pakete, startet ohne sie kein
  Skript mehr und meldet stattdessen `python_env_incomplete` mit den fehlenden Modulen und dem Grund
  (höchstens stündlich). Wird die Installation später fertig, greift die Python-Prognose ohne
  Neustart. PV- und Lastprognose laufen in der Zwischenzeit wie bisher über die Ersatzwege.
- **Historie am Handy breiter als der Bildschirm.** Die Inhaltsspalte war 430 statt 390 px breit;
  rechts fehlte bei allen Kacheln ein Streifen (Werte abgeschnitten).
- **Ohne EOS-Plan wird gewartet statt ersatzweise verkauft.** Lieferte EOS keinen Plan und war
  auch kein gemerkter mehr gültig, sprang bisher die eingebaute Schwellenregel ein: sie setzt in
  jeder Viertelstunde über 130 % des Durchschnittspreises „Akku ins Netz“ mit voller Leistung
  und kennt keine Reserve für die Nacht. In der Betriebsart „EOS“ gibt es diesen Ersatz nicht
  mehr. Stattdessen springt die **Kleine Börsenautomatik als Rückfallebene** ein: sie plant mit
  ihrem Suchfenster und lässt die eingestellte Reserve stehen, bis EOS wieder liefert; dann
  räumt sie ihre Regeln weg. Abschaltbar unter Betriebsart → EOS-Optimierung („Ohne EOS-Plan:
  Kleine Börsenautomatik als Ersatz“) — dann gelten ohne Plan nur die Regeln von Hand.
  Protokoll: `eos_plan_waiting`, `eos_plan_back`.
- **„Sofort laden 11 kW“ blieb bei 4,2 kW.** An der OpenEVSE hielt ein zweiter Regler einen
  eigenen Auftrag mit 6 A; bei gleicher Priorität gewinnt der ältere, DVhubs Auftrag blieb
  wirkungslos. DVhub liest die Aufträge der Box jetzt mit und sagt es deutlich: im
  Wallbox-Status („Ein anderer Regler hält … 6 A“) und im Protokoll. Außerdem meinen
  Nennleistungen jetzt ganze Ampere: 11 kW an 3 × 230 V sind rechnerisch 15,94 A und ergeben
  16 A statt wie bisher abgeschnitten 15 A (10,35 kW).
- **§14a begrenzt die Wallbox auch ohne EOS-Steuerung.** Eine direkt angebundene Wallbox
  (OpenEVSE, go-e) zählte nur dann als steuerbare Verbrauchseinrichtung, wenn „E-Auto in EOS
  mitoptimieren“ und die Wallbox-Steuerung an waren. Jetzt zählt sie, sobald sie eingerichtet
  ist: bei einer Begrenzung des Netzbetreibers deckelt DVhub sie auf ihren Anteil (oder stoppt,
  wenn der unter dem Mindeststrom liegt) und gibt sie danach wieder frei.
- **„EOS deaktiviert“, obwohl EOS lief.** Die Ansicht Prognose-Daten meldete „EOS-Service
  deaktiviert oder nicht erreichbar“, sobald EOS während einer Rechnung nicht antwortete.
  Jetzt unterscheidet sie: „eingeschaltet, antwortet gerade nicht — DVhub fährt den letzten Plan
  weiter“ gegenüber „ausgeschaltet“ (mit Weg zum Betriebsart-Schalter).
- **Leitstand: Prognose-Zeile lief aus der Karte.** Die Aufschlüsselung neben PV-Tagesprognose,
  erwartetem Verbrauch und Überschuss stand in einer Zeile und ragte bei fast jeder
  Bildschirmbreite (1024 bis 1600 px und am Handy) bis zu 200 px über den Kartenrand. Sie steht
  jetzt unter dem Wert und bricht um.
- **Status, Prognose-Daten, EOS-Daten und VPN im selben Bild wie die übrigen Einstellungen.** Über
  dem ersten Buchstaben jeder Kartenüberschrift lag ein Farbpunkt, der Inhalt war 24 px tiefer
  eingerückt als die Überschrift, Schalter waren zu breiten Balken gezogen, Ankreuzlisten
  erschienen als Striche, und Karten wurden paarweise auf gleiche Höhe gestreckt (große leere
  Flächen). Jetzt: eine gemeinsame Kante mit Trennlinie unter der Überschrift, Schalter in fester
  Größe, Bezeichnung und Feld in festen Spalten, Prüfkacheln mit Bezeichnung über dem Wert,
  Datei-Auswahl im Knopf-Stil. Der leere Zustand der Installateur-Liste nahm 220 px ein und
  stand in Festbreitenschrift.
- **Speichern der Einstellungen schreibt nur noch, was geändert wurde.** Ein leeres Feld, für das
  nie etwas gespeichert war, wurde beim Speichern als „leer“ in die Konfiguration geschrieben —
  bei manchen Feldern ist das etwas anderes als der Standard (0 statt 100 W Puffer, leere statt
  der üblichen Freigabe-Liste). Solche Felder bleiben jetzt ungesetzt, der Standard gilt weiter.
  Der Zähler „Felder geändert“ zählte sie mit (33 nach einem einzigen Klick) und stimmt nun.
  Einstellungsseite, Status und VPN laufen auf Handy und Tablet nicht mehr seitlich aus dem Bild.
- **Kleine Börsenautomatik: Reserve 0 % ließ sich im Leitstand nicht speichern** — die Karte
  machte daraus 30 %. Das Feld „Aggressiver Preisaufschlag (%)“ ist aus den Einstellungen
  entfernt: es hatte nie eine Wirkung.
- **Eine Zeitzone für alles.** Die Einstellung „Zeitzone“ (System → Zeitzone & Regeltakt) gilt
  jetzt überall. Bisher rechneten etliche Stellen mit der Zeitzone des Betriebssystems —
  Tagesgrenzen beim Abruf der Börsenpreise, die Mehrtages-Logik, das Familien-Dashboard,
  Ruhezeiten der Benachrichtigungen, die Backup-Uhrzeit. Stand das System auf UTC (frisch
  aufgesetztes Linux), lagen sie im Sommer zwei Stunden daneben, obwohl die Einstellung
  stimmte. DVhub stellt die Uhr des Prozesses nun selbst auf die eingestellte Zeitzone. Das
  getrennte Feld „EPEX Zeitzone“ entfällt, Börsenpreise und EOS folgen derselben Einstellung.
- **EOS-Plan übersteht einen Neustart von DVhub.** DVhub fährt den letzten EOS-Plan weiter,
  wenn EOS gerade nichts liefert — gemerkt war er aber nur im Arbeitsspeicher. Nach einem
  Neustart (Update) war er vergessen, und solange EOS mitten in einer Rechnung nicht antwortete,
  übernahm der interne Optimierer (eHive am 06.10.: 20 Minuten). Der Plan liegt jetzt zusätzlich
  im Datenverzeichnis und gilt nach dem Neustart weiter, bis EOS den nächsten liefert.
- **Geräte-Tausch nimmt Datenspende, Fernzugang und Ortsnetz eins zu eins mit.** Beim Umzug auf
  eine neue Box (Voll-Backup mit Passwort, Antwort „Geräte-Tausch“) blieben die Schalter für
  Datenspende und Installateur-Fernzugang bisher auf dem Stand der neuen Box, also aus — obwohl
  die Kopplungs-Dateien mit umgezogen sind. Jetzt kommen sie aus der Sicherung. Wer nur
  Einstellungen kopiert, behält wie bisher die Schalter der Zielbox. Außerdem ändert das
  Speichern der Einstellungsseite den Ortsnetz-Schalter nicht mehr: ein älterer Entwurf der
  Seite konnte ihn zurückschalten.
- **PV-Strings: Einstellungen erscheinen sofort.** Auf kleinen Boards blieb die Liste der
  Strings 45–50 Sekunden leer und sah aus, als seien keine Strings eingerichtet (eHive). DVhub
  hat für die Tageserträge bei jedem der rund 64 000 Messwerte einen neuen
  Zeitzonen-Formatierer gebaut; jetzt gibt es einen je Zeitzone, und der Kalendertag wird je
  Viertelstunde nur einmal bestimmt. Zusätzlich wartet die Anzeige nicht mehr auf das Zählen
  der Abdeckung über die ganze Historie: das läuft einmal im Hintergrund („Abdeckung wird
  berechnet …“) und wird danach nur um die letzten drei Tage ergänzt. Abgeschlossene Tage
  der Ertragsbalken werden gemerkt, gelesen werden nur noch gestern und heute.

### Neu

- **Historie: Tag, Monat und Jahr einzeln wählbar; Kacheln im Bild der Einstellungen.** Neben dem
  Kalender stehen drei Auswahlfelder — so springt man direkt zum selben Tag im Vorjahr oder in
  einen anderen Monat. Je nach Ansicht sind nur die passenden aktiv (Monatsansicht: Monat und
  Jahr). Die Kacheln haben Überschrift mit Trennlinie und Text in der Lese-Schrift statt
  Festbreite; die Farbe je Kachel bleibt. Jede Kachel ist so hoch wie ihr Inhalt, die lange
  Energiebilanz belegt zwei Zeilen statt eine Lücke aufzureißen.
- **Planbare Verbraucher als eigene Integration.** Geschirrspüler, Heizstab und andere Geräte, die
  DVhub mitplant, standen bisher als Abschnitt unten in der Shelly-Ansicht. Jetzt gibt es dafür
  den eigenen Eintrag „Planbare Verbraucher“ in der Integrationsliste, mit eigener Kachel
  (Anzahl Geräte, zeitlich verschiebbar / stufenlos, ob EOS mitplant) und eigener
  Einstellungsansicht. Die Shelly-Ansicht zeigt nur noch die Shelly-Geräte. An den
  gespeicherten Geräten ändert sich nichts.
- **EOS rechnet sofort neu, wenn sich die Grundlage ändert.** Bisher löste nur das An- und
  Abstecken des Autos (und Änderungen an Geräten und Auto-Zielen) einen Sofort-Lauf aus. Jetzt
  auch jede gespeicherte Einstellung, die in den Plan eingeht: Akku-Grenzen, Strompreise,
  Netzladen/-entladen, Wallbox, PV-Größe, §14a. Reine Takt- und Anzeigewerte lösen keinen aus.
- **Energiefluss: Zahlen zählen statt zu springen.** Im Leitstand und auf der Familienseite laufen
  die Werte für PV, Akku, Haus, Netz und die Tagesbilanz in knapp einer Sekunde zum neuen Stand
  — auch durch die Null, wenn das Netz von Einspeisung auf Bezug dreht. Aufteilung und
  Teilchenströme laufen mit. Mit der Systemeinstellung „Bewegung reduzieren“ wird wie bisher
  direkt umgeschaltet.
- **Kleine Börsenautomatik rechnet mit dem gemessenen Wirkungsgrad.** Sobald DVhub den
  Wechselrichter vermessen hat, gilt für die Automatik derselbe Wirkungsgrad Akku → Netz wie
  für EOS (Entlade-Wirkungsgrad des Akkus × gemessene Kennlinie). Das eigene Feld der Automatik
  erscheint nur noch, solange keine Messung vorliegt.
- **Ladestand-Grenzen an einer Stelle erklärt.** „Meine Anlage → Akku-Grenzen“ zeigt jetzt beide
  allgemeinen Untergrenzen nebeneinander — „Untergrenze Sicherheit“ (bisher „Min. SoC /
  Entlade-Floor“) und „Untergrenze bei dauerhafter Handsteuerung“ (bisher „Persistenter Override
  SoC-Floor“ unter Zeitplan) — und beschreibt, wie sie mit dem Mindest-Ladestand im
  Wechselrichter und der Reserve der Kleinen Börsenautomatik zusammenhängen.
- **Integrations-Ansichten vereinheitlicht.** Eingabefelder überall gleich hoch (vorher 24 bis
  40 px), Schalter als Pillen wie in den Einstellungen, Zwischenüberschriften mit Trennlinie,
  Hinweise in einer Schrift. EEBUS und §14a verweisen in beide Richtungen: Kopplung, Geräte
  und Zustand unter Integrationen, Grenzwerte und Aufteilung unter Einstellungen → Netz & Recht.
  Die Voreinstellungen zum Fern-Support stehen jetzt bei den Freigaben statt unter System.
- **Akku-Werte der Anlage gelten für alles.** Kapazität und Entladeleistung unter „Meine Anlage →
  Akku-Grenzen“ gelten jetzt auch für die Kleine Börsenautomatik; ihre eigenen Felder dafür
  entfallen in Einstellungen und Leitstand (im Leitstand werden die Anlagenwerte angezeigt).
  Verkauft wird höchstens mit der kleineren aus Entladeleistung und Wechselrichterleistung.
  Anlagen, bei denen unter „Meine Anlage“ nichts eingetragen ist, rechnen unverändert mit den
  bisherigen Werten der Automatik.
- **Lizenzstufe für reine Netzspeicher.** In der Betriebsart „Nur Netzspeicher“ zählt die Leistung
  des Akku-Wechselrichters in kW wie kWp. Bisher fiel ein Speicher ohne PV mit 0 kWp immer in
  die kleinste Stufe. Für Anlagen mit PV bleibt die PV-Größe das Maß.
- **Integrationen im Bild der Einstellungen.** Die Liste links ist eine Navigationskarte mit
  Suche, der gewählte Eintrag sieht aus wie ein aktiver Reiter, die Karten in der Mitte haben
  Überschrift und Trennlinie wie dort. Die Farbe je Integration bleibt (Logo, Kante am gewählten
  Eintrag, Linie über der Kachel). Erfolgsmeldungen („✓ …“) sind grün statt rot.
- **Sicherheitspuffer der Prognose-Anpassung einstellbar.** Die Kleine Börsenautomatik ließ bei
  „Reserve nach Prognose anpassen“ fest 1,5 kWh zusätzlich im Akku — für einen 10-kWh-Akku
  etwas anderes als für einen mit 60 kWh. Der Wert steht jetzt im Abschnitt „Reserve“
  (Einstellungen und Leitstand), sobald die Prognose-Anpassung an ist. Standard bleibt 1,5 kWh.
- **Einstellungen: Karten offen, Status aufgeräumt, neuer Bereich „Freigaben“.** Die Karten eines
  Bereichs stehen beim ersten Öffnen aufgeklappt; nur „Erweitert“ bleibt zu. Die Sammelseite
  „Status“ ist aufgeteilt: Zugangstoken, Konfiguration sichern & einspielen, Updates, Neustart,
  Historie importieren und Diagnose-Paket stehen unter **System → Werkzeuge**;
  Installateurs-Portal, Fern-Support, Datenspende, Ortsnetz-Auslastung und der Eingang für Home
  Assistant / Loxone im neuen Bereich **Freigaben**. „Status“ zeigt nur noch den Zustand:
  Prüfungen, API, DV-Signale, Modbus, Zeitplan.
- **Standort nur noch einmal.** Der Standort unter „Meine Anlage“ gilt auch für die Kleine
  Börsenautomatik (Sonnenauf- und -untergang); ihre eigenen Standort-Felder erscheinen nur noch,
  solange der Anlagen-Standort fehlt. Wer die Kleine Börsenautomatik zum ersten Mal einschaltet,
  bekommt Akku-Kapazität und Entladeleistung aus „Meine Anlage“ vorgeschlagen statt der
  Werkswerte (30 kWh, 12 kW). Bereits gespeicherte Werte bleiben unverändert.
- **Betriebsart-Schalter mit drei Stellungen: Aus · Kleine Börsenautomatik · EOS.** Oben im
  Bereich „Betriebsart“ steht ein Schieber statt zweier unabhängiger Schalter („Optimierung
  aktiv“, „Kleine Börsenautomatik aktiv“), die sich auch widersprechen konnten. Ein Satz
  darunter sagt, was die gewählte Art tut. Die Karten der gewählten Betriebsart sind
  hervorgehoben und aufgeklappt („aktiv“), die der anderen abgeblendet („nur bei …“), aber
  weiter einsehbar. Die bisherige Karte „Optimierung“ heißt „EOS-Optimierung“ und enthält nur
  noch EOS-Werte. Die Stellung „EOS“ schaltet die Optimierung ein und wählt EOS als Planer.
  Im Leitstand lässt sich die Kleine Börsenautomatik nicht mehr zusätzlich einschalten, solange
  die Optimierung läuft; der Hinweis dort führt zum Schalter.
- **Einstellungen nach Aufgabe gegliedert.** Statt der Reiter Anlage / Steuerung / Preise (allein
  „Steuerung“ hatte 69 Felder in 15 Gruppen) gibt es sieben Bereiche: **Meine Anlage ·
  Strompreise · Betriebsart · Geräte · Netz & Recht · Prognosen · System**. Jeder Bereich zeigt
  zuerst das Nötige; selten gebrauchte Feineinstellungen und Beta-Funktionen liegen eingeklappt
  unter „Erweitert“. Neu ist die **Suche** oben in der Seitenleiste: Stichwort eingeben, Treffer
  anklicken, die Seite springt zum Feld und hebt es hervor. §14a, EEBUS, Nulleinspeisung und die
  Zugangs-Einstellungen sind jetzt auch auf der Einstellungsseite erreichbar (bisher nur über
  Einrichtung bzw. Integrationen). Status, Prognose-Daten, EOS-Daten und VPN stehen darunter
  als „Diagnose & Dienste“. An den gespeicherten Werten ändert sich nichts; alte Sprungmarken
  führen auf den passenden neuen Bereich.
- **Kleine Börsenautomatik: klare Gliederung, Reserve auf einen Blick.** In den Einstellungen
  stand alles in einem Block mit 15 Feldern; wo die Reserve über Nacht eingestellt wird und ob
  die Automatik sie verkauft, war nicht zu erkennen. Jetzt fünf Abschnitte: Ein/Aus &
  Zeitfenster · **Reserve (wird nicht verkauft)** · Akku & Leistung · Standort · Erweitert. Die
  Reserve heißt „Reserve am Abend (% Ladestand)“ statt „Automatik Minimum-SOC“, der
  Prognose-Schalter „Reserve nach Prognose anpassen“; beide Texte sagen, was verkauft
  wird und was stehen bleibt. Die Karte im Leitstand hat dieselben Abschnitte, den
  Prognose-Schalter (bisher nur in den Einstellungen) und einen Satz in Klartext: bis zu welchem
  Ladestand verkauft wird, wohin die Grenze über Nacht sinkt und was der letzte Plan daraus
  gemacht hat.
- **Einstellungen unterscheiden „Optimierung an“ und „aus“.** Ist die Optimierung (EOS) aktiv,
  plant sie Verkauf und Reserve selbst — von der Kleinen Börsenautomatik steht dann zunächst
  nur der Ein/Aus-Schalter da. Wer sie einschaltet, bekommt sofort alle ihre Abschnitte zum
  Einstellen; ausgeblendete Werte bleiben gespeichert. Ist die Optimierung aus, erscheinen die
  Abschnitte immer. Im Leitstand steht derselbe Hinweis.
- **Betriebsart „Nur Netzspeicher“ (Graustrom-Arbitrage).** Für einen Speicher ohne PV-Anlage
  und ohne Hausverbrauch hinter einem einzigen Zähler, der nur aus dem Netz lädt und nur ins
  Netz einspeist (Einstellungen → Netz & Recht → Rechtliche Schalter). EOS bekommt dann PV = 0 als
  Reihe — ohne PV-Reihe rechnet EOS nicht — und als Verbrauch nur den Ruhebedarf der Anlage.
  Den Ruhebedarf nimmt DVhub aus dem Netzzähler in den Minuten, in denen der Akku ruht (Median,
  bis genug Werte da sind 100 W); ein fester Wert lässt sich eintragen. Netzladen hängt in
  dieser Betriebsart allein am Schalter „Netzladen erlaubt“, ohne MiSpeL-Bedingung.
- **EOS-Netzladen wird ausgeführt.** Plant EOS das Laden aus dem Netz, stellt DVhub den
  geplanten Netzbezug jetzt als Sollwert (im Plan: „Akku lädt aus dem Netz“). Bisher wurde ein
  solcher Slot nie gestellt. Voraussetzung ist dieselbe wie für die Planung: „Netzladen
  erlaubt“, bei Anlagen mit PV zusätzlich die MiSpeL-Pauschal- oder Abgrenzungsoption. Eine
  §14a-Begrenzung des Netzbetreibers kappt den Bezug wie bisher an der Ausführung. Anlagen
  ohne diese Erlaubnis verhalten sich unverändert.
- **Integrationen: Liste links, Einstellungen in der Mitte.** Für die inzwischen 15 Integrationen
  war das Kachelraster zu eng. Auf breiten Bildschirmen (ab 1000 px) steht links eine kompakte
  Liste mit Status, in der Mitte die Kachel der gewählten Integration und direkt darunter ihre
  Einstellungen — das, was bisher rechts als Seitenleiste aufging. Die Auswahl steht in der
  Adresse (`#schlüssel`) und bleibt beim Neuladen erhalten; die MQTT-Kacheln sind ein eigener
  Eintrag in der Liste. Auf dem Handy bleibt es bei Kacheln mit Seitenleiste. Im
  Wallbox-Bereich erscheint „Bei Stopp“ nur noch mit evcc.
- **E-Auto: Einstellungen je Wallbox-Typ, Ladestand aus wählbarer Quelle.** Die evcc-Felder
  („evcc-Ladepunkt“, „evcc-Modus bei Stopp“) erscheinen nur noch, wenn unter Integrationen evcc
  als Wallbox gewählt ist; der Schalter heißt jetzt „Wallbox nach EOS-Plan steuern“ und gilt
  für evcc, OpenEVSE und go-e. Neu: „Ladestand des Autos von“ — automatisch (TeslaMate, sonst
  evcc, sonst MQTT), TeslaMate, evcc oder ein frei wählbares MQTT-Topic. Über MQTT lässt sich
  jede Marke anbinden, z. B. aus Home Assistant; das Topic darf eine Zahl oder ein JSON-Objekt
  mit Feldname liefern. Optional ein zweites Topic für „angesteckt“, falls weder Wallbox noch
  evcc das melden. Bisher gab es ohne Tesla und ohne evcc keinen Ladestand, und EOS konnte das
  Auto dann nicht planen.
- **EOS-Läufe weitere 5–9 % schneller bei identischem Ergebnis (DV-EOS rc1.18).** Vier
  Kleinteile rund um die Simulation, einzeln und zusammen gemessen (Mac, 36 h, 1–3 Kerne, mit
  und ohne Auto): Steuergrößen je Slot aus einer Nachschlagetabelle (2–3 %), Auto-Korrektur
  erst nach der Prüfung, ob das Auto irgendwo voll ist (4–5 % mit Auto), weniger Aufrufe je
  Slot (1–2 %), restliche Grenzwerte der Slot-Verarbeitung als Bedingungen (rund 1 %). Überall
  dieselbe Bilanz. Raspberry Pi 4: 136 s statt 145 s (2 Kerne), 107 s statt 116 s (3 Kerne) —
  seit rc1.11 insgesamt 136 s statt 333 s.
- **EOS-Läufe weitere 10–16 % schneller bei identischem Ergebnis (DV-EOS rc1.17).** Drei
  Stellen, jede einzeln gemessen (Mac, 36 h, 1–3 Kerne, mit und ohne Auto): der Restwert des
  Speichers wird je Kandidat nur noch als Betrag berechnet, der Bericht dazu nur für die
  fertige Lösung (5–8 %); Gerätestarts und Lastkurven werden je Kombination einmal berechnet
  (2–4 %); das Entladen eines Slots wird in einem Zug gerechnet (2–3 %). Überall dieselbe
  Bilanz, beide Referenz-Eingaben aus dem EOS-Repo Byte für Byte gleich. Raspberry Pi 4:
  145 s statt 174 s (2 Kerne), 116 s statt 134 s (3 Kerne); eHive ohne Lüfter (gedrosselt,
  ohne Geräte): 384–416 s statt 447–504 s.
- **EOS-Läufe weitere 11–20 % schneller bei identischem Ergebnis (DV-EOS rc1.16).** Sechs
  Stellen im Rechenkern, jede einzeln gemessen (Mac, 36 h Steuerhorizont, 1–3 Kerne, mit und
  ohne Auto): Entlade-Freigabe zuerst prüfen und Entlade-Buchführung in einfachen Zahlen
  (7–9 %), Lade-Buchführung in einfachen Zahlen und vorsortierte Ladestufen (3–5 %),
  Gerätelasten einmal je Kandidat summieren (3–5 %), Verschiebe-Ziele der Mutation einmal je
  Lauf (bis 6 % bei 3 Kernen), Wirkungsgradkurve per binärer Suche und Horizont-Ende einmal je
  Lauf (je 1–3 %). Alle Läufe der Messreihe liefern dieselbe Bilanz, beide Referenz-Eingaben
  aus dem EOS-Repo bei 400 Generationen eine Byte für Byte gleiche Lösung. eHive live
  (2 Geräte, 3 Kerne, 24 h + Ausblick): 300–313 s statt 371–388 s; Raspberry Pi 4: 174 s statt
  197 s (2 Kerne), 134 s statt 150 s (3 Kerne).
- **EOS-Läufe nochmals rund 30 % schneller bei identischem Ergebnis (DV-EOS rc1.15).** Vier
  Stellen im Rechenkern: (1) der Vergleichsschlüssel je Kandidat wird in C geprüft und ohne
  Kopie gebildet; (2) die Eigenverbrauchs-Tabelle hat einen eigenen schlanken
  Zwischenspeicher je Lauf (vorher gemeinsamer Speicher mit nur 100 Plätzen, 18 % Fehlgriffe);
  (3) die Slot-Schleife der Simulation rechnet mit einfachen Zahlen statt mit
  NumPy-Einzelzugriffen und überspringt Laden/Einspeisen in Slots ohne PV-Überschuss;
  (4) gleiche Kandidaten innerhalb einer Generation werden auch ohne Fitness-Cache nur einmal
  gerechnet (kostet keinen Speicher; der Cache bräuchte 85–95 MB). Beide Referenz-Eingaben aus
  dem EOS-Repo liefern bei 400 Generationen eine Byte für Byte gleiche Lösung. eHive live
  (Auto + 2 Geräte, 3 Kerne): 269–294 s statt 408–437 s; Raspberry Pi 4: 197 s statt 233 s
  (2 Kerne), 150 s statt 170 s (3 Kerne).
- **EOS-Läufe 30–45 % schneller bei identischem Ergebnis (DV-EOS rc1.13).** Die
  Lastverteilung der Eigenverbrauchs-Tabelle wird je Lastwert nur einmal berechnet, und
  Nachkommen entstehen ohne `deepcopy`. Beide Referenz-Eingaben aus dem EOS-Repo liefern
  bei 400 Generationen eine identische Lösung. eHive (Auto + 2 Geräte, 3 Kerne): 461 s
  statt 707–916 s; Raspberry Pi 4 (2 Kerne): 233 s statt 333 s.
- **Heizstab in der EOS-Planung berücksichtigt.** EOS kann neben dem Akku nur ein stufenlos
  regelbares Gerät planen (das Auto); der Heizstab wird weiter von DVhub nach Überschuss
  geregelt. Neu: sein erwarteter Verbrauch (Tagesmenge = `capacityWh`, heute abzüglich der
  schon gelieferten Energie) geht als Last in die Prognose für EOS — in den Stunden mit
  PV-Überschuss, die mit dem niedrigsten Einspeisewert zuerst. EOS verplant denselben
  Überschuss damit nicht mehr doppelt. Abschaltbar: `optimizer.heaterLoadReservation: false`
  oder je Gerät `plan.reserveInForecast: false`.
- **Historie Jahr/Alle aus vorberechneten Monatsständen.** Nach jedem abgeschlossenen Monat
  wird der Rechenstand gesondert abgelegt (`history_summary_cache`); ein Aufruf rechnet nur
  noch die Monate danach. Ein Prüfwert über Rohdaten, Preise, Tarife, Monatsmarktwerte und
  Programmversion entscheidet, ab welchem Monat neu aus den Rohdaten gerechnet wird. Die
  Rohdaten bleiben unverändert; das Ergebnis ist bitgleich zur Rechnung ohne Ablage.
- **MQTT-Explorer hört nur noch bei Bedarf mit.** Das Abo auf alle Topics (`#`) lief
  dauerhaft und war der größte Posten der Leerlauf-CPU. Jetzt wird es beim Öffnen des
  Inspektors bzw. Geräte-Editors gesetzt und 10 Minuten nach dem letzten Abruf beendet.
  Datenverbindungen (Victron-MQTT, Geräte, Kacheln, TeslaMate, Befehle) sind nicht betroffen.
- **Prüfung der Systemuhr.** DVhub fragt stündlich einen Zeitserver ab (stellt nichts),
  zeigt die Abweichung im Status (`clock`) und warnt im Protokoll ab 2 s. Ein Container kann
  die Uhr nicht stellen — der Abgleich ist Sache des Betriebssystems (`clockCheck`).

- **EOS-Läufe starten zur vollen Viertelstunde (DV-EOS rc1.11).** Bisher begann ein Lauf
  15 Minuten nach dem Ende des vorigen, die Starts wanderten gegen die Uhr. Jetzt startet
  EOS bei :00, :15, :30, :45, passend zu den Börsen-Slots; dauert ein Lauf länger als der
  Takt, startet der nächste zur nächsten Viertelstunde nach seinem Ende. Abschaltbar über
  `optimizer.eosStartAfterPreviousRun`.

- **EOS-Warmstart bleibt erhalten, wenn DVhub den Steuerhorizont ändert (DV-EOS rc1.10).**
  DVhub kürzt den Horizont stündlich auf die bekannten Preise; EOS verwarf den
  Vorgängerplan dann wegen der anderen Länge und startete ohne Warmstart. Jetzt wird er
  verschoben und auf die neue Länge gebracht (eHive: 10 Warmstarts + 50 Varianten statt 0).
- **EOS meldet fertige Pläne (Push statt Abfrage, DV-EOS rc1.9).** EOS ruft nach jedem
  Lauf `POST /api/eos/solution-ready` auf (nur von der Box selbst); DVhub holt den Plan
  sofort und übernimmt ihn. Solange Meldungen kommen, fragt DVhub nur noch alle 10 min
  nach statt jede Minute. Je DVhub-Lauf wird die EOS-Lösung nur noch einmal geholt
  (vorher 3–4 Mal). DVhub trägt die Adresse selbst ein, wenn EOS auf derselben Box läuft.
- **Leitstand: DV-EOS-Fahrplan aus dem Plan, den DVhub schon hat** (`/api/eos/plan`).
  Kein Live-Aufruf an EOS und kein Prognose-Push mehr beim Anschauen (vorher 6–15 s auf
  dem eHive). Nach einem EOS-Neustart bleibt der letzte Plan sichtbar („EOS rechnet neu“).
- **EOS-Fitness-Cache einstellbar** (`optimizer.eosFitnessCacheMaxEntries`, 0 = aus wie
  bisher).

- **EOS rechnet mit zwei Kernen (DV-EOS rc1.8).** Die Bewertung der Kandidaten läuft
  in bis zu zwei Prozessen; ein Kern bleibt immer frei (2 Kerne → 1, ab 3 Kernen → 2).
  eHive One (4× Cortex-A55, 300×200): Lauf 460 s statt 703 s, Spitze 224 MB. Ab rc1.10
  sind die Rechenprozesse auf die letzten Kerne gepinnt; der EOS-Server bleibt frei
  und antwortet auch während eines Laufs (10–110 ms). Der Container hat deshalb kein
  CPU-Kontingent mehr (`EOS_CPUS=0`, vorher 1), dafür eine niedrigere CPU-Gewichtung; `EOS_MEM_LIMIT` 320 MB. rc1.7 friert zudem die Einstellungen je
  Lauf ein (Horizont-Änderung mitten im Lauf führte zu `IndexError`).

- **RAM-Stufen entfernt.** DVhub schaltet keine Funktionen mehr nach Speichergröße
  ab. EOS-Pläne werden jetzt auch auf Boxen mit 1 GB RAM übernommen (vorher rechnete
  EOS dort, DVhub nutzte den Plan aber nie). Python-Prognosemodule hängen nur noch an
  ihren Schaltern und an einer installierten Python-Umgebung; die Einstellungen zeigen
  sie unter „Prognose-Module“. Der interne Optimierer nutzt bei „auto“ MILP mit
  Heuristik als Rückfall.
- **§14a: Aufteilung und Mindestleistung nach BNetzA-Festlegung** ([docs/EEBUS.md](docs/EEBUS.md)).
  DVhub berechnet die Mindestleistung Pmin,14a nach Anlage 1 Ziffer 4.5.2 (Gleichzeitigkeitsfaktor,
  Sonderfall Wärmepumpe/Klima über 11 kW) aus Wallbox, Speicher, EEBUS-Geräten und Geräten von Hand.
  Vorgaben kommen von der EEBUS-Steuerbox oder dem Relais einer FNN-Steuerbox (MQTT). Das Budget
  (Grenze + PV-Überschuss) geht nach Vorrang oder anteilig an Wärmepumpe, Wallbox und Speicher; der
  Speicher lädt jetzt bis zu seinem Anteil aus dem Netz statt gar nicht. Integrationen → §14a zeigt
  Rechenweg und Geräteliste; Leitstand und Installateurportal zeigen, welche Steuerungen und
  Abregelungen gelten (DV, §51, Einspeisegrenze, §14a, §9).
- **EEBUS: §14a-Steuerbox und EEBUS-Geräte** ([docs/EEBUS.md](docs/EEBUS.md)).
  DVhub nimmt Leistungsgrenzen der Steuerbox des Netzbetreibers an (LPC/LPP mit
  den EEBUS-Zuständen inkl. Failsafe nach 120 s ohne Heartbeat), meldet den
  Netzanschlusspunkt (MGCP) und setzt die Grenzen um: Akku lädt nicht aus dem
  Netz, Wallbox und EEBUS-Wärmepumpen teilen sich die Bezugsgrenze, die
  Einspeisegrenze geht an den Einspeisebegrenzer. EEBUS-Geräte werden begrenzt
  und gemessen, angekündigte Verdichterläufe in die günstigste Zeit gelegt.
  Hilfsprozess dvhub-eebus auf Basis von openeebus (NIBE), ~13 MB RAM; Kopplung
  unter Integrationen → EEBUS. Drei Fehler in openeebus behoben und als Pull
  Requests gemeldet.
  Der Leitstand zeigt in der Karte „§14a / §9 · EEBUS“ Steuerbox, Bezugs- und
  Einspeisegrenze und ihre Umsetzung; jeder Schreibversuch der Steuerbox steht
  im Protokoll, abgelehnte als Warnung. Eine neu gekoppelte Steuerbox erbt keine
  Failsafe-Werte der vorherigen.

- **Direktvermarkter-Schnittstelle umschaltbar: Plexlog oder LUOX/Lumenaza.**
  Einstellungen → System → „Direktvermarkter-Schnittstelle" (`dvInterface.profile`,
  Standard `plexlog` = unverändert). Das LUOX-Profil folgt der offiziellen
  Registerbelegung vom 02.06.2026: getrennte Input-/Holding-Register,
  Einspeisung (i32), Produktion (u32), Netzbetreiber-Vorgabe (immer 100 %),
  Referenzleistung (aus den kWp der PV-Anlagen oder fest eingestellt),
  Vorgabe 0–100 % und Watchdog: 15 min ohne Schreibvorgang → wieder 100 %.
  Teilvorgaben (1–99 %) begrenzen die Einspeisung über Victron
  `MaxFeedInPower` (Reg. 2706); der Wert davor wird gesichert und danach
  zurückgeschrieben. Ohne Begrenzer oder bei Schreibfehlern regelt DVhub
  sicherheitshalber ganz ab. Wirkt ohne Neustart.

### Geändert

- **DV-EOS rc1.6:** Die SciPy-freie Eigenverbrauchstabelle ist in EOS jetzt ein
  Schalter (`optimization.self_consumption_interpolator`, Standard `scipy`, wie
  im Upstream-PR #1378). DVhub setzt ihn automatisch auf `numpy`, sobald EOS den
  Schalter kennt — gleiche Werte, ~35 MB weniger nach dem ersten Lauf.

- **Nur noch EOS 0.4.** Der Installer liefert DV-EOS `dvhub-v0.4.0rc1.3` aus
  (wie das Docker-Image); Boxen mit dem 0.3-Fork wechseln beim nächsten Update
  automatisch, EOS-Daten und -Konfiguration werden vorher gesichert. Findet
  DVhub ein älteres EOS, schreibt es nichts mehr hinein und meldet „EOS-Version
  wird nicht mehr unterstützt“. EOS läuft mit niedriger Priorität und höchstens
  (Kerne − 1) Kernen.
- **Zentraler EOS-Monitor** (`/api/eos/status`): ein Punkt für „läuft EOS?“
  (`up` / `busy` = rechnet / `down`) und den letzten Plan; Kacheln, Inspector,
  Neustart-Wache und Bridges fragen EOS nicht mehr jeweils selbst.
- **Wechselrichter-Wirkungsgrad wird autonom gemessen und an EOS gegeben.**
  Aus den eigenen 5-s-Messwerten entsteht je Lastbereich (18 Bereiche) ein
  Tageswert; daraus rechnet DVhub die lastabhängige Kurve über 180 Tage —
  nur alle 30 Tage neu (feste Perioden ab 01.01.2026), deterministisch:
  gleiche Daten ergeben bitgleich dieselbe Kurve (Prüfsumme). Freigabe erst
  nach 14 Tagen Betrieb. EOS bekommt den Mittelwert als `dc_to_ac_efficiency`
  und — sobald EOS die Kurve kennt (Akkudoktor-EOS PR #1375) — die Kurve selbst.
  `GET /api/inverter-efficiency/curve`; abschaltbar mit
  `optimizer.inverterEfficiencyAuto: false`.
- **EOS-Quelle als Parameter** (`EOS_REPO`/`EOS_TAG`, `EOS_REPO_URL`/`EOS_PIN`):
  der Umstieg auf ein offizielles Akkudoktor-EOS-Release ist eine Pin-Änderung.
- **Voller Export für den Geräte-Tausch.** Der passwortgeschützte Export trägt
  jetzt auch API-Token, Lizenz, Geräte-Kennung, Datenspende-Schlüssel,
  Installateur-Portal-Kopplung, Support-Schlüssel, HTTPS-Zertifikat und
  VPN-Profile (u. a. Direktvermarkter). Der Import fragt „Geräte-Tausch?“ und
  übernimmt sie nur dann. Zusammen mit dem Datenbank-Backup ist ein Ersatzgerät
  ohne Neueinrichtung betriebsbereit (Prod → Container durchgetestet).

- **Gestufte Log-Aufbewahrung** (bisher wuchsen die Log-Tabellen unbegrenzt,
  prod 1,2 GB nach 7 Monaten): Seltenes (Abregelung, Steuerung an/aus,
  Schreibfehler, Negativpreis-Schutz, Einstellungen, Lizenz, Restore,
  Rechtsfreigaben) bleibt für immer; Sollwert-Befehle nach 60 Tagen als
  15-min-Werte, Rauschen als Tageszähler — beides für immer. Fehler: ohne
  Installateur-Portal 60 Tage voll, dann Episoden (Beginn, Ende, Anzahl, erste
  Meldung); mit Portal lokal 24 h voll + 7 Tage 15-min-Bündel, dauerhaft im
  Portal. Optimierer-Reihen nach 60 Tagen nur der letzte Lauf je Tag.
- **Installateur-Portal: Fehlerprotokoll je Anlage.** Die Anlage meldet ihre
  Fehler beim Poll, das Portal speichert und quittiert sie; Ansicht mit
  Übersicht je Fehlerart und den neuesten Einträgen.
- **SD-Karten-/eMMC-Schonung** (gemessen auf prod):
  - EOS schrieb alle 10 s seinen kompletten Zustand (12–14 MB/min ≈ 20 GB/Tag):
    automatisches Speichern aus (Daten liegen im RAM, DVhub schickt nach einem
    EOS-Neustart alles neu), EOS-interne Messwerte 48 h statt 2 Jahre, SoC an
    EOS mit einem statt zwei Zeitstempeln → ~1 KiB/min.
  - DVhubs eigene Aufzeichnung behält ihre volle Auflösung (5 s) — es wird nur
    seltener auf die Platte geschrieben.
  - PostgreSQL schreibarm (synchronous_commit=off, Checkpoint 15 min,
    WAL-Kompression) → 1,66 → 0,73 MB/min; die 5-s-Live-Messwerte werden im
    RAM gesammelt und einmal pro Minute als Block geschrieben
    (`telemetry.writeBatchSec`, Auflösung unverändert).
  - VPN-Watchdog ohne sudo (vorher ~25 Journalzeilen/min).
- **DVhub stellt seine Datenbank selbst ein** — kleiner Speicher-Footprint für
  alle Boxen (64 MB shared_buffers, ohne Parallel-Worker), „winzig“ für
  512-MB-Boards; nativ über `pg-write-tuning.sh` (Updates), im Container und
  unter balena per Admin-Zugang beim Start — unabhängig von der Compose-Datei.

### Behoben

- **EOS-Neustart im Container wurde nicht erkannt.** DVhub erkannte ihn nur an einer
  geänderten Prozessnummer; im Container ist die immer 1. Prognosen und Einstellungen kamen
  dann erst mit dem nächsten 15-Minuten-Push, die ersten Läufe brachen ab. Jetzt zählt auch
  eine geänderte Startzeit (`started_at`, DV-EOS rc1.14) und „Verbindung abgelehnt, wieder
  da“. eHive: Neustart nach 58 s erkannt, Prognosen nach 95 s neu, Lauf nach 2 min.
- **Uhr-Prüfung schreibt jede Messung ins Protokoll** (`clock_check` mit der Abweichung in
  Sekunden); der Status zeigt zusätzlich die Heizstab-Vorhaltung (`heater`).
- **Heizstab lief mit Netzbezug statt mit PV-Überschuss.** Die Überschuss-Regelung nahm
  fest „Einspeisung = negativer Netzwert“ an. Auf Anlagen mit `gridPositiveMeans: feed_in`
  galt damit Netzbezug als Überschuss (nachts kleine Leistungen aus dem Netz), echte
  Einspeisung wurde nicht erkannt. Außerdem zählte jede Einspeisung als Überschuss, auch
  eine geplante Akku-Einspeisung zu hohen Preisen. Jetzt zählt nur PV-Leistung, die ins Netz
  geht (plus die eigene Heizleistung), abzüglich Netzbezug und Akku-Entladung.
- **EOS brach Läufe mit „Fresh SoC missing“ ab** (DV-EOS rc1.12), wenn ein Lauf genau
  zwischen zwei Messwert-Schreibvorgängen derselben Minute startete — seit dem Start zur
  vollen Viertelstunde bei jedem Lauf. EOS nimmt jetzt den neuesten gültigen Wert.
- **MQTT: nackte Zahlen aus der Bridge wurden wortlos verworfen.** Der
  Venus-Zweig (`N/`-Topics) verlangte ausschließlich `{"value": X}` und ignorierte
  alles andere ohne eine Zeile Log — eine Bridge, die `26` statt `{"value":26}`
  publiziert (live gefunden auf Deye-Bridge „deye1“, 2026-10-02), hinterließ
  `victron.soc/batteryPowerW/pvPowerW = null` und `meter.error = "MQTT: Netzwerte
  fehlen oder sind veraltet (Zufluss prüfen)"`, obwohl der Bus voll Daten war.
  Der Zweig nutzt jetzt denselben Toleranz-Parser wie das DVhub-Schema
  (`parseMqttPayload`: nacktes Zahl, JSON-Zahl, `{"value":X}`) und meldet
  unverwertbare Payloads entprellt (1×/min/Topic) als
  `[MQTT] Payload für <topic> nicht verwertbar` plus Leitstand-Event
  `mqtt_payload_unusable`. `emitEvent` ist per `typeof`-Guard abgesichert, damit die
  Toleranz auch auf Ständen zwischen 2026-09-14 und 2026-09-29 läuft. Unverändert:
  `{"value": null}` bleibt „kein Wert“ (nicht 0), retained Replays bleiben
  verworfen (T-MQTT-RETAIN). Test `test/bridge-mqtt-venus-bare-payload.test.js`
  schlägt ohne den Fix fehl; gegengeprüft gegen v1.0.4, v1.0.5/v1.0.6, 572475c und main.

- **EOS 0.4 plante bei fester Einspeisevergütung nie.** EOS bekam die
  Einspeisevergütung nur im Spot-Modus; 0.4 bricht ohne sie jeden Lauf ab
  („Missing or invalid feed-in tariff within the control horizon"). Jetzt geht
  auch die feste Vergütung als Reihe an EOS — gleiche Regel wie der interne
  Optimierer (`optimizer.tariff.feedInCtKwh`, Standard 7,78 ct, 0 bei negativem
  Spot).

- **Explorer: große Zeiträume in feiner Auflösung** (z. B. 7 Tage × 5 s) ließen
  DVhub mit „JavaScript heap out of memory“ abstürzen — alle ~970.000 Zeilen
  lagen gleichzeitig im Speicher. Feine Abfragen (5 s … 5 min) werden jetzt in
  der Datenbank auf die gewählte Auflösung gebündelt und in 6-h-Fenstern
  komprimiert gestreamt (7 Tage × 5 s: 61 MB JSON → 3,7 MB übertragen, DVhub
  bleibt unter 135 MB). Dabei behoben: „1min“/„5min“ lieferten bisher trotzdem
  alle 5-s-Rohwerte.

- **EOS plante nie, wenn forecast.solar die PV-Prognose lieferte.** forecast.solar
  schickt neben den Rasterwerten Punkte zu Sonnenauf- und -untergang (z. B.
  19:00:15 neben 19:00:00). EOS 0.4 leitet die Taktung aus dem kleinsten
  Abstand ab, hielt die PV-Reihe für 15-Sekunden-Werte ohne Abdeckung und brach
  jeden Lauf ab („Missing or invalid PV within the control horizon“). DVhub
  gibt EOS jetzt nur Rasterpunkte; der Positions-Push des Optimierers verschob
  durch solche Punkte zudem alle folgenden PV-Werte um einen Slot.
- **Frische EOS-Installationen planten nie** (EMS-Modus stand auf DISABLED);
  der Abgleich setzt jetzt `ems/mode = OPTIMIZATION`.
- **Historie: schnelles Durchblättern** der Monate brachte den 192-MB-Container
  zum Absturz („Load failed“) und danach das Anfrage-Limit (429). Schwere
  History-Abfragen laufen serverseitig in Reihe (gleiche Anfrage nur einmal,
  verlassene Anfragen entfallen); die Seite wartet 0,5 s, bis man stehen
  bleibt, und bricht veraltete Abrufe ab — statt ~1500 nur noch ~150 Anfragen
  für 120 Monatswechsel.

- E-Auto-Kachel zeigte „kein Plan: eos_off“, während EOS rechnete.
- Antwortete EOS beim Abgleich nicht rechtzeitig, ging das E-Auto im alten
  Listenformat raus und EOS 0.4 lehnte es ab.
- **Planbare Geräte legten EOS 0.4 lahm:** ohne Messwert
  `<gerät>.cycles_completed` brach EOS jeden Lauf ab („Invalid completed cycle
  count“). DVhub zählt die Läufe je Tag und meldet sie mit dem SoC.
- **Lese-Modus sperrte die Wallbox nicht:** mit `DVHUB_READ_ONLY=1` waren
  Modbus/MQTT gesperrt, OpenEVSE/go-e/evcc und Shelly-Relais aber nicht — eine
  Kopie mit Prod-Konfiguration hätte die echte Wallbox gesteuert.
- **Docker: Restore großer Datenbanken** wurde im DB-Container OOM-gekillt
  (Index-Aufbau mit 3 × 48 MB). Speicher-Parameter fest begrenzt; die volle
  Prod-DB (6 GB) läuft jetzt in 85 s durch.
- Integrationskarte „Wallbox“ mit evcc zeigte 5 statt 4 Kacheln (CI rot).
- `control_write` stand doppelt im Audit-Log (zusätzlich zu `control_events`).

### Neu

- **OpenEVSE / go-e: Anstecken wird direkt an der Wallbox erkannt.** Bisher
  kam der Steckzustand nur aus evcc — lief evcc nicht, blieb das Auto
  „Steckzustand unbekannt“ und wurde bei EOS nicht angemeldet. DVhub fragt
  OpenEVSE bzw. go-e jetzt selbst alle 15 s (angesteckt / lädt / Leistung);
  evcc bleibt die Quelle, wenn evcc als Wallbox gewählt ist.
- **Integrationskachel heißt jetzt „Wallbox“ statt „EVCC Wallbox“.** Status und
  Details zeigen die gewählte Wallbox (OpenEVSE / go-e direkt, evcc separat).

- **Home Assistant und Loxone liefern Messwerte — auch ohne MQTT.** Im
  Profil „Universal (DVhub-MQTT-Schema: HA/Loxone)“ nimmt DVhub Netz, PV,
  Batterie, SoC und Hausverbrauch jetzt auch als Gesamtwerte
  (`dvhub/input/grid/total_w`, `pv/total_w`, `consumption/total_w`) und per
  HTTP-Push an `/api/input/push` an (Loxone Virtueller Ausgang, HA
  `rest_command`), gesichert mit eigenem Push-Schlüssel. Ohne Broker läuft
  der Eingang als reiner HTTP-Push. Fehlt der Hausverbrauch, rechnet DVhub
  ihn aus PV, Netz und Batterie. Kommen keine Netzwerte mehr, ist der Zähler
  ungültig statt „0 W“. Anleitung: `docs/LOXONE.md`.
- **Datenspende an die RWTH Aachen (COMSYS).** Opt-in: Netz, PV,
  Hausverbrauch, Batterie und alle Geräte alle 10 s; historische Daten
  lassen sich nachsenden. Einstellungen → Status → Datenspende.
- **Installateurs-Portal.** Opt-in: Kopplung per Code, Anmeldung mit
  Signatur; der Installateur liest Status und Historie, Updates und
  Support-Tunnel nur mit eigener Freigabe des Kunden.
- **„Sofort laden“ fürs E-Auto** — mit gewählter Leistung laden, unabhängig
  vom EOS-Plan und auch, wenn EOS nicht läuft.
- **API-Referenz aller Endpunkte** in `docs/API.md`.
- **Ortsnetz-Auslastung** (opt-in, Einstellungen → Status): DVhub sendet
  alle 5 Minuten die Netzspannung L1–L3 und die Netzfrequenz des Netzzählers
  am Übergabepunkt an www.ortsnetz-auslastung.de (Karte der Spannungen in
  Ortsnetzen, Projekt von Thomas Lehmann). Standort aus dem Prognose-Standort
  oder eigene Angabe, optional Anlagengröße und heutige PV-Prognose. Regeln
  wie in den offiziellen Integrationen: nur 150–300 V, Frequenz nur 45–55 Hz.
  Die Antwort (Ampel je Phase, Speicherempfehlung) steht in der Kachel. Quelle
  bisher Victron GX per Modbus (Netzzähler-Register 2616/2618/2620, 2644).
- **Docker-Installation per Einzeiler:**
  `curl -fsSL https://raw.githubusercontent.com/chloepriceless/dvhub/main/docker/install.sh | bash`
  — legt `./dvhub` mit `compose.yml` und `.env` (Zufallspasswörter) an, lädt
  die Images und startet; wiederholbar zum Aktualisieren. Die DB-Einrichtung
  steckt jetzt in `compose.yml` (vorher eigene Datei, die beim Fehlen die
  Einrichtung still übersprang → DVhub konnte sich nicht anmelden).
- **DVhub als Container-Suite: DVhub + TimescaleDB + EOS in ≤ 704 MB RAM.**
  `docker/compose.yml` startet DVhub, TimescaleDB 2.28/PostgreSQL 17 (Rollen
  wie nativ: `postgres` Admin, `dvhub` App) und optional EOS (DV-EOS
  `dvhub-v0.4.0rc1.3`, ohne EOSdash). Die Speicher-Obergrenzen aller drei
  zusammen: 704 MB (gemessen im Betrieb ~400–500 MB, mit 18 Monaten Echtdaten).
  Images öffentlich auf Docker Hub (`bikinibottomcapital/dvhub`,
  `…/dvhub-eos`), gespiegelt nach GHCR; Workflow `container.yml` baut nach
  einem Smoke-Test für amd64 + arm64. DB-Backup und -Restore funktionieren im
  Container (pg-Client im Image, direkt als DB-Admin) — eine bestehende Anlage
  samt Datenbank lässt sich umziehen (`docker/README.md`). Update-, Reboot- und
  Neustart-Knöpfe sagen im Container, dass das Image getauscht wird; Configs
  mit Port 80/443 laufen auf 8080/8443.
- **Historie: Jahr und „Alle“ rechnen Monat für Monat.** Bisher lag der ganze
  Zeitraum als bewertete 15-min-Slots gleichzeitig im Speicher (Jahr ~100 MB,
  „Alle“ auf einer Anlage mit 18 Monaten Daten bis ~1 GB Prozess-Spitze). Jetzt
  wird je Monat geladen, bewertet und in die Summen gefüttert — Jahr +41 MB,
  „Alle“ +51 MB, und das wächst kaum noch mit der Länge der Historie.
  Ergebnisse bit-identisch (Golden-Vergleich auf Echtdaten, alle Ansichten und
  §51-Regeln); der §51-Stundenzähler läuft über Monatsgrenzen weiter.
- **Familien-Dashboard rechnet nur, wenn es jemand ansieht.** Die Monats- und
  Jahres-KPIs wurden beim Start und danach alle 10 Minuten berechnet — auch
  ohne Lizenz und ohne Zuschauer (bis ~100 MB Speicher-Spitze, beim Booten).
  Jetzt stößt der erste Abruf des Dashboards die Rechnung an; ohne Abruf in den
  letzten 15 Minuten ruht sie. Monat und Jahr laufen nacheinander.
- **Heizstab lässt dem E-Auto den Vortritt.** Neue Option je Heizstab
  (MYPV Elwa / AC Thor): „Pausieren, solange das E-Auto lädt“ — lädt die
  Wallbox (evcc, OpenEVSE oder go-e), bekommt der Heizstab 0 W; danach heizt
  er wieder dem Überschuss nach.
- **Datenspende- und Eingangs-Status unter „LAN-Vertrauen: eingeschränkt“**
  ohne Token lesbar (Gruppe „integrations“), wie die übrigen Status-Kacheln.
- **Akku halten: Last aus dem Netz, wenn EOS es plant.** EOS entscheidet
  manchmal, den Hausakku für später aufzusparen — etwa weil seine Energie
  abends teuer verkauft werden kann — und Haus und E-Auto solange aus dem
  Netz zu versorgen. Bisher setzte DVhub nur Einspeise-Viertelstunden um; in
  allen anderen machte der Victron Eigenverbrauch und entlud den Akku genau
  dafür. Neu setzt DVhub in diesen Viertelstunden alle 5 Sekunden
  „Netzbezug = Live-Hauslast − Live-PV − Puffer“ (300 W, beim geplanten
  E-Auto-Laden 1 kW). Der Bezug bleibt dabei immer unter der Last, der Akku
  lädt nie aus dem Netz — deshalb gilt das Netzlade-Verbot für genau diese
  Regel nicht, für alles andere unverändert. Einstellung „Akku halten“ unter
  Zeitplan → Optimierung, Standard aus.
- **E-Auto: Abfahrtszeit und Ladeziel.** Wöchentliche Abfahrt (Tage +
  Uhrzeit) oder ein einmaliger Termin, Ziel in %, kWh oder km (über den
  Verbrauch je 100 km). DVhub gibt EOS 0.4 daraus den Termin und den
  Mindest-SoC; EOS plant die Ladung so, dass das Ziel bis zur Abfahrt steht.
  Der SoC des Autos kommt aus TeslaMate oder evcc.
- **E-Auto-Plan an die Wallbox — über evcc, OpenEVSE oder go-e.** EOS plant
  je Viertelstunde „laden mit x A“ oder „nicht laden“; DVhub gibt das an den
  gewählten Ladepunkt weiter: an evcc (Modus + Ladestrom), direkt an eine
  OpenEVSE (auch Kinetos, über die Claims-API mit eigener Priorität — ein
  Eingriff von Hand an der Box gewinnt immer) oder an einen go-e Charger
  (API v2). Einstellbar und beobachtbar unter Integrationen → evcc,
  inklusive Live-Status der Box.
- **Weniger Arbeitsspeicher: jemalloc und Port-Recht über systemd.** DVhubs
  JavaScript braucht ~40 MB, der Prozess belegte trotzdem 250–500 MB, weil
  der C-Speicherverwalter freigegebenen Speicher nicht zurückgibt. Mit
  jemalloc sinkt der Bedarf auf dem Raspberry Pi von ~245 auf ~130 MB. Dafür
  bekommt der Dienst das Recht für Port 80/443/502 jetzt von systemd statt
  per `setcap` an der node-Datei (die schaltete glibc in einen Modus, der
  jemalloc verhinderte). Die Umstellung passiert beim Update von selbst über
  zwei Starts, sodass DVhub nie ohne Port 80 startet; abschaltbar mit
  `.no-jemalloc` im Datenverzeichnis.
- **Historie → Jahresansicht → Direktvermarktung: Monatsverlauf als Chart
  und Tabelle.** Marktwert Solar, erzielter Börsenpreis für PV direkt, für
  den Speicher und kombiniert sowie der Ø-Börsenpreis je Monat; per
  Umschalter auch als Tabelle der Erzeugungserlöse.
- **EOS 0.4 im Dauerbetrieb.** Der Steuerzeitraum folgt der tatsächlichen
  Preis- und Prognoseabdeckung (nachts reicht Day-Ahead nur bis Mitternacht;
  0.4 bricht sonst jeden Lauf ab), der Akku-SoC geht minütlich an EOS
  (0.4 akzeptiert nur Messwerte der letzten 5 Minuten), und eine zweite
  EOS-Instanz lässt sich für einen A/B-Vergleich parallel betreiben.

- **EOS-Fassung wird erkannt, beide Stände werden unterstützt.** DVhub fragt
  beim Konfigurationsabgleich einmal die EOS-Konfiguration ab und erkennt
  daraus, mit welcher Fassung es spricht: unserem DV-Fork, dem
  Direktvermarktungs-Branch des Maintainers (dem künftigen Upstream-Stand)
  oder dem heutigen Upstream-main. Danach richtet sich, was geschrieben wird:
  der Direktvermarktungs-Schalter geht nur an Fassungen, die ihn kennen (beim
  Fork entfällt der bisher dauerhaft fehlschlagende Versuch), das Intervall
  geht auf den jeweils richtigen Pfad, und wo 15 Minuten nicht vorgesehen
  sind, wird auf eine Stunde herabgestuft statt einen Fehler zu erzeugen. Die
  erkannte Fassung steht in `/api/optimizer/status` unter `eos` und im Log.
  Ein späterer Wechsel ist damit nur noch ein Umhängen des Branches.
  Seit dem GENETIC-Umbau von EOS (upstream #1330, enthalten in `v0.4.0rc1`)
  kommt eine vierte Fassung dazu, und sie unterscheidet sich in mehr als dem
  Intervall-Pfad: Geräte werden dort als Abbildung nach `device_id`
  geschrieben statt als Liste, die Speicherkosten heißen
  `levelized_cost_of_storage_amt_kwh`, der Algorithmus (`GENETIC` neben dem
  alten `GENETIC0`) wird ausdrücklich gewählt, und die Preisaufschläge
  `elecprice/charges_kwh`/`vat_rate` entfallen — es gab sie dort nicht mehr,
  und auf DVhubs Pfad hatten sie ohnehin nie eine Wirkung, weil die Bridge
  bereits den aufgelösten Endkundenpreis schickt. Wichtig ist die
  Unterscheidung zum Upstream-Stand davor: dort waren 15 Minuten nicht
  möglich, ab `v0.4.0rc1` sind sie es wieder. Wer beide gleich behandelt,
  plant still in Stundenslots. Gegen eine echte `v0.4.0rc1`-Instanz gemessen:
  14 von 14 Konfigurationswerten kommen an (mit dem alten Schema waren es 10
  von 16).
- **EOS wird mitgeliefert und lässt sich aktualisieren.** Bisher gab es für
  Bestandsanlagen gar keinen EOS-Update-Pfad: war EOS einmal installiert,
  prüfte ein DVhub-Update nur noch, ob der Dienst läuft. Neu legt
  `eos-version.env` fest, welcher EOS-Stand ausgeliefert wird (Repository und
  Tag/Branch/Commit); die Anlage merkt sich den installierten Stand und zieht
  bei einer Abweichung im Hintergrund nach — inklusive Wechsel des
  Repositorys und Neuaufbau der Python-Umgebung. Ein Versionssprung ist damit
  eine Zeile. Die bisherige Speicherhürde (kein EOS unter 1 GB RAM) entfällt;
  wer EOS nicht will, legt weiterhin `.no-eos` im Datenverzeichnis an.
- **Steuerbefehle transparent nach außen — MQTT, Home Assistant, Loxone.**
  DVhubs aktive Sollwerte (Netz-Sollwert, Ladestrom, Min-SoC, Entladegrenze)
  werden retained unter `dvhub/control/*` publiziert, dazu Quelle/Regel,
  Zeitstempel und Not-Halt-Status. Ein fremder Akku in Home Assistant oder
  eine Loxone-Logik kann damit den DVhub-/EOS-Entscheidungen folgen, ohne
  dass DVhub das Gerät kennt. HA-Auto-Discovery legt die Sollwerte als
  Sensoren an; der Loxone-Text-Endpunkt liefert sie als flache
  `dvhub_control_*`-Zeilen. Victron-spezifische Register (feedExcess) sind
  bewusst nicht dabei. Schema: `docs/MQTT-SCHEMA.md`.
  `control/source` nennt die Herkunft (`eos`, `optimizer`,
  `market_automation`, `rule`, `override`, `default`, `runtime`), die
  Regel-ID steht in `control/rule`.
- **EOS-/Optimizer-Plan nach Home Assistant.** `dvhub/optimizer/plan`
  liefert die vom Optimizer erzeugten Slots „von … bis … → Befehl" (export,
  import, hold, export_surplus mit Ladereserve) als JSON, dazu
  `plan/ranges` (aufeinanderfolgende Slots mit gleichem Befehl als Bereiche
  „von … bis …", kompakt für HA-Attribute), `plan/current`, `plan/next` (mit
  Vorlauf in Minuten), `plan/next_start` und `plan/slot_count`. HA-Discovery
  legt `sensor.dvhub_optimizer_plan`
  (Zustand = Slots, Attribute = Bereiche) und `sensor.dvhub_optimizer_plan_next`
  (Zeitstempel) an. `devices` ist im Plan reserviert für Geräte-Slots mit
  An/Aus, sobald EOS flexible Verbraucher plant. Direkt nach dem Start meldet
  `optimizer/status` jetzt `starting` statt `disabled`.
- **VRM-Nachimport: Fehler wird benannt statt „internal server error" (#16).**
  Warf der Import (fehlender VRM-Token, VRM-API 401/5xx), lief der Fehler in
  den generischen 500. Jetzt antwortet der Endpunkt mit 502 und dem Grund und
  schreibt `backfill_finished status=error` ins Log.
- **MQTT-Optimizer-Topics aus dem echten Optimizer-Zustand.**
  `dvhub/optimizer/source` sagte „disabled", während EOS mit 18 Regeln lief —
  die Topics hingen nur an der Kleinmarkt-Automation. Jetzt: `eos` /
  `internal` / `market_automation` / `gated` / `none`, Status
  `active`/`error`/`disabled`, `last_run_at` als ISO-Zeitstempel, dazu
  `rules_count` und `error`. Textwerte werden roh gesendet, nicht mehr
  JSON-kodiert — in Home Assistant standen sie in Anführungszeichen
  („active"), und der Zeitstempel „Sollwert geändert" blieb deshalb
  unbekannt.
- **Eingänge aus Home Assistant/Loxone: Profil „Universal (DVhub-MQTT-Schema)".**
  Neues Herstellerprofil für Anlagen, deren Speicher/PV/Zähler nur in HA oder
  Loxone existieren: Lesewerte kommen als nackte Zahlen unter
  `dvhub/input/…` herein (Netz je Phase, SoC, Akkuleistung, PV, Verbrauch,
  optional Rücklesung der Sollwerte), Steuerbefehle gehen unter
  `dvhub/control/<ziel>/set` hinaus. Kein Venus-Keepalive, keine
  Venus-Topics; die Frische-Disziplin (retained Replays verwerfen, Stale =
  unbekannt) gilt unverändert. Topic-Prefix unter Einstellungen → Verbindung
  → MQTT-Bridge einstellbar.
- **MQTT-Hub steuern und debuggen (Integrationen → MQTT Hub).** Neuer Tab
  „Verbindung": Zustand (Verbinde/Verbunden/Offline/Getrennt/Deaktiviert),
  Broker, verbunden/getrennt seit, Reconnect-Zähler, letzter Fehler, dazu die
  Knöpfe **Verbinden / Neu verbinden / Trennen** und das Ereignis-Log des Hubs
  (Reconnects, Fehler, Broker-DISCONNECT) — ohne `journalctl`. Der
  Einstellungen-Tab zeigt jetzt auch die bisher nur in `config.json`
  erreichbaren Felder (Hauptschalter, Embedded-Port, Publish-Intervall,
  Client-ID, Keepalive, Reconnect-Periode, Connect-Timeout, TLS-Prüfung);
  **Speichern & übernehmen** baut die Verbindung im laufenden Prozess neu auf,
  der Service-Neustart aus GH #9 entfällt. Neue Endpunkte
  `GET /api/integrations/mqtt/status`, `POST /api/integrations/mqtt/action`;
  `POST /api/family/mqtt-config` nimmt die neuen Felder plus `applyNow` an.
  Ein wiederholter Verbindungsfehler landet nur noch alle 5 min im Audit-Log
  statt alle 5 s (Anlass: Broker weg → 17.000 identische Zeilen pro Tag).
- **Börsenerlös je Einspeisequelle — Speicher und PV-direkt getrennt.** Der
  gemeinsame Börsenschnitt verdeckt, was den Speicher ausmacht: die PV speist
  in die billigen Mittagsstunden, der Speicher entlädt gezielt in die teuren.
  Historie zeigt in der DV-Karte jetzt unter „∅ Börse ct/kWh" zwei Zeilen —
  „davon Speicher" und „davon PV direkt", jeweils Erlös in € und erlöster Satz
  in ct/kWh — und in der Detailtabelle (Woche/Monat/Jahr/Alle) die Spalten
  „Erlös Speicher" und „Erlös PV direkt". Grundlage ist die vorhandene
  Flow-Zerlegung je Viertelstunde (PV→Netz, Akku→Netz) mit dem Slotpreis.
  Slots ohne Börsenpreis zählen weder im Betrag noch im Nenner, damit sie den
  Satz nicht nach unten ziehen; „–" heißt „nichts bepreist eingespeist", nicht
  0 ct. API: `exportPvRevenueEur`, `exportBatteryRevenueEur`,
  `exportPvCtKwh`, `exportBatteryCtKwh` sowie die bewerteten kWh
  `exportPvValuedKwh`/`exportBatteryValuedKwh` in KPIs, Zeilen und
  `periodFinancialBars`.
- **DVhub als Container.** `Dockerfile`, `.dockerignore` und
  `docker/docker-entrypoint.sh` liegen jetzt im Repo, Betriebsdoku unter
  `docker/README.md`: Multi-Arch-Build (amd64/arm64), Entrypoint legt Config
  und `appliance-id` in Volumes an, schreibt `telemetry.database.*` aus
  `DVHUB_DB_*`, wartet auf die Datenbank und leitet den Node-Heap aus dem
  cgroup-Limit ab. Nachgewiesen auf einem Raspberry Pi 4 (nativer arm64-Build
  55 s, 335 MB, healthy, Store verbunden, Migrationen gelaufen). Dazu der
  **Lese-Modus** `DVHUB_READ_ONLY=1`: sperrt jeden Modbus-/MQTT-Schreibzugriff
  im Transport — ohne die Variable verhält sich eine Anlage exakt wie bisher.

### Behoben

- **DB-Wiederherstellung auf eine laufende Anlage schlug fehl**, sobald
  TimescaleDB aktiv war: `pg_restore --clean` kann die Hypertable nicht
  löschen („other objects depend on it“). Ein vollständiger Dump legt die
  Datenbank jetzt leer neu an und spielt ohne `--clean` ein; ein Dump nur der
  15-min-Werte ersetzt weiterhin nur diese Tabelle. Geprüft mit einem
  echten 857-MB-Dump (85 Mio. Zeilen): 84 s, 0 Fehler.
- **Wallbox schaltet nicht mehr ab, wenn der EOS-Plan kurz nicht abrufbar
  ist** — die schon geplanten Viertelstunden gelten weiter.
- **Node.js 22 ist Mindestversion** (Installer und `package.json`).
- **Erster EOS-Plan nach einem Neustart in Minuten statt 15–30 Minuten** —
  sowohl nach einem DVhub- als auch nach einem EOS-Neustart. Bisher zählte
  eine aus EOS' Datenbank wiederhergestellte alte Lösung als frisch, und der
  Boot-Abgleich setzte den kurzfristig schnelleren EOS-Takt wieder zurück.
- **Ohne E-Auto-SoC meldet DVhub das Auto bei EOS 0.4 ab**, statt jeden
  Planungslauf mit „Fresh SoC missing“ scheitern zu lassen.
- **`eos-provision.sh` verliert keine lokalen EOS-Anpassungen mehr**: sie
  werden vor einem Versionswechsel gesichert, bei unverändertem Stand bleibt
  der Checkout unangetastet.
- **DV-Monatstabelle zeigt einen fehlenden Monatsmarktwert als „–“** statt
  als 0 ct.
- **EOS bekam die Gerätezähler nie gesetzt — und lieferte deshalb still keinen
  Plan mehr.** Der Konfigurationsabgleich schrieb Akku und Wechselrichter, aber
  nicht `devices/max_batteries` bzw. `max_inverters`. Ohne sie gilt die
  Geräteliste für EOS als nicht konfiguriert: es rechnet mit einem
  Standardakku, und die daraus abgeleiteten Messschlüssel entstehen gar nicht
  erst. Jeder SoC-Wert läuft dann in ein „Key 'battery1-soc-factor' not found",
  der Optimierer rechnet mit einem Ladestand von 0 und gibt keine Lösung aus —
  DVhub fällt still auf den internen Plan zurück. Auf einer Anlage, deren EOS
  seit Wochen durchlief, fiel das erst beim ersten Neustart auf: die Werte
  waren nur zur Laufzeit gesetzt und nie in die EOS-Konfigurationsdatei
  gelangt. Beide Zähler werden jetzt vor den Geräten geschrieben.
- **Abhängigkeits-Pin für EOSdash hing an der Gewohnheit statt an seiner
  Ursache.** Die Bereitstellung nagelte `starlette` pauschal auf `<1.0` —
  nötig war das nur für EOS `v0.3.0`, das über `monsterui` ein altes
  `fasthtml` hereinzieht. Bei neueren EOS-Ständen stufte der Pin die
  Abhängigkeit wieder herunter, in ein Regime, gegen das upstream nicht
  testet, und zwar lautlos: EOS startete trotzdem. Der Pin greift jetzt nur
  noch, wenn die aufgelöste `python-fasthtml` älter als 0.14 ist.

## [1.0.6] - 2026-09-05

### Neu

- **Akku-Ausbaustufen mit Datum.** Die Zyklenberechnung teilte die Entladeenergie
  jedes historischen Tages durch die *heutige* Nennkapazität. Wer seinen Speicher
  erweitert, verschob damit rückwirkend seine gesamte Zyklenhistorie: nach einem
  Ausbau von 43 auf 77 kWh zeigte derselbe Monat nur noch gut die Hälfte der
  tatsächlich gefahrenen Zyklen. In den Einstellungen lassen sich jetzt datierte
  Kapazitätsstufen pflegen; jeder Tag der Historie rechnet mit der Kapazität, die
  damals verbaut war. Ein Rückbau ist dieselbe Eingabe mit kleinerem Wert.

  Die heute gültige Stufe ist zugleich der aktuelle Kapazitätswert — Optimierung
  und EOS lesen ihn automatisch, es bleibt genau ein Feld statt zweier Wahrheiten,
  die auseinanderlaufen können. Zeiträume vor der ältesten Stufe erben deren Wert;
  wer das erste Inbetriebnahmedatum nicht mehr weiß, muss keines erfinden. Ohne
  gepflegte Stufen ändert sich nichts.

- **Steuerbare Last wird aus der gelernten Lastkurve herausgerechnet.** Die
  Lastprognose lernte bisher aus dem Gesamthausverbrauch — inklusive Wallbox und
  geschalteter Geräte. Plant EOS diese Lasten anschließend zusätzlich ein, zählt
  dieselbe Kilowattstunde doppelt. Neben der unveränderten Rohserie steht jetzt
  eine bereinigte Serie, aus der die Prognose künftig lernt. Abgezogen wird nur,
  was positiv bestätigt ist: das Auto muss laden, zuhause sein, und die Messwerte
  müssen frisch sein; Geräte müssen als gesteuert markiert und online sein. Bei
  jedem Zweifel bleibt die bereinigte Serie gleich der rohen.

  Zwei Randbedingungen sind an echten Anlagendaten gemessen, nicht angenommen:
  Der Ortsfilter ist zwingend — ohne ihn würde Auswärtsladen am fremden Lader mit
  rund 10,7 kW aus dem eigenen Hausverbrauch abgezogen, den es nie belastet hat.
  Und das Ladesignal des Autos bleibt nach Ladeende stehen, im Extremfall über
  22 Stunden; ohne Frischeprüfung würde ein solcher Wert stundenlang weiter
  abgezogen. Ergibt die Rechnung einen negativen Wert, wird bewusst *nicht*
  abgezogen und ein Ereignis protokolliert, statt den Fehler auf null zu kappen.

  Die Prognose selbst wird noch nicht umgestellt — dafür muss die neue Serie
  erst Historie aufbauen.

- **Beta-Gate für Einstellungen.** Ein Feature, das noch im Feldtest ist, taucht
  in den Einstellungen nur im Bleeding-Edge-Kanal auf — und läuft auch nur dort.
  Der zweite Teil ist der wichtige: der Schalter eines Beta-Features wird nicht
  mehr direkt ausgewertet, sondern nur zusammen mit dem Kanal. Ein `enabled:
  true`, das aus einer Testkonfiguration stammt oder von einem früheren
  Kanalwechsel übrig ist, bleibt auf einer Produktivanlage damit wirkungslos,
  statt still mitzulaufen. Für Herstellerprofile gab es dieses Gate schon; jetzt
  gilt dasselbe für Einstellungen. Betrifft zunächst Einfrier-Wächter,
  MQTT-Kreuzprobe und Schreib-Verifikation — alle drei sind Feldtests.

- **PV an Netz-Eingang UND Verbraucher-Ausgang gleichzeitig (#13).** Die
  Positionsauswahl kannte bisher nur ein Entweder-oder — ein Registerblock,
  verschoben. Wer zwei AC-Wechselrichter an verschiedenen Stellen des
  Victron-Systems hat (etwa Hoymiles am Netz-Eingang, SolarEdge am
  Verbraucher-Ausgang), konnte das nicht abbilden, egal wie das Profil
  bearbeitet wurde. Neu unter Einstellungen → Verbindung: „Zweite AC-PV-Position
  (optional)". Ist sie gesetzt, werden beide Registerblöcke gelesen und ihre
  Leistung addiert (on-output 808–810, on-grid 811–813, on-genset 814–816).
  Dieselbe Position zweimal bleibt wirkungslos, sonst stünde ein Block doppelt
  in der Summe. Ohne zweite Position ändert sich nichts.

- **SPiNE EnergyLink One als Netzzähler-Quelle.** Vierter Zählerzweig neben
  MQTT, float32 und Modbus: liest den eingebauten Dreiphasenzähler des
  EnergyLink One über dessen lokale API (`GET /rpc/EM.GetStatus`,
  Shelly-Pro-3EM-Semantik). Aktiv nur mit `meter.readType = 'spine-http'`; die
  bestehenden Zweige und die Victron-/Fronius-Punkte bleiben unverändert.
  Fehler und ungültige Werte laufen in den vorhandenen Backoff-Pfad — keine
  stille 0 im Steuerpfad.

### Behoben

- **Der Einspeise-Puffer wirkte während der Abregelung doch nicht.** Das
  Herstellerprofil enthielt weiterhin ein fest eingetragenes `-40 W`, und der
  gesamte `dvControl`-Zweig galt als „vom Hersteller verwaltet": er wurde beim
  Laden aus der Konfiguration entfernt und komplett durch den Profil-Block
  ersetzt. Damit gewann das Profil-`-40` gegen den eingestellten Default Grid
  Setpoint — der in 1.0.5 gebaute Puffer kam in der Abregelung nie an. Der
  Schlüssel ist jetzt aus allen vier ausgelieferten Profilen entfernt; die
  Abregelung folgt dem Wert unter „Zeitplan → Grundzustand" (ein Wert, wie
  vorgesehen). Ein Regressionstest prüft, dass kein Profil ihn wieder festnagelt.
- **Der Schalter „Aktive Anlagensteuerung (DV-Schnittstelle)" ließ sich nicht
  bedienen.** Er lag im selben verworfenen Zweig: Speichern blieb wirkungslos,
  nach dem Neuladen stand er wieder auf AUS. Vom Herstellerprofil verwaltet ist
  jetzt nur noch die Register-Verdrahtung (`feedExcessDcPv`,
  `dontFeedExcessAcPv`, `zeroFeedIn`); die beiden Betreiber-Entscheidungen
  darin — der Schalter selbst und der Negativpreis-Schutz — bleiben in der
  Konfiguration stehen und schlagen den Profil-Default.
- **Schalter ohne gespeicherten Wert zeigten AUS, obwohl die Funktion lief.**
  Die Einstellungen-Seite stellte für Ja/Nein-Felder nur den gespeicherten Wert
  dar; fehlte er, erschien ein leerer Haken statt des wirksamen Zustands.
  Betraf auf einer typischen Anlage „Aktive Anlagensteuerung" und
  „Hausverbrauch abziehen".
- **Die AC-PV-Positionsauswahl aus #5 war seit 1.0.3 wirkungslos.** Das
  Herstellerprofil besitzt den kompletten `victron`-Block und ersetzt ihn beim
  Laden; persistierte Schlüssel überleben das nur über eine ausdrückliche
  Durchreichliste — `acPvSource` stand nicht darin und fiel still weg. Auf jeder
  Box mit aktivem Profil, also praktisch jeder, blieben die Adressen damit auf
  808–810, gleich was eingestellt war (der Befund hinter #13 „ohne Wirkung").
  Beide Felder stehen jetzt in der Durchreichliste; ein Regressionstest läuft
  mit echtem Profil-Setup, weil die bisherigen Tests ohne Profil liefen und das
  deshalb nicht sehen konnten.
- **Jahres- und Alle-Auswertung liefen ins Timeout — und „Alle" konnte den Hub
  anhalten.** Die Antwort ist klein, der Weg dorthin war es nicht: die Datenbank
  hält rund 35 Zeilen je Viertelstunden-Slot (24 Serien × Quellen), ein Jahr
  waren ~725.000 Zeilen über die Leitung für ~24.000 Slots. Dazu lud „Alle" die
  gesamte Historie in einer einzigen Abfrage — auf einer Box mit 2 GB hat das
  den Speicher aufgebraucht, bis kein Dienst mehr antwortete. Und die
  Aggregation blockierte den Prozess mehrere Sekunden am Stück, länger als der
  Modbus-Keepalive.

  Jetzt fasst die Datenbank die Zeilen zu einer je Slot zusammen, Jahr und Alle
  laden monatsweise (der Speicherbedarf hängt am größten Monat, nicht an der
  Spanne), Datumsformatierer werden wiederverwendet statt je Slot neu gebaut,
  und zwischen den Rechenschritten gibt der Prozess die Steuerung zurück.
  Gemessen auf einer 2-GB-Anlage: Jahr 20 s → 7 s, Alle 31 s → 12 s (vorher
  Speicherabbruch), längste Blockade 14 s → 3 s. Die Zahlen selbst sind
  unverändert — über abgeschlossene Zeiträume liefern alter und neuer Stand
  dasselbe Ergebnis Byte für Byte.

## [1.0.5] - 2026-07-28

Wartungs-Release. Es behebt den Netzbezug während der Abregelung und macht den
Einspeise-Puffer aus dem Anwender-Feedback überall wirksam. Dazu der
vollständige MQTT-Anschluss.

Zwei Diagnose-Funktionen (Einfrier-Wächter, Zweitquellen-Kreuzprobe) reisen im
Code mit, sind **standardmäßig ausgeschaltet** und stehen unter „Enthalten, aber
noch nicht freigegeben". Freigabe, sobald sie genügend getestet sind.

### Neu

- **„Default Grid Setpoint" ist jetzt der Einspeise-Puffer — überall.** Steht der
  Netz-Sollwert auf 0, regelt die Anlage auf „null am Zähler"; schaltet dann ein
  großer Verbraucher zu (Herd, Wärmepumpe, Wallbox), entsteht kurzzeitig bis zu
  1 kW Netzbezug, weil die Regelung dem Lastsprung hinterherläuft. Der bereits
  vorhandene Wert unter „Zeitplan → Grundzustand" wirkt deshalb nicht mehr nur
  als Rückfallwert, wenn gar keine Regel läuft, sondern als **Untergrenze für
  jeden** Sollwert — auch gegenüber Regel, Optimierer und EOS. Richtwert: etwa
  so viel, wie die größte einzelne Last zieht, typisch −100 bis −500 W. Der
  kleine Dauer-Export ist reiner Regel-Puffer; nennenswert eingespeist wird
  dabei nichts. **Es gibt dafür bewusst keine zweite Einstellung**, auch nicht
  für die Abregelung — ein Wert, der überall gilt. Ein stärkerer Export wird nie
  abgeschwächt und ein gewolltes Netzladen nie umgedreht. Aus bleibt der Puffer,
  wenn der Börsenpreis negativ **oder unbekannt** ist (ein ausgefallener
  Preis-Feed darf keinen Export erzwingen), im Not-Halt und unterhalb des
  Entlade-Bodens — der Akkuschutz behält immer Vorrang.
  Danke an **Johann (@VdwBM)** für den Hinweis (GitHub #12).

- **MQTT-Weg vervollständigt.** Wer die Anlage über MQTT statt Modbus anbindet,
  bekommt jetzt auch Geräte-Alarme (Banner), die Rücklesung der Steuerpunkte und
  die Entladegrenze — bisher gab es das nur über Modbus. Außerdem unterstützt
  der MQTT-Zugang endlich Benutzername/Passwort und verschlüsselte Verbindungen;
  ohne das ließ sich ein aktuelles Victron-GX gar nicht anbinden.

- **Wirkungsgrad-Anpassung der Reserve-Freigabe wird angezeigt.** Die
  Einstellungen zeigen jetzt auch, ob die Übernacht-Reserve ihre Freigabe-Schwelle
  mit dem gemessenen Wirkungsgrad rechnet oder mit einem angenommenen. Die
  Einstellung war schon aktiv, ließ sich am Gerät aber nirgends ablesen.

### Enthalten, aber noch nicht freigegeben

Standardmäßig ausgeschaltet und noch im Feldtest — bitte noch nicht
einschalten. Beide greifen in den Regelpfad ein bzw. halten Entladebefehle an.
Freigabe, sobald sie genügend getestet sind.

- **Einfrier-Wächter für die Live-Daten.** DVhub erkennt jetzt den Fall, dass die
  Anlage zwar sauber antwortet, aber immer denselben Messwert liefert — eine
  halb-tote Modbus-Sitzung am GX/Wechselrichter (beobachtet am 24.07.2026: der
  Ladestand hing 2,5 Stunden bei 7 %, während die Anlage real weiterlief; kein
  einziger Lesefehler, keine Warnung). Zwei Erkennungen: (1) alle Live-Werte
  stehen gleichzeitig unverändert still, obwohl Leistung fließt; (2) der
  Ladestand bewegt sich nicht, obwohl fortlaufend Akku-Leistung gemeldet wird.
  Bei Verdacht datiert DVhub die Frische der Messwerte auf den letzten echten
  Wertwechsel zurück (womit der bestehende Entlade-Boden-Schutz jede erzwungene
  Entladung anhält), verwirft die Modbus-Verbindung und baut sie neu auf und
  schlägt laut Alarm: Banner im Leitstand, Push-Benachrichtigung, Log-Eintrag
  „critical", Monitoring-Signal (`dvhub_telemetry_freeze_active`). Neue
  Einstellungen unter „Verbindung" (`victron.freezeWatchdog.*`), **Standard AUS**
  — der Wächter greift in die Regelung ein und seine Schwellen sind bisher nur
  an einer einzigen Anlage erprobt; einschalten, wenn eingefrorene Messwerte
  vermutet werden.
  Die Schwellen sind gegen fünf Tage echte Anlagendaten kalibriert: die
  Ladestand-Erkennung arbeitet nur im linearen Bereich (10–95 %), weil der
  Ladestand in der Absorptionsphase eines vollen Akkus stundenlang legitim
  stillsteht. Der Verbindungs-Neuaufbau ist auf drei Versuche je Vorfall
  begrenzt — ein Abriss-/Neuaufbau-Karussell belastet die Anlagensteuerung
  nachweislich bis zum Neustart; hilft der Neuaufbau nicht, bleibt der Alarm.

- **Zweitquellen-Kreuzprobe (MQTT).** DVhub kann die Messwerte der Anlage jetzt
  über einen zweiten, unabhängigen Weg gegenlesen: den MQTT-Dienst der Anlage.
  Der läuft als eigener Dienst neben der Modbus-Schnittstelle und zeigt dasselbe
  wie das Display am Gerät. Widersprechen sich beide Wege dauerhaft (Standard:
  3 Minuten), meldet DVhub das laut — Banner, Push-Nachricht, Log-Eintrag
  „critical", Monitoring-Signal — und setzt keine neuen Entladebefehle mehr ab.
  Hintergrund: Am 24.07.2026 lieferte die Modbus-Schnittstelle 2,5 Stunden lang
  veraltete, aber in sich stimmige Werte; kein einziger Test *innerhalb* der
  Modbus-Daten konnte das erkennen (auch eine zweite Modbus-Verbindung nicht).
  Neue Einstellungen unter „Verbindung" (`victron.mqttCrossCheck.*`), Standard
  AUS — sie braucht die Zugangsdaten des MQTT-Dienstes.

### Behoben

- **Netzbezug während der Abregelung.** Zwei Fehler wirkten hier zusammen.
  Erstens überschrieb die Abregelung bei negativen Börsenpreisen einen
  eingestellten Netz-Sollwert (z. B. −100 W) für ihre gesamte Dauer mit fest
  eingebauten −40 W — der eingestellte Wert kam einfach nicht durch. Zweitens
  griff der Schutz nur, wenn eine Regel *mehr* Export wollte als dieser Wert:
  wollte sie 0, fiel das durch und es wurde tatsächlich 0 geschrieben, also
  „null am Zähler" mitten in der Abregelung — mit genau den Bezugsspitzen, die
  dort besonders teuer sind. Jetzt gilt auch während der Abregelung dein
  eingestellter Sollwert, und er wird **gehalten** statt nur nach oben begrenzt.
  Zur Sicherheit ist er dabei auf 1000 W gedeckelt, damit aus dem Ausregeln kein
  echter Verkauf bei negativem Preis wird. Ein bewusstes Netzladen (positiver
  Sollwert) bleibt unangetastet — das ist bei negativen Preisen wirtschaftlich
  richtig und keine Einspeisung.

- **Einstellungen der Gruppe „Verbindung" wirkten nicht.** „Telemetrie-Frische
  max. Alter" und „Modbus Connect-Timeout" wurden beim Anwenden des
  Herstellerprofils überschrieben und fielen still auf ihre Standardwerte
  zurück. Beide Werte (und die neuen Wächter-Einstellungen) überleben die
  Profil-Anwendung jetzt.

## [1.0.4] - 2026-07-21

Bugfix-/Komfort-Release. Schwerpunkte: korrekte §14a-Modul-3-Preisrechnung,
robuste Lizenz-Aktivierung in einem Schritt, Sichtbarkeit der
EOS-Übernacht-Reserve in den Einstellungen und die Fronius-Nulleinspeisung
bei vollem Akku.

### Neu

- **Fronius GEN24: Nulleinspeisung bei Abregelung auch mit vollem Akku.** Die
  Negativpreis-/Direktvermarkter-Abregelung hält den Eigenverbrauch jetzt in
  jedem Fall aufrecht: Solange der Akku Platz hat, zwingt Force-Charge den
  PV-Überschuss in den Speicher (wie bisher); ist der Akku voll (Schwelle
  einstellbar, Standard 95 % SoC), drosselt ein 5-s-Regelkreis den
  Wechselrichter lastfolgend auf die Hauslast (SunSpec Model 123 `WMaxLimPct`,
  nie auf 0) und gibt die Akku-Entladung frei, damit der Akku bei PV-Defizit
  das Haus stützt — Export aus dem Akku verhindert der Leistungsdeckel
  physikalisch. Failsafe über `WMaxLimPct_RvrtTms`: Fällt DVhub aus, hebt der
  Wechselrichter das Limit selbst wieder auf. Neue Einstellungen unter
  „Nulleinspeisung bei Abregelung" (`zeroFeedIn.*`).
- **Lizenz-Aktivierung in einem Schritt.** „Aktivieren" bindet die Lizenz
  jetzt automatisch an die Box — der bisher nötige zweite Klick auf „An diese
  Box binden" entfällt (der Button bleibt als Fallback). Bereits aktivierte,
  aber nie gebundene Bestands-Lizenzen werden bei der nächsten periodischen
  Prüfung automatisch nachgebunden. Zusätzlich ist die Schlüssel-Eingabe
  robust gegen Zeilenumbrüche/Leerzeichen aus kopierten Lizenz-Mails.
- **Nacht-Reserve-Status sichtbar.** Der EOS-Inspector zeigt eine neue Karte
  „Nacht-Reserve" mit dem wirksamen Zustand der EOS-Übernacht-Reserve
  (aktiv/aus, Verkaufs-Marge, Blackout-Puffer, Wasserfall-Modus) — bisher war
  diese serverseitige Konfiguration in der Oberfläche unsichtbar. Der
  Hilfetext der (unverwandten) „Forecast-aware Reserve" der Kleinen
  Börsenautomatik grenzt die beiden Features jetzt klar ab.
- **Standard-Werte sichtbar.** Leere Einstellungs-Felder zeigen ihren wirksam
  greifenden Standard als Platzhalter („Standard: X") — aktive Default-Werte
  sind damit nicht mehr unsichtbar.
- **Steuerbefehl-Verifikation (Opt-in, experimentell).** Neuer
  Read-after-Write-Regelkreis: Nach jedem Steuerbefehl liest DVhub den
  Ist-Zustand vom Gerät zurück und schreibt bei Abweichung automatisch neu
  (`schedule.controlWriteVerify.enabled`, Standard aus). Feldtest auf einer
  Victron/Modbus-Anlage bestanden.
- **Echte DC-Akku-Leistung am Fronius GEN24** via SunSpec Model 160
  (`batteryPowerW`) — Grundlage für genauere Akku-Telemetrie und -Historie.
- **Fronius M124: Kunden-Registerwerte werden vor dem ersten Sperren
  restart-fest gesichert** und bei der Freigabe wiederhergestellt.
- **EOS → E-Auto-Mitoptimierung** als Beta-Karte in den Einstellungen
  zuschaltbar; die **DV-EOS-Endpunkt-URL** ist im Integrations-Drawer
  editierbar (beliebige EOS-Installation anbindbar).
- **PV-Nowcast** ist im bezahlten Plan jetzt automatisch aktiv (kein
  separater Schalter mehr).
- **EOS-Fork (Beta, standardmäßig aus):** Wasserfall-Reserve-Release
  (`EOS_RESERVE_WATERFALL`) und lastabhängige
  Wechselrichter-Wirkungsgradkurve (`EOS_INVERTER_EFF_CURVE`) liegen dem
  EOS-Drop-in bei — Aktivierung bewusst nur serverseitig, Replay-validiert.

### Behoben

- **§14a Modul 3: Fensterpreis ersetzt das Netzentgelt, nicht den ganzen
  Bezugspreis** (Issue #11). Bei dynamischem Tarif wurde der
  Hoch-/Tiefphasen-Bruttopreis fälschlich als absoluter Bezugspreis
  angesetzt — betroffen waren Slot-Preise, History-Chart und die
  EOS-Optimierung. Festpreis-Tarife behalten die bisherige Semantik.
- **Zeitplan-Vorschau zeigte nach einem Leistungs-Upgrade weiter „Akku
  16000".** Der Vorschau-Cap folgt jetzt der Leistungs-Kette
  (`akkuAcLimitW → maxDischargeW → maxChargeW → inverterMaxPowerW`) statt
  einem hartcodierten 16-kW-Wert.
- **Fronius: Meter-Kalibrierung + Hauslast-Ableitung** am Kunden-GEN24
  verifiziert; **Not-Halt** erzeugt kein irreführendes
  `neutralize_failed`-Fehlerlog mehr, wenn kein gridSetpointW-Stellpfad
  aktiv ist; **`feedExcessDcPv`-API** antwortet auf Sequenz-Profilen ehrlich
  (Modbus-exception-2-Bug).
- **VRM-Forecast ohne Token** erzeugt keinen Log-Spam mehr
  (`vrm_forecast_read_empty` still bzw. auf 1×/15 min gedrosselt).
- **Einstellungen:** PV-Prognose-Quelle zeigt ehrliche Ensemble-Labels;
  tote „ML & Forecast-Korrektur"-Karte entfernt.

## [1.0.3] - 2026-07-11

Bugfix-/Stabilisierungs-Release. Führt das **Beta-Flag für Herstellerprofile**
ein: ungetestete Treiber (Fronius, Deye, MQTT-Bridge) bleiben damit aus dem
Stable-Kanal heraus und sind nur noch im Bleeding-Edge-Kanal sichtbar, bis ihr
Test an echter Hardware bestanden ist. An der Victron-Steuerung ändert dieses
Release nichts.

### Neu

- **Beta-Flag für Herstellerprofile:** Ein Herstellerprofil kann sich als
  `"beta": true` markieren. Solche Profile erscheinen im Hersteller-Dropdown
  nur, wenn der Update-Kanal auf „Bleeding Edge (Dev)" steht — im
  Stable-Kanal sind sie unsichtbar, damit unfertige Treiber nicht versehentlich
  in einer Produktivumgebung landen. Ein bereits aktiv gewähltes Beta-Profil
  bleibt immer sichtbar. Markiert sind aktuell `fronius`, `deye-lv` und
  `bridge-mqtt` (Test an echter Hardware ausstehend — Tester bitte melden:
  info@bikinibottom.capital).
- **Fronius GEN24 (Beta): Abregelung über Batteriesteuerung statt
  Leistungskappung:** Die DV-Abregelung nutzt jetzt die
  SunSpec-Model-124-Batteriesteuerung — derselbe Weg, den evcc fährt:
  „keine Einspeisung" zwingt den PV-Überschuss in den Speicher
  (`StorCtl_Mod=2` + `OutWRte=-100 %`), das Haus bleibt aus PV+Akku versorgt;
  die Freigabe stellt den Normalbetrieb wieder her (`0` / `100 %`). Das in
  1.0.2 deaktivierte `WMaxLimPct`-Verfahren (kappte die gesamte
  Wechselrichter-Leistung) ist vollständig entfernt. Hinweis: Bei vollem
  Speicher kann wieder eingespeist werden — eine garantierte Nulleinspeisung
  braucht zusätzlich das geräteseitige Fronius-Export-Limit. Voraussetzung:
  Energiekosten-Assistent (ECA) in Solar.web deaktiviert.
- **Universal-MQTT-Herstellerprofil (`bridge-mqtt`, Beta):** Neues offizielles
  Herstellerprofil „Universal (MQTT-Bridge)" — jeder nicht nativ unterstützte
  Wechselrichter (Deye, Growatt, …) wird über eine kleine MQTT-Bridge nach dem
  dokumentierten Venus-Topic-Schema angebunden (erster Baustein des
  v1.1-Multi-Vendor-Plans, D-27). Broker-URL und Portal-ID sind jetzt direkt in
  den Einstellungen konfigurierbar (`victron.mqtt.*` ist nicht mehr
  profil-verwaltet; leere Felder nutzen die Profil-Defaults) — der bisherige
  Datei-Edit an `victron.json` entfällt. Das Hersteller-Dropdown listet
  Profile dynamisch aus dem `hersteller/`-Ordner (inkl. Anzeigename aus dem
  neuen `label`-Feld), Installer und Updater legen neue mitgelieferte Profile
  auf Bestandsboxen nach (ohne bestehende Dateien zu überschreiben), und der
  Einrichtungs-Assistent setzt einen vorkonfigurierten Hersteller nicht mehr
  auf Victron zurück.

### Behoben

- **Hersteller-Dropdown zeigte eine interne Datei:** Die Manifest-Datei
  `.shipped-hashes.json` (Baseline der Profil-Updates aus 1.0.2) tauchte als
  wählbarer „Hersteller" im Dropdown auf. Versteckte Dateien werden jetzt
  übersprungen.

## [1.0.2] - 2026-07-11

Bugfix-Release. Behebt gemeldete Multi-Vendor-/Steuerungs-Issues aus dem Feldtest.

### Behoben

- **#3 Fronius (Beta) legte Hybrid-Anlagen lahm:** Die DV-Abregelung mappte die
  Victron-„Nulleinspeisung" auf SunSpec Model 123 `WMaxLimPct=0` — das kappt die
  GESAMTE Wirkleistung des Wechselrichters, nicht nur die Netzeinspeisung. Bei
  GEN24 + Batterie lud die PV nur noch den Speicher, das Haus zog Netzstrom. Die
  aktive Abregelung ist in Stufe 1 jetzt deaktiviert (DVhub schreibt kein
  `WMaxLim`-Register mehr); die korrekte Export-Limitierung folgt mit dem
  Soft-ESS-Regler. Rücksetz-Anleitung: `docs/FRONIUS-ABREGELUNG-RUECKSETZEN.md`.
  Die MinRsvPct-Anzeige (lieferte `0xFFFF`) ist ebenfalls deaktiviert.
- **#10 Victron: Dynamische Regelung blieb nach dem Deaktivieren aktiv:** Die
  Venus-Settings `OvervoltageFeedIn`/`PreventFeedback` (reg 2707/2708) sind
  persistent; DVhub ließ seine zuletzt gesetzte Sperre stehen. Jetzt gibt DVhub
  die Einspeisung beim Deaktivieren der Steuerung (und bei jedem Start mit
  deaktivierter Steuerung) einmalig aktiv wieder frei — es setzt keine Sperre bei
  deaktivierter Steuerung. Offenlegung + manuelle Rücksetz-Wege:
  `docs/VICTRON-DYNAMISCHE-REGELUNG-ABSCHALTEN.md`.

### Neu

- **Herstellerprofil-Updates erreichen Bestandsboxen (T-MANAGED-VENDOR-PROFILES):**
  Bisher wurde ein vorhandenes Herstellerprofil beim Update NIE überschrieben, sodass
  Profil-Bugfixes (wie der Fronius-Fix) Bestandsanlagen nicht erreichten. Jetzt
  aktualisiert der Installer/Updater ein UNVERÄNDERTES Profil auf die neue Version,
  lässt aber vom Operator geänderte Profile (z. B. `victron.json` auf
  `transport=mqtt`) unangetastet und legt die neue Version als `<name>.dist` daneben.
- **Gezielter Commit-Pin im Self-Update:** Beta-Tester können im Bleeding-Edge-Kanal
  einen bestimmten Commit installieren (Eingabefeld in den Einstellungen bzw.
  `ref` an `/api/admin/update/apply`) — mit Erreichbarkeits-Anker gegen `origin/main`.
- **Deye-Direktanbindung (Beta):** Herstellerprofil „Deye SUN-…SG04LP3 (LV, 3-phasig)"
  für Telemetrie + DV-Abregelung über ein RS485-Ethernet-Gateway
  (`docs/DEYE-ANBINDUNG.md`); Fronius-GEN24-SunSpec-Profil (Beta).

## [1.0.1] - 2026-07-09

Bugfix-Release. Behebt gemeldete GitHub-Issues aus dem 1.0-Feedback.

### Behoben

- **#2 Min-SOC:** wird serverseitig auf 5%-Schritte gerundet. Venus OS akzeptiert
  den SOC-Mindestwert nur in 5er-Schritten — krumme Werte (z. B. 23%) sprangen
  zuvor auf ~20% zurück.
- **#8 DV-Schnittstelle abschaltbar + Not-Halt:** Die aktive Anlagensteuerung
  lässt sich jetzt in den Einstellungen deaktivieren — wichtig für Volleinspeiser
  mit fester EEG-Vergütung, deren PV sonst ungewollt abgeregelt wurde. Zusätzlich
  gibt der Not-Halt die dynamische PV-Abregelung jetzt korrekt wieder frei.
- **#9 MQTT-Aktivierung:** Das Speichern der MQTT-Konfiguration zeigt nun den
  erforderlichen Neustart-Hinweis (MQTT verbindet beim Boot) — vorher schien das
  Aktivieren wirkungslos.
- **#9 „Instabil"-Anzeige:** Die Verbindungs-Einstufung „Instabil" hing bis zu
  24 Stunden nach — ein einmaliger Fehler-Burst beim Einrichten markierte die
  Anlage stundenlang als instabil, obwohl längst alles lief. Jetzt zeigt sie nur
  noch **aktuelles** Flappen (letzter Fehler < 15 min) und erholt sich selbst.
- **#7 Kein API-Token mehr im LAN:** Der Standard ist jetzt „LAN offen" — im
  lokalen Netz ist kein API-Token nötig (behebt „Speichern fehlgeschlagen:
  unauthorized"). Härtung bleibt optional (Einstellungen → Sicherheit).
- **#6 / #7 Hilfetexte:** Präzisere Anleitungen für VRM (Portal-ID vs. Site-ID,
  Access-Token) und den Netzzähler (Modbus-RTU-Altzähler wie EM540/ET340 werden
  über das Victron-System gelesen).

### Neu

- **#5 AC-PV-Position wählbar:** Bei AC-gekoppelter PV (eigener String-Wechsel-
  richter am Victron-System, z. B. SMA oder Fronius) kann die Verdrahtungsposition
  gewählt werden: **Am Verbraucher-Ausgang** (Standard), **Am Netz-Eingang** oder
  **Am Generator-Eingang**. Hintergrund: Das Victron-GX führt die AC-PV-Leistung
  je nach Anschlussstelle in getrennten Registern. Ein nachgerüsteter Wechsel-
  richter am Netz-Eingang wurde dadurch bisher nicht als PV erkannt, sondern als
  Netzbezug verbucht — die neue Einstellung ordnet die Erzeugung korrekt zu, ganz
  ohne separaten Netzzähler.

## [1.0.0] „Sushi" - 2026-07-08

> Codename **„Sushi"** — gewidmet dem jungen Kater, der die Entwicklung begleitet
> hat: Tastaturen inspiziert, Logs überwacht und dafür gesorgt, dass kein
> Entwickler zu produktiv wurde. _This release is dedicated to him._

<!-- Veröffentlichungsdatum = Datum des operator-gegateten `v1.0.0`-Git-Tags. -->

Erstes öffentliches v1.0-Release. Konsolidiert den vollständigen Funktionsumfang
des HEMS-Ausbaus aus 0.8.0 und ergänzt ihn um fünf gezielte Go-Live-Härtungswellen
(23–27), die DVhub von „funktioniert auf der eigenen Box" zu „auslieferbar" bringen.

**Kernfunktionen (zur v1.0 ausgereift):**

- PV-/Last-Prognose-Engine (pvlib + statsforecast/LightGBM, Multi-Modell-Ensemble,
  Accuracy-Tracking, Forecast-Snapshots)
- Batterie-Optimierung: interner MILP-Optimizer (HiGHS) und Anbindung von
  Akkudoktor-EOS als externer Arbitrage-Engine mit 15-Minuten-Slots
- zweistufige Forecast-aware Börsenautomatik mit Reserve-/Hoarding-Gate und
  vorausschauender Akku-Leerung
- Aurora Design System über alle Seiten, Familien-Dashboard mit haus-zentriertem
  Energy-Flow, History-Seite mit Visualisierungs-Karten und Export
- Integrationen: Victron ESS (Modbus), MQTT mit Home-Assistant-Auto-Discovery,
  TeslaMate, Telegram-/Pushover-Benachrichtigungen, VPN-Manager
- Lizenz-Gating (Pro-Features) für die kommerzielle Auslieferung

**Deploy-Blocker behoben (Welle 1 / Phase 23):**

- TimescaleDB-Frischinstall: `timescaledb`-Default entschärft, ungegatete
  Retention-Migration (018) abgesichert
- Migrations-Runner mit Per-Migration-Fehlertoleranz; `deploy-test.sh` prüft
  jetzt echte Schema-Migrationsversionen statt nur Zeilenzahlen
- eine saubere Neuinstallation läuft ohne Crash durch

**Sichere Auslieferungs-Defaults (Welle 2 / Phase 24):**

- VPN-Config-Upload-Pfad re-auditiert
- LAN-Trust-/Host-/Proxy-Defaults gehärtet, Bootstrap-Setup-Token
  constant-time-vergleich, Redaction-Lücken geschlossen
- `family.html`-Shell hinter das Pro-Gate gelegt (explizite Route vor
  Static-Fallback)

**Steuerpfad-Korrektheit (Welle 3 / Phase 25):**

- EEG-Gate verfeinert: Selbstverbrauch/mandatory/`dc_export` passieren,
  erzwungene Netz-Entladung bleibt blockiert
- atomare (tmp+rename) Persistenz des Not-Halt-Zustands
- konfigurierbarer Modbus-Connect-Timeout (Default 5000 ms) — ein toter Host
  blockiert den Poll nicht mehr

**Forecast-Qualität (Welle 4 / Phase 26):**

- VRM/forecast_solar/open_meteo fließen ins gewichtete Ensemble (größter
  Qualitäts-Hebel)
- Inverse-MAE-Gewichte pro Slot auf vorhandene Provider renormiert
- Solcast auf Perioden-START normalisiert, Zeitzonen-Eingaben gegen ungültige
  IANA-Zonen abgesichert, §51-Stundenstreak über die View-Range-Grenze hinweg

**Test-Fundament & CI (Welle 6 / Phase 27):**

- kaputte SQLite-Test-Importpfade repariert (Suite wieder lauffähig)
- `pickMilpPlan`-Steuerpfad unter Test gestellt
- GitHub-Actions-CI (Fast-Lane + ephemeres Postgres für Migrationen + e2e),
  Setup-Wizard-Happy-Path als e2e-Test

**Release-Metadaten (Welle 5 / Phase 28):**

- Version `0.8.0` → `1.0.0`, defensiver Semver-Filter bei der Self-Update-
  Tag-Auswahl
- diese standalone `CHANGELOG.md` angelegt

**Feinschliff zum Go-Live (2026-07):**

- Historie: die Zeiträume **Woche/Monat/Jahr/Alle** hinter das Pro-Gate gelegt
  (`history-multiperiod`) — die **Tagesansicht bleibt für alle frei**; serverseitig
  (`/api/history/summary|viz/*|export` für `view≠day`) plus Dropdown-Lock mit Pro-Modal
- Forecast: güte-basierte **Ensemble-Gewichtung reaktiviert** — der Merge fiel bei
  fehlender Gestern-Accuracy still auf Gleichgewichtung zurück; jetzt Fallback auf den
  zuletzt verfügbaren Accuracy-Stand statt uniform
- Forecast: **Negativpreis-/Abregelungs-Slots aus der Accuracy ausgeschlossen** —
  abgeregelte Ist-Erzeugung verzerrte sonst MAE und Provider-Gewichte
- **pvnode-Nowcast-Tracking**: Nowcast vs Day-Ahead vs Ist je Tag
  (`/api/forecast/nowcast-track` + nächtliche Historie) — misst, wie viel die
  15-Minuten-Reruns gegenüber der Tagesprognose bringen
- Onboarding: dokumentiert, dass nach der Erstinstallation automatisch
  `onboarding.html` unter `/` erscheint (nicht `setup.html`)

## [0.8.0] - 2026-05-18 — HEMS-Ausbau

Großer Funktionssprung von der reinen DV-Schnittstelle zum Home Energy Management
System. Verdichtete Übersicht der Arbeit seit 0.4.0:

**Prognose-Engine:**

- PV-Ertragsprognose über pvlib mit Standort-/Anlagenparametern
- Lastvorhersage über statistische Modelle (statsforecast) und LightGBM
- Multi-Modell-Ensemble, Nebel-Korrektur, Accuracy-Tracking und Forecast-Snapshots
- optionale Cloud-PV-Provider (Solcast, pvnode.de) als zusätzliche Eingangsdaten

**Optimierung & Börsenautomatik:**

- interner MILP-Batterieoptimizer (HiGHS-Solver) und schnelle Heuristik
- Anbindung von Akkudoktor-EOS als externer Optimizer-Dienst
- Confidence-Gate verwirft Optimierungen bei zu unsicherer Prognose
- zweistufige Forecast-aware Börsenautomatik: Stufe 1 dimensioniert Reserve/Hoarding-Gate
  aus dem PV-Forecast, Stufe 2 („Forecast Aware++") leert den Akku vorausschauend
  mit Soft-/Hard-Limit-Taper und Live-Runtime-Clamp

**ML & Edge-KI:**

- selbstlernende ML-Korrektur des Prognosefehlers mit atomarem Modell-Swap und Schema-Guard
- Hintergrund-Retraining als Jobs, ML-Health-Überwachung
- optionales lokales LLM (TinyLlama via Ollama) für natürlichsprachige Dashboard-Kacheln
  mit deterministischem Template-Fallback und Spracherkennung
- hardware-abhängige Leistungsstufen (RAM-Tiers) im Installer

**Oberfläche & Familien-Dashboard:**

- vollständige Portierung aller Seiten auf das Aurora Design System
- Familien-Dashboard mit Haus-zentriertem Energy-Flow, MQTT-Kacheln,
  Tesla-/EV-Integration und Screensaver-Modus
- History-Seite mit 14 Visualisierungs-Karten und CSV-/Parquet-Export
- eigene Integrations-Seite inkl. MQTT-Inspector, eigener Explorer
- Tools-Seite in die Einstellungen / Status integriert

**Integrationen & Betrieb:**

- MQTT-Publisher mit Home-Assistant-Auto-Discovery, eingebauter Broker (aedes)
- TeslaMate-Anbindung mit DB-historisierten Fahrzeugwerten
- Telegram-/Pushover-Benachrichtigungen
- VPN-Manager für OpenVPN-/WireGuard-/IPsec-Tunnel
- Hersteller-Adapter-Layer, Service-orientierte Architektur
- Prometheus-Metriken unter `/api/metrics`
- TimescaleDB-Unterstützung (Continuous Aggregates & Retention)
- Multi-Schema-Telemetrie, Defence-in-Depth-Security-Hardening
- `THIRD-PARTY-LICENSES.md` als Attributionsdatei ergänzt

## [0.4.0] - 2026-03-24

- Responsive Dashboard (iPhone-Viewport), Hamburger-Navigation ohne JS
- PV-Export-Modus (nutzt `pvTotalW` statt nur DC-PV), Negativpreis-Pause
- sinnvolle Defaults bei Erstinstallation, PV-Kopplungsauswahl (AC/DC/AC+DC)
