# ohm-engine Aufnahmen neu (Python-EOS v0.4.2, Commit 3f332dda, 19.12.2026)
Image eos-main:3f332dda, Id sha256:c2534da5c48c465f5ec0332d251fc9adc9f3baa25a9f3424609a518ab0557427 (Label eos.commit=3f332ddae474a13312332f719e4a2aeccdc5cc0b,
eos.tag=v0.4.2; abgeleitet von eos-main:d461b80d, siehe ../Dockerfile.orakel), Colima eos-test, --network none --cpus 4 --memory 8g.
Der Tag v0.4.2 ist ein Tag-Objekt (a7c060fa); der Commit ist 3f332dda.

Abweichungen des Bildes vom echten v0.4.2-Bau (der Bau in der VM eos-test hat kein Netz):
- Python-Umgebung ist die von d461b80d: fastapi 0.162.0 und numpydantic 2.0.0 statt 0.168.0 und 2.0.1 (pyproject.toml/uv.lock von v0.4.2).
  Beides berührt den Planer nicht (REST-Rahmen, Array-Typen); die Planerwerte der 16 Aufnahmen laufen sauber.
- Das Paket zeroconf (neu seit v0.4.2, mDNS-Ankündigung in server/mdns.py) fehlt; ../zeroconf-attrappe/ liefert nur die Namen,
  damit der Server-Import gelingt. Der Planer nutzt es nicht, die Ankündigung ist in den Läufen aus.

Befehle:
  aufnahmen/run.sh <in> <rec>          # capture2.py im Container (ORAKEL_BILD=eos-main:3f332dda ist Vorgabe); Eingaben <in> = die 16 Repo-Aufnahmen
  python3 aufnahmen/conv.py <in> <rec> <ziel>   # -> Format crates/dvhub-optimizer/testdata/ohm-engine
method/path/body/now aller 16 Aufnahmen sind gleich wie vorher (nur die Antworten sind neu). conv.py trägt neu die Antwort von
POST /v1/optimize (nur start_solution, start_solution_datetime, interval_seconds, first_slot_fraction, controls_start_at_now).

Geändert gegenüber den d461b80d-Aufnahmen (13 von 16; r005-a4, r005-b3, r011 byteweise gleich, die 503-Fälle):
- Pläne und Werte sind in allen 16 gleich (DVhub-Standardwerte); geändert sind nur neue Felder:
  - Anweisungen (FRBC: Akku und Fahrzeug): pv_charge_limit_w = null (#1692).
  - Kern-Eingabe: problem.inverters[].standby_power_w = 0.0 (#1750), search_settings.battery_pv_limitable = [false, ...] (#1692).
  - Antwort auf /v1/optimize: start_solution_datetime = Rasterbeginn mit Ortszeit-Versatz, z. B. "2026-12-09T17:00:00+01:00" (#1721).
- Nicht portiert, weil bei Standardwerten ohne Wirkung: #1692, #1750, #1751, #1762 (siehe docs/abweichungen/P09.md, A-P09-50).

## PV-Ladegrenze (#1692), 19.12.2026: acht neue Aufnahmen pv-*.json (im Repo: crates/dvhub-optimizer/testdata/ohm-engine-pv/)
Eingaben aus s030 (gleiche Anfragen von DVhub) mit `gen_pv_cases.py` abgeleitet: Sonnentag mit Spitze 9-16 kW über 06:30-15:30 UTC, am Akku
`adapter_supports_pv_charge_limit: true`. Fälle: pv-abregelung (Einspeisegrenze 5 kW), pv-ohne-abregelung (27 kW), pv-einspeisegrenze-1w
(1 W = Nulleinspeisung, so schickt DVhub die Null), pv-akku-fast-voll (SoC 93 %), pv-negative-preise (Vergütung < 0 mittags), pv-nicht-schaltbar,
pv-direktvermarktung, pv-kleiner-akku. Aufnahme mit run.sh im Bild eos-main:3f332dda, dann conv.py (Antwort von /v1/optimize wie oben).
In der Aufnahme tragen die Anweisungen pv_charge_limit_w in Watt (Nennleistung = keine Grenze), die Kern-Eingabe battery_pv_limitable [true].
