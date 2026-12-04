import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { settingsQuery } from '@/features/settings/use-llm'
import type { Schemas } from '@/lib/api/client'
import {
  ANTHROPIC_AT_WORK,
  LLAMA_AT_HOME,
  PRESETS,
  fakeApi,
  pending,
  savedSettings,
  unreachable,
  type FakeApi,
} from '@/test/fake-api'
import {
  TEST_KEY,
  field,
  fullText,
  modelField,
  openLanguageModel,
  precedes,
  providerForm,
  providerSelect,
  providersBlock,
  taskRow,
} from '@/test/language-model'

/** Settings with a hosted provider (key …a1b2) running the conversation, and a local one. */
function withProviders(api: FakeApi = fakeApi()) {
  api.settings = savedSettings([ANTHROPIC_AT_WORK, LLAMA_AT_HOME], {
    conversation: ['anthropic-work', 'claude-sonnet-4-5'],
  })
  return api
}

const addProvider = () => screen.getByRole('button', { name: /add provider/i })

describe('Providers', () => {
  it('lists the environment provider as built-in, without edit or delete', async () => {
    await openLanguageModel(withProviders())
    const providers = providersBlock()

    expect(providers.getByRole('heading', { name: 'Providers', level: 3 })).toBeInTheDocument()
    const environment = providers.getByText('OpenAI-compatible (environment)')
    const url = providers.getByText('http://llm:8080/v1')
    expect(url.closest('code, .font-mono')).not.toBeNull()
    expect(providers.getByText('built-in')).toBeInTheDocument()
    expect(
      providers.queryByRole('button', { name: 'Edit OpenAI-compatible (environment)' }),
    ).not.toBeInTheDocument()
    expect(
      providers.queryByRole('button', { name: 'Delete OpenAI-compatible (environment)' }),
    ).not.toBeInTheDocument()

    // The registered ones follow it, in creation order, and can be changed.
    const work = providers.getByText('Anthropic at work')
    const home = providers.getByText('llama.cpp at home')
    expect(precedes(environment, work)).toBe(true)
    expect(precedes(work, home)).toBe(true)
    for (const name of ['Anthropic at work', 'llama.cpp at home']) {
      expect(providers.getByRole('button', { name: `Edit ${name}` })).toBeInTheDocument()
      expect(providers.getByRole('button', { name: `Delete ${name}` })).toBeInTheDocument()
    }
    expect(providers.getAllByRole('button', { name: /^Edit / })).toHaveLength(2)
    expect(providers.getAllByRole('button', { name: /^Delete / })).toHaveLength(2)

    // A key shows only its last characters; the others say they have none.
    expect(providers.getByText('https://api.anthropic.com')).toBeInTheDocument()
    expect(providers.getByText(/…a1b2/)).toBeInTheDocument()
    expect(providers.getAllByText('no key')).toHaveLength(2)
  })

  it('adds a custom OpenAI-compatible provider and shows it in the list', async () => {
    const { user, api } = await openLanguageModel()

    await user.click(addProvider())
    await user.click(screen.getByRole('radio', { name: /^OpenAI-compatible/ }))
    // The preset fills in the name and the URL (none for this one).
    expect(field('Name')).toHaveValue('OpenAI-compatible')
    expect(field('Base URL')).toHaveValue('')

    await user.clear(field('Name'))
    await user.type(field('Name'), 'llama.cpp at home')
    await user.type(field('Base URL'), 'http://localhost:8080/v1')
    await user.click(providerForm().getByRole('button', { name: 'Save' }))

    const providers = providersBlock()
    expect(
      await providers.findByRole('button', { name: 'Edit llama.cpp at home' }),
    ).toBeInTheDocument()
    expect(providers.getByRole('button', { name: 'Delete llama.cpp at home' })).toBeInTheDocument()
    expect(providers.getByText('http://localhost:8080/v1')).toBeInTheDocument()
    expect(providers.getAllByText('no key')).toHaveLength(2)

    const [create, ...more] = api.sent.get('POST /v1/llm/providers') ?? []
    expect(more).toEqual([])
    expect(create).toMatchObject({
      name: 'llama.cpp at home',
      kind: 'openai_compatible',
      base_url: 'http://localhost:8080/v1',
    })
    // No key was typed: none is sent.
    expect((create as Schemas['ProviderCreate']).api_key || null).toBeNull()

    // Every task can use it now.
    expect(
      within(providerSelect('Conversation')).getByRole('option', { name: 'llama.cpp at home' }),
    ).toBeInTheDocument()
  })

  it("edits a provider's URL and asks for the key again", async () => {
    const api = withProviders()
    const { user } = await openLanguageModel(api)

    await user.click(providersBlock().getByRole('button', { name: 'Edit Anthropic at work' }))
    expect(field('Name')).toHaveValue('Anthropic at work')
    expect(field('Base URL')).toHaveValue('https://api.anthropic.com')
    expect(field(/^API key/)).toHaveValue('')
    expect(
      screen.getByText('Saved key ending in …a1b2. Leave empty to keep it.'),
    ).toBeInTheDocument()

    // Same URL, empty key: the check uses the saved key, which never comes back to the UI. The
    // Conversation row lists the same provider's models on its own, so look inside the form.
    const form = within(screen.getByRole('form', { name: 'Edit Anthropic at work' }))
    await user.click(form.getByRole('button', { name: 'Check' }))
    expect(await form.findByText('3 models available.')).toBeInTheDocument()
    const [check] = api.sent.get('POST /v1/llm/models') ?? []
    expect(check).toMatchObject({
      kind: 'anthropic',
      base_url: 'https://api.anthropic.com',
      provider_id: 'anthropic-work',
    })
    expect((check as Schemas['ProviderConnection']).api_key ?? null).toBeNull()

    // A new URL: the saved key is not sent there, so a new one is needed before saving.
    await user.clear(field('Base URL'))
    await user.type(field('Base URL'), 'https://proxy.example')
    expect(
      screen.getByText('The URL changed: enter the key again for this server.'),
    ).toBeInTheDocument()
    await user.click(providerForm().getByRole('button', { name: 'Save' }))
    expect(await screen.findByText('This provider needs an API key.')).toBeInTheDocument()
    expect(api.sent.has('PUT /v1/llm/providers/anthropic-work')).toBe(false)

    await user.type(field(/^API key/), TEST_KEY)
    await user.click(providerForm().getByRole('button', { name: 'Save' }))

    const providers = providersBlock()
    expect(await providers.findByText('https://proxy.example')).toBeInTheDocument()
    expect(providers.getByText(/…3456/)).toBeInTheDocument()
    expect(providers.queryByText(/…a1b2/)).not.toBeInTheDocument()
    expect(api.sent.get('PUT /v1/llm/providers/anthropic-work')).toEqual([
      { name: 'Anthropic at work', base_url: 'https://proxy.example', api_key: TEST_KEY },
    ])
    // The key is gone from the screen; the api keeps it.
    expect(screen.queryByDisplayValue(TEST_KEY)).not.toBeInTheDocument()
  })

  it('refuses to delete a provider in use and names the task', async () => {
    const api = withProviders()
    const { user } = await openLanguageModel(api)

    // Delete asks first; Cancel sends nothing.
    await user.click(providersBlock().getByRole('button', { name: 'Delete Anthropic at work' }))
    expect(screen.getByText('Delete Anthropic at work?')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(api.calls('DELETE /v1/llm/providers/anthropic-work')).toBe(0)

    await user.click(providersBlock().getByRole('button', { name: 'Delete Anthropic at work' }))
    expect(screen.getByText('Delete Anthropic at work?')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Delete' }))

    // The api's 409 `detail`, word for word, in an alert.
    const detail =
      'Anthropic at work is used by Conversation: choose another provider for it first.'
    const message = await screen.findByText(detail)
    expect(message.closest('[role="alert"]')).not.toBeNull()
    expect(api.calls('DELETE /v1/llm/providers/anthropic-work')).toBe(1)

    // Nothing was deleted.
    expect(
      providersBlock().getByRole('button', { name: 'Edit Anthropic at work' }),
    ).toBeInTheDocument()
    expect(api.settings.providers.map((p) => p.id)).toEqual([
      'environment',
      'anthropic-work',
      'llama-home',
    ])
  })

  it("rejects a duplicate name with the api's message", async () => {
    const api = withProviders()
    const { user } = await openLanguageModel(api)

    await user.click(addProvider())
    await user.click(screen.getByRole('radio', { name: /^Anthropic(?!-)/ }))
    expect(field('Name')).toHaveValue('Anthropic')
    expect(field('Base URL')).toHaveValue('https://api.anthropic.com')

    // Only case and surrounding spaces differ from a registered name.
    await user.clear(field('Name'))
    await user.type(field('Name'), ' ANTHROPIC at Work ')
    await user.type(field(/^API key/), TEST_KEY)
    await user.click(providerForm().getByRole('button', { name: 'Save' }))

    expect(
      await screen.findByText('A provider named ANTHROPIC at Work already exists.'),
    ).toBeInTheDocument()
    expect(api.settings.providers).toHaveLength(3)
    expect(providersBlock().getAllByRole('button', { name: /^Edit / })).toHaveLength(2)

    // The form stays open: another name goes through.
    await user.clear(field('Name'))
    await user.type(field('Name'), 'Anthropic personal')
    await user.click(providerForm().getByRole('button', { name: 'Save' }))
    expect(
      await providersBlock().findByRole('button', { name: 'Edit Anthropic personal' }),
    ).toBeInTheDocument()
  })

  it('checks an unsaved connection and shows the model count', async () => {
    const down = 'Could not connect to http://nowhere.example:9/v1.'
    const api = fakeApi({
      models: (_request, body) =>
        (body as Schemas['ProviderConnection']).base_url === 'http://nowhere.example:9/v1'
          ? Response.json({ detail: down }, { status: 502 })
          : undefined,
    })
    const { user } = await openLanguageModel(api)

    await user.click(addProvider())
    await user.click(screen.getByRole('radio', { name: /^OpenAI-compatible/ }))
    await user.type(field('Base URL'), 'http://localhost:1234/v1')
    // Task rows show model counts too: look inside the form.
    const form = within(screen.getByRole('form', { name: 'Add a provider' }))
    await user.click(form.getByRole('button', { name: 'Check' }))

    expect(await form.findByText('3 models available.')).toBeInTheDocument()
    expect(api.sent.get('POST /v1/llm/models')).toEqual([
      expect.objectContaining({ kind: 'openai_compatible', base_url: 'http://localhost:1234/v1' }),
    ])

    // A server that fails says why, in the provider's words.
    await user.clear(field('Base URL'))
    await user.type(field('Base URL'), 'http://nowhere.example:9/v1')
    await user.click(form.getByRole('button', { name: 'Check' }))
    expect(await form.findByText(down)).toBeInTheDocument()
    expect(form.queryByText('3 models available.')).not.toBeInTheDocument()

    // Checking saves nothing.
    expect(api.sent.has('POST /v1/llm/providers')).toBe(false)
    expect(api.settings.providers).toHaveLength(1)
  })
})

/** A second test key, built at runtime like `TEST_KEY`. Its hint is `…7890`. */
const OTHER_KEY = 'spare'.repeat(2) + '7890'

describe('Providers: audit', () => {
  it("says 'key saved' for a key too short for a hint, and keeps it when only the name changes", async () => {
    const api = fakeApi()
    api.settings = savedSettings([{ ...ANTHROPIC_AT_WORK, api_key_hint: null }], {
      conversation: ['anthropic-work', 'claude-sonnet-4-5'],
    })
    const { user } = await openLanguageModel(api)

    expect(providersBlock().getByText('key saved')).toBeInTheDocument()
    // Only the environment's provider has none.
    expect(providersBlock().getAllByText('no key')).toHaveLength(1)

    await user.click(providersBlock().getByRole('button', { name: 'Edit Anthropic at work' }))
    expect(
      screen.getByText('Saved key ending in ••••. Leave empty to keep it.'),
    ).toBeInTheDocument()
    await user.clear(field('Name'))
    await user.type(field('Name'), 'Claude at work')
    await user.click(providerForm().getByRole('button', { name: 'Save' }))

    expect(
      await providersBlock().findByRole('button', { name: 'Edit Claude at work' }),
    ).toBeInTheDocument()
    expect(providersBlock().getByText('key saved')).toBeInTheDocument()
    // An empty field sends no key: the api keeps the saved one for the same URL.
    expect(api.sent.get('PUT /v1/llm/providers/anthropic-work')).toEqual([
      { name: 'Claude at work', base_url: 'https://api.anthropic.com', api_key: null },
    ])
    // Tasks pick it by its new name.
    expect(providerSelect('Conversation')).toHaveDisplayValue('Claude at work')
  })

  it('deletes a provider no task uses, after asking, and tasks can no longer pick it', async () => {
    const api = fakeApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK, LLAMA_AT_HOME], {
      conversation: ['anthropic-work', 'claude-sonnet-4-5'],
    })
    const { user } = await openLanguageModel(api)
    expect(
      within(providerSelect('Corrections')).getByRole('option', { name: 'llama.cpp at home' }),
    ).toBeInTheDocument()

    await user.click(providersBlock().getByRole('button', { name: 'Delete llama.cpp at home' }))
    await user.click(screen.getByRole('button', { name: 'Delete' }))

    await waitFor(() => {
      expect(providersBlock().queryByText('llama.cpp at home')).not.toBeInTheDocument()
    })
    expect(api.calls('DELETE /v1/llm/providers/llama-home')).toBe(1)
    expect(api.settings.providers.map((p) => p.id)).toEqual(['environment', 'anthropic-work'])
    expect(screen.queryByText('Delete llama.cpp at home?')).not.toBeInTheDocument()
    expect(
      within(providerSelect('Corrections')).queryByRole('option', { name: 'llama.cpp at home' }),
    ).not.toBeInTheDocument()
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  it('reports a failed delete that is not a 409, deletes nothing, and clears it on the next try', async () => {
    const api = withProviders(
      fakeApi({ removeProvider: () => Response.json({ detail: 'disk full' }, { status: 500 }) }),
    )
    const { user } = await openLanguageModel(api)

    await user.click(providersBlock().getByRole('button', { name: 'Delete llama.cpp at home' }))
    await user.click(screen.getByRole('button', { name: 'Delete' }))

    const message = await screen.findByText('disk full')
    const alert = message.closest('[role="alert"]')
    expect(alert).not.toBeNull()
    expect(alert).toHaveTextContent('Could not delete')
    expect(providersBlock().getByText('llama.cpp at home')).toBeInTheDocument()
    expect(api.settings.providers).toHaveLength(3)

    // Asking again starts clean.
    await user.click(providersBlock().getByRole('button', { name: 'Delete llama.cpp at home' }))
    expect(screen.queryByText('disk full')).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(api.calls('DELETE /v1/llm/providers/llama-home')).toBe(1)
  })

  it('reports a delete that cannot reach the api', async () => {
    const api = withProviders(fakeApi({ removeProvider: unreachable }))
    const { user } = await openLanguageModel(api)

    await user.click(providersBlock().getByRole('button', { name: 'Delete llama.cpp at home' }))
    await user.click(screen.getByRole('button', { name: 'Delete' }))

    expect(await screen.findByText('Could not reach the api. Is it running?')).toBeInTheDocument()
    expect(providersBlock().getByText('llama.cpp at home')).toBeInTheDocument()
  })

  it('cancels adding a provider: the form closes, nothing is sent, and it opens afresh', async () => {
    const { user, api } = await openLanguageModel()

    await user.click(addProvider())
    // Before a preset is picked there is nothing to check or save.
    let form = providerForm('Add a provider')
    expect(form.queryByRole('button', { name: 'Check' })).not.toBeInTheDocument()
    expect(form.queryByRole('button', { name: 'Save' })).not.toBeInTheDocument()
    // While the form is open, a second one cannot be opened.
    expect(screen.queryByRole('button', { name: /add provider/i })).not.toBeInTheDocument()

    await user.click(form.getByRole('radio', { name: /^OpenAI-compatible/ }))
    await user.type(field('Base URL'), 'http://localhost:1234/v1')
    await user.type(field(/^API key/), TEST_KEY)
    await user.click(form.getByRole('button', { name: 'Cancel' }))

    expect(screen.queryByRole('form', { name: 'Add a provider' })).not.toBeInTheDocument()
    expect(screen.queryByDisplayValue(TEST_KEY)).not.toBeInTheDocument()
    expect(addProvider()).toBeInTheDocument()
    expect([...api.sent.keys()].filter((route) => route.includes('/v1/llm/'))).toEqual([])

    // Opened again, it starts from the preset choice with nothing typed.
    await user.click(addProvider())
    form = providerForm('Add a provider')
    expect(form.queryByLabelText('Name')).not.toBeInTheDocument()
    expect(form.getByRole('radiogroup', { name: 'Preset' })).toBeInTheDocument()
    for (const radio of form.getAllByRole('radio')) expect(radio).not.toBeChecked()

    // Cancel works before a preset is picked too.
    await user.click(form.getByRole('button', { name: 'Cancel' }))
    expect(screen.queryByRole('form', { name: 'Add a provider' })).not.toBeInTheDocument()
  })

  it('cancels an edit without sending anything', async () => {
    const api = withProviders()
    const { user } = await openLanguageModel(api)

    await user.click(providersBlock().getByRole('button', { name: 'Edit llama.cpp at home' }))
    // One form at a time: the other Edit buttons wait.
    expect(providersBlock().getByRole('button', { name: 'Edit Anthropic at work' })).toBeDisabled()
    await user.clear(field('Name'))
    await user.type(field('Name'), 'renamed')
    await user.click(providerForm('Edit llama.cpp at home').getByRole('button', { name: 'Cancel' }))

    expect(screen.queryByRole('form')).not.toBeInTheDocument()
    expect(providersBlock().getByText('llama.cpp at home')).toBeInTheDocument()
    expect(api.sent.has('PUT /v1/llm/providers/llama-home')).toBe(false)
    expect(providersBlock().getByRole('button', { name: 'Edit Anthropic at work' })).toBeEnabled()
  })

  it('holds Check and Save while either one runs', async () => {
    const { user } = await openLanguageModel(fakeApi({ models: pending, addProvider: pending }))

    await user.click(addProvider())
    await user.click(screen.getByRole('radio', { name: /^OpenAI-compatible/ }))
    await user.type(field('Base URL'), 'http://localhost:1234/v1')
    let form = providerForm('Add a provider')
    await user.click(form.getByRole('button', { name: 'Check' }))
    expect(form.getByRole('button', { name: 'Check' })).toBeDisabled()
    expect(form.getByRole('button', { name: 'Save' })).toBeDisabled()
    // Cancel always works.
    await user.click(form.getByRole('button', { name: 'Cancel' }))

    await user.click(addProvider())
    await user.click(screen.getByRole('radio', { name: /^OpenAI-compatible/ }))
    await user.type(field('Base URL'), 'http://localhost:1234/v1')
    form = providerForm('Add a provider')
    await user.click(form.getByRole('button', { name: 'Save' }))
    expect(form.getByRole('button', { name: 'Save' })).toBeDisabled()
    expect(form.getByRole('button', { name: 'Check' })).toBeDisabled()
    expect(form.getByRole('button', { name: 'Cancel' })).toBeEnabled()
  })

  it('a key typed for one preset does not follow a switch to another', async () => {
    const { user } = await openLanguageModel()

    await user.click(addProvider())
    await user.click(screen.getByRole('radio', { name: /^OpenAI(?!-)/ }))
    await user.type(field(/^API key/), TEST_KEY)
    await user.click(screen.getByRole('button', { name: 'Show the key' }))
    await user.click(screen.getByRole('radio', { name: /^Anthropic(?!-)/ }))

    expect(field('Name')).toHaveValue('Anthropic')
    expect(field('Base URL')).toHaveValue('https://api.anthropic.com')
    expect(field(/^API key/)).toHaveValue('')
    expect(field(/^API key/)).toHaveAttribute('type', 'password')
  })
})

describe('Providers: as the api stores them', () => {
  it('lists the URL the api stored, and an edit that leaves it keeps the key', async () => {
    const { user, api } = await openLanguageModel()

    await user.click(addProvider())
    await user.click(screen.getByRole('radio', { name: /^OpenAI-compatible/ }))
    await user.clear(field('Name'))
    await user.type(field('Name'), 'LM Studio')
    await user.type(field('Base URL'), 'HTTP://LocalHost:1234/v1/')
    await user.type(field(/^API key/), TEST_KEY)
    await user.click(providerForm().getByRole('button', { name: 'Save' }))

    // The api normalizes the URL (scheme and host in lower case, no trailing slash).
    const providers = providersBlock()
    expect(await providers.findByText('http://localhost:1234/v1')).toBeInTheDocument()
    expect(providers.queryByText(/LocalHost/)).not.toBeInTheDocument()
    expect(providers.getByText(/…3456/)).toBeInTheDocument()

    // The edit form starts from that URL, so an edit that leaves it keeps the key.
    await user.click(providers.getByRole('button', { name: 'Edit LM Studio' }))
    expect(field('Base URL')).toHaveValue('http://localhost:1234/v1')
    expect(
      screen.getByText('Saved key ending in …3456. Leave empty to keep it.'),
    ).toBeInTheDocument()
    await user.clear(field('Name'))
    await user.type(field('Name'), 'LM Studio at home')
    await user.click(providerForm().getByRole('button', { name: 'Save' }))

    expect(
      await providers.findByRole('button', { name: 'Edit LM Studio at home' }),
    ).toBeInTheDocument()
    expect(providers.getByText(/…3456/)).toBeInTheDocument()
    const id = String(api.settings.providers.at(-1)?.id)
    expect(api.sent.get(`PUT /v1/llm/providers/${id}`)).toEqual([
      { name: 'LM Studio at home', base_url: 'http://localhost:1234/v1', api_key: null },
    ])
  })
})

describe('Providers: API keys', () => {
  it('never stay on screen, and only create, update and check requests carry one', async () => {
    const api = fakeApi()
    const { user, queryClient } = await openLanguageModel(api)

    // Add a hosted provider: the key field hides what is typed.
    await user.click(addProvider())
    await user.click(screen.getByRole('radio', { name: /^OpenAI(?!-)/ }))
    expect(field(/^API key/)).toHaveAttribute('type', 'password')
    await user.type(field(/^API key/), TEST_KEY)
    const add = providerForm('Add a provider')
    await user.click(add.getByRole('button', { name: 'Check' }))
    expect(await add.findByText('3 models available.')).toBeInTheDocument()
    await user.click(add.getByRole('button', { name: 'Save' }))
    expect(await providersBlock().findByRole('button', { name: 'Edit OpenAI' })).toBeInTheDocument()
    expect(document.body.innerHTML).not.toContain(TEST_KEY)

    // Edit it with a new key: the field starts empty and hidden.
    await user.click(providersBlock().getByRole('button', { name: 'Edit OpenAI' }))
    expect(field(/^API key/)).toHaveValue('')
    expect(field(/^API key/)).toHaveAttribute('type', 'password')
    await user.type(field(/^API key/), OTHER_KEY)
    await user.click(providerForm().getByRole('button', { name: 'Save' }))
    expect(await providersBlock().findByText(/…7890/)).toBeInTheDocument()
    expect(screen.queryByRole('form')).not.toBeInTheDocument()
    expect(document.body.innerHTML).not.toContain(OTHER_KEY)

    // Use it for the conversation: list, test and save name the provider, never the key.
    await user.selectOptions(providerSelect('Conversation'), 'OpenAI')
    await user.clear(modelField('Conversation'))
    await user.click(await taskRow('Conversation').findByRole('button', { name: 'gpt-oss:120b' }))
    await user.click(screen.getByRole('button', { name: 'Test conversation' }))
    expect(await screen.findByText(/Replied in 842 ms/)).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Save conversation' }))
    await waitFor(() => {
      expect(api.settings.tasks[0]?.model).toBe('gpt-oss:120b')
    })

    const keyRoutes =
      /^(POST \/v1\/llm\/providers|PUT \/v1\/llm\/providers\/[^/]+|POST \/v1\/llm\/models)$/
    const carriers = [...api.sent.entries()]
      .filter(([, bodies]) =>
        bodies.some((body) =>
          [TEST_KEY, OTHER_KEY].some((key) => JSON.stringify(body).includes(key)),
        ),
      )
      .map(([route]) => route)
    expect(carriers.length).toBeGreaterThan(0)
    for (const route of carriers) expect(route).toMatch(keyRoutes)
    expect(api.sent.get('POST /v1/llm/test')).toEqual([
      { provider_id: expect.any(String) as string, model: 'gpt-oss:120b' },
    ])
    // No URL or header carries a key either.
    for (const [request] of api.fetch.mock.calls) {
      const where = `${request.url} ${JSON.stringify([...request.headers.entries()])}`
      expect(where).not.toContain(TEST_KEY)
      expect(where).not.toContain(OTHER_KEY)
    }
    // And the cached settings hold only the hint.
    const cached = JSON.stringify(queryClient.getQueryData(settingsQuery.queryKey))
    expect(cached).not.toContain(TEST_KEY)
    expect(cached).not.toContain(OTHER_KEY)
    expect(document.body.innerHTML).not.toContain(TEST_KEY)
    expect(document.body.innerHTML).not.toContain(OTHER_KEY)
  })
})

describe('Providers: keyboard', () => {
  it('reaches Add, Edit, Delete and the task selects by Tab, and works them with keys', async () => {
    const api = withProviders()
    const { user } = await openLanguageModel(api)
    const providers = providersBlock()

    providers.getByRole('button', { name: 'Edit Anthropic at work' }).focus()
    await user.tab({ shift: true })
    expect(addProvider()).toHaveFocus()
    for (const name of [
      'Edit Anthropic at work',
      'Delete Anthropic at work',
      'Edit llama.cpp at home',
      'Delete llama.cpp at home',
    ]) {
      await user.tab()
      expect(providers.getByRole('button', { name })).toHaveFocus()
    }
    await user.tab()
    expect(providerSelect('Conversation')).toHaveFocus()

    // Delete by keyboard: Enter asks, and the answers are reachable by Tab.
    providers.getByRole('button', { name: 'Delete llama.cpp at home' }).focus()
    await user.keyboard('{Enter}')
    expect(screen.getByText('Delete llama.cpp at home?')).toBeInTheDocument()
    const confirm = screen.getByRole('button', { name: 'Delete' })
    const cancel = screen.getByRole('button', { name: 'Cancel' })
    confirm.focus()
    await user.tab()
    expect(cancel).toHaveFocus()
    await user.keyboard('{Enter}')
    expect(screen.queryByText('Delete llama.cpp at home?')).not.toBeInTheDocument()

    // Edit by keyboard: Space opens the form, whose fields follow in order.
    providers.getByRole('button', { name: 'Edit llama.cpp at home' }).focus()
    await user.keyboard(' ')
    const form = providerForm('Edit llama.cpp at home')
    form.getByRole('textbox', { name: 'Name' }).focus()
    await user.tab()
    expect(form.getByRole('textbox', { name: 'Base URL' })).toHaveFocus()
    await user.tab()
    expect(field(/^API key/)).toHaveFocus()
    await user.tab()
    expect(form.getByRole('button', { name: 'Show the key' })).toHaveFocus()

    // Add by keyboard: the presets are a radio group.
    await user.click(form.getByRole('button', { name: 'Cancel' }))
    addProvider().focus()
    await user.keyboard('{Enter}')
    const add = providerForm('Add a provider')
    expect(add.getByRole('radiogroup', { name: 'Preset' })).toBeInTheDocument()
  })

  it('names every control of the section, with a form open or a delete to confirm', async () => {
    const api = withProviders()
    const { user, container } = await openLanguageModel(api)
    const section = container.querySelector('#language-model')
    expect(section).not.toBeNull()
    const controls = () =>
      ['button', 'combobox', 'textbox', 'radio', 'link', 'checkbox'].flatMap((role) =>
        within(section as HTMLElement).queryAllByRole(role),
      )
    const expectAllNamed = () => {
      const all = controls()
      expect(all.length).toBeGreaterThan(0)
      for (const control of all) expect(control).toHaveAccessibleName()
    }

    expectAllNamed()
    await user.click(providersBlock().getByRole('button', { name: 'Delete llama.cpp at home' }))
    expectAllNamed()
    await user.click(screen.getByRole('button', { name: 'Cancel' }))
    await user.click(addProvider())
    expectAllNamed()
    await user.click(screen.getByRole('radio', { name: /^Ollama Cloud/ }))
    expectAllNamed()
    await user.click(screen.getByRole('button', { name: 'Cancel' }))
    await user.click(providersBlock().getByRole('button', { name: 'Edit Anthropic at work' }))
    expectAllNamed()
    await user.selectOptions(providerSelect('Corrections'), 'llama.cpp at home')
    expectAllNamed()
  })
})

/** The Providers row of the provider called `name`: an `li` of the Providers region. */
function providerRow(name: string) {
  const row = providersBlock()
    .getAllByRole('listitem')
    .find((item) => within(item).queryByText(name) !== null)
  if (!row) throw new Error(`No provider row for ${name}`)
  return within(row)
}

/** What the `role="status"` lines inside `region` say, empty ones left out. */
const announced = (region: HTMLElement | null) => {
  if (!region) throw new Error('No region to look in')
  return within(region)
    .queryAllByRole('status')
    .map((line) => line.textContent.trim())
    .filter((text) => text !== '')
}
const providersRegion = () => screen.getByRole('region', { name: 'Providers' })
const languageModelSection = () => document.getElementById('language-model')

/** The innermost element holding both `first` and `second`. */
function commonLine(first: Element, second: Element) {
  let line = first.parentElement
  while (line && !line.contains(second)) line = line.parentElement
  if (!line) throw new Error('The two elements share no ancestor')
  return line
}

describe('Providers: focus and announcements', () => {
  it('Add provider moves focus to the first preset; Cancel brings it back and says nothing', async () => {
    const { user } = await openLanguageModel(withProviders())

    await user.click(addProvider())
    const form = providerForm('Add a provider')
    const [first] = form.getAllByRole('radio')
    expect(first).toHaveAccessibleName(/^Ollama(?! Cloud)/)
    expect(first).toHaveFocus()

    await user.click(form.getByRole('radio', { name: /^OpenAI-compatible/ }))
    await user.click(form.getByRole('button', { name: 'Cancel' }))

    expect(addProvider()).toHaveFocus()
    expect(announced(languageModelSection())).toEqual([])
  })

  it('Edit moves focus to the Name field; Cancel brings it back to Edit and says nothing', async () => {
    const { user } = await openLanguageModel(withProviders())

    await user.click(providersBlock().getByRole('button', { name: 'Edit llama.cpp at home' }))
    const form = providerForm('Edit llama.cpp at home')
    expect(form.getByRole('textbox', { name: 'Name' })).toHaveFocus()

    await user.click(form.getByRole('button', { name: 'Cancel' }))

    expect(providersBlock().getByRole('button', { name: 'Edit llama.cpp at home' })).toHaveFocus()
    expect(announced(languageModelSection())).toEqual([])
  })

  it('saving a new provider returns focus to Add provider and says it was added', async () => {
    const { user } = await openLanguageModel()

    await user.click(addProvider())
    await user.click(screen.getByRole('radio', { name: /^OpenAI-compatible/ }))
    await user.clear(field('Name'))
    await user.type(field('Name'), 'llama.cpp at home')
    await user.type(field('Base URL'), 'http://localhost:8080/v1')
    await user.click(providerForm().getByRole('button', { name: 'Save' }))

    await waitFor(() => {
      expect(announced(providersRegion())).toContain('Added llama.cpp at home.')
    })
    await waitFor(() => {
      expect(addProvider()).toHaveFocus()
    })
  })

  it('saving an edit returns focus to its Edit button, under the new name, and says it was saved', async () => {
    const { user } = await openLanguageModel(withProviders())

    await user.click(providersBlock().getByRole('button', { name: 'Edit llama.cpp at home' }))
    await user.clear(field('Name'))
    await user.type(field('Name'), 'llama.cpp in the attic')
    await user.click(providerForm().getByRole('button', { name: 'Save' }))

    await waitFor(() => {
      expect(announced(providersRegion())).toContain('Saved llama.cpp in the attic.')
    })
    await waitFor(() => {
      expect(
        providersBlock().getByRole('button', { name: 'Edit llama.cpp in the attic' }),
      ).toHaveFocus()
    })
  })

  it('names the provider as the api saved it, not as it was typed', async () => {
    // This api saves names its own way (runs of spaces made one); the UI only trims the ends.
    let api: FakeApi | undefined = undefined
    const savedAs = (name: string) => () => {
      if (!api) return undefined
      api.settings = savedSettings([{ ...LLAMA_AT_HOME, name }], {
        conversation: ['environment', 'gemma-3-4b-it-q4'],
      })
      return Response.json(api.settings)
    }
    api = fakeApi({
      addProvider: savedAs('llama.cpp at home'),
      updateProvider: savedAs('llama.cpp in the attic'),
    })
    const { user } = await openLanguageModel(api)

    await user.click(addProvider())
    await user.click(screen.getByRole('radio', { name: /^OpenAI-compatible/ }))
    await user.clear(field('Name'))
    await user.type(field('Name'), 'llama.cpp   at home')
    await user.type(field('Base URL'), 'http://localhost:8080/v1')
    await user.click(providerForm().getByRole('button', { name: 'Save' }))

    await waitFor(() => {
      expect(announced(providersRegion())).toContain('Added llama.cpp at home.')
    })
    expect(announced(providersRegion())).not.toContain('Added llama.cpp   at home.')
    await waitFor(() => {
      expect(addProvider()).toHaveFocus()
    })

    await user.click(providersBlock().getByRole('button', { name: 'Edit llama.cpp at home' }))
    await user.clear(field('Name'))
    await user.type(field('Name'), 'llama.cpp   in the attic')
    await user.click(providerForm().getByRole('button', { name: 'Save' }))

    await waitFor(() => {
      expect(announced(providersRegion())).toContain('Saved llama.cpp in the attic.')
    })
    await waitFor(() => {
      expect(
        providersBlock().getByRole('button', { name: 'Edit llama.cpp in the attic' }),
      ).toHaveFocus()
    })
  })

  it("Delete moves focus to the confirmation's Cancel, and Cancel back to Delete", async () => {
    const api = withProviders()
    const { user } = await openLanguageModel(api)

    await user.click(providersBlock().getByRole('button', { name: 'Delete llama.cpp at home' }))
    expect(screen.getByText('Delete llama.cpp at home?')).toBeInTheDocument()
    expect(providerRow('llama.cpp at home').getByRole('button', { name: 'Cancel' })).toHaveFocus()

    await user.click(providerRow('llama.cpp at home').getByRole('button', { name: 'Cancel' }))

    expect(providersBlock().getByRole('button', { name: 'Delete llama.cpp at home' })).toHaveFocus()
    expect(api.calls('DELETE /v1/llm/providers/llama-home')).toBe(0)
    expect(announced(languageModelSection())).toEqual([])
  })

  it('a delete moves focus to Add provider and says what was deleted', async () => {
    const api = withProviders()
    const { user } = await openLanguageModel(api)

    await user.click(providersBlock().getByRole('button', { name: 'Delete llama.cpp at home' }))
    await user.click(providerRow('llama.cpp at home').getByRole('button', { name: 'Delete' }))

    await waitFor(() => {
      expect(providersBlock().queryByText('llama.cpp at home')).not.toBeInTheDocument()
    })
    await waitFor(() => {
      expect(announced(providersRegion())).toContain('Deleted llama.cpp at home.')
    })
    await waitFor(() => {
      expect(addProvider()).toHaveFocus()
    })
  })

  it('a refused delete returns focus to Delete and shows why', async () => {
    const api = withProviders()
    const { user } = await openLanguageModel(api)

    await user.click(providersBlock().getByRole('button', { name: 'Delete Anthropic at work' }))
    await user.click(providerRow('Anthropic at work').getByRole('button', { name: 'Delete' }))

    const detail =
      'Anthropic at work is used by Conversation: choose another provider for it first.'
    const message = await screen.findByText(detail)
    expect(message.closest('[role="alert"]')).toHaveTextContent('Could not delete')
    await waitFor(() => {
      expect(
        providersBlock().getByRole('button', { name: 'Delete Anthropic at work' }),
      ).toHaveFocus()
    })
    expect(announced(providersRegion())).toEqual([])
  })
})

describe('Providers: presets', () => {
  it("shows each provider's preset in its details line, with the URL and the key hint", async () => {
    await openLanguageModel(withProviders())

    const rows = [
      {
        name: 'OpenAI-compatible (environment)',
        preset: 'OpenAI-compatible',
        url: 'http://llm:8080/v1',
        key: 'no key',
      },
      {
        name: 'Anthropic at work',
        preset: 'Anthropic',
        url: 'https://api.anthropic.com',
        key: /…a1b2/,
      },
      {
        name: 'llama.cpp at home',
        preset: 'OpenAI-compatible',
        url: 'http://localhost:8080/v1',
        key: 'no key',
      },
    ]
    expect(providersBlock().getAllByRole('listitem')).toHaveLength(rows.length)
    for (const { name, preset, url, key } of rows) {
      const row = providerRow(name)
      const label = row.getByText(preset)
      // Plain text, not the mono URL.
      expect(label.closest('code')).toBeNull()
      // On the line with the URL and the key hint, not the name's.
      const details = commonLine(row.getByText(url), label)
      expect(details).toContainElement(row.getByText(key))
      expect(details).not.toContainElement(row.getByText(name))
    }
  })

  it('the edit form says which preset the provider uses, since it cannot change', async () => {
    const { user } = await openLanguageModel(withProviders())

    await user.click(providersBlock().getByRole('button', { name: 'Edit Anthropic at work' }))
    const form = providerForm('Edit Anthropic at work')
    expect(form.getByText(fullText('Preset: Anthropic'))).toBeInTheDocument()
    expect(form.queryByRole('radiogroup', { name: 'Preset' })).not.toBeInTheDocument()

    await user.click(form.getByRole('button', { name: 'Cancel' }))
    await user.click(providersBlock().getByRole('button', { name: 'Edit llama.cpp at home' }))
    expect(
      providerForm('Edit llama.cpp at home').getByText(fullText('Preset: OpenAI-compatible')),
    ).toBeInTheDocument()
  })

  it("names a provider's kind when the api's presets no longer list it", async () => {
    const api = withProviders(
      fakeApi({
        presets: () => Response.json(PRESETS.filter((preset) => preset.kind !== 'anthropic')),
      }),
    )
    const { user } = await openLanguageModel(api)

    const row = providerRow('Anthropic at work')
    const kind = row.getByText('anthropic')
    expect(commonLine(row.getByText('https://api.anthropic.com'), kind)).toContainElement(
      row.getByText(/…a1b2/),
    )

    await user.click(providersBlock().getByRole('button', { name: 'Edit Anthropic at work' }))
    expect(
      providerForm('Edit Anthropic at work').getByText(fullText('Preset: anthropic')),
    ).toBeInTheDocument()
  })
})
