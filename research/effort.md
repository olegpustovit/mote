# Effort so far

Written by record.js on 2026-12-25T11:00:17.205Z at commit b8dded0, from agentpack's usage records. The history is in usage.jsonl.
The three kinds of input have very different prices, so do not add them up. Cost is reported only for Claude models, so the total is too low.

## By phase

| phase | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| engine | 16 | 988,872 | 4,071,483 | 281,444,250 | 2,094,343 | $83.22 |
| research, prototype, coordination | 43 | 600 | 1,512,311 | 46,155,896 | 328,148 | $32.85 |
| **total** | 59 | 989,472 | 5,583,794 | 327,600,146 | 2,422,491 | $116.07 |

## By model

| model | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| claude-opus-5-6 | 47 | 1,504 | 3,342,982 | 142,013,903 | 1,019,259 | $82.24 |
|  | 1 | 0 | 0 | 0 | 0 | not reported |
| gpt-6.2-sol | 5 | 986,672 | 0 | 53,879,007 | 416,376 | not reported |
| claude-sonnet-5-6 | 6 | 1,296 | 2,240,812 | 131,707,236 | 986,856 | $33.84 |
| **total** | 59 | 989,472 | 5,583,794 | 327,600,146 | 2,422,491 | $116.07 |

Working time, all chats in the project's folders: claude-opus-5-6 327 min, claude-sonnet-5-6 78 min, gpt-6.2-sol 131 min,  0 min. Chats run in parallel, so this is more than the clock time.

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
| Lean Rust web stack proposal | 43 | 600 | 1,512,311 | 46,155,896 | 328,148 | $32.85 |
| **total** | 59 | 989,472 | 5,583,794 | 327,600,146 | 2,422,491 | $116.07 |
