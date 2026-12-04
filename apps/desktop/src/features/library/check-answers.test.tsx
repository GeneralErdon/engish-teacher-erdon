import { act, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { fakeApi, unusableFolder } from '@/test/fake-api'
import {
  CHECK_ROUTE,
  answerField,
  checkButton,
  checks,
  noteTakerJudges,
  openExercises,
  queryCheckButton,
  quiet,
  recordOf,
} from '@/test/exercises'
import { blurOnDisable } from '@/test/focus-fixup'
import {
  FILE_ROUTE,
  NOTE_POLL_MS,
  holdAnswers,
  modeControl,
  noteRegion,
  noteView,
  openNote,
  verdicts,
} from '@/test/note'

/**
 * "Check answers (N)" on an exercise file, through the whole app: N the answers filled and not
 * judged yet. Pressing it sends the file to `POST /v1/library/check`, which grades the exact
 * answers at once and leaves the rest to the note-taker; the page shows the file it answers.
 */

const PATH = 'exercises/preterito-indefinido.md'
const TITLE = 'Pretérito indefinido'

const TEXT = [
  '---',
  'type: exercises',
  'key: preterito-indefinido',
  `title: '${TITLE}'`,
  "created: '2026-12-02'",
  '---',
  '',
  `# ${TITLE}`,
  '',
  '## Set 1 · 2026-12-02',
  '',
  '1. Ayer FUI al cine.', // exact: graded at once
  '   > [!success]- Solution',
  '   > fui',
  '2. Ella tenía razón.', // for the Notes model
  '   > [!success]- Solution',
  '   > tuvo',
  '3. Nosotros ____ a la playa.', // not filled
  '   > [!success]- Solution',
  '   > fuimos',
  '4. Él vino tarde.', // judged already
  '   ✓',
  '   > [!success]- Solution',
  '   > vino',
  '',
].join('\n')

const RECORDS = [
  recordOf(PATH, 1, 1, 'Ayer ____ al cine.', ['fui']),
  recordOf(PATH, 1, 2, 'Ella ____ razón.', ['tuvo']),
  recordOf(PATH, 1, 3, 'Nosotros ____ a la playa.', ['fuimos']),
  recordOf(PATH, 1, 4, 'Él ____ tarde.', ['vino'], 'right'),
]

const CHECKING = 'Checking…'

/** The verdicts the note shows, `right` or `wrong`, top to bottom. */
const shownVerdicts = () => verdicts(noteRegion(TITLE)).map((verdict) => verdict.dataset['verdict'])

describe('Check answers', () => {
  it('shows "Check answers (N)" on an exercise file, N the answers filled and not judged yet', async () => {
    await openExercises(PATH, TEXT, RECORDS)

    const button = noteView(TITLE).getByRole('button', { name: 'Check answers (2)' })
    expect(button).toBeEnabled()
    expect(checkButton(TITLE)).toBe(button)
    expect(noteRegion(TITLE)).not.toHaveTextContent(CHECKING)
  })

  it('is disabled at 0, when nothing is filled', async () => {
    const title = 'Past simple: irregular verbs'
    await openNote('exercises/past-simple-irregular.md')

    expect(noteView(title).getByRole('button', { name: 'Check answers (0)' })).toBeDisabled()
  })

  it('is shown on exercise files only: not on a note, a guide, a session or the progress note', async () => {
    const { router } = await openExercises(PATH, TEXT, RECORDS)
    expect(queryCheckButton(TITLE)).toBeInTheDocument()

    for (const [path, title] of [
      ['Weekly plan.md', 'Weekly plan'],
      ['guides/grammar/past-simple.md', 'The past simple'],
      ['sessions/2026-12-02-1532.md', 'A job interview'],
      ['progress.md', 'Progress'],
    ] as const) {
      await act(() => router.navigate({ to: '/library/$', params: { _splat: path } }))
      await screen.findByRole('region', { name: title })

      expect(queryCheckButton(title), path).toBeNull()
    }
  })

  it('says "Checking…" while a check is queued or running', async () => {
    const api = fakeApi()
    api.checking.add(PATH)
    await openExercises(PATH, TEXT, RECORDS, api)

    expect(noteRegion(TITLE)).toHaveTextContent(CHECKING)
  })

  it('says why the last check failed', async () => {
    const api = fakeApi()
    api.checkErrors.set(PATH, 'The Notes model did not answer.')
    await openExercises(PATH, TEXT, RECORDS, api)

    expect(noteRegion(TITLE)).toHaveTextContent('Could not check: The Notes model did not answer.')
    expect(noteRegion(TITLE)).not.toHaveTextContent(CHECKING)
  })

  it('says "Checking…" while a new check waits, though the last one failed', async () => {
    const api = fakeApi()
    api.checking.add(PATH)
    api.checkErrors.set(PATH, 'The Notes model did not answer.')
    await openExercises(PATH, TEXT, RECORDS, api)

    expect(noteRegion(TITLE)).toHaveTextContent(CHECKING)
  })

  it('sends the file when pressed, and shows the file the check answered: exact answers right at once', async () => {
    const { user, api } = await openExercises(PATH, TEXT, RECORDS)
    expect(shownVerdicts()).toEqual(['right'])
    const reads = api.calls(FILE_ROUTE)

    await user.click(checkButton(TITLE))

    await waitFor(() => {
      expect(shownVerdicts()).toEqual(['right', 'right'])
    })
    expect(checks(api)).toEqual([{ path: PATH }])
    expect(noteRegion(TITLE)).toHaveTextContent(CHECKING)
    // The answer of the check itself, not the note read again.
    expect(api.calls(FILE_ROUTE)).toBe(reads)
  })

  it('shows the rest when the note-taker has judged them, read every 5 s until then', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const { user, api } = await openExercises(PATH, TEXT, RECORDS)

      await user.click(checkButton(TITLE))
      await waitFor(() => {
        expect(noteRegion(TITLE)).toHaveTextContent(CHECKING)
      })

      noteTakerJudges(api, PATH, {
        'preterito-indefinido/1/2': { correct: false, explanation: 'Tener is tuvo here.' },
      })
      await act(() => vi.advanceTimersByTimeAsync(NOTE_POLL_MS))

      await waitFor(() => {
        expect(noteRegion(TITLE)).not.toHaveTextContent(CHECKING)
      })
      expect(shownVerdicts()).toEqual(['right', 'wrong', 'right'])
      const wrong = verdicts(noteRegion(TITLE))[1]
      expect(wrong).toHaveTextContent('tuvo: Tener is tuvo here.')
      expect(noteView(TITLE).getByRole('button', { name: 'Check answers (0)' })).toBeDisabled()
    } finally {
      vi.useRealTimers()
    }
  })

  it("says why the api refused the check, in the api's words", async () => {
    const api = fakeApi({
      check: () => Response.json({ detail: unusableFolder() }, { status: 422 }),
    })
    const { user } = await openExercises(PATH, TEXT, RECORDS, api)

    await user.click(checkButton(TITLE))

    await waitFor(() => {
      expect(noteRegion(TITLE)).toHaveTextContent(unusableFolder())
    })
    expect(checks(api)).toEqual([{ path: PATH }])
  })

  it("counts a blank once it is filled in, from the write's answer", async () => {
    const { user } = await openExercises(PATH, TEXT, RECORDS)
    expect(checkButton(TITLE)).toHaveAccessibleName('Check answers (2)')

    await user.type(answerField(TITLE, 3), 'fuimos{Enter}')

    expect(await noteView(TITLE).findByRole('button', { name: 'Check answers (3)' })).toBeEnabled()
  })
})

describe('Check answers: pressing it', () => {
  it('posts once on a double click, the second click landing while the first one posts', async () => {
    const { user, api, queryClient } = await openExercises(PATH, TEXT, RECORDS)
    const posts = holdAnswers(api, CHECK_ROUTE)

    await user.dblClick(checkButton(TITLE))
    expect(posts.held()).toBe(1)

    posts.release()
    await quiet(queryClient)
    expect(checks(api)).toEqual([{ path: PATH }])
  })

  it('posts once while the check is on its way, however often it is pressed', async () => {
    const { user, api } = await openExercises(PATH, TEXT, RECORDS)
    const posts = holdAnswers(api, CHECK_ROUTE)

    await user.click(checkButton(TITLE))
    await waitFor(() => {
      expect(checkButton(TITLE)).toHaveAttribute('aria-disabled', 'true')
    })
    // Still focusable while it posts (not `disabled`): a keyboard user keeps their place.
    expect(checkButton(TITLE)).toBeEnabled()
    await user.click(checkButton(TITLE))
    await user.keyboard('{Enter}')
    expect(posts.held()).toBe(1)

    posts.release()
    await waitFor(() => {
      expect(checkButton(TITLE)).not.toHaveAttribute('aria-disabled')
    })
    expect(checks(api)).toEqual([{ path: PATH }])
  })

  it('keeps focus in the note when pressed with the keyboard and every answer is judged at once', async () => {
    // As Chromium does: the button, disabled at 0, would drop focus to <body>.
    const stop = blurOnDisable()
    try {
      // Both answers exact: judged at once, nothing is left to check.
      const text = TEXT.replace('2. Ella tenía razón.', '2. Ella tuvo razón.')
      const { user } = await openExercises(PATH, text, RECORDS)
      act(() => {
        checkButton(TITLE).focus()
      })

      await user.keyboard('{Enter}')

      await noteView(TITLE).findByRole('button', { name: 'Check answers (0)' })
      expect(document.activeElement, 'focus went back to <body>').not.toBe(document.body)
      expect(noteRegion(TITLE).contains(document.activeElement)).toBe(true)
    } finally {
      stop()
    }
  })

  it('announces "Checking…" and why a check failed in a status line, there before either', async () => {
    const api = fakeApi()
    const { user } = await openExercises(PATH, TEXT, RECORDS, api)
    const status = noteView(TITLE).getByRole('status')
    expect(status).toHaveTextContent('')

    await user.click(checkButton(TITLE))

    await waitFor(() => {
      expect(status).toHaveTextContent(CHECKING)
    })
    expect(noteView(TITLE).getByRole('status')).toBe(status)
  })

  it('takes the reason away once a new press is accepted', async () => {
    let refuse = true
    const api = fakeApi({
      check: () =>
        refuse ? Response.json({ detail: unusableFolder() }, { status: 422 }) : undefined,
    })
    const { user } = await openExercises(PATH, TEXT, RECORDS, api)
    await user.click(checkButton(TITLE))
    expect(await noteView(TITLE).findByRole('alert')).toHaveTextContent(unusableFolder())

    refuse = false
    await user.click(checkButton(TITLE))

    await waitFor(() => {
      expect(noteView(TITLE).queryByRole('alert')).not.toBeInTheDocument()
    })
    expect(noteRegion(TITLE)).toHaveTextContent(CHECKING)
    expect(checks(api)).toHaveLength(2)
  })

  it('shows "Checking…" from the 202 itself, and drops it when a read says the check is over', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const { user, api, queryClient } = await openExercises(PATH, TEXT, RECORDS)
      await user.click(checkButton(TITLE))
      await waitFor(() => {
        expect(noteRegion(TITLE)).toHaveTextContent(CHECKING)
      })
      const reads = api.calls(FILE_ROUTE)

      // Still running at the next read: still "Checking…".
      await act(() => vi.advanceTimersByTimeAsync(NOTE_POLL_MS))
      await quiet(queryClient)
      expect(api.calls(FILE_ROUTE)).toBe(reads + 1)
      expect(noteRegion(TITLE)).toHaveTextContent(CHECKING)

      // The model failed: the check is over, with its reason.
      api.checking.delete(PATH)
      api.checkErrors.set(PATH, 'The Notes model did not answer.')
      await act(() => vi.advanceTimersByTimeAsync(NOTE_POLL_MS))

      await waitFor(() => {
        expect(noteRegion(TITLE)).toHaveTextContent(
          'Could not check: The Notes model did not answer.',
        )
      })
      expect(noteRegion(TITLE)).not.toHaveTextContent(CHECKING)
      // Over: the page stops reading the note every 5 s.
      const after = api.calls(FILE_ROUTE)
      await act(() => vi.advanceTimersByTimeAsync(NOTE_POLL_MS * 3))
      expect(api.calls(FILE_ROUTE)).toBe(after)
    } finally {
      vi.useRealTimers()
    }
  })

  it('shows what the check answered, not the save of an answer left in its field when it was pressed', async () => {
    const { user, api } = await openExercises(PATH, TEXT, RECORDS)
    await user.type(answerField(TITLE, 3), 'Fuimos')

    // Pressing the button leaves the field, which saves it first.
    await user.click(checkButton(TITLE))

    expect(
      api.requests.filter((route) => route.startsWith('PUT ') || route.startsWith('POST ')),
    ).toEqual(['PUT /v1/library/file', CHECK_ROUTE])
    // The api judged both exact answers, item 3's included, and checks item 2 in the background:
    // the page shows that, not the note as the save of item 3 left it.
    await waitFor(() => {
      expect(api.library.notes[PATH]).toContain('3. Nosotros Fuimos a la playa.\n   ✓\n')
    })
    await waitFor(() => {
      expect(shownVerdicts()).toEqual(['right', 'right', 'right'])
    })
    expect(noteRegion(TITLE)).toHaveTextContent(CHECKING)
    expect(checkButton(TITLE)).toHaveAccessibleName('Check answers (1)')
  })

  it('is not shown in editing mode', async () => {
    const { user } = await openExercises(PATH, TEXT, RECORDS)
    expect(queryCheckButton(TITLE)).toBeInTheDocument()

    await user.click(modeControl().getByRole('radio', { name: 'Editing' }))

    await waitFor(() => {
      expect(queryCheckButton(TITLE)).not.toBeInTheDocument()
    })
  })
})
