#!/usr/bin/env python3
"""Sperrklinke für bekannte rote Tests (Nachzug Node → Rust, BAUPLAN §3.0).

Liest das Protokoll von `cargo test --workspace --no-fail-fast -- -q` (ohne cargo -q, damit die
„Running …“-Zeilen da sind) und den Exit-Status. Grün, wenn
  * jeder rote Test in scripts/nachzug-rot.txt steht (Schlüssel `<testprogramm>::<testname>`),
  * jeder Eintrag dort wirklich rot ist (die Liste darf nur kürzer werden: wer grün macht, streicht seine Zeile),
  * jedes gescheiterte Testprogramm mindestens einen erkannten roten Test hat (sonst Absturz/Bauabbruch).

  scripts/test-sperrklinke.py <protokoll> <exit-status>
"""
import os
import re
import sys

log_path, rc = sys.argv[1], int(sys.argv[2])
root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
liste = os.path.join(root, "scripts", "nachzug-rot.txt")
known = {}
for line in open(liste, encoding="utf-8"):
    s = line.split("#", 1)[0].strip()
    if s:
        k, _, pkg = s.partition(" ")
        known[k] = pkg.strip()

running = re.compile(r"^\s+Running (?:unittests )?\S+ \((?:[^)]*/)?deps/([A-Za-z0-9_]+)-[0-9a-f]+\)")
fail_hdr = re.compile(r"^---- (\S+) stdout ----$")
rerun = re.compile(r"error: test failed, to rerun pass `([^`]*)`")
prog = None
failed, progs_failed, progs_with_fail = set(), [], set()
for line in open(log_path, encoding="utf-8", errors="replace"):
    m = running.match(line)
    if m:
        prog = m.group(1)
        continue
    m = fail_hdr.match(line.rstrip("\n"))
    if m and prog:
        failed.add(f"{prog}::{m.group(1)}")
        progs_with_fail.add(prog)
        continue
    m = rerun.search(line)
    if m:
        progs_failed.append(m.group(1))

neu = sorted(failed - known.keys())
gruen = sorted(known.keys() - failed)
problems = []
if neu:
    problems.append("neu rot (nicht in nachzug-rot.txt):\n  " + "\n  ".join(neu))
if gruen:
    problems.append("grün geworden – Zeile in scripts/nachzug-rot.txt streichen:\n  " + "\n  ".join(gruen))
if rc != 0 and not failed:
    problems.append("cargo test gescheitert ohne erkannten roten Test (Bauabbruch/Absturz)")
if len(progs_failed) > len(progs_with_fail):
    problems.append(f"{len(progs_failed)} Testprogramme gescheitert, nur in {len(progs_with_fail)} rote Tests erkannt (Absturz?)")
by_pkg = {}
for k in failed & known.keys():
    by_pkg.setdefault(known[k], []).append(k)
print(f"bekannt rot (Nachzug): {len(failed & known.keys())} – " + ", ".join(f"{p} {len(v)}" for p, v in sorted(by_pkg.items())))
if problems:
    print("✗ " + "\n✗ ".join(problems))
    sys.exit(1)
print("ok")
