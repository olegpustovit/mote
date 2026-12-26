# Effort so far

Written by record.js on 2026-12-26T19:34:27.645Z at commit 4382d01, from agentpack's usage records. The history is in usage.jsonl.
The three kinds of input have very different prices, so do not add them up. Cost is reported only for Claude models, so the total is too low.

## By phase

| phase | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| engine | 23 | 1,464,732 | 6,100,723 | 393,161,735 | 2,767,691 | $120.45 |
| research, prototype, coordination | 63 | 856 | 2,738,885 | 66,441,824 | 398,471 | $52.88 |
| **total** | 86 | 1,465,588 | 8,839,608 | 459,603,559 | 3,166,162 | $173.33 |

## By model

| model | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| claude-opus-5-6 | 71 | 2,256 | 5,925,645 | 217,449,492 | 1,419,455 | $131.34 |
|  | 1 | 0 | 0 | 0 | 0 | not reported |
| gpt-6.2-sol | 6 | 1,461,730 | 0 | 79,038,042 | 546,047 | not reported |
| claude-sonnet-5-6 | 8 | 1,602 | 2,913,963 | 163,116,025 | 1,200,660 | $41.99 |
| **total** | 86 | 1,465,588 | 8,839,608 | 459,603,559 | 3,166,162 | $173.33 |

Working time, all chats in the project's folders: claude-opus-5-6 529 min, claude-sonnet-5-6 144 min, gpt-6.2-sol 146 min,  0 min. Chats run in parallel, so this is more than the clock time.

## By chat

| name | turns | new input | cache write | cache read | output | cost |
|---|--:|--:|--:|--:|--:|--:|
| mote streaming uploads and downloads | 3 | 586 | 1,358,815 | 60,259,031 | 435,661 | $32.28 |
| mote hostile input review (Claude) | 5 | 814 | 1,827,945 | 90,748,637 | 585,323 | $46.18 |
| mote hostile input review | 1 | 0 | 0 | 0 | 0 | not reported |
| mote core: second round | 4 | 1,063,484 | 0 | 56,435,243 | 378,558 | not reported |
| mote-pg: PostgreSQL client | 1 | 156,545 | 0 | 9,866,992 | 90,774 | not reported |
| mote-mcp and mote-auth | 2 | 420 | 695,904 | 43,231,251 | 303,977 | $10.70 |
| mote CLI and app template | 6 | 1,182 | 2,218,059 | 119,884,774 | 896,683 | $31.29 |
| mote core: memory, speed, builds | 1 | 241,701 | 0 | 12,735,807 | 76,715 | not reported |
| Lean Rust web stack proposal | 63 | 856 | 2,738,885 | 66,441,824 | 398,471 | $52.88 |
| **total** | 86 | 1,465,588 | 8,839,608 | 459,603,559 | 3,166,162 | $173.33 |
