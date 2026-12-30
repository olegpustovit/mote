# Mote v0.5 release scoreboard

The candidate is released mote v0.4.2. The release baseline is v0.3.2. Both release comparisons and the Tokio comparison use clean x86_64 GNU/glibc artifacts. Their SHA-256 digests, exact revisions, commands and samples are in the raw logs. See the [benchmark method](../../bench/compare/v05.md) for reproduction with a later locked commit.

## Tagged releases

Five alternating pairs use a single mote loop, 128 HTTP connections and a PostgreSQL pool cap of 16. Rates and latency are medians. Parentheses give the minimum and maximum across the five samples. PostgreSQL uses the same analyzed fixture and read and list plans on both sides.

| Route | v0.3.2 requests/s | v0.4.2 requests/s | v0.3.2 p50 / p99 (µs) | v0.4.2 p50 / p99 (µs) |
| --- | ---: | ---: | ---: | ---: |
| Health | 287,882 (285,906–290,035) | 288,556 (282,076–292,633) | 444.3 / 469.8 | 442.8 / 471.3 |
| Read | 123,928 (123,384–125,310) | 123,430 (122,309–123,650) | 1,031.8 / 1,064.3 | 1,037.1 / 1,073.1 |
| List | 98,852 (97,676–99,662) | 98,358 (96,646–99,112) | 1,290.7 / 1,353.7 | 1,299.3 / 1,338.5 |
| Write | 5,103 (5,048–5,752) | 5,166 (5,039–5,846) | 24,989.5 / 34,705.8 | 24,744.9 / 34,570.2 |

| Notes dev build | v0.3.2 median (range), ms | v0.4.2 median (range), ms | Median change |
| --- | ---: | ---: | ---: |
| Clean | 1,093.5 (1,072.2–1,113.9) | 1,401.6 (1,353.6–1,418.7) | +308.1 ms, +28.2% |
| Edit | 132.9 (107.4–141.6) | 168.2 (127.3–187.1) | +35.3 ms, +26.6% |

The tagged server artifact grew from 866,328 to 990,032 bytes in this fixture. Read and list medians both fell by about 0.5%. Health rose by 0.2%, and the write median rose by 1.2% with substantially more variation. The median app retired 12,752 → 12,965 user-mode instructions per read. PostgreSQL stayed about 199,000 on each version. The clean build regressed in all five pairs. The edit medians also show a regression, with overlapping ranges. No production setting was changed.

[Raw tagged release and build samples](20261228T020501Z-4b026c5-scoreboard-v05-tagged-releases.txt)

## Isolated pool sweep

The sweep has **160 of 160** accepted workload groups and **160 of 160** accepted 60-second memory snapshots. The CSV includes every planned cell, its sample count, all four endpoints, latency, CPU, instructions, memory and the observed throughput limits. The 60-second values come from separate replays of the same workload groups. The run kept disturbed attempts and used only accepted samples for the medians.

Read requests/s by total pool cap. Values are medians, with counts and ranges in the CSV.

| Pool | Mote 1 loop | Mote 2 loops | Mote 4 loops | Mote 8 loops | Tokio 1 worker | Tokio default |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 2 | 81,170 | 75,316 | 79,640 | 79,732 | 47,870 | 44,208 |
| 4 | 122,026 | 112,511 | 123,809 | 133,882 | 62,199 | 82,350 |
| 8 | 122,852 | 121,170 | 135,364 | 175,758 | 63,139 | 131,024 |
| 16 | 122,651 | 146,992 | 187,730 | 231,339 | 63,006 | 166,452 |

At pool 16, mote on one loop read 122,651 requests/s versus 63,006 on single-worker Tokio. Mote on eight loops read 231,339 requests/s versus 166,452 on default Tokio. The eight-loop pair spent 13.7 / 24.2 µs of app process CPU and 23.1 / 29.3 µs of PostgreSQL process CPU per read. It used 18,750 / 46,464 app instructions and 198,814 / 200,964 PostgreSQL instructions per read. Including interrupts, the respective app CPU reservations used 20.0 / 33.9 µs per read. The database reservation saturated on all five eight-loop mote read and list samples at pool 16. The client peaked at 8.55 of ten reserved CPU equivalents on health.

Mote lost several comparisons. At pool 2, its eight-loop read median was 79,732 requests/s versus 81,170 on one loop, and its eight-loop write rate was 704 requests/s versus 728 on default Tokio. At pool 16, single-worker Tokio wrote 5,373 requests/s versus 5,063 on one-loop mote, with lower p99 (33.51 / 34.31 ms). In the eight-loop/default pair at that pool, mote won the write rate (5,240 / 5,068 requests/s). Its process used less CPU per write (72.9 / 101.6 µs). The figure for the app's reserved cores including interrupts (127.0 / 67.6 µs) does not rank writes: it comes from `/proc/stat` ticks, and for Tokio it is below the process's own time, which cannot be. The raw values stay in the CSV.

Mote's pool-16 one-loop idle, read-load and 10-second private memory medians were 176, 1,752 and 620 KiB. Single-worker Tokio used 432, 6,346 and 6,986 KiB. Eight-loop mote used 816, 2,596 and 1,492 KiB against 726, 10,914 and 12,300 KiB for default Tokio. The eight-loop idle median was 90 KiB higher. The 10- and 60-second readings follow the four-route sequence. The CSV separates their sample counts.

Both apps used the same PostgreSQL configuration and total cap in each pair. The runner verified 1,200 newly seen PostgreSQL descendants across the sweep, with no affinity deviations in accepted rows. Health, read and list reply digests matched byte for byte. The generated UUIDv7 and timestamp were validated and masked for the write comparison, and the complete unmasked response matched the subsequent read back.

Private memory 60 seconds after the last route, medians in KiB.

| Pool | Mote 1 loop | Mote 2 loops | Mote 4 loops | Mote 8 loops | Tokio 1 worker | Tokio default |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 2 | 884 | 344 | 392 | 1,392 | 6,502 | 15,640 |
| 4 | 280 | 348 | 472 | 1,512 | 6,706 | 13,336 |
| 8 | 312 | 324 | 480 | 1,380 | 6,774 | 14,914 |
| 16 | 376 | 400 | 464 | 1,424 | 6,964 | 12,056 |

All 160 readings started within half a millisecond of the 60-second mark. No PostgreSQL connections remained at those readings.

[Raw isolated samples and replays](20261228T020500Z-4b026c5-scoreboard-v05-isolated-pools.txt) · [All scoreboard metrics and coverage](scoreboard-v05.csv)

## Whole-processor control, mixed cores

This control has one sample per app and pool cap 16. Both apps can use CPUs 0–23. The app shares that set with PostgreSQL on performance CPUs 8–13 and the load client on CPUs 14–23. An isolated 24-loop or 24-worker row is unavailable. The matched rows use eight dedicated performance CPUs so all three roles can have separate masks.

| Route | Mote requests/s | Tokio requests/s | Mote p50 / p99 (µs) | Tokio p50 / p99 (µs) | Mote / Tokio app CPU µs per request | Mote / Tokio app instructions per request |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Health | 1,541,382 | 900,301 | 63.7 / 328.8 | 102.6 / 616.4 | 3.74 / 7.19 | 12,243 / 28,696 |
| Read | 186,562 | 158,584 | 678.2 / 864.3 | 793.6 / 1,153.3 | 28.65 / 29.08 | 40,180 / 90,317 |
| List | 172,830 | 128,355 | 733.5 / 893.4 | 983.1 / 1,294.2 | 31.66 / 45.08 | 115,521 / 329,038 |
| Write | 5,095 | 4,926 | 25,174.6 / 33,534.3 | 25,656.5 / 35,574.6 | 150.81 / 131.65 | 54,684 / 102,191 |

Mote grew to 12 loops during health and to 24 for the database routes. Tokio used 24 workers. Mote used less app CPU time on health, read and list. Its write used more app CPU time even though it retired fewer instructions. PostgreSQL used 23.73 / 30.07 µs and 198,869 / 200,958 instructions per read for mote and Tokio, respectively. Shared affinity and different worker placement make these diagnostic results separate from the isolated comparison.

[Raw mixed-core samples](20261228T020507Z-4b026c5-scoreboard-v05-mixed-cores.txt)

## Load generator controls

App CPUs 0–7, PostgreSQL CPUs 8–13, and the load client's CPUs 14–23 use separate physical cores. The app and all PostgreSQL processes get performance cores. The load client gets one performance core plus eight efficiency cores. Each role's affinity is checked under load. New PostgreSQL backends inherit the postmaster's mask and are checked while alive.

Under this placement, the control changed from eight to ten client workers. Read and list rates changed by at most 1%. Health increased by 4.9% for mote and 7.7% for Tokio. A second control from ten to fourteen client workers left health flat to lower on both sides. The highest health run used 8.49 of the ten reserved CPU equivalents including interrupts. These observations support using ten client workers. The raw samples record the application, PostgreSQL and client CPU used by each route.

[Raw eight-versus-ten control](20261228T021800Z-4b026c5-scoreboard-v05-client-capacity.txt) · [Raw ten-versus-fourteen health control](20261228T023002Z-4b026c5-scoreboard-v05-health-client-capacity.txt)
