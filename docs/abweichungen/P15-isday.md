# P15 – Abweichung: Schreiber der Scheibe `isDay` sitzt in P18 (`dvhub-iface`), nicht P13

## Beobachtung
`Slice::IsDay` (`crates/dvhub-core/src/state.rs`) ist dort als „Schreiber P13“ (dvhub-forecast, Tag/Nacht-Prognose)
dokumentiert, hatte aber in Rust keinen Schreiber (`grep "writer(Slice::IsDay"` = 0 Treffer) – `/api/status`
(endeter Schlüssel `isDay`, `status.rs`) und `/api/family/status` (`dvhub-mobile` `family_routes.rs`) lieferten
`isDay` daher immer `null`, Node liefert `true`/`false`.

## Umsetzung (Abweichung)
Der Schreiber ist `is_day::IsDayDienst` in `crates/dvhub-iface/src/is_day.rs` (P18), eingetragen in `services()`
(`lib.rs`). Begründung: Node rechnet den Wert ebenfalls direkt im Serverkern aus (`server.js` @84694cce
`ctx.getIsDay(now)`, 1740–1754; eingehängt in `routes-api.js:2842` `payload.isDay = ctx.getIsDay?.(now) ?? null`
und `:3758` `/api/family/status`) – nicht aus der P13-Prognose. Die Rechenbausteine (`sun_times.rs`:
`compute_sunrise_sunset`, `SunTimesCache::for_planning`, Kopie von `sun-times-compute.js`, siehe P18-3) liegen
bereits in P18, und `dvhub-iface` darf nicht von `dvhub-forecast` abhängen (WUNSCH-P18-1 Punkt 3).

## Verhalten wie Node (server.js:1740–1754)
* Standort aus `schedule.smallMarketAutomation.location`; ungültig oder 0/0 → Deutschland (51.1657, 10.4515).
  (`SunTimesCache::for_planning` liefert `None` bei nicht endlichen Werten; das fängt der Dienst zusätzlich auf DE ab.)
* UTC-Datum von `now`; `polar==='day'` → `true`, `'night'` → `false`; ohne Sonnenauf-/untergang → `null`;
  sonst `sunrise <= now < sunset`; jede Ausnahme → `null`.
* Unterschied zu Node bewusst: Node rechnet je HTTP-Anfrage, der Dienst schreibt im 60-s-Takt (die erste Scheibe
  steht vor der Schleife, damit der Wert beim Start sofort gesetzt ist). Der Wert wechselt nur bei Sonnenauf-/
  -untergang, 60 s sind für den Übergang unkritisch.

## Test
`crates/dvhub-iface/tests/is_day_dienst.rs` (Pflicht-Test): Berlin 10:00 UTC → `true`, 23:30 UTC → `false`,
Standort 0/0 → DE (kein `null`), Polartag (lat 78, Juni) → `true`; Prüfung über `status_map()["isDay"]` und
`state.get(Slice::IsDay)`.