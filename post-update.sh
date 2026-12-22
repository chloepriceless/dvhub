#!/usr/bin/env bash
# post-update.sh -- Idempotent system-level setup for DVhub.
# Run as root after git pull to ensure all system requirements are met.
# Safe to run multiple times — only applies changes that are missing.
set -euo pipefail

# BEGIN DVHUB RELEASE LAYOUT — Paket-Box (docs/release-pakete.md)
# Liegt dieses Skript (auch über einen Verweis wie /opt/dvhub/post-update.sh
# oder /opt/dvhub/current/…) in einem Release-Paket — neben ihm
# .dvhub-release.json —, ist der Programmordner der Box zwei Ebenen über dem
# Release (/opt/dvhub/releases/<v> → /opt/dvhub). Dort bleiben venvs, bin/ und
# Marker; Programmdateien kommen über /opt/dvhub/current. node_modules liegt
# im Paket: kein npm install (Schritt 6), die Unit zeigt durch current.
PU_RELEASE_DIR=""
PU_CODE_DIR=""
PU_RELEASE_REV=""
_pu_self="$(dirname "$(readlink -f "${BASH_SOURCE[0]:-$0}" 2>/dev/null || echo "${BASH_SOURCE[0]:-$0}")")"
if [[ -f "$_pu_self/.dvhub-release.json" ]]; then
  PU_RELEASE_DIR="$_pu_self"
  INSTALL_DIR="${INSTALL_DIR:-$(dirname "$(dirname "$_pu_self")")}"
  PU_CODE_DIR="$INSTALL_DIR/current"
  APP_DIR="${APP_DIR:-$PU_CODE_DIR/dvhub}"
  PU_RELEASE_REV="$(sed -n 's/^  "git_sha": "\([0-9a-f]\{7\}\).*/\1/p' "$_pu_self/.dvhub-release.json" | head -1)"
fi
# END DVHUB RELEASE LAYOUT

# Programmordner: wo dieses Skript liegt, wenn niemand ihn nennt
# (Gegenprüfung a2ff2a85): install.sh --dir /srv/app trägt /srv/app in die Unit
# ein, setzt aber kein INSTALL_DIR — mit /opt/dvhub als Rückfall schrieb dieser
# Lauf ExecStart/ExecStartPre auf einen leeren Ordner um.
INSTALL_DIR="${INSTALL_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)}"
APP_DIR="${APP_DIR:-$INSTALL_DIR/dvhub}"
SERVICE_USER="${SERVICE_USER:-dvhub}"
# Dienstname: als ExecStartPre nur über DV_SERVICE_NAME der Unit bekannt
# (z. B. dvhub2.service; Gegenprüfung 963dd115) — sonst trüge jeder Start
# „dvhub“ in dvhub-update und die sudoers-Regeln ein.
SERVICE_NAME="${SERVICE_NAME:-${DV_SERVICE_NAME:+${DV_SERVICE_NAME%.service}}}"
SERVICE_NAME="${SERVICE_NAME:-dvhub}"
# Konfigurations- und Datenordner wie die Unit (Gegenprüfung 25.10.2026):
# install.sh --config /pfad/config.json trägt den Ordner in die Unit
# (DV_APP_CONFIG, DV_DATA_DIR) und in dvhub-vpn ein. Als ExecStartPre stehen
# die Werte in der Umgebung; über sudo (Update aus der Oberfläche) nicht —
# dann aus der Unit-Datei. Sonst trüge dieser Lauf /etc/dvhub in dvhub-vpn
# ein, und das VPN fände sein Profil nicht mehr.
PU_UNIT_FILE="${PU_UNIT_FILE:-/etc/systemd/system/${SERVICE_NAME}.service}"
# Erst systemctl show (führt Drop-ins zusammen), dann die Unit-Datei selbst.
pu_unit_env() {
  local v=""
  if command -v systemctl >/dev/null 2>&1; then
    v="$(systemctl show -p Environment --value "${SERVICE_NAME}.service" 2>/dev/null | tr ' ' '\n' | sed -n "s/^$1=//p" | head -1)" || v=""
  fi
  [[ -n "$v" ]] || v="$(sed -n "s/^Environment=$1=//p" "$PU_UNIT_FILE" 2>/dev/null | head -1)" || v=""
  printf '%s' "$v"
}
if [[ -z "${CONFIG_DIR:-}" && -z "${CONFIG_PATH:-}" ]]; then
  CONFIG_PATH="${DV_APP_CONFIG:-$(pu_unit_env DV_APP_CONFIG)}"
  [[ -n "$CONFIG_PATH" ]] && CONFIG_DIR="$(dirname "$CONFIG_PATH")"
fi
CONFIG_DIR="${CONFIG_DIR:-/etc/dvhub}"
CONFIG_PATH="${CONFIG_PATH:-$CONFIG_DIR/config.json}"
DATA_DIR="${DATA_DIR:-${DV_DATA_DIR:-$(pu_unit_env DV_DATA_DIR)}}"
DATA_DIR="${DATA_DIR:-/var/lib/dvhub}"

if [[ "${EUID}" -ne 0 ]]; then
  echo "Dieses Skript muss als root ausgeführt werden." >&2
  exit 1
fi

echo "DVhub post-update (idempotent)"

# ── Startzeit-Budget ──
# Dieses Skript läuft als ExecStartPre bei JEDEM Dienststart; die Unit hat
# TimeoutStartSec=120. Läuft es länger, scheitert der Start trotz '-', und
# Restart=always wiederholt dieselbe langsame Arbeit (Gegenprüfung 25.10.2026).
# Darum laufen langsame Schritte entkoppelt (systemd-run: Pakete, npm, EOS,
# Forecast, TimescaleDB, Stack-Update) oder mit Zeitgrenze aus einem
# gemeinsamen Budget. Was nicht fertig wird, setzt der nächste Start fort —
# jeder Marker steht erst nach Erfolg.
PU_BUDGET_S="${DVHUB_START_BUDGET_S:-90}"
pu_left() { echo $(( PU_BUDGET_S - SECONDS )); }
pu_bounded() {  # <höchstens sekunden> <befehl…> — 124, wenn die Zeit fehlt oder abläuft
  local max="$1" left
  shift
  left="$(pu_left)"
  (( left < max )) && max="$left"
  if (( max < 3 )); then
    echo "  WARN: Startzeit aufgebraucht — übersprungen bis zum nächsten Start: $*" >&2
    return 124
  fi
  if command -v timeout >/dev/null 2>&1; then
    timeout -k 5 "$max" "$@"
  else
    "$@"
  fi
}
# ── Ende Startzeit-Budget ──

# BEGIN DVHUB GIT CONFIG — keep this block byte-identical in install.sh, post-update.sh and dvhub-update.sh.
# git-Konfiguration des Programmordners bereinigen (Gegenprüfung a75c2cea).
# Bis zur Rechte-Härtung vom 25.10.2026 gehörte .git dem Dienstbenutzer. Wer ihn
# kontrollierte, konnte in .git/config Befehle ablegen, die root bei git
# fetch/checkout ausführt: core.fsmonitor/sshCommand/pager, filter.*, diff.*,
# merge.*, remote.*.uploadpack, url.*.insteadOf (lenkt z. B. auf ssh mit eigenem
# core.sshCommand um), include.path, alias.*, credential.helper … — und in
# .git/info/attributes Dateien einem solchen Treiber zuordnen. Die -c-Schalter
# der root-Aufrufe decken nur Hooks und fsmonitor ab.
# Darum vor dem ersten git-Aufruf als root: in .git/config (und
# .git/config.worktree) bleiben nur die Schlüssel, die ein DVhub-Klon braucht
# (dvhub_git_key_allowed); alles andere wird entfernt — eine Zeile je Schlüssel
# im Log, ohne Wert —, das Original vorher gesichert (config.dvhub-bak-<zeit>,
# 0600). Ebenso Zeilen mit filter=, diff= oder merge= in .git/info/attributes.
# Kein neuer Klon (Download, Ausfall auf schwachen Boards, Forks und Spiegel).
# Die Quelle (remote.*.url) bleibt, wie sie ist — auch Forks und Spiegel. Hat
# sie eine unzulässige Form (ext::, fd::, unbekannter Transport, „-“ am Anfang),
# wird nichts umgeschrieben: Rückgabe 2, nichts geändert, das Update hält an.
# Ebenso abgelehnt: ein Fernstellenname oder branch.*.remote/
# extensions.partialclone mit „-“ am Anfang (Teil-Klon reicht ihn als Option an
# git fetch). Ein unveränderter Klon bleibt Byte für Byte, wie er ist (keine
# Sicherung, keine Ausgabe); war eine Datei fremd oder für andere schreibbar,
# kommt derselbe Inhalt als neue Datei zurück (kein offener Schreibzugriff). Liest die Datei mit git config --file --no-includes, nie über
# das Repo selbst.
# Rückgabe: 0 sauber oder bereinigt, 1 Fehler, 2 abgelehnt.
dvhub_git_key_allowed() {  # <schlüssel, wie git config --list ihn schreibt>
  case "$1" in
    core.repositoryformatversion|core.filemode|core.bare|core.logallrefupdates) return 0 ;;
    core.ignorecase|core.precomposeunicode|core.symlinks) return 0 ;;
    # Repository-Format: ohne seine Erweiterung ist ein Repo unlesbar; keine
    # nennt einen Befehl, unbekannte lehnt git selbst ab. config.worktree
    # (extensions.worktreeConfig) wird mit bereinigt.
    extensions.*) return 0 ;;
    remote.*.url|remote.*.fetch|remote.*.tagopt|remote.*.prune) return 0 ;;
    # Teil-Klon (--filter): ohne diese fehlen beim Auschecken Objekte.
    remote.*.promisor|remote.*.partialclonefilter) return 0 ;;
    branch.*.remote|branch.*.merge|branch.*.rebase) return 0 ;;
    gc.auto|fetch.prune|pull.rebase|pull.ff|user.name|user.email|advice.*) return 0 ;;
  esac
  return 1
}
dvhub_git_url_problem() {  # <url> — gibt den Grund aus (Rückgabe 0), wenn die Form unzulässig ist
  local u="$1" re scheme rest
  case "$u" in
    '') echo "leer"; return 0 ;;
    -*) echo "beginnt mit „-“ (würde als Option gelesen)"; return 0 ;;
    *[[:cntrl:]]*) echo "enthält Steuerzeichen"; return 0 ;;
  esac
  # <name>::… startet das Programm git-remote-<name> (ext:: führt Befehle aus).
  re='^([A-Za-z0-9+.-]+)::'
  if [[ "$u" =~ $re ]]; then echo "Fremdtransport ${BASH_REMATCH[1]}::"; return 0; fi
  re='^([A-Za-z][A-Za-z0-9+.-]*)://(.*)$'
  if [[ "$u" =~ $re ]]; then
    scheme="${BASH_REMATCH[1]}"; rest="${BASH_REMATCH[2]}"
    case "$(printf '%s' "$scheme" | tr '[:upper:]' '[:lower:]')" in
      https|http|ssh|git+ssh|ssh+git|git|file) ;;
      *) echo "unbekannter Transport ${scheme}://"; return 0 ;;
    esac
    re='^([^/@]*@)?-'
    if [[ "$rest" =~ $re ]]; then echo "Rechnername beginnt mit „-“"; return 0; fi
    return 1
  fi
  [[ "$u" == /* ]] && return 1   # lokaler Pfad
  # scp-Form [benutzer@]rechner:pfad (git@github.com:…)
  re='^([A-Za-z0-9._~%+-]+@)?([A-Za-z0-9][A-Za-z0-9._-]*|\[[0-9A-Fa-f:.]+\]):'
  [[ "$u" =~ $re ]] && return 1
  echo "unbekannte Form (erlaubt: https://, ssh://, git@rechner:pfad, git://, file://, absoluter Pfad)"
  return 0
}
dvhub_git_mask() {  # <schlüssel> — Zugangsdaten in einer URL im Abschnittsnamen ausblenden
  local re='^(.*://)[^/@]*@(.*)$'
  if [[ "$1" =~ $re ]]; then printf '%s***@%s' "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}"; else printf '%s' "$1"; fi
}
dvhub_git_rm() { local x; for x in "$@"; do [[ -z "$x" ]] || rm -f "$x"; done; return 0; }
dvhub_git_backup_name() {  # <datei> <stempel>
  local bak="$1.dvhub-bak-$2" n=0
  while [[ -e "$bak" || -L "$bak" ]]; do n=$((n + 1)); bak="$1.dvhub-bak-$2-$n"; done
  printf '%s' "$bak"
}
dvhub_git_clean_file() {  # <datei> <schnappschuss> <schlüssel, zeilenweise> <stempel>
  local f="$1" snap="$2" keys="$3" tmp key sec left k bak
  tmp="$(mktemp "$f.dvhub-new.XXXXXX")" || return 1
  if ! cat "$snap" > "$tmp"; then rm -f "$tmp"; return 1; fi
  while IFS= read -r key; do
    [[ -n "$key" ]] || continue
    if ! (cd / && git config --file "$tmp" --unset-all "$key"); then
      echo "  git-Konfiguration: $(dvhub_git_mask "$key") in $f nicht entfernbar — nichts geändert" >&2
      rm -f "$tmp"; return 1
    fi
  done <<< "$keys"
  if ! left="$(cd / && git config --file "$tmp" --no-includes --name-only --list)"; then rm -f "$tmp"; return 1; fi
  while IFS= read -r k; do
    [[ -z "$k" ]] || dvhub_git_key_allowed "$k" || { echo "  git-Konfiguration: $f nach dem Bereinigen nicht sauber — nichts geändert" >&2; rm -f "$tmp"; return 1; }
  done <<< "$left"
  # Abschnitte ohne verbliebenen Schlüssel ganz entfernen ([filter "x"] …).
  while IFS= read -r key; do
    [[ -n "$key" ]] || continue
    sec="${key%.*}"
    case $'\n'"$left" in *$'\n'"$sec".*) continue ;; esac
    (cd / && git config --file "$tmp" --remove-section "$sec") 2>/dev/null || true
  done <<< "$keys"
  chmod 0644 "$tmp" || { rm -f "$tmp"; return 1; }
  bak="$(dvhub_git_backup_name "$f" "$4")"
  # Schnappschuss = Original, root-eigen 0600 (mktemp); dann atomar ersetzen.
  if ! mv -f "$snap" "$bak"; then rm -f "$tmp"; return 1; fi
  if ! mv -f "$tmp" "$f"; then rm -f "$tmp"; return 1; fi
  while IFS= read -r key; do
    [[ -n "$key" ]] && echo "  git-Konfiguration: $(dvhub_git_mask "$key") entfernt (.git/${f##*/.git/})"
  done <<< "$keys"
  echo "  git-Konfiguration: Original gesichert in $bak"
}
dvhub_git_secure() {  # <pfad> <uid> <gid> — 0 schon sicher, 3 umgestellt, 1 Fehler
  [[ -n "$(find "$1" -maxdepth 0 \( ! -user "$2" -o -perm -0020 -o -perm -0002 \) -print 2>/dev/null)" ]] || return 0
  { chown -h "$2:$3" "$1" && chmod go-w "$1"; } 2>/dev/null || return 1
  return 3
}
dvhub_git_republish() {  # <schnappschuss> <datei> — geprüften Inhalt als neue Inode einsetzen
  chmod 0644 "$1" && mv -f "$1" "$2"
}
dvhub_sanitize_git_config() {  # <programmordner>
  local dir gd p f uid gid snap list origin entry key val why bad="" keys stamp re rc name line
  local snap_cfg="" keys_cfg="" snap_wt="" keys_wt="" fresh_cfg=0 fresh_wt=0 fresh_attr=0
  dir="$(cd "$1" 2>/dev/null && pwd -P)" || return 0
  gd="$dir/.git"
  [[ -e "$gd" || -L "$gd" ]] || return 0
  uid="$(id -u)"; gid="$(id -g)"
  # Von außen nach innen: erst einen Ordner sichern (gehört dem Aufrufer, für
  # andere nicht schreibbar), dann prüfen, was darin liegt — sonst legt der
  # Dienstbenutzer zwischen Prüfen und Sichern noch etwas an (Gegenprüfung
  # b2274d8b). Verweise oder ein umgelenktes Repo (commondir) ließen root fremde
  # Dateien lesen oder schreiben — kommt in einem Klon nicht vor: ablehnen.
  # Auf einer root-eigenen Box ändert das Sichern nichts.
  rc=0; dvhub_git_secure "$dir" "$uid" "$gid" || rc=$?
  [[ "$rc" -ne 1 ]] || { echo "  git-Konfiguration: Besitz/Rechte von $dir nicht zu setzen — nichts geändert" >&2; return 1; }
  for p in "$gd" "$gd/info"; do
    if [[ -L "$p" ]] || { [[ -e "$p" ]] && [[ ! -d "$p" ]]; }; then
      echo "  git-Konfiguration abgelehnt: $p ist kein Ordner (Verweis oder Datei) — nichts geändert, Update angehalten; bitte prüfen" >&2
      return 2
    fi
    [[ -e "$p" ]] || continue
    rc=0; dvhub_git_secure "$p" "$uid" "$gid" || rc=$?
    [[ "$rc" -ne 1 ]] || { echo "  git-Konfiguration: Besitz/Rechte von $p nicht zu setzen — nichts geändert" >&2; return 1; }
  done
  for p in "$gd/config" "$gd/config.worktree" "$gd/info/attributes" "$gd/commondir"; do
    if [[ -L "$p" ]] || { [[ -e "$p" ]] && [[ ! -f "$p" || "$p" == "$gd/commondir" ]]; }; then
      echo "  git-Konfiguration abgelehnt: $p ist ein Verweis oder lenkt git um — nichts geändert, Update angehalten; bitte prüfen" >&2
      return 2
    fi
  done
  [[ -f "$gd/config" ]] || return 0
  # Dateien sichern. War eine fremd oder für andere schreibbar, kann der
  # Dienstbenutzer noch einen offenen Schreib-Deskriptor halten — chown/chmod
  # nehmen ihn nicht weg. Solche Dateien ersetzt der geprüfte Schnappschuss als
  # neue Inode, auch wenn nichts zu entfernen war (Gegenprüfung b2274d8b).
  for p in config config.worktree info/attributes; do
    [[ -e "$gd/$p" ]] || continue
    rc=0; dvhub_git_secure "$gd/$p" "$uid" "$gid" || rc=$?
    [[ "$rc" -ne 1 ]] || { echo "  git-Konfiguration: Besitz/Rechte von $gd/$p nicht zu setzen — nichts geändert" >&2; return 1; }
    if [[ "$rc" -eq 3 ]]; then
      case "$p" in config) fresh_cfg=1 ;; config.worktree) fresh_wt=1 ;; *) fresh_attr=1 ;; esac
    fi
  done
  # Lesen: Schnappschuss (danach ändert niemand mehr, was geprüft wurde).
  for f in config config.worktree; do
    [[ -f "$gd/$f" ]] || continue
    snap="$(mktemp "$gd/$f.dvhub-snap.XXXXXX")" || { dvhub_git_rm "$snap_cfg"; return 1; }
    list="$(mktemp "$gd/$f.dvhub-list.XXXXXX")" || { dvhub_git_rm "$snap" "$snap_cfg"; return 1; }
    rc=0
    cat "$gd/$f" > "$snap" || rc=1
    [[ "$rc" -eq 0 ]] && { (cd / && git config --file "$snap" --no-includes --show-origin --list -z) > "$list" || rc=1; }
    if [[ "$rc" -ne 0 ]]; then
      echo "  git-Konfiguration: $gd/$f nicht lesbar — nichts geändert" >&2
      dvhub_git_rm "$snap" "$list" "$snap_cfg"; return 1
    fi
    keys=""
    while IFS= read -r -d '' origin && IFS= read -r -d '' entry; do
      if [[ "$origin" != "file:$snap" ]]; then rc=1; break; fi
      key="${entry%%$'\n'*}"
      val=""
      [[ "$entry" == *$'\n'* ]] && val="${entry#*$'\n'}"
      line=""
      if [[ "$key" == remote.*.url ]] && why="$(dvhub_git_url_problem "$val")"; then
        line="  git-Konfiguration abgelehnt: $(dvhub_git_mask "$key") in .git/$f — $why"
      fi
      # Ein Fernstellenname mit „-“ am Anfang wird beim Nachladen eines
      # Teil-Klons als Option an git fetch gereicht (Gegenprüfung b2274d8b).
      # Den Namen selbst nicht ausgeben (er trägt die Option).
      case "$key" in
        remote.*.*)
          name="${key#remote.}"; name="${name%.*}"
          [[ "$name" == -* ]] && line="  git-Konfiguration abgelehnt: Fernstelle remote.<…> in .git/$f — Fernstellenname beginnt mit „-“ (würde als Option gelesen)"
          ;;
        branch.*.remote|branch.*.pushremote|extensions.partialclone)
          [[ "$val" == -* ]] && line="  git-Konfiguration abgelehnt: $(dvhub_git_mask "$key") in .git/$f — Fernstellenname beginnt mit „-“ (würde als Option gelesen)"
          ;;
      esac
      if [[ -n "$line" ]]; then
        case $'\n'"$bad" in *$'\n'"$line"$'\n'*) ;; *) bad="$bad$line"$'\n' ;; esac
      fi
      dvhub_git_key_allowed "$key" && continue
      case $'\n'"$keys" in *$'\n'"$key"$'\n'*) continue ;; esac
      keys="$keys$key"$'\n'
    done < "$list"
    rm -f "$list"
    if [[ "$rc" -ne 0 ]]; then
      echo "  git-Konfiguration: $gd/$f unerwartet gelesen — nichts geändert" >&2
      dvhub_git_rm "$snap" "$snap_cfg"; return 1
    fi
    if [[ "$f" == config ]]; then snap_cfg="$snap"; keys_cfg="$keys"; else snap_wt="$snap"; keys_wt="$keys"; fi
  done
  if [[ -n "$bad" ]]; then
    printf '%s' "$bad" >&2
    echo "  git-Konfiguration: Quelle nicht umgeschrieben, nichts geändert — Update angehalten; bitte remote-Einträge in $gd/config prüfen" >&2
    dvhub_git_rm "$snap_cfg" "$snap_wt"
    return 2
  fi
  stamp="$(date +%Y%m%d-%H%M%S)"
  rc=0
  if [[ -n "$keys_cfg" ]]; then dvhub_git_clean_file "$gd/config" "$snap_cfg" "$keys_cfg" "$stamp" || rc=1
  elif [[ "$fresh_cfg" -eq 1 ]]; then dvhub_git_republish "$snap_cfg" "$gd/config" || rc=1; fi
  if [[ "$rc" -eq 0 && -n "$snap_wt" ]]; then
    if [[ -n "$keys_wt" ]]; then dvhub_git_clean_file "$gd/config.worktree" "$snap_wt" "$keys_wt" "$stamp" || rc=1
    elif [[ "$fresh_wt" -eq 1 ]]; then dvhub_git_republish "$snap_wt" "$gd/config.worktree" || rc=1; fi
  fi
  dvhub_git_rm "$snap_cfg" "$snap_wt"
  [[ "$rc" -eq 0 ]] || { echo "  git-Konfiguration: nicht zu schreiben" >&2; return 1; }
  # .git/info/attributes: Zeilen, die Dateien einem filter-, diff- oder
  # merge-Treiber zuordnen (Kommentare bleiben).
  f="$gd/info/attributes"
  re='^[[:space:]]*[^#[:space:]].*[[:space:]](filter|diff|merge)='
  [[ -f "$f" ]] || return 0
  snap="$(mktemp "$f.dvhub-snap.XXXXXX")" || return 1
  if ! cat "$f" > "$snap"; then rm -f "$snap"; echo "  git-Attribute: $f nicht lesbar" >&2; return 1; fi
  if ! grep -Eq "$re" "$snap" 2>/dev/null; then
    rc=0
    if [[ "$fresh_attr" -eq 1 ]]; then dvhub_git_republish "$snap" "$f" || rc=1; fi
    rm -f "$snap"
    [[ "$rc" -eq 0 ]] || { echo "  git-Attribute: $f nicht zu schreiben" >&2; return 1; }
    return 0
  fi
  list="$(mktemp "$f.dvhub-new.XXXXXX")" || { rm -f "$snap"; return 1; }
  rc=0
  grep -Ev "$re" "$snap" > "$list" || [[ $? -eq 1 ]] || rc=1
  [[ "$rc" -eq 0 ]] && { chmod 0644 "$list" || rc=1; }
  if [[ "$rc" -eq 0 ]]; then
    p="$(dvhub_git_backup_name "$f" "$stamp")"
    mv -f "$snap" "$p" && mv -f "$list" "$f" || rc=1
  fi
  if [[ "$rc" -ne 0 ]]; then
    echo "  git-Attribute: $f nicht zu bereinigen" >&2
    rm -f "$snap" "$list"; return 1
  fi
  grep -E "$re" "$p" | while IFS= read -r entry; do
    echo "  git-Attribute: Zeile entfernt (.git/info/attributes): ${entry:0:120}"
  done
  echo "  git-Attribute: Original gesichert in $p"
  return 0
}
# END DVHUB GIT CONFIG

# BEGIN DVHUB INSTALL-DIR OWNERSHIP — keep this block byte-identical in install.sh and post-update.sh.
# DVHUB_ROOT_OWNED_INSTALL (Review 25.10.2026, P1): der Programmordner gehört
# root und ist für den Dienstbenutzer nur lesbar. root führt daraus bei jedem
# Dienststart post-update.sh und weitere Skripte aus; gehörte er dem
# Dienstbenutzer, könnte der sie vorher ändern. Der Dienst schreibt nur in
# CONFIG_DIR und DATA_DIR; Updates aus der Oberfläche laufen über
# /usr/local/libexec/dvhub-update. Die Marke oben ist die Untergrenze, die
# dvhub-update beim Auschecken prüft — nicht entfernen.
# Voller Durchlauf nur, wenn sich der Stand geändert hat oder etwas nicht passt
# (Marker .root-owned-rev, selbst root-eigen); sonst kostet der Schritt nichts.
# Geändert wird nur, was nicht passt (Gegenprüfung 25.10.2026: früher chown -R
# über alles, auch die großen venvs). Optional mit Zeitgrenze (post-update.sh,
# Dienststart): reicht sie nicht, bleibt der Marker alt und der nächste Lauf
# macht dort weiter, wo noch etwas falsch ist.
# safe.directory (systemweit) lässt den Dienstbenutzer im root-eigenen Repo
# lesen (Update-Prüfung: git rev-parse/log/tag).
# Ausnahme .git/…dvhub-bak-*: Sicherungen der bereinigten git-Konfiguration
# (Block DVHUB GIT CONFIG) gehören root und bleiben 0600 — kein a+r (nur
# gewöhnliche Dateien, die für niemanden sonst schreibbar sind).
dvhub_root_own_install_dir() {  # <ordner> [<höchstens sekunden je Schritt>]
  local dir="$1" mark="$1/.root-owned-rev" want lim=() rc=0 wrong
  [[ -d "$dir" ]] || return 0
  [[ -n "${2:-}" ]] && command -v timeout >/dev/null 2>&1 && lim=(timeout -k 5 "$2")
  want="$(git -c safe.directory="$dir" -c core.fsmonitor=false -C "$dir" rev-parse --verify -q HEAD 2>/dev/null)" || want=nogit
  if [[ "$(cat "$mark" 2>/dev/null)" != "$want" || -z "$(find "$dir" "$mark" -maxdepth 0 -user 0 2>/dev/null | sed -n 2p)" ]]; then
    wrong="$(${lim[@]+"${lim[@]}"} find "$dir" -xdev \( \( ! -user 0 -o ! -group 0 \) -o \( ! -type l ! \( -type f -path "$dir/.git/*" -name '*.dvhub-bak-*' ! -perm -0020 ! -perm -0002 \) \( -perm -0020 -o -perm -0002 -o ! -perm -0004 -o \( -type d ! -perm -0001 \) \) \) \) -print -quit 2>/dev/null)" || rc=$?
    if [[ -n "$wrong" && "$rc" -ne 124 && "$rc" -ne 137 ]]; then
      echo "  Rechte: $dir gehört root (Dienstbenutzer nur lesend)"
      # Ein Durchgang für Besitz und Rechte (Gegenprüfung c784e6a1).
      rc=0
      ${lim[@]+"${lim[@]}"} find "$dir" -xdev \( \( ! -user 0 -o ! -group 0 \) -exec chown -h 0:0 {} + -o -true \) \
        ! -type l ! \( -type f -path "$dir/.git/*" -name '*.dvhub-bak-*' ! -perm -0020 ! -perm -0002 \) \( -perm -0020 -o -perm -0002 -o ! -perm -0004 -o \( -type d ! -perm -0001 \) \) -exec chmod go-w,a+rX {} + 2>/dev/null || rc=$?
    fi
    if [[ "$rc" -eq 124 || "$rc" -eq 137 ]]; then
      echo "  Rechte: Zeitgrenze erreicht — der nächste Start setzt fort" >&2
      return 1
    fi
    rm -f "$mark"
    printf '%s\n' "$want" > "$mark"
  fi
  if command -v git >/dev/null 2>&1 && ! git config --system --get-all safe.directory 2>/dev/null | grep -Fxq "$dir"; then
    git config --system --add safe.directory "$dir" 2>/dev/null || true
  fi
}
# END DVHUB INSTALL-DIR OWNERSHIP

# BEGIN DVHUB CONFIG DIRS — keep this block byte-identical in install.sh and post-update.sh.
# Der Konfigurationsordner gehört dem Dienstbenutzer, root arbeitet aber darin
# (Strix R-0001/R-0006/T-0003, 30.10.2026). Ein Verweis, den der Dienstbenutzer
# dort anlegt, darf root nirgendwohin lenken: tls/x.pem → /usr/local/libexec/
# dvhub-update ließ root den Update-Helfer per chown an dvhub geben (über
# dessen sudo-Regel → root), tls/key.pem → <datei> ließ openssl den Schlüssel
# hineinschreiben, vpn → /usr/local/libexec ließ root dort chmod 700 setzen.
# Darum wechselt root Teil für Teil hinein (cd -P; danach zählt die Inode des
# Arbeitsordners, nicht mehr der Name) und legt neue Dateien in einem eigenen,
# nur root zugänglichen Zwischenordner an.
dvhub_cfg_cd() {  # <vertrauter ordner> <teil>… — nur in einer Subshell aufrufen
  cd -P -- "$1" || return 1
  shift
  local part here
  for part in "$@"; do
    here="$(pwd -P)" || return 1
    if [[ -L "$part" ]]; then
      echo "  WARN: $here/$part war ein Verweis — durch einen eigenen Ordner ersetzt" >&2
      rm -f -- "$part" || return 1
    fi
    [[ -d "$part" ]] || mkdir -- "$part" || return 1
    cd -P -- "$part" || return 1
    if [[ "$(pwd -P)" != "${here%/}/$part" ]]; then
      echo "  WARN: $here/$part ist kein eigener Ordner — übersprungen" >&2
      return 1
    fi
  done
}
dvhub_cfg_dir() {  # <konfigurationsordner> <modus oder leer> <teil>… — Unterordner anlegen, ohne Verweisen zu folgen
  local base=$1 mode=$2
  shift 2
  ( dvhub_cfg_cd "$base" "$@" && { [[ -z "$mode" ]] || chmod "$mode" .; } )
}
# Selbstsigniertes Zertifikat nur, wenn in tls/ nichts Eigenes liegt. Rückgabe
# 0 erzeugt, 3 vorhanden bzw. eigene Einrichtung (unverändert), sonst Fehler.
# <vorsatz> z. B. eine Zeitgrenze (pu_bounded 30).
# Verweise bleiben stehen (certbot: cert.pem → /etc/letsencrypt/live/<name>/
# fullchain.pem; Gesamtprüfung 03.11.2026, Befund 8). Sicher ist das, weil
# root nie DURCH einen Verweis schreibt, chownt oder Inhalte liest: das neue
# Paar entsteht im root-eigenen Zwischenordner, harte Verweise ersetzen nur
# fehlende Einträge, und ein Verweis namens cert.pem oder key.pem verhindert
# das Erzeugen ganz. Sein Ziel wird nur per stat eingeordnet (reguläre Datei
# von root oder dem Dienstbenutzer), um zu melden, was HTTPS nicht laden kann.
# Die App liest die Dateien als Dienstbenutzer — über einen Verweis bekommt sie
# nichts, was sie nicht ohnehin lesen dürfte.
dvhub_tls_target_ok() {  # <eintrag im aktuellen ordner> <dienstbenutzer>
  local uid owner=(-user 0)
  uid="$(id -u "$2" 2>/dev/null)" && owner=( \( -user 0 -o -user "$uid" \) )
  [[ -n "$(find -L "./$1" -maxdepth 0 -type f "${owner[@]}" -print 2>/dev/null)" ]]
}
# Lesbar für den Dienstbenutzer? Die App liest als er (certbot legt
# privkey.pem 0600 root an). Geprüft als er selbst (runuser), nicht als root;
# ohne runuser oder Benutzer gilt es als lesbar (keine Falschmeldung).
dvhub_tls_readable() {  # <eintrag im aktuellen ordner> <dienstbenutzer>
  command -v runuser >/dev/null 2>&1 && id -u "$2" >/dev/null 2>&1 || return 0
  runuser -u "$2" -- test -r "./$1"
}
dvhub_tls_shown() {  # <verweis> — Ziel ohne Steuerzeichen, gekürzt (stammt vom Dienstbenutzer)
  printf '%s' "$(readlink -- "$1" 2>/dev/null)" | LC_ALL=C tr -c '[:print:]' '?' | cut -c1-200
}
dvhub_tls_selfsigned() {  # <konfigurationsordner> <dienstbenutzer> [<vorsatz>…]
  local base=$1 user=$2
  shift 2
  (
    dvhub_cfg_cd "$base" tls || exit 1
    tls_real="$(pwd -P)" || exit 1
    linked=0
    for f in cert.pem key.pem; do
      if [[ -L "$f" ]]; then
        linked=1
        if ! dvhub_tls_target_ok "$f" "$user"; then
          echo "  WARN: $tls_real/$f verweist auf „$(dvhub_tls_shown "$f")“ — keine reguläre Datei von root oder $user; HTTPS lädt es so nicht (Verweis bleibt)" >&2
        elif ! dvhub_tls_readable "$f" "$user"; then
          echo "  WARN: $tls_real/$f: Ziel für $user nicht lesbar — HTTPS bleibt aus, bis $user es lesen darf (certbot: z. B. per deploy-hook Gruppe $user mit Leserecht auf archive/, live/ und die Dateien; Verweis bleibt)" >&2
        fi
      elif [[ -e "$f" && ! -f "$f" ]]; then
        echo "  WARN: $tls_real/$f ist keine Datei — bleibt unverändert" >&2
      fi
    done
    # Vorhandenes Zertifikat (Datei oder Verweis) bleibt — ein eigener
    # Schlüssel darf anders heißen (tlsKeyPath, Gegenprüfung 2b43209c).
    if [[ -e cert.pem || -L cert.pem ]]; then
      [[ -e key.pem || -L key.pem ]] || echo "  WARN: $tls_real/cert.pem ohne key.pem — HTTPS braucht den Schlüssel (key.pem oder tlsKeyPath)" >&2
      exit 3
    fi
    # Verlinkter Schlüssel ohne Zertifikat: eine eigene, halb fertige
    # Einrichtung — nicht durch ein selbstsigniertes Paar ersetzen.
    [[ -e key.pem && ! -f key.pem && ! -L key.pem ]] && exit 3
    if [[ "$linked" -eq 1 ]]; then
      echo "  WARN: $tls_real/key.pem ist ein Verweis, cert.pem fehlt — kein selbstsigniertes Paar erzeugt (eigenes Zertifikat als cert.pem ablegen oder key.pem entfernen)" >&2
      exit 3
    fi
    stage="$(mktemp -d .neu.XXXXXX)" || exit 1
    trap 'rm -rf -- "$stage"' EXIT
    (
      # root-eigen, 0700, leer und wirklich der eben angelegte Ordner (kein
      # nachträglich untergeschobener Verweis, Gegenprüfung d5655361, P3):
      # hier kann der Dienstbenutzer nichts vorlegen.
      cd -P -- "$stage" && [[ "$(pwd -P)" == "$tls_real/$stage" && -O . && -z "$(ls -A)" ]] || exit 1
      "$@" openssl req -x509 -newkey rsa:2048 -nodes -keyout key.pem -out cert.pem \
        -days 397 -subj "/CN=dvhub/O=DVhub/C=DE" 2>/dev/null || exit 1
      chmod 600 key.pem && chmod 644 cert.pem && chown "$user:$user" key.pem cert.pem || exit 1
      # Harte Verweise ersetzen den Eintrag im tls-Ordner (auch einen Verweis
      # dort) und folgen keinem; cert.pem zuletzt — es zeigt „fertig“.
      ln -fn key.pem ../key.pem && ln -fn cert.pem ../cert.pem
    )
  )
}
# config.json enthält Geheimnisse (apiToken, Zugangsdaten): 0600 und
# Dienstbenutzer, ohne einem Verweis zu folgen (O_NOFOLLOW + fchmod/fchown).
dvhub_cfg_secure_file() {  # <datei> <dienstbenutzer>
  local uid gid
  uid="$(id -u "$2" 2>/dev/null)" && gid="$(id -g "$2" 2>/dev/null)" || return 1
  node -e '
    const fs = require("fs");
    const [file, uid, gid] = process.argv.slice(1);
    let fd;
    try { fd = fs.openSync(file, fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW | fs.constants.O_NONBLOCK); }
    catch (e) {
      if (e.code === "ENOENT") process.exit(0);
      console.error(`  WARN: ${file}: ${e.code === "ELOOP" ? "ist ein Verweis — Rechte nicht gesetzt" : e.message}`);
      process.exit(1);
    }
    try {
      if (!fs.fstatSync(fd).isFile()) { console.error(`  WARN: ${file} ist keine Datei`); process.exit(1); }
      fs.fchownSync(fd, Number(uid), Number(gid));
      fs.fchmodSync(fd, 0o600);
    } finally { fs.closeSync(fd); }
  ' "$1" "$uid" "$gid"
}
# END DVHUB CONFIG DIRS

# ── 0a. git-Konfiguration bereinigen — vor dem ersten git-Aufruf als root ──
# (Rechte-Schritt unten liest HEAD mit git.) Abgelehnt (unzulässige Quelle) oder
# Fehler: DVhub startet trotzdem; Updates halten an, bis es behoben ist.
dvhub_sanitize_git_config "$INSTALL_DIR" || echo "  WARN: git-Konfiguration in $INSTALL_DIR nicht bereinigt — Updates halten an, bis das behoben ist (Meldung oben)" >&2

# ── 0. Programmordner root-eigen — VOR allem, was daraus als root läuft ──
# Zeitgrenze je Durchgang: der erste Start nach der Umstellung geht einmal über
# den ganzen Ordner; reicht die Zeit nicht, macht der nächste Start weiter.
OWN_LIMIT="$(pu_left)"; (( OWN_LIMIT > 45 )) && OWN_LIMIT=45
dvhub_root_own_install_dir "$INSTALL_DIR" "$OWN_LIMIT" || echo "  WARN: Rechte für $INSTALL_DIR nicht (vollständig) gesetzt" >&2

# ── 1. Pakete ──
# wireguard-tools wird GETRENNT und OHNE Recommends installiert (T-UPDATE-SHARPEN
# 2026-07-03): sein Recommends `wireguard-modules` ist virtuell und wird nur von
# linux-image-* bereitgestellt — in einem LXC (kein Kernel-Paket) löst apt das
# durch ein KOMPLETTES Kernel-Image auf (~0,5 GB nutzlos; live beobachtet:
# linux-image-rt-amd64). Das Modul kommt im Container vom HOST-Kernel.
# Die übrigen Pakete behalten ihre Recommends — die sind FUNKTIONAL NÖTIG
# (strongswan-starter → strongswan-charon = der IKE-Daemon selbst; libstrongswan
# → libstrongswan-standard-plugins = Crypto-Plugins). NIE pauschal
# --no-install-recommends auf die ganze Liste!
NEEDED_PKGS=""
for pkg in openvpn strongswan autossh openssh-client openssh-server libjemalloc2; do
  if ! dpkg -s "$pkg" >/dev/null 2>&1; then
    NEEDED_PKGS="$NEEDED_PKGS $pkg"
  fi
done
NEED_WG=""
if ! dpkg -s wireguard-tools >/dev/null 2>&1; then
  NEED_WG="wireguard-tools"
fi
if [[ -n "$NEEDED_PKGS" || -n "$NEED_WG" ]]; then
  # T-0077: NON-FATAL. The packages are VPN tools (openvpn/wg/strongswan), not
  # required for the core app to boot — best-effort, retry next run.
  # Entkoppelt (Gegenprüfung 25.10.2026): apt-get update + install brauchen auf
  # einem langsamen Board mit schlechtem Netz leicht mehr als TimeoutStartSec.
  # Eine eigene transiente Unit läuft weiter, auch wenn DVhub neu startet; der
  # nächste Start prüft wieder mit dpkg -s und stößt nur an, was noch fehlt.
  # DPkg::Lock::Timeout: wartet auf andere apt-Läufe (TimescaleDB, Stack-Update),
  # statt sofort zu scheitern.
  PKG_SCRIPT='apt-get -o DPkg::Lock::Timeout=300 update -qq || exit 1
if [ -n "$1" ]; then DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=300 install -y $1 || exit 1; fi
if [ -n "$2" ]; then DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=300 install -y --no-install-recommends "$2" || exit 1; fi
echo "Pakete installiert:$1 $2"'
  if systemctl is-active --quiet dvhub-vpn-packages.service 2>/dev/null; then
    echo "  Pakete:$NEEDED_PKGS ${NEED_WG} — Installation läuft bereits im Hintergrund"
  elif command -v systemd-run >/dev/null 2>&1 \
      && systemd-run --collect --quiet --unit "dvhub-vpn-packages" \
           --description "DVhub fehlende Pakete (VPN, Fern-Support)" \
           --property=StandardOutput="append:$DATA_DIR/vpn-packages.log" \
           --property=StandardError="append:$DATA_DIR/vpn-packages.log" \
           bash -c "$PKG_SCRIPT" dvhub-vpn-packages "${NEEDED_PKGS# }" "$NEED_WG" 2>/dev/null; then
    echo "  Pakete:$NEEDED_PKGS ${NEED_WG} — Installation im Hintergrund gestartet (Log: $DATA_DIR/vpn-packages.log)"
  else
    setsid bash -c "$PKG_SCRIPT" dvhub-vpn-packages "${NEEDED_PKGS# }" "$NEED_WG" </dev/null >>"$DATA_DIR/vpn-packages.log" 2>&1 &
    echo "  Pakete:$NEEDED_PKGS ${NEED_WG} — Installation im Hintergrund gestartet (ohne systemd-run)"
  fi
else
  echo "  Pakete: OK"
fi

# ── 2. Port-Recht (80, 443, 502) + Speicherverwalter ──
# Frueher setcap an der node-Datei; jetzt AmbientCapabilities + jemalloc per
# Drop-in, Umstieg ueber zwei Starts (Begruendung in node-runtime-provision.sh).
# Fehlt das Skript (Teil-Deploy), bleibt es beim alten setcap.
NODE_BIN="$(command -v node)"
if [[ -f "$INSTALL_DIR/node-runtime-provision.sh" ]]; then
  pu_bounded 20 env SERVICE_NAME="$SERVICE_NAME" DATA_DIR="$DATA_DIR" NODE_BIN="$NODE_BIN" \
    bash "$INSTALL_DIR/node-runtime-provision.sh" || true
elif [[ -n "$NODE_BIN" ]]; then
  setcap cap_net_bind_service=+ep "$NODE_BIN" 2>/dev/null || true
  echo "  setcap: OK ($NODE_BIN)"
fi

# ── 3. Verzeichnisse ──
# Ohne Verweisen zu folgen (BEGIN DVHUB CONFIG DIRS, Strix R-0006).
mkdir -p "$CONFIG_DIR"
DIRS_OK=1
dvhub_cfg_dir "$CONFIG_DIR" 700 vpn || DIRS_OK=0
dvhub_cfg_dir "$CONFIG_DIR" 700 vpn profiles || DIRS_OK=0
dvhub_cfg_dir "$CONFIG_DIR" "" tls || DIRS_OK=0
dvhub_cfg_dir "$CONFIG_DIR" "" hersteller || DIRS_OK=0
if [[ "$DIRS_OK" -eq 1 ]]; then echo "  Verzeichnisse: OK"; else echo "  WARN: Verzeichnisse nicht vollständig (Meldung oben)" >&2; fi

# ── 3b. Herstellerprofile abgleichen (T-MANAGED-VENDOR-PROFILES) ──
# Fehlende Profile anlegen UND ausgelieferte Bugfixes an Bestandsboxen bringen,
# ohne Operator-Edits zu zerstören: ein UNVERÄNDERTES Profil (Hash in der
# ausgelieferten Historie hersteller/.shipped-hashes.json) wird mit der neuen
# Version überschrieben; ein GEÄNDERTES Profil (z. B. victron.json auf
# transport=mqtt umgestellt) bleibt stehen — die neue Version landet als
# <name>.dist daneben. Node-Helper (unit-getestet), non-fatal.
if [[ -d "$APP_DIR/hersteller" ]]; then
  pu_bounded 20 node "$INSTALL_DIR/scripts/reconcile-vendor-profiles.mjs" "$CONFIG_DIR" "$APP_DIR" \
    || echo "  (Herstellerprofil-Abgleich übersprungen — Node-Helper nicht ausführbar oder Zeit aufgebraucht)"
  chown -R "$SERVICE_USER:$SERVICE_USER" "$CONFIG_DIR/hersteller" 2>/dev/null || true
fi

# ── 4. Self-Signed TLS Zertifikat ──
# Plan 08-05 Task 1: 397 days (≤ 398) keeps the cert browser-compatible
# (Apple/Chrome/Mozilla hard-limit since Sep 2020). Was 3650 (10y).
# Erzeugt in einem root-eigenen Zwischenordner, ohne Verweisen in tls/ zu
# folgen (dvhub_tls_selfsigned, Strix R-0001); misslingt es, liegt nichts
# Halbes im Ordner und der nächste Start versucht es wieder.
TLS_RC=0
dvhub_tls_selfsigned "$CONFIG_DIR" "$SERVICE_USER" pu_bounded 30 || TLS_RC=$?
case "$TLS_RC" in
  0) echo "  TLS Zertifikat: neu erzeugt (selbstsigniert, 397 Tage)";;
  3) echo "  TLS Zertifikat: OK";;
  *) echo "  WARN: TLS-Zertifikat nicht erzeugt — nächster Start" >&2;;
esac

# ── 5. Sudoers (vollstaendig, idempotent) ──
IPSEC_PATH="$(command -v ipsec || echo /usr/sbin/ipsec)"
IP_PATH="$(command -v ip || echo /usr/sbin/ip)"
PKILL_PATH="$(command -v pkill || echo /usr/bin/pkill)"
SYSTEMCTL_PATH="$(command -v systemctl)"
# BEGIN DVHUB HELPERS — keep this block byte-identical in install.sh and post-update.sh.
# Root-eigene Hilfsskripte (Review/Gegenprüfung 25.10.2026): die sudoers-Regeln
# zeigen nur auf diese Kopien unter /usr/local/libexec, nie auf eine Datei im
# Programmordner und nie auf apt-get/setcap/openvpn/wg-quick mit beliebigen
# Argumenten. Jedes Skript prüft seine Argumente selbst. Die Kopie entsteht aus
# dem (root-eigenen) Programmordner, Platzhalter werden fest eingetragen
# (INSTALL_DIR, CONFIG_DIR, SERVICE_USER, SERVICE_NAME, INSTALLED=1 — ohne das letzte liefe
# ein Skript im Testbetrieb), und sie ersetzt die alte erst, wenn sie fertig ist.
DVHUB_LIBEXEC="${DVHUB_LIBEXEC:-/usr/local/libexec}"
IPSEC_LINK_PATH="$DVHUB_LIBEXEC/dvhub-ipsec-link"
MODBUS_REDIRECT_PATH="$DVHUB_LIBEXEC/dvhub-modbus-redirect"
UPDATE_HELPER_PATH="$DVHUB_LIBEXEC/dvhub-update"
APT_HELPER_PATH="$DVHUB_LIBEXEC/dvhub-apt"
SETCAP_HELPER_PATH="$DVHUB_LIBEXEC/dvhub-setcap"
VPN_HELPER_PATH="$DVHUB_LIBEXEC/dvhub-vpn"
dvhub_install_helper() {  # <datei im Programmordner> <ziel>
  local src="$INSTALL_DIR/$1" dest="$2" tmp
  [[ -f "$src" ]] || return 0
  install -d -o root -g root -m 0755 "$(dirname "$dest")" || return 1
  tmp="$(mktemp "${dest}.XXXXXX")" || return 1
  if sed -e "s|^INSTALL_DIR=\"@INSTALL_DIR@\"\$|INSTALL_DIR=\"${INSTALL_DIR}\"|" \
         -e "s|^CONFIG_DIR=\"@CONFIG_DIR@\"\$|CONFIG_DIR=\"${CONFIG_DIR}\"|" \
         -e "s|^SERVICE_USER=\"@SERVICE_USER@\"\$|SERVICE_USER=\"${SERVICE_USER}\"|" \
         -e "s|^SERVICE_NAME=\"@SERVICE_NAME@\"\$|SERVICE_NAME=\"${SERVICE_NAME}\"|" \
         -e "s|^INSTALLED=\"@INSTALLED@\"\$|INSTALLED=\"1\"|" "$src" > "$tmp" \
     && chown root:root "$tmp" && chmod 0755 "$tmp" && mv -f "$tmp" "$dest"; then
    return 0
  fi
  rm -f "$tmp"
  echo "  WARN: Hilfsskript $dest nicht installiert" >&2
  return 1
}
dvhub_install_helpers() {
  local rc=0
  dvhub_install_helper dvhub-ipsec-link.sh "$IPSEC_LINK_PATH" || rc=1
  dvhub_install_helper dvhub-modbus-redirect.sh "$MODBUS_REDIRECT_PATH" || rc=1
  dvhub_install_helper dvhub-update.sh "$UPDATE_HELPER_PATH" || rc=1
  dvhub_install_helper dvhub-apt.sh "$APT_HELPER_PATH" || rc=1
  dvhub_install_helper dvhub-setcap.sh "$SETCAP_HELPER_PATH" || rc=1
  dvhub_install_helper dvhub-vpn.sh "$VPN_HELPER_PATH" || rc=1
  return "$rc"
}
# END DVHUB HELPERS
dvhub_install_helpers || echo "  WARN: nicht alle Hilfsskripte installiert — betroffene Funktionen bis zum nächsten Start eingeschränkt" >&2
# BEGIN DVHUB RELEASE HELPER — keep this block byte-identical in install.sh and post-update.sh.
# Release-Pakete (docs/release-pakete.md): root-eigener Einstieg dvhub-release
# (Node, Platzhalter wie oben fest eingetragen) und der Vertrauensanker für die
# Paketsignaturen. Der Anker gehört root (/etc/dvhub gehört dem Dienst) und wird
# hier nur angelegt, solange er fehlt oder noch keinen Schlüssel hat — danach
# übernimmt ihn dvhub-release nur aus Paketen, die gegen ihn geprüft wurden.
RELEASE_HELPER_PATH="$DVHUB_LIBEXEC/dvhub-release"
RELEASE_TRUST="${DVHUB_RELEASE_TRUST:-/etc/dvhub-release/allowed_signers}"
dvhub_install_helper dvhub-release.cjs "$RELEASE_HELPER_PATH" || echo "  WARN: dvhub-release nicht installiert" >&2
if [[ -f "$INSTALL_DIR/release-keys/allowed_signers" ]] \
   && ! grep -qE '^[^#]*(ssh-ed25519|ssh-rsa|ecdsa-sha2-)' "$RELEASE_TRUST" 2>/dev/null; then
  install -d -o root -g root -m 0755 "$(dirname "$RELEASE_TRUST")" \
    && install -o root -g root -m 0644 "$INSTALL_DIR/release-keys/allowed_signers" "$RELEASE_TRUST" \
    || echo "  WARN: Vertrauensanker $RELEASE_TRUST nicht angelegt" >&2
fi
# END DVHUB RELEASE HELPER
SUDOERS_FILE="/etc/sudoers.d/${SERVICE_NAME}-service-actions"
# Erst in eine Nebendatei schreiben und mit visudo -c prüfen (2026-10-18):
# eine ungültige Datei in /etc/sudoers.d legt bei klassischem sudo ALLE
# sudo-Aufrufe lahm, sudo-rs überspringt ungültige Regeln still.
SUDOERS_NEW="$(mktemp /etc/dvhub-sudoers.XXXXXX)"
cat >"${SUDOERS_NEW}" <<SUDOERS
# BEGIN DVHUB SUDOERS — keep this block byte-identical with install.sh.
${SERVICE_USER} ALL=(root) NOPASSWD: ${SYSTEMCTL_PATH} restart ${SERVICE_NAME}.service
${SERVICE_USER} ALL=(root) NOPASSWD: ${SYSTEMCTL_PATH} is-active ${SERVICE_NAME}.service
${SERVICE_USER} ALL=(root) NOPASSWD: ${SYSTEMCTL_PATH} show ${SERVICE_NAME}.service *
# Fern-Support-Tunnel als eigener Dienst (2026-10-14): überlebt einen Neustart
# von DVhub. Nur Start/Stopp genau dieser Unit; sie läuft selbst als ${SERVICE_USER}.
${SERVICE_USER} ALL=(root) NOPASSWD: ${SYSTEMCTL_PATH} start dvhub-support-tunnel.service
${SERVICE_USER} ALL=(root) NOPASSWD: ${SYSTEMCTL_PATH} stop dvhub-support-tunnel.service
# EOS neu starten (2026-10-16): Knopf in der Oberfläche und Wache für hängende
# Läufe. Nur restart genau dieser Unit.
${SERVICE_USER} ALL=(root) NOPASSWD: ${SYSTEMCTL_PATH} restart eos.service
# OpenVPN und WireGuard (Gegenprüfung 25.10.2026, P2): nur über das
# root-eigene Hilfsskript dvhub-vpn. Es nimmt einen Profilnamen (keine Pfade,
# keine Optionen), liest das Profil als ${SERVICE_USER}, prüft die Kopie
# (OpenVPN: erlaubte Direktiven, --script-security 0; WireGuard: keine
# Pre/Post-Up/Down, kein SaveConfig) und startet nur sie. Früher:
# openvpn --config *, wg-quick up|down *, wg show * — beliebige Argumente als root.
${SERVICE_USER} ALL=(root) NOPASSWD: ${VPN_HELPER_PATH} openvpn up *
${SERVICE_USER} ALL=(root) NOPASSWD: ${VPN_HELPER_PATH} openvpn down
${SERVICE_USER} ALL=(root) NOPASSWD: ${VPN_HELPER_PATH} openvpn status
${SERVICE_USER} ALL=(root) NOPASSWD: ${VPN_HELPER_PATH} wireguard up *
${SERVICE_USER} ALL=(root) NOPASSWD: ${VPN_HELPER_PATH} wireguard down *
${SERVICE_USER} ALL=(root) NOPASSWD: ${VPN_HELPER_PATH} wireguard status
${SERVICE_USER} ALL=(root) NOPASSWD: ${IPSEC_PATH} up *
${SERVICE_USER} ALL=(root) NOPASSWD: ${IPSEC_PATH} down *
${SERVICE_USER} ALL=(root) NOPASSWD: ${IPSEC_PATH} status *
${SERVICE_USER} ALL=(root) NOPASSWD: ${IPSEC_PATH} reload
# IPsec-Verweise in /etc/ipsec.d (2026-10-18): nur über das root-eigene
# Hilfsskript (Kopie von dvhub-ipsec-link.sh, prüft den Profilnamen selbst).
# sudo-rs (Ubuntu 26.04) überspringt Regeln mit * oder ? mitten im Argument;
# erlaubt ist nur ein alleinstehendes * am Ende (test/sudoers-sudo-rs.test.js).
${SERVICE_USER} ALL=(root) NOPASSWD: ${IPSEC_LINK_PATH} link *
${SERVICE_USER} ALL=(root) NOPASSWD: ${IPSEC_LINK_PATH} unlink *
# Ersatzweg Modbus-Port (2026-10-18): Umleitung am Tunnel-Interface nur über
# das root-eigene Hilfsskript (prüft Interface und Ports selbst).
${SERVICE_USER} ALL=(root) NOPASSWD: ${MODBUS_REDIRECT_PATH} add *
${SERVICE_USER} ALL=(root) NOPASSWD: ${MODBUS_REDIRECT_PATH} del
${SERVICE_USER} ALL=(root) NOPASSWD: ${IP_PATH} link show *
${SERVICE_USER} ALL=(root) NOPASSWD: ${IP_PATH} addr show *
# Process control — pkill by exact process name, not generic kill PID.
# strongSwan charon/starter (OpenVPN beendet/prüft jetzt dvhub-vpn).
${SERVICE_USER} ALL=(root) NOPASSWD: ${PKILL_PATH} -15 -x charon
${SERVICE_USER} ALL=(root) NOPASSWD: ${PKILL_PATH} -15 -x starter
${SERVICE_USER} ALL=(root) NOPASSWD: ${PKILL_PATH} -9 -x charon
${SERVICE_USER} ALL=(root) NOPASSWD: ${PKILL_PATH} -9 -x starter
# Software-Update aus der Oberfläche (Review 25.10.2026): nur über den
# root-eigenen Einstieg dvhub-update (prüft Tag/Commit/Untergrenze selbst).
# Früher: bash ${INSTALL_DIR}/post-update.sh — eine Datei im Programmordner.
${SERVICE_USER} ALL=(root) NOPASSWD: ${UPDATE_HELPER_PATH} fetch
${SERVICE_USER} ALL=(root) NOPASSWD: ${UPDATE_HELPER_PATH} stash
${SERVICE_USER} ALL=(root) NOPASSWD: ${UPDATE_HELPER_PATH} stash-pop
${SERVICE_USER} ALL=(root) NOPASSWD: ${UPDATE_HELPER_PATH} checkout-main
${SERVICE_USER} ALL=(root) NOPASSWD: ${UPDATE_HELPER_PATH} checkout-tag *
${SERVICE_USER} ALL=(root) NOPASSWD: ${UPDATE_HELPER_PATH} checkout-commit *
${SERVICE_USER} ALL=(root) NOPASSWD: ${UPDATE_HELPER_PATH} npm-install
${SERVICE_USER} ALL=(root) NOPASSWD: ${UPDATE_HELPER_PATH} post-update
# Release-Pakete (docs/release-pakete.md): nur über den root-eigenen Einstieg
# dvhub-release; er prüft Kanal und Version selbst, startet Installation und
# Rückweg als eigene Unit und lädt nur signierte Pakete.
${SERVICE_USER} ALL=(root) NOPASSWD: ${RELEASE_HELPER_PATH} check *
${SERVICE_USER} ALL=(root) NOPASSWD: ${RELEASE_HELPER_PATH} install *
${SERVICE_USER} ALL=(root) NOPASSWD: ${RELEASE_HELPER_PATH} rollback
${SERVICE_USER} ALL=(root) NOPASSWD: ${RELEASE_HELPER_PATH} status
# Paketpflege aus der Oberfläche (Gegenprüfung 25.10.2026, P2): nur feste
# Aktionen über dvhub-apt bzw. dvhub-setcap. Früher apt-get update/upgrade *,
# apt list *, fuser *, setcap * — mit -o APT::Update::Pre-Invoke::=… oder einer
# Capability auf einer beliebigen Datei wurde der Dienstbenutzer root.
${SERVICE_USER} ALL=(root) NOPASSWD: ${APT_HELPER_PATH} refresh
${SERVICE_USER} ALL=(root) NOPASSWD: ${APT_HELPER_PATH} list-upgradable
${SERVICE_USER} ALL=(root) NOPASSWD: ${APT_HELPER_PATH} upgrade-all
${SERVICE_USER} ALL=(root) NOPASSWD: ${APT_HELPER_PATH} upgrade-security
${SERVICE_USER} ALL=(root) NOPASSWD: ${APT_HELPER_PATH} lock-held
${SERVICE_USER} ALL=(root) NOPASSWD: ${SETCAP_HELPER_PATH} node
${SERVICE_USER} ALL=(root) NOPASSWD: /usr/sbin/reboot
# T-PKGUPDATE (Christin 2026-07-02): the GUI TimescaleDB extension upgrade
# ("Jetzt aktualisieren") bounces PostgreSQL twice around ALTER EXTENSION … UPDATE
# — a fresh backend must load the new .so. Scoped to a restart of the postgresql
# meta-unit only; the dvhub app restart afterwards reuses the ${SERVICE_NAME} rule above.
${SERVICE_USER} ALL=(root) NOPASSWD: ${SYSTEMCTL_PATH} restart postgresql.service
# T-DBRESTORE (Christin 2026-07-02): the GUI DB backup/restore runs as the
# postgres SUPERUSER — the non-super app role (dvhub) cannot dump/restore objects
# owned by another role (e.g. the postgres-owned victron_internals hypertable).
# Scoped to the three pg client binaries; run as postgres (a DB superuser but an
# unprivileged OS user), never as root.
${SERVICE_USER} ALL=(postgres) NOPASSWD: /usr/bin/pg_dump
${SERVICE_USER} ALL=(postgres) NOPASSWD: /usr/bin/pg_restore
${SERVICE_USER} ALL=(postgres) NOPASSWD: /usr/bin/psql
# END DVHUB SUDOERS
SUDOERS
chmod 440 "${SUDOERS_NEW}"
if command -v visudo >/dev/null 2>&1 && ! VISUDO_OUT="$(visudo -cf "${SUDOERS_NEW}" 2>&1)"; then
  echo "  Sudoers: Prüfung fehlgeschlagen — bisherige Regeln bleiben aktiv:" >&2
  echo "${VISUDO_OUT}" | sed 's/^/    /' >&2
  rm -f "${SUDOERS_NEW}"
else
  mv -f "${SUDOERS_NEW}" "${SUDOERS_FILE}"
  echo "  Sudoers: OK"
fi

# ── 6. npm install (Lockfile-Guard + non-fatal) ──
# T-0077: this runs as ExecStartPre on EVERY service start. The old unconditional
# `npm install` hit the npm registry on every boot under `set -e`, so a boot with
# no network (Proxmox stop-mode backup reboot) failed the whole hook -> the service
# refused to start (fleet-brick risk). Now: only when the dependency lockfile changed
# since the last SUCCESSFUL install, and never fatal (the marker is only advanced on
# success, so a failed/offline run simply retries next time).
if [[ -f "$APP_DIR/package.json" ]]; then
  cd "$APP_DIR"
  LOCK_FILE="package-lock.json"
  [[ -f "$APP_DIR/$LOCK_FILE" ]] || LOCK_FILE="package.json"
  NPM_MARKER="$INSTALL_DIR/.npm-install-hash"
  CURRENT_HASH="$(sha256sum "$APP_DIR/$LOCK_FILE" 2>/dev/null | awk '{print $1}')"
  STORED_HASH="$(cat "$NPM_MARKER" 2>/dev/null || echo "")"
  if [[ -n "${PU_RELEASE_DIR:-}" ]]; then
    # Paket-Box: node_modules kommt fertig und geprüft im Release (read-only).
    echo "  npm install: entfällt (Release-Paket bringt node_modules mit)"
  elif [[ -d "$APP_DIR/node_modules" && -n "$CURRENT_HASH" && "$CURRENT_HASH" == "$STORED_HASH" ]]; then
    echo "  npm install: uebersprungen (${LOCK_FILE} unveraendert)"
  else
    echo "  npm install (${LOCK_FILE} geaendert oder node_modules fehlt)..."
    # Als root (Review 25.10.2026): $APP_DIR und node_modules gehören root; der
    # Dienstbenutzer schreibt dort nichts mehr. Auch das Update aus der
    # Oberfläche ruft npm als root auf (dvhub-update npm-install). Eigener Cache
    # unter /root (dvhub/.npmrc: ${HOME}/.cache/dvhub-npm).
    # Marker vor dem Lauf ungueltig machen (Review 25.10.2026): bricht npm ab
    # (Timeout, Stromausfall, Abbruch aus der Oberflaeche), bleibt node_modules
    # halb zurueck — ein stehender Marker haette die Reparatur unterdrueckt.
    rm -f "$NPM_MARKER"
    # Entkoppelt (Gegenprüfung 25.10.2026): npm install braucht auf einem
    # langsamen Board leicht länger als TimeoutStartSec. Eine eigene transiente
    # Unit führt es aus (Marker erst nach Erfolg; dieselbe Sperre wie
    # dvhub-update npm-install aus der Oberfläche). Der Start wartet eine
    # Weile; ist npm bis dahin fertig, startet DVhub gleich mit vollständigen
    # Modulen. Sonst läuft die Unit weiter und startet DVhub nach Erfolg selbst
    # neu (Merker NPM_RESTART_FLAG); scheitert sie, versucht es der nächste Start.
    NPM_UNIT=dvhub-npm-install
    # Merker und Sperre teilt die Unit mit dvhub-update (Update aus der
    # Oberfläche): das nimmt den Merker weg und wartet auf die Sperre.
    NPM_RESTART_FLAG="${NPM_RESTART_FLAG:-/run/dvhub-npm-restart}"
    NPM_LOCK="${NPM_LOCK:-/run/lock/dvhub-update.lock}"
    NPM_SCRIPT='cd "$1" || exit 1
if command -v flock >/dev/null 2>&1; then exec 9>"$5" && flock -w 600 9 || exit 1; fi
rm -f "$3"
HOME=/root npm install --omit=dev --ignore-scripts --no-audit --no-fund || exit 1
[ -n "$2" ] && printf "%s\n" "$2" > "$3"
echo "npm install: OK"
if [ -e "$4" ]; then rm -f "$4"; systemctl restart --no-block "$6"; fi'
    rm -f "$NPM_RESTART_FLAG"
    NPM_DETACHED=0
    if systemctl is-active --quiet "$NPM_UNIT.service" 2>/dev/null; then
      NPM_DETACHED=1
    elif command -v systemd-run >/dev/null 2>&1 \
        && systemd-run --collect --quiet --unit "$NPM_UNIT" \
             --description "DVhub npm install (Abhaengigkeiten nach Update)" \
             --property=StandardOutput="append:$DATA_DIR/npm-install.log" \
             --property=StandardError="append:$DATA_DIR/npm-install.log" \
             bash -c "$NPM_SCRIPT" "$NPM_UNIT" "$APP_DIR" "$CURRENT_HASH" "$NPM_MARKER" "$NPM_RESTART_FLAG" "$NPM_LOCK" "${SERVICE_NAME}.service" 2>/dev/null; then
      NPM_DETACHED=1
    fi
    if [[ "$NPM_DETACHED" -eq 1 ]]; then
      NPM_WAIT_MAX=$(( $(pu_left) - 25 ))
      (( NPM_WAIT_MAX > 75 )) && NPM_WAIT_MAX=75
      NPM_WAITED=0
      while (( NPM_WAITED < NPM_WAIT_MAX )) && systemctl is-active --quiet "$NPM_UNIT.service" 2>/dev/null; do
        sleep 2
        NPM_WAITED=$(( NPM_WAITED + 2 ))
      done
      if systemctl is-active --quiet "$NPM_UNIT.service" 2>/dev/null; then
        touch "$NPM_RESTART_FLAG"
        echo "  npm install: laeuft im Hintergrund weiter (Log: $DATA_DIR/npm-install.log) — DVhub startet danach neu"
      elif [[ -n "$CURRENT_HASH" && "$(cat "$NPM_MARKER" 2>/dev/null)" == "$CURRENT_HASH" ]]; then
        echo "  npm install: OK"
      else
        echo "  WARN: npm install fehlgeschlagen (non-fatal, Netz?). Marker NICHT aktualisiert -> Retry beim naechsten Lauf (Log: $DATA_DIR/npm-install.log)." >&2
      fi
    # Ohne systemd-run (oder es startet keine Unit): im Vordergrund, mit Zeitgrenze.
    # `if` suppresses `set -e`; no pipe so the rc is npm's own (not tail's).
    elif pu_bounded 75 env HOME=/root npm install --omit=dev --ignore-scripts --no-audit --no-fund; then
      [[ -n "$CURRENT_HASH" ]] && printf '%s\n' "$CURRENT_HASH" >"$NPM_MARKER"
      echo "  npm install: OK"
    else
      echo "  WARN: npm install fehlgeschlagen oder Zeit aufgebraucht (non-fatal). Marker NICHT aktualisiert -> Retry beim naechsten Lauf." >&2
    fi
  fi
fi

# ── 7. Berechtigungen ──
# Nur Konfiguration gehört dem Dienstbenutzer; der Programmordner bleibt root
# (Schritt 0). Früher: chown -R auf $INSTALL_DIR — siehe Review 25.10.2026.
chown -R "$SERVICE_USER:$SERVICE_USER" "$CONFIG_DIR" 2>/dev/null || true
# config.json nur für den Dienstbenutzer (Strix T-0003): ältere Installationen
# legten sie mit 0644 an; die Gruppe dvhub (Support-Login) las so die Geheimnisse.
dvhub_cfg_secure_file "$CONFIG_PATH" "$SERVICE_USER" || echo "  WARN: Rechte von $CONFIG_PATH nicht gesetzt" >&2
# Ihre Sicherungen enthalten dieselben Geheimnisse (Gegenprüfung d5655361).
for CFG_BAK in "$(dirname "$CONFIG_PATH")"/config.backup-*.json "$CONFIG_PATH".tmp; do
  [[ -e "$CFG_BAK" || -L "$CFG_BAK" ]] || continue
  dvhub_cfg_secure_file "$CFG_BAK" "$SERVICE_USER" || true
done
echo "  Berechtigungen: OK"

# ── 8. systemd Service aktuell? ──
SERVICE_FILE="/etc/systemd/system/${SERVICE_NAME}.service"
CURRENT_EXECSTART=$(grep "^ExecStart=" "$SERVICE_FILE" 2>/dev/null | head -1 || echo "")
EXPECTED_EXECSTART="ExecStart=/usr/bin/node ${APP_DIR}/server.js"
SERVICE_CHANGED=0
if [[ "$CURRENT_EXECSTART" != "$EXPECTED_EXECSTART" ]]; then
  echo "  Service-Datei wird aktualisiert..."
  sed -i "s|^ExecStart=.*|${EXPECTED_EXECSTART}|" "$SERVICE_FILE"
  SERVICE_CHANGED=1
fi

# Phase 16 D-09: ensure the ExecStartPre hook is present in the LIVE unit file.
# Existing prod boxes were installed before this hook existed, and a tar|ssh deploy
# never re-runs install.sh — so post-update.sh must add the hook to the unit itself.
# T-0077: the hook MUST be non-fatal ('-+'). A box installed before T-0077 carries
# the old fatal form ('+', no '-'); migrate it in place so a failed/offline
# post-update can never block the service start. Idempotent: insert if absent,
# rewrite only if the present line differs from the expected non-fatal form.
EXPECTED_EXECSTARTPRE="ExecStartPre=-+/usr/bin/bash ${PU_CODE_DIR:-$INSTALL_DIR}/post-update.sh"
if [[ -f "$SERVICE_FILE" ]]; then
  CURRENT_EXECSTARTPRE="$(grep -E '^ExecStartPre=.*post-update\.sh' "$SERVICE_FILE" | head -1 || echo "")"
  if [[ -z "$CURRENT_EXECSTARTPRE" ]]; then
    echo "  ExecStartPre-Hook (D-09) wird eingefuegt..."
    # Insert the ExecStartPre line immediately before the ExecStart= line.
    sed -i "\|^ExecStart=|i ${EXPECTED_EXECSTARTPRE}" "$SERVICE_FILE"
    SERVICE_CHANGED=1
  elif [[ "$CURRENT_EXECSTARTPRE" != "$EXPECTED_EXECSTARTPRE" ]]; then
    echo "  ExecStartPre-Hook (T-0077) auf non-fatal (-+) migriert..."
    sed -i "s|^ExecStartPre=.*post-update\.sh.*|${EXPECTED_EXECSTARTPRE}|" "$SERVICE_FILE"
    SERVICE_CHANGED=1
  fi
fi

# T-0077 (P0-3, Hub-refute Auflage): ensure an explicit start timeout bounds a
# WEDGED ExecStartPre (post-update.sh). The '-' prefix ignores a non-zero EXIT but
# NOT a hang; without TimeoutStartSec a wedged start (npm/apt blocking on a
# dead-but-accepting network) hits systemd's 90s default and Restart=always loops.
# Insert once if absent (idempotent); existing boxes never re-run install.sh.
if [[ -f "$SERVICE_FILE" ]] && ! grep -qE '^TimeoutStartSec=' "$SERVICE_FILE"; then
  echo "  TimeoutStartSec=120 (T-0077) wird eingefuegt..."
  sed -i "\|^ExecStart=|a TimeoutStartSec=120" "$SERVICE_FILE"
  SERVICE_CHANGED=1
fi

# A2 (Improvements 2026-07-02): bounded STOP timeout as belt-and-braces to the
# in-app 5s shutdown watchdog. Before the watchdog, 3 of 6 observed stops hung
# the full systemd 90s default and ended in SIGKILL; a clean stop needs ~1-6s.
# TimeoutStopSec=15 keeps a wedged SYNC teardown step (or a wedged node) from
# stretching every restart/update to 90s. Same idempotent insert-once pattern
# as TimeoutStartSec above (existing boxes never re-run install.sh).
if [[ -f "$SERVICE_FILE" ]] && ! grep -qE '^TimeoutStopSec=' "$SERVICE_FILE"; then
  echo "  TimeoutStopSec=15 (A2) wird eingefuegt..."
  sed -i "\|^ExecStart=|a TimeoutStopSec=15" "$SERVICE_FILE"
  SERVICE_CHANGED=1
fi

if [[ "$SERVICE_CHANGED" -eq 1 ]]; then
  systemctl daemon-reload
fi
echo "  systemd Service: OK"

# ── 9. Support-Provisioning (T-0113 Tier 3, idempotent) ──
# Ensure the reverse-SSH support-tunnel prerequisites (appliance-id, relay
# keypair, hostkey pin, relay sidecar) and reconcile the dvhub-support login user
# to the config flag support.localUser.enabled. Shared with install.sh via the
# same support-provision.sh so the two never drift. Runs as root (this hook is
# ExecStartPre with '+'). NON-FATAL — a provisioning hiccup must never block boot.
if [[ -f "$INSTALL_DIR/support-provision.sh" ]]; then
  echo "  Support-Provisioning (T-0113)..."
  if pu_bounded 30 env SERVICE_USER="$SERVICE_USER" SERVICE_NAME="$SERVICE_NAME" DATA_DIR="$DATA_DIR" CONFIG_PATH="$CONFIG_PATH" \
         bash "$INSTALL_DIR/support-provision.sh"; then
    echo "  Support-Provisioning: OK"
  else
    echo "  WARN: Support-Provisioning fehlgeschlagen (non-fatal). Fern-Support ggf. bis zum nächsten Lauf eingeschränkt." >&2
  fi
fi

# Box-Uhr: NTP (systemd-timesyncd) aktivieren/prüfen — DVhub hängt an der Uhr (EOS-Slots,
# Zeitpläne). Geteilt mit install.sh. NON-FATAL, überspringt Container von selbst.
if [[ -f "$INSTALL_DIR/clock-provision.sh" ]]; then
  echo "  Box-Uhr (NTP)..."
  if pu_bounded 20 env DATA_DIR="$DATA_DIR" bash "$INSTALL_DIR/clock-provision.sh"; then
    echo "  Box-Uhr: OK"
  else
    echo "  WARN: NTP-Provisioning fehlgeschlagen (non-fatal). Zeitabgleich am Betriebssystem prüfen." >&2
  fi
fi

# SG-1 a (06.12.2026): frühere Sungrow-Absicherung außerhalb des Schreibtors entfernen (ExecStopPost-Drop-in auf
# allen Boxen, Box-Watchdog-Timer auf Sungrow-Boxen). Freigabe, Not-Halt und Neustart stellen zurück wie bei allen
# Herstellern. Gelingt das Entfernen nicht, sind beide Skripte wirkungslose Platzhalter. Geteilt mit install.sh.
# NON-FATAL.
if [[ -f "$INSTALL_DIR/sungrow-provision.sh" ]]; then
  echo "  Sungrow-Absicherung außerhalb des Tors entfernen..."
  if pu_bounded 20 env INSTALL_DIR="$INSTALL_DIR" APP_DIR="$APP_DIR" SERVICE_NAME="$SERVICE_NAME" \
       DATA_DIR="$DATA_DIR" DV_APP_CONFIG="$CONFIG_PATH" bash "$INSTALL_DIR/sungrow-provision.sh"; then
    echo "  Sungrow-Absicherung: OK"
  else
    echo "  WARN: Entfernen der Sungrow-Absicherung fehlgeschlagen (non-fatal, Skripte sind wirkungslos)." >&2
  fi
fi

# ── 9b. EEBUS (dvhub-eebus) bauen/aktualisieren (entkoppelt, idempotent) ──
# Nur wenn EEBUS aktiviert ist oder dvhub-eebus schon installiert war: dann
# baut eebus-provision.sh den Hilfsprozess im Hintergrund (Go-Fassung: Go von
# go.dev + eebus-go) — der Boot wird nie blockiert. NON-FATAL.
if [[ -f "$INSTALL_DIR/eebus-provision.sh" && ! -f "$DATA_DIR/.no-eebus" ]]; then
  EEBUS_ON=0
  if command -v node >/dev/null 2>&1 && [[ -f "$CONFIG_PATH" ]]; then
    node -e 'const c=JSON.parse(require("fs").readFileSync(process.argv[1],"utf8"));process.exit(c?.eebus?.enabled===true?0:1)' "$CONFIG_PATH" 2>/dev/null && EEBUS_ON=1
  fi
  if [[ "$EEBUS_ON" -eq 1 || -x "$INSTALL_DIR/bin/dvhub-eebus" ]]; then
    if systemctl is-active --quiet dvhub-eebus-provision.service 2>/dev/null; then
      echo "  EEBUS: Bau läuft bereits"
    elif command -v systemd-run >/dev/null 2>&1; then
      systemd-run --collect --quiet --unit "dvhub-eebus-provision" \
        --description "DVhub EEBUS provisioning" \
        --setenv=INSTALL_DIR="$INSTALL_DIR" --setenv=DATA_DIR="$DATA_DIR" \
        bash "$INSTALL_DIR/eebus-provision.sh" 2>/dev/null \
        && echo "  EEBUS: Prüfung/Bau im Hintergrund gestartet" \
        || echo "  EEBUS: Hintergrund-Start fehlgeschlagen (non-fatal)"
    fi
  fi
fi

# ── 10. EOS-Provisionierung / Retrofit (idempotent, entkoppelt) ──
# EOS läuft seit v1.0 standardmäßig als DV-Fork. Boxen, die vor dieser Änderung
# ohne EOS installiert wurden, werden hier nachgerüstet (Provisioning-Logik in
# der gemeinsamen eos-provision.sh, geteilt mit install.sh). Das schwere
# clone+pip darf den Service-Start NIE blockieren (ExecStartPre, TimeoutStartSec=
# 120): fehlt EOS oder ist es veraltet, wird die Provisionierung ENTKOPPELT über
# eine eigene transient systemd-Unit gestartet (überlebt dvhub-Restarts). Ein
# bereits aktueller Stand wird nur schnell auf "läuft" geprüft (kein fetch/pip
# pro Boot) — "aktuell" heisst: der Marker $DATA_DIR/.eos-provisioned stimmt mit
# eos-version.env überein. KEIN RAM-Gate mehr (Christin 2026-09-20): EOS kommt
# immer mit. Opt-out weiterhin via $DATA_DIR/.no-eos. NON-FATAL durchgängig.
EOS_DIR="$INSTALL_DIR/eos"
EOS_VENV="$INSTALL_DIR/eos-venv"
EOS_UNIT_PATH="${EOS_UNIT_PATH:-/etc/systemd/system/eos.service}"
if [[ -f "$INSTALL_DIR/eos-provision.sh" && ! -f "$DATA_DIR/.no-eos" ]]; then
  # Gewuenschter EOS-Stand aus eos-version.env gegen den zuletzt installierten
  # (Marker $DATA_DIR/.eos-provisioned) — reiner Dateivergleich, KEIN Netzzugriff,
  # also weiterhin billig genug fuer jeden Boot.
  EOS_WANT=""
  if [[ -f "$INSTALL_DIR/eos-version.env" ]]; then
    _pr="$(grep -E '^EOS_REPO_URL=' "$INSTALL_DIR/eos-version.env" | tail -1 | cut -d= -f2- | tr -d '"'"'"'\r')"
    _pp="$(grep -E '^EOS_PIN=' "$INSTALL_DIR/eos-version.env" | tail -1 | cut -d= -f2- | tr -d '"'"'"'\r')"
    [[ -n "$_pr" && -n "$_pp" ]] && EOS_WANT="${_pr}@${_pp}"
  fi
  EOS_HAVE="$(cat "$DATA_DIR/.eos-provisioned" 2>/dev/null || true)"
  # Bestandsboxen haben noch keinen Marker. Die laufen hier einmalig durch die
  # (entkoppelte) Provisionierung — idempotent, und danach ist die Flotte auf
  # einem nachweisbaren Stand statt auf "irgendwas von damals".
  EOS_CURRENT=0
  [[ -n "$EOS_WANT" && "$EOS_HAVE" == "$EOS_WANT" ]] && EOS_CURRENT=1
  # Rust-Kern (seit 1.0.10, eos-provision.sh): Marker $DATA_DIR/.eos-native
  # "<repo@pin> <ok|unsupported|none|failed> …". Fehlt er zum aktuellen Stand
  # oder ist der Kern gescheitert, wird NUR der Kern nachgezogen
  # (EOS_NATIVE_ONLY=1: kein git/venv/pip) — entkoppelt wie die Provisionierung.
  EOS_NATIVE_HAVE="$(head -n 1 "$DATA_DIR/.eos-native" 2>/dev/null || true)"
  EOS_NATIVE_DONE=0
  case "$EOS_NATIVE_HAVE" in
    "$EOS_WANT ok "*|"$EOS_WANT unsupported "*|"$EOS_WANT none "*) EOS_NATIVE_DONE=1 ;;
  esac
  # local-native (1.0.11): läuft dvhub-optimize als EOS-Dienst statt Python-EOS?
  # GEWÜNSCHT nur bei DREIERLEI — Config mode=local-native, Opt-in-Freigabe UND ein
  # Binär-Pin für die Arch dieser Box (ohne Pin gar nicht erst versuchen → kein
  # Churn auf z. B. armv6l/riscv64; gepinnt sind x86_64, aarch64, armv7l). Der
  # Steuer-Marker .eos-native-engine (eos-provision.sh)
  # sagt, was läuft: "native <want> <binsig>" oder "fallback <want> <binsig>"
  # (nativ gewünscht, hier nicht möglich → Python; als erledigt vermerkt, damit kein
  # teurer Neuversuch je Start). Stimmt Motor+Binär mit dem Soll, bleibt alles; sonst
  # Neu-Provisionierung (EOS_CURRENT=0). .eos-native-engine ist NICHT .eos-provisioned
  # (Python-Stand) — der Rückweg erkennt so den Versionswechsel korrekt.
  EOS_PROXY_MODE="$(node -e 'try{const c=JSON.parse(require("fs").readFileSync(process.argv[1],"utf8"));process.stdout.write(String(c?.optimizer?.eosProxy?.mode||""))}catch{}' "${CONFIG_PATH:-}" 2>/dev/null || true)"
  EOS_NATIVE_OPTIN=0; [[ -e "${EOS_NATIVE_OPTIN_MARKER:-/etc/dvhub-release/eos-native-optin}" ]] && EOS_NATIVE_OPTIN=1
  case "$(uname -m 2>/dev/null)" in
    x86_64|amd64) EOS_BIN_ARCH=X86_64 ;; aarch64|arm64) EOS_BIN_ARCH=AARCH64 ;;
    armv7l|armv7|armhf) EOS_BIN_ARCH=ARMV7L ;; *) EOS_BIN_ARCH="" ;;
  esac
  EOS_BIN_SIG=""
  if [[ -n "$EOS_BIN_ARCH" && -f "$INSTALL_DIR/eos-version.env" ]]; then
    _bf="$({ grep -E "^EOS_NATIVE_BIN_${EOS_BIN_ARCH}=" "$INSTALL_DIR/eos-version.env" || true; } | tail -1 | cut -d= -f2- | tr -d '"'"'"'\r')"
    _bs="$({ grep -E "^EOS_NATIVE_BIN_${EOS_BIN_ARCH}_SHA256=" "$INSTALL_DIR/eos-version.env" || true; } | tail -1 | cut -d= -f2- | tr -d '"'"'"'\r')"
    [[ -n "$_bf" && -n "$_bs" ]] && EOS_BIN_SIG="${_bf}:${_bs:0:12}"
  fi
  EOS_DESIRED_NATIVE=0; [[ "$EOS_PROXY_MODE" == "local-native" && "$EOS_NATIVE_OPTIN" -eq 1 && -n "$EOS_BIN_SIG" ]] && EOS_DESIRED_NATIVE=1
  EOS_ENGINE_HAVE="$(cat "$DATA_DIR/.eos-native-engine" 2>/dev/null || true)"
  EOS_CURRENT_NATIVE=0; [[ "$EOS_ENGINE_HAVE" == "native $EOS_WANT $EOS_BIN_SIG" ]] && EOS_CURRENT_NATIVE=1
  EOS_ENGINE_SETTLED=0
  if [[ "$EOS_DESIRED_NATIVE" -eq 1 ]]; then
    case "$EOS_ENGINE_HAVE" in "native $EOS_WANT $EOS_BIN_SIG"|"fallback $EOS_WANT $EOS_BIN_SIG") EOS_ENGINE_SETTLED=1 ;; esac
  elif [[ -z "$EOS_ENGINE_HAVE" ]]; then
    EOS_ENGINE_SETTLED=1
  fi
  if [[ "$EOS_ENGINE_SETTLED" -eq 0 ]]; then EOS_CURRENT=0; fi
  EOS_NATIVE_ONLY=0
  # Ausfuehrbares venv gehoert dazu (Review 25.10.2026): ein Update, das
  # eos-venv/ weggeraeumt hatte, meldete sonst "EOS: OK" mit totem Dienst.
  if [[ -d "$EOS_DIR/.git" && -f "$EOS_UNIT_PATH" && -x "$EOS_VENV/bin/python" && "$EOS_CURRENT" -eq 1 && "$EOS_NATIVE_DONE" -eq 0 ]]; then
    EOS_NATIVE_ONLY=1
  fi
  if [[ "$EOS_CURRENT_NATIVE" -eq 1 && "$EOS_DESIRED_NATIVE" -eq 1 && -x "$INSTALL_DIR/bin/dvhub-optimize" && -f "$EOS_UNIT_PATH" ]] \
     && grep -q 'dvhub-optimize serve' "$EOS_UNIT_PATH" 2>/dev/null; then
    # Nativer Optimierer aktuell (Motor-Marker, Binär + Unit stimmen) — nur laufen lassen.
    systemctl enable eos.service >/dev/null 2>&1 || true
    systemctl is-active --quiet eos.service || systemctl start eos.service >/dev/null 2>&1 || true
    echo "  EOS: OK (nativer Optimierer aktuell: ${EOS_HAVE})"
  elif [[ -d "$EOS_DIR/.git" && -f "$EOS_UNIT_PATH" && -x "$EOS_VENV/bin/python" && "$EOS_CURRENT" -eq 1 && "$EOS_NATIVE_DONE" -eq 1 ]] \
       && ! grep -q 'dvhub-optimize serve' "$EOS_UNIT_PATH" 2>/dev/null; then
    # Aktuell (Python-EOS + Rust-Wheel) — nur sicherstellen, dass der Dienst läuft
    # (schnell). Eine native Unit zählt hier NIE als „Python aktuell" (Codex-P2):
    # sonst bliebe nach einem abgebrochenen Rückweg der native Dienst unter „OK".
    if ! grep -q '^Environment=EOS_CONFIG_DIR=' "$EOS_UNIT_PATH" 2>/dev/null; then
      # A1 (1.0.11): Bestandsbox mit gesundem EOS (Pin unverändert, Rust-Kern ok),
      # aber die Unit stammt noch von VOR dem EOS_CONFIG_DIR-Fix (1.0.10-Falle:
      # PermissionError jede Minute). Der Schnellweg rief eos-provision.sh bisher
      # NIE auf, die Falle lief weiter. Jetzt leichtgewichtig nachziehen:
      # EOS_CONFIG_FIX_ONLY=1 schreibt NUR Konfig-Ordner, Alt-Konfig-Migration und
      # Unit (mit EOS_CONFIG_DIR) — KEIN git/clone/pip/Wheel/Rauchtest. Entkoppelt
      # wie jede Provisionierung (systemd-run), damit der Boot nie blockiert wird.
      echo "  EOS: aktuell, aber Unit ohne EOS_CONFIG_DIR (1.0.10-Falle) — ziehe Konfig-Fix entkoppelt nach (ohne git/pip)..."
      if command -v systemd-run >/dev/null 2>&1; then
        systemd-run --collect --quiet --unit "dvhub-eos-provision" \
          --description "DVhub EOS config-dir retrofit" \
          --setenv=SERVICE_USER="$SERVICE_USER" \
          --setenv=INSTALL_DIR="$INSTALL_DIR" \
          --setenv=DATA_DIR="$DATA_DIR" \
          --setenv=EOS_CONFIG_FIX_ONLY=1 \
          bash "$INSTALL_DIR/eos-provision.sh" 2>/dev/null \
          || echo "  WARN: EOS-Konfig-Fix konnte nicht gestartet werden (non-fatal)." >&2
      else
        SERVICE_USER="$SERVICE_USER" INSTALL_DIR="$INSTALL_DIR" DATA_DIR="$DATA_DIR" EOS_CONFIG_FIX_ONLY=1 \
          setsid bash "$INSTALL_DIR/eos-provision.sh" </dev/null >>"$DATA_DIR/eos-provision.log" 2>&1 &
      fi
    else
      systemctl enable eos.service >/dev/null 2>&1 || true
      systemctl is-active --quiet eos.service || systemctl start eos.service >/dev/null 2>&1 || true
      echo "  EOS: OK (aktuell: ${EOS_HAVE})"
    fi
  elif systemctl is-active --quiet dvhub-eos-provision.service 2>/dev/null; then
    echo "  EOS: Hintergrund-Provisionierung läuft bereits"
  else
    # Fehlt ODER veraltet -> entkoppelt nachziehen, damit clone+pip den Boot nie
    # blockiert. Genau hier landet auch das EOS-Upgrade: eine neue Version in
    # eos-version.env macht den Marker ungleich, und der naechste Service-Start
    # stoesst die Neu-Provisionierung an.
    if [[ "$EOS_NATIVE_ONLY" -eq 1 ]]; then
      echo "  EOS: Stand aktuell, Rust-Kern fehlt oder scheiterte (${EOS_NATIVE_HAVE:-kein Marker}) — ziehe den Kern entkoppelt nach..."
    elif [[ -d "$EOS_DIR/.git" && -n "$EOS_HAVE" ]]; then
      echo "  EOS: neue Version angefordert (${EOS_HAVE:-unbekannt} -> ${EOS_WANT}) — starte entkoppelte Aktualisierung..."
    else
      echo "  EOS: nicht installiert oder Stand unbekannt — starte entkoppelte Hintergrund-Provisionierung..."
    fi
    if command -v systemd-run >/dev/null 2>&1; then
      systemd-run --collect --quiet --unit "dvhub-eos-provision" \
        --description "DVhub EOS provisioning (retrofit)" \
        --setenv=SERVICE_USER="$SERVICE_USER" \
        --setenv=INSTALL_DIR="$INSTALL_DIR" \
        --setenv=DATA_DIR="$DATA_DIR" \
        --setenv=EOS_NATIVE_ONLY="$EOS_NATIVE_ONLY" \
        --setenv=EOS_PROXY_MODE="$EOS_PROXY_MODE" \
        bash "$INSTALL_DIR/eos-provision.sh" 2>/dev/null \
        || echo "  WARN: EOS-Hintergrund-Provisionierung konnte nicht gestartet werden (non-fatal)." >&2
    else
      SERVICE_USER="$SERVICE_USER" INSTALL_DIR="$INSTALL_DIR" DATA_DIR="$DATA_DIR" EOS_NATIVE_ONLY="$EOS_NATIVE_ONLY" EOS_PROXY_MODE="$EOS_PROXY_MODE" \
        setsid bash "$INSTALL_DIR/eos-provision.sh" </dev/null >>"$DATA_DIR/eos-provision.log" 2>&1 &
    fi
  fi
fi

# ── 11. Forecast-venv-Provisionierung / Retrofit (idempotent, entkoppelt) ──
# Das Forecast-Python-venv (/opt/dvhub/forecast-venv, pvlib/statsforecast/…
# aus python/requirements.lock) wird vom Installer angelegt. Boxen, die
# VOR der Forecast-venv-Einführung installiert wurden — oder deren Lockfile sich
# geändert hat — werden hier nachgerüstet (Provisioning in der gemeinsamen
# forecast-provision.sh, geteilt mit install.sh). Der pip-Lauf ist schwer
# (numpy/scipy/pvlib/statsforecast) und darf den Service-Start NIE blockieren
# (ExecStartPre, TimeoutStartSec=120): fehlt/veraltet das venv, wird die
# Provisionierung ENTKOPPELT über eine eigene transiente systemd-Unit gestartet
# (überlebt dvhub-Restarts). Aktuelles venv = schneller Marker-Check (kein pip pro
# Boot). NON-FATAL durchgängig. Laufzeit-Consumer: services/python-bridge.
FORECAST_VENV="$INSTALL_DIR/forecast-venv"
FC_LOCK="$APP_DIR/python/requirements.lock"
[[ -f "$FC_LOCK" ]] || FC_LOCK="$APP_DIR/python/requirements.txt"
FC_MARKER="$DATA_DIR/.forecast-venv.lockhash"
if [[ -f "$INSTALL_DIR/forecast-provision.sh" && -f "$FC_LOCK" ]]; then
  FC_CUR="$(sha256sum "$FC_LOCK" 2>/dev/null | awk '{print $1}')"
  FC_PREV="$(cat "$FC_MARKER" 2>/dev/null || echo '')"
  if [[ -x "$FORECAST_VENV/bin/python3" && -n "$FC_CUR" && "$FC_CUR" == "$FC_PREV" ]]; then
    echo "  Forecast-venv: OK (requirements unveraendert)"
  elif systemctl is-active --quiet dvhub-forecast-provision.service 2>/dev/null; then
    echo "  Forecast-venv: Hintergrund-Provisionierung laeuft bereits"
  else
    echo "  Forecast-venv: fehlt/veraltet — starte entkoppelte Hintergrund-Provisionierung..."
    if command -v systemd-run >/dev/null 2>&1; then
      systemd-run --collect --quiet --unit "dvhub-forecast-provision" \
        --description "DVhub forecast venv provisioning (retrofit)" \
        --setenv=SERVICE_USER="$SERVICE_USER" \
        --setenv=INSTALL_DIR="$INSTALL_DIR" \
        --setenv=APP_DIR="$APP_DIR" \
        --setenv=DATA_DIR="$DATA_DIR" \
        bash "$INSTALL_DIR/forecast-provision.sh" 2>/dev/null \
        || echo "  WARN: Forecast-venv-Hintergrund-Provisionierung konnte nicht gestartet werden (non-fatal)." >&2
    else
      SERVICE_USER="$SERVICE_USER" INSTALL_DIR="$INSTALL_DIR" APP_DIR="$APP_DIR" DATA_DIR="$DATA_DIR" \
        setsid bash "$INSTALL_DIR/forecast-provision.sh" </dev/null >>"$DATA_DIR/forecast-provision.log" 2>&1 &
    fi
  fi
fi

# ── 12. TimescaleDB-Provisionierung / Retrofit (idempotent, entkoppelt) ──
# Boxen, die VOR der TimescaleDB-Installer-Provisionierung (Christin 2026-07-02)
# aufgesetzt wurden, laufen auf reinem Postgres — inkonsistent zu prod und ein
# prod-Backup lässt sich nicht restaurieren. Hier nachgerüstet über die geteilte
# timescale-provision.sh (single source of truth mit install.sh). Der Lauf macht
# u.a. `apt install` + einen Postgres-RESTART; das darf den dvhub-Service-Start
# NIE stören → ENTKOPPELT über eine transiente systemd-Unit (überlebt
# dvhub-Restarts, unterbricht den Boot nicht). Schneller Skip nur wenn die
# COMMUNITY-Edition schon aktiv ist (prod = No-op); eine Apache-Box oder eine Box
# ganz ohne Extension triggert die (Re-)Provisionierung, die dann auf Community
# hochzieht (ALTER EXTENSION UPDATE). NON-FATAL durchgängig.
# PostgreSQL schreibarm (2026-10-01, SD-Karte): idempotent, nur Reload.
if [[ -f "$INSTALL_DIR/pg-write-tuning.sh" ]] && command -v psql >/dev/null 2>&1; then
  DATA_DIR="$DATA_DIR" pu_bounded 30 bash "$INSTALL_DIR/pg-write-tuning.sh" || true
fi
# journald nach Speicherprofil begrenzen (S8 a: nur klein/winzig), idempotent.
if [[ -f "$INSTALL_DIR/storage-limits.sh" ]]; then
  DATA_DIR="$DATA_DIR" pu_bounded 15 bash "$INSTALL_DIR/storage-limits.sh" || true
fi
if [[ -f "$INSTALL_DIR/timescale-provision.sh" ]] && command -v psql >/dev/null 2>&1; then
  TS_ACTIVE=0
  # `su postgres` (NON-login): a login shell would prepend the postgres user's MOTD
  # banner (community-scripts Proxmox LXCs — prod's platform) to the psql output,
  # so the == "timescale" check would wrongly fail and re-launch provisioning on
  # every restart.
  # Seit 21.10.2026 entscheidet timescale-provision.sh --check: fertig erst, wenn
  # die Bibliothek laedt, keine Parktabelle wartet und keine Hypertable Zeilen in
  # ihrer Elterntabelle hat (Begruendung dort). Scheitert die Abfrage, weil die
  # Bibliothek zur Katalog-Version fehlt, startet die Nachruestung und repariert.
  # Zeitgrenze: haengt PostgreSQL (z. B. noch im Recovery), entscheidet der
  # naechste Start; die Nachruestung startet dann nicht unnoetig.
  TS_RC=0
  TS_CHECK="$(pu_bounded 20 env DB_NAME=dvhub bash "$INSTALL_DIR/timescale-provision.sh" --check 2>/dev/null)" || TS_RC=$?
  [[ "$TS_CHECK" == "timescale" ]] && TS_ACTIVE=1
  if [[ "$TS_ACTIVE" -eq 1 ]]; then
    echo "  TimescaleDB: OK (Community-Edition aktiv)"
  elif [[ "$TS_RC" -eq 124 || "$TS_RC" -eq 137 ]]; then
    echo "  TimescaleDB: Pruefung ueber der Zeitgrenze — entscheidet der naechste Start" >&2
  elif systemctl is-active --quiet dvhub-timescale-provision.service 2>/dev/null; then
    echo "  TimescaleDB: Hintergrund-Provisionierung laeuft bereits"
  else
    echo "  TimescaleDB: nicht aktiv — starte entkoppelte Hintergrund-Provisionierung..."
    if command -v systemd-run >/dev/null 2>&1; then
      # Ausgabe in dieselbe Datei wie beim setsid-Weg unten (das Journal ist fuer
      # den Support-Zugang nicht lesbar).
      systemd-run --collect --quiet --unit "dvhub-timescale-provision" \
        --description "DVhub TimescaleDB provisioning (retrofit)" \
        --property=StandardOutput="append:$DATA_DIR/timescale-provision.log" \
        --property=StandardError="append:$DATA_DIR/timescale-provision.log" \
        --setenv=SERVICE_USER="$SERVICE_USER" \
        --setenv=INSTALL_DIR="$INSTALL_DIR" \
        --setenv=DATA_DIR="$DATA_DIR" \
        --setenv=CONFIG_PATH="$CONFIG_PATH" \
        --setenv=DB_NAME=dvhub \
        bash "$INSTALL_DIR/timescale-provision.sh" 2>/dev/null \
        || echo "  WARN: TimescaleDB-Hintergrund-Provisionierung konnte nicht gestartet werden (non-fatal)." >&2
    else
      SERVICE_USER="$SERVICE_USER" INSTALL_DIR="$INSTALL_DIR" DATA_DIR="$DATA_DIR" CONFIG_PATH="$CONFIG_PATH" DB_NAME=dvhub \
        setsid bash "$INSTALL_DIR/timescale-provision.sh" </dev/null >>"$DATA_DIR/timescale-provision.log" 2>&1 &
    fi
  fi
fi

# TimescaleDB package-maintenance timer (Christin 2026-07-02, "Pakete auto"):
# ensure the nightly apt-only maintenance unit exists on boxes provisioned before
# this feature. Create-if-missing (idempotent) — the units just call
# ${INSTALL_DIR}/pkg-maintain.sh, so no rewrite is needed once present. The unit
# body is kept in sync with install.sh. NON-FATAL.
if [[ -f "$INSTALL_DIR/pkg-maintain.sh" ]] && [[ ! -f /etc/systemd/system/dvhub-pkg-maintain.timer ]]; then
  echo "  pkg-maintain: richte naechtlichen Paket-Wartungs-Timer ein..."
  cat >/etc/systemd/system/dvhub-pkg-maintain.service <<PKGSVC
[Unit]
Description=DVhub TimescaleDB package maintenance (apt only, no restart)
After=postgresql.service network-online.target
Wants=network-online.target

[Service]
Type=oneshot
Environment=INSTALL_DIR=${INSTALL_DIR}
Environment=SERVICE_USER=${SERVICE_USER}
Environment=DATA_DIR=${DATA_DIR}
Environment=DB_NAME=dvhub
ExecStart=/usr/bin/bash ${INSTALL_DIR}/pkg-maintain.sh
PKGSVC
  cat >/etc/systemd/system/dvhub-pkg-maintain.timer <<PKGTIMER
[Unit]
Description=DVhub TimescaleDB package maintenance (nightly)

[Timer]
OnCalendar=*-*-* 03:17:00
RandomizedDelaySec=1200
Persistent=true

[Install]
WantedBy=timers.target
PKGTIMER
  systemctl daemon-reload 2>/dev/null || true
  systemctl enable --now dvhub-pkg-maintain.timer >/dev/null 2>&1 || true
fi

# ── 13. Stack-Update bei Versionswechsel (entkoppelt, 2026-10-15) ──
# Christin: ein Update auf eine neue DVhub-Version soll alles auf den neuesten
# Stand bringen. npm (Schritt 6), Python (11) und EOS (10) laufen schon
# versionsgesteuert; stack-update.sh hebt zusätzlich TimescaleDB-Pakete, die
# System-Pakete des Stacks (innerhalb ihrer Hauptversion) und die
# TimescaleDB-Erweiterung in der Datenbank an und startet DVhub bei Bedarf neu.
# Nur einmal je Version: der Marker wird VOR dem Start geschrieben — ein
# DVhub-Neustart aus stack-update.sh löst es nicht erneut aus. NON-FATAL.
if [[ -f "$INSTALL_DIR/stack-update.sh" ]]; then
  STACK_VER="$(grep -m1 '"version"' "$APP_DIR/package.json" 2>/dev/null | sed -E 's/.*"version" *: *"([^"]+)".*/\1/')"
  STACK_REV="${PU_RELEASE_REV:-$(git -C "$INSTALL_DIR" rev-parse --short HEAD 2>/dev/null || echo nogit)}"
  STACK_WANT="${STACK_VER:-unbekannt}@${STACK_REV}"
  STACK_MARKER="$DATA_DIR/.stack-updated-version"
  if [[ "$(cat "$STACK_MARKER" 2>/dev/null)" == "$STACK_WANT" ]]; then
    echo "  Stack-Update: OK (${STACK_WANT})"
  elif systemctl is-active --quiet dvhub-stack-update.service 2>/dev/null; then
    echo "  Stack-Update: laeuft bereits"
  else
    echo "$STACK_WANT" > "$STACK_MARKER" 2>/dev/null || true
    echo "  Stack-Update: neue Version ${STACK_WANT} — starte entkoppelt (Pakete, TimescaleDB)"
    if command -v systemd-run >/dev/null 2>&1; then
      systemd-run --collect --quiet --unit "dvhub-stack-update" \
        --description "DVhub Stack-Update (Pakete, TimescaleDB) nach Versions-Update" \
        --setenv=INSTALL_DIR="$INSTALL_DIR" --setenv=DATA_DIR="$DATA_DIR" \
        --setenv=SERVICE_NAME="$SERVICE_NAME" --setenv=DB_NAME=dvhub \
        --setenv=STACK_UPDATE_VERSION="$STACK_WANT" \
        bash "$INSTALL_DIR/stack-update.sh" 2>/dev/null \
        || echo "  WARN: Stack-Update konnte nicht gestartet werden (non-fatal)." >&2
    else
      INSTALL_DIR="$INSTALL_DIR" DATA_DIR="$DATA_DIR" SERVICE_NAME="$SERVICE_NAME" DB_NAME=dvhub STACK_UPDATE_VERSION="$STACK_WANT" \
        setsid bash "$INSTALL_DIR/stack-update.sh" </dev/null >>"$DATA_DIR/stack-update.log" 2>&1 &
    fi
  fi
fi

# BEGIN DVHUB RELEASE BOOT HOOK — Release-Pakete (docs/release-pakete.md)
# Paket-Box: einen durch Stromausfall unterbrochenen Auftrag fortsetzen.
# git-Box: die einmalige Umstellung auf Pakete planen (als Zeitgeber-Unit, nach
# dem Neustart der Oberfläche; nur offizielles Repo, sauberer Checkout,
# Schlüssel vorhanden, höchstens alle 24 h). NON-FATAL.
# Er ist billig (Zustand lesen, Zeitgeber planen) und läuft auch, wenn das
# Startbudget aufgebraucht ist — sonst bliebe ein unterbrochenes Update liegen,
# solange die Starts langsam sind. Mindestens 10 s; die Unit hat 30 s Luft über
# dem Budget (TimeoutStartSec=120).
if [[ -x "${RELEASE_HELPER_PATH:-}" ]]; then
  BH_LIMIT="$(pu_left)"
  (( BH_LIMIT > 20 )) && BH_LIMIT=20
  (( BH_LIMIT < 10 )) && BH_LIMIT=10
  if command -v timeout >/dev/null 2>&1; then
    timeout -k 3 "$BH_LIMIT" "$RELEASE_HELPER_PATH" boot-hook || echo "  WARN: dvhub-release boot-hook fehlgeschlagen (non-fatal)" >&2
  else
    "$RELEASE_HELPER_PATH" boot-hook || echo "  WARN: dvhub-release boot-hook fehlgeschlagen (non-fatal)" >&2
  fi
fi
# END DVHUB RELEASE BOOT HOOK

echo ""
echo "Post-Update abgeschlossen. Neustart mit: systemctl restart ${SERVICE_NAME}"
