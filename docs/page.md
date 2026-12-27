# Building and testing a page

Design on the app's own page and dev server (`mote dev` for the starter). Use invented responses in a development-only adapter or test server. Keep the routes, styles, components and browser tests when connecting the real API. Never ship a fixture endpoint in production.

## Save as you type

Run `mote ui save > ui/src/save.mjs` once and commit the module. Import it only in an editor. The command prints source. It adds no dependency or server handler. Use HTTPS or localhost (Web Locks), localStorage and one queue per signed-in account per tab.

```js
import {saveQueue} from './save.mjs'

const saves = saveQueue(account.id, ({doc, patch, base, id}, keepalive) =>
  fetch('/api/notes/' + encodeURIComponent(doc), {
    method: 'PATCH', keepalive, redirect: 'error', signal: AbortSignal.timeout(15000),
    headers: {'Content-Type': 'application/json'},
    body: JSON.stringify({user: account.id, id, patch, base}),
  }), showSaveState)

editor.oninput = () => {
  try { saves.edit(note.id, {text: editor.value}) }
  catch { warnAndOfferDownload(editor.value) }
}
// After computing a suggestion from a particular string:
saves.derive(note.id, {suggestion}, originalText)
```

* `edit(doc, patch)` journals a JSON object synchronously. Use a string document key. It coalesces consecutive flat edits in the same tab, preserving omitted fields. Nested updates may go separately. The optional fourth constructor argument sets the debounce in milliseconds (default 350).
* `derive(doc, patch, base)` is only for disposable results. A 409 discards exactly this request. A correction accepted by a person is an **edit**. Never put authored text in a conditional request. Rejecting an offline suggestion leaves newer typing queued separately.
* On startup and every live refresh apply `saves.pending(doc)` patches in order over the snapshot (JSON Merge Patch semantics). Keep a focused editor and ignore old responses, including reads started before a save. On `saved` or `stale` refetch current state. Two tabs share the journal and a send lock per document. Concurrent replacements of the same field use queue order. This does not merge simultaneous prose edits or synchronize offline devices.
* `await saves.flush(doc)` drains a document and returns false on failure. Other documents can progress. Send must return a Response and enforce a timeout. The queue retries thrown network errors, 408, 429 and 5xx with backoff up to 30 seconds, and flushes on reconnect and reload. Hidden pages request keepalive. Browsers can refuse large bodies or stop the page before delivery, so replay is essential.
* `showSaveState(doc, state, detail)` receives `saved`, `stale`, `unsaved` (HTTP status or 0), `error` (exception), `signin` (401 pauses sending), `rejected` (a refused suggestion), or `closed` (another tab signed out, null document). A definite refusal such as 403 or 422 affects just that document. A later edit is folded over the refused one under a new ID, even after reload. For a deleted document first show the unsaved text, offer a copy and await confirmation, then `await saves.discard(doc)` to forget those entries. Call `resume()` only after verifying the same account.
* `close()` stops this queue and preserves drafts. Before explicit sign-out drain edits or ask before discarding them, then `close(true)` clears this account across tabs. Clear the editor too. Neither operation retracts a request already sent. Local storage is readable by other code on the origin and can be cleared or exhausted. Handle constructor and enqueue exceptions and let the user copy their work.

### Server contract

Accept an envelope containing a unique request `id`, a JSON Merge Patch object `patch` and optionally `base`. Authenticate the session and refuse a mismatched user before any write, even on replay. Check document ownership on every query. Validate field names, types and size. Omission preserves a field, null removes an optional field, arrays replace, objects merge recursively. For typed columns see [PATCH](patterns.md#patch-and-keyset-paging).

In one mote-pg transaction claim the request with a unique key on (owner, document, request ID) and `INSERT ... ON CONFLICT DO NOTHING RETURNING`. An already committed identical request returns success without updating, notifying or checking its old base again. Bind that ID to the original payload. Keep receipts for the entire replay lifetime, including long offline periods. A lost response can otherwise replay an old value after a newer write.

For an edit update only the submitted columns. For a derived result compare **only its source fields** atomically, e.g. `UPDATE notes SET suggestion=$1 WHERE owner=$2 AND id=$3 AND text=$4 RETURNING id`. Use the submitted base text or its field revision. Never compare a whole-document sync cursor. A metadata change cannot invalidate a text correction. If the owned document exists but the base differs, roll back and return 409. Reserve 409 on conditional requests for this one case. A missing document is 404. Advance the sync revision and call `tx.notify` in the write transaction. Return 2xx only after commit, and 401 on session loss (403 only for a forbidden document), without redirecting to a login page.

Run `mote t` for state and API tests and `mote ui test` for real browser behavior.

<!-- section: tests | Set up and run browser tests for editing, reconnect and reload. -->
## Which test to run

Use `mote t [filter]` for queries, HTTP behavior and fast deterministic state-machine tests. Use `mote ui test [filter]` for browser behavior such as typing, selection, layout, reconnect and reload. Keep these out of the two-second Rust cases. Use `mote check` for the engine checks and budgets, and run page suites separately before shipping.

Wait for the matching request, rendered state or other observable result, never a fixed number of milliseconds. For example, wait for the save acknowledgement before switching accounts. A fixed delay can pass alone and race under load.

Put one case per `ui/test/*.mjs`. Prefix helpers with an underscore. The runner also skips `lib.mjs` and `run-all.mjs`. The optional substring matches filenames, including the extension. Bun runs each file in its own process from `ui/`. For the default export install playwright-core in the UI and its matching Chromium (or set CHROMIUM_PATH). The runner opens and closes a fresh browser and context for you.

```js
// ui/test/edit.mjs
import assert from 'node:assert/strict'
export default async ({page, origin}) => {
  const server = Bun.serve({hostname:'127.0.0.1', port:Number(process.env.PORT),
    fetch: () => new Response('<textarea></textarea>', {headers:{'Content-Type':'text/html'}})})
  try {
    await page.goto(origin)
    await page.fill('textarea', 'draft')
    assert.equal(await page.inputValue('textarea'), 'draft')
  } finally { server.stop(true) }
}
```

Replace that minimal response with the real page and invented data. Existing top-level scripts can own their harness instead. Close their browsers and servers in finally. Use PORT or APP_LISTEN for the suite's loopback server. Set MOTE_TEST_URL to an existing, dedicated PostgreSQL database for database-backed suites. Each gets a fresh schema via search_path in APP_DATABASE_URL, DATABASE_URL and MOTE_TEST_URL. The runner drops it on exit. Without MOTE_TEST_URL use in-memory fixtures, as the runner removes both application database variables.

Workers are limited by CPU availability, one-minute load and available memory. MOTE_PAGE_JOBS lowers the cap (default 4). MOTE_PAGE_SECONDS sets the per-file deadline (default 180). The runner prints timings and only failed suites' output. It terminates the suite process group on exit, interruption or timeout. Keep fixture processes in that group.
