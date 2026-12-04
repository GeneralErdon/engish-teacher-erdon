import { isTauri } from '@tauri-apps/api/core'
import { openUrl } from '@tauri-apps/plugin-opener'
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi, type MockInstance } from 'vitest'

import { exerciseNote } from '@/test/exercises'
import { ODD_NOTE_URL, fakeApi } from '@/test/fake-api'
import { clickEntry, escapeRegExp, expectBefore, expectUrl } from '@/test/library'
import {
  CHANGED,
  WRITE_ROUTE,
  callout,
  holdAnswers,
  noteBody,
  noteRegion,
  noteView,
  openNote,
  readFile,
  scriptable,
  taskBox,
  verdicts,
  withFile,
  writes,
} from '@/test/note'
import { renderApp } from '@/test/render-app'

import { libraryHref } from '../use-library'

/**
 * The reading view, through the whole app: a note opened at its `#/library/<path>` URL, against
 * the fake api, with the tree beside it (wikilinks resolve against the tree's notes).
 */

vi.mock('@tauri-apps/api/core', () => ({ isTauri: vi.fn(() => false) }))
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn(() => Promise.resolve()) }))

let browserOpen: MockInstance<typeof window.open>

beforeEach(() => {
  // A browser: `openExternal` opens a new tab (`isTauri()` is false, as in jsdom).
  vi.mocked(isTauri).mockReturnValue(false)
  vi.mocked(openUrl).mockClear()
  vi.mocked(openUrl).mockResolvedValue(undefined)
  browserOpen = vi.spyOn(window, 'open').mockReturnValue(null)
})

describe('Reading view: untrusted content', () => {
  const TRICKS = 'Travel/Tricks.md'
  const TEXT = [
    '# Tricks',
    '',
    '<script>window.hacked = true</script>',
    '',
    '<img src="x" onerror="window.hacked = true">',
    '',
    'Click [me](javascript:alert(1)), <a href="javascript:alert(1)">this</a> or <b onclick="window.hacked = true">bold</b>.',
    '',
    '<iframe src="javascript:alert(1)"></iframe>',
    '',
    '<form action="javascript:alert(1)"><button formaction="javascript:alert(1)">Go</button></form>',
    '',
    '<a href="https://example.com/" onmouseover="window.hacked = true">hover me</a>',
    '',
  ].join('\n')

  it('runs nothing: no script, no handler, no javascript: URL', async () => {
    await openNote(TRICKS, { text: TEXT })
    const region = noteRegion('Tricks')
    expect(region).toHaveTextContent('Click me,') // the note is shown

    expect(region.querySelectorAll('script, iframe, object, embed, form, style')).toHaveLength(0)
    expect(region.querySelectorAll('img')).toHaveLength(0)
    expect(scriptable(region)).toEqual([])
    expect((window as unknown as { hacked?: boolean }).hacked).toBeUndefined()
  })

  it('shows a javascript: link as its text, not as a link', async () => {
    await openNote(TRICKS, { text: TEXT })

    expect(noteRegion('Tricks')).toHaveTextContent('Click me,')
    expect(noteView('Tricks').queryByRole('link', { name: 'me' })).not.toBeInTheDocument()
    expect(noteView('Tricks').queryByRole('link', { name: 'this' })).not.toBeInTheDocument()
  })

  it('shows HTML in a note as text, as it was written (the spec: no raw HTML)', async () => {
    const text =
      'Mark it <b>bold</b> or <u>underline</u> it.\n\n<script>window.hacked = true</script>\n'
    await openNote('Travel/Markup.md', { text })
    const region = noteRegion('Markup')

    expect(region).toHaveTextContent('Mark it <b>bold</b> or <u>underline</u> it.')
    expect(region).toHaveTextContent('<script>window.hacked = true</script>')
    expect(region.querySelectorAll('b, u, script')).toHaveLength(0)
  })
})

describe('Reading view: callouts', () => {
  const TEXT = [
    '# Callouts',
    '',
    '> [!tip]- Folded tip',
    '> Hidden until opened.',
    '',
    '> [!tip]+ Open tip',
    '> Shown at once.',
    '>',
    '> A second paragraph.',
    '',
    '> [!warning] Careful',
    '> Mind the gap.',
    '',
    '> [!warning]',
    '> No title here.',
    '',
    '> [!homework] Unknown kind',
    '> Still a callout.',
    '',
    '> [!Question] Shouting kind',
    '> Case does not matter.',
    '',
    '> Just a quote.',
    '',
  ].join('\n')

  const openCallouts = () => openNote('Callouts.md', { text: TEXT })

  it('folds "[!tip]-" into a closed <details>, which its title opens', async () => {
    const { user } = await openCallouts()

    const folded = callout('Folded tip')
    expect(folded.tagName).toBe('DETAILS')
    expect(folded).toHaveAttribute('data-callout', 'tip')
    expect((folded as HTMLDetailsElement).open).toBe(false)
    const summary = within(folded).getByText('Folded tip').closest('summary')
    expect(summary).not.toBeNull()
    expect(within(folded).getByText('Hidden until opened.')).toBeInTheDocument()
    expect(summary).not.toHaveTextContent('Hidden until opened.')

    await user.click(within(folded).getByText('Folded tip'))

    expect((folded as HTMLDetailsElement).open).toBe(true)
  })

  it('opens "[!tip]+" as an open <details>, every paragraph inside it', async () => {
    await openCallouts()

    const open = callout('Open tip')
    expect(open.tagName).toBe('DETAILS')
    expect((open as HTMLDetailsElement).open).toBe(true)
    expect(open).toHaveAttribute('data-callout', 'tip')
    expect(within(open).getByText('Shown at once.')).toBeInTheDocument()
    expect(within(open).getByText('A second paragraph.')).toBeInTheDocument()
  })

  it('shows "[!warning] Careful" as an <aside> with its title', async () => {
    await openCallouts()

    const careful = callout('Careful')
    expect(careful.tagName).toBe('ASIDE')
    expect(careful).toHaveAttribute('data-callout', 'warning')
    expect(within(careful).getByText('Mind the gap.')).toBeInTheDocument()
    expect(careful.querySelector('details')).toBeNull()
  })

  it('titles a callout without a title by its type, as Obsidian does', async () => {
    await openCallouts()

    const untitled = callout('Warning')
    expect(untitled.tagName).toBe('ASIDE')
    expect(within(untitled).getByText('No title here.')).toBeInTheDocument()
  })

  it('renders an unknown type as a note, and reads the type without regard to case', async () => {
    await openCallouts()

    expect(callout('Unknown kind')).toHaveAttribute('data-callout', 'note')
    expect(within(callout('Unknown kind')).getByText('Still a callout.')).toBeInTheDocument()
    expect(callout('Shouting kind')).toHaveAttribute('data-callout', 'question')
  })

  it('hides the "[!type]" marks and keeps a plain quote a quote', async () => {
    await openCallouts()

    expect(noteView('Callouts').queryByText(/\[!/)).not.toBeInTheDocument()
    const quote = screen.getByText('Just a quote.')
    expect(quote.closest('blockquote')).not.toBeNull()
    expect(quote.closest('details, aside')).toBeNull()
  })
})

describe('Reading view: [[links]]', () => {
  const TEXT = [
    '# Weekly plan',
    '',
    '- Monday: [[airport phrases]]',
    '- Tuesday: [[past-simple|the past simple]]',
    '- Wednesday: [[Travel/Airport phrases|the phrasebook]]',
    '- Thursday: [[progress#Goals|my goals]]',
    '- Friday: [[Restaurant words]]',
    '- Saturday: [[Restaurant words#Starters|starters]]',
    '- Sunday: [[guides/Airport phrases|the wrong folder]]',
    '',
    'Typed as code: `[[airport phrases]]`',
    '',
  ].join('\n')

  const openPlan = () => openNote('Weekly plan.md', { text: TEXT })
  const plan = () => noteView('Weekly plan')

  /** A link that resolved: a real link (not muted) to `path`'s page. */
  async function expectResolved(name: string, path: string) {
    const link = await plan().findByRole('link', { name })
    await waitFor(() => {
      expect(plan().getByRole('link', { name })).toHaveAttribute(
        'href',
        expect.stringMatching(new RegExp(`^${escapeRegExp(libraryHref(path))}(#.*)?$`)),
      )
    })
    expect(plan().getByRole('link', { name })).not.toHaveAttribute('data-unresolved')
    return link
  }

  /** A link to a note that does not exist: muted (`data-unresolved`), a link or a button. */
  function unresolved(name: string) {
    const found = plan().queryByRole('link', { name }) ?? plan().getByRole('button', { name })
    expect(found).toHaveAttribute('data-unresolved')
    return found
  }

  it('links a resolved [[link]] to its note, by name and ignoring case, and opens it', async () => {
    const { user, router } = await openPlan()

    await expectResolved('airport phrases', 'Travel/Airport phrases.md')
    await user.click(plan().getByRole('link', { name: 'airport phrases' }))

    await expectUrl(router, '/library/Travel/Airport%20phrases.md')
    expect(await screen.findByRole('region', { name: 'Airport phrases' })).toBeInTheDocument()
  })

  it('shows the alias of [[target|alias]] and links to the target', async () => {
    await openPlan()

    await expectResolved('the past simple', 'guides/grammar/past-simple.md')
  })

  it('resolves [[Folder/Note]] by its path, and leaves it unresolved in another folder', async () => {
    await openPlan()

    await expectResolved('the phrasebook', 'Travel/Airport phrases.md')
    expect(unresolved('the wrong folder')).toBeInTheDocument()
  })

  it('opens [[note#heading]] at that heading', async () => {
    const scrolled = vi.spyOn(Element.prototype, 'scrollIntoView')
    const { user, router } = await openPlan()

    await expectResolved('my goals', 'progress.md')
    await user.click(plan().getByRole('link', { name: 'my goals' }))

    await expectUrl(router, '/library/progress.md')
    const goals = await screen.findByRole('heading', { name: 'Goals' })
    await waitFor(() => {
      expect(scrolled.mock.contexts).toContain(goals)
    })
  })

  it('mutes a [[link]] to a note that does not exist', async () => {
    await openPlan()
    await expectResolved('airport phrases', 'Travel/Airport phrases.md')

    expect(unresolved('Restaurant words')).toBeInTheDocument()
    expect(unresolved('starters')).toBeInTheDocument()
  })

  it.each([
    ['Restaurant words', 'Restaurant words.md'],
    ['starters', 'Restaurant words.md'],
  ])(
    'creates the note of an unresolved link (%s) at the root and opens it in editing mode',
    async (name, path) => {
      const { user, router, api } = await openPlan()
      await expectResolved('airport phrases', 'Travel/Airport phrases.md')

      await user.click(unresolved(name))

      await waitFor(() => {
        expect(writes(api)).toEqual([{ path, text: expect.any(String) as string, version: null }])
      })
      expect(api.library.notes[path]).toBeDefined()
      await expectUrl(router, libraryHref(path))
      await waitFor(() => {
        expect(router.state.location.search).toMatchObject({ mode: 'edit' })
      })
    },
  )

  it('leaves a [[link]] in code as code', async () => {
    await openPlan()

    expect(plan().getByText('[[airport phrases]]').tagName).toBe('CODE')
  })
})

describe('Reading view: other links', () => {
  const PHRASES = 'Travel/Airport phrases.md'
  const phrases = () => noteView('Airport phrases')

  const TEXT = [
    '# Airport phrases',
    '',
    'Read [the plan](../Weekly%20plan.md) first, then [gate numbers](<Gate numbers.md>) and',
    '[the grammar](./../guides/grammar/past-simple.md).',
    '',
    'Listen on [the BBC](https://www.bbc.co.uk/learningenglish), or write to',
    '[my tutor](mailto:tutor@example.com).',
    '',
  ].join('\n')

  it("opens a relative link to a .md note in the library, from the note's folder", async () => {
    const { user, router } = await openNote(PHRASES, { text: TEXT })

    expect(phrases().getByRole('link', { name: 'the plan' })).toHaveAttribute(
      'href',
      '/library/Weekly%20plan.md',
    )
    expect(phrases().getByRole('link', { name: 'gate numbers' })).toHaveAttribute(
      'href',
      '/library/Travel/Gate%20numbers.md',
    )
    expect(phrases().getByRole('link', { name: 'the grammar' })).toHaveAttribute(
      'href',
      '/library/guides/grammar/past-simple.md',
    )

    await user.click(phrases().getByRole('link', { name: 'the plan' }))

    await expectUrl(router, '/library/Weekly%20plan.md')
    expect(await screen.findByRole('region', { name: 'Weekly plan' })).toBeInTheDocument()
  })

  it.each([
    ['the BBC', 'https://www.bbc.co.uk/learningenglish'],
    ['my tutor', 'mailto:tutor@example.com'],
  ])('opens %s outside the app, and the app stays where it is', async (name, url) => {
    const { router } = await openNote(PHRASES, { text: TEXT })
    const link = phrases().getByRole('link', { name })

    const followed = fireEvent.click(link)

    expect(followed).toBe(false) // the click's default (following the link here) was prevented
    expect(browserOpen).toHaveBeenCalledTimes(1)
    expect(browserOpen).toHaveBeenCalledWith(url, '_blank', 'noopener')
    expect(router.history.location.pathname).toBe(libraryHref(PHRASES))
  })

  it.each([
    ['run this', 'javascript:alert(1)'],
    ['the file', 'file:///etc/passwd'],
    ['the mirror', 'ftp://example.com/notes.md'],
    ['the data', 'data:text/html;base64,PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg=='],
    ['the app', 'tauri://localhost/'],
    ['a picture', 'photo.png'],
    ['climb out', '../../outside.md'],
  ])('shows a link to anything else (%s → %s) as its text', async (name, href) => {
    await openNote(PHRASES, { text: `# Airport phrases\n\nSee [${name}](${href}).\n` })

    expect(noteRegion('Airport phrases')).toHaveTextContent(`See ${name}.`)
    expect(phrases().queryByRole('link', { name })).not.toBeInTheDocument()
    expect(phrases().queryByRole('button', { name })).not.toBeInTheDocument()
    expect(scriptable(noteRegion('Airport phrases'))).toEqual([])
    expect(browserOpen).not.toHaveBeenCalled()
  })
})

describe('Reading view: task checkboxes', () => {
  const PACKING = 'Travel/Packing list.md'
  const TITLE = 'Packing list 🧳'

  /** Front matter, a callout and emoji before the tasks: offsets must still land on each one. */
  const packing = (first: string, tickets: string, second: string) =>
    [
      '---',
      `title: ${TITLE}`,
      '---',
      '',
      '# Before the trip ✈️',
      '',
      '> [!tip] Remember 😀',
      '> Weigh the bag.',
      '',
      `- [${first}] Passport`,
      `- [${tickets}] Tickets`,
      `- [${second}] Passport`,
      '',
    ].join('\n')

  it('ticks a task: "[x]" at that item, saved with the file\'s version', async () => {
    const { user, api, file } = await openNote(PACKING, { text: packing(' ', 'x', ' ') })
    const second = taskBox(TITLE, 'Passport', 1)
    expect(second).toBeEnabled()
    expect(second).not.toBeChecked()
    expect(taskBox(TITLE, 'Tickets')).toBeChecked()

    await user.click(second)

    await waitFor(() => {
      expect(writes(api)).toEqual([
        { path: PACKING, text: packing(' ', 'x', 'x'), version: file.version },
      ])
    })
    expect(api.library.notes[PACKING]).toBe(packing(' ', 'x', 'x'))
    await waitFor(() => {
      expect(taskBox(TITLE, 'Passport', 1)).toBeChecked()
    })
    expect(taskBox(TITLE, 'Passport', 0)).not.toBeChecked()
  })

  it('unticks a task, "[ ]" again, saved with the version of the last write', async () => {
    const { user, api } = await openNote(PACKING, { text: packing(' ', 'x', ' ') })

    await user.click(taskBox(TITLE, 'Passport', 1))
    await waitFor(() => {
      expect(taskBox(TITLE, 'Passport', 1)).toBeChecked()
    })
    const written = await readFile(api, PACKING)
    await user.click(taskBox(TITLE, 'Tickets'))

    await waitFor(() => {
      expect(writes(api)).toHaveLength(2)
    })
    expect(writes(api)[1]).toEqual({
      path: PACKING,
      text: packing(' ', ' ', 'x'),
      version: written.version,
    })
    await waitFor(() => {
      expect(taskBox(TITLE, 'Tickets')).not.toBeChecked()
    })
  })

  it('reads the note again when it changed meanwhile, says so, and the next try works', async () => {
    const { user, api, file } = await openNote(PACKING, { text: packing(' ', 'x', ' ') })
    // Changed in Obsidian after the page read it: a new item.
    const changed = packing(' ', 'x', ' ').replace('- [x] Tickets', '- [x] Tickets\n- [ ] Charger')
    api.library.notes[PACKING] = changed

    await user.click(taskBox(TITLE, 'Passport'))

    expect(await screen.findByText(CHANGED)).toBeInTheDocument()
    expect(writes(api)).toEqual([
      { path: PACKING, text: expect.any(String) as string, version: file.version },
    ])
    expect(api.library.notes[PACKING]).toBe(changed)
    expect(await noteView(TITLE).findByText('Charger')).toBeInTheDocument()
    expect(taskBox(TITLE, 'Passport')).not.toBeChecked()

    await user.click(taskBox(TITLE, 'Passport'))

    await waitFor(() => {
      expect(api.library.notes[PACKING]).toBe(changed.replace('- [ ] Passport', '- [x] Passport'))
    })
    await waitFor(() => {
      expect(screen.queryByText(CHANGED)).not.toBeInTheDocument()
    })
  })
})

describe('Reading view: verdicts in an exercise file', () => {
  const EXERCISES = 'exercises/past-simple-irregular.md'
  const TITLE = 'Past simple: irregular verbs'
  // As the note-taker writes them: the verdict line right under the item, before its solution.
  const TEXT = [
    '---',
    'type: exercises',
    'key: past-simple-irregular',
    `title: '${TITLE}'`,
    "created: '2026-12-02'",
    '---',
    '',
    `# ${TITLE}`,
    '',
    '## Set 1 · 2026-12-02',
    '',
    '1. Yesterday I went (go) to the cinema.',
    '   ✓',
    '   > [!success]- Solution',
    '   > went',
    '2. I need to got on (get up) early tomorrow.',
    '   ✗ get up: Get up means to leave your bed.',
    '   > [!success]- Solution',
    '   > get up',
    '',
  ].join('\n')

  it('shows a "✓" line as "Right"', async () => {
    await openNote(EXERCISES, { text: TEXT })

    const [right] = verdicts(noteRegion(TITLE))
    expect(right).toHaveAttribute('data-verdict', 'right')
    expect(right).toHaveTextContent('Right')
    expect(right).not.toHaveTextContent('Yesterday')
    expect(noteView(TITLE).getByText(/Yesterday I went \(go\) to the cinema\./)).toBeInTheDocument()
  })

  it('shows a "✗ expected: why" line as wrong, with the expected answer and the reason', async () => {
    await openNote(EXERCISES, { text: TEXT })

    const found = verdicts(noteRegion(TITLE))
    expect(found).toHaveLength(2)
    const wrong = found[1]
    expect(wrong).toHaveAttribute('data-verdict', 'wrong')
    expect(wrong).toHaveTextContent('get up: Get up means to leave your bed.')
    expect(wrong).not.toHaveTextContent('I need to')
    expect(wrong).not.toHaveTextContent('Right')
  })

  it('keeps the solutions folded', async () => {
    await openNote(EXERCISES, { text: TEXT })

    const solutions = noteView(TITLE)
      .getAllByText('Solution')
      .map((title) => title.closest('details'))
    expect(solutions).toHaveLength(2)
    for (const solution of solutions) {
      expect(solution).not.toBeNull()
      expect(solution?.open).toBe(false)
      expect(solution).toHaveAttribute('data-callout', 'success')
    }
    expect(within(solutions[0] as HTMLElement).getByText('went')).toBeInTheDocument()
    expect(within(solutions[1] as HTMLElement).getByText('get up')).toBeInTheDocument()
  })
})

describe('Reading view: properties', () => {
  it('lists the front matter as terms and values, a list as chips', async () => {
    const api = withFile(fakeApi(), 'Weekly plan.md', (file) => ({
      ...file,
      properties: {
        tags: ['planning', 'week 49'],
        level: 'B1',
        minutes: 20,
        nested: { a: 1 },
      },
    }))
    await openNote('Weekly plan.md', { api })
    const plan = noteView('Weekly plan')

    const terms = plan.getAllByRole('term').map((term) => term.textContent.trim())
    const values = plan.getAllByRole('definition')
    expect(terms).toEqual(expect.arrayContaining(['tags', 'level', 'minutes', 'nested']))
    const value = (key: string) => {
      const found = values[terms.indexOf(key)]
      if (!found) throw new Error(`No value for ${key}`)
      return found
    }
    // Each list item is its own chip, not one "planning, week 49" text.
    expect(within(value('tags')).getByText('planning')).toBeInTheDocument()
    expect(within(value('tags')).getByText('week 49')).toBeInTheDocument()
    expect(value('level')).toHaveTextContent('B1')
    expect(value('minutes')).toHaveTextContent('20')
    expect(value('nested')).toHaveTextContent(/a.*1/)
    expect(plan.getAllByRole('term')[0]?.closest('dl')).not.toBeNull()
  })

  it('shows no properties for a note without front matter', async () => {
    await openNote('Weekly plan.md')
    expect(noteView('Weekly plan').getByText('Monday: phrasal verbs')).toBeInTheDocument()

    expect(noteView('Weekly plan').queryAllByRole('term')).toHaveLength(0)
  })

  it('shows the front matter as properties only, not as Markdown in the body', async () => {
    await openNote('sessions/2026-12-02-1532.md')
    const session = noteView('A job interview')

    expect(session.getByRole('heading', { name: 'Conversation' })).toBeInTheDocument()
    expect(session.queryByText(/type: session/)).not.toBeInTheDocument()
    expect(noteRegion('A job interview').querySelector('hr')).toBeNull()
    expect(session.getAllByRole('term').map((term) => term.textContent.trim())).toEqual(
      expect.arrayContaining(['type', 'level']),
    )
  })

  it('says why the properties cannot be read, above the body', async () => {
    const api = withFile(fakeApi(), 'Weekly plan.md', (file) => ({
      ...file,
      properties: null,
      properties_error: 'Line 2: mapping values are not allowed here',
    }))
    await openNote('Weekly plan.md', { api })
    const plan = noteView('Weekly plan')

    const why = plan.getByText(/Properties cannot be read/)
    expect(why).toHaveTextContent(
      'Properties cannot be read: Line 2: mapping values are not allowed here',
    )
    expectBefore(why, plan.getByText('Monday: phrasal verbs'))
  })
})

/** Elements of the note's body matching `selector` (the page's own icons and buttons aside). */
const inBody = (title: string, selector: string) => [...noteBody(title).querySelectorAll(selector)]

describe('Reading view: untrusted content, more vectors', () => {
  it('shows <svg onload>, and HTML nested in a callout and a list, as text: nothing runs', async () => {
    const text = [
      '# Vectors',
      '',
      '<svg onload="window.hacked = true"><circle r="1"/></svg>',
      '',
      '- <img src="x" onerror="window.hacked = true"> in a list',
      '',
      '> [!tip] <b onclick="window.hacked = true">Bold title</b>',
      '> <iframe src="javascript:alert(1)"></iframe>',
      '',
      '&lt;script&gt;alert(1)&lt;/script&gt; and &#60;b&#62;',
      '',
    ].join('\n')
    await openNote('Travel/Vectors.md', { text })
    const body = noteBody('Vectors')

    expect(inBody('Vectors', 'svg, img, iframe, b, script, object, embed, style')).toEqual([])
    expect(scriptable(noteRegion('Vectors'))).toEqual([])
    expect(body).toHaveTextContent('<svg onload="window.hacked = true"><circle r="1"/></svg>')
    expect(body).toHaveTextContent('<img src="x" onerror="window.hacked = true"> in a list')
    expect(callout('<b onclick="window.hacked = true">Bold title</b>').tagName).toBe('ASIDE')
    expect(body).toHaveTextContent('<iframe src="javascript:alert(1)"></iframe>')
    expect(body).toHaveTextContent('<script>alert(1)</script> and <b>')
    expect((window as unknown as { hacked?: boolean }).hacked).toBeUndefined()
  })

  it('shows a javascript: link as text in any case, with entities, as an autolink or a reference', async () => {
    const text = [
      '# Vectors',
      '',
      '[mixed](JaVaScRiPt:alert(1)), [entity](&#106;avascript:alert(1)),',
      '[spaced]( javascript:alert(1)), <javascript:alert(1)>, [reference][evil],',
      '[vb](vbscript:msgbox(1)) and [titled](javascript:alert(1) "onmouseover=alert(1)").',
      '',
      '[evil]: javascript:alert(1)',
      '',
    ].join('\n')
    await openNote('Travel/Vectors.md', { text })
    const body = noteBody('Vectors')

    expect(body).toHaveTextContent(
      'mixed, entity, spaced, javascript:alert(1), reference, vb and titled.',
    )
    expect(inBody('Vectors', 'a, button')).toEqual([])
    expect(scriptable(noteRegion('Vectors'))).toEqual([])
    for (const element of body.querySelectorAll('*')) {
      expect(element.getAttribute('title') ?? '').not.toMatch(/onmouseover/i)
    }
  })

  it('opens a reference link, a link with a title and GFM autolinks outside the app', async () => {
    const text = [
      '# Links',
      '',
      'Listen on [the BBC][bbc], [Cambridge](https://dictionary.cambridge.org/ "A dictionary"),',
      'www.example.com, <https://example.org/x> or write to tutor@example.com.',
      '',
      '[bbc]: https://www.bbc.co.uk/learningenglish "Learn English"',
      '',
    ].join('\n')
    await openNote('Travel/Links.md', { text })
    const links = noteView('Links')

    const expected = [
      ['the BBC', 'https://www.bbc.co.uk/learningenglish'],
      ['Cambridge', 'https://dictionary.cambridge.org/'],
      ['www.example.com', 'http://www.example.com'],
      ['https://example.org/x', 'https://example.org/x'],
      ['tutor@example.com', 'mailto:tutor@example.com'],
    ] as const
    for (const [name, url] of expected) {
      const link = links.getByRole('link', { name })
      expect(link).toHaveAttribute('href', url)
      expect(fireEvent.click(link)).toBe(false)
      expect(browserOpen).toHaveBeenLastCalledWith(url, '_blank', 'noopener')
    }
    expect(browserOpen).toHaveBeenCalledTimes(expected.length)
  })

  it('loads no picture: an image shows its description, whatever its source', async () => {
    const text = [
      '# Pictures',
      '',
      '![a tracking pixel](https://tracker.example/pixel.png?u=1) and ![](https://tracker.example/blank.png)',
      '',
      '![run](javascript:alert(1)) ![inline](data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=)',
      '',
      '[![badge](https://tracker.example/badge.png)](https://site.example/) ![by reference][pic]',
      '',
      '[pic]: https://tracker.example/reference.png',
      '',
    ].join('\n')
    const { api } = await openNote('Travel/Pictures.md', { text })
    const body = noteBody('Pictures')

    expect(inBody('Pictures', 'img, picture, source, video, audio, object, embed')).toEqual([])
    expect(inBody('Pictures', '[src], [srcset]')).toEqual([])
    expect(body).toHaveTextContent('a tracking pixel and')
    expect(body).toHaveTextContent('run inline')
    expect(body).toHaveTextContent('by reference')
    expect(noteView('Pictures').getByRole('link', { name: 'badge' })).toHaveAttribute(
      'href',
      'https://site.example/',
    )
    expect(scriptable(noteRegion('Pictures'))).toEqual([])
    const asked = api.fetch.mock.calls.map(([request]) => request.url)
    expect(asked.filter((url) => url.includes('tracker.example'))).toEqual([])
  })
})

describe('Reading view: callouts, nested and odd', () => {
  it('nests a callout in a callout, each with its own body', async () => {
    const text = [
      '# Nested',
      '',
      '> [!note] Outer',
      '> Outer body.',
      '> > [!tip]- Inner',
      '> > Inner body.',
      '',
    ].join('\n')
    await openNote('Nested.md', { text })

    const outer = callout('Outer')
    const inner = callout('Inner')
    expect(outer.tagName).toBe('ASIDE')
    expect(inner.tagName).toBe('DETAILS')
    expect(outer).toContainElement(inner)
    expect((inner as HTMLDetailsElement).open).toBe(false)
    expect(within(inner).getByText('Inner body.')).toBeInTheDocument()
    expect(within(outer).getByText('Outer body.').closest('details')).toBeNull()
  })

  it('keeps formatting and [[links]] in a callout title, and the body out of it', async () => {
    const text = [
      '# Titles',
      '',
      '> [!tip] A **bold** title with [[Weekly plan]]',
      '> The body.',
      '',
      '> [!tip]- See [[progress#Goals|the goals]] first',
      '> Folded body.',
      '',
    ].join('\n')
    const { user, router } = await openNote('Titles.md', { text })

    const tip = callout('The body.')
    const title = tip.querySelector('[data-callout-title]')
    expect(title).toHaveTextContent('A bold title with Weekly plan')
    expect(title?.querySelector('strong')).toHaveTextContent('bold')
    expect(within(title as HTMLElement).getByRole('link', { name: 'Weekly plan' })).toHaveAttribute(
      'href',
      '/library/Weekly%20plan.md',
    )
    expect(title).not.toHaveTextContent('The body.')

    const folded = callout('Folded body.')
    const summary = folded.querySelector('summary')
    expect(summary).toHaveTextContent('See the goals first')
    await user.click(within(summary as HTMLElement).getByRole('link', { name: 'the goals' }))
    await expectUrl(router, '/library/progress.md')
  })

  it('folds "[!tip]-" with nothing under it into its title alone', async () => {
    await openNote('Bare.md', { text: '# Bare\n\n> [!tip]- Just a title\n\nAfter it.\n' })

    const bare = callout('Just a title')
    expect(bare.tagName).toBe('DETAILS')
    expect([...bare.children].map((child) => child.tagName)).toEqual(['SUMMARY'])
    expect(within(bare).queryByText('After it.')).not.toBeInTheDocument()
  })

  it.each([
    ['formatting ends the title line', '> [!tip] Use *this*\n> The body.', 'Use this'],
    ['the body starts with formatting', '> [!tip] Plain title\n> *The* body.', 'Plain title'],
    ['formatting inside the body', '> [!tip] Plain title\n> The *body*.', 'Plain title'],
    ['a hard break ends the title', '> [!tip] Broken  \n> The body.', 'Broken'],
    ['a backslash break ends the title', '> [!tip] Broken\\\n> The body.', 'Broken'],
  ])('ends the title at its line (%s)', async (_case, quote, title) => {
    await openNote('Lines.md', { text: `# Lines\n\n${quote}\n` })

    const [tip, ...more] = inBody('Lines', 'aside')
    expect(more).toEqual([])
    const [heading, body, ...rest] = [...(tip as HTMLElement).children]
    expect(rest).toEqual([])
    expect(heading).toHaveAttribute('data-callout-title')
    expect(heading?.textContent.trim()).toBe(title)
    expect(body?.textContent.trim()).toBe('The body.')
  })

  it('reads the callouts of a note written with CRLF line endings', async () => {
    const text = [
      '# Windows',
      '',
      '> [!tip]- Folded',
      '> Hidden until opened.',
      '',
      '> [!warning] Careful',
      '> Mind the gap.',
      '',
    ].join('\r\n')
    await openNote('Windows.md', { text })

    const folded = callout('Folded')
    expect(folded.tagName).toBe('DETAILS')
    expect(folded.querySelector('summary')?.textContent.trim()).toBe('Folded')
    expect(within(folded).getByText('Hidden until opened.').closest('summary')).toBeNull()
    expect(callout('Careful').tagName).toBe('ASIDE')
    expect(callout('Careful').querySelector('[data-callout-title]')?.textContent.trim()).toBe(
      'Careful',
    )
  })

  it('keeps a quote that starts with a list, a heading or formatting a plain quote', async () => {
    const text = [
      '# Quotes',
      '',
      '> - [!tip] in a list',
      '',
      '> ## [!tip] in a heading',
      '',
      '> *[!tip]* emphasised',
      '',
      'Not a quote: [!tip] here.',
      '',
    ].join('\n')
    await openNote('Quotes.md', { text })

    expect(inBody('Quotes', 'aside, details')).toEqual([])
    expect(inBody('Quotes', 'blockquote')).toHaveLength(3)
    expect(noteBody('Quotes')).toHaveTextContent('Not a quote: [!tip] here.')
  })
})

describe('Reading view: [[links]], more', () => {
  it('links [[links]] in headings, beside each other and before text', async () => {
    const text = [
      '# Hub',
      '',
      '## Plans: [[Weekly plan]]',
      '',
      '[[Weekly plan]][[progress]] and more.',
      '',
    ].join('\n')
    await openNote('Hub.md', { text })
    const hub = noteView('Hub')

    const heading = hub.getByRole('heading', { level: 2 })
    expect(within(heading).getByRole('link', { name: 'Weekly plan' })).toHaveAttribute(
      'href',
      '/library/Weekly%20plan.md',
    )
    const paragraph = noteBody('Hub').querySelector('p')
    const links = within(paragraph as HTMLElement).getAllByRole('link')
    expect(links.map((link) => link.getAttribute('href'))).toEqual([
      '/library/Weekly%20plan.md',
      '/library/progress.md',
    ])
    expect(paragraph).toHaveTextContent('Weekly planprogress and more.')
  })

  it('leaves [[ ]] and [[|alias]] as they are written', async () => {
    await openNote('Empty.md', { text: '# Empty\n\nNothing in [[ ]] or [[|alias]] here.\n' })

    expect(noteBody('Empty')).toHaveTextContent('Nothing in [[ ]] or [[|alias]] here.')
    expect(inBody('Empty', 'a, button')).toEqual([])
  })

  it("leaves a [[link]] in a normal link's text alone: one link, out of the app", async () => {
    await openNote('Nested links.md', {
      text: '# Nested links\n\n[see [[Weekly plan]]](https://example.com/)\n',
    })

    const [link, ...more] = inBody('Nested links', 'a')
    expect(more).toEqual([])
    expect(link).toHaveTextContent('see [[Weekly plan]]')
    expect(link).toHaveAttribute('href', 'https://example.com/')
  })

  it("leaves a [[link]] in a normal link's formatted text alone: no link inside a link", async () => {
    await openNote('Nested links.md', {
      text: '# Nested links\n\n[*see [[Weekly plan]]*](https://example.com/)\n',
    })

    expect(inBody('Nested links', 'a a')).toEqual([])
    expect(inBody('Nested links', 'a')).toHaveLength(1)
  })

  it('links [[#Heading]] to a heading of the same note, and scrolls to it', async () => {
    const scrolled = vi.spyOn(Element.prototype, 'scrollIntoView')
    const text = [
      '# Scrolling',
      '',
      'Jump to [[#Second part]] or [[#Second part|there]].',
      '',
      '## First part',
      '',
      'One.',
      '',
      '## Second part',
      '',
      'Two.',
      '',
    ].join('\n')
    const { user, router } = await openNote('Travel/Scrolling.md', { text })
    const view = noteView('Scrolling')

    expect(view.getByRole('link', { name: 'Second part' })).toHaveAttribute(
      'href',
      expect.stringMatching(/^\/library\/Travel\/Scrolling\.md#Second(%20| )part$/),
    )
    await user.click(view.getByRole('link', { name: 'there' }))

    const second = view.getByRole('heading', { name: 'Second part' })
    await waitFor(() => {
      expect(scrolled.mock.contexts).toContain(second)
    })
    expect(scrolled.mock.contexts).not.toContain(view.getByRole('heading', { name: 'First part' }))
    expect(router.history.location.pathname).toBe('/library/Travel/Scrolling.md')
  })

  const PROGRESS = [
    '# Progress',
    '',
    '## Goals',
    '',
    '- Order food at a restaurant',
    '',
    '## Metas en español',
    '',
    '- Pedir comida',
    '',
  ].join('\n')

  it('opens [[note#heading]] whose heading has spaces and accents, and scrolls to it', async () => {
    const scrolled = vi.spyOn(Element.prototype, 'scrollIntoView')
    const api = fakeApi()
    api.library.notes['progress.md'] = PROGRESS
    const { user, router } = await openNote('Weekly plan.md', {
      api,
      text: '# Weekly plan\n\nSee [[progress#Metas en español|mis metas]].\n',
    })

    await user.click(noteView('Weekly plan').getByRole('link', { name: 'mis metas' }))

    await expectUrl(router, '/library/progress.md')
    const metas = await noteView('Progress').findByRole('heading', { name: 'Metas en español' })
    await waitFor(() => {
      expect(scrolled.mock.contexts).toContain(metas)
    })
    expect(scrolled.mock.contexts).not.toContain(
      noteView('Progress').getByRole('heading', { name: 'Goals' }),
    )
  })

  it('scrolls to the heading named by an encoded hash in the URL', async () => {
    const scrolled = vi.spyOn(Element.prototype, 'scrollIntoView')
    const api = fakeApi()
    api.library.notes['progress.md'] = PROGRESS

    renderApp('/library/progress.md#Metas%20en%20espa%C3%B1ol', api)

    const metas = await screen.findByRole('heading', { name: 'Metas en español' })
    await waitFor(() => {
      expect(scrolled.mock.contexts).toContain(metas)
    })
  })

  it('shows a [[link]] as plain text while the tree is read, and creates nothing', async () => {
    const api = fakeApi()
    api.library.notes['Weekly plan.md'] =
      '# Weekly plan\n\n- Monday: [[Airport phrases]]\n- Friday: [[Restaurant words]]\n'
    const tree = holdAnswers(api, 'GET /v1/library/tree')
    const { user } = renderApp('/library/Weekly%20plan.md', api)
    await screen.findByRole('region', { name: 'Weekly plan' })
    const plan = noteView('Weekly plan')

    const pending = plan.getByText('Restaurant words')
    expect(pending.closest('a, button')).toBeNull()
    expect(plan.getByText('Airport phrases').closest('a, button')).toBeNull()
    await user.click(pending)
    expect(writes(api)).toEqual([])

    act(() => {
      tree.release()
    })

    expect(await plan.findByRole('link', { name: 'Airport phrases' })).toBeInTheDocument()
    expect(plan.getByRole('button', { name: 'Restaurant words' })).toHaveAttribute(
      'data-unresolved',
    )
    expect(writes(api)).toEqual([])
  })

  it("says why an unresolved link's note cannot be created, and stays on the note", async () => {
    const refusal = 'The learning folder could not be written: Read-only file system.'
    const api = fakeApi({
      writeFile: () => Response.json({ detail: refusal }, { status: 422 }),
    })
    const { user, router } = await openNote('Weekly plan.md', {
      api,
      text: '# Weekly plan\n\n- Friday: [[Restaurant words]]\n',
    })

    await user.click(noteView('Weekly plan').getByRole('button', { name: 'Restaurant words' }))

    expect(await noteView('Weekly plan').findByRole('alert')).toHaveTextContent(refusal)
    expect(router.history.location.pathname).toBe('/library/Weekly%20plan.md')
    expect(api.library.notes['Restaurant words.md']).toBeUndefined()
  })

  it('opens the note as it is when it was made meanwhile (the api answers 409)', async () => {
    const { user, router, api } = await openNote('Weekly plan.md', {
      text: '# Weekly plan\n\n- Friday: [[Restaurant words]]\n',
    })
    // Made in Obsidian after the tree was read: the link still looks unresolved.
    const made = '# Restaurant words\n\n- the bill\n'
    api.library.notes['Restaurant words.md'] = made

    await user.click(noteView('Weekly plan').getByRole('button', { name: 'Restaurant words' }))

    await expectUrl(router, '/library/Restaurant%20words.md')
    expect(router.state.location.search).toMatchObject({ mode: 'edit' })
    expect(writes(api)).toEqual([
      { path: 'Restaurant words.md', text: expect.any(String) as string, version: null },
    ])
    expect(api.library.notes['Restaurant words.md']).toBe(made)
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  it('creates the note of an unresolved [[Folder/Note]] in that folder', async () => {
    const { user, router, api } = await openNote('Weekly plan.md', {
      text: '# Weekly plan\n\n- Friday: [[Travel/Restaurant words|food]]\n',
    })

    await user.click(noteView('Weekly plan').getByRole('button', { name: 'food' }))

    await waitFor(() => {
      expect(writes(api)).toEqual([
        { path: 'Travel/Restaurant words.md', text: expect.any(String) as string, version: null },
      ])
    })
    await expectUrl(router, '/library/Travel/Restaurant%20words.md')
    expect(router.state.location.search).toMatchObject({ mode: 'edit' })
  })
})

describe('Reading view: relative links, more', () => {
  const LINKS = [
    '# Links',
    '',
    '[with a query](Weekly%20plan.md?raw=1), [at a heading](progress.md#Goals),',
    '[from here](./Travel/Airport%20phrases.md), [the odd one](guides/Gu%C3%ADa%20%232%20100%25%3F.md)',
    'and [a bare percent](100%.md).',
    '',
  ].join('\n')

  it('links a query, a heading, "./", an encoded name and a bare "%" from a note at the root', async () => {
    await openNote('Links.md', { text: LINKS })
    const links = noteView('Links')

    expect(links.getByRole('link', { name: 'with a query' })).toHaveAttribute(
      'href',
      '/library/Weekly%20plan.md',
    )
    expect(links.getByRole('link', { name: 'at a heading' })).toHaveAttribute(
      'href',
      '/library/progress.md#Goals',
    )
    expect(links.getByRole('link', { name: 'from here' })).toHaveAttribute(
      'href',
      '/library/Travel/Airport%20phrases.md',
    )
    expect(links.getByRole('link', { name: 'the odd one' })).toHaveAttribute('href', ODD_NOTE_URL)
    expect(links.getByRole('link', { name: 'a bare percent' })).toHaveAttribute(
      'href',
      '/library/100%25.md',
    )
  })

  it('opens a relative link at its heading, and scrolls to it', async () => {
    const scrolled = vi.spyOn(Element.prototype, 'scrollIntoView')
    const { user, router } = await openNote('Links.md', { text: LINKS })

    await user.click(noteView('Links').getByRole('link', { name: 'at a heading' }))

    await expectUrl(router, '/library/progress.md')
    const goals = await noteView('Progress').findByRole('heading', { name: 'Goals' })
    await waitFor(() => {
      expect(scrolled.mock.contexts).toContain(goals)
    })
  })

  it('opens the odd note through a relative link', async () => {
    const { user, router } = await openNote('Links.md', { text: LINKS })

    await user.click(noteView('Links').getByRole('link', { name: 'the odd one' }))

    await expectUrl(router, ODD_NOTE_URL)
    expect(await screen.findByRole('region', { name: 'Guía número 2' })).toBeInTheDocument()
  })

  it('shows a relative link that climbs out with encoded slashes as its text', async () => {
    await openNote('Travel/Out.md', { text: '# Out\n\nSee [outside](..%2F..%2Foutside.md).\n' })

    expect(noteBody('Out')).toHaveTextContent('See outside.')
    expect(noteView('Out').queryByRole('link', { name: 'outside' })).not.toBeInTheDocument()
  })
})

describe('Reading view: task checkboxes, more', () => {
  it('ticks a task of an ordered list', async () => {
    const text = '# Trip\n\n1. [ ] Book the hotel\n2. [x] Pack\n3) [ ] Leave\n'
    const { user, api, file } = await openNote('Trip.md', { text })

    await user.click(noteView('Trip').getByRole('checkbox', { name: 'Leave' }))

    await waitFor(() => {
      expect(writes(api)).toEqual([
        {
          path: 'Trip.md',
          text: text.replace('3) [ ] Leave', '3) [x] Leave'),
          version: file.version,
        },
      ])
    })
  })

  // GFM makes both a task (any whitespace in the box; the box may open the item's first line
  // after its marker), and the page shows each as a checkbox: ticking it must write "[x]".
  it.each([
    ['a tab in its box', '- [\t] Passport\n', '- [x] Passport\n'],
    ['its box on the line after its marker', '-\n  [ ] Passport\n', '-\n  [x] Passport\n'],
  ])('ticks a task written with %s', async (_, task, ticked) => {
    const PACKING = 'Travel/Packing list.md'
    const { user, api, file } = await openNote(PACKING, { text: `# Packing list\n\n${task}` })
    const passport = () => noteView('Packing list').getByRole('checkbox', { name: 'Passport' })
    expect(passport()).not.toBeChecked()

    await user.click(passport())

    await waitFor(() => {
      expect(writes(api)).toEqual([
        { path: PACKING, text: `# Packing list\n\n${ticked}`, version: file.version },
      ])
    })
    await waitFor(() => {
      expect(passport()).toBeChecked()
    })
  })

  it('ticks a nested task alone; each checkbox is named by its own words', async () => {
    const text = [
      '# Papers',
      '',
      '- [ ] Documents',
      '  - [ ] Passport',
      '  - [x] Visa',
      '- [ ] Clothes',
      '',
    ].join('\n')
    const { user, api } = await openNote('Papers.md', { text })
    const papers = noteView('Papers')

    expect(
      papers.getAllByRole('checkbox').map((box) => box.getAttribute('aria-label') ?? ''),
    ).toEqual(['Documents', 'Passport', 'Visa', 'Clothes'])
    expect(papers.getByRole('checkbox', { name: 'Visa' })).toBeChecked()

    await user.click(papers.getByRole('checkbox', { name: 'Passport' }))
    await waitFor(() => {
      expect(api.library.notes['Papers.md']).toBe(text.replace('- [ ] Passport', '- [x] Passport'))
    })
    await waitFor(() => {
      expect(papers.getByRole('checkbox', { name: 'Passport' })).toBeChecked()
    })

    await user.click(papers.getByRole('checkbox', { name: 'Documents' }))
    await waitFor(() => {
      expect(api.library.notes['Papers.md']).toBe(
        text
          .replace('- [ ] Passport', '- [x] Passport')
          .replace('- [ ] Documents', '- [x] Documents'),
      )
    })
  })

  it('ticks tasks in a quote and in a callout', async () => {
    const text = [
      '# Today',
      '',
      '> - [ ] Quoted task',
      '',
      '> [!todo] Today',
      '> - [ ] Callout task',
      '> - [x] Done in the callout',
      '',
    ].join('\n')
    const { user, api } = await openNote('Today.md', { text })
    const today = noteView('Today')

    await user.click(today.getByRole('checkbox', { name: 'Callout task' }))
    const once = text.replace('> - [ ] Callout task', '> - [x] Callout task')
    await waitFor(() => {
      expect(api.library.notes['Today.md']).toBe(once)
    })

    await waitFor(() => {
      expect(today.getByRole('checkbox', { name: 'Callout task' })).toBeChecked()
    })
    await user.click(today.getByRole('checkbox', { name: 'Quoted task' }))
    await waitFor(() => {
      expect(api.library.notes['Today.md']).toBe(
        once.replace('> - [ ] Quoted task', '> - [x] Quoted task'),
      )
    })
  })

  it('ticks a task of a note written with CRLF, keeping its line endings', async () => {
    const text = [
      '---',
      'title: Errands',
      'tags: [home]',
      '---',
      '# Errands',
      '',
      '- [ ] Bank',
      '- [ ] Post office',
      '- [x] Pharmacy',
      '',
    ].join('\r\n')
    const { user, api, file } = await openNote('Errands.md', { text })

    await user.click(noteView('Errands').getByRole('checkbox', { name: 'Post office' }))

    await waitFor(() => {
      expect(writes(api)).toEqual([
        {
          path: 'Errands.md',
          text: text.replace('- [ ] Post office', '- [x] Post office'),
          version: file.version,
        },
      ])
    })
  })

  it('ticks the second of two identical tasks after a long front matter with emoji', async () => {
    const TITLE = 'Viaje a Perú 🧳✈️'
    const text = [
      '---',
      `title: ${TITLE}`,
      'flags: [🇵🇪, 🇪🇸]',
      "mood: '😀😀😀'",
      'script: "𝒻𝒶𝓃𝒸𝓎 ünïcödé"',
      'notes: |',
      '  Línea con 👩‍👩‍👧 una familia',
      '  y otra 🏔️',
      '---',
      '',
      '## Llamadas 📞',
      '',
      '- [ ] Call mum 📞',
      '- [ ] Call mum 📞',
      '',
    ].join('\n')
    const { user, api } = await openNote('Viaje.md', { text })

    await user.click(
      noteView(TITLE).getAllByRole('checkbox', { name: 'Call mum 📞' })[1] as HTMLElement,
    )

    const at = text.lastIndexOf('- [ ] Call mum')
    await waitFor(() => {
      expect(api.library.notes['Viaje.md']).toBe(`${text.slice(0, at)}- [x]${text.slice(at + 5)}`)
    })
  })

  it('ticks a task that shows nothing but a picture without a description', async () => {
    const text = '# Pictures\n\n- [ ] ![](https://tracker.example/passport.png)\n'
    const { user, api } = await openNote('Pictures.md', { text })
    const box = noteView('Pictures').getByRole('checkbox')
    expect(box).not.toHaveAttribute('aria-label', '')

    await user.click(box)

    await waitFor(() => {
      expect(api.library.notes['Pictures.md']).toBe(text.replace('- [ ]', '- [x]'))
    })
  })

  it("names a task's checkbox by the description of the picture it shows", async () => {
    await openNote('Pictures.md', {
      text: '# Pictures\n\n- [ ] ![passport photo](https://tracker.example/passport.png)\n',
    })

    expect(noteBody('Pictures')).toHaveTextContent('passport photo')
    expect(noteView('Pictures').getByRole('checkbox')).toHaveAccessibleName('passport photo')
  })

  it('sends one write at a time: a click while a tick is saving does nothing', async () => {
    const PACKING = 'Travel/Packing list.md'
    const text = '# Packing list\n\n- [ ] Passport\n- [ ] Tickets\n'
    const api = fakeApi()
    const { user } = await openNote(PACKING, { api, text })
    const saving = holdAnswers(api, WRITE_ROUTE)
    const passport = () => noteView('Packing list').getByRole('checkbox', { name: 'Passport' })

    await user.click(passport())
    await waitFor(() => {
      expect(saving.held()).toBe(1)
    })
    expect(passport()).toHaveAttribute('aria-disabled', 'true')
    await user.click(passport())
    await user.click(noteView('Packing list').getByRole('checkbox', { name: 'Tickets' }))

    expect(writes(api)).toHaveLength(1)
    act(() => {
      saving.release()
    })
    await waitFor(() => {
      expect(passport()).toBeChecked()
    })
    expect(passport()).not.toHaveAttribute('aria-disabled')
    expect(writes(api)).toHaveLength(1)
    expect(api.library.notes[PACKING]).toBe('# Packing list\n\n- [x] Passport\n- [ ] Tickets\n')
  })

  it('says what the api said when a tick cannot be saved, and the box stays as it was', async () => {
    const refusal = 'The learning folder could not be written: Permission denied.'
    const api = fakeApi({ writeFile: () => Response.json({ detail: refusal }, { status: 422 }) })
    const text = '# Packing list\n\n- [ ] Passport\n'
    const { user } = await openNote('Travel/Packing list.md', { api, text })
    const passport = () => noteView('Packing list').getByRole('checkbox', { name: 'Passport' })

    await user.click(passport())

    expect(await noteView('Packing list').findByRole('alert')).toHaveTextContent(refusal)
    expect(screen.queryByText(CHANGED)).not.toBeInTheDocument()
    expect(passport()).not.toBeChecked()
    expect(api.library.notes['Travel/Packing list.md']).toBe(text)
  })
})

describe('Reading view: verdicts, more', () => {
  it('leaves a "✓" in a plain paragraph, or on an item\'s first line, as text', async () => {
    const text = '# Marks\n\n✓ Not under an item.\n\n- ✓ On the first line\n'
    await openNote('Marks.md', { text })

    expect(verdicts(noteRegion('Marks'))).toEqual([])
    expect(noteBody('Marks')).toHaveTextContent('✓ Not under an item.')
    expect(noteBody('Marks')).toHaveTextContent('✓ On the first line')
    expect(noteBody('Marks')).not.toHaveTextContent('Right')
  })

  it('puts a verdict on its own line after an item that ends in formatting', async () => {
    const text = [
      '# Marks',
      '',
      '1. Yesterday I *went* to the *cinema*',
      '   ✓',
      '   Well done.',
      '2. A first line',
      '   and a second line',
      '',
    ].join('\n')
    await openNote('Marks.md', { text })

    const [right, ...more] = verdicts(noteRegion('Marks'))
    expect(more).toEqual([])
    expect(right).toHaveAttribute('data-verdict', 'right')
    expect(right?.previousElementSibling?.tagName).toBe('BR')
    const item = right?.closest('li')
    expect(item).toHaveTextContent('Yesterday I went to the cinema')
    expect(item).toHaveTextContent('Well done.')
    expect(noteBody('Marks')).toHaveTextContent('A first line and a second line')
  })

  it("keeps a wrong verdict's reason whole, formatting included", async () => {
    const text = [
      '# Marks',
      '',
      '1. I need to got on (get up) early tomorrow.',
      '   ✗ get up: *Get up* means to leave your bed.',
      '',
    ].join('\n')
    await openNote('Marks.md', { text })

    const [wrong] = verdicts(noteRegion('Marks'))
    expect(wrong).toHaveAttribute('data-verdict', 'wrong')
    expect(wrong).toHaveTextContent('get up: Get up means to leave your bed.')
  })
})

describe('Reading view: verdicts after a hard break', () => {
  // An item's line ended with two spaces or a backslash (a hard break, which Obsidian keeps),
  // then the note-taker's verdict written under it, as in an exercise file.
  const MARKS = 'exercises/marks.md'
  const TITLE = 'Marks'
  const open = (lines: readonly string[]) =>
    openNote(MARKS, { text: exerciseNote(TITLE, ['## Set 1 · 2026-12-02', '', ...lines]) })

  /**
   * The list items of the note as the learner reads them: each line break as "|", each verdict
   * as `<right: …>` or `<wrong: …>` with its text, whitespace collapsed.
   */
  const shownItems = () =>
    noteView(TITLE)
      .getAllByRole('listitem')
      .filter((item) => !item.closest('nav')) // the breadcrumb's are the page's
      .map((item) => {
        const copy = item.cloneNode(true) as HTMLElement
        for (const verdict of copy.querySelectorAll<HTMLElement>('[data-verdict]')) {
          verdict.replaceWith(
            `<${verdict.dataset['verdict'] ?? ''}: ${verdict.textContent.replace(/\s+/g, ' ').trim()}>`,
          )
        }
        for (const lineBreak of copy.querySelectorAll('br')) lineBreak.replaceWith(' | ')
        return copy.textContent.replace(/\s+/g, ' ').trim()
      })

  it('puts a verdict after a hard break on one line of its own, after one break, not two', async () => {
    await open([
      '1. Yesterday I went (go) to the cinema.  ',
      '   ✓',
      '2. I need to got on (get up) early tomorrow.\\',
      '   ✗ get up: *Get up* means to leave your bed.',
    ])

    expect(verdicts(noteRegion(TITLE))).toHaveLength(2)
    expect(shownItems()).toEqual([
      'Yesterday I went (go) to the cinema. | <right: ✓ Right>',
      'I need to got on (get up) early tomorrow. | <wrong: ✗ Wrong. Expected get up: Get up means to leave your bed.>',
    ])
  })

  it('keeps a line after a hard break that is no verdict, and the break, with or without a verdict under it', async () => {
    await open([
      '1. Yesterday I went (go) to the cinema.  ',
      '   I saw a film there.',
      '   ✓',
      '2. Ayer fui al cine.\\',
      '   Vi una película.',
    ])

    expect(verdicts(noteRegion(TITLE))).toHaveLength(1)
    expect(shownItems()).toEqual([
      'Yesterday I went (go) to the cinema. | I saw a film there. | <right: ✓ Right>',
      'Ayer fui al cine. | Vi una película.',
    ])
  })

  it("ends a verdict at the hard break after it: the next line is the item's again", async () => {
    await open([
      '1. I need to got on (get up) early tomorrow.  ',
      '   ✗ get up: *Get up* means to leave your bed.  ',
      '   Try again tomorrow.',
      '2. Yesterday I went (go) to the cinema.',
      '   ✓\\',
      '   Well done.',
    ])

    expect(verdicts(noteRegion(TITLE))).toHaveLength(2)
    expect(shownItems()).toEqual([
      'I need to got on (get up) early tomorrow. | <wrong: ✗ Wrong. Expected get up: Get up means to leave your bed.> | Try again tomorrow.',
      'Yesterday I went (go) to the cinema. | <right: ✓ Right> | Well done.',
    ])
  })

  it('takes a "✓" after formatting that starts a line for text, not for a verdict', async () => {
    await open([
      '1. Yesterday I went (go) to the cinema.  ',
      '   **Note:** ✓ marks a right answer.',
      '2. Ayer fui al cine.  ',
      '   *Nota:* ✗ marca un error.',
      '   ✓',
    ])

    expect(verdicts(noteRegion(TITLE))).toHaveLength(1)
    expect(shownItems()).toEqual([
      'Yesterday I went (go) to the cinema. | Note: ✓ marks a right answer.',
      'Ayer fui al cine. | Nota: ✗ marca un error. | <right: ✓ Right>',
    ])
  })
})

describe('Reading view: properties, more', () => {
  it('shows booleans, nothing, nested lists and mappings, and an empty list', async () => {
    const api = withFile(fakeApi(), 'Weekly plan.md', (file) => ({
      ...file,
      properties: {
        done: true,
        draft: false,
        due: null,
        matrix: [[1, 2], [3]],
        people: [{ name: 'Ana', level: 'B1' }],
        meta: { tags: ['a', 'b'], none: null },
        empty: [],
      },
    }))
    await openNote('Weekly plan.md', { api })
    const plan = noteView('Weekly plan')
    const terms = plan.getAllByRole('term').map((term) => term.textContent.trim())
    const values = plan.getAllByRole('definition')
    const value = (key: string) => {
      const found = values[terms.indexOf(key)]
      if (!found) throw new Error(`No value for ${key}`)
      return found
    }
    const chips = (key: string) =>
      within(value(key))
        .queryAllByRole('listitem')
        .map((chip) => chip.textContent)

    expect(terms).toEqual(['done', 'draft', 'due', 'matrix', 'people', 'meta', 'empty'])
    expect(value('done')).toHaveTextContent(/^true$/)
    expect(value('draft')).toHaveTextContent(/^false$/)
    expect(value('due')).toHaveTextContent(/^—$/)
    expect(chips('matrix')).toEqual(['1, 2', '3'])
    expect(chips('people')).toEqual(['name: Ana, level: B1'])
    expect(value('meta')).toHaveTextContent(/^tags: a, b, none: —$/)
    expect(chips('empty')).toEqual([])
  })
})

describe('Reading view: links in the desktop app', () => {
  it.each([
    ['the BBC', 'https://www.bbc.co.uk/learningenglish'],
    ['my tutor', 'mailto:tutor@example.com'],
  ])('opens %s through the system opener, not a new tab', async (name, url) => {
    const text = `# Out\n\nListen on [the BBC](https://www.bbc.co.uk/learningenglish) or mail [my tutor](mailto:tutor@example.com).\n`
    const { router } = await openNote('Out.md', { text })
    vi.mocked(isTauri).mockReturnValue(true)

    expect(fireEvent.click(noteView('Out').getByRole('link', { name }))).toBe(false)

    expect(openUrl).toHaveBeenCalledTimes(1)
    expect(openUrl).toHaveBeenCalledWith(url)
    expect(browserOpen).not.toHaveBeenCalled()
    expect(router.history.location.pathname).toBe('/library/Out.md')
  })
})

describe('Reading view: one note after another', () => {
  it("does not carry a note's failed tick to the next note opened", async () => {
    const refusal = 'The learning folder could not be written: Permission denied.'
    const api = fakeApi({ writeFile: () => Response.json({ detail: refusal }, { status: 422 }) })
    // Read once before: the note shows at once from what the app keeps.
    const { user } = await openNote('progress.md', { api })
    await clickEntry(user, 'Weekly plan')
    api.library.notes['Weekly plan.md'] = '# Weekly plan\n\n- [ ] Monday: phrasal verbs\n'
    await screen.findByRole('region', { name: 'Weekly plan' })
    await clickEntry(user, 'progress')
    await clickEntry(user, 'Weekly plan')
    const box = await noteView('Weekly plan').findByRole('checkbox', {
      name: 'Monday: phrasal verbs',
    })

    await user.click(box)
    expect(await noteView('Weekly plan').findByRole('alert')).toHaveTextContent(refusal)
    await clickEntry(user, 'progress')

    await screen.findByRole('region', { name: 'Progress' })
    expect(noteView('Progress').getByText('Order food at a restaurant')).toBeInTheDocument()
    expect(screen.queryByText(refusal)).not.toBeInTheDocument()
  })
})
