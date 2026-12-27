#!/bin/sh
# Copies the server's API fixtures into src-tauri/fixtures/api.
# Usage: .github/scripts/sync_api_fixtures.sh [path to the ferric server checkout]
set -eu

server="${1:-../ferric}"
src="$server/docs/api-fixtures"
dest="$(dirname "$0")/../../src-tauri/fixtures/api"

if [ ! -d "$src" ]; then
  echo "No fixtures at $src" >&2
  exit 1
fi

mkdir -p "$dest"
rm -f "$dest"/*.json
cp "$src"/*.json "$dest"/
echo "Copied $(ls "$dest"/*.json | wc -l) fixtures from $src"
