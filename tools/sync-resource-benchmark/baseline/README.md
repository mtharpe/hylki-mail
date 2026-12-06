# Sync and cache baseline on main

Both runs on `3228ddfb326bad5cb700bc9caade6d5ffd17d87d` reproduced the startup body-index failure. The standalone startup probe’s `probe.rs::index_bodies` reimplements the application batch loop with `Cache::index_missing_bodies`; it does not call `prepare_text_search` itself. It opens a read-only cache connection and received `SQLITE_READONLY` on its first FTS write, indexing zero legacy bodies. A writable control indexed all 1,200 in both runs. In this checkout, `prepare_text_search` uses the read-only opener while retaining FTS writes; the probe corroborates that failure mode but does not invoke the application startup function directly. Bodies fetched by attachment prefetch indexed normally.

The database and WAL file sizes plateaued after the initial database increase during the 20 warm syncs per run. These point-in-time sizes do not measure cumulative bytes written or write volume. Both runs held at two threads throughout warm sync, retained all 50 cached attachments and queued zero attachment re-downloads.

## Measured phases

Entries show run 1 / run 2. CPU sums user and system time. Memory shows observed sample peaks per phase. The two series contain 505 and 600 samples respectively.

| Phase | Wall s | CPU s | PSS MiB | RSS MiB | Threads |
| --- | ---: | ---: | ---: | ---: | ---: |
| Initial sync and cache open | 0.95 / 1.39 | 0.07 / 0.08 | 65.6 / 46.7 | 68.7 / 69.0 | 2 / 2 |
| Folder summary backfill | 0.54 / 0.69 | 0.08 / 0.09 | 73.7 / 56.0 | 78.1 / 78.3 | 2 / 2 |
| Attachment prefetch | 2.95 / 5.26 | 0.43 / 0.47 | 76.2 / 59.5 | 79.2 / 79.5 | 2 / 2 |
| Twenty warm syncs | 8.90 / 11.59 | 1.15 / 1.19 | 77.6 / 78.1 | 80.6 / 81.2 | 2 / 2 |
| Startup body-index attempt | 0.015 / 0.023 | 0.00 / 0.00 | 78.7 / 70.4 | 81.9 / 82.6 | 2 / 2 |
| Writable body-index control | 0.35 / 0.49 | 0.04 / 0.03 | 80.4 / 72.1 | 83.6 / 84.2 | 3 / 3 |
| Age-based removal | 0.032 / 0.072 | 0.02 / 0.01 | 76.5 / 69.7 | 79.8 / 81.9 | 2 / 2 |
| Compaction and close | 0.048 / 0.102 | 0.03 / 0.04 | 79.5 / 71.3 | 82.8 / 83.5 | 2 / 2 |

The warm-sync database file settled at 13,824,000 bytes and the WAL file at 4,313,672 bytes in both runs; these are file sizes, not write-volume measurements. Retention removed 625 old bodies and 25 attachments, leaving 6,553,600 bytes of attachments and all 1,250 summaries. The client state tree remained at 25,359,664 logical bytes immediately after removal and shrank to 9,924,608 after compaction and database close. Observed WAL peaks during compaction were 9,568,256 and 11,882,112 bytes. The final database and filesystem-allocated client bytes were identical in both runs.

## Fixture and environment

Each fresh Dovecot 2.3.21 container served 1,250 synthetic messages and 50 attachments, totaling 20,331,626 MIME bytes. The client ran on Bazzite 45 with kernel `7.3.4-ogc8.1.fc45.x86_64`, a Ryzen 7 9800X3D with 16 logical CPUs and Btrfs. The Fedora 45 `claude` distrobox used Rust and Cargo 1.100.0 and the checkout's optimized test profile with debug information. The shared host had concurrent builds. Wall time and shared-library PSS varied between runs. CPU counters have 10 ms resolution. Short-lived resource peaks can fall between the nominal 25 ms samples. See the [workload and measurement scope](../README.md).

The unmodified main test binary compiled in the same private distrobox target and passed the documented headless suite with 1,887 passed, 61 ignored and one timezone test excluded. Each benchmark probe also passed its assertions. The benchmark treats the read-only error as a recorded result and checks the same rows through a writable control.

## Reproduce and inspect

See the [runner command](../README.md#run). The measured runs reused a private Cargo target via `--target-dir`; its host-specific path is omitted.

- Run 1 [samples](run-1.csv), [fixture metadata](run-1.json), [probe output](run-1.txt)
- Run 2 [samples](run-2.csv), [fixture metadata](run-2.json), [probe output](run-2.txt)
