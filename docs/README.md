# Hylki documentation

- **[FEATURES.md](FEATURES.md):** everything the app does.
- **[DOCUMENTATION.md](DOCUMENTATION.md):** setting up accounts and OAuth,
  cloud attachments, writing in Markdown or HTML, OpenPGP, the GNOME Files
  entry, and what Hylki keeps on disk.
- **[MCP.md](MCP.md):** what changed for AI agent access when the fork moved to upstream MCP.
- **[KEYBOARD_SHORTCUTS.md](KEYBOARD_SHORTCUTS.md):** the single-key scheme.
- **[INSTALLING-FORK.md](INSTALLING-FORK.md):** downloading, verifying,
  updating and removing this fork's Flatpak and AppImage.
- **[INSTALLING.md](INSTALLING.md):** upstream Hylki's packages and
  repositories, plus its beta channel.
- **[BUILDING.md](BUILDING.md):** building from source.
- **[CONTRIBUTING.md](CONTRIBUTING.md):** how to help.
- **[CREDITS.md](CREDITS.md):** who has.
- **[MANIFESTO.md](MANIFESTO.md):** what the project is for.
- **[RELEASING.md](RELEASING.md):** what a release page says.
- **[UPSTREAM-MERGE.md](UPSTREAM-MERGE.md):** the checklist for merging an
  upstream release into the fork, cache schema check included.
- **[RELEASE_NOTES.md](RELEASE_NOTES.md):** what every release brought, in
  the words the release page and About use.
- **[SECURITY.md](SECURITY.md):** reporting a vulnerability privately.
- **[LICENSE.md](LICENSE.md):** the licence and third-party notices.

Also at the top of the repository: [CHANGELOG.md](../CHANGELOG.md), and
[po/README.md](../po/README.md) for translators.

`data/repo/` holds the artwork these pages and the README use, and
`python3 tools/check-docs.py` checks that all of it still hangs together:
links, anchors, this index, and where each kind of thing belongs
([CONTRIBUTING.md](CONTRIBUTING.md#documentation)).
