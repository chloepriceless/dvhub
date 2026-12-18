#!/bin/sh
# MQTT-Schatten P05: Node 84694cce (Host, sandbox-exec, nur Loopback) und Rust `dvhub serve` (Bau-Container) lesen je
# eine Venus-GX-Attrappe (mqtt_pub.py) über ihren eingebetteten Broker (Node aedes, Rust MiniBroker) –
# Profil `bridge-mqtt` (Venus-Schema, `victron.transport = mqtt`) oder `dvhub-mqtt` (DVhub-Schema, Präfix `dvhub`,
# Hub-Broker mitbenutzt; Attrappe sendet `dvhub/input/…`): PROFILE=dvhub-mqtt. Nach der Startphase /api/status (meter, victron, energyBalance) vergleichen.
# Ports: Node 30570–30574, Rust 30580–30584 (im Container). Keine Telemetrie-DB, nichts nach außen.
#   NODE_DIR=~/.worktrees/node-84694cce-05/dvhub tools/schatten-p05/mqtt.sh
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
NODE_DIR=${NODE_DIR:?NODE_DIR fehlt}
NODE_BIN=${NODE_BIN:-/opt/homebrew/opt/node@22/bin/node}
SETTLE=${SETTLE:-30}
PROFILE=${PROFILE:-bridge-mqtt}
case "$PROFILE" in (bridge-mqtt) SCHEMA=venus;; (dvhub-mqtt) SCHEMA=dvhub;; (*) echo "Profil $PROFILE unbekannt" >&2; exit 2;; esac
RUN="$ROOT/.cache/p05-schatten-mqtt"
if /usr/sbin/lsof -nP -iTCP:30570-30574 -sTCP:LISTEN >/dev/null 2>&1; then echo "Ports 30570–30574 belegt – Abbruch" >&2; exit 2; fi
rm -rf "$RUN"; mkdir -p "$RUN/node/etc/hersteller" "$RUN/node/data" "$RUN/rust/etc/hersteller" "$RUN/rust/data"
printf '(version 1)\n(allow default)\n(deny network-outbound)\n(allow network-outbound (remote ip "localhost:*"))\n(allow network-outbound (remote unix-socket))\n' > "$RUN/nur-lokal.sb"
python3 - "$NODE_DIR" "$RUN" "$PROFILE" <<'PY'
import json, os, shutil, sys
node_dir, run, profile = sys.argv[1], sys.argv[2], sys.argv[3]
for side, base in (("node", 30570), ("rust", 30580)):
  cfg = {
    "manufacturer": profile, "setupCompleted": True, "httpPort": base + 1, "modbusListenHost": "127.0.0.1", "modbusListenPort": base + 2,
    "apiToken": "p05-schatten-token", "meterPollMs": 2000, "gridPositiveMeans": "grid_import",
    "victron": {"host": "127.0.0.1", "unitId": 100, "timeoutMs": 1000, "transport": "mqtt",
                "mqtt": {"broker": f"mqtt://127.0.0.1:{base + 3}", "portalId": "p05schatten", "keepaliveIntervalMs": 30000}},
    "mqtt": {"enabled": True, "embeddedBroker": {"enabled": True, "port": base + 3}},
    "epex": {"enabled": False}, "telemetry": {"enabled": False}, "vpn": {"enabled": False}, "datenspende": {"enabled": False},
    "ortsnetz": {"enabled": False}, "mobileLink": {"enabled": False, "relayUrl": "ws://127.0.0.1:9/v1/ws"},
    "installerPortal": {"enabled": False}, "eebus": {"enabled": False},
    "optimizer": {"batteryCapacityWh": 77000, "hardFloorSocPct": 12},
  }
  if profile == "dvhub-mqtt":
    # DVhub-Schema: Broker leer → Hub-Broker (eingebettet), Präfix aus dem Profil.
    cfg["victron"] = {"host": "127.0.0.1", "timeoutMs": 1000, "transport": "mqtt", "mqtt": {"schema": "dvhub", "topicPrefix": "dvhub"}}
  json.dump(cfg, open(f"{run}/{side}/etc/config.json", "w"), indent=2)
  hs = os.path.join(node_dir, "hersteller")
  for f in os.listdir(hs):
    if f.endswith(".json"): shutil.copy(os.path.join(hs, f), f"{run}/{side}/etc/hersteller/{f}")
PY
( cd "$NODE_DIR" && exec env DVHUB_TEST_NUR_LOCALHOST=1 NODE_OPTIONS="--require $NODE_DIR/test/helpers/nur-localhost.cjs" \
    DV_APP_CONFIG="$RUN/node/etc/config.json" DV_DATA_DIR="$RUN/node/data" NODE_ENV=test TZ=Europe/Berlin DVHUB_SUPPORT_WEB_PORT=30574 \
    /usr/bin/nice -n 15 /usr/bin/sandbox-exec -f "$RUN/nur-lokal.sb" "$NODE_BIN" server.js > "$RUN/node.log" 2>&1 ) & NODE_PID=$!
python3 "$ROOT/tools/schatten-p05/mqtt_pub.py" 30573 p05schatten $((SETTLE + 12)) $SCHEMA > "$RUN/pub-node.log" 2>&1 & PUB_PID=$!
( "$ROOT/scripts/in-builder.sh" sh -c "
  DV_APP_CONFIG=/w/.cache/p05-schatten-mqtt/rust/etc/config.json DV_DATA_DIR=/w/.cache/p05-schatten-mqtt/rust/data TZ=Europe/Berlin \
    /target/debug/dvhub serve --listen 127.0.0.1:30581 --config /w/.cache/p05-schatten-mqtt/rust/etc/config.json \
    --profiles /w/.cache/p05-schatten-mqtt/rust/etc/hersteller > /w/.cache/p05-schatten-mqtt/rust.log 2>&1 &
  python3 /w/tools/schatten-p05/mqtt_pub.py 30583 p05schatten $((SETTLE + 6)) $SCHEMA > /w/.cache/p05-schatten-mqtt/pub-rust.log 2>&1 &
  sleep $SETTLE
  python3 -c \"
import json, urllib.request
try:
    b = urllib.request.urlopen('http://127.0.0.1:30581/api/status', timeout=10).read()
except Exception as e:
    b = json.dumps({'fetchError': str(e)}).encode()
open('/w/.cache/p05-schatten-mqtt/rust-status.json', 'wb').write(b)
\"
  sleep 7
" ) & RUST_PID=$!
perl -e "sleep $SETTLE"
/usr/bin/curl -s -m 10 -H "Authorization: Bearer p05-schatten-token" "http://127.0.0.1:30571/api/status" > "$RUN/node-status.json" || true
wait "$RUST_PID" || true
wait "$PUB_PID" || true
kill "$NODE_PID" 2>/dev/null || true
perl -e 'sleep 1'
if /usr/sbin/lsof -nP -iTCP:30570-30574 -sTCP:LISTEN >/dev/null 2>&1; then echo "WARNUNG: Port 30570–30574 lauscht noch" >&2; fi
echo '{}' > "$RUN/node-victron-devices.json"; echo '{}' > "$RUN/rust-devices.json"
python3 "$ROOT/tools/schatten-p05/vergleich.py" "$RUN"
