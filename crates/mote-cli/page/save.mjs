// One queue per signed-in account. Keep authored and conditional patches separate.
export function saveQueue(user, send, report, delay = 350) {
  if (!user || !navigator.locks) throw Error('A user and Web Locks are required')
  const disk = localStorage, prefix = 'mote:' + JSON.stringify(user) + ':'
  const epoch = disk.getItem(prefix), writer = crypto.randomUUID()
  const timers = new Map(), retries = new Map()
  const events = new AbortController()
  let paused = false, closing = false
  const live = () => !events.signal.aborted && disk.getItem(prefix) === epoch
  const keys = () => Object.keys(disk).filter(k => k !== prefix && k.startsWith(prefix))
  const read = key => JSON.parse(disk.getItem(key))
  const head = doc => prefix + JSON.stringify(doc) + ':'
  function entries(doc) {
    const base = head(doc)
    return keys().filter(k => k.startsWith(base)).map(read).filter(Boolean)
      .sort((a,b) => a.order - b.order || a.id.localeCompare(b.id))
  }
  function later(doc, ms) {
    clearTimeout(timers.get(doc))
    timers.set(doc, setTimeout(() => flush(doc), ms))
  }
  function add(doc, patch, base) {
    if (typeof doc !== 'string' || !patch || typeof patch !== 'object' || Array.isArray(patch)) throw Error('Expected document key and patch')
    if (!live()) throw Error('Queue closed')
    const last = entries(doc).at(-1)
    // Replace only our own unsent tail. A concurrent reader may already have
    // frozen it for delivery, so always use a fresh key and write before removal.
    const merge = base === undefined && last && last.writer === writer && last.base === undefined &&
      read(head(doc))?.id !== last.id && Object.values(patch).every(v => !v || typeof v !== 'object' || Array.isArray(v))
    const id = crypto.randomUUID()
    const order = Math.max(performance.timeOrigin + performance.now(), (last?.order || 0) + .001)
    const item = {doc, id, order, writer, base, patch: merge ? {...last.patch, ...patch} : patch}
    disk.setItem(head(doc) + id, JSON.stringify(item))
    if (merge) disk.removeItem(head(doc) + last.id)
    later(doc, delay)
  }
  // Under the document lock. At quota, moving the journal entry can still
  // succeed even when holding both copies would be impossible.
  function freeze(key, item, source) {
    const from = key + source.id, data = JSON.stringify(item)
    try { disk.setItem(key, data) }
    catch {
      const old = disk.getItem(from)
      if (!old) return false
      disk.removeItem(from)
      try { disk.setItem(key, data) }
      catch (error) { disk.setItem(from, old); throw error }
      return true
    }
    disk.removeItem(from)
    return true
  }
  function retry(doc) {
    const ms = Math.min(30000, (retries.get(doc) || 500) * 2)
    retries.set(doc, ms)
    later(doc, ms)
  }
  async function drain(doc) {
    const key = head(doc)
    while (live() && !paused) {
      // A lost response must replay exactly the same request before a newer one.
      const frozen = read(key)
      const item = frozen || entries(doc)[0]
      if (!item) {
        report(doc, 'saved')
        return true
      }
      if (!live()) break
      if (!frozen && !freeze(key, item, item)) continue
      let status
      try {
        status = (await send(item, closing)).status
      } catch { status = 0 }
      if (!live()) break
      const stale = status === 409 && item.base !== undefined
      if (stale || status >= 200 && status < 300) {
        disk.removeItem(key)
        retries.delete(doc)
        if (stale) report(doc, 'stale')
        continue
      }
      if (status === 401) paused = true
      else if (!status || status === 408 || status === 429 || status >= 500) retry(doc)
      else if (status >= 400 && status < 500) {
        // A definite refusal made no change. Never fold a suggestion into text.
        if (item.base !== undefined) {
          disk.removeItem(key)
          report(doc, 'rejected', status)
          continue
        }
        const next = entries(doc).find(i => i.id !== item.id && i.base === undefined)
        if (next) {
          freeze(key, {...next, id: crypto.randomUUID(), patch: combine(item.patch, next.patch)}, next)
          continue
        }
      }
      report(doc, paused ? 'signin' : 'unsaved', status)
      break
    }
    return false
  }
  function flush(doc) {
    clearTimeout(timers.get(doc))
    timers.delete(doc)
    // A previous callback can have finished while its lock promise is still
    // settling. Each caller gets a fresh turn, including a timer in that gap.
    return navigator.locks.request(head(doc), () => drain(doc))
      .then(ok => ok && live() && !entries(doc).length)
      .catch(error => {
        if (live()) retry(doc)
        report(doc, 'error', error)
        return false
      })
  }
  function discard(doc) {
    const key = head(doc)
    const ids = new Set(entries(doc).map(i => i.id))
    return navigator.locks.request(key, () => {
      if (live()) for (const k of keys()) {
        if (k.startsWith(key) && ids.has(read(k)?.id)) disk.removeItem(k)
      }
    })
  }
  function all() {
    if (live() && !paused) for (const doc of new Set(keys().map(read).filter(Boolean).map(i => i.doc))) flush(doc)
  }
  function close(clear = false) {
    events.abort()
    for (const timer of timers.values()) clearTimeout(timer)
    if (clear && disk.getItem(prefix) === epoch) {
      disk.setItem(prefix, crypto.randomUUID())
      for (const k of keys()) disk.removeItem(k)
    }
  }
  const on = (target, type, fn) => target.addEventListener(type, fn, {signal: events.signal})
  on(window, 'online', all)
  on(window, 'pagehide', () => { closing = true; all() })
  on(window, 'pageshow', () => { closing = false; all() })
  on(document, 'visibilitychange', () => { closing = document.hidden; if (closing) all() })
  on(window, 'storage', e => { if (!live()) { close(); report(null, 'closed') } })
  queueMicrotask(all)
  return {
    edit: (doc, patch) => add(doc, patch),
    derive(doc, patch, base) {
      if (base === undefined) throw Error('Missing precondition')
      add(doc, patch, base)
    },
    pending: doc => live() ? entries(doc).map(i => i.patch) : [],
    flush, discard, close, resume() { paused = false; all() },
  }
}

// Keep omitted nested fields and null tombstones when correcting a refusal.
function combine(old, patch) {
  const object = v => v && typeof v === 'object' && !Array.isArray(v)
  if (!object(old) || !object(patch)) return patch
  const merged = {...old, ...patch}
  for (const k of Object.keys(patch)) if (Object.hasOwn(old, k)) merged[k] = combine(old[k], patch[k])
  return merged
}
