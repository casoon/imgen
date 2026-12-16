#!/bin/sh
# Kept so older links keep working. Runs the installer that each release ships:
#
#   curl --proto '=https' --tlsv1.2 -LsSf https://github.com/casoon/imgen/releases/latest/download/imgen-installer.sh | sh
#
# IMGEN_VERSION (or VERSION) pins a release, e.g. 0.6.0 or v0.6.0 (default: latest).
# IMGEN_INSTALL_DIR (or INSTALL_DIR) installs into that directory without touching PATH.
set -eu
version="${IMGEN_VERSION:-${VERSION:-latest}}"
if [ "$version" = "latest" ]; then
  url="https://github.com/casoon/imgen/releases/latest/download/imgen-installer.sh"
else
  url="https://github.com/casoon/imgen/releases/download/v${version#v}/imgen-installer.sh"
fi
dir="${IMGEN_INSTALL_DIR:-${INSTALL_DIR:-}}"
if [ -n "$dir" ]; then
  IMGEN_UNMANAGED_INSTALL="$dir"
  export IMGEN_UNMANAGED_INSTALL
fi
curl --proto '=https' --tlsv1.2 -LsSf "$url" | sh
