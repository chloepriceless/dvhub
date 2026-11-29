#!/usr/bin/env bash
set -euo pipefail

REPO_URL="${REPO_URL:-https://github.com/chloepriceless/dvhub.git}"
REPO_BRANCH="${REPO_BRANCH:-}"
# Optionaler Commit-/Tag-Pin (--ref bzw. env REPO_REF): installiert exakt diesen
# Stand statt der Channel-Auswahl — für Beta-Tester ("bitte Commit xy testen")
# und reproduzierbare Installationen. Muss von origin/$REPO_BRANCH erreichbar
# sein (gleicher Anker wie die stable-Tag-Auswahl, T-UPDATE-ANCHOR).
REPO_REF="${REPO_REF:-}"
UPDATE_CHANNEL="${UPDATE_CHANNEL:-}"
INSTALLER_SOURCE_URL="${INSTALLER_SOURCE_URL:-}"
INSTALL_DIR="${INSTALL_DIR:-/opt/dvhub}"
APP_DIR="${APP_DIR:-$INSTALL_DIR/dvhub}"
SERVICE_USER="${SERVICE_USER:-dvhub}"
SERVICE_NAME="${SERVICE_NAME:-dvhub}"
CONFIG_DIR="${CONFIG_DIR:-/etc/dvhub}"
CONFIG_PATH="${CONFIG_PATH:-$CONFIG_DIR/config.json}"
DATA_DIR="${DATA_DIR:-/var/lib/dvhub}"
LEGACY_APP_DIR="${LEGACY_APP_DIR:-$INSTALL_DIR/dv-control-webapp}"
# T-0113 Tier 3: remote-support readiness. Default ON (opt-out) — creates the
# dvhub-support login user + deposits the support pubkey, so the customer CAN
# request remote help. Grants NOTHING on its own: a supporter only reaches the
# box while the customer holds a tunnel open (UI button). Disable with
# --no-support-user (no user, no key, no remote support possible).
SUPPORT_LOCAL_USER="${SUPPORT_LOCAL_USER:-1}"
# Akkudoktor-EOS wird IMMER mitinstalliert — kein RAM-Gate mehr (Christin
# 2026-09-20; vorher >=1GB, davor >=3GB). Welcher Stand installiert wird, steht
# in eos-version.env (EOS_REPO_URL + EOS_PIN); eos-provision.sh zieht ihn und
# haelt ihn ueber den Marker $DATA_DIR/.eos-provisioned nach, damit ein spaeteres
# Update die Version anheben kann. Es ist der produktive Optimierer, mit dem
# DVhub ausgeliefert wird. Opt out mit --no-eos.
# --with-eos is kept as a backwards-compatible no-op (EOS is already the default).
EOS_INSTALL="${EOS_INSTALL:-1}"

function parse_branch_from_installer_url() {
  local url="${1:-}"
  local branch=""

  if [[ -z "$url" ]]; then
    return 1
  fi

  case "$url" in
    https://raw.githubusercontent.com/*/install.sh)
      branch="$(printf '%s' "$url" | sed -E 's#^https://raw\.githubusercontent\.com/[^/]+/[^/]+/(.+)/install\.sh$#\1#')"
      ;;
    https://github.com/*/blob/*/install.sh)
      branch="$(printf '%s' "$url" | sed -E 's#^https://github\.com/[^/]+/[^/]+/blob/(.+)/install\.sh$#\1#')"
      ;;
  esac

  if [[ -z "$branch" || "$branch" == "$url" ]]; then
    return 1
  fi

  printf '%s\n' "$branch"
}

function detect_branch_from_local_checkout() {
  local script_path="${BASH_SOURCE[0]:-$0}"
  local script_dir=""
  local branch=""

  if [[ "$script_path" != /* || ! -f "$script_path" ]]; then
    return 1
  fi

  script_dir="$(cd -- "$(dirname -- "$script_path")" && pwd)"
  if ! git -C "$script_dir" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    return 1
  fi

  branch="$(git -C "$script_dir" branch --show-current 2>/dev/null || true)"
  if [[ -z "$branch" || "$branch" == "HEAD" ]]; then
    return 1
  fi

  printf '%s\n' "$branch"
}

function resolve_default_repo_branch() {
  local branch=""

  if [[ -n "$INSTALLER_SOURCE_URL" ]]; then
    branch="$(parse_branch_from_installer_url "$INSTALLER_SOURCE_URL" || true)"
    if [[ -n "$branch" ]]; then
      printf '%s\n' "$branch"
      return 0
    fi
  fi

  branch="$(detect_branch_from_local_checkout || true)"
  if [[ -n "$branch" ]]; then
    printf '%s\n' "$branch"
    return 0
  fi

  return 1
}

function move_dir_contents_if_present() {
  local source_dir="${1:-}"
  local target_dir="${2:-}"
  local entries=()

  if [[ -z "$source_dir" || -z "$target_dir" || ! -d "$source_dir" ]]; then
    return 0
  fi

  mkdir -p "$target_dir"
  shopt -s dotglob nullglob
  entries=("$source_dir"/*)
  shopt -u dotglob nullglob

  if [[ ${#entries[@]} -eq 0 ]]; then
    rmdir "$source_dir" 2>/dev/null || true
    return 0
  fi

  for entry in "${entries[@]}"; do
    local name
    name="$(basename "$entry")"
    if [[ -e "$target_dir/$name" ]]; then
      echo "Ueberspringe bestehendes Ziel $target_dir/$name waehrend der Legacy-Migration." >&2
      continue
    fi
    mv "$entry" "$target_dir/$name"
  done

  rmdir "$source_dir" 2>/dev/null || true
}

function move_file_if_present() {
  local source_path="${1:-}"
  local target_path="${2:-}"

  if [[ -z "$source_path" || -z "$target_path" || ! -e "$source_path" ]]; then
    return 0
  fi

  mkdir -p "$(dirname "$target_path")"
  if [[ -e "$target_path" ]]; then
    echo "Ueberspringe bestehendes Ziel $target_path waehrend der Legacy-Migration." >&2
    return 0
  fi

  mv "$source_path" "$target_path"
}

function assert_supported_layout() {
  if [[ -e "$APP_DIR" && ! -d "$APP_DIR" ]]; then
    echo "App-Pfad $APP_DIR existiert, ist aber kein Verzeichnis." >&2
    exit 1
  fi

  if [[ -e "$LEGACY_APP_DIR" && ! -d "$LEGACY_APP_DIR" ]]; then
    echo "Legacy-App-Pfad $LEGACY_APP_DIR existiert, ist aber kein Verzeichnis." >&2
    exit 1
  fi
}

function migrate_legacy_config_files() {
  local legacy_config_json="$LEGACY_APP_DIR/config.json"
  local entry=""
  local base_name=""

  if [[ ! -d "$LEGACY_APP_DIR" ]]; then
    return 0
  fi

  move_file_if_present "$legacy_config_json" "$CONFIG_PATH"

  shopt -s nullglob
  for entry in "$LEGACY_APP_DIR"/config*.json; do
    base_name="$(basename "$entry")"
    if [[ "$base_name" == "config.example.json" || "$entry" == "$legacy_config_json" ]]; then
      continue
    fi
    move_file_if_present "$entry" "$CONFIG_DIR/$base_name"
  done
  shopt -u nullglob
}

function migrate_legacy_data_files() {
  local entry=""
  local base_name=""

  if [[ ! -d "$LEGACY_APP_DIR" ]]; then
    return 0
  fi

  move_dir_contents_if_present "$LEGACY_APP_DIR/data" "$DATA_DIR"

  shopt -s nullglob
  for entry in \
    "$LEGACY_APP_DIR"/*.sqlite \
    "$LEGACY_APP_DIR"/*.sqlite-* \
    "$LEGACY_APP_DIR"/*.db \
    "$LEGACY_APP_DIR"/*.db-* \
    "$LEGACY_APP_DIR"/energy_state.json; do
    base_name="$(basename "$entry")"
    move_file_if_present "$entry" "$DATA_DIR/$base_name"
  done
  shopt -u nullglob
}

function remove_legacy_app_dir() {
  if [[ -d "$LEGACY_APP_DIR" && "$LEGACY_APP_DIR" != "$APP_DIR" ]]; then
    rm -rf "$LEGACY_APP_DIR"
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --repo)
      REPO_URL="$2"
      shift 2
      ;;
    --branch)
      REPO_BRANCH="$2"
      shift 2
      ;;
    --dir)
      INSTALL_DIR="$2"
      APP_DIR="$INSTALL_DIR/dvhub"
      shift 2
      ;;
    --config)
      CONFIG_PATH="$2"
      CONFIG_DIR="$(dirname "$CONFIG_PATH")"
      shift 2
      ;;
    --data-dir)
      DATA_DIR="$2"
      shift 2
      ;;
    --channel)
      UPDATE_CHANNEL="$2"
      shift 2
      ;;
    --ref)
      REPO_REF="$2"
      shift 2
      ;;
    --with-eos)
      # Backwards-compatible no-op: EOS is installed by default now.
      EOS_INSTALL=1
      shift
      ;;
    --no-eos)
      # Opt out of the default DV-EOS install (e.g. low-RAM/headless boxes).
      EOS_INSTALL=0
      shift
      ;;
    --no-support-user)
      # T-0113: opt out of the dvhub-support remote-support login user.
      SUPPORT_LOCAL_USER=0
      shift
      ;;
    *)
      echo "Unbekannter Parameter: $1" >&2
      exit 1
      ;;
  esac
done

if [[ -n "$UPDATE_CHANNEL" && "$UPDATE_CHANNEL" != "stable" && "$UPDATE_CHANNEL" != "dev" ]]; then
  echo "Ungueltiger Channel: $UPDATE_CHANNEL (erlaubt: stable, dev)" >&2
  exit 1
fi
if [[ -z "$UPDATE_CHANNEL" ]]; then
  UPDATE_CHANNEL="stable"
fi

if [[ -z "$REPO_BRANCH" ]]; then
  REPO_BRANCH="$(resolve_default_repo_branch || true)"
fi
if [[ -z "$REPO_BRANCH" ]]; then
  REPO_BRANCH="main"
fi

if [[ "${EUID}" -ne 0 ]]; then
  if command -v sudo >/dev/null 2>&1; then
    exec sudo --preserve-env=INSTALLER_SOURCE_URL,REPO_URL,REPO_BRANCH,REPO_REF,UPDATE_CHANNEL,INSTALL_DIR,APP_DIR,SERVICE_USER,SERVICE_NAME,CONFIG_DIR,CONFIG_PATH,DATA_DIR,SUPPORT_LOCAL_USER bash "$0" "$@"
  fi
  echo "Dieses Skript muss als root ausgeführt werden." >&2
  exit 1
fi

if ! command -v apt-get >/dev/null 2>&1; then
  echo "Dieses install.sh unterstuetzt aktuell Debian/Ubuntu mit apt-get." >&2
  exit 1
fi

assert_supported_layout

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

echo "[1/7] Pakete installieren"
apt-get update
# python3-venv + python3-pip: a fresh Debian/Ubuntu ships the `venv` stdlib stub
# but NOT ensurepip — so `python3 -m venv <dir>` fails until python3-venv is
# present (T-0118: prod only worked because the package happened to be installed).
# Distro-generic name pulls python3.11-venv@Debian12 / python3.12-venv@Ubuntu24.
# autossh + openssh-client: T-0113 reverse-SSH support tunnel (autossh self-heals
# the outbound tunnel; ssh-keygen from openssh-client mints the relay keypair).
apt-get install -y curl ca-certificates git sudo postgresql openvpn strongswan python3-venv python3-pip autossh openssh-client openssh-server libjemalloc2
# wireguard-tools SEPARAT und OHNE Recommends (T-UPDATE-SHARPEN 2026-07-03): sein
# Recommends `wireguard-modules` ist ein virtuelles Paket, das nur von linux-image-*
# bereitgestellt wird — in einem LXC/Container (kein Kernel-Paket installiert) löst
# apt das durch Installation eines KOMPLETTEN Kernel-Images auf (live beobachtet:
# linux-image-rt-amd64, ~0,5 GB nutzlos + initramfs im Debian-13-LXC). Das
# WireGuard-Kernelmodul kommt im Container ohnehin vom HOST-Kernel; auf Bare-Metal
# ist linux-image-* bereits installiert. wg/wg-quick brauchen keine Recommends.
apt-get install -y --no-install-recommends wireguard-tools

# Node 22 ist die unterstützte Basis (package.json engines, CI, Prod) — ein
# älteres vorhandenes Node (18/20) wird aktualisiert, statt still zu bleiben.
if ! command -v node >/dev/null 2>&1 || ! node -e 'process.exit(Number(process.versions.node.split(".")[0]) >= 22 ? 0 : 1)'; then
  echo "[2/7] Node.js 22 installieren"
  curl -fsSL https://deb.nodesource.com/setup_22.x | bash -
  apt-get install -y nodejs
else
  echo "[2/7] Node.js vorhanden: $(node --version)"
fi

echo "[3/7] Service-User vorbereiten"
if ! id "$SERVICE_USER" >/dev/null 2>&1; then
  useradd --system --create-home --shell /usr/sbin/nologin "$SERVICE_USER"
fi

echo "[4/7] Repository bereitstellen"
mkdir -p "$(dirname "$INSTALL_DIR")"
migrate_legacy_config_files
migrate_legacy_data_files
# git als root im Programmordner: ohne Hooks und fsmonitor (Gegenprüfung
# 948b0e6a, wie g() in dvhub-update.sh). Auf einer alten Box gehören Ordner und
# .git noch dem Dienstbenutzer — ein dort abgelegter Hook liefe sonst als root.
igit() {
  git -c safe.directory="$INSTALL_DIR" -c core.hooksPath=/dev/null -c core.fsmonitor=false \
    -c advice.detachedHead=false -C "$INSTALL_DIR" "$@"
}
if [[ -d "$INSTALL_DIR/.git" ]]; then
  # Erst die git-Konfiguration bereinigen (Gegenprüfung a75c2cea): der
  # Rechte-Schritt liest HEAD schon mit git.
  if ! dvhub_sanitize_git_config "$INSTALL_DIR"; then
    echo "git-Konfiguration in $INSTALL_DIR abgelehnt oder nicht zu bereinigen (Meldung oben) — Installation abgebrochen." >&2
    exit 1
  fi
  # Erst root zuordnen, dann git (Neuinstallation über einen alten, dem
  # Dienstbenutzer gehörenden Ordner).
  dvhub_root_own_install_dir "$INSTALL_DIR"
  igit fetch --tags origin
elif [[ -d "$INSTALL_DIR" && -n "$(ls -A "$INSTALL_DIR" 2>/dev/null)" ]]; then
  echo "Zielverzeichnis $INSTALL_DIR ist nicht leer und kein Git-Repository." >&2
  exit 1
else
  rm -rf "$INSTALL_DIR"
  git clone --branch "$REPO_BRANCH" "$REPO_URL" "$INSTALL_DIR"
  igit fetch --tags origin
fi

# Channel-aware checkout
if [[ -n "$REPO_REF" ]]; then
  # Commit-/Tag-Pin: exakt dieser Stand, unabhängig vom Channel. Detached HEAD
  # ist beabsichtigt — der Self-Updater (update/apply) checkt später wieder
  # einen Channel-Stand aus und löst den Pin damit auf. Der Erreichbarkeits-
  # Anker (--merged origin/$REPO_BRANCH bzw. Vorfahren-Check) verhindert, dass
  # verwaiste Alt-Historie oder fremde Refs installiert werden (T-UPDATE-ANCHOR).
  if ! REF_SHA="$(igit rev-parse --verify --quiet "${REPO_REF}^{commit}")"; then
    echo "Angegebene --ref '$REPO_REF' existiert nicht im Repository." >&2
    exit 1
  fi
  if ! igit merge-base --is-ancestor "$REF_SHA" "origin/$REPO_BRANCH"; then
    echo "Angegebene --ref '$REPO_REF' ist nicht von origin/$REPO_BRANCH erreichbar (falscher Branch? --branch mit angeben)." >&2
    exit 1
  fi
  echo "   Ref-Pin: checkout $REPO_REF ($REF_SHA)"
  igit checkout --detach "$REF_SHA"
elif [[ "$UPDATE_CHANNEL" == "stable" ]]; then
  # W5.1: semver-filter so a stray non-release tag (CI/build/bare-numeric) can never
  # win; kept in spirit with the JS SEMVER_TAG export in dvhub/routes-api.js. The
  # else-branch below already handles "nothing matched" (falls back to REPO_BRANCH).
  #
  # T-UPDATE-ANCHOR (2026-07-03): only tags REACHABLE from the release branch count
  # (`--merged origin/$REPO_BRANCH`). The public repo carries orphaned tags from the
  # pre-cleanup history (v0.3.9…v0.4.2 — NOT ancestors of the cleaned main); live
  # observed: every fresh stable install checked out months-old v0.4.2 (without the
  # provision scripts → no EOS/Forecast/TimescaleDB) while update/check reported
  # "no update". The `|| true` is LOAD-BEARING: under `set -euo pipefail` a
  # no-match grep (exit 1) would otherwise abort the whole installer.
  LATEST_TAG="$(igit tag --merged "origin/$REPO_BRANCH" --sort=-v:refname | grep -E '^v?[0-9]+\.[0-9]+(\.[0-9]+)?$' | head -1 || true)"
  if [[ -n "$LATEST_TAG" ]]; then
    echo "   Channel: stable — checkout $LATEST_TAG"
    igit checkout "$LATEST_TAG"
  else
    echo "   Keine Release-Tags gefunden, verwende $REPO_BRANCH"
    igit checkout -B "$REPO_BRANCH" "origin/$REPO_BRANCH"
  fi
else
  echo "   Channel: dev — checkout origin/$REPO_BRANCH"
  igit checkout -B "$REPO_BRANCH" "origin/$REPO_BRANCH"
fi

remove_legacy_app_dir

# Programmordner root-eigen, bevor irgendetwas daraus als root läuft (npm,
# Provisionierung, Herstellerprofile) — auch bei einer Neuinstallation über
# einen alten, dem Dienstbenutzer gehörenden Ordner (Review 25.10.2026).
dvhub_root_own_install_dir "$INSTALL_DIR"

if [[ ! -f "$APP_DIR/package.json" ]]; then
  echo "Konnte die Webapp unter $APP_DIR nicht finden." >&2
  exit 1
fi

echo "[5/7] Node-Abhaengigkeiten installieren"
cd "$APP_DIR"
npm install --omit=dev --ignore-scripts --no-audit --no-fund

# Port-Recht (80/443/502) bekommt der Dienst ueber systemd (AmbientCapabilities,
# node-runtime-provision.sh nach dem Schreiben der Unit) — NICHT mehr per setcap
# an der node-Datei: die schaltet glibc in den secure mode und verhindert jemalloc.

# --- Python venv for the PV/load forecast (shared forecast-provision.sh) ---
# The provisioning logic lives in the shared forecast-provision.sh (single source
# of truth, mirrors eos-provision.sh / support-provision.sh) so install.sh and
# post-update.sh never drift — boxes installed before the forecast-venv existed
# get it retrofitted on update. Holds the forecast stack (pvlib, statsforecast,
# …) hash-pinned in python/requirements.lock. The repo is already cloned to
# $INSTALL_DIR here, so
# $INSTALL_DIR/forecast-provision.sh exists.
install_forecast() {
  if [ ! -f "$INSTALL_DIR/forecast-provision.sh" ]; then
    echo "  Forecast: forecast-provision.sh nicht gefunden ($INSTALL_DIR) — uebersprungen"
    return 0
  fi
  SERVICE_USER="$SERVICE_USER" INSTALL_DIR="$INSTALL_DIR" APP_DIR="$APP_DIR" DATA_DIR="$DATA_DIR" \
    bash "$INSTALL_DIR/forecast-provision.sh"
}
# Non-fatal (subshell + `|| true`) — a forecast-venv hiccup must never abort the
# essential install tail (config/DB/systemd) that follows.
( install_forecast ) || echo "  Forecast: venv-Setup fehlgeschlagen — uebersprungen, Kern-Install laeuft weiter"

# --- EOS (Akkudoktor) Installation — DEFAULT, opt-out via --no-eos ---
# The provisioning logic lives in the shared eos-provision.sh (single source of
# truth, mirrors the support-provision.sh pattern) so install.sh and
# post-update.sh never drift. The repo is already cloned to $INSTALL_DIR here, so
# $INSTALL_DIR/eos-provision.sh exists.
install_eos() {
  if [ ! -f "$INSTALL_DIR/eos-provision.sh" ]; then
    echo "  EOS: eos-provision.sh nicht gefunden ($INSTALL_DIR) — uebersprungen"
    return 0
  fi
  # EOS_REPO_URL/EOS_PIN overrides flow through the inherited environment.
  SERVICE_USER="$SERVICE_USER" INSTALL_DIR="$INSTALL_DIR" DATA_DIR="$DATA_DIR" \
    bash "$INSTALL_DIR/eos-provision.sh"
}

if [ "${EOS_INSTALL:-1}" = "1" ]; then
  # Clear any stale opt-out marker so post-update.sh keeps EOS reconciled.
  rm -f "$DATA_DIR/.no-eos" 2>/dev/null || true
  # T-0118: subshell + `|| true` — an EOS install failure must not abort the
  # essential tail (config/DB/systemd) that follows.
  # Exit 2 = EOS laeuft, aber der Rust-Kern ist nicht aktiv (eos-provision.sh);
  # post-update.sh zieht ihn beim naechsten Start nach.
  _eos_rc=0
  ( install_eos ) || _eos_rc=$?
  if [ "$_eos_rc" -eq 2 ]; then
    echo "  EOS: installiert, aber der Rust-Kern ist NICHT aktiv (Grund oben) — naechster Versuch beim naechsten DVhub-Start"
  elif [ "$_eos_rc" -ne 0 ]; then
    echo "  EOS: Installation fehlgeschlagen — uebersprungen, Kern-Install laeuft weiter"
  fi
else
  echo "  EOS: Uebersprungen (--no-eos gesetzt) — Opt-out wird fuer Updates gemerkt"
  # Persist the opt-out so post-update.sh does NOT retrofit EOS on this box.
  mkdir -p "$DATA_DIR" 2>/dev/null || true
  touch "$DATA_DIR/.no-eos" 2>/dev/null || true
fi

echo "[6/7] Config-Pfad und Rechte vorbereiten"
mkdir -p "$CONFIG_DIR"
mkdir -p "$DATA_DIR"
# Unterordner ohne Verweisen zu folgen — bei einer Neuinstallation über einen
# bestehenden, dem Dienstbenutzer gehörenden Ordner (BEGIN DVHUB CONFIG DIRS,
# Strix R-0001/R-0006).
dvhub_cfg_dir "$CONFIG_DIR" "" hersteller
dvhub_cfg_dir "$CONFIG_DIR" 700 vpn profiles
dvhub_cfg_dir "$CONFIG_DIR" "" tls

# Generate self-signed TLS certificate if not present
# Plan 08-05 Task 1: 397 days (≤ 398) keeps the cert browser-compatible
# (Apple/Chrome/Mozilla hard-limit since Sep 2020). Was 3650 (10y).
TLS_RC=0
dvhub_tls_selfsigned "$CONFIG_DIR" "$SERVICE_USER" || TLS_RC=$?
case "$TLS_RC" in
  0) echo "   Self-Signed TLS Zertifikat erzeugt";;
  3) ;;
  *) echo "   WARN: TLS-Zertifikat nicht erzeugt — wird beim nächsten Start nachgeholt" >&2;;
esac
# config.json anlegen (aus der Vorlage) bzw. ergänzen. /etc/dvhub gehört dem
# Dienstbenutzer: root liest mit O_NOFOLLOW, schreibt eine neue Datei
# (O_EXCL|O_NOFOLLOW, 0600, fchown) und setzt sie per rename ein — ein Verweis
# config.json wird nie beschrieben, auch nicht, wenn er erst zwischen Prüfen
# und Schreiben auftaucht (Gegenprüfung 0923ac3d). Werte als Argumente, nicht
# in den JS-Text eingesetzt.
if command -v node >/dev/null 2>&1; then
  node -e '
    const fs = require("fs"); const path = require("path"); const crypto = require("crypto");
    const [p, example, channel, supportUser, uid, gid] = process.argv.slice(1);
    const C = fs.constants;
    let fd = null; let c;
    try { fd = fs.openSync(p, C.O_RDONLY | C.O_NOFOLLOW | C.O_NONBLOCK); }
    catch (e) {
      if (e.code === "ELOOP") { console.error(`FEHLER: ${p} ist ein Verweis — bitte prüfen und durch die echte Datei ersetzen.`); process.exit(1); }
      if (e.code !== "ENOENT") throw e;
    }
    if (fd !== null) {
      try {
        if (!fs.fstatSync(fd).isFile()) { console.error(`FEHLER: ${p} ist keine Datei.`); process.exit(1); }
        c = JSON.parse(fs.readFileSync(fd, "utf8"));
      } catch (e) { if (e instanceof SyntaxError) process.exit(0); throw e; } // kaputte Config: nicht anfassen (wie bisher)
      finally { fs.closeSync(fd); }
    } else {
      c = JSON.parse(fs.readFileSync(example, "utf8"));
    }
    let changed = fd === null;
    if (!c.updateChannel) { c.updateChannel = channel; changed = true; }
    // T-0118: the systemd unit sets DV_ENABLE_SERVICE_ACTIONS=1 and the app
    // refuses to start without an apiToken >= 16 chars (crash-loop on a fresh
    // install whose config.example.json has none). Generate a strong random
    // token so the service comes up clean on first boot.
    if (!c.apiToken || String(c.apiToken).length < 16) { c.apiToken = crypto.randomBytes(24).toString("hex"); changed = true; }
    // T-0113: persist the support-user opt-out choice so the UI + post-update
    // reconcile consistently. "1" => remote-support ready (default), "0" => off.
    c.support = c.support || {};
    c.support.localUser = c.support.localUser || {};
    if (c.support.localUser.enabled === undefined) { c.support.localUser.enabled = supportUser !== "0"; changed = true; }
    if (!changed) process.exit(0);
    const tmp = path.join(path.dirname(p), `.${path.basename(p)}.neu-${crypto.randomBytes(4).toString("hex")}`);
    try {
      const w = fs.openSync(tmp, C.O_WRONLY | C.O_CREAT | C.O_EXCL | C.O_NOFOLLOW, 0o600);
      try { fs.writeFileSync(w, JSON.stringify(c, null, 2) + "\n"); fs.fchmodSync(w, 0o600); fs.fchownSync(w, Number(uid), Number(gid)); }
      finally { fs.closeSync(w); }
      fs.renameSync(tmp, p);
    } catch (e) { try { fs.unlinkSync(tmp); } catch {} throw e; }
  ' "$CONFIG_PATH" "$APP_DIR/config.example.json" "$UPDATE_CHANNEL" "$SUPPORT_LOCAL_USER" \
    "$(id -u "$SERVICE_USER")" "$(id -g "$SERVICE_USER")"
elif [[ ! -e "$CONFIG_PATH" && ! -L "$CONFIG_PATH" ]]; then
  ( umask 077; set -C; cat "$APP_DIR/config.example.json" > "$CONFIG_PATH" )
fi
# Herstellerprofile abgleichen (T-MANAGED-VENDOR-PROFILES): fehlende anlegen,
# unveränderte auf die neue ausgelieferte Version aktualisieren, Operator-Edits
# stehen lassen (neue Version als <name>.dist). Node-Helper (unit-getestet),
# non-fatal. Bei Erstinstallation legt er schlicht alle Profile an.
node "$INSTALL_DIR/scripts/reconcile-vendor-profiles.mjs" "$CONFIG_DIR" "$APP_DIR" \
  || echo "   (Herstellerprofil-Abgleich übersprungen)"
# Nur Konfiguration und Daten gehören dem Dienstbenutzer; der Programmordner
# bleibt root (dvhub_root_own_install_dir oben, Review 25.10.2026).
chown -R "$SERVICE_USER:$SERVICE_USER" "$CONFIG_DIR" "$DATA_DIR"
chmod 750 "$CONFIG_DIR"
chmod 750 "$DATA_DIR"
dvhub_cfg_dir "$CONFIG_DIR" 700 vpn
dvhub_cfg_dir "$CONFIG_DIR" 700 vpn profiles
# config.json enthält Geheimnisse: nur der Dienstbenutzer (Strix T-0003; die
# Vorlage kam mit 0644, die Gruppe dvhub — Support-Login — las mit).
dvhub_cfg_secure_file "$CONFIG_PATH" "$SERVICE_USER"

# SSH-Server für den Fern-Support-Tunnel (T-0113): der autossh-Tunnel bildet
# relay:<shellPort> → 127.0.0.1:22 ab — dafür muss nativ ein sshd auf :22 lauschen
# (openssh-server oben). Ohne ihn meldet support-tunnel.js shellAvailable=false.
if command -v systemctl >/dev/null 2>&1; then
  systemctl enable --now ssh 2>/dev/null || systemctl enable --now sshd 2>/dev/null || true
fi

# PostgreSQL: Datenbank und User anlegen falls noch nicht vorhanden
if command -v psql >/dev/null 2>&1; then
  systemctl enable --now postgresql 2>/dev/null || true
  # Schreibarm (SD-Karte/eMMC): weniger fsync/Checkpoints — pg-write-tuning.sh.
  [[ -f "$INSTALL_DIR/pg-write-tuning.sh" ]] && DATA_DIR="$DATA_DIR" bash "$INSTALL_DIR/pg-write-tuning.sh" || true
  # journald nach Speicherprofil (S8 a) — bei einer Neuinstallation meist noch ohne Profil, dann beim nächsten Start.
  [[ -f "$INSTALL_DIR/storage-limits.sh" ]] && DATA_DIR="$DATA_DIR" bash "$INSTALL_DIR/storage-limits.sh" || true
  if ! su postgres -c "psql -tAc \"SELECT 1 FROM pg_roles WHERE rolname='dvhub'\"" 2>/dev/null | grep -q 1; then
    su postgres -c "createuser dvhub" 2>/dev/null || true
  fi
  if ! su postgres -c "psql -tAc \"SELECT 1 FROM pg_database WHERE datname='dvhub'\"" 2>/dev/null | grep -q 1; then
    su postgres -c "createdb -O dvhub dvhub" 2>/dev/null || true
  fi
  # Peer-Auth: dvhub system user kann sich ohne Passwort verbinden
  PG_HBA="$(find /etc/postgresql -name pg_hba.conf 2>/dev/null | head -1)"
  if [[ -n "$PG_HBA" ]]; then
    # Remove old md5/scram entries for dvhub, ensure peer auth
    sed -i '/dvhub.*dvhub.*\(md5\|scram-sha-256\)/d' "$PG_HBA" 2>/dev/null || true
    if ! grep -q "local.*dvhub.*dvhub.*peer" "$PG_HBA" 2>/dev/null; then
      sed -i '1i local   dvhub   dvhub   peer' "$PG_HBA"
    fi
    systemctl reload postgresql 2>/dev/null || true
  fi

  # TimescaleDB: provision the hypertable engine so a fresh box matches prod and
  # a production DB backup can be restored onto it (Christin 2026-07-02 — the
  # installer previously provisioned it on NO platform, leaving fresh installs
  # silently degraded on plain Postgres + backup-restore impossible). Shared
  # timescale-provision.sh (single source of truth with post-update.sh). Installs
  # the COMMUNITY/TSL edition from Timescale's apt repo (compression + continuous
  # aggregates → full prod parity; migration 014 needs them). Falls back to the
  # Debian Apache package if packagecloud has no build for the platform. Non-fatal
  # (subshell + `|| true`): a box that can't get any package stays on plain
  # Postgres (config timescaledb stays false) — never a crash.
  if [[ -f "$INSTALL_DIR/timescale-provision.sh" ]]; then
    ( SERVICE_USER="$SERVICE_USER" DATA_DIR="$DATA_DIR" CONFIG_PATH="$CONFIG_PATH" DB_NAME=dvhub \
        bash "$INSTALL_DIR/timescale-provision.sh" ) \
      || echo "  TimescaleDB: Provisionierung fehlgeschlagen (non-fatal) — Box läuft auf reinem Postgres." >&2
  fi
fi

# T-0113 Tier 3: provision the support-tunnel prerequisites (appliance-id, relay
# keypair, hostkey pin, relay sidecar, optional dvhub-support login user). Shared
# with post-update.sh so they never drift. Non-fatal — a provisioning hiccup must
# never abort the core install.
if [[ -f "$INSTALL_DIR/support-provision.sh" ]]; then
  echo "[6b/7] Support-Provisioning (T-0113)"
  ( SERVICE_USER="$SERVICE_USER" SERVICE_NAME="$SERVICE_NAME" DATA_DIR="$DATA_DIR" CONFIG_PATH="$CONFIG_PATH" SUPPORT_LOCAL_USER="$SUPPORT_LOCAL_USER" \
      bash "$INSTALL_DIR/support-provision.sh" ) \
    || echo "  Support: Provisioning fehlgeschlagen (non-fatal) — Fern-Support ggf. erst nach dem nächsten Neustart bereit." >&2
fi

# Box-Uhr: NTP (systemd-timesyncd) aktivieren/prüfen. DVhub hängt an der Uhr (EOS-Slots,
# Zeitpläne). Geteilt mit post-update.sh. Non-fatal — ein Uhr-Problem darf den Install nie
# abbrechen; das Skript überspringt Container von selbst.
if [[ -f "$INSTALL_DIR/clock-provision.sh" ]]; then
  echo "[6c/7] Box-Uhr (NTP)"
  ( DATA_DIR="$DATA_DIR" bash "$INSTALL_DIR/clock-provision.sh" ) \
    || echo "  Uhr: NTP-Provisioning fehlgeschlagen (non-fatal) — Zeitabgleich am Betriebssystem prüfen." >&2
fi

echo "[7/7] systemd Service einrichten"
SYSTEMCTL_PATH="$(command -v systemctl)"
IPSEC_PATH="$(command -v ipsec || echo /usr/sbin/ipsec)"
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
IP_PATH="$(command -v ip || echo /usr/sbin/ip)"
PKILL_PATH="$(command -v pkill || echo /usr/bin/pkill)"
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
fi

cat >/etc/systemd/system/${SERVICE_NAME}.service <<SERVICE
[Unit]
Description=DVhub DV Control
# T-0080 P1: order after PostgreSQL so the telemetry store does not boot into
# a half-up DB after a host reboot (Proxmox stop-mode backups reboot the LXC).
# After= is ordering-only — a Postgres-less install (SQLite store) is NOT
# blocked because there is no Requires=/Wants= on postgresql.
After=network-online.target postgresql.service
Wants=network-online.target

[Service]
Type=simple
User=${SERVICE_USER}
Group=${SERVICE_USER}
WorkingDirectory=${APP_DIR}
# Phase 16 D-09: run post-update.sh on every service start so the sudoers block
# stays current regardless of deploy mechanism (tar|ssh never triggers /api/admin/update/apply).
# Prefixes: '+' runs as root despite User=${SERVICE_USER} (post-update.sh requires root);
# T-0077 '-' makes a non-zero exit NON-FATAL — a failed post-update (e.g. an offline
# Proxmox stop-mode backup reboot where apt/npm can't reach the network) must NEVER
# block ExecStart, or the box stays down until manual intervention. post-update.sh is
# itself hardened so its network steps are non-fatal; the '-' is the belt-and-suspenders.
ExecStartPre=-+/usr/bin/bash ${INSTALL_DIR}/post-update.sh
ExecStart=/usr/bin/node ${APP_DIR}/server.js
Environment=NODE_ENV=production
Environment=DV_APP_CONFIG=${CONFIG_PATH}
Environment=DV_ENABLE_SERVICE_ACTIONS=1
Environment=DV_SERVICE_NAME=${SERVICE_NAME}.service
Environment=DV_SERVICE_USE_SUDO=1
Environment=DV_DATA_DIR=${DATA_DIR}
Restart=always
RestartSec=3
# T-0077 (P0-3, Hub-refute Auflage): the '-' prefix on ExecStartPre ignores a
# non-zero EXIT code, but NOT a hang — without an explicit start timeout a
# post-update.sh that wedges on a dead-but-accepting network (e.g. npm/apt
# blocking) would hit systemd's default 90s start timeout and Restart=always
# loops it. A bounded TimeoutStartSec lets a wedged start fail fast and cleanly
# (the next boot's post-update is non-fatal anyway), so the node server still
# comes up. 120s leaves headroom over post-update.sh's own internal timeouts.
TimeoutStartSec=120
# A2 (Improvements 2026-07-02): belt-and-braces to the in-app 5s shutdown
# watchdog (gracefulShutdown races every async teardown step). Should a SYNC
# teardown step or the node process itself ever wedge on SIGTERM, systemd cuts
# over to SIGKILL after 15s instead of the 90s default — the app needs ~1-6s
# for a clean stop, so 15s leaves ample headroom without long outages.
TimeoutStopSec=15

[Install]
WantedBy=multi-user.target
SERVICE

# Port-Recht ueber systemd + jemalloc (Drop-in). FRESH: der Dienst startet erst
# danach, also wirkt beides schon beim ersten Start.
if [[ -f "$INSTALL_DIR/node-runtime-provision.sh" ]]; then
  NODE_RUNTIME_FRESH=1 SERVICE_NAME="$SERVICE_NAME" DATA_DIR="$DATA_DIR" \
    bash "$INSTALL_DIR/node-runtime-provision.sh" || true
fi

systemctl daemon-reload
systemctl enable --now "${SERVICE_NAME}.service"
systemctl restart "${SERVICE_NAME}.service"

# TimescaleDB package maintenance timer (Christin 2026-07-02, "Pakete auto"): a
# nightly oneshot keeps the TimescaleDB apt package family current WITHOUT
# restarting Postgres. The disruptive extension bump stays operator-gated behind
# the GUI "Jetzt aktualisieren" button (POST /api/db/timescale/upgrade). The unit
# body is kept in sync with the create-if-missing block in post-update.sh.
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
systemctl daemon-reload
systemctl enable --now dvhub-pkg-maintain.timer >/dev/null 2>&1 || true

# Sungrow-Absicherung C2/C4 (M3): ExecStopPost-Rückgabe (scripts/sungrow-forced-release.mjs) + unabhängiger
# Watchdog-Timer (scripts/sungrow-forced-watchdog.mjs) als Drop-in/Unit einhängen. Nur für Sungrow-Anlagen; auf
# anderen Boxen räumt das Skript ein früheres Drop-in wieder weg. Geteilt mit post-update.sh. NON-FATAL.
if [[ -f "$INSTALL_DIR/sungrow-provision.sh" ]]; then
  INSTALL_DIR="$INSTALL_DIR" APP_DIR="$APP_DIR" SERVICE_NAME="$SERVICE_NAME" \
    DATA_DIR="$DATA_DIR" DV_APP_CONFIG="$CONFIG_PATH" \
    bash "$INSTALL_DIR/sungrow-provision.sh" || true
fi

PRIMARY_IP="$(hostname -I 2>/dev/null | awk '{print $1}')"
if [[ -z "${PRIMARY_IP}" ]]; then
  PRIMARY_IP="127.0.0.1"
fi

# A-3 (Go-Live-Review 2026-06-10): print the REAL listen port. The server binds
# cfg.httpPort (default 80, see config.example.json) — the old hard-coded :8080
# echo printed a dead URL for every fresh install (deploy-test.sh already flagged
# this: "app httpPort from config.json (NOT 8080)"). Read it back from the config
# we just wrote; fall back to 80.
SETUP_HTTP_PORT="80"
if command -v node >/dev/null 2>&1 && [[ -f "$CONFIG_PATH" ]]; then
  SETUP_HTTP_PORT="$(node -e "try{const c=require('$CONFIG_PATH');process.stdout.write(String(c.httpPort||80))}catch{process.stdout.write('80')}" 2>/dev/null || echo 80)"
fi

echo
echo "DVhub wurde installiert."
echo "Service: systemctl status ${SERVICE_NAME}.service"
echo "Config-Datei: ${CONFIG_PATH}"
echo "Herstellerprofil: ${CONFIG_DIR}/hersteller/victron.json"
echo "Datenverzeichnis: ${DATA_DIR}"
echo "Datenbank: PostgreSQL (dvhub)"
echo "Setup-Oberfläche: http://${PRIMARY_IP}:${SETUP_HTTP_PORT}/"
echo
echo "DVhub nutzt eine externe Betriebs-Config und ein separates Herstellerprofil."
echo "Technische Register und Victron-spezifische Kommunikationswerte liegen in ${CONFIG_DIR}/hersteller/victron.json."
echo "Restart-Button und Health-Check sind über die Einstellungen aktiv."
echo "Die Telemetrie-Daten werden in PostgreSQL gespeichert und ab dem ersten Start automatisch erfasst."
echo
if [[ "$SUPPORT_LOCAL_USER" != "0" ]]; then
  echo "Fern-Support: Bereitschaft AKTIV (Login-User 'dvhub-support', kein sudo) — abschaltbar mit --no-support-user."
  echo "  Der Support kommt NUR rein, wenn DU in den Einstellungen einen Tunnel öffnest (zeitbegrenzt, abbrechbar)."
  echo "  Box-Kennung (appliance-id): $(cat "${DATA_DIR}/appliance-id" 2>/dev/null || echo '<wird beim ersten Start erzeugt>')"
else
  echo "Fern-Support: DEAKTIVIERT (--no-support-user) — kein dvhub-support-User, kein Fern-Zugang. Nachträglich in den Einstellungen aktivierbar."
fi
