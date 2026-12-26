// Copy to ui/test/ alongside the module printed by mote ui save (as _save.mjs).
import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'

export default async ({context, page, origin}) => {
  const source = readFileSync(new URL('./_save.mjs', import.meta.url))
  const server = Bun.serve({hostname:'127.0.0.1', port:Number(process.env.PORT), fetch(req) {
    if (new URL(req.url).pathname === '/save.mjs') return new Response(source, {headers:{'Content-Type':'text/javascript'}})
    return new Response('<textarea></textarea>', {headers:{'Content-Type':'text/html'}})
  }})
  try {
    const other = await context.newPage()
    let offline = true, active = 0, peak = 0
    const stored = {}, calls = []
    await context.exposeFunction('sendEdit', async item => {
      calls.push(item)
      peak = Math.max(peak, ++active)
      try {
        if (offline) return {status:503}
        if (item.base !== undefined && item.base !== stored.text) return {status:409}
        if (item.patch.text === 'invalid') return {status:422}
        Object.assign(stored, item.patch)
        return {status:204}
      } finally { --active }
    })
    async function visit(tab) {
      await tab.goto(origin)
      await tab.evaluate(async () => {
        const {saveQueue} = await import('/save.mjs')
        window.q = saveQueue('a', item => sendEdit(item), () => {}, 60000)
        document.querySelector('textarea').oninput = e => q.edit('d', {text:e.target.value})
      })
    }
    await visit(page)
    await visit(other)
    await page.evaluate(async () => { q.derive('d', {hint:'old'}, 'old'); await q.flush('d') })
    await other.fill('textarea', 'offline words')
    await visit(other)
    offline = false
    const drain = tab => tab.evaluate(() => q.flush('d'))
    await Promise.all([drain(page), drain(other)])
    assert.deepEqual(stored, {text:'offline words'})
    assert.equal(calls[0].id, calls[1].id)
    await page.fill('textarea', 'invalid')
    assert.equal(await drain(page), false)
    await other.fill('textarea', 'corrected')
    await Promise.all([drain(page), drain(other)])
    assert.equal(stored.text, 'corrected')
    assert.equal(peak, 1)
    await page.evaluate(() => q.close(true))
    await other.waitForFunction(() => { try { q.edit('d', {text:'x'}); return false } catch { return true } })
  } finally { server.stop(true) }
}
