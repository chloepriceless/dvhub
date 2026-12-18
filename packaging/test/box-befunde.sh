#!/bin/bash
# box-befunde.sh <paket-ordner> — Nachweise zur Codex-Runde 14.12.2026 (voll-1.1/19-pakete.md) an der nativen Installation.
# Wegwerf-Box wie box-frisch.sh (Debian, systemd, PostgreSQL, kein Node/jq/python), ohne Internet, Signatur mit P19_KEY.
# Ein Paket des alten Stands zeigt die Fehler (ROT), eines des neuen nicht.
set -u
. "$(dirname "$0")/../../docker/energylink/test/lib.sh"
RDIR=$1; C=${NAME:-dvhub-rs-v-pakete-box} V=$C-unbenutzt; IMG=${BOX_IMAGE:-dvhub-rs-p19-boxfrisch:2}
W=$(mktemp -d "${P19_TMP:-${TMPDIR:-/tmp}}/p19-bef.XXXXXX"); trap 'rm -rf "$W"; [ -n "${BEHALTEN:-}" ] || { docker rm -f "$C"; docker network rm "$C"; } >/dev/null 2>&1' EXIT
RV=$(cat "$RDIR/VERSION"); K=${P19_KEY:?P19_KEY: Wegwerf-Schlüssel, mit dem das Paket gebaut wurde}
echo "== native Box, 1.1 $RV"
# Weitere Stände aus demselben Programm: v2 (gesund), v3 (startet nicht), v0 (älter, ohne Profil „eigenes“).
python3 -I - "$RDIR/dvhub-$RV-arm64.tar.gz" "$W" "$RV" <<'PY'
import hashlib, io, json, re, sys, tarfile
src, out, v1 = sys.argv[1:4]
nm = lambda m: m.name[2:] if m.name.startswith("./") else m.name
tin = tarfile.open(src, "r:gz"); mem = [(m, tin.extractfile(m).read() if m.isfile() else None) for m in tin.getmembers()]
def pack(ver, kaputt=False):
    neu = {nm(m): d for m, d in mem}
    mf = json.loads(neu[".dvhub-release.json"]); mf["version"] = ver
    if kaputt:
        neu["bin/dvhub"] = b"#!/bin/sh\nexit 1\n"
        for e in mf["files"]:
            if e["path"] == "bin/dvhub": e["sha256"] = hashlib.sha256(neu["bin/dvhub"]).hexdigest(); e["size"] = len(neu["bin/dvhub"])
    neu[".dvhub-release.json"] = (json.dumps(mf, indent=2) + "\n").encode()
    b = io.BytesIO()
    with tarfile.open(fileobj=b, mode="w:gz", compresslevel=1) as t:
        for m, _ in mem:
            d = neu[nm(m)]
            if d is not None: m.size = len(d)
            t.addfile(m, io.BytesIO(d) if d is not None else None)
    open(f"{out}/{ver}.tar.gz", "wb").write(b.getvalue()); return ver
a = v1.split("."); n = int(a[-2])
vs = [".".join(a[:-2] + [str(n + d), a[-1]]) for d in (1, 2, -1)]
pack(v1); pack(vs[0]); pack(vs[1], True); pack(vs[2]); open(f"{out}/namen", "w").write("\n".join(vs) + "\n")
PY
{ read -r V2; read -r V3; read -r V0; } < "$W/namen"
for v in "$RV" "$V2" "$V3" "$V0"; do ssh-keygen -q -Y sign -f "$K" -n dvhub-release-dev "$W/$v.tar.gz" 2>/dev/null; done
echo "dvhub-release namespaces=\"dvhub-release,dvhub-release-dev,dvhub-release-index,dvhub-release-index-dev\" $(cat "$K.pub")" > "$W/signers"
docker rm -f "$C" >/dev/null 2>&1
# Internes Netz ohne Weg nach draußen: der EEBUS-Helfer braucht eine Adresse für mDNS.
docker network create --internal "$C" >/dev/null 2>&1
docker run -d --name "$C" --network "$C" --privileged --cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw --tmpfs /run --tmpfs /run/lock --memory=1g "$IMG" >/dev/null || exit 9
warte 60 sh -c "docker exec $C systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'" >/dev/null || { no "systemd startet nicht"; exit 1; }
for v in "$RV" "$V2" "$V3" "$V0"; do docker cp -q "$W/$v.tar.gz" "$C:/root/"; docker cp -q "$W/$v.tar.gz.sig" "$C:/root/"; done; docker cp -q "$W/signers" "$C:/root/signers"
tar -xzOf "$W/$RV.tar.gz" install.sh > "$W/install.sh" 2>/dev/null || tar -xzOf "$W/$RV.tar.gz" ./install.sh > "$W/install.sh"; docker cp -q "$W/install.sh" "$C:/root/install.sh"
inst() { local v=$1; shift; ex bash /root/install.sh "/root/$v.tar.gz" --allowed-signers /root/signers "$@"; }
hz() { ex bash -c "exec 3<>/dev/tcp/127.0.0.1/8080 || exit 1; printf 'GET $1 HTTP/1.0\r\nHost: 127.0.0.1\r\nAuthorization: Bearer %s\r\n\r\n' \"\$(sed -n 's/.*\"apiToken\": *\"\([^\"]*\)\".*/\1/p' /etc/dvhub/config.json | head -1)\" >&3; timeout 8 cat <&3" 2>/dev/null; }
eebus_an() { hz /api/eebus/status | grep -q '"status":"running"'; }
gesund() { hz /healthz | head -n 1 | grep -q " 200"; }
mpid() { ex systemctl show -p MainPID --value dvhub; }
umg() { ex sh -c "tr '\0' '\n' < /proc/$(mpid)/environ"; }
akt() { ex readlink /opt/dvhub/current; }
pu() { ex env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin HOME=/root INSTALL_DIR=/opt/dvhub SERVICE_NAME=dvhub bash /opt/dvhub/current/post-update.sh; }
rel() { ex /usr/local/libexec/dvhub-release "$@"; }

echo "== 1 Frische Installation"
# Das Paket wird zwischen Signaturprüfung und Auspacken ausgetauscht (Attrappe um ssh-keygen).
ex sh -c "cp /root/$RV.tar.gz /root/gut.tar.gz; printf '#!/bin/sh\n/usr/bin/ssh-keygen \"\$@\"; r=\$?; cp /root/$V3.tar.gz /root/$RV.tar.gz; exit \$r\n' > /usr/local/bin/ssh-keygen; chmod 755 /usr/local/bin/ssh-keygen"
inst "$RV" >"$W/i.txt" 2>&1; rc=$?; ex sh -c "rm -f /usr/local/bin/ssh-keygen; cp /root/gut.tar.gz /root/$RV.tar.gz"
[ $rc = 0 ] && [ "$(akt)" = "releases/$RV" ] && ok "ausgepackt wird das geprüfte Paket, nicht das ausgetauschte" || { no "getauschtes Paket ausgepackt: $(akt)"; inst "$RV" >"$W/i.txt" 2>&1 || tail -5 "$W/i.txt"; }
ex sh -c 'ls -d /var/tmp/dvhub-install.*' >/dev/null 2>&1 && no "Arbeitsordner liegt noch in /var/tmp" || ok "Arbeitsordner aufgeräumt"
warte 60 gesund >/dev/null && ok gesund || no "nicht gesund"
[ "$(ex sh -c 'ls /etc/dvhub/hersteller/*.json 2>/dev/null | wc -l' | tr -d ' ')" -ge 15 ] && [ "$(ex stat -c '%U %a' /etc/dvhub/hersteller/victron.json)" = "dvhub 644" ] && ok "Herstellerprofile neben der Config" || no "Herstellerprofile fehlen"
hz /api/config | grep -q 'manufacturer profile error\|manufacturer_profile_error' && no "DVhub meldet manufacturer_profile_error" || ok "kein manufacturer_profile_error"
a=$(ex sed -n 's/^CapAmb:[[:space:]]*//p' "/proc/$(mpid)/status"); [ $(( 16#${a:-0} & 0x400 )) -ne 0 ] && ok "Dienst darf Ports unter 1024 öffnen (CapAmb $a)" || no "kein CAP_NET_BIND_SERVICE (CapAmb $a)"

# EEBUS ohne binaryPath einschalten: der Helfer aus dem Paket muss als Kindprozess laufen.
ex sh -c 'cp -p /etc/dvhub/config.json /root/c0; { printf "{\"eebus\":{\"enabled\":true,\"port\":4799},"; tr -d "\n" < /root/c0 | sed "s/^ *{//"; } > /etc/dvhub/config.json; systemctl restart dvhub'
warte 60 gesund >/dev/null; warte 20 ex sh -c 'cat /proc/[0-9]*/cmdline 2>/dev/null | tr "\0" " " | grep -q "dvhub/eebus/dist/[d]vhub-eebus"' >/dev/null && warte 20 eebus_an >/dev/null && ok "EEBUS-Helfer aus dem Paket läuft" || no "EEBUS-Helfer nicht gefunden: $(hz /api/eebus/status | tail -1 | head -c 200)"
ex sh -c 'cp -p /root/c0 /etc/dvhub/config.json; systemctl restart dvhub'; warte 60 gesund >/dev/null

echo "== 2 Wiederholung behält DVHUB_READ_ONLY=1 und eigene Zeilen"
ex sh -c 'sed -i "s|^\[Service\]|[Service]\nEnvironment=DVHUB_READ_ONLY=1\nEnvironment=\"EIGEN=ja\"|" /etc/systemd/system/dvhub.service; systemctl daemon-reload; systemctl restart dvhub'
warte 60 gesund >/dev/null; umg | grep -qx DVHUB_READ_ONLY=1 || no "Vorbereitung: Schalter wirkt nicht"
inst "$RV" >"$W/i2.txt" 2>&1; warte 60 gesund >/dev/null
umg | grep -qx DVHUB_READ_ONLY=1 && umg | grep -qx EIGEN=ja && ok "Schalter bleibt nach erneutem install.sh" || no "Schalter weg: DVhub steuert wieder"
h=$(ex sha256sum /etc/systemd/system/dvhub.service); p=$(mpid); inst "$RV" >/dev/null 2>&1; [ "$h" = "$(ex sha256sum /etc/systemd/system/dvhub.service)" ] && [ "$p" = "$(mpid)" ] && ok "weiterer Lauf ändert nichts, kein Neustart" || no "weiterer Lauf schreibt Unit oder startet neu"

echo "== 3 Rechte, Support-Login"
ex sh -c 'echo "{}" > /etc/dvhub/config.backup-1.json; cp /etc/dvhub/config.json /etc/dvhub/config.json.broken-1; chown root /etc/dvhub/config.backup-1.json; chmod 644 /etc/dvhub/config*; ln -s /root/opfer /etc/dvhub/config.backup-2.json; echo opfer > /root/opfer; chmod 644 /root/opfer'
pu >/dev/null 2>&1
[ "$(ex sh -c 'cd /etc/dvhub; stat -c "%a %U" config.json config.backup-1.json config.json.broken-1 | sort -u')" = "600 dvhub" ] && ok "Config und Sicherungen 0600" || no "Rechte: $(ex sh -c 'cd /etc/dvhub; stat -c "%a %U %n" config*' | tr '\n' ' ')"
[ "$(ex stat -c '%a %U' /root/opfer)" = "644 root" ] && ok "Ziel eines Verweises unberührt" || no "Verweis verfolgt"
ex runuser -u dvhub-support -- cat /etc/dvhub/config.json >/dev/null 2>&1 && no "Support-Login liest die Config" || ok "Support-Login liest die Config nicht"
ex sh -c 'cd /home/dvhub-support/.ssh && rm -f authorized_keys && runuser -u dvhub-support -- ln -s /root/opfer authorized_keys'; pu >/dev/null 2>&1
[ "$(ex cat /root/opfer)" = opfer ] && [ "$(ex stat -c '%a %U' /root/opfer)" = "644 root" ] && ok "Support-Schlüssel nicht durch einen Verweis geschrieben" || no "fremde Datei überschrieben: $(ex stat -c '%a %U' /root/opfer)"
[ "$(ex stat -c '%a %U %F' /home/dvhub-support/.ssh/authorized_keys)" = "600 dvhub-support regular file" ] && ok "Support-Schlüssel neu angelegt" || no "Support-Schlüssel: $(ex stat -c '%a %U %F' /home/dvhub-support/.ssh/authorized_keys)"
ex sh -c 'cp -p /etc/dvhub/config.json /root/c; printf "{\"support\":{\"x\":{\"enabled\":true},\"localUser\":{\"enabled\":false}}}" > /etc/dvhub/config.json'; pu >/dev/null 2>&1
ex id dvhub-support >/dev/null 2>&1 && no "abgeschalteter Support-Login bleibt" || ok "abgeschalteter Support-Login entfernt"
ex sh -c 'printf "{\"support\":{" > /etc/dvhub/config.json'; pu >/dev/null 2>&1
ex id dvhub-support >/dev/null 2>&1 && no "kaputte Config legt den Support-Login an" || ok "kaputte Config: Login bleibt, wie er war"
ex sh -c 'cp -p /root/c /etc/dvhub/config.json'; pu >/dev/null 2>&1; ex id dvhub-support >/dev/null 2>&1 && ok "Vorgabe: Login wieder an" || no "Login fehlt"

echo "== 4 Profilabgleich: eigene Änderung bleibt, Verweis wird ersetzt"
ex runuser -u dvhub -- sh -c 'cd /etc/dvhub/hersteller && echo "{\"eigen\":1}" > fronius.json && rm sungrow.json && ln -s /root/opfer sungrow.json'; pu >"$W/pu.txt" 2>&1
ex grep -q eigen /etc/dvhub/hersteller/fronius.json && ex cmp -s /etc/dvhub/hersteller/fronius.json.dist /opt/dvhub/current/dvhub/hersteller/fronius.json && ok "geändertes Profil bleibt, neue Fassung als .dist" || no "geändertes Profil"
ex test ! -L /etc/dvhub/hersteller/sungrow.json && ex cmp -s /etc/dvhub/hersteller/sungrow.json /opt/dvhub/current/dvhub/hersteller/sungrow.json && ok "Verweis ersetzt" || no "Verweis bleibt"
s=$(ex stat -c %Y.%i /etc/dvhub/hersteller/fronius.json.dist 2>&1); pu >/dev/null 2>&1; [ "$s" = "$(ex stat -c %Y.%i /etc/dvhub/hersteller/fronius.json.dist 2>&1)" ] && ok "zweiter Lauf schreibt nichts" || no "zweiter Lauf schreibt .dist neu"

echo "== 5 install.sh mit neuerem Paket: Rückweg und automatisches Zurück"
ex sh -c 'mkdir -p /etc/dvhub-release; printf "health_timeout_s=25\n" > /etc/dvhub-release/release.conf'
inst "$V3" >"$W/i3.txt" 2>&1 && no "kranker Stand als Erfolg gemeldet" || ok "kranker Stand: install.sh meldet Fehler"
[ "$(akt)" = "releases/$RV" ] && warte 60 gesund >/dev/null && ok "kranker Stand: $RV läuft wieder" || no "kranker Stand bleibt aktiv: $(akt)"
ex ln -sfn "releases/$RV" /opt/dvhub/current; ex systemctl restart dvhub; warte 60 gesund >/dev/null
inst "$V2" >"$W/i4.txt" 2>&1 && [ "$(akt)" = "releases/$V2" ] && ok "Wechsel auf $V2" || { no "Wechsel: $(akt)"; tail -5 "$W/i4.txt"; }
rel status | grep -q "\"previous\":\"$RV\"" && ok "vorige Version vermerkt" || no "kein Rückweg vermerkt: $(rel status | head -c 120)"
umg | grep -qx DVHUB_READ_ONLY=1 && ok "Schalter überlebt auch den Wechsel" || no "Schalter beim Wechsel verloren"
rel _job rollback >"$W/r.txt" 2>&1 && [ "$(akt)" = "releases/$RV" ] && ok "Rückweg auf $RV" || no "Rückweg: $(tail -1 "$W/r.txt")"
rel _job rollback >/dev/null 2>&1   # wieder V2 (läuft), RV = vorige

echo "== 6 Herstellerprüfung und gescheitertes Umschalten"
[ "$(akt)" = "releases/$V2" ] || ex ln -sfn "releases/$V2" /opt/dvhub/current
ex sh -c "cp -p /etc/dvhub/config.json /root/c; { printf '{\"manufacturer\":\"eigenes\",'; tr -d '\n' < /root/c | sed 's/^ *{//'; } > /etc/dvhub/config.json; cp /etc/dvhub/hersteller/victron.json /etc/dvhub/hersteller/eigenes.json; chown dvhub /etc/dvhub/hersteller/eigenes.json; grep -q '\"previous\": \"$RV\"' /var/lib/dvhub-release/state.json || printf '{\n  \"format\": 1,\n  \"current\": \"$V2\",\n  \"previous\": \"$RV\",\n  \"history\": [\n  ],\n  \"trust_version\": null,\n  \"pending\": null\n}\n' > /var/lib/dvhub-release/state.json"
rel _job rollback >"$W/r2.txt" 2>&1; [ "$(akt)" = "releases/$V2" ] && grep -q "nicht sicher" "$W/r2.txt" && ok "Rückweg bei eigenem Profil (einzeilige Config) abgelehnt" || no "Rückweg trotz unklarer Herstellerprüfung: $(akt) $(tail -1 "$W/r2.txt")"
[ "$(akt)" = "releases/$V2" ] || ex sh -c "ln -sfn releases/$V2 /opt/dvhub/current"
ex sh -c 'printf "{kaputt" > /etc/dvhub/config.json'; rel _job rollback >"$W/r3.txt" 2>&1; [ "$(akt)" = "releases/$V2" ] && ok "Rückweg bei kaputter Config abgelehnt" || no "Rückweg bei kaputter Config: $(akt)"
ex sh -c "ln -sfn releases/$V2 /opt/dvhub/current; cp -p /root/c /etc/dvhub/config.json; systemctl restart dvhub"; warte 60 gesund >/dev/null
ex sh -c "printf '{\n  \"format\": 1,\n  \"current\": \"$V2\",\n  \"previous\": \"$RV\",\n  \"history\": [\n  ],\n  \"trust_version\": null,\n  \"pending\": null\n}\n' > /var/lib/dvhub-release/state.json; mount --bind /var/lib/dvhub-release /var/lib/dvhub-release; mount -o remount,bind,ro /var/lib/dvhub-release"
rel _job rollback >"$W/r4.txt" 2>&1; [ "$(akt)" = "releases/$V2" ] && ok "Auftrag nicht speicherbar: nicht umgeschaltet" || no "ohne gespeicherten Auftrag umgeschaltet: $(akt)"
ex umount /var/lib/dvhub-release; ex ln -sfn "releases/$V2" /opt/dvhub/current
# Zurückschalten scheitert (mv auf current geht nur noch für V3): der aktive Stand darf nicht gelöscht werden.
ex sh -c "rm -rf /opt/dvhub/releases/$V3; mkdir -p /opt/dvhub/releases/$V3; tar -xzf /root/$V3.tar.gz -C /opt/dvhub/releases/$V3 --no-same-owner
printf '#!/bin/bash\nif [ \"\${@: -1}\" = /opt/dvhub/current ] && [ \"\$(readlink \"\${@: -2:1}\")\" != releases/$V3 ]; then exit 1; fi\nexec /usr/bin/mv \"\$@\"\n' > /usr/local/sbin/mv; chmod 755 /usr/local/sbin/mv"
if tar -xzOf "$W/$RV.tar.gz" libexec/dvhub-release 2>/dev/null | grep -q '_job local'; then rel _job local "$V3" >"$W/r5.txt" 2>&1
else echo "     (alter Helfer ohne „local“: Löschen in job_install nicht nachstellbar)"; no "alter Helfer löscht ohne Blick auf current"; fi
ex rm -f /usr/local/sbin/mv
ex test -d "/opt/dvhub/$(akt)/bin" && ok "aktiver Programmordner steht noch ($(akt))" || no "aktiver Programmordner gelöscht ($(akt))"
ex sh -c 'grep -q "\"op\": \"install\"" /var/lib/dvhub-release/state.json' && ok "Auftrag bleibt für den nächsten Start vermerkt" || no "Auftrag vergessen"
rel _job resume >"$W/r6.txt" 2>&1; [ "$(akt)" = "releases/$V2" ] && warte 60 gesund >/dev/null && ok "Fortsetzung schaltet auf $V2 zurück, gesund" || no "Fortsetzung: $(akt) $(tail -1 "$W/r6.txt")"

echo "== 7 Eigene Ordner (Unit: /srv/dvhub, /srv/data)"
ex sh -c 'systemctl stop dvhub; mkdir -p /srv/dvhub /srv/data; cp -a /etc/dvhub/. /srv/dvhub/; cp -a /var/lib/dvhub/. /srv/data/; chown dvhub:dvhub /srv/dvhub /srv/data
  sed -i "s|^Environment=DV_APP_CONFIG=.*|Environment=DV_APP_CONFIG=/srv/dvhub/config.json|; s|^Environment=DV_DATA_DIR=.*|Environment=DV_DATA_DIR=/srv/data|" /etc/systemd/system/dvhub.service; systemctl daemon-reload'
pu >/dev/null 2>&1
ex grep -qx 'CONFIG_DIR="/srv/dvhub"' /usr/local/libexec/dvhub-vpn && ok "Update: VPN-Hilfe kennt /srv/dvhub" || no "Update: $(ex grep '^CONFIG_DIR=' /usr/local/libexec/dvhub-vpn | head -1)"
ex grep -q 'DV_DATA_DIR=/srv/data' /etc/systemd/system/dvhub-support-tunnel.service && ok "Update: Fern-Support nutzt /srv/data" || no "Update: Fern-Support im falschen Ordner"
ex systemctl restart dvhub; warte 60 gesund >/dev/null
ex grep -qx 'CONFIG_DIR="/srv/dvhub"' /usr/local/libexec/dvhub-vpn && ok "Dienststart: VPN-Hilfe kennt /srv/dvhub" || no "Dienststart: VPN-Hilfe falsch"
inst "$V2" >"$W/i5.txt" 2>&1; ex grep -q '^Environment=DV_APP_CONFIG=/srv/dvhub/config.json' /etc/systemd/system/dvhub.service && ex grep -q '^Environment=DV_DATA_DIR=/srv/data' /etc/systemd/system/dvhub.service && ok "install.sh lässt die Ordner der Unit stehen" || no "install.sh setzt die Ordner zurück"
ende
