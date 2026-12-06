#!/bin/sh
# Run cargo inside the Flatpak SDK the manifest uses (org.gnome.Sdk//50 plus
# the rust-stable extension), from a development container with no Rust of its
# own. Usage: tools/sdk-cargo.sh <cargo args...>   (or: --setup, --shell)
#
# Everything stays in the checkout under .superpowers/: a private Flatpak
# user dir (with its own flathub remote), private XDG dirs, CARGO_HOME. There
# is no session or system bus, and host wrappers (host-spawn,
# distrobox-host-exec, flatpak-spawn) are refused.
set -eu
if [ ! -e /run/.containerenv ] && [ ! -e /.dockerenv ]; then
    echo 'sdk-cargo.sh must run inside the development container.' >&2
    exit 1
fi
binary=$(command -v flatpak)
case "$(readlink -f "$binary")" in
    */distrobox-host-exec|*/host-spawn|*/flatpak-spawn)
        echo 'Host development wrappers are forbidden. Install native flatpak.' >&2
        exit 1 ;;
esac
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
# Flatpak reserves /run/host; the same checkout is reachable without the prefix.
case "$root" in /run/host/*) root=${root#/run/host} ;; esac
state=${HYLKI_SDK_STATE:-$root/.superpowers/flatpak-state}
cargo_home=${HYLKI_CARGO_HOME:-$root/.superpowers/cargo}
if [ -e "$state" ] && { [ -L "$state" ] || [ ! -O "$state" ]; }; then
    echo 'SDK state must be an owned directory, not a symlink.' >&2
    exit 1
fi
umask 077
mkdir -p "$state/runtime" "$state/config" "$state/cache" "$state/data" "$cargo_home"
export FLATPAK_USER_DIR="$state/flatpak"
export XDG_RUNTIME_DIR="$state/runtime"
export XDG_CONFIG_HOME="$state/config"
export XDG_CACHE_HOME="$state/cache"
export XDG_DATA_HOME="$state/data"
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$state/no-system-bus"
unset DBUS_SESSION_BUS_ADDRESS DISPLAY WAYLAND_DISPLAY XAUTHORITY AT_SPI_BUS_ADDRESS SESSION_MANAGER

sdk=org.gnome.Sdk//50
ext=org.freedesktop.Sdk.Extension.rust-stable//25.08

fp() { # flatpak, inside a private mount namespace when /etc/resolv.conf is an
    # unlinked inode (some container managers), which nested flatpak can't bind.
    if [ "${HYLKI_FLATPAK_RESOLVER_WORKAROUND:-auto}" != 0 ] && [ "$(stat -c %h /etc/resolv.conf)" = 0 ]; then
        mkdir -p "$state/etc-original" "$state/etc-overlay"
        for entry in /etc/*; do
            name=${entry##*/}
            [ "$name" != resolv.conf ] || continue
            resolved=$(readlink -f "$entry")
            case "$resolved" in /etc/*) resolved="$state/etc-original/${resolved#/etc/}" ;; esac
            ln -sfn "$resolved" "$state/etc-overlay/$name"
        done
        cp --remove-destination /etc/resolv.conf "$state/etc-overlay/resolv.conf"
        bwrap --unshare-user --unshare-pid --bind / / --proc /proc --dev /dev \
            --ro-bind /etc "$state/etc-original" \
            --ro-bind "$state/etc-overlay" /etc -- "$binary" "$@"
    else
        "$binary" "$@"
    fi
}

# The GNOME runtime has no poppler-glib (the manifest builds it as a module).
# Build the same pinned release into a private prefix, once.
prefix=$root/.superpowers/prefix
poppler_ver=26.07.0
poppler_sha=304832f48f8a47fdca90c6b6d1f684e68f37c10c9a0726f345f4ca9df4ca01e2
data_ver=0.4.12
data_sha=c835b640a40ce357e1b83666aabd95edffa24ddddd49b8daff63adb851cdab74

sdk_sh() { # sdk_sh <script>: run a shell script in the SDK sandbox
    fp run --command=sh --share=network --filesystem="$root" --filesystem="$cargo_home" \
        --env=CARGO_HOME="$cargo_home" \
        --env=PATH=/usr/lib/sdk/rust-stable/bin:/app/bin:/usr/bin \
        --env=PKG_CONFIG_PATH="$prefix/lib/pkgconfig:$prefix/share/pkgconfig" \
        --env=LD_LIBRARY_PATH="$prefix/lib" \
        --env=XDG_DATA_DIRS="$prefix/share:/usr/share" \
        --env=CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}" \
        --cwd="$root" "$sdk" -c "$@"
}

build_poppler() {
    [ ! -e "$prefix/lib/pkgconfig/poppler-glib.pc" ] || return 0
    deps=$root/.superpowers/deps
    mkdir -p "$deps"
    for f in "poppler-$poppler_ver.tar.xz $poppler_sha https://poppler.freedesktop.org/poppler-$poppler_ver.tar.xz" \
             "poppler-data-$data_ver.tar.gz $data_sha https://poppler.freedesktop.org/poppler-data-$data_ver.tar.gz"; do
        set -- $f
        [ -e "$deps/$1" ] || curl -fsSL -o "$deps/$1" "$3"
        echo "$2  $deps/$1" | sha256sum -c - >/dev/null
    done
    sdk_sh "set -e; cd '$deps'; rm -rf src; mkdir src; cd src
        tar xf ../poppler-data-$data_ver.tar.gz; tar xf ../poppler-$poppler_ver.tar.xz
        make -C poppler-data-$data_ver prefix='$prefix' install
        cmake -S poppler-$poppler_ver -B build -G Ninja -DCMAKE_BUILD_TYPE=Release \
            -DCMAKE_INSTALL_PREFIX='$prefix' -DCMAKE_INSTALL_LIBDIR=lib \
            -DBUILD_GTK_TESTS=OFF -DBUILD_CPP_TESTS=OFF -DENABLE_CPP=OFF -DENABLE_BOOST=OFF \
            -DENABLE_GOBJECT_INTROSPECTION=OFF -DENABLE_LIBOPENJPEG=OFF -DENABLE_QT5=OFF -DENABLE_QT6=OFF
        cmake --build build && cmake --install build
        cd ..; rm -rf src"
}

setup() {
    fp remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
    fp install --user --noninteractive -y flathub "$sdk" "$ext"
    build_poppler
}

case "${1:-}" in
    --setup) setup; exit ;;
esac
if ! fp info --user "$sdk" >/dev/null 2>&1 || ! fp info --user "$ext" >/dev/null 2>&1; then
    setup
fi
build_poppler

if [ "${1:-}" = --shell ]; then shift; cmd=${1:-bash}; [ $# -eq 0 ] || shift
else cmd=cargo; fi
sdk_sh 'exec "$@"' sh "$cmd" "$@"
