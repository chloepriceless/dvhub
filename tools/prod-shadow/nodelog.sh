#!/bin/sh
# Alt-Name: Node-/api/status mitschreiben (siehe statuslog.sh).
exec /bin/sh "$(dirname "$0")/statuslog.sh" "${1:-/root/dvhub-rs-shadow/out/node.ndjson}" 8080
