#!/usr/bin/env bash
# abendbau.sh — kompletter lokaler Liefer-Durchlauf von DVhub 1.1 (nichts wird veröffentlicht: kein Push, keine
# Registry, kein GitHub-Release; nur Bau-VM rs-build, nur 127.0.0.1/--network none, keine Geräte).
#   scripts/abendbau.sh --key PFAD [--vorlagen-bauen] [--ohne-tests] [--schreiben MIN]
# --key PFAD          privater SSH-Schlüssel zum Signieren der Pakete (neben PFAD.pub; für Tests ein Wegwerf-Schlüssel,
#                     `ssh-keygen -t ed25519 -N '' -f PFAD`). Der Schlüssel wird nur gelesen, nie ausgegeben oder kopiert.
# --vorlagen-bauen    fehlende Vorlagen (1.0.13-Referenz-Image, Node-Kombi, Box-Images) selbst bauen; ohne diese Option
#                     meldet das Skript nur, was fehlt, und endet mit Exit-Code 3 (kein --privileged, keine Fremd-Images).
# --ohne-tests        nur Werkzeuge, Images und Pakete bauen
# --nur-arm64         ohne armv7-Images und -Tests (wenn qemu-arm in der Bau-VM fehlt); das Ergebnis nennt die Lücke
# --schreiben MIN     zusätzlich schreiben.sh (Schreibmenge, MIN Minuten; Vorgabe: aus)
# Ablauf (nacheinander, nie parallel): Vorprüfung → ohmrakel-bench (arm64, armv7) → vier Images (arm64/armv7, Kombi und
# App ohne DB) → Debian-Pakete arm64+amd64 → Pakete arm64+armhf → support-login (+Mutanten m1–m4 müssen rot sein), grund, sonder, rueckweg, budget,
# stack-rss (armv7 ohne DB 180 MiB, armv7 Kombi 476 MiB; NUR FUNKTIONSTEST unter qemu-user, die Speicherzahlen sind nicht
# gültig – jeder Prozess trägt den Emulator mit; die Abnahme für Autarq ist packaging/test/autarq-180/autarq-180.sh), box-frisch, box-rueckweg → Tabelle. Exit-Code ≠ 0 bei Rot.
# Ausgaben dauerhaft in bench-out/p19/abend/<sha9>-<zeit>/ (ergebnis.txt, je Schritt <nr>-<name>.log).
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd); cd "$ROOT"
KEY="" VORLAGEN=0 TESTS=1 SCHREIBEN=0 ARM7=1
while [ $# -gt 0 ]; do case "$1" in
  --key) KEY=$2; shift 2;; --vorlagen-bauen) VORLAGEN=1; shift;; --ohne-tests) TESTS=0; shift;; --nur-arm64) ARM7=0; shift;;
  --schreiben) SCHREIBEN=$2; shift 2;; *) sed -n '2,18p' "$0" >&2; exit 2;; esac; done
export DOCKER_HOST=${DOCKER_HOST:-unix://$HOME/.colima/rs-build/docker.sock}
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-3}
NODE_REPO=${NODE_REPO:-$HOME/Projects/DVhub}
NODE_REF=$(sed -n 's/^ref=//p' testdata/vectors/PIN.txt)
NODE_APP=${NODE_APP_IMAGE:-bikinibottomcapital/dvhub:p14a-p3-test-1}
NODE_KOMBI=dvhub-rs-p19-node1013:${NODE_REF:0:9}
GO_CACHE=${GOMODCACHE_HOST:-$HOME/.worktrees/.dvhub-go-cache}
OHM_FIX=${OHM_FIX:-$HOME/Projects/eos-bench/ohmrakel42/rust-release/fixtures}

# ---- Vorprüfung ------------------------------------------------------------------------------------------------
fehlt=()
[ -n "$KEY" ] && [ -f "$KEY" ] && [ -f "$KEY.pub" ] || fehlt+=("Schlüssel: --key PFAD mit PFAD und PFAD.pub (Wegwerf: ssh-keygen -t ed25519 -N '' -f PFAD)")
git diff --quiet HEAD -- && [ -z "$(git ls-files --others --exclude-standard -- crates docker packaging scripts ui-1.1 Cargo.toml Cargo.lock)" ] \
  || fehlt+=("ungesicherte Änderungen im Arbeitsbaum — erst committen (build.sh und build-release.sh verweigern sonst)")
[ -S "${DOCKER_HOST#unix://}" ] && docker info >/dev/null 2>&1 || fehlt+=("Bau-VM nicht erreichbar: $DOCKER_HOST (colima start -p rs-build)")
if [ ${#fehlt[@]} = 0 ]; then
  [ "$ARM7" = 0 ] || [ "$(docker run --rm --platform linux/arm/v7 alpine:latest uname -m 2>/dev/null)" = armv7l ] \
    || fehlt+=("qemu-arm in der Bau-VM nicht registriert (armv7 gibt „exec format error“); einmalig: docker run --privileged --rm tonistiigi/binfmt --install arm — braucht Christins OK, das Skript tut es nicht")
  [ -d "$GO_CACHE/pkg/mod" ] || fehlt+=("Go-Modulcache fehlt: $GO_CACHE/pkg/mod (in rs-build eingebundenen Ordner anlegen, GOMODCACHE_HOST)")
  docker run --rm -v "$GO_CACHE:/g:ro" alpine:latest test -d /g/pkg/mod 2>/dev/null || fehlt+=("Go-Modulcache $GO_CACHE ist in der Bau-VM nicht sichtbar (nicht eingebundener Ordner)")
  [ -d "$OHM_FIX" ] || fehlt+=("OHMRAKEL-Aufnahmen fehlen: $OHM_FIX")
  docker run --rm alpine:latest getent hosts dl-cdn.alpinelinux.org >/dev/null 2>&1 \
    || echo "WARNUNG: DNS in der Bau-VM antwortet nicht — frische Pakete/Images (apk, Pull) scheitern; bereits gebaute Schichten kommen aus dem Cache"
  VOR=()
  docker image inspect "$NODE_APP" >/dev/null 2>&1 || VOR+=(node-app)
  docker image inspect "$NODE_KOMBI" >/dev/null 2>&1 || VOR+=(node-kombi)
  for b in box:1 boxfrisch:2; do docker image inspect "dvhub-rs-p19-${b%%:*}:${b##*:}" >/dev/null 2>&1 || VOR+=("${b%%:*}"); done
  NPKG=${NODE_PAKET:-$(ls "$ROOT"/bench-out/p19/node-paket/*/dvhub-1.0.*-arm64.tar.gz 2>/dev/null | tail -n 1)}
  [ -f "${NPKG:-}" ] || fehlt+=("1.0.13-Paket fehlt (NODE_PAKET=…-arm64.tar.gz oder bench-out/p19/node-paket/*/)")
  if [ ${#VOR[@]} -gt 0 ] && [ "$VORLAGEN" = 0 ]; then
    fehlt+=("Vorlagen fehlen: ${VOR[*]} (Referenz-Image $NODE_APP, Node-Kombi $NODE_KOMBI, Box-Images) — mit --vorlagen-bauen bauen lassen")
  fi
fi
if [ ${#fehlt[@]} -gt 0 ]; then echo "abendbau: Voraussetzungen fehlen:" >&2; printf '  - %s\n' "${fehlt[@]}" >&2; exit 3; fi

SHA=$(git rev-parse HEAD); SHA9=${SHA:0:9}
OUT=$ROOT/bench-out/p19/abend/$SHA9-$(date +%Y%m%d-%H%M%S); mkdir -p "$OUT"
ERG=$OUT/ergebnis.tsv; : > "$ERG"
export P19_TMP=$OUT/tmp; mkdir -p "$P19_TMP"   # Arbeitsordner der Tests (statt eines festen Pfads)
T0=$(date +%s); N=0; ROT=0
echo "abendbau: $SHA ($(git rev-parse --abbrev-ref HEAD)), Ausgaben $OUT"
# schritt <name> <befehl …>: Protokoll in $OUT/<nr>-<name>.log, Ergebnis OK/ROT nach Exit-Code; Weitermachen auch bei Rot.
schritt() {
  local name=$1 log s rc d erg; shift; N=$((N + 1)); log=$(printf '%s/%02d-%s.log' "$OUT" "$N" "$name"); s=$(date +%s)
  printf '%-34s ' "$name"; "$@" > "$log" 2>&1; rc=$?
  d=$(( $(date +%s) - s )); [ $rc = 0 ] && st=OK || { st=ROT; ROT=$((ROT + 1)); }
  erg=$(grep -E '^ERGEBNIS' "$log" | tail -n 1)
  printf '%s\t%s\t%ss\t%s\t%s\n' "$name" "$st" "$d" "$rc" "$erg" >> "$ERG"; echo "$st (${d}s) ${erg}"
  return $rc
}

# ---- Vorlagen (nur mit --vorlagen-bauen) ---------------------------------------------------------------------------
vorlage_node_app() {
  local c=$ROOT/bench-out/p19/tmp/nodectx; rm -rf "$c"; mkdir -p "$c"; git -C "$NODE_REPO" archive "$NODE_REF" | tar -x -C "$c"
  ( cd "$c" && docker buildx build --platform linux/arm64 --build-arg VCS_REF="$NODE_REF" --build-arg APP_VERSION=1.0.13 -t "$NODE_APP" --load . ); local rc=$?
  rm -rf "$c"; return $rc
}
if [ "$VORLAGEN" = 1 ]; then
  for v in "${VOR[@]:-}"; do case "$v" in
    node-app) schritt vorlage-node-app vorlage_node_app ;;
    node-kombi) schritt vorlage-node-kombi docker/energylink/test/node-kombi-bau.sh ;;
    box) schritt vorlage-box docker build -q -f packaging/test/Box.Dockerfile -t dvhub-rs-p19-box:1 packaging/test ;;
    boxfrisch) schritt vorlage-boxfrisch docker build -q -f packaging/test/BoxFrisch.Dockerfile -t dvhub-rs-p19-boxfrisch:2 packaging/test ;;
  esac; done
fi

# ---- Bau -----------------------------------------------------------------------------------------------------------
werkzeug() { # ohmrakel-bench je Plattform (für budget.sh und stack-rss.sh)
  local pair a t rc=0
  for pair in arm64:aarch64-unknown-linux-musl arm:armv7-unknown-linux-musleabihf; do a=${pair%%:*}; t=${pair#*:}
    mkdir -p "bench-out/p19/werkzeug/$a"
    nice -n 15 scripts/in-builder.sh sh -c "cargo clean -q -p eos-ohmrakel --target $t 2>/dev/null; cargo zigbuild -q --release --locked -p eos-ohmrakel --bin ohmrakel-bench --target $t && install -D -m 0755 \$CARGO_TARGET_DIR/$t/release/ohmrakel-bench /w/bench-out/p19/werkzeug/$a/ohmrakel-bench" || rc=1
    ls -l "bench-out/p19/werkzeug/$a/ohmrakel-bench"
  done; return $rc
}
schritt werkzeug-ohmrakel-bench werkzeug
IMG=dvhub-rs-p19-energylink:$SHA9; IMG7=$IMG-armv7; APP=dvhub-rs-p19-app:$SHA9; APP7=$APP-armv7
schritt image-arm64-kombi docker/energylink/build.sh
[ "$ARM7" = 0 ] || schritt image-armv7-kombi env PLATFORMS=linux/arm/v7 docker/energylink/build.sh
schritt image-arm64-app env DB=extern docker/energylink/build.sh
[ "$ARM7" = 0 ] || schritt image-armv7-app env DB=extern PLATFORMS=linux/arm/v7 docker/energylink/build.sh
SIGNERS=$OUT/allowed_signers
echo "dvhub-release namespaces=\"dvhub-release,dvhub-release-index,dvhub-release-dev,dvhub-release-index-dev\" $(cat "$KEY.pub")" > "$SIGNERS"
# Debian-Pakete (docker-frei, packaging/deb) aus den Kombi-Images; Kanal nach der Cargo-Version. Hochladen nach apt.dvhub.de
# ist ein eigener Schritt von Hand (paketquelle.sh, veroeffentlichen.sh) und braucht Christins Freigabe.
DEB_ARCH=arm64
if [ "$(docker run --rm --platform linux/amd64 alpine:latest uname -m 2>/dev/null)" = x86_64 ]; then
  schritt image-amd64-kombi env PLATFORMS=linux/amd64 docker/energylink/build.sh && DEB_ARCH=arm64,amd64
else
  echo "LÜCKE: kein amd64-Paket (die Bau-VM kann keine amd64-Programme ausführen)"
  printf 'deb-amd64\tFEHLT\t0s\t-\tLÜCKE: Bau-VM ohne amd64\n' >> "$ERG"
fi
KANAL=dev
if grep -qE '^version = "[0-9]+\.[0-9]+\.[0-9]+"$' Cargo.toml; then KANAL=stable; fi
schritt deb packaging/deb/build-deb.sh --arch "$DEB_ARCH" --channel "$KANAL" --out "$OUT/deb"
schritt pakete-arm64-armhf packaging/build-release.sh --arch arm64,armhf --out "$OUT/pakete" --key "$KEY" --allowed-signers "$SIGNERS"

# ---- Tests ---------------------------------------------------------------------------------------------------------
if [ "$TESTS" = 1 ]; then
  T=docker/energylink/test
  mutanten() { local m rc=0; for m in m1 m2 m3 m4; do
      if MUTANT=$m $T/support-login.sh "$IMG" > "$OUT/support-login-$m.txt" 2>&1; then echo "Mutant $m NICHT rot — Test taugt nicht"; rc=1; else echo "Mutant $m rot (richtig)"; fi; done
      echo "ERGEBNIS 4 Mutanten, $rc nicht erkannt"; return $rc; }
  docker image inspect "$IMG" >/dev/null 2>&1 && {
    schritt support-login $T/support-login.sh "$IMG"
    schritt support-login-mutanten mutanten
    schritt grund $T/grund.sh "$IMG"
    schritt sonder $T/sonder.sh "$IMG"
    schritt rueckweg $T/rueckweg.sh "$IMG" "$NODE_KOMBI"
    schritt budget-384-1 $T/budget.sh "$IMG" 384 1
    [ "$SCHREIBEN" = 0 ] || schritt "schreiben-${SCHREIBEN}min" $T/schreiben.sh "$IMG" "$SCHREIBEN" 1
  }
  [ "$ARM7" = 1 ] && docker image inspect "$APP7" >/dev/null 2>&1 && schritt stack-rss-armv7-ohne-db-funktionstest $T/stack-rss.sh "$APP7" ohne-db
  [ "$ARM7" = 1 ] && docker image inspect "$IMG7" >/dev/null 2>&1 && schritt stack-rss-armv7-kombi-funktionstest env MB=476 GRENZE_MB=476 $T/stack-rss.sh "$IMG7" kombi
  schritt deb-skripte packaging/test/deb.sh
  PK=$(ls -d "$OUT"/pakete 2>/dev/null)
  [ -f "$PK/VERSION" ] && {
    schritt box-frisch env P19_KEY="$KEY" packaging/test/box-frisch.sh "$PK"
    schritt box-rueckweg env P19_KEY="$KEY" packaging/test/box-rueckweg.sh "$NPKG" "$PK"
  }
fi

# ---- Tabelle -------------------------------------------------------------------------------------------------------
{
echo; echo "== Ergebnis $SHA9 ($(( $(date +%s) - T0 )) s gesamt) — Ausgaben: $OUT"
printf '%-34s %-4s %-7s %s\n' Schritt Stand Dauer "Test-Ergebnis"
awk -F'\t' '{printf "%-34s %-4s %-7s %s\n", $1, $2, $3, $5}' "$ERG"
echo; echo "-- Images (Größe komprimiert, Download)"
for i in "$IMG" "$IMG7" "$APP" "$APP7"; do docker image inspect -f '{{.RepoTags}} {{.Os}}/{{.Architecture}}{{.Variant}}' "$i" 2>/dev/null | tr -d '[]' | awk -v s="$(docker image inspect -f '{{.Size}}' "$i" 2>/dev/null)" '{printf "%-62s %6.0f MB\n", $0, s/1e6}'; done
echo; echo "-- Pakete und Programme (sha256)"
( cd "$OUT/pakete" 2>/dev/null && for f in *.tar.gz; do printf '%s  %s  %.1f MB\n' "$(shasum -a 256 "$f" | cut -d' ' -f1)" "$f" "$(echo "$(wc -c < "$f") / 1048576" | bc -l)"; done )
[ -f "bench-out/p19/ctx-$SHA/bins/SHA256SUMS" ] && sed 's/^/  /' "bench-out/p19/ctx-$SHA/bins/SHA256SUMS"
echo; echo "-- Speicher (RAM)"
for f in "$OUT"/*budget*.log "$OUT"/*stack-rss*.log; do [ -f "$f" ] || continue; echo "$(basename "$f")$(case "$f" in (*armv7*) echo ' (qemu-user: Speicherzahlen NICHT gültig, nur Funktionstest; Maß: packaging/test/autarq-180)';; esac):"
  grep -E "Leerlauf frisch|Leerlauf:|Spitze mit OHMRAKEL|CPU last:|^== nach Last" "$f" | cut -c1-210 | sed 's/^/  /'; done
[ "$ARM7" = 1 ] || { echo; echo "LÜCKE: armv7-Images und armv7-Tests nicht gelaufen (--nur-arm64)"; }
echo; [ "$ROT" = 0 ] && echo "GESAMT: alles OK" || echo "GESAMT: $ROT Schritt(e) ROT"
} | tee "$OUT/ergebnis.txt"
[ "$ROT" = 0 ]
