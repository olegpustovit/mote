# Artifacts follow-up: test locks and release checks

Engine a8fea69; Artifacts ed74be2. App builds were exported privately with local Mote path dependencies and generated publication assets. The Artifacts checkout was not modified. PostgreSQL 18.7 used defaults (100 connections, 64 locks per transaction); test deadlines were unchanged.

One Artifacts migration transaction reached 533 pg_locks rows (532 non-fast-path, 396 relation) after migration 0022, sampled in the same transaction after each file. [Raw output](20261231T143440Z-59c6a59-ed74be2-migration-locks.txt). These counts indicate pressure, not exact shared table occupancy.

| Artifacts suite, 24 workers | Runs | Green | Median wall | Peak sampled pg_locks | Peak non-fast-path |
| --- | ---: | ---: | ---: | ---: | ---: |
| c7ddfeb, old global lock | 10 | 0 | 10.000 s | 6,964 | 6,902 |
| 59c6a59, uncapped per-schema lock | 10 | 3 | 11.822 s | 14,563 | 14,558 |
| 497b542, migration cap and batched cleanup; raw app fixtures unchanged | 11 | 6 | 10.660 s | 8,128 | 8,128 |
| a8fea69, both large raw app fixtures also capped | 12 | 0 | 15.818 s | 2,792 | 2,570 |

Only migration transactions hold slots; child servers built with the test feature are covered. Large raw DDL fixtures can share those slots through mote_pg::test::fixture. The fixture-aware app snapshot applied that API to its native and Goose fixtures. The cap is not held during test bodies. Cleanup drops leaf relations in groups of four and then drops the schema.

The first three rows alternated, but a machine interruption cut the run short. The fourth ran separately at higher shared load and is not a matched timing comparison. The uncapped runs reproduced PostgreSQL's out-of-shared-memory error. The fixture-aware runs did not and stayed below the requested 3,200-row pressure target, but they failed on test deadlines. A further fixture-aware run still timed out. The approximately 200 ms wait target was not demonstrated. The Artifacts suite is not qualified.

[Partial alternating samples](20261231T145946Z-497b542-ed74be2-lock-suite-partial.txt.gz) · [12 fixture-aware samples](20261231T150322Z-a8fea69-ed74be2-fixture-suite.txt.gz) · [Additional fixture-aware run](20261231T150442Z-a8fea69-ed74be2-fixture-suite-repeat.txt.gz).

Mote's 100-schema stress test passed with 24 workers and a peak of 2,626 non-fast-path rows in the final repeat. Another regression creates and removes a second schema while all migration slots are occupied, then kills the migrator and verifies slot release and schema reaping.

- Mote: 396 default and 402 all-feature cases passed on repeat, both strict Clippy passes, the slow DB-backed new-app check, and all 112 torture checks passed. The first run's all-feature OAuth timeout is retained. [First run](20261231T145946Z-a8fea69-final-checks-first.txt) · [Passing repeat and stress](20261231T150407Z-a8fea69-final-checks-repeat.txt) · [Torture](20261231T150442Z-a8fea69-final-torture.txt).
- Artifacts: 108 KiB idle Anonymous with publication assets (budget 256 KiB). Static binary was 9,244 KiB (budget 9,200 KiB). [Static build](20261231T150322Z-a8fea69-ed74be2-artifacts-static.txt) · [Idle](20261231T150322Z-a8fea69-ed74be2-artifacts-idle.txt).
- Rebuild: best-of-three repeat was 969.34 ms stock and 956.51 ms with the Mote lld wrapper, under 1,000 ms. The initial busy run missed that threshold with both linkers. [First run](20261231T150322Z-a8fea69-ed74be2-artifacts-rebuild.txt) · [Repeat](20261231T150407Z-a8fea69-ed74be2-artifacts-rebuild-repeat.txt).
- Notes throughput remains qualified only for the one completed quiet pair; reverse order did not finish. See [the instruction-count report](artifacts-followup-instructions.md).
