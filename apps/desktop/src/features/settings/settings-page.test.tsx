import { act, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { ANTHROPIC_AT_WORK, LLAMA_AT_HOME, fakeApi, pending, savedSettings } from '@/test/fake-api'
import {
  ENVIRONMENT_NOTE,
  TEST_KEY,
  field,
  fullText,
  modelField,
  openLanguageModel,
  providerForm,
  providerSelect,
  providersBlock,
  taskRow,
} from '@/test/language-model'
import { PHONE_ON_ANOTHER_SERVER, THIS_PHONE, asPhone, resetTauri, settle } from '@/test/fake-tauri'
import { renderApp } from '@/test/render-app'

const failure = (status: number, detail: unknown) => () => Response.json({ detail }, { status })

const resetButton = () => screen.getByRole('button', { name: /reset to defaults/i })

/** Saved settings: two registered providers, each running a task. */
function saved(api = fakeApi()) {
  api.settings = savedSettings([ANTHROPIC_AT_WORK, LLAMA_AT_HOME], {
    conversation: ['anthropic-work', 'claude-sonnet-4-5'],
    corrections: ['llama-home', 'qwen3:8b'],
  })
  return api
}

describe('Language model settings', () => {
  it('starts from the environment: its built-in provider and model, and a note', async () => {
    await openLanguageModel()

    expect(providersBlock().getByText('OpenAI-compatible (environment)')).toBeInTheDocument()
    expect(providerSelect('Conversation')).toHaveDisplayValue('OpenAI-compatible (environment)')
    expect(modelField('Conversation')).toHaveValue('gemma-3-4b-it-q4')
    expect(providerSelect('Corrections')).toHaveDisplayValue('Same as conversation')
    expect(screen.getByText(fullText(ENVIRONMENT_NOTE))).toBeInTheDocument()
    expect(resetButton()).toBeDisabled()
  })

  it('sets up Ollama Cloud end to end: register it with a key, pick a model, test, save', async () => {
    const { user, api } = await openLanguageModel()

    await user.click(screen.getByRole('button', { name: /add provider/i }))
    await user.click(screen.getByRole('radio', { name: /^Ollama Cloud/ }))
    expect(field('Name')).toHaveValue('Ollama Cloud')
    expect(field('Base URL')).toHaveValue('https://ollama.com')
    expect(screen.getByRole('link', { name: /get a key/i })).toHaveAttribute(
      'href',
      'https://ollama.com/settings/keys',
    )

    // A required key is checked before anything is sent.
    await user.click(screen.getByRole('button', { name: 'Check' }))
    expect(await screen.findByText('This provider needs an API key.')).toBeInTheDocument()
    expect(api.sent.has('POST /v1/llm/models')).toBe(false)

    await user.type(field('API key'), TEST_KEY)
    await user.click(screen.getByRole('button', { name: 'Check' }))
    // Task rows show model counts too: look inside the form.
    const form = within(screen.getByRole('form', { name: 'Add a provider' }))
    expect(await form.findByText('3 models available.')).toBeInTheDocument()
    expect(api.sent.get('POST /v1/llm/models')).toEqual([
      expect.objectContaining({
        kind: 'ollama_cloud',
        base_url: 'https://ollama.com',
        api_key: TEST_KEY,
      }),
    ])

    await user.click(providerForm().getByRole('button', { name: 'Save' }))
    const providers = providersBlock()
    expect(await providers.findByRole('button', { name: 'Edit Ollama Cloud' })).toBeInTheDocument()
    expect(providers.getByText(/…3456/)).toBeInTheDocument()
    expect(api.sent.get('POST /v1/llm/providers')).toEqual([
      {
        name: 'Ollama Cloud',
        kind: 'ollama_cloud',
        base_url: 'https://ollama.com',
        api_key: TEST_KEY,
      },
    ])
    // The key is gone from the screen; the api keeps it.
    expect(screen.queryByDisplayValue(TEST_KEY)).not.toBeInTheDocument()
    const id = api.settings.providers.at(-1)?.id

    // The conversation moves to it: its models load, one is picked, tested and saved.
    await user.selectOptions(providerSelect('Conversation'), 'Ollama Cloud')
    await user.clear(modelField('Conversation'))
    await user.click(await taskRow('Conversation').findByRole('button', { name: 'gpt-oss:120b' }))
    expect(modelField('Conversation')).toHaveValue('gpt-oss:120b')

    await user.click(screen.getByRole('button', { name: 'Test conversation' }))
    expect(await screen.findByText(/Replied in 842 ms/)).toBeInTheDocument()
    expect(api.sent.get('POST /v1/llm/test')).toEqual([{ provider_id: id, model: 'gpt-oss:120b' }])

    await user.click(screen.getByRole('button', { name: 'Save conversation' }))
    await waitFor(() => {
      expect(api.settings.tasks[0]).toEqual({
        task: 'conversation',
        provider_id: id,
        model: 'gpt-oss:120b',
        same_as_conversation: false,
      })
    })
    expect(screen.queryByText(fullText(ENVIRONMENT_NOTE))).not.toBeInTheDocument()
    expect(resetButton()).toBeEnabled()
  })

  it('validates the provider form and the model name', async () => {
    const { user, api } = await openLanguageModel()

    await user.click(screen.getByRole('button', { name: /add provider/i }))
    await user.click(screen.getByRole('radio', { name: /^OpenAI-compatible/ }))
    await user.clear(field('Name'))
    await user.type(field('Base URL'), 'ftp://example.com')
    await user.click(providerForm().getByRole('button', { name: 'Save' }))

    expect(await screen.findByText('Enter a name.')).toBeInTheDocument()
    expect(screen.getByText('Enter an http:// or https:// URL.')).toBeInTheDocument()
    expect(field('Base URL')).toHaveAttribute('aria-invalid', 'true')

    await user.type(field('Name'), 'x'.repeat(61))
    await user.clear(field('Base URL'))
    await user.click(providerForm().getByRole('button', { name: 'Save' }))
    expect(await screen.findByText('Keep the name under 60 characters.')).toBeInTheDocument()
    expect(screen.getByText('Enter the base URL.')).toBeInTheDocument()
    expect(api.sent.has('POST /v1/llm/providers')).toBe(false)
    await user.click(screen.getByRole('button', { name: 'Cancel' }))

    // A task's model: today's rules, checked before saving.
    await user.clear(modelField('Conversation'))
    await user.type(modelField('Conversation'), 'two words')
    await user.click(screen.getByRole('button', { name: 'Save conversation' }))
    expect(await screen.findByText('Model names have no spaces.')).toBeInTheDocument()
    expect(modelField('Conversation')).toHaveAttribute('aria-invalid', 'true')

    await user.clear(modelField('Conversation'))
    await user.click(screen.getByRole('button', { name: 'Save conversation' }))
    expect(await screen.findByText('Pick or type a model.')).toBeInTheDocument()
    expect(api.sent.has('PUT /v1/llm/tasks/conversation')).toBe(false)
  })

  it("reports failed tests, and shows the api's 422 problems", async () => {
    const api = fakeApi({
      test: () =>
        Response.json({
          ok: false,
          latency_ms: null,
          reply: null,
          error: 'Rate limit (HTTP 429).',
        }),
    })
    const { user } = await openLanguageModel(api)

    await user.click(screen.getByRole('button', { name: 'Test conversation' }))
    expect(await screen.findByText('The test failed')).toBeInTheDocument()
    expect(screen.getByText('Rate limit (HTTP 429).')).toBeInTheDocument()

    // A key with a space inside passes the form; the api's ValidationProblem says why it failed.
    await user.click(screen.getByRole('button', { name: /add provider/i }))
    await user.click(screen.getByRole('radio', { name: /^OpenAI-compatible/ }))
    await user.type(field('Base URL'), 'http://localhost:1234/v1')
    await user.type(field(/^API key/), 'two parts')
    await user.click(providerForm().getByRole('button', { name: 'Save' }))
    expect(
      await screen.findByText(
        'Value error, An API key has no spaces or special characters inside: paste it again.',
      ),
    ).toBeInTheDocument()
    expect(api.settings.providers).toHaveLength(1)
  })

  it('reports a failed reset', async () => {
    const { user } = await openLanguageModel(saved(fakeApi({ reset: failure(500, 'disk full') })))

    await user.click(resetButton())
    await user.click(screen.getByRole('button', { name: 'Yes, reset' }))

    expect(await screen.findByText('Could not reset')).toBeInTheDocument()
    expect(screen.getByText('disk full')).toBeInTheDocument()
  })

  it('treats a network failure during a test as a failed test', async () => {
    const { user } = await openLanguageModel(
      fakeApi({ test: () => Promise.reject(new TypeError('Failed to fetch')) }),
    )

    await user.click(screen.getByRole('button', { name: 'Test conversation' }))

    expect(await screen.findByText('Could not reach the api. Is it running?')).toBeInTheDocument()
  })

  it('reset brings back the environment provider and default tasks', async () => {
    const api = saved()
    const { user } = await openLanguageModel(api)
    expect(screen.queryByText(fullText(ENVIRONMENT_NOTE))).not.toBeInTheDocument()
    expect(providerSelect('Corrections')).toHaveDisplayValue('llama.cpp at home')

    // It asks first; Cancel sends nothing.
    await user.click(resetButton())
    expect(screen.getByText('Delete saved settings and keys?')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(api.sent.has('DELETE /v1/llm/settings')).toBe(false)

    await user.click(resetButton())
    await user.click(screen.getByRole('button', { name: 'Yes, reset' }))

    expect(
      await screen.findByText(
        'Back to the defaults from the environment. Saved keys were deleted.',
      ),
    ).toBeInTheDocument()
    const providers = providersBlock()
    expect(providers.getByText('OpenAI-compatible (environment)')).toBeInTheDocument()
    expect(providers.getByText('built-in')).toBeInTheDocument()
    expect(providers.queryByText('Anthropic at work')).not.toBeInTheDocument()
    expect(providers.queryByText('llama.cpp at home')).not.toBeInTheDocument()
    expect(providers.queryByRole('button', { name: /^(Edit|Delete) / })).not.toBeInTheDocument()

    expect(providerSelect('Conversation')).toHaveDisplayValue('OpenAI-compatible (environment)')
    expect(modelField('Conversation')).toHaveValue('gemma-3-4b-it-q4')
    expect(providerSelect('Corrections')).toHaveDisplayValue('Same as conversation')
    expect(taskRow('Corrections').queryByRole('textbox')).not.toBeInTheDocument()

    expect(screen.getByText(fullText(ENVIRONMENT_NOTE))).toBeInTheDocument()
    expect(resetButton()).toBeDisabled()
  })

  it('shows and hides the key', async () => {
    const { user } = await openLanguageModel()
    await user.click(screen.getByRole('button', { name: /add provider/i }))
    await user.click(screen.getByRole('radio', { name: /^OpenAI-compatible/ }))

    expect(field('API key (optional)')).toHaveAttribute('type', 'password')
    await user.click(screen.getByRole('button', { name: 'Show the key' }))
    expect(field('API key (optional)')).toHaveAttribute('type', 'text')
    await user.click(screen.getByRole('button', { name: 'Hide the key' }))
    expect(field('API key (optional)')).toHaveAttribute('type', 'password')
  })

  it('keeps typed model names that are not listed', async () => {
    const { user } = await openLanguageModel()
    const conversation = taskRow('Conversation')
    expect(await conversation.findByText('2 models available.')).toBeInTheDocument()

    await user.clear(modelField('Conversation'))
    await user.type(modelField('Conversation'), 'not-listed-model')

    expect(
      conversation.getByText('No listed model matches: the name will be used as typed.'),
    ).toBeInTheDocument()
    expect(modelField('Conversation')).toHaveValue('not-listed-model')
  })

  it('explains when the settings cannot be loaded, and retries', async () => {
    const api = fakeApi({ settings: failure(500, 'boom') })
    const { user } = renderApp('/settings', api)

    expect(await screen.findByText('Could not load the model settings')).toBeInTheDocument()
    expect(screen.getByText('boom')).toBeInTheDocument()

    api.fetch.mockClear()
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    expect(api.fetch).toHaveBeenCalled()
  })

  it('reports a preset catalogue failure too', async () => {
    renderApp('/settings', fakeApi({ presets: failure(503, 'starting') }))

    expect(await screen.findByText('starting')).toBeInTheDocument()
  })

  it('shows placeholders while loading', async () => {
    renderApp('/settings', fakeApi({ settings: pending }))

    expect(await screen.findByLabelText('Loading')).toBeInTheDocument()
  })
})

describe('Appearance and backend settings', () => {
  it('picks the theme', async () => {
    const { user } = await openLanguageModel()
    const theme = screen.getByRole('radiogroup', { name: 'Theme' })

    await user.click(within(theme).getByRole('radio', { name: 'Dark' }))
    expect(document.documentElement).toHaveClass('dark')

    await user.click(within(theme).getByRole('radio', { name: 'Light' }))
    expect(document.documentElement).not.toHaveClass('dark')

    await user.click(within(theme).getByRole('radio', { name: 'System' }))
    expect(within(theme).getByRole('radio', { name: 'System' })).toBeChecked()
  })

  it('shows where the backend is', async () => {
    await openLanguageModel()

    expect(screen.getByText(window.location.origin)).toBeInTheDocument()
  })
})

const SAVED_NOTICE = 'Saved. It applies from the next conversation.'
const RESET_NOTICE = 'Back to the defaults from the environment. Saved keys were deleted.'

async function resetToDefaults(user: ReturnType<typeof renderApp>['user']) {
  await user.click(resetButton())
  await user.click(screen.getByRole('button', { name: 'Yes, reset' }))
  expect(await screen.findByText(RESET_NOTICE)).toBeInTheDocument()
}

describe('Language model settings: the common case', () => {
  it('one provider for the conversation: register it, pick its model, save, and nothing more', async () => {
    const { user, api } = await openLanguageModel()

    // Register: the preset fills in the name and the URL; a local Ollama needs no key.
    await user.click(screen.getByRole('button', { name: /add provider/i }))
    await user.click(screen.getByRole('radio', { name: /^Ollama(?! Cloud)/ }))
    await user.click(providerForm().getByRole('button', { name: 'Save' }))
    expect(await providersBlock().findByRole('button', { name: 'Edit Ollama' })).toBeInTheDocument()
    const id = api.settings.providers.at(-1)?.id

    // Pick it for the conversation: its models load on their own, one click picks one.
    await user.selectOptions(providerSelect('Conversation'), 'Ollama')
    await user.click(await taskRow('Conversation').findByRole('button', { name: 'qwen3:8b' }))
    await user.click(screen.getByRole('button', { name: 'Save conversation' }))

    await waitFor(() => {
      expect(api.settings.tasks).toEqual([
        { task: 'conversation', provider_id: id, model: 'qwen3:8b', same_as_conversation: false },
        { task: 'corrections', provider_id: null, model: null, same_as_conversation: true },
        { task: 'notes', provider_id: null, model: null, same_as_conversation: true },
        { task: 'material', provider_id: null, model: null, same_as_conversation: true },
      ])
    })
    // Two changes, no test or corrections step, and no "Load models" click.
    const changes = api.requests.filter((request) => !request.startsWith('GET '))
    expect(changes).toEqual(['POST /v1/llm/providers', 'PUT /v1/llm/tasks/conversation'])
    expect(api.calls(`GET /v1/llm/providers/${String(id)}/models`)).toBe(1)
    expect(await screen.findByText(SAVED_NOTICE)).toBeInTheDocument()
  })
})

describe('Language model settings: after a reset', () => {
  it('drops unsaved task edits and shows the defaults again', async () => {
    const api = saved()
    const { user } = await openLanguageModel(api)

    await user.clear(modelField('Conversation'))
    await user.type(modelField('Conversation'), 'claude-haiku-4-5')
    await user.selectOptions(providerSelect('Corrections'), 'Anthropic at work')
    await resetToDefaults(user)

    expect(providerSelect('Conversation')).toHaveDisplayValue('OpenAI-compatible (environment)')
    expect(modelField('Conversation')).toHaveValue('gemma-3-4b-it-q4')
    expect(providerSelect('Corrections')).toHaveDisplayValue('Same as conversation')
    expect(taskRow('Corrections').queryByRole('textbox')).not.toBeInTheDocument()
    expect(api.sent.has('PUT /v1/llm/tasks/conversation')).toBe(false)
  })

  it('drops unsaved task edits even when the saved tasks already matched the defaults', async () => {
    // Saved because a provider was added, while the tasks still match the environment's.
    const api = fakeApi()
    api.settings = savedSettings([LLAMA_AT_HOME], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
    })
    const { user } = await openLanguageModel(api)

    await user.clear(modelField('Conversation'))
    await user.type(modelField('Conversation'), 'qwen3:8b')
    await user.selectOptions(providerSelect('Corrections'), 'llama.cpp at home')
    await resetToDefaults(user)

    expect(modelField('Conversation')).toHaveValue('gemma-3-4b-it-q4')
    expect(providerSelect('Corrections')).toHaveDisplayValue('Same as conversation')
    expect(taskRow('Corrections').queryByRole('textbox')).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Save corrections' })).not.toBeInTheDocument()
  })

  it('no longer says a task was saved', async () => {
    const api = saved()
    const { user } = await openLanguageModel(api)

    await user.clear(modelField('Conversation'))
    await user.type(modelField('Conversation'), 'claude-haiku-4-5')
    await user.click(screen.getByRole('button', { name: 'Save conversation' }))
    expect(await screen.findByText(SAVED_NOTICE)).toBeInTheDocument()

    await resetToDefaults(user)

    // What was saved is gone: in the section, only the reset's own notice remains. (Other
    // sections and the shell have status lines of their own.)
    expect(screen.queryByText(SAVED_NOTICE)).not.toBeInTheDocument()
    const section = document.getElementById('language-model')
    expect(section).not.toBeNull()
    expect(
      within(section as HTMLElement)
        .getAllByRole('status')
        .map((status) => status.textContent),
    ).toEqual([RESET_NOTICE])
  })

  it('closes the form of a provider the reset deleted', async () => {
    const api = saved()
    const { user } = await openLanguageModel(api)

    await user.click(providersBlock().getByRole('button', { name: 'Edit llama.cpp at home' }))
    await user.clear(field('Name'))
    await user.type(field('Name'), 'renamed')
    await resetToDefaults(user)

    // The provider no longer exists: there is nothing left to edit or save.
    expect(screen.queryByRole('form', { name: 'Edit llama.cpp at home' })).not.toBeInTheDocument()
    expect(screen.queryByDisplayValue('renamed')).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: /add provider/i })).toBeInTheDocument()
  })
})

const PHONE_VOICE_LINE = "The tutor's voice comes to this phone in the next update."

/** The Voice section's card. */
function voiceSection() {
  const heading = screen.getByRole('heading', { name: 'Voice' })
  const card = heading.closest('[data-slot="card"]')
  if (!(card instanceof HTMLElement)) throw new Error('no card')
  return within(card)
}

describe('Settings in the phone app', () => {
  afterEach(resetTauri)

  it('the phone hides the speech section and says why', async () => {
    asPhone(THIS_PHONE)
    const api = fakeApi()
    renderApp('/settings', api)

    expect(await screen.findByText(PHONE_VOICE_LINE)).toBeInTheDocument()
    await act(settle)
    // No speech models, no voice picker, no engine choice: nothing of the voice is asked for.
    expect(voiceSection().queryByRole('radiogroup')).not.toBeInTheDocument()
    expect(
      voiceSection().queryByText('Systran/faster-distil-whisper-small.en'),
    ).not.toBeInTheDocument()
    expect(voiceSection().queryByText('One-time setup')).not.toBeInTheDocument()
    expect(api.requests.filter((request) => request.includes('/v1/speech/'))).toEqual([])
    // The rest of Settings is there.
    expect(screen.getByRole('heading', { name: 'Language model' })).toBeInTheDocument()
  })

  it('the phone on another server keeps the speech section, as the client app does', async () => {
    asPhone(PHONE_ON_ANOTHER_SERVER)
    renderApp('/settings')

    expect(await screen.findByText('Systran/faster-distil-whisper-small.en')).toBeInTheDocument()
    expect(screen.queryByText(PHONE_VOICE_LINE)).not.toBeInTheDocument()
  })
})
