// One queue per signed-in account. Keep authored and conditional patches separate.
export function saveQueue(user, send, report, delay = 350) {
  if (!user || !navigator.locks) throw Error('A user and Web Locks are required')
  const disk = localStorage, prefix = 'mote:' + JSON.stringify(user) + ':'
  const epoch = disk.getItem(prefix), writer = crypto.randomUUID()
  const timers = new Map(), busy = new Map(), retries = new Map()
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
  async function drain(doc) {
    const key = head(doc)
    while (live() && !paused) {
      // A lost response must replay exactly the same request before a newer one.
      const item = read(key) || entries(doc)[0]
      if (!item) {
        report(doc, 'saved')
        return true
      }
      if (!live()) break
      disk.setItem(key, JSON.stringify(item))
      disk.removeItem(key + item.id)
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
      if (status === 401 || status === 403) paused = true
      if (!status || status === 408 || status === 429 || status >= 500) {
        const ms = Math.min(30000, (retries.get(doc) || 500) * 2)
        retries.set(doc, ms)
        later(doc, ms)
      }
      report(doc, paused ? 'signin' : 'unsaved', status)
      break
    }
    return false
  }
  function flush(doc) {
    clearTimeout(timers.get(doc))
    timers.delete(doc)
    if (!busy.has(doc)) {
      const run = navigator.locks.request(head(doc), () => drain(doc))
        .catch(error => { report(doc, 'error', error); return false })
        .finally(() => busy.delete(doc))
      busy.set(doc, run)
    }
    return busy.get(doc)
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
    flush, close, resume() { paused = false; all() },
  }
}
