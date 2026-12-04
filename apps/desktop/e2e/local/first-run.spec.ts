import type { Page, WebSocket } from '@playwright/test'

import { openaiChat, openaiModels, resetWireMock, stub, wiremockUrl } from '../wiremock.js'
import { expect, gigabytes, literal, openApp, test } from './fixtures.js'
import {
  appApi,
  ensureSetUp,
  getJson,
  offeredTier,
  type LlmSettings,
  type LocalChatModels,
  type SetupState,
  type SystemReport,
} from './local-api.js'

/**
 * The all-in-one app's first run, against the api in local mode with the real engines (spec:
 * "The first-run screen"; end-to-end items 1 to 4):
 *
 * 1. a fresh data folder shows the first-run screen, with what the api found on this computer;
 * 2. "On this computer" downloads the three models from the mirror, one at a time, and the app
 *    opens in Practice;
 * 3. a typed message gets a reply from the local chat model, and the tutor speaks it (Kokoro on
 *    the router: its first audio frame on the socket);
 * 4. "An API" adds and tests a provider (WireMock), then downloads the voice only.
 *
 * Flows 1, 2 and 4 each start an api of their own on a fresh data folder; flow 3 runs on the
 * run's shared api once its first run is made.
 */

/** The recognition model a first run downloads: whisper.cpp small.en q8, the spec's default. */
const RECOGNITION = 'whispercpp-small-en-q8'
/** Kokoro: the voice, always on this computer. */
const VOICE = 'kokoro'

/** The first run's downloads from the loopback mirror, with the engines' restart after each. */
const SETUP_TIMEOUT_MS = 300_000
/** A model loaded on a CI runner's CPU or a loaded laptop: the chat model, then Kokoro. */
const MODEL_TIMEOUT_MS = 240_000
/** A page of the app, once its api answered. */
const PAGE_TIMEOUT_MS = 30_000

const welcome = (page: Page) => page.getByRole('heading', { name: 'Welcome to voice-tutor' })
const practice = (page: Page) => page.getByRole('heading', { name: 'Practice', level: 1 })
const startButton = (page: Page) => page.getByRole('button', { name: 'Start', exact: true })
const localChoice = (page: Page) => page.getByRole('radio', { name: /^On this computer: / })
const apiChoice = (page: Page) => page.getByRole('radio', { name: /^An API/ })

test('a fresh data folder shows the first-run screen with this computer', async ({
  page,
  fresh,
}) => {
  const { api, bridge } = fresh
  const system = await getJson<SystemReport>(api.url, '/v1/system')
  const offered = await offeredTier(api.url)

  await openApp(page, api.url)

  await expect(welcome(page)).toBeVisible()
  // This computer, as the api found it: each GPU with its free memory, the RAM, the free disk.
  const computer = page.getByRole('region', { name: 'This computer' })
  await expect(computer).toContainText('This computer:')
  for (const gpu of system.gpus) await expect(computer).toContainText(`${gpu.name} · `)
  await expect(computer).toContainText(`${gigabytes(system.ram_total_mb)} RAM`)
  await expect(computer).toContainText(/ · \d+(\.\d)? GB free disk$/)
  // The chat model: the tier this computer is fit for, or an API; the recommended one chosen.
  const note = system.recommendation.choice === 'local' ? '(recommended)' : 'may be slow'
  await expect(localChoice(page)).toHaveAccessibleName(
    new RegExp(`^On this computer: ${literal(offered.label)} · .*${literal(note)}`),
  )
  await expect(apiChoice(page)).toBeVisible()
  await expect(
    system.recommendation.choice === 'local' ? localChoice(page) : apiChoice(page),
  ).toBeChecked()
  // The voice is always here: Whisper and Kokoro, not installed yet.
  await expect(
    page.getByText(/^Voice \(always on this computer\): Whisper \+ Kokoro · \d+(\.\d)? GB$/),
  ).toBeVisible()
  // The app asked Tauri for its api, and listens for its changes.
  expect(bridge.calls[0]).toEqual({ cmd: 'local_backend', args: {} })
  await expect
    .poll(() => bridge.calls.filter((call) => call.cmd === 'plugin:event|listen'))
    .toContainEqual({
      cmd: 'plugin:event|listen',
      args: expect.objectContaining({ event: 'local-backend' }) as unknown,
    })
})

test('on this computer: Start downloads the three models and opens Practice', async ({
  page,
  fresh,
}) => {
  test.setTimeout(SETUP_TIMEOUT_MS + 120_000)
  const { api } = fresh
  const offered = await offeredTier(api.url)

  await openApp(page, api.url)
  await expect(welcome(page)).toBeVisible()
  await localChoice(page).click()
  await expect(localChoice(page)).toBeChecked()
  const started = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' && new URL(response.url()).pathname === '/v1/setup',
  )
  await startButton(page).click()

  // The tier offered, and three models queued: recognition, the voice, then the chat model.
  const response = await started
  expect(response.request().postDataJSON()).toEqual({ chat: 'local', tier: offered.tier })
  expect(response.status()).toBe(202)
  const queued = ((await response.json()) as SetupState).items
  expect(queued.map((item) => item.key)).toEqual([RECOGNITION, VOICE, offered.key])

  // One progress row per model; the first reaches "Done" while the others download.
  for (const item of queued) {
    await expect(page.getByRole('progressbar', { name: item.label })).toBeVisible()
  }
  await expect(page.getByText(`Done · ${String(queued[0]?.approx_mb)} MB`)).toBeVisible({
    timeout: SETUP_TIMEOUT_MS,
  })

  // Every model downloaded: the first-run screen gives way to the app, and the queue ends.
  await expect(welcome(page)).toBeHidden({ timeout: SETUP_TIMEOUT_MS })
  const finished = await setupFinished(api.url)
  expect(finished.ready, 'ready after the first run').toBe(true)
  expect(finished.items.map((item) => [item.key, item.state])).toEqual([
    [RECOGNITION, 'done'],
    [VOICE, 'done'],
    [offered.key, 'done'],
  ])
  // The conversation runs on the tier, on this computer.
  const { models } = await getJson<LocalChatModels>(api.url, '/v1/llm/local-models')
  expect(models.find((model) => model.key === offered.key)).toMatchObject({
    state: 'installed',
    in_use_by: expect.arrayContaining(['conversation']),
  })
  // And the app opens in Practice (spec: "→ done: into Practice").
  await expect(practice(page)).toBeVisible({ timeout: PAGE_TIMEOUT_MS })
  expect(new URL(page.url()).hash).toBe('#/practice')
})

test.describe('Practice on this computer', () => {
  test.beforeAll(async () => {
    test.setTimeout(SETUP_TIMEOUT_MS + 120_000)
    await ensureSetUp(appApi().url)
  })

  test('a typed message gets a reply from the local chat model, and the tutor speaks it', async ({
    page,
    app,
  }) => {
    test.setTimeout(2 * MODEL_TIMEOUT_MS + 60_000)
    const { alias } = await offeredTier(app.url)
    const socket = recordSession(page)

    await page.goto(`${app.url}/#/practice`)
    await expect(practice(page)).toBeVisible()
    // The conversation runs on this computer's model (the router loads it as it starts).
    await expect(page.getByText(`This computer · ${alias}`)).toBeVisible({
      timeout: MODEL_TIMEOUT_MS,
    })
    await expect(page.getByRole('button', { name: 'Voice on' })).toBeVisible()

    const message = page.getByRole('textbox', { name: 'Message' })
    await message.fill('Yesterday I go to the market with my sister.')
    await message.press('Enter')
    const conversation = page.getByRole('list', { name: 'Conversation' })
    await expect(conversation).toContainText('Yesterday I go to the market with my sister.')

    // The local chat model's reply, as it streams in.
    const first = await socket.event('assistant.text.delta', MODEL_TIMEOUT_MS)
    // Spoken by Kokoro as it is generated, sentence by sentence: `assistant.audio.started`, then
    // binary frames of PCM16 at 24 kHz, the first one once the first sentence is synthesized. The
    // whole reply is not waited for: how long a 135M model talks is its own affair.
    const audio = await socket.event('assistant.audio.started', MODEL_TIMEOUT_MS)
    expect(audio).toMatchObject({ turn_id: first.turn_id, sample_rate: 24_000 })
    const chunk = await socket.firstAudioChunk(MODEL_TIMEOUT_MS)
    expect(chunk, 'bytes of the first audio frame').toBeGreaterThan(0)
    expect(chunk % 2, 'whole PCM16 samples').toBe(0)
    // The reply so far (a sentence at least, since it is being spoken) is on the screen.
    const reply = socket.replyText(String(first.turn_id)).trim()
    expect(reply, 'the reply of the local chat model').not.toBe('')
    await expect(conversation).toContainText(reply.split(/\s+/).slice(0, 3).join(' '))
    expect(socket.errors(), 'error events that end a turn').toEqual([])
    // Stop the rest of the reply, if it still runs, rather than leave the shared api speaking.
    const stop = page.getByRole('button', { name: 'Stop', exact: true })
    if (await stop.isVisible()) await stop.click()
  })
})

test('an API: the provider is added and tested, and only the voice is downloaded', async ({
  page,
  fresh,
}) => {
  test.setTimeout(SETUP_TIMEOUT_MS + 120_000)
  const { api } = fresh
  const root = `${wiremockUrl()}/first-run/v1`
  const model = 'e2e-chat'
  const name = 'Hosted chat'
  await resetWireMock()
  await stub(
    openaiModels(root, [model, 'e2e-other']),
    openaiChat({ root, model, task: 'test', answer: 'Hello! Nice to meet you.' }),
  )

  await openApp(page, api.url)
  await expect(welcome(page)).toBeVisible()
  await apiChoice(page).click()

  // The provider form of Settings → Language model, inline.
  const form = page.getByRole('form', { name: 'Add a provider' })
  await form.getByRole('radio', { name: /^OpenAI-compatible/ }).click()
  await form.getByLabel('Name', { exact: true }).fill(name)
  await form.getByLabel('Base URL', { exact: true }).fill(root)
  await form.getByRole('button', { name: 'Check' }).click()
  await expect(form.getByRole('status')).toHaveText('2 models available.')
  await form.getByRole('button', { name: 'Save' }).click()
  await expect(form).toHaveCount(0)

  // Start waits for a passing test of the provider's model.
  await expect(startButton(page)).toBeDisabled()
  await page.getByRole('textbox', { name: 'Model', exact: true }).fill(model)
  await page.getByRole('button', { name: 'Test and use' }).click()
  await expect(page.getByText(/^Replied in \d+ ms$/)).toBeVisible()
  await expect(page.getByText(`The conversation will use ${model}.`)).toBeVisible()
  await expect(startButton(page)).toBeEnabled()

  const started = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' && new URL(response.url()).pathname === '/v1/setup',
  )
  await startButton(page).click()
  const response = await started
  expect(response.request().postDataJSON()).toEqual({ chat: 'api' })
  // The voice only: no chat model to download.
  const queued = ((await response.json()) as SetupState).items
  expect(queued.map((item) => item.key)).toEqual([RECOGNITION, VOICE])
  for (const item of queued) {
    await expect(page.getByRole('progressbar', { name: item.label })).toBeVisible()
  }

  // The voice downloaded: the first-run screen gives way to the app.
  await expect(welcome(page)).toBeHidden({ timeout: SETUP_TIMEOUT_MS })
  const finished = await setupFinished(api.url)
  expect(finished).toMatchObject({ ready: true, chat_ready: true })
  expect(finished.items.map((item) => [item.key, item.state])).toEqual([
    [RECOGNITION, 'done'],
    [VOICE, 'done'],
  ])
  // The conversation is the provider's; no local chat model was downloaded.
  const settings = await getJson<LlmSettings>(api.url, '/v1/llm/settings')
  const provider = settings.providers.find((candidate) => candidate.name === name)
  expect(settings.tasks.find((task) => task.task === 'conversation')).toMatchObject({
    provider_id: provider?.id,
    model,
  })
  const { models } = await getJson<LocalChatModels>(api.url, '/v1/llm/local-models')
  expect(models.map((local) => local.state)).toEqual(models.map(() => 'available'))

  // Then Practice, with the conversation on the provider.
  await expect(practice(page)).toBeVisible({ timeout: PAGE_TIMEOUT_MS })
  await expect(page.getByText(`${name} · ${model}`)).toBeVisible()
})

/**
 * The first run's state once its queue ended. The app may open a moment before (the models are
 * there while the engines restart on them), so this waits for the queue itself.
 */
async function setupFinished(api: string): Promise<SetupState> {
  let state: SetupState | undefined
  await expect
    .poll(async () => (state = await getJson<SetupState>(api, '/v1/setup')).running, {
      timeout: SETUP_TIMEOUT_MS,
      message: 'the end of the first-run queue',
    })
    .toBe(false)
  if (!state) throw new Error('no setup state')
  return state
}

type SessionEvent = Record<string, unknown> & { type: string }

/** The conversation's socket (`/ws/session`) as the page receives it: events and audio frames. */
function recordSession(page: Page) {
  const events: SessionEvent[] = []
  /** The size of each binary frame received after an `assistant.audio.started`: the voice. */
  const audioFrames: number[] = []
  let speaking = false
  page.on('websocket', (socket: WebSocket) => {
    if (new URL(socket.url()).pathname !== '/ws/session') return
    socket.on('framereceived', ({ payload }) => {
      if (typeof payload !== 'string') {
        if (speaking) audioFrames.push(payload.length)
        return
      }
      const event = JSON.parse(payload) as SessionEvent
      events.push(event)
      if (event.type === 'assistant.audio.started') speaking = true
      if (event.type === 'assistant.audio.done') speaking = false
    })
  })
  return {
    /** The first event of `type`, once it arrives. */
    async event(type: string, timeout: number): Promise<SessionEvent> {
      await expect
        .poll(() => events.map((event) => event.type), {
          timeout,
          message: `the event ${type} on /ws/session`,
        })
        .toContain(type)
      const found = events.find((event) => event.type === type)
      if (!found) throw new Error(`no ${type}`)
      return found
    },
    /** The size of the first audio frame of a reply, once it arrives. */
    async firstAudioChunk(timeout: number): Promise<number> {
      await expect
        .poll(() => audioFrames.length, {
          timeout,
          message: 'an audio frame after assistant.audio.started on /ws/session',
        })
        .toBeGreaterThan(0)
      return audioFrames[0] ?? 0
    },
    /** The reply of `turn` received so far: its text deltas, joined. */
    replyText: (turn: string) =>
      events
        .filter((event) => event.type === 'assistant.text.delta' && event.turn_id === turn)
        .map((event) => String(event.text))
        .join(''),
    /** Error events, but corrections: a 135M chat model may well fail to correct. */
    errors: () =>
      events.filter((event) => event.type === 'error' && event.code !== 'corrections_failed'),
  }
}
