#!/bin/bash
# json.sh — dvhub-json mit dem awk der Debian-Box (mawk) in einem Wegwerf-Container: Werte, doppelte Schlüssel, kaputtes JSON.
#   packaging/test/json.sh [image mit awk]
set -u
. "$(dirname "$0")/../../docker/energylink/test/lib.sh"
HIER=$(cd "$(dirname "$0")/.." && pwd); IMG=${1:-dvhub-rs-p19-boxfrisch:2}; C=dvhub-rs-v-pakete-json
docker rm -f "$C" >/dev/null 2>&1; trap 'docker rm -f "$C" >/dev/null 2>&1' EXIT
docker run -d --name "$C" --network none --entrypoint sleep "$IMG" 600 >/dev/null || exit 9
docker cp -q "$HIER/dvhub-json" "$C:/dvhub-json"
t() { # <json> <pfad> <erwartet> <exit>
  local o rc; o=$(printf '%s' "$1" | docker exec -i "$C" sh -c 'cat > /t.json; sh /dvhub-json /t.json "$1"' _ "$2" 2>&1); rc=$?
  [ "$o" = "$3" ] && [ $rc = "$4" ] && ok "$2 in ${1:0:60}" || no "$2 in ${1:0:60}: „$o“ ($rc) statt „$3“ ($4)"; }
t '{"manufacturer":"sungrow"}' manufacturer s:sungrow 0
t '{"a":{"manufacturer":"x"},"manufacturer" : "Deye-LP1"}' manufacturer s:Deye-LP1 0
t '{"a":1}' manufacturer '' 0
t '{"manufacturer":null}' manufacturer 0: 0
t '{"support":{"x":{"enabled":true},"localUser":{"enabled":false}}}' support.localUser.enabled b:false 0
t '{"support":{"localUser":{"tief":{"enabled":true},"enabled":false}}}' support.localUser.enabled b:false 0
t '{"support":{"localUser":{"enabled":false}},"support":{}}' support.localUser.enabled '' 0
t '{"t":"}{\"support\":1 \\","support":{"localUser":{"enabled":true}}}' support.localUser.enabled b:true 0
t $'{\n  "httpPort": 8080,\n  "allowedHosts": [\n    "dv.example",\n    "b"\n  ]\n}\n' httpPort n:8080 0
t $'{\n  "allowedHosts": [\n    "dv.example",\n    "b"\n  ]\n}\n' allowedHosts.0 s:dv.example 0
t '{"ä":"ö\u00e4","z":-1.5e+3}' z n:-1.5e+3 0
for k in '{"support":{"localUser":{"enabled":false}}' '{"a":1,}' '{"a":01}' '[1]' '' 'null' '{"a":1} x' "{'a':1}" '{"a":"x'; do t "$k" support.localUser.enabled '' 1; done
ende
