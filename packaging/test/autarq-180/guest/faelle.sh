#!/bin/sh
# faelle.sh <fall>... — Lastfälle der Abnahme „autarq-180“; läuft in der VM, jeder Prozess in der cgroup „stack“.
# Je Fall eine Zeile in /root/faelle.log: FALL;<name>;<von_epoch>;<bis_epoch>;<rc>;<Hinweis>
CG=/sys/fs/cgroup/stack
S="chroot /img su-exec postgres env PAGER=cat PSQL_PAGER=cat psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -v ON_ERROR_STOP=1"
LOG=/root/faelle.log
# incg <befehl...>: Befehl als Kind in der cgroup ausführen (vor exec eintragen)
incg() { sh -c "echo \$\$ > $CG/cgroup.procs; exec \"\$@\"" _ "$@"; }
begin() { FN=$1; FT=$(date +%s); }
# Bytes einer API-Antwort: nichts oder nur eine Kopfzeile heißt, die Last ist ausgeblieben (Fehler, 403) → rc 1.
genug() { case "$1" in ''|*[!0-9]*) return 1;; esac; [ "$1" -ge "$2" ]; }
finish() { echo "FALL;$FN;$FT;$(date +%s);$1;$2" >> $LOG; echo "FALL $FN rc=$1 $2"; }
TOK() { chroot /img jq -r '.apiToken' /data/config/config.json; }
# Aufruf der API mit Ausgabe nach /dev/null oder Datei, in der cgroup (wget des Clients zählt NICHT zum Stack, daher nur
# Zähler der Bytes)
get() { wget -q -T "${2:-1800}" --header "Authorization: Bearer $(TOK)" -O - "http://127.0.0.1:8080$1" | wc -c; }

fall_leerlauf() { begin leerlauf; sleep "${LEERLAUF_S:-1200}"; finish 0 "$(( ${LEERLAUF_S:-1200} ))s"; }

fall_ohm() { # mehrere Läufe nacheinander, je Fixture; Wärmepumpe: keine Fixture vorhanden
  for f in heuteevdm24+low heuteevdm24+gf noev+reserve heavy y34ev; do
    begin "ohm-$f"
    incg chroot /img su-exec dvhub /opt/ohm/ohmrakel-bench zeit --threads 1 --lauf cold --anzahl 1 /opt/ohm/$f.json > /root/ohm-$f.out 2>&1
    rc=$?; finish $rc "$(tail -1 /root/ohm-$f.out | cut -c1-100)"
  done
}
fall_ohm_parallel() { begin ohm-parallel
  for f in y34ev heavy y34ev; do incg chroot /img su-exec dvhub /opt/ohm/ohmrakel-bench zeit --threads 1 --lauf cold --anzahl 1 /opt/ohm/$f.json >/dev/null 2>&1 & p="$p $!"; done
  rc=0; for x in $p; do wait $x || rc=1; done; p=""; finish $rc "3 Laeufe gleichzeitig"; }

YF() { date -u -d @$(( $(date +%s) - 365*86400 )) +%Y-%m-%dT%H:%M:%SZ; }
NOWZ() { date -u +%Y-%m-%dT%H:%M:%SZ; }
# Woche/Monat/Jahr/Alle sind Pro-Ansichten (403 pro_required ohne Lizenz, wie Node): NICHT umgehen. Gemessen wird die
# Tagesansicht (frei) und – als Jahreslast ohne Pro – der Rohdaten-Export über 365 Tage (Fälle csv/parquet). Die Pro-Ansichten
# werden nur zur Kenntnis abgefragt (Statuscode im Hinweis), sie zählen nicht zum rc.
code() { wget -q -S -T 900 --header "Authorization: Bearer $(TOK)" -O /dev/null "http://127.0.0.1:8080$1" 2>&1 | awk '/HTTP\//{c=$2}END{print c+0}'; }
fall_historie() { begin historie-tag
  n=$(get "/api/history/summary?view=day&date=$(date +%Y-%m-%d)" 900); genug "$n" 100; r=$?
  finish $r "Tagesansicht $n Bytes; Pro-Ansichten ohne Lizenz: month=$(code "/api/history/summary?view=month&date=$(date +%Y-%m-%d)") year=$(code "/api/history/summary?view=year&date=$(date +%Y-%m-%d)") (403 = Pro, nicht umgangen)"; }
fall_csv() { begin csv-jahr; n=$(get "/api/history/raw/export.csv?from=$(YF)&to=$(NOWZ)"); genug "$n" 10000; finish $? "$n Bytes"; }
fall_parquet() { begin parquet-jahr; n=$(get "/api/history/raw/export.parquet?from=$(YF)&to=$(NOWZ)"); genug "$n" 10000; finish $? "$n Bytes"; }
fall_timescale() { begin timescale-jobs
  rc=0; $S -c "select count(*) from timescaledb_information.jobs" >/dev/null || rc=1
  for j in $($S -c "select job_id from timescaledb_information.jobs where proc_name not like '%telemetry%' order by job_id"); do $S -c "call run_job($j)" >/dev/null 2>&1 || rc=1; done
  $S -c "select count(*) filter (where is_compressed), count(*) from timescaledb_information.chunks where hypertable_name='timeseries_samples'" > /root/chunks.out || rc=1
  finish $rc "Jobs gelaufen; Chunks komprimiert/gesamt: $(cat /root/chunks.out)"; }
fall_vacuum() { begin vacuum-reindex
  $S -c "vacuum (analyze) timeseries_samples" && $S -c "reindex table timeseries_samples"; finish $? "vacuum analyze + reindex"; }
fall_sicherung() { begin sicherung   # die echte Sicherung aus der Oberfläche: GET /api/db/backup (pg_dump, gestreamt)
  # Die Datei landet auf der „SD-Karte“ (wget des Clients zählt nicht zum Stack). Danach: Größe > 0, Custom-Format-Kopf
  # PGDMP und Inhaltsverzeichnis lesbar (pg_restore -l, Prüfung außerhalb der cgroup) – sonst ist die Sicherung wertlos.
  rm -f /sd/tmp/sicherung.dump
  wget -q -T 3600 --header "Authorization: Bearer $(TOK)" -O /sd/tmp/sicherung.dump "http://127.0.0.1:8080/api/db/backup"
  n=$(wc -c < /sd/tmp/sicherung.dump 2>/dev/null || echo 0); rc=0
  genug "$n" 10000 || rc=1
  [ "$(head -c 5 /sd/tmp/sicherung.dump 2>/dev/null)" = PGDMP ] || rc=1
  t=$(chroot /img pg_restore -l /tmp/sicherung.dump 2>/dev/null | grep -c 'TABLE'); [ "${t:-0}" -gt 0 ] || rc=1
  rm -f /sd/tmp/sicherung.dump
  finish $rc "$n Bytes (0 = Fehler/403), Custom-Format, $t Tabellen-Zeilen im Inhaltsverzeichnis"; }
fall_web() { begin web-3-seiten
  T=$(TOK); i=0; rm -f /root/web-fehler
  while [ $i -lt 3 ]; do
    ( e=$(( $(date +%s) + ${WEB_S:-300} )); while [ $(date +%s) -lt $e ]; do
        for p in / /api/status /api/forecast /api/log /api/eos/status /api/storage/status; do
          wget -q -T 20 --header "Authorization: Bearer $T" -O /dev/null "http://127.0.0.1:8080$p" || echo "$p" >> /root/web-fehler; done; sleep 2; done ) &
    i=$((i+1)); done; wait
  [ ! -s /root/web-fehler ]; finish $? "3 Clients, ${WEB_S:-300}s, gescheitert: $(sort /root/web-fehler 2>/dev/null | uniq -c | tr -s ' \n' ' ')"; }

fall_neustart() { begin neustart-volle-db   # geordneter Stopp, Start, bis DVhub aufzeichnet (Grenze wie im Betrieb)
  /root/stack-up.sh "${MB:-180}" >/dev/null 2>&1
  i=0; while [ $i -lt 600 ]; do wget -q -T 5 -O - http://127.0.0.1:8080/healthz 2>/dev/null | grep -q '"store":true' && break; sleep 3; i=$((i+3)); done
  [ $i -lt 600 ]; r=$?; sleep "${NACH_S:-90}"; finish $r "bereit nach ${i}s, danach ${NACH_S:-90}s beobachtet"; }
# Weiche Reserve einschalten (optimizer.eosReserveSocPct=50) und geordnet neu starten; danach „gemischt“ separat fahren.
fall_reserve_an() {
  chroot /img jq '.optimizer.eosReserveSocPct = 50' /data/config/config.json > /sd/data/config/c.new && cat /sd/data/config/c.new > /sd/data/config/config.json; rm -f /sd/data/config/c.new
  fall_neustart; }
fall_gemischt() { begin gemischt   # Absicht: alles, was nacheinander laufen soll, einmal absichtlich gleichzeitig
  ( genug "$(get "/api/history/raw/export.parquet?from=$(YF)&to=$(NOWZ)")" 10000 ) & p="$!"
  ( genug "$(get "/api/db/backup" 3600)" 10000 ) & p="$p $!"
  ( incg chroot /img su-exec dvhub /opt/ohm/ohmrakel-bench zeit --threads 1 --lauf cold --anzahl 1 /opt/ohm/y34ev.json >/dev/null 2>&1 ) & p="$p $!"
  ( $S -c "vacuum (analyze) timeseries_samples_15m" >/dev/null 2>&1 ) & p="$p $!"
  rc=0; for x in $p; do wait $x || rc=1; done; p=""; finish $rc "Parquet + Sicherung + OHMRAKEL + VACUUM gleichzeitig; eos/status: $(sh /root/api.sh GET /api/eos/status 2>&1 | tr -d '\n' | cut -c1-300)"; }

for f in "$@"; do "fall_$f"; done
