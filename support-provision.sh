#!/usr/bin/env bash
# support-provision.sh — T-0113 Tier 3: idempotent provisioning for the
# customer-controlled reverse-SSH support tunnel.
#
# Shared by install.sh (first install) AND post-update.sh (ExecStartPre on every
# service start) so the two never drift — same pattern as the sudoers block.
# Safe to run repeatedly. Requires root (writes /var/lib/dvhub, creates a user).
#
# What it ensures:
#   * appliance-id   — a UUID at ${DATA_DIR}/appliance-id (relay-registry key)
#   * relay keypair  — Level A (Appliance->Relay), ${DATA_DIR}/support/relay_id_ed25519,
#                      generated locally, PRIVATE key never leaves the box
#   * known_hosts    — the relay hostkey PIN (guards first-connect MITM)
#   * relay.json     — sidecar with host/port/user; peer-assigned shellPort/webPort
#                      are PRESERVED (kept out of config.json, which is overwritten
#                      verbatim by POST /api/config)
#   * dvhub-support  — OPTIONAL login user (group dvhub, NO sudo) carrying Christin's
#                      support pubkey (Level B). Default ON (opt-out). Reconciled to
#                      the config flag support.localUser.enabled unless overridden.
#
# Security model: the deposited support key alone grants NOTHING — the box sits
# behind NAT and is only reachable while a tunnel is open: started by the customer
# in the UI, or by the support via the installer portal if the customer allowed it
# (installerPortal.allowTunnel). Time-bounded and killable. The tunnel runs as the
# unprivileged dvhub user (outbound autossh) in its own unit
# dvhub-support-tunnel.service, which DVhub starts/stops via two fixed sudo rules
# (see 5b). The dvhub-support login user itself has no sudo.
set -euo pipefail

SERVICE_USER="${SERVICE_USER:-dvhub}"
DATA_DIR="${DATA_DIR:-/var/lib/dvhub}"
CONFIG_PATH="${CONFIG_PATH:-/etc/dvhub/config.json}"
# SUPPORT_LOCAL_USER: explicit override. "1" force-create, "0" force-remove.
# Empty -> follow the config flag support.localUser.enabled (default ON / opt-out).
SUPPORT_LOCAL_USER="${SUPPORT_LOCAL_USER:-}"

# --- public constants --------------------------------------------------------
SUPPORT_USER="dvhub-support"
RELAY_HOST="support.dvhub.de"
RELAY_PORT="47821"
RELAY_USER="dvhub-support"
# Relay hostkey PIN (S4, from the Hetzner support relay). Guards the first connect
# against MITM. StrictHostKeyChecking=yes on the client refuses on mismatch.
RELAY_HOSTKEY="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMCBb6vi0LTevujdKl0Vz9y8YvE2uMIjJvYbPZ9WDpyT"
# Christin's support PUBLIC key (Level B — login on the appliance). Public by
# nature; safe to bake in. The matching private key stays with Christin only.
SUPPORT_PUBKEY="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAsaBYifIY6dFAGzDtF28qVa75IHaMRzEx5buoGDhWBN dvhub-support"

if [[ "${EUID}" -ne 0 ]]; then
  echo "support-provision.sh muss als root ausgeführt werden." >&2
  exit 1
fi

SUP_DIR="$DATA_DIR/support"
APPLIANCE_ID_FILE="$DATA_DIR/appliance-id"
KEY="$SUP_DIR/relay_id_ed25519"
KNOWN_HOSTS="$SUP_DIR/known_hosts"
SIDECAR="$SUP_DIR/relay.json"
# Schreibt relay.json nur bei einer Änderung, atomar und unter der Sperre auf
# support/ (M31a, 29.11.2026). Vorher leerte das direkte Schreiben die Datei bei
# jedem Start — bei voller Platte waren danach die Ports weg.
RELAY_HELPER="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/dvhub/scripts/relay-sidecar.mjs"
# Läuft DVhub gerade, relay.json hier nicht anfassen: beim Update ist das noch die
# ALTE Version, und die kennt die Sperre nicht — sie könnte genau jetzt Ports vom
# Portal speichern. Das Update startet DVhub danach neu; diese Einrichtung läuft
# dann noch einmal (ExecStartPre), bevor DVhub startet („activating“).
RELAY_SERVICE="${SERVICE_NAME:-${DV_SERVICE_NAME:-dvhub}}"
RELAY_DEFER=0
if command -v systemctl >/dev/null 2>&1; then
  case "$(systemctl show -p ActiveState --value "${RELAY_SERVICE%.service}.service" 2>/dev/null || true)" in
    active|reloading|deactivating|refreshing) RELAY_DEFER=1 ;;
  esac
fi

# Gegenprüfung 1abef694 (P1): $DATA_DIR und support/ gehören dem
# Dienstbenutzer. Früher legte root hier Dateien an und rief chown/chmod ohne
# -h — ein Verweis appliance-id → /usr/local/libexec/dvhub-update gab den
# Update-Helfer an dvhub (über dessen sudo-Regel → root), known_hosts/relay.json
# schrieb root durch Verweise. Jetzt: root stellt nur den Besitz um (chown -h
# bzw. -R, beides folgt keinem Verweis), alle Dateiarbeit läuft ALS
# Dienstbenutzer — ein Verweis führt dann nur dorthin, wo dvhub ohnehin darf.
mkdir -p "$DATA_DIR"
[[ -L "$SUP_DIR" ]] && rm -f -- "$SUP_DIR"
mkdir -p "$SUP_DIR"
chown -h "$SERVICE_USER:$SERVICE_USER" "$SUP_DIR" 2>/dev/null || true
chown -R "$SERVICE_USER:$SERVICE_USER" "$SUP_DIR" 2>/dev/null || true
[[ -e "$APPLIANCE_ID_FILE" || -L "$APPLIANCE_ID_FILE" ]] && { chown -h "$SERVICE_USER:$SERVICE_USER" "$APPLIANCE_ID_FILE" 2>/dev/null || true; }
as_service_user() {
  if command -v runuser >/dev/null 2>&1; then runuser -u "$SERVICE_USER" -- "$@"
  else setpriv --reuid="$SERVICE_USER" --regid="$SERVICE_USER" --init-groups -- "$@"; fi
}
PROV_RC=0
as_service_user env HOME=/nonexistent bash -euo pipefail -c '
  APPLIANCE_ID_FILE=$1 KEY=$2 KNOWN_HOSTS=$3 SIDECAR=$4 SUP_DIR=$5
  RELAY_HOST=$6 RELAY_PORT=$7 RELAY_USER=$8 RELAY_HOSTKEY=$9 RELAY_HELPER=${10} RELAY_DEFER=${11}
  umask 077
  # Verweise an Stelle dieser Dateien sind nie gewollt: weg damit (als
  # Dienstbenutzer — trifft nur dessen eigene Einträge).
  for f in "$APPLIANCE_ID_FILE" "$KNOWN_HOSTS" "$SIDECAR" "$KEY" "$KEY.pub"; do
    if [[ -L "$f" ]]; then echo "  WARN: $f war ein Verweis — entfernt" >&2; rm -f -- "$f"; fi
  done
  # 1. appliance-id (UUID; relay registry is keyed by it; ^[a-z0-9-]{1,36}$)
  if [[ ! -s "$APPLIANCE_ID_FILE" ]]; then
    if [[ -r /proc/sys/kernel/random/uuid ]]; then
      tr "A-Z" "a-z" < /proc/sys/kernel/random/uuid > "$APPLIANCE_ID_FILE"
    else
      node -e "console.log(require(\"crypto\").randomUUID())" > "$APPLIANCE_ID_FILE"
    fi
  fi
  APPLIANCE_ID="$(tr -d "[:space:]" < "$APPLIANCE_ID_FILE" 2>/dev/null || echo "")"
  # 2. relay keypair — Level A, Appliance->Relay (private key never leaves)
  if [[ ! -f "$KEY" ]]; then
    ssh-keygen -t ed25519 -N "" -f "$KEY" -C "dvhub-appliance-${APPLIANCE_ID}" >/dev/null
  fi
  # 3. relay hostkey pin (known_hosts)
  PIN_LINE="[${RELAY_HOST}]:${RELAY_PORT} ${RELAY_HOSTKEY}"
  if [[ ! -f "$KNOWN_HOSTS" ]] || ! grep -qF "$RELAY_HOSTKEY" "$KNOWN_HOSTS"; then
    printf "%s\n" "$PIN_LINE" > "$KNOWN_HOSTS"
  fi
  # 4. relay sidecar — host/port/user; PRESERVE peer-assigned ports
  #    Nur wenn DVhub nicht läuft (siehe RELAY_DEFER), über das Hilfsprogramm und
  #    unter der Sperre auf support/. Klappt es nicht oder fehlt flock, bleibt die
  #    Datei, wie sie ist (nie ohne Sperre schreiben); der Rest wird trotzdem
  #    eingerichtet, am Ende steht Exit 4.
  RELAY_OK=0
  if [[ "$RELAY_DEFER" == 1 ]]; then
    echo "  Support: DVhub läuft — relay.json wird beim nächsten Start geprüft."
    RELAY_OK=1
  elif [[ -f "$RELAY_HELPER" ]] && command -v flock >/dev/null 2>&1; then
    for _ in 1 2 3 4 5 6 7 8; do
      rc=0
      flock -n "$SUP_DIR" node "$RELAY_HELPER" ensure "$SIDECAR" "$RELAY_HOST" "$RELAY_PORT" "$RELAY_USER" >/dev/null || rc=$?
      if [[ "$rc" -ne 1 ]]; then break; fi   # 1 = Sperre belegt
      sleep 1
    done
    if [[ "$rc" -eq 0 ]]; then RELAY_OK=1; fi
  fi
  if [[ "$RELAY_OK" -ne 1 ]]; then echo "  WARN: relay.json nicht aktualisiert — die vorhandene Datei bleibt unverändert." >&2; fi
  # 5. permissions (private key 0600)
  chmod 700 "$SUP_DIR"
  chmod 600 "$KEY" 2>/dev/null || true
  chmod 644 "$KEY.pub" "$KNOWN_HOSTS" "$SIDECAR" "$APPLIANCE_ID_FILE" 2>/dev/null || true
  if [[ "$RELAY_OK" -ne 1 ]]; then exit 4; fi
' _ "$APPLIANCE_ID_FILE" "$KEY" "$KNOWN_HOSTS" "$SIDECAR" "$SUP_DIR" "$RELAY_HOST" "$RELAY_PORT" "$RELAY_USER" "$RELAY_HOSTKEY" "$RELAY_HELPER" "$RELAY_DEFER" || PROV_RC=$?
# 4 = nur relay.json nicht aktualisiert; alles andere bricht ab wie bisher.
if [[ "$PROV_RC" -ne 0 && "$PROV_RC" -ne 4 ]]; then exit "$PROV_RC"; fi
APPLIANCE_ID="$(as_service_user cat "$APPLIANCE_ID_FILE" 2>/dev/null | tr -d '[:space:]' || echo "")"

# 5a. Flüchtiger Ordner /run/dvhub-support (M31b, 02.12.2026) -----------------
# Anfrage, Zustand und Protokoll des Tunnels und nicht speicherbare Ports liegen
# im Arbeitsspeicher, damit der Fern-Support auch bei voller Platte aufgeht.
# tmpfiles.d legt ihn nach jedem Boot an, hier zusätzlich bei jedem Start von
# DVhub. Kein RuntimeDirectory= (ginge mit einem Neustart von DVhub verloren).
# Scheitert etwas, nur warnen: DVhub und der Tunnel nehmen dann support/.
RUN_SUP_DIR=/run/dvhub-support
if [[ -d /run ]]; then
  if { [[ ! -L "$RUN_SUP_DIR" ]] || rm -f -- "$RUN_SUP_DIR"; } \
     && mkdir -p -m 0700 "$RUN_SUP_DIR" 2>/dev/null && [[ -d "$RUN_SUP_DIR" && ! -L "$RUN_SUP_DIR" ]] \
     && chown -h "$SERVICE_USER:$SERVICE_USER" "$RUN_SUP_DIR" 2>/dev/null && chmod 0700 "$RUN_SUP_DIR" 2>/dev/null; then
    :
  else
    echo "  WARN: $RUN_SUP_DIR nicht angelegt — der Fern-Support nutzt support/ (bei voller Platte geht er dann evtl. nicht auf)." >&2
  fi
  if [[ -d /etc/tmpfiles.d ]]; then
    TMPF_WANT="d $RUN_SUP_DIR 0700 $SERVICE_USER $SERVICE_USER -"
    TMPF_FILE=/etc/tmpfiles.d/dvhub-support.conf
    if [[ "$(cat "$TMPF_FILE" 2>/dev/null || true)" != "$TMPF_WANT" ]]; then
      { printf '%s\n' "$TMPF_WANT" > "$TMPF_FILE.tmp" && chmod 644 "$TMPF_FILE.tmp" && mv -f "$TMPF_FILE.tmp" "$TMPF_FILE"; } 2>/dev/null \
        || { rm -f "$TMPF_FILE.tmp" 2>/dev/null || true; echo "  WARN: $TMPF_FILE nicht geschrieben (Platte voll?) — wird beim nächsten Start erneut versucht." >&2; }
    fi
  fi
fi

# 5b. Tunnel als eigener Dienst (2026-10-14) ------------------------------------
# Als Kindprozess von DVhub starb ein offener Tunnel bei jedem Neustart von
# DVhub. Die Unit läuft als SERVICE_USER, hält den Tunnel bis zum Ablauf des
# Auftrags (support/tunnel.json) und darf nur in support/ schreiben. DVhub
# startet/stoppt sie über zwei feste sudo-Regeln (post-update.sh/install.sh).
if command -v systemctl >/dev/null 2>&1 && [[ -d /etc/systemd/system ]]; then
  INSTALL_DIR="${INSTALL_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)}"
  TUNNEL_UNIT_FILE="/etc/systemd/system/dvhub-support-tunnel.service"
  TUNNEL_UNIT_WANT="$(cat <<UNIT
# Angelegt von support-provision.sh — Änderungen werden beim nächsten Start überschrieben.
[Unit]
Description=DVhub Fern-Support-Tunnel (zeitbegrenzt, vom Kunden bzw. Portal geöffnet)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=${SERVICE_USER}
Group=${SERVICE_USER}
Environment=DV_DATA_DIR=${DATA_DIR}
ExecStart=/usr/bin/bash ${INSTALL_DIR}/dvhub-support-tunnel.sh --service
Restart=no
RuntimeMaxSec=14460
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=strict
ProtectHome=read-only
ReadWritePaths=${SUP_DIR} -${RUN_SUP_DIR}
UNIT
)"
  if [[ ! -f "$TUNNEL_UNIT_FILE" ]] || [[ "$(cat "$TUNNEL_UNIT_FILE")" != "$TUNNEL_UNIT_WANT" ]]; then
    printf '%s\n' "$TUNNEL_UNIT_WANT" > "$TUNNEL_UNIT_FILE"
    chmod 644 "$TUNNEL_UNIT_FILE"
    systemctl daemon-reload >/dev/null 2>&1 || true
    echo "  Support: Tunnel-Dienst dvhub-support-tunnel.service angelegt."
  fi
fi

# 6. decide whether the dvhub-support login user should exist ------------------
WANT_USER=1
if [[ "$SUPPORT_LOCAL_USER" == "0" ]]; then
  WANT_USER=0
elif [[ "$SUPPORT_LOCAL_USER" == "1" ]]; then
  WANT_USER=1
else
  # No explicit flag -> follow the config flag (default ON / opt-out).
  # Nur wenn die Config wirklich fehlt (Erstinstallation), gilt die Vorgabe „an“.
  # Ist sie da, aber nicht lesbar oder kaputt, ist der Wunsch des Kunden unbekannt:
  # keinen Login anlegen und einen vorhandenen nicht anfassen (M31a).
  FLAG="$(node -e '
    try { const c = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")); process.stdout.write(!c || typeof c !== "object" || Array.isArray(c) ? "unknown" : c.support?.localUser?.enabled === false ? "false" : "true"); }
    catch (e) { process.stdout.write(e && e.code === "ENOENT" ? "true" : "unknown"); }
  ' "$CONFIG_PATH" 2>/dev/null || echo unknown)"
  case "$FLAG" in true) WANT_USER=1;; false) WANT_USER=0;; *) WANT_USER=keep;; esac
fi

if [[ "$WANT_USER" == "1" ]]; then
  if ! id "$SUPPORT_USER" >/dev/null 2>&1; then
    # Login user in the dvhub GROUP (so it shares dvhub-scoped read access),
    # own shell, NO sudo. More rights are the customer's call, never ours.
    useradd --create-home --shell /bin/bash --gid "$SERVICE_USER" "$SUPPORT_USER"
  fi
  SUPPORT_HOME="$(getent passwd "$SUPPORT_USER" | cut -d: -f6)"
  SSH_DIR="${SUPPORT_HOME:-/home/$SUPPORT_USER}/.ssh"
  AUTH="$SSH_DIR/authorized_keys"
  mkdir -p "$SSH_DIR"
  # Idempotent: ensure exactly the support pubkey is authorized (no duplicates).
  if [[ ! -f "$AUTH" ]] || ! grep -qF "$SUPPORT_PUBKEY" "$AUTH"; then
    printf '%s\n' "$SUPPORT_PUBKEY" > "$AUTH"
  fi
  chown -R "$SUPPORT_USER:$SERVICE_USER" "$SSH_DIR"
  chmod 700 "$SSH_DIR"
  chmod 600 "$AUTH"
  echo "  Support: Login-User '$SUPPORT_USER' bereit (Gruppe $SERVICE_USER, kein sudo). Zugang nur über einen offenen Tunnel (vom Kunden oder mit seiner Freigabe vom Portal geöffnet)."
elif [[ "$WANT_USER" == "keep" ]]; then
  echo "  WARN: Config nicht lesbar — Support-Login bleibt, wie er ist (kein neuer angelegt)." >&2
else
  if id "$SUPPORT_USER" >/dev/null 2>&1; then
    userdel -r "$SUPPORT_USER" 2>/dev/null || userdel "$SUPPORT_USER" 2>/dev/null || true
    echo "  Support: Login-User '$SUPPORT_USER' entfernt (opt-out: support.localUser.enabled=false)."
  else
    echo "  Support: kein Login-User (opt-out)."
  fi
fi

echo "  Support: appliance-id=${APPLIANCE_ID} · Relay=${RELAY_USER}@${RELAY_HOST}:${RELAY_PORT}"
echo "  Support: Relay-PUBkey (für Registrierung beim Support):"
echo "    $(cat "$KEY.pub" 2>/dev/null || echo '<fehlt>')"
exit "$PROV_RC"
