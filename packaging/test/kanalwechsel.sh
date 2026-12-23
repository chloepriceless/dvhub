#!/usr/bin/env bash
# kanalwechsel.sh: packaging/dvhub-release stuft beim Kanalwechsel nie auf eine niedrigere Grundversion (X.Y.Z) zurück.
# Anlass (23.12.2026): dev bot nach dem Release 1.1.0 noch Node-Pakete 1.0.13-dev an; `check dev` meldete sie einer
# 1.1.0-Anlage als Update, `install latest dev` hätte sie eingespielt. Der ausdrückliche Weg (genannte Version, rollback)
# bleibt. Ruft action_check und job_install des echten Helfers auf; Netz, Paket und Umschalten sind ersetzt.
set -u
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd); H=$ROOT/packaging/dvhub-release
T=$(mktemp -d) && [ -d "$T" ] || { echo "ROT: kein Arbeitsordner"; exit 1; }; trap 'rm -rf "$T"' EXIT; F=0
ok() { echo "ok $1"; }; rot() { echo "ROT: $1"; F=1; }
[ "$(tail -n 1 "$H")" = 'main "$@"' ] || { echo "ROT: letzte Zeile von dvhub-release ist nicht der Aufruf von main"; exit 1; }
sed '$d' "$H" > "$T/helfer.sh"
export DVHUB_RELEASE_TEST_INSTALL_DIR=$T/opt DVHUB_RELEASE_TEST_STATE_DIR=$T/state DVHUB_RELEASE_TEST_ETC_DIR=$T/etc

# lauf <installiert> <Kanal des Pakets> <neueste im Index> <check|install …>: Ausgabe in $T/aus, geholte Version in $T/geholt
lauf() {
  local von=$1 kanal=$2 neueste=$3; shift 3
  rm -rf "$T/opt" "$T/state" "$T/geholt"; mkdir -p "$T/opt/releases/$von" "$T/state" "$T/etc"; ln -s "releases/$von" "$T/opt/current"
  printf '{\n  "format": 1,\n  "name": "dvhub",\n  "version": "%s",\n  "channel": "%s",\n  "git_sha": "aaaa1111",\n  "files": [\n  ]\n}\n' "$von" "$kanal" > "$T/opt/releases/$von/.dvhub-release.json"
  (
    . "$T/helfer.sh"
    get_index() { INDEX_TSV=$(printf 'R\t%s\nA\t%s\t%s\tu\ts\t1\tg\nH\t%s\tfeat: x\nG\t%s\t%s\n' "$neueste" "$neueste" "$ARCH" "$neueste" "$neueste" "${GSHA:-bbbb2222}"); IDX_LATEST=$neueste; }
    fetch_and_unpack() { MAN_VERSION=$2; [ "$2" = latest ] && MAN_VERSION=$IDX_LATEST; echo "$MAN_VERSION" > "$T/geholt"; }
    refusal() { :; }; update_trust() { :; }; prune_releases() { :; }; switch_and_verify() { SV_OUT=ok; }
    case "$1" in check) action_check "$2" ;; install) J_JOB=install; job_install "$2" "$3" ;; rollback) J_JOB=rollback; job_install "$2" "$3" rollback ;; esac
  ) > "$T/aus" 2>&1
}
angebot() { # <soll true|false> <Text> <installiert> <Kanal> <neueste> <gewählt>
  lauf "$3" "$4" "$5" check "$6"
  grep -q "\"updateAvailable\":$1" "$T/aus" && ok "$2" || rot "$2: $(grep -o '"updateAvailable":[a-z]*' "$T/aus" || tail -n 1 "$T/aus")"
}
geholt() { # <soll-Version oder leer> <Text>
  [ "$(cat "$T/geholt" 2>/dev/null)" = "$1" ] && ok "$2" || rot "$2: geholt „$(cat "$T/geholt" 2>/dev/null)“, $(tail -n 1 "$T/aus")"
}
N=1.0.13-dev.20261223021408.7897370a R=1.1.1-dev.20261223123403.3f2521c6

angebot false "1.1.0 stable -> dev: Node-Stand 1.0.13-dev wird nicht angeboten" 1.1.0 stable $N dev
grep -q '"changelog":\[\]' "$T/aus" && ok "… und keine Änderungsliste dazu" || rot "Änderungsliste eines älteren Stands"
angebot true  "1.1.0 stable -> dev: 1.1.1-dev wird angeboten" 1.1.0 stable $R dev
angebot false "1.1.1-dev -> stable: 1.1.0 wird nicht angeboten" $R dev 1.1.0 stable
angebot true  "1.1.1-dev -> stable: 1.1.1 wird angeboten" $R dev 1.1.1 stable
angebot true  "1.0.12 stable -> stable 1.1.0 wie bisher" 1.0.12 stable 1.1.0 stable
angebot true  "1.9.0 -> 1.10.0-dev: Zahlen, nicht Text" 1.9.0 stable 1.10.0-dev.20270101000000.abcdef01 dev

lauf 1.1.0 stable $N install latest dev;  geholt "" "install latest dev: 1.0.13-dev nicht geholt"
grep -q "älter als 1.1.0" "$T/aus" && ok "… mit verständlicher Meldung" || rot "Meldung: $(tail -n 1 "$T/aus")"
lauf 1.1.0 stable $R install latest dev;  geholt $R "install latest dev: 1.1.1-dev geholt"
lauf $R dev 1.1.0 install latest stable;  geholt "" "install latest stable: 1.1.0 von 1.1.1-dev aus nicht geholt"
lauf 1.1.0 stable $N install $N dev;      geholt $N "ausdrücklich genannte ältere Version bleibt möglich"
lauf 1.1.0 stable $N rollback $N dev;     geholt $N "Rückweg (rollback) bleibt möglich"
# Ganzer Weg über main: der Dienst (sudo als Dienstbenutzer, so ruft die Oberfläche) startet „install latest <kanal>“ erst,
# nachdem sie den Rückschritt geprüft bzw. der Nutzer ihn bestätigt hat (allowDowngrade). Von Hand bleibt die Sperre.
# ueber_main <SUDO_USER oder -> <installiert> <Kanal> <neueste> install latest <kanal>
ueber_main() {
  local wer=$1 von=$2 kanal=$3 neueste=$4; shift 4
  rm -rf "$T/opt" "$T/state" "$T/geholt" "$T/job"; mkdir -p "$T/opt/releases/$von" "$T/state" "$T/etc"; ln -s "releases/$von" "$T/opt/current"
  printf '{\n  "format": 1,\n  "name": "dvhub",\n  "version": "%s",\n  "channel": "%s",\n  "files": [\n  ]\n}\n' "$von" "$kanal" > "$T/opt/releases/$von/.dvhub-release.json"
  (
    if [ "$wer" = - ]; then unset SUDO_USER; else export SUDO_USER=$wer; fi
    . "$T/helfer.sh"
    id() { echo 0; }; systemctl() { return 3; }; lock_held() { return 1; }; lock_take() { :; }
    systemd-run() { while [ $# -gt 0 ] && [ "$1" != _job ]; do shift; done; printf '%s\n' "$@" > "$T/job"; }
    get_index() { INDEX_TSV=$(printf 'R\t%s\nA\t%s\t%s\tu\ts\t1\tg\n' "$neueste" "$neueste" "$ARCH"); IDX_LATEST=$neueste; }
    fetch_and_unpack() { MAN_VERSION=$2; echo "$MAN_VERSION" > "$T/geholt"; }
    refusal() { :; }; update_trust() { :; }; prune_releases() { :; }; switch_and_verify() { SV_OUT=ok; }
    main "$@" || exit 1
    auftrag=(); while IFS= read -r z; do auftrag+=("$z"); done < "$T/job"
    main "${auftrag[@]}"
  ) > "$T/aus" 2>&1
}
ueber_main dvhub $R dev 1.1.0 install latest stable; geholt 1.1.0 "Oberfläche, bestätigt: 1.1.1-dev -> stable 1.1.0 wird installiert"
ueber_main -     $R dev 1.1.0 install latest stable; geholt ""    "von Hand als root: weiter gesperrt"
ueber_main admin $R dev 1.1.0 install latest stable; geholt ""    "von Hand mit sudo (anderer Benutzer): weiter gesperrt"

# Release X.Y.Z -> X.Y.Z-dev.…: der dev-Stand stammt von vor dem Release (docs/release-pakete.md), außer es ist der Release-Commit.
V=1.1.1-dev.20261223010000.bbbb2222
angebot false "1.1.1 stable -> dev: älterer 1.1.1-dev wird nicht angeboten" 1.1.1 stable $V dev
lauf 1.1.1 stable $V install latest dev;  geholt "" "install latest dev: 1.1.1-dev von vor dem Release nicht geholt"
GSHA=aaaa1111
angebot true  "1.1.1 stable -> dev: genau der Release-Commit wird angeboten" 1.1.1 stable $V dev
lauf 1.1.1 stable $V install latest dev;  geholt $V "install latest dev: Release-Commit geholt"
unset GSHA
lauf 1.1.1 stable $V install $V dev;      geholt $V "ausdrücklich genannt bleibt möglich"
[ $F = 0 ] && echo "ERGEBNIS kanalwechsel.sh: OK" || { echo "ERGEBNIS kanalwechsel.sh: ROT"; exit 1; }
