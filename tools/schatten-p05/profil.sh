#!/bin/sh
# Schatten P05 Runde 6 je Herstellerprofil (Modbus): Node 84694cce (Host, sandbox-exec, nur Loopback) und Rust
# `dvhub serve` (Bau-Container) lesen je eine eigene Instanz von sim_alle.py (gleiche Formel, jede Unit/Adresse).
# Profil-Port auf die Attrappe umgebogen, Unit aus dem Profil. Nach der Startphase /api/status (meter, victron,
# energyBalance) und /api/victron/devices vergleichen (vergleich.py), Schreibzugriffe beider Seiten zählen.
# Ports: Node 30520–30523, Rust 30530–30532 (im Container). Telemetrie aus (keine DB), nichts nach außen.
#   NODE_DIR=~/.worktrees/node-84694cce-05/dvhub tools/schatten-p05/profil.sh <profil> [mild|wild]
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
NODE_DIR=${NODE_DIR:?NODE_DIR fehlt}
PROFILE=${1:?Profil fehlt}
VARIANT=${2:-mild}
NODE_BIN=${NODE_BIN:-/opt/homebrew/opt/node@22/bin/node}
SETTLE=${SETTLE:-20}
RUN="$ROOT/.cache/p05-profil/$PROFILE-$VARIANT"
REL=".cache/p05-profil/$PROFILE-$VARIANT"
if /usr/sbin/lsof -nP -iTCP:30520-30539 -sTCP:LISTEN >/dev/null 2>&1; then echo "Ports 30520–30539 belegt – Abbruch" >&2; exit 2; fi
rm -rf "$RUN"; mkdir -p "$RUN/node/etc/hersteller" "$RUN/node/data" "$RUN/rust/etc/hersteller" "$RUN/rust/data"
printf '(version 1)\n(allow default)\n(deny network-outbound)\n(allow network-outbound (remote ip "localhost:*"))\n(allow network-outbound (remote unix-socket))\n' > "$RUN/nur-lokal.sb"
python3 - "$NODE_DIR" "$RUN" "$PROFILE" <<'PY'
import json, os, sys
node_dir, run, profile = sys.argv[1], sys.argv[2], sys.argv[3]
for side, sim_port, http, mb in (("node", 30520, 30521, 30522), ("rust", 30530, 30531, 30532)):
  cfg = {
    "manufacturer": profile, "setupCompleted": True, "httpPort": http, "modbusListenHost": "127.0.0.1", "modbusListenPort": mb,
    "apiToken": "p05-schatten-token", "meterPollMs": 2000, "gridPositiveMeans": "grid_import",
    "victron": {"host": "127.0.0.1", "timeoutMs": 1000},
    "epex": {"enabled": False}, "telemetry": {"enabled": False}, "vpn": {"enabled": False}, "datenspende": {"enabled": False},
    "ortsnetz": {"enabled": False}, "mobileLink": {"enabled": False, "relayUrl": "ws://127.0.0.1:9/v1/ws"},
    "installerPortal": {"enabled": False}, "eebus": {"enabled": False},
    "optimizer": {"batteryCapacityWh": 77000, "hardFloorSocPct": 12}
  }
  json.dump(cfg, open(f"{run}/{side}/etc/config.json", "w"), indent=2)
  hs = os.path.join(node_dir, "hersteller")
  for f in os.listdir(hs):
    if not f.endswith(".json"): continue
    j = json.load(open(os.path.join(hs, f)))
    if f == f"{profile}.json": j.setdefault("victron", {})["port"] = sim_port
    json.dump(j, open(f"{run}/{side}/etc/hersteller/{f}", "w"), indent=2)
PY
# Node-Seite
nice -n 15 python3 "$ROOT/tools/schatten-p05/sim_alle.py" 30520 "$RUN/node-writes.log" "$VARIANT" > "$RUN/sim-node.log" 2>&1 & SIM_PID=$!
( cd "$NODE_DIR" && exec env DVHUB_TEST_NUR_LOCALHOST=1 NODE_OPTIONS="--require $NODE_DIR/test/helpers/nur-localhost.cjs" \
    DV_APP_CONFIG="$RUN/node/etc/config.json" DV_DATA_DIR="$RUN/node/data" NODE_ENV=test TZ=Europe/Berlin DVHUB_SUPPORT_WEB_PORT=30523 \
    /usr/bin/nice -n 15 /usr/bin/sandbox-exec -f "$RUN/nur-lokal.sb" "$NODE_BIN" server.js > "$RUN/node.log" 2>&1 ) & NODE_PID=$!
# Rust-Seite im Bau-Container (eigener Netz-Namensraum, nur Loopback darin)
( "$ROOT/scripts/in-builder.sh" sh -c "
  python3 /w/tools/schatten-p05/sim_alle.py 30530 /w/$REL/rust-writes.log $VARIANT > /w/$REL/sim-rust.log 2>&1 &
  DV_APP_CONFIG=/w/$REL/rust/etc/config.json DV_DATA_DIR=/w/$REL/rust/data TZ=Europe/Berlin \
    /target/debug/dvhub serve --listen 127.0.0.1:30531 --config /w/$REL/rust/etc/config.json \
    --profiles /w/$REL/rust/etc/hersteller > /w/$REL/rust.log 2>&1 &
  python3 /w/tools/schatten-p05/zeitreihe.py http://127.0.0.1:30531 $SETTLE > /w/$REL/rust-zeitreihe.txt 2>&1 &
  sleep $SETTLE
  python3 -c \"
import json, urllib.request
for p, f in (('/api/status', 'status'), ('/api/victron/devices', 'devices')):
    try:
        b = urllib.request.urlopen(urllib.request.Request('http://127.0.0.1:30531' + p), timeout=10).read()
    except Exception as e:
        b = json.dumps({'fetchError': str(e)}).encode()
    open('/w/$REL/rust-' + f + '.json', 'wb').write(b)
\"
" ) & RUST_PID=$!
python3 "$ROOT/tools/schatten-p05/zeitreihe.py" http://127.0.0.1:30521 "$SETTLE" > "$RUN/node-zeitreihe.txt" 2>&1 &
perl -e "sleep $SETTLE"
for p in status victron/devices; do
  f=$(echo "$p" | tr / -)
  /usr/bin/curl -s -m 10 -H "Authorization: Bearer p05-schatten-token" "http://127.0.0.1:30521/api/$p" > "$RUN/node-$f.json" || true
done
wait "$RUST_PID" || true
kill "$NODE_PID" "$SIM_PID" 2>/dev/null || true
perl -e 'sleep 1'
if /usr/sbin/lsof -nP -iTCP:30520-30539 -sTCP:LISTEN >/dev/null 2>&1; then echo "WARNUNG: Port 30520–30539 lauscht noch" >&2; fi
echo "Schreibzugriffe: node=$(wc -l < "$RUN/node-writes.log" | tr -d ' ') rust=$(wc -l < "$RUN/rust-writes.log" 2>/dev/null | tr -d ' ')"
python3 "$ROOT/tools/schatten-p05/vergleich.py" "$RUN"
