#!/usr/bin/env bash
# Rebuilds codemirror.min.js from package.json / package-lock.json (pinned) and
# entry.js. Only when changing the editor: the web client's build never runs
# npm (D64). Packages go to a scratch directory, never into the repository.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$here/package.json" "$here/entry.js" "$work/"
[[ -f $here/package-lock.json ]] && cp "$here/package-lock.json" "$work/"
cd "$work"
if [[ -f package-lock.json ]]; then npm ci --ignore-scripts --no-audit --no-fund; else npm install --ignore-scripts --no-audit --no-fund; fi
# esbuild's binary comes from its platform package (no install script needed)
bin=$(ls node_modules/@esbuild/*/bin/esbuild | head -1)
"$bin" entry.js --bundle --minify --format=iife --legal-comments=eof \
  --outfile="$here/codemirror.min.js"
# part of the bundle's URL (src/code.rs): browsers never keep a former one
sha256sum "$here/codemirror.min.js" | cut -c1-16 >"$here/codemirror.version"
[[ -f $here/package-lock.json ]] || cp package-lock.json "$here/"
echo "written $here/codemirror.min.js"
