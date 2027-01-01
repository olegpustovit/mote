# Mote 0.7.2 release qualification

Compared with 0.7.1 (59e0b40) in ABBA order. Candidate 44bb32e; commits after it only add records.

| Check | 0.7.1 | 0.7.2 |
| --- | ---: | ---: |
| [Workspace cases](20270101T210746Z-44bb32e-release-checks.txt), default / all features | | 476 / 483, all pass |
| Strict Clippy, default and all features | | clean |
| [Full torture](20270101T210804Z-44bb32e-release-torture.txt), static build | | 113 of 113 |
| [Default static musl binary](20270101T210759Z-44bb32e-release-static.txt), bytes | 1,005,512 | 1,005,672 |
| Read-only layout, bytes | 1,008,328 | 1,008,360 |
| [Allocations](20270101T211808Z-44bb32e-release-count.txt) per health, single read, list | 0 / 0 / 0 | 0 / 0 / 0 |
| [User instructions](20270101T211452Z-44bb32e-release-reads-instructions.txt) per health request, all four runs | 7,669 | 7,669 |
| Per single read, range of four | 16,348-16,351 | 16,347-16,351 |
| Per list, range of four | 87,773-87,800 | 87,774-87,789 |
| [Private memory per live client](20270101T211630Z-44bb32e-release-live-pairs.txt), two runs, KB | 0.864, 0.864 | 0.864, 0.864 |
| [Unreclaimable per idle app](20270101T211811Z-44bb32e-release-density-ro.txt), 40 apps, read-only layout, two runs, KB | 145.1, 145.2 | 144.1, 144.2 |
| [Clean dev build](20270101T211923Z-44bb32e-release-build-pairs.txt), two runs, ms | 1,478, 1,482 | 1,481, 1,461 |
| Edit rebuild, range of ten, ms | 95-101 | 96-100 |

[Stock speed.sh](20270101T211137Z-44bb32e-release-speed-abba.txt) cleared every floor in all four runs. Both versions miss the 1 s clean dev build and the 137 KB idle target.

Notes does not use mote-tls, so these runs say nothing about the TLS memory change. Its effect was measured with Mail on the lane, one run each: [before](20270101T203551Z-37e811c-mail-bench.txt), [after](20270101T203551Z-cc4fea7-mail-bench.txt).

The gate ran first on 160fb9a. Aquifer's unknown_tool and cache_time came in after it, so everything ran again on 44bb32e. The instruction log of 160fb9a is empty because the script had a broken pattern.
