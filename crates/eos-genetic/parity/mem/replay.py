#!/usr/bin/env python3
"""Replay captured yearbridge jobs (one JSON per line) into ONE bridge process and log the
bridge's current RSS (and peak, where available) after every plan.

usage: replay.py JOBS.jsonl OUT.csv N [--cache K] -- BRIDGE [ARGS...]
  N        number of plans (cycles through the job file)
  --cache  override run.genetic.fitness_cache_max_entries (e.g. 0 like DVhub)
"""
import json
import os
import subprocess
import sys
import time


import ctypes


class RUsageInfoV2(ctypes.Structure):
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [(n, ctypes.c_uint64) for n in (
        "user_time", "system_time", "pkg_idle_wkups", "interrupt_wkups", "pageins", "wired_size", "resident_size",
        "phys_footprint", "proc_start_abstime", "proc_exit_abstime", "child_user_time", "child_system_time",
        "child_pkg_idle_wkups", "child_interrupt_wkups", "child_pageins", "child_elapsed_abstime",
        "diskio_bytesread", "diskio_byteswritten")]


_libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib") if sys.platform == "darwin" else None


def mac_mem(pid: int) -> tuple[int, int]:
    """(resident_size, phys_footprint) in KiB via proc_pid_rusage(RUSAGE_INFO_V2)."""
    ri = RUsageInfoV2()
    if _libc.proc_pid_rusage(pid, 2, ctypes.byref(ri)) != 0:
        return -1, -1
    return ri.resident_size // 1024, ri.phys_footprint // 1024


def rss_kb(pid: int) -> tuple[int, int]:
    if _libc is not None:
        return mac_mem(pid)
    try:
        with open(f"/proc/{pid}/status") as f:
            d = dict(line.split(":", 1) for line in f if ":" in line)
        return int(d["VmRSS"].split()[0]), int(d["VmHWM"].split()[0])
    except FileNotFoundError:
        out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True).stdout
        return int(out.strip() or 0), -1


def main() -> None:
    argv = sys.argv[1:]
    sep = argv.index("--")
    opts, cmd = argv[:sep], argv[sep + 1:]
    jobs_p, out_p, n = opts[0], opts[1], int(opts[2])
    cache = None
    if "--cache" in opts:
        cache = int(opts[opts.index("--cache") + 1])
    # Jede Zeile mit \n abschließen: die Bridge liest zeilenweise (sonst Verklemmung bei fehlendem
    # Zeilenende in der letzten Zeile).
    jobs = [l.rstrip("\r\n") + "\n" for l in open(jobs_p) if l.strip()]
    if cache is not None:
        fixed = []
        for l in jobs:
            j = json.loads(l)
            j["run"]["genetic"]["fitness_cache_max_entries"] = cache
            fixed.append(json.dumps(j) + "\n")
        jobs = fixed
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
    time.sleep(0.05)
    r0, _ = rss_kb(p.pid)
    with open(out_p, "w") as fo:
        fo.write("i,job,rss_kb,hwm_or_footprint_kb,el,evals,extra\n")
        fo.write(f"0,-1,{r0},-1,0,0,\n")
        t0 = time.time()
        for i in range(n):
            k = i % len(jobs)
            p.stdin.write(jobs[k])
            p.stdin.flush()
            line = p.stdout.readline()
            if not line:
                raise SystemExit(f"bridge died rc={p.poll()}")
            r = json.loads(line)
            if not r.get("ok"):
                raise SystemExit(f"bridge error: {r.get('error')}")
            rss, hwm = rss_kb(p.pid)
            extra = json.dumps(r.get("mem", "")).replace(",", ";")
            fo.write(f"{i + 1},{k},{rss},{hwm},{r['el']:.3f},{r['evaluations']},{extra}\n")
            fo.flush()
        p.stdin.close()
        p.wait()
    print(f"done {n} plans in {time.time() - t0:.0f}s -> {out_p}", file=sys.stderr)


if __name__ == "__main__":
    main()
