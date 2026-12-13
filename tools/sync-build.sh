#!/bin/sh
# Dev helper: build the app in ../MCAP-build with a stable copy of crates under active development elsewhere.
set -e
SRC=/c/Users/mathi/orca/projects/MCAP
DST=/c/Users/mathi/orca/projects/MCAP-build
for d in apps/mcap crates/mcap-render crates/mcap-core crates/mcap-assets crates/mcap-anvil crates/mcap-profiles crates/mcap-exact crates/mcap-update; do
  rm -rf "$DST/$d"; mkdir -p "$DST/$d"; cp -r "$SRC/$d/." "$DST/$d/"
done
cp "$SRC/Cargo.toml" "$DST/Cargo.toml"; mkdir -p "$DST/assets"; rm -rf "$DST/assets/icon"; cp -r "$SRC/assets/icon" "$DST/assets/icon"
for c in mcap-worldgen mcap-exact mcap-profiles mcap-update; do [ -d "$DST/crates/$c" ] || cp -r "$SRC/crates/$c" "$DST/crates/$c"; done
[ -d "$DST/apps/mcap-setup" ] || cp -r "$SRC/apps/mcap-setup" "$DST/apps/mcap-setup"
