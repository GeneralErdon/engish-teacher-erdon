import { waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import {
  answerField,
  answerFields,
  exerciseNote,
  itemOf,
  openExercises,
  recordOf,
  withFields,
} from '@/test/exercises'
import { noteRegion, noteView, writes } from '@/test/note'

/**
 * The blanks of recorded items among the rest of Markdown: an item's line may hold escapes,
 * entities, emphasis, raw HTML or a `[[link]]` before its blank, and other structures may hold
 * blanks of their own. The field stands exactly where the `____` was, and the answer is written
 * in place of that `____` in the source, every other character kept.
 */

const PATH = 'exercises/repaso.md'
const TITLE = 'Repaso'

/** The records of Set 1's items `numbers` (the prompt does not matter to the fields). */
const recorded = (...numbers: number[]) =>
  numbers.map((number) => recordOf(PATH, 1, number, 'x ____ y', ['fui']))

/** The note's text with `answer` in place of the `____` of the line that starts with `line`. */
const answered = (text: string, line: string, answer: string) => {
  const start = text.indexOf(`\n${line}`) + 1
  const at = text.indexOf('____', start)
  return `${text.slice(0, at)}${answer}${text.slice(at + 4)}`
}

/** The `<li>` of the note whose text (fields as `[N]`) starts with `start`. */
const itemStarting = (start: string) => {
  const found = noteView(TITLE)
    .getAllByRole('listitem')
    .find((item) => withFields(item).trim().startsWith(start))
  if (!found) throw new Error(`No list item starts with "${start}"`)
  return found
}

/** How many "____" the note shows as text. */
const blanksShown = () => (noteRegion(TITLE).textContent.match(/____/g) ?? []).length

describe('Exercises in reading mode: blanks among other Markdown', () => {
  it('puts the field in place among escapes and entities, and writes the source as it was around it', async () => {
    const text = exerciseNote(TITLE, [
      '## Set 1',
      '',
      '1. Tom \\* Jerry &amp; ____ amigos &lt;3 \\_ok\\_.',
    ])
    const { user, api, file } = await openExercises(PATH, text, recorded(1))

    expect(withFields(itemOf(answerField(TITLE, 1)))).toBe('Tom * Jerry & [1] amigos <3 _ok_.')

    await user.type(answerField(TITLE, 1), 'son{Enter}')

    const expected = answered(text, '1. ', 'son')
    expect(expected).toContain('1. Tom \\* Jerry &amp; son amigos &lt;3 \\_ok\\_.')
    await waitFor(() => {
      expect(writes(api)).toEqual([{ path: PATH, text: expected, version: file.version }])
    })
  })

  it('puts the field after emphasis and right after a [[link]], which stays a link', async () => {
    const text = exerciseNote(TITLE, [
      '## Set 1',
      '',
      '1. **Ayer** ____ al cine.',
      '2. *Ella* y [[Weekly plan]]____ razón.',
    ])
    const { user, api, file } = await openExercises(PATH, text, recorded(1, 2))

    expect(withFields(itemOf(answerField(TITLE, 1)))).toBe('Ayer [1] al cine.')
    const second = itemOf(answerField(TITLE, 2))
    expect(withFields(second)).toBe('Ella y Weekly plan[2] razón.')
    expect(within(second).getByRole('link', { name: 'Weekly plan' })).toHaveAttribute(
      'href',
      '/library/Weekly%20plan.md',
    )

    await user.type(answerField(TITLE, 2), 'tenía{Enter}')

    await waitFor(() => {
      expect(writes(api)).toEqual([
        { path: PATH, text: answered(text, '2. ', 'tenía'), version: file.version },
      ])
    })
  })

  it('puts the field at the start or at the end of the text around it', async () => {
    const text = exerciseNote(TITLE, [
      '## Set 1',
      '',
      '1. ____ fui al cine.',
      '2. Ayer fui *al* ____',
    ])
    const { user, api, file } = await openExercises(PATH, text, recorded(1, 2))

    expect(withFields(itemOf(answerField(TITLE, 1)))).toBe('[1] fui al cine.')
    expect(withFields(itemOf(answerField(TITLE, 2)))).toBe('Ayer fui al [2]')

    await user.type(answerField(TITLE, 2), 'cine{Enter}')

    await waitFor(() => {
      expect(writes(api)).toEqual([
        { path: PATH, text: answered(text, '2. ', 'cine'), version: file.version },
      ])
    })
  })

  it('shows raw HTML before the blank as text, the field after it', async () => {
    const text = exerciseNote(TITLE, ['## Set 1', '', '1. Ayer <b>yo</b> ____ al cine.'])
    await openExercises(PATH, text, recorded(1))

    const item = itemOf(answerField(TITLE, 1))
    expect(withFields(item)).toBe('Ayer <b>yo</b> [1] al cine.')
    expect(item.querySelector('b')).toBeNull()
  })

  it("keeps the blanks of a callout, a quote and a nested list as text: they are no item's line", async () => {
    const text = exerciseNote(TITLE, [
      '## Set 1',
      '',
      '- Grupo',
      '  1. ____ (anidado)',
      '1. Ayer ____ al cine.',
      '   > [!tip] Pista',
      '   > ir: ____',
      '   - pista: ____',
      '     1. ____ (más hondo)',
      '',
      '> 2. Ella ____ razón.',
      '',
      '> [!note] Repaso',
      '> 3. Él ____ tarde.',
    ])
    await openExercises(PATH, text, recorded(1, 2, 3))

    expect(answerFields(TITLE)).toHaveLength(1)
    expect(withFields(itemStarting('Ayer'))).toMatch(/^Ayer \[1\] al cine\./)
    // Only the item's own line held a field; every other blank is still there, as text.
    expect(blanksShown()).toBe(6)
  })

  it("splits a paragraph holding the learner's blank and an item's line: only the item's is a field", async () => {
    // "2." cannot start a list inside a paragraph: the item's line goes on the learner's one.
    const text = exerciseNote(TITLE, ['## Set 1', '', 'Mi hueco: ____', '2. Ella ____ razón.'])
    const { user, api, file } = await openExercises(PATH, text, recorded(2))

    const field = answerField(TITLE, 2)
    const paragraph = field.closest('p')
    expect(paragraph).not.toBeNull()
    expect(withFields(paragraph as HTMLElement)).toBe('Mi hueco: ____\n2. Ella [2] razón.')
    expect(answerFields(TITLE)).toHaveLength(1)

    await user.type(field, 'tenía{Enter}')

    await waitFor(() => {
      expect(writes(api)).toEqual([
        { path: PATH, text: answered(text, '2. ', 'tenía'), version: file.version },
      ])
    })
  })

  it('counts tabs as one character each: a tab before the blank, a code block of tabs before the set', async () => {
    const text = exerciseNote(TITLE, [
      '\tcódigo ____ 🙂',
      '\t\tmás 🎬',
      '',
      '## Set 1',
      '',
      '1. Ayer\t____ al cine.',
      '2.\tEsto no es el ítem 2: ____',
      '2. Ella\t\t____ razón.',
    ])
    const { user, api, file } = await openExercises(PATH, text, recorded(1, 2))

    expect(withFields(itemOf(answerField(TITLE, 1)))).toBe('Ayer\t[1] al cine.')
    expect(withFields(itemOf(answerField(TITLE, 2)))).toBe('Ella\t\t[2] razón.')
    expect(answerFields(TITLE)).toHaveLength(2)

    await user.type(answerField(TITLE, 2), 'tenía{Enter}')

    await waitFor(() => {
      expect(writes(api)).toEqual([
        { path: PATH, text: answered(text, '2. ', 'tenía'), version: file.version },
      ])
    })
  })

  it('reads and writes a note with CRLF line breaks, keeping them', async () => {
    // The fake reads front matter with "\n" only: the title comes from the heading.
    const text = exerciseNote(TITLE, [
      `# ${TITLE}`,
      '',
      '## Set 1 · 2026-12-02',
      '',
      '1. 🙂 Ayer ____ al cine.',
      '   > [!success]- Solution',
      '   > fui',
      '2. 🙂 Ayer ____ al cine.',
      '   > [!success]- Solution',
      '   > fui',
    ]).replaceAll('\n', '\r\n')
    const { user, api, file } = await openExercises(PATH, text, recorded(1, 2))

    expect(answerFields(TITLE)).toHaveLength(2)
    expect(withFields(itemOf(answerField(TITLE, 2)))).toMatch(/^🙂 Ayer \[2\] al cine\./)

    await user.type(answerField(TITLE, 2), 'fui{Enter}')

    await waitFor(() => {
      expect(writes(api)).toEqual([
        { path: PATH, text: answered(text, '2. ', 'fui'), version: file.version },
      ])
    })
    expect(writes(api)[0]?.text.split('\r\n')).toHaveLength(text.split('\r\n').length)
  })

  it('makes an item that is only its blank a field, not a horizontal rule', async () => {
    // "1. ____" alone is a list item holding a thematic break in Markdown.
    const text = exerciseNote(TITLE, [
      '## Set 1',
      '',
      '1. ____',
      '   > [!success]- Solution',
      '   > fui',
      '2. ____ ',
      '3. ____.',
    ])
    await openExercises(PATH, text, recorded(1, 2, 3))

    expect(answerFields(TITLE).map((field) => field.getAttribute('aria-label'))).toEqual([
      'Answer to item 1',
      'Answer to item 2',
      'Answer to item 3',
    ])
    expect(noteRegion(TITLE).querySelector('li hr')).toBeNull()
  })

  it('keeps a horizontal rule a rule beside the blanks: "---" between items, "***" in one', async () => {
    const text = exerciseNote(TITLE, [
      '## Set 1',
      '',
      '1. Ayer ____ al cine.',
      '',
      '---',
      '',
      '2. Ella ____ razón.',
      '   ***',
    ])
    await openExercises(PATH, text, recorded(1, 2))

    expect(answerFields(TITLE).map((field) => field.getAttribute('aria-label'))).toEqual([
      'Answer to item 1',
      'Answer to item 2',
    ])
    expect(noteRegion(TITLE).querySelectorAll('hr')).toHaveLength(2)
    const second = itemOf(answerField(TITLE, 2))
    expect(withFields(second).trim()).toBe('Ella [2] razón.')
    expect(second.querySelector('hr')).not.toBeNull()
    expect(itemOf(answerField(TITLE, 1)).querySelector('hr')).toBeNull()
  })

  it('keeps a line of underscores that is no recorded blank a rule: outside the set, or an item without a record', async () => {
    const text = exerciseNote(TITLE, [
      '____',
      '',
      '## Set 1',
      '',
      '1. ____',
      '5. ____',
      '',
      '## Notas',
      '',
      '1. ____',
    ])
    await openExercises(PATH, text, recorded(1))

    expect(answerFields(TITLE).map((field) => field.getAttribute('aria-label'))).toEqual([
      'Answer to item 1',
    ])
    const [first, fifth, notes, ...more] = noteView(TITLE)
      .getAllByRole('listitem')
      .filter((item) => !item.closest('nav')) // the breadcrumb's are the page's
    expect(more).toEqual([])
    expect(first).toContainElement(answerField(TITLE, 1))
    expect(first?.querySelector('hr')).toBeNull()
    expect(fifth?.querySelector('hr')).not.toBeNull()
    expect(notes?.querySelector('hr')).not.toBeNull()
    // The line before the set is a rule of the body, in no list.
    const rules = [...noteRegion(TITLE).querySelectorAll('hr')]
    expect(rules).toHaveLength(3)
    expect(rules[0]?.closest('li')).toBeNull()
    expect(blanksShown()).toBe(0)
  })
})
