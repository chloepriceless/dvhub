#!/bin/bash
# autarq-180.sh — wiederholbare Abnahme „autarq-180“ (OK/ROT): läuft der AUSGELIEFERTE Stack (DVhub 1.1 + PostgreSQL/
# TimescaleDB + OHMRAKEL-Kern) auf einem Autarq-PV-Controller (2× Cortex-A7, 32 Bit, 512 MB) in 180 MB, hart, ohne Swap,
# ohne OOM? Gemessen in einer GANZEN VM (qemu-system-arm, nie qemu-user — dort zählt jeder Prozess seinen Emulator mit,
# das ist die irreführende Messung in docker/energylink/test/stack-rss.sh und scripts/abendbau.sh: nur Funktionstest).
#
#   autarq-180.sh [--image <name:tag>] [--faelle "a b c"] [--mb 180] [--ziel 165] [--bericht <datei>]
#
# Voraussetzungen (Mac): qemu-system-arm/qemu-img (brew), Docker-Socket mit dem armv7-Image (DOCKER_HOST, Vorgabe Colima
# rs-build), AUTARQ_WORK = Arbeitsordner (Overlays, Logs), AUTARQ_BASE = Ordner mit disk.qcow2 (Alpine 3.25 armv7, wird nie
# verändert), vmlinuz-lts, initramfs-lts. Der Simulator hört nur auf 127.0.0.1; das echte Gerät wird nie angesprochen.
# Jeder Fall: Spitze der PSS-Summe (Maß), cgroup-Spitze, anon, OOM; ROT bei oom_kill>0, PSS-Spitze > Ziel (165 MB) oder
# wenn die Last gescheitert oder ausgeblieben ist (Rückgabecode ≠ 0 in irgendeiner Ergebniszeile des Falls).
# OHM_DIR = Ordner mit ohmrakel-bench (armv7) und den Aufnahmen *.json, Pflicht für die Fälle ohm, ohm_parallel, gemischt.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
export AUTARQ_WORK=${AUTARQ_WORK:-/private/tmp/autarq-180}
IMAGE=${IMAGE:-dvhub-rs-p19-energylink:ef0ca6e62-armv7}
FAELLE=${FAELLE:-"leerlauf ohm ohm_parallel historie csv parquet timescale vacuum sicherung web"}
MB=180 ZIEL=165 BERICHT=$AUTARQ_WORK/bericht.txt
while [ $# -gt 0 ]; do case $1 in
  --image) IMAGE=$2; shift 2;; --faelle) FAELLE=$2; shift 2;; --mb) MB=$2; shift 2;; --ziel) ZIEL=$2; shift 2;; --bericht) BERICHT=$2; shift 2;;
  *) echo "unbekannt: $1" >&2; exit 2;; esac; done
export DOCKER_HOST=${DOCKER_HOST:-unix://$HOME/.colima/rs-build/docker.sock}
mkdir -p "$AUTARQ_WORK"; : > "$BERICHT"
VM="python3 $HERE/vm.py"
vm() { $VM run "$1" ${2:-3600} </dev/null; }
say() { echo "$*" | tee -a "$BERICHT"; }
SIM_PORT=$(python3 -c "import socket;s=socket.socket();s.bind(('127.0.0.1',0));print(s.getsockname()[1])")
SIM_PID="" ROT=0

aufraeumen() { [ -n "$SIM_PID" ] && kill "$SIM_PID" 2>/dev/null; $VM stop >/dev/null 2>&1; }
trap aufraeumen EXIT

abbruch() { say "ROT  $1"; say "ERGEBNIS: abgebrochen, nichts gemessen"; exit 1; }

# --- Aufbau ---------------------------------------------------------------------------------------------------------
case " $FAELLE " in *" ohm "*|*" ohm_parallel "*|*" gemischt "*) [ -x "${OHM_DIR:-}/ohmrakel-bench" ] || abbruch "OHM_DIR mit ohmrakel-bench fehlt (nötig für ohm, ohm_parallel, gemischt)";; esac
# Dateisystem je Image-Kennung: ein neues Image unter demselben Namen darf nie mit dem alten Stand gemessen werden.
IID=$(docker image inspect -f '{{.Id}}' "$IMAGE") || abbruch "Image $IMAGE fehlt"
ROOTFS=$AUTARQ_WORK/img-rootfs-$(echo "${IID#sha256:}" | cut -c1-16).tgz
if [ ! -f "$ROOTFS" ]; then
  c=$(docker create --platform linux/arm/v7 "$IMAGE") || abbruch "Image $IMAGE nicht nutzbar (armv7?)"
  ( set -o pipefail; docker export "$c" | gzip -1 > "$ROOTFS.neu" ); rc=$?; docker rm "$c" >/dev/null
  [ $rc = 0 ] && mv -f "$ROOTFS.neu" "$ROOTFS" || { rm -f "$ROOTFS.neu"; abbruch "Image $IMAGE nicht exportierbar"; }
fi
say "Image $IMAGE ($IID)"
nice -n 15 python3 "$HERE/sim-victron.py" "$SIM_PORT" > "$AUTARQ_WORK/sim.log" 2>&1 & SIM_PID=$!
$VM overlay --fresh
$VM start >/dev/null || abbruch "VM startet nicht"
for f in vm-init.sh stack-up.sh messen.sh summe.sh api.sh sql.sh fuellen.sh faelle.sh forecast_schema.sql; do $VM push "$HERE/guest/$f" "/root/$f" >/dev/null || abbruch "Datei $f kommt nicht in die VM"; done
$VM push "$ROOTFS" /root/img.tgz >/dev/null || abbruch "Image kommt nicht in die VM"
# Ohne AUTARQ_SD hat vm.py gerade eine leere Platte angelegt: nur die darf der Gast formatieren.
LEER=0; [ -n "${AUTARQ_SD:-}" ] || LEER=1
vm "chmod +x /root/*.sh; /root/vm-init.sh $SIM_PORT '$(date -u '+%Y-%m-%d %H:%M:%S')' $LEER" | grep -q init-ok || abbruch "Datenplatte der VM nicht nutzbar (vm-init.sh)"
vm "mkdir -p /img && tar xzf /root/img.tgz -C /img && rm /root/img.tgz; mkdir -p /img/data /img/proc /img/sys /img/dev /img/run" >/dev/null || abbruch "Image nicht ausgepackt"
[ -n "${OHM_DIR:-}" ] && { (cd "$OHM_DIR" && tar czf "$AUTARQ_WORK/ohm.tgz" .); $VM push "$AUTARQ_WORK/ohm.tgz" /root/ohm.tgz >/dev/null; vm "mkdir -p /img/opt/ohm && tar xzf /root/ohm.tgz -C /img/opt/ohm" >/dev/null; }
vm "mkdir -p /sd/data/config; chroot /img jq '.manufacturer=\"victron\" | .setupCompleted=true | .victron={\"host\":\"10.9.9.9\"} | .optimizer={\"enabled\":true,\"primarySource\":\"eos\",\"eosProxy\":{\"enabled\":true}}' /opt/dvhub/dvhub/config.example.json > /sd/data/config/config.json; chown -R 10001:10001 /sd/data/config" >/dev/null
vm "/root/stack-up.sh $MB" >/dev/null || abbruch "Stack startet nicht (stack-up.sh)"
bereit=0
for i in $(seq 1 90); do vm "wget -q -T 5 -O - http://127.0.0.1:8080/healthz" 2>/dev/null | grep -q '"store":true' && { bereit=1; break; }; sleep 5; done
[ $bereit = 1 ] || { vm "tail -20 /root/stack.log" | tee -a "$BERICHT"; abbruch "DVhub zeichnet nicht auf"; }
vm "(setsid sh /root/fuellen.sh > /root/fuellen.log 2>&1 &) ; (setsid sh /root/messen.sh /root/m.csv 5 >/dev/null 2>&1 &)" >/dev/null
say "== Datenbank wird gefüllt (~3 Mio. Zeilen) …"
bereit=0
for i in $(seq 1 600); do
  vm "grep -q gefuellt /root/fuellen.log" >/dev/null 2>&1 && { bereit=1; break; }
  vm "pgrep -f fuellen.sh" >/dev/null 2>&1 || break   # ohne laufendes Füllen lohnt kein Warten
  sleep 30
done
vm "cat /root/fuellen.log" | tee -a "$BERICHT"
[ $bereit = 1 ] || vm "grep -q gefuellt /root/fuellen.log" >/dev/null 2>&1 || abbruch "Datenbank nicht gefüllt"
vm "grep -q ROT /root/fuellen.log" >/dev/null 2>&1 && abbruch "Datenbank unvollständig gefüllt"

# --- Fälle ----------------------------------------------------------------------------------------------------------
# Ergebniszeilen eines Falls (stdin) → Grund für ROT, leer = jede Last ist wirklich gelaufen. ohm: fünf Läufe.
auswertung() {
  awk -F';' -v fall="$1" -v soll="$([ "$1" = ohm ] && echo 5 || echo 1)" '$1 == "FALL" { n++; if ($5 != "0") f = f (f == "" ? "" : ", ") $2 " rc=" $5 " " $6 }
    END { if (n < soll) printf "LAST AUSGEBLIEBEN (%d von %d Ergebnissen)", n, soll; if (f != "") printf "%sLAST GESCHEITERT: %s", (n < soll ? ", " : ""), f }'
}
simread() { kill -USR1 "$SIM_PID"; sleep 1; tail -1 "$AUTARQ_WORK/sim.log"; }
simread >/dev/null
for fall in $FAELLE; do
  n0=$(vm "touch /root/faelle.log; echo zeilen=\$(wc -l < /root/faelle.log)" | sed -n 's/.*zeilen=\([0-9]*\).*/\1/p')
  vm "MB=$MB LEERLAUF_S=${LEERLAUF_S:-1200} WEB_S=${WEB_S:-300} sh /root/faelle.sh $fall" 7200 | grep '^ *FALL' | tee -a "$BERICHT" >/dev/null
  # Alle Ergebniszeilen dieses Falls (ohm schreibt fünf): Zeitraum von der ersten bis zur letzten, jede muss rc 0 haben.
  v=$(vm "tail -n +$(( ${n0:-0} + 1 )) /root/faelle.log" | grep -o 'FALL;[^[]*')
  von=$(echo "$v" | head -1 | cut -d';' -f3); bis=$(echo "$v" | tail -1 | cut -d';' -f4)
  last=$(echo "$v" | auswertung "$fall")
  sum=$(vm "/root/summe.sh /root/m.csv $von $bis" | grep pssSpitze)
  takt=$(simread | sed 's/^.*gap_ms/Takt-Abstand ms/')
  pss=$(echo "$sum" | sed -n 's/.*pssSpitze=\([0-9]*\).*/\1/p'); oom=$(echo "$sum" | sed -n 's/.*oom_kill=\([0-9]*\).*/\1/p')
  if [ -z "$last" ] && [ -n "$pss" ] && [ "${oom:-1}" = 0 ] && [ "$pss" -le "$ZIEL" ]; then st=OK; else st=ROT; ROT=$((ROT+1)); fi
  say "$st  $fall: ${last:+$last | }$sum | $takt"
done
say "ERGEBNIS: $ROT ROT"
[ "$ROT" = 0 ]
