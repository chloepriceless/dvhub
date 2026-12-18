#!/usr/bin/env python3
"""Tests für compare_status.py (voller Schatten-Dienst) mit kleinen künstlichen Mitschrieben.

  python3 -I tools/prod-shadow/test_compare_status.py
"""
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest

COMPARE = pathlib.Path(__file__).with_name("compare.py")
T0 = 1_800_000_000_000


def sample(t, soc=50, grid=100, setpoint=-100, rule="r1", warn=None, dv=0, http="200", ctrl=None, uep=None):
    return {"t_ms": t, "http": http, "http_s": 0.1,
            "meter": {"ok": True, "updatedAt": t - 500, "raw": [grid, 0, 0], "grid_l1_w": grid, "grid_l2_w": 0, "grid_l3_w": 0, "grid_total_w": grid},
            "victron": {"updatedAt": t - 400, "soc": soc, "batteryPowerW": 0, "gridSetpointW": setpoint, "minSocPct": 10},
            "victron_errors": {}, "victronReadError": False, "gridVoltage": {"ok": True, "l1": 230, "frequencyHz": 50},
            "phaseLimitA": 40, "limitSource": "victron", "dvRegs": {"0": dv, "1": 5}, "dvControlValue": dv,
            "steuer": {"ctrl": ctrl or {"forcedOff": False}, "schedule": {"active": rule, "lastWrite": {"gridSetpointW": setpoint}, "lastEvalAt": t},
                       "emergencyStop": {"active": False}, "systemWarnings": warn or [], "epex": uep or {"currentCt": 12.5}}}


def event(t, point, value, outcome="shadow_suppressed", wiederholt=0, source="rule:r1"):
    return {"ts_ms": t, "geschriebenMs": t, "target": {"kind": "modbus", "device": "inverter"}, "point": point,
            "value": {"eng": value, "unit": "W"}, "outcome": outcome, "detail": None, "kind": "write", "action": "command",
            "cause": {"source": source, "gates": []}, "decision_id": f"eval-1-{point}", "wiederholt": wiederholt}


def run(files, *extra):
    with tempfile.TemporaryDirectory() as d:
        for name, rows in files.items():
            if isinstance(rows, str):
                pathlib.Path(f"{d}/{name}").write_text(rows)
            else:
                with open(f"{d}/{name}", "w") as f:
                    f.writelines(json.dumps(r) + "\n" for r in rows)
        out = subprocess.run([sys.executable, "-I", str(COMPARE), d, *extra, "--json"], capture_output=True, text=True, check=True).stdout
        return json.loads(out)


def text(files):
    with tempfile.TemporaryDirectory() as d:
        for name, rows in files.items():
            with open(f"{d}/{name}", "w") as f:
                f.writelines(json.dumps(r) + "\n" for r in rows)
        return subprocess.run([sys.executable, "-I", str(COMPARE), d], capture_output=True, text=True, check=True).stdout


class Statusvergleich(unittest.TestCase):
    def test_gleiche_proben_sind_gleich_und_versatz_zaehlt_nicht(self):
        node = [sample(T0 + i * 10_000) for i in range(6)]
        rust = [sample(T0 + i * 10_000 + 800) for i in range(6)]
        r = run({"node.ndjson": node, "rust-status.ndjson": rust})
        self.assertEqual(r["paare"], 6)
        self.assertEqual(r["messwerte"]["Victron soc"]["gleich_pct"], 100.0)
        self.assertEqual(r["steuerzustand"]["schedule.active"]["gleich_pct"], 100.0)
        # Zeitfelder (lastEvalAt, updatedAt) werden nicht verglichen
        self.assertNotIn("schedule.lastEvalAt", r["steuerzustand"])
        self.assertNotIn("Victron updatedAt", r["anlagenzustand"])

    def test_abweichender_zustand_und_messwert_werden_gefunden(self):
        node = [sample(T0 + i * 10_000, grid=100, rule="r1", setpoint=-100) for i in range(4)]
        rust = [sample(T0 + i * 10_000, grid=140, rule="r2", setpoint=-200, warn=["x"]) for i in range(4)]
        r = run({"node.ndjson": node, "rust-status.ndjson": rust})
        self.assertEqual(r["messwerte"]["Zähler grid_total_w"]["abs_max"], 40)
        self.assertEqual(r["messwerte"]["Zähler grid_total_w"]["bias"], 40.0)
        self.assertEqual(r["steuerzustand"]["schedule.active"]["gleich_pct"], 0.0)
        self.assertEqual(r["steuerzustand"]["schedule.active"]["beispiele"][0]["node"], "r1")
        self.assertEqual(r["anlagenzustand"]["Victron gridSetpointW"]["gleich_pct"], 0.0)
        self.assertEqual(r["steuerzustand"]["systemWarnings"]["gleich_pct"], 0.0)

    def test_ausfaelle_zaehlen_nicht_als_paar(self):
        node = [sample(T0), sample(T0 + 10_000, http="fail"), sample(T0 + 20_000)]
        rust = [sample(T0), sample(T0 + 10_000), sample(T0 + 20_000, http="fail")]
        r = run({"node.ndjson": node, "rust-status.ndjson": rust})
        self.assertEqual((r["node_proben"], r["node_ok"], r["rust_ok"], r["paare"]), (3, 2, 2, 1))

    def test_rotierte_vorgaengerdatei_wird_zuerst_gelesen(self):
        node = [sample(T0 + i * 10_000) for i in range(4)]
        rust = [sample(T0 + i * 10_000) for i in range(4)]
        files = {"node.ndjson.1": node[:2], "node.ndjson": node[2:], "rust-status.ndjson.1": rust[:2], "rust-status.ndjson": rust[2:]}
        self.assertEqual(run(files)["paare"], 4)

    def test_dv_register(self):
        node = [sample(T0, dv=1)]
        rust = [sample(T0, dv=0)]
        r = run({"node.ndjson": node, "rust-status.ndjson": rust})
        self.assertEqual(r["dv_register"]["DV-Register [0]"]["gleich_pct"], 0.0)
        self.assertEqual(r["dv_register"]["DV-Register [1]"]["gleich_pct"], 100.0)


class Schreibabsichten(unittest.TestCase):
    def files(self, node_setpoints, events):
        node = [sample(T0 + i * 10_000, setpoint=v) for i, v in enumerate(node_setpoints)]
        return {"node.ndjson": node, "rust-status.ndjson": [sample(T0 + i * 10_000) for i in range(len(node_setpoints))],
                "rust-events.ndjson": events}

    def test_absicht_gleich_node(self):
        r = run(self.files([-100] * 6, [event(T0, "gridSetpointW", -100)]))
        a = r["absichten"]["inverter/gridSetpointW"]
        self.assertEqual((a["absicht_gleich_node"], a["absicht_ungleich_node"]), (6, 0))
        self.assertEqual(r["absichten_ergebnisse"], {"shadow_suppressed": 1})

    def test_absicht_weicht_ab_und_node_aenderung_ohne_rust(self):
        # Node setzt bei Probe 3 auf 500, Rust wollte weiter -100.
        r = run(self.files([-100, -100, -100, 500, 500, 500], [event(T0, "gridSetpointW", -100)]))
        a = r["absichten"]["inverter/gridSetpointW"]
        self.assertEqual((a["absicht_gleich_node"], a["absicht_ungleich_node"]), (3, 3))
        self.assertEqual(a["abweichungen"][0]["rust_absicht"], -100)
        self.assertEqual((a["node_aenderungen"], a["node_aenderung_von_rust_gewollt"]), (1, 0))
        self.assertEqual(a["node_aenderung_ohne_rust"][0]["node_neu"], 500)

    def test_node_aenderung_von_rust_ebenso_gewollt(self):
        ev = [event(T0, "gridSetpointW", -100), event(T0 + 28_000, "gridSetpointW", 500)]
        a = run(self.files([-100, -100, -100, 500, 500, 500], ev))["absichten"]["inverter/gridSetpointW"]
        self.assertEqual((a["node_aenderungen"], a["node_aenderung_von_rust_gewollt"]), (1, 1))
        self.assertEqual(a["absicht_ungleich_node"], 0)

    def test_absicht_verfaellt_ohne_herzschlag_und_wiederholungen_zaehlen(self):
        node = [sample(T0 + i * 10_000, setpoint=-100) for i in range(60)]  # 10 min
        files = {"node.ndjson": node, "rust-status.ndjson": [sample(T0 + i * 10_000) for i in range(60)],
                 "rust-events.ndjson": [event(T0, "gridSetpointW", -100, wiederholt=7)]}
        r = run(files)
        a = r["absichten"]["inverter/gridSetpointW"]
        self.assertEqual(a["ergebnisse"], {"shadow_suppressed": 8})
        # nur die ersten 330 s haben eine gültige Absicht (34 Proben), danach „keine Absicht“ statt Abweichung
        self.assertEqual((a["absicht_gleich_node"], a["absicht_ungleich_node"]), (34, 0))

    def test_punkt_ohne_node_referenz(self):
        r = run(self.files([-100] * 3, [event(T0, "chargeCurrentA", 20)]))
        a = r["absichten"]["inverter/chargeCurrentA"]
        self.assertFalse(a["node_referenz"])

    def test_text_bericht(self):
        t = text(self.files([-100] * 3, [event(T0, "gridSetpointW", -100)]))
        for s in ("Schatten-Tagesbericht", "Zustand der Steuerung", "Schreibabsichten", "Sicherheit"):
            self.assertIn(s, t)


class Sicherheitszaehler(unittest.TestCase):
    def test_proxy_nft_log_waechter(self):
        files = {"node.ndjson": [sample(T0)], "rust-status.ndjson": [sample(T0)],
                 "proxy-stats.json": json.dumps({"connections": 3, "allowed": {"3": 10, "4": 20}, "rejected": {}, "rejected_total": 0,
                                                 "upstream_errors": 0}),
                 "nft.txt": 'counter packets 4 bytes 240 drop comment "alles andere"\n',
                 "rust.log": "2026-12-14T00:00:00Z WARN [READ-ONLY] Schreibabsicht blockiert: a/b\n2026-12-14T00:00:01Z WARN x 5\n",
                 "watchdog.log": "2026-12-14 STOPP: Node antwortet langsam\n"}
        s = run(files)["sicherheit"]
        self.assertEqual(s["proxy"]["rejected_total"], 0)
        self.assertEqual(s["nft_drop_zaehler"][0][0], "4")
        self.assertEqual(s["rust_log_read_only_blockiert"], 1)
        self.assertEqual(len(s["waechter_stopp"]), 1)


if __name__ == "__main__":
    unittest.main(verbosity=1)
