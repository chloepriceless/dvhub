#!/usr/bin/env python3
"""Erzeugt packaging/THIRD-PARTY-1.1.md: Hinweise Dritter für das, was in DVhub 1.1 (Rust) zusätzlich zum Node-Stand steckt.
Läuft im Bau-Container (nur dort liegen die Quellpakete im Cargo-Cache), ohne Netz, nur Laufzeit-Abhängigkeiten von `dvhub`:
  scripts/in-builder.sh python3 -I scripts/third-party-1.1.py > packaging/THIRD-PARTY-1.1.md
Rechteinhaber: `authors` des Pakets, sonst die Copyright-Zeilen seiner Lizenzdateien (nichts erfunden: fehlt beides, steht das da).
Lizenztexte, die THIRD-PARTY-LICENSES.md des Node-Stands nicht hat (dort: MIT, ISC, BSD-3, 0BSD, Apache-2.0, BSD-2), kommen
wörtlich aus den Lizenzdateien der Quellpakete. pvlib-Text: pvlib-0.16.1.dist-info/licenses/LICENSE (Kopie: packaging/licenses/pvlib-0.16.1-LICENSE).
"""
import json, os, re, subprocess, sys
PVLIB_LICENSE = os.environ.get("PVLIB_LICENSE", "/w/packaging/licenses/pvlib-0.16.1-LICENSE")
m = json.loads(subprocess.run(["cargo", "metadata", "--locked", "--offline", "--format-version", "1", "--filter-platform",
                               "aarch64-unknown-linux-musl"], check=True, capture_output=True, text=True).stdout)
pk = {p["id"]: p for p in m["packages"]}
nodes = {n["id"]: n for n in m["resolve"]["nodes"]}
root = next(p["id"] for p in m["packages"] if p["name"] == "dvhub" and p["source"] is None)
seen, todo = set(), [root]
while todo:
    i = todo.pop()
    if i in seen: continue
    seen.add(i)
    for d in nodes[i]["deps"]:
        if any(k.get("kind") is None for k in d["dep_kinds"]): todo.append(d["pkg"])
ext = sorted((pk[i] for i in seen if pk[i]["source"] is not None), key=lambda p: (p["name"], p["version"]))
LIC = re.compile(r"^(LICEN[CS]E|COPYING|UNLICENSE|NOTICE)", re.I)
def files(p):
    d = os.path.dirname(p["manifest_path"])
    return [os.path.join(d, f) for f in sorted(os.listdir(d)) if LIC.match(f) and os.path.isfile(os.path.join(d, f))]
def rd(f): return open(f, encoding="utf-8", errors="replace").read()
def holders(p):
    if p["authors"]: return "; ".join(x.split("<")[0].strip() for x in p["authors"])
    out = []
    for f in files(p):
        for l in rd(f).splitlines():
            l = l.strip()
            if re.match(r"^(Copyright|\(c\)|©)", l, re.I) and not re.search(r"yyyy|\[year\]|<year>|\{year\}|\[name of copyright|\[fullname\]|\{name of copyright", l, re.I):
                l = re.sub(r"\s+", " ", l)
                if l not in out: out.append(l)
    return " / ".join(out[:3]) if out else "(Quellpaket nennt keinen Rechteinhaber)"
rows = [(p, holders(p)) for p in ext]
pv = open(PVLIB_LICENSE, encoding="utf-8").read().strip()
print("""# Hinweise Dritter — Ergänzung für DVhub 1.1 (Rust)

Diese Datei ergänzt `THIRD-PARTY-LICENSES.md` (npm, Python, Frontend, Go-Module, Systemsoftware; Lizenztexte MIT, ISC,
BSD-3-Clause, 0BSD, Apache-2.0 und BSD-2-Clause in Abschnitt 5). Sie liegt im Image unter `/opt/dvhub/` und im
Release-Paket im Hauptordner daneben. Erzeugt mit `scripts/third-party-1.1.py`.

## 1. pvlib-Tabellen (BSD-3-Clause)

Die Koeffiziententabellen des Sonnenstandsalgorithmus in `crates/dvhub-forecast/src/spa_tables.rs` sind unverändert aus
**pvlib python 0.16.1** (`pvlib/spa.py`) übernommen. Dessen Dateikopf nennt „Created by Tony Lorenzo (@alorenzo175),
Univ. of Arizona, 2015“ und verweist auf den NREL-SPA-Algorithmus (I. Reda, A. Andreas, „Solar position algorithm for
solar radiation applications“, NREL/TP-560-34302, 2003; Corrigendum 2008) nur als Literaturquelle; einen eigenen
NREL-Lizenztext enthalten die pvlib-Quellen nicht. Lizenz von pvlib (wörtlich aus `pvlib-0.16.1.dist-info/licenses/LICENSE`):

```text""")
print(pv)
print("""```

## 2. Rust-Abhängigkeiten im Programm `dvhub` (Laufzeit, aus Cargo.lock)

Jede Zeile: Paket, Version, Lizenz (SPDX), Rechteinhaber (`authors` des Pakets, sonst Copyright-Zeilen seiner
Lizenzdatei). Die Texte stehen in `THIRD-PARTY-LICENSES.md` Abschnitt 5 und, soweit dort nicht vorhanden, in Abschnitt 3 dieser Datei.

| Paket | Version | Lizenz | Rechteinhaber |
|---|---|---|---|""")
for p, h in rows:
    print("| `%s` | %s | %s | %s |" % (p["name"], p["version"], (p["license"] or "siehe Quellpaket").replace("|", "/"), h.replace("|", "/")))
print("\n%d Pakete." % len(rows))
KEYS = [("Unicode-3.0", "UNICODE LICENSE V3"), ("CDLA-Permissive-2.0", "Community Data License Agreement"),
        ("Unlicense", "free and unencumbered software"), ("Zlib", "provided 'as-is'"), ("CC0-1.0", "CC0 1.0 Universal"),
        ("BSL-1.0", "Boost Software License"), ("LLVM-exception", "LLVM Exceptions")]
print("\n## 3. Weitere Lizenztexte (wörtlich aus den Quellpaketen)\n")
n = 0
for sid, key in KEYS:
    users = [p for p, _ in rows if sid in (p["license"] or "")]
    if not users: continue
    src = None
    for p in users:
        for f in files(p):
            t = rd(f)
            if key.lower() in t.lower(): src = (p, f, t); break
        if src: break
    n += 1
    if not src:
        print("### 3.%d %s\n\n(Text in den Quellpaketen nicht gefunden — Pakete: %s)\n" % (n, sid, ", ".join(p["name"] for p in users)))
        continue
    p, f, t = src
    print("### 3.%d %s\n\nGenutzt von %d Paket(en), Text aus `%s` %s (`%s`):\n\n```text\n%s\n```\n" % (n, sid, len(users), p["name"], p["version"], os.path.basename(f), t.strip()))

# Mitgelieferte Fremdquellen stehen nicht in Cargo.lock (Quelle None) und fehlten deshalb bis 1.1.0 in dieser Liste.
HIGHS = "crates/dvhub-highs/vendor/HiGHS"
print("""## 4. HiGHS (MIT) mit seinen Bausteinen

Der Rechenkern für den Wärmeplan ist **HiGHS 1.12.0** (scipy-Fork 4f96ee8, Quellen in `%s`), fest ins Programm
`dvhub` eingebaut. Er bringt eigene Bausteine mit. Lizenztexte wörtlich aus den Quellen:
""" % HIGHS)
for n, (title, f) in enumerate([("HiGHS", "LICENSE.txt"), ("pdqsort", "extern/pdqsort/license.txt"),
                                ("filereaderlp", "extern/filereaderlp/LICENSE")], 1):
    print("### 4.%d %s\n\n```text\n%s\n```\n" % (n, title, rd(os.path.join(HIGHS, f)).strip()))
print("""## 5. NumPy (BSD-3-Clause)

`crates/eos-genetic/src/numpy.rs` bildet Rechenwege von **NumPy** (Summe, Interpolation, Quantil) bitgleich nach. NumPy
selbst ist im Programm nicht enthalten. Lizenz (wörtlich aus `numpy-2.4.6.dist-info/licenses/LICENSE.txt`):

```text""")
print(rd("packaging/licenses/numpy-2.4.6-LICENSE").strip())
print("```")
