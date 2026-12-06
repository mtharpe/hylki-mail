# Custom build (mtharpe)

Branch `main` combines upstream Hylki with the fork's per-account Chrome profile
routing, host-timezone handling, security/stability fixes, and opt-in MCP support.
Each account can name a Chrome profile ("Open links in", in its settings); links
open through the host's optional `x-chrome-account:` handler (mtharpe/chrome-profile-router;
see [Chrome profiles](../../docs/CHROME-PROFILES.md)). Without it, links use the default browser.
See [MCP setup](../../docs/MCP.md) for AI agent access (upstream **Settings → MCP**).

Build and install (host):

```sh
tools/cargo-sources.py                                  # cargo-sources.json from Cargo.lock
B=~/.cache/hylki-build; mkdir -p $B
tools/local-manifest.sh $B/io.github.mtharpe.Hylki.local.yml   # build this checkout
cp tools/custom/build.sh $B/ && $B/build.sh             # into $B/repo
flatpak remote-add --user --if-not-exists --no-gpg-verify hylki-custom file://$B/repo
flatpak install --user --reinstall hylki-custom io.github.mtharpe.Hylki//master
flatpak make-current --user io.github.mtharpe.Hylki master     # back: ... make-current ... stable
```

`tools/custom/update.sh` merges new stable upstream releases into `main`, then
builds and installs a snapshot. It preserves published fork history rather than
rebasing it. Conflicts abort the merge and leave the installed application alone.
The weekly `update-hylki-custom.timer` can continue invoking this script.
A reviewed upstream sync follows [the upstream merge checklist](../../docs/UPSTREAM-MERGE.md),
including its cache schema check.

The updater requires `main` to be checked out with no staged, unstaged, or
untracked changes, including for `--force` and failed-build retries. It refuses to
switch away from other work or install local edits. Builds use a temporary
snapshot of the verified commit, so edits and branch switches during a build
cannot change the installed sources. The snapshot is removed on exit.

Both the upstream release (`~/.cache/hylki-build/INSTALLED`) and the exact fork
commit (`INSTALLED_COMMIT` beside it) are recorded after installation succeeds.
New fork commits rebuild even if the upstream version is unchanged. Installations
with only the older release marker rebuild once to establish the commit marker.
Failures show a desktop notification and are retried on the next run.

After committing changes and checking out `main`, run `tools/custom/update.sh`
to build and install the combined version. Fully quit Mail from its menu and
reopen it afterward; closing the window leaves it running in the background.

Run `python3 tools/custom/test_update.py` to check updater behavior with disposable local
repositories and fake build/install commands. It does not update the real application.
