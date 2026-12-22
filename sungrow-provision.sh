#!/usr/bin/env bash
# sungrow-provision.sh — räumt die frühere Sungrow-Absicherung außerhalb des Schreibtors ab (SG-1 a, 06.12.2026).
#
# Bis 1.0.10/1.0.11-dev hängte dieses Skript zwei Wege ein, die den Sungrow Forced mode OHNE DVhub-Prozess per Modbus
# zurücknahmen: C2 (ExecStopPost-Drop-in, scripts/sungrow-forced-release.mjs, auf allen Boxen) und C4 (Box-Watchdog-
# Timer dvhub-sungrow-watchdog, nur Sungrow). Christin hat am 06.12.2026 entschieden: kein Schreibweg außerhalb des Tors,
# Freigabe, Not-Halt und Neustart stellen zurück wie bei allen Herstellern.
#
# Jetzt entfernt das Skript beides — auf jeder Box, unabhängig vom Hersteller — und lädt systemd neu. Geteilt von
# install.sh und post-update.sh wie bisher. Idempotent, best-effort: ein Fehler darf Installation/Update NIE abbrechen.
# Die beiden Skripte bleiben als wirkungslose Platzhalter (Exit 0), falls hier etwas nicht entfernt werden konnte.
# --check: nur den aktuellen Zustand ausgeben (read-only), nichts ändern.
#
# Kein `set -e` (best-effort, jeder Schritt einzeln abgesichert).
set -uo pipefail

SERVICE_NAME="${SERVICE_NAME:-dvhub}"
# SYSTEMD_DIR ist überschreibbar (Tests); in der Produktion /etc/systemd/system.
SYSTEMD_DIR="${SYSTEMD_DIR:-/etc/systemd/system}"
DROPIN_DIR="${SYSTEMD_DIR}/${SERVICE_NAME}.service.d"
DROPIN_FILE="${DROPIN_DIR}/sungrow-forced-release.conf"
WATCHDOG_SERVICE="${SYSTEMD_DIR}/dvhub-sungrow-watchdog.service"
WATCHDOG_TIMER="${SYSTEMD_DIR}/dvhub-sungrow-watchdog.timer"

CHECK_ONLY=0
[[ "${1:-}" == "--check" ]] && CHECK_ONLY=1

report() {
  local left=""
  [[ -f "$DROPIN_FILE" ]] && left="${left} ExecStopPost-Drop-in"
  [[ -f "$WATCHDOG_TIMER" || -f "$WATCHDOG_SERVICE" ]] && left="${left} Watchdog-Timer"
  if [[ -z "$left" ]]; then
    echo "  Sungrow-Absicherung außerhalb des Tors: entfernt (SG-1)."
  else
    echo "  Sungrow-Absicherung außerhalb des Tors: noch vorhanden:${left}."
  fi
}

if [[ "$CHECK_ONLY" == "1" ]]; then
  report
  exit 0
fi

CHANGED=0
if [[ -f "$WATCHDOG_TIMER" || -f "$WATCHDOG_SERVICE" ]]; then
  if command -v systemctl >/dev/null 2>&1; then
    systemctl disable --now dvhub-sungrow-watchdog.timer >/dev/null 2>&1 || true
  fi
  rm -f "$WATCHDOG_TIMER" "$WATCHDOG_SERVICE" && CHANGED=1
fi
if [[ -f "$DROPIN_FILE" ]]; then
  rm -f "$DROPIN_FILE" && CHANGED=1
  rmdir "$DROPIN_DIR" 2>/dev/null || true   # nur, wenn leer (andere Drop-ins bleiben)
fi
if [[ "$CHANGED" == "1" ]] && command -v systemctl >/dev/null 2>&1; then
  systemctl daemon-reload >/dev/null 2>&1 || true
fi
report
exit 0
