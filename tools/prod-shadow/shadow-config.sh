#!/bin/sh
# Schatten-Konfiguration aus der Produktions-Config erzeugen (läuft auf der A7S, nur lesend an der Prod-Config).
#   shadow-config.sh PROD_CONFIG.json ZIELORDNER
# Schreibt ZIELORDNER/config.json (Modus 0600) und ZIELORDNER/hersteller/ (aus HERSTELLER_QUELLE, siehe unten).
#
# Positivliste: Nur die unten benannten Felder werden aus der Prod-Config übernommen (Steuer- und Tarif-Einstellungen,
# keine Geräteadressen, keine Zugangsdaten). Alles Äußere wird fest abgeschaltet. Nie wird etwas ausgegeben, was in der
# Prod-Config steht – das Skript meldet nur Feldnamen und Zahlen.
# Nie kopiert: license_state.json, appliance-id (die Lizenz der Produktion gehört der Produktion, siehe SCHATTEN-PROD-LESEN.md §8).
#
# Hersteller-Profile (hersteller/*.json) kommen aus dem Ausrollpaket (HERSTELLER_QUELLE, Vorgabe neben dem Skript:
# ../hersteller bzw. $D/bin/hersteller), nicht aus der Prod-Config.
set -eu
PROD=${1:?PROD_CONFIG.json}
OUT=${2:?ZIELORDNER}
HERE=$(cd "$(dirname "$0")" && pwd)
HQ=${HERSTELLER_QUELLE:-$HERE/hersteller}
JQ=${JQ:-jq}
HTTP_PORT=${SHADOW_HTTP_PORT:-18180}
PROXY_PORT=${SHADOW_PROXY_PORT:-15502}
DV_PORT=${SHADOW_DV_PORT:-15020}
PRICE_HOST=${SHADOW_PRICE_HOST:-dvhub.online}   # einzige Internet-Adresse, deren Preis-API-Adresse übernommen wird (Testbank: price.test)

[ -r "$PROD" ] || { echo "Prod-Config nicht lesbar"; exit 2; }
$JQ -e . "$PROD" >/dev/null 2>&1 || { echo "Prod-Config ist kein gültiges JSON"; exit 2; }
man=$($JQ -r '.manufacturer // "victron"' "$PROD")
tr=$($JQ -r '.victron.transport // "modbus"' "$PROD")
msm=$($JQ -r '.meterSource.mode // "profile"' "$PROD")
[ "$man" = victron ] || { echo "Hersteller ist nicht victron – der Schatten liest nur eine Victron-GX über den Proxy"; exit 3; }
[ "$tr" = modbus ] || { echo "victron.transport ist nicht modbus – der Schatten liest nur per Modbus über den Proxy"; exit 3; }
[ "$msm" = profile ] || { echo "meterSource.mode ist nicht profile – andere Zählerquellen sind im Schatten nicht erreichbar (kein LAN)"; exit 3; }
[ -r "$HQ/victron.json" ] || { echo "hersteller/victron.json fehlt in $HQ"; exit 2; }

POS='["configSchemaVersion","manufacturer","gridPositiveMeans","meterPollMs","offLeaseMs","keepalivePulseSec","meter","points","controlWrite","dvControl","dcExportMode","feedInCap","gridConnection","loadSeparation","peakShaving","zeroFeedIn","pvCoupling","schedule","pvStrings","ml","dvInterface","pvPlants"]'
# Felder, die aus der Prod-Config teilweise übernommen und sonst ersetzt werden (siehe unten).
TEIL='["victron","meterSource","userEnergyPricing","epex","optimizer","paragraph14a","monitoring"]'
umask 077
mkdir -p "$OUT/hersteller"
cp "$HQ"/*.json "$OUT/hersteller/"
# Der Port kommt bei Victron aus dem HERSTELLERPROFIL, nicht aus der Config (applyManufacturerProfile übernimmt aus der Config
# nur victron.host). Ohne diese Zeile ginge der Dienst an 127.0.0.1:502 statt an den Proxy (Testlauf 5: 30 SYN nach :502 verworfen).
# Die Kopie im Schatten-Ordner ändert nur den Port; alles andere im Profil bleibt wie in der Produktion.
$JQ --argjson proxy "$PROXY_PORT" '.victron.port = $proxy' "$OUT/hersteller/victron.json" > "$OUT/hersteller/victron.json.tmp" && mv "$OUT/hersteller/victron.json.tmp" "$OUT/hersteller/victron.json"
TMP=$OUT/config.json.tmp
$JQ --argjson pos "$POS" --argjson http "$HTTP_PORT" --argjson proxy "$PROXY_PORT" --argjson dv "$DV_PORT" --arg ph "$PRICE_HOST" '
def keep($ks): with_entries(select(.key as $k | $ks | index($k)));
def host($u): ($u | tostring | capture("^https://(?<h>[^/:]+)(:443)?(/.*)?$").h? // "");
. as $p
# 1) Positivliste: Steuer-, Tarif- und Anlageneinstellungen (keine Geräteadressen, keine Zugangsdaten)
| ($p | keep($pos))
# 2) Victron: nur Lese-Eigenschaften; Adresse fest auf den Nur-Lese-Proxy
+ { victron: (($p.victron // {}) | keep(["acPvSource","acPvSource2","unitId","timeoutMs","telemetryMaxAgeMs","modbusConnectTimeoutMs","freezeWatchdog","alarms"])
              + { transport: "modbus", host: "127.0.0.1", port: $proxy, mqtt: { broker: "" }, mqttCrossCheck: { enabled: false } }) }
+ { meterSource: { mode: "profile" } }
# 3) Tarif: ohne Anbieter (Zugangsdaten, Anmeldung bei Dritten); Preise nur Day-Ahead von dvhub.online
+ { userEnergyPricing: (($p.userEnergyPricing // {}) | del(.provider)) }
+ { epex: ({ enabled: true } + (($p.epex // {}) | keep(["bzn","timezone"]))
          + (if host($p.epex.priceApiUrl // "") == $ph then { priceApiUrl: $p.epex.priceApiUrl } else {} end)) }
+ { optimizer: (($p.optimizer // {}) | del(.eosProxy, .evHttpUrl, .evHttpToken, .evHaUrl, .evHaToken, .evMqttSocTopic, .evMqttSocField,
                .evMqttPluggedTopic, .evMqttPluggedField) + { eosProxy: { enabled: false }, evEvccControl: false }) }
+ { paragraph14a: (($p.paragraph14a // {}) | del(.devices, .relay, .autoDevices)) }
# 4) Fest: Weboberfläche nur lokal, alles Äußere aus
+ { setupCompleted: true, httpPort: $http, modbusListenHost: "127.0.0.1", modbusListenPort: $dv, updateChannel: "stable",
    telemetry: { enabled: false }, datenspende: { enabled: false },
    installerPortal: { enabled: false, allowTunnel: false, allowUpdates: false },
    mobileLink: { enabled: false, useRelay: false, relayUrl: "" },
    monitoring: { pushUrl: "", setpointWatchdog: (($p.monitoring.setpointWatchdog) // { enabled: true }) },
    vpn: { enabled: false, autoConnect: false }, eebus: { enabled: false }, ocpp: { enabled: false },
    ortsnetz: { enabled: false }, clockCheck: { enabled: false }, notifications: { enabled: false },
    evcc: { url: "" }, vehicleEvcc: { enabled: false }, multiGx: { enabled: false }, dbBackup: { enabled: false } }
# 5) Zähler (und jede andere Stelle mit eigener Adresse): immer der Nur-Lese-Proxy, nie eine Prod-Adresse.
#    Ohne eigenen Port fiele der Zähler auf Port 502 zurück (Testlauf 3: 116 verworfene SYN nach 127.0.0.1:502).
| .meter = ((.meter // {}) + { host: "127.0.0.1", port: $proxy })
| walk(if type == "object" and has("host") then (.host = "127.0.0.1" | (if has("port") then .port = $proxy else . end)) else . end)
' "$PROD" > "$TMP"
mv "$TMP" "$OUT/config.json"
chmod 600 "$OUT/config.json"
# Bericht: nur Feldnamen der obersten Ebene und Zahlen, keine Werte.
echo "Schatten-Config: $OUT/config.json"
echo "wörtlich übernommen (Positivliste, soweit in der Prod-Config vorhanden): $($JQ -r --argjson pos "$POS" '[keys[] | select(. as $k | $pos | index($k))] | join(" ")' "$PROD")"
echo "teilweise übernommen: $TEIL"
echo "Anzahl Felder der obersten Ebene, die NICHT übernommen wurden (u. a. Zugangsdaten, Geräteadressen, Lizenz, Tokens): $($JQ -r --argjson pos "$POS" --argjson teil "$TEIL" '[keys[] | select(. as $k | (($pos + $teil) | index($k)) | not)] | length' "$PROD")"
echo "fest gesetzt: $($JQ -r 'keys | join(" ")' "$OUT/config.json")"
