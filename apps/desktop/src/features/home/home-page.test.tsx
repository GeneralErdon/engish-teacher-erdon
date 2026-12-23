import { screen, waitFor, within } from '@testing-library/react'
import { act } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import type { Schemas } from '@/lib/api/client'
import {
  ANTHROPIC_AT_WORK,
  ENVIRONMENT_PROVIDER,
  LLAMA_AT_HOME,
  fakeApi,
  onDeviceSpeech,
  savedSettings,
} from '@/test/fake-api'
import { PHONE_ON_ANOTHER_SERVER, THIS_PHONE, asPhone, resetTauri, settle } from '@/test/fake-tauri'
import { renderApp } from '@/test/render-app'

describe('HomePage', () => {
  it('seals the finished steps in green and leaves the next one open', async () => {
    const api = fakeApi()
    api.settings = { ...api.settings, source: 'saved' }
    renderApp('/', api)

    expect(await screen.findByText('Saved in the app')).toBeInTheDocument()
    const steps = within(screen.getByRole('list', { name: 'Getting started' }))
    for (const done of steps.getAllByLabelText('Done')) {
      expect(done.closest('[data-slot="stamp"]')).toHaveAttribute('data-ink', 'green')
    }
    expect(steps.getByText('3')).toHaveAttribute('data-pending')
  })

  it('shows the conversation provider name and model', async () => {
    const api = fakeApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK, LLAMA_AT_HOME], {
      conversation: ['anthropic-work', 'claude-sonnet-4-5'],
      corrections: ['llama-home', 'qwen3:8b'],
    })
    renderApp('/', api)

    // The registered provider's own name, not its preset's label, and the conversation's model.
    const status = await screen.findByRole('region', { name: 'Status' })
    await waitFor(() => {
      expect(status).toHaveTextContent('Anthropic at work · claude-sonnet-4-5')
    })
    expect(screen.getByText('Saved in the app')).toBeInTheDocument()
    // Corrections run elsewhere; the card is about the conversation.
    expect(status).not.toHaveTextContent('llama.cpp at home')
    expect(status).not.toHaveTextContent('qwen3:8b')
  })

  const follows: Schemas['TaskView'] = {
    task: 'corrections',
    provider_id: null,
    model: null,
    same_as_conversation: true,
  }
  it.each<[string, Schemas['TaskView'][]]>([
    [
      'names a provider the view does not list',
      [
        {
          task: 'conversation',
          provider_id: 'gone',
          model: 'qwen3:8b',
          same_as_conversation: false,
        },
        follows,
      ],
    ],
    ['task is missing from the view', [follows]],
  ])('falls back cleanly when the conversation %s', async (_case, tasks) => {
    const api = fakeApi()
    api.settings = { source: 'saved', providers: [ENVIRONMENT_PROVIDER], tasks }
    renderApp('/', api)

    const status = await screen.findByRole('region', { name: 'Status' })
    expect(await screen.findByText('Saved in the app')).toBeInTheDocument()
    expect(await screen.findByText('Ready')).toBeInTheDocument()
    // No other provider stands in for the missing one, and nothing crashed.
    expect(status).not.toHaveTextContent('OpenAI-compatible (environment)')
    expect(screen.getByRole('heading', { name: /speak english with confidence/i })).toBeVisible()
    // Everything has loaded: the card does not stay a loading placeholder.
    expect(status.querySelector('[data-slot="skeleton"]')).toBeNull()
  })

  it('keeps the green status badges on a tint light enough for AA text', async () => {
    renderApp('/')

    expect(await screen.findByText('Online')).toHaveClass('bg-success/10')
  })

  it('draws the security rosette behind the welcome, not the voice wave', async () => {
    const { container } = renderApp('/')

    await screen.findByRole('heading', { name: /speak english with confidence/i })
    const welcome = container.querySelector('section[aria-labelledby="welcome"]')
    expect(welcome?.querySelector('svg[viewBox="-100 -100 200 200"]')).not.toBeNull()
  })
})

const PHONE_VOICE_LINE = "The tutor's voice comes to this phone in the next update."
const VOICE_READY = 'Press the mic in Practice and speak: your tutor answers out loud.'

describe('HomePage in the phone app', () => {
  afterEach(resetTauri)

  it("on this phone, asks the phone's own speech, and says the voice is ready", async () => {
    asPhone(THIS_PHONE)
    const api = onDeviceSpeech(fakeApi())
    renderApp('/', api)

    const status = await screen.findByRole('region', { name: 'Status' })
    expect(await within(status).findByText(VOICE_READY)).toBeInTheDocument()
    expect(api.calls('GET /v1/speech/status')).toBeGreaterThan(0)
    await act(settle)
    expect(screen.queryByRole('link', { name: 'Set it up' })).not.toBeInTheDocument()
    expect(screen.queryByText(PHONE_VOICE_LINE)).not.toBeInTheDocument()
    expect(within(status).queryByText('Not set up')).not.toBeInTheDocument()
    expect(within(status).queryByText('Half set up')).not.toBeInTheDocument()
  })

  it('on another server, the Voice card is as in the client app', async () => {
    asPhone(PHONE_ON_ANOTHER_SERVER)
    const api = fakeApi()
    api.speech = {
      ...api.speech,
      synthesis: { ...api.speech.synthesis, model_ready: false },
    }
    renderApp('/', api)

    expect(await screen.findByRole('link', { name: 'Set it up' })).toBeInTheDocument()
    expect(screen.queryByText(PHONE_VOICE_LINE)).not.toBeInTheDocument()
    expect(api.calls('GET /v1/speech/status')).toBeGreaterThan(0)
  })
})

const NOT_CHOSEN = 'No model chosen for the conversation yet.'

/** Step 2 of Getting started, "Pick a language model". */
function pickStep() {
  const steps = within(screen.getByRole('list', { name: 'Getting started' }))
  const step = steps.getByText('Pick a language model').closest('li')
  if (!(step instanceof HTMLElement)) throw new Error('no step 2')
  return within(step)
}

describe("HomePage on this phone: the api's environment provider is not a choice", () => {
  afterEach(resetTauri)

  it('with only the environment provider, no model is chosen yet', async () => {
    asPhone(THIS_PHONE)
    renderApp('/', fakeApi())

    const status = await screen.findByRole('region', { name: 'Status' })
    expect(await within(status).findByText(NOT_CHOSEN)).toBeInTheDocument()
    expect(within(status).getByRole('link', { name: 'Choose one' })).toBeInTheDocument()
    expect(status).not.toHaveTextContent(ENVIRONMENT_PROVIDER.name)
    expect(within(status).queryByText('From .env')).not.toBeInTheDocument()
    expect(pickStep().queryByLabelText('Done')).not.toBeInTheDocument()
    expect(pickStep().getByText('2')).toHaveAttribute('data-pending')
  })

  it('with a provider added but the conversation still on the environment, none is chosen', async () => {
    asPhone(THIS_PHONE)
    const api = fakeApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
    })
    renderApp('/', api)

    const status = await screen.findByRole('region', { name: 'Status' })
    expect(await within(status).findByText(NOT_CHOSEN)).toBeInTheDocument()
    expect(status).not.toHaveTextContent(ENVIRONMENT_PROVIDER.name)
    expect(status).not.toHaveTextContent('Anthropic at work')
    expect(within(status).queryByText('Saved in the app')).not.toBeInTheDocument()
    expect(within(status).queryByText('From .env')).not.toBeInTheDocument()
    expect(pickStep().queryByLabelText('Done')).not.toBeInTheDocument()
  })

  it("with the conversation on the learner's provider, that is the model chosen", async () => {
    asPhone(THIS_PHONE)
    const api = fakeApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK], {
      conversation: ['anthropic-work', 'claude-sonnet-4-5'],
    })
    renderApp('/', api)

    const status = await screen.findByRole('region', { name: 'Status' })
    await waitFor(() => {
      expect(status).toHaveTextContent('Anthropic at work · claude-sonnet-4-5')
    })
    expect(within(status).queryByText(NOT_CHOSEN)).not.toBeInTheDocument()
    expect(pickStep().getByLabelText('Done')).toBeInTheDocument()
  })

  it('on another server, the environment provider runs the conversation, as in the client app', async () => {
    asPhone(PHONE_ON_ANOTHER_SERVER)
    renderApp('/', fakeApi())

    const status = await screen.findByRole('region', { name: 'Status' })
    await waitFor(() => {
      expect(status).toHaveTextContent(`${ENVIRONMENT_PROVIDER.name} · gemma-3-4b-it-q4`)
    })
    expect(within(status).getByText('From .env')).toBeInTheDocument()
    expect(within(status).queryByText(NOT_CHOSEN)).not.toBeInTheDocument()
  })
})
