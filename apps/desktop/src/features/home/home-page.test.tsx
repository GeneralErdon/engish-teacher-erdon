import { screen, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { fakeApi } from '@/test/fake-api'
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
