#!/usr/bin/env bash
# Regenerates the real command output shown on the start pages (site/captures/start/*.txt) from
# the current binary. Nothing here needs a token or a network: plan and models only read files.
#
#   cargo build && site/captures/start.sh
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
bin="${IMGEN:-$(cargo metadata --no-deps --format-version 1 --manifest-path "$root/Cargo.toml" |
  python3 -c 'import json,sys;print(json.load(sys.stdin)["target_directory"])')/debug/imgen}"
out="$root/site/captures/start"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export HOME="$work/home"
mkdir -p "$HOME"
cd "$work"

"$bin" init demo >"$out/init.txt" 2>&1
cp demo/imgen.yaml "$out/imgen.yaml"
"$bin" plan demo --backend replicate >"$out/plan.txt" 2>&1
"$bin" plan demo --backend replicate --prices "$root/fixtures/pricing/prices.example.json" \
  --max-cost 0.01 >"$out/budget.txt" 2>&1
# Columns are tab-separated; aligned here for display, nothing else is changed. The catalog is the
# real combined local catalog; listing it reads the file and downloads nothing.
"$bin" models --catalog "$root/catalogs/local.catalog.json" list 2>&1 |
  column -t -s "$(printf '\t')" >"$out/models.txt"
# Phone-width variant: the same list reduced to id and quantization (cut -f1,4), aligned.
"$bin" models --catalog "$root/catalogs/local.catalog.json" list 2>&1 | cut -f1,4 |
  column -t -s "$(printf '\t')" >"$out/models-narrow.txt"
"$bin" --version >"$out/version.txt" 2>&1
