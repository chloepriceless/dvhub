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
