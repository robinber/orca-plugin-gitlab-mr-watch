#!/bin/sh
# Builds the engine and puts it where the plugin runs it. The plugin folder is then ready to load.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
# The engine names source files in its panics: without this, with the folders of who built it.
CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=~" \
  cargo build --release --locked --manifest-path "$root/Cargo.toml"
mkdir -p "$root/plugin/bin"
# Replacing the file, instead of writing into it, leaves a running engine intact.
install -m 755 "$root/target/release/gitlab-mr-watch" "$root/plugin/bin/gitlab-mr-watch.new"
mv "$root/plugin/bin/gitlab-mr-watch.new" "$root/plugin/bin/gitlab-mr-watch"
"$root/plugin/bin/gitlab-mr-watch" --version
echo "Plugin prêt : $root/plugin"
