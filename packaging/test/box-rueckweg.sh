#!/bin/bash
# box-rueckweg.sh <node-paket.tar.gz> <rust-paket-ordner> — native Box (systemd) mit dem echten dvhub-release des
# Node-Stands: 1.0.13 (Paket) → `dvhub-release install` 1.1 → `dvhub-release rollback` → 1.0.13 → install 1.1 erneut.
# Paketquelle: lokaler HTTP-Server in der Box (127.0.0.1:31980), Wegwerf-Schlüssel. Ohne Netz, ohne Datenbank
# (der DB-Teil des Rückwegs ist mit dem Container geprüft: docker/energylink/test/rueckweg.sh).
set -u
. "$(dirname "$0")/../../docker/energylink/test/lib.sh"
NPKG=$1 RDIR=$2; C=dvhub-rs-p19-box V=dvhub-rs-p19-box-unbenutzt; IMG=${BOX_IMAGE:-dvhub-rs-p19-box:1}
W=$(mktemp -d "${P19_TMP:-${TMPDIR:-/tmp}}/p19-box.XXXXXX"); trap 'rm -rf "$W"; docker rm -f "$C" >/dev/null 2>&1' EXIT
RV=$(cat "$RDIR/VERSION"); RPKG="$RDIR/dvhub-$RV-arm64.tar.gz"
NV=$(tar -xzOf "$NPKG" ./.dvhub-release.json 2>/dev/null || tar -xzOf "$NPKG" .dvhub-release.json) ; NV=$(echo "$NV" | python3 -I -c 'import json,sys; print(json.load(sys.stdin)["version"])')
echo "== Box: 1.0.x $NV, 1.1 $RV"
# Wegwerf-Schlüssel, Index für den Kanal dev (Format des Helfers), Paket-Signatur im dev-Namensraum.
# P19_KEY: derselbe Wegwerf-Schlüssel, dessen Zeile das 1.1-Paket als release-keys/allowed_signers mitbringt
# (build-release.sh --allowed-signers) – sonst übernimmt die Box nach der Installation fremdes Vertrauen.
if [ -n "${P19_KEY:-}" ]; then cp "$P19_KEY" "$W/key"; cp "$P19_KEY.pub" "$W/key.pub"; else ssh-keygen -q -t ed25519 -N '' -C p19-TEST -f "$W/key"; fi
mkdir -p "$W/pub/channels" "$W/pub/p"; cp "$RPKG" "$W/pub/p/"; ssh-keygen -q -Y sign -f "$W/key" -n dvhub-release-dev "$W/pub/p/${RPKG##*/}" 2>/dev/null
python3 -I - "$W/pub" "$RV" "$RPKG" <<'PY'
import hashlib, json, os, sys
pub, v, pkg = sys.argv[1:4]; f = os.path.basename(pkg); b = open(pkg, "rb").read()
idx = {"format": 1, "channel": "dev", "latest": v, "releases": [{"version": v, "tag": None, "git_sha": "0"*40, "date": "2026-12-08T00:00:00Z", "node_engine": "",
       "artifacts": {"arm64": {"url": f"../p/{f}", "sha256": hashlib.sha256(b).hexdigest(), "size": len(b), "sig": f"../p/{f}.sig"}}}]}
json.dump(idx, open(os.path.join(pub, "channels", "index-dev-v2.json"), "w"), indent=2)
PY
ssh-keygen -q -Y sign -f "$W/key" -n dvhub-release-index-dev "$W/pub/channels/index-dev-v2.json" 2>/dev/null
echo "dvhub-release namespaces=\"dvhub-release,dvhub-release-index,dvhub-release-dev,dvhub-release-index-dev\" $(cat "$W/key.pub")" > "$W/allowed_signers"
docker rm -f "$C" >/dev/null 2>&1
docker run -d --name "$C" --network none --privileged --cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw --tmpfs /run --tmpfs /run/lock \
  --memory=1g "$IMG" >/dev/null || exit 9
warte 60 sh -c "docker exec $C systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'" >/dev/null || { no "systemd startet nicht"; docker logs "$C" | tail; exit 1; }
docker cp -q "$NPKG" "$C:/root/node.tar.gz"; docker cp -q "$W/pub" "$C:/root/pub"; docker cp -q "$W/allowed_signers" "$C:/root/allowed_signers"
# 1.0.13 wie install.sh/dvhub-release es hinterlassen (Paket-Layout, Helfer, Vertrauen, Unit).
ex bash -euc '
  useradd -r -m -d /var/lib/dvhub -s /usr/sbin/nologin dvhub
  mkdir -p /opt/dvhub/releases/'"$NV"' /etc/dvhub /var/lib/dvhub-release /etc/dvhub-release
  tar -xzf /root/node.tar.gz -C /opt/dvhub/releases/'"$NV"' --no-same-owner && chown -R 0:0 /opt/dvhub/releases
  ln -s releases/'"$NV"' /opt/dvhub/current
  for n in $(ls /opt/dvhub/current); do ln -s current/$n /opt/dvhub/$n; done
  printf "{\"httpPort\":8080,\"apiToken\":\"%s\",\"telemetry\":{\"enabled\":false}}\n" "$(od -An -N24 -tx1 /dev/urandom | tr -d " \n")" > /etc/dvhub/config.json
  chown -R dvhub:dvhub /etc/dvhub; chmod 0640 /etc/dvhub/config.json
  cp /root/allowed_signers /etc/dvhub-release/allowed_signers
  printf "base_url=http://127.0.0.1:31980\nhealth_timeout_s=120\npost_update_timeout_s=60\n" > /etc/dvhub-release/release.conf
  mkdir -p /usr/local/libexec
  sed -e "s|^INSTALL_DIR=\"@INSTALL_DIR@\"\$|INSTALL_DIR=\"/opt/dvhub\"|" -e "s|^CONFIG_DIR=\"@CONFIG_DIR@\"\$|CONFIG_DIR=\"/etc/dvhub\"|" \
      -e "s|^SERVICE_USER=\"@SERVICE_USER@\"\$|SERVICE_USER=\"dvhub\"|" -e "s|^SERVICE_NAME=\"@SERVICE_NAME@\"\$|SERVICE_NAME=\"dvhub\"|" \
      -e "s|^INSTALLED=\"@INSTALLED@\"\$|INSTALLED=\"1\"|" /opt/dvhub/dvhub-release.cjs > /usr/local/libexec/dvhub-release 2>/dev/null \
    || { mkdir -p /usr/local/libexec; sed -e "s|@INSTALL_DIR@|/opt/dvhub|;s|@CONFIG_DIR@|/etc/dvhub|;s|@SERVICE_USER@|dvhub|;s|@SERVICE_NAME@|dvhub|;s|^INSTALLED=\"@INSTALLED@\"|INSTALLED=\"1\"|" /opt/dvhub/dvhub-release.cjs > /usr/local/libexec/dvhub-release; }
  chmod 0755 /usr/local/libexec/dvhub-release
  cat > /etc/systemd/system/dvhub.service <<U
[Unit]
Description=DVhub
After=network.target
[Service]
Type=simple
User=dvhub
WorkingDirectory=/opt/dvhub/dvhub
ExecStart=/usr/bin/node /opt/dvhub/dvhub/server.js
Environment=NODE_ENV=production
Environment=DV_APP_CONFIG=/etc/dvhub/config.json
Environment=DV_DATA_DIR=/var/lib/dvhub
Restart=always
RestartSec=2
TimeoutStopSec=90
[Install]
WantedBy=multi-user.target
U
  cat > /etc/systemd/system/p19-paketquelle.service <<U
[Service]
ExecStart=/usr/bin/python3 -m http.server 31980 --bind 127.0.0.1 --directory /root/pub
U
  systemctl daemon-reload; systemctl enable -q --now dvhub p19-paketquelle' || { no "Box einrichten"; exit 1; }
hv() { ex sh -c 'curl -fsS http://127.0.0.1:8080/health 2>/dev/null || node -e "fetch(\"http://127.0.0.1:8080/health\").then(r=>r.text()).then(t=>console.log(t)).catch(()=>process.exit(1))"' | python3 -I -c 'import json,sys; print(json.load(sys.stdin).get("version",""))'; }
ist() { [ "$(hv 2>/dev/null | sed 's/^v//; s/+.*//')" = "$1" ]; }
was() { ex sh -c 'p=$(systemctl show -p MainPID --value dvhub); tr "\0" " " < /proc/$p/cmdline'; }
job() { # <aktion…> — Auftrag starten und auf das Ende warten
  ex /usr/local/libexec/dvhub-release "$@" >"$W/start.json" 2>&1 || { echo "     Start: $(cat "$W/start.json" | tail -3)"; return 1; }
  local i; sleep 2; for i in $(seq 1 300); do ex /usr/local/libexec/dvhub-release status > "$W/st.json" 2>/dev/null
    python3 -I -c 'import json,sys; s=json.load(open(sys.argv[1])); sys.exit(0 if not s.get("running") and (s.get("status") or {}).get("state") not in (None, "running", "queued") else 1)' "$W/st.json" 2>/dev/null && break; sleep 1; done
  python3 -I -c 'import json,sys; s=(json.load(open(sys.argv[1])).get("status") or {}); print("     Auftrag:", s.get("job"), s.get("state"), s.get("result"), (s.get("message") or "")[:200])' "$W/st.json"
  python3 -I -c 'import json,sys; s=(json.load(open(sys.argv[1])).get("status") or {}); sys.exit(0 if s.get("state") == "ok" else 1)' "$W/st.json" || { python3 -I -c 'import json,sys; [print("       ", l) for l in ((json.load(open(sys.argv[1])).get("status") or {}).get("log") or [])[-12:]]' "$W/st.json"; return 1; }
}
# Geräte-ID: darf sich nie ändern, sobald es sie gibt (anlegen darf jede Version; 1.0.13 legt sie spät an).
idp() { local n; n=$(ex cat /var/lib/dvhub/appliance-id 2>/dev/null)
  if [ -z "$ID" ]; then ID=$n; echo "     (Geräte-ID $([ -n "$n" ] && echo "jetzt angelegt" || echo "noch nicht angelegt"))"
  elif [ "$n" = "$ID" ]; then ok "Geräte-ID gleich"; else no "Geräte-ID geändert"; fi; }
echo "== 1 1.0.13 läuft"; warte 90 ist "$NV" && ok "1.0.13 gesund ($(hv))" || { no "1.0.13 startet nicht"; ex journalctl -u dvhub --no-pager | tail -20; }
warte 90 ex test -s /var/lib/dvhub/appliance-id >/dev/null || echo "     (1.0.13 hat noch keine appliance-id angelegt)"; ID=$(ex cat /var/lib/dvhub/appliance-id 2>/dev/null); CF=$(ex sha256sum /etc/dvhub/config.json | cut -c1-64)
echo "     Prozess: $(was | cut -c1-80); appliance-id: $([ -n "$ID" ] && echo ja || echo nein)"
echo "== 2 dvhub-release install $RV dev"; job install "$RV" dev && ok "Auftrag ok" || no "Auftrag nicht ok"
ist "$RV" && ok "1.1 gesund ($(hv))" || no "1.1 nicht gesund"
was | grep -q "/opt/dvhub/current/bin/dvhub serve" && ok "es läuft dvhub serve (Rust)" || no "Prozess: $(was)"
ex test -f /etc/systemd/system/dvhub.service.d/50-dvhub-start.conf && ok "Drop-in gesetzt" || no "Drop-in fehlt"
idp
echo "== 3 dvhub-release rollback"; job rollback && ok "Rückweg ok" || no "Rückweg nicht ok"
ist "$NV" && ok "1.0.13 wieder gesund ($(hv))" || no "1.0.13 nach dem Rückweg nicht gesund"
was | grep -qE "node /opt/dvhub/(current/)?dvhub/server.js" && ok "es läuft wieder Node ($(was | cut -c1-60))" || no "Prozess: $(was)"
echo "     Unit nach dem Rückweg: ExecStart=$(ex sh -c "sed -n 's/^ExecStart=//p' /etc/systemd/system/dvhub.service" | tr '\n' ' '), Drop-ins: $(ex ls /etc/systemd/system/dvhub.service.d 2>/dev/null | tr '\n' ' ')"
idp
ex sh -c 'ls /etc/dvhub' | grep -qiE 'broken|kaputt' && no "kaputte Config" || ok "Config ohne Sicherungskopie"
echo "== 4 Neustart der Box (1.0.13 bleibt, Drop-in stört nicht)"; ex systemctl restart dvhub; warte 90 ist "$NV" && ok "1.0.13 nach Neustart" || no "1.0.13 nach Neustart nicht gesund"
idp
echo "== 5 install erneut"; job install "$RV" dev && ist "$RV" && ok "1.1 wieder installiert und gesund" || no "zweite Installation"
idp
ex /usr/local/libexec/dvhub-release status | head -c 400 | sed 's/^/     /'; echo
docker rm -f "$C" >/dev/null; ende
