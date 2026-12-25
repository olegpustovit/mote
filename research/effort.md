# Effort so far

Written by record.js on 2026-12-25T00:21:38.067Z at commit 073e633, from agentpack's usage records. The history is in usage.jsonl.
The three kinds of input have very different prices, so do not add them up. Cost is reported only for Claude models, so the total is too low.
Still in their first turn, not booked yet: mote hostile input review (Claude).

## By phase

| phase | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| engine | 7 | 735,897 | 1,363,060 | 129,485,415 | 958,642 | $22.39 |
| research, prototype, coordination | 21 | 280 | 727,650 | 19,828,004 | 215,887 | $16.95 |
| **total** | 28 | 736,177 | 2,090,710 | 149,313,419 | 1,174,529 | $39.34 |

## By model

| model | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
|  | 1 | 0 | 0 | 0 | 0 | not reported |
| gpt-6.2-sol | 3 | 735,031 | 0 | 39,386,674 | 300,129 | not reported |
| claude-sonnet-5-6 | 3 | 866 | 1,363,060 | 90,098,741 | 658,513 | $22.39 |
| claude-opus-5-6 | 21 | 280 | 727,650 | 19,828,004 | 215,887 | $16.95 |
| **total** | 28 | 736,177 | 2,090,710 | 149,313,419 | 1,174,529 | $39.34 |

Working time, all chats in the project's folders: claude-opus-5-6 39 min, claude-sonnet-5-6 19 min, gpt-6.2-sol 90 min,  0 min. Chats run in parallel, so this is more than the clock time.

## By chat

| name | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| mote hostile input review | 1 | 0 | 0 | 0 | 0 | not reported |
| mote core: second round | 1 | 336,785 | 0 | 16,783,875 | 132,640 | not reported |
| mote-pg: PostgreSQL client | 1 | 156,545 | 0 | 9,866,992 | 90,774 | not reported |
| mote-mcp and mote-auth | 1 | 324 | 496,366 | 31,673,695 | 200,788 | $7.80 |
| mote CLI and app template | 2 | 542 | 866,694 | 58,425,046 | 457,725 | $14.59 |
| mote core: memory, speed, builds | 1 | 241,701 | 0 | 12,735,807 | 76,715 | not reported |
| Lean Rust web stack proposal | 21 | 280 | 727,650 | 19,828,004 | 215,887 | $16.95 |
| **total** | 28 | 736,177 | 2,090,710 | 149,313,419 | 1,174,529 | $39.34 |
