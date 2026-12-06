# Merging an upstream release into the fork

The fork takes upstream (`hyprlab/hylki`) by **stable tag**, one release at a
time, on its own branch and through a reviewed pull request. This page is the
checklist for that merge. The weekly watch and when to merge are in the team's
upstream watch plan; `tools/custom/update.sh` is the local updater and is not
how a sync reaches `main`.

## Checklist

1. Cut `sync/upstream-vX.Y.Z` from the fork's current `main` and run
   `git merge vX.Y.Z` on it. Keep the fork's published history: no rebase.
2. Resolve the conflicts, keeping the intent of both sides, in a few commits
   on that branch.
3. **Cache schema**: do the check below, *even when `src/cache/` merged
   without a conflict*. This is the step that silently breaks existing fork
   caches when it is skipped.
4. Run the test suite, the GTK display tests and Clippy (CI runs all three,
   plus `tools/check-schema-pin.py`).
5. Get an independent review from another provider, then open the pull
   request against `main` with the release, the conflicts and their
   resolutions in its description.

## Cache schema

A cache opened at the current `SCHEMA_VERSION` skips `ADDED_COLUMNS`
(`src/cache/open.rs`, `migrate`). A column only reaches caches that already
exist when the version moves past the number they are stamped with.

The fork and upstream number their versions **separately**. The fork is at
**v27** (`src/cache/schema.rs`); upstream was at v25 when 1.49.2 was merged.
So an upstream column can arrive without any change to the fork's number,
and every fork cache would skip it. That happened with `folders.id` (#689) in
the 1.49.2 merge, and was fixed by the 26 → 27 bump (`0323955f`), as for #14
(`72b91592`).

On every upstream merge:

1. Diff upstream's schema between the fork's last merged release and the new
   one:

   ```sh
   git diff vOLD vNEW -- src/cache/schema.rs src/cache/open.rs
   ```

   Look at `SCHEMA_VERSION`, `ADDED_COLUMNS`, `ADDED_TABLES` and the `SCHEMA`
   tables.
2. If upstream added or changed anything that only runs on an upgrade
   (`ADDED_COLUMNS`, the `SCHEMA` tables, a repair), whether or not it
   bumped its own version:
   - make sure each new column is in the fork's `ADDED_COLUMNS`;
   - **renumber**: set the fork's `SCHEMA_VERSION` to *one more than the
     fork's current number*. Never take upstream's number, never reuse a
     number the fork already shipped, and never move the version back;
   - add a `/// vN:` line above `SCHEMA_VERSION` naming the merge and what
     the bump brings in (see v26 and v27);
   - leave `RENDER_VERSION` alone unless rendering itself changed: raising
     it makes every user download their mail again;
   - if upstream added a one-time repair keyed on *its* version number
     (`repair_rows_from` in `open.rs`), map it to the fork's numbers.
3. A new table in `ADDED_TABLES` needs **no** bump: that batch runs on
   every open, so a cache already at the current version still gains it.
   Changing the layout of a table that already exists does need a bump and
   a migration.
4. Update `tools/schema-pin.txt` to the new `<SCHEMA_VERSION> <number of
   ADDED_COLUMNS>`.

`tools/check-schema-pin.py` runs in CI against the pull request's base. It
fails when `SCHEMA_VERSION` goes down, or when the `ADDED_COLUMNS` list
changes (an entry added, removed or edited in place) while `SCHEMA_VERSION`
stays the same. It also fails when either value no longer matches the pin,
so a schema change is always a reviewed edit to that file. It reads the
real declarations, comments ignored, and fails closed on anything it cannot
parse. It does not see a new column put only in a `SCHEMA` table, or a
change to `ADDED_TABLES`: step 1 above covers those.
`python3 tools/test_check_schema_pin.py` tests the check itself.
