# Research log

Question: how much better are the apps that agents build, and how much cheaper is it to build them, when the agents get a skill and a small purpose-built runtime instead of ordinary Rust?

| File | Content |
| --- | --- |
| `usage.jsonl` | A snapshot of tokens, cost and time per chat at each milestone, with the commit it belongs to |
| `effort.md` | The newest snapshot as tables |
| `milestones.md` | What changed when, with the measured budgets |
| `evals/` | The test tasks, the grader and every result, with and without the skill |
| `record.js` | Takes a snapshot |
| `bench/` | Raw output of every quoted benchmark run |

## What to keep in mind when citing this

- Building the engine is a one-time cost. Report it apart from the cost per app, with the number of apps after which it pays back.
- The engine was tuned on the `notes` app and its benchmarks. The eval tasks are different apps, written before the skill, and the grader looks at the finished program only from the outside.
- Everything ran on one shared desktop computer (i9-12900K) that was also doing other work. Memory figures are steady; request rates and build times vary by some 10 to 20 %.
- Failed attempts and regressions stay in the log.
- The prototype measurements before the first commit were made by the main chat, which also wrote the eval tasks. An independent rerun would make the result stronger.
- The engine's docs/patterns.md covers AI answer relays, signed webhooks and jobs, which the first three eval tasks also use. The tasks were written first and the patterns are ordinary needs, but this helps the runs with the skill on exactly these tasks. Later iterations need held-out tasks that no document was written for.
