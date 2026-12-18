#!/usr/bin/env python3
"""Node-Attrappe auf 127.0.0.1:8080 für die Testbank: liefert /api/status mit festen, plausiblen Werten (Victron-Anlage).
Der Betriebsmodus steht in /run/fake-node.mode: ok | meterbad | slow | down. Jede Anfrage wird mit Zeit und Pfad protokolliert."""
import http.server
import json
import sys
import time

LOG = open(sys.argv[1], "a", buffering=1)
MODE = "/run/fake-node.mode"


def mode():
    try:
        return open(MODE).read().strip() or "ok"
    except OSError:
        return "ok"


class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_GET(self):
        LOG.write(f"{time.time():.3f} GET {self.path} von {self.client_address[0]}:{self.client_address[1]}\n")
        m = mode()
        if m == "down":
            self.send_response(503)
            self.end_headers()
            return
        if m == "slow":
            time.sleep(2.6)
        now = int(time.time() * 1000)
        body = {"now": now, "meter": {"ok": m != "meterbad", "updatedAt": now - 300, "raw": [100, 0, 0], "grid_l1_w": 100, "grid_l2_w": 0,
                                      "grid_l3_w": 0, "grid_total_w": 100, "error": "timeout" if m == "meterbad" else None},
                "victron": {"updatedAt": now - 250, "soc": 55, "batteryPowerW": 0, "gridSetpointW": -100, "minSocPct": 10, "pvTotalW": 0,
                            "errors": {}},
                "gridVoltage": {"ok": True, "l1": 230.1, "frequencyHz": 50.0}, "gridConnection": {"phaseLimitA": 40, "victronReadError": False},
                "dvRegs": {"0": 0, "1": 5}, "dvControlValue": 0, "runtime": {"ready": True},
                "schedule": {"active": "r1", "lastWrite": {"gridSetpointW": -100}}, "emergencyStop": {"active": False}, "systemWarnings": []}
        data = json.dumps(body).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class S(http.server.ThreadingHTTPServer):
    allow_reuse_address = True


S(("127.0.0.1", 8080), H).serve_forever()
