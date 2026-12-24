#!/bin/sh
# Führt einen Befehl im Bau-Container aus (Colima/Docker), Repo unter /w.
# Cargo-Cache (registry, git) seit 09.12.2026 in gemeinsamen Docker-Volumes der Bau-VM (rs-cargo-registry, rs-cargo-git;
# DVHUB_RS_CARGO_REG_VOL/DVHUB_RS_CARGO_GIT_VOL): je Worktree ein Host-Cache $ROOT/.cache waren ~30 500 Dateien/594 MB,
# bei 28 Worktrees ~850 000 über virtiofs offene Dateien („Too many open files“ am Mac). Cargo sperrt den Zugriff selbst.
# target/ liegt seit Welle 1 (08.12.2026) in einem Docker-Volume je Worktree unter /target (rs-target-<NN> aus dem
# Ordnernamen rs-<NN>): Host-target/ waren je ~20 GB, und virtiofs hielt > 120 000 offene Dateien. Debug-Info und
# inkrementelles Bauen sind aus. Nichts wird auf dem Mac installiert.
#   scripts/in-builder.sh cargo test --workspace
# REGEL: ein target-Volume je Worktree, NIE ein gemeinsames – unter gleichem Pfad /w zählt für Cargo nur die mtime, es
# nahm dabei veraltete Artefakte eines anderen Worktrees (08.12.). Teilen darf man nur den Cargo-Cache (registry/git).
# Datei-Limit im Container: Docker-Vorgabe war 1024 (Runde 7, „Too many open files“) → 65536 (DVHUB_RS_NOFILE).
# Umgebung: DVHUB_RS_TARGET_VOL (Volume-Name), DVHUB_RS_TARGET=host (alter Weg: /w/target auf dem Host),
#           DVHUB_RS_DOCKER_ARGS (zusätzliche docker-run-Argumente; ein eigenes „:/target“ darin gewinnt).
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
IMAGE=${DVHUB_RS_BUILDER:-dvhub-rs-builder:m1}
# Bau-Container laufen im Colima-Profil rs-build (22 CPU, seit Welle 1), Rückfall dvhub-build (BAUPLAN §3.0 Nr. 8);
# nie im Profil default. Ein gesetztes DOCKER_HOST gewinnt.
if [ -z "${DOCKER_HOST:-}" ]; then
  for p in rs-build dvhub-build; do
    if [ -S "$HOME/.colima/$p/docker.sock" ]; then DOCKER_HOST="unix://$HOME/.colima/$p/docker.sock"; export DOCKER_HOST; break; fi
  done
fi
if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
  docker build -f "$ROOT/docker/builder.Dockerfile" -t "$IMAGE" "$ROOT/docker"
fi
TTY=""; [ -t 0 ] && TTY="-t"
TARGET_ARGS=""
if [ "${DVHUB_RS_TARGET:-volume}" = host ]; then
  TDIR=${CARGO_TARGET_DIR:-/w/target}
else
  TDIR=/target
  case " ${DVHUB_RS_DOCKER_ARGS:-} " in
    (*:/target\ *) ;;
    (*)
      base=$(basename "$ROOT")
      case "$base" in (rs-*) vol="rs-target-${base#rs-}";; (*) vol="rs-target-$(printf %s "$base" | tr -c 'a-zA-Z0-9_.-' '-')";; esac
      TARGET_ARGS="-v ${DVHUB_RS_TARGET_VOL:-$vol}:/target";;
  esac
fi
# Wegwerf-PostgreSQL je Worktree (09.12.2026): DB-Tests liefen vorher nur, wenn jemand DVHUB_P12_WEGWERF von Hand
# setzte – sonst still „grün“ (Qwen-P12: falsch kodierte Text-Listen fielen erst so auf). Jetzt startet jeder Lauf eine
# eigene leere TimescaleDB pg-wegwerf-<worktree> im Netz rs-wegwerf (eigene je Worktree: parallele Läufe löschen sich
# sonst gegenseitig die Test-Datenbanken). Nur in der Bau-VM, kein Port nach außen. Abschalten: DVHUB_RS_WEGWERF=0.
# 23.12.2026: dieselbe Datenbank auch als DVHUB_TEST_PG (host:port:pw; Anmeldung ohne Passwortprüfung). Vorher setzte das
# niemand: die pg_*-Tests (dvhub-store, dvhub-forecast; 32 Tests) meldeten in jeder Prüfung „ok“, ohne zu laufen.
# crates/dvhub-store/tests/pg_pflicht.rs hält das fest. Wer DVHUB_TEST_PG selbst mitgibt (DVHUB_RS_DOCKER_ARGS), gewinnt.
WEGWERF_ARGS=""
if [ "${DVHUB_RS_WEGWERF:-1}" != 0 ]; then
  wb=$(printf %s "$(basename "$ROOT")" | tr -c 'a-zA-Z0-9_.-' '-')
  wc="pg-wegwerf-$wb"
  docker network inspect rs-wegwerf >/dev/null 2>&1 || docker network create rs-wegwerf >/dev/null
  if [ "$(docker inspect -f '{{.State.Running}}' "$wc" 2>/dev/null)" != true ]; then
    docker rm -f -v "$wc" >/dev/null 2>&1 || true   # -v: das namenlose Daten-Volume mit, sonst bleibt je Neuanlage eines liegen
    docker run -d --name "$wc" --network rs-wegwerf --memory 512m -e POSTGRES_HOST_AUTH_METHOD=trust \
      "${DVHUB_RS_WEGWERF_IMAGE:-timescale/timescaledb:2.30.2-pg17}" >/dev/null
    i=0; until docker exec "$wc" pg_isready -q -U postgres 2>/dev/null || [ $i -ge 60 ]; do sleep 1; i=$((i+1)); done
  fi
  spec="host=$wc port=5432 db=postgres user=postgres"
  WEGWERF_ARGS="--network rs-wegwerf -e DVHUB_WEGWERF=1"
fi
rc=0
docker run --rm -i $TTY \
  -v "$ROOT:/w" \
  -v "${DVHUB_RS_CARGO_REG_VOL:-rs-cargo-registry}:/usr/local/cargo/registry" \
  -v "${DVHUB_RS_CARGO_GIT_VOL:-rs-cargo-git}:/usr/local/cargo/git" \
  $TARGET_ARGS \
  -e CARGO_TARGET_DIR="$TDIR" \
  -e CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-0}" \
  -e CARGO_PROFILE_TEST_DEBUG="${CARGO_PROFILE_TEST_DEBUG:-0}" \
  -e CARGO_INCREMENTAL="${CARGO_INCREMENTAL:-0}" \
  -e CARGO_TERM_COLOR="${CARGO_TERM_COLOR:-never}" \
  -e RUST_BACKTRACE=1 \
  -e CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
  --ulimit nofile="${DVHUB_RS_NOFILE:-65536}:${DVHUB_RS_NOFILE:-65536}" \
  $WEGWERF_ARGS ${WEGWERF_ARGS:+-e "DVHUB_P12_WEGWERF=$spec" -e "DVHUB_P09_WEGWERF=$spec" -e "DVHUB_TEST_PG=$wc:5432:wegwerf"} \
  ${DVHUB_RS_DOCKER_ARGS:-} \
  -w /w "$IMAGE" "$@" || rc=$?
# Aufräumen nach jedem Lauf (Runde 7, Bau-VM war voll): im target-Volume ausführbare Testprogramme in */deps älter als
# 60 min (die .rlib/.rmeta der Abhängigkeiten bleiben, sonst baute jeder Lauf alles neu), dazu incremental/ und tmp/.
# Warnung bei < 8 GB frei in der Bau-VM. Abschalten: DVHUB_RS_AUFRAEUMEN=0.
if [ -n "$TARGET_ARGS" ] && [ "${DVHUB_RS_AUFRAEUMEN:-1}" != 0 ]; then
  # shellcheck disable=SC2086
  docker run --rm $TARGET_ARGS "$IMAGE" sh -c '
    find /target -path "*/deps/*" -type f -perm -u+x ! -name "*.so" ! -name "*.rlib" ! -name "*.rmeta" -mmin +60 -delete 2>/dev/null
    rm -rf /target/*/incremental /target/*/tmp /target/*/*/incremental 2>/dev/null
    frei=$(df -Pk /target | awk "NR==2 {print int(\$4/1048576)}")
    if [ "${frei:-0}" -lt 8 ]; then echo "WARNUNG in-builder.sh: Bau-VM nur noch ${frei} GB frei (< 8 GB) – alte rs-target-Volumes fertiger Pakete löschen" >&2; fi
  ' || true
fi
exit $rc
