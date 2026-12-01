import { describe, expect, it } from 'vitest'

import {
  ANTHROPIC_AT_WORK,
  ENVIRONMENT,
  LLAMA_AT_HOME,
  READ_ONLY_MESSAGE,
  REJECTED_KEY,
  fakeApi,
  savedSettings,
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
    expect(extra.body).toEqual({
      detail: [
        { loc: ['body', 'model'], msg: 'Extra inputs are not permitted', type: 'extra_forbidden' },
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
      ],
    })
    expect(JSON.stringify(extra.body)).not.toContain(TEST_KEY)

    expect(
      (await call(api, 'POST', '/v1/llm/test', { provider_id: 'environment', model: 'a b' }))
        .status,
    ).toBe(422)
    expect(
      (await call(api, 'PUT', '/v1/llm/tasks/notes', { same_as_conversation: true })).status,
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
