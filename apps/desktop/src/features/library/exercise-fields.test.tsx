import { act, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import {
  answerField,
  answerFields,
  holdWrites,
  noteTakerJudges,
  openExercises,
  quiet,
  recordOf,
  versionOf,
  windowBack,
} from '@/test/exercises'
import { currentEditor, findEditor, textOf } from '@/test/editor'
import { fakeApi, unusableFolder } from '@/test/fake-api'
import { blurOnDisable } from '@/test/focus-fixup'
import { clickEntry, findTree } from '@/test/library'
import {
  CHANGED,
  FILE_ROUTE,
  WRITE_ROUTE,
  holdAnswers,
  modeControl,
  noteRegion,
  noteView,
  openNote,
  readFile,
  verdicts,
  writes,
} from '@/test/note'
import { renderApp } from '@/test/render-app'

import { libraryHref } from './use-library'

/**
 * The blanks of an exercise file in reading mode, through the whole app: each blank of an item the
 * note-taker recorded, and not judged yet, is a field; what the learner types there is written
 * into the note in place of that blank, over the version read.
 */

const PATH = 'exercises/preterito-indefinido.md'
const TITLE = 'Pretérito indefinido 🎬'

/**
 * The file with `first` and `second` in place of the blanks of Set 1's items 1 and 2 (the same
 * prompt, emoji before the blank: Review Focus 2) and `other` in Set 2's item 1. Accents and emoji
 * in the front matter, the heading and a blank of the learner's own come before them all.
 */
const exercises = ({ first = '____', second = '____', other = '____' } = {}) =>
  [
    '---',
    'type: exercises',
    'key: preterito-indefinido',
    `title: '${TITLE}'`,
    "created: '2026-12-01'",
    '---',
    '',
    `# ${TITLE}`,
    '',
    'Mi hueco 😀: ____ (mío).',
    '',
    '## Set 1 · 2026-12-01',
    '',
    `1. 🙂 Ayer ${first} al cine.`,
    '   > [!success]- Solution',
    '   > fui',
    `2. 🙂 Ayer ${second} al cine.`,
    '   > [!success]- Solution',
    '   > fui',
    '3. Ella ____ (tener) razón, ¿verdad?',
    '   > [!success]- Solution',
    '   > tuvo',
    '4. Ellos ____ (venir) tarde.',
    '   > [!success]- Solution',
    '   > vinieron',
    '',
    '## Set 2 · 2026-12-02',
    '',
    `1. **Nosotros** ${other} (ir) a la playa 🏖️.`,
    '   > [!success]- Solution',
    '   > fuimos',
    '',
  ].join('\n')
const TEXT = exercises()

const RECORDS = [
  recordOf(PATH, 1, 1, '🙂 Ayer ____ al cine.', ['fui']),
  recordOf(PATH, 1, 2, '🙂 Ayer ____ al cine.', ['fui']),
  // Judged, and its blank back since (the learner cleared it in Obsidian): it stays text.
  recordOf(PATH, 1, 3, 'Ella ____ (tener) razón, ¿verdad?', ['tuvo'], 'wrong'),
  // Set 1's item 4 has no record (`state.json` was rebuilt): it stays text.
  recordOf(PATH, 2, 1, '**Nosotros** ____ (ir) a la playa 🏖️.', ['fuimos']),
]

/** The note's exercise items, Set 1's four then Set 2's one (not the breadcrumbs above). */
const items = () =>
  noteView(TITLE)
    .getAllByRole('listitem')
    .filter((item) => !item.closest('nav'))

/** How many "____" the note shows as text. */
const blanksShown = () => (noteRegion(TITLE).textContent.match(/____/g) ?? []).length

describe('Exercises in reading mode: the blanks', () => {
  it('makes each blank of a recorded item not judged yet a field, "Answer to item N", in its item', async () => {
    await openExercises(PATH, TEXT, RECORDS)

    expect(answerFields(TITLE)).toHaveLength(3)
    const [s1i1, s1i2, s1i3, s1i4, s2i1] = items()
    expect(within(s1i1 as HTMLElement).getByRole('textbox')).toBe(answerField(TITLE, 1, 0))
    expect(within(s1i2 as HTMLElement).getByRole('textbox')).toBe(answerField(TITLE, 2))
    expect(within(s2i1 as HTMLElement).getByRole('textbox')).toBe(answerField(TITLE, 1, 1))
    for (const field of answerFields(TITLE)) expect(field).toHaveValue('')

    // The judged item, the one without a record and the learner's own blank stay text.
    expect(within(s1i3 as HTMLElement).queryByRole('textbox')).not.toBeInTheDocument()
    expect(within(s1i4 as HTMLElement).queryByRole('textbox')).not.toBeInTheDocument()
    expect(noteView(TITLE).queryByRole('textbox', { name: 'Answer to item 3' })).toBeNull()
    expect(noteView(TITLE).queryByRole('textbox', { name: 'Answer to item 4' })).toBeNull()
    expect(blanksShown()).toBe(3)
    expect(noteRegion(TITLE)).toHaveTextContent('Mi hueco 😀: ____ (mío).')
  })

  it("keeps each item's solution folded under it, the field outside it", async () => {
    await openExercises(PATH, TEXT, RECORDS)

    for (const field of answerFields(TITLE)) {
      const item = field.closest('li')
      const solution = item?.querySelector('details')
      expect(solution).toBeInstanceOf(HTMLDetailsElement)
      expect((solution as HTMLDetailsElement).open).toBe(false)
      expect(solution?.contains(field)).toBe(false)
    }
  })

  it('shows an item already answered as text, without a field', async () => {
    await openExercises(PATH, exercises({ first: 'fui' }), RECORDS)

    expect(answerFields(TITLE)).toHaveLength(2)
    const [s1i1] = items()
    expect(within(s1i1 as HTMLElement).queryByRole('textbox')).not.toBeInTheDocument()
    expect(s1i1).toHaveTextContent('🙂 Ayer fui al cine.')
  })

  it('writes the answer on Enter in place of its blank, over the version read, then shows it as text', async () => {
    const { user, api, file } = await openExercises(PATH, TEXT, RECORDS)

    await user.type(answerField(TITLE, 2), 'fui{Enter}')

    await waitFor(() => {
      expect(writes(api)).toEqual([
        { path: PATH, text: exercises({ second: 'fui' }), version: file.version },
      ])
    })
    expect(api.library.notes[PATH]).toBe(exercises({ second: 'fui' }))
    await waitFor(() => {
      expect(noteView(TITLE).queryByRole('textbox', { name: 'Answer to item 2' })).toBeNull()
    })
    expect(items()[1]).toHaveTextContent('🙂 Ayer fui al cine.')
    expect(answerFields(TITLE)).toHaveLength(2)
    expect(screen.queryByText(CHANGED)).not.toBeInTheDocument()
  })

  it("writes on leaving the field too, trimmed: Set 2's item 1 in Set 2, not Set 1", async () => {
    const { user, api, file } = await openExercises(PATH, TEXT, RECORDS)

    await user.type(answerField(TITLE, 1, 1), '  fuimos  ')
    await user.tab()

    await waitFor(() => {
      expect(writes(api)).toEqual([
        { path: PATH, text: exercises({ other: 'fuimos' }), version: file.version },
      ])
    })
    await waitFor(() => {
      expect(answerFields(TITLE)).toHaveLength(2)
    })
    expect(items()[4]).toHaveTextContent('Nosotros fuimos (ir) a la playa 🏖️.')
  })

  it('writes nothing for an empty answer, or one of spaces only', async () => {
    const { user, api, queryClient } = await openExercises(PATH, TEXT, RECORDS)

    await user.click(answerField(TITLE, 2))
    await user.keyboard('{Enter}')
    await user.tab()
    await user.type(answerField(TITLE, 2), '   {Enter}')
    await user.tab()
    await quiet(queryClient)

    expect(api.calls(WRITE_ROUTE)).toBe(0)
    expect(api.library.notes[PATH]).toBe(TEXT)
    expect(answerFields(TITLE)).toHaveLength(3)
  })

  it('gives two items with the same prompt each its own answer (Review Focus 2)', async () => {
    const { user, api } = await openExercises(PATH, TEXT, RECORDS)

    await user.type(answerField(TITLE, 2), 'fui{Enter}')
    await waitFor(() => {
      expect(answerFields(TITLE)).toHaveLength(2)
    })
    const written = await readFile(api, PATH)
    await user.type(answerField(TITLE, 1, 0), 'fuimos{Enter}')

    const both = exercises({ first: 'fuimos', second: 'fui' })
    await waitFor(() => {
      expect(writes(api)).toHaveLength(2)
    })
    expect(writes(api)[1]).toEqual({ path: PATH, text: both, version: written.version })
    expect(api.library.notes[PATH]).toBe(both)
    await waitFor(() => {
      expect(answerFields(TITLE)).toHaveLength(1)
    })
    expect(items()[0]).toHaveTextContent('🙂 Ayer fuimos al cine.')
    expect(items()[1]).toHaveTextContent('🙂 Ayer fui al cine.')
  })

  it('reads the note again when it changed meanwhile, keeps the answer typed, and the next try writes it', async () => {
    const { user, api, file } = await openExercises(PATH, TEXT, RECORDS)
    // Written in Obsidian after the page read the note: every blank after it moves.
    const changed = TEXT.replace('Mi hueco 😀: ____ (mío).', 'Mi hueco 😀: ____ (mío). Repasar 📅.')
    api.library.notes[PATH] = changed

    await user.type(answerField(TITLE, 2), 'fui{Enter}')

    expect(await screen.findByText(CHANGED)).toBeInTheDocument()
    expect(writes(api)).toEqual([
      { path: PATH, text: exercises({ second: 'fui' }), version: file.version },
    ])
    expect(api.library.notes[PATH]).toBe(changed)
    await waitFor(() => {
      expect(noteRegion(TITLE)).toHaveTextContent('Repasar 📅.')
    })
    expect(answerField(TITLE, 2)).toHaveValue('fui')

    const fresh = await readFile(api, PATH)
    await user.click(answerField(TITLE, 2))
    await user.keyboard('{Enter}')

    await waitFor(() => {
      expect(writes(api)).toHaveLength(2)
    })
    expect(writes(api)[1]).toEqual({
      path: PATH,
      text: changed.replace('2. 🙂 Ayer ____', '2. 🙂 Ayer fui'),
      version: fresh.version,
    })
    await waitFor(() => {
      expect(screen.queryByText(CHANGED)).not.toBeInTheDocument()
    })
    expect(answerFields(TITLE)).toHaveLength(2)
  })

  it('writes once when the learner presses Enter and leaves the field while it saves', async () => {
    // As Chromium does: a field disabled while it saves loses focus, which is a blur too.
    const stop = blurOnDisable()
    try {
      const { user, api, file, queryClient } = await openExercises(PATH, TEXT, RECORDS)
      const held = holdWrites(api)

      await user.type(answerField(TITLE, 2), 'fui{Enter}')
      await user.tab()
      await act(
        () =>
          new Promise<void>((resolve) => {
            setTimeout(resolve, 20)
          }),
      )
      expect(held.putCalls()).toBe(1)

      held.release()
      await waitFor(() => {
        expect(answerFields(TITLE)).toHaveLength(2)
      })
      await quiet(queryClient)
      expect(writes(api)).toEqual([
        { path: PATH, text: exercises({ second: 'fui' }), version: file.version },
      ])
      expect(screen.queryByText(CHANGED)).not.toBeInTheDocument()
    } finally {
      stop()
    }
  })
})

describe('Exercises in reading mode: saving answers', () => {
  it('saves two answers given quickly (type, leave, type, Enter) one after the other, each in its blank, without a conflict', async () => {
    const { user, api, file } = await openExercises(PATH, TEXT, RECORDS)
    const held = holdWrites(api)

    await user.type(answerField(TITLE, 1, 0), 'fuimos')
    // Tab leaves it for the solution's toggle, the next stop; then the next field.
    await user.tab()
    expect(answerField(TITLE, 1, 0)).not.toHaveFocus()
    await user.type(answerField(TITLE, 2), 'fui{Enter}')
    // The second waits for the first: it must be written over the note the first leaves.
    expect(held.putCalls()).toBe(1)

    held.release()

    const first = exercises({ first: 'fuimos' })
    const both = exercises({ first: 'fuimos', second: 'fui' })
    await waitFor(() => {
      expect(writes(api)).toHaveLength(2)
    })
    expect(writes(api)).toEqual([
      { path: PATH, text: first, version: file.version },
      { path: PATH, text: both, version: await versionOf(PATH, first) },
    ])
    expect(api.library.notes[PATH]).toBe(both)
    await waitFor(() => {
      expect(answerFields(TITLE)).toHaveLength(1)
    })
    expect(items()[0]).toHaveTextContent('🙂 Ayer fuimos al cine.')
    expect(items()[1]).toHaveTextContent('🙂 Ayer fui al cine.')
    expect(screen.queryByText(CHANGED)).not.toBeInTheDocument()
  })

  it('keeps the next field focused, and what is typed there, when the answer before it is saved', async () => {
    const { user, api, queryClient } = await openExercises(PATH, TEXT, RECORDS)
    const held = holdWrites(api)

    await user.type(answerField(TITLE, 1, 0), 'fuimos')
    await user.click(answerField(TITLE, 2))
    await user.keyboard('fu')
    expect(held.putCalls()).toBe(1)
    held.release()
    await waitFor(() => {
      expect(answerFields(TITLE)).toHaveLength(2)
    })
    await quiet(queryClient)

    expect(answerField(TITLE, 2)).toHaveFocus()
    expect(answerField(TITLE, 2)).toHaveValue('fu')
    await user.keyboard('i{Enter}')

    await waitFor(() => {
      expect(api.library.notes[PATH]).toBe(exercises({ first: 'fuimos', second: 'fui' }))
    })
  })

  it("keeps an answer on its item's line: line separators in it become spaces", async () => {
    const { user, api, file } = await openExercises(PATH, TEXT, RECORDS)

    // U+2028, U+2029 and U+0085 stay in a text field, and Python's splitlines() breaks on them.
    await user.type(answerField(TITLE, 2), 'fui al cine\u0085{Enter}')

    await waitFor(() => {
      expect(writes(api)).toEqual([
        { path: PATH, text: exercises({ second: 'fui al cine' }), version: file.version },
      ])
    })
  })

  it('keeps an answer pasted with a line break on its line', async () => {
    const { user, api } = await openExercises(PATH, TEXT, RECORDS)

    await user.click(answerField(TITLE, 2))
    await user.paste('fui\nal\r\n')
    await user.keyboard('{Enter}')

    await waitFor(() => {
      expect(writes(api)).toHaveLength(1)
    })
    // A browser drops the line break or makes it a space: either way the item stays one line.
    expect([exercises({ second: 'fuial' }), exercises({ second: 'fui al' })]).toContain(
      writes(api)[0]?.text,
    )
  })

  it("says why a save was refused, in the api's words, and keeps the answer to try again", async () => {
    let refuse = true
    const api = fakeApi({
      writeFile: () =>
        refuse ? Response.json({ detail: unusableFolder() }, { status: 422 }) : undefined,
    })
    const { user } = await openExercises(PATH, TEXT, RECORDS, api)

    await user.type(answerField(TITLE, 2), 'fui{Enter}')

    expect(await noteView(TITLE).findByRole('alert')).toHaveTextContent(unusableFolder())
    expect(api.library.notes[PATH]).toBe(TEXT)
    const field = answerField(TITLE, 2)
    expect(field).toHaveValue('fui')
    await waitFor(() => {
      expect(field).not.toHaveAttribute('readonly')
    })
    expect(field).not.toHaveAttribute('aria-busy')

    refuse = false
    await user.keyboard('{Enter}')

    await waitFor(() => {
      expect(api.library.notes[PATH]).toBe(exercises({ second: 'fui' }))
    })
    await waitFor(() => {
      expect(noteView(TITLE).queryByRole('alert')).not.toBeInTheDocument()
    })
    expect(writes(api)).toHaveLength(2)
  })

  it('keeps what is typed, and the focus, when the window comes back and the note is read again, changed', async () => {
    const { user, api } = await openExercises(PATH, TEXT, RECORDS)
    await user.type(answerField(TITLE, 2), 'fu')
    // Written in Obsidian meanwhile: a new paragraph before everything moves every blank.
    const changed = TEXT.replace('Mi hueco 😀', 'Nuevo 📅: repasar.\n\nMi hueco 😀')
    api.library.notes[PATH] = changed

    windowBack()

    await waitFor(() => {
      expect(noteRegion(TITLE)).toHaveTextContent('Nuevo 📅: repasar.')
    })
    expect(answerField(TITLE, 2)).toHaveValue('fu')
    expect(answerField(TITLE, 2)).toHaveFocus()
    const fresh = await readFile(api, PATH)
    await user.keyboard('i{Enter}')

    await waitFor(() => {
      expect(writes(api)).toEqual([
        {
          path: PATH,
          text: changed.replace('2. 🙂 Ayer ____', '2. 🙂 Ayer fui'),
          version: fresh.version,
        },
      ])
    })
  })

  it("shows the note-taker's verdict on an answer saved, once the note is read again", async () => {
    const { user, api } = await openExercises(PATH, TEXT, RECORDS)
    await user.type(answerField(TITLE, 2), 'fue{Enter}')
    await waitFor(() => {
      expect(api.library.notes[PATH]).toBe(exercises({ second: 'fue' }))
    })

    noteTakerJudges(api, PATH, {
      'preterito-indefinido/1/2': { correct: false, explanation: 'Ir, yo: fui.' },
    })
    windowBack()

    await waitFor(() => {
      expect(verdicts(items()[1] as HTMLElement)).toHaveLength(1)
    })
    const second = items()[1] as HTMLElement
    expect(verdicts(second)[0]?.dataset['verdict']).toBe('wrong')
    expect(second).toHaveTextContent('🙂 Ayer fue al cine.')
    expect(second).toHaveTextContent('fui: Ir, yo: fui.')
    expect(within(second).queryByRole('textbox')).not.toBeInTheDocument()
  })

  it('keeps a saved answer on screen when a read of the note that started before the save ends after it', async () => {
    const { user, api, queryClient } = await openExercises(PATH, TEXT, RECORDS)
    // The window comes back (or a 5 s read while checking): the note is read, slowly (a cold
    // disk), as it was before the save.
    const reads = holdAnswers(api, FILE_ROUTE)
    windowBack()
    await waitFor(() => {
      expect(reads.held()).toBe(1)
    })

    await user.type(answerField(TITLE, 2), 'fui{Enter}')
    await waitFor(() => {
      expect(answerFields(TITLE)).toHaveLength(2)
    })
    reads.release()
    await quiet(queryClient)

    expect(api.library.notes[PATH]).toBe(exercises({ second: 'fui' }))
    expect(items()[1]).toHaveTextContent('🙂 Ayer fui al cine.')
    expect(answerFields(TITLE)).toHaveLength(2)
  })

  it('frees a field whose save found its blank gone, so the answer can be given when the blank is back', async () => {
    const { user, api } = await openExercises(PATH, TEXT, RECORDS)
    const held = holdWrites(api)
    await user.type(answerField(TITLE, 1, 0), 'fuimos{Enter}')
    await user.type(answerField(TITLE, 2), 'fui{Enter}')
    // Meanwhile, in Obsidian, item 2 is answered: the first save conflicts, and the note read
    // again has no blank for item 2 any more.
    api.library.notes[PATH] = exercises({ second: 'fue' })
    held.release()
    expect(await screen.findByText(CHANGED)).toBeInTheDocument()
    await waitFor(() => {
      expect(noteView(TITLE).queryByRole('textbox', { name: 'Answer to item 2' })).toBeNull()
    })

    // The learner takes it back in Obsidian: the blank is back.
    api.library.notes[PATH] = TEXT
    windowBack()

    const field = await noteView(TITLE).findByRole('textbox', { name: 'Answer to item 2' })
    expect(field).not.toHaveAttribute('readonly')
    expect(field).not.toHaveAttribute('aria-busy')
    await user.clear(field)
    await user.type(field, 'fuiste{Enter}')
    await waitFor(() => {
      expect(api.library.notes[PATH]).toBe(exercises({ second: 'fuiste' }))
    })
  })
})

/**
 * Leaving reading mode while an answer is still in its field (no Enter, no leaving the field):
 * Ctrl/Cmd+E, the Mode control, the tree, Back. What is typed is written on the way out, after
 * the writes already queued for the note, and editing mode opens on the note with it.
 */
describe('Exercises in reading mode: leaving with an answer typed', () => {
  const ANSWERED = exercises({ second: 'fui' })

  /**
   * The exercise file opened in editing mode first, then in reading mode with the Mode control:
   * the editor's code is loaded, so editing mode opens at once from now on, and its loading
   * cannot hide a write still on its way.
   */
  async function openAfterEditing() {
    const api = fakeApi()
    api.exercises.push(...RECORDS)
    const view = await openNote(PATH, { text: TEXT, api, url: `${libraryHref(PATH)}?mode=edit` })
    await findEditor()
    await view.user.click(modeControl().getByRole('radio', { name: 'Reading' }))
    await noteView(TITLE).findByRole('textbox', { name: 'Answer to item 2' })
    return view
  }

  it('writes the answer when Ctrl+E is pressed in its field, and the editor opens on the note with it', async () => {
    const { user, api, file } = await openAfterEditing()
    const held = holdWrites(api)
    await user.type(answerField(TITLE, 2), 'fui')
    expect(answerField(TITLE, 2)).toHaveFocus()

    await user.keyboard('{Control>}e{/Control}')

    await waitFor(() => {
      expect(held.putCalls()).toBe(1)
    })
    held.release()
    await findEditor()
    await waitFor(() => {
      expect(textOf(currentEditor())).toBe(ANSWERED)
    })
    expect(writes(api)).toEqual([{ path: PATH, text: ANSWERED, version: file.version }])
    expect(api.library.notes[PATH]).toBe(ANSWERED)
  })

  it('writes the answer when the Mode control switches to Editing, and the editor opens on the note with it', async () => {
    const { user, api, file } = await openAfterEditing()
    const held = holdWrites(api)
    await user.type(answerField(TITLE, 2), 'fui')

    await user.click(modeControl().getByRole('radio', { name: 'Editing' }))

    await waitFor(() => {
      expect(held.putCalls()).toBe(1)
    })
    held.release()
    await findEditor()
    await waitFor(() => {
      expect(textOf(currentEditor())).toBe(ANSWERED)
    })
    expect(writes(api)).toEqual([{ path: PATH, text: ANSWERED, version: file.version }])
  })

  it('writes an answer typed while the one before it saves after it, on the version it left, and the editor opens on both', async () => {
    const { user, api, file, queryClient } = await openAfterEditing()
    const held = holdWrites(api)
    await user.type(answerField(TITLE, 1, 0), 'fuimos{Enter}')
    await user.type(answerField(TITLE, 2), 'fui')

    await user.keyboard('{Control>}e{/Control}')
    held.release()

    const first = exercises({ first: 'fuimos' })
    const both = exercises({ first: 'fuimos', second: 'fui' })
    await findEditor()
    await waitFor(() => {
      expect(textOf(currentEditor())).toBe(both)
    })
    await quiet(queryClient)
    expect(writes(api)).toEqual([
      { path: PATH, text: first, version: file.version },
      { path: PATH, text: both, version: await versionOf(PATH, first) },
    ])
    expect(api.library.notes[PATH]).toBe(both)
    expect(screen.queryByText(CHANGED)).not.toBeInTheDocument()
  })

  it('writes the answer to its note when another note is opened from the tree', async () => {
    const { user, api, file } = await openExercises(PATH, TEXT, RECORDS)
    await user.type(answerField(TITLE, 2), 'fui')

    await clickEntry(user, 'Weekly plan')
    await screen.findByRole('region', { name: 'Weekly plan' })

    await waitFor(() => {
      expect(writes(api)).toEqual([{ path: PATH, text: ANSWERED, version: file.version }])
    })
    expect(api.library.notes[PATH]).toBe(ANSWERED)
  })

  it('writes the answer to its note when the learner goes Back, the field still focused', async () => {
    const api = fakeApi()
    api.exercises.push(...RECORDS)
    api.library.notes[PATH] = TEXT
    const { user, router } = renderApp('/library', api)
    await findTree()
    await act(() => router.navigate({ to: '/library/$', params: { _splat: PATH } }))
    await screen.findByRole('region', { name: TITLE })
    await user.type(answerField(TITLE, 2), 'fui')
    expect(answerField(TITLE, 2)).toHaveFocus()

    act(() => {
      router.history.back()
    })
    await screen.findByRole('heading', { level: 1, name: 'Progress' })

    await waitFor(() => {
      expect(api.library.notes[PATH]).toBe(ANSWERED)
    })
    expect(writes(api)).toEqual([
      { path: PATH, text: ANSWERED, version: await versionOf(PATH, TEXT) },
    ])
  })

  it('writes only the answers typed: a field emptied, or holding spaces only, writes nothing on the way out', async () => {
    const { user, api, file, queryClient } = await openExercises(PATH, TEXT, RECORDS)
    await user.type(answerField(TITLE, 1, 0), 'x{Backspace}')
    await user.type(answerField(TITLE, 1, 1), '   ')
    await user.type(answerField(TITLE, 2), 'fui')

    await user.keyboard('{Control>}e{/Control}')
    await findEditor()
    await quiet(queryClient)

    expect(writes(api)).toEqual([{ path: PATH, text: ANSWERED, version: file.version }])
    expect(api.library.notes[PATH]).toBe(ANSWERED)
  })

  it('writes nothing on the way out when every field is empty or holds spaces only', async () => {
    const { user, api, queryClient } = await openExercises(PATH, TEXT, RECORDS)
    await user.type(answerField(TITLE, 1, 0), 'x{Backspace}')
    await user.type(answerField(TITLE, 2), '   ')

    await user.keyboard('{Control>}e{/Control}')
    await findEditor()
    await quiet(queryClient)

    expect(api.calls(WRITE_ROUTE)).toBe(0)
    expect(textOf(currentEditor())).toBe(TEXT)
    expect(api.library.notes[PATH]).toBe(TEXT)
  })
})
