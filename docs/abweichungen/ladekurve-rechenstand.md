# Ladekurve (Wechselrichter AC → Akku): Nachrechnen von Tagen (Codex Sammel 20.12.2026)

Neu in DVhub 1.1, kein Node-Vorbild (`dvhub-history/src/efficiency_charger.rs`).

| # | Stelle | Entscheidung | Grund |
|---|---|---|---|
| L1 | Tage, die nach den früheren Probenregeln berechnet wurden (300 W fest, Verhältnis bis 1,02, abgeleitete Hauslast) | Werden nicht nachgerechnet, es gibt keinen Rechenstand je Tag. Sie bleiben in der Kurve und wachsen innerhalb des 180-Tage-Fensters heraus. Die Kurve ist bis dahin vorübergehend gemischt. | Ein Nachlauf nach Rechenstand erzeugte Runde um Runde neue Randfälle (teilweise abgelaufene Rohdaten, grobe 900-s-Zeilen, aufgezehrtes Nachlauf-Budget); noch nichts ausgeliefert (Entscheidung Koordinator, Codex Runde 6). |
| L2 | Vorläufiger Tag (vor dem Ende des lokalen Tages berechnet) | Wird nur neu gerechnet, wenn sein ganzer lokaler Tag im Rohdaten-Fenster liegt (Tagesbeginn jünger als `PACK_KEEP_DAYS` − 1 Tage, Konstante aus `dvhub-sql::live_packs`). Danach bleibt er, wie er ist. | Sonst gingen Messwerte nach Ablauf der Rohdaten verloren. |
| L3 | Ersetzen einer vorhandenen Tageszeile | Nur, wenn die Rechnung fein aufgelöste Proben gelesen hat (`resolution_seconds < 900` wie die Ablage, oder Paket-Proben). Sonst bleibt der Tag unverändert; Null-Zeilen entstehen nur für einen Tag ohne jede Zeile (Tagesebene). | „Keine Eingabe“ ist etwas anderes als „alle Proben verworfen“. |

Test: `crates/dvhub-history/tests/ladekurve_wegwerf.rs`.
