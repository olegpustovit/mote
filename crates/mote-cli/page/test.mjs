// Run an existing self-contained script, or give a default export a fresh context.
import {pathToFileURL} from 'node:url'
import {createRequire} from 'node:module'
const url = pathToFileURL(process.env.MOTE_SUITE)
process.argv[1] = process.env.MOTE_SUITE
try {
  const suite = (await import(url.href)).default
  if (suite) {
    const {chromium} = createRequire(url)('playwright-core')
    const browser = await chromium.launch({executablePath: process.env.CHROMIUM_PATH})
    try {
      const context = await browser.newContext()
      try {
        await suite({context, page: await context.newPage(), origin: 'http://' + process.env.APP_LISTEN})
      } finally { await context.close() }
    } finally { await browser.close() }
  }
} catch (error) {
  console.error(error)
  process.exit(1)
}
