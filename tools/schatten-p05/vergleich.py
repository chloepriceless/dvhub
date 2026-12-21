"""Vergleich Node/Rust für den Eigen-Schatten P05 (Werte aus /api/status und /api/victron/devices)."""
import json, sys

run = sys.argv[1]
def load(n):
    try:
        return json.load(open(f"{run}/{n}"))
    except Exception as e:  # noqa: BLE001
        return {"ladeFehler": str(e)}

ns, rs = load("node-status.json"), load("rust-status.json")
nd, rd = load("node-victron-devices.json"), load("rust-devices.json")
IGN = {"updatedAt", "fieldUpdatedAt", "fieldSourceAt", "lastPollAt", "ts", "at", "pollMs", "durationMs", "latencyMs", "uiToken", "sourceAt", "scannedAt", "port"}
diffs, same = [], 0
def cmp(path, a, b):
    global same
    if isinstance(a, dict) and isinstance(b, dict):
        for k in sorted(set(a) | set(b)):
            if k in IGN: continue
            cmp(f"{path}.{k}", a.get(k, "<fehlt>"), b.get(k, "<fehlt>"))
        return
    if isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
        for i, (x, y) in enumerate(zip(a, b)):
            cmp(f"{path}[{i}]", x, y)
        return
    if isinstance(a, (int, float)) and isinstance(b, (int, float)) and not isinstance(a, bool) and abs(a - b) <= 1e-9 * max(1, abs(a)):
        same += 1; return
    if isinstance(a, str) and isinstance(b, str) and a.replace(":30520:", ":<sim>:") == b.replace(":30530:", ":<sim>:"):
        same += 1; return  # Port der jeweiligen Attrappe (endpointKey)
    if a == b: same += 1; return
    diffs.append(f"{path}: node={json.dumps(a)[:120]} rust={json.dumps(b)[:120]}")
for key in ("meter", "victron", "energyBalance"):
    cmp(key, ns.get(key, "<fehlt>"), rs.get(key, "<fehlt>"))
cmp("devices", {k: v for k, v in nd.items()}, {k: v for k, v in rd.items()})
ns_, rs_ = load("node-scan.json"), load("rust-scan.json")
cmp("scan", {k: ns_.get(k) for k in ("running", "rows", "error", "params")}, {k: rs_.get(k) for k in ("running", "rows", "error", "params")})
print(f"gleich: {same}, verschieden: {len(diffs)}  (Ports der beiden Simulatoren und Zeitstempel ausgenommen)")
for d in diffs: print("  " + d)
