# Eight apps moved to mote 0.7.2 and deployed, 2027-01-01 UTC

Each app was deployed alone and checked before the next. Memory is the hosting platform's "memory in use", one reading each, in KB: before the deploy, right after it, and some minutes later. The first reading comes from a process that had been running for a while, so the columns do not show what the engine changed.

| App | Commit | Release | Archive, bytes | Before | Right after | Later | Tests passed |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| checklists | 9c90329 | 7 | 3,143,680 |  | 324 | 292 | 16 |
| ncal | 131ae54 | 29 | 7,229,440 | 456 | 412 | 340 | 88 |
| research-foundry | ebbf8a5 | 114 | 12,636,160 | 432 | 388 | 340 | 100 |
| moneybag | 30b4d88 | 7 | 14,970,880 | 416 | 424 | 360 | 129 |
| mail | 4adc5e3 | 13 | 7,966,720 | 548 | 544 | 516 | 133 |
| artifacts | 495523f | 34 | 9,738,240 | 576 | 480 | 428 | 88 |
| engager | 067d1a7 | 13 | 2,693,120 | 864 | 324 | 268 | 44 |
| identity | 8952832 | 8 | 4,720,640 | 348 | 384 | 300 | 175 |

No release changed a migration. Six public addresses of each app except Checklists gave the same status codes before and after; Checklists was checked after only, on three. The last 50 log lines of each app held no error or warning.

The order was wrong: the full test results in the table, and the look at what else each release contained, came after the deploys. Earlier results were unclear for some apps, and their logs were deleted before they were read.

Two test runs failed first because of their setup. Identity needs ID_TEST_DATABASE_URL. Research Foundry had 3 of 100 cases fail in a new database, when several cases created the same extension at once (duplicate key in pg_extension_name_index); two more runs on that database passed.
