# ohm-engine Aufnahmen neu (Python-EOS main 0974b4cc)
Image eos-main:0974b4cc, Id sha256:003875859d069753fe035bfc11ae33b737a908a5377a9554939cb1cefff9c524 (Label eos.commit=0974b4ccdbd59ef8b507b37d582a0b774d3e4afa), Colima eos-test, --network none --cpus 4 --memory 8g.

Befehle (Skripte in _w/):
  _w/run.sh _w/in _w/rec        # capture2.py im Container: je Fall eigener Prozess, TestClient gegen akkudoktoreos.server.eos.app, pendulum.now auf `now` eingefroren, HOME/EOS_DIR eigen, EOS.config.json = {}
  python3 _w/conv.py _w/in _w/rec .   # unverändert aus der alten Erzeugung (scratchpad/p09o/cap/conv.py) -> Format testdata/ohm-engine
Eingaben _w/in: die Austausch-Folgen der alten Aufnahmen (Quellen scratchpad/p09/s1/cases{,-r}, p09o/cap/cases{,2}); method/path/body/now sind für alle 16 identisch mit den Repo-Dateien (geprüft).

Abweichungen zur alten Erzeugung:
- Python 0974b4cc hat keinen Rust-Kern/keine Brücke (rustbridge.py, EOS_OHMRAKEL_RUST_BIN) mehr; Python rechnet selbst (numba). Die Kern-Eingabe wird daher beim ersten DeviceSearch.solve abgegriffen (problem, objective.settings, search settings, space, start, affected) und mit demselben encode wie die alte Brücke (rustbridge.encode) kodiert; schema=1, threads=null wie bisher.
- Die Antworten (Lösung/Plan) kommen damit vom Python-Kern statt vom Rust-Kern der Brücke.
- Alle Status-Codes sind je Schritt gleich wie in den alten Aufnahmen; r005-a4 und r005-b3 sind byteweise unverändert (kein Kernaufruf, 503).

Ergebnis Test im Klon (pkg/ohm-nachzug-sammel + diese 16 Dateien): 14 von 16 Aufnahmen gleich (Kern-Eingabe inkl. Reserve und full_charge_hold_slots bitgleich), abweichend r005 und r018 nur in der Lösung: Python legt in einzelnen Slots battery1_discharge_limit = 1.0 (Entladen frei: self_consumption_op_mode 1, genetic_discharge_allowed_factor 1), Rust 0.0 (non_export); plan/instructions Länge rust 27 vs python 26 (r005), 20 vs 24 (r018). Python-Lauf wiederholt: Hauptlösung gleich (deterministisch). Test-Log: _w/test.log
