#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../version.sh"
check_version() { release_versions "$1" "$2" 1767225600 1234567890; }
check_version 1.1.0-rc.1 dev
[[ $VERSION == 1.1.0-rc.1 && $DEB_VERSION == 1.1.0~rc.1 ]]
check_version 1.1.0-dev dev
[[ $VERSION == 1.1.0-dev.20260101000000.12345678 && $DEB_VERSION == 1.1.0~dev.20260101000000.12345678 ]]
check_version 1.1.0 stable
[[ $VERSION == 1.1.0 && $DEB_VERSION == 1.1.0 ]]
for v in 1.1.0-rc.1 1.1.0-dev 1.1.0-beta 1.1.0+build 1.1.0.1 1.1 1.01.0; do
  if check_version "$v" stable 2>/dev/null; then echo "Stable akzeptiert $v" >&2; exit 1; fi
done
if check_version 1.1.0-rc.01 dev 2>/dev/null; then exit 1; fi
echo 'Versionen und Stable-Sperre OK'
