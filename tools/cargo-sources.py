#!/usr/bin/env python3
"""Write cargo-sources.json (the Flatpak build's offline crate sources) from Cargo.lock.

Covers crates.io packages, which is every dependency Hylki has; refuses anything else so a new
git dependency can't be silently left out. Each crate becomes an archive (static.crates.io, the
Cargo.lock checksum as its sha256) unpacked into cargo/vendor/<name>-<version> with the
.cargo-checksum.json Cargo expects, plus a cargo config that points crates.io at that directory.

  tools/cargo-sources.py [Cargo.lock] [cargo-sources.json]
"""
import json
import sys
import tomllib

REGISTRY = 'registry+https://github.com/rust-lang/crates.io-index'

lock_path = sys.argv[1] if len(sys.argv) > 1 else 'Cargo.lock'
out_path = sys.argv[2] if len(sys.argv) > 2 else 'cargo-sources.json'

with open(lock_path, 'rb') as f:
    lock = tomllib.load(f)

sources = []
for pkg in lock.get('package', []):
    source = pkg.get('source')
    if source is None:
        continue  # the workspace's own crates
    if source != REGISTRY:
        sys.exit(f'{pkg["name"]} {pkg["version"]}: unsupported source {source}')
    name, version, checksum = pkg['name'], pkg['version'], pkg['checksum']
    dest = f'cargo/vendor/{name}-{version}'
    sources.append({
        'type': 'archive',
        'archive-type': 'tar-gzip',
        'url': f'https://static.crates.io/crates/{name}/{name}-{version}.crate',
        'sha256': checksum,
        'dest': dest,
    })
    sources.append({
        'type': 'inline',
        'contents': json.dumps({'package': checksum, 'files': {}}),
        'dest': dest,
        'dest-filename': '.cargo-checksum.json',
    })

sources.append({
    'type': 'inline',
    'contents': '[source.vendored-sources]\ndirectory = "cargo/vendor"\n\n'
                '[source.crates-io]\nreplace-with = "vendored-sources"\n',
    'dest': 'cargo',
    'dest-filename': 'config',
})

with open(out_path, 'w') as f:
    json.dump(sources, f, indent=4)
print(f'{out_path}: {len(sources)} sources for {len(sources) // 2} crates')
