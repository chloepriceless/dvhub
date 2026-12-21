#!/usr/bin/env bash
# Externe Vergleiche für d461b80d. Aufruf aus dem Repo mit bash .../parity.sh.
# Beim ersten Lauf werden OHM_BENCH und das Image aus Dockerfile.orakel benötigt.
# Die Fallnamen kommen aus dem Manifest, keine Sollwerte aus dem alten Release.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
cd "$here/../../.."
dest="$PWD/target/ohm-d461b80d"
manifest="$here/parity.sha256"
verify() {
  (cd "$1" && shasum -a 256 --check --quiet "$manifest")
}
generate() (
  set -e
  mkdir -p target
  tmp=$(mktemp -d "$PWD/target/.ohm-XXXXXXXX")
  trap 'rm -rf "$tmp"' EXIT
  bench=${OHM_BENCH:-$HOME/Projects/eos-bench/ohmrakel42}
  export DOCKER_HOST=${OHM_DOCKER_HOST:-unix://$HOME/.colima/eos-test/docker.sock}
  image=eos-main:d461b80d
  commit=$(docker image inspect --format '{{index .Config.Labels "eos.commit"}}' "$image")
  if [[ $commit != d461b80d1173d0b73cea7ac2406ca5f530e52236 ]]; then
    echo "Falscher EOS-Stand in $image ($commit)" >&2
    exit 1
  fi
  mkdir -p "$tmp"/o/{jahr,tempo/cases,rust} "$tmp"/data/{gross,fixtures}
  cp "$bench"/jahr/{realcfg,ohm_core}.py "$tmp/o/jahr/"
  cp "$bench"/tempo/cases/*.json "$tmp/o/tempo/cases/"
  cp "$here/kern-ziel/kern_gen.py" "$tmp/o/rust/"
  # Nur die Quellenangabe des Generators ändern. Python läuft im geprüften Image.
  sed 's/eos-ohmrakel42 5ac39467 (release)/Akkudoktor-EOS main d461b80d/' \
    "$bench/rust-release/dump_fixtures.py" > "$tmp/o/rust/dump_fixtures.py"
  oracle() (
    dir=$1
    script=$2
    shift 2
    cid=$(docker create --init --network none --pull never --cpus 3 --memory 5g --user 0 -w /tmp \
      -e HOME=/tmp/h -e NUMBA_CACHE_DIR=/tmp/numba-cache -e PYTHONDONTWRITEBYTECODE=1 \
      --entrypoint /work/.venv/bin/python "$image" "/o/rust/$script" /tmp/out "$@")
    trap 'docker rm -f "$cid" >/dev/null' EXIT
    docker cp -q "$tmp/o" "$cid:/"
    docker start -a "$cid"
    docker cp -q "$cid:/tmp/out/." "$dir/"
  )
  oracle "$tmp/data/gross" kern_gen.py 300 48 3000
  args=()
  while read -r hash path; do
    if [[ $path == fixtures/*.json ]]; then
      name=${path#fixtures/}
      args+=("${name%.json}")
    fi
  done < "$manifest"
  # Getrennte Container und Ausgaben pro Teilmenge, wie bei der Referenzaufnahme.
  pids=()
  for i in 0 1 2 3; do
    mkdir "$tmp/$i"
    batch=()
    for ((j=i; j<${#args[@]}; j+=4)); do batch+=("${args[j]}"); done
    oracle "$tmp/$i" dump_fixtures.py "${batch[@]}" &
    pids+=("$!")
  done
  failed=0
  for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
  if (( failed )); then exit 1; fi
  cp "$tmp"/[0-3]/*.json "$tmp/data/fixtures/"
  verify "$tmp/data"
  mv "$tmp/data" "$dest"
)
if [[ ! -d $dest ]]; then generate; fi
verify "$dest"
scripts/in-builder.sh bash -ec '
  export KERN_SOLL=/w/target/ohm-d461b80d/gross/kern_soll.json
  export OHMRAKEL_FIXTURES=/w/target/ohm-d461b80d/fixtures
  cargo test --locked -p eos-ohmrakel --lib large_comparison -- --ignored --nocapture
  cargo test --release --locked -p eos-ohmrakel --test parity -- --ignored
'
