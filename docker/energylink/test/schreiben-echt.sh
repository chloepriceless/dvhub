#!/bin/bash
# schreiben-echt.sh <image> [minuten] — Schreibmenge mit dem echten Schreibverhalten von DVhub (Minutenwerte alle 5 min,
# 5-s-Werte als 15-min-Paket) gegen einen nachgebauten Victron mit Rauschen, Netz ohne Außenweg. Zwei Container:
# wal_writer_delay 1 s gegen 10 s. schreiben.sh schreibt dagegen alle 5 s direkt in die Datenbank (zu hoch, nur Grenzfall).
# 14.12.2026, 130 min: beide gleich, 21 MB, davon 16 MB einmalig für eine neue WAL-Datei; WAL logisch 1,4 MB/h.
# Spalten: Zeit, Platte Bytes, Vorgänge, WAL Bytes, Full-Page-Images, Checkpoint-Seiten, Checkpoints.
export DOCKER_HOST=unix://$HOME/.colima/rs-build/docker.sock
W=$(mktemp -d); I=$1; MIN=${2:-130}
docker rm -f wm-sim wm-1s wm-10s >/dev/null 2>&1; docker volume rm wm-1s wm-10s >/dev/null 2>&1; docker network rm wm >/dev/null 2>&1
sed -e "s/'127.0.0.1', port/'0.0.0.0', port/" -e "s/^import asyncio,/import random, asyncio,/" \
  -e "s#^    v = int(mid .*#    v = int(mid + amp * math.sin(2 * math.pi * t / per + addr) + (random.gauss(0, amp * 0.03) if amp > 100 else 0))#" \
  "$(dirname "$0")/../../../packaging/test/autarq-180/sim-victron.py" > "$W/sim.py"
docker network create --internal wm >/dev/null
docker create --name wm-sim --network wm dvhub-rs-builder:m1 python3 /sim.py 502 >/dev/null; docker cp $W/sim.py wm-sim:/sim.py; docker start wm-sim >/dev/null
sql() { docker exec -i $1 su-exec postgres psql -XAtq -F ' ' -h /var/run/postgresql -p 5433 -U postgres -d dvhub -c "$2"; }
st() { echo "$(docker exec $1 awk '{for(i=2;i<=NF;i++){split($i,a,"=");if(a[1]=="wbytes")w+=a[2];if(a[1]=="wios")o+=a[2]}}END{print w+0,o+0}' /sys/fs/cgroup/io.stat) $(sql $1 "select wal_bytes,wal_fpi,(select buffers_written from pg_stat_checkpointer),(select num_timed+num_requested from pg_stat_checkpointer) from pg_stat_wal")"; }
IP=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' wm-sim)
for d in 1s 10s; do c=wm-$d
  docker run -d --name $c --network wm --memory=476m --memory-swap=476m --cpus=2 -e DB_WAL_WRITER_DELAY=$d -v $c:/data $I >/dev/null
  for i in $(seq 90); do docker exec $c wget -q -O- http://127.0.0.1:8080/healthz 2>/dev/null | grep -q '"store":true' && break; sleep 1; done
  docker exec $c sh -c "jq '.manufacturer=\"victron\"|.setupCompleted=true|.victron={host:\"$IP\",port:502}' /data/config/config.json > /tmp/c && cat /tmp/c > /data/config/config.json"
  docker restart -t 60 $c >/dev/null
  for i in $(seq 90); do docker exec $c wget -q -O- http://127.0.0.1:8080/healthz 2>/dev/null | grep -q '"store":true' && break; sleep 1; done
done
sleep 300; for d in 1s 10s; do sql wm-$d checkpoint; done; sleep 10
for d in 1s 10s; do echo "START wm-$d $(date +%s) $(st wm-$d) | $(sql wm-$d "show wal_writer_delay") | Minutenwerte $(sql wm-$d 'select count(*) from timeseries_samples_1m')"; done
for k in 1 2; do sleep $((MIN*30)); for d in 1s 10s; do echo "STAND$k wm-$d $(date +%s) $(st wm-$d) | Minutenwerte $(sql wm-$d 'select count(*) from timeseries_samples_1m')"; done; done
docker rm -f wm-sim wm-1s wm-10s >/dev/null 2>&1; docker volume rm wm-1s wm-10s >/dev/null 2>&1; docker network rm wm >/dev/null 2>&1; rm -rf "$W"
