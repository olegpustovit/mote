# Effort so far

Written by record.js on 2026-12-24T23:32:01.387Z at commit 236591d, from agentpack's usage records. The history is in usage.jsonl.
The three kinds of input have very different prices, so do not add them up. Cost is reported only for Claude models, so the total is too low.
Still in their first turn, not booked yet: mote core: second round, mote-mcp and mote-auth, mote CLI and app template.

## By phase

| phase | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| engine | 2 | 398246 | 0 | 22602799 | 167489 | not reported |
| research, prototype, coordination | 8 | 156 | 579008 | 11351317 | 165522 | $12.70 |
| **total** | 10 | 398402 | 579008 | 33954116 | 333011 | $12.70 |

## By model

| model | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| gpt-6.2-sol | 2 | 398246 | 0 | 22602799 | 167489 | not reported |
| claude-opus-5-6 | 8 | 156 | 579008 | 11351317 | 165522 | $12.70 |
| **total** | 10 | 398402 | 579008 | 33954116 | 333011 | $12.70 |

Working time, all chats in the project's folders: claude-opus-5-6 31 min, gpt-6.2-sol 60 min. Chats run in parallel, so this is more than the clock time.

## By chat

| name | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| mote-pg: PostgreSQL client | 1 | 156545 | 0 | 9866992 | 90774 | not reported |
| mote core: memory, speed, builds | 1 | 241701 | 0 | 12735807 | 76715 | not reported |
| Lean Rust web stack proposal | 8 | 156 | 579008 | 11351317 | 165522 | $12.70 |
| **total** | 10 | 398402 | 579008 | 33954116 | 333011 | $12.70 |
