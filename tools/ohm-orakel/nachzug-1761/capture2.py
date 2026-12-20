"""Spielt die Austausche gegen Python-EOS main 0974b4cc ab (reiner Python-Kern, kein Rust-Kern) und nimmt Antworten und
die Kern-Eingabe auf. Kern-Eingabe = was DeviceSearch.solve beim ersten Lauf bekommt, kodiert wie rustbridge.encode (fab6332f).
Aufruf im Image: capture2.py IN_DIR OUT_DIR [Fall ...]"""
import dataclasses, hashlib, json, math, os, sys, tempfile
from pathlib import Path
import numpy as np

src, dst = Path(sys.argv[1]), Path(sys.argv[2]); dst.mkdir(parents=True, exist_ok=True)
files = sorted(src.glob("*.json"))
if len(sys.argv) > 3:
    wanted = sys.argv[3:]
    missing = sorted(set(wanted) - {f.stem for f in files})
    if missing:
        sys.exit(f"capture2.py: keine Eingabe für {', '.join(missing)} in {src} (vorhanden: {', '.join(f.stem for f in files) or 'keine'})")
    files = [f for f in files if f.stem in wanted]
SKIP = {"trace"}
def num(x):
    x = float(x)
    if math.isnan(x): return "NaN"
    if math.isinf(x): return "Infinity" if x > 0 else "-Infinity"
    return repr(x)
def encode(x):
    if x is None or isinstance(x, (str, bool)): return x
    if isinstance(x, np.bool_): return bool(x)
    if isinstance(x, (int, np.integer)): return int(x)
    if isinstance(x, (float, np.floating)): return num(x)
    if isinstance(x, np.ndarray):
        flat = [encode(v) for v in x.ravel(order="C").tolist()]
        return flat if x.ndim == 1 else {"shape": list(x.shape), "data": flat}
    if dataclasses.is_dataclass(x) and not isinstance(x, type):
        return {f.name: encode(getattr(x, f.name)) for f in dataclasses.fields(x) if f.name not in SKIP}
    if isinstance(x, dict): return {str(k): encode(v) for k, v in x.items()}
    if isinstance(x, (tuple, list)): return [encode(v) for v in x]
    raise TypeError(type(x).__name__)

def fingerprint(case):
    """Fingerabdruck der Eingabe (Zeitpunkt und alle Anfragen samt Rümpfen); conv.py rechnet ihn aus der Fall-Datei nach."""
    return hashlib.sha256(json.dumps({"now": case["now"], "exchange": case["exchange"]}).encode()).hexdigest()

def isolate():
    tmp = Path(tempfile.mkdtemp(prefix="ohm-neu-"))
    for sub in ("home", "config", "data"): (tmp / sub).mkdir()
    (tmp / "config" / "EOS.config.json").write_text("{}")
    for k in list(os.environ):
        if k.startswith("EOS_"): del os.environ[k]
    os.environ.update(HOME=str(tmp / "home"), EOS_DIR=str(tmp), EOS_CONFIG_DIR=str(tmp / "config"),
                      EOS_DATA_DIR=str(tmp / "data"), EOS_LOGGING__CONSOLE_LEVEL="ERROR")
    return tmp

failed = []
for f in files:
    case = json.loads(f.read_text())
    pid = os.fork()
    if pid:
        _, status = os.waitpid(pid, 0)
        if status != 0:
            failed.append(f.name)
            print(f"FEHLER: Aufnahme {f.name} fehlgeschlagen (Wait-Status {status})", file=sys.stderr)
        continue
    tmp = isolate()
    import pendulum
    fixed = pendulum.parse(case["now"]); 
    def fake_now(tz=None):
        return fixed.in_timezone(tz) if tz is not None else fixed.in_timezone(pendulum.local_timezone())
    pendulum.now = fake_now
    kern = []
    from akkudoktoreos.optimization.search.search import DeviceSearch
    orig = DeviceSearch.solve
    def solve(self, start=None, *, affected=()):
        if not kern:
            kern.append({"schema": 1, "problem": encode(self.problem), "objective_settings": encode(self.objective.settings),
                         "search_settings": encode(self.settings), "search_space": encode(self.space), "start": encode(start),
                         "affected": [[r.kind, r.index] for r in affected], "threads": None})
        return orig(self, start, affected=affected)
    DeviceSearch.solve = solve
    from fastapi.testclient import TestClient
    from akkudoktoreos.server.eos import app
    from akkudoktoreos.core.coreabc import get_config
    out = []
    with TestClient(app) as client:
        assert str(get_config().general.config_file_path).startswith(str(tmp))
        for step in case["exchange"]:
            r = client.request(step["method"], step["path"], json=step.get("body"))
            try: body = r.json()
            except Exception: body = None if not r.content else r.text
            out.append({"method": step["method"], "path": step["path"], "status": r.status_code, "body": body})
    (dst / f.name).write_text(json.dumps({"name": case["name"], "now": case["now"], "input": fingerprint(case), "replies": out, "kernel": kern}))
    os._exit(0)

if failed:
    print(f"{len(failed)} Aufnahme(n) fehlgeschlagen: {failed}", file=sys.stderr)
    sys.exit(1)
