# LG ESS Home: Akku-Steuerung über HTTPS (Beta, am Gerät ungeprüft)

Stand 23.12.2026, DVhub 1.1. Profil `lg-ess-home-http`, Treiber `crates/dvhub-actuators/src/lg_ess_http.rs`, Client
`crates/dvhub-io/src/lgess/`. **Am Gerät ungeprüft**: Es gab kein LG ESS zum Testen. Alles beruht auf fremdem Quellcode und
Berichten aus der Community (Quellen unten) und auf Tests gegen ein nachgebautes Gerät.

Das bisherige Profil `lg-ess-home` bleibt unverändert und nur lesend. Wer steuern will, wählt `lg-ess-home-http`.

## Was DVhub steuert und was nicht

Die lokale HTTPS-Schnittstelle des LG ESS (dieselbe, die die LG-App nutzt) kennt für den Akku nur drei Einstellungen.
**Einen Leistungs-Sollwert gibt es nicht.** Über Modbus (SunSpec) lässt sich nur messen und grob ein-/ausschalten.

| Zustand in DVhub | Backup-Modus | Backup-SoC | Aufladen vom Netz | Wirkung |
|---|---|---|---|---|
| Halten | an | Ladestand + 1 % (wie evcc, siehe unten) | aus | Der Akku entlädt nicht, PV darf weiter laden |
| Netzladen | an | Ladeziel (`lgEss.chargeSocPct`, Vorgabe 95 %) | an | Lädt aus dem Netz bis zum Ziel. Die Leistung legt das Gerät fest (je nach Akku etwa 3–6 kW) |
| Eigenverbrauch | gesicherte Werte | gesicherte Werte | gesicherte Werte | DVhub gibt frei, das Gerät regelt selbst |

- **Entladen mit einer bestimmten Leistung geht nicht.** Will der Plan entladen, gibt DVhub frei, und das Gerät regelt
  Eigenverbrauch.
- Netzladen startet DVhub nur, wenn der Akku mindestens 8 Prozentpunkte unter dem Ladeziel liegt. Sonst startet das Gerät
  laut Community nicht und geht in Bereitschaft.
- Geschrieben wird nur beim Wechsel des Zustands, nie im Takt:
  - Von Halten zurück zu Netzladen frühestens nach 5 min (`minModeDwellMs`).
  - Höchstens 24 Schreibversuche am Tag (`maxWritesPerDay`), für die Rückgabe 10 mehr.
  - Höchstens 6 Eintritte je Stunde (`reentryMaxPerHour`).
- **Netzladen nur, wenn die feste Ladeleistung passt:** Das Gerät lädt mit seiner eigenen Leistung (Berichte: 4–6 kW). DVhub
  schaltet Netzladen nur ein, wenn der Plan mindestens `gridChargeW` (Vorgabe 6000 W) Netzbezug für den Akku erlaubt und die
  Ladegrenze das zulässt. So überschreitet das Gerät weder den Plan noch eine Netzanschluss-Grenze. Wer die echte Leistung
  seines Geräts kennt, setzt `gridChargeW` im Profil niedriger.
- **Laufendes Netzladen übersteht Lastschwankungen:** Es endet erst, wenn der Plan weniger als die Hälfte von `gridChargeW` für den
  Akku übrig lässt. In dieser Spanne kann der Bezug über dem Plan liegen, nie über einer echten Grenze: Passen Last und volle
  Ladeleistung nicht mehr unter die Netzanschluss- oder §14a-Grenze oder greift die Akku-Hilfe (auch für Peak Shaving), endet es im
  nächsten Takt.
- **Kurze Lücke in den Messwerten:** Fehlen PV, Last oder Ladestand weniger als 30 s, führt DVhub mit den letzten Werten weiter.
  Danach gibt es zurück. Neu beginnen kann es ohne Messwerte nicht.
- **Lehnt das Gerät einen Befehl ab,** gilt er nicht als geschrieben. DVhub versucht es nach 10 s erneut, dann mit wachsendem
  Abstand bis 5 min (jeder Versuch zählt zum Tagesbudget). Soll der Befehl ein womöglich laufendes Laden aus dem Netz beenden,
  wartet DVhub höchstens 1 min: Eine Grenze (§14a, Netzanschluss) soll nicht hinter alten Ablehnungen stehen. Ob „Aufladen vom
  Netz“ am Gerät an ist, liest DVhub, bevor es zu steuern beginnt. Weiß es das nicht sicher (nach einem Neustart, oder solange
  das Gerät einen eben gesendeten Befehl noch nicht bestätigt hat), gilt die kurze Grenze.
- **Halten = Ladestand + 1 %:** Ein Backup-SoC über dem Ladestand stoppt das Entladen. Ein höherer Wert (z. B. 100 %) ließe
  das Gerät laut Community weiter aus dem Netz laden, auch mit „Aufladen vom Netz“ aus. Darum setzt DVhub wie evcc den
  Ladestand + 1. Steigt der Ladestand durch PV, zieht DVhub den Wert erst nach, wenn der Ladestand 5 Prozentpunkte darüber
  liegt (kein Write je Prozentpunkt), nie nach unten und nur, solange im Tagesbudget noch mehr als 4 Schreibversuche frei sind.
  Bis dahin darf der Akku um diese paar Punkte entladen.
- **Notstrom-Reserve des Kunden:** War der Backup-Modus vor DVhub an, setzt DVhub nie einen kleineren Backup-SoC als den
  gesicherten, weder beim Halten noch als Ladeziel. Liegt der Ladestand unter dieser Reserve, lädt das Gerät eventuell bis
  dorthin, wie es das auch ohne DVhub täte.
- Ohne frischen Ladestand beginnt DVhub keinen eigenen Zustand.

## Zwei Schalter

Beide sind ab Werk aus, und nur ein echtes `true` in der Config zählt (kein Text, keine 1). DVhub prüft beide noch einmal direkt
vor jedem Schreibbefehl.

1. „Akku-Steuerung einschalten“ (`lgEss.controlEnabled`).
2. „Ich bestätige: Kein anderes Energiemanagement und keine App-Automatik steuert diesen Akku.“ (`lgEss.alleinigerSteuerer`).

DVhub verlässt sich auf die Bestätigung und prüft nicht nach, von wem eine Einstellung am Gerät stammt. Vorher also zum
Beispiel evcc, ioBroker- oder Home-Assistant-Automatiken und Zeitpläne in der LG-App für diesen Akku abschalten.

## Sichern und Zurückgeben

Das LG ESS fällt nicht von selbst zurück. Darum ist die Rückgabe Pflicht.

1. **Vor dem ersten Befehl** prüft DVhub die Firmware (ab 10.05.7430 / R2155), liest die drei Akku-Einstellungen und speichert
   sie mit dem Gerät (Zertifikats-Fingerabdruck, dazu die Adresse) im Datenordner. Lassen sie sich nicht lesen oder nicht
   speichern, steuert DVhub nicht.
2. **Solange diese Sicherung gespeichert ist, steht die Rückgabe aus**, auch über einen Neustart. DVhub überschreibt eine
   vorhandene Sicherung nie mit neu gelesenen Werten (am Gerät stehen dann ja DVhubs eigene).
3. **Zurückgegeben wird** bei Eigenverbrauch im Plan, wenn einer der beiden Schalter aus ist, nach zwei Minuten ohne frischen
   Sollwert, beim Herunterfahren und beim Not-Halt. Nach einem Neustart ohne neuen Plan ebenso.
4. **Bestätigen:** Meldet das Gerät Erfolg, führt DVhub nicht mehr, behält die Sicherung aber noch. Es liest frühestens 20 s später
   zurück und löscht sie erst, wenn das Gerät die Kundenwerte zeigt (`lgess_restore_confirmed`). War der Backup-Modus vor
   DVhub aus, zählt der Backup-SoC dabei nicht, weil er dann nichts bewirkt. Tritt DVhub vorher wieder ein,
   gilt weiter die alte Sicherung. Das übersteht auch einen Neustart. Wer in dieser Zeit in der App etwas ändert, bekommt noch
   einmal die Werte von vor DVhub.
5. **Scheitert die Rückgabe** (abgelehnt, nicht erreichbar oder nicht übernommen), bleibt die Sicherung. DVhub wiederholt nach
   30 s, dann mit doppeltem Abstand bis höchstens 15 min; solange das Gerät womöglich aus dem Netz lädt, höchstens 1 min. Beim
   1., 2., 4., 8. … Fehlschlag steht `lgess_restore_failed` mit den Werten zum Einstellen von Hand im Protokoll. Vor jeder Rückgabe
   bestätigt DVhub seine Anmeldung neu; das zählt nicht als Schreibversuch.
6. **Not-Halt:** DVhub schreibt nur noch die Rückgabe. Sie gilt als „nicht zurückgesetzt“, bis das Rücklesen die Kundenwerte zeigt.
   Kommt sie nicht an oder übernimmt das Gerät sie nicht, wiederholt DVhub höchstens fünfmal innerhalb von zwei Minuten; ein
   erneuter Druck beginnt neu. Danach liest DVhub nur noch. Bleibt sie offen, folgt sie, sobald der Not-Halt aufgehoben ist.
   Ist ein anderes Gerät eingetragen und die Steuerung ausgeschaltet, zeigt DVhub „nicht feststellbar“ und hebt die
   Kundenwerte des alten Geräts auf.
7. **Nur ans richtige Gerät:** DVhub erkennt das Gerät am Zertifikat, nicht an der Adresse.
   - **Neue Adresse, gleiches Zertifikat** (zum Beispiel neue IP vom Router): dasselbe Gerät. Einfach die neue Adresse eintragen. Die
     Sicherung gilt weiter, auch eine beiseitegelegte, und DVhub gibt sie dort zurück.
   - **Anderes Zertifikat:** für DVhub ein anderes Gerät. Es schreibt dort nichts und schickt auch kein Passwort. Nach einem Tausch
     zuerst am neuen Gerät in der LG-App die eigenen Einstellungen prüfen, dann die Akku-Steuerung aus- und nach etwa einer Minute
     wieder einschalten. Dann sichert DVhub die Werte des neuen Geräts. Die alten Werte stehen im Protokoll und bleiben gespeichert;
     kommt das alte Gerät wieder, gelten sie dort.
   - **DVhubs eigene Werte werden nie als Kundenwerte gesichert:** Hat das Gerät ein neues Zertifikat und stehen dort noch genau
     Werte, die DVhub selbst gesetzt hat, sichert und steuert DVhub nicht. Die Meldung `own_values_on_device` nennt die Werte von
     vor DVhub. Diese in der LG-App einstellen; danach steuert DVhub von selbst weiter.
   - **Anderes Profil gewählt, Rückgabe noch offen** (zum Beispiel das Anzeige-Profil nach einem Absturz): Solange Adresse und Passwort
     des LG noch eingetragen sind, gibt DVhub zurück. Sonst nennt die Meldung `battery_actuator_orphan` die Werte für die LG-App.
8. **Tagesbudget:** höchstens 24 gewöhnliche Schreibversuche am Tag (`maxWritesPerDay`), gezählt direkt am Schreibbefehl und über
   Neustarts hinweg. Rückgaben zählen mit, haben aber 10 Versuche Reserve darüber hinaus. Ist auch die leer, versucht
   DVhub die Rückgabe noch einmal je Stunde. Der Tag wechselt um 0 Uhr UTC.
9. **Herzschlag:** Jede Minute liest DVhub die Einstellungen zurück (`deviceRecheckMs`). Zeigt das Gerät 20 s nach dem letzten
   Befehl etwas anderes, sendet DVhub seinen Zustand im nächsten Takt erneut, im Tagesbudget. Ist das Budget leer, gibt DVhub zurück.
10. **Springt der Plan zurück**, bevor das Gerät den letzten Befehl übernommen hat, sendet DVhub den gewünschten Zustand trotzdem.
11. **Jeder Schreibbefehl einzeln durchs Tor:** Direkt vor dem PUT prüft DVhub Schalter, Profil, Zugang und Gerät mit der aktuellen
    Config. `DVHUB_READ_ONLY=1` sperrt alles, auch die Rückgabe. Lesen geht weiter.

12. **Gerät antwortet nicht:** Jede Anfrage hat höchstens 2,5 s, ein Schritt zusammen höchstens etwa 5 s, damit der Regeltakt nicht
    stehen bleibt. Danach fragt DVhub erst nach 30 s wieder, dann mit doppeltem Abstand bis 5 min (`lgess_unreachable`).

## Bekannte Grenzen (nehmen wir hin)

- **Beim Beenden** (Neustart, Update, Herunterfahren) hat die Rückgabe höchstens 4 s, weil DVhub nach insgesamt 9 s beendet wird.
  Antwortet das Gerät nicht rechtzeitig, bleibt der letzte Zustand stehen, bis DVhub wieder startet; dann holt es die Rückgabe nach.
- **Änderungen in der LG-App werden überschrieben.** Wer Backup-Modus, Backup-SoC oder „Aufladen vom Netz“ in der App ändert,
  während DVhub steuert, findet kurz danach wieder DVhubs Werte und nach der Rückgabe die Werte von vor DVhub. Dauerhaft ändern:
  erst die Akku-Steuerung in DVhub ausschalten, dann in der App einstellen.
- **Auch viel später noch einmal möglich:** Endet DVhub im Halten oder Netzladen, ohne zurückzugeben (Absturz, Stromausfall, Gerät
  beim Beenden nicht erreichbar), oder ohne die Rückgabe noch bestätigen zu können, bleibt die Sicherung liegen. Wer danach in
  der LG-App etwas ändert, dem kann DVhub das **beim nächsten Start einmal überschreiben**, auch Tage oder Wochen später. Nach
  dem Start also die Einstellungen in der App prüfen und bei Bedarf neu setzen, sobald `lgess_restore_confirmed` im Protokoll steht.
- **Zwei Steuerungen am selben Akku** überschreiben sich gegenseitig. DVhub erkennt das nicht.
- **Fällt DVhub ganz aus, bleibt der letzte Zustand stehen** (nächster Abschnitt).

## Wenn DVhub ausfällt: was am Gerät stehen bleibt

- **Absturz, Stromausfall der Box oder Netzwerk weg im Zustand Halten:** Der Akku entlädt nicht mehr, das Haus bezieht vom Netz.
- **Dasselbe im Zustand Netzladen:** Das Gerät lädt bis zum Ladeziel aus dem Netz und hält dann.
- **Läuft DVhub wieder**, findet es die Sicherung. Kommt kein frischer Sollwert, gibt es sie zurück.

**Von Hand zurückstellen**, wenn die Box länger weg ist:

1. Die Werte von vor DVhub heraussuchen: im Protokoll das Ereignis `lgess_saved` („LG-Akku-Einstellungen vor DVhub: …“) oder im
   Datenordner die Datei `battery_actuator_lg-ess-home-http.json` unter `driverState.backup`. Am besten einmal beim Einrichten
   notieren.
2. In der LG-App die Akku-Einstellungen öffnen und Backup-Modus, Backup-SoC und „Aufladen vom Netz“ auf diese Werte stellen. (Die
   genaue Menübezeichnung in der App ist ungeprüft.)
3. Ohne bekannte Werte: „Aufladen vom Netz“ aus und den Backup-SoC auf die gewünschte Notstrom-Reserve, zum Beispiel 10–20 %. Dann
   entlädt der Akku wieder.
4. Startet die Box später wieder, gibt sie einmal ihre gespeicherten Werte zurück.

## Zertifikat (TLS)

Das LG ESS hat ein selbstsigniertes Zertifikat. DVhub nimmt nicht einfach alles an:

- **Erster Kontakt:** DVhub merkt sich den SHA-256-Fingerabdruck des Zertifikats (`lgess_tls_pins.json` im Datenordner).
- **Danach** nimmt DVhub nur noch genau dieses Zertifikat an. Bei einem anderen bricht die Verbindung ab, bevor das Passwort
  hinausgeht. Die Meldung „Zertifikat weicht ab“ nennt beide Fingerabdrücke.
- **Fingerabdruck fest eintragen:** `lgEss.certSha256` wiegt schwerer als der gemerkte. Das ist sicherer, weil sonst der
  erste Kontakt der einzige ungeschützte Moment ist. Es ist auch der Weg nach einem Gerätetausch.
- Ist die Datei mit den gemerkten Zertifikaten unlesbar oder kaputt, verbindet sich DVhub gar nicht (kein neues Lernen). Dann
  die Datei prüfen oder löschen oder den Fingerabdruck fest eintragen.
- Die Signatur im Handshake prüft DVhub weiter. Der Gerätename wird nicht geprüft (LG-Zertifikate passen nicht zur IP).

## Einrichten (Feldtest)

1. Firmware am Gerät prüfen: ab 10.05.7430 (R2155).
2. Im Installateur-Menü [PCS] Modbus freigeben (für die Messwerte, wie beim Anzeige-Profil).
3. In DVhub den Hersteller „LG ESS Home 8/10 (Modbus + HTTPS)“ wählen und die Adresse eintragen.
4. Unter „LG-ESS-Steuerung per HTTPS“ das Benutzerpasswort eintragen, mit dem man sich in der LG-App am Gerät anmeldet
   (kein Installateur-Passwort).
5. Die aktuellen Akku-Einstellungen aus der LG-App notieren. Andere Steuerungen für diesen Akku abschalten.
   Dann beide Schalter setzen (ab Werk aus) und den Netz-Sollwert unter „Steuern“ einschalten.
6. Beobachten und festhalten:
   - Status des Aktors `lg-ess-home-http` (`owns`, `mode`, `reason`).
   - Die LG-App muss denselben Backup-SoC zeigen.
   - Wann Netzladen anläuft.
   - **Echte Ladeleistung messen** (Netzbezug minus Hauslast, bei niedrigem, mittlerem und hohem Ladestand) und den höchsten Wert
     als `gridChargeW` eintragen. Danach entscheidet sich auch, ob Netzladen nahe der Netzgrenze einen Abstand beim Beenden braucht.
   - Ob der Akku nach dem Halten wieder entlädt (Standby-Eigenheit, siehe unten).
7. Not-Halt einmal auslösen. Die LG-App muss danach wieder die alten Werte zeigen.

## Offene Punkte (am Gerät zu klären)

- Ob das Gerät immer in 2,5 s antwortet (mit TLS-Aufbau). Ist es langsamer, meldet DVhub „nicht erreichbar“ und steuert nicht.
- **Ist das Zertifikat je Gerät einmalig?** Davon geht DVhub aus (Punkt 7). Hätten alle LG ESS dasselbe, hielte DVhub ein getauschtes
  Gerät an einer neuen Adresse für das alte und gäbe ihm dessen Werte zurück. Vor der Freigabe die Fingerabdrücke zweier Geräte
  vergleichen. Sind sie gleich, zusätzlich die Seriennummer prüfen (laut Community `pms.serialno` in `systeminfo`).
- **Kommt DVhub überhaupt auf das Gerät?** Vor dem Gerätetest das Zertifikat eines echten LG ESS ansehen (Version, Schlüsselart und
  -länge). DVhub prüft die Signatur im TLS-Handschlag mit rustls/webpki. Ein Zertifikat nach X.509 v1 oder mit RSA unter 2048 Bit
  lehnt das vermutlich ab, bevor der Fingerabdruck zählt. Dann sendet DVhub nichts und kann nicht steuern.
- Ob es neue Einstellungen in 20 s übernimmt und danach zurückliest.
- **Standby-Eigenheit** (ioBroker #49, Community): Hat der Akku den Backup-SoC erreicht, entlädt er nach dem Senken teils
  erst nach etwas Laden oder Stopp/Start wieder. evcc schickt dafür einen kurzen Ladepuls. DVhub tut das bewusst nicht, weil
  das Netzladen ohne Auftrag wäre. Am Gerät zu prüfen.
- Die Ladeleistung beim Netzladen ist fest und nicht einstellbar. Peak Shaving muss das einplanen.
- Ob die TLS-Verfahren des LG-Servers zu rustls passen (nur ECDHE, TLS 1.2/1.3), ist ungeprüft.
- Die Lesefelder (`backup_setting`, `backup_soc`, `auto_charge` unter `/v1/user/setting/batt`) sind nur aus ioBroker
  belegt. evcc liest sie nicht.
- Die Zahl der Eintritte je Stunde liegt nur im Speicher; ein Neustart setzt sie zurück.
- Halten mit Ladestand + 1 % liegt nah am Ladestand und kann die Standby-Eigenheit auslösen (unten). evcc macht es genauso.

## Quellen (abgerufen 21.12.2026)

- evcc `meter/lgpcs/lgpcs.go`, `meter/lgess.go`: Login, `PUT /v1/user/setting/batt`, Firmware-Grenze 7430.
  https://github.com/evcc-io/evcc
- ioBroker.lg-ess-home 0.4.1 `lib/LgEss.js` (Lesefelder) und Issue #49 (Verhalten am Gerät).
  https://github.com/Morluktom/ioBroker.lg-ess-home
- pyess (Login, Ablauf der Sitzung). https://github.com/gluap/pyess
- Recherche DVhub: `.planning/docs/research/2026-11-15-lgess-modbus-control-spec.md`
