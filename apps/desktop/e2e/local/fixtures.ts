import { readdir, readFile } from 'node:fs/promises'

import { test as base, expect, type Page } from '@playwright/test'

import { appApi, startLocalApi, type LocalApi } from './local-api.js'
import { TauriBridge } from './tauri-bridge.js'

/**
 * The two ways a local-mode flow starts:
 *
 * - `fresh`: an api of the flow's own, on a fresh data folder (nothing downloaded, nothing
 *   chosen), with the page's Tauri bridge reporting it ready. It stops when the flow ends; its
 *   logs stay in the flow's output folder (`api/`).
 * - `app`: the run's shared api (`global-setup.local.ts`), with the page's Tauri bridge
 *   reporting it ready. Flows that need its first run made call `ensureSetUp` first.
 *
 * Either way, once the flow passed, nothing the page received from the api (a response of
 * `/v1/…`, an event of a socket) may carry the key of a llama.cpp router (spec: "a per-launch key
 * on llama.cpp"): a page that has it can use the router directly. The keys are read where the
 * routers keep them, their environment (`LLAMA_API_KEY`, Linux only), while the flow runs.
 */
export const test = base.extend<{
  fresh: { api: LocalApi; bridge: TauriBridge }
  app: { url: string; bridge: TauriBridge }
}>({
  fresh: async ({ page }, provide, testInfo) => {
    const api = await startLocalApi(slug(testInfo.title), testInfo.outputPath('api'))
    try {
      const bridge = await TauriBridge.install(page, { api: api.url, logDir: api.logDir })
      await withoutRouterKeys(page, () => provide({ api, bridge }))
    } finally {
      await api.stop()
    }
  },
  app: async ({ page }, provide) => {
    const { url, logDir } = appApi()
    const bridge = await TauriBridge.install(page, { api: url, logDir })
    // The shared api's router runs: an audit that finds no key would prove nothing.
    await withoutRouterKeys(page, () => provide({ url, bridge }), { routerRuns: true })
  },
})

export { expect } from '@playwright/test'

/** Runs the flow, then checks that no router key reached the page. */
async function withoutRouterKeys(
  page: Page,
  flow: () => Promise<void>,
  { routerRuns = false } = {},
): Promise<void> {
  const received = recordReceived(page)
  const keys = new Set<string>()
  const sample = async () => {
    for (const key of await routerKeys()) keys.add(key)
  }
  // A router restarted during the flow (after a download) has a new key: sample as it runs.
  const sampler = setInterval(() => void sample(), 1_000)
  try {
    await sample()
    await flow()
    await sample()
  } finally {
    clearInterval(sampler)
  }
  if (process.platform !== 'linux') return
  if (routerRuns) expect(keys.size, 'the keys of the running routers').toBeGreaterThan(0)
  const carriers = (await received()).filter(({ text }) =>
    [...keys].some((key) => text.includes(key)),
  )
  expect(
    carriers.map(({ where }) => where),
    'what the page received with a router key in it',
  ).toEqual([])
}

/** The keys of the llama.cpp routers running now, from their environment (Linux; else none). */
async function routerKeys(): Promise<string[]> {
  if (process.platform !== 'linux') return []
  const keys: string[] = []
  for (const pid of await readdir('/proc')) {
    if (!/^\d+$/.test(pid)) continue
    try {
      if (!(await readFile(`/proc/${pid}/cmdline`, 'utf8')).includes('llama-server')) continue
      for (const entry of (await readFile(`/proc/${pid}/environ`, 'utf8')).split('\0')) {
        if (entry.startsWith('LLAMA_API_KEY=')) keys.push(entry.slice('LLAMA_API_KEY='.length))
      }
    } catch {
      // It ended meanwhile.
    }
  }
  return keys.filter(Boolean)
}

/** What the page received from the api: its `/v1/…` responses and its sockets' text events. */
function recordReceived(page: Page): () => Promise<{ where: string; text: string }[]> {
  const received: { where: string; text: string }[] = []
  const reading: Promise<unknown>[] = []
  page.on('response', (response) => {
    const { pathname } = new URL(response.url())
    if (!pathname.startsWith('/v1/')) return // the UI's own files
    const where = `${response.request().method()} ${pathname} ${String(response.status())}`
    reading.push(
      response.text().then(
        (text) => received.push({ where, text }),
        () => undefined, // the page moved on before the body was read
      ),
    )
  })
  page.on('websocket', (socket) => {
    socket.on('framereceived', ({ payload }) => {
      if (typeof payload === 'string') {
        received.push({ where: `an event of ${new URL(socket.url()).pathname}`, text: payload })
      }
    })
  })
  return async () => {
    await Promise.all(reading)
    return received
  }
}

function slug(title: string): string {
  return title
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-|-$/g, '')
    .slice(0, 40)
}

/** The app opens as Tauri opens it: its page, without a route. */
export async function openApp(page: Page, api: string): Promise<void> {
  await page.goto(`${api}/`)
}

/** A label as a literal piece of a regular expression. */
export function literal(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}

/** Memory and disk as the UI shows them (`features/setup/use-setup.ts`): "10 GB", "2.3 GB". */
export function gigabytes(mib: number): string {
  const gb = mib / 1024
  return `${String(Number(gb.toFixed(gb >= 10 ? 0 : 1)))} GB`
}
