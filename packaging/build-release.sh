#!/usr/bin/env bash
# build-release.sh — natives Release-Paket von DVhub 1.1 im Format der 1.0.x-Pakete (docs/release-pakete.md des
# Node-Stands): dvhub-<version>-<arch>.tar.gz mit .dvhub-release.json, sodass `dvhub-release install` einer 1.0.x-Box
# es annimmt und `dvhub-release rollback` wieder auf 1.0.x umschaltet. Nur lokal; nichts wird veröffentlicht.
#   packaging/build-release.sh [--channel dev|stable] [--arch arm64,amd64,armhf] [--out DIR] [--key PFAD|--no-sign]
#                              [--allowed-signers DATEI]
# Kanal dev (Vorgabe): Bei RCs bleibt die Cargo-Version erhalten, sonst mit Zeitstempel und Commit; Signatur im
# Namensraum dvhub-release-dev. Kanal stable: Cargo-Version muss X.Y.Z sein (packaging/version.sh), Manifest mit Kanal
# stable und Tag vX.Y.Z, Signatur im Namensraum dvhub-release (Release-Schlüssel; mit 1Password: --key auf eine Kopie der
# .pub mit 0600 und SSH_AUTH_SOCK auf den 1Password-Agenten).
# Neben den Paketen entsteht release.json für scripts/release/publish-release.sh (Kanal-Index, GitHub-Release).
# Reproduzierbar: gleiche Programme (docker/energylink/build.sh BINS_ONLY=1, je Commit bitgleich), Node-Dateien per
# git archive am Pin, tar sortiert mit mtime = Commit-Zeit, Besitzer 0/0, gzip mtime 0.
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd); cd "$ROOT"
ARCHS=arm64 OUT="" KEY="" SIGN=1 SIGNERS="" CHANNEL=dev
while [ $# -gt 0 ]; do case "$1" in
  --arch) ARCHS=$2; shift 2;; --out) OUT=$2; shift 2;; --key) KEY=$2; shift 2;; --no-sign) SIGN=0; shift;;
  --allowed-signers) SIGNERS=$2; shift 2;; --channel) CHANNEL=$2; shift 2;;
  *) echo "Aufruf: $0 [--channel dev|stable] [--arch a,b] [--out DIR] [--key PFAD|--no-sign] [--allowed-signers DATEI]" >&2; exit 2;; esac; done
case "$CHANNEL" in dev) NS=dvhub-release-dev ;; stable) NS=dvhub-release ;; *) echo "build-release: --channel dev|stable" >&2; exit 2 ;; esac
[ "$SIGN" = 0 ] || [ -f "$KEY" ] || { echo "build-release: Schlüssel fehlt (--key PFAD oder --no-sign)" >&2; exit 2; }
git diff --quiet HEAD -- || { echo "build-release: ungesicherte Änderungen — erst committen" >&2; exit 1; }
# Neue Dateien sieht „git diff“ nicht; Profile, Skripte und Oberfläche kommen aber ordnerweise ins Paket.
NEU=$(git ls-files --others --exclude-standard -- crates docker packaging scripts ui-1.1 Cargo.toml Cargo.lock)
[ -z "$NEU" ] || { printf 'build-release: nicht eingecheckte Dateien — erst committen oder wegräumen:\n%s\n' "$NEU" >&2; exit 1; }
SHA=$(git rev-parse HEAD); CT=$(git show -s --format=%ct HEAD)
BASE=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
source packaging/version.sh
release_versions "$BASE" "$CHANNEL" "$CT" "$SHA"
TAG=""; [ "$CHANNEL" != stable ] || TAG="v$VERSION"
# Oberfläche, Profile und Hilfsskripte liegen im selben Repo: immer aus genau diesem Commit (PIN.txt gilt nur für die
# Golden-Vektoren). Sonst fehlten Korrekturen an der Oberfläche im Paket.
export NODE_REPO=${NODE_REPO:-$PWD} NODE_REF=${NODE_REF:-$SHA}
OUT=${OUT:-bench-out/p19/pakete/$VERSION}; mkdir -p "$OUT"
if [ "$CHANNEL" = stable ]; then
  # Gibt es den Tag schon, muss er genau diesen Commit benennen (sonst Pakete für anderen Code unter dem Tag).
  if git rev-parse -q --verify "refs/tags/$TAG" >/dev/null; then
    TC=$(git rev-parse -q --verify "refs/tags/$TAG^{commit}") || { echo "build-release: $TAG benennt keinen Commit — Abbruch" >&2; exit 1; }
    [ "$TC" = "$SHA" ] || { echo "build-release: $TAG zeigt auf ${TC:0:8}, gebaut würde ${SHA:0:8} — Abbruch" >&2; exit 1; }
  fi
fi
# Ein Ordner je Release: publish-release.sh lädt jedes Paket im Ordner hoch, release.json nennt nur die dieses Laufs.
! compgen -G "$OUT/dvhub-*.tar.gz*" >/dev/null && [ ! -e "$OUT/release.json" ] \
  || { echo "build-release: in $OUT liegen schon Pakete/release.json — neuer, leerer Ordner (--out)" >&2; exit 1; }
plat() { case "$1" in arm64) echo linux/arm64;; amd64) echo linux/amd64;; armhf) echo linux/arm/v7;; *) return 1;; esac; }
dock() { case "$1" in arm64) echo arm64;; amd64) echo amd64;; armhf) echo arm;; esac; }
PL=""; for a in ${ARCHS//,/ }; do p=$(plat "$a") || { echo "Architektur $a unbekannt" >&2; exit 2; }; PL="${PL:+$PL,}$p"; done
BINS_ONLY=1 PLATFORMS=$PL docker/energylink/build.sh >"$OUT/programme.log" 2>&1 || { tail -20 "$OUT/programme.log"; exit 1; }
BINS=bench-out/p19/ctx-$SHA/bins
echo "build-release: $VERSION ($SHA, Kanal $CHANNEL), Node-Dateien $NODE_REF, $ARCHS -> $OUT"
ARTEFAKTE="$OUT/.artefakte.jsonl"; : > "$ARTEFAKTE"
ZU_SIGNIEREN=()
# Arbeitsordner: Hakt nur das Löschen (macOS legt nebenher .DS_Store an, „Directory not empty“), ist der Bau trotzdem gut.
T=""; weg() { [ -z "$T" ] || rm -rf "$T" || echo "build-release: Hinweis: Arbeitsordner $T nicht ganz gelöscht" >&2; T=""; }
trap weg EXIT
for a in ${ARCHS//,/ }; do
  T=$(mktemp -d "${TMPDIR:-/tmp}/dvhub-rel.XXXXXX"); R="$T/r"; mkdir -p "$R"
  git -C "$NODE_REPO" archive "$NODE_REF" dvhub/public dvhub/hersteller dvhub/config.example.json dvhub-release.cjs \
    dvhub-vpn.sh dvhub-modbus-redirect.sh dvhub-apt.sh dvhub-setcap.sh dvhub-support-tunnel.sh \
    release-keys/allowed_signers LICENSE.md LICENSE-ECL-1.0.md COMMERCIAL_LICENSE.md THIRD-PARTY-LICENSES.md | tar -x -C "$R"
  python3 -I scripts/profile-einhaengen.py "$R/dvhub/hersteller" >/dev/null   # Profile nur in 1.1 (packaging/hersteller/), mit Hash-Eintrag
  python3 -I scripts/ui-einhaengen.py "$R/dvhub/public"   # 1.1-Ergänzungen der Oberfläche (ui-1.1/), bricht laut ab
  install -m 0644 packaging/THIRD-PARTY-1.1.md "$R/THIRD-PARTY-1.1.md"   # Hinweise Dritter für 1.1 (Rust, pvlib-Tabellen)
  [ -z "$SIGNERS" ] || cp "$SIGNERS" "$R/release-keys/allowed_signers"
  mkdir -p "$R/bin" "$R/dvhub/eebus/dist" "$R/libexec"   # macOS-install kennt kein -D
  install -m 0755 "$BINS/$(dock "$a")/dvhub" "$R/bin/dvhub"
  install -m 0755 "$BINS/$(dock "$a")/dvhub-eebus" "$R/dvhub/eebus/dist/dvhub-eebus"
  install -m 0755 packaging/dvhub-start "$R/libexec/dvhub-start"
  # Hilfsskripte der Box wie im Node-Paket (P19-10): unter libexec ohne .sh; dvhub-release als bash-Ersatz (ohne Node)
  # dvhub-ipsec-link kommt ab 1.1.1 aus diesem Repo (geprüfte Kopie statt Verweis, T14-2/SI-5), nicht aus dem Node-Pin.
  install -m 0755 packaging/dvhub-ipsec-link.sh "$R/libexec/dvhub-ipsec-link"
  for h in dvhub-vpn dvhub-modbus-redirect dvhub-apt dvhub-setcap; do mv "$R/$h.sh" "$R/libexec/$h"; chmod 0755 "$R/libexec/$h"; done
  chmod 0755 "$R/dvhub-support-tunnel.sh"
  install -m 0755 packaging/dvhub-release "$R/libexec/dvhub-release"
  install -m 0755 packaging/dvhub-json "$R/libexec/dvhub-json"
  install -m 0755 packaging/post-update.sh "$R/post-update.sh"
  install -m 0755 packaging/install.sh "$R/install.sh"   # frische Installation/Wiederholung auf der Box
  printf '{\n  "name": "dvhub",\n  "version": "%s",\n  "private": true\n}\n' "$BASE" > "$R/dvhub/package.json"
  F="$OUT/dvhub-$VERSION-$a.tar.gz"
  python3 -I - "$R" "$F" "$VERSION" "$SHA" "$CT" "$a" "$NODE_REF" "$(cat "$BINS/dvhub-eebus.version" 2>/dev/null)" "$CHANNEL" "$TAG" <<'PY' | tee -a "$ARTEFAKTE"
import gzip, hashlib, io, json, os, sys, tarfile
root, out, version, sha, ct, arch, node_ref, eebus, channel, tag = sys.argv[1:11]; ct = int(ct)
files = []
for d, ds, fs in os.walk(root):
    ds.sort()
    for f in sorted(fs):
        p = os.path.join(d, f); rel = os.path.relpath(p, root)
        if os.path.islink(p): files.append({"path": rel, "type": "symlink", "target": os.readlink(p)}); continue
        b = open(p, "rb").read(); x = os.stat(p).st_mode & 0o111
        files.append({"path": rel, "sha256": hashlib.sha256(b).hexdigest(), "size": len(b), "mode": "0755" if x else "0644"})
files.sort(key=lambda f: f["path"])
man = {"format": 1, "name": "dvhub", "version": version, "channel": channel, "tag": tag or None, "git_sha": sha, "commit_time": ct,
       "arch": arch, "node_engine": "", "runtime": "rust", "node_ref": node_ref, "eebus": eebus or None, "files": files}
mb = (json.dumps(man, indent=2, ensure_ascii=False) + "\n").encode()
open(os.path.join(root, ".dvhub-release.json"), "wb").write(mb)
open(out[:-len(".tar.gz")] + ".manifest.json", "wb").write(mb)
raw = io.BytesIO()
with tarfile.open(fileobj=raw, mode="w", format=tarfile.PAX_FORMAT) as t:
    def add(rel, isdir=False):
        p = os.path.join(root, rel) if rel != "." else root
        ti = t.gettarinfo(p, arcname=rel); ti.uid = ti.gid = 0; ti.uname = ti.gname = "root"; ti.mtime = ct
        if ti.isdir(): ti.mode = 0o755
        elif ti.issym(): ti.mode = 0o777
        else: ti.mode = 0o755 if ti.mode & 0o111 else 0o644
        if ti.isreg():
            with open(p, "rb") as fh: t.addfile(ti, fh)
        else: t.addfile(ti)
    dirs = sorted({os.path.dirname(f["path"]) for f in files} | {""})
    allp = set()
    for d in dirs:
        while d: allp.add(d); d = os.path.dirname(d)
    for e in sorted(allp | {".dvhub-release.json"} | {f["path"] for f in files}): add(e)
with open(out, "wb") as fh:
    with gzip.GzipFile(filename="", mode="wb", fileobj=fh, compresslevel=9, mtime=0) as g: g.write(raw.getvalue())
print(json.dumps({"arch": arch, "file": os.path.basename(out), "sha256": hashlib.sha256(open(out, "rb").read()).hexdigest(), "size": os.path.getsize(out), "files": len(files)}))
PY
  ZU_SIGNIEREN+=("$F")
  weg
done
# Alle Pakete in EINEM ssh-keygen-Aufruf: mit 1Password nur eine Freigabe statt einer je Paket.
[ "$SIGN" = 0 ] || ssh-keygen -q -Y sign -f "$KEY" -n "$NS" "${ZU_SIGNIEREN[@]}" >/dev/null
# release.json wie scripts/release/build-release.sh (Node): Grundlage für publish-release.sh (Index-Eintrag, Assets).
# node_engine bleibt leer (kein Node); der 1.0.x-Helfer nimmt ein leeres node_engine an (satisfiesEngine).
python3 -I - "$ARTEFAKTE" "$VERSION" "$CHANNEL" "$TAG" "$SHA" "$CT" > "$OUT/release.json" <<'PY'
import datetime, json, sys
art, version, channel, tag, sha, ct = sys.argv[1:7]
a = {}
for line in open(art, encoding="utf-8"):
    r = json.loads(line)
    a[r["arch"]] = {"file": r["file"], "sha256": r["sha256"], "size": r["size"], "sig": r["file"] + ".sig",
                    "manifest": r["file"][:-len(".tar.gz")] + ".manifest.json"}
d = datetime.datetime.fromtimestamp(int(ct), datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")
json.dump({"version": version, "channel": channel, "tag": tag or None, "git_sha": sha, "date": d, "node_engine": None,
           "artifacts": a}, sys.stdout, indent=2); print()
PY
rm -f "$ARTEFAKTE"
echo "$VERSION" > "$OUT/VERSION"; ls -la "$OUT"
