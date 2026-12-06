# Sync and cache resource benchmark

This backend benchmark uses one disposable Dovecot IMAPS mailbox on loopback and a fresh Hylki cache per run. It measures the test process from Linux `/proc` and samples the database, WAL and total client state on disk. Each phase has a boundary sample even when it finishes between periodic samples.

## Run

From the repository root on a Linux host with Python 3, Podman and the `claude` distrobox from the project's build-toolchain instructions:

```bash
git fetch origin main
python3 tools/sync-resource-benchmark/run.py "$PWD/../sync-resource-results" \
  --ref 3228ddfb326bad5cb700bc9caade6d5ffd17d87d
```

Choose a new output directory. Omit `--ref` to exercise the fetched `origin/main`. The runner creates a detached worktree and a private Cargo target inside its temporary directory. Use `--target-dir` to reuse a target reserved for this benchmark. Cargo runs offline inside the distrobox and needs the pinned source's dependencies already available there. The container build uses Ubuntu package repositories to install Dovecot and OpenSSL.

The runner records actual commands on stdout, then saves a CSV, probe log and fixture metadata per run. It removes the container and its synthetic mailbox after each repeat, then removes the tagged fixture image, detached worktree and temporary client state. Podman may keep intermediate image layers. A caller-supplied private target directory stays available for reuse.

## Workload

- Each run seeds 1,250 synthetic INBOX messages and 50 attachments of 256 KiB each. The oldest and newest messages are split evenly between 2020 and 2025. The harness uses a synthetic login, a disposable certificate and isolated home and XDG directories.
- The empty-cache IMAP sync opens the database and lists the first 200 summaries. Summary backfill drives the real queue to 1,250. An attachment prefetch phase downloads all 50 files by feeding the real queue 25-message windows.
- Twenty warm, no-change syncs run with 125 ms between calls. Every sync verifies the full message count, stable attachment bytes and an empty attachment queue.
- The harness inserts 1,200 legacy bodies without FTS rows. The startup probe’s `probe.rs::index_bodies` reimplements the application batch loop through `Cache::index_missing_bodies`; it does not call `prepare_text_search` itself. It uses the same read-only opener, 100-row batch and 20 ms pause. On a read-only failure it measures a writable control against the same rows and verifies the search hits.
- Retention removes downloaded mail older than 2022-01-01 UTC and verifies that half the bodies and attachment bytes remain, along with all 1,250 summaries. Compaction and database close are measured separately from deletion.

## Measurements

`user_cpu_s` and `sys_cpu_s` are cumulative process CPU seconds. `pss_kib` and `rss_kib` come from `smaps_rollup`. `threads` comes from `stat`. File sizes and allocated blocks are in bytes. `db_bytes` and `wal_bytes` are point-in-time file sizes; they do not measure cumulative bytes written or write volume. `tree_bytes` and `tree_allocated_bytes` cover regular files under the private client state directories, including SQLite sidecars. A row with `next_phase` set is the outgoing phase endpoint and the next phase's starting sample. Subtract boundary CPU totals for phase CPU use. Peaks are observed sample maxima.

The headless probe covers the IMAP and SQLite functions directly. GTK, WebKit, the cache lane, full worker scheduling, push/IDLE, remote latency, multiple accounts, encrypted caches and large-mailbox scaling are outside this fixture. Dovecot, Cargo and the sampler run in separate processes. The harness reuses the same TLS session during warm sync and leaves OS page caches in their normal state. Timings reflect the checkout's Cargo test profile and the load on this host.
