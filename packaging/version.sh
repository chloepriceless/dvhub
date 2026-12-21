# Bash. RCs nutzen die vorhandene Vertrauenskette für dev. Stable erfordert X.Y.Z.
release_versions() {
  local cargo=$1 channel=$2 ct=$3 sha=$4 stamp
  local base='(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)'
  if [[ $channel == stable && $cargo =~ ^$base$ ]]; then
    VERSION=$cargo
    DEB_VERSION=$cargo
  elif [[ $channel == dev && $cargo =~ ^$base-rc\.[1-9][0-9]*$ ]]; then
    VERSION=$cargo
    DEB_VERSION=${cargo/-rc./~rc.}
  elif [[ $channel == dev && $cargo =~ ^$base(-dev)?$ ]]; then
    stamp=$(TZ=UTC date -r "$ct" +%Y%m%d%H%M%S 2>/dev/null || TZ=UTC date -d "@$ct" +%Y%m%d%H%M%S) || return 1
    VERSION="${cargo%-dev}-dev.$stamp.${sha:0:8}"
    DEB_VERSION=${VERSION/-dev./~dev.}
  else
    echo "Ungültige Kombination von Cargo-Version $cargo und Kanal $channel" >&2
    return 1
  fi
}
