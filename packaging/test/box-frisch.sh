#!/bin/bash
# box-frisch.sh <rust-paket-ordner> — frische native Installation von 1.1 mit packaging/install.sh auf einer leeren
# Debian-Box (systemd, PostgreSQL 15 aus Debian, KEIN Node, kein 1.0.x-Vorstand). Prüft Signatur-Ablehnung,
# Einrichtung (Benutzer, Rechte, Datenbank, schreibarme PostgreSQL-Einstellungen), Gesundheit mit Aufzeichnung,
# „nur lesend“, Wiederholung ohne Änderung, DB-Neustart, harten Box-Absturz. Ohne Netz, Wegwerf-Schlüssel.
# Umgebung: NAME (Container), INSTALL_SH (anderes install.sh, für Mutationen), BOX_IMAGE.
set -u
. "$(dirname "$0")/../../docker/energylink/test/lib.sh"
RDIR=$1; C=${NAME:-dvhub-rs-p19-boxfrisch} V=dvhub-rs-p19-boxfrisch-unbenutzt; IMG=${BOX_IMAGE:-dvhub-rs-p19-boxfrisch:2}
HIER=$(cd "$(dirname "$0")/.." && pwd); INSTALL_SH=${INSTALL_SH:-$HIER/install.sh}  # INSTALL_SH: Mutationsprobe
W=$(mktemp -d "${P19_TMP:-${TMPDIR:-/tmp}}/p19-frisch.XXXXXX"); trap 'rm -rf "$W"; docker rm -f "$C" >/dev/null 2>&1' EXIT
RV=$(cat "$RDIR/VERSION"); RPKG="$RDIR/dvhub-$RV-arm64.tar.gz"
echo "== Box frisch: 1.1 $RV"
# P19_KEY: derselbe Wegwerf-Schlüssel, dessen Zeile das Paket als release-keys/allowed_signers mitbringt (build-release.sh
# --allowed-signers); nach einem Update übernimmt dvhub-release den Anker aus dem neuen Paket – ohne P19_KEY würde der
# Teil „Update“ an fremdem Vertrauen scheitern.
if [ -n "${P19_KEY:-}" ]; then cp "$P19_KEY" "$W/key"; cp "$P19_KEY.pub" "$W/key.pub"; else ssh-keygen -q -t ed25519 -N '' -C p19-TEST -f "$W/key"; fi
ssh-keygen -q -t ed25519 -N "" -C p19-FREMD -f "$W/fremd"
cp "$RPKG" "$W/p.tar.gz"; ssh-keygen -q -Y sign -f "$W/key" -n dvhub-release-dev "$W/p.tar.gz" 2>/dev/null
echo "dvhub-release namespaces=\"dvhub-release,dvhub-release-dev,dvhub-release-index,dvhub-release-index-dev\" $(cat "$W/key.pub")" > "$W/allowed_signers"
cp "$RPKG" "$W/f.tar.gz"; ssh-keygen -q -Y sign -f "$W/fremd" -n dvhub-release-dev "$W/f.tar.gz" 2>/dev/null
docker rm -f "$C" >/dev/null 2>&1
docker run -d --name "$C" --network none --privileged --cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw --tmpfs /run --tmpfs /run/lock \
  --memory=1g "$IMG" >/dev/null || exit 9
warte 60 sh -c "docker exec $C systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'" >/dev/null || { no "systemd startet nicht"; exit 1; }
for f in p.tar.gz p.tar.gz.sig f.tar.gz f.tar.gz.sig allowed_signers; do docker cp -q "$W/$f" "$C:/root/$f"; done
docker cp -q "$INSTALL_SH" "$C:/root/install.sh"
ex sh -c '! command -v node && ! command -v python3 && ! command -v jq && ! command -v curl' >/dev/null && ok "Box ohne Node, Python, jq, curl" || no "Box hat Node/Python/jq/curl"
hz() { ex bash -c 'exec 3<>/dev/tcp/127.0.0.1/8080 || exit 1; printf "GET /healthz HTTP/1.0\r\nHost: x\r\n\r\n" >&3; timeout 5 cat <&3' 2>/dev/null; }
gesund() { hz | head -n 1 | grep -q " 200"; }
speichert() { hz | grep -q '"store":true'; }
psq() { ex runuser -u postgres -- psql -XAtq "$@"; }
mpid() { ex systemctl show -p MainPID --value dvhub; }
echo "== 1 Ablehnung"
ex bash /root/install.sh /root/p.tar.gz >"$W/a.txt" 2>&1 && no "ohne Schlüssel/--unsigniert installiert" || ok "ohne --allowed-signers abgelehnt"
ex bash /root/install.sh /root/f.tar.gz --allowed-signers /root/allowed_signers >"$W/b.txt" 2>&1 && no "fremde Signatur angenommen" || ok "fremde Signatur abgelehnt ($(grep -o 'Signatur ungültig' "$W/b.txt" | head -1))"
ex test ! -e /opt/dvhub/current && ex sh -c '! id dvhub' >/dev/null 2>&1 && ok "nach Ablehnung nichts angelegt" || no "nach Ablehnung schon etwas angelegt"
# Paket-Installation (apt) erst nach der Signaturprüfung: in install.sh steht apt-get install hinter "Signatur gültig".
ex awk '/apt-get install -y --no-install-recommends \$FEHLEN/{a=NR} /log "Signatur gültig"/{s=NR} END{exit !(a>s && s>0)}' /root/install.sh && ok "apt-Installation erst nach der Signaturprüfung" || no "apt-Installation vor der Signaturprüfung"
echo "== 2 Installation"
ex bash /root/install.sh /root/p.tar.gz --allowed-signers /root/allowed_signers >"$W/i.txt" 2>&1 && ok "install.sh ok" || { no "install.sh"; tail -25 "$W/i.txt"; }
sed 's/^/     /' "$W/i.txt" | grep -v '^     *$' | head -20
gesund && ok "gesund (/healthz 200)" || no "nicht gesund"
warte 60 speichert >/dev/null && ok "Aufzeichnung an (store:true)" || no "store nicht true"
p=$(mpid); ex sh -c "tr '\0' ' ' < /proc/$p/cmdline" | grep -q "^/opt/dvhub/current/bin/dvhub serve" && ok "läuft dvhub serve (Rust)" || no "Prozess falsch"
[ "$(ex stat -c %U /proc/$p)" = dvhub ] && ok "läuft als dvhub" || no "läuft nicht als dvhub"
ex sh -c "tr '\0' '\n' < /proc/$p/environ" | grep -q '^DVHUB_READ_ONLY=1' && no "Dienst läuft nur lesend" || ok "steuert wie 1.0.x (kein DVHUB_READ_ONLY)"
[ "$(ex stat -c '%a %U' /etc/dvhub/config.json)" = "600 dvhub" ] && ok "Config 0600 dvhub" || no "Config-Rechte $(ex stat -c '%a %U' /etc/dvhub/config.json)"
[ "$(ex stat -c '%U' /opt/dvhub/current/bin/dvhub)" = root ] && ex sh -c '! runuser -u dvhub -- test -w /opt/dvhub/current/bin/dvhub' && ok "Programm gehört root, für dvhub nicht schreibbar" || no "Programm-Rechte"
[ "$(ex readlink /opt/dvhub/current)" = "releases/$RV" ] && ok "current → releases/$RV" || no "current falsch"
[ "$(psq -d dvhub -c "select count(*) from information_schema.tables where table_name='timeseries_samples'")" = 1 ] && ok "Tabellen in der Datenbank dvhub" || no "keine Tabellen"
[ "$(psq -c 'show checkpoint_timeout')" = 1h ] && [ "$(psq -c 'show synchronous_commit')" = off ] && [ "$(psq -c 'show max_wal_size')" = 128MB ] && ok "PostgreSQL schreibarm (60 min, off, 128MB)" || no "Schreib-Einstellungen fehlen"
echo "== 3 Wiederholung (gleiches Paket)"
P0=$(mpid); K0=$(ex sha256sum /etc/dvhub/config.json /etc/systemd/system/dvhub.service | cut -c1-64 | tr '\n' ' ')
ex bash /root/install.sh /root/p.tar.gz --allowed-signers /root/allowed_signers >"$W/i2.txt" 2>&1 && ok "zweiter Lauf ok" || no "zweiter Lauf"
[ "$(mpid)" = "$P0" ] && ok "kein Neustart" || no "Dienst neu gestartet"
[ "$(ex sha256sum /etc/dvhub/config.json /etc/systemd/system/dvhub.service | cut -c1-64 | tr '\n' ' ')" = "$K0" ] && ok "Config und Unit unverändert" || no "Config/Unit geändert"
# Der Dienst muss Konfig speichern (/etc beschreibbar), über sudo hochschalten (kein NoNewPrivileges) und die
# Dienst-Aktionen freigeschaltet haben (sonst 403 beim Update-Knopf) – wie die Unit des Node-Installers.
U=$(ex cat /etc/systemd/system/dvhub.service)
printf '%s\n' "$U" | grep -qE '^(ProtectSystem=(full|strict)|NoNewPrivileges=yes)' && no "Unit sperrt /etc oder sudo (ProtectSystem/NoNewPrivileges)" || ok "Unit ohne ProtectSystem/NoNewPrivileges"
for e in DV_ENABLE_SERVICE_ACTIONS=1 DV_SERVICE_NAME=dvhub.service DV_SERVICE_USE_SUDO=1; do
  printf '%s\n' "$U" | grep -qx "Environment=$e" && ok "Unit setzt $e" || no "Unit setzt $e nicht"
done
grep -q "liegt schon da" "$W/i2.txt" && ! grep -q "neu gestartet" "$W/i2.txt" && ok "nichts neu ausgepackt, PostgreSQL nicht neu gestartet" || no "zweiter Lauf schreibt"
echo "== 4 PostgreSQL-Neustart"
ex systemctl restart postgresql; warte 60 speichert >/dev/null && ok "Aufzeichnung nach DB-Neustart wieder an" || no "store nach DB-Neustart"
echo "== 5 harter Absturz der Box (docker kill) und Neustart"
ex sync; docker kill "$C" >/dev/null; docker start "$C" >/dev/null
warte 90 sh -c "docker exec $C systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'" >/dev/null
warte 90 gesund >/dev/null && ok "nach dem Absturz gesund (Dienst startet von selbst)" || no "nach dem Absturz nicht gesund"
warte 60 speichert >/dev/null && ok "Aufzeichnung nach dem Absturz" || no "store nach dem Absturz"
echo "     Ports: $(ports | tr '\n' ' ')"
# ── P19-10: Box-Ausstattung wie der Node-Installer: Update-Knopf (dvhub-release), VPN-Hilfe, Fern-Support ──────────────
echo "== 6 Ausstattung nach der Installation"
L=/usr/local/libexec
for h in dvhub-release dvhub-vpn dvhub-modbus-redirect dvhub-ipsec-link dvhub-apt dvhub-setcap dvhub-start; do
  [ "$(ex stat -c '%U:%G %a' $L/$h 2>/dev/null)" = "root:root 755" ] && ok "$h root:root 0755" || no "$h fehlt oder falsche Rechte ($(ex stat -c '%U:%G %a' $L/$h 2>&1))"
done
ex sh -c "head -n 1 $L/dvhub-release | grep -q bash && ! grep -q '@INSTALLED@\"\$' $L/dvhub-release" && ok "dvhub-release ist das bash-Skript mit eingetragenen Werten" || no "dvhub-release falsch"
[ "$(ex stat -c '%U %a' /etc/sudoers.d/dvhub-service-actions 2>/dev/null)" = "root 440" ] && ex visudo -cf /etc/sudoers.d/dvhub-service-actions >/dev/null && ok "sudoers-Datei root 0440, visudo ok" || no "sudoers fehlt/ungültig"
for r in "dvhub-release check \*" "dvhub-release install \*" "dvhub-release rollback" "dvhub-release status" "dvhub-vpn openvpn up \*" "dvhub-vpn wireguard status" "start dvhub-support-tunnel.service" "stop dvhub-support-tunnel.service" "restart dvhub.service"; do
  ex grep -q "NOPASSWD: .*$r\$" /etc/sudoers.d/dvhub-service-actions && ok "sudoers-Regel: $r" || no "sudoers-Regel fehlt: $r"
done
ex sh -c 'runuser -u dvhub -- sudo -n /bin/true' >/dev/null 2>&1 && no "dvhub darf beliebig sudo" || ok "dvhub darf nicht beliebig sudo (nur die festen Regeln)"
[ "$(ex stat -c '%U %a' /etc/dvhub-release/allowed_signers 2>/dev/null)" = "root 644" ] && ok "Vertrauensanker /etc/dvhub-release/allowed_signers (root, 0644)" || no "Vertrauensanker fehlt"
ex grep -qF "$(cut -d' ' -f1,2 "$W/key.pub")" /etc/dvhub-release/allowed_signers && ok "Anker enthält den Schlüssel des Pakets" || no "Anker ohne Paketschlüssel"
echo "== 7 Fern-Support ohne Freigabe"
ex test -f /var/lib/dvhub/support/relay_id_ed25519 && [ "$(ex stat -c %a /var/lib/dvhub/support/relay_id_ed25519)" = 600 ] && ok "Relay-Schlüssel da (0600)" || no "Relay-Schlüssel fehlt"
ex test -f /var/lib/dvhub/support/relay.json && ex test -f /var/lib/dvhub/support/known_hosts && ok "relay.json und known_hosts da" || no "relay.json/known_hosts fehlen"
ex grep -q 'ExecStart=/usr/bin/bash /opt/dvhub/current/dvhub-support-tunnel.sh --service' /etc/systemd/system/dvhub-support-tunnel.service && ok "Tunnel-Unit dvhub-support-tunnel.service eingerichtet" || no "Tunnel-Unit fehlt"
[ "$(ex systemctl is-active dvhub-support-tunnel.service)" = inactive ] && ok "Tunnel ohne Freigabe zu (Unit inaktiv)" || no "Tunnel-Unit aktiv ($(ex systemctl is-active dvhub-support-tunnel.service))"
ex sh -c 'id dvhub-support && [ "$(stat -c %a /home/dvhub-support/.ssh/authorized_keys)" = 600 ] && grep -q "dvhub-support$" /home/dvhub-support/.ssh/authorized_keys' >/dev/null 2>&1 && ok "Login-Benutzer dvhub-support mit Support-Schlüssel (0600)" || no "dvhub-support fehlt"
ex sh -c 'id -nG dvhub-support | tr " " "\n" | grep -qx sudo; grep -rqE "^dvhub-support[[:space:]]|^%dvhub[[:space:]]" /etc/sudoers /etc/sudoers.d' && no "dvhub-support hat sudo" || ok "dvhub-support ohne sudo"
ex test -e /var/lib/dvhub/support/tunnel.json -o -e /run/dvhub-support/tunnel.json && no "Tunnel-Auftrag ohne Freigabe vorhanden" || ok "kein Tunnel-Auftrag ohne Freigabe"
ex sh -c 'echo "127.0.0.1 $(hostname)" >> /etc/hosts'
ex sh -c 'ls /proc/[0-9]*/cmdline 2>/dev/null | while read f; do tr "\0" " " < $f; echo; done | grep -E "[a]utossh|[s]sh .*-R " ' >/dev/null && no "ein Tunnelprozess läuft ohne Freigabe" || ok "kein Tunnelprozess"
echo "== 8 VPN-Hilfe über die sudoers-Regeln (ohne echte Verbindung)"
ex runuser -u dvhub -- sudo -n $L/dvhub-vpn openvpn status >"$W/v1.txt" 2>&1; rc=$?
{ [ $rc -le 3 ] && ! grep -qE 'password is required|not allowed|may not run' "$W/v1.txt"; } && ok "dvhub-vpn openvpn status über sudo erreichbar (Exit $rc, nichts läuft)" || no "dvhub-vpn nicht erreichbar: $(head -c 200 "$W/v1.txt")"
ex runuser -u dvhub -- sudo -n $L/dvhub-vpn wireguard up gibtsnicht >"$W/v2.txt" 2>&1; rc=$?
{ [ $rc -ne 0 ] && ! grep -qE 'password is required|not allowed|may not run' "$W/v2.txt"; } && ok "dvhub-vpn wireguard up lehnt ein fehlendes Profil selbst ab (Exit $rc)" || no "dvhub-vpn up: $(head -c 200 "$W/v2.txt")"
ex runuser -u dvhub -- sudo -n $L/dvhub-vpn openvpn up '../etc/passwd' >"$W/v3.txt" 2>&1 && no "dvhub-vpn nahm einen Pfad als Profil" || ok "dvhub-vpn lehnt einen Pfad als Profilnamen ab"
ex runuser -u dvhub -- sudo -n /usr/bin/systemctl start dvhub-support-tunnel.service >"$W/v4.txt" 2>&1; grep -qE 'password is required|not allowed|may not run' "$W/v4.txt" && no "Tunnel-Unit nicht per sudo startbar" || ok "Tunnel-Unit per sudo-Regel startbar"
ex runuser -u dvhub -- sudo -n /usr/bin/systemctl stop dvhub-support-tunnel.service >/dev/null 2>&1; sleep 1
[ "$(ex systemctl is-active dvhub-support-tunnel.service)" != active ] && ok "Tunnel-Unit nach Stopp nicht aktiv" || no "Tunnel-Unit bleibt aktiv"

# Gegenprobe (Mutation): MUTANT=sig|alt|manifest verändert die installierte dvhub-release-Kopie; die jeweilige Prüfung muss rot werden.
case "${MUTANT:-}" in
  sig) ex sed -i 's/if ssh-keygen -Y verify -f "\$ALLOWED".*; then echo/if true; then echo/' $L/dvhub-release ;;
  manifest) ex sed -i 's/^verify_tree() {.*/verify_tree() { return 0; }\nverify_tree_orig() {/' $L/dvhub-release ;;
esac
echo "== 9 Update über den Weg der Oberfläche (sudo dvhub-release als Dienstbenutzer)"
vplus() {
  # Bei RCs die laufende Nummer erhöhen, bei dev den Zeitstempel vor dem Commit.
  case "$1" in
    *-rc.*) printf '%s.%s\n' "${1%.*}" "$((${1##*.} + 1))" ;;
    *) printf '%s' "$1" | awk -F. '{ n=split($0,a,"."); a[n-1]=a[n-1]+1; s=a[1]; for(i=2;i<=n;i++) s=s "." a[i]; print s }' ;;
  esac
}
RV2=$(vplus "$RV"); RV3=$(vplus "$RV2")
mkdir -p "$W/pub/channels" "$W/pub/p"
python3 -I - "$RPKG" "$W/pub/p" "$RV" "$RV2" "$W/pub" "$RV3" <<'PY'
import hashlib, io, json, os, re, sys, tarfile
pkg, outd, v1, v2, pub, v3 = sys.argv[1:7]
nm = lambda m: m.name[2:] if m.name.startswith("./") else m.name
def umpacken(src, dst, ver, bad_file=None, kaputt=False):
    tin = tarfile.open(src, "r:gz"); buf = io.BytesIO(); tout = tarfile.open(fileobj=buf, mode="w:gz")
    mem = [(m, tin.extractfile(m).read() if m.isfile() else None) for m in tin.getmembers()]
    neu = {}
    for m, d in mem:
        if nm(m) == ".dvhub-release.json":
            d = d.decode().replace(v1, ver).encode()
        if bad_file and nm(m) == bad_file and d: d = d + b"x"
        if kaputt and nm(m) == "bin/dvhub": d = b"#!/bin/sh\nexit 1\n"
        neu[nm(m)] = d
    if kaputt:   # Manifest passt zur kaputten Datei: Signatur und Prüfung bestehen, nur der Start scheitert
        mf = json.loads(neu[".dvhub-release.json"])
        for e in mf["files"]:
            if e["path"] == "bin/dvhub": e["sha256"] = hashlib.sha256(neu["bin/dvhub"]).hexdigest(); e["size"] = len(neu["bin/dvhub"])
        neu[".dvhub-release.json"] = (json.dumps(mf, indent=2) + "\n").encode()
    for m, _ in mem:
        d = neu[nm(m)]
        if d is not None: m.size = len(d)
        tout.addfile(m, io.BytesIO(d) if d is not None else None)
    tout.close(); open(dst, "wb").write(buf.getvalue())
umpacken(pkg, f"{outd}/dvhub-{v2}-arm64.tar.gz", v2)
umpacken(pkg, f"{outd}/dvhub-{v3}-arm64.tar.gz", v3, kaputt=True)   # neuer Stand startet nicht, Paket ist sonst gültig
umpacken(pkg, f"{outd}/dvhub-{v2}-arm64.tar.gz.bad", v2, bad_file="bin/dvhub")   # Datei weicht vom Manifest ab
import shutil; shutil.copy(pkg, f"{outd}/dvhub-{v1}-arm64.tar.gz")
PY
mkdir -p "$W/sig"
sig() { # <datei> <schlüssel> <namensraum>
  cp "$1" "$W/sig/x"; ssh-keygen -q -Y sign -f "$2" -n "$3" "$W/sig/x" 2>/dev/null; mv "$W/sig/x.sig" "$1.sig"; rm -f "$W/sig/x"; }
index() { # <schlüssel> [mit-ungültigem-v2: ja] schreibt Index + Signatur
  python3 -I - "$W/pub" "$RV" "$RV2" "${2:-}" "$RV3" <<'PY'
import hashlib, json, os, sys
pub, v1, v2, bad, v3 = sys.argv[1:6]
def art(v, f):
    b = open(f"{pub}/p/{f}", "rb").read()
    return {"url": f"../p/{f}", "sha256": hashlib.sha256(b).hexdigest(), "size": len(b), "sig": f"../p/{f}.sig"}
rel = lambda v, ch: {"version": v, "tag": None, "git_sha": "0"*40, "date": "2026-12-13T00:00:00Z", "node_engine": "", "changes": ch,
      "artifacts": {"arm64": art(v, f"dvhub-{v}-arm64.tar.gz" + (".bad" if bad == "bad" and v == v2 else ""))}}
rl = [rel(v2, ["zweites Paket (Test)"]), rel(v1, [])]
if bad == "v3": rl.insert(0, rel(v3, ["drittes Paket, startet nicht (Test)"]))
idx = {"format": 1, "channel": "dev", "latest": v3 if bad == "v3" else v2, "releases": rl}
json.dump(idx, open(f"{pub}/channels/index-dev-v2.json", "w"), indent=2)
PY
  rm -f "$W/pub/channels/index-dev-v2.json.sig"; ssh-keygen -q -Y sign -f "$1" -n dvhub-release-index-dev "$W/pub/channels/index-dev-v2.json" 2>/dev/null; }
sig "$W/pub/p/dvhub-$RV2-arm64.tar.gz" "$W/key" dvhub-release-dev
sig "$W/pub/p/dvhub-$RV-arm64.tar.gz" "$W/key" dvhub-release-dev
sig "$W/pub/p/dvhub-$RV3-arm64.tar.gz" "$W/key" dvhub-release-dev
sig "$W/pub/p/dvhub-$RV2-arm64.tar.gz.bad" "$W/key" dvhub-release-dev
index "$W/key"
# Paketquelle: zweiter Container im Netz der Box (127.0.0.1:31980), Box selbst ohne Netz nach außen
docker rm -f "$C-quelle" >/dev/null 2>&1
docker run -d --name "$C-quelle" --network "container:$C" -v "$W/pub:/pub:ro" --entrypoint python3 "${QUELLE_IMAGE:-dvhub-rs-p19-box:1}" -m http.server 31980 --bind 127.0.0.1 --directory /pub >/dev/null || { no "Paketquelle startet nicht"; ende; }
trap 'rm -rf "$W"; docker rm -f "$C" "$C-quelle" >/dev/null 2>&1' EXIT
ex sh -c 'printf "base_url=http://127.0.0.1:31980\nhealth_timeout_s=120\npost_update_timeout_s=60\n" > /etc/dvhub-release/release.conf'
sudo_dv() { ex runuser -u dvhub -- sudo -n "$L/dvhub-release" "$@"; }
job() { # <aktion…> — als dvhub per sudo starten, auf das Ende warten; Rückgabe 0 nur bei state ok
  sudo_dv "$@" >"$W/start.json" 2>&1 || { echo "     Start: $(tail -n 3 "$W/start.json")"; return 1; }
  local i st; sleep 2
  for i in $(seq 1 240); do st=$(sudo_dv status 2>/dev/null | tr -d '\n'); case "$st" in *'"running":false'*) case "$st" in *'"state": "running"'*|*'"state": "queued"'*) ;; *) break;; esac;; esac; sleep 1; done
  echo "     Auftrag: $(printf '%s' "$st" | sed -n 's/.*"state": "\([a-z_]*\)".*"message": "\([^"]*\)".*/\1 — \2/p' | head -c 220)"
  case "$st" in *'"state": "ok"'*) return 0;; *) return 1;; esac
}
akt() { ex readlink /opt/dvhub/current; }
lab() { ex bash -c 'exec 3<>/dev/tcp/127.0.0.1/8080; printf "GET /health HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n" >&3; timeout 5 cat <&3' 2>/dev/null | sed -n 's/.*"version":"\([^"]*\)".*/\1/p' | head -n 1; }
sudo_dv check dev >"$W/chk.json" 2>&1; rc=$?
{ [ $rc = 0 ] && grep -q '"updateAvailable":true' "$W/chk.json" && grep -q "\"latest\":{\"version\":\"$RV2\"" "$W/chk.json"; } && ok "check dev: Update auf $RV2 gefunden" || no "check dev (Exit $rc): $(head -c 300 "$W/chk.json")"
grep -q 'zweites Paket (Test)' "$W/chk.json" && ok "check zeigt die Änderungen des neuen Stands" || no "check ohne Changelog"
echo "-- 9a falsche Signatur wird abgelehnt (Index von fremdem Schlüssel)"
index "$W/fremd"
sudo_dv check dev >"$W/chk2.json" 2>&1; rc=$?
{ [ $rc -ne 0 ] && grep -q 'Signatur ungültig' "$W/chk2.json"; } && ok "Index mit fremder Signatur abgelehnt (Exit $rc)" || no "fremder Index angenommen/anders abgelehnt (Exit $rc): $(head -c 200 "$W/chk2.json")"
job install latest dev >/dev/null 2>&1 && no "Update über fremd signierten Index lief durch" || ok "Update über fremd signierten Index scheitert"
[ "$(akt)" = "releases/$RV" ] && ok "current unverändert nach Ablehnung" || no "current nach Ablehnung: $(akt)"
echo "-- 9b falsche Signatur des Pakets (Index gültig)"
index "$W/key"; cp "$W/pub/p/dvhub-$RV2-arm64.tar.gz.sig" "$W/sig-gut"; sig "$W/pub/p/dvhub-$RV2-arm64.tar.gz" "$W/fremd" dvhub-release-dev
P1=$(mpid)
job install latest dev >/dev/null 2>&1 && no "Paket mit fremder Signatur installiert" || ok "Paket mit fremder Signatur abgelehnt"
[ "$(akt)" = "releases/$RV" ] && [ "$(mpid)" = "$P1" ] && ok "weder umgeschaltet noch neu gestartet" || no "Zustand nach Ablehnung: $(akt)"
ex test ! -e "/opt/dvhub/releases/$RV2" && ok "nichts ausgepackt/zurückgelassen" || no "releases/$RV2 liegt da"
sig "$W/pub/p/dvhub-$RV2-arm64.tar.gz" "$W/key" dvhub-release-dev
echo "-- 9c Datei weicht vom Manifest ab (gültig signiert)"
index "$W/key" bad
job install latest dev >/dev/null 2>&1 && no "manipuliertes Paket installiert" || ok "Paket mit Datei außerhalb des Manifests abgelehnt"
sudo_dv status 2>/dev/null | grep -q 'Prüfsumme weicht ab: bin/dvhub' && ok "Meldung nennt die Datei (bin/dvhub)" || no "Meldung ohne Befund: $(sudo_dv status 2>&1 | head -c 300)"
[ "$(akt)" = "releases/$RV" ] && ex test ! -e "/opt/dvhub/releases/$RV2" && ok "nichts umgeschaltet, nichts zurückgelassen" || no "Zustand nach manipuliertem Paket"
echo "-- 9d Update auf das zweite Paket"
index "$W/key"
job install latest dev && ok "Update-Auftrag ok" || no "Update-Auftrag gescheitert"
[ "$(akt)" = "releases/$RV2" ] && ok "current → releases/$RV2" || no "current: $(akt)"
[ "$(lab)" = "v$RV2" ] && ok "läuft $RV2 (Gesundheit meldet v$RV2)" || no "Gesundheit meldet '$(lab)'"
[ "$(mpid)" != "$P1" ] && gesund && warte 60 speichert >/dev/null && ok "neu gestartet, gesund, Aufzeichnung an" || no "nach dem Update nicht gesund"
ex test -e "/opt/dvhub/releases/$RV" && ok "vorige Version bleibt für den Rückweg liegen" || no "vorige Version fehlt"
sudo_dv status | grep -q "\"previous\":\"$RV\"" && ok "status: previous = $RV" || no "status ohne previous"
echo "-- 9e Sperre gegen ältere Stände"
# (das Update hat dvhub-release aus dem neuen Paket neu eingespielt; die Gegenprobe „alt“ greift darum erst hier)
[ "${MUTANT:-}" = alt ] && ex sed -i 's/\[ "\$(vcmp "\$target" "\$from")" = -1 \]/false/' $L/dvhub-release
job install "$RV" dev >/dev/null 2>&1 && AB=1 || AB=0
echo "     Auftrag: $(sudo_dv status | sed -n 's/.*"state": "\([a-z_]*\)".*"message": "\([^"]*\)".*/\1 — \2/p' | head -c 200)"
[ $AB = 0 ] && sudo_dv status | grep -q 'älter als' && ok "Abstieg per install abgelehnt („dafür gibt es rollback“)" || no "Abstieg nicht abgelehnt: $(sudo_dv status | head -c 300)"
[ "$(akt)" = "releases/$RV2" ] && ok "current bleibt $RV2" || no "current nach Abstiegsversuch: $(akt)"
echo "-- 9f Rückweg"
job rollback && ok "rollback-Auftrag ok" || no "rollback gescheitert"
[ "$(akt)" = "releases/$RV" ] && [ "$(lab)" = "v$RV" ] && gesund && ok "zurück auf $RV, gesund" || no "nach rollback: $(akt) / $(lab)"
echo "-- 9g neuer Stand startet nicht (Sabotage nur im neuen Stand) → automatisch zurück"
ex sh -c 'sed -i "s/^health_timeout_s=.*/health_timeout_s=20/" /etc/dvhub-release/release.conf'
index "$W/key" v3
job install latest dev >/dev/null 2>&1 && no "Stand, der nicht startet, als gesund durchgelassen" || ok "kranker Stand wird nicht als Erfolg gemeldet"
sudo_dv status | grep -q '"state": "rolled_back"' && ok "Status rolled_back" || no "Status nicht rolled_back: $(sudo_dv status | head -c 300)"
warte 60 gesund >/dev/null; [ "$(akt)" = "releases/$RV" ] && [ "$(lab)" = "v$RV" ] && ok "nach Fehlschlag wieder $RV (automatisch zurückgeschaltet, gesund)" || no "current nach Fehlschlag: $(akt)"
ex test ! -e "/opt/dvhub/releases/$RV3" && ok "kaputter Stand wieder entfernt" || no "releases/$RV3 liegt noch da"
echo "     Auftrag: $(sudo_dv status | sed -n 's/.*"state": "\([a-z_]*\)".*"message": "\([^"]*\)".*/\1 — \2/p' | head -c 220)"

echo "== 10 Stromausfall mitten im Update (Box hart beenden nach dem Umschalten)"
ex sh -c 'sed -i "s/^health_timeout_s=.*/health_timeout_s=30/; /^resume_delay_s=/d" /etc/dvhub-release/release.conf; echo resume_delay_s=5 >> /etc/dvhub-release/release.conf'
if [ "${MUTANT:-}" = bootless ]; then   # Gegenprobe: ohne boot-hook im post-update.sh des Standes
  ex sh -c "sed -i '/boot-hook/d' /opt/dvhub/releases/$RV/post-update.sh /opt/dvhub/releases/$RV2/post-update.sh"
fi
stromausfall() { # <ziel> <zurueck-auf>: current umschalten, Auftrag „install“ vermerken, Box hart beenden und neu starten
  ex sh -c "ln -sfn releases/$1 /opt/dvhub/current.neu && mv -T /opt/dvhub/current.neu /opt/dvhub/current"
  ex sh -c "sed -i 's/\"pending\": null/\"pending\": {\n    \"op\": \"install\",\n    \"version\": \"$1\",\n    \"previous\": \"$2\",\n    \"boot_id\": \"alt\",\n    \"at\": \"2026-12-13T00:00:00.000Z\"\n  }/' /var/lib/dvhub-release/state.json && grep -q '\"op\": \"install\"' /var/lib/dvhub-release/state.json && sync"
  ex rm -f /var/lib/dvhub-release/status.json   # damit „fertig“ nur den Auftrag nach dem Neustart sieht
  docker kill "$C" >/dev/null; docker start "$C" >/dev/null
  warte 90 sh -c "docker exec $C systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'" >/dev/null
  ex sh -c 'echo "127.0.0.1 $(hostname)" >> /etc/hosts'
}
fertig() { # wartet bis der Auftrag „resume“ abgeschlossen ist
  local i st; for i in $(seq 1 120); do st=$(sudo_dv status 2>/dev/null | tr -d '\n'); case "$st" in *'"job": "resume"'*) case "$st" in *'"state": "running"'*|*'"state": "queued"'*) ;; *) return 0;; esac;; esac; sleep 1; done; return 1; }
echo "-- 10a gesunder neuer Stand ($RV2): nach dem harten Ende bestätigt"
stromausfall "$RV2" "$RV"
if fertig; then ok "Auftrag resume lief nach dem Neustart"; else no "kein resume-Auftrag nach dem Neustart"; fi
echo "     Auftrag: $(sudo_dv status | sed -n 's/.*"state": "\([a-z_]*\)".*"message": "\([^"]*\)".*/\1 — \2/p' | head -c 220)"
[ "$(akt)" = "releases/$RV2" ] && warte 60 gesund >/dev/null && [ "$(lab)" = "v$RV2" ] && ok "$RV2 läuft gesund" || no "nach Stromausfall (gesund): $(akt) / $(lab)"
sudo_dv status | grep -q '"pending":false' && sudo_dv status | grep -q "\"previous\":\"$RV\"" && ok "bestätigt: pending zu, previous = $RV" || no "nicht bestätigt: $(sudo_dv status | head -c 200)"
ex grep -q "\"version\": \"$RV2\"" /var/lib/dvhub-release/state.json && ok "Verlauf nennt $RV2" || no "Verlauf ohne $RV2"
echo "-- 10b kaputter neuer Stand: nach dem harten Ende läuft der alte Stand wieder"
ex sh -c "printf '#!/bin/sh\nexit 1\n' > /opt/dvhub/releases/$RV/bin/dvhub; chmod 755 /opt/dvhub/releases/$RV/bin/dvhub"   # nur der „neue“ Stand ($RV) ist kaputt
stromausfall "$RV" "$RV2"
if fertig; then ok "Auftrag resume lief nach dem Neustart"; else no "kein resume-Auftrag nach dem Neustart"; fi
echo "     Auftrag: $(sudo_dv status | sed -n 's/.*"state": "\([a-z_]*\)".*"message": "\([^"]*\)".*/\1 — \2/p' | head -c 220)"
warte 60 gesund >/dev/null; [ "$(akt)" = "releases/$RV2" ] && [ "$(lab)" = "v$RV2" ] && ok "alter Stand $RV2 läuft wieder" || no "nach Stromausfall (kaputt): $(akt) / $(lab)"
sudo_dv status | grep -q '"state": "rolled_back"' && sudo_dv status | grep -q '"pending":false' && ok "Status rolled_back, pending zu" || no "Status: $(sudo_dv status | head -c 250)"
ende
