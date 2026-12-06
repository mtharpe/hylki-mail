#!/usr/bin/env python3
"""Regressions for tools/check-schema-pin.py, on small throwaway trees.

Each case writes a fake src/cache/schema.rs, src/cache/open.rs and
tools/schema-pin.txt, and runs the check as CI does, with a base tree
where the case needs one.
"""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

CHECK = Path(__file__).with_name('check-schema-pin.py')

COLUMNS = [
    '"ALTER TABLE messages ADD COLUMN preview TEXT NOT NULL DEFAULT \'\'"',
    '"ALTER TABLE outbox ADD COLUMN send_at INTEGER"',
]
NEW_COLUMN = '"ALTER TABLE folders ADD COLUMN id INTEGER"'


def schema_rs(version=27, decl=None):
    decl = decl or f'pub(super) const SCHEMA_VERSION: i64 = {version};'
    return f'/// v{version}: the latest.\n{decl}\n\npub(super) const RENDER_VERSION: i64 = 22;\n'


def open_rs(columns=COLUMNS, decl=None, extra=''):
    body = ''.join(f'    // why\n    {c},\n' for c in columns)
    decl = decl or f'const ADDED_COLUMNS: [&str; {len(columns)}] = ['
    return (f'fn migrate() {{\n    for sql in ADDED_COLUMNS {{}}\n}}\n{extra}\n'
            f'/// Columns added later.\n{decl}\n{body}];\n')


class SchemaPinTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='hylki-schema-pin-')
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.base = self.tree('base', schema_rs(), open_rs(), '27 2')

    def tree(self, name, schema, open_, pin):
        root = self.tmp / name
        (root / 'src/cache').mkdir(parents=True)
        (root / 'tools').mkdir()
        (root / 'src/cache/schema.rs').write_text(schema)
        (root / 'src/cache/open.rs').write_text(open_)
        (root / 'tools/schema-pin.txt').write_text(f'# version columns\n{pin}\n')
        return root

    def run_check(self, schema=None, open_=None, pin='27 2', base=True):
        self.runs = getattr(self, 'runs', 0) + 1
        head = self.tree(f'head{self.runs}', schema or schema_rs(), open_ or open_rs(), pin)
        args = [sys.executable, str(CHECK), '--root', str(head)]
        if base:
            args += ['--base', str(self.base)]
        return subprocess.run(args, capture_output=True, text=True)

    def assertExit(self, result, code, needle=''):
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        self.assertIn(needle, result.stdout + result.stderr)

    # Base comparison (review B1).

    def test_unchanged_passes(self):
        self.assertExit(self.run_check(), 0, 'SCHEMA_VERSION 27, ADDED_COLUMNS 2')

    def test_without_base_checks_the_pin_only(self):
        self.assertExit(self.run_check(base=False), 0)
        self.assertExit(self.run_check(pin='27 3', base=False), 1, 'schema-pin.txt says')

    def test_column_and_pin_without_bump_fails(self):
        r = self.run_check(open_=open_rs(COLUMNS + [NEW_COLUMN]), pin='27 3')
        self.assertExit(r, 1, 'gained 1 entry but SCHEMA_VERSION is still 27')

    def test_column_edited_in_place_without_bump_fails(self):
        edited = [COLUMNS[0], '"ALTER TABLE outbox ADD COLUMN send_at TEXT"']
        self.assertExit(self.run_check(open_=open_rs(edited)), 1, 'changed but SCHEMA_VERSION')

    def test_column_with_bump_and_pin_passes(self):
        r = self.run_check(schema_rs(28), open_rs(COLUMNS + [NEW_COLUMN]), '28 3')
        self.assertExit(r, 0)

    def test_bump_with_stale_pin_fails(self):
        self.assertExit(self.run_check(schema_rs(28)), 1, 'schema-pin.txt says "27 2"')

    def test_version_lowered_with_pin_fails(self):
        self.assertExit(self.run_check(schema_rs(26), pin='26 2'), 1, 'went back from 27 to 26')

    def test_reformatted_entries_pass(self):
        spread = ['"ALTER TABLE messages ADD COLUMN preview\n        TEXT NOT NULL DEFAULT \'\'"',
                  COLUMNS[1]]
        self.assertExit(self.run_check(open_=open_rs(spread)), 0)

    def test_added_tables_needs_no_bump(self):
        tables = 'pub(super) const ADDED_TABLES: &str = "CREATE TABLE IF NOT EXISTS t (a);";\n'
        self.assertExit(self.run_check(schema_rs() + tables), 0)

    # Parsing (review B2, N2).

    def test_commented_out_declaration_is_ignored(self):
        schema = schema_rs(decl='/* pub(super) const SCHEMA_VERSION: i64 = 27; */\n'
                                'pub(super) const SCHEMA_VERSION: i64 =\n    28;')
        self.assertExit(self.run_check(schema), 1, 'schema-pin.txt says "27 2"')

    def test_line_commented_declaration_is_ignored(self):
        schema = schema_rs(decl='// pub(super) const SCHEMA_VERSION: i64 = 26;\n'
                                'pub(super) const SCHEMA_VERSION: i64 = 27;')
        self.assertExit(self.run_check(schema), 0)

    def test_nested_block_comment(self):
        schema = schema_rs(decl='/* outer /* const SCHEMA_VERSION: i64 = 1; */ still */\n'
                                'pub(super) const SCHEMA_VERSION: i64 = 27;')
        self.assertExit(self.run_check(schema), 0)

    def test_split_and_spaced_declaration_passes(self):
        schema = schema_rs(decl='pub(super)  const\n  SCHEMA_VERSION :i64= 27 ; // reviewed')
        open_ = open_rs(decl='const ADDED_COLUMNS : [ &\'static str ;2 ]\n= [ /* list */')
        self.assertExit(self.run_check(schema, open_), 0)

    def test_commented_out_column_does_not_count(self):
        open_ = open_rs().replace('];', '    // "ALTER TABLE x ADD COLUMN y",\n];')
        self.assertExit(self.run_check(open_=open_), 0)

    def test_block_commented_columns_array_is_ignored(self):
        stale = '/*\nconst ADDED_COLUMNS: [&str; 2] = [\n' + ',\n'.join(COLUMNS) + '\n];\n*/'
        open_ = open_rs(COLUMNS + [NEW_COLUMN], extra=stale)
        self.assertExit(self.run_check(open_=open_, pin='27 3'), 1, 'gained 1 entry')

    def test_duplicate_declaration_fails_closed(self):
        schema = schema_rs() + 'const SCHEMA_VERSION: i64 = 27;\n'
        self.assertExit(self.run_check(schema), 2, 'expected one `const SCHEMA_VERSION`, found 2')

    def test_missing_version_fails_closed(self):
        self.assertExit(self.run_check(schema_rs(decl='const VERSION: i64 = 27;')), 2,
                        'found 0')

    def test_missing_columns_fails_closed(self):
        self.assertExit(self.run_check(open_='fn migrate() {}\n'), 2, 'found 0')

    def test_computed_value_fails_closed(self):
        schema = schema_rs(decl='pub(super) const SCHEMA_VERSION: i64 = 26 + 1;')
        self.assertExit(self.run_check(schema), 2, 'unexpected')

    def test_non_literal_entry_fails_closed(self):
        open_ = open_rs([COLUMNS[0], 'concat!("ALTER TABLE a ", "ADD COLUMN b")'])
        self.assertExit(self.run_check(open_=open_), 2, 'unexpected')

    def test_declared_length_mismatch_fails_closed(self):
        open_ = open_rs(decl='const ADDED_COLUMNS: [&str; 3] = [')
        self.assertExit(self.run_check(open_=open_), 2, 'declares 3 entries but lists 2')

    def test_unterminated_comment_fails_closed(self):
        self.assertExit(self.run_check(schema_rs() + '/* never closed'), 2, 'unterminated')

    def test_bad_pin_fails_closed(self):
        self.assertExit(self.run_check(pin='27'), 2, 'expected one line')

    def test_real_tree_parses(self):
        root = CHECK.resolve().parent.parent
        r = subprocess.run([sys.executable, str(CHECK), '--root', str(root)],
                           capture_output=True, text=True)
        self.assertExit(r, 0, 'cache schema: SCHEMA_VERSION')


if __name__ == '__main__':
    unittest.main()
