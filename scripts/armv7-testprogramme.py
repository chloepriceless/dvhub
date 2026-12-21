#!/usr/bin/env python3
"""Liest `cargo --message-format=json` von stdin und gibt die Pfade der echten Testprogramme aus (profile.test).
In target/<triple>/debug/deps liegt daneben das normale Binary `dvhub-<hash>` (Bauvoraussetzung der Integrationstests);
das druckt nur die Hilfe und darf nicht als Testprogramm laufen."""
import json
import sys

for zeile in sys.stdin:
    try:
        m = json.loads(zeile)
    except ValueError:
        continue
    if m.get("reason") == "compiler-artifact" and m.get("executable") and m["profile"]["test"]:
        print(m["executable"])
