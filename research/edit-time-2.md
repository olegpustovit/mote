# Dev edit follow-ups

## Linux source watcher

Measured against the Fedora Rust 1.100.1 build at e081479. Each save-to-answer cell is the median of ten atomic replacements spread across the poll interval. Each idle figure is the median of five 2.2-second samples of the CLI's voluntary context switches. The app and Vite run separately and are outside the idle count.

| App | 100 ms polling, ms | inotify with 30 ms debounce, ms | inotify with 10 ms debounce, ms |
| --- | ---: | ---: | ---: |
| Starter with Vite | 313.70 | 282.19 | 250.22 |
| Notes | 266.17 | 221.61 | 194.17 |

Idle wakeups for both apps fell from 9.998 to 0.454 per second. The stripped native release CLI grew from 2,159,792 to 2,166,912 bytes with the watcher and its documentation.

The watch descriptors follow the directories visited by the stat scan. Every wake leads to a full scan, including queue overflow. The normal safety scan runs every two seconds. A failed watch falls back to the 100 ms interval. If the kernel cannot report child exits with pidfds, the loop uses that shorter interval as well.

The write test created a Rust module in two pieces with a 28 ms pause. Across ten saves at each setting, Cargo started with an incomplete file six times at 10 ms and zero times at 30 ms. The compiler saw the completed file in all trials. Kept the 30 ms quiet period because a faster compile could encounter the partial file. Directory notifications and stat snapshots cannot tell how long a writer may pause.

Raw logs are in the edit-time-2 watch entries under [bench](bench/).

## Dev linker

LLD is used only when Cargo links the development app. Fedora can use the system LLD through its compiler driver. The official x86-64 musl toolchain uses bundled rust-lld with one thread. In the musl starter's ten alternating incremental builds, the median Cargo time fell from 274.02 to 206.53 ms. The dev ELF grew from 2,489,488 to 2,557,744 bytes. On Fedora, the starter's LLD-linked dev ELF grew from 2,338,096 to 2,405,792 bytes.

On Fedora, the final starter comparison moved from 274.28 to 210.37 ms from save to answer. The first wrapper trial also ran on Notes, whose workspace already configures a linker. Its medians were 217.20 and 230.50 ms. The final implementation detects that setting before starting Cargo and skips the wrapper. Over twenty saves in each mode with the order reversed halfway through, Notes measured 227.36 and 222.86 ms.

Switching from the wrapper to plain Cargo and back compiled zero crates on unchanged builds on both toolchains. Across the unchanged samples, Fedora's medians were 38.10 ms with plain Cargo and 47.55 ms with the wrapper. Musl's were 75.93 and 78.75 ms. The rustc probes can run again after a switch. On Fedora, editing after a switch rebuilt only the app. A fresh binary left by Cargo is reused until the app needs a new link.

The native smoke test covered unavailable LLD, an LLD that passes detection but fails at link time, and an explicitly configured linker. Only the explicit linker ran in the last case. The failing LLD's output stayed hidden. The official musl mote dev smoke test used the host's rustfmt for SQL generation because the cached image lacks that existing CLI prerequisite. The app ran with an LLD-linked binary. Fresh x86-64 musl production links through mote build --local produced byte-identical ELF files.

Raw logs are in the edit-time-2 link entries under [bench](bench/).

## Migration batching

Compared 0104f23 with e081479 using the stable x86-64 musl static release build from the official Rust toolchain. Each run alternated the order of 64 baseline and 64 candidate launches at the same path. The probe took a smaps rollup immediately after the first health response. Both variants used the same already migrated database and a single serving loop.

| Release setting | Median PSS, KiB | Mean PSS, KiB | Median private dirty, KiB | Mean private dirty, KiB |
| --- | ---: | ---: | ---: | ---: |
| Size (s), first run | 732 → 732 | 730.625 → 730.3125 | 76 → 76 | 74.625 → 74.3125 |
| Size (s), second run | 732 → 730 | 730.5625 → 730 | 76 → 74 | 74.5625 → 74 |
| Speed (3) | 808 → 810 | 810 → 810.0625 | 72 → 74 | 74 → 74.0625 |

The size run was queued twice and both results are retained. The candidate left file-backed PSS unchanged within each setting. The opt-level 3 samples cluster on adjacent 4 KiB pages, with 34 baseline samples and 32 candidate samples in the lower group. The opt-level 3 medians and means increased, so the candidate misses the requested gate and is omitted from the branch.

Raw logs are in the edit-time-2 migration entries under [bench](bench/).
