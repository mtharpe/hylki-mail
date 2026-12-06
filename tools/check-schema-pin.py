#!/usr/bin/env python3
"""Fail when the cache gains an in-place column without a new schema version.

A cache already at SCHEMA_VERSION skips ADDED_COLUMNS when it opens
(src/cache/open.rs, `migrate`). So a column added to that list without a
version bump never reaches a cache the fork already stamped: upstream's
`folders.id` (#689) did exactly that in the 1.49.2 merge, and the fix was the
26 -> 27 bump. Upstream numbers its versions separately from the fork, so an
upstream merge can bring a column in without touching our number.

Two checks, both on the real declarations (comments stripped, exactly one of
each, anything unexpected fails):

- against the base (`--base DIR`, a checkout of the branch the change goes
  into; CI passes the pull request's base): SCHEMA_VERSION never goes down,
  and any change to the ADDED_COLUMNS list, an entry edited in place
  included, comes with a higher SCHEMA_VERSION;
- against tools/schema-pin.txt, "<SCHEMA_VERSION> <number of ADDED_COLUMNS>":
  both must match, so a schema change is always a reviewed edit to that file.

New ADDED_TABLES entries need no bump (that batch runs on every open), so
they are not checked. See docs/UPSTREAM-MERGE.md ("Cache schema").
"""

import argparse
import re
import sys
from pathlib import Path

SCHEMA = Path('src/cache/schema.rs')
OPEN = Path('src/cache/open.rs')
PIN = Path('tools/schema-pin.txt')


class Unparsable(Exception):
    """The source is not in a shape this check understands: fail closed."""


def tokens(text, name):
    """Rust tokens with comments and whitespace dropped: (kind, value).

    Kinds: 'str' (a string literal's raw body), 'int', 'ident', 'punct'.
    Good enough for constant declarations; an unterminated string or comment
    raises Unparsable rather than guessing.
    """
    out = []
    i, n = 0, len(text)
    while i < n:
        c = text[i]
        if c.isspace():
            i += 1
        elif text.startswith('//', i):
            end = text.find('\n', i)
            i = n if end < 0 else end + 1
        elif text.startswith('/*', i):
            depth, i = 1, i + 2  # Rust block comments nest.
            while depth:
                if i >= n:
                    raise Unparsable(f'{name}: unterminated block comment')
                if text.startswith('/*', i):
                    depth, i = depth + 1, i + 2
                elif text.startswith('*/', i):
                    depth, i = depth - 1, i + 2
                else:
                    i += 1
        elif m := re.compile(r'b?r(#*)"').match(text, i):
            close = '"' + m.group(1)
            end = text.find(close, m.end())
            if end < 0:
                raise Unparsable(f'{name}: unterminated raw string')
            out.append(('str', text[m.end():end]))
            i = end + len(close)
        elif c == '"' or text.startswith('b"', i):
            j = i + (2 if c == 'b' else 1)
            start = j
            while j < n and text[j] != '"':
                j += 2 if text[j] == '\\' else 1
            if j >= n:
                raise Unparsable(f'{name}: unterminated string')
            out.append(('str', text[start:j]))
            i = j + 1
        elif c == "'":
            # A char literal ('a', '\n', '\u{..}') or a lifetime ('static).
            m = re.compile(r"'(\\u\{[0-9a-fA-F]+\}|\\.|[^\\'])'").match(text, i)
            if m:
                out.append(('char', m.group(1)))
                i = m.end()
            else:
                m = re.compile(r"'[A-Za-z_]\w*").match(text, i)
                if not m:
                    raise Unparsable(f'{name}: stray quote')
                out.append(('lifetime', m.group(0)))
                i = m.end()
        elif m := re.compile(r'[A-Za-z_]\w*').match(text, i):
            out.append(('ident', m.group(0)))
            i = m.end()
        elif m := re.compile(r'[0-9][0-9_]*(?:[iu](?:8|16|32|64|128|size))?').match(text, i):
            out.append(('int', m.group(0)))
            i = m.end()
        else:
            out.append(('punct', c))
            i += 1
    return out


def declaration(toks, const, name):
    """The tokens after `const <const>`; exactly one such declaration."""
    at = [k for k in range(len(toks) - 1)
          if toks[k] == ('ident', 'const') and toks[k + 1] == ('ident', const)]
    if len(at) != 1:
        raise Unparsable(f'{name}: expected one `const {const}`, found {len(at)}')
    return toks[at[0] + 2:]


def expect(toks, pos, want, what):
    """Match `want` (a list of (kind, value), value None for any) at pos."""
    got = []
    for k, (kind, value) in enumerate(want):
        if pos + k >= len(toks) or toks[pos + k][0] != kind or (
                value is not None and toks[pos + k][1] != value):
            found = ' '.join(v for _, v in toks[pos:pos + len(want)])
            raise Unparsable(f'{what}: unexpected `{found}`')
        got.append(toks[pos + k][1])
    return got, pos + len(want)


def integer(literal, what):
    digits = re.match(r'[0-9_]+', literal).group(0).replace('_', '')
    suffix = literal[len(re.match(r'[0-9_]+', literal).group(0)):]
    if suffix not in ('', 'i64', 'usize'):
        raise Unparsable(f'{what}: unexpected literal `{literal}`')
    return int(digits)


def P(c):
    return ('punct', c)


def schema_version(text, name=str(SCHEMA)):
    toks = declaration(tokens(text, name), 'SCHEMA_VERSION', name)
    got, _ = expect(toks, 0, [P(':'), ('ident', 'i64'), P('='), ('int', None), P(';')],
                    f'{name}: SCHEMA_VERSION')
    return integer(got[3], f'{name}: SCHEMA_VERSION')


def added_columns(text, name=str(OPEN)):
    toks = declaration(tokens(text, name), 'ADDED_COLUMNS', name)
    what = f'{name}: ADDED_COLUMNS'
    _, pos = expect(toks, 0, [P(':'), P('['), P('&')], what)
    if pos < len(toks) and toks[pos] == ('lifetime', "'static"):
        pos += 1
    got, pos = expect(toks, pos, [('ident', 'str'), P(';'), ('int', None), P(']'), P('='), P('[')], what)
    declared = integer(got[2], what)
    entries = []
    while True:
        if pos < len(toks) and toks[pos] == P(']'):
            break
        got, pos = expect(toks, pos, [('str', None)], what)
        entries.append(' '.join(got[0].split()))
        if pos < len(toks) and toks[pos] == P(','):
            pos += 1
        elif not (pos < len(toks) and toks[pos] == P(']')):
            expect(toks, pos, [P(',')], what)
    expect(toks, pos, [P(']'), P(';')], what)
    if declared != len(entries):
        raise Unparsable(f'{what} declares {declared} entries but lists {len(entries)}')
    return entries


def read_pin(path):
    lines = [l.split('#', 1)[0].split() for l in path.read_text().splitlines()]
    lines = [l for l in lines if l]
    if len(lines) != 1 or len(lines[0]) != 2 or not all(v.isdigit() for v in lines[0]):
        raise Unparsable(f'{path}: expected one line "<SCHEMA_VERSION> <ADDED_COLUMNS count>"')
    return int(lines[0][0]), int(lines[0][1])


def read_tree(root):
    return (schema_version((root / SCHEMA).read_text()),
            added_columns((root / OPEN).read_text()))


def check(root, base=None, pin=None):
    """Problems found, as a list of messages; empty means it passes."""
    version, columns = read_tree(root)
    pinned = read_pin(pin or root / PIN)
    print(f'cache schema: SCHEMA_VERSION {version}, ADDED_COLUMNS {len(columns)} '
          f'(pinned: {pinned[0]}, {pinned[1]})')
    problems = []
    if base is not None:
        base_version, base_columns = read_tree(base)
        print(f'base: SCHEMA_VERSION {base_version}, ADDED_COLUMNS {len(base_columns)}')
        if version < base_version:
            problems.append(
                f'SCHEMA_VERSION went back from {base_version} to {version}; it must only '
                'grow (an upstream merge may have taken upstream\'s number).')
        elif version == base_version and columns != base_columns:
            added = len(columns) - len(base_columns)
            change = (f'gained {added} entr{"y" if added == 1 else "ies"}' if added > 0
                      else 'changed')
            problems.append(
                f'ADDED_COLUMNS {change} but SCHEMA_VERSION is still {version}. A cache '
                f'already stamped {version} skips ADDED_COLUMNS, so existing caches would '
                f'never get the change. Bump SCHEMA_VERSION in {SCHEMA} to {version + 1}, '
                f'add a "/// v{version + 1}:" line saying why, then set {PIN} to '
                f'"{version + 1} {len(columns)}". See docs/UPSTREAM-MERGE.md.')
    if pinned != (version, len(columns)):
        problems.append(
            f'{PIN} says "{pinned[0]} {pinned[1]}" but the source is at '
            f'"{version} {len(columns)}": update the pin once the new version is '
            f'documented in {SCHEMA} (docs/UPSTREAM-MERGE.md).')
    return problems


def main():
    parser = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    parser.add_argument('--root', type=Path, default=Path(__file__).resolve().parent.parent,
                        help='the checkout to check (default: this one)')
    parser.add_argument('--base', type=Path,
                        help='a checkout of the base branch to compare with')
    args = parser.parse_args()
    try:
        problems = check(args.root, args.base)
    except (Unparsable, OSError) as e:
        print(f'check-schema-pin: cannot read the schema: {e}', file=sys.stderr)
        return 2
    for p in problems:
        print(f'check-schema-pin: {p}', file=sys.stderr)
    return 1 if problems else 0


if __name__ == '__main__':
    sys.exit(main())
