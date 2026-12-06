#!/usr/bin/env bash
# Build the patched Hylki into a local Flatpak repo (run on the host).
set -euo pipefail
cd "$(dirname "$0")"
exec flatpak run --env=FLATPAK_USER_DIR="$HOME/.local/share/flatpak" --command=flatpak-builder \
  org.flatpak.Builder --user --disable-rofiles-fuse --force-clean --repo=repo --state-dir=.flatpak-builder \
  build io.github.mtharpe.Hylki.local.yml "$@"
