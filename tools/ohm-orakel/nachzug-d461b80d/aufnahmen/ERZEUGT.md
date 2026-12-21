# ohm-engine Aufnahmen neu (Python-EOS main d461b80d, Nachzug #1699, 16.12.2026)
Image eos-main:d461b80d, Id sha256:0c319e6c44c24d1271ba0b3f95f8e20a39c260b1909f3a9236cf39134d6a79f5 (Label eos.commit=d461b80d1173d0b73cea7ac2406ca5f530e52236,
abgeleitet von eos-main:0974b4cc, siehe ../run.sh und ../Dockerfile.orakel), Colima eos-test, --network none --cpus 4 --memory 8g.

Befehle:
  aufnahmen/run.sh <in> <rec>          # capture2.py im Container (ORAKEL_BILD=eos-main:d461b80d ist Vorgabe); Eingaben <in> = die 16 Repo-Aufnahmen
  python3 aufnahmen/conv.py <in> <rec> <ziel>   # -> Format crates/dvhub-optimizer/testdata/ohm-engine
method/path/body/now aller 16 Aufnahmen sind gleich wie vorher (nur die Antworten sind neu).

Geändert gegenüber den 0974b4cc-Aufnahmen (13 von 16; r005-a4, r005-b3, r011 byteweise gleich):
- r005, s016, s030: nur das neue Feld objective.terminal_value.tail_discharge_limit (1.0) in der Kern-Eingabe.
- s027, s037: Ladestufen des E-Autos ohne die Stufen unter min_charge_power_w (batterysettings.py:1388).
- s007-a6, s026-b5: Zeitpunkt der OFF-Anweisung am tatsächlichen Laufende (solution.py appliance_periods).
- r018, r022, s001-a8, s013-a9, s013-b8, s007-b7: Lösung und Anweisungen geändert (E-Auto-Stufen, Laufende, Bewertung im Tail).
