import { createServer, request as forward, type Server } from 'node:http'

import type { Page } from '@playwright/test'

import type { components } from '../../src/generated/api.js'
import { expect, test } from './fixtures.js'
import { appApi, enginesRunning, ensureSetUp, getJson } from './local-api.js'

/**
 * Settings in the all-in-one app, on the run's shared api after its first run (spec: "Settings in
 * the all-in-one app"; end-to-end items 5 and 6):
 *
 * 5. Settings → Voice lists Kokoro's English voices, as the router reports them, and a preview
 *    plays Kokoro's sample;
 * 6. Settings → Backend switches to another server through Tauri, and back to this computer.
 */

type Voice = components['schemas']['Voice']

const KOKORO = 'ggml-org/Kokoro-82M-GGUF'
/** The first run's downloads, if this file runs before (or without) the first-run flows. */
const SETUP_TIMEOUT_MS = 300_000
/** Kokoro loaded on the router and a sentence synthesized, on a CI runner's CPU. */
const VOICE_TIMEOUT_MS = 240_000

test.beforeAll(async () => {
  test.setTimeout(SETUP_TIMEOUT_MS + 120_000)
  await ensureSetUp(appApi().url)
})

test("Settings → Voice lists Kokoro's English voices and plays a preview", async ({
  page,
  app,
}) => {
  test.setTimeout(2 * VOICE_TIMEOUT_MS + 60_000)
  await page.addInitScript(recordPlayback)
  // What the router reports, through the api: Kokoro's English voices only.
  const voices = await getJson<Voice[]>(
    app.url,
    `/v1/speech/voices?model=${encodeURIComponent(KOKORO)}`,
  )
  expect(voices.length, 'English voices of Kokoro').toBeGreaterThan(0)
  for (const voice of voices) {
    expect(voice.id).toMatch(/^[ab][fm]_[a-z]+$/)
    expect(voice.accent).toBe(voice.id.startsWith('a') ? 'american' : 'british')
    expect(voice.gender).toBe(voice.id[1] === 'f' ? 'female' : 'male')
  }

  await page.goto(`${app.url}/#/settings`)
  const picker = page.getByRole('radiogroup', { name: 'Voice', exact: true })
  await expect(picker).toBeVisible({ timeout: VOICE_TIMEOUT_MS })
  // Grouped by accent and gender: the same voices, in the picker's order.
  await expect(picker.getByRole('radio')).toHaveCount(voices.length)
  expect((await picker.getByRole('radio').allInnerTexts()).toSorted()).toEqual(
    voices.map((voice) => voice.name).toSorted(),
  )
  for (const group of ['American Female', 'American Male', 'British Female', 'British Male']) {
    await expect(picker.getByRole('group', { name: group })).toBeVisible()
  }
  // The default voice is chosen.
  await expect(picker.getByRole('radio', { name: 'af_heart' })).toBeChecked()

  // A preview: Kokoro speaks the sample, and the page plays it.
  const voice = voices.find((candidate) => candidate.id !== 'af_heart') ?? voices[0]
  if (!voice) throw new Error('no voice')
  const sample = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      new URL(response.url()).pathname === '/v1/speech/preview',
    { timeout: VOICE_TIMEOUT_MS },
  )
  await picker.getByRole('button', { name: `Preview ${voice.name}` }).click()
  const answer = await sample
  expect(answer.status()).toBe(200)
  expect(answer.request().postDataJSON()).toMatchObject({ model: KOKORO, voice: voice.id })
  expect(answer.headers()['content-type']).toBe('audio/wav')
  const wav = await answer.body()
  expect(wav.subarray(0, 4).toString('latin1')).toBe('RIFF')
  expect(wav.length, 'bytes of the sample').toBeGreaterThan(44)

  // The audio element got the sample as a blob, and started playing it.
  await expect
    .poll(() => played(page), { message: 'the preview played', timeout: 30_000 })
    .toContainEqual({
      src: expect.stringMatching(/^blob:/) as unknown,
      type: 'audio/wav',
      size: wav.length,
      started: true,
    })
})

test('Settings → Backend switches to another server, and back to this computer', async ({
  page,
  app,
}) => {
  await enginesRunning(app.url)
  const other = await startOtherServer(app.url)
  try {
    await page.goto(`${app.url}/#/settings`)
    const backend = page.getByRole('radiogroup', { name: 'Backend' })
    await expect(backend).toBeVisible()
    await expect(backendAddress(page)).toHaveText(app.url)
    await expect(thisComputer(page)).toBeChecked()
    await expect(thisComputer(page)).toHaveAccessibleDescription('Running')
    // The engines this computer runs.
    await expect(page.getByText('Speech recognition: running')).toBeVisible()
    await expect(page.getByText('Voice and local chat: running')).toBeVisible()

    // Another server: its address, checked, then used through Tauri; the app reloads on it.
    await anotherServer(page).click()
    await page.getByLabel('Server address').fill(other.url)
    const reloaded = page.waitForEvent('load')
    await page.getByRole('button', { name: 'Check and use' }).click()
    await reloaded
    expect(other.requests).toContain('GET /healthz')
    await expect(anotherServer(page)).toBeChecked()
    await expect(backendAddress(page)).toHaveText(other.url)
    await expect(page.getByLabel('Server address')).toHaveValue(other.url)
    await expect(
      page
        .getByRole('status')
        .filter({ hasText: /^API online/ })
        .first(),
    ).toBeVisible()
    // The app now asks the other server (the Settings it shows come from there).
    await expect
      .poll(() => other.requests.filter((line) => line.startsWith('GET /v1/')).length)
      .toBeGreaterThan(0)
    expect(app.bridge.state).toMatchObject({ choice: 'another_server', server: other.url })

    // Back to this computer: through Tauri, then a reload on the api here.
    const back = page.waitForEvent('load')
    await thisComputer(page).click()
    await back
    const before = other.requests.length
    await expect(thisComputer(page)).toBeChecked()
    await expect(backendAddress(page)).toHaveText(app.url)
    await expect(thisComputer(page)).toHaveAccessibleDescription('Running')
    await expect(page.getByText('Voice and local chat: running')).toBeVisible()
    await expect(
      page
        .getByRole('status')
        .filter({ hasText: /^API online/ })
        .first(),
    ).toBeVisible()
    expect(other.requests.slice(before), 'requests to the other server once back').toEqual([])

    expect(
      app.bridge.commands().filter((call) => call.cmd.startsWith('use_')),
      'what the app asked Tauri',
    ).toEqual([
      { cmd: 'use_another_server', args: { server: other.url } },
      { cmd: 'use_this_computer', args: {} },
    ])
  } finally {
    await other.close()
  }
})

const thisComputer = (page: Page) =>
  page.getByRole('radiogroup', { name: 'Backend' }).getByRole('radio', { name: 'This computer' })
const anotherServer = (page: Page) =>
  page.getByRole('radiogroup', { name: 'Backend' }).getByRole('radio', { name: 'Another server' })
/** The address the app uses, as Settings → Backend shows it. */
const backendAddress = (page: Page) => page.locator('#backend code').first()

/** A preview as the page played it: the media element's `src`, its blob, whether it started. */
interface Played {
  src: string
  type?: string
  size?: number
  started?: boolean
}

function played(page: Page): Promise<Played[]> {
  return page.evaluate(() => (window as unknown as { __vtPlayed?: Played[] }).__vtPlayed ?? [])
}

/**
 * Runs in the page: remembers each blob given an object URL, and each `play()` of a media
 * element with what its `src` holds and whether it started.
 */
function recordPlayback() {
  const blobs = new Map<string, { type: string; size: number }>()
  const createObjectURL = URL.createObjectURL.bind(URL)
  URL.createObjectURL = (object: Blob | MediaSource) => {
    const url = createObjectURL(object)
    if (object instanceof Blob) blobs.set(url, { type: object.type, size: object.size })
    return url
  }
  const log: { src: string; type?: string; size?: number; started?: boolean }[] = []
  ;(window as unknown as { __vtPlayed: typeof log }).__vtPlayed = log
  // eslint-disable-next-line @typescript-eslint/unbound-method -- called below with the element
  const play = HTMLMediaElement.prototype.play
  HTMLMediaElement.prototype.play = function (this: HTMLMediaElement) {
    const entry: (typeof log)[number] = { src: this.src, ...blobs.get(this.src) }
    log.push(entry)
    const playing = play.call(this)
    playing.then(
      () => {
        entry.started = true
      },
      () => {
        entry.started = false
      },
    )
    return playing
  }
}

/**
 * "Another server": a tutor elsewhere on the network, as the page reaches it from another origin.
 * Here it is the shared api behind a proxy that answers CORS as a server set up for the app would
 * (the app's own origin is not the page's here), and records each request (`METHOD /path`).
 */
async function startOtherServer(
  api: string,
): Promise<{ url: string; requests: string[]; close: () => Promise<void> }> {
  const target = new URL(api)
  const requests: string[] = []
  const server: Server = createServer((incoming, outgoing) => {
    const cors = {
      'access-control-allow-origin': incoming.headers.origin ?? '*',
      'access-control-allow-methods': 'GET, POST, PUT, DELETE, OPTIONS',
      'access-control-allow-headers': incoming.headers['access-control-request-headers'] ?? '*',
      vary: 'Origin',
    }
    if (incoming.method === 'OPTIONS') {
      outgoing.writeHead(204, cors).end()
      return
    }
    requests.push(`${incoming.method ?? ''} ${incoming.url ?? ''}`)
    // The api answers its own loopback name only, and the page's origin is not one it knows.
    const headers = Object.fromEntries(
      Object.entries(incoming.headers).filter(([name]) => name !== 'origin' && name !== 'host'),
    )
    const upstream = forward(
      {
        host: target.hostname,
        port: target.port,
        method: incoming.method,
        path: incoming.url,
        headers: { ...headers, host: target.host },
      },
      (answer) => {
        outgoing.writeHead(answer.statusCode ?? 502, { ...answer.headers, ...cors })
        answer.pipe(outgoing)
      },
    )
    upstream.on('error', () => {
      outgoing.writeHead(502, cors).end()
    })
    incoming.pipe(upstream)
  })
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve))
  const address = server.address()
  if (address === null || typeof address === 'string') throw new Error('no address')
  return {
    url: `http://127.0.0.1:${String(address.port)}`,
    requests,
    close: () =>
      new Promise<void>((resolve) => {
        server.closeAllConnections()
        server.close(() => {
          resolve()
        })
      }),
  }
}
