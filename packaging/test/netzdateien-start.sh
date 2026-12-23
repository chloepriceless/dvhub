#!/usr/bin/env bash
# netzdateien-start.sh — .deb: scheitert dvhub-netzdateien beim ersten Versuch, legt der Dienst dvhub die Kopien von
# resolv.conf und hosts selbst an, bevor er sie einbindet (sonst läuft er bis zum nächsten Neustart ohne Namensauflösung).
# Führt die ExecStartPre-Zeilen der Unit mit dem echten Skript in einem Wegwerf-Ordner aus. Kein systemd, kein Docker;
# dass systemd „+“ außerhalb des RootDirectory ausführt, zeigt erst deb-namen.sh bzw. eine Box.
set -u
P=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
T=$(mktemp -d) && [ -d "$T" ] || { echo "ROT: kein Arbeitsordner"; exit 1; }; trap 'rm -rf "$T"' EXIT; F=0
ok() { echo "ok $1"; }; rot() { echo "ROT: $1"; F=1; }
sed "s|^Z=/run/dvhub-netz\$|Z=$T/netz|" "$P/deb/dvhub-netzdateien" > "$T/dvhub-netzdateien"; chmod 755 "$T/dvhub-netzdateien"
grep -qx "Z=$T/netz" "$T/dvhub-netzdateien" || { echo "ROT: Zielordner im Skript nicht gefunden"; exit 1; }
mkdir "$T/bin"; printf '#!/bin/sh\necho stand\n' > "$T/bin/stat"; chmod 755 "$T/bin/stat"   # stat -c gibt es nur unter Linux

# Vor ExecStart, außerhalb des RootDirectory („+“) und ohne den Start zu verhindern („-“).
while IFS= read -r z; do
  # shellcheck disable=SC2086
  PATH="$T/bin:$PATH" "$T/dvhub-netzdateien" ${z#*/usr/libexec/dvhub-netzdateien}
done < <(grep -E '^ExecStartPre=(-\+|\+-)/usr/libexec/dvhub-netzdateien einmal$' "$P/deb/dvhub.service.in")
for d in resolv.conf hosts; do
  [ -e "$T/netz/$d" ] && ok "$d liegt vor dem Start bereit" || rot "$d fehlt: Einbindung wird übergangen"
done
[ ! -e /etc/hosts ] || cmp -s /etc/hosts "$T/netz/hosts" && ok "mit dem Inhalt des Geräts" || rot "Inhalt fehlt"
[ $F = 0 ] && echo "ERGEBNIS netzdateien-start.sh: OK" || { echo "ERGEBNIS netzdateien-start.sh: ROT"; exit 1; }
