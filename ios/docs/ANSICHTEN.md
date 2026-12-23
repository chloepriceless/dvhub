# Ansichten der DVhub-Apps (iOS und Android)

Gemeinsame Vorlage für beide Apps: woher die Werte kommen, wie sie gerechnet werden und was bei fehlenden Daten
erscheint. Referenz sind immer der Server und die Weboberfläche (`dvhub/`), nie eine der Apps.

**Testdaten:** `ios/docs/testdaten/*.json`, je Fall `http` (Status der Antwort), `input` (Antwort der Box) und `expected`.
Die erwarteten Werte rechnet `ios/tools/ansichten-testdaten.mjs` mit dem echten Server- und Web-Code. Nach Änderungen
dort neu erzeugen; `--check` vergleicht nur. Beide Apps prüfen ihre Parser gegen dieselben Dateien.

**Überall gilt:** Ein fehlender Wert (`null` oder nicht vorhanden) bleibt leer: „–“ als Zahl, eine Lücke im Diagramm.
Er wird nie 0 und nie überbrückt. Eine gemessene 0 bleibt 0.

**Regeln der Apps zu „unbekannt“** (kein Vorbild im Web, Beispiele in `ViewModelTests.swift`):

- **Erlös und Kosten heute:** Ohne Zählerwerte meldet auch der Kurzstatus dreimal 0 €. Sind alle vorhandenen Beträge 0,
  gelten sie nur dann als gemessen, wenn die Box einen Zählertag nennt (`costs.day` in `/api/status` oder `day` in
  `/api/costs`). Sonst steht überall „–“, auch in Widgets und Kurzbefehlen. Ein einzelner fehlender Betrag wird nicht
  aus den anderen berechnet. Ein echter 0-€-Tag mit Zählertag bleibt sichtbar.
  Einzelabrufe (Widgets, Kurzbefehle) fragen `/api/costs` nur in diesem unklaren Fall ab und merken sich die Antwort je
  Anlage: „gezählt“ bis zum Tagesende in deutscher Zeit, „nicht gezählt“ und „keine Antwort“ eine Stunde. Offene Ansichten
  nehmen den vollen Status und fragen nicht extra.
- **Netz netto:** Sind beide Richtungen bekannt, gilt Bezug − Einspeisung. Ist nur eine bekannt, zählt sie nur, wenn sie
  größer als 0 ist. Sonst ist das Netz unbekannt, nicht „ausgeglichen“.
- **Historie:** Fehlende Einnahmen oder Kosten bleiben „–“. Fehlt eins davon, gibt es kein errechnetes Netto. Fehlende
  Tages- und Monatswerte sind eine Lücke. Netto ist wie im Web Einnahmen − Netzbezug (`HistoryFigures.netEur`), ohne
  Gestehungskosten; das Feld `netEur` der Box zieht sie ab. Ohne eine einzige Viertelstunde mit Daten sind alle Zahlen „–“.
- **Historie, Vergleich:** Ein laufender Zeitraum steht nur gegen denselben Abschnitt des vorigen (Tag bis zur gleichen
  Uhrzeit, sonst nur abgeschlossene Tage bzw. Monate) und die Karte sagt das. Fehlen einer Seite Daten (weniger als 95 %) oder lässt sich
  die Zahl für den Abschnitt nicht summieren (Autarkie am laufenden Tag, Akku-Verlust, Zyklen), steht kein Vergleich da.
- **Energie je Viertelstunde:** Fehlen alle Flüsse einer Zeile (auch die vier des zweiten Akkus, `second…`), ist sie eine
  Lücke.
- **Anteilsbalken:** Fehlt ein Teil, erscheinen keine Prozentwerte.

## Statussatz (Überblick)

Ein Satz über allem: was die Anlage tut, warum und was als Nächstes kommt. Vorbild für Android ist `PlantSentence` in
`ios/DVhubLink/Sources/DVhubLink/Overview.swift`, die Fälle stehen in `OverviewTests.swift`. **Grundsatz:** Der Satz sagt nur, was
gemessen ist oder was die Box ausdrücklich meldet. Fehlt der Grund oder der nächste Schritt, fehlt er auch im Satz.

**Daten:** Kurzstatus (Leistungen, Not-Halt, Alarme, `controls`), `/api/status` → `schedule.active.gridSetpointW.source` und
`schedule.rules` (nur, wenn höchstens drei Minuten alt), `/api/eos/plan`.

**Vorrang** (der erste zutreffende Fall gewinnt):

| Rang | Fall | Hauptzeile | Zusatz |
|---|---|---|---|
| 1 | Not-Halt, auch der zuletzt gemeldete ohne Verbindung | „Not-Halt aktiv“ | „DVhub gibt der Anlage nichts vor“ bzw. „keine Verbindung, Stand …“; kein nächster Schritt |
| 2 | keine Verbindung | „Verbinde …“ / „Keine Verbindung zur Anlage“ | „Stand …“; nichts über „jetzt“ |
| 3 | `telemetryFrozen` | „Messwerte eingefroren“ | „die Werte unten können veraltet sein“ |
| 4 | Alarme | Zahl der Alarme | erster Alarmtext, nächster Schritt |
| 5 | Direktvermarkter (`curtailed` oder `limitPct` < 100) | „Direktvermarkter begrenzt auf … %“ | was geschieht, nächster Schritt |
| 6 | §14a aktiv | „§14a: höchstens … kW“ | wie 5 |
| 7 | Negativpreis-Schutz aktiv | „Negativer Preis: Einspeisung aus“ | wie 5 |
| 8 | Einspeisung gesperrt | „Einspeisung gesperrt“ | wie 5 |
| 9 | Normalbetrieb | was messbar geschieht | Grund, nächster Schritt |

**Was messbar geschieht:** Akku + heißt laden, Beträge unter der Ruheschwelle des Energieflusses (`FlowEdge.idleW`) zählen als 0. Woraus der Akku
lädt, steht nur da, wenn eine Quelle mindestens 80 % deckt: „Akku lädt mit Solarstrom“, „Akku lädt aus dem Netz“, sonst „Akku lädt“.
Entladen: „Akku versorgt das Haus“, bei Einspeisung ohne passenden Solarüberschuss „Akku speist ins Netz ein“. Ruht er: „Akku hält“,
dazu „Haus am Netz“ oder „Überschuss ins Netz“. Ohne Akkuwert zählt nur das Netz.

**Grund** (`SetpointOrigin`): EOS-Plan, Optimierer, Börsenautomatik, Zeitplan, von Hand gesetzt, Grundeinstellung. `rule:<id>` verweist auf eine
Regel in `schedule.rules`. Eine unbekannte Quelle ergibt keinen Grund. **Satz und Liste nennen immer denselben Grund:** den des laufenden
Schritts (`PlanSteps.currentOrigin`, siehe unten).

## Not-Halt: Geräte noch nicht zurückgesetzt

DVhub 1.1 nimmt im Not-Halt die letzten Vorgaben an den Geräten zurück. Ist etwas offen oder läuft der erste Durchgang, trägt der Kurzstatus
`emergencyStopRelease` (Form wie `/api/status` → `emergencyStop.release`). Dann sagt die App nie nur „DVhub gibt der Anlage nichts vor“.
Logik: `HaltRelease`, Fälle in `HaltReleaseTests.swift`. Gezeigt wird es nur bei aktivem Not-Halt, im Statussatz und je Gerät unter „Steuern“.

| Gerät | Anzeige |
|---|---|
| `running` / `released` | „wird zurückgesetzt“ / „zurückgesetzt“ |
| `retrying` | „nicht zurückgesetzt · Versuch 2 von 5“ |
| `failed` oder unbekannter Zustand | „nicht zurückgesetzt · aufgegeben“ |
| `outcome: notDelivered` | „nicht zurückgesetzt, Befehl kam nicht an“ |
| `outcome: accepted` | „Abschaltbefehl angenommen, vom Gerät nicht bestätigt“ |
| `outcome: unknown` | „nicht feststellbar, ob zurückgesetzt“ |

Darunter steht, was zu tun ist. Versucht DVhub es nicht weiter, lässt sich der Not-Halt noch einmal auslösen, mit derselben Rückfrage und Bestätigung.
Antwortet DVhub beim Auslösen mit `releasePending: true`, ist das kein Fehler: „DVhub setzt die Geräte gerade zurück.“

## Nächste Schritte (oben auf „Plan“, breit auch auf dem Überblick)

Liste aus Uhrzeit, was geschieht und Grund. Logik: `PlanSteps` im Paket. **Der Statussatz nennt immer den ersten kommenden Schritt
derselben Liste**, höchstens einen Tag voraus.

- **Quelle:** der EOS-Plan, aber nur, wenn im Zeitplan mindestens eine eingeschaltete Regel von EOS steht. Sonst ist er eine Vorschau und zählt nicht. Gibt er nach
  dem laufenden Schritt nichts mehr vor, gelten die eingeschalteten Regeln mit Ziel `gridSetpointW` der nächsten 24 Stunden (täglich,
  über Mitternacht erlaubt).
- **Vorrang wie in der Box** (`schedule-eval.js`, `effectiveTargetValue`): je Zeitpunkt genau eine Vorgabe. Regeln von Hand gehen vor EOS-Plan und
  Automatik, sonst gilt die erste der Liste. Überschneidungen werden an den Grenzen geteilt. Ende = Beginn gilt nie; Regeln mit `slotTs` gelten nur bis
  `slotEndTs` (sonst 15 Minuten).
- **Text** nach `zeitplanAction` (`PlantSentence.planText`), sonst das Etikett der Box; `unknown` ist kein Schritt. Regeln: ab 300 W „mit … kW aus dem
  Netz“ bzw. „mit … kW einspeisen“, sonst „Eigenverbrauch“.
- **Zusammenfassen:** Gleiche Schritte hintereinander sind einer. Nach einer Pause (`unknown`) beginnt ein neuer.
- **Laufender Schritt = was die Box wirklich vorgibt** (`schedule.active.gridSetpointW`, höchstens drei Minuten alt). Meldet sie die Grundeinstellung und
  der Plan sieht nur „Eigenverbrauch“, Solarladen oder Solareinspeisung vor, bleibt es beim EOS-Plan: Dafür schreibt DVhub keine Regel. Meldet sie sonst
  etwas anderes (von Hand gesetzt, gesperrte Regel), stehen Text und Grund der Box da, ohne Preis und Ladestand des Plans. Ist die Meldung
  älter als der Beginn des Schritts, zählt sie nicht.
- **Zeit:** der laufende Schritt „bis 18:15 · jetzt“, die übrigen „18:15–19:00“ mit „heute“, „morgen“ oder Wochentag. Über Mitternacht stehen beide
  Tage da: „heute bis morgen“ (Wochentage sichtbar kurz: „morgen bis Do“), laufend „jetzt bis morgen“; VoiceOver sagt „heute 19:00 bis morgen 11:30“. Im Statussatz heißt es „ab morgen 09:00 …“.
- **Grund:** wer es vorgibt, dazu aus dem Plan der mittlere Preis („geschätzt“, sobald eine Viertelstunde geschätzt ist; ohne Angabe, wenn einer fehlt) und der
  Ladestand am Ende („Akku bis 70 %“).

| Zustand | Anzeige |
|---|---|
| Not-Halt aktiv | Hinweis „Davon wird gerade nichts ausgeführt“, die Liste bleibt |
| EOS-Plan da, steuert aber nicht, keine Regeln | „nur eine Vorschau“, es gilt die Grundeinstellung |
| weder Plan noch Regel | „Kein Plan und keine Regel für die nächsten 24 Stunden“ |
| nicht verbunden | letzter Stand mit Hinweis; ohne Stand der Hinweis allein |

Reihenfolge auf der Seite: nächste Schritte, EOS-Diagramme, E-Auto, Zeitplan, Börsenautomatik.

## Historie: Vergleich zum vorigen Zeitraum

Womit verglichen wird, regelt „Historie, Vergleich“ oben. So sieht es aus (`FigureChange` im Paket, `FigureChangeTests.swift`):

- **Pfeil** hoch oder runter und der Betrag mit „mehr“ oder „weniger“. Gemeint ist immer die Größe selbst, nie das Vorzeichen auf der Karte: Netzbezug −46,84 € und
  „0,31 € mehr“ heißt höhere Kosten. Was auf der Karte zu 0 gerundet würde, ist „unverändert“ (Gleichheitszeichen).
- **Wertung** als Daumen hoch (grün) oder runter (rot), also durch Form und Farbe. VoiceOver sagt „0,31 € mehr als im vorigen Zeitraum, schlechter“.
  Der Text selbst bleibt in der neutralen Schriftfarbe (Kontrast).

| Größe | mehr ist |
|---|---|
| Netto, Gesamtbilanz, Einnahmen, vermiedene Kosten, Autarkie, Erzeugung, Volllaststunden, Erlös der Direktvermarktung | gut |
| Netzbezug (€ und kWh), Akku-Verlust, Abgeregelt | schlecht |
| Verbrauch, Einspeisung (kWh), Zyklen, Gestehungskosten | ohne Wertung, neutraler Pfeil |

Gestehungskosten bleiben ohne Wertung, weil sie mit jeder erzeugten Kilowattstunde steigen.

- **Anteile ergeben 100 %** (`Shares.percent`): erst abrunden, dann die fehlenden Punkte an die größten Reste geben, bei Gleichstand an den größeren Anteil.
  42,5 / 28,5 / 29 wird 43 / 28 / 29. Gilt für jede Aufteilung in ganzen Prozent.
- **Balken dazu** (`Shares.widths`): Jeder Abschnitt ist genau so breit wie sein angezeigter Anteil, 0 % ist kein Abschnitt. Strom **aus** dem Netz
  hat die Farbe von „Bezug“ (rot), Strom **ins** Netz die von „Eingespeist“ (blau).

## Bezugspreis-Prognose (Markt, Karte „Preisprognose“)

Sie ergänzt die vorhandene Karte mit der Börsenpreis-Prognose. Die Karte bleibt vom Diagramm mit Preis und Energie
getrennt (Christin, 14.11.2026).

**Daten:** `GET /api/price/outlook` (`dvhub/services/optimizer/price-outlook.js`, `buildPriceOutlookPayload`)

| Feld | Bedeutung |
|---|---|
| `status` | `live`, `cached` (gespeichert, neue Prognose nicht abrufbar), `unavailable` oder `off` (abgeschaltet) |
| `issuedAt` | Stand der Prognose (ISO) oder `null` |
| `unavailableSince` | seit wann sie fehlt (ISO) oder `null` |
| `realUntil` | Ende der festen Börsenpreise (ISO) oder `null` |
| `hours[]` | Börse je Stunde: `ts` (Unix-ms), `p50`, `p10`, `p90` in ct/kWh, ohne Tarifanteile |
| `importSlots[]` | Bezugspreis je Viertelstunde: `ts` (Unix-ms), `p50`, `p10`, `p90` in ct/kWh brutto |

**Regeln**

- Die Apps rechnen keinen Bezugspreis aus. Netzentgelt, §14a-Fenster, Preis-Zeiträume und Anbieterpreise stecken schon
  in `importSlots`.
- Feste Preise haben Vorrang: Der Server liefert nur Stunden ab `realUntil`. Zusätzlich lässt die App jede Viertelstunde
  weg, für die sie schon einen festen Preis hat.
- `p50` ist `null`, wenn sich kein Bezugspreis ermitteln lässt. Dann bleibt eine Lücke. Der Börsenpreis ist nie ein Ersatz.
- Eine Spanne gibt es nur, wenn `p50`, `p10` und `p90` vorhanden sind und `|p90 − p10| ≥ 0,005` ist (Web:
  `priceChartImportBandSeries`). Sonst hängt der Preis nicht von der Börse ab, oder das Band der Börse fehlt: nur die
  Mitte zeigen.
- Negative Preise sind möglich.
- Uhrzeiten stehen in deutscher Zeit (`Europe/Berlin`). Einen Tag nie mit festen 24 Stunden rechnen.

**Anzeige:** Die Werte heißen immer „Prognose“, dazu kommen die Spanne (10–90 %) und „Stand …“ aus `issuedAt`.

| Zustand | Anzeige |
|---|---|
| `live` | Mitte, Spanne und Stand |
| `cached` | wie `live`, dazu „gespeichert, neue nicht abrufbar“ |
| `unavailable` | „nicht verfügbar“, mit `unavailableSince` „nicht verfügbar seit …“ |
| `off` | „nicht verfügbar“ (abgeschaltet) |
| kein `p50` in allen Slots | Bezugspreis-Prognose „nicht verfügbar“; die Börsenpreis-Prognose bleibt |
| HTTP 403 (DVhub ohne diese Freigabe) | Karte wie bisher, **ohne** Fehlermeldung |
| Anlage nicht verbunden | Karte wie bisher |

**Testdaten:** `bezugspreis-prognose.json` (`bandLow`/`bandHigh` = gezeichnete Spanne, `null` = keine).

## Heute bisher: Netzbezug und Einspeisung

Zwei Kacheln, nie gegeneinander verrechnet.

| Wert | Quelle |
|---|---|
| Bezug, Einspeisung (kWh) | `GET /api/status` → `costs.importKwh`, `costs.exportKwh` (wie „Kosten heute“ im Web) |
| Tag der Werte | `costs.day` (`YYYY-MM-DD`) |
| Verlauf und Spitze (W) | `GET /api/telemetry/series` → `grid_import_w` bzw. `grid_export_w` |

- **`costs.day` ist `null` (verbindlich für iOS und Android):** Der Zähler hat noch nichts geliefert. Die Box meldet dann
  trotzdem `importKwh: 0` (am laufenden Server geprüft). Beide Apps zeigen „–“, nie 0: unbekannt ist nicht 0. Dasselbe
  gilt für Kosten und Erlös aus `costs`. Der Web-Code zeigt dort bisher „0 kWh“. Das prüft die Hauptsitzung getrennt,
  für die Apps ist es kein Vorbild.
- **`costs.day` ist nicht heute** (in `timeZone` aus `/api/status`, sonst `Europe/Berlin`): „–“. Ein gemessener Wert 0
  bleibt 0.
- **Verlauf und Spitze** erscheinen nur, wenn die Energie aus dem Verlauf zum Zählerwert passt (Regel der Apps): Abstand
  höchstens `max(0,5 kWh; 20 % des größeren Werts) + Spitze in kW ÷ 6`. Sonst steht nur der Zählerwert da. Der Tageswert
  wird nie aus dem Verlauf berechnet.

## Preis und Energie in einem Diagramm (Markt; Android auch Leitstand)

| Reihe | Quelle | Darstellung |
|---|---|---|
| Börsenpreis (ct/kWh) | dvhub.online `/api/prices` (EUR/MWh ÷ 10) | Stufenlinie, durchgezogen |
| Bezugspreis (ct/kWh brutto) | `/api/status` → `userEnergyPricing.slots[].importPriceCtKwh` | Stufenlinie, gestrichelt |
| Energie (kW) | `/api/history/summary?view=day&lean=1` → `charts.dayEnergyLines[]`, je Viertelstunde kWh × 4 (wie `drawPriceChart`) | Balken: Quellen über 0, Ziele unter 0 |

- Die Preise können 15 oder 60 Minuten lang gelten, die Energie kommt immer je Viertelstunde. Für den Bezugspreis zählt
  der Abschnitt, in dem die Zeit liegt. Fehlt er, bleibt eine Lücke.
- Energie gibt es nur für die Vergangenheit. Für morgen entfallen die Balken und die rechte Achse.
- Die Werte stehen in fester Reihenfolge: **Solar, Haus, Akku, Netzbezug, Einspeisung**. Alle fünf sind immer da.
  Netzbezug und Einspeisung sind zwei eigene Werte und werden nicht gegeneinander verrechnet; die Richtung ohne Fluss
  zeigt 0, ohne Messwerte steht „–“. VoiceOver und TalkBack nennen beide. *(iOS so seit 23.12.2026; Android zieht noch nach:
  dort ist das Netz noch ein einziger blauer Wert mit wechselndem Namen.)*
- Beim Antippen: Zeitraum, beide Preise und je Seite kW **und** kWh. „Jetzt“ ist eine Linie. Reihen unterscheiden sich
  immer auch durch Form oder Strich, nicht nur durch Farbe.
- **Achsen (Regel der Apps, `DualAxis`):** links ct/kWh, rechts kW, mit gemeinsamer Nulllinie und gemeinsamem Raster.
  Je Achse stehen die Teilungen 1; 2; 2,5; 5; 10; 20; 25; 50 × 10^(⌊log₁₀ Spannweite⌋ − 1) zur Wahl. `up`/`down` ist je
  Teilungspaar die größere aufgerundete Schrittzahl beider Reihen (`up` ≥ 1, zusammen höchstens 7,
  in der kleinen Fassung im Leitstand höchstens 5). Es gewinnt das Paar,
  dessen Reihen die Höhe am besten nutzen (Produkt der Anteile). Eine Leistung liegt auf `kW ÷ kW-Teilung × ct-Teilung`.

### Farben (Regel der Apps, nur „Preis und Energie“ samt Legende)

Beide Apps nutzen dieselben Werte (Android zieht Netzbezug noch nach). Alle anderen Ansichten behalten ihre Farben.

| Reihe | Hell | Dunkel |
|---|---|---|
| Solar (Balken) | `#967800` | `#B99B10` |
| Akku (Balken) | `#017A5D` | `#0E957A` |
| Netzbezug (Balken über null) | `#C31D41` | `#FF8B8B` |
| Einspeisung (Balken unter null) | `#3675EC` | `#4D8DEB` |
| Haus (Balken) | `#784100` | `#DA5E1C` |
| Börse (Linie, durchgezogen) | `#2A5089` | `#34DBFF` |
| Bezug (Linie, gestrichelt) | `#CE4791` | `#FF7AC6` |

- **Deckend:** Balken und der Saum der Preislinien sind immer deckend, der Saum hat die Kartenfarbe (iOS hell `#DEE2E9`,
  dunkel `#27303F`). Ohne ihn haben die Linien auf manchen Balken keinen Kontrast (gerechnet bis etwa 1:1). Zwischen den
  Teilen eines Stapels und an der Nulllinie liegt ein schmaler Abstand. Der Saum der „jetzt“-Linie liegt unter den
  Preislinien, sonst sieht er wie eine Datenlücke aus.
- **Nie nur Farbe:** Preise sind Linien (durchgezogen/gestrichelt), Energie sind Balken. Quellen stehen über null (Solar,
  Akku, Netzbezug), Ziele darunter (Haus, Akku, Einspeisung). Das steht auch als Text an der Karte. Die Legende zeigt Form und Namen,
  die Werte des gewählten Abschnitts stehen als Text da, auch für VoiceOver und TalkBack. Text hat die normale Textfarbe,
  die Serienfarbe steht nur im Zeichen daneben. Die Zeichen wachsen mit der Schrift.
- **Rand der Legendenfelder:** Jedes Farbfeld der Legende (Solar, Haus, Akku, Netzbezug, Einspeisung) hat einen 1 pt (Android 1 dp) breiten
  Rand in der normalen Textfarbe (iOS hell `#0D1933`, dunkel `#EAF2FF`), innen gezeichnet, gleiche Ecken wie das Feld.
  Grund: Hinter der Legende wird die Karte heller als hinter dem Diagramm (dunkel bis `#303C4E`); dort erreichen Akku und
  Haus allein nur 2,97:1. Mit dem Rand hebt sich jedes Feld ab; die Farben bleiben (entschieden 06.12.2026).
  Die Linienproben Börse und Bezug haben keinen Rand; sie erreichen auch hinter der Legende mindestens 3:1 (knappste:
  Bezug hell 3,06:1). Der Rand erreicht hell mindestens 12,5:1, dunkel mindestens 9,9:1.
- **Geprüft:** mit einem Palettenprüfer (alle Paare in Solar/Akku/Netz, Haus/Akku/Netz, Solar/Haus und den Linien) auf hellen
  Karten `#FFFFFF`, `#DEE2E9`, `#D5DBE6` und dunklen Karten `#0E1830`, `#27303F`, `#27394B`, `#2F3B4D`; hinter der Legende
  zusätzlich `#303C4E`. Der Kontrast ist überall mindestens 3:1: im Diagramm die Farben selbst, in der Legende der Rand der
  Farbfelder. Der Verlauf und durchscheinende Inhalte verändern die Karte, deshalb gehören dazu auch Messungen
  an Bildern. Eine Stelle unter 3:1 ist ein Stopp.
  Entscheidend sind die Bilder: hell, dunkel, große Schrift, „Transparenz reduzieren“ und die Karte an verschiedenen Stellen
  des Hintergrunds. Beide Karten mit dem Diagramm sind blau getönt.
- **Netzbezug (23.12.2026):** rot, aber nicht das Warnrot der App (`#C43A3A`/`#FF5D5D`). Das liegt bei
  Farbfehlsichtigkeit unter 6 an Solar (beide Themen) und Akku (dunkel) und dunkel nur 9,3 von Haus. Die eigenen Töne
  halten gegen jeden Balken mindestens 15 (bei Farbfehlsichtigkeit 6,5), gegen beide Preislinien mindestens 8, und auf
  den Karten mindestens 4,2:1; `ChartColorTests` prüft das. Die knappsten Paare (Solar, Akku, Haus unter 8) haben als
  zweites Merkmal Legende und Werte als Text.
- **Bekannte Grenzen:**
  - Die beiden Linien im dunklen Thema sind heller, als der Prüfer erlaubt. Das ist bewusst so, nach Ansicht der Bilder
    entschieden: Ihr Kontrast zur Karte reicht, und der Saum trennt sie von den Balken.
  - **Solar `#B99B10` und Haus `#DA5E1C` (dunkel) nur zusammen ändern und neu prüfen.** Bei Farbfehlsichtigkeit (Deutan) ist
    ihr Abstand nur 6,2 (OKLab × 100). Das Ziel ist 8. Zwischen 6 und 8 ist es nur mit einem zweiten Merkmal erlaubt, unter 6
    gar nicht. Bei normalem Sehen sind es 15,2 (nötig 15). Entschieden am 06.12.2026 (vorher `#B39F10`/`#0E977D`/`#D6662E`:
    Haus hatte hinter der Legende im dunklen Markt nur 2,94:1).
  - **Das zweite Merkmal ist die Lage zur deutlich gezeichneten Nulllinie:** Solar liegt immer darüber, Haus immer darunter.
    Dazu kommen die Legende und die Werte als Text. Fällt das weg, sind diese Farben nicht mehr erlaubt.
  - Haus ist im dunklen Thema 9,3 vom Warnrot der App entfernt, hell 16,2 (bei Farbfehlsichtigkeit hell 7,5).
  - Der Kontrast ist knapp: gerechnet dunkel 3,02:1 (Akku und Haus auf `#2F3B4D`), hell 3,03:1 (Solar auf `#D5DBE6`).
  - **Legende (behoben 06.12.2026):** Im dunklen Leitstand ist die Karte hinter der Legende hell wie `#303C4E`, wenn die
    Karte oben steht (gemessen an Bildern des kleinen und des großen iPhone, 99. Perzentil der flachen Kartenstellen). Akku
    `#0E957A` und Haus `#DA5E1C` allein erreichen dort 2,96:1 bis 2,97:1, im Diagramm selbst überall mindestens 3,2:1, hell
    überall mindestens 3,24:1. Deshalb der Rand der Legendenfelder (oben); `ChartColorTests` prüft ihn auf allen Karten.

## EOS-Plan, Leistung (iPhone: Reiter „Plan“)

**Daten:** `GET /api/eos/plan?rows=192`. Rechnung wie `leitstand-charts.js eosPlanSeries`: kW = Wh ÷ (`slotMinutes` ÷ 60)
÷ 1000, ohne Angabe gelten 15 Minuten.

| Reihe | Feld in `output.rows[]` |
|---|---|
| PV, Haus, Einspeisung, Bezug (kW) | `pvWh`, `loadWh`, `gridFeedinWh`, `gridConsumptionWh` |
| Ladestand (%) | `socPct` |
| Preis (ct/kWh) | `priceCtKwh`, geschätzt ab `control.estimatedFrom` (`priceEstimated`) |

- Ein fehlender Wert oder eine fehlende Zeile trennt die Linie. Bisher zeichnete die iOS-App dort 0.
- Zeitpunkt: „gerechnet“ aus `output.generatedAt`, sonst „abgerufen“ aus `plan.fetchedAt`. `plan.current: false` heißt
  „EOS rechnet neu“. Der Bereich ab `estimatedFrom` ist als Preisprognose abgehoben.

| Antwort | Anzeige |
|---|---|
| 403 mit `pro_required` | „braucht Pro“ |
| anderer Status (auch 403 mit `forbidden`) | „nicht verfügbar“ |
| `reason: eos_off` / `eos_not_answering` | „EOS ist ausgeschaltet“ / „EOS antwortet gerade nicht“ |
| keine Zeilen | „kein Plan“ |

**Testdaten:** `eos-plan.json`.

## E-Auto: Ladeplan von EOS

**Daten:** `GET /api/ev` → `plan` (`summarizeEvPlan`): `slots[] {ts, powerW, socPct}`, `windows[] {start, end, maxW, kwh}`,
`energyKwh`, `socAtDeparture`, `targetReachedAt`. `socPct` gilt zu Beginn des Abschnitts. `powerW: null` heißt „EOS plant
kein Auto“, nicht 0 W. Ziel, Ankunft und Abfahrt stehen in `departure.resolved`. Die Ladestufen fassen Abschnitte mit
gleicher Leistung zusammen (`ev-tile.js evSteps`).

Die Zustände gelten in dieser Reihenfolge (wie `renderSummary`):

| Bedingung | Anzeige |
|---|---|
| `optimizeEv` ist `false` | EOS plant das Auto nicht mit |
| nicht angemeldet, `vehicle.preplanBlocked` gesetzt | dieser Grund |
| nicht angemeldet, „nur wenn angesteckt“, `plugged` nicht `true` | wartet aufs Anstecken |
| sonst nicht angemeldet | nicht bei EOS, mit `registrationReason` |
| kein Plan oder `hasEv: false` | noch kein Plan, mit `planError` |
| Ladung beginnt vor der Ankunft (siehe unten) | nicht verlässlich, nur ein Hinweis |
| sonst | der Plan |

**Keine Ladezeit vor der Ankunft (Regel der Apps, bis der Server das selbst regelt):** Die Apps rechnen keine Ladefenster
um und lassen nichts einzeln weg. Der Plan gilt als **nicht verlässlich**, wenn alle Bedingungen zutreffen:

- Das Auto ist nicht da (`plugged` und `connected` nicht `true`).
- `arrivalAt` ist bekannt und liegt in der Zukunft. Ohne Ankunft gilt der Plan nie als nicht verlässlich.
- Ein Abschnitt mit Leistung oder ein Fenster beginnt vor der Ankunft. Laden genau ab der Ankunft ist in Ordnung. Auch ein
  Abschnitt, in dem das Auto ankommt, zählt als „davor“: EOS rundet den frühesten Ladestart auf (im EOS-Code gelesen,
  `math.ceil`), bei richtiger Vorplanung kommt das nicht vor.

Dann stehen dort kein Diagramm, keine Zeiten, keine Stufen und keine Summen, nur ein Hinweis. Eine spätere Kennzeichnung
des Servers (etwa „wird neu berechnet“) führt in denselben Zustand. Ein Feldname ist dafür nicht festgelegt.

**Testdaten:** `eauto-ladeplan.json` (`now` = Uhrzeit des Falls) und `eauto-ankunft.json`. Dort rechnet der Server nur die
Eingaben. Der erwartete Zustand (`plan` oder `unreliable`) ist von Hand nach dieser Regel eingetragen.

## E-Auto: Meldungen nach „Sofort laden“ und „Laden stoppen“ (noch nicht umgesetzt)

„Befohlen“, „angenommen“ und „lädt wirklich“ sind drei verschiedene Zustände. `override.powerW` ist nur der gespeicherte
Wunsch. „Lädt“ steht nur da, wenn ein danach neu geladenes `vehicle` aus `/api/ev` es zeigt. Vereinbarte Texte:

- „Die Wallbox hat den Ladebefehl angenommen.“
- „Gespeichert – aber DVhub lässt die Wallbox gerade nicht laden.“
- „Gespeichert – aber wegen der Leistungsgrenze von %@ kW lädt die Wallbox noch nicht.“
- „Gespeichert, aber nicht an die Wallbox gesendet: %@.“
- „Beendet. DVhub steuert die Wallbox gerade nicht (%@).“
- „Nicht aktiv: DVhub hat die Vorgabe gleich wieder beendet, zum Beispiel weil das Auto abgesteckt ist.“
- „Gespeichert – aber DVhub bestätigt nicht, dass der Befehl an die Wallbox ging.“

## Schaltbefehle: Anlage oder App verlassen (Regel für beide Apps, in iOS noch nicht umgesetzt)

Ein Schaltbefehl ist „nicht gesendet“, „beantwortet“ oder „ohne Antwort“. Er wird nie nachgeholt und nie neu gesendet, auch
nicht nach einem Neustart und nicht aus Kurzbefehlen.

1. **Noch nicht an die Netzwerkbibliothek übergeben:** verfällt sofort, wenn man abbricht, die Anlage wechselt, sie
   entkoppelt oder die App verlässt, spätestens nach 15 Sekunden. Ergebnis „nicht gesendet“.
2. **Not-Halt auslösen, übergeben und unbeantwortet:** höchstens 5 Sekunden **ab der Übergabe** auf die Antwort warten, nur
   auf derselben Verbindung, auch im Hintergrund, soweit das System es zulässt. Kommt sie, wird normal getrennt
   („beantwortet“). Sonst hart trennen („ohne Antwort“).
3. **Aufheben und alle anderen Schaltbefehle, übergeben und unbeantwortet:** sofort hart trennen („ohne Antwort“).
4. Die Frist läuft auf einer Uhr, die auch im Ruhezustand weiterläuft und nicht von der Uhrzeit abhängt. Ist sie beim
   Aufwachen überschritten, gilt sie sofort als abgelaufen.
5. **Meldet das Relay die Anlage ab,** während ein Schaltbefehl offen ist: sofort hart trennen („ohne Antwort“), auch beim
   Auslösen.
6. **Zustand neu lesen:** auf einer neuen Verbindung und nur für dieselbe Anlage, sonst erst beim nächsten Öffnen dieser
   Anlage. Das Ergebnis des Befehls ändert sich dadurch nicht.
7. **Jeder Versuch hat eine eigene Kennung.** Eine späte Rückmeldung ändert weder einen anderen Versuch noch eine andere
   oder neu gekoppelte Anlage.

**Anlage entfernt oder neu gekoppelt,** während ein Not-Halt (Auslösen) übergeben und unbeantwortet ist:

- Es bleibt bei höchstens 5 Sekunden ab der Übergabe, dann wird hart getrennt. Alles andere trennt sofort (Punkt 3).
- Die Kopplungsdaten der entfernten Anlage werden sofort vom Gerät gelöscht. Das Trennen hängt davon nicht ab. Das
  Geheimnis im Arbeitsspeicher endet spätestens mit der alten Verbindung.
- Auf der alten Verbindung wartet die App nur noch auf die Antwort. Sie sendet nichts mehr: keine Pings, kein Nachlesen.
- Die neu gekoppelte Anlage verbindet sich erst, wenn die alte Verbindung zu ist. Ihre Anzeige übernimmt nie das alte
  Ergebnis. „Entfernen“ und „neu koppeln“ werden einzeln getestet.

Wird die App beendet, kann auch ein schon übergebener Not-Halt verloren gehen (Android; auf iOS noch zu messen). Beim
nächsten Öffnen zeigt sie nur den gelesenen Zustand der Anlage, nie „ausgelöst“.

Hart getrennt wird nur bei einem unbeantworteten Schaltbefehl, nie bei normalen Abfragen. Was schon beim Relay liegt, lässt
sich nicht zurückholen. Der Not-Halt gilt nur dann als aktiv, wenn die Box es bestätigt.

## E-Auto: Schalter der Planung speichern sofort

Wie in der Weboberfläche (`dvhub/public/ev-tile.js`, `toggleOptimize`, `toggleOnlyPlugged`) gelten „Auto bei EOS
mitplanen“ (`optimizeEv`) und „Nur planen, wenn angesteckt“ (`onlyWhenPlugged`) sofort beim Umlegen: `POST /api/ev`
mit genau diesem einen Feld. Anlass: Im Feld war der Schalter in der App vom 02. bis 06.12.2026 „an“, ohne gespeichert
zu sein; auf der Box war die EOS-Planung des Autos aus.

Ablauf (iOS: `EVEdit.setSwitch`, getestet in `ControlLogicTests`):
1. `GET /api/ev` frisch lesen. Steht der Schalter dort nicht mehr so, wie er beim Antippen zu sehen war: nichts
   schicken, Hinweis „Der Schalter steht auf der Anlage inzwischen anders …“, Seite zeigt den Stand der Box (dieselbe
   Konfliktprüfung wie beim Wochenplan).
2. `POST /api/ev` mit `{"optimizeEv": true|false}` bzw. `{"onlyWhenPlugged": true|false}`.
3. Zurücklesen (`GET /api/ev`). Nur wenn der Schalter dort wie gewünscht steht, gilt es als gespeichert. Abgelehnt
   (Text wie bei jeder Schreibanfrage, etwa „braucht Pro“), nicht übernommen (200 ohne Wirkung) oder nicht lesbar:
   Fehler sichtbar unter dem Schalter, der Schalter zeigt den zurückgelesenen Stand der Box.

Der Schalter zeigt immer den Stand der Box; nur solange gespeichert wird (mit Fortschrittsanzeige), den gewünschten
Wert. Bricht die Bestätigung am Gerät ab, springt er zurück. Erfolgstexte wie im Web („EOS plant das Auto jetzt mit –
der neue Plan kommt mit dem nächsten EOS-Lauf.“, „EOS plant das Auto nicht mehr.“).

„Abfahrten planen“, Mindest-Ladestand und „Weiter laden, wenn es günstig ist“ übernimmt das Web erst mit „Übernehmen“;
die Apps erst mit „Speichern“. Solange etwas davon nicht gespeichert ist, steht „Noch nicht gespeichert – erst
„Speichern“ übernimmt die Änderung.“ in der Karte.

## Historie: Arbeitspreis (Woche, Monat, Jahr)

**Daten:** `GET /api/history/summary?lean=1` → `kpis` und `kpis.tariff`. Auswahl der Felder wie `history.js
renderTariffCard`. Ältere Versionen ohne `kpis.tariff` liefern die Werte aus dem Vergleich flach in `kpis`.

| Wert | Feld |
|---|---|
| Ø Arbeitspreis, alle Tarife | `userImportPriceWeightedCtKwh` |
| Bezugskosten | `importPricedCostEur`; `userImportPriceWeightKwh` ist der Bezug mit Preis |
| Ø dynamisch je kWh | `tariff.avgImportCtKwh` |
| Ø je Viertelstunde | `tariff.avgSlotCtKwh` |
| Lastverschiebung (ct/kWh) | `avgSlotCtKwh − avgImportCtKwh`; negativ = teurer |
| Ersparnis gegen Festpreis | `tariff.fixedCompare.savingsEur`; negativ = mehr bezahlt. Immer mit `ctKwh`, `fixedEur` und `actualEur` zeigen |
| geschätzte Anbieterpreise | `tariff.estimatedSharePct`, `estimatedImportKwh`; `excludeEstimated` = nicht mitgezählt |
| Grundgebühr | `tariff.baseFee.eur`, nur wenn `missingDays` 0 ist; getrennt vom Arbeitspreis |
| §14a | `tariff.p14a.savedDynamicEur`, nur bei `slots` > 0 |
| Marktprämie | `marketPremiumEur`; steht immer für sich |

Vergleich, in dieser Reihenfolge: nur Festtarif (`variableTariffSlotCount` = 0) → Preise fehlen
(`variablePriceSlotCount` = 0) → kein Vergleichspreis → kein Netzbezug (`ctKwh` fehlt) → Vergleich. Ohne Vergleich gibt
es keine Ersparnis, auch nicht 0 €. Ohne Pro gibt es Woche, Monat und Jahr nicht (403 `pro_required`).

**Testdaten:** `arbeitspreis.json`. Dort stehen die Anzeigewerte der Web-Karte als Zahl mit Einheit, „mehr bezahlt“ und
„teurer“ bedeuten ein negatives Vorzeichen.
