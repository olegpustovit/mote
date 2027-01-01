# Mote 0.7.0 release qualification

Compared with 0.6.3 (62bcbf3). Candidate 3843b59: the merged Moneybag, Mail, Foundry and Aquifer lanes, plus tests recovered from lane/release-review. Commits after it only add records.

| Check | 0.6.3 | 0.7.0 |
| --- | ---: | ---: |
| Workspace cases, default / all features | | 469 / 476, all pass |
| Strict Clippy, default and all features | | clean |
| Full torture, static build | | 113 of 113 |
| Default static musl binary, bytes | 988,552 | 1,005,512 |
| Read-only layout, bytes | 991,944 | 1,008,328 |
| Allocations per health, single read, list | 0 / 0 / 0 | 0 / 0 / 0 |
| User instructions per health request, median of four | 7,659 | 7,669 |
| Per single read | 16,321 | 16,350 |
| Per list | 87,756 | 87,782 |
| Private memory per live client, two runs, KB | 0.864, 0.864 | 0.872, 0.864 |
| Recovered after 1,000 live clients, two runs, KB | 52, 52 | 52, 56 |
| Clean dev build, two runs, ms | 1,486, 1,414 | 1,619, 1,501 |
| Edit rebuild, range of ten, ms | 93-100 | 95-106 |

The binary grows 16,960 B (1.7%) for the configurable drain, the HTTP and MCP additions and the migration comment rule. It stays under the 1,020,000 B target. The clean dev build target of 1 s is missed by both versions.

Speed: in [stock speed.sh, ABBA](20270101T182241Z-3843b59-release-speed-abba.txt) one candidate run read 57,815 single notes/s, below the 75,000 floor, and the other 100,684. The [repeat with instruction counts](20270101T183205Z-3843b59-release-reads-instructions.txt), four runs of each, gave 86,921 to 110,351 for 0.7.0 and 83,381 to 110,346 for 0.6.3. Lists were 53,139 to 60,553 and 34,932 to 60,879. The low samples of both versions came with other work on the machine, so the first low reading is taken as noise, not proved to be. User instructions per request differ by at most 0.2%.

Idle density with the read-only layout, 40 apps and 14 s idle: [ABBA repeat](20270101T183917Z-3843b59-release-density-ro-repeat.txt). The first try measured nothing because its ports were taken.

The glibc build of both versions fails "private memory recovers after 1000 live clients leave" ([pairs](20270101T183455Z-3843b59-release-glibc-recovery.txt), interrupted in the third round): 408 and 416 KB for 0.6.3, 392 and 400 KB for 0.7.0. It is older than this release and still open. The static build, which apps ship, passes.

The two empty reads-instructions logs are runs that were interrupted. The slow new-app case was not run.
