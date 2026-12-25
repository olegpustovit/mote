# Effort so far

Written by record.js on 2026-12-25T00:13:02.825Z at commit c9a5b6a, from agentpack's usage records. The history is in usage.jsonl.
The three kinds of input have very different prices, so do not add them up. Cost is reported only for Claude models, so the total is too low.
Still in their first turn, not booked yet: mote hostile input review (Claude).

## By phase

| phase | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| engine | 6 | 735,597 | 880,522 | 99,324,135 | 728,656 | $20.60 |
| research, prototype, coordination | 18 | 258 | 700,584 | 17,827,380 | 205,726 | $15.63 |
| **total** | 24 | 735,855 | 1,581,106 | 117,151,515 | 934,382 | $36.23 |

## By model

| model | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
|  | 1 | 0 | 0 | 0 | 0 | not reported |
| gpt-6.2-sol | 3 | 735,031 | 0 | 39,386,674 | 300,129 | not reported |
| claude-sonnet-5-6 | 2 | 566 | 880,522 | 59,937,461 | 428,527 | $20.60 |
| claude-opus-5-6 | 18 | 258 | 700,584 | 17,827,380 | 205,726 | $15.63 |
| **total** | 24 | 735,855 | 1,581,106 | 117,151,515 | 934,382 | $36.23 |

Working time, all chats in the project's folders: claude-opus-5-6 37 min, claude-sonnet-5-6 12 min, gpt-6.2-sol 90 min,  0 min. Chats run in parallel, so this is more than the clock time.

## By chat

| name | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| mote hostile input review | 1 | 0 | 0 | 0 | 0 | not reported |
| mote core: second round | 1 | 336,785 | 0 | 16,783,875 | 132,640 | not reported |
| mote-pg: PostgreSQL client | 1 | 156,545 | 0 | 9,866,992 | 90,774 | not reported |
| mote-mcp and mote-auth | 1 | 324 | 496,366 | 31,673,695 | 200,788 | $7.33 |
| mote CLI and app template | 1 | 242 | 384,156 | 28,263,766 | 227,739 | $13.27 |
| mote core: memory, speed, builds | 1 | 241,701 | 0 | 12,735,807 | 76,715 | not reported |
| Lean Rust web stack proposal | 18 | 258 | 700,584 | 17,827,380 | 205,726 | $15.63 |
| **total** | 24 | 735,855 | 1,581,106 | 117,151,515 | 934,382 | $36.23 |
