#!/usr/bin/env python3
"""Voller Schatten-Dienst auswerten: Rust-`/api/status` gegen Node-`/api/status` plus Schreibabsichten.

  python3 -I compare_status.py OUTDIR [START_MS [END_MS]] [--json]

Eingaben in OUTDIR (alle NDJSON, je mit rotierter Vorgängerdatei `.1`):
  node.ndjson          Node-/api/status alle 10 s (statuslog.sh, Port 8080)
  rust-status.ndjson   Rust-/api/status im selben Takt (statuslog.sh, Port 18180)
  rust-events.ndjson   Entscheidungen des Tors im Modus `Shadow` (crates/dvhub/src/schatten.rs): Zeilen mit point, value.eng,
                       outcome (shadow_suppressed, skipped_unchanged, blocked_*), wiederholt (unterdrückte Wiederholungen)
Optional: proxy-stats.json, watchdog.log, rust.log, nft.txt (Zähler der Tabellen, von report.sh gesammelt).

Die Zuordnung beider Seiten geschieht über die vollen 10-s-Zeitpunkte (|Δt| <= 3 s). Beide Seiten lesen die GX in eigenem Takt
(Rust alle 2 s, Node alle 2 s, versetzt): schnell schwankende Leistungen weichen deshalb auch bei gleicher Logik ab; die
Tabelle zeigt gleich-Anteil, Quantile und Bias. Zustand, Register und Entscheidungen sollten dagegen übereinstimmen.
"""
import bisect
import json
import os
import re
import statistics as st
import sys

PAAR_MAXDT = 3000          # ms zwischen Node- und Rust-Probe
ABSICHT_GUELTIG_MS = 330_000   # eine Absicht gilt bis zur nächsten Zeile bzw. so lange (Herzschlag des Verdichters: 5 min)
TREFFER_FENSTER_MS = 30_000    # Node-Änderung und Rust-Absicht zählen als zusammengehörig, wenn sie so nah beieinander liegen
MESS = {"soc", "batteryPowerW", "pvPowerW", "acPvL1W", "acPvL2W", "acPvL3W", "acPv2L1W", "acPv2L2W", "acPv2L3W", "selfConsumptionW",
        "pvAcW", "pvTotalW", "gridImportW", "gridExportW", "batteryChargeW", "batteryDischargeW", "solarDirectUseW", "solarToBatteryW",
        "solarToGridW", "gridDirectUseW", "gridToBatteryW", "batteryDirectUseW", "batteryToGridW", "secondBatteryChargeW",
        "secondBatteryDischargeW"}
ZEIT = re.compile(r"(At|Ms|Ts|Time|Since|updated|now|Updated)$|^(now|t_ms)$")


def load_chain(d, name):
    out = []
    for p in (f"{d}/{name}.1", f"{d}/{name}"):
        if not os.path.exists(p):
            continue
        with open(p, errors="replace") as f:
            for line in f:
                line = line.strip()
                if line:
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


def flatten(prefix, v, out):
    if isinstance(v, dict):
        for k, x in v.items():
            flatten(f"{prefix}.{k}" if prefix else k, x, out)
    elif isinstance(v, list):
        out[prefix] = json.dumps(sorted(v, key=str) if all(not isinstance(x, (dict, list)) for x in v) else v, sort_keys=True)
    else:
        out[prefix] = v


def is_num(x):
    return isinstance(x, (int, float)) and not isinstance(x, bool)


class Tabelle:
    """Sammelt Paare je Feld; Zahlen mit Abweichungsstatistik, sonst nur gleich/ungleich."""

    def __init__(self):
        self.f = {}

    def add(self, name, nv, rv, t_ms):
        r = self.f.setdefault(name, {"paare": 0, "gleich": 0, "beide_null": 0, "nur_node": 0, "nur_rust": 0, "abs": [], "signed": [],
                                     "zahl": True, "beispiele": []})
        if nv is None and rv is None:
            r["beide_null"] += 1
            return
        if nv is None:
            r["nur_rust"] += 1
            return
        if rv is None:
            r["nur_node"] += 1
            return
        r["paare"] += 1
        if is_num(nv) and is_num(rv):
            a = abs(rv - nv)
            r["abs"].append(a)
            r["signed"].append(rv - nv)
            gleich = a == 0
        else:
            r["zahl"] = False
            gleich = nv == rv
        r["gleich"] += gleich
        if not gleich and len(r["beispiele"]) < 3:
            r["beispiele"].append({"t_ms": t_ms, "node": nv, "rust": rv})

    def result(self):
        out = {}
        for name, r in self.f.items():
            row = {"paare": r["paare"], "gleich_pct": round(100 * r["gleich"] / r["paare"], 1) if r["paare"] else None,
                   "nur_node": r["nur_node"], "nur_rust": r["nur_rust"], "beide_null": r["beide_null"]}
            if r["zahl"] and r["abs"]:
                row.update(abs_p50=pctl(r["abs"], .5), abs_p95=pctl(r["abs"], .95), abs_max=max(r["abs"]),
                           bias=round(st.mean(r["signed"]), 2))
            if r["beispiele"]:
                row["beispiele"] = r["beispiele"]
            out[name] = row
        return out


def nearest(ts, i, t):
    k = bisect.bisect_left(ts, t)
    best = None
    for j in (k - 1, k):
        if 0 <= j < len(ts) and (best is None or abs(ts[j] - t) < abs(ts[best] - t)):
            best = j
    return (i[best], ts[best] - t) if best is not None else (None, None)


def eng(v):
    """Wert einer Absicht: value.eng (Tor-Ereignis) oder der Wert selbst."""
    if isinstance(v, dict):
        return v.get("eng")
    return v


def absichten(events, node_ok, res, start_ms, end_ms):
    """Schreibabsichten des Tors (Modus Shadow) gegen den Zustand, den Node an der GX hinterlassen hat."""
    ev = [e for e in events if e.get("point") and (start_ms is None or e.get("geschriebenMs", e.get("ts_ms", 0)) >= start_ms)
          and (end_ms is None or e.get("geschriebenMs", e.get("ts_ms", 0)) <= end_ms)]
    outcomes = {}
    by_point = {}
    for e in ev:
        o = e.get("outcome", "?")
        outcomes[o] = outcomes.get(o, 0) + 1 + int(e.get("wiederholt") or 0)
        dev = (e.get("target") or {}).get("device", "?")
        by_point.setdefault((dev, e["point"]), []).append(e)
    res["absichten_ergebnisse"] = outcomes
    res["absichten_zeilen"] = len(ev)
    node_ts = [n["t_ms"] for n in node_ok]
    tab = {}
    for (dev, point), lst in sorted(by_point.items()):
        lst.sort(key=lambda e: e.get("geschriebenMs", e.get("ts_ms", 0)))
        times = [e.get("geschriebenMs", e.get("ts_ms", 0)) for e in lst]
        vals = [eng(e.get("value")) for e in lst]
        row = {"zeilen": len(lst), "ergebnisse": {}, "werte": sorted({json.dumps(v) for v in vals})[:8]}
        for e in lst:
            o = e.get("outcome", "?")
            row["ergebnisse"][o] = row["ergebnisse"].get(o, 0) + 1 + int(e.get("wiederholt") or 0)
        # Zustand, den Node an der GX sieht (gleicher Punktname im victron-Block)
        ref = [(n["t_ms"], (n.get("victron") or {}).get(point)) for n in node_ok]
        have_ref = any(v is not None for _, v in ref)
        row["node_referenz"] = have_ref
        gleich = ungleich = 0
        bsp = []
        if have_ref:
            for t, nv in ref:
                if nv is None:
                    continue
                k = bisect.bisect_right(times, t) - 1
                if k < 0 or t - times[k] > ABSICHT_GUELTIG_MS:
                    continue  # keine gültige Absicht zu dieser Zeit
                iv = vals[k]
                if iv is None:
                    continue
                if iv == nv or (is_num(iv) and is_num(nv) and abs(iv - nv) == 0):
                    gleich += 1
                else:
                    ungleich += 1
                    if len(bsp) < 5:
                        bsp.append({"t_ms": t, "rust_absicht": iv, "node_gx": nv, "ergebnis": lst[k].get("outcome"),
                                    "regel": (lst[k].get("cause") or {}).get("source")})
            row["absicht_gleich_node"] = gleich
            row["absicht_ungleich_node"] = ungleich
            row["abweichungen"] = bsp
            # Node-Änderungen: hat Rust den neuen Wert zu dieser Zeit auch gewollt?
            changes = []
            prev = None
            for t, nv in ref:
                if nv is None:
                    continue
                if prev is not None and nv != prev:
                    changes.append((t, nv))
                prev = nv
            hit = 0
            miss = []
            for t, nv in changes:
                ok = any(abs(tt - t) <= TREFFER_FENSTER_MS * 2 and (vv == nv) for tt, vv in zip(times, vals))
                hit += ok
                if not ok and len(miss) < 5:
                    miss.append({"t_ms": t, "node_neu": nv})
            row["node_aenderungen"] = len(changes)
            row["node_aenderung_von_rust_gewollt"] = hit
            row["node_aenderung_ohne_rust"] = miss
        tab[f"{dev}/{point}"] = row
    res["absichten"] = tab


def load_text(p):
    try:
        with open(p, errors="replace") as f:
            return f.read()
    except OSError:
        return None


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    as_json = "--json" in argv
    args = [a for a in argv if not a.startswith("--")]
    d = args[0]
    start_ms = int(args[1]) if len(args) > 1 else None
    end_ms = int(args[2]) if len(args) > 2 else None
    node_all = [n for n in load_chain(d, "node.ndjson")]
    rust_all = load_chain(d, "rust-status.ndjson")
    events = load_chain(d, "rust-events.ndjson")

    def inwin(x):
        return (start_ms is None or x["t_ms"] >= start_ms) and (end_ms is None or x["t_ms"] <= end_ms)

    node_all = [n for n in node_all if inwin(n)]
    rust_all = [r for r in rust_all if inwin(r)]
    node_ok = [n for n in node_all if n.get("http") == "200"]
    rust_ok = [r for r in rust_all if r.get("http") == "200"]
    res = {"zeitraum_ms": [min((n["t_ms"] for n in node_all), default=None), max((n["t_ms"] for n in node_all), default=None)],
           "node_proben": len(node_all), "node_ok": len(node_ok), "rust_proben": len(rust_all), "rust_ok": len(rust_ok),
           "node_http_s_p95": pctl([n.get("http_s", 0) for n in node_ok], .95), "rust_http_s_p95": pctl([r.get("http_s", 0) for r in rust_ok], .95)}
    rts = [r["t_ms"] for r in rust_ok]
    ri = list(range(len(rust_ok)))
    mess, zustand, dv, steuer = Tabelle(), Tabelle(), Tabelle(), Tabelle()
    paare = 0
    for n in node_ok:
        r, dt = nearest(rts, ri, n["t_ms"])
        if r is None or abs(dt) > PAAR_MAXDT:
            continue
        r = rust_ok[r]
        paare += 1
        t = n["t_ms"]
        nm, rm = n.get("meter") or {}, r.get("meter") or {}
        if nm.get("ok") is True and rm.get("ok") is True:
            for k in ("grid_l1_w", "grid_l2_w", "grid_l3_w", "grid_total_w"):
                mess.add(f"Zähler {k}", nm.get(k), rm.get(k), t)
            for j in range(3):
                mess.add(f"Zähler raw[{j}]", (nm.get("raw") or [None] * 3)[j] if len(nm.get("raw") or []) > j else None,
                         (rm.get("raw") or [None] * 3)[j] if len(rm.get("raw") or []) > j else None, t)
        nv, rv = n.get("victron") or {}, r.get("victron") or {}
        n_clean = not n.get("victron_errors") and not n.get("victronReadError")
        r_clean = not r.get("victron_errors") and not r.get("victronReadError")
        for k in sorted(set(nv) | set(rv)):
            if ZEIT.search(k) or k in ("ok", "errors"):
                continue
            if k in MESS:
                if n_clean and r_clean:
                    mess.add(f"Victron {k}", nv.get(k), rv.get(k), t)
            else:
                zustand.add(f"Victron {k}", nv.get(k), rv.get(k), t)
        gvn, gvr = n.get("gridVoltage") or {}, r.get("gridVoltage") or {}
        for k in ("l1", "l2", "l3", "frequencyHz"):
            if gvn.get("ok") is not False and gvr.get("ok") is not False:
                mess.add(f"Netzspannung {k}", gvn.get(k), gvr.get(k), t)
        zustand.add("Netzanschluss phaseLimitA", n.get("phaseLimitA"), r.get("phaseLimitA"), t)
        zustand.add("Netzanschluss limitSource", n.get("limitSource"), r.get("limitSource"), t)
        dvn, dvr = n.get("dvRegs") or {}, r.get("dvRegs") or {}
        for k in sorted(set(dvn) | set(dvr)):
            dv.add(f"DV-Register [{k}]", dvn.get(k), dvr.get(k), t)
        dv.add("DV-Steuerwert", n.get("dvControlValue"), r.get("dvControlValue"), t)
        fn, fr = {}, {}
        flatten("", n.get("steuer") or {}, fn)
        flatten("", r.get("steuer") or {}, fr)
        for k in sorted(set(fn) | set(fr)):
            if ZEIT.search(k.split(".")[-1]):
                continue
            steuer.add(k, fn.get(k), fr.get(k), t)
    res["paare"] = paare
    res["messwerte"] = mess.result()
    res["anlagenzustand"] = zustand.result()
    res["dv_register"] = dv.result()
    res["steuerzustand"] = steuer.result()
    absichten(events, node_ok, res, start_ms, end_ms)
    # Sicherheitszähler
    sec = {}
    ps = load_text(f"{d}/proxy-stats.json")
    if ps:
        try:
            p = json.loads(ps)
            sec["proxy"] = {k: p.get(k) for k in ("connections", "allowed", "rejected", "rejected_total", "upstream_errors")}
        except json.JSONDecodeError:
            sec["proxy"] = "unlesbar"
    nft = load_text(f"{d}/nft.txt")
    if nft:
        sec["nft_drop_zaehler"] = [m for m in re.findall(r'counter packets (\d+) bytes (\d+) drop[^\n]*"([^"]*)"', nft)]
    rl = (load_text(f"{d}/rust.log") or "") + (load_text(f"{d}/rust.log.1") or "")
    if rl:
        sec["rust_log_zeilen"] = len(rl.splitlines())
        sec["rust_log_read_only_blockiert"] = rl.count("[READ-ONLY]")
        msgs = {}
        for line in rl.splitlines():
            m = re.sub(r"^\S+\s+(WARN|ERROR)\s+", r"\1 ", line)[:140]
            m = re.sub(r"\d+", "N", m)
            msgs[m] = msgs.get(m, 0) + 1
        sec["rust_log_haeufigste"] = sorted(msgs.items(), key=lambda kv: -kv[1])[:8]
    wd = load_text(f"{d}/watchdog.log")
    if wd:
        sec["waechter_stopp"] = [l for l in wd.splitlines() if "STOPP" in l][-3:]
    res["sicherheit"] = sec
    if as_json:
        print(json.dumps(res, ensure_ascii=False, indent=1, default=str))
        return 0
    print(bericht(res))
    return 0


def tabelle_text(title, t, nur_abweichend=False):
    lines = [f"\n== {title} =="]
    if not t:
        return "\n".join(lines + ["  (keine Paare)"])
    lines.append(f"  {'Feld':58} {'Paare':>6} {'gleich%':>8} {'abs p50':>8} {'abs p95':>8} {'abs max':>8} {'Bias':>7} {'nurN':>5} {'nurR':>5}")
    for k, v in t.items():
        if nur_abweichend and v["gleich_pct"] == 100.0 and not v["nur_node"] and not v["nur_rust"]:
            continue
        f = lambda x: "-" if x is None else (f"{x:.3g}" if isinstance(x, float) else str(x))  # noqa: E731
        lines.append(f"  {k[:58]:58} {v['paare']:>6} {f(v['gleich_pct']):>8} {f(v.get('abs_p50')):>8} {f(v.get('abs_p95')):>8} "
                     f"{f(v.get('abs_max')):>8} {f(v.get('bias')):>7} {v['nur_node']:>5} {v['nur_rust']:>5}")
        for b in v.get("beispiele", [])[:2]:
            lines.append(f"      z. B. t={b['t_ms']}: Node {b['node']!r} / Rust {b['rust']!r}")
    n_ok = sum(1 for v in t.values() if v["gleich_pct"] == 100.0 and not v["nur_node"] and not v["nur_rust"])
    if nur_abweichend:
        lines.append(f"  ({n_ok} von {len(t)} Feldern in allen Paaren gleich und hier nicht aufgeführt)")
    return "\n".join(lines)


def bericht(res):
    from datetime import datetime, timezone
    z0, z1 = res["zeitraum_ms"]
    iso = lambda ms: datetime.fromtimestamp(ms / 1000, timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC") if ms else "-"  # noqa: E731
    out = [f"Schatten-Tagesbericht  {iso(z0)} bis {iso(z1)}",
           f"Proben: Node {res['node_ok']}/{res['node_proben']} gültig, Rust {res['rust_ok']}/{res['rust_proben']} gültig, {res['paare']} Paare "
           f"(|Δt| <= {PAAR_MAXDT} ms); Antwortzeit p95: Node {res['node_http_s_p95']} s, Rust {res['rust_http_s_p95']} s"]
    out.append(tabelle_text("Messwerte (Zeitversatz der Lesungen erklärt kleine Abweichungen)", res["messwerte"]))
    out.append(tabelle_text("Anlagenzustand (Register/Einstellungen an der GX; sollten gleich sein)", res["anlagenzustand"], True))
    out.append(tabelle_text("DV-Register", res["dv_register"], True))
    out.append(tabelle_text("Zustand der Steuerung (ctrl, Zeitplan, Not-Halt, §14a, Peak Shaving, Preise)", res["steuerzustand"], True))
    out.append("\n== Schreibabsichten, die Rust unterdrückt (Tor im Modus Shadow) ==")
    out.append(f"  Ergebnisse (inkl. verdichteter Wiederholungen): {res['absichten_ergebnisse']}  [{res['absichten_zeilen']} Zeilen]")
    if not res["absichten"]:
        out.append("  keine Absichten protokolliert")
    for k, v in res["absichten"].items():
        out.append(f"  {k}: {v['zeilen']} Zeilen, Ergebnisse {v['ergebnisse']}, Werte {v['werte']}")
        if v.get("node_referenz"):
            out.append(f"      gegen Node/GX: Absicht gleich {v.get('absicht_gleich_node')}, ungleich {v.get('absicht_ungleich_node')}; "
                       f"Node-Änderungen {v.get('node_aenderungen')}, davon von Rust ebenso gewollt {v.get('node_aenderung_von_rust_gewollt')}")
            for b in v.get("abweichungen", [])[:3]:
                out.append(f"      Abweichung t={b['t_ms']}: Rust will {b['rust_absicht']!r}, Node/GX hat {b['node_gx']!r} ({b['ergebnis']}, {b['regel']})")
            for b in v.get("node_aenderung_ohne_rust", [])[:3]:
                out.append(f"      Node setzte t={b['t_ms']} auf {b['node_neu']!r}, Rust hatte das nicht als Absicht")
        else:
            out.append("      kein Node-Referenzfeld im /api/status (nur die Absicht selbst ist sichtbar)")
    out.append("\n== Sicherheit ==")
    for k, v in res["sicherheit"].items():
        out.append(f"  {k}: {v}")
    return "\n".join(out)


if __name__ == "__main__":
    sys.exit(main())
