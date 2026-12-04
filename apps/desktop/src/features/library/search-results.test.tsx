import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { ODD_NOTE_URL, fakeApi, pending, type FakeApi } from '@/test/fake-api'
import { expectUrl, filesColumn, findTree, openLibrary, searchBox } from '@/test/library'

import { libraryHref } from './use-library'

const SEARCH = 'GET /v1/library/search'
/** How long a search's results stay fresh before a return to the window reads them again. */
const STALE_MS = 30_000

/** The library with `q` typed in the search field, once its results are listed. */
async function searchFor(q: string, api: FakeApi = fakeApi()) {
  const view = await openLibrary('/library', api)
  await view.user.type(searchBox(), q)
  const listbox = await screen.findByRole('listbox', { name: 'Search results' })
  const options = await within(listbox).findAllByRole('option')
  return { ...view, listbox, options }
}

/** The title of each option marked active (`aria-selected`), in order. */
const selected = (listbox: HTMLElement) =>
  within(listbox)
    .getAllByRole('option', { selected: true })
    .map((option) => option.firstElementChild?.textContent)

/** The text of every `<mark>` inside `element`, in order. */
const marks = (element: Element) =>
  [...element.querySelectorAll('mark')].map((mark) => mark.textContent)

/** A result's parts, as shown: its title, its path, then its snippets. */
const parts = (option: HTMLElement) => [...option.children] as HTMLElement[]

const optionFor = (options: HTMLElement[], title: string) => {
  const found = options.find((option) => option.firstElementChild?.textContent === title)
  if (!found) throw new Error(`No result titled "${title}"`)
  return found
}

describe('Search results: the keyboard', () => {
  // "past simple": the exercises and the guide by their names, then the odd note by its text.
  const TITLES = ['Past simple: irregular verbs', 'The past simple', 'Guía número 2'] as const

  it('goes from the field into the results with Down, the first one active', async () => {
    const { user, listbox, options } = await searchFor('past simple')

    await user.keyboard('{ArrowDown}')

    expect(listbox).toHaveFocus()
    expect(selected(listbox)).toEqual([TITLES[0]])
    expect(listbox).toHaveAttribute('aria-activedescendant', options[0]?.id)
  })

  it('moves the active result with Up, Down, Home and End, never past either end', async () => {
    const { user, listbox, options } = await searchFor('past simple')
    await user.keyboard('{ArrowDown}')

    await user.keyboard('{ArrowDown}')
    expect(selected(listbox)).toEqual([TITLES[1]])
    expect(listbox).toHaveAttribute('aria-activedescendant', options[1]?.id)

    await user.keyboard('{ArrowDown}{ArrowDown}')
    expect(selected(listbox)).toEqual([TITLES[2]])

    await user.keyboard('{ArrowUp}')
    expect(selected(listbox)).toEqual([TITLES[1]])

    await user.keyboard('{Home}')
    expect(selected(listbox)).toEqual([TITLES[0]])

    await user.keyboard('{End}')
    expect(selected(listbox)).toEqual([TITLES[2]])
    expect(listbox).toHaveAttribute('aria-activedescendant', options[2]?.id)
    expect(listbox).toHaveFocus()
  })

  it('keeps the page from scrolling on the keys it moves with', async () => {
    const { user, listbox } = await searchFor('past simple')
    await user.keyboard('{ArrowDown}{ArrowDown}')

    for (const key of ['ArrowDown', 'ArrowUp', 'Home', 'End']) {
      expect(fireEvent.keyDown(listbox, { key })).toBe(false)
    }
    // Not its keys: Tab leaves the list as usual.
    expect(fireEvent.keyDown(listbox, { key: 'Tab' })).toBe(true)
  })

  it('opens the active result with Enter', async () => {
    const { user, router } = await searchFor('past simple')

    await user.keyboard('{ArrowDown}{ArrowDown}{Enter}')

    await expectUrl(router, '/library/guides/grammar/past-simple.md')
  })

  it('opens the last result with End and Enter', async () => {
    const { user, router } = await searchFor('past simple')

    await user.keyboard('{ArrowDown}{End}{Enter}')

    await expectUrl(router, ODD_NOTE_URL)
  })

  it('goes back to the field with Up from the first result', async () => {
    const { user, listbox } = await searchFor('past simple')
    await user.keyboard('{ArrowDown}{ArrowDown}{ArrowUp}')
    expect(listbox).toHaveFocus()

    await user.keyboard('{ArrowUp}')

    expect(searchBox()).toHaveFocus()
    expect(searchBox()).toHaveValue('past simple')
    expect(selected(listbox)).toEqual([TITLES[0]])
  })

  it('starts again from the first result once the text changes', async () => {
    const { user, listbox } = await searchFor('past simple')
    await user.keyboard('{ArrowDown}{ArrowDown}')
    expect(selected(listbox)).toEqual([TITLES[1]])

    await user.click(searchBox())
    await user.keyboard(
      '{Backspace}{Backspace}{Backspace}{Backspace}{Backspace}{Backspace}{Backspace}',
    )
    expect(searchBox()).toHaveValue('past')

    await waitFor(() => {
      expect(selected(screen.getByRole('listbox'))).toEqual([TITLES[0]])
    })
  })

  it('does nothing with Enter on the field below 2 characters, even with results shown before', async () => {
    const { user, router } = await searchFor('went')

    await user.keyboard('{Backspace}{Backspace}{Backspace}')
    expect(searchBox()).toHaveValue('w')
    await user.keyboard('{Enter}')

    expect(router.history.location.pathname).toBe('/library')
  })

  it('does nothing with Enter on the field when nothing matches', async () => {
    const { user, router } = await openLibrary()

    await user.type(searchBox(), 'zebra')
    await filesColumn().findByText('No notes match “zebra”.')
    await user.keyboard('{Enter}')

    expect(router.history.location.pathname).toBe('/library')
  })
})

describe('Search results: before and without results', () => {
  it('asks for a second letter below 2 characters, in place of the tree', async () => {
    const { user, api } = await openLibrary()

    await user.type(searchBox(), 'w')

    expect(await filesColumn().findByText('Type 2 letters or more to search.')).toBeVisible()
    expect(screen.queryByRole('tree')).not.toBeInTheDocument()
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument()
    expect(api.calls(SEARCH)).toBe(0)
  })

  it('counts letters as they read: an accent typed as its own mark is no second letter', async () => {
    const { user, api } = await openLibrary()

    await user.click(searchBox())
    await user.paste('é')

    expect(await filesColumn().findByText('Type 2 letters or more to search.')).toBeVisible()
    await act(() => new Promise((resolve) => setTimeout(resolve, 400)))
    expect(api.calls(SEARCH)).toBe(0)
  })

  it('keeps the tree for a field holding only spaces', async () => {
    const { user } = await openLibrary()

    await user.type(searchBox(), '   ')

    await findTree()
    expect(screen.queryByText('Type 2 letters or more to search.')).not.toBeInTheDocument()
  })

  it('brings the tree back once the text is deleted', async () => {
    const { user } = await searchFor('went')

    await user.keyboard('{Backspace}{Backspace}{Backspace}{Backspace}')

    expect(searchBox()).toHaveValue('')
    await findTree()
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument()
    expect(screen.queryByText('Type 2 letters or more to search.')).not.toBeInTheDocument()
  })

  it('says it is searching while the api has not answered', async () => {
    const { user } = await openLibrary('/library', fakeApi({ search: pending }))

    await user.type(searchBox(), 'went')

    expect(await filesColumn().findByRole('status')).toHaveTextContent('Searching…')
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument()
  })

  it("shows the api's reason when the search fails, and searches again with Try again", async () => {
    const reason = 'The learning folder could not be read: Permission denied.'
    let down = true
    const api = fakeApi({
      search: () => (down ? Response.json({ detail: reason }, { status: 422 }) : undefined),
    })
    const { user } = await openLibrary('/library', api)

    await user.type(searchBox(), 'went')

    const alert = await filesColumn().findByRole('alert')
    expect(alert).toHaveTextContent(reason)
    down = false
    await user.click(within(alert).getByRole('button', { name: 'Try again' }))

    const listbox = await screen.findByRole('listbox')
    expect(within(listbox).getAllByRole('option')).toHaveLength(2)
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  it('counts the notes found for a screen reader', async () => {
    await searchFor('past simple')

    expect(filesColumn().getByRole('status')).toHaveTextContent('3 notes found')
  })

  it('says "1 note" for a single result', async () => {
    const api = fakeApi()
    api.library.notes['Travel/Hotel booking.md'] = 'Call them before noon.\n'

    await searchFor('hotel', api)

    expect(filesColumn().getByRole('status')).toHaveTextContent('1 note found')
  })

  it('says what found nothing, as typed', async () => {
    const { user } = await openLibrary()

    await user.type(searchBox(), '  Zebra Crossing ')

    await waitFor(() => {
      expect(filesColumn().getByRole('status')).toHaveTextContent(
        'No notes match “Zebra Crossing”.',
      )
    })
  })
})

describe('Search results: the match marked', () => {
  it('marks the title without regard to accents or case', async () => {
    const { options } = await searchFor('GUIA')

    const odd = optionFor(options, 'Guía número 2')
    const [title] = parts(odd)
    expect(marks(title as HTMLElement)).toEqual(['Guía'])
  })

  it('marks a title written with a separate accent mark, the accent with its letter', async () => {
    const api = fakeApi()
    // "Café au lait", its é as e and a combining acute accent (NFD).
    api.library.notes['Café.md'] = '# Café au lait\n'

    const { options } = await searchFor('café', api)

    const [title] = parts(optionFor(options, 'Café au lait'))
    expect(marks(title as HTMLElement)).toEqual(['Café'])
  })

  it('marks an accented title typed without the accent, its trailing accent mark kept', async () => {
    const api = fakeApi()
    api.library.notes['Reading/Lecture.md'] = '# Lectura del día\n'

    const { options } = await searchFor('del dia', api)

    const [title] = parts(optionFor(options, 'Lectura del día'))
    expect(marks(title as HTMLElement)).toEqual(['del día'])
  })

  it("marks the path when the note's name matched and its title does not hold the match", async () => {
    const api = fakeApi()
    api.library.notes['Travel/Hotel booking.md'] = '# Reservations\n\nCall them before noon.\n'

    const { options } = await searchFor('hotel', api)

    const [title, path] = parts(optionFor(options, 'Reservations'))
    expect(marks(title as HTMLElement)).toEqual([])
    expect(path).toHaveTextContent('Travel/Hotel booking')
    expect(marks(path as HTMLElement)).toEqual(['Hotel'])
  })

  // The api folds as Python's casefold and NFKD do: "ß" is "ss", "ﬁ" is "fi". The field cannot
  // always find where such a match is: it lists the note whole, unmarked, rather than guess.
  it('lists a note the api found by a spelling it reads differently, whole and unmarked', async () => {
    const api = fakeApi()
    api.library.notes['Travel/Straße.md'] = 'Ask for the station.\n'

    const { options } = await searchFor('strasse', api)

    const [title, path] = parts(optionFor(options, 'Straße'))
    expect(title).toHaveTextContent(/^Straße$/)
    expect(path).toHaveTextContent(/^Travel\/Straße$/)
    expect(marks(title as HTMLElement)).toEqual([])
    expect(marks(path as HTMLElement)).toEqual([])
  })

  it('marks neither the title nor the path of a note found by its text', async () => {
    const { options } = await searchFor('went')

    const [title, path, snippet] = parts(optionFor(options, 'The past simple'))
    expect(marks(title as HTMLElement)).toEqual([])
    expect(marks(path as HTMLElement)).toEqual([])
    expect(marks(snippet as HTMLElement)).toEqual(['went'])
  })

  it('shows the path as the note opens: its folders and name, encoded nowhere', async () => {
    const { options } = await searchFor('numero')

    const odd = optionFor(options, 'Guía número 2')
    expect(parts(odd)[1]).toHaveTextContent(/^guides\/Guía #2 100%\?(\.md)?$/)
    expect(odd).not.toHaveTextContent(libraryHref('guides/Guía #2 100%?.md'))
  })
})

describe('Search results: read again for the same text', () => {
  it('keeps a result active when fewer come back (notes deleted elsewhere)', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const api = fakeApi()
      const { user, listbox } = await searchFor('past simple', api)
      await user.keyboard('{ArrowDown}{End}')
      expect(selected(listbox)).toEqual(['Guía número 2'])

      // Deleted in Obsidian a while later; the learner comes back to the app.
      delete api.library.notes['guides/Guía #2 100%?.md']
      delete api.library.notes['guides/grammar/past-simple.md']
      await act(() => vi.advanceTimersByTimeAsync(STALE_MS))
      act(() => {
        window.dispatchEvent(new Event('visibilitychange'))
      })

      await waitFor(() => {
        expect(within(listbox).getAllByRole('option')).toHaveLength(1)
      })
      expect(selected(listbox)).toEqual(['Past simple: irregular verbs'])
      const [only] = within(listbox).getAllByRole('option')
      expect(listbox).toHaveAttribute('aria-activedescendant', only?.id)
    } finally {
      vi.useRealTimers()
    }
  })
})
