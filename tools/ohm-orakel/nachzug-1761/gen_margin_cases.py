"""Eingaben für die Reserve als Lastaufschlag (EOS #1761, `reserve_mode = "load_margin"`) aus den Repo-Aufnahmen.
Aufruf: python3 gen_margin_cases.py <testdata/ohm-engine> <testdata/ohm-engine-pv> <ziel-ordner>
-> lm-*.json (nur method/path/body/now/name; Antworten nimmt run.sh auf). Gleiche Anfragen wie DVhub, nur der Akku ändert sich."""
import copy, json, re, sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

engine, pv, out = map(Path, sys.argv[1:4]); out.mkdir(parents=True, exist_ok=True)


def shifted(base, now):
    """Fall auf einen anderen Zeitpunkt verschoben: `now`, die Zeitstempel der Prognosen und der Messung um denselben Abstand."""
    c = copy.deepcopy(base)
    parse = lambda t: datetime.strptime(t, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
    delta = parse(now) - parse(c["now"])
    move = lambda t: (parse(t) + delta).strftime("%Y-%m-%dT%H:%M:%SZ")
    c["now"] = now
    for e in c["exchange"]:
        if e["path"].startswith("/v1/prediction/import/"):
            e["body"]["data"] = {move(ts): row for ts, row in e["body"]["data"].items()}
        elif e["path"].startswith("/v1/measurement/value"):
            e["path"] = re.sub(r"datetime=([0-9-]+T[0-9]+%3A[0-9]+%3A[0-9]+Z)",
                               lambda m: "datetime=" + move(m.group(1).replace("%3A", ":")).replace(":", "%3A"), e["path"])
    return c


def case(name, base, **battery):
    c = copy.deepcopy(base); c["name"] = name
    for e in c["exchange"]:
        e.pop("reply", None); e.pop("effective", None); e["status"] = 200
        if e["path"] == "/v1/config/devices/batteries":
            bat = e["body"]["battery1"]
            bat.pop("adapter_supports_peak_shaving", None)
            for key, value in battery.items():
                if value is None:
                    bat.pop(key, None)
                else:
                    bat[key] = value
    (out / f"{name}.json").write_text(json.dumps(c))


rec = lambda d, n: json.loads((d / f"{n}.json").read_text())
LM = "load_margin"
# Fenster wie in den Grundaufnahmen (r005: Standardfenster 06-22, 16:37Z = mitten im Fenster -> nächstes Vorkommen 06:00 am
# Folgetag; r011: 17:00 + 300 min, Lauf 06:07Z mit angebrochenem ersten Slot; r018: Mittwochsfenster 13:15 + 90 min;
# r022: 17:00 + 16 h über Mitternacht).
for base in ("r005", "r011", "r018", "r022"):
    case(f"lm-{base}", rec(engine, base), reserve_mode=LM)
# Überlappende Fenster mit eigenen Werten, Grenzen mitten im Slot: das erste Fenster gilt in der gemeinsamen Zeit.
case("lm-r011-ueberlappend", rec(engine, "r011"), reserve_mode=LM, reserve_soc_percentage=70,
     reserve_soc_time_windows={"windows": [{"start_time": "17:10", "end_time": "18:20", "value": 90},
                                           {"start_time": "16:50", "end_time": "21:05"},
                                           {"start_time": "07:20", "end_time": "07:35", "value": 30}]})
# Fenster beginnt im angebrochenen ersten Slot nach dem Laufzeitpunkt (06:07:13Z = 07:07:13 Ortszeit, Fenster ab 07:10).
case("lm-r011-erster-slot", rec(engine, "r011"), reserve_mode=LM, reserve_soc_percentage=60,
     reserve_soc_time_windows={"windows": [{"start_time": "07:10", "end_time": "07:50"}, {"start_time": "07:05", "end_time": "09:00", "value": 40}]})
# Nur Fenster mit eigenem Wert, kein globaler Wert.
case("lm-r022-nur-werte", rec(engine, "r022"), reserve_mode=LM, reserve_soc_percentage=None,
     reserve_soc_time_windows={"windows": [{"start_time": "17:00", "end_time": "20:00", "value": 45}, {"start_time": "20:00", "end_time": "06:00"}]})
# Reserve = untere Grenze: kein Aufschlag (leer).
case("lm-r005-gleich-min", rec(engine, "r005"), reserve_mode=LM, reserve_soc_percentage=5)
# Sonnentag mit Abregelung (#1692-Aufnahme) und Reserve als Aufschlag im Standardfenster.
case("lm-pv-abregelung", rec(pv, "pv-abregelung"), reserve_mode=LM, reserve_soc_percentage=50)
# Gegenprobe: feste Reserve ausdrücklich `window` (Vorgabe) bleibt wie ohne Feld.
case("lm-r022-window", rec(engine, "r022"), reserve_mode="window")
# Zeitumstellung: Herbst (25.10.2026, 03:00 -> 02:00) mit einem Fenster über die doppelte Stunde, Frühjahr (29.03.2026,
# 02:00 -> 03:00) mit einem Fenster, das in der fehlenden Stunde beginnt.
case("lm-dst-herbst", shifted(rec(engine, "r022"), "2026-10-24T19:37:00Z"), reserve_mode=LM,
     reserve_soc_time_windows={"windows": [{"start_time": "01:30", "end_time": "04:00", "value": 60}, {"start_time": "17:00", "duration": "16 hours"}]})
case("lm-dst-fruehjahr", shifted(rec(engine, "r022"), "2026-03-28T20:37:00Z"), reserve_mode=LM,
     reserve_soc_time_windows={"windows": [{"start_time": "02:30", "end_time": "05:00", "value": 60}, {"start_time": "17:00", "duration": "16 hours"}]})
# Frühjahr in London (29.03.2026, 01:00 GMT -> 02:00 BST): Fenster ab 01:30 Ortszeit liegt in der Lücke und beginnt um 02:30
# BST = 01:30 UTC; Lauf um 00:45 UTC davor (Codex 20.12.: Lücke in der eingestellten Zone, nicht in Berlin auflösen). Nicht in
# testdata: Python schreibt Startzeitpunkte mit Versatz 0 als „Z“, Rust „+00:00“ (A-P09-55); das Soll von `load_margin_wh`
# steht im Test `resolve.rs::margin_gap_tests`.
london = shifted(rec(engine, "r022"), "2026-03-29T00:45:00Z")
london["exchange"].insert(0, {"method": "PUT", "path": "/v1/config/general/timezone_override", "body": "Europe/London", "status": 200})
case("lm-dst-london", london, reserve_mode=LM,
     reserve_soc_time_windows={"windows": [{"start_time": "01:30", "end_time": "03:00", "value": 60}]})
print("ok", len(list(out.glob("lm-*.json"))))
