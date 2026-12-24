# Milestones

Budgets as measured by the scripts in `bench/`. Empty means not measured at that point. Baseline is the stack of the older `build-rust-stack` skill (Tokio, axum, sqlx) running the same notes app.

| Date (UTC) | Commit | Step | Idle/app | Waiting conn. | Live client | Clean dev build | Edit | Crates | Static binary | Health / read / list rps |
| --- | --- | --- | --: | --: | --: | --: | --: | --: | --: | --- |
| 2026-12-24 | – | Baseline: Tokio, axum, sqlx | 3,226 KB | | | 49 s | 0.95 s | 205 | 5.9 MB | |
| 2026-12-24 | – | Slim baseline: Tokio, hyper | 249 KB | | | 13 s | 0.41 s | 71 | 1.5 MB | |
| 2026-12-24 | b560461 | Own engine, prototype | 143 KB | 2.8 KB | 3.4 KB | 3.6 s | 0.19 s | 32 | 869 KB | 158k / 78k / 42k |
| 2026-12-24 | ca2141d | Own PostgreSQL client | 148 KB | 2.9 KB | | 1.6 s | 0.15 s | 5 | 738 KB | 210k / 103k / 55k |
| 2026-12-24 | d592fd2 | Core, first round (without the PostgreSQL work) | 142 KB | 0.46 KB | 0.33 KB | 2.0 s | 0.10 s (lld) | 33 | 828 KB | 192k / 94k / 48k |
| 2026-12-24 | 62d630b | mote command and app template (new app, not notes) | 72 KB private | | | | 0.19 s | | 701 KB | |

## Faults found on the way

- Prototype: a client that left did not stop the relay to the AI provider. Found by the core helper, fixed in d592fd2.
- Prototype: an abandoned transaction could return to the pool. Fixed in ca2141d.
- ca2141d: a changed table left cached statements failing, and live updates sent during a reconnect were lost. Found in review, fixed in 383e87b.
- d592fd2: two engines in one process could wake each other's tasks, so `cargo test` could hang. Found while merging.
- 62d630b: the UI answered 406 to clients that do not offer brotli. Found in review.
