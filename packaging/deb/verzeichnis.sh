#!/bin/bash
# Läuft im Bau-Container (paketquelle.sh): Packages und Release für einen Kanal.
set -euo pipefail
mkdir -p /dist; : > /dist/zu-alt; cd /pool
# Die Version im Paket zählt, nicht der Dateiname.
if [ "$CHANNEL" = stable ]; then for f in *.deb; do
  [ -e "$f" ] || continue; v=$(dpkg-deb -f "$f" Version)
  [[ $v =~ ^[0-9]+(\.[0-9]+)+$ ]] || { echo "paketquelle: $f ist Version $v, gehört nicht in stable" >&2; exit 1; }
done; fi
liste() { # <arch>: neueste zuerst
  for f in *_"$1".deb; do [ -e "$f" ] && echo "$(dpkg-deb -f "$f" Version) $f"; done | while read -r v f; do echo "$v $f"; done \
    | python3 -c '
import functools,subprocess,sys
z=[l.split(" ",1) for l in sys.stdin.read().splitlines()]
c=lambda a,b: -1 if subprocess.call(["dpkg","--compare-versions",a[0],"gt",b[0]])==0 else 1
print("\n".join(x[1] for x in sorted(z,key=functools.cmp_to_key(c))))'
}
for a in arm64 amd64 armhf; do
  # arm64 und amd64 immer (auch leer, sonst meldet apt auf solchen Geräten einen Fehler), armhf nur mit Paketen.
  [ "$a" != armhf ] || ls -- *_"$a".deb >/dev/null 2>&1 || continue
  D=/dist/main/binary-$a; mkdir -p "$D"; : > "$D/Packages"; n=0
  while read -r f; do
    [ -n "$f" ] || continue; n=$((n+1)); [ "$n" -le "$KEEP" ] || { echo "$f" >> /dist/zu-alt; continue; }
    { dpkg-deb -f "$f"; echo "Filename: pool/$CHANNEL/$f"; echo "Size: $(stat -c %s "$f")"; echo "SHA256: $(sha256sum "$f" | cut -d' ' -f1)"; echo; } >> "$D/Packages"
  done < <(liste "$a")
  gzip -9nk "$D/Packages"
done
cd /dist
{ echo "Origin: DVhub"; echo "Label: DVhub"; echo "Suite: $CHANNEL"; echo "Codename: $CHANNEL"
  echo "Architectures: $(ls main | sed 's/binary-//' | tr '\n' ' ' | sed 's/ $//')"; echo "Components: main"
  echo "Date: $(LC_ALL=C date -Ru)"; echo "SHA256:"
  find main -type f | sort | while read -r f; do echo " $(sha256sum "$f" | cut -d' ' -f1) $(stat -c %s "$f") $f"; done; } > Release
