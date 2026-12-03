import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it, vi } from 'vitest'

import { ODD_NOTE_URL, fakeApi, type FakeApi } from '@/test/fake-api'
import {
  expectBefore,
  expectUrl,
  filesColumn,
  findTree,
  focusEntry,
  openLibrary,
  searchBox,
  treeItem,
} from '@/test/library'
import { setViewportWidth } from '@/test/match-media'
import { renderApp } from '@/test/render-app'

import { libraryHref } from './use-library'

/** The pause after the last keystroke before searching (the plan: 250 ms). */
const DEBOUNCE_MS = 250
const PHONE_WIDTH = 390

/** An api that keeps every `q` the UI searched for, in order. */
function recordingQueries() {
  const queries: string[] = []
  const api = fakeApi({
    search: (request) => {
      queries.push(new URL(request.url).searchParams.get('q') ?? '')
      return undefined
    },
  })
  return { api, queries }
}

/** The library with `q` typed in the search field, once its results are listed. */
async function searchFor(q: string, api: FakeApi = fakeApi()) {
  const view = await openLibrary('/library', api)
  await view.user.type(searchBox(), q)
  const listbox = await screen.findByRole('listbox')
  const options = await within(listbox).findAllByRole('option')
  return { ...view, listbox, options }
}

/** The option for the note titled `title`. */
const optionFor = (options: HTMLElement[], title: string) => {
  const found = options.find((option) => option.textContent.includes(title))
  if (!found) throw new Error(`No result titled "${title}"`)
  return found
}

/** The text of every `<mark>` inside `element`, in order. */
const marks = (element: HTMLElement) =>
  [...element.querySelectorAll('mark')].map((mark) => mark.textContent)

describe('Search: the field', () => {
  it('sits above the tree in the Files column', async () => {
    const { tree } = await openLibrary()

    expectBefore(searchBox(filesColumn()), tree)
    expect(searchBox()).toHaveValue('')
  })

  it("sits above the tree in the phone's drawer too", async () => {
    setViewportWidth(PHONE_WIDTH)
    const { user } = renderApp('/library')
    await user.click(await screen.findByRole('button', { name: 'Files' }))

    const drawer = within(await screen.findByRole('dialog', { name: 'Files' }))
    const tree = await findTree(drawer)

    expectBefore(searchBox(drawer), tree)
  })

  it('is focused by Ctrl+K or Cmd+K from anywhere in the library, the tree included', async () => {
    const { user } = await openLibrary(libraryHref('progress.md'))

    await user.keyboard('{Control>}k{/Control}')
    expect(searchBox()).toHaveFocus()

    // From an entry of the tree, which keeps its own keys (arrows, Home, End, Enter).
    focusEntry('guides')
    await user.keyboard('{Meta>}k{/Meta}')
    expect(searchBox()).toHaveFocus()
  })

  it('keeps Ctrl+K from the browser (its own search bar)', async () => {
    await openLibrary()

    expect(fireEvent.keyDown(document.body, { key: 'k', ctrlKey: true })).toBe(false)
    expect(searchBox()).toHaveFocus()
  })

  it('is cleared by Esc, and the tree comes back', async () => {
    const { user } = await searchFor('went')
    expect(screen.queryByRole('tree')).not.toBeInTheDocument()

    await user.keyboard('{Escape}')

    expect(searchBox()).toHaveValue('')
    await findTree()
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument()
  })
})

describe('Search: when it asks the api', () => {
  it('searches once the learner pauses (250 ms), not on every keystroke', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const { api, queries } = recordingQueries()
      await openLibrary('/library', api)
      const user = userEvent.setup({ delay: null })
      await user.click(searchBox())

      await user.keyboard('wen')
      expect(queries).toEqual([])
      await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS - 100))
      expect(queries).toEqual([])

      // Another keystroke before the pause is over starts the wait again.
      await user.keyboard('t')
      await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS - 100))
      expect(queries).toEqual([])

      await act(() => vi.advanceTimersByTimeAsync(100))
      await waitFor(
        () => {
          expect(queries).toEqual(['went'])
        },
        { timeout: 200 },
      )
      expect(await screen.findByRole('listbox')).toBeInTheDocument()
    } finally {
      vi.useRealTimers()
    }
  })

  it('starts at 2 characters, spaces aside', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const { api, queries } = recordingQueries()
      await openLibrary('/library', api)
      const user = userEvent.setup({ delay: null })
      await user.click(searchBox())

      await user.keyboard(' w ')
      await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS * 4))
      expect(queries).toEqual([])
      expect(screen.queryByRole('listbox')).not.toBeInTheDocument()

      await user.clear(searchBox())
      await user.keyboard('we')
      await act(() => vi.advanceTimersByTimeAsync(DEBOUNCE_MS * 2))
      await waitFor(() => {
        expect(queries).toEqual(['we'])
      })
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('Search: the results', () => {
  it('replace the tree with a list: name matches first, each with its title and path', async () => {
    const { options } = await searchFor('past simple')

    expect(screen.queryByRole('tree')).not.toBeInTheDocument()
    expect(options).toHaveLength(3)
    const [exercises, guide, odd] = options as [HTMLElement, HTMLElement, HTMLElement]
    expect(exercises).toHaveTextContent('Past simple: irregular verbs')
    expect(exercises).toHaveTextContent(/exercises\/past-simple-irregular(\.md)?/)
    expect(guide).toHaveTextContent('The past simple')
    expect(guide).toHaveTextContent(/guides\/grammar\/past-simple(\.md)?/)
    // Found in its text only: it comes last.
    expect(odd).toHaveTextContent('Guía número 2')
    expect(odd).toHaveTextContent(/guides\/Guía #2 100%\?(\.md)?/)
  })

  it('show each snippet with the match marked and the text around it', async () => {
    const { options } = await searchFor('went')

    const guide = optionFor(options, 'The past simple')
    expect(marks(guide)).toEqual(['went'])
    expect(guide).toHaveTextContent(
      'Use it for finished actions: "I went to the cinema yesterday."',
    )

    // Found by its text, not its name: only the snippet is marked, not the title.
    const odd = optionFor(options, 'Guía número 2')
    expect(marks(odd)).toEqual(['went'])
    expect(odd).toHaveTextContent('the past simple of "go" is "went"')
  })

  it('mark the title of a note found by its name, ignoring case', async () => {
    const api = fakeApi()
    api.library.notes['Travel/Hotel booking.md'] = 'Call them before noon.\n'

    const { options } = await searchFor('HOTEL', api)

    expect(options).toHaveLength(1)
    const [hotel] = options as [HTMLElement]
    expect(hotel).toHaveTextContent('Hotel booking')
    expect(hotel).toHaveTextContent(/Travel\/Hotel booking(\.md)?/)
    expect(marks(hotel)).toEqual(['Hotel'])
  })

  it('show every snippet the api sends (2 at most)', async () => {
    const api = fakeApi()
    api.library.notes['Diary.md'] =
      `I went out. ${'x'.repeat(200)} We went in. ${'y'.repeat(200)} They went away.\n`

    const { options } = await searchFor('went', api)

    const diary = optionFor(options, 'Diary')
    expect(marks(diary)).toEqual(['went', 'went'])
    expect(diary).toHaveTextContent('I went out.')
    expect(diary).toHaveTextContent('We went in.')
    expect(diary).not.toHaveTextContent('They went away.')
  })

  it("show a note's text as text, never as markup", async () => {
    const api = fakeApi()
    api.library.notes['Tricks.md'] =
      'I went <img src=x onerror="alert(1)"> and <script>alert(2)</script>\n'

    const { listbox, options } = await searchFor('went', api)

    const tricks = optionFor(options, 'Tricks')
    expect(tricks).toHaveTextContent('<img src=x onerror="alert(1)">')
    expect(listbox.querySelector('img, script')).toBeNull()
  })

  it('open the first result with Enter', async () => {
    const { user, router } = await searchFor('went')
    expect(searchBox()).toHaveFocus()

    await user.keyboard('{Enter}')

    // `ODD_NOTE` holds "went" and is listed first.
    await expectUrl(router, ODD_NOTE_URL)
  })

  it('open a result with a click', async () => {
    const { user, router, options } = await searchFor('went')

    await user.click(optionFor(options, 'The past simple'))

    await expectUrl(router, '/library/guides/grammar/past-simple.md')
  })

  it('say so when nothing matches', async () => {
    const { user } = await openLibrary()

    await user.type(searchBox(), 'zebra')

    const said = await filesColumn().findByText(/nothing|no (notes?|results?|matches)/i)
    expect(said).toBeVisible()
    expect(screen.queryAllByRole('option')).toEqual([])
    expect(screen.queryByRole('tree')).not.toBeInTheDocument()
  })
})

describe('Search: Ctrl+K and Esc', () => {
  it('selects what the field holds on Ctrl+K, so typing starts a new search', async () => {
    const { user } = await searchFor('went')
    await user.click(filesColumn().getByRole('button', { name: 'New folder' }))
    await user.keyboard('{Escape}')
    expect(searchBox()).not.toHaveFocus()

    await user.keyboard('{Control>}k{/Control}')

    const field = searchBox() as HTMLInputElement
    expect(field).toHaveFocus()
    expect([field.selectionStart, field.selectionEnd]).toEqual([0, 'went'.length])
    await user.keyboard('past')
    expect(field).toHaveValue('past')
  })

  it.each([
    ['Ctrl+Shift+K', { ctrlKey: true, shiftKey: true }],
    ['Ctrl+Alt+K', { ctrlKey: true, altKey: true }],
    ['K alone', {}],
  ])('leaves %s to the browser', async (_case, modifiers) => {
    await openLibrary()
    focusEntry('guides')

    expect(fireEvent.keyDown(treeItem('guides'), { key: 'k', ...modifiers })).toBe(true)
    expect(treeItem('guides')).toHaveFocus()
  })

  it('takes Ctrl+K with Caps Lock on (a capital K)', async () => {
    await openLibrary()
    focusEntry('guides')

    expect(fireEvent.keyDown(treeItem('guides'), { key: 'K', ctrlKey: true })).toBe(false)
    expect(searchBox()).toHaveFocus()
  })

  it('leaves Esc on an empty field to the page', async () => {
    await openLibrary()
    act(() => {
      searchBox().focus()
    })

    expect(fireEvent.keyDown(searchBox(), { key: 'Escape' })).toBe(true)
    expect(searchBox()).toHaveValue('')
  })

  it('keeps Esc from the page while it clears the field', async () => {
    const { user } = await openLibrary()
    await user.type(searchBox(), 'went')

    expect(fireEvent.keyDown(searchBox(), { key: 'Escape' })).toBe(false)
    expect(searchBox()).toHaveValue('')
  })
})
