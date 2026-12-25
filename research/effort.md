# Effort so far

Written by record.js on 2026-12-25T02:24:47.290Z at commit 60b194e, from agentpack's usage records. The history is in usage.jsonl.
The three kinds of input have very different prices, so do not add them up. Cost is reported only for Claude models, so the total is too low.

## By phase

| phase | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| engine | 13 | 988,320 | 2,998,052 | 222,757,978 | 1,767,517 | $60.62 |
| research, prototype, coordination | 34 | 468 | 928,777 | 35,813,010 | 275,658 | $23.82 |
| **total** | 47 | 988,788 | 3,926,829 | 258,570,988 | 2,043,175 | $84.44 |

## By model

| model | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| claude-opus-5-6 | 36 | 1,024 | 2,141,776 | 93,334,399 | 756,544 | $55.78 |
|  | 1 | 0 | 0 | 0 | 0 | not reported |
| gpt-6.2-sol | 5 | 986,672 | 0 | 53,879,007 | 416,376 | not reported |
| claude-sonnet-5-6 | 5 | 1,092 | 1,785,053 | 111,357,582 | 870,255 | $28.65 |
| **total** | 47 | 988,788 | 3,926,829 | 258,570,988 | 2,043,175 | $84.44 |

Working time, all chats in the project's folders: claude-opus-5-6 234 min, claude-sonnet-5-6 44 min, gpt-6.2-sol 131 min,  0 min. Chats run in parallel, so this is more than the clock time.

## By chat

| name | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| mote streaming uploads and downloads | 1 | 306 | 604,420 | 28,322,813 | 264,720 | $16.01 |
| mote hostile input review (Claude) | 1 | 250 | 608,579 | 29,198,576 | 216,166 | $15.95 |
| mote hostile input review | 1 | 0 | 0 | 0 | 0 | not reported |
| mote core: second round | 3 | 588,426 | 0 | 31,276,208 | 248,887 | not reported |
| mote-pg: PostgreSQL client | 1 | 156,545 | 0 | 9,866,992 | 90,774 | not reported |
| mote-mcp and mote-auth | 2 | 420 | 695,904 | 43,231,251 | 303,977 | $10.70 |
| mote CLI and app template | 3 | 672 | 1,089,149 | 68,126,331 | 566,278 | $17.95 |
| mote core: memory, speed, builds | 1 | 241,701 | 0 | 12,735,807 | 76,715 | not reported |
| Lean Rust web stack proposal | 34 | 468 | 928,777 | 35,813,010 | 275,658 | $23.82 |
| **total** | 47 | 988,788 | 3,926,829 | 258,570,988 | 2,043,175 | $84.44 |
