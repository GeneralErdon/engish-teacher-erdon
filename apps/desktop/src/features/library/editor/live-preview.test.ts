import { markdown, markdownLanguage } from '@codemirror/lang-markdown'
import { forceParsing } from '@codemirror/language'
import { EditorSelection, EditorState } from '@codemirror/state'
import { EditorView } from '@codemirror/view'
import { within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import { livePreview } from './live-preview'

/**
 * A note with one of each thing live preview draws. Line numbers (from 1) on the right; the
 * last line is empty, and the cursor starts there, so no drawn line is active.
 */
const NOTE = [
  '---', //                                                        1
  'title: Plan', //                                                2
  '---', //                                                        3
  '# Big title', //                                                4
  '', //                                                           5
  'Some **bold**, *soft*, ~~old~~ and `code` here.', //             6
  '', //                                                           7
  'See [the docs](https://example.com) and [[Weekly plan]].', //   8
  '', //                                                           9
  '- [ ] Buy bread', //                                           10
  '- [x] Call mum', //                                            11
  '', //                                                          12
  '> Quoted line', //                                             13
  '', //                                                          14
  '---', //                                                       15
  '', //                                                          16
  '## Small title', //                                            17
  '', //                                                          18
].join('\n')

const HEADING = 4
const INLINE = 6
const LINKS = 8
const TODO = 10
const DONE = 11
const QUOTE = 13
const RULE = 15
const SUBHEADING = 17
const FRONT_MATTER = [1, 2, 3]

let mounted: EditorView | undefined

afterEach(() => {
  mounted?.destroy()
  mounted = undefined
  document.body.replaceChildren()
})

/**
 * `doc` in an editor with the Markdown language (GFM) and `livePreview()` only, and `selection`:
 * by default, the cursor on the empty last line. The whole of `doc` is parsed before it returns:
 * CodeMirror parses for a few milliseconds when the editor opens and the rest in the background,
 * so on a busy machine the last lines would otherwise be drawn only later.
 */
function mount(
  doc: string = NOTE,
  selection: EditorSelection = EditorSelection.single(doc.length),
): EditorView {
  const parent = document.createElement('div')
  document.body.append(parent)
  mounted = new EditorView({
    parent,
    state: EditorState.create({
      doc,
      selection,
      extensions: [markdown({ base: markdownLanguage }), livePreview()],
    }),
  })
  if (!forceParsing(mounted, doc.length, 5_000)) throw new Error('The note could not be parsed')
  return mounted
}

/** The offset of the start of line `number` (from 1). */
const startOf = (view: EditorView, number: number) => view.state.doc.line(number).from

/** The cursor on line `number`, after its first character. */
function cursorOn(view: EditorView, number: number) {
  view.dispatch({ selection: EditorSelection.single(startOf(view, number) + 1) })
}

/** The rendered `.cm-line` of line `number`. */
function lineAt(view: EditorView, number: number): HTMLElement {
  const line = [...view.contentDOM.querySelectorAll<HTMLElement>('.cm-line')].find(
    (candidate) => view.state.doc.lineAt(view.posAtDOM(candidate)).number === number,
  )
  if (!line) throw new Error(`Line ${String(number)} is not rendered as a .cm-line`)
  return line
}

/** What line `number` shows: hidden marks are not in its DOM (replaced, not styled away). */
const shown = (view: EditorView, number: number) => lineAt(view, number).textContent

/** The source of line `number`. */
const source = (view: EditorView, number: number) => view.state.doc.line(number).text

/** The `<hr>` or `role="separator"` a horizontal rule is drawn as, in `scope`. */
const separators = (scope: HTMLElement) => scope.querySelectorAll('hr, [role="separator"]')

describe('livePreview: marks hidden on the lines the cursor is not on', () => {
  it('hides "#" and keeps the heading\'s size as a class on the line', () => {
    const view = mount()

    expect(shown(view, HEADING)).toBe('Big title')
    expect(lineAt(view, HEADING)).toHaveClass('cm-heading-1')
    expect(shown(view, SUBHEADING)).toBe('Small title')
    expect(lineAt(view, SUBHEADING)).toHaveClass('cm-heading-2')
  })

  it('hides the emphasis, strikethrough and inline code marks', () => {
    const view = mount()

    expect(shown(view, INLINE)).toBe('Some bold, soft, old and code here.')
  })

  it('shows a link as its text, marked as a link, without the brackets and the URL', () => {
    const view = mount()
    const line = lineAt(view, LINKS)

    expect(line.textContent).toContain('See the docs and ')
    expect(line.textContent).not.toContain('https://example.com')
    expect(line.textContent).not.toContain('[the docs]')
    const links = [...line.querySelectorAll('.cm-link')].map((link) => link.textContent)
    expect(links).toContain('the docs')
  })

  it('marks [[target]] as a link', () => {
    const view = mount()
    const links = [...lineAt(view, LINKS).querySelectorAll('.cm-link')].map(
      (link) => link.textContent,
    )

    expect(links.some((text) => text.includes('Weekly plan'))).toBe(true)
  })

  it('dims the quote marks, without hiding them', () => {
    const view = mount()
    const line = lineAt(view, QUOTE)

    expect(line.textContent).toBe('> Quoted line')
    const marks = [...line.querySelectorAll('.cm-quote-mark')]
    expect(marks.map((mark) => mark.textContent.trim())).toEqual(['>'])
  })

  it('draws a horizontal rule as a line instead of its marks', () => {
    const view = mount()
    const line = lineAt(view, RULE)

    expect(line.textContent).not.toContain('---')
    expect(separators(line)).toHaveLength(1)
  })
})

describe('livePreview: the lines the cursor is on stay as source', () => {
  it.each([
    ['a heading', HEADING],
    ['emphasis, strikethrough and code', INLINE],
    ['links', LINKS],
    ['a task', TODO],
    ['a quote', QUOTE],
    ['a horizontal rule', RULE],
  ])('shows %s as typed on the line with the cursor', (_, number) => {
    const view = mount()

    cursorOn(view, number)

    expect(shown(view, number)).toBe(source(view, number))
    const line = lineAt(view, number)
    expect(within(line).queryByRole('checkbox')).not.toBeInTheDocument()
    expect(separators(line)).toHaveLength(0)
    expect(line.querySelectorAll('.cm-quote-mark')).toHaveLength(0)
  })

  it('draws a line again once the cursor leaves it, and leaves the other lines drawn', () => {
    const view = mount()

    cursorOn(view, HEADING)

    expect(shown(view, HEADING)).toBe('# Big title')
    expect(shown(view, INLINE)).toBe('Some bold, soft, old and code here.')

    cursorOn(view, INLINE)

    expect(shown(view, HEADING)).toBe('Big title')
    expect(shown(view, INLINE)).toBe(source(view, INLINE))
  })

  it('keeps every line a selection touches as source, from its first to its last line', () => {
    const view = mount()

    view.dispatch({
      selection: EditorSelection.single(startOf(view, HEADING) + 2, startOf(view, INLINE) + 3),
    })

    expect(shown(view, HEADING)).toBe(source(view, HEADING))
    expect(shown(view, INLINE)).toBe(source(view, INLINE))
    expect(shown(view, LINKS)).not.toBe(source(view, LINKS))
  })

  it('reads the cursor from the selection, with or without focus', () => {
    const view = mount(NOTE, EditorSelection.single(NOTE.indexOf('# Big title') + 1))

    expect(view.hasFocus).toBe(false)
    expect(shown(view, HEADING)).toBe('# Big title')
  })
})

describe('livePreview: task checkboxes', () => {
  it('draws "[ ]" and "[x]" as checkboxes, unticked and ticked', () => {
    const view = mount()

    const todo = within(lineAt(view, TODO)).getByRole('checkbox')
    const done = within(lineAt(view, DONE)).getByRole('checkbox')

    expect(todo).not.toBeChecked()
    expect(done).toBeChecked()
    expect(shown(view, TODO)).toContain('Buy bread')
    expect(shown(view, TODO)).not.toContain('[ ]')
    expect(shown(view, DONE)).not.toContain('[x]')
  })

  it('ticks a task in the text when its checkbox is clicked, and unticks it', async () => {
    const user = userEvent.setup()
    const view = mount()

    await user.click(within(lineAt(view, TODO)).getByRole('checkbox'))

    expect(source(view, TODO)).toBe('- [x] Buy bread')
    expect(within(lineAt(view, TODO)).getByRole('checkbox')).toBeChecked()

    await user.click(within(lineAt(view, DONE)).getByRole('checkbox'))

    expect(source(view, DONE)).toBe('- [ ] Call mum')
    expect(view.state.doc.toString()).toBe(
      NOTE.replace('- [ ] Buy bread', '- [x] Buy bread').replace(
        '- [x] Call mum',
        '- [ ] Call mum',
      ),
    )
  })
})

describe('livePreview: front matter', () => {
  it('stays raw YAML, every line of it muted, fences included', () => {
    const view = mount()

    for (const number of FRONT_MATTER) {
      expect(shown(view, number)).toBe(source(view, number))
      expect(lineAt(view, number)).toHaveClass('cm-front-matter')
    }
  })

  it('is not read as Markdown: its fences are no rule, and "title:" is no heading', () => {
    // Markdown alone reads "---" as a rule, and "title: Plan" over "---" as a level 2 heading.
    const view = mount()

    for (const number of FRONT_MATTER) {
      const line = lineAt(view, number)
      expect(separators(line)).toHaveLength(0)
      expect(line.className).not.toMatch(/cm-heading-/)
    }
  })

  it('is front matter only at the very top: a later "---" pair is Markdown', () => {
    const doc = '# Notes\n\n---\nnot: yaml\n---\n\nend\n'
    const view = mount(doc)

    expect(lineAt(view, 3)).not.toHaveClass('cm-front-matter')
    expect(lineAt(view, 4)).not.toHaveClass('cm-front-matter')
  })

  it('leaves a note without front matter unmuted', () => {
    const view = mount('# Title\n\nText\n')

    for (const number of [1, 2, 3]) {
      expect(lineAt(view, number)).not.toHaveClass('cm-front-matter')
    }
  })
})

/** The texts of the `selector` elements in line `number`, in order. */
const marked = (view: EditorView, number: number, selector: string) =>
  [...lineAt(view, number).querySelectorAll(selector)].map((element) => element.textContent)

/** `doc` mounted with the cursor at the start of its line `number` (from 1). */
function mountOn(doc: string, number: number): EditorView {
  const lines = doc.split('\n').slice(0, number - 1)
  const at = lines.reduce((sum, line) => sum + line.length + 1, 0)
  return mount(doc, EditorSelection.single(at))
}

describe('livePreview: callouts', () => {
  const CALLOUT = ['Intro', '', '> [!tip]- Solutions', '> 1. went', '', 'end'].join('\n')

  it('dims the callout mark with the quote mark, and keeps it in the text', () => {
    const view = mountOn(CALLOUT, 6)

    expect(shown(view, 3)).toBe('> [!tip]- Solutions')
    expect(marked(view, 3, '.cm-quote-mark').join('')).toContain('[!tip]-')
  })

  it('does not draw the callout mark as a link', () => {
    const view = mountOn(CALLOUT, 6)

    expect(marked(view, 3, '.cm-link')).toEqual([])
  })
})

describe('livePreview: [[links]]', () => {
  it('shows [[target]] as its target only, without the brackets, as a link', () => {
    const view = mountOn('See [[Weekly plan]] now.\n\nend', 3)

    expect(shown(view, 1)).toBe('See Weekly plan now.')
    expect(marked(view, 1, '.cm-link')).toEqual(['Weekly plan'])
  })

  it('leaves [[target]] as typed inside inline code: no link, the brackets kept', () => {
    const view = mountOn('Type `[[Weekly plan]]` to link.\n\nend', 3)

    expect(shown(view, 1)).toBe('Type [[Weekly plan]] to link.')
    expect(marked(view, 1, '.cm-link')).toEqual([])
  })

  it('shows [[target]] as typed on the line the cursor is on', () => {
    const view = mountOn('See [[Weekly plan]] now.\n\nend', 1)

    expect(shown(view, 1)).toBe('See [[Weekly plan]] now.')
    expect(marked(view, 1, '.cm-link')).toEqual([])
  })
})

describe('livePreview: brackets that are not links', () => {
  it('leaves "[text]" with no URL as text, as reading mode does', () => {
    const view = mountOn('Choose [a/an] here.\n\nend', 3)

    expect(shown(view, 1)).toBe('Choose [a/an] here.')
    expect(marked(view, 1, '.cm-link')).toEqual([])
  })
})

describe('livePreview: links', () => {
  it('hides the emphasis marks inside a link text, as everywhere else', () => {
    const view = mountOn('A [the *big* docs](https://example.com) link.\n\nend', 3)

    expect(shown(view, 1)).toBe('A the big docs link.')
    expect(marked(view, 1, '.cm-link').join('')).toBe('the big docs')
  })

  it('keeps a link that wraps onto the line with the cursor as typed there', () => {
    const doc = 'A [long\nlink](https://example.com) here.\n\nend'
    const view = mountOn(doc, 2)

    expect(shown(view, 2)).toBe(source(view, 2))
  })

  it('keeps a link that wraps onto the line with the cursor as typed on its other line too', () => {
    const doc = 'A [long\nlink](https://example.com) here.\n\nend'
    const view = mountOn(doc, 2)

    expect(shown(view, 1)).toBe(source(view, 1))
    expect(view.contentDOM.querySelectorAll('.cm-link')).toHaveLength(0)
  })

  it('draws a link that wraps across lines the cursor is not on', () => {
    const doc = 'A [long\nlink](https://example.com) here.\n\nend'
    const view = mountOn(doc, 4)

    expect(shown(view, 1)).toBe('A long')
    expect(shown(view, 2)).toBe('link here.')
  })

  it("hides a [[link]] in a link's title with the rest of its address: no second link drawn", () => {
    const view = mountOn('See [the docs](https://example.com "[[Weekly plan]]") now.\n\nend', 3)

    expect(shown(view, 1)).toBe('See the docs now.')
    expect(marked(view, 1, '.cm-link')).toEqual(['the docs'])
  })

  it('leaves a reference link, "[text][label]", as typed: it has no address of its own', () => {
    const view = mountOn('See [the docs][docs] now.\n\nend', 3)

    expect(shown(view, 1)).toBe('See [the docs][docs] now.')
    expect(marked(view, 1, '.cm-link')).toEqual([])
  })
})

describe('livePreview: code stays as source', () => {
  const FENCED = [
    'Intro',
    '',
    '```md',
    '# not a heading',
    '[[Weekly plan]] **b**',
    '```',
    '',
    'end',
  ].join('\n')

  it('a fenced block: no mark hidden, no [[link]] drawn, the fences kept', () => {
    const view = mountOn(FENCED, 8)

    for (const number of [3, 4, 5, 6]) {
      expect(shown(view, number)).toBe(source(view, number))
    }
    expect(view.contentDOM.querySelectorAll('.cm-link')).toHaveLength(0)
    expect(lineAt(view, 4).className).not.toMatch(/cm-heading-/)
  })

  it('a fenced block with the cursor on its first fence: the rest of it stays as source too', () => {
    const view = mountOn(FENCED, 3)

    for (const number of [4, 5, 6]) {
      expect(shown(view, number)).toBe(source(view, number))
    }
    expect(view.contentDOM.querySelectorAll('.cm-link')).toHaveLength(0)
  })

  it('an indented block: no [[link]] drawn', () => {
    const view = mountOn('Intro\n\n    [[Weekly plan]] *x*\n\nend', 5)

    expect(shown(view, 3)).toBe(source(view, 3))
    expect(view.contentDOM.querySelectorAll('.cm-link')).toHaveLength(0)
  })
})

describe('livePreview: tables stay as source', () => {
  it('keeps the marks and links in its cells as typed', () => {
    const doc = [
      '| Word | Note |',
      '| - | - |',
      '| **went** | [docs](https://example.com) |',
      '',
      'end',
    ].join('\n')
    const view = mountOn(doc, 5)

    for (const number of [1, 2, 3]) {
      expect(shown(view, number)).toBe(source(view, number))
    }
  })
})

describe('livePreview: headings', () => {
  it('hides a closing "##" sequence too', () => {
    const view = mountOn('## Title ##\n\nend', 3)

    expect(shown(view, 1).trim()).toBe('Title')
    expect(lineAt(view, 1)).toHaveClass('cm-heading-2')
  })

  it('leaves a "---" under a paragraph (a level 2 heading) as typed, not a rule', () => {
    const view = mountOn('Para\n---\n\nend', 4)

    expect(shown(view, 2)).toBe('---')
    expect(separators(lineAt(view, 2))).toHaveLength(0)
  })
})

describe('livePreview: horizontal rules wherever they are', () => {
  it.each([
    ['on the first line, with no front matter after it', '---\n\ntext\n\nend', 1],
    ['made of stars', 'text\n\n***\n\nend', 3],
    ['made of spaced stars', 'text\n\n* * *\n\nend', 3],
    ['made of underscores', 'text\n\n___\n\nend', 3],
  ])('draws a rule %s', (_, doc, number) => {
    const view = mountOn(doc, doc.split('\n').length)

    expect(separators(lineAt(view, number))).toHaveLength(1)
    expect(lineAt(view, number)).not.toHaveClass('cm-front-matter')
  })

  it('draws a rule on the last line, with no newline after it', () => {
    const view = mountOn('text\n\n---', 1)

    expect(separators(lineAt(view, 3))).toHaveLength(1)
    expect(shown(view, 3)).not.toContain('---')
  })

  it('draws a rule inside a quote, its quote mark dimmed', () => {
    const view = mountOn('text\n\n> ---\n\nend', 5)

    expect(separators(lineAt(view, 3))).toHaveLength(1)
    expect(marked(view, 3, '.cm-quote-mark')).toEqual(['>'])
  })
})

describe('livePreview: task checkboxes after edits', () => {
  it('ticks the right task after lines are added above it (the box finds its place now)', async () => {
    const user = userEvent.setup()
    const view = mount()
    const box = within(lineAt(view, TODO)).getByRole('checkbox')

    // Two lines typed above the tasks, the cursor staying on the last line.
    const above = startOf(view, LINKS)
    view.dispatch({ changes: { from: above, insert: 'New line\n\n' } })
    expect(box.isConnected).toBe(true)

    await user.click(box)

    expect(source(view, TODO + 2)).toBe('- [x] Buy bread')
    expect(source(view, DONE + 2)).toBe('- [x] Call mum')
    expect(view.state.doc.toString()).toBe(
      NOTE.replace('See [the docs]', 'New line\n\nSee [the docs]').replace(
        '- [ ] Buy bread',
        '- [x] Buy bread',
      ),
    )
  })

  it('ticks "[X]" off as well', async () => {
    const user = userEvent.setup()
    const view = mountOn('- [X] Upper\n\nend', 3)
    const box = within(lineAt(view, 1)).getByRole('checkbox')
    expect(box).toBeChecked()

    await user.click(box)

    expect(source(view, 1)).toBe('- [ ] Upper')
  })

  it('names each box by its state, "To do" or "Done"', () => {
    const view = mount()

    expect(within(lineAt(view, TODO)).getByRole('checkbox', { name: 'To do' })).not.toBeChecked()
    expect(within(lineAt(view, DONE)).getByRole('checkbox', { name: 'Done' })).toBeChecked()
  })
})

describe('livePreview: front matter without its closing fence', () => {
  it('is not front matter: nothing is muted', () => {
    const view = mountOn('---\ntitle: Plan\n\nend', 4)

    for (const number of [1, 2]) {
      expect(lineAt(view, number)).not.toHaveClass('cm-front-matter')
    }
  })
})
