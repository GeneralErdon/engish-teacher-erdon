import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import type { Schemas } from '@/lib/api/client'
import {
  ANTHROPIC_AT_WORK,
  ENVIRONMENT_PROVIDER,
  LLAMA_AT_HOME,
  fakeApi,
  savedSettings,
} from '@/test/fake-api'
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
