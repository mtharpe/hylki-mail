#!/usr/bin/env bash
#
# Install Hylki for the current user: builds the release binary and installs it
# along with the app icon and desktop entry into the XDG user prefix, so it
# appears (with its icon) in the GNOME dash, overview, and alt-tab.
#
# Usage:  ./install.sh            # installs into ~/.local
#         PREFIX=/usr ./install.sh   # system-wide (run with sudo)
set -euo pipefail

PREFIX="${PREFIX:-$HOME/.local}"
ROOT="$(cd "$(dirname "$0")" && pwd)"
BIN="$ROOT/target/release/hylki"

echo "==> Building release binary"
( cd "$ROOT" && cargo build --release )

# Which channel this build is. The launcher's icon name, StartupWMClass and
# the icons installed must all use the app ID the binary actually runs as;
# a beta build installed as the stable app showed the generic fallback icon.
APP_ID="$("$BIN" --app-id 2>/dev/null || true)"
case "$APP_ID" in
    io.github.mtharpe.Hylki|io.github.mtharpe.Hylki.Beta) ;;
    *) APP_ID="io.github.mtharpe.Hylki" ;;
esac
echo "==> Installing $APP_ID"

echo "==> Installing binary to $PREFIX/bin/hylki"
install -Dm755 "$BIN" "$PREFIX/bin/hylki"

echo "==> Installing icons"
# Every size this channel ships: 256/512 PNG, the scalable SVG and, for the
# stable app, the symbolic one. The old list named the stable files by
# hand, so a beta's icons were never installed.
icons=0
while IFS= read -r -d '' icon; do
    rel="${icon#"$ROOT"/data/icons/hicolor/}"
    install -Dm644 "$icon" "$PREFIX/share/icons/hicolor/$rel"
    icons=$((icons + 1))
done < <(find "$ROOT/data/icons/hicolor" -type f \
    \( -name "$APP_ID.*" -o -name "$APP_ID-*" \) -print0)
if [ "$icons" -eq 0 ]; then
    echo "install: no icons for $APP_ID under data/icons/hicolor" >&2
    exit 1
fi

echo "==> Installing desktop entry"
install -d "$PREFIX/share/applications"
entry="$PREFIX/share/applications/$APP_ID.desktop"
# An icon the user chose is kept. The app points Icon= at its own art —
# a bare icon name, or an absolute path under the icon theme — and a
# reinstall must not reset it to the shipped default.
keep_icon=""
if [ -f "$entry" ]; then
    old_icon=$(sed -n 's/^Icon=//p' "$entry" | head -n1)
    case "$old_icon" in
        "$APP_ID"|"$APP_ID"-*) keep_icon="$old_icon" ;;
        /*)
            if [ -s "$old_icon" ]; then
                keep_icon="$old_icon"
            else
                # An absolute path on the host (a theme icon, say) may not
                # resolve from a container; the same file name under the
                # prefix's icon theme still tells us it exists.
                base=$(basename "$old_icon")
                if find "$PREFIX/share/icons" -name "$base" -print -quit | grep -q .; then
                    keep_icon="$old_icon"
                fi
            fi
            ;;
    esac
fi
# The template is the stable channel's. A beta entry is the same file with
# its icon, window class and label moved to the beta app.
template="$(mktemp)"
trap 'rm -f "$template"' EXIT
if [ "$APP_ID" = "io.github.mtharpe.Hylki" ]; then
    cp "$ROOT/data/io.github.mtharpe.Hylki.desktop" "$template"
else
    sed -e "s|^Icon=.*|Icon=$APP_ID|" \
        -e "s|^StartupWMClass=.*|StartupWMClass=$APP_ID|" \
        -e "s|^Name=Hylki$|Name=Hylki (beta)|" \
        "$ROOT/data/io.github.mtharpe.Hylki.desktop" >"$template"
fi
msgfmt --desktop --template="$template" -d "$ROOT/po" -o "$entry"
if [ -n "$keep_icon" ]; then
    sed -i "s|^Icon=.*|Icon=$keep_icon|" "$entry"
    echo "    keeping the chosen icon $keep_icon"
fi

echo "==> Installing translations"
for po in "$ROOT"/po/*.po; do
    [ -e "$po" ] || continue
    lang=$(basename "$po" .po)
    install -d "$PREFIX/share/locale/$lang/LC_MESSAGES"
    msgfmt -o "$PREFIX/share/locale/$lang/LC_MESSAGES/hylki.mo" "$po"
done

echo "==> Checking the result"
for f in "$PREFIX/bin/hylki" "$entry"; do
    if [ ! -s "$f" ]; then
        echo "install: missing $f" >&2
        exit 1
    fi
done
# The launcher's Icon= must name an icon that was actually installed. A
# mismatch is exactly how the app ends up with the desktop's generic icon.
icon_name=$(sed -n 's/^Icon=//p' "$entry" | head -n1)
if [ -z "$icon_name" ]; then
    echo "install: the desktop entry names no icon" >&2
    exit 1
fi
case "$icon_name" in
    /*)
        # The app points Icon= at an absolute path on the machine it runs
        # on; from a container installing to a host prefix that path may not
        # resolve, so fall back to the same file name in the icon theme.
        if [ ! -s "$icon_name" ]; then
            base=$(basename "$icon_name")
            if ! find "$PREFIX/share/icons" -name "$base" -print -quit | grep -q .; then
                echo "install: the desktop entry's icon \"$icon_name\" is missing" >&2
                exit 1
            fi
        fi
        ;;
    *)
        if ! find "$PREFIX/share/icons" -type f \
            \( -name "$icon_name.png" -o -name "$icon_name.svg" \) -print -quit | grep -q .; then
            echo "install: the desktop entry's icon \"$icon_name\" is not installed" >&2
            exit 1
        fi
        ;;
esac

echo "==> Updating caches"
# Touch the directories so a running desktop re-reads them, then rebuild the
# icon cache. A failure here is not fatal: the icons are in place and the
# next session scans them anyway.
touch "$PREFIX/share/applications" 2>/dev/null || true
touch "$PREFIX/share/icons/hicolor" 2>/dev/null || true
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$PREFIX/share/icons/hicolor" \
        || echo "install: could not refresh the icon cache (log out and in)" >&2
fi
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$PREFIX/share/applications" 2>/dev/null || true
fi

echo "==> Done. Launch 'hylki' (you may need to log out/in for the shell icon)."
