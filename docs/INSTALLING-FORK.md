# Installing this fork's releases

This page is for the builds published by this fork,
[mtharpe/hylki-mail](https://github.com/mtharpe/hylki-mail). The packages, repositories
and beta channel in [INSTALLING.md](INSTALLING.md) are upstream Hylki's: they
install and update upstream's builds, not this fork's.

Each release on the fork's
[Releases page](https://github.com/mtharpe/hylki-mail/releases) carries three files:

| File | What it is |
| --- | --- |
| `Hylki-x86_64.flatpak` | Single-file Flatpak bundle, app ID `io.github.mtharpe.Hylki` |
| `Hylki-x86_64.AppImage` | Self-contained AppImage for any x86_64 distribution |
| `SHA256SUMS` | The SHA-256 checksums of both |

Both are for x86_64 only; there are no ARM builds and no betas. Pick **one**
per computer: the Flatpak keeps its accounts, settings and mail under
`~/.var/app/io.github.mtharpe.Hylki/`, the AppImage under `~/.config/hylki/`,
`~/.local/share/hylki/` and `~/.cache/hylki/`, so the two do not share them.

## Download

In a browser, open the
[latest release](https://github.com/mtharpe/hylki-mail/releases/latest) and, under
**Assets**, download `SHA256SUMS` and the package you want into one folder.

From a terminal, the same files are at fixed addresses that always point at
the latest release:

```sh
mkdir -p ~/Downloads/hylki && cd ~/Downloads/hylki
base=https://github.com/mtharpe/hylki-mail/releases/latest/download
curl -fLO "$base/SHA256SUMS"
curl -fLO "$base/Hylki-x86_64.flatpak"      # or Hylki-x86_64.AppImage
```

For one particular version, replace `latest/download` with `download/v1.50.4`
(any release tag works).

If you already use the [GitHub CLI](https://cli.github.com/),
`gh release download --repo mtharpe/hylki-mail` fetches all three files of the
latest release instead. No GitHub account is needed for any of this.

## Verify the download

In the folder that holds the files:

```sh
sha256sum --check --ignore-missing SHA256SUMS
```

Each package you downloaded should print `OK`. `--ignore-missing` skips the
one you did not download. Anything else, such as `FAILED` or `no properly
formatted checksum lines found`, means the file is incomplete or not the one
the release published: delete it and download it again.

## Flatpak

Install Flatpak first if your distribution does not ship it
([flatpak.org/setup](https://flatpak.org/setup/)). The app runs on the GNOME 50
runtime, which comes from Flathub, so add Flathub for your user once, then
install the bundle:

```sh
flatpak remote-add --user --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo
flatpak install --user --bundle Hylki-x86_64.flatpak
flatpak run io.github.mtharpe.Hylki
```

The first install also downloads the GNOME 50 runtime, a few hundred
megabytes. After that, Hylki is in the app grid like any other app.

### Moving from an earlier build of this fork (`co.hyprlab.Hylki`)

Up to 1.50.x this fork's Flatpak used upstream's app ID, `co.hyprlab.Hylki`.
It now has its own, `io.github.mtharpe.Hylki`, so it installs as a new app
next to the old one instead of replacing it. On its first start it copies the
old install's accounts, settings and cached mail, and takes its passwords and
sign-in tokens from the keyring as each one is first needed. Nothing in the
old install is changed or removed, and a notice says what came across.

**Quit the old Hylki before you first start the new one**, including its tray
icon and background sync: the mail cache is copied as it is on disk, and a
running app may be writing to it.

Once everything is there, remove the old app (and only the app: keep
`--delete-data` off until you are sure you no longer need it):

```sh
flatpak uninstall co.hyprlab.Hylki
```

If your desktop opens email links with the old app, choose the new Hylki
under **Settings → Default Apps**. If you installed the GNOME Files
extension ("Send with Hylki"), it still starts the old app: install it again
from the new Hylki's **Settings** so it starts this one.

### Upstream's Hylki Flatpak

Upstream's Flatpak (from hylki.hyprlab.co) also uses `co.hyprlab.Hylki`.
This fork's app ID is different, so the two install side by side with
separate data and keyring entries. If you had upstream's Flatpak, this
fork's first start copies its data the same way as above.

## AppImage

Put the file somewhere it can stay, make it executable and run it:

```sh
install -Dm755 Hylki-x86_64.AppImage ~/.local/bin/Hylki.AppImage
~/.local/bin/Hylki.AppImage
```

The AppImage adds no app-grid entry by itself. To get one, open it with
[Gear Lever](https://flathub.org/apps/it.mijorus.gearlever), or start it from a
terminal as above.

Without FUSE the AppImage reports that it failed to use FUSE, unpacks itself
to a temporary folder and starts from there: slower to start, otherwise the
same. OpenPGP uses the system's `gpg`, which the AppImage does not carry.

## Updating

Neither file updates itself: the Flatpak bundle has no update source, and the
AppImage carries no update information. GNOME Software, `flatpak update` and
Gear Lever's update check will not find new versions of this fork. Watch the
[Releases page](https://github.com/mtharpe/hylki-mail/releases) (on GitHub,
**Watch → Custom → Releases** sends a notification for each one), then quit
Hylki and repeat the download and verification above.

Flatpak:

```sh
flatpak install --user --reinstall --bundle Hylki-x86_64.flatpak
```

AppImage, keeping the previous version in case you want to go back:

```sh
cp ~/.local/bin/Hylki.AppImage ~/.local/bin/Hylki.AppImage.prev
install -Dm755 Hylki-x86_64.AppImage ~/.local/bin/Hylki.AppImage
```

Both keep your accounts, settings and mail. To go back to an older version,
download that release by its tag and install it the same way.

## Uninstalling

Flatpak, keeping your data in case you install again later:

```sh
flatpak uninstall --user io.github.mtharpe.Hylki
```

Add `--delete-data` to also remove `~/.var/app/io.github.mtharpe.Hylki/`.
`flatpak uninstall --unused` then removes the GNOME runtime if nothing else
needs it.

AppImage:

```sh
rm ~/.local/bin/Hylki.AppImage ~/.local/bin/Hylki.AppImage.prev
```

Its data stays in `~/.config/hylki/`, `~/.local/share/hylki/` and
`~/.cache/hylki/`; remove those folders to delete it as well.

Either way, the passwords and sign-in tokens Hylki stored stay in the system
keyring. To remove them, open **Passwords and Keys** (Seahorse), search for
`io.github.mtharpe.Hylki` and delete what it finds. [Privacy](DOCUMENTATION.md#privacy) lists everything Hylki
keeps on disk.

## Checking a new release starts

```sh
flatpak run --env=HYLKI_DEMO=1 io.github.mtharpe.Hylki    # Flatpak
HYLKI_DEMO=1 ~/.local/bin/Hylki.AppImage           # AppImage
```

Demo mode shows built-in sample accounts and mail with no server behind them.
It still uses your normal profile folders, so it is a quick check that the
build starts, not a sandbox. Quit any running Hylki first: a second start
hands its arguments to the running instance instead of starting a new one.

Maintainers: how a release is built and published is in
[RELEASING.md](RELEASING.md#publishing-a-fork-release).
