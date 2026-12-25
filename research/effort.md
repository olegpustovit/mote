# Effort so far

Written by record.js on 2026-12-25T04:00:01.324Z at commit e25b4c0, from agentpack's usage records. The history is in usage.jsonl.
The three kinds of input have very different prices, so do not add them up. Cost is reported only for Claude models, so the total is too low.

## By phase

| phase | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| engine | 16 | 988,872 | 4,071,483 | 281,444,250 | 2,094,343 | $83.22 |
| research, prototype, coordination | 38 | 540 | 1,018,086 | 41,117,238 | 310,890 | $26.47 |
| **total** | 54 | 989,412 | 5,089,569 | 322,561,488 | 2,405,233 | $109.69 |

## By model

| model | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| claude-opus-5-6 | 42 | 1,444 | 2,848,757 | 136,975,245 | 1,002,001 | $75.85 |
|  | 1 | 0 | 0 | 0 | 0 | not reported |
| gpt-6.2-sol | 5 | 986,672 | 0 | 53,879,007 | 416,376 | not reported |
| claude-sonnet-5-6 | 6 | 1,296 | 2,240,812 | 131,707,236 | 986,856 | $33.84 |
| **total** | 54 | 989,412 | 5,089,569 | 322,561,488 | 2,405,233 | $109.69 |

Working time, all chats in the project's folders: claude-opus-5-6 324 min, claude-sonnet-5-6 78 min, gpt-6.2-sol 131 min,  0 min. Chats run in parallel, so this is more than the clock time.

## By chat

| name | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| mote streaming uploads and downloads | 2 | 372 | 698,867 | 38,654,742 | 308,339 | $19.78 |
| mote hostile input review (Claude) | 2 | 532 | 1,131,804 | 57,203,265 | 382,772 | $29.61 |
| mote hostile input review | 1 | 0 | 0 | 0 | 0 | not reported |
| mote core: second round | 3 | 588,426 | 0 | 31,276,208 | 248,887 | not reported |
| mote-pg: PostgreSQL client | 1 | 156,545 | 0 | 9,866,992 | 90,774 | not reported |
| mote-mcp and mote-auth | 2 | 420 | 695,904 | 43,231,251 | 303,977 | $10.70 |
| mote CLI and app template | 4 | 876 | 1,544,908 | 88,475,985 | 682,879 | $23.14 |
| mote core: memory, speed, builds | 1 | 241,701 | 0 | 12,735,807 | 76,715 | not reported |
| Lean Rust web stack proposal | 38 | 540 | 1,018,086 | 41,117,238 | 310,890 | $26.47 |
| **total** | 54 | 989,412 | 5,089,569 | 322,561,488 | 2,405,233 | $109.69 |
