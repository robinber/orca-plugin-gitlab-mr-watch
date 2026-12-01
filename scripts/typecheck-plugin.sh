#!/bin/sh
# Type-checks the plugin against the typings of the installed Orca and of Node.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
tools="$root/target/typecheck"
orca plugin types "$root/plugin" --json > /dev/null
npm install --silent --no-audit --no-fund --prefix "$tools" typescript@5.9.3 @types/node@24.19.4
"$tools/node_modules/.bin/tsc" -p "$root/plugin" \
  --typeRoots "$root/plugin/.orca/types,$tools/node_modules/@types" \
  --types orca,orca-host,orca-frame,orca-worker,orca-services,orca-testing,node
