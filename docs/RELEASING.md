# Release notes

What a Hylki release page says, and where each part comes from (#230).

## The shape

A release page is the version's section of [RELEASE_NOTES.md](RELEASE_NOTES.md)
and a compare link, nothing else. The same section is what the app's About
window shows. It is a list to scan, not prose to read:

```
## What's new in 1.42.0

### New features:

- Recipients from LDAP directories - (#307)
- Replies and forwards quote the message as it looks - (#295)
- Drag files onto the window - (#293)
- New mail notification sound - (#292)

### Fixes:

- messages stuck on "Loading…" - (#296)
- plain-text messages arriving empty - (#297)
- a search of all folders mixing conversations - (#317)

### Translations:

- Polish by @TomaszBojanowski
- Greek by @yioannides
```

- Three groups, in that order, each an H3 heading: `### New features:`,
  `### Fixes:`, `### Translations:`.
  Leave out a group the release has nothing for.
- One line per item: name the thing, then ` - (#issue)` where there is one.
  A feature starts with a capital; a fix is the problem it fixes, in lower
  case. How it works and why belong in [CHANGELOG.md](../CHANGELOG.md).
- No bold, no other headings inside the section, no paragraphs.
- No "What's changed" list: at the rate this repository commits, GitHub's
  generated list is the compare view again, only longer.

`tools/release-notes.sh` adds the last line, `Full changelog:` and the compare
link, from a tag that outlasts the page (see [Tags stay](#tags-stay)):

```sh
tools/release-notes.sh 1.36.0 > /tmp/notes.md
gh release create v1.36.0 --title "Hylki 1.36.0" --notes-file /tmp/notes.md ...
```

`python3 tools/check-docs.py` holds the newest section to this shape.

## Credit

An @ link on a release page is for the people whose work is in the release:
code, artwork or a translation, the handles listed in `data/CONTRIBUTORS` and
`data/TRANSLATORS`. Somebody who reported a bug or asked for a feature is named
without one ("asked for by rsx-xp"), since an @ both notifies them and reads as
authorship ([#277](https://github.com/hyprlab/hylki/issues/277)). Write the
notes that way; `tools/release-notes.sh` also strips an @ from any other handle
when it builds the page. It joins wrapped lines too, as GitHub keeps every line
break in a release body.

## Before the tag

`python3 tools/check-docs.py` has to pass: a release page, the About window and
the site all link into the documentation, so a broken link ships as a broken
link. It also catches a README that has crept past its budget, and a
contributor line the About window would silently drop.

## Tags stay

Distribution packages build from a tag's source archive,
`archive/refs/tags/vX.Y.Z.tar.gz`, so a deleted tag breaks them (#420). Every
tag of the current stable series stays. Once the next minor's first release is
out, the old series keeps only its last tag: with 1.44.0 published, 1.43.4 stays
and 1.43.0 to 1.43.3 go. A beta's tag and release page go once the next beta
supersedes them, after its release page and notes are up.

A dropped tag kills every compare link naming it, so a release page never
compares from a tag these rules drop: a beta compares from the last stable, a
stable from the last tag of the series before its own. After dropping any tag,
run `tools/check-release-links.sh --fix`, which finds the pages still naming a
tag that is gone and points them at the tag the rule picks.

## Every release gets a section

`RELEASE_NOTES.md` needs an entry for every version, betas included: the About
window renders the current release's notes from it, so a version with no
section shows an empty page. `CHANGELOG.md` is the detailed record and gets its
own entry per release as usual.

## Publishing a fork release

The fork's releases are built by `.github/workflows/release.yml`, not by the
upstream pipeline above. Installing them is covered in
[INSTALLING-FORK.md](INSTALLING-FORK.md).

1. Bump the version on `main` first: `Cargo.toml` and the `hylki` entry in
   `Cargo.lock`, a new top `<release>` in
   `data/io.github.mtharpe.Hylki.metainfo.xml`, a section in
   [RELEASE_NOTES.md](RELEASE_NOTES.md) and the Fedora spec. The workflow's
   preflight refuses a tag that is not `v` plus the `Cargo.toml` version, and
   any beta or other prerelease tag.
2. Optionally run the workflow by hand on that commit. It then builds both
   packages as run artifacts and publishes nothing, which is a dry run of the
   tag.
3. Push a signed annotated tag `v<version>` on that commit. The workflow
   builds `Hylki-x86_64.flatpak` and `Hylki-x86_64.AppImage` and attaches
   them, with `SHA256SUMS`, to a draft release.
4. Verify the tag and its target, and that the tagged run built both packages
   from that commit. Check that the release is still a draft with exactly the
   three assets. Download them into an empty directory and run
   `sha256sum --strict --check SHA256SUMS`.
5. Apply the notes with `gh release edit <tag> --notes-file <file>`, check
   them and the draft status, then publish with
   `gh release edit <tag> --draft=false --latest`.

The packages are not bit-for-bit reproducible, so a tag build's checksums
differ from a dry run of the same commit; compare the version and contents,
not the checksums.
