import { randomBytes } from 'node:crypto'
import { mkdir, mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'

import {
  expect,
  test,
  type APIRequestContext,
  type APIResponse,
  type Locator,
  type Page,
} from '@playwright/test'

import type { components } from '../src/generated/api.js'
import {
  apiEnvironment,
  freePort,
  seedV0003Database,
  startApi,
  stopProcess,
  waitForHealth,
} from './stack.js'
import {
  anthropicChat,
  anthropicModels,
  journal,
  jsonBody,
  noMistakes,
  ollamaTags,
  openaiChat,
  openaiChatFails,
  openaiModels,
  PROMPT_PHRASE,
  resetWireMock,
  stub,
  wiremockUrl,
  type LoggedRequest,
} from './wiremock.js'

/**
 * Settings → Language model and Practice, against the real api: a registry of providers, each
 * with its key entered once, and a provider and model for each task (Conversation and
 * Corrections). The model servers are WireMock stubs (`wiremock.ts`).
 *
 * The flows share the run's api and database: each one starts and ends with nothing saved.
 */

type Settings = components['schemas']['LlmSettingsView']
type ProviderCreate = components['schemas']['ProviderCreate']
type TaskLabel = 'Conversation' | 'Corrections'

/** The built-in provider: `VT_LLM_*` in `stack.ts`, OpenAI-compatible with `env-model`. */
const ENVIRONMENT = 'OpenAI-compatible (environment)'
const ENVIRONMENT_MODEL = 'env-model'

const MESSAGE = 'Yesterday I went to the market with my sister.'
const REPLY = 'That sounds lovely! What did you buy at the market?'

const SAVED = 'Saved. It applies from the next conversation.'
const CORRECTIONS_FAILED =
  'Corrections are unavailable: The provider rejected the API key (HTTP 401). ' +
  'Check the Corrections task in Settings → Language model.'

/** The run's copy of the built UI, made by `global-setup.ts`. */
function builtUi(): string {
  const ui = process.env.VT_E2E_UI_DIR
  if (!ui) throw new Error('VT_E2E_UI_DIR is not set: run the tests with `just e2e`.')
  return ui
}

/** Every key the flows typed or seeded, and what it is for: none may come back out (below). */
const keys = new Map<string, string>()

/** A test key, built at runtime: secret scanners flag key-like literals. */
function testKey(prefix: string): string {
  const key = prefix.repeat(3) + randomBytes(6).toString('hex')
  keys.set(key, prefix)
  return key
}

/** Where the keys of `keys` appear in `text`, named by what they are for, never printed. */
function keysIn(text: string, where: string): string[] {
  return [...keys].filter(([key]) => text.includes(key)).map(([, owner]) => `${owner} in ${where}`)
}

/** The logs of the apis a flow started on its own database (the run's is `VT_E2E_API_LOG`). */
const apiLogs: string[] = []

/** What the api sent the browser during the current flow: response bodies, WebSocket frames. */
let received: { where: string; text: string }[] = []
let reading: Promise<unknown>[] = []

test.beforeEach(async ({ page, request }) => {
  received = []
  reading = []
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
      const text = typeof payload === 'string' ? payload : payload.toString('utf8')
      received.push({ where: `a frame of ${new URL(socket.url()).pathname}`, text })
    })
  })
  await resetWireMock()
  await forgetSettings(request)
})

test.afterEach(async ({ request }) => {
  await forgetSettings(request)
  // Anti-goal: a key in an api response or a WebSocket event, as the browser got them.
  await Promise.all(reading)
  expect(received.flatMap(({ where, text }) => keysIn(text, where))).toEqual([])
})

test.afterAll(async () => {
  // Anti-goal: a key in a log line. The api's log as its process wrote it (uvicorn's access log,
  // the warnings of failed corrections), which CI also uploads when a flow fails.
  const shared = process.env.VT_E2E_API_LOG
  if (!shared) throw new Error('VT_E2E_API_LOG is not set: run the tests with `just e2e`.')
  const logs = await Promise.all([shared, ...apiLogs].map((file) => readFile(file, 'utf8')))
  // The right file: every flow starts by forgetting the settings.
  expect(logs[0]).toContain('"DELETE /v1/llm/settings HTTP/1.1" 200')
  expect(logs.flatMap((text, index) => keysIn(text, `api log ${String(index)}`))).toEqual([])
})

test('upgrade keeps a saved provider working', async ({ page }, testInfo) => {
  // A second api, on its own database: building it and starting the api take a while.
  test.setTimeout(120_000)
  const wiremock = wiremockUrl()
  const cloud = `${wiremock}/cloud`
  const model = 'gpt-oss:120b'
  const key = testKey('olla')
  // The key must survive the migration: the chat stubs answer only a request that carries it.
  const authorization = `Bearer ${key}`
  await stub(
    ollamaTags(cloud, [model, 'qwen3-coder:480b']),
    openaiChat({ root: `${cloud}/v1`, model, task: 'conversation', answer: REPLY, authorization }),
    openaiChat({
      root: `${cloud}/v1`,
      model,
      task: 'corrections',
      answer: noMistakes(MESSAGE),
      authorization,
    }),
    openaiChat({ root: `${cloud}/v1`, model, task: 'test', answer: 'Hello!', authorization }),
  )

  // Ollama Cloud saved and active before the provider registry (revision 0003), with its key.
  const workDir = await mkdtemp(path.join(tmpdir(), 'vt-e2e-v0003-'))
  const port = await freePort()
  const base = `http://127.0.0.1:${String(port)}`
  const env = apiEnvironment({ port, workDir, wiremockUrl: wiremock, uiDir: builtUi() })
  await mkdir(testInfo.outputDir, { recursive: true })
  const logFile = testInfo.outputPath('api-v0003.log')
  apiLogs.push(logFile)
  try {
    await seedV0003Database(env, workDir, {
      active: 'ollama_cloud',
      providers: [{ kind: 'ollama_cloud', base_url: cloud, model, api_key: key }],
    })
    const api = await startApi(env, workDir, logFile)
    try {
      await waitForHealth(base, api, logFile)

      await openSettings(page, base)
      const listed = providers(page).getByRole('listitem').filter({ hasText: 'Ollama Cloud' })
      await expect(listed).toContainText(cloud)
      await expect(listed).toContainText(`key …${key.slice(-4)}`)
      await expect(chosen(providerSelect(page, 'Conversation'))).toHaveText('Ollama Cloud')
      await expect(modelField(page, 'Conversation')).toHaveValue(model)
      await expect(chosen(providerSelect(page, 'Corrections'))).toHaveText('Same as conversation')
      await expect(taskRow(page, 'Corrections').getByRole('textbox')).toHaveCount(0)

      await openPractice(page, base)
      await expect(page.getByText(`Ollama Cloud · ${model}`)).toBeVisible()
      await say(page, MESSAGE)
      await expect(conversation(page)).toContainText(REPLY)
      // Corrections follow the conversation: the same server and model check the message.
      await expect(conversation(page).getByText('Looks good')).toBeVisible()

      // The first change after the upgrade, a rename with the key field left empty, keeps the
      // key: the first save re-seals every key, and the test still reaches the server with it.
      await openSettings(page, base)
      await providers(page).getByRole('button', { name: 'Edit Ollama Cloud' }).click()
      const form = page.getByRole('form', { name: 'Edit Ollama Cloud' })
      await expect(form.getByLabel('Base URL', { exact: true })).toHaveValue(cloud)
      await form.getByLabel('Name', { exact: true }).fill('Ollama at work')
      await form.getByRole('button', { name: 'Save' }).click()
      await expect(form).toHaveCount(0)
      const renamed = providers(page).getByRole('listitem').filter({ hasText: 'Ollama at work' })
      await expect(renamed).toContainText(`key …${key.slice(-4)}`)
      await expect(chosen(providerSelect(page, 'Conversation'))).toHaveText('Ollama at work')
      const row = taskRow(page, 'Conversation')
      await row.getByRole('button', { name: 'Test conversation' }).click()
      await expect(row.getByText(/^Replied in \d+ ms$/)).toBeVisible()
    } finally {
      await stopProcess(api)
      await testInfo.attach('api log (v0003 database)', { path: logFile })
    }
  } finally {
    await rm(workDir, { recursive: true, force: true })
  }
})

test('two providers serve two tasks', async ({ page }) => {
  const wiremock = wiremockUrl()
  const hosted = `${wiremock}/hosted`
  const home = `${wiremock}/home/v1`
  await stub(
    anthropicModels(hosted, ['m-conv', 'm-large']),
    anthropicChat({ root: hosted, model: 'm-conv', task: 'conversation', answer: REPLY }),
    openaiModels(home, ['m-corr']),
    openaiChat({ root: home, model: 'm-corr', task: 'corrections', answer: noMistakes(MESSAGE) }),
  )

  await openSettings(page)
  await registerProvider(page, {
    preset: /^Anthropic(?!-)/,
    name: 'Hosted',
    baseUrl: hosted,
    apiKey: testKey('host'),
    models: 2,
  })
  await registerProvider(page, {
    preset: /^OpenAI-compatible/,
    name: 'Home llama',
    baseUrl: home,
    models: 1,
  })
  await assignTask(page, 'Conversation', 'Hosted', 'm-conv')
  await assignTask(page, 'Corrections', 'Home llama', 'm-corr')

  await openPractice(page)
  await expect(page.getByText('Hosted · m-conv')).toBeVisible()
  await say(page, MESSAGE)
  await expect(conversation(page)).toContainText(REPLY)
  await expect(conversation(page).getByText('Looks good')).toBeVisible()

  // Each model on its own server: the reply from Hosted, the correction from Home llama.
  const chats = (await turnChats()).map(
    (request) => `${new URL(request.url, wiremock).pathname} ${String(jsonBody(request).model)}`,
  )
  expect(chats.sort()).toEqual(['/home/v1/chat/completions m-corr', '/hosted/v1/messages m-conv'])
})

test('the common case: register a provider, pick its model, save', async ({ page }) => {
  // Anti-goal: a harder common case. One provider, corrections on "Same as conversation": no
  // more than registering it, picking the model and saving, against the real api.
  const local = `${wiremockUrl()}/local`
  const model = 'qwen3:8b'
  await stub(
    ollamaTags(local, ['gemma4:31b', model]),
    openaiChat({ root: `${local}/v1`, model, task: 'conversation', answer: REPLY }),
    openaiChat({ root: `${local}/v1`, model, task: 'corrections', answer: noMistakes(MESSAGE) }),
  )
  const changes: string[] = []
  page.on('request', (sent) => {
    const { pathname } = new URL(sent.url())
    if (sent.method() !== 'GET' && pathname.startsWith('/v1/')) {
      changes.push(`${sent.method()} ${pathname}`)
    }
  })

  // Register: the preset fills in the name; a local Ollama needs no key, and no Check.
  await openSettings(page)
  const block = providers(page)
  await block.getByRole('button', { name: 'Add provider' }).click()
  const form = page.getByRole('form', { name: 'Add a provider' })
  await form.getByRole('radio', { name: /^Ollama(?! Cloud)/ }).click()
  await expect(form.getByLabel('Name', { exact: true })).toHaveValue('Ollama')
  await form.getByLabel('Base URL', { exact: true }).fill(local)
  await form.getByRole('button', { name: 'Save' }).click()
  await expect(block.getByRole('button', { name: 'Edit Ollama' })).toBeVisible()

  // Pick it for the conversation: its models load on their own, and one click picks one.
  await providerSelect(page, 'Conversation').selectOption({ label: 'Ollama' })
  const row = taskRow(page, 'Conversation')
  await row.getByRole('button', { name: model, exact: true }).click()
  await expect(modelField(page, 'Conversation')).toHaveValue(model)
  await row.getByRole('button', { name: 'Save conversation' }).click()
  await expect(page.getByText(SAVED)).toBeVisible()
  expect(changes).toEqual(['POST /v1/llm/providers', 'PUT /v1/llm/tasks/conversation'])

  // The tutor runs on it, and the corrections follow it to the same server and model.
  await openPractice(page)
  await expect(page.getByText(`Ollama · ${model}`)).toBeVisible()
  await say(page, MESSAGE)
  await expect(conversation(page)).toContainText(REPLY)
  await expect(conversation(page).getByText('Looks good')).toBeVisible()
  const chats = await turnChats()
  expect(
    chats.map(
      (logged) => `${new URL(logged.url, local).pathname} ${String(jsonBody(logged).model)}`,
    ),
  ).toEqual([`/local/v1/chat/completions ${model}`, `/local/v1/chat/completions ${model}`])
})

test('a provider in use cannot be deleted', async ({ page, request }) => {
  const home = `${wiremockUrl()}/home/v1`
  await stub(openaiModels(home, ['m-corr']))
  const homeId = await registerViaApi(request, {
    name: 'Home llama',
    kind: 'openai_compatible',
    base_url: home,
  })
  await assignViaApi(request, 'corrections', homeId, 'm-corr')

  await openSettings(page)
  const block = providers(page)
  const homeLlama = block.getByRole('listitem').filter({ hasText: 'Home llama' })
  await deleteProvider(page, 'Home llama')
  const refusal = block.getByRole('alert').filter({ hasText: 'Could not delete' })
  await expect(refusal).toContainText('Home llama is used by Corrections')
  await expect(homeLlama).toHaveCount(1)

  // Corrections follow the conversation now (choosing that saves at once): nothing uses it.
  await providerSelect(page, 'Corrections').selectOption({ label: 'Same as conversation' })
  await expect(page.getByText(SAVED)).toBeVisible()
  await expect(chosen(providerSelect(page, 'Corrections'))).toHaveText('Same as conversation')

  await deleteProvider(page, 'Home llama')
  await expect(homeLlama).toHaveCount(0)
  await expect(refusal).toHaveCount(0)
  await expect(providerSelect(page, 'Corrections').getByRole('option')).toHaveText([
    'Same as conversation',
    ENVIRONMENT,
  ])
  const saved = await getSettings(request)
  expect(saved.providers.map((provider) => provider.name)).toEqual([ENVIRONMENT])
})

test('failing corrections are reported', async ({ page, request }) => {
  const wiremock = wiremockUrl()
  const hosted = `${wiremock}/hosted`
  const home = `${wiremock}/home/v1`
  const homeKey = testKey('home')
  await stub(
    anthropicChat({ root: hosted, model: 'm-conv', task: 'conversation', answer: REPLY }),
    // It repeats the key it refuses, as some servers do: the key must still not come out.
    openaiChatFails({ root: home, status: 401, message: `Incorrect API key: ${homeKey}` }),
  )
  const hostedId = await registerViaApi(request, {
    name: 'Hosted',
    kind: 'anthropic',
    base_url: hosted,
    api_key: testKey('host'),
  })
  const homeId = await registerViaApi(request, {
    name: 'Home llama',
    kind: 'openai_compatible',
    base_url: home,
    api_key: homeKey,
  })
  await assignViaApi(request, 'conversation', hostedId, 'm-conv')
  await assignViaApi(request, 'corrections', homeId, 'm-corr')

  await openPractice(page)
  await say(page, MESSAGE)
  // The conversation goes on without corrections, and Practice says where to fix them.
  await expect(conversation(page)).toContainText(REPLY)
  await expect(
    page.getByRole('alert').filter({ hasText: 'Corrections are unavailable' }),
  ).toHaveText(CORRECTIONS_FAILED)
})

test('reset returns to the environment', async ({ page, request }) => {
  const wiremock = wiremockUrl()
  const home = `${wiremock}/home/v1`
  await stub(
    openaiModels(home, ['m-home', 'm-corr']),
    openaiModels(`${wiremock}/env/v1`, [ENVIRONMENT_MODEL]),
  )
  const homeId = await registerViaApi(request, {
    name: 'Home llama',
    kind: 'openai_compatible',
    base_url: home,
    api_key: testKey('home'),
  })
  await assignViaApi(request, 'conversation', homeId, 'm-home')
  await assignViaApi(request, 'corrections', homeId, 'm-corr')

  await openSettings(page)
  await expect(chosen(providerSelect(page, 'Conversation'))).toHaveText('Home llama')
  await page.getByRole('button', { name: 'Reset to defaults' }).click()
  await page.getByRole('button', { name: 'Yes, reset' }).click()
  await expect(
    page.getByText('Back to the defaults from the environment. Saved keys were deleted.'),
  ).toBeVisible()

  // Only the built-in provider is left, and the tasks are back to their defaults.
  const listed = providers(page).getByRole('listitem')
  await expect(listed).toHaveCount(1)
  await expect(listed).toContainText(ENVIRONMENT)
  await expect(listed).toContainText('built-in')
  await expect(chosen(providerSelect(page, 'Conversation'))).toHaveText(ENVIRONMENT)
  await expect(modelField(page, 'Conversation')).toHaveValue(ENVIRONMENT_MODEL)
  await expect(chosen(providerSelect(page, 'Corrections'))).toHaveText('Same as conversation')
  await expect(page.getByRole('button', { name: 'Reset to defaults' })).toBeDisabled()
  await expect(page.getByText(/^Using the defaults from the environment/)).toBeVisible()

  // The api forgot them too, not only the screen.
  const saved = await getSettings(request)
  expect(saved.source).toBe('environment')
  expect(saved.providers.map((provider) => provider.name)).toEqual([ENVIRONMENT])
  expect(saved.tasks).toEqual([
    {
      task: 'conversation',
      provider_id: 'environment',
      model: ENVIRONMENT_MODEL,
      same_as_conversation: false,
    },
    { task: 'corrections', provider_id: null, model: null, same_as_conversation: true },
    { task: 'notes', provider_id: null, model: null, same_as_conversation: true },
    { task: 'material', provider_id: null, model: null, same_as_conversation: true },
  ])
})

// --- Settings → Language model ---

async function openSettings(page: Page, base = '') {
  await navigate(page, base, 'settings')
  await expect(providers(page)).toBeVisible()
}

const providers = (page: Page) => page.getByRole('region', { name: 'Providers' })

/** One task's row: a fieldset whose legend is the task's name. */
const taskRow = (page: Page, task: TaskLabel) =>
  page.getByRole('group', { name: task, exact: true })

const providerSelect = (page: Page, task: TaskLabel) =>
  page.getByRole('combobox', { name: `${task} provider` })

const modelField = (page: Page, task: TaskLabel) =>
  taskRow(page, task).getByRole('textbox', { name: 'Model', exact: true })

/** The option a select shows. */
const chosen = (select: Locator) => select.locator('option:checked')

/** Add a provider through the form: preset, name, URL, key; check that it lists its models. */
async function registerProvider(
  page: Page,
  {
    preset,
    name,
    baseUrl,
    apiKey,
    models,
  }: { preset: RegExp; name: string; baseUrl: string; apiKey?: string; models: number },
) {
  const block = providers(page)
  await block.getByRole('button', { name: 'Add provider' }).click()
  const form = page.getByRole('form', { name: 'Add a provider' })
  await form.getByRole('radio', { name: preset }).click()
  await form.getByLabel('Name', { exact: true }).fill(name)
  await form.getByLabel('Base URL', { exact: true }).fill(baseUrl)
  if (apiKey !== undefined) await form.getByLabel(/^API key/).fill(apiKey)
  await form.getByRole('button', { name: 'Check' }).click()
  await expect(form.getByRole('status')).toHaveText(`${String(models)} models available.`)
  await form.getByRole('button', { name: 'Save' }).click()
  await expect(form).toHaveCount(0)
  await expect(block.getByRole('button', { name: `Edit ${name}` })).toBeVisible()
}

/** Put a task on a provider and a model, and save it. */
async function assignTask(page: Page, task: TaskLabel, provider: string, model: string) {
  await providerSelect(page, task).selectOption({ label: provider })
  await modelField(page, task).fill(model)
  const saved = page.waitForResponse(
    (response) =>
      response.request().method() === 'PUT' &&
      new URL(response.url()).pathname === `/v1/llm/tasks/${task.toLowerCase()}`,
  )
  await taskRow(page, task)
    .getByRole('button', { name: `Save ${task.toLowerCase()}` })
    .click()
  expect((await saved).ok()).toBe(true)
  await expect(page.getByText(SAVED)).toBeVisible()
  // The row starts again from what was saved.
  await expect(chosen(providerSelect(page, task))).toHaveText(provider)
  await expect(modelField(page, task)).toHaveValue(model)
}

async function deleteProvider(page: Page, name: string) {
  const block = providers(page)
  await block.getByRole('button', { name: `Delete ${name}` }).click()
  await expect(block.getByText(`Delete ${name}?`)).toBeVisible()
  await block.getByRole('button', { name: 'Delete', exact: true }).click()
}

// --- Practice ---

/**
 * Practice, once the conversation has started. The speech models are not on the mock, so the
 * tutor's voice is off (Practice offers to set it up), and the replies come as text only.
 */
async function openPractice(page: Page, base = '') {
  await navigate(page, base, 'practice')
  await expect(page.getByRole('link', { name: "Set up the tutor's voice" })).toBeVisible()
  await expect(page.getByRole('textbox', { name: 'Message' })).toBeEnabled()
}

async function say(page: Page, text: string) {
  const message = page.getByRole('textbox', { name: 'Message' })
  await message.fill(text)
  await message.press('Enter')
  await expect(conversation(page)).toContainText(text)
}

const conversation = (page: Page) => page.getByRole('list', { name: 'Conversation' })

/**
 * The chats of this flow's turns, oldest first: replies and corrections, told apart by their
 * prompts. Not the note-taker's: a flow's conversation ends only as its page closes, after its
 * `afterEach` has forgotten its providers, so the Notes pass for it runs on the environment's
 * provider and may reach the mock while the next flow runs.
 */
async function turnChats(): Promise<LoggedRequest[]> {
  const turns = [PROMPT_PHRASE.conversation, PROMPT_PHRASE.corrections]
  return (await journal()).filter(
    (logged) => logged.method === 'POST' && turns.some((phrase) => logged.body.includes(phrase)),
  )
}

/** The app routes in the URL's hash (`/#/settings`): the api serves only the UI's files. */
async function navigate(page: Page, base: string, route: 'settings' | 'practice') {
  await page.goto(`${base}/#/${route}`)
}

// --- The api, for what a flow only needs as its starting point ---

async function forgetSettings(request: APIRequestContext) {
  await json(await request.delete('/v1/llm/settings'))
}

async function getSettings(request: APIRequestContext): Promise<Settings> {
  return json<Settings>(await request.get('/v1/llm/settings'))
}

/** Register a provider; returns its id. */
async function registerViaApi(request: APIRequestContext, provider: ProviderCreate) {
  const settings = await json<Settings>(await request.post('/v1/llm/providers', { data: provider }))
  const registered = settings.providers.find((candidate) => candidate.name === provider.name)
  if (!registered) throw new Error(`${provider.name} is not in the registry after adding it`)
  return registered.id
}

async function assignViaApi(
  request: APIRequestContext,
  task: 'conversation' | 'corrections',
  providerId: string,
  model: string,
) {
  await json(
    await request.put(`/v1/llm/tasks/${task}`, {
      data: { provider_id: providerId, model, same_as_conversation: false },
    }),
  )
}

async function json<T = unknown>(response: APIResponse): Promise<T> {
  if (!response.ok()) {
    throw new Error(`${response.url()}: HTTP ${String(response.status())} ${await response.text()}`)
  }
  return (await response.json()) as T
}
