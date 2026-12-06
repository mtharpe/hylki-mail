# Building from source

Hylki needs the Rust toolchain ([rustup](https://rustup.rs)), a C compiler,
and the GTK 4 / libadwaita / WebKitGTK 6 development libraries, plus
OpenSSL, gettext and Wayland headers. OpenSSL's libcrypto also backs the
SQLCipher that encrypts the mail cache, which is built from the copy
`rusqlite` bundles. At runtime it needs a Secret Service provider (e.g.
gnome-keyring), which keeps the cache's key as well as the passwords.

## Dependencies

**Fedora**

```sh
sudo dnf install gcc gcc-c++ gtk4-devel libadwaita-devel webkitgtk6.0-devel \
    poppler-glib-devel openssl-devel gettext-devel wayland-devel
```

**Debian / Ubuntu**

```sh
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev \
    libwebkitgtk-6.0-dev libpoppler-glib-dev libssl-dev gettext libwayland-dev
```

## Build and install

```sh
git clone https://github.com/mtharpe/hylki-mail.git
cd hylki-mail
cargo build --release
./install.sh          # installs the binary, icon and .desktop file into ~/.local
./uninstall.sh        # removes them again (--purge also removes settings and the mail cache)
```

## Cargo inside the Flatpak SDK

In a development container with no Rust toolchain, `tools/sdk-cargo.sh test`
(or any other cargo arguments) runs cargo inside the SDK the manifest uses
(`org.gnome.Sdk//50` plus `rust-stable//25.08`). The first run installs them
from Flathub into a private Flatpak dir under `.superpowers/flatpak-state`,
builds the pinned poppler-glib into `.superpowers/prefix` (the runtime has
none), and keeps crates in `.superpowers/cargo`. There is no session bus, and
the script refuses to run outside a container or through host wrappers.
Tests that decode images through glycin (tray icons, a mailbox avatar) fail in
this sandbox for lack of `flatpak-spawn`, and the MCP stale-socket test fails
on the socket's file mode (not yet investigated).

## Display tests

The tests marked `#[ignore = "needs a GTK display"]` build real GTK windows,
so `cargo test` skips them, and they cannot run together in one
`cargo test -- --ignored` (GTK refuses to be initialised from a second test
thread). `tools/display-tests.sh` runs each in a process of its own, under a
private Xvfb when there is no display or with `--xvfb`, and CI runs it after
the ordinary tests. `tools/display-tests.sh focus` runs only the tests whose
name contains `focus`; `--repeat 10` repeats each, to catch a flaky one.
To try Wayland, run it inside a headless compositor rather than your desktop:

```sh
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 \
  cage -- env GDK_BACKEND=wayland tools/display-tests.sh
```

## Translations

`tools/build-locale.sh` compiles `po/*.po` so a source-tree run picks them up;
the Flatpak, the RPM, the Debian package and `install.sh` all do it as part of
their own build.
See [po/README.md](../po/README.md).

## Flatpak

The manifest is `io.github.mtharpe.Hylki.yml`, built with `flatpak-builder` (or
`org.flatpak.Builder`). Its Rust dependencies come from `cargo-sources.json`,
which has to be regenerated whenever `Cargo.lock` changes:

```sh
python3 flatpak-cargo-generator.py Cargo.lock -o cargo-sources.json
```

The manifest's `hylki` source is pinned to an **upstream** tag
(`github.com/hyprlab/hylki`). Built as it stands, it builds upstream's code,
not this fork's. To build this checkout, generate a copy that points at the
working tree and build that copy, as the release workflow does:

```sh
tools/local-manifest.sh /tmp/hylki-local.yml
flatpak-builder --user --install-deps-from=flathub --force-clean build-dir /tmp/hylki-local.yml
```

## RPM and Debian packages

`tools/build-packages.sh rpm` and `tools/build-packages.sh deb` produce
`packaging/out/hylki-<version>-1.fc44.x86_64.rpm` and
`packaging/out/hylki_<version>-1_amd64.deb`; with no argument it builds both.
A beta's version is written `1.45.0~beta.1` in both, which sorts before
`1.45.0`. Each is built for the machine it runs on. This fork's CI builds
no ARM64 packages.

The RPM wraps a release build from the host, so it is built on Fedora. The
Debian package is built inside a Debian 13 container (the script starts one
with podman), because a binary built on Fedora needs a newer C library than
Debian has, and Debian 13 is the oldest release with libadwaita 1.7. On a
Debian host with the dependencies above and `dpkg-dev`, it builds in place.
`dpkg-shlibdeps` works out the package's dependencies from the binary.

## AppImage

`tools/build-appimage.sh` produces `packaging/out/Hylki-<arch>.AppImage`, or
`Hylki-Beta-<arch>.AppImage` when the version is a beta, which is then built
with the `beta` feature as the Flatpak beta is (#235). It runs inside an Arch
container (the script starts one with podman; in CI it is already in one),
because the bundle carries every library down to the C library and those have
to be current. The library collecting is [pkgforge's
`quick-sharun`](https://github.com/pkgforge-dev/Anylinux-AppImages), fetched
by the script rather than vendored. `HYLKI_APPIMAGE_SRC` names another
checkout to build with this script, such as an older tag.

The bundle also carries the spell-check dictionaries and a few fonts with a
fontconfig file of their own (`packaging/appimage/fonts-fallback.conf`), which
the message view falls back to when the system's fonts hang it (#296).

`HYLKI_APPIMAGE_UPDATES` replaces the update information written into the
bundle (by default upstream's hylki.hyprlab.co address); set to the empty
string, the bundle carries none. `HYLKI_SHARUN_REF` pins the pkgforge helpers
to one commit.

`.github/workflows/release.yml` builds the x86_64 AppImage and a single-file
Flatpak bundle on every `v<version>` tag and publishes both, with
`SHA256SUMS`, as a GitHub release of this fork. A preflight job refuses,
before anything is built, a tag that does not match `Cargo.toml` and any
beta or other prerelease tag: the fork publishes no betas. Its AppImage
carries no update information. Started by hand, or by a pull request that
changes the packaging recipe, the workflow builds the two files as run
artifacts without publishing anything. Installing and updating from those
releases: [INSTALLING-FORK.md](INSTALLING-FORK.md).

The Flatpak is always built from the checked-out commit, not from the
upstream tag `io.github.mtharpe.Hylki.yml` pins: `tools/local-manifest.sh` swaps
that source for the checkout. The Flatpak job then proves it. Every tracked
file the `hylki` module compiled matches the commit byte for byte, and the
installed bundle's `/app/bin/hylki` is the binary that build produced. The
run's summary records the commit and the binary's SHA-256.

## Your own OAuth client

Google and Dropbox clients can be compiled in at build time; see
[Configuration](DOCUMENTATION.md#oauth-google--microsoft).
