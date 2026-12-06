# Ansichten der DVhub-Apps (iOS und Android)

Gemeinsame Vorlage für beide Apps: woher die Werte kommen, wie sie gerechnet werden und was bei fehlenden Daten
erscheint. Referenz sind immer der Server und die Weboberfläche (`dvhub/`), nie eine der Apps.

**Testdaten:** `ios/docs/testdaten/*.json`, je Fall `http` (Status der Antwort), `input` (Antwort der Box) und `expected`.
Die erwarteten Werte rechnet `ios/tools/ansichten-testdaten.mjs` mit dem echten Server- und Web-Code. Nach Änderungen
dort neu erzeugen; `--check` vergleicht nur. Beide Apps prüfen ihre Parser gegen dieselben Dateien.

**Überall gilt:** Ein fehlender Wert (`null` oder nicht vorhanden) bleibt leer: „–“ als Zahl, eine Lücke im Diagramm.
Er wird nie 0 und nie überbrückt.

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

- **`costs.day` ist `null`:** Der Zähler hat noch nichts geliefert. Die Box meldet dann trotzdem `importKwh: 0`
  (am laufenden Server geprüft). Anzeige „–“, nicht 0. Dasselbe gilt für Kosten und Erlös aus `costs`.
- **`costs.day` ist nicht heute** (in `timeZone` aus `/api/status`, sonst `Europe/Berlin`): „–“. Ein gemessener Wert 0
  bleibt 0.
- **Verlauf und Spitze** erscheinen nur, wenn die Energie aus dem Verlauf zum Zählerwert passt (Regel der Apps): Abstand
  höchstens `max(0,5 kWh; 20 % des größeren Werts) + Spitze in kW ÷ 6`. Sonst steht nur der Zählerwert da. Der Tageswert
  wird nie aus dem Verlauf berechnet.

## Preis und Energie in einem Diagramm (Leitstand und Markt)

Beide Ansichten nutzen denselben Baustein.

| Reihe | Quelle | Darstellung |
|---|---|---|
| Börsenpreis (ct/kWh) | dvhub.online `/api/prices` (EUR/MWh ÷ 10) | Stufenlinie, durchgezogen |
| Bezugspreis (ct/kWh brutto) | `/api/status` → `userEnergyPricing.slots[].importPriceCtKwh` | Stufenlinie, gestrichelt |
| Energie (kW) | `/api/history/summary?view=day&lean=1` → `charts.dayEnergyLines[]`, je Viertelstunde kWh × 4 (wie `drawPriceChart`) | Balken: Quellen über 0, Ziele unter 0 |

- Die Preise können 15 oder 60 Minuten lang gelten, die Energie kommt immer je Viertelstunde. Für den Bezugspreis zählt
  der Abschnitt, in dem die Zeit liegt. Fehlt er, bleibt eine Lücke.
- Energie gibt es nur für die Vergangenheit. Für morgen entfallen die Balken und die rechte Achse.
- Beim Antippen: Zeitraum, beide Preise und je Seite kW **und** kWh. „Jetzt“ ist eine Linie. Reihen unterscheiden sich
  immer auch durch Form oder Strich, nicht nur durch Farbe.
- **Achsen (Regel der Apps, `DualAxis`):** links ct/kWh, rechts kW, mit gemeinsamer Nulllinie und gemeinsamem Raster.
  Je Achse stehen die Teilungen 1; 2; 2,5; 5; 10; 20; 25; 50 × 10^(⌊log₁₀ Spannweite⌋ − 1) zur Wahl. `up`/`down` ist je
  Teilungspaar die größere aufgerundete Schrittzahl beider Reihen (`up` ≥ 1, zusammen höchstens 7). Es gewinnt das Paar,
  dessen Reihen die Höhe am besten nutzen (Produkt der Anteile). Eine Leistung liegt auf `kW ÷ kW-Teilung × ct-Teilung`.

## EOS-Plan, Leistung (Leitstand und Fahrplan)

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
| sonst | der Plan |

**Keine Ladezeit vor der Ankunft (Regel der Apps):** Ist das Auto nicht angesteckt (`plugged` und `connected` nicht
`true`) und liegt `arrivalAt` in der Zukunft, entfallen alle Abschnitte und Fenster, die vor der Ankunft beginnen. War
dort Ladung geplant, zeigt die App statt `energyKwh`, `socAtDeparture` und `targetReachedAt` einen Hinweis. Die Summen
des Servers enthalten diese Ladung.

**Testdaten:** `eauto-ladeplan.json` (`now` = Uhrzeit des Falls).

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
