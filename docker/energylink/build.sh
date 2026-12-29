#!/usr/bin/env bash
# Baut das EnergyLink-Image von DVhub 1.1 reproduzierbar je Commit (nur lokal, kein Push, keine Registry).
#   docker/energylink/build.sh                      arm64, Tag dvhub-rs-p19-energylink:<sha9>
#   PLATFORMS=linux/arm64,linux/amd64 docker/energylink/build.sh
# Umgebung:
#   PLATFORMS   linux/arm64 (Vorgabe), linux/amd64, linux/arm/v7 (Komma-Liste)
#   TAG         Image-Name (Vorgabe dvhub-rs-p19-energylink:<sha9>[-schlank])
#   BETRIEB     voll (Vorgabe, wie 1.0.x mit VPN/Fern-Support/mDNS) | schlank
#   DB          intern (Vorgabe, Kombi-Container) | extern (nur DVhub für docker/compose.yml, Tag dvhub-rs-p19-app:<sha9>)
#   NODE_REF    Stand von Oberfläche/Profilen (Vorgabe: dieser Commit), NODE_REPO (dieses Repo)
#   TS_IMAGE    PostgreSQL/TimescaleDB wie 1.0.x (armv7: offizielles timescale/timescaledb, gleiche Version)
#   GO_IMAGE    Go-Bau (Vorgabe: golang:<GO_VERSION aus dem Node-Dockerfile>-alpine)
#   GOMODCACHE_HOST  Go-Module (offline, GOPROXY=off), Vorgabe ~/.worktrees/.dvhub-go-cache (in rs-build eingebunden)
#   BINS_ONLY=1 nur dvhub und dvhub-eebus je Plattform bauen (für packaging/build-release.sh), kein Image
#   P19_DIRTY=1 baut auch mit ungesicherten Änderungen (Tag bekommt -dirty, nur zum Probieren)
#   DOCKER_HOST wie scripts/in-builder.sh (Vorgabe: Colima rs-p19, dann rs-build)
# Reproduzierbar: dvhub (cargo --locked, gleiche Toolchain im Bau-Image), dvhub-eebus (Go-Version und go.sum des
# Node-Stands, ohne Netz gebaut) und die Node-Dateien (git archive am Pin) sind je Commit bitgleich; ihre sha256
# stehen in bench-out/p19/ctx-<sha>/bins/SHA256SUMS und werden im Bau geprüft. Die Alpine-Pakete kommen aus dem
# 3.23-Zweig zum Bauzeitpunkt (Liste im Image: /usr/share/dvhub/pakete.txt).
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$ROOT"
if [ -z "${DOCKER_HOST:-}" ]; then
  for p in rs-p19 rs-build; do
    if [ -S "$HOME/.colima/$p/docker.sock" ]; then export DOCKER_HOST="unix://$HOME/.colima/$p/docker.sock"; break; fi
  done
fi
PLATFORMS=${PLATFORMS:-linux/arm64}
BETRIEB=${BETRIEB:-voll}
DB=${DB:-intern}
case "$DB" in
  intern) DB_ARGS=(--build-arg DB=intern --build-arg UPDATE_VIA=image); NAME=dvhub-rs-p19-energylink ;;
  extern) DB_ARGS=(--build-arg DB=extern --build-arg APP_CONFIG=/etc/dvhub/config.json --build-arg APP_DATA_DIR=/var/lib/dvhub
            --build-arg PG_BIN_DIR=/usr/libexec/postgresql17
            # Wie das 1.0.x-Image: OpenVPN 2.7 richtet den Tunnel selbst ein (netlink). Das 2.6 aus Alpine 3.23 ruft
            # /sbin/ip auf, und das sperrt `--script-security 0` in dvhub-vpn (Anlage, 14.12.2026).
            --build-arg ALPINE_IMAGE=alpine:3.25); NAME=dvhub-rs-p19-app ;;
  *) echo "build.sh: DB=intern|extern" >&2; exit 2 ;;
esac
# Oberfläche, Profile und Hilfsskripte aus demselben Commit (PIN.txt gilt nur für die Golden-Vektoren).
NODE_REPO=${NODE_REPO:-$PWD}
NODE_REF=${NODE_REF:-HEAD}
# armv7: timescaledb-slim gibt es dafür nicht → eigener Bau aus dem offiziellen Image (gleiche Version, der Bau
# übernimmt daraus nur Server, Werkzeuge und die TimescaleDB-Erweiterung, Tag-Endung -armv7).
case ",$PLATFORMS," in
  *,linux/arm/v7,*) [ "$PLATFORMS" = linux/arm/v7 ] || [ "${BINS_ONLY:-0}" = 1 ] || { echo "build.sh: linux/arm/v7 einzeln bauen (anderes TimescaleDB-Image)" >&2; exit 2; }
    TS_IMAGE=${TS_IMAGE:-docker.io/timescale/timescaledb:2.30.2-pg17}; ARCHSUFFIX=-armv7 ;;
  *) TS_IMAGE=${TS_IMAGE:-docker.io/bikinibottomcapital/timescaledb-slim:2.30.2-pg17}; ARCHSUFFIX="" ;;
esac
# Einzeln gebautes amd64 bekommt eine eigene Endung (sonst überschreibt es das arm64-Image desselben Commits).
[ "$PLATFORMS" = linux/amd64 ] && ARCHSUFFIX=-amd64
# Go-Module (offline): Vorgabe liegt unter ~/.worktrees, das die Bau-VM rs-build einbindet (~/.cache ist dort NICHT
# eingebunden, der Container sah ein leeres Verzeichnis). Fehlt der Ordner, wird er einmal aus dem alten Ort befüllt.
GOMODCACHE_HOST=${GOMODCACHE_HOST:-$HOME/.worktrees/.dvhub-go-cache}
if [ ! -d "$GOMODCACHE_HOST/pkg/mod" ] && [ -d "$HOME/.cache/dvhub-go/gopath/pkg/mod" ]; then
  mkdir -p "$GOMODCACHE_HOST" && cp -R "$HOME/.cache/dvhub-go/gopath/." "$GOMODCACHE_HOST/"
fi
[ -d "$GOMODCACHE_HOST/pkg/mod" ] || { echo "build.sh: Go-Modulcache fehlt ($GOMODCACHE_HOST/pkg/mod) — in einem von der Bau-VM eingebundenen Ordner anlegen (GOMODCACHE_HOST)" >&2; exit 1; }

VCS_REF=$(git rev-parse HEAD)
# Auch packaging/ und ui-1.1/: Profile und Oberflächen-Ergänzungen kommen unten direkt aus dem Arbeitsordner
# (profile-einhaengen.py, ui-einhaengen.py). Gleiche Liste wie packaging/build-release.sh und scripts/abendbau.sh.
if ! git diff --quiet HEAD -- || [ -n "$(git ls-files --others --exclude-standard -- crates docker packaging scripts ui-1.1 Cargo.toml Cargo.lock)" ]; then
  [ "${P19_DIRTY:-0}" = 1 ] || { echo "build.sh: ungesicherte Änderungen — erst committen (oder P19_DIRTY=1 zum Probieren)" >&2; exit 1; }
  VCS_REF="$VCS_REF-dirty"
fi
NODE_REF=$(git -C "$NODE_REPO" rev-parse --verify "$NODE_REF^{commit}")
APP_VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
SUFFIX=""; [ "$BETRIEB" = voll ] || SUFFIX="-$BETRIEB"
SHA9=${VCS_REF:0:9}; case "$VCS_REF" in *-dirty) SHA9="$SHA9-dirty";; esac
TAG=${TAG:-$NAME:$SHA9$SUFFIX$ARCHSUFFIX}
CTX=bench-out/p19/ctx-$VCS_REF
echo "build.sh: dvhub-rs $VCS_REF, Node $NODE_REF, $PLATFORMS, $BETRIEB -> $TAG (Docker ${DOCKER_HOST:-Standard-Socket})"

# 1) Node-Dateien am Pin (nur lesen, git archive; nie im Node-Repo auschecken).
rm -rf "$CTX"; mkdir -p "$CTX/node" "$CTX/bins"
git -C "$NODE_REPO" archive "$NODE_REF" dvhub/public dvhub/hersteller dvhub/config.example.json \
  dvhub/eebus/go dvhub-vpn.sh dvhub-modbus-redirect.sh docker/dvhub-healthcheck.sh LICENSE.md LICENSE-ECL-1.0.md THIRD-PARTY-LICENSES.md \
  | tar -x -C "$CTX/node"
# Herstellerprofile nur in 1.1 (packaging/hersteller/, z. B. FoxESS mit Akku-Steuerung) neben die des Node-Stands, mit Hash-Eintrag.
python3 -I scripts/profile-einhaengen.py "$CTX/node/dvhub/hersteller"
# Hinweise Dritter für 1.1 (Rust-Abhängigkeiten, pvlib-Tabellen): neben THIRD-PARTY-LICENSES.md des Node-Stands.
cp packaging/THIRD-PARTY-1.1.md "$CTX/node/THIRD-PARTY-1.1.md"
# Kombi-Container: kein Installer auf dem Gerät, die Plattform tauscht den Container (Hinweis in der Oberfläche).
if [ "${DB:-intern}" != extern ]; then
  python3 - "$CTX/node/dvhub/public/tools.js" <<'PY'
import re,sys
p=sys.argv[1]; s=open(p,encoding="utf-8").read()
s,n=re.subn(r"(if \(rt\.kind === 'container'\) text \+= )'[^'\n]*';", r"\1' — neue Versionen kommen über die Geräteplattform (Container-Tausch, Daten bleiben erhalten)';", s)
sys.exit("build.sh: Update-Hinweis in tools.js nicht gefunden") if n!=1 else open(p,"w",encoding="utf-8").write(s)
PY
fi
# 1.1-Ergänzungen der Oberfläche (ui-1.1/, z. B. weitere E-Autos): dasselbe Skript wie im Paketbau; bricht laut ab.
python3 -I scripts/ui-einhaengen.py "$CTX/node/dvhub/public"
GO_VERSION=$(git -C "$NODE_REPO" show "$NODE_REF:Dockerfile" | sed -n 's/^ARG GO_VERSION=//p' | head -n 1)
GO_IMAGE=${GO_IMAGE:-golang:$GO_VERSION-alpine}

arch_of() { case "$1" in linux/arm64) echo arm64;; linux/amd64) echo amd64;; linux/arm/v7) echo arm;; *) return 1;; esac; }
rust_target() { case "$1" in arm64) echo aarch64-unknown-linux-musl;; amd64) echo x86_64-unknown-linux-musl;; arm) echo armv7-unknown-linux-musleabihf;; esac; }

# 2) dvhub-eebus offline (GOPROXY=off, Module aus dem Cache, go.sum des Node-Stands), alle Ziele quer gebaut.
GOARCHS=""
for pl in ${PLATFORMS//,/ }; do a=$(arch_of "$pl") || { echo "Plattform $pl unbekannt" >&2; exit 2; }; GOARCHS="$GOARCHS $a"; done
mkdir -p bench-out/p19/gocache
# Auf Linux muss der aufrufende Nutzer den Kontext beim nächsten Bau wieder löschen können.
# Deshalb die Ausgabeordner vor dem Start der als root laufenden Bau-Container anlegen.
for a in $GOARCHS; do mkdir -p "$CTX/bins/$a"; done
docker run --rm --network none \
  -v "$ROOT/$CTX/node/dvhub/eebus:/src/eebus:ro" -v "$GOMODCACHE_HOST:/gopath:ro" \
  -v "$ROOT/bench-out/p19/gocache:/gocache" -v "$ROOT/$CTX/bins:/out" \
  -e GOMODCACHE=/gopath/pkg/mod -e GOCACHE=/gocache -e GOPROXY=off -e GOFLAGS=-mod=readonly -e GOTOOLCHAIN=local \
  -w /src/eebus/go "$GO_IMAGE" sh -c '
    set -e
    for a in '"$GOARCHS"'; do
      CGO_ENABLED=0 GOOS=linux GOARCH=$a GOARM=7 go build -mod=readonly -buildvcs=false -trimpath -ldflags "-s -w -buildid=" -o /out/$a/dvhub-eebus .
    done
    echo "go+eebus-go@$(go list -m -f "{{.Version}}" github.com/enbility/eebus-go) ($(go version | cut -d" " -f3))" > /out/dvhub-eebus.version'

# 3) dvhub (Rust) je Ziel über den Bau-Container (scripts/in-builder.sh, target im Volume rs-target-19).
for a in $GOARCHS; do
  t=$(rust_target "$a")
  CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2} nice -n 15 scripts/in-builder.sh sh -c \
    "cargo zigbuild -q --release --locked -p dvhub --target $t && install -D -m 0755 \$CARGO_TARGET_DIR/$t/release/dvhub /w/$CTX/bins/$a/dvhub"
done
( cd "$CTX/bins" && find . -type f -name 'dvhub*' ! -name '*.version' | sed 's|^\./||' | sort | xargs sha256sum > SHA256SUMS )
cat "$CTX/bins/SHA256SUMS"
# BINS_ONLY=1: nur die Programme (für die nativen Pakete, packaging/build-release.sh), kein Image.
if [ "${BINS_ONLY:-0}" = 1 ]; then echo "build.sh: Programme in $CTX/bins"; exit 0; fi

# 4) Bild. TimescaleDB-Image je Plattform vorhanden? (Pull nur lesend; nie Push.)
for pl in ${PLATFORMS//,/ }; do
  docker image inspect --platform "$pl" "$TS_IMAGE" >/dev/null 2>&1 || docker pull -q --platform "$pl" "$TS_IMAGE" >/dev/null
done
# --load geht auch mit mehreren Plattformen (containerd-Image-Speicher in Colima).
OUT_ARGS=(--load)
docker buildx build --platform "$PLATFORMS" \
  --build-context ts="docker-image://$TS_IMAGE" \
  --build-context bins="$CTX/bins" \
  --build-context node="$CTX/node" \
  --build-arg BETRIEB="$BETRIEB" "${DB_ARGS[@]}" --build-arg VCS_REF="$VCS_REF" --build-arg APP_VERSION="$APP_VERSION" \
  --build-arg NODE_REF="$NODE_REF" \
  -f docker/energylink/Dockerfile -t "$TAG" "${OUT_ARGS[@]}" docker/energylink
echo "$TAG" > "$CTX/TAG"
echo "build.sh: fertig $TAG"
