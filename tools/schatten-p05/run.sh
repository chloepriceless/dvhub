#!/bin/sh
# Eigen-Schatten P05: Node 84694cce gegen sim.mjs (Host) und Rust `dvhub serve` gegen dvhub-sim (Bau-Container),
# beide Simulatoren mit eingefrorener Zeit 1234,5 s (gleiche Formeln). Nach der Startphase werden /api/status
# (meter, victron, gridVoltage, energyBalance) und /api/victron/devices beider Seiten verglichen.
# Nur 127.0.0.1, Ports 30520–30539, Node in sandbox-exec ohne Netz nach außen, Telemetrie aus (keine DB).
#   NODE_DIR=~/.worktrees/node-84694cce-05/dvhub SIM_MJS=~/.worktrees/rs-20/tools/parity/sim.mjs tools/schatten-p05/run.sh
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
NODE_DIR=${NODE_DIR:?NODE_DIR fehlt}
SIM_MJS=${SIM_MJS:?SIM_MJS fehlt}
NODE_BIN=${NODE_BIN:-/opt/homebrew/opt/node@22/bin/node}
SETTLE=${SETTLE:-25}
RUN="$ROOT/.cache/p05-schatten"
if /usr/sbin/lsof -nP -iTCP:30520-30539 -sTCP:LISTEN >/dev/null 2>&1; then echo "Ports 30520–30539 belegt – Abbruch" >&2; exit 2; fi
rm -rf "$RUN"; mkdir -p "$RUN/node/etc/hersteller" "$RUN/node/data" "$RUN/rust/etc/hersteller" "$RUN/rust/data"
printf '(version 1)\n(allow default)\n(deny network-outbound)\n(allow network-outbound (remote ip "localhost:*"))\n(allow network-outbound (remote unix-socket))\n' > "$RUN/nur-lokal.sb"
python3 - "$NODE_DIR" "$RUN" <<'PY'
import json, os, sys
node_dir, run = sys.argv[1], sys.argv[2]
cfg = {
  "manufacturer": "victron", "setupCompleted": True, "httpPort": 30521, "modbusListenHost": "127.0.0.1", "modbusListenPort": 30522,
  "apiToken": "p05-schatten-token", "meterPollMs": 2000, "gridPositiveMeans": "grid_import",
  "victron": {"host": "127.0.0.1", "unitId": 100, "timeoutMs": 1000},
  "epex": {"enabled": False}, "telemetry": {"enabled": False}, "vpn": {"enabled": False}, "datenspende": {"enabled": False},
  "ortsnetz": {"enabled": False}, "mobileLink": {"enabled": False, "relayUrl": "ws://127.0.0.1:9/v1/ws"},
  "installerPortal": {"enabled": False}, "eebus": {"enabled": False},
  "optimizer": {"batteryCapacityWh": 77000, "hardFloorSocPct": 12}
}
for side, sim_port in (("node", 30520), ("rust", 30530)):
  c = dict(cfg)
  if side == "rust": c["httpPort"] = 30531; c["modbusListenPort"] = 30532
  json.dump(c, open(f"{run}/{side}/etc/config.json", "w"), indent=2)
  hs = os.path.join(node_dir, "hersteller")
  for f in os.listdir(hs):
    if not f.endswith(".json"): continue
    j = json.load(open(os.path.join(hs, f)))
    if f == "victron.json": j["victron"]["port"] = sim_port
    json.dump(j, open(f"{run}/{side}/etc/hersteller/{f}", "w"), indent=2)
PY
# Node-Seite
nice -n 15 "$NODE_BIN" "$SIM_MJS" --port 30520 --t-s 1234.5 > "$RUN/sim-node.log" 2>&1 & SIM_PID=$!
( cd "$NODE_DIR" && exec env DVHUB_TEST_NUR_LOCALHOST=1 NODE_OPTIONS="--require $NODE_DIR/test/helpers/nur-localhost.cjs" \
    DV_APP_CONFIG="$RUN/node/etc/config.json" DV_DATA_DIR="$RUN/node/data" NODE_ENV=test TZ=Europe/Berlin DVHUB_SUPPORT_WEB_PORT=30523 \
    /usr/bin/nice -n 15 /usr/bin/sandbox-exec -f "$RUN/nur-lokal.sb" "$NODE_BIN" server.js > "$RUN/node.log" 2>&1 ) & NODE_PID=$!
# Rust-Seite im Bau-Container (eigener Netz-Namensraum, nur Loopback darin)
( "$ROOT/scripts/in-builder.sh" sh -c "
  /target/debug/dvhub-sim --listen 127.0.0.1:30530 --freeze-t-s 1234.5 > /w/.cache/p05-schatten/sim-rust.log 2>&1 &
  DV_APP_CONFIG=/w/.cache/p05-schatten/rust/etc/config.json DV_DATA_DIR=/w/.cache/p05-schatten/rust/data TZ=Europe/Berlin \
    /target/debug/dvhub serve --listen 127.0.0.1:30531 --config /w/.cache/p05-schatten/rust/etc/config.json \
    --profiles /w/.cache/p05-schatten/rust/etc/hersteller > /w/.cache/p05-schatten/rust.log 2>&1 &
  sleep $SETTLE
  python3 -c \"
import json, urllib.request
for p, f in (('/api/status', 'status'), ('/api/victron/devices', 'devices')):
    try:
        r = urllib.request.urlopen(urllib.request.Request('http://127.0.0.1:30531' + p), timeout=10); b = r.read()
    except Exception as e:
        b = json.dumps({'fetchError': str(e)}).encode()
    open('/w/.cache/p05-schatten/rust-' + f + '.json', 'wb').write(b)
import time
SCAN = {'host': '127.0.0.1', 'port': 30530, 'unitId': 100, 'fc': 4, 'start': 840, 'end': 900, 'step': 5, 'quantity': 4, 'onlyNonZero': False, 'timeoutMs': 700}
try:
    urllib.request.urlopen(urllib.request.Request('http://127.0.0.1:30531/api/meter/scan', data=json.dumps(SCAN).encode(), method='POST', headers={'content-type': 'application/json'}), timeout=10).read()
    time.sleep(4)
    b = urllib.request.urlopen('http://127.0.0.1:30531/api/meter/scan', timeout=10).read()
except Exception as e:
    b = json.dumps({'fetchError': str(e)}).encode()
open('/w/.cache/p05-schatten/rust-scan.json', 'wb').write(b)
\"
" ) & RUST_PID=$!
perl -e "sleep $SETTLE"
for p in status victron/devices; do
  f=$(echo "$p" | tr / -)
  /usr/bin/curl -s -m 10 -H "Authorization: Bearer p05-schatten-token" "http://127.0.0.1:30521/api/$p" > "$RUN/node-$f.json" || true
done
/usr/bin/curl -s -m 10 -H "Authorization: Bearer p05-schatten-token" -H 'content-type: application/json' \
  -d '{"host":"127.0.0.1","port":30520,"unitId":100,"fc":4,"start":840,"end":900,"step":5,"quantity":4,"onlyNonZero":false,"timeoutMs":700}' \
  http://127.0.0.1:30521/api/meter/scan > /dev/null || true
perl -e 'sleep 4'
/usr/bin/curl -s -m 10 -H "Authorization: Bearer p05-schatten-token" http://127.0.0.1:30521/api/meter/scan > "$RUN/node-scan.json" || true
wait "$RUST_PID" || true
kill "$NODE_PID" "$SIM_PID" 2>/dev/null || true
# NODE_PID ist dank exec-Kette (env → nice → sandbox-exec → node) der Node-Prozess selbst.
perl -e 'sleep 1'
if /usr/sbin/lsof -nP -iTCP:30520-30539 -sTCP:LISTEN >/dev/null 2>&1; then echo "WARNUNG: Port 30520–30539 lauscht noch" >&2; fi
python3 "$ROOT/tools/schatten-p05/vergleich.py" "$RUN"
