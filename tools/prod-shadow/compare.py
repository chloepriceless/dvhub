#!/usr/bin/env python3
"""Prod-Schatten auswerten: Rust (rust-full.ndjson) gegen Node (/api/status-Mitschrieb node.ndjson).

  python3 -I compare.py OUTDIR [START_MS] [END_MS] [--json] [--zaehler-raw=u16|float32]
Liegt in OUTDIR eine rust-status.ndjson (voller Dienst `dvhub serve`), übernimmt compare_status.py (Tagesbericht).
Zeitliche Zuordnung: zu jeder Node-Probe die Rust-Zeile, deren Lese-Zeitstempel (meter.updatedAt bzw.
victron.updatedAt / gridVoltage.updatedAt) dem Node-Lese-Zeitstempel am nächsten liegt.
Fehlgeschlagene Lesungen zählen auf keiner Seite (Codex 36c55ad P2): Beide Seiten behalten bei einem
Fehler die alten Werte und rücken den Zeitstempel trotzdem vor. Verglichen wird deshalb nur ein Zähler
mit ok=true, Victron-Werte nur aus Durchläufen ohne jeden Victron-Lesefehler – auf beiden Seiten, denn
ein Timeout rückt victron.updatedAt vor und der Node-Mitschrieb hat keine Feld-Zeitstempel (Codex
e3f1ca1 P2) – und eine Netzspannung ohne Fehler. Was entfällt, steht in „uebersprungen“.
Zählerformat (Codex 36c55ad P2): aus `meter_raw` der Rust-Zeilen (poll-bench ab 20.11.2026), sonst
`--zaehler-raw`; ohne beides werden die Rohwerte ohne s16-Umrechnung verglichen.
"""
import bisect
import json
import os
import statistics as st
import sys


def load(p):
    out = []
    with open(p) as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                out.append(json.loads(line))
            except json.JSONDecodeError:
                pass
    return out


def pctl(xs, p):
    if not xs:
        return None
    xs = sorted(xs)
    return xs[min(len(xs) - 1, round((len(xs) - 1) * p))]


def node_phase(t_ms, start_ms, end_ms):
    if start_ms is None:
        return "all"
    if t_ms < start_ms:
        return "vorher"
    if end_ms is not None and t_ms > end_ms:
        return "nachher"
    return "waehrend"


def main():
    d = sys.argv[1]
    # Voller Dienst (`dvhub serve`): Rust-/api/status statt poll-bench → eigene Auswertung (compare_status.py, Tagesbericht).
    if os.path.exists(f"{d}/rust-status.ndjson"):
        import importlib.util
        spec = importlib.util.spec_from_file_location("compare_status", os.path.join(os.path.dirname(os.path.abspath(__file__)), "compare_status.py"))
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        sys.exit(mod.main(sys.argv[1:]))
    args = [a for a in sys.argv[2:] if not a.startswith("--")]
    opts = dict(a[2:].split("=", 1) for a in sys.argv[2:] if a.startswith("--") and "=" in a)
    start_ms = int(args[0]) if len(args) > 0 else None
    end_ms = int(args[1]) if len(args) > 1 else None
    node = load(f"{d}/node.ndjson")
    rust_all = load(f"{d}/rust-full.ndjson")
    # Zählerformat aus den Metadaten der Rust-Zeilen, nie aus dem Wertebereich.
    fmt_meta = {r.get("meter_raw") for r in rust_all if r.get("meter_raw")}
    if len(fmt_meta) > 1:
        sys.exit(f"compare.py: meter_raw uneinheitlich in rust-full.ndjson: {sorted(fmt_meta)}")
    meter_fmt = next(iter(fmt_meta), None)
    opt_fmt = opts.get("zaehler-raw")
    if opt_fmt is not None:
        if opt_fmt not in ("u16", "float32"):
            sys.exit(f"compare.py: --zaehler-raw={opt_fmt} unbekannt (u16|float32)")
        if meter_fmt is not None and meter_fmt != opt_fmt:
            sys.exit(f"compare.py: --zaehler-raw={opt_fmt} widerspricht meter_raw={meter_fmt} der Rust-Zeilen")
        meter_fmt = opt_fmt
    # Anlauf: Durchläufe vor dem ersten fehlerfreien zählen nur in der Gesundheit (Proxy lauschte noch nicht).
    first_ok = next((i for i, r in enumerate(rust_all) if r["cycle"]["errors"] == 0), len(rust_all))
    rust = rust_all[first_ok:]
    res = {"node_samples": len(node), "rust_lines": len(rust_all), "rust_anlauf_zeilen": first_ok,
           "rust_von_ms": rust[0]["ts_ms"] if rust else None, "rust_bis_ms": rust[-1]["ts_ms"] if rust else None}

    # --- Node-Gesundheit je Phase (vorher/während/nachher) ---
    health = {}
    for n in node:
        ph = node_phase(n["t_ms"], start_ms, end_ms)
        h = health.setdefault(ph, {"n": 0, "http_fail": 0, "meter_not_ok": 0, "meter_err": 0, "victron_err": 0,
                                   "victron_read_error": 0, "meter_age_ms": [], "victron_age_ms": [], "http_s": [],
                                   "node_takt_ms": []})
        h["n"] += 1
        if n.get("http") != "200":
            h["http_fail"] += 1
            continue
        m, v = n.get("meter") or {}, n.get("victron") or {}
        if not m.get("ok"):
            h["meter_not_ok"] += 1
        if m.get("error"):
            h["meter_err"] += 1
        if n.get("victron_errors"):
            h["victron_err"] += 1
        if n.get("victronReadError"):
            h["victron_read_error"] += 1
        if m.get("updatedAt"):
            h["meter_age_ms"].append(n["t_ms"] - m["updatedAt"])
        if v.get("updatedAt"):
            h["victron_age_ms"].append(n["t_ms"] - v["updatedAt"])
        h["http_s"].append(n.get("http_s", 0))
        # Node-Lesedauer je Takt: letzte Victron-Lesung minus Zählerlesung desselben Durchlaufs (GX-Antwortzeit).
        if m.get("updatedAt") and v.get("updatedAt") and 0 <= v["updatedAt"] - m["updatedAt"] < 1500:
            h["node_takt_ms"].append(v["updatedAt"] - m["updatedAt"])
    for h in health.values():
        for k in ("meter_age_ms", "victron_age_ms", "http_s", "node_takt_ms"):
            xs = h.pop(k)
            h[k] = {"n": len(xs), "p50": pctl(xs, .5), "p95": pctl(xs, .95), "max": max(xs) if xs else None,
                    "mean": round(st.mean(xs), 3) if xs else None}
    res["node_health"] = health

    # --- Rust-Gesundheit ---
    # Gesundheit aus ALLEN Zeilen, inkl. Anlauf (Codex b9f5a1a P2); verglichen wird erst ab dem ersten Erfolg.
    cyc = [r["cycle"] for r in rust_all]
    if rust:
        span_s = (rust[-1]["ts_ms"] - rust[0]["ts_ms"]) / 1000
        res["rust_takt_s"] = round(span_s / max(1, len(rust) - 1), 3)
    res["rust_cycles"] = {
        "n": len(cyc), "errors_total": sum(c["errors"] for c in cyc),
        "cycles_with_errors": sum(1 for c in cyc if c["errors"]),
        "requests_per_cycle": sorted({c["requests"] for c in cyc}),
        "cycle_ms_p50": (pctl([c["duration_us"] for c in cyc], .5) or 0) / 1000,
        "cycle_ms_p95": (pctl([c["duration_us"] for c in cyc], .95) or 0) / 1000,
        "cycle_ms_max": max((c["duration_us"] for c in cyc), default=0) / 1000,
        "max_request_ms": max((c["max_request_us"] for c in cyc), default=0) / 1000,
        "meter_not_ok": sum(1 for r in rust_all if not r["meter"].get("ok")),
        "victron_errors_lines": sum(1 for r in rust_all if r["victron"].get("errors")),
        "victron_errors_lines_nach_anlauf": sum(1 for r in rust if r["victron"].get("errors")),
        "error_texts": sorted({str(r["victron"].get("errors")) for r in rust_all if r["victron"].get("errors")}
                              | {str(r["meter"].get("error")) for r in rust_all if r["meter"].get("error")})[:10],
    }

    # --- Zuordnung (nur erfolgreiche Lesungen, Codex 36c55ad P2) ---
    def idx(key, ok=lambda r: True):
        pts = sorted((key(r), i) for i, r in enumerate(rust) if ok(r) and key(r))
        return [p[0] for p in pts], [p[1] for p in pts]

    def verr(r):
        return r["victron"].get("errors") or {}

    def rgv(r):
        return r["victron"].get("gridVoltage") or {}

    meter_ok = lambda r: r["meter"].get("ok") is True  # noqa: E731
    m_ts, m_i = idx(lambda r: r["meter"].get("updatedAt"), meter_ok)
    g_ts, g_i = idx(lambda r: rgv(r).get("updatedAt"), lambda r: not rgv(r).get("error"))
    # Victron nur aus Durchläufen ohne Lesefehler: Dort ist victron.updatedAt die letzte erfolgreiche
    # Lesung, und kein Wert ist ein gehaltener Altwert eines gescheiterten Requests. Node genauso (unten).
    v_ts, v_i = idx(lambda r: r["victron"].get("updatedAt"), lambda r: not verr(r))
    # Abgeleitete Werte (PV gesamt, Bezug/Einspeisung, Laden/Entladen) hängen zusätzlich am Zähler.
    vd_ts, vd_i = idx(lambda r: r["victron"].get("updatedAt"), lambda r: not verr(r) and meter_ok(r))

    skip = {"rust_zaehler_fehler": sum(1 for r in rust if not meter_ok(r)),
            "rust_victron_zeilen_mit_fehler": sum(1 for r in rust if verr(r)),
            "rust_netzspannung_fehler": sum(1 for r in rust if rgv(r).get("error")),
            "node_zaehler_fehler": 0, "node_victron_fehler_proben": 0, "node_netzspannung_fehler": 0}

    def nearest(ts_list, i_list, t):
        if not ts_list:
            return None, None
        k = bisect.bisect_left(ts_list, t)
        best = None
        for j in (k - 1, k):
            if 0 <= j < len(ts_list):
                if best is None or abs(ts_list[j] - t) < abs(ts_list[best] - t):
                    best = j
        return rust[i_list[best]], ts_list[best] - t

    rows = {}

    def add(name, nv, rv, dt, s16=False):
        if nv is None and rv is None:
            return
        if s16:
            nv = None if nv is None else (nv - 65536 if nv >= 32768 else nv)
            rv = None if rv is None else (rv - 65536 if rv >= 32768 else rv)
        r = rows.setdefault(name, {"pairs": 0, "equal": 0, "node_null": 0, "rust_null": 0, "abs": [], "rel": [], "dt": [],
                                   "signed": [], "near": 0, "near_equal": 0})
        if nv is None:
            r["node_null"] += 1
            return
        if rv is None:
            r["rust_null"] += 1
            return
        r["pairs"] += 1
        r["dt"].append(abs(dt))
        a = abs(float(rv) - float(nv))
        r["signed"].append(float(rv) - float(nv))
        if a == 0:
            r["equal"] += 1
        if abs(dt) <= 250:
            r["near"] += 1
            r["near_equal"] += a == 0
        if abs(dt) <= 50:
            r["n50"] = r.get("n50", 0) + 1
            r["n50_equal"] = r.get("n50_equal", 0) + (a == 0)
        r["abs"].append(a)
        if abs(float(nv)) >= 1:
            r["rel"].append(a / abs(float(nv)))

    MAXDT = 1500  # ms: nur Paare, deren Lesezeitpunkte höchstens 1,5 s auseinander liegen
    for n in node:
        if start_ms is not None and (n["t_ms"] < start_ms or (end_ms is not None and n["t_ms"] > end_ms)):
            continue
        if n.get("http") != "200":
            continue
        m, v, gv = n.get("meter") or {}, n.get("victron") or {}, n.get("gridVoltage") or {}
        n_verr = n.get("victron_errors") or {}
        n_meter_ok = m.get("ok") is True
        if not n_meter_ok:
            skip["node_zaehler_fehler"] += 1
        r, dt = nearest(m_ts, m_i, m.get("updatedAt") or 0)
        if n_meter_ok and r is not None and abs(dt) <= MAXDT:
            rm = r["meter"]
            for nk, rk in (("grid_l1_w", "gridL1W"), ("grid_l2_w", "gridL2W"), ("grid_l3_w", "gridL3W"), ("grid_total_w", "gridTotalW")):
                add(f"Netz {nk}", m.get(nk), rm.get(rk), dt)
            # s16 nur bei Registerwörtern (u16); float32-Zähler legen Watt ab. Format aus den Metadaten.
            words = meter_fmt == "u16"
            label = {"u16": " (s16)", "float32": " (float32)"}.get(meter_fmt, " (roh, Format unbekannt)")
            raw_n, raw_r = m.get("raw") or [], rm.get("raw") or []
            for j in range(3):
                add(f"Zähler raw[{j}]{label}", (raw_n + [None] * 3)[j], (raw_r + [None] * 3)[j], dt, s16=words)
            # dvRegs entstehen mit der Zählerlesung → Zuordnung über den Zähler-Zeitstempel (Codex 0b67499 P2).
            dvr = n.get("dvRegs") or {}
            for j in ("0", "1", "3", "4"):
                add(f"dvRegs[{j}] (s16)", dvr.get(j), (r.get("dv_regs") or [None] * 5)[int(j)], dt, s16=True)
        if n_verr:
            skip["node_victron_fehler_proben"] += 1
        r, dt = nearest(v_ts, v_i, v.get("updatedAt") or 0)
        if not n_verr and r is not None and abs(dt) <= MAXDT:
            vals = r["victron"].get("values") or {}
            for k in ("soc", "batteryPowerW", "pvPowerW", "acPvL1W", "acPvL2W", "acPvL3W", "selfConsumptionW",
                      "gridSetpointW", "minSocPct", "activeSocLimitPct", "maxDischargeW", "feedExcessDcPv",
                      "dontFeedExcessAcPv"):
                add(f"Victron {k}", v.get(k), vals.get(k), dt)
            # Node: phaseLimitA = min(gridConnection.phaseLimitA aus der Config, Victron-2714). Prod-Config hat
            # keinen eigenen Phasenwert (geprüft 10.11.), also phaseLimitA = 2714-Wert, solange er frisch und
            # fehlerfrei ist (victronReadError false, Wert nicht null). Codex 0b67499/27d6495 P2.
            if n.get("victronReadError") is False and n.get("phaseLimitA") is not None:
                add("2714 AcInputLimit A (Node phaseLimitA, Config ohne Phasenwert)", n.get("phaseLimitA"),
                    vals.get("acInputLimitA"), dt)
        if not n_verr and n_meter_ok:
            r, dt = nearest(vd_ts, vd_i, v.get("updatedAt") or 0)
            if r is not None and abs(dt) <= MAXDT:
                for nk, rk in (("pvAcW", "pvAcW"), ("pvTotalW", "pvTotalW"), ("gridImportW", "gridImportW"),
                               ("gridExportW", "gridExportW"), ("batteryChargeW", "batteryChargeW"),
                               ("batteryDischargeW", "batteryDischargeW")):
                    add(f"abgeleitet {nk}", v.get(nk), r["victron"].get(rk), dt)
        if gv.get("ok") is False or gv.get("error"):
            skip["node_netzspannung_fehler"] += 1
            continue
        r, dt = nearest(g_ts, g_i, gv.get("updatedAt") or 0)
        if r is not None and abs(dt) <= 5000:
            rg = rgv(r)
            for k in ("l1", "l2", "l3", "frequencyHz"):
                add(f"Netzspannung {k}", gv.get(k), rg.get(k), dt)

    res["zaehler_raw"] = meter_fmt
    res["uebersprungen"] = skip
    table = {}
    for name, r in rows.items():
        table[name] = {
            "paare": r["pairs"], "gleich_pct": round(100 * r["equal"] / r["pairs"], 1) if r["pairs"] else None,
            "abs_p50": pctl(r["abs"], .5), "abs_p95": pctl(r["abs"], .95), "abs_max": max(r["abs"]) if r["abs"] else None,
            "rel_p50_pct": round(100 * pctl(r["rel"], .5), 2) if r["rel"] else None,
            "rel_p95_pct": round(100 * pctl(r["rel"], .95), 2) if r["rel"] else None,
            "dt_ms_p50": pctl(r["dt"], .5), "node_null": r["node_null"], "rust_null": r["rust_null"],
            "bias": round(st.mean(r["signed"]), 2) if r["signed"] else None,
            "paare_dt50": r.get("n50", 0), "gleich_dt50_pct": round(100 * r.get("n50_equal", 0) / r["n50"], 1) if r.get("n50") else None,
            "nah_paare": r["near"], "nah_gleich_pct": round(100 * r["near_equal"] / r["near"], 1) if r["near"] else None,
        }
    res["vergleich"] = table
    if "--json" in sys.argv:
        print(json.dumps(res, ensure_ascii=False, indent=1))
        return
    print(json.dumps({k: v for k, v in res.items() if k != "vergleich"}, ensure_ascii=False, indent=1))
    print(f"\n{'Größe':58} {'Paare':>6} {'gleich%':>7} {'abs p50':>8} {'abs p95':>8} {'abs max':>8} {'rel p50%':>8} {'rel p95%':>8} {'Δt p50':>7} {'Bias':>7} {'nah':>4} {'nah=%':>6} {'≤50':>4} {'=%':>6} N0 R0")
    for name, t in table.items():
        f = lambda x: "-" if x is None else (f"{x:.3g}" if isinstance(x, float) else str(x))
        print(f"{name:58} {t['paare']:>6} {f(t['gleich_pct']):>7} {f(t['abs_p50']):>8} {f(t['abs_p95']):>8} {f(t['abs_max']):>8} "
              f"{f(t['rel_p50_pct']):>8} {f(t['rel_p95_pct']):>8} {f(t['dt_ms_p50']):>7} {f(t['bias']):>7} {t['nah_paare']:>4} {f(t['nah_gleich_pct']):>6} {t['paare_dt50']:>4} {f(t['gleich_dt50_pct']):>6} {t['node_null']} {t['rust_null']}")


if __name__ == "__main__":
    main()
