import { act, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { Schemas } from '@/lib/api/client'
import { fakeApi } from '@/test/fake-api'
import {
  NOTEBOOK_ROUTE,
  PANEL_POLL_MS,
  figure,
  openPanel,
  panel,
  part,
  phrase,
  settled,
  withNotebook,
} from '@/test/panel'

const WORKING = 'The note-taker is working on'

const PAST_SIMPLE: Schemas['FailedRequestView'] = {
  id: 'r1',
  text: 'Exercises on the past simple',
  error: 'The Material provider did not answer: Could not connect to http://localhost:11434.',
}
const PHRASAL_VERBS: Schemas['FailedRequestView'] = {
  id: 'r2',
  text: 'A guide to phrasal verbs',
  error: 'The Material model did not answer in JSON.',
}

/** The panel's link to Settings, where failed requests are listed. */
const settingsLink = () => within(panel()).queryByRole('link', { name: /Settings/ })

describe('Note-taker status', () => {
  it('says nothing while the note-taker is idle', async () => {
    const { queryClient } = await openPanel()
    await settled(queryClient)

    expect(panel()).not.toHaveTextContent(/note-taker/i)
    expect(panel()).not.toHaveTextContent(/failed/i)
    expect(settingsLink()).not.toBeInTheDocument()
  })

  // Each part only when its count is not zero, singular for one.
  it.each([
    { notes: 2, requests: 1, says: `${WORKING} 2 notes and 1 request` },
    { notes: 1, requests: 2, says: `${WORKING} 1 note and 2 requests` },
    { notes: 1, requests: 1, says: `${WORKING} 1 note and 1 request` },
    { notes: 3, requests: 4, says: `${WORKING} 3 notes and 4 requests` },
    { notes: 1, requests: 0, says: `${WORKING} 1 note` },
    { notes: 4, requests: 0, says: `${WORKING} 4 notes` },
    { notes: 0, requests: 1, says: `${WORKING} 1 request` },
    { notes: 0, requests: 3, says: `${WORKING} 3 requests` },
  ])('working: "$says"', async ({ notes, requests, says }) => {
    await openPanel(withNotebook({ pending_notes: notes, pending_requests: requests }))

    await waitFor(() => {
      expect(panel()).toHaveTextContent(phrase(says))
    })
    // No "0 notes", no "1 notes", no "and" with nothing after it.
    expect(panel()).not.toHaveTextContent(/(?<!\d)0 (notes?|requests?)/)
    expect(panel()).not.toHaveTextContent(/(?<!\d)1 (notes|requests)/)
    expect(panel()).not.toHaveTextContent(/failed/i)
  })

  it.each([
    { failed: [PAST_SIMPLE], says: '1 request failed: see Settings' },
    { failed: [PAST_SIMPLE, PHRASAL_VERBS], says: '2 requests failed: see Settings' },
  ])('failed: $says, with a link to Settings', async ({ failed, says }) => {
    const { user, router } = await openPanel(withNotebook({ failed_requests: failed }))

    await waitFor(() => {
      expect(panel()).toHaveTextContent(phrase(says))
    })
    expect(panel()).not.toHaveTextContent(/(?<!\d)1 requests/)
    expect(panel()).not.toHaveTextContent(WORKING)
    const settings = settingsLink()
    expect(settings).toHaveAttribute('href', '/settings')

    await user.click(settings as HTMLElement)

    expect(await screen.findByRole('heading', { level: 1, name: 'Settings' })).toBeInTheDocument()
    expect(router.history.location.pathname).toBe('/settings')
  })

  it('says both when something is waiting and something failed', async () => {
    await openPanel(
      withNotebook({ pending_notes: 1, pending_requests: 1, failed_requests: [PAST_SIMPLE] }),
    )

    await waitFor(() => {
      expect(panel()).toHaveTextContent(phrase(`${WORKING} 1 note and 1 request`))
    })
    expect(panel()).toHaveTextContent(phrase('1 request failed: see Settings'))
    expect(settingsLink()).toHaveAttribute('href', '/settings')
  })

  it('follows the note-taker as it works, and goes once it is done', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const api = withNotebook({ pending_notes: 2, pending_requests: 1 })
      const { queryClient } = await openPanel(api)
      await waitFor(() => {
        expect(panel()).toHaveTextContent(phrase(`${WORKING} 2 notes and 1 request`))
      })
      await settled(queryClient)
      const before = api.calls(NOTEBOOK_ROUTE)

      // One note done.
      api.notebook = { ...api.notebook, pending_notes: 1 }
      await act(() => vi.advanceTimersByTimeAsync(PANEL_POLL_MS))
      await waitFor(() => {
        expect(panel()).toHaveTextContent(phrase(`${WORKING} 1 note and 1 request`))
      })
      expect(api.calls(NOTEBOOK_ROUTE)).toBeGreaterThan(before)

      // Everything done: the line goes.
      api.notebook = { ...api.notebook, pending_notes: 0, pending_requests: 0 }
      await act(() => vi.advanceTimersByTimeAsync(PANEL_POLL_MS))
      await waitFor(() => {
        expect(panel()).not.toHaveTextContent(/note-taker/i)
      })
    } finally {
      vi.useRealTimers()
    }
  })

  it('says the request failed once the note-taker gives up on it', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const api = withNotebook({ pending_requests: 1 })
      await openPanel(api)
      await waitFor(() => {
        expect(panel()).toHaveTextContent(phrase(`${WORKING} 1 request`))
      })
      expect(settingsLink()).not.toBeInTheDocument()

      api.notebook = { ...api.notebook, pending_requests: 0, failed_requests: [PAST_SIMPLE] }
      await act(() => vi.advanceTimersByTimeAsync(PANEL_POLL_MS))

      await waitFor(() => {
        expect(panel()).toHaveTextContent(phrase('1 request failed: see Settings'))
      })
      expect(panel()).not.toHaveTextContent(WORKING)
      expect(settingsLink()).toHaveAttribute('href', '/settings')
    } finally {
      vi.useRealTimers()
    }
  })

  it('reaches Settings by keyboard: Tab from Generate material, then Enter', async () => {
    const { user, router } = await openPanel(withNotebook({ failed_requests: [PAST_SIMPLE] }))
    const settings = await waitFor(() => {
      const link = settingsLink()
      if (!link) throw new Error('no link to Settings yet')
      return link
    })
    act(() => {
      within(panel()).getByRole('button', { name: 'Generate material' }).focus()
    })

    // A few Tabs at most: the line sits under the panel's header.
    for (let tabs = 0; tabs < 5 && document.activeElement !== settings; tabs += 1) {
      await user.tab()
    }
    expect(settings).toHaveFocus()

    await user.keyboard('{Enter}')

    expect(await screen.findByRole('heading', { level: 1, name: 'Settings' })).toBeInTheDocument()
    expect(router.history.location.pathname).toBe('/settings')
  })

  it('says nothing when the status cannot be read, and the panel still shows its figures', async () => {
    const api = fakeApi({
      notebook: () => Response.json({ detail: 'Internal Server Error' }, { status: 500 }),
    })
    const { queryClient } = await openPanel(api)
    await settled(queryClient)

    expect(api.calls(NOTEBOOK_ROUTE)).toBeGreaterThan(0)
    expect(panel()).not.toHaveTextContent(/note-taker|failed|Internal Server Error/i)
    expect(part('Streak')).toHaveTextContent(figure(3, 'days'))
  })
})
