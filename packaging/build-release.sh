#!/usr/bin/env bash
# build-release.sh — natives Release-Paket von DVhub 1.1 im Format der 1.0.x-Pakete (docs/release-pakete.md des
# Node-Stands): dvhub-<version>-<arch>.tar.gz mit .dvhub-release.json, sodass `dvhub-release install` einer 1.0.x-Box
# es annimmt und `dvhub-release rollback` wieder auf 1.0.x umschaltet. Nur lokal; nichts wird veröffentlicht.
#   packaging/build-release.sh [--arch arm64,amd64,armhf] [--out DIR] [--key PFAD|--no-sign] [--allowed-signers DATEI]
# Kanal dev. Bei RCs bleibt die Cargo-Version erhalten, sonst mit Zeitstempel und Commit.
# Reproduzierbar: gleiche Programme (docker/energylink/build.sh BINS_ONLY=1, je Commit bitgleich), Node-Dateien per
# git archive am Pin, tar sortiert mit mtime = Commit-Zeit, Besitzer 0/0, gzip mtime 0.
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd); cd "$ROOT"
ARCHS=arm64 OUT="" KEY="" SIGN=1 SIGNERS=""
while [ $# -gt 0 ]; do case "$1" in
  --arch) ARCHS=$2; shift 2;; --out) OUT=$2; shift 2;; --key) KEY=$2; shift 2;; --no-sign) SIGN=0; shift;;
  --allowed-signers) SIGNERS=$2; shift 2;; *) echo "Aufruf: $0 [--arch a,b] [--out DIR] [--key PFAD|--no-sign] [--allowed-signers DATEI]" >&2; exit 2;; esac; done
[ "$SIGN" = 0 ] || [ -f "$KEY" ] || { echo "build-release: Schlüssel fehlt (--key PFAD oder --no-sign)" >&2; exit 2; }
git diff --quiet HEAD -- || { echo "build-release: ungesicherte Änderungen — erst committen" >&2; exit 1; }
SHA=$(git rev-parse HEAD); CT=$(git show -s --format=%ct HEAD)
BASE=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
source packaging/version.sh
release_versions "$BASE" dev "$CT" "$SHA"
NODE_REPO=${NODE_REPO:-$HOME/Projects/DVhub}; NODE_REF=$(sed -n 's/^ref=//p' testdata/vectors/PIN.txt)
OUT=${OUT:-bench-out/p19/pakete/$VERSION}; mkdir -p "$OUT"
plat() { case "$1" in arm64) echo linux/arm64;; amd64) echo linux/amd64;; armhf) echo linux/arm/v7;; *) return 1;; esac; }
dock() { case "$1" in arm64) echo arm64;; amd64) echo amd64;; armhf) echo arm;; esac; }
PL=""; for a in ${ARCHS//,/ }; do p=$(plat "$a") || { echo "Architektur $a unbekannt" >&2; exit 2; }; PL="${PL:+$PL,}$p"; done
BINS_ONLY=1 PLATFORMS=$PL docker/energylink/build.sh >"$OUT/programme.log" 2>&1 || { tail -20 "$OUT/programme.log"; exit 1; }
BINS=bench-out/p19/ctx-$SHA/bins
echo "build-release: $VERSION ($SHA), Node-Dateien $NODE_REF, $ARCHS -> $OUT"
for a in ${ARCHS//,/ }; do
  T=$(mktemp -d "${TMPDIR:-/tmp}/dvhub-rel.XXXXXX"); R="$T/r"; mkdir -p "$R"
  git -C "$NODE_REPO" archive "$NODE_REF" dvhub/public dvhub/hersteller dvhub/config.example.json dvhub-release.cjs \
    dvhub-vpn.sh dvhub-modbus-redirect.sh dvhub-ipsec-link.sh dvhub-apt.sh dvhub-setcap.sh dvhub-support-tunnel.sh \
    release-keys/allowed_signers LICENSE.md COMMERCIAL_LICENSE.md THIRD-PARTY-LICENSES.md | tar -x -C "$R"
  python3 -I scripts/ui-einhaengen.py "$R/dvhub/public"   # 1.1-Ergänzungen der Oberfläche (ui-1.1/), bricht laut ab
  install -m 0644 packaging/THIRD-PARTY-1.1.md "$R/THIRD-PARTY-1.1.md"   # Hinweise Dritter für 1.1 (Rust, pvlib-Tabellen)
  [ -z "$SIGNERS" ] || cp "$SIGNERS" "$R/release-keys/allowed_signers"
  mkdir -p "$R/bin" "$R/dvhub/eebus/dist" "$R/libexec"   # macOS-install kennt kein -D
  install -m 0755 "$BINS/$(dock "$a")/dvhub" "$R/bin/dvhub"
  install -m 0755 "$BINS/$(dock "$a")/dvhub-eebus" "$R/dvhub/eebus/dist/dvhub-eebus"
  install -m 0755 packaging/dvhub-start "$R/libexec/dvhub-start"
  # Hilfsskripte der Box wie im Node-Paket (P19-10): unter libexec ohne .sh; dvhub-release als bash-Ersatz (ohne Node)
  for h in dvhub-vpn dvhub-modbus-redirect dvhub-ipsec-link dvhub-apt dvhub-setcap; do mv "$R/$h.sh" "$R/libexec/$h"; chmod 0755 "$R/libexec/$h"; done
  chmod 0755 "$R/dvhub-support-tunnel.sh"
  install -m 0755 packaging/dvhub-release "$R/libexec/dvhub-release"
  install -m 0755 packaging/dvhub-json "$R/libexec/dvhub-json"
  install -m 0755 packaging/post-update.sh "$R/post-update.sh"
  install -m 0755 packaging/install.sh "$R/install.sh"   # frische Installation/Wiederholung auf der Box
  printf '{\n  "name": "dvhub",\n  "version": "%s",\n  "private": true\n}\n' "$BASE" > "$R/dvhub/package.json"
  F="$OUT/dvhub-$VERSION-$a.tar.gz"
  python3 -I - "$R" "$F" "$VERSION" "$SHA" "$CT" "$a" "$NODE_REF" "$(cat "$BINS/dvhub-eebus.version" 2>/dev/null)" <<'PY'
import gzip, hashlib, io, json, os, sys, tarfile
root, out, version, sha, ct, arch, node_ref, eebus = sys.argv[1:9]; ct = int(ct)
files = []
for d, ds, fs in os.walk(root):
    ds.sort()
    for f in sorted(fs):
        p = os.path.join(d, f); rel = os.path.relpath(p, root)
        if os.path.islink(p): files.append({"path": rel, "type": "symlink", "target": os.readlink(p)}); continue
        b = open(p, "rb").read(); x = os.stat(p).st_mode & 0o111
        files.append({"path": rel, "sha256": hashlib.sha256(b).hexdigest(), "size": len(b), "mode": "0755" if x else "0644"})
files.sort(key=lambda f: f["path"])
man = {"format": 1, "name": "dvhub", "version": version, "channel": "dev", "tag": None, "git_sha": sha, "commit_time": ct,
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
print(json.dumps({"file": os.path.basename(out), "sha256": hashlib.sha256(open(out, "rb").read()).hexdigest(), "size": os.path.getsize(out), "files": len(files)}))
PY
  [ "$SIGN" = 0 ] || ssh-keygen -q -Y sign -f "$KEY" -n dvhub-release-dev "$F" >/dev/null
  rm -rf "$T"
done
echo "$VERSION" > "$OUT/VERSION"; ls -la "$OUT"
