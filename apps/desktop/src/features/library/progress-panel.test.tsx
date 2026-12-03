import { act, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { LIBRARY_TREE_POLL_MS } from '@/features/library/use-library'
import type { Schemas } from '@/lib/api/client'
import {
  DASHBOARD,
  LIBRARY_MODIFIED,
  ODD_NOTE,
  ODD_NOTE_URL,
  fakeApi,
  pending,
  unreachable,
  unusableFolder,
} from '@/test/fake-api'
import { blurOnDisable } from '@/test/focus-fixup'
import { findTree } from '@/test/library'
import {
  DASHBOARD_ROUTE,
  PANEL_POLL_MS,
  REQUEST_ROUTE,
  figure,
  holding,
  itemsOf,
  openPanel,
  panel,
  part,
  pause,
  phrase,
  settled,
  withDashboard,
  withNotebook,
} from '@/test/panel'
import { renderApp } from '@/test/render-app'

const HINT = 'Practise today to keep it'
const START = 'Start one today'
const EMPTY = 'Your notebook is empty. Practise a conversation and its note will appear here.'

const escapeRegExp = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')

const TREE_ROUTE = 'GET /v1/library/tree'
/** Why the api cannot compute the figures: one note it cannot read (the Task 4 ruling). */
const UNREADABLE = 'sessions/2026-12-01-1810.md could not be read: Permission denied.'
const refused = (reason: string) => () => Response.json({ detail: reason }, { status: 422 })

/** The `index`th of `items`, which must be there. */
function nth(items: HTMLElement[], index: number) {
  const item = items[index]
  if (!item) throw new Error(`no item ${String(index)} among ${String(items.length)}`)
  return item
}

const sidebar = () => {
  const [main] = screen.getAllByRole('navigation', { name: 'Main' })
  if (!main) throw new Error('no navigation')
  return within(main)
}

describe('Progress panel: the header', () => {
  it('shows the label, the title and Generate material', async () => {
    await openPanel()

    const header = within(panel())
    expect(header.getByText('Your notebook')).toBeInTheDocument()
    expect(header.getByRole('heading', { level: 1, name: 'Progress' })).toBeInTheDocument()
    expect(header.getByRole('button', { name: 'Generate material' })).toBeEnabled()
  })
})

describe('Progress panel: the tiles', () => {
  it.each([
    { days: 3, practised: true, unit: 'days', hint: false },
    { days: 1, practised: true, unit: 'day', hint: false },
    { days: 4, practised: false, unit: 'days', hint: true },
    { days: 1, practised: false, unit: 'day', hint: true },
  ])(
    'Streak: $days $unit, practised today: $practised',
    async ({ days, practised, unit, hint }) => {
      await openPanel(withDashboard({ streak_days: days, practised_today: practised }))

      const streak = part('Streak')
      expect(streak).toHaveTextContent(figure(days, unit))
      // "1 day", never "1 days".
      expect(streak).not.toHaveTextContent(figure(1, 'days'))
      // The hint only while today is still to be practised.
      if (hint) expect(streak).toHaveTextContent(HINT)
      else expect(streak).not.toHaveTextContent(HINT)
      expect(streak).not.toHaveTextContent(START)
    },
  )

  it('Streak: zero says Start one today, without the hint', async () => {
    await openPanel(withDashboard({ streak_days: 0, practised_today: false }))

    const streak = part('Streak')
    expect(streak).toHaveTextContent(START)
    expect(streak).not.toHaveTextContent(HINT)
  })

  it.each([
    { sessions: 3, caption: 'conversations' },
    { sessions: 1, caption: 'conversation' },
    { sessions: 0, caption: 'conversations' },
  ])('This week: $sessions $caption', async ({ sessions, caption }) => {
    await openPanel(withDashboard({ week_sessions: sessions }))

    const week = part('This week')
    expect(week).toHaveTextContent(figure(sessions, caption))
    expect(week).not.toHaveTextContent(figure(1, 'conversations'))
  })

  it.each([{ minutes: 48 }, { minutes: 0 }])(
    'Practice time: $minutes min this week',
    async ({ minutes }) => {
      await openPanel(withDashboard({ week_minutes: minutes }))

      const time = part('Practice time')
      expect(time).toHaveTextContent(figure(minutes, 'min'))
      expect(time).toHaveTextContent('this week')
    },
  )

  // round(right / judged × 100) %, then the items still to do.
  it.each([
    { judged: 4, right: 3, toDo: 2, percent: 75 },
    { judged: 3, right: 2, toDo: 0, percent: 67 },
    { judged: 3, right: 1, toDo: 1, percent: 33 },
    { judged: 8, right: 7, toDo: 4, percent: 88 },
    { judged: 2, right: 2, toDo: 5, percent: 100 },
    { judged: 5, right: 0, toDo: 0, percent: 0 },
  ])(
    'Exercises: $right right of $judged judged is $percent%, $toDo to do',
    async ({ judged, right, toDo, percent }) => {
      await openPanel(withDashboard({ exercises: { judged, right, to_do: toDo } }))

      const exercises = part('Exercises')
      expect(exercises).toHaveTextContent(figure(percent, '%'))
      expect(exercises).toHaveTextContent(figure(toDo, 'to do'))
      expect(exercises).not.toHaveTextContent('No exercises yet')
    },
  )

  it('Exercises: none at all shows a dash and No exercises yet', async () => {
    await openPanel(withDashboard({ exercises: { judged: 0, right: 0, to_do: 0 } }))

    const exercises = part('Exercises')
    expect(exercises).toHaveTextContent('—')
    expect(exercises).toHaveTextContent('No exercises yet')
    expect(exercises).not.toHaveTextContent(/%|NaN|to do/)
  })

  it('Exercises: some to do but none judged yet shows the count, and no percentage', async () => {
    await openPanel(withDashboard({ exercises: { judged: 0, right: 0, to_do: 3 } }))

    const exercises = part('Exercises')
    expect(exercises).toHaveTextContent(figure(3, 'to do'))
    expect(exercises).not.toHaveTextContent(/%|NaN/)
    expect(exercises).not.toHaveTextContent('No exercises yet')
  })
})

describe('Progress panel: active goals', () => {
  const GOALS: Schemas['GoalView'][] = [
    { id: 'restaurant', title: 'Order food at a restaurant' },
    { id: null, title: 'Talk about my work' },
    { id: 'phone', title: 'Make a phone call' },
  ]

  it('lists each active goal, then All goals → opens progress.md', async () => {
    const { user, router } = await openPanel(withDashboard({ goals: GOALS }))

    const items = itemsOf('Active goals')
    expect(items).toHaveLength(GOALS.length)
    for (const [index, goal] of GOALS.entries()) {
      expect(nth(items, index)).toHaveTextContent(goal.title)
    }

    const all = within(part('Active goals')).getByRole('link', { name: /^All goals/ })
    expect(all).toHaveAttribute('href', '/library/progress.md')

    await user.click(all)

    await waitFor(() => {
      expect(router.history.location.pathname).toBe('/library/progress.md')
    })
  })

  it('says why progress.md cannot be read, with a link to open it', async () => {
    const reason = 'Line 3: front matter is not valid YAML.'
    await openPanel(withDashboard({ goals: [], goals_error: reason }))

    const goals = part('Active goals')
    expect(goals).toHaveTextContent(`progress.md cannot be read: ${reason}`)
    const hrefs = within(goals)
      .getAllByRole('link')
      .map((link) => link.getAttribute('href'))
    expect(hrefs).toContain('/library/progress.md')
    expect(within(goals).queryAllByRole('listitem')).toEqual([])
    // The rest of the panel is still there.
    expect(part('Streak')).toHaveTextContent(figure(3, 'days'))
  })

  it('says No goals yet. when there are none, and All goals → still opens progress.md', async () => {
    await openPanel(withDashboard({ goals: [] }))

    const goals = part('Active goals')
    expect(goals).toHaveTextContent('No goals yet.')
    expect(within(goals).queryAllByRole('listitem')).toEqual([])
    expect(within(goals).getByRole('link', { name: /^All goals/ })).toHaveAttribute(
      'href',
      '/library/progress.md',
    )
    expect(goals).not.toHaveTextContent('cannot be read')
  })

  // progress.md written by hand: a plain string is a goal without an id, and nothing stops the
  // learner from writing the same one twice.
  it('lists two hand-written goals with the same title, both of them, without a key clash', async () => {
    const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined)
    try {
      const twice: Schemas['GoalView'][] = [
        { id: null, title: 'Talk about my work' },
        { id: null, title: 'Talk about my work' },
        { id: null, title: 'Make a phone call' },
      ]
      await openPanel(withDashboard({ goals: twice }))

      const items = itemsOf('Active goals')
      expect(items.map((item) => item.textContent)).toEqual(twice.map((goal) => goal.title))
      const clashes = errors.mock.calls.filter((call) =>
        call.some((arg) => typeof arg === 'string' && /same key/i.test(arg)),
      )
      expect(clashes, 'React warns of two goals sharing one key').toEqual([])
    } finally {
      errors.mockRestore()
    }
  })
})

describe('Progress panel: frequent mistakes', () => {
  const MISTAKES: Schemas['MistakeView'][] = [
    {
      key: 'past-simple-irregular',
      label: 'Past simple: irregular verbs',
      sessions: 3,
      exercises_path: 'exercises/past-simple-irregular.md',
    },
    { key: 'present-perfect', label: 'Present perfect', sessions: 2, exercises_path: null },
    { key: 'articles', label: 'Articles', sessions: 1, exercises_path: null },
  ]

  /** The mistake labelled `label`, as the panel lists it. */
  function mistake(label: string) {
    const item = itemsOf('Frequent mistakes').find((candidate) =>
      candidate.textContent.includes(label),
    )
    if (!item) throw new Error(`no mistake "${label}"`)
    return item
  }

  it('lists each mistake with how many conversations had it, in the order the api sends', async () => {
    await openPanel(withDashboard({ mistakes: MISTAKES }))

    const items = itemsOf('Frequent mistakes')
    expect(items).toHaveLength(MISTAKES.length)
    expect(nth(items, 0)).toHaveTextContent('Past simple: irregular verbs')
    expect(nth(items, 0)).toHaveTextContent(figure(3, 'conversations'))
    expect(nth(items, 1)).toHaveTextContent('Present perfect')
    expect(nth(items, 1)).toHaveTextContent(figure(2, 'conversations'))
    expect(nth(items, 2)).toHaveTextContent('Articles')
    expect(nth(items, 2)).toHaveTextContent(figure(1, 'conversation'))
    expect(nth(items, 2)).not.toHaveTextContent(figure(1, 'conversations'))
  })

  it('Exercises → opens the exercises that exist for a mistake', async () => {
    const { user, router, api } = await openPanel(withDashboard({ mistakes: MISTAKES }))

    const item = within(mistake('Past simple: irregular verbs'))
    expect(item.queryByRole('button', { name: /^Exercises/ })).not.toBeInTheDocument()
    const exercises = item.getByRole('link', { name: /^Exercises/ })
    expect(exercises).toHaveAttribute('href', '/library/exercises/past-simple-irregular.md')

    await user.click(exercises)

    await waitFor(() => {
      expect(router.history.location.pathname).toBe('/library/exercises/past-simple-irregular.md')
    })
    expect(api.calls(REQUEST_ROUTE)).toBe(0)
  })

  it('Exercises → asks the note-taker for them when there are none, then says Requested', async () => {
    const { user, api } = await openPanel(withDashboard({ mistakes: MISTAKES }))
    for (const label of ['Present perfect', 'Articles']) {
      expect(within(mistake(label)).queryByRole('link', { name: /^Exercises/ })).toBeNull()
    }

    await user.click(within(mistake('Present perfect')).getByRole('button', { name: /^Exercises/ }))

    expect(await within(mistake('Present perfect')).findByText('Requested')).toBeInTheDocument()
    expect(api.sent.get(REQUEST_ROUTE)).toEqual([{ text: 'Exercises on Present perfect' }])
    // Only that mistake was asked for.
    const articles = within(mistake('Articles'))
    expect(articles.getByRole('button', { name: /^Exercises/ })).toBeEnabled()
    expect(articles.queryByText('Requested')).not.toBeInTheDocument()

    // Pressing it again asks for nothing more.
    await user.click(within(mistake('Present perfect')).getByText('Requested'))
    expect(api.sent.get(REQUEST_ROUTE)).toHaveLength(1)

    // The request waits for the note-taker, and the status line says so.
    await waitFor(() => {
      expect(panel()).toHaveTextContent(phrase('The note-taker is working on 1 request'))
    })
  })

  /** The "Exercises →" button of the mistake labelled `label` (no exercises yet). */
  const askFor = (label: string) =>
    within(mistake(label)).getByRole('button', { name: /^Exercises/ })

  it('asks for two mistakes, one request each, and both say Requested', async () => {
    const { user, api } = await openPanel(withDashboard({ mistakes: MISTAKES }))

    await user.click(askFor('Present perfect'))
    await user.click(askFor('Articles'))

    await waitFor(() => {
      expect(api.sent.get(REQUEST_ROUTE)).toEqual([
        { text: 'Exercises on Present perfect' },
        { text: 'Exercises on Articles' },
      ])
    })
    expect(within(mistake('Present perfect')).getByText('Requested')).toBeInTheDocument()
    expect(within(mistake('Articles')).getByText('Requested')).toBeInTheDocument()
    await waitFor(() => {
      expect(panel()).toHaveTextContent(phrase('The note-taker is working on 2 requests'))
    })
  })

  it.each([
    { case: 'the api refuses it', reply: refused(unusableFolder()), says: unusableFolder() },
    {
      case: 'the api cannot be reached',
      reply: unreachable,
      says: 'Could not reach the api. Is it running?',
    },
  ])(
    'a request that fails ($case) says why, and Exercises → can be pressed again',
    async ({ reply, says }) => {
      let failing = true
      const api = withDashboard(
        { mistakes: MISTAKES },
        fakeApi({ requestMaterial: () => (failing ? reply() : undefined) }),
      )
      const { user } = await openPanel(api)

      await user.click(askFor('Present perfect'))

      // Not "Requested" forever: nothing is waiting for the note-taker.
      await waitFor(() => {
        expect(panel()).toHaveTextContent(says)
      })
      expect(within(mistake('Present perfect')).queryByText('Requested')).not.toBeInTheDocument()
      expect(askFor('Present perfect')).toBeEnabled()

      // The api is back: ask again.
      failing = false
      await user.click(askFor('Present perfect'))

      expect(await within(mistake('Present perfect')).findByText('Requested')).toBeInTheDocument()
      expect(api.sent.get(REQUEST_ROUTE)).toHaveLength(2)
      await waitFor(() => {
        expect(panel()).not.toHaveTextContent(says)
      })
    },
  )

  it('opens the exercises once the note-taker has written them', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const api = withDashboard({ mistakes: MISTAKES })
      const { user, queryClient } = await openPanel(api)
      await settled(queryClient)
      const before = api.calls(DASHBOARD_ROUTE)

      await user.click(askFor('Present perfect'))
      await within(mistake('Present perfect')).findByText('Requested')

      // Still writing: the panel asks again, and the mistake still says Requested.
      await act(() => vi.advanceTimersByTimeAsync(PANEL_POLL_MS))
      await settled(queryClient)
      expect(api.calls(DASHBOARD_ROUTE)).toBeGreaterThan(before)
      expect(within(mistake('Present perfect')).getByText('Requested')).toBeInTheDocument()

      // Written.
      api.dashboard = {
        ...api.dashboard,
        mistakes: MISTAKES.map((item) =>
          item.key === 'present-perfect'
            ? { ...item, exercises_path: 'exercises/present-perfect.md' }
            : item,
        ),
      }
      await act(() => vi.advanceTimersByTimeAsync(PANEL_POLL_MS))

      await waitFor(() => {
        expect(
          within(mistake('Present perfect')).getByRole('link', { name: /^Exercises/ }),
        ).toHaveAttribute('href', '/library/exercises/present-perfect.md')
      })
      expect(within(mistake('Present perfect')).queryByText('Requested')).not.toBeInTheDocument()
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('Progress panel: keyboard', () => {
  // As in a browser: a control that becomes disabled while focused loses focus.
  let stopBlurring: () => void = () => undefined
  beforeEach(() => {
    stopBlurring = blurOnDisable()
  })
  afterEach(() => {
    stopBlurring()
  })

  const MISTAKES: Schemas['MistakeView'][] = [
    { key: 'present-perfect', label: 'Present perfect', sessions: 2, exercises_path: null },
    { key: 'articles', label: 'Articles', sessions: 1, exercises_path: null },
  ]

  const presentPerfect = () => {
    const item = itemsOf('Frequent mistakes').find((candidate) =>
      candidate.textContent.includes('Present perfect'),
    )
    if (!item) throw new Error('no mistake "Present perfect"')
    return item
  }

  // The spec: "The button then reads 'Requested'". A keyboard user who pressed it is still there,
  // not thrown back to the top of the page.
  it('Exercises → pressed with Enter keeps focus on the mistake, which now reads Requested', async () => {
    const { user, api } = await openPanel(withDashboard({ mistakes: MISTAKES }))
    const button = within(presentPerfect()).getByRole('button', { name: /^Exercises/ })
    act(() => {
      button.focus()
    })

    await user.keyboard('{Enter}')

    await within(presentPerfect()).findByText('Requested')
    expect(api.sent.get(REQUEST_ROUTE)).toEqual([{ text: 'Exercises on Present perfect' }])
    expect(document.activeElement, 'focus went back to <body>').not.toBe(document.body)
    expect(presentPerfect().contains(document.activeElement)).toBe(true)
    expect(document.activeElement).toHaveTextContent('Requested')

    // Enter again asks for nothing more.
    await user.keyboard('{Enter}')
    await pause()
    expect(api.sent.get(REQUEST_ROUTE)).toHaveLength(1)
  })
})

describe('Progress panel: recent notes', () => {
  /** Wednesday 2 December 2026, 18:00 UTC: "now" for the relative dates. */
  const NOW = new Date('2026-12-02T18:00:00Z')
  const DAY_MS = 24 * 60 * 60 * 1000
  const daysAgo = (days: number) => new Date(NOW.getTime() - days * DAY_MS).toISOString()

  const RECENT: (Schemas['RecentNote'] & { href: string; type: string; when: RegExp })[] = [
    {
      path: 'sessions/2026-12-01-1810.md',
      kind: 'session',
      title: 'Weekend plans',
      modified: daysAgo(1),
      href: '/library/sessions/2026-12-01-1810.md',
      type: 'Session',
      when: /yesterday|(?<!\d)1( day|d) ago/,
    },
    {
      path: 'exercises/past-simple-irregular.md',
      kind: 'exercises',
      title: 'Past simple: irregular verbs',
      modified: daysAgo(2),
      href: '/library/exercises/past-simple-irregular.md',
      type: 'Exercises',
      when: /(?<!\d)2( days|d) ago/,
    },
    {
      path: 'guides/grammar/past-simple.md',
      kind: 'guide',
      title: 'The past simple',
      modified: daysAgo(3),
      href: '/library/guides/grammar/past-simple.md',
      type: 'Guide',
      when: /(?<!\d)3( days|d) ago/,
    },
    {
      path: 'Travel/Airport phrases.md',
      kind: 'note',
      title: 'Airport phrases',
      modified: daysAgo(5),
      href: '/library/Travel/Airport%20phrases.md',
      type: 'Note',
      when: /(?<!\d)5( days|d) ago/,
    },
  ]

  /**
   * The note's type reaches assistive technology too, not only the eye: its icon is labelled
   * (`aria-label`) or comes with the word ("Session", "Exercises", "Guide", "Note").
   */
  function expectType(item: HTMLElement, type: string) {
    const word = new RegExp(`^${type}$`, 'i')
    const found = [...within(item).queryAllByLabelText(word), ...within(item).queryAllByText(word)]
    expect(found, `the type "${type}" of "${item.textContent}"`).not.toHaveLength(0)
  }

  it('lists the recent notes: type, title and how long ago, each linking to its note', async () => {
    vi.useFakeTimers({ toFake: ['Date'], now: NOW, shouldAdvanceTime: true })
    try {
      await openPanel(
        withDashboard({
          recent: RECENT.map(({ path, kind, title, modified }) => ({
            path,
            kind,
            title,
            modified,
          })),
        }),
      )

      const items = itemsOf('Recent')
      expect(items).toHaveLength(RECENT.length)
      for (const [index, note] of RECENT.entries()) {
        const item = nth(items, index)
        const link = within(item).getByRole('link', { name: new RegExp(escapeRegExp(note.title)) })
        expect(link).toHaveAttribute('href', note.href)
        expectType(item, note.type)
        expect(item).toHaveTextContent(note.when)
      }
    } finally {
      vi.useRealTimers()
    }
  })

  it('opens a recent note named with spaces, an accent, #, % and ?', async () => {
    const odd: Schemas['RecentNote'] = {
      path: ODD_NOTE,
      kind: 'guide',
      title: 'Guía número 2',
      modified: LIBRARY_MODIFIED,
    }
    const { user, router } = await openPanel(withDashboard({ recent: [odd] }))

    const link = within(part('Recent')).getByRole('link', { name: /Guía número 2/ })
    expect(link).toHaveAttribute('href', ODD_NOTE_URL)

    await user.click(link)

    await waitFor(() => {
      expect(router.history.location.pathname).toBe(ODD_NOTE_URL)
    })
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  /**
   * The one recent note, `modified` at that instant, seen at `now` (both in local time). The
   * clock stays at `now` until the test ends.
   */
  async function seenAt(now: Date, modified: Date, kind: Schemas['NoteKind'] = 'note') {
    vi.useFakeTimers({ toFake: ['Date'], now, shouldAdvanceTime: true })
    await openPanel(
      withDashboard({
        recent: [
          { path: 'Weekly plan.md', kind, title: 'Weekly plan', modified: modified.toISOString() },
        ],
      }),
    )
    return nth(itemsOf('Recent'), 0)
  }

  /** Wednesday 2 December 2026 at `hour`:`minute`, the computer's own time. */
  const wednesday = (hour: number, minute = 0) => new Date(2026, 11, 2, hour, minute)

  it.each([
    { case: '2 hours ago', modified: wednesday(16), when: /(?<!\d)2 hours ago/ },
    { case: '20 minutes ago', modified: wednesday(17, 40), when: /(?<!\d)20 minutes ago/ },
    { case: '1 minute ago', modified: wednesday(17, 59), when: /(?<!\d)1 minute ago/ },
  ])('earlier today: $case', async ({ modified, when }) => {
    const item = await seenAt(wednesday(18), modified)

    expect(item).toHaveTextContent(when)
    expect(item).not.toHaveTextContent(/yesterday|day/)
  })

  // "yesterday" is a calendar day, not 12 to 36 hours ago.
  it.each([
    {
      case: 'at 05:00 today, seen at 18:00, is not yesterday',
      now: wednesday(18),
      modified: wednesday(5),
      when: /(?<!\d)13 hours ago|today/,
    },
    {
      case: 'on Monday at 22:00, seen on Wednesday at 08:00, is 2 days ago',
      now: wednesday(8),
      modified: new Date(2026, 10, 30, 22, 0),
      when: /(?<!\d)2 days ago/,
    },
  ])('a note modified $case', async ({ now, modified, when }) => {
    const item = await seenAt(now, modified)

    expect(item).toHaveTextContent(when)
    expect(item).not.toHaveTextContent('yesterday')
  })

  it('labels a note of the kind "progress" as a Note', async () => {
    const item = await seenAt(wednesday(18), wednesday(16), 'progress')

    expectType(item, 'Note')
    expect(within(item).getByRole('link', { name: /Weekly plan/ })).toHaveAttribute(
      'href',
      '/library/Weekly%20plan.md',
    )
  })
})

describe('Progress panel: lists with nothing in them', () => {
  it('says No mistakes noted yet. and Nothing yet.', async () => {
    await openPanel(withDashboard({ mistakes: [], recent: [] }))

    expect(part('Frequent mistakes')).toHaveTextContent('No mistakes noted yet.')
    expect(within(part('Frequent mistakes')).queryAllByRole('listitem')).toEqual([])
    expect(within(part('Frequent mistakes')).queryByRole('button')).not.toBeInTheDocument()
    expect(part('Recent')).toHaveTextContent('Nothing yet.')
    expect(within(part('Recent')).queryAllByRole('listitem')).toEqual([])
    // The goals are still listed.
    expect(itemsOf('Active goals')).toHaveLength(DASHBOARD.goals.length)
  })
})

describe('Progress panel: loading and errors', () => {
  it('shows a placeholder while the figures load: no figures, no error, no empty notebook', async () => {
    renderApp('/library', fakeApi({ dashboard: pending }))
    await screen.findByRole('heading', { level: 1, name: 'Progress' })
    await findTree()

    const scope = within(panel())
    expect(scope.queryByLabelText(/loading/i) ?? scope.queryByText(/loading/i)).toBeInTheDocument()
    expect(scope.queryByRole('group', { name: 'Streak' })).not.toBeInTheDocument()
    expect(scope.queryByRole('alert')).not.toBeInTheDocument()
    expect(panel()).not.toHaveTextContent('Your notebook is empty')
  })

  it.each([
    { case: 'the api cannot read the folder', reply: refused(UNREADABLE), says: UNREADABLE },
    {
      case: 'the api cannot be reached',
      reply: unreachable,
      says: 'Could not reach the api. Is it running?',
    },
  ])(
    'says why the figures cannot be read ($case), and Try again reads them again',
    async ({ reply, says }) => {
      let failing = true
      const api = fakeApi({ dashboard: () => (failing ? reply() : undefined) })
      const { user } = renderApp('/library', api)
      await screen.findByRole('heading', { level: 1, name: 'Progress' })

      const alert = await within(panel()).findByRole('alert')
      expect(alert).toHaveTextContent(says)
      expect(within(panel()).queryByRole('group', { name: 'Streak' })).not.toBeInTheDocument()
      const before = api.calls(DASHBOARD_ROUTE)

      failing = false
      await user.click(within(alert).getByRole('button', { name: 'Try again' }))

      await waitFor(() => {
        expect(part('This week')).toHaveTextContent(figure(3, 'conversations'))
      })
      expect(api.calls(DASHBOARD_ROUTE)).toBe(before + 1)
      expect(within(panel()).queryByRole('alert')).not.toBeInTheDocument()
    },
  )

  it('keeps the figures it has when a later read fails', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      let failing = false
      const api = withNotebook(
        { pending_notes: 1 },
        fakeApi({ dashboard: () => (failing ? refused(UNREADABLE)() : undefined) }),
      )
      const { queryClient } = await openPanel(api)
      await settled(queryClient)
      const before = api.calls(DASHBOARD_ROUTE)

      failing = true
      await act(() => vi.advanceTimersByTimeAsync(PANEL_POLL_MS))
      await settled(queryClient)

      expect(api.calls(DASHBOARD_ROUTE)).toBeGreaterThan(before)
      expect(part('This week')).toHaveTextContent(figure(3, 'conversations'))
      expect(part('Streak')).toHaveTextContent(figure(3, 'days'))
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('Progress panel: an empty folder', () => {
  const NOTHING_YET: Partial<Schemas['Dashboard']> = {
    streak_days: 0,
    practised_today: false,
    week_sessions: 0,
    week_minutes: 0,
    exercises: { judged: 0, right: 0, to_do: 0 },
    goals: [],
    mistakes: [],
    recent: [],
  }

  it.each([
    { case: 'nothing at all', folders: [] },
    { case: "only the note-taker's folders", folders: ['sessions', 'exercises', 'guides'] },
  ])('says the notebook is empty, with a link to Practice ($case)', async ({ folders }) => {
    const api = withDashboard(NOTHING_YET)
    api.library = { notes: {}, folders }
    renderApp('/library', api)

    await waitFor(() => {
      expect(panel()).toHaveTextContent(EMPTY)
    })
    const practice = within(panel()).getByRole('link', { name: /practi[cs]e/i })
    expect(practice).toHaveAttribute('href', '/practice')
  })

  it('does not say so once the folder has a note', async () => {
    const api = withDashboard(NOTHING_YET)
    api.library = { notes: { 'Weekly plan.md': '# Weekly plan\n' }, folders: [] }
    const { queryClient } = await openPanel(api)

    await findTree()
    await settled(queryClient)
    expect(panel()).not.toHaveTextContent('Your notebook is empty')
  })

  it('does not say so for the usual folder', async () => {
    await openPanel()
    await findTree()

    expect(panel()).not.toHaveTextContent('Your notebook is empty')
  })

  const emptyFolder = (api = fakeApi()) => {
    const empty = withDashboard(NOTHING_YET, api)
    empty.library = { notes: {}, folders: [] }
    return empty
  }

  it('does not say so while the tree is still loading: no flash before the api answers', async () => {
    const api = emptyFolder()
    const tree = holding(api, TREE_ROUTE)
    renderApp('/library', api)
    await screen.findByRole('heading', { level: 1, name: 'Progress' })
    await waitFor(() => {
      expect(api.calls(DASHBOARD_ROUTE)).toBeGreaterThan(0)
    })
    await pause()

    expect(tree.arrived).not.toHaveLength(0)
    expect(panel()).not.toHaveTextContent('Your notebook is empty')

    tree.release()

    await waitFor(() => {
      expect(panel()).toHaveTextContent(EMPTY)
    })
  })

  it('does not say so when the tree cannot be listed', async () => {
    const api = emptyFolder(fakeApi({ libraryTree: refused(unusableFolder()) }))
    const { queryClient } = renderApp('/library', api)
    await screen.findByRole('heading', { level: 1, name: 'Progress' })
    await waitFor(() => {
      expect(api.calls(TREE_ROUTE)).toBeGreaterThan(0)
    })
    await settled(queryClient)

    expect(panel()).not.toHaveTextContent('Your notebook is empty')
    expect(part('This week')).toHaveTextContent(figure(0, 'conversations'))
  })

  it('stops saying so once the first note appears in the folder', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const api = emptyFolder()
      renderApp('/library', api)
      await waitFor(() => {
        expect(panel()).toHaveTextContent(EMPTY)
      })

      // The note-taker writes the first conversation's note.
      api.library = {
        notes: { 'sessions/2026-12-02-1532.md': '# A job interview\n' },
        folders: ['sessions'],
      }
      await act(() => vi.advanceTimersByTimeAsync(LIBRARY_TREE_POLL_MS))

      await waitFor(() => {
        expect(panel()).not.toHaveTextContent('Your notebook is empty')
      })
      expect(part('Streak')).toBeInTheDocument()
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('Progress panel: keeping the figures up to date', () => {
  const thisWeek = (sessions: number) => figure(sessions, 'conversations')

  it('reads the figures again whenever the library opens', async () => {
    const api = fakeApi()
    const { user, queryClient } = await openPanel(api)
    await settled(queryClient)
    const before = api.calls(DASHBOARD_ROUTE)

    // A conversation while the library was not on screen.
    api.dashboard = { ...api.dashboard, week_sessions: 4 }
    await user.click(sidebar().getByRole('link', { name: 'Settings' }))
    await screen.findByRole('heading', { level: 1, name: 'Settings' })
    await user.click(sidebar().getByRole('link', { name: 'Library' }))

    await waitFor(() => {
      expect(part('This week')).toHaveTextContent(thisWeek(4))
    })
    expect(api.calls(DASHBOARD_ROUTE)).toBeGreaterThan(before)
  })

  it('reads them every 5 s while the note-taker has work, and stops once it is done', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const api = withNotebook({ pending_notes: 1 })
      const { queryClient } = await openPanel(api)
      await settled(queryClient)
      const first = api.calls(DASHBOARD_ROUTE)

      // The note-taker writes the conversation's note.
      api.dashboard = { ...api.dashboard, week_sessions: 4 }
      await act(() => vi.advanceTimersByTimeAsync(PANEL_POLL_MS))

      await waitFor(() => {
        expect(part('This week')).toHaveTextContent(thisWeek(4))
      })
      expect(api.calls(DASHBOARD_ROUTE)).toBeGreaterThan(first)

      // Nothing waits any more.
      api.notebook = { ...api.notebook, pending_notes: 0 }
      await act(() => vi.advanceTimersByTimeAsync(PANEL_POLL_MS))
      await waitFor(() => {
        expect(panel()).not.toHaveTextContent(/note-taker is working/)
      })
      // One last read may still be on its way; after it, the panel stops asking.
      await act(() => vi.advanceTimersByTimeAsync(PANEL_POLL_MS))
      await settled(queryClient)
      const done = api.calls(DASHBOARD_ROUTE)

      await act(() => vi.advanceTimersByTimeAsync(PANEL_POLL_MS * 4))
      await settled(queryClient)

      expect(api.calls(DASHBOARD_ROUTE)).toBe(done)
    } finally {
      vi.useRealTimers()
    }
  })

  it('does not read them again while the note-taker is idle', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const api = fakeApi()
      const { queryClient } = await openPanel(api)
      await settled(queryClient)
      const before = api.calls(DASHBOARD_ROUTE)

      await act(() => vi.advanceTimersByTimeAsync(PANEL_POLL_MS * 4))
      await settled(queryClient)

      expect(api.calls(DASHBOARD_ROUTE)).toBe(before)
    } finally {
      vi.useRealTimers()
    }
  })
})
