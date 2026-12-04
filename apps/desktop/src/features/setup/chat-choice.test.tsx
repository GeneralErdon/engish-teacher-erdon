import { screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import type { Schemas } from '@/lib/api/client'
import { ANTHROPIC_AT_WORK, REJECTED_KEY, SYSTEM, pending, savedSettings } from '@/test/fake-api'
import { resetTauri } from '@/test/fake-tauri'
import {
  API_MODEL,
  addAnthropic,
  alertWith,
  apiOption,
  chatModel,
  findLocalOption,
  firstRunApi,
  localOption,
  renderLocal,
  startButton,
  testModel,
  welcome,
} from '@/test/first-run'

import { FirstRun } from './first-run'

afterEach(resetTauri)

const MODEL = API_MODEL

/** A computer without a GPU fit for a local model: the api recommends an API. */
function withoutGpu() {
  const api = firstRunApi()
  api.system = { ...SYSTEM, gpus: [], recommendation: { choice: 'api', tier: 'small' } }
  return api
}

async function firstRun(api = firstRunApi()) {
  const view = renderLocal(<FirstRun />, { api })
  await welcome()
  await findLocalOption()
  return view
}

const conversation = (api: { settings: Schemas['LlmSettingsView'] }) =>
  api.settings.tasks.find((task) => task.task === 'conversation')

describe('ChatChoice: the recommendation', () => {
  it('preselects the local model the computer is fit for, marked recommended', async () => {
    await firstRun()

    await waitFor(() => {
      expect(localOption()).toBeChecked()
    })
    expect(apiOption()).not.toBeChecked()
    // The label and size of the recommended tier (GET /v1/llm/local-models): 2374 MB.
    expect(localOption()).toHaveAccessibleName(
      /^On this computer: Gemma 3 4B \(medium\) · (2\.[34] GB|2374 MB)/,
    )
    expect(localOption()).toHaveAccessibleName(/\(recommended\)/)
    expect(localOption()).not.toHaveAccessibleName(/may be slow/)
    expect(screen.queryByRole('form', { name: 'Add a provider' })).not.toBeInTheDocument()
    expect(startButton()).toBeEnabled()
  })

  it('preselects an API when the computer is not fit, and says the local model may be slow', async () => {
    await firstRun(withoutGpu())

    await waitFor(() => {
      expect(apiOption()).toBeChecked()
    })
    expect(localOption()).not.toBeChecked()
    // "On this computer" still offers the small tier.
    expect(localOption()).toHaveAccessibleName(
      /^On this computer: Gemma 3 1B \(small\) · (0\.8 GB|769 MB)/,
    )
    expect(localOption()).toHaveAccessibleName(/may be slow on this computer/)
    expect(localOption()).not.toHaveAccessibleName(/\(recommended\)/)
    // An API chosen: its provider form, and no Start until a provider is tested.
    expect(await screen.findByRole('form', { name: 'Add a provider' })).toBeInTheDocument()
    expect(startButton()).toBeDisabled()
  })

  it('starts with the tier offered when the learner picks this computer anyway', async () => {
    const { api, user } = await firstRun(withoutGpu())
    await waitFor(() => {
      expect(apiOption()).toBeChecked()
    })

    await user.click(localOption())

    expect(localOption()).toBeChecked()
    expect(screen.queryByRole('form', { name: 'Add a provider' })).not.toBeInTheDocument()
    expect(startButton()).toBeEnabled()
    await user.click(startButton())
    await waitFor(() => {
      expect(api.sent.get('POST /v1/setup')).toEqual([{ chat: 'local', tier: 'small' }])
    })
  })
})

describe('ChatChoice: an API', () => {
  it('opens the provider form inline; Start waits for a passing test and the conversation', async () => {
    const { api, user } = await firstRun()
    expect(chatModel().getAllByRole('radio')).toHaveLength(2)

    await addAnthropic(user)

    // Saved, not tested yet: no Start.
    await waitFor(() => {
      expect(api.settings.providers.map((provider) => provider.name)).toContain('Anthropic')
    })
    expect(startButton()).toBeDisabled()

    await testModel(user)

    await waitFor(() => {
      expect(startButton()).toBeEnabled()
    })
    expect(api.sent.get('POST /v1/llm/test')).toEqual([{ provider_id: 'provider-1', model: MODEL }])
    // The test passed, then the conversation was given the new provider.
    expect(conversation(api)).toMatchObject({ provider_id: 'provider-1', model: MODEL })
    expect(api.requests.indexOf('POST /v1/llm/test')).toBeLessThan(
      api.requests.indexOf('PUT /v1/llm/tasks/conversation'),
    )
    expect(api.calls('POST /v1/setup')).toBe(0)

    await user.click(startButton())

    await waitFor(() => {
      expect(api.sent.get('POST /v1/setup')).toEqual([{ chat: 'api' }])
    })
  })

  it('keeps Start disabled when the test fails, with why, and assigns nothing', async () => {
    const rejected: Schemas['ConnectionTestResult'] = {
      ok: false,
      latency_ms: null,
      reply: null,
      error: REJECTED_KEY,
    }
    const { api, user } = await firstRun(firstRunApi({ test: Response.json(rejected) }))

    await addAnthropic(user)
    await testModel(user)

    await waitFor(() => {
      expect(alertWith(REJECTED_KEY)).toBeInTheDocument()
    })
    expect(api.calls('PUT /v1/llm/tasks/conversation')).toBe(0)
    expect(conversation(api)?.provider_id).toBe('environment')
    expect(startButton()).toBeDisabled()
  })

  it('keeps Start disabled when the conversation cannot be assigned, with why', async () => {
    const gone = 'No provider with id provider-1.'
    const { api, user } = await firstRun(
      firstRunApi({ assignTask: Response.json({ detail: gone }, { status: 404 }) }),
    )

    await addAnthropic(user)
    await testModel(user)

    await waitFor(() => {
      expect(alertWith(gone)).toBeInTheDocument()
    })
    expect(api.calls('POST /v1/llm/test')).toBe(1)
    expect(startButton()).toBeDisabled()
  })
})

describe('ChatChoice: an API, the details', () => {
  it("goes back to this computer when the provider form's Cancel is pressed", async () => {
    const { user } = await firstRun()
    await user.click(apiOption())
    const form = within(await screen.findByRole('form', { name: 'Add a provider' }))

    await user.click(form.getByRole('button', { name: 'Cancel' }))

    expect(localOption()).toBeChecked()
    expect(screen.queryByRole('form', { name: 'Add a provider' })).not.toBeInTheDocument()
    expect(startButton()).toBeEnabled()
  })

  it('offers no form and no Start while the providers load', async () => {
    const { user } = await firstRun(firstRunApi({ presets: pending }))

    await user.click(apiOption())

    expect(apiOption()).toBeChecked()
    expect(screen.queryByRole('form', { name: 'Add a provider' })).not.toBeInTheDocument()
    expect(startButton()).toBeDisabled()
  })

  it('says why when the test cannot run at all, and assigns nothing', async () => {
    const down = 'The api could not reach the provider.'
    const { api, user } = await firstRun(
      firstRunApi({ test: Response.json({ detail: down }, { status: 502 }) }),
    )

    await addAnthropic(user)
    await testModel(user)

    await waitFor(() => {
      expect(alertWith(down)).toBeInTheDocument()
    })
    expect(api.calls('PUT /v1/llm/tasks/conversation')).toBe(0)
    expect(startButton()).toBeDisabled()
  })

  it("picks a model from the provider's list, and loads the list again", async () => {
    const { api, user } = await firstRun()
    await addAnthropic(user)
    const list = within(await screen.findByRole('list', { name: 'Available models' }))

    await user.click(list.getByRole('button', { name: 'claude-haiku-4-5' }))
    expect(screen.getByRole('textbox', { name: /^Model/ })).toHaveValue('claude-haiku-4-5')
    await user.click(screen.getByRole('button', { name: 'Reload' }))
    await waitFor(() => {
      expect(api.calls('GET /v1/llm/providers/provider-1/models')).toBe(2)
    })
    await user.click(screen.getByRole('button', { name: /^Test/ }))

    await waitFor(() => {
      expect(startButton()).toBeEnabled()
    })
    expect(api.sent.get('POST /v1/llm/test')).toEqual([
      { provider_id: 'provider-1', model: 'claude-haiku-4-5' },
    ])
    expect(conversation(api)).toMatchObject({
      provider_id: 'provider-1',
      model: 'claude-haiku-4-5',
    })
  })

  it('lets the model be typed when the provider cannot list its models', async () => {
    const refused = Response.json({ detail: REJECTED_KEY }, { status: 502 })
    const { api, user } = await firstRun(firstRunApi({ providerModels: refused }))

    await addAnthropic(user)

    expect(await screen.findByText(REJECTED_KEY)).toBeInTheDocument()
    await testModel(user)
    await waitFor(() => {
      expect(startButton()).toBeEnabled()
    })
    expect(conversation(api)).toMatchObject({ provider_id: 'provider-1', model: MODEL })
  })

  it('cannot be tested twice at once, and Start waits for the answer', async () => {
    const { api, user } = await firstRun(firstRunApi({ test: pending }))
    await addAnthropic(user)

    await testModel(user)

    const test = screen.getByRole('button', { name: /^Test/ })
    await waitFor(() => {
      expect(test).toBeDisabled()
    })
    await user.click(test)
    expect(api.calls('POST /v1/llm/test')).toBe(1)
    expect(startButton()).toBeDisabled()
  })

  it('a new Test takes Start away until it passes again', async () => {
    let tests = 0
    const rejected: Schemas['ConnectionTestResult'] = {
      ok: false,
      latency_ms: null,
      reply: null,
      error: 'The model claude-nope does not exist.',
    }
    const api = firstRunApi({ test: () => (++tests === 2 ? Response.json(rejected) : undefined) })
    const { user } = await firstRun(api)
    await addAnthropic(user)
    await testModel(user)
    await waitFor(() => {
      expect(startButton()).toBeEnabled()
    })

    await testModel(user, 'claude-nope')

    await waitFor(() => {
      expect(alertWith('The model claude-nope does not exist.')).toBeInTheDocument()
    })
    expect(startButton()).toBeDisabled()
    // The conversation keeps the model that passed.
    expect(api.calls('PUT /v1/llm/tasks/conversation')).toBe(1)
    expect(conversation(api)).toMatchObject({ provider_id: 'provider-1', model: MODEL })
  })
})

describe('ChatChoice: a provider already given the conversation', () => {
  it('after a Cancel, does not ask for the provider again: Start begins the voice again', async () => {
    const { api, user } = await firstRun()
    await addAnthropic(user)
    await testModel(user)
    await waitFor(() => {
      expect(startButton()).toBeEnabled()
    })
    // The conversation has a saved provider now: the api's setup says the chat is ready.
    api.setup = { ...api.setup, chat_ready: true }
    await user.click(startButton())
    const cancel = await screen.findByRole('button', { name: 'Cancel' })

    await user.click(cancel)

    await waitFor(() => {
      expect(api.calls('DELETE /v1/setup')).toBe(1)
    })
    await waitFor(() => {
      expect(startButton()).toBeEnabled()
    })
    // Adding it again would be refused: "A provider named Anthropic already exists."
    expect(screen.queryByRole('form', { name: 'Add a provider' })).not.toBeInTheDocument()
    await user.click(startButton())
    await waitFor(() => {
      expect(api.sent.get('POST /v1/setup')).toEqual([{ chat: 'api' }, { chat: 'api' }])
    })
  })

  it('on a later launch, downloads only the voice and keeps the provider (chat ready)', async () => {
    // The learner chose an API, its test passed, then the app closed during the voice download
    // (Goal 7: the next launch continues). The conversation runs on the saved provider.
    const api = firstRunApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK], {
      conversation: ['anthropic-work', MODEL],
    })
    api.setup = { ...api.setup, chat_ready: true }
    const { user } = renderLocal(<FirstRun />, { api })
    await welcome()

    await waitFor(() => {
      expect(startButton()).toBeEnabled()
    })
    expect(screen.queryByRole('form', { name: 'Add a provider' })).not.toBeInTheDocument()
    await user.click(startButton())

    // "This computer" would download a chat model and take the conversation from the provider.
    await waitFor(() => {
      expect(api.sent.get('POST /v1/setup')).toEqual([{ chat: 'api' }])
    })
    expect(conversation(api)).toMatchObject({ provider_id: 'anthropic-work', model: MODEL })
  })
})
