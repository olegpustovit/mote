# Effort so far

Written by record.js on 2026-12-24T23:32:14.530Z at commit 418c3d8, from agentpack's usage records. The history is in usage.jsonl.
The three kinds of input have very different prices, so do not add them up. Cost is reported only for Claude models, so the total is too low.
Still in their first turn, not booked yet: mote core: second round, mote-mcp and mote-auth, mote CLI and app template.

## By phase

| phase | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| engine | 2 | 398,246 | 0 | 22,602,799 | 167,489 | not reported |
| research, prototype, coordination | 8 | 156 | 579,008 | 11,351,317 | 165,522 | $12.70 |
| **total** | 10 | 398,402 | 579,008 | 33,954,116 | 333,011 | $12.70 |

## By model

| model | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| gpt-6.2-sol | 2 | 398,246 | 0 | 22,602,799 | 167,489 | not reported |
| claude-opus-5-6 | 8 | 156 | 579,008 | 11,351,317 | 165,522 | $12.70 |
| **total** | 10 | 398,402 | 579,008 | 33,954,116 | 333,011 | $12.70 |

Working time, all chats in the project's folders: claude-opus-5-6 31 min, gpt-6.2-sol 60 min. Chats run in parallel, so this is more than the clock time.

## By chat

| name | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| mote-pg: PostgreSQL client | 1 | 156,545 | 0 | 9,866,992 | 90,774 | not reported |
| mote core: memory, speed, builds | 1 | 241,701 | 0 | 12,735,807 | 76,715 | not reported |
| Lean Rust web stack proposal | 8 | 156 | 579,008 | 11,351,317 | 165,522 | $12.70 |
| **total** | 10 | 398,402 | 579,008 | 33,954,116 | 333,011 | $12.70 |
