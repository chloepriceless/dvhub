#!/usr/bin/env bash
# dvhub-ipsec-link.sh — bringt ein IPsec-Profil von DVhub geprüft nach /etc/ipsec.d oder entfernt es wieder.
#
# Ersetzt ab 1.1.1 das gleichnamige Skript aus dem Node-Repo. Dort zeigte ein Verweis in /etc/ipsec.d auf die Datei des
# Dienstbenutzers; nach der Prüfung war sie noch änderbar, und strongSwan liest sie als root (T14-2, SI-5). Jetzt:
#  - Das Profil wird ALS DIENSTBENUTZER gelesen (ein Verweis auf fremde Dateien scheitert an dessen Rechten), in einen Ordner,
#    den nur root lesen und schreiben kann. Gehört eine Datei root (von Hand kopiert), liest root sie, ohne einem Verweis zu
#    folgen.
#  - Diese Kopie wird so zerlegt, wie strongSwan sie liest (src/starter/parser/lexer.l und parser.y): Wörter, Zeichenketten in
#    Anführungszeichen, "=", Kommentare. Was dabei Dateien nachlädt (include) oder Skripte startet (left/rightupdown), wird
#    abgelehnt, ebenso alles, was über das Zeilenende hinausreicht.
#  - Nach /etc/ipsec.d kommt eine NEU GESCHRIEBENE Fassung nur aus bekannten Einstellungen (Liste IPSEC_ALLOWED). Unbekannte
#    Einstellungen entfallen mit Warnung (strongSwan verwirft ihretwegen sonst die ganze Verbindung).
#  - Erst wenn beide Dateien vollständig geschrieben sind, werden sie umbenannt. Fehlt der Platz, bleibt die letzte geprüfte
#    Fassung in Kraft (mit WARNUNG).
# Meldungen nennen die Zeilennummer, nie den Inhalt (dort können Schlüssel stehen).
#
# Nutzung (als root, über sudo -n aus DVhub; umstellen ruft nur post-update.sh auf):
#   dvhub-ipsec-link link   <profil> [<quelle>]  # <quelle> = Profilordner der Dateien (vpn.configPath), Standard <profil>
#   dvhub-ipsec-link unlink <profil>
#   dvhub-ipsec-link umstellen                   # Verweise älterer Versionen durch geprüfte Kopien ersetzen
#
# Exit-Codes: 2 = Aufruf ungültig, 3 = Profil abgelehnt, 4 = nicht schreibbar (Datenträger voll?), 1 = sonstiger Fehler.
set -euo pipefail
export LC_ALL=C
umask 077

INSTALLED="@INSTALLED@"
CONFIG_DIR="@CONFIG_DIR@"
SERVICE_USER="@SERVICE_USER@"
IPSEC_D=/etc/ipsec.d
if [[ "$INSTALLED" == "@INSTALLED@" ]]; then
  # Nicht installierte Kopie: nur für den Test (packaging/test/ipsec-link.sh).
  CONFIG_DIR="${DVHUB_HELPER_TEST_CONFIG_DIR:-}"
  SERVICE_USER="${DVHUB_HELPER_TEST_SERVICE_USER:-}"
  IPSEC_D="${DVHUB_HELPER_TEST_IPSEC_D:-}"
else
  PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
fi
MAX_FILE_BYTES=262144
READ_TIMEOUT=10
LOCK_WAIT=20

die() { echo "dvhub-ipsec-link: $1" >&2; exit "${2:-1}"; }
refuse() { die "Profil abgelehnt: $1" 3; }
warn() { echo "dvhub-ipsec-link: WARNUNG: $1" >&2; }

[[ "$EUID" -eq 0 ]] || die "muss als root laufen"
[[ -n "$CONFIG_DIR" && -n "$SERVICE_USER" && -n "$IPSEC_D" ]] || die "nicht eingerichtet (CONFIG_DIR/SERVICE_USER fehlen)"
PROFILES_DIR="$CONFIG_DIR/vpn/profiles"

valid_name() { [[ "$1" =~ ^[A-Za-z0-9_-]{1,64}$ ]]; }   # wie sanitize_profile_name() in vpn_manager.rs

# Alles, was strongSwan in ipsec.conf kennt (src/starter/keywords.txt, 6.0.1), ohne left/rightupdown und ohne die seit
# 5.0 wirkungslosen Einstellungen (prepluto, pkcs11module, …). leftfirewall startet nur das mitgelieferte Skript.
IPSEC_ALLOWED=" charondebug uniqueids cachecrls strictcrlpolicy keyexchange type compress installpolicy aggressive authby eap_identity aaa_identity mobike forceencaps fragmentation ikedscp ikelifetime lifetime keylife rekeymargin margintime lifebytes marginbytes lifepackets marginpackets keyingtries rekeyfuzz rekey reauth ike esp ah dpddelay dpdtimeout dpdaction closeaction sha256_96 inactivity modeconfig xauth xauth_identity mediation mediated_by me_peerid reqid replay_window mark mark_in mark_out if_id_in if_id_out tfc cacert crluri crluri1 crluri2 ocspuri ocspuri1 ocspuri2 certuribase also auto "
for side in left right; do
  for k in "" ikeport subnet subnetwithin protoport sourceip dns firewall hostaccess allowany auth auth2 id id2 sigkey rsasigkey cert cert2 certpolicy sendcert ca ca2 groups groups2; do
    IPSEC_ALLOWED+="$side$k "
  done
done

MARK="# Geprüfte Kopie von dvhub-ipsec-link."
STAGE=
NEW=()

no_space() { die "geprüfte Kopie nicht geschrieben (Datenträger voll oder schreibgeschützt?)" 4; }
# Jede Zeile einzeln geprüft: set -e gilt in Bedingungen nicht, eine gekürzte Fassung darf nie in Kraft treten.
out() { printf "$@" || no_space; }

as_service_user() {
  if command -v setpriv >/dev/null 2>&1; then
    setpriv --reuid="$SERVICE_USER" --regid="$(id -g "$SERVICE_USER")" --init-groups -- "$@"
  else
    runuser -u "$SERVICE_USER" -- "$@"
  fi
}

copy_in() {  # <quelle> <ziel>: reguläre Datei, begrenzt, ohne NUL-Bytes
  local size rc max=$((MAX_FILE_BYTES + 1))
  [[ -f "$1" && ! -L "$1" ]] || return 1
  # Die Zeitgrenze gilt für Dateinamen, die nach der Prüfung oben ersetzt wurden und beim Öffnen warten.
  if [[ "$(stat -c '%u %h' -- "$1")" == "0 1" ]]; then
    timeout "$READ_TIMEOUT" dd if="$1" iflag=nofollow,nonblock,fullblock,count_bytes bs=65536 count="$max" status=none | cat > "$2" && rc=0 || rc="${PIPESTATUS[*]}"
  else
    as_service_user timeout "$READ_TIMEOUT" head -c "$max" "$1" | cat > "$2" && rc=0 || rc="${PIPESTATUS[*]}"
  fi
  case "$rc" in 0|"0 0") ;; *" 0") return 1 ;; *) no_space ;; esac
  size="$(wc -c < "$2")"
  (( size <= MAX_FILE_BYTES )) || refuse "$(basename "$1") ist größer als $MAX_FILE_BYTES Bytes"
  (( $(tr -d '\000' < "$2" | wc -c) == size )) || refuse "$(basename "$1") enthält NUL-Bytes"
}

LINE_NO=0
bad() { refuse "ipsec.conf Zeile $LINE_NO: $1"; }

# <zeile> → TOK[] (Text) und KIND[] (w = Wort, q = Zeichenkette, e = "=").
TOK=() KIND=()
tokenize() {
  local s="$1" i=0 n=${#1} c cur
  TOK=() KIND=()
  while (( i < n )); do
    c="${s:i:1}"
    case "$c" in
      ' '|$'\t') i=$((i + 1)) ;;
      '#') return ;;
      '=') TOK+=("="); KIND+=(e); i=$((i + 1)) ;;
      '"')
        cur=""; i=$((i + 1))
        while :; do
          (( i < n )) || bad "Zeichenkette ohne Ende oder über mehrere Zeilen"
          c="${s:i:1}"
          case "$c" in
            '"') i=$((i + 1)); break ;;
            "\\")
              (( i + 1 < n )) || bad "Zeichenkette ohne Ende oder über mehrere Zeilen"
              c="${s:i+1:1}"
              case "$c" in n|r|t) bad "Steuerzeichen in einer Zeichenkette" ;; esac
              cur+="$c"; i=$((i + 2)) ;;
            *) cur+="$c"; i=$((i + 1)) ;;
          esac
        done
        TOK+=("$cur"); KIND+=(q) ;;
      *)
        cur=""
        if [[ "${s:i:2}" == "@#" ]]; then cur="@#"; i=$((i + 2)); fi
        while (( i < n )); do
          c="${s:i:1}"
          case "$c" in ' '|$'\t'|'#'|'='|'"') break ;; esac
          cur+="$c"; i=$((i + 1))
        done
        TOK+=("$cur"); KIND+=(w) ;;
    esac
  done
}

ipsec_check() {  # <kopie>: gibt die neu geschriebene Fassung aus
  local line t key low v i section="" first=1
  LINE_NO=0
  out '%s Nicht ändern: DVhub schreibt sie bei jedem Start der Verbindung neu.\n' "$MARK"
  while IFS= read -r line || [[ -n "$line" ]]; do
    LINE_NO=$((LINE_NO + 1))
    line="${line%$'\r'}"
    if (( first )); then line="${line#$'\xef\xbb\xbf'}"; first=0; fi
    t="${line//$'\t'/ }"
    [[ "$t" != *[[:cntrl:]]* ]] || bad "Steuerzeichen"
    t="${t#"${t%%[! ]*}"}"
    # Alte Versionsangabe: strongSwan überliest die ganze Zeile.
    [[ "$t" != version* || "$t" == version*=* ]] || continue
    tokenize "$line"
    (( ${#TOK[@]} > 0 )) || continue
    for ((i = 0; i < ${#TOK[@]}; i++)); do
      low="$(printf '%s' "${TOK[i]}" | tr '[:upper:]' '[:lower:]')"
      # Der Lexer kennt include an jeder Stelle, auch mitten in einem Wert.
      [[ "${KIND[i]}" == e || "$low" != include || ( "${KIND[i]}" == q && "${KIND[i+1]:-}" != e ) ]] || bad "include ist nicht erlaubt"
      if [[ "${KIND[i]}" != e && "${KIND[i+1]:-}" == e ]]; then
        case "$low" in leftupdown|rightupdown) bad "$low ist nicht erlaubt (startet ein Skript als root)" ;; esac
      fi
      [[ "${KIND[i]}" != w || "${TOK[i]}" != *"\\" || $((i + 1)) -lt ${#TOK[@]} ]] || bad "Fortsetzung in der nächsten Zeile"
    done
    if [[ "${KIND[1]:-}" != e ]]; then
      case "${KIND[0]}:${TOK[0]}" in
        w:config)
          [[ ${#TOK[@]} -eq 2 && "${TOK[1]}" == setup ]] || bad "nicht lesbar"
          section=setup; out 'config setup\n' ;;
        w:conn|w:ca)
          [[ ${#TOK[@]} -eq 2 && "${TOK[1]}" =~ ^(%default|[A-Za-z0-9_.@-]+)$ ]] || bad "ungültiger Name"
          section="${TOK[0]}"; out '%s %s\n' "${TOK[0]}" "${TOK[1]}" ;;
        *) bad "nicht lesbar" ;;
      esac
      continue
    fi
    [[ -n "$section" ]] || bad "Einstellung vor dem ersten Abschnitt"
    key="${TOK[0]}"
    if [[ ! "$key" =~ ^[A-Za-z0-9_]+$ ]]; then bad "ungültiger Name einer Einstellung"; fi
    v=""
    for ((i = 2; i < ${#TOK[@]}; i++)); do
      [[ "${KIND[i]}" != e ]] || bad "Wert mit = gehört in Anführungszeichen"
      v+="${v:+ }${TOK[i]}"
    done
    if [[ "$IPSEC_ALLOWED" != *" $key "* ]]; then
      echo "dvhub-ipsec-link: ipsec.conf Zeile $LINE_NO: unbekannte Einstellung weggelassen" >&2
      continue
    fi
    if [[ -z "$v" ]]; then out '\t%s=\n' "$key"; continue; fi
    v="${v//\\/\\\\}"; v="${v//\"/\\\"}"
    out '\t%s="%s"\n' "$key" "$v"
  done < "$1"
}

secrets_check() {  # <kopie>: nur nachgeladene Dateien sind verboten, der Rest geht unverändert an strongSwan
  local line n=0
  while IFS= read -r line || [[ -n "$line" ]]; do
    n=$((n + 1))
    if [[ "$(printf '%s' "$line" | tr '[:upper:]' '[:lower:]')" =~ ^[[:space:]\"]*include([[:space:]\"]|$) ]]; then
      refuse "ipsec.secrets Zeile $n: include ist nicht erlaubt"
    fi
  done < "$1"
}

prepare() {  # <geprüfte datei>: vollständige Kopie neben dem Ziel, Name in PREPARED
  PREPARED="$(mktemp "$IPSEC_D/.dvhub-XXXXXX")" || no_space
  NEW+=("$PREPARED")
  cat "$1" > "$PREPARED" && chmod 0600 "$PREPARED" && chown 0:0 "$PREPARED" && cmp -s "$1" "$PREPARED" || no_space
}

aufraeumen() { rm -rf "$STAGE"; (( ${#NEW[@]} == 0 )) || rm -f "${NEW[@]}"; }

take_over() {  # <name> <quelle>
  local dir="$PROFILES_DIR/$2" conf="$IPSEC_D/dvhub-$1.conf" secrets="$IPSEC_D/dvhub-$1.secrets" new_conf new_secrets=
  [[ -d "$dir" && ! -L "$dir" ]] || die "Profilordner fehlt: $dir"
  [[ -d "$IPSEC_D" ]] || die "$IPSEC_D fehlt (strongSwan installiert?)"
  trap aufraeumen EXIT
  STAGE="$(mktemp -d)" || no_space
  copy_in "$dir/ipsec.conf" "$STAGE/conf.roh" || die "ipsec.conf fehlt im Profil $2 oder ist nicht lesbar"
  ipsec_check "$STAGE/conf.roh" > "$STAGE/conf" || no_space
  if [[ -e "$dir/ipsec.secrets" || -L "$dir/ipsec.secrets" ]]; then
    copy_in "$dir/ipsec.secrets" "$STAGE/secrets" || die "ipsec.secrets im Profil $2 ist keine lesbare Datei"
    secrets_check "$STAGE/secrets"
    prepare "$STAGE/secrets"; new_secrets="$PREPARED"
  fi
  prepare "$STAGE/conf"; new_conf="$PREPARED"
  # mv ersetzt auch einen alten Verweis in einem Zug.
  if [[ -n "$new_secrets" ]]; then mv -fT "$new_secrets" "$secrets" || no_space; fi
  mv -fT "$new_conf" "$conf" || no_space
  # Kein secrets (Zertifikat): alte Fassung nicht stehen lassen.
  [[ -n "$new_secrets" ]] || rm -f "$secrets"
}

own_copy() { [[ -f "$1" && ! -L "$1" && "$(stat -c '%u %a' -- "$1")" == "0 600" ]]; }

link_profile() {  # <name> <quelle>
  local rc=0 conf="$IPSEC_D/dvhub-$1.conf" secrets="$IPSEC_D/dvhub-$1.secrets" first=
  (take_over "$1" "$2") || rc=$?
  (( rc == 4 )) || return "$rc"
  # Kein Platz: Die letzte geprüfte Fassung gilt weiter, die Verbindung zum Vermarkter soll daran nicht scheitern.
  if own_copy "$conf" && { own_copy "$secrets" || [[ ! -e "$secrets" && ! -L "$secrets" && ! -e "$PROFILES_DIR/$2/ipsec.secrets" ]]; }; then
    IFS= read -r first < "$conf" || true
    if [[ "$first" == "$MARK"* ]]; then
      warn "Profil $1 nicht neu geschrieben, die letzte geprüfte Fassung gilt weiter. Änderungen am Profil wirken erst, wenn wieder Platz ist."
      return 0
    fi
  fi
  return 4
}

# Verweise von 1.1.0 und älter: durch geprüfte Kopien ersetzen. Entfernt wird nur, was die Prüfung ABLEHNT. Scheitert die
# Umstellung anders (nicht lesbar, kein Platz), bleibt der Verweis: Ein Update nimmt keiner Anlage das laufende VPN.
umstellen() {
  local l name target source rc
  [[ -d "$IPSEC_D" ]] || return 0
  for l in "$IPSEC_D"/dvhub-*.conf "$IPSEC_D"/dvhub-*.secrets; do
    [[ -L "$l" ]] || continue
    name="$(basename "$l")"; name="${name#dvhub-}"; name="${name%.*}"
    if [[ "$l" == *.secrets ]]; then
      # Die .conf dazu ist schon gemeldet, wenn sie noch ein Verweis ist.
      [[ -L "${l%.secrets}.conf" ]] || warn "Verweis $(basename "$l") ohne passendes Profil gelassen, bitte prüfen"
      continue
    fi
    target="$(readlink "$l")"
    source="$(basename "$(dirname "$target")")"
    rc=1
    if [[ "$target" == "$PROFILES_DIR/$source/ipsec.conf" ]] && valid_name "$name" && valid_name "$source"; then
      rc=0; (take_over "$name" "$source") || rc=$?
    fi
    case "$rc" in
      0) echo "dvhub-ipsec-link: Profil $name auf eine geprüfte Kopie umgestellt" ;;
      3)
        rm -f "$l"; [[ ! -L "${l%.conf}.secrets" ]] || rm -f "${l%.conf}.secrets"
        warn "Verweis dvhub-$name entfernt: Das Profil enthält eine nicht erlaubte Einstellung. Bitte ein Profil ohne sie hochladen." ;;
      *) warn "Profil $name NICHT auf eine geprüfte Kopie umgestellt (Grund oben). Der alte Verweis bleibt, die Verbindung läuft weiter. Bitte beheben und die VPN-Verbindung in DVhub neu starten." ;;
    esac
  done
}

# Ein Lauf zur Zeit (Sperre auf den Ordner, endet mit dem Prozess). Mit der Sperre sind Zwischendateien Reste hart
# abgebrochener Läufe; sie können Schlüssel enthalten und werden gelöscht. Ohne Sperre bleiben sie liegen.
sperren_und_reste_loeschen() {
  local f
  [[ -d "$IPSEC_D" ]] || return 0
  exec 9< "$IPSEC_D" || return 0
  flock -w "$LOCK_WAIT" 9 2>/dev/null || return 0
  for f in "$IPSEC_D"/.dvhub-??????; do
    [[ "${f##*/}" =~ ^\.dvhub-[A-Za-z0-9]{6}$ && -f "$f" && ! -L "$f" && "$(stat -c '%u %h' -- "$f")" == "0 1" ]] || continue
    rm -f -- "$f" || true
  done
}

usage() { die "Aufruf: dvhub-ipsec-link link <profil> [<quelle>] | unlink <profil> | umstellen" 2; }
case "${1:-}" in
  link) [[ $# -eq 2 || $# -eq 3 ]] || usage ;;
  unlink) [[ $# -eq 2 ]] || usage ;;
  umstellen) [[ $# -eq 1 ]] || usage; sperren_und_reste_loeschen; umstellen; exit 0 ;;
  *) usage ;;
esac
valid_name "$2" && valid_name "${3:-$2}" || die "ungültiger Profilname" 2
sperren_und_reste_loeschen
if [[ "$1" == link ]]; then link_profile "$2" "${3:-$2}"; else rm -f "$IPSEC_D/dvhub-$2.conf" "$IPSEC_D/dvhub-$2.secrets"; fi
