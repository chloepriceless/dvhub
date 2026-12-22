"""Eingaben fuer die PV-Ladegrenze (EOS v0.4.2, #1692) aus der Aufnahme s030: gleiche Anfragen, Sonnentag mit Abregelung.
Aufruf: python3 gen_pv_cases.py <s030.json> <ziel-ordner>   -> pv-*.json (nur method/path/body/now/name; Antworten nimmt run.sh auf)
Jeder Fall setzt am Akku adapter_supports_pv_charge_limit = true."""
import copy, json, math, sys
from pathlib import Path

base = json.loads(Path(sys.argv[1]).read_text()); out = Path(sys.argv[2]); out.mkdir(parents=True, exist_ok=True)

def sun(ts, peak):
    hour = int(ts[11:13]) + int(ts[14:16]) / 60.0
    if not 6.5 <= hour <= 15.5:
        return 0
    wobble = 1.0 - 0.06 * ((int(ts[11:13]) * 4 + int(ts[14:16]) // 15) % 3) / 2
    return int(round(peak * math.sin(math.pi * (hour - 6.5) / 9.0) * wobble))

def case(name, export_w, soc, peak=14000, cap=12000, max_soc=100, switchable=True, dm=False, tariff=None, price=None, load=600):
    c = copy.deepcopy(base); c["name"] = name
    for e in c["exchange"]:
        e.pop("reply", None); e.pop("effective", None); e["status"] = 200
        p, b = e["path"], e.get("body")
        if p == "/v1/config/devices/grid_connection/export_limit_w": e["body"] = export_w
        elif p == "/v1/config/feedintariff/direct_marketing_enabled": e["body"] = dm
        elif p == "/v1/config/devices/batteries":
            bat = b["battery1"]
            bat["adapter_supports_pv_charge_limit"] = True
            bat["pv_charge_switchable"] = switchable
            bat["profile_adjustment"]["nominal_capacity_wh"] = cap
            bat["min_soc_percentage"] = 10; bat["max_soc_percentage"] = max_soc
        elif p.startswith("/v1/prediction/import/"):
            for ts, row in b["data"].items():
                if "pvforecast_ac_power" in row: row["pvforecast_ac_power"] = sun(ts, peak)
                if "loadforecast_power_w" in row: row["loadforecast_power_w"] = load
                if "feed_in_tariff_wh" in row: row["feed_in_tariff_wh"] = tariff(ts) if tariff else 0.00008
                if "elecprice_marketprice_wh" in row: row["elecprice_marketprice_wh"] = price(ts) if price else 0.00025
        elif p == "/v1/optimize": e["body"] = {"soc": {"battery1": soc}}
        elif "battery1-soc-factor" in p:
            e["path"] = p.split("&value=")[0] + f"&value={soc / 100.0}"
    (out / f"{name}.json").write_text(json.dumps(c))

midday = lambda ts: 10 <= int(ts[11:13]) < 13
case("pv-abregelung", 5000, 20)
case("pv-ohne-abregelung", 27000, 20, peak=9000)
case("pv-einspeisegrenze-1w", 1, 20)
case("pv-akku-fast-voll", 5000, 93)
case("pv-negative-preise", 5000, 20, tariff=lambda ts: -0.00006 if midday(ts) else 0.00008, price=lambda ts: 0.00002 if midday(ts) else 0.00025)
case("pv-nicht-schaltbar", 5000, 20, switchable=False)
case("pv-direktvermarktung", 5000, 40, dm=True, tariff=lambda ts: 0.00016 if midday(ts) else 0.00007)
case("pv-kleiner-akku", 6000, 10, cap=6000, peak=16000)
print("ok", len(list(out.glob("*.json"))))
