#!/bin/sh
# Kept so older links keep working. Runs the installer that each release ships:
#
#   curl --proto '=https' --tlsv1.2 -LsSf https://github.com/casoon/imgen/releases/latest/download/imgen-installer.sh | sh
#
# VERSION pins a release, e.g. 0.5.0 or v0.5.0 (default: latest).
set -eu
version="${VERSION:-latest}"
if [ "$version" = "latest" ]; then
  url="https://github.com/casoon/imgen/releases/latest/download/imgen-installer.sh"
else
  url="https://github.com/casoon/imgen/releases/download/v${version#v}/imgen-installer.sh"
fi
curl --proto '=https' --tlsv1.2 -LsSf "$url" | sh
