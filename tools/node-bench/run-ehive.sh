#!/bin/sh
# Auf dem eHive: Simulator (Kern 1) + Node-Poller im DVhub-Image (Kern 1), losgelöst von SSH.
#   sh run-ehive.sh OUT SECONDS DELAY_US PORT
set -eu
cd /root/dvhub-rs-bench
OUT=$1; SECS=$2; DELAY=$3; PORT=$4
taskset -c 1 bin/dvhub-sim --listen 127.0.0.1:$PORT --delay-us $DELAY --stats-every-s 60 > out/$OUT-sim.ndjson 2>&1 &
SIM=$!
sleep 1
docker run --rm --name dvhub-rs-nodebench-$PORT --network host --cpuset-cpus 1 --memory 300m -v /root/dvhub-rs-bench:/b:ro \
  --entrypoint node bikinibottomcapital/dvhub:release-110-test-4 /b/node/node-poll-bench.mjs /opt/dvhub/dvhub \
  /b/testdata/bench/config.json 127.0.0.1 $PORT $SECS > out/$OUT.ndjson 2> out/$OUT.err || true
kill $SIM || true
