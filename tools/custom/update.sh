#!/usr/bin/env bash
# Merge new stable upstream releases into the fork's main branch, preserving its history,
# then build and install a verified snapshot. Rebuild when either the upstream release
# or fork commit differs from the installed markers. A merge conflict stops the update and leaves the
# installed Mail as it is. Runs on the host; git runs in the apx-vso-native container when the
# host has none.   tools/custom/update.sh [--force]  (--force: rebuild even when up to date)
set -euo pipefail
here=$(cd "$(dirname "$0")/../.." && pwd)
cd "$here"
B="$HOME/.cache/hylki-build"

# Any failure (the change no longer fits, the build or the install breaking) says so on the
# desktop, not only in the journal: Mail shows mail from strangers, and a build that silently
# stops following Hylki misses its fixes.
step="checking for a new Hylki release"
target=""
source_snapshot=""
# The version actually installed: a build that failed after the branch moved is retried.
installed=$(cat "$B/INSTALLED" 2>/dev/null || echo none)
installed_commit=$(cat "$B/INSTALLED_COMMIT" 2>/dev/null || echo none)
notify_failure() {
  local rc=$?
  if [[ -n "$source_snapshot" ]]; then
    rm -rf -- "$source_snapshot" || true
  fi
  [[ $rc -eq 0 ]] && return
  local msg="Mail stays on Hylki $installed: updating${target:+ to $target} failed while $step."
  echo "$msg" >&2
  notify-send --app-name=Mail --icon=dialog-warning --urgency=critical \
    "Mail could not be updated" "$msg See: journalctl --user -u update-hylki-custom" 2>/dev/null || true
}
trap notify_failure EXIT

if command -v git >/dev/null; then
  g() { git -C "$here" "$@"; }
else
  g() { podman exec --user "$(id -u):$(id -g)" -w "$here" apx-vso-native git "$@"; }
fi

check_checkout() {
  local status
  step="checking that main is checked out and clean"
  if [[ "$(g branch --show-current)" != main ]]; then
    echo "Check out main before updating Mail." >&2
    exit 1
  fi
  status=$(g status --porcelain --untracked-files=all)
  if [[ -n "$status" ]]; then
    echo "Commit or stash local changes (including untracked files) before updating Mail." >&2
    exit 1
  fi
}
check_checkout

g remote get-url upstream >/dev/null 2>&1 || g remote add upstream https://github.com/hyprlab/hylki.git
g fetch -q upstream --tags
# Fetch can take long enough for the user to switch branches or start editing.
# Never merge a release into whatever checkout replaced the verified main.
check_checkout
base=$(cat tools/custom/BASE)
latest=$(g tag -l 'v*' --sort=-v:refname | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sed -n '1p')

if [[ "$latest" != "$base" ]]; then
  target=$latest
  step="merging $latest into the fork"
  echo "Hylki $base -> $latest: merging $latest into main"
  if ! g merge --no-edit "$latest"; then
    g merge --abort || true
    step="merging $latest into the fork (it no longer fits; it needs updating by hand)"
    exit 1
  fi
  echo "$latest" > tools/custom/BASE
  g add tools/custom/BASE
  g commit -q -m "Custom build on $latest"
elif [[ "${1:-}" != --force && "$installed" == "$base" && "$installed_commit" == "$(g rev-parse HEAD)" ]]; then
  echo "Hylki is up to date ($base)"
  exit 0
fi
check_checkout
step="snapshotting the fork build"
# flatpak-builder copies a working directory, so freeze the verified branch's commit first.
# Edits or branch switches during a long build must never change its sources or version marker.
build_commit=$(g rev-parse refs/heads/main)
target=$(g show "$build_commit:tools/custom/BASE")
mkdir -p "$B"
source_snapshot=$(mktemp -d "$B/source.XXXXXXXX")
g archive "$build_commit" | tar -x -C "$source_snapshot"
cd "$source_snapshot"

step="building"
python3 tools/cargo-sources.py
bash tools/local-manifest.sh "$B/io.github.mtharpe.Hylki.local.yml" >/dev/null
cp tools/custom/build.sh "$B/build.sh"
"$B/build.sh"
step="installing the new build"
flatpak remote-add --user --if-not-exists --no-gpg-verify hylki-custom "file://$B/repo"
flatpak install --user -y --noninteractive --reinstall hylki-custom io.github.mtharpe.Hylki//master
flatpak make-current --user io.github.mtharpe.Hylki master
echo "$target" > "$B/INSTALLED"
echo "$build_commit" > "$B/INSTALLED_COMMIT"
echo "Mail rebuilt on $target; it runs the new build once restarted."
# Mail keeps running in the background after its window closes, so reopening it is not enough.
notify-send --app-name=Mail --icon=internet-mail "Mail was updated to Hylki $target" \
  "Quit Mail from its menu (☰ → Quit) and open it again to use the new version." 2>/dev/null || true
