# Opening links in an account's Chrome profile (optional)

Each account's settings can send links from that account's mail to a
particular Chrome profile: **Open links in** → *Automatic* (the profile signed
in as the account's address), *Default browser*, or a named profile.

Hylki does not start Chrome itself. It hands the desktop a link of the
form `x-chrome-account:?account=<address>&url=<link>` (or `?profile=<dir>`),
and a separate handler registered for `x-scheme-handler/x-chrome-account`
opens it in the right profile. The handler is an opt-in extra and is not
installed with Hylki; one implementation is
[chrome-profile-router](https://github.com/mtharpe/chrome-profile-router)
(`chrome-account-open`).

## Without the handler

This is the default. When nothing is registered for `x-chrome-account:`:

- the **Open links in** row is hidden from account settings;
- every link opens in the browser chosen in Settings, or the desktop's
  default browser;
- a profile saved earlier is kept but not used, so it applies again if the
  handler is installed later.

## With the handler

Install it for your user, so that it is registered as the default handler:

```sh
gio mime x-scheme-handler/x-chrome-account chrome-account-open.desktop
```

(chrome-profile-router's `install.sh` does this.) The **Open links in** row then
appears the next time an account's settings are opened, and links route
through the handler. The check runs every time a link is opened, so no restart is needed.

Inside the Flatpak, the sandbox cannot ask GIO about host applications, so Hylki
reads the host's `~/.config/[<desktop>-]mimeapps.list`,
`~/.local/share/applications/mimeapps.list` and the `.desktop` files in
`~/.local/share/applications` (the Flatpak already has read-only home access).
A handler counts only if its `.desktop` file is installed there and declares
the scheme, and no `[Removed Associations]` entry drops it. A `gio mime`
default left behind after uninstalling the handler is ignored. A handler
installed system-wide is not visible from the sandbox, so in the Flatpak it
should be installed for the user, as `install.sh` does.

If a routed link fails, or the desktop offers an app chooser for it and the
chooser is dismissed, the original link opens in the default browser.
