# Effort so far

Written by record.js on 2026-12-24T23:38:06.548Z at commit 8d316c5, from agentpack's usage records. The history is in usage.jsonl.
The three kinds of input have very different prices, so do not add them up. Cost is reported only for Claude models, so the total is too low.
Still in their first turn, not booked yet: mote core: second round, mote-mcp and mote-auth.

## By phase

| phase | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| engine | 3 | 398,488 | 384,156 | 50,866,565 | 395,228 | $6.79 |
| research, prototype, coordination | 9 | 188 | 621,016 | 13,068,810 | 183,726 | $13.25 |
| **total** | 12 | 398,676 | 1,005,172 | 63,935,375 | 578,954 | $20.04 |

## By model

| model | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| gpt-6.2-sol | 2 | 398,246 | 0 | 22,602,799 | 167,489 | not reported |
| claude-sonnet-5-6 | 1 | 242 | 384,156 | 28,263,766 | 227,739 | $6.79 |
| claude-opus-5-6 | 9 | 188 | 621,016 | 13,068,810 | 183,726 | $13.25 |
| **total** | 12 | 398,676 | 1,005,172 | 63,935,375 | 578,954 | $20.04 |

Working time, all chats in the project's folders: claude-opus-5-6 33 min, claude-sonnet-5-6 10 min, gpt-6.2-sol 60 min. Chats run in parallel, so this is more than the clock time.

## By chat

| name | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| mote-pg: PostgreSQL client | 1 | 156,545 | 0 | 9,866,992 | 90,774 | not reported |
| mote CLI and app template | 1 | 242 | 384,156 | 28,263,766 | 227,739 | $6.79 |
| mote core: memory, speed, builds | 1 | 241,701 | 0 | 12,735,807 | 76,715 | not reported |
| Lean Rust web stack proposal | 9 | 188 | 621,016 | 13,068,810 | 183,726 | $13.25 |
| **total** | 12 | 398,676 | 1,005,172 | 63,935,375 | 578,954 | $20.04 |
