#!/usr/bin/env python3
"""Drive `dvhub-optimize serve` like DVhub: config once, then per run predictions (shifted to now)
+ POST /v1/optimize. After every run, log the serve process RSS (and HWM/footprint).

usage: serve_drive.py URL N OUT.csv (--pid PID | --rss-cmd CMD) [--cache K|none] [--set path=json]... FIXTURE.json...
"""
import ctypes
import datetime as dt
import json
import re
import subprocess
import sys
import time
import urllib.request


def call(base, method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(base + path, data=data, method=method, headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=1800) as r:
        raw = r.read()
        return r.status, (json.loads(raw) if raw else None)


def parse(s):
    return dt.datetime.fromisoformat(s.replace("Z", "+00:00"))


def iso(t):
    return t.astimezone(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


ISO = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d+)?)?(Z|[+-]\d{2}:\d{2})$")


def shift_times(v, delta):
    """Alle ISO-Zeitpunkte (z. B. deadline_datetime/earliest_start_datetime der Geräte) um delta schieben."""
    if isinstance(v, dict):
        return {k: shift_times(x, delta) for k, x in v.items()}
    if isinstance(v, list):
        return [shift_times(x, delta) for x in v]
    if isinstance(v, str) and ISO.match(v):
        return iso(parse(v) + delta)
    return v


def shifted(pred, delta):
    out = dict(pred)
    out["data"] = {iso(parse(k) + delta): v for k, v in pred["data"].items()}
    return out


class RUsageInfoV2(ctypes.Structure):
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [(n, ctypes.c_uint64) for n in (
        "user_time", "system_time", "pkg_idle_wkups", "interrupt_wkups", "pageins", "wired_size", "resident_size",
        "phys_footprint", "proc_start_abstime", "proc_exit_abstime", "child_user_time", "child_system_time",
        "child_pkg_idle_wkups", "child_interrupt_wkups", "child_pageins", "child_elapsed_abstime",
        "diskio_bytesread", "diskio_byteswritten")]


def mem(pid, rss_cmd):
    if rss_cmd:
        txt = subprocess.run(rss_cmd, shell=True, capture_output=True, text=True).stdout
    elif sys.platform == "darwin":
        ri = RUsageInfoV2()
        ctypes.CDLL("/usr/lib/libSystem.B.dylib").proc_pid_rusage(pid, 2, ctypes.byref(ri))
        return ri.resident_size // 1024, ri.phys_footprint // 1024
    else:
        txt = open(f"/proc/{pid}/status").read()
    d = dict(l.split(":", 1) for l in txt.splitlines() if ":" in l)
    return int(d["VmRSS"].split()[0]), int(d["VmHWM"].split()[0])


def main():
    a = sys.argv[1:]
    base, n, out = a[0], int(a[1]), a[2]
    pid, rss_cmd, cache, fx, sets = None, None, "0", [], []
    i = 3
    while i < len(a):
        if a[i] == "--pid":
            pid = int(a[i + 1]); i += 2
        elif a[i] == "--rss-cmd":
            rss_cmd = a[i + 1]; i += 2
        elif a[i] == "--set":
            k, v = a[i + 1].split("=", 1); sets.append((k, json.loads(v))); i += 2
        elif a[i] == "--cache":
            cache = a[i + 1]; i += 2
        else:
            fx.append(json.load(open(a[i]))); i += 1
    with open(out, "w") as fo:
        fo.write("i,fixture,status,rss_kb,hwm_or_footprint_kb,run_s,ts\n")
        r0 = mem(pid, rss_cmd)
        fo.write(f"0,-,0,{r0[0]},{r0[1]},0,{time.time():.0f}\n")
        cur = None
        for k in range(n):
            j = fx[k % len(fx)]
            now = dt.datetime.now(dt.timezone.utc)
            now = now.replace(minute=now.minute - now.minute % 15, second=0, microsecond=0)
            cap = parse(j["_capture"]["capturedAt"])
            cap = cap.replace(minute=cap.minute - cap.minute % 15, second=0, microsecond=0)
            delta = now - cap
            if cur != (id(j), delta):  # DVhub-Abgleich bei Geräte- oder Zeitwechsel, Gerätezeiten mitgeschoben
                for path, v in j["config"].items():
                    call(base, "PUT", f"/v1/config/{path}", shift_times(v, delta))
                if cache != "none":
                    call(base, "PUT", "/v1/config/optimization/genetic/fitness_cache_max_entries", int(cache))
                for path, v in sets:
                    call(base, "PUT", f"/v1/config/{path}", v)
                cur = (id(j), delta)
            for prov, body in j["predictions"].items():
                call(base, "PUT", f"/v1/prediction/import/{prov}", shifted(body, delta))
            t0 = time.time()
            try:
                st, _ = call(base, "POST", "/v1/optimize", shift_times(j["optimize"], delta))
            except urllib.error.HTTPError as e:
                st = e.code
            el = time.time() - t0
            r = mem(pid, rss_cmd)
            fo.write(f"{k + 1},{k % len(fx)},{st},{r[0]},{r[1]},{el:.2f},{time.time():.0f}\n")
            fo.flush()


if __name__ == "__main__":
    main()
