import assert from 'node:assert/strict'
import {webcrypto} from 'node:crypto'
import {saveQueue} from '../page/save.mjs'

// Browser stand-ins. All tabs see the same origin. Advance timers explicitly.
const locks = new Map(), timers = new Map(), disk = Object.create({
  setItem(k,v) { this[k] = v }, getItem(k) { return this[k] ?? null }, removeItem(k) { delete this[k] },
})
const request = (key, fn) => {
  const p = (locks.get(key) || Promise.resolve()).then(fn)
  locks.set(key, p.catch(() => {}))
  return p
}
for (const [k,value] of Object.entries({
  localStorage: disk, window: new EventTarget(), document: new EventTarget(), navigator: {locks: {request}},
  crypto: webcrypto, setTimeout: (fn, ms) => { timers.set(fn, ms); return fn }, clearTimeout: fn => timers.delete(fn),
})) Object.defineProperty(globalThis, k, {value, configurable:true})
const tick = () => new Promise(resolve => setImmediate(resolve))
const fire = type => window.dispatchEvent(new Event(type))
const doc = 'a:b', calls = [], reports = [], stored = {}, seen = new Set(), active = new Set()
let overlaps = 0
let status = 200, gate, lose = false
async function send({id, doc, patch, base}, keepalive) {
  if (active.has(doc)) overlaps++
  active.add(doc)
  calls.push({id, doc, patch, base, keepalive})
  try {
    await gate
    if (!status) throw Error('offline')
    if (status !== 200) return {status}
    if (!seen.has(id)) {
      if (base !== undefined && base !== stored[doc]?.text) return {status:409}
      stored[doc] = {...stored[doc], ...patch}
      seen.add(id)
    }
    if (lose) throw Error('reply lost')
    return {status}
  } finally { active.delete(doc) }
}
const open = (user='a') => saveQueue(user, send, (...args) => reports.push(args))
let a = open()
await tick()
a.edit(doc, {text:'one', title:'keep'})
a.edit(doc, {text:'two'})
assert.deepEqual(a.pending(doc), [{text:'two', title:'keep'}])
assert.equal(timers.size, 1)
assert.equal(calls.length, 0)
status = 0
;[...timers.keys()][0]()
await tick()
assert.deepEqual([...timers.values()], [1000])
a.derive(doc, {proof:'stale'}, 'one')
a.edit(doc, {text:'three'})
a.close()
const other = open('ab')
assert.deepEqual(other.pending(doc), [])
other.close(true)
a = open()
await tick()
status = 200
fire('online')
await tick()
assert.deepEqual(stored[doc], {text:'three', title:'keep'})
assert(reports.some(r => r[1] === 'stale'))
assert.equal(calls[0].id, calls[2].id)
// Regression: a correction made offline is rejected after more typing.
status = 0
a.derive(doc, {proof:'correction'}, 'outdated')
await a.flush(doc)
a.edit(doc, {text:'typed while offline'})
a.close()
status = 200
a = open(); await tick()
assert.equal(calls.at(-2).base, 'outdated')
assert.deepEqual(calls.at(-1).patch, {text:'typed while offline'})
assert.equal(stored[doc].text, 'typed while offline')
assert(!stored[doc].proof)
for (const code of [409, 400, 408, 429, 500, 503, 401, 403]) {
  status = code
  a.edit(doc, {text:String(code)})
  assert.equal(await a.flush(doc), false)
  assert.equal(a.pending(doc)[0].text, String(code))
  assert.equal(timers.size, +[408,429,500,503].includes(code))
  const n = calls.length
  status = 200
  if (code === 401 || code === 403) {
    fire('online'); await tick(); assert.equal(calls.length, n)
  }
  a.resume(); await tick()
  assert.equal(stored[doc].text, String(code))
}
let release
gate = new Promise(r => { release = r })
let b = open()
await tick()
a.edit(doc, {text:'first'})
fire('pagehide'); await tick()
assert(calls.at(-1).keepalive)
b.edit(doc, {text:'second'})
b.edit('other', {text:'different'})
b.flush(doc); b.flush('other'); await tick()
assert.equal(active.size, 2)
a.edit(doc, {text:'third'})
release(); await tick()
assert.equal(stored[doc].text, 'third')
fire('pageshow'); await tick()
lose = true
a.edit(doc, {text:'fourth'})
await a.flush(doc)
const id = calls.at(-1).id
a.close(); b.close(); lose = false
a = open(); await tick()
assert.equal(calls.at(-1).id, id)
assert(!calls.at(-1).keepalive)
b = open(); await tick()
a.edit(doc, {text:'private'})
b.close(true); fire('storage')
assert.throws(() => a.edit(doc, {text:'later'}))
assert(!JSON.stringify(disk).includes('private'))

// Repeatable schedules, including reopens while writes await the lock.
let seed = 59, latest = stored[doc].text
const rand = n => (seed = seed * 16807 % 2147483647) % n
const tabs = [open(), open()]
for (let i=0; i<3000; ++i) {
  const j = rand(2), tab = tabs[j]
  switch (rand(10)) {
    case 0: tab.close(); tabs[j] = open(); break
    case 1: tab.derive(doc, {proof:i}, rand(2) ? latest : 'old'); break
    case 2: status = [0, 503, 200, 200][rand(4)]; break
    case 3: lose = !lose; break
    case 4: case 5: tab.flush(doc); break
    default: tab.edit(doc, {text: latest = 'words ' + i})
  }
  if (rand(2)) await tick()
  assert.equal(Object.assign({}, stored[doc], ...tabs[0].pending(doc)).text, latest, 'step ' + i)
  if (i % 40 === 39) {
    status = 200; lose = false
    await tick(); await tabs[0].flush(doc)
    assert.equal(stored[doc].text, latest)
  }
}
for (const tab of tabs) tab.close()
assert.equal(overlaps, 0)
