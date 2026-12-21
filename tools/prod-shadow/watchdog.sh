#!/bin/sh
# Wächter: stoppt den Schatten sofort, sobald
#   * Node-DVhub Lesefehler zeigt (meter.ok=false, meter.error, victron.errors, gridConnection.victronReadError) oder
#     /api/status ausfällt oder in 3 von 6 Proben länger als 2 s braucht,
#   * der Node-Mitschrieb fehlt bzw. veraltet (neueste gültige Probe älter als 45 s) – ohne Beobachtung kein Schatten
#     (Codex b9f5a1a P2),
#   * der Arbeitsspeicher knapp wird (MemAvailable < WD_MIN_MEM_MB, Vorgabe 300 MB) oder die Platte (< WD_MIN_DISK_MB, 300),
#   * es zu heiß wird (höchste thermal_zone > WD_MAX_TEMP_C, Vorgabe 80 °C),
#   * der Nur-Lese-Proxy je einen Rahmen verwirft (der Dienst darf nicht einmal versuchen zu schreiben).
# Prüft alle 20 s. Endet von selbst, wenn der Rust-Dienst nicht mehr läuft.
D=${SHADOW_DIR:-/root/dvhub-rs-shadow}
LOG=$D/out/watchdog.log
MIN_MEM=${WD_MIN_MEM_MB:-300}; MIN_DISK=${WD_MIN_DISK_MB:-300}; MAX_TEMP=${WD_MAX_TEMP_C:-80}
# Verworfene Proxy-Rahmen früherer Läufe (proxy.log wird angehängt) zählen nicht.
VERW0=$(grep -c VERWORFEN $D/out/proxy.log 2>/dev/null || true); VERW0=${VERW0:-0}
echo "$(date -Is) Wächter gestartet" >> $LOG
stop_now() {
  echo "$(date -Is) STOPP: $1" >> $LOG
  /bin/sh $D/bin/stop.sh >> $LOG 2>&1
  if systemctl is-active -q dvhub-rs-shadow || systemctl is-active -q dvhub-rs-shadow-proxy; then
    systemctl kill -s KILL dvhub-rs-shadow dvhub-rs-shadow-proxy >> $LOG 2>&1
    nft delete table inet dvhub_rs_shadow >> $LOG 2>&1
    nft delete table inet dvhub_rs_shadow_svc >> $LOG 2>&1
    echo "$(date -Is) stop.sh reichte nicht – KILL gesendet" >> $LOG
  fi
  systemctl is-active dvhub-rs-shadow dvhub-rs-shadow-proxy >> $LOG 2>&1
  exit 0
}
sleep 25   # erste Probe abwarten
while systemctl is-active -q dvhub-rs-shadow; do
  now=$(date +%s%3N)
  last=$(tail -n 8 $D/out/node.ndjson 2>/dev/null | /usr/bin/jq -s -c --argjson now "$now" \
    'map(select(.t_ms > ($now - 60000))) as $r
     | { newest: ([$r[] | select(.http == "200") | .t_ms] | max),
         slow: ([$r[] | select(.http == "200" and (.http_s > 2))] | length),
         bad: [$r[] | select(.http != "200" or (.meter.ok != true) or (.meter.error != null)
                 or ((.victron_errors // {}) | length > 0) or (.victronReadError == true))
               | {t_ms, http, ok: .meter.ok, me: .meter.error, ve: .victron_errors, vre: .victronReadError}][0:3] }' 2>/dev/null)
  [ -z "$last" ] && stop_now "Node-Mitschrieb fehlt oder unlesbar"
  newest=$(printf '%s' "$last" | /usr/bin/jq -r '.newest // 0')
  [ $((now - newest)) -gt 45000 ] && stop_now "keine gültige Node-Probe seit über 45 s"
  if [ "$(printf '%s' "$last" | /usr/bin/jq -r '.bad | length')" != "0" ]; then
    stop_now "NODE-FEHLER $(printf '%s' "$last" | /usr/bin/jq -c .bad)"
  fi
  [ "$(printf '%s' "$last" | /usr/bin/jq -r '.slow')" -ge 3 ] && stop_now "Node antwortet langsam (3 Proben über 2 s)"
  mem=$(awk '/^MemAvailable:/ {print int($2/1024)}' /proc/meminfo)
  [ "${mem:-0}" -lt "$MIN_MEM" ] && stop_now "Arbeitsspeicher knapp: ${mem} MB verfügbar (< $MIN_MEM)"
  disk=$(df -Pm "$D/out" | awk 'NR==2 {print $4}')
  [ "${disk:-0}" -lt "$MIN_DISK" ] && stop_now "Platte knapp: ${disk} MB frei (< $MIN_DISK)"
  temp=$(cat ${WD_THERMAL_GLOB:-/sys/class/thermal/thermal_zone*/temp} 2>/dev/null | sort -n | tail -n 1)
  [ -n "$temp" ] && [ "$temp" -gt $((MAX_TEMP * 1000)) ] && stop_now "zu heiß: $((temp / 1000)) °C (> $MAX_TEMP)"
  if [ "$(grep -c VERWORFEN $D/out/proxy.log 2>/dev/null || true)" -gt "$VERW0" ]; then stop_now "Proxy hat einen Rahmen verworfen (Schreibversuch?)"; fi
  sleep 20
done
echo "$(date -Is) Rust-Dienst läuft nicht mehr, Wächter endet" >> $LOG
