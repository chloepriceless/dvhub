#!/usr/bin/env python3
"""Tests für compare.py (Prod-Schatten-Vergleich) mit kleinen künstlichen Mitschrieben.

  python3 -I tools/prod-shadow/test_compare.py
Codex 36c55ad: fehlgeschlagene Lesungen dürfen nicht als frische Werte zählen (P2), und das
Zählerformat kommt aus den Metadaten statt aus dem Wertebereich (P2).
"""
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest

COMPARE = pathlib.Path(__file__).with_name("compare.py")


def meter_node(ok, t, total, raw, error=None):
    return {"ok": ok, "updatedAt": t, "raw": raw, "grid_l1_w": total, "grid_l2_w": 0, "grid_l3_w": 0,
            "grid_total_w": total, "error": error}


def meter_rust(ok, t, total, raw, error=None):
    # Serialisierung wie MeterState (camelCase), siehe rust-full.ndjson.
    return {"ok": ok, "updatedAt": t, "raw": raw, "gridL1W": total, "gridL2W": 0, "gridL3W": 0, "gridTotalW": total,
            "error": error, "consecutiveErrors": 0 if ok else 1, "nextRetryAt": None}


def rust_row(t, m, soc=50, errors=None, meter_raw="u16", gv=None):
    fails = int(not m["ok"]) + len(errors or {}) + int(bool((gv or {}).get("error")))
    row = {"ts_ms": t, "cycle": {"errors": fails, "requests": 13, "duration_us": 1000, "max_request_us": 500},
           "meter": m, "dv_regs": [0, 0, 0, 0, 0],
           "victron": {"values": {"soc": soc}, "errors": errors or {}, "fieldUpdatedAt": {"soc": t}, "updatedAt": t,
                       "gridVoltage": gv}}
    if meter_raw is not None:
        row["meter_raw"] = meter_raw
    return row


def node_row(t, m, soc=50, victron_errors=None, gv=None):
    return {"t_ms": t + 100, "http": "200", "http_s": 0.1, "meter": m, "victron": {"updatedAt": t, "soc": soc},
            "victron_errors": victron_errors or {}, "gridVoltage": gv, "dvRegs": {}}


def paare(res, name):
    return (res["vergleich"].get(name) or {}).get("paare", 0)


def run(rust, node, *extra):
    with tempfile.TemporaryDirectory() as d:
        for name, rows in (("rust-full.ndjson", rust), ("node.ndjson", node)):
            with open(f"{d}/{name}", "w") as f:
                f.writelines(json.dumps(r) + "\n" for r in rows)
        out = subprocess.run([sys.executable, "-I", str(COMPARE), d, *extra, "--json"], capture_output=True, text=True,
                             check=True).stdout
        return json.loads(out)


class Lesefehler(unittest.TestCase):
    # Jeweils eine fehlerfreie Rust-Zeile weit weg (Δt > Grenze) vor der Fehlerzeile: der Vergleich
    # beginnt erst ab dem ersten fehlerfreien Durchlauf, und ohne Fehlerzeile darf kein Paar entstehen.
    def test_zaehlerfehler_rust_alte_werte_mit_neuem_zeitstempel_zaehlen_nicht(self):
        rust = [rust_row(1000, meter_rust(True, 1000, 100, [100, 0, 0])),
                # Lesefehler: Rust behält die Werte, rückt aber updatedAt vor (Poller::meter_error).
                rust_row(50000, meter_rust(False, 50000, 100, [100, 0, 0], error="timeout"))]
        node = [node_row(50000, meter_node(True, 50000, 100, [100, 0, 0]))]
        res = run(rust, node)
        self.assertEqual(paare(res, "Netz grid_total_w"), 0, "veralteter Rust-Wert darf kein Paar bilden")
        self.assertEqual(paare(res, "dvRegs[0] (s16)"), 0)
        self.assertEqual(res["uebersprungen"]["rust_zaehler_fehler"], 1)

    def test_zaehlerfehler_node_wird_nicht_verglichen(self):
        rust = [rust_row(1000, meter_rust(True, 1000, 100, [100, 0, 0]))]
        node = [node_row(1000, meter_node(False, 1000, 100, [100, 0, 0], error="timeout"))]
        res = run(rust, node)
        self.assertEqual(paare(res, "Netz grid_total_w"), 0)
        self.assertEqual(res["uebersprungen"]["node_zaehler_fehler"], 1)

    def test_victron_feld_mit_lesefehler_zaehlt_nicht(self):
        rust = [rust_row(1000, meter_rust(True, 1000, 1, [1, 0, 0]), soc=50),
                rust_row(50000, meter_rust(True, 50000, 1, [1, 0, 0]), soc=50, errors={"soc": "timeout"})]
        node = [node_row(50000, meter_node(True, 50000, 1, [1, 0, 0]), soc=50)]
        self.assertEqual(paare(run(rust, node), "Victron soc"), 0)
        rust = [rust_row(1000, meter_rust(True, 1000, 1, [1, 0, 0]), soc=50)]
        node = [node_row(1000, meter_node(True, 1000, 1, [1, 0, 0]), soc=50, victron_errors={"soc": "timeout"})]
        self.assertEqual(paare(run(rust, node), "Victron soc"), 0)

    def test_teilfehler_beidseitig_kein_falscher_durchlauf(self):
        # Codex e3f1ca1: Beide Seiten lesen SoC bei 50 000 ms, danach läuft ein anderer Request in einen
        # Timeout und rückt victron.updatedAt auf 52 000 vor. Rust liest den nächsten Durchlauf bei 52 100.
        # Node-Zeitstempel 52 000 darf nicht mit dem Folgedurchlauf (anderer SoC) gepaart werden.
        a = rust_row(50000, meter_rust(True, 50000, 1, [1, 0, 0]), soc=50, errors={"batteryPowerW": "timeout"})
        a["victron"]["updatedAt"] = 52000
        b = rust_row(52100, meter_rust(True, 52100, 1, [1, 0, 0]), soc=60)
        n = node_row(52000, meter_node(True, 52000, 1, [1, 0, 0]), soc=50, victron_errors={"batteryPowerW": "timeout"})
        res = run([rust_row(1000, meter_rust(True, 1000, 1, [1, 0, 0])), a, b], [n])
        v = res["vergleich"].get("Victron soc")
        self.assertTrue(not v or not v["paare"] or v["gleich_pct"] == 100.0, f"falscher Durchlauf gepaart: {v}")
        self.assertEqual(res["uebersprungen"]["node_victron_fehler_proben"], 1)

    def test_fehlerfreie_lesung_wird_verglichen(self):
        rust = [rust_row(1000, meter_rust(True, 1000, 100, [100, 0, 0]), soc=50)]
        node = [node_row(1000, meter_node(True, 1000, 100, [100, 0, 0]), soc=50)]
        res = run(rust, node)
        self.assertEqual(paare(res, "Netz grid_total_w"), 1)
        self.assertEqual(res["vergleich"]["Netz grid_total_w"]["gleich_pct"], 100.0)
        self.assertEqual(res["vergleich"]["Victron soc"]["gleich_pct"], 100.0)

    def test_netzspannung_mit_fehler_zaehlt_nicht(self):
        node = [node_row(50000, meter_node(True, 50000, 1, [1, 0, 0]),
                         gv={"ok": True, "l1": 231.0, "updatedAt": 50000})]
        gv_bad = {"l1": 230.0, "updatedAt": 50000, "error": "timeout"}
        rust = [rust_row(1000, meter_rust(True, 1000, 1, [1, 0, 0])),
                rust_row(50000, meter_rust(True, 50000, 1, [1, 0, 0]), gv=gv_bad)]
        self.assertEqual(paare(run(rust, node), "Netzspannung l1"), 0)
        gv_ok = {"l1": 230.0, "updatedAt": 50000, "error": None}
        rust = [rust_row(50000, meter_rust(True, 50000, 1, [1, 0, 0]), gv=gv_ok)]
        self.assertEqual(paare(run(rust, node), "Netzspannung l1"), 1)
        node[0]["gridVoltage"]["ok"] = False
        self.assertEqual(paare(run(rust, node), "Netzspannung l1"), 0)


class Zaehlerformat(unittest.TestCase):
    def test_float32_ganzzahlige_watt_ohne_s16(self):
        rust = [rust_row(1000, meter_rust(True, 1000, 32767, [32767, 0, 0, 0]), meter_raw="float32")]
        node = [node_row(1000, meter_node(True, 1000, 32768, [32768, 0, 0, 0]))]
        v = run(rust, node)["vergleich"]
        self.assertIn("Zähler raw[0] (float32)", v)
        self.assertEqual(v["Zähler raw[0] (float32)"]["abs_max"], 1.0)

    def test_u16_aus_metadaten_als_s16(self):
        rust = [rust_row(1000, meter_rust(True, 1000, -133, [65403, 0, 0]), meter_raw="u16")]
        node = [node_row(1000, meter_node(True, 1000, -133, [65403, 0, 0]))]
        v = run(rust, node)["vergleich"]
        self.assertEqual(v["Zähler raw[0] (s16)"]["gleich_pct"], 100.0)

    def test_ohne_metadaten_roh_oder_schalter(self):
        rust = [rust_row(1000, meter_rust(True, 1000, -133, [65403, 0, 0]), meter_raw=None)]
        node = [node_row(1000, meter_node(True, 1000, -133, [65403, 0, 0]))]
        self.assertIn("Zähler raw[0] (roh, Format unbekannt)", run(rust, node)["vergleich"])
        self.assertIn("Zähler raw[0] (s16)", run(rust, node, "--zaehler-raw=u16")["vergleich"])

    def test_schalter_widerspricht_metadaten(self):
        rust = [rust_row(1000, meter_rust(True, 1000, 1, [1, 0, 0]), meter_raw="float32")]
        node = [node_row(1000, meter_node(True, 1000, 1, [1, 0, 0]))]
        with self.assertRaises(subprocess.CalledProcessError):
            run(rust, node, "--zaehler-raw=u16")


if __name__ == "__main__":
    unittest.main(verbosity=1)
