#!/usr/bin/env bash
set -euo pipefail

mkdir -p dist/npm
npm pack --workspaces --pack-destination "$PWD/dist/npm"
consumer="$(mktemp -d)"
trap 'rm -r "$consumer"' EXIT
cp tests/packages/{*.mjs,*.mts,*.cts,fixtures.json} "$consumer/"
npm install --prefix "$consumer" --no-audit --no-fund --ignore-scripts "$PWD"/dist/npm/*.tgz
node --test "$consumer"/*.test.mjs
node_modules/.bin/tsc --noEmit --strict --target es2022 --module nodenext \
  "$consumer"/consumer.{mts,cts}
for archive in dist/npm/*.tgz; do
  npm publish "$archive" --dry-run --ignore-scripts --access public
done
