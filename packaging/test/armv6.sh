#!/usr/bin/env bash
# ARMv6 (Pi Zero v1, Pi 1) meldet armhf: dvhub-release darf dort keine Pakete ab 1.1 (ARMv7) anbieten oder laden,
# der Rückweg auf 1.0.x (Node) bleibt. Prüft die Funktionen des Helfers direkt, mit nachgestelltem uname.
set -u
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd); H=$ROOT/packaging/dvhub-release
T=$(mktemp -d) && [ -d "$T" ] || { echo "ROT: kein Arbeitsordner"; exit 1; }; trap 'rm -rf "$T"' EXIT; F=0
ok() { echo "ok $1"; }; rot() { echo "ROT: $1"; F=1; }
eval "$(grep -E '^(is_legacy|armv6_sperrt|idx_art)\(\)' "$H")"
ARCH=armhf
INDEX_TSV=$(printf 'A\t1.0.12\tarmhf\tu\ts\t1\tg\nA\t1.1.0\tarmhf\tu\ts\t1\tg\n')
mkdir "$T/bin"; printf '#!/bin/sh\necho "$UNAME_M"\n' > "$T/bin/uname"; chmod +x "$T/bin/uname"; PATH="$T/bin:$PATH"
export UNAME_M=armv6l
[ -z "$(idx_art 1.1.0 2>/dev/null)" ] && ok "ARMv6: 1.1.0 nicht angeboten" || rot "ARMv6 bietet 1.1.0 an"
[ -n "$(idx_art 1.0.12 2>/dev/null)" ] && ok "ARMv6: Rückweg 1.0.12 bleibt" || rot "ARMv6 verliert den Rückweg 1.0.x"
export UNAME_M=armv7l
[ -n "$(idx_art 1.1.0 2>/dev/null)" ] && ok "ARMv7: 1.1.0 angeboten" || rot "ARMv7 bekommt 1.1.0 nicht"
[ $F = 0 ] && echo "ERGEBNIS armv6.sh: OK" || { echo "ERGEBNIS armv6.sh: ROT"; exit 1; }
