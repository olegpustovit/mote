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
  if (code === 401) {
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

// A server can reject this particular value forever. Editing a different
// field or reopening in another tab must not lose anything in the rejected patch.
const refuse = value => value?.startsWith('invalid')
const checked = async (item, ka) => {
  if (item.doc === 'gone') return {status:403}
  if (refuse(item.patch.text)) return {status:422}
  return send(item, ka)
}
const editor = () => saveQueue('small', checked, (...args) => reports.push(args))
navigator.locks.request = async (...args) => {
  const value = await request(...args)
  await tick()
  return value
}
a = editor(); await tick()
a.edit('gone', {text:'copy me'})
assert.equal(await a.flush('gone'), false)
assert.equal(a.pending('gone')[0].text, 'copy me')
await a.discard('gone')
assert.deepEqual(a.pending('gone'), [])
a.edit('fix', {text:'invalid', title:'keep'})
assert.equal(await a.flush('fix'), false)
a.close()
b = editor(); await tick()
b.edit('fix', {text:'valid'})
assert(await b.flush('fix'))
assert.deepEqual(stored.fix, {text:'valid', title:'keep'})
b.edit('race', {text:'one'})
const first = b.flush('race')
await tick()
b.edit('race', {text:'two'})
assert(await b.flush('race'))
await first
assert.equal(stored.race.text, 'two')
let limit = 3000
Object.getPrototypeOf(disk).setItem = function(k, v) {
  let size = k.length + v.length
  for (const key of Object.keys(this)) if (key !== k) size += key.length + this[key].length
  if (size > limit) throw Error('full')
  this[k] = v
}
b.edit('large', {text:'x'.repeat(1700)})
assert(await b.flush('large'))
assert.equal(stored.large.text.length, 1700)
limit = 6000
const pair = [b, editor()], expected = [{}, {}, {}]
function invariant() {
  for (const [i, fields] of expected.entries()) {
    const key = 'note' + i
    const visible = Object.assign({}, stored[key], ...pair[0].pending(key))
    for (const field of Object.keys(fields)) assert.equal(visible[field], fields[field])
  }
}
for (let step=1; step<=1500; ++step) {
  const i = rand(3), key = 'note' + i, j = rand(2), tab = pair[j]
  switch (rand(10)) {
    case 0: tab.close(); pair[j] = editor(); break
    case 1: status = rand(2) ? 503 : 200; break
    case 2: lose = !lose; break
    case 3: tab.flush(key); break
    case 4: if (await tab.flush(key)) assert.deepEqual(tab.pending(key), []); break
    default: {
      const field = rand(3) ? 'text' : 'title'
      const value = (field === 'text' && !rand(4) ? 'invalid' : 'ok') + step
      tab.edit(key, {[field]:value})
      expected[i][field] = value
    }
  }
  if (rand(2)) await tick()
  invariant()
  if (!(step % 15)) {
    status = 200; lose = false
    fire('online'); await tick(); await tick()
    invariant()
    for (const [n, fields] of expected.entries()) {
      if (!refuse(fields.text)) assert.deepEqual(pair[0].pending('note'+n), [])
    }
  }
}
for (const tab of pair) tab.close()
assert.equal(overlaps, 0)
