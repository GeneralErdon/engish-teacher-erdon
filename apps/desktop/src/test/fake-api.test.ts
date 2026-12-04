import { describe, expect, it } from 'vitest'

import type { Schemas } from '@/lib/api/client'

import {
  ANTHROPIC_AT_WORK,
  API_HOME,
  API_WORKDIR,
  DASHBOARD,
  ENVIRONMENT,
  FIRST_RUN,
  LIBRARY,
  LIBRARY_MODIFIED,
  LLAMA_AT_HOME,
  LOCAL_CHAT,
  NOTEBOOK,
  NOTES_DIR,
  ODD_NOTE,
  PROTECTED_REASON,
  READ_ONLY_MESSAGE,
  RECOGNITION_ITEM,
  REJECTED_KEY,
  SAME_FOLDER,
  SETUP_READY,
  SYSTEM,
  VOICE_ITEM,
  chatItem,
  fakeApi,
  notListable,
  savedSettings,
  unreachable,
  unusableFolder,
  writeVerdicts,
  type ExerciseRecord,
  type FakeApi,
} from './fake-api'
import { TEST_KEY } from './language-model'

/** The fake's own answer, as the UI's `fetch` would get it. */
async function call(api: FakeApi, method: string, path: string, body?: unknown) {
  const response = await api.fetch(
    new Request(`http://api.test${path}`, {
      method,
      headers: { 'Content-Type': 'application/json' },
      body: body === undefined ? null : JSON.stringify(body),
    }),
  )
  return { status: response.status, body: (await response.json()) as unknown }
}

function withProviders() {
  const api = fakeApi()
  api.settings = savedSettings([ANTHROPIC_AT_WORK, LLAMA_AT_HOME], {
    conversation: ['anthropic-work', 'claude-sonnet-4-5'],
  })
  return api
}

/** The fake keeps to the api's rules (`vt_api.domain.llm`), so the UI tests can trust it. */
describe('fakeApi: language model routes', () => {
  it('starts from the environment, saves changes, and reset forgets them', async () => {
    const api = fakeApi()
    expect((await call(api, 'GET', '/v1/llm/settings')).body).toEqual(ENVIRONMENT)

    const added = await call(api, 'POST', '/v1/llm/providers', {
      name: 'Home',
      kind: 'openai_compatible',
      base_url: 'http://localhost:8080/v1/',
      api_key: null,
    })
    expect(added.status).toBe(200)
    expect(added.body).toMatchObject({
      source: 'saved',
      providers: [
        { id: 'environment' },
        { name: 'Home', base_url: 'http://localhost:8080/v1', api_key_set: false },
      ],
    })

    expect((await call(api, 'DELETE', '/v1/llm/settings')).body).toEqual(ENVIRONMENT)
    expect(api.calls('GET /v1/llm/settings')).toBe(1)
  })

  it('refuses a name taken without regard to case or surrounding spaces', async () => {
    const answer = await call(withProviders(), 'POST', '/v1/llm/providers', {
      name: ' ANTHROPIC at Work ',
      kind: 'anthropic',
      base_url: 'https://api.anthropic.com',
      api_key: TEST_KEY,
    })

    expect(answer).toEqual({
      status: 422,
      body: { detail: 'A provider named ANTHROPIC at Work already exists.' },
    })
  })

  it('keeps the environment provider read-only, even while a task uses it', async () => {
    const api = fakeApi()
    const update = { name: 'Mine', base_url: 'http://llm:8080/v1' }

    expect(await call(api, 'PUT', '/v1/llm/providers/environment', update)).toEqual({
      status: 422,
      body: { detail: READ_ONLY_MESSAGE },
    })
    expect(await call(api, 'DELETE', '/v1/llm/providers/environment')).toEqual({
      status: 422,
      body: { detail: READ_ONLY_MESSAGE },
    })
    expect((await call(api, 'DELETE', '/v1/llm/providers/nobody')).status).toBe(404)
  })

  it('refuses to delete a provider in use, naming the tasks that use it directly', async () => {
    const api = withProviders()
    await call(api, 'PUT', '/v1/llm/tasks/corrections', {
      provider_id: 'anthropic-work',
      model: 'claude-haiku-4-5',
    })

    expect(await call(api, 'DELETE', '/v1/llm/providers/anthropic-work')).toEqual({
      status: 409,
      body: {
        detail:
          'Anthropic at work is used by Conversation and Corrections: choose another provider for them first.',
        tasks: ['conversation', 'corrections'],
      },
    })

    // Following the conversation does not count as using it.
    await call(api, 'PUT', '/v1/llm/tasks/corrections', { same_as_conversation: true })
    expect((await call(api, 'DELETE', '/v1/llm/providers/anthropic-work')).body).toMatchObject({
      detail: 'Anthropic at work is used by Conversation: choose another provider for it first.',
      tasks: ['conversation'],
    })

    await call(api, 'PUT', '/v1/llm/tasks/conversation', {
      provider_id: 'environment',
      model: 'gemma-3-4b-it-q4',
    })
    expect((await call(api, 'DELETE', '/v1/llm/providers/anthropic-work')).status).toBe(200)
    expect(api.settings.providers.map((p) => p.id)).toEqual(['environment', 'llama-home'])
  })

  it('names Notes and Material when they use a provider, as the api does', async () => {
    const api = withProviders()
    for (const task of ['material', 'notes']) {
      await call(api, 'PUT', `/v1/llm/tasks/${task}`, {
        provider_id: 'llama-home',
        model: 'qwen3:8b',
      })
    }

    expect(await call(api, 'DELETE', '/v1/llm/providers/llama-home')).toEqual({
      status: 409,
      body: {
        detail:
          'llama.cpp at home is used by Notes and Material: choose another provider for them first.',
        tasks: ['notes', 'material'],
      },
    })
    expect(api.settings.tasks.map((view) => view.task)).toEqual([
      'conversation',
      'corrections',
      'notes',
      'material',
    ])
  })

  it('keeps a key for the same URL, and drops it when the URL changes without a new one', async () => {
    const api = withProviders()
    const update = (base_url: string, api_key?: string | null) =>
      call(api, 'PUT', '/v1/llm/providers/llama-home', {
        name: 'llama.cpp at home',
        base_url,
        ...(api_key === undefined ? {} : { api_key }),
      })

    await update('http://localhost:8080/v1', TEST_KEY)
    expect(api.settings.providers[2]).toMatchObject({ api_key_set: true, api_key_hint: '…3456' })
    await update('http://localhost:8080/v1', null)
    expect(api.settings.providers[2]).toMatchObject({ api_key_set: true, api_key_hint: '…3456' })
    await update('http://other:8080/v1')
    expect(api.settings.providers[2]).toMatchObject({ api_key_set: false, api_key_hint: null })

    // A preset that requires a key refuses to lose it.
    expect(
      await call(api, 'PUT', '/v1/llm/providers/anthropic-work', {
        name: 'Anthropic at work',
        base_url: 'https://proxy.example',
      }),
    ).toEqual({ status: 422, body: { detail: 'Anthropic needs an API key.' } })
  })

  it('reuses a saved key to list models only for the same provider and URL', async () => {
    const api = withProviders()
    const list = (connection: object) =>
      call(api, 'POST', '/v1/llm/models', {
        kind: 'anthropic',
        base_url: 'https://api.anthropic.com',
        ...connection,
      })

    expect(await list({ provider_id: 'anthropic-work' })).toEqual({
      status: 200,
      body: { models: ['claude-haiku-4-5', 'claude-opus-5-5', 'claude-sonnet-4-5'] },
    })
    for (const connection of [
      {},
      { provider_id: 'nobody' },
      { provider_id: 'anthropic-work', base_url: 'https://proxy.example' },
      { provider_id: 'anthropic-work', api_key: '' },
    ]) {
      expect(await list(connection)).toEqual({ status: 502, body: { detail: REJECTED_KEY } })
    }
    expect((await list({ api_key: TEST_KEY })).status).toBe(200)

    expect((await call(api, 'GET', '/v1/llm/providers/llama-home/models')).body).toEqual({
      models: ['gemma4:31b', 'gpt-oss:120b', 'qwen3:8b'],
    })
    expect(api.calls('GET /v1/llm/providers/llama-home/models')).toBe(1)
  })

  it("answers malformed bodies with the api's ValidationProblem, never the input", async () => {
    const api = fakeApi()

    const extra = await call(api, 'POST', '/v1/llm/providers', {
      name: 'x',
      kind: 'openai_compatible',
      base_url: 'ftp://x',
      api_key: `two ${TEST_KEY}`,
      model: 'm',
    })
    expect(extra.status).toBe(422)
    // Pydantic's order: each field's issue in the contract's field order, extra fields last.
    expect(extra.body).toEqual({
      detail: [
        {
          loc: ['body', 'base_url'],
          msg: "URL scheme should be 'http' or 'https'",
          type: 'url_scheme',
        },
        {
          loc: ['body', 'api_key'],
          msg: 'Value error, An API key has no spaces or special characters inside: paste it again.',
          type: 'value_error',
        },
        { loc: ['body', 'model'], msg: 'Extra inputs are not permitted', type: 'extra_forbidden' },
      ],
    })
    expect(JSON.stringify(extra.body)).not.toContain(TEST_KEY)

    expect(
      (await call(api, 'POST', '/v1/llm/test', { provider_id: 'environment', model: 'a b' }))
        .status,
    ).toBe(422)
    expect(
      (await call(api, 'PUT', '/v1/llm/tasks/not-a-task', { same_as_conversation: true })).status,
    ).toBe(422)
    expect(
      await call(api, 'PUT', '/v1/llm/tasks/conversation', { same_as_conversation: true }),
    ).toEqual({ status: 422, body: { detail: 'Conversation needs its own provider and model.' } })
    expect(
      (await call(api, 'PUT', '/v1/llm/tasks/corrections', { provider_id: 'environment' })).body,
    ).toEqual({
      detail: [
        {
          loc: ['body'],
          msg: 'Value error, give both provider_id and model, or same_as_conversation',
          type: 'value_error',
        },
      ],
    })
    expect(
      await call(api, 'PUT', '/v1/llm/tasks/corrections', { provider_id: 'nobody', model: 'm' }),
    ).toEqual({ status: 404, body: { detail: 'No provider with id nobody.' } })
  })
})

/**
 * The api's own words, letter for letter: `services/api/tests/integration/test_llm_api.py` pins
 * the same answers from the real routes (`test_the_ui_fake_imitates_*`). The UI shows these
 * messages, so a UI test only proves what the user reads while both agree.
 */
describe('fakeApi: answers as the api does, to the letter', () => {
  const PRESET_KINDS =
    "Input should be 'ollama', 'ollama_cloud', 'openai', 'anthropic', 'gemini', " +
    "'openai_compatible' or 'anthropic_compatible'"

  it.each([
    {
      what: 'a preset outside the catalogue',
      method: 'POST',
      path: '/v1/llm/models',
      body: { kind: 'openai-ish', base_url: 'http://x.example' },
      issues: [{ loc: ['body', 'kind'], msg: PRESET_KINDS, type: 'literal_error' }],
    },
    {
      what: 'a task that does not exist',
      method: 'PUT',
      path: '/v1/llm/tasks/not-a-task',
      body: { same_as_conversation: true },
      issues: [
        {
          loc: ['path', 'task'],
          msg: "Input should be 'conversation', 'corrections', 'notes' or 'material'",
          type: 'literal_error',
        },
      ],
    },
    {
      what: 'same_as_conversation sent as null',
      method: 'PUT',
      path: '/v1/llm/tasks/corrections',
      body: { provider_id: 'environment', model: 'm', same_as_conversation: null },
      issues: [
        {
          loc: ['body', 'same_as_conversation'],
          msg: 'Input should be a valid boolean',
          type: 'bool_type',
        },
      ],
    },
    {
      what: 'a provider id too long',
      method: 'POST',
      path: '/v1/llm/models',
      body: {
        kind: 'openai_compatible',
        base_url: 'http://x.example',
        provider_id: 'a'.repeat(41),
      },
      issues: [
        {
          loc: ['body', 'provider_id'],
          msg: 'String should have at most 40 characters',
          type: 'string_too_long',
        },
      ],
    },
    {
      what: 'an empty provider id',
      method: 'POST',
      path: '/v1/llm/models',
      body: { kind: 'openai_compatible', base_url: 'http://x.example', provider_id: '' },
      issues: [
        {
          loc: ['body', 'provider_id'],
          msg: 'String should have at least 1 character',
          type: 'string_too_short',
        },
      ],
    },
    {
      what: 'a key over 500 characters',
      method: 'POST',
      path: '/v1/llm/providers',
      body: {
        name: 'x',
        kind: 'openai_compatible',
        base_url: 'http://x.example',
        api_key: 'k'.repeat(501),
      },
      issues: [
        {
          loc: ['body', 'api_key'],
          msg: 'Value should have at most 500 items after validation, not 501',
          type: 'too_long',
        },
      ],
    },
    {
      what: 'a key with a byte-order mark, which Python does not strip',
      method: 'POST',
      path: '/v1/llm/providers',
      body: {
        name: 'x',
        kind: 'openai_compatible',
        base_url: 'http://x.example',
        api_key: `\ufeff${TEST_KEY}`,
      },
      issues: [
        {
          loc: ['body', 'api_key'],
          msg: 'Value error, An API key has no spaces or special characters inside: paste it again.',
          type: 'value_error',
        },
      ],
    },
    {
      what: 'an empty base URL',
      method: 'POST',
      path: '/v1/llm/models',
      body: { kind: 'openai_compatible', base_url: '' },
      issues: [
        {
          loc: ['body', 'base_url'],
          msg: 'Input should be a valid URL, input is empty',
          type: 'url_parsing',
        },
      ],
    },
    {
      what: 'no body at all',
      method: 'POST',
      path: '/v1/llm/providers',
      body: undefined,
      issues: [{ loc: ['body'], msg: 'Field required', type: 'missing' }],
    },
    {
      what: 'a list for a body: only the body is refused, not each field',
      method: 'POST',
      path: '/v1/llm/models',
      body: ['http://x.example'],
      issues: [
        {
          loc: ['body'],
          msg: 'Input should be a valid dictionary or object to extract fields from',
          type: 'model_attributes_type',
        },
      ],
    },
    {
      what: 'several issues: the fields in order, then the extra ones',
      method: 'PUT',
      path: '/v1/llm/tasks/corrections',
      body: { extra: 1, same_as_conversation: null, model: '', provider_id: 'a'.repeat(41) },
      issues: [
        {
          loc: ['body', 'provider_id'],
          msg: 'String should have at most 40 characters',
          type: 'string_too_long',
        },
        {
          loc: ['body', 'model'],
          msg: 'String should have at least 1 character',
          type: 'string_too_short',
        },
        {
          loc: ['body', 'same_as_conversation'],
          msg: 'Input should be a valid boolean',
          type: 'bool_type',
        },
        { loc: ['body', 'extra'], msg: 'Extra inputs are not permitted', type: 'extra_forbidden' },
      ],
    },
  ])('refuses $what as the api does', async ({ method, path, body, issues }) => {
    const api = fakeApi()

    expect(await call(api, method, path, body)).toEqual({ status: 422, body: { detail: issues } })
    expect(api.settings).toEqual(ENVIRONMENT)
  })

  it('stores names, URLs and keys as the api reads them', async () => {
    const api = fakeApi()
    const add = (name: string, base_url: string, api_key: string | null = null) =>
      call(api, 'POST', '/v1/llm/providers', { name, kind: 'openai_compatible', base_url, api_key })
    const last = () => api.settings.providers.at(-1)

    // URLs as the WHATWG URL standard normalizes them, which pydantic's AnyHttpUrl follows.
    expect((await add('Home', 'HTTP://LocalHost:80/v1/')).status).toBe(200)
    expect(last()).toMatchObject({ name: 'Home', base_url: 'http://localhost/v1' })
    expect((await add('Short', 'http:example.com')).status).toBe(200)
    expect(last()?.base_url).toBe('http://example.com')
    expect((await add('Spaced', '  http://spaced.example/v1  ')).status).toBe(200)
    expect(last()?.base_url).toBe('http://spaced.example/v1')

    // Names lose Unicode White_Space at both ends and are compared under casefold.
    expect((await add('\u00a0Strasse\u3000', 'http://a.example')).status).toBe(200)
    expect(last()?.name).toBe('Strasse')
    expect(await add('Straße', 'http://b.example')).toEqual({
      status: 422,
      body: { detail: 'A provider named Straße already exists.' },
    })

    // Lengths count code points: 60 llamas fit, 61 do not.
    expect((await add('🦙'.repeat(60), 'http://c.example')).status).toBe(200)
    expect((await add('🦙'.repeat(61), 'http://d.example')).body).toEqual({
      detail: [
        {
          loc: ['body', 'name'],
          msg: 'String should have at most 60 characters',
          type: 'string_too_long',
        },
      ],
    })

    // A key loses what Python's str.strip() takes, U+001F and U+0085 included.
    expect((await add('Keyed', 'http://e.example', `\u001f${TEST_KEY}\u0085`)).status).toBe(200)
    expect(last()).toMatchObject({ api_key_set: true, api_key_hint: '…3456' })

    // The old catalogue route: the path only registers now.
    expect(await call(api, 'GET', '/v1/llm/providers')).toEqual({
      status: 405,
      body: { detail: 'Method Not Allowed' },
    })
  })
})

/** The notebook routes keep to `vt_api.http.notebook` and `NotebookService`. */
describe('fakeApi: notebook routes', () => {
  it('starts from the environment folder, saves one, and null goes back to it', async () => {
    const api = fakeApi()
    expect(await call(api, 'GET', '/v1/notebook')).toEqual({ status: 200, body: NOTEBOOK })

    // `~` is the api user's home; repeated and trailing slashes go, as pathlib drops them.
    const saved = await call(api, 'PUT', '/v1/notebook', {
      folder: ' ~/notes//english/ ',
      auto_material: true,
    })
    expect(saved).toEqual({
      status: 200,
      body: {
        ...NOTEBOOK,
        folder: `${API_HOME}/notes/english`,
        folder_source: 'saved',
        auto_material: true,
      },
    })
    expect(api.notebook).toEqual(saved.body)

    // A blank folder is null, and `auto_material` may be left out.
    expect((await call(api, 'PUT', '/v1/notebook', { folder: '   ' })).body).toEqual(NOTEBOOK)
    expect((await call(api, 'PUT', '/v1/notebook', { folder: null })).body).toEqual(NOTEBOOK)
  })

  it('reads another learning folder once it is saved, and the first one again after null', async () => {
    const api = fakeApi()
    const spanish = {
      library: { notes: { 'Plan.md': '# Plan\n' }, folders: [] },
      dashboard: { ...DASHBOARD, week_sessions: 1 },
    }
    api.learningFolders.set(`${API_HOME}/spanish`, spanish)
    const tree = async () =>
      ((await call(api, 'GET', '/v1/library/tree')).body as Schemas['LibraryTree']).entries.map(
        (entry) => entry.path,
      )

    await call(api, 'PUT', '/v1/notebook', { folder: '~/spanish', auto_material: false })
    expect(await tree()).toEqual(['Plan.md'])
    expect((await call(api, 'GET', '/v1/library/dashboard')).body).toEqual(spanish.dashboard)
    // Saving the folder in use again changes nothing.
    await call(api, 'PUT', '/v1/notebook', { folder: '~/spanish', auto_material: true })
    expect(await tree()).toEqual(['Plan.md'])

    await call(api, 'PUT', '/v1/notebook', { folder: null, auto_material: false })
    expect((await tree()).toSorted()).toEqual(
      [...LIBRARY.folders, ...Object.keys(LIBRARY.notes)].toSorted(),
    )
    expect((await call(api, 'GET', '/v1/library/dashboard')).body).toEqual(DASHBOARD)
    expect(api.learningFolders.get(`${API_HOME}/spanish`)).toEqual(spanish)
  })

  it('keeps reading the same notes when the folder saved has none of its own', async () => {
    const api = fakeApi()
    api.library.notes['Mine.md'] = '# Mine\n'

    await call(api, 'PUT', '/v1/notebook', { folder: '/srv/notes', auto_material: false })

    expect(api.library.notes['Mine.md']).toBe('# Mine\n')
    expect(api.learningFolders.size).toBe(0)
  })

  it('refuses a relative folder, an unknown home and a folder it cannot write', async () => {
    const api = fakeApi()
    api.unusableFolders.add('/root/notes')
    const save = (folder: string) =>
      call(api, 'PUT', '/v1/notebook', { folder, auto_material: false })

    expect(await save('notes')).toEqual({
      status: 422,
      body: { detail: 'The folder must be an absolute path.' },
    })
    expect(await save('~nobody/notes')).toEqual({
      status: 422,
      body: { detail: 'The folder cannot be used: Could not determine home directory.' },
    })
    expect(await save('/root/notes/')).toEqual({
      status: 422,
      body: { detail: unusableFolder() },
    })
    expect(await save('/tmp/a\0b')).toEqual({
      status: 422,
      body: { detail: 'The learning folder could not be used: embedded null byte.' },
    })
    // Nothing was saved.
    expect(api.notebook).toEqual(NOTEBOOK)
  })

  it("answers malformed settings with the api's ValidationProblem", async () => {
    const api = fakeApi()

    expect(
      await call(api, 'PUT', '/v1/notebook', {
        folder: '/x'.repeat(513),
        auto_material: null,
        color: 'red',
      }),
    ).toEqual({
      status: 422,
      body: {
        detail: [
          {
            loc: ['body', 'folder'],
            msg: 'String should have at most 1024 characters',
            type: 'string_too_long',
          },
          {
            loc: ['body', 'auto_material'],
            msg: 'Input should be a valid boolean',
            type: 'bool_type',
          },
          {
            loc: ['body', 'color'],
            msg: 'Extra inputs are not permitted',
            type: 'extra_forbidden',
          },
        ],
      },
    })
    expect(api.notebook).toEqual(NOTEBOOK)
  })

  it('queues a request with 202, and refuses a blank or long one', async () => {
    const api = fakeApi()

    const queued = await call(api, 'POST', '/v1/notebook/requests', { text: ' Phrasal verbs ' })
    expect(queued).toEqual({ status: 202, body: { ...NOTEBOOK, pending_requests: 1 } })

    for (const [text, msg, type] of [
      ['  ', 'String should have at least 1 character', 'string_too_short'],
      ['a'.repeat(501), 'String should have at most 500 characters', 'string_too_long'],
    ]) {
      expect(await call(api, 'POST', '/v1/notebook/requests', { text })).toEqual({
        status: 422,
        body: { detail: [{ loc: ['body', 'text'], msg, type }] },
      })
    }
    expect(api.notebook.pending_requests).toBe(1)
  })

  // `MaterialRequest.text`: `strip_whitespace`, then 1–500 characters as Python counts them.
  it('counts a request after stripping its spaces, in characters, not UTF-16 units', async () => {
    const api = fakeApi()
    const request = (body: unknown) => call(api, 'POST', '/v1/notebook/requests', body)

    expect((await request({ text: ` ${'a'.repeat(500)}\n` })).status).toBe(202)
    expect((await request({ text: '🦙'.repeat(500) })).status).toBe(202)
    expect(await request({ text: ' 　\t' })).toEqual({
      status: 422,
      body: {
        detail: [
          {
            loc: ['body', 'text'],
            msg: 'String should have at least 1 character',
            type: 'string_too_short',
          },
        ],
      },
    })
    expect(await request({ text: 42, more: true })).toEqual({
      status: 422,
      body: {
        detail: [
          { loc: ['body', 'text'], msg: 'Input should be a valid string', type: 'string_type' },
          { loc: ['body', 'more'], msg: 'Extra inputs are not permitted', type: 'extra_forbidden' },
        ],
      },
    })
    expect(api.notebook.pending_requests).toBe(2)
  })

  it('dismisses a failed request, and answers 404 for one it does not know', async () => {
    const api = fakeApi()
    const kept = { id: 'r2', text: 'A guide to phrasal verbs', error: 'Timed out.' }
    api.notebook.failed_requests = [
      { id: 'r1', text: 'Exercises on the past simple', error: 'Timed out.' },
      kept,
    ]

    expect(await call(api, 'DELETE', '/v1/notebook/requests/r1')).toEqual({
      status: 200,
      body: { ...NOTEBOOK, failed_requests: [kept] },
    })
    expect(await call(api, 'DELETE', '/v1/notebook/requests/r1')).toEqual({
      status: 404,
      body: { detail: 'No failed request with id r1.' },
    })
    expect(api.calls('DELETE /v1/notebook/requests/r1')).toBe(2)
  })
})

/**
 * `GET /v1/notebook/folders` keeps to `NotebookService.folders`, `LocalFolderBrowser` and
 * `FolderNotListableError`: folder names only, and the api's own 422 text.
 */
describe('fakeApi: the folder browser', () => {
  const browse = (api: FakeApi, path?: string) =>
    call(
      api,
      'GET',
      path === undefined
        ? '/v1/notebook/folders'
        : `/v1/notebook/folders?path=${encodeURIComponent(path)}`,
    )

  it('with no path, lists the folder in use, else the home; an empty path is the working folder', async () => {
    const api = fakeApi()

    expect(await browse(api)).toEqual({
      status: 200,
      body: { path: NOTES_DIR, parent: '/data', folders: ['exercises', 'guides', 'sessions'] },
    })

    // A saved folder that is gone (a drive unplugged): the api user's home.
    api.notebook = { ...api.notebook, folder: '/media/usb/notes', folder_source: 'saved' }
    expect(await browse(api)).toEqual({
      status: 200,
      body: { path: API_HOME, parent: '/home', folders: ['Documents', 'english', 'notes'] },
    })

    // `?path=` is not "no path": pathlib takes "" as the working folder.
    expect(await browse(api, '')).toEqual({
      status: 200,
      body: { path: API_WORKDIR, parent: '/', folders: [] },
    })
  })

  it('goes into folders and up to the root, whose parent is null', async () => {
    const api = fakeApi()

    expect(await browse(api, `${API_HOME}/notes`)).toEqual({
      status: 200,
      body: { path: `${API_HOME}/notes`, parent: API_HOME, folders: ['Spanish'] },
    })
    expect(await browse(api, `${API_HOME}/notes/Spanish`)).toEqual({
      status: 200,
      body: { path: `${API_HOME}/notes/Spanish`, parent: `${API_HOME}/notes`, folders: [] },
    })
    expect(await browse(api, '/home')).toEqual({
      status: 200,
      body: { path: '/home', parent: '/', folders: ['learner'] },
    })
    expect(await browse(api, '/')).toEqual({
      status: 200,
      body: { path: '/', parent: null, folders: ['app', 'data', 'home'] },
    })
  })

  it('takes ~, repeated slashes, . parts and a trailing slash as pathlib does', async () => {
    const api = fakeApi()
    const home = { path: API_HOME, parent: '/home', folders: ['Documents', 'english', 'notes'] }

    expect((await browse(api, '~')).body).toEqual(home)
    expect((await browse(api, '~/')).body).toEqual(home)
    expect((await browse(api, '/home///learner/./')).body).toEqual(home)
    expect((await browse(api, '~/notes/')).body).toMatchObject({ path: `${API_HOME}/notes` })
    // Relative: from the api's working folder.
    expect(await browse(api, 'notes')).toEqual({
      status: 422,
      body: { detail: '/app/notes is not a folder that can be read (it does not exist).' },
    })
  })

  it("answers 422 with the api's reason for a folder that is missing, unreadable or nobody's home", async () => {
    const api = fakeApi()
    api.computerFolders.push(`${API_HOME}/private`)
    api.unreadableFolders.add(`${API_HOME}/private`)

    // Listed in its parent (names only), refused when opened.
    expect((await browse(api, API_HOME)).body).toMatchObject({
      folders: ['Documents', 'english', 'notes', 'private'],
    })
    expect(await browse(api, `${API_HOME}/private`)).toEqual({
      status: 422,
      body: {
        detail: '/home/learner/private is not a folder that can be read (Permission denied).',
      },
    })
    expect(await browse(api, `${API_HOME}/nope/`)).toEqual({
      status: 422,
      body: { detail: notListable(`${API_HOME}/nope`, 'it does not exist') },
    })
    expect(await browse(api, '~nobody//notes/')).toEqual({
      status: 422,
      body: {
        detail:
          '~nobody/notes is not a folder that can be read (Could not determine home directory).',
      },
    })
    expect(notListable('/x', 'Permission denied. ')).toBe(
      '/x is not a folder that can be read (Permission denied).',
    )
  })

  it('an unreadable folder in use falls back to the home too', async () => {
    const api = fakeApi()
    api.unreadableFolders.add(NOTES_DIR)

    expect((await browse(api)).body).toMatchObject({ path: API_HOME })
  })

  it('sorts ignoring case, hides dot-folders, keeps names as written, and lists at most 500', async () => {
    const api = fakeApi()
    const odd = `${API_HOME}/notes/Guía #2 100%?`
    api.computerFolders.push(
      `${API_HOME}/notes/apuntes`,
      `${API_HOME}/notes/.obsidian`,
      `${odd}/Unidad 1`,
    )

    expect((await browse(api, `${API_HOME}/notes`)).body).toEqual({
      path: `${API_HOME}/notes`,
      parent: API_HOME,
      folders: ['apuntes', 'Guía #2 100%?', 'Spanish'],
    })
    expect(await browse(api, odd)).toEqual({
      status: 200,
      body: { path: odd, parent: `${API_HOME}/notes`, folders: ['Unidad 1'] },
    })

    const many = Array.from(
      { length: 501 },
      (_, index) => `/srv/many/f${String(index).padStart(3, '0')}`,
    )
    api.computerFolders.push(...many)
    const listed = (await browse(api, '/srv/many')).body as Schemas['FolderListing']
    expect(listed.folders).toHaveLength(500)
    expect(listed.folders.at(-1)).toBe('f499')
  })

  it('saving a folder makes it, so the browser finds it; a refused one is not made', async () => {
    const api = fakeApi()
    api.unusableFolders.add('/root/notes')

    expect((await browse(api, '/tmp/x')).status).toBe(422)
    await call(api, 'PUT', '/v1/notebook', { folder: '/tmp/x/', auto_material: false })
    await call(api, 'PUT', '/v1/notebook', { folder: '/root/notes', auto_material: false })

    expect(await browse(api, '/tmp/x')).toEqual({
      status: 200,
      body: { path: '/tmp/x', parent: '/tmp', folders: [] },
    })
    expect((await browse(api, '/root/notes')).status).toBe(422)
    // With no path, the saved folder is the folder in use.
    expect((await browse(api)).body).toMatchObject({ path: '/tmp/x' })
  })

  it('an override answers instead, and one that returns nothing lets the fake answer', async () => {
    await expect(browse(fakeApi({ folders: unreachable }))).rejects.toThrow('Failed to fetch')

    const api = fakeApi({ folders: () => undefined })
    expect((await browse(api)).body).toMatchObject({ path: NOTES_DIR })
    expect(api.calls('GET /v1/notebook/folders')).toBe(1)
  })

  // The spec's security note: the browser shows folder names only, never a file.
  it('lists folder names only: each one opens as a folder, and no note is ever listed', async () => {
    const api = fakeApi()
    const notesHere = (folder: string) =>
      Object.keys(api.library.notes)
        .filter((note) => !note.slice(folder.length).includes('/') && note.startsWith(folder))
        .map((note) => note.slice(folder.length))

    for (const [path, inLibrary] of [
      [undefined, ''],
      [NOTES_DIR, ''],
      [`${NOTES_DIR}/sessions`, 'sessions/'],
      ['/', null],
      [API_HOME, null],
    ] as const) {
      const listed = (await browse(api, path)).body as Schemas['FolderListing']
      expect(Object.keys(listed).toSorted()).toEqual(['folders', 'parent', 'path'])
      if (inLibrary !== null) {
        expect(notesHere(inLibrary)).not.toHaveLength(0)
        for (const note of notesHere(inLibrary)) expect(listed.folders).not.toContain(note)
      }
      for (const name of listed.folders) {
        expect(name).not.toMatch(/[/]|\.md$/)
        const inside = listed.path === '/' ? `/${name}` : `${listed.path}/${name}`
        expect((await browse(api, inside)).status).toBe(200)
      }
    }
  })
})

/** The library routes keep to `vt_api.http.library`, `LibraryService` and `domain.library`. */
describe('fakeApi: library routes', () => {
  const read = (api: FakeApi, path: string) =>
    call(api, 'GET', `/v1/library/file?path=${encodeURIComponent(path)}`)
  const search = (api: FakeApi, q: string) =>
    call(api, 'GET', `/v1/library/search?q=${encodeURIComponent(q)}`)

  it("lists every folder and note, flat, with the note-taker's protections", async () => {
    const { status, body } = await call(fakeApi(), 'GET', '/v1/library/tree')

    expect(status).toBe(200)
    const { entries } = body as Schemas['LibraryTree']
    expect(entries.map((entry) => entry.path).toSorted()).toEqual(
      [...LIBRARY.folders, ...Object.keys(LIBRARY.notes)].toSorted(),
    )
    expect(entries.every((entry) => entry.modified === LIBRARY_MODIFIED)).toBe(true)
    const entry = (path: string) => entries.find((candidate) => candidate.path === path)
    const fixed = { rename: PROTECTED_REASON, delete: PROTECTED_REASON }
    const free = { rename: null, delete: null }
    expect(entry('sessions')).toMatchObject({ kind: 'folder', protection: fixed })
    expect(entry('guides')).toMatchObject({ kind: 'folder', protection: fixed })
    expect(entry('guides/grammar')).toMatchObject({ kind: 'folder', protection: free })
    expect(entry('progress.md')).toMatchObject({ kind: 'file', protection: fixed })
    expect(entry('exercises/past-simple-irregular.md')?.protection).toEqual({
      rename: PROTECTED_REASON,
      delete: null,
    })
    expect(entry('sessions/2026-12-02-1532.md')?.protection).toEqual(free)
    expect(entry(ODD_NOTE)?.protection).toEqual(free)
  })

  it('never lists hidden entries or files that are not notes, and follows changes', async () => {
    const api = fakeApi()
    api.library.folders.push('.trash', '.obsidian', 'Travel/.cache')
    api.library.notes['.trash/old.md'] = '# Old\n'
    api.library.notes['Travel/ticket.pdf'] = '%PDF'
    api.library.notes['Travel/Hotel.md'] = '# Hotel\n'

    const { body } = await call(api, 'GET', '/v1/library/tree')

    const paths = (body as Schemas['LibraryTree']).entries.map((entry) => entry.path)
    expect(paths).toContain('Travel/Hotel.md')
    expect(paths.filter((path) => path.includes('.trash') || path.includes('.obsidian'))).toEqual(
      [],
    )
    expect(paths).not.toContain('Travel/.cache')
    expect(paths).not.toContain('Travel/ticket.pdf')
  })

  it('reads a note: its version, title, kind and front matter', async () => {
    const api = fakeApi()

    const session = await read(api, 'sessions/2026-12-02-1532.md')
    expect(session.status).toBe(200)
    expect(session.body).toMatchObject({
      path: 'sessions/2026-12-02-1532.md',
      text: LIBRARY.notes['sessions/2026-12-02-1532.md'],
      title: 'A job interview',
      kind: 'session',
      properties: { type: 'session', started: '2026-12-02T15:32:00+01:00', notes: 'done' },
      properties_error: null,
      items: [],
      checking: false,
      notes_pending: false,
      protection: { rename: null, delete: null },
    })
    expect((session.body as Schemas['LibraryFile']).version).toMatch(/^\d+-\d+$/)

    expect((await read(api, 'progress.md')).body).toMatchObject({
      kind: 'progress',
      title: 'Progress',
      properties: null,
      protection: { rename: PROTECTED_REASON, delete: PROTECTED_REASON },
    })
    expect((await read(api, 'guides/grammar/past-simple.md')).body).toMatchObject({
      kind: 'guide',
      title: 'The past simple',
    })
    expect((await read(api, 'exercises/past-simple-irregular.md')).body).toMatchObject({
      kind: 'exercises',
      protection: { rename: PROTECTED_REASON, delete: null },
    })
    expect((await read(api, 'Weekly plan.md')).body).toMatchObject({ kind: 'note' })

    // No heading: the file's name.
    api.library.notes['Travel/Packing.md'] = 'Passport, tickets.\n'
    expect((await read(api, 'Travel/Packing.md')).body).toMatchObject({ title: 'Packing' })
  })

  it('reads a name with spaces, an accent, #, % and ? from the query string', async () => {
    const answer = await read(fakeApi(), ODD_NOTE)

    expect(answer).toMatchObject({ status: 200, body: { path: ODD_NOTE, title: 'Guía número 2' } })
  })

  it("changes a note's version whenever its text changes", async () => {
    const api = fakeApi()
    const before = (await read(api, 'Weekly plan.md')).body as Schemas['LibraryFile']

    api.library.notes['Weekly plan.md'] = '# Weekly plan\n\n- Monday: phrasal verbs, twice\n'

    const after = (await read(api, 'Weekly plan.md')).body as Schemas['LibraryFile']
    expect(after.version).not.toBe(before.version)
  })

  it('answers 404 for a note that is not there, and 422 for a path the library refuses', async () => {
    const api = fakeApi()

    expect(await read(api, 'Travel/Hotel.md')).toEqual({
      status: 404,
      body: { detail: 'Travel/Hotel.md does not exist.' },
    })
    for (const [path, detail] of [
      ['', 'The path is empty.'],
      ['../secrets.md', "'../secrets.md' leads out of the learning folder."],
      ['/etc/passwd.md', "'/etc/passwd.md' must be relative to the learning folder."],
      ['guides//a.md', "'guides//a.md' has an empty part."],
      ['.tutor/state.md', "'.tutor/state.md' names a hidden entry; names cannot start with a dot."],
      ['a\\b.md', "'a\\\\b.md' holds a character a path cannot have."],
      ['a\nb.md', "'a\\nb.md' holds a character a path cannot have."],
      ["it's.txt", `"it's.txt" is not a Markdown note (.md).`],
      ['guides', "'guides' is not a Markdown note (.md)."],
      [`${'a/'.repeat(512)}b.md`, 'The path is longer than 1024 characters.'],
    ]) {
      expect(await read(api, path as string)).toEqual({ status: 422, body: { detail } })
    }
    expect(await call(api, 'GET', '/v1/library/file')).toEqual({
      status: 422,
      body: { detail: [{ loc: ['query', 'path'], msg: 'Field required', type: 'missing' }] },
    })
  })

  it("answers the progress panel's figures", async () => {
    const api = fakeApi()
    expect(await call(api, 'GET', '/v1/library/dashboard')).toEqual({
      status: 200,
      body: DASHBOARD,
    })

    api.dashboard = { ...DASHBOARD, streak_days: 0, practised_today: false }
    expect((await call(api, 'GET', '/v1/library/dashboard')).body).toMatchObject({
      streak_days: 0,
    })
  })

  it('searches names first, then content, ignoring case and accents', async () => {
    const api = fakeApi()

    const { status, body } = await search(api, 'GUIA')
    expect(status).toBe(200)
    const guia = (body as Schemas['SearchResults']).results
    expect(guia).toHaveLength(1)
    // A name match still shows where its text holds the query, in the note's own characters.
    expect(guia[0]).toMatchObject({ path: ODD_NOTE, title: 'Guía número 2', name_match: true })
    expect(guia[0]?.snippets).toEqual([
      expect.objectContaining({ before: '# ', match: 'Guía' }) as Schemas['SearchSnippet'],
    ])

    const went = (await search(api, 'wént')).body as Schemas['SearchResults']
    expect(went.results.map((result) => [result.path, result.name_match])).toEqual([
      [ODD_NOTE, false],
      ['guides/grammar/past-simple.md', false],
    ])
    expect(went.results[1]?.snippets).toEqual([
      {
        before: '# The past simple\n\nUse it for finished actions: "I ',
        match: 'went',
        after: ' to the cinema yesterday."\n',
      },
    ])

    // Titles count as names: both notes named for the past simple come before the one that
    // only mentions it.
    const past = (await search(api, 'past simple')).body as Schemas['SearchResults']
    expect(past.results.map((result) => [result.path, result.name_match])).toEqual([
      ['exercises/past-simple-irregular.md', true],
      ['guides/grammar/past-simple.md', true],
      [ODD_NOTE, false],
    ])
    expect(past.results.every((result) => result.snippets.length <= 2)).toBe(true)
  })

  it('searches nothing under 2 characters, and needs a query', async () => {
    const api = fakeApi()

    expect(await search(api, ' g ')).toEqual({ status: 200, body: { results: [] } })
    expect(await call(api, 'GET', '/v1/library/search')).toEqual({
      status: 422,
      body: { detail: [{ loc: ['query', 'q'], msg: 'Field required', type: 'missing' }] },
    })
  })

  it('answers with an override instead, when given one', async () => {
    const api = fakeApi({
      libraryTree: Response.json({ detail: unusableFolder() }, { status: 422 }),
      libraryFile: () => Response.json({ detail: 'Boom' }, { status: 500 }),
    })

    expect(await call(api, 'GET', '/v1/library/tree')).toEqual({
      status: 422,
      body: { detail: unusableFolder() },
    })
    expect((await read(api, 'progress.md')).status).toBe(500)
    expect(api.calls('GET /v1/library/file')).toBe(1)
  })
})

/**
 * The library's writes keep to `vt_api.http.library` and `LibraryService`: `PUT /v1/library/file`
 * only over the version read, folders, renames within a folder and the trash, with the api's
 * status codes and messages, in the order the service checks them.
 */
describe('fakeApi: library writes', () => {
  const WRITE = '/v1/library/file'
  const tree = async (api: FakeApi) =>
    ((await call(api, 'GET', '/v1/library/tree')).body as Schemas['LibraryTree']).entries
  const listed = async (api: FakeApi) => (await tree(api)).map((entry) => entry.path)
  const write = (api: FakeApi, path: string, text: string, version: string | null) =>
    call(api, 'PUT', WRITE, { path, text, version })
  const move = (api: FakeApi, source: string, target: string) =>
    call(api, 'POST', '/v1/library/move', { source, target })
  const trash = (api: FakeApi, path: string) =>
    call(api, 'DELETE', `/v1/library/entries?path=${encodeURIComponent(path)}`)
  const fileOf = (answer: { body: unknown }) => answer.body as Schemas['LibraryFile']
  const conflictOf = (answer: { body: unknown }) => answer.body as Schemas['LibraryConflict']

  it('creates a note with version null, then writes only over the version it was based on', async () => {
    const api = fakeApi()

    const created = await write(api, 'Travel/Hotel.md', '', null)
    expect(created.status).toBe(200)
    expect(created.body).toMatchObject({
      path: 'Travel/Hotel.md',
      text: '',
      title: 'Hotel',
      kind: 'note',
      properties: null,
      protection: { rename: null, delete: null },
    })
    expect(api.library.notes['Travel/Hotel.md']).toBe('')
    expect(await listed(api)).toContain('Travel/Hotel.md')

    // Created only if absent: a second create is a conflict carrying the note as it is.
    const again = await write(api, 'Travel/Hotel.md', '# Mine\n', null)
    expect(again.status).toBe(409)
    expect(conflictOf(again).current).toMatchObject({ path: 'Travel/Hotel.md', text: '' })
    expect(api.library.notes['Travel/Hotel.md']).toBe('')

    const written = await write(api, 'Travel/Hotel.md', '# Hotel\n', fileOf(created).version)
    expect(written.status).toBe(200)
    expect(fileOf(written)).toMatchObject({ text: '# Hotel\n', title: 'Hotel' })
    expect(fileOf(written).version).not.toBe(fileOf(created).version)

    // The version written over is gone: nothing is written, and the 409 says what is there now.
    const stale = await write(api, 'Travel/Hotel.md', '# Old\n', fileOf(created).version)
    expect(stale.status).toBe(409)
    expect(conflictOf(stale).current).toEqual(fileOf(written))
    expect(api.library.notes['Travel/Hotel.md']).toBe('# Hotel\n')
  })

  it('sees any change made outside, even one of the same length', async () => {
    const api = fakeApi()
    const read = fileOf(
      await call(api, 'GET', `${WRITE}?path=${encodeURIComponent('Weekly plan.md')}`),
    )

    // Obsidian (or the note-taker) changes one letter: same size, another version.
    const outside = (api.library.notes['Weekly plan.md'] ?? '').replace('Monday', 'Mondey')
    api.library.notes['Weekly plan.md'] = outside

    const answer = await write(api, 'Weekly plan.md', '# Mine\n', read.version)
    expect(answer.status).toBe(409)
    expect(conflictOf(answer).current).toMatchObject({ text: outside })
    expect(conflictOf(answer).current?.version).not.toBe(read.version)
    expect(api.library.notes['Weekly plan.md']).toBe(outside)

    // The note deleted meanwhile: `current` is null, and it is not written back.
    delete api.library.notes['Weekly plan.md']
    const gone = await write(api, 'Weekly plan.md', '# Mine\n', read.version)
    expect(gone).toEqual({ status: 409, body: { current: null } })
    expect(api.library.notes['Weekly plan.md']).toBeUndefined()
  })

  it('gives the same text the same version, and a version that cannot be read matches nothing', async () => {
    const api = fakeApi()
    const first = fileOf(await write(api, 'A.md', '# A\n', null))
    const second = fileOf(await write(api, 'B.md', '# A\n', null))
    expect(second.version).toBe(first.version)
    expect(first.version).toMatch(/^\d+-4$/)

    expect((await write(api, 'A.md', '# Mine\n', 'not-a-version')).status).toBe(409)
  })

  it('makes the folders a new note needs, as the disk does', async () => {
    const api = fakeApi()

    expect((await write(api, 'Spain/Madrid/Museums.md', '', null)).status).toBe(200)

    const entries = await tree(api)
    expect(entries.filter((entry) => entry.path.startsWith('Spain'))).toEqual([
      expect.objectContaining({ path: 'Spain/Madrid/Museums.md', kind: 'file' }),
      expect.objectContaining({ path: 'Spain', kind: 'folder' }),
      expect.objectContaining({ path: 'Spain/Madrid', kind: 'folder' }),
    ])
  })

  it('refuses paths, long new names and malformed bodies as the api does', async () => {
    const api = fakeApi()
    const before = structuredClone(api.library)

    for (const [path, detail] of [
      ['Travel/Hotel.txt', "'Travel/Hotel.txt' is not a Markdown note (.md)."],
      [
        '.trash/Weekly plan.md',
        "'.trash/Weekly plan.md' names a hidden entry; names cannot start with a dot.",
      ],
      ['../Hotel.md', "'../Hotel.md' leads out of the learning folder."],
      [`${'a'.repeat(118)}.md`, 'The name is longer than 120 characters.'],
      ['Travel', "'Travel' is not a Markdown note (.md)."],
    ] as const) {
      expect(await write(api, path, '', null)).toEqual({ status: 422, body: { detail } })
    }
    expect(await write(api, 'Weekly plan.md/Hotel.md', '', null)).toEqual({
      status: 422,
      body: { detail: 'The learning folder could not be written: File exists.' },
    })
    expect(await call(api, 'PUT', WRITE, { path: '', text: 'x', version: null })).toEqual({
      status: 422,
      body: {
        detail: [
          {
            loc: ['body', 'path'],
            msg: 'String should have at least 1 character',
            type: 'string_too_short',
          },
        ],
      },
    })
    expect(await call(api, 'PUT', WRITE, { path: 'A.md', text: 'x', parents: true })).toEqual({
      status: 422,
      body: {
        detail: [
          { loc: ['body', 'version'], msg: 'Field required', type: 'missing' },
          {
            loc: ['body', 'parents'],
            msg: 'Extra inputs are not permitted',
            type: 'extra_forbidden',
          },
        ],
      },
    })
    expect(await write(api, 'A.md', 'x'.repeat(1_000_001), null)).toEqual({
      status: 422,
      body: {
        detail: [
          {
            loc: ['body', 'text'],
            msg: 'String should have at most 1000000 characters',
            type: 'string_too_long',
          },
        ],
      },
    })
    expect(api.library).toEqual(before)
  })

  it('writes over a note whose name is long already: the limit is for names given now', async () => {
    const api = fakeApi()
    const long = `${'a'.repeat(125)}.md`
    api.library.notes[long] = '# Long\n'
    const read = fileOf(await call(api, 'GET', `${WRITE}?path=${long}`))

    expect((await write(api, long, '# Longer\n', read.version)).status).toBe(200)
  })

  it('makes a folder with 201 and no content, and refuses one that is there', async () => {
    const api = fakeApi()
    const folder = (path: unknown) => call(api, 'POST', '/v1/library/folders', { path })

    expect(await folder('Travel/Peru')).toEqual({ status: 201, body: null })
    expect(await tree(api)).toContainEqual(
      expect.objectContaining({ path: 'Travel/Peru', kind: 'folder' }),
    )
    expect(await folder('A/B/C')).toEqual({ status: 201, body: null })
    expect(api.library.folders).toEqual(expect.arrayContaining(['A', 'A/B', 'A/B/C']))

    expect(await folder('Travel/Peru')).toEqual({
      status: 409,
      body: { detail: 'Travel/Peru already exists.' },
    })
    // A note there is something there too.
    expect(await folder('Weekly plan.md')).toEqual({
      status: 409,
      body: { detail: 'Weekly plan.md already exists.' },
    })
    expect(await folder('.git')).toEqual({
      status: 422,
      body: { detail: "'.git' names a hidden entry; names cannot start with a dot." },
    })
    expect(await folder('a'.repeat(121))).toEqual({
      status: 422,
      body: { detail: 'The name is longer than 120 characters.' },
    })
    expect(await folder('Weekly plan.md/Inside')).toEqual({
      status: 422,
      body: { detail: 'The learning folder could not be written: Not a directory.' },
    })
    expect(await call(api, 'POST', '/v1/library/folders', { path: 'x', parents: true })).toEqual({
      status: 422,
      body: {
        detail: [
          {
            loc: ['body', 'parents'],
            msg: 'Extra inputs are not permitted',
            type: 'extra_forbidden',
          },
        ],
      },
    })
    expect(api.calls('POST /v1/library/folders')).toBe(8)
  })

  it('renames a note or a folder within its folder, taking along everything inside', async () => {
    const api = fakeApi()
    const plan = api.library.notes['Weekly plan.md']

    expect(await move(api, 'Weekly plan.md', 'Monthly plan.md')).toEqual({
      status: 200,
      body: { path: 'Monthly plan.md' },
    })
    expect(api.library.notes['Monthly plan.md']).toBe(plan)
    expect(api.library.notes['Weekly plan.md']).toBeUndefined()

    expect(await move(api, 'Travel', 'Trips')).toEqual({ status: 200, body: { path: 'Trips' } })
    const paths = await listed(api)
    expect(paths).toEqual(expect.arrayContaining(['Trips', 'Trips/Airport phrases.md']))
    expect(paths.filter((path) => path.startsWith('Travel'))).toEqual([])

    // A guide's category folder, and a note named with spaces, an accent, #, % and ?.
    expect((await move(api, 'guides/grammar', 'guides/Grammar notes')).status).toBe(200)
    expect(api.library.notes['guides/Grammar notes/past-simple.md']).toBeDefined()
    expect(await move(api, ODD_NOTE, 'guides/Guía #3 50%?.md')).toEqual({
      status: 200,
      body: { path: 'guides/Guía #3 50%?.md' },
    })
  })

  it('refuses a rename as LibraryService does, in its order', async () => {
    const api = fakeApi()
    api.library.notes['Travel/ticket.pdf'] = '%PDF'
    const before = structuredClone(api.library)
    const refused = (status: number, detail: string) => ({ status, body: { detail } })

    // Paths first, then the same folder, then the source, then the target's name.
    expect(await move(api, '../Weekly plan.md', 'x.md')).toEqual(
      refused(422, "'../Weekly plan.md' leads out of the learning folder."),
    )
    expect(await move(api, 'Weekly plan.md', 'Travel/Weekly plan.md')).toEqual(
      refused(422, SAME_FOLDER),
    )
    expect(await move(api, 'Gone.md', 'Elsewhere.md')).toEqual(
      refused(404, 'Gone.md does not exist.'),
    )
    // Only notes and folders are the library's: other files are not there for it.
    expect(await move(api, 'Travel/ticket.pdf', 'Travel/ticket2.pdf')).toEqual(
      refused(404, 'Travel/ticket.pdf does not exist.'),
    )
    expect(await move(api, 'Weekly plan.md', 'Weekly plan.txt')).toEqual(
      refused(422, "'Weekly plan.txt' is not a Markdown note (.md)."),
    )
    expect(await move(api, 'Weekly plan.md', `${'a'.repeat(118)}.md`)).toEqual(
      refused(422, 'The name is longer than 120 characters.'),
    )

    // The note-taker's places, then anything at the target (the entry itself included).
    for (const [source, target] of [
      ['sessions', 'Sessions'],
      ['exercises', 'Exercises'],
      ['guides', 'Guides'],
      ['progress.md', 'Progress.md'],
      ['exercises/past-simple-irregular.md', 'exercises/irregular.md'],
    ] as const) {
      expect(await move(api, source, target)).toEqual(refused(409, PROTECTED_REASON))
    }
    expect(await move(api, 'Weekly plan.md', 'progress.md')).toEqual(
      refused(409, 'progress.md already exists.'),
    )
    expect(await move(api, 'Weekly plan.md', 'Weekly plan.md')).toEqual(
      refused(409, 'Weekly plan.md already exists.'),
    )
    expect(await move(api, 'Travel', 'Weekly plan.md')).toEqual(
      refused(409, 'Weekly plan.md already exists.'),
    )

    expect(await call(api, 'POST', '/v1/library/move', { from: 'a.md', to: 'b.md' })).toEqual({
      status: 422,
      body: {
        detail: [
          { loc: ['body', 'source'], msg: 'Field required', type: 'missing' },
          { loc: ['body', 'target'], msg: 'Field required', type: 'missing' },
          { loc: ['body', 'from'], msg: 'Extra inputs are not permitted', type: 'extra_forbidden' },
          { loc: ['body', 'to'], msg: 'Extra inputs are not permitted', type: 'extra_forbidden' },
        ],
      },
    })
    expect(api.library).toEqual(before)
  })

  it('moves a deleted entry to .trash, out of every listing, numbering it when the place is taken', async () => {
    const api = fakeApi()
    const plan = api.library.notes['Weekly plan.md']

    expect(await trash(api, 'Weekly plan.md')).toEqual({
      status: 200,
      body: { trashed_to: '.trash/Weekly plan.md' },
    })
    expect(api.library.notes['.trash/Weekly plan.md']).toBe(plan)
    expect(await listed(api)).not.toContain('Weekly plan.md')
    expect((await listed(api)).filter((path) => path.includes('trash'))).toEqual([])

    // The same name deleted again: ` 2`, ` 3` before the extension.
    await write(api, 'Weekly plan.md', '# Second\n', null)
    expect((await trash(api, 'Weekly plan.md')).body).toEqual({
      trashed_to: '.trash/Weekly plan 2.md',
    })
    await write(api, 'Weekly plan.md', '# Third\n', null)
    expect((await trash(api, 'Weekly plan.md')).body).toEqual({
      trashed_to: '.trash/Weekly plan 3.md',
    })
    expect(api.library.notes['.trash/Weekly plan 2.md']).toBe('# Second\n')

    // A folder goes with everything inside; numbered at the end of its name.
    expect((await trash(api, 'Travel')).body).toEqual({ trashed_to: '.trash/Travel' })
    expect(api.library.notes['.trash/Travel/Airport phrases.md']).toBeDefined()
    await call(api, 'POST', '/v1/library/folders', { path: 'Travel' })
    expect((await trash(api, 'Travel')).body).toEqual({ trashed_to: '.trash/Travel 2' })

    // A note in a folder keeps its folders inside the trash.
    expect((await trash(api, ODD_NOTE)).body).toEqual({ trashed_to: `.trash/${ODD_NOTE}` })
    // Exercise files can be deleted (the note-taker never makes them again).
    expect((await trash(api, 'exercises/past-simple-irregular.md')).body).toEqual({
      trashed_to: '.trash/exercises/past-simple-irregular.md',
    })
  })

  it('refuses a delete as the api does', async () => {
    const api = fakeApi()
    api.library.notes['Travel/ticket.pdf'] = '%PDF'
    const before = structuredClone(api.library)

    for (const path of ['sessions', 'exercises', 'guides', 'progress.md']) {
      expect(await trash(api, path)).toEqual({ status: 409, body: { detail: PROTECTED_REASON } })
    }
    expect(await trash(api, 'Gone.md')).toEqual({
      status: 404,
      body: { detail: 'Gone.md does not exist.' },
    })
    expect(await trash(api, 'Travel/ticket.pdf')).toEqual({
      status: 404,
      body: { detail: 'Travel/ticket.pdf does not exist.' },
    })
    expect(await trash(api, '.trash')).toEqual({
      status: 422,
      body: { detail: "'.trash' names a hidden entry; names cannot start with a dot." },
    })
    expect(await call(api, 'DELETE', '/v1/library/entries')).toEqual({
      status: 422,
      body: { detail: [{ loc: ['query', 'path'], msg: 'Field required', type: 'missing' }] },
    })
    expect(api.library).toEqual(before)
  })

  it('answers with an override instead, changing nothing', async () => {
    const down = () => Response.json({ detail: unusableFolder() }, { status: 422 })
    const api = fakeApi({ writeFile: down, newFolder: down, moveEntry: down, trashEntry: down })
    const before = structuredClone(api.library)
    const refused = { status: 422, body: { detail: unusableFolder() } }

    expect(await write(api, 'Hotel.md', '', null)).toEqual(refused)
    expect(await call(api, 'POST', '/v1/library/folders', { path: 'Peru' })).toEqual(refused)
    expect(await move(api, 'Weekly plan.md', 'Monthly plan.md')).toEqual(refused)
    expect(await trash(api, 'Weekly plan.md')).toEqual(refused)
    expect(api.library).toEqual(before)
    expect(api.sent.get('PUT /v1/library/file')).toEqual([
      { path: 'Hotel.md', text: '', version: null },
    ])
  })
})

/**
 * Exercise files keep to `LibraryService` and `domain.notebook.exercises`: a note lists the items
 * the note-taker recorded and counts the filled ones not judged yet; `POST /v1/library/check`
 * grades the exact answers at once and leaves the rest to the note-taker.
 */
describe('fakeApi: exercise checks', () => {
  const PATH = 'exercises/preterito.md'
  const CHECK = '/v1/library/check'
  const record = (
    set: number,
    number: number,
    prompt: string,
    answers: string[],
    verdict: ExerciseRecord['verdict'] = null,
    path = PATH,
  ): ExerciseRecord => ({
    id: `preterito/${String(set)}/${String(number)}`,
    path,
    set,
    number,
    prompt,
    answers,
    verdict,
  })
  const RECORDS = [
    record(1, 1, 'Ayer ____ al cine.', ['fui']),
    record(1, 2, 'Ella ____ razón.', ['tuvo']),
    record(1, 3, 'Nosotros ____ a la playa.', ['fuimos']),
    record(1, 4, 'Él ____ tarde.', ['vino'], 'right'),
    record(1, 5, 'Ellos ____ tarde.', ['vinieron']),
    record(1, 6, 'Tú ____ la tarea.', ['hiciste']),
    record(2, 1, 'Yo ____ al cine.', ['fui']),
  ]
  const TEXT = [
    '---',
    'type: exercises',
    'key: preterito',
    '---',
    '',
    '# Pretérito',
    '',
    '## Set 1 · 2026-12-01',
    '',
    '1. Ayer   FUI  al cine.', // exact: case and spacing do not count
    '   > [!success]- Solution',
    '   > fui',
    '2. Ella tenía razón.', // filled, for the model to judge
    '   > [!success]- Solution',
    '   > tuvo',
    '3. Nosotros ____ a la playa.', // not filled
    '4. Él vino tarde.', // judged on the record
    '   ✓',
    '5. Ellos vinieron tarde.', // a verdict line under it already: judged, whoever wrote it
    '   ✗ vinieron: Ellos takes the plural.',
    '6. Hice algo distinto.', // rewritten beyond recognition
    '',
    '## Set 2 · 2026-12-02',
    '',
    '1. Yo fui al cine.', // exact
    '',
  ].join('\n')
  const withExercises = () => {
    const api = fakeApi()
    api.library.notes[PATH] = TEXT
    api.exercises = [
      ...structuredClone(RECORDS),
      record(1, 1, 'Ayer ____ al cine.', ['fui'], null, 'exercises/otro.md'),
    ]
    return api
  }
  const read = async (api: FakeApi, path = PATH) =>
    (await call(api, 'GET', `/v1/library/file?path=${encodeURIComponent(path)}`))
      .body as Schemas['LibraryFile']

  it('lists the recorded items of the file, and counts the filled ones not judged yet', async () => {
    const file = await read(withExercises())

    expect(file.items).toEqual(
      RECORDS.map(({ id, set, number, verdict }) => ({ id, set, number, verdict })),
    )
    expect(file.checkable).toBe(3) // Set 1 items 1 and 2, Set 2 item 1
    expect(file).toMatchObject({ checking: false, check_error: null })
  })

  it('finds an item by "## Set N" (anything after a space) and its number: Set 12 is not Set 1', async () => {
    const api = fakeApi()
    api.library.notes[PATH] =
      '## Set 12\n\n1. Ayer fui al cine.\n\n## Set 1\n\n10. Ayer fui al cine.\n'
    api.exercises = [record(1, 1, 'Ayer ____ al cine.', ['fui'])]

    expect((await read(api)).checkable).toBe(0)

    api.library.notes[PATH] = '## Set 1 (repaso)\r\n\r\n1. Ayer fui al cine.\r\n'
    expect((await read(api)).checkable).toBe(1)
  })

  it('says a check is queued or failed, from `checking` and `checkErrors`, for that file only', async () => {
    const api = withExercises()
    api.checking.add(PATH)
    api.checkErrors.set(PATH, 'The Notes model is not set up.')

    expect(await read(api)).toMatchObject({
      checking: true,
      check_error: 'The Notes model is not set up.',
    })
    expect(await read(api, 'Weekly plan.md')).toMatchObject({
      items: [],
      checkable: 0,
      checking: false,
      check_error: null,
    })
  })

  it("answers a write with the note's items and count", async () => {
    const api = withExercises()
    const before = await read(api)
    const text = TEXT.replace('3. Nosotros ____ a la playa.', '3. Nosotros fuimos a la playa.')

    const written = await call(api, 'PUT', '/v1/library/file', {
      path: PATH,
      text,
      version: before.version,
    })

    expect(written.status).toBe(200)
    expect(written.body).toMatchObject({ items: before.items, checkable: 4 })
    const stale = await call(api, 'PUT', '/v1/library/file', {
      path: PATH,
      text: TEXT,
      version: before.version,
    })
    expect(stale.status).toBe(409)
    expect((stale.body as Schemas['LibraryConflict']).current).toMatchObject({ checkable: 4 })
  })

  it('grades the exact answers at once, a ✓ under each, and queues the rest: 202', async () => {
    const api = withExercises()

    const answer = await call(api, 'POST', CHECK, { path: PATH })

    const checked = TEXT.replace(
      '1. Ayer   FUI  al cine.\n',
      '1. Ayer   FUI  al cine.\n   ✓\n',
    ).replace('1. Yo fui al cine.\n', '1. Yo fui al cine.\n   ✓\n')
    expect(answer.status).toBe(202)
    expect(answer.body).toMatchObject({ path: PATH, text: checked, checking: true, checkable: 1 })
    expect(api.library.notes[PATH]).toBe(checked)
    const verdicts = Object.fromEntries(api.exercises.map((item) => [item.id, item.verdict]))
    expect(verdicts).toMatchObject({
      'preterito/1/1': 'right',
      'preterito/1/2': null,
      'preterito/2/1': 'right',
    })
    expect(api.checking).toEqual(new Set([PATH]))
    expect(await read(api)).toMatchObject({ text: checked, checking: true, checkable: 1 })
    expect(api.sent.get(`POST ${CHECK}`)).toEqual([{ path: PATH }])
  })

  it('queues nothing when every filled answer is exact, or nothing is filled', async () => {
    const api = fakeApi()
    api.library.notes[PATH] = '## Set 1\n\n1. Ayer fui al cine.\n2. Ella ____ razón.\n'
    api.exercises = [
      record(1, 1, 'Ayer ____ al cine.', ['fui']),
      record(1, 2, 'Ella ____ razón.', ['tuvo']),
    ]

    const first = await call(api, 'POST', CHECK, { path: PATH })
    expect(first.status).toBe(202)
    expect(first.body).toMatchObject({
      text: '## Set 1\n\n1. Ayer fui al cine.\n   ✓\n2. Ella ____ razón.\n',
      checking: false,
      checkable: 0,
    })

    const again = await call(api, 'POST', CHECK, { path: PATH })
    expect(again.body).toMatchObject({ text: api.library.notes[PATH], checking: false })
    expect(api.checking.size).toBe(0)
  })

  it('refuses a check as the route does, changing nothing', async () => {
    const api = withExercises()
    const before = structuredClone({ library: api.library, exercises: api.exercises })

    expect(await call(api, 'POST', CHECK, { path: 'exercises/gone.md' })).toEqual({
      status: 404,
      body: { detail: 'exercises/gone.md does not exist.' },
    })
    expect(await call(api, 'POST', CHECK, { path: '../preterito.md' })).toEqual({
      status: 422,
      body: { detail: "'../preterito.md' leads out of the learning folder." },
    })
    expect(await call(api, 'POST', CHECK, {})).toEqual({
      status: 422,
      body: { detail: [{ loc: ['body', 'path'], msg: 'Field required', type: 'missing' }] },
    })
    expect({ library: api.library, exercises: api.exercises }).toEqual(before)
    expect(api.checking.size).toBe(0)
  })

  it('answers with the check override instead, changing nothing', async () => {
    const refused = () => Response.json({ detail: unusableFolder() }, { status: 422 })
    const api = fakeApi({ check: refused })
    api.library.notes[PATH] = TEXT
    api.exercises = structuredClone(RECORDS)

    expect(await call(api, 'POST', CHECK, { path: PATH })).toEqual({
      status: 422,
      body: { detail: unusableFolder() },
    })
    expect(api.library.notes[PATH]).toBe(TEXT)
    expect(api.checking.size).toBe(0)
  })

  it('writes a wrong verdict as "✗ <first answer>: <why>" on one line, under its item', () => {
    const [first, second] = RECORDS
    if (!first || !second) throw new Error('RECORDS has two items')
    const text = '## Set 1\n\n1. Ayer voy al cine.\n   > [!success]- Solution\n2. Ella tenía razón.'

    const written = writeVerdicts(text, [
      { record: second, correct: false, explanation: 'Tener in the\npreterite is  tuvo.' },
      { record: first, correct: true, explanation: '' },
      { record: record(3, 1, 'X ____.', ['y']), correct: true, explanation: '' }, // not there
    ])

    expect(written).toBe(
      '## Set 1\n\n1. Ayer voy al cine.\n   ✓\n   > [!success]- Solution\n' +
        '2. Ella tenía razón.\n   ✗ tuvo: Tener in the preterite is tuvo.\n',
    )
  })
})

/**
 * The all-in-one app's first run (`vt_api.http.local`, `vt_api.services.setup`), as
 * `services/api/tests/integration/test_local_api.py` pins it.
 */
describe('fakeApi: the first run (local mode)', () => {
  const waiting = (item: Schemas['SetupItem']): Schemas['SetupItem'] => ({
    ...item,
    state: 'waiting',
  })

  it('answers ready by default, so the all-in-one app opens as usual', async () => {
    const api = fakeApi()

    expect(await call(api, 'GET', '/v1/setup')).toEqual({ status: 200, body: SETUP_READY })
    expect(await call(api, 'GET', '/v1/system')).toEqual({ status: 200, body: SYSTEM })
    expect(await call(api, 'GET', '/v1/llm/local-models')).toEqual({
      status: 200,
      body: { models: LOCAL_CHAT, last_error: null },
    })
  })

  it('queues the missing voice, then the chosen tier, every item waiting', async () => {
    const api = fakeApi()
    api.setup = structuredClone(FIRST_RUN)

    const started = await call(api, 'POST', '/v1/setup', { chat: 'local', tier: 'medium' })

    const queued = [waiting(RECOGNITION_ITEM), waiting(VOICE_ITEM), waiting(chatItem('medium'))]
    expect(started).toEqual({
      status: 202,
      body: { ...FIRST_RUN, running: true, items: queued },
    })
    expect((await call(api, 'GET', '/v1/setup')).body).toEqual(started.body)
  })

  it('queues only the voice for an API', async () => {
    const api = fakeApi()
    api.setup = structuredClone(FIRST_RUN)

    const started = await call(api, 'POST', '/v1/setup', { chat: 'api' })

    expect(started.status).toBe(202)
    expect((started.body as Schemas['SetupState']).items).toEqual([
      waiting(RECOGNITION_ITEM),
      waiting(VOICE_ITEM),
    ])
  })

  it('refuses a local choice without a tier, and a choice it does not know', async () => {
    const api = fakeApi()
    api.setup = structuredClone(FIRST_RUN)

    expect(await call(api, 'POST', '/v1/setup', { chat: 'local' })).toEqual({
      status: 422,
      body: { detail: 'Choose the size of the local chat model.' },
    })
    expect(await call(api, 'POST', '/v1/setup', { chat: 'cloud' })).toEqual({
      status: 422,
      body: {
        detail: [
          { loc: ['body', 'chat'], msg: "Input should be 'local' or 'api'", type: 'literal_error' },
        ],
      },
    })
    expect(api.setup).toEqual(FIRST_RUN)
  })

  it('refuses a second start while the queue runs', async () => {
    const api = fakeApi()
    api.setup = structuredClone(FIRST_RUN)
    await call(api, 'POST', '/v1/setup', { chat: 'api' })

    expect(await call(api, 'POST', '/v1/setup', { chat: 'local', tier: 'small' })).toEqual({
      status: 409,
      body: { detail: 'The first-run downloads are running already.' },
    })
  })

  it('cancels: what waited or downloaded is needed again, what is done stays done', async () => {
    const api = fakeApi()
    api.setup = {
      ...FIRST_RUN,
      running: true,
      items: [
        { ...RECOGNITION_ITEM, state: 'done' },
        { ...VOICE_ITEM, state: 'downloading', done_bytes: 129_000_000, total_bytes: 258_000_000 },
        waiting(chatItem('medium')),
      ],
    }

    const cancelled = await call(api, 'DELETE', '/v1/setup')

    expect(cancelled).toEqual({
      status: 200,
      body: {
        ...FIRST_RUN,
        running: false,
        items: [{ ...RECOGNITION_ITEM, state: 'done' }, VOICE_ITEM, chatItem('medium')],
      },
    })
  })

  it('starts again after a failure without what is installed', async () => {
    const api = fakeApi()
    api.setup = {
      ...FIRST_RUN,
      items: [
        { ...RECOGNITION_ITEM, state: 'done' },
        { ...VOICE_ITEM, state: 'failed', error: 'Downloading ggml-org/Kokoro-82M-GGUF failed.' },
        chatItem('medium'),
      ],
    }

    const started = await call(api, 'POST', '/v1/setup', { chat: 'local', tier: 'medium' })

    expect((started.body as Schemas['SetupState']).items).toEqual([
      waiting(VOICE_ITEM),
      waiting(chatItem('medium')),
    ])
  })
})

/**
 * Settings → Language model → Local models (`vt_api.services.local_models`), as
 * `services/api/tests/integration/test_local_api.py` pins it.
 */
describe('fakeApi: local chat models (local mode)', () => {
  type LocalChatModel = Schemas['LocalChatModel']

  /** Status and body; a 204 has no body. */
  async function send(api: FakeApi, method: string, path: string) {
    const response = await api.fetch(new Request(`http://api.test${path}`, { method }))
    const body: unknown = response.status === 204 ? null : await response.json()
    return { status: response.status, body }
  }

  function setTier(api: FakeApi, key: string, change: Partial<LocalChatModel>) {
    api.localModels.models = api.localModels.models.map((model) =>
      model.key === key ? { ...model, ...change } : model,
    )
  }

  const tier = (api: FakeApi, key: string) =>
    api.localModels.models.find((model) => model.key === key) as LocalChatModel

  const BUSY = 'Another model is downloading: wait for it, or cancel it first.'

  it('starts a download: 202 with the model downloading, no bytes yet', async () => {
    const api = fakeApi()

    const started = await send(api, 'POST', '/v1/llm/local-models/chat-large/download')

    const expected = LOCAL_CHAT.map((model) =>
      model.key === 'chat-large' ? { ...model, state: 'downloading' } : model,
    )
    expect(started).toEqual({ status: 202, body: { models: expected, last_error: null } })
    expect(await send(api, 'GET', '/v1/llm/local-models')).toEqual({
      status: 200,
      body: { models: expected, last_error: null },
    })
  })

  it('clears the last failure when a download starts', async () => {
    const api = fakeApi()
    api.localModels.last_error = 'Not enough disk space to finish it.'

    const started = await send(api, 'POST', '/v1/llm/local-models/chat-small/download')

    expect((started.body as Schemas['LocalChatModels']).last_error).toBeNull()
  })

  it.each<[string, (api: FakeApi) => void]>([
    [
      'a local chat model',
      (api) => {
        setTier(api, 'chat-small', { state: 'downloading' })
      },
    ],
    [
      'a model of Settings → Voice',
      (api) => {
        api.speechModels.models = api.speechModels.models.map((model) =>
          model.key === 'whisper-tiny-en' ? { ...model, state: 'downloading' } : model,
        )
      },
    ],
    [
      'the first-run queue',
      (api) => {
        api.setup = { ...FIRST_RUN, running: true }
      },
    ],
  ])('refuses a download while %s downloads (409)', async (_, busy) => {
    const api = fakeApi()
    busy(api)

    expect(await send(api, 'POST', '/v1/llm/local-models/chat-large/download')).toEqual({
      status: 409,
      body: { detail: BUSY },
    })
    expect(tier(api, 'chat-large').state).toBe('available')
  })

  it('cancels a download: 204, and the model can be downloaded again', async () => {
    const api = fakeApi()
    setTier(api, 'chat-medium', {
      state: 'downloading',
      done_bytes: 120_000_000,
      total_bytes: 2_374_000_000,
    })

    expect(await send(api, 'DELETE', '/v1/llm/local-models/chat-medium/download')).toEqual({
      status: 204,
      body: null,
    })
    expect(tier(api, 'chat-medium')).toEqual(LOCAL_CHAT[1])
  })

  it('answers a cancel with nothing to cancel with 204, and changes nothing', async () => {
    const api = fakeApi()
    setTier(api, 'chat-small', { state: 'installed' })

    expect((await send(api, 'DELETE', '/v1/llm/local-models/chat-small/download')).status).toBe(204)
    expect(tier(api, 'chat-small').state).toBe('installed')
  })

  it('uninstalls a model no task uses: 204, and it is available again', async () => {
    const api = fakeApi()
    setTier(api, 'chat-small', { state: 'installed' })

    expect(await send(api, 'DELETE', '/v1/llm/local-models/chat-small')).toEqual({
      status: 204,
      body: null,
    })
    expect(tier(api, 'chat-small')).toEqual(LOCAL_CHAT[0])
  })

  it.each<[Schemas['LlmTask'][], string]>([
    [
      ['conversation', 'corrections', 'notes', 'material'],
      'Gemma 3 4B (medium) is in use by conversation, corrections, notes, material: ' +
        'choose another model for them first.',
    ],
    [['notes'], 'Gemma 3 4B (medium) is in use by notes: choose another model for it first.'],
  ])('refuses to uninstall a model in use by %j (409)', async (tasks, detail) => {
    const api = fakeApi()
    setTier(api, 'chat-medium', { state: 'installed', in_use_by: tasks })

    expect(await send(api, 'DELETE', '/v1/llm/local-models/chat-medium')).toEqual({
      status: 409,
      body: { detail },
    })
    expect(tier(api, 'chat-medium').state).toBe('installed')
  })

  it('refuses to uninstall a model while it downloads (409)', async () => {
    const api = fakeApi()
    setTier(api, 'chat-large', { state: 'downloading' })

    expect(await send(api, 'DELETE', '/v1/llm/local-models/chat-large')).toEqual({
      status: 409,
      body: { detail: 'Gemma 3 12B (large) is downloading: cancel it first.' },
    })
  })

  it.each([
    ['POST', '/v1/llm/local-models/chat-huge/download'],
    ['DELETE', '/v1/llm/local-models/chat-huge/download'],
    ['DELETE', '/v1/llm/local-models/chat-huge'],
  ])('answers %s %s for a model it does not know with 404', async (method, path) => {
    const api = fakeApi()

    expect(await send(api, method, path)).toEqual({
      status: 404,
      body: { detail: "There is no local chat model 'chat-huge'." },
    })
    expect(api.localModels.models).toEqual(LOCAL_CHAT)
  })
})
