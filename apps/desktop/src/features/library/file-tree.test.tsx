import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { ODD_NOTE_URL, fakeApi, pending, unreachable } from '@/test/fake-api'
import {
  ROOT,
  clickEntry,
  expectShown,
  expectTabStop,
  findNameField,
  findTree,
  focusEntry,
  openLibrary,
  queryNameField,
  queryTreeItem,
  treeItem,
} from '@/test/library'
import { renderApp } from '@/test/render-app'

import { LIBRARY_TREE_POLL_MS, libraryHref, treeQuery } from './use-library'

const EXPANDED_KEY = 'vt.library.expanded'

type Router = Awaited<ReturnType<typeof openLibrary>>['router']

/** The route's path as the URL holds it: `#/library/<path>`, each segment encoded. */
const urlOf = (router: Router) => router.history.location.pathname

async function expectUrl(router: Router, url: string) {
  await waitFor(() => {
    expect(urlOf(router)).toBe(url)
  })
}

const expanded = (name: string) => treeItem(name).getAttribute('aria-expanded')

/** `name`, and nothing else, is `aria-selected="true"`. */
function expectSelected(name: string) {
  const selected = screen.getAllByRole('treeitem', { selected: true })
  expect(selected).toHaveLength(1)
  expect(selected[0]).toBe(treeItem(name))
}

describe('File tree: what it shows', () => {
  it('lists the learning folder: folders first, then notes, A→Z, every folder closed', async () => {
    await openLibrary()

    expectShown(ROOT)
    for (const name of ['exercises', 'guides', 'sessions', 'Travel']) {
      expect(treeItem(name)).toHaveAttribute('aria-expanded', 'false')
    }
    // A note has nothing to open: it says neither open nor closed.
    expect(treeItem('progress')).not.toHaveAttribute('aria-expanded')
    expect(treeItem('Weekly plan')).not.toHaveAttribute('aria-expanded')
    // Nothing is open yet, so nothing is selected, and the first entry is the tab stop.
    expect(screen.queryAllByRole('treeitem', { selected: true })).toEqual([])
    expectTabStop('exercises')
  })

  it('selects the open note and opens the folders that hold it', async () => {
    await openLibrary('/library/guides/grammar/past-simple.md')

    expect(expanded('guides')).toBe('true')
    expect(expanded('grammar')).toBe('true')
    expect(expanded('sessions')).toBe('false')
    expectSelected('past-simple')
    // Tabbing into the tree lands on the open note.
    expectTabStop('past-simple')
  })

  it('selects a note opened by a URL with spaces, an accent, #, % and ?', async () => {
    await openLibrary(ODD_NOTE_URL)

    expect(expanded('guides')).toBe('true')
    expectSelected('Guía #2 100%?')
  })

  it('shows the session notes newest first', async () => {
    const { user } = await openLibrary()

    await clickEntry(user, 'sessions')

    expectShown([
      'exercises',
      'guides',
      'sessions',
      '2026-12-02-1532',
      '2026-12-01-1810',
      '2026-11-30-0900',
      'Travel',
      'progress',
      'Weekly plan',
    ])
  })
})

describe('File tree: pointer', () => {
  it('opens and closes a folder with a click', async () => {
    const { user } = await openLibrary()

    await clickEntry(user, 'guides')

    expect(expanded('guides')).toBe('true')
    expect(treeItem('grammar')).toBeInTheDocument()
    expect(treeItem('Guía #2 100%?')).toBeInTheDocument()

    await clickEntry(user, 'guides')

    expect(expanded('guides')).toBe('false')
    expect(queryTreeItem('grammar')).not.toBeInTheDocument()
  })

  it('opens a note with a click', async () => {
    const { user, router } = await openLibrary()

    await clickEntry(user, 'Weekly plan')

    await expectUrl(router, '/library/Weekly%20plan.md')
    expectSelected('Weekly plan')
  })
})

describe('File tree: keyboard (WAI-ARIA tree)', () => {
  it('moves with Up and Down, Home and End, and only the focused entry is a tab stop', async () => {
    const { user } = await openLibrary()
    focusEntry('exercises')

    await user.keyboard('{ArrowDown}')
    expect(treeItem('guides')).toHaveFocus()
    expectTabStop('guides')

    await user.keyboard('{ArrowDown}{ArrowDown}')
    expect(treeItem('Travel')).toHaveFocus()

    await user.keyboard('{End}')
    expect(treeItem('Weekly plan')).toHaveFocus()
    expectTabStop('Weekly plan')

    // Past the last entry there is nowhere to go.
    await user.keyboard('{ArrowDown}')
    expect(treeItem('Weekly plan')).toHaveFocus()

    await user.keyboard('{Home}')
    expect(treeItem('exercises')).toHaveFocus()
    expectTabStop('exercises')

    await user.keyboard('{ArrowUp}')
    expect(treeItem('exercises')).toHaveFocus()

    // Moving opens nothing.
    expectShown(ROOT)
  })

  it('opens a folder with Right, then enters it; Left goes back up, then closes it', async () => {
    const { user } = await openLibrary()
    focusEntry('guides')

    // Closed folder: Right opens it, focus stays.
    await user.keyboard('{ArrowRight}')
    expect(expanded('guides')).toBe('true')
    expect(treeItem('guides')).toHaveFocus()

    // Open folder: Right moves to its first child (folders come first).
    await user.keyboard('{ArrowRight}')
    expect(treeItem('grammar')).toHaveFocus()

    await user.keyboard('{ArrowRight}{ArrowDown}')
    expect(expanded('grammar')).toBe('true')
    expect(treeItem('past-simple')).toHaveFocus()

    // A note: Right does nothing, Left goes to its folder.
    await user.keyboard('{ArrowRight}')
    expect(treeItem('past-simple')).toHaveFocus()
    await user.keyboard('{ArrowLeft}')
    expect(treeItem('grammar')).toHaveFocus()

    // Open folder: Left closes it, focus stays.
    await user.keyboard('{ArrowLeft}')
    expect(expanded('grammar')).toBe('false')
    expect(treeItem('grammar')).toHaveFocus()
    expect(queryTreeItem('past-simple')).not.toBeInTheDocument()

    // Closed folder: Left goes to the folder that holds it.
    await user.keyboard('{ArrowLeft}')
    expect(treeItem('guides')).toHaveFocus()
    await user.keyboard('{ArrowLeft}')
    expect(expanded('guides')).toBe('false')

    // A closed folder at the root: Left has nowhere to go.
    await user.keyboard('{ArrowLeft}')
    expect(treeItem('guides')).toHaveFocus()
    expectShown(ROOT)
  })

  it('walks into open folders with Down, and out of them with Up', async () => {
    const { user } = await openLibrary()
    focusEntry('guides')
    await user.keyboard('{ArrowRight}{ArrowRight}{ArrowRight}')

    expectShown([
      'exercises',
      'guides',
      'grammar',
      'past-simple',
      'Guía #2 100%?',
      'sessions',
      'Travel',
      'progress',
      'Weekly plan',
    ])
    expect(treeItem('grammar')).toHaveFocus()

    await user.keyboard('{ArrowDown}{ArrowDown}{ArrowDown}')
    expect(treeItem('sessions')).toHaveFocus()

    await user.keyboard('{ArrowUp}')
    expect(treeItem('Guía #2 100%?')).toHaveFocus()
    await user.keyboard('{ArrowUp}')
    expect(treeItem('past-simple')).toHaveFocus()

    await user.keyboard('{End}')
    expect(treeItem('Weekly plan')).toHaveFocus()
  })

  it('opens a note with Enter', async () => {
    const { user, router } = await openLibrary()
    focusEntry('progress')

    await user.keyboard('{Enter}')

    await expectUrl(router, '/library/progress.md')
    expectSelected('progress')
    expectTabStop('progress')
  })

  // Review Focus 3: the name is encoded segment by segment in the URL.
  it('opens a note named with spaces, an accent, #, % and ?', async () => {
    const { user, router } = await openLibrary()
    focusEntry('guides')

    await user.keyboard('{ArrowRight}{ArrowDown}{ArrowDown}')
    expect(treeItem('Guía #2 100%?')).toHaveFocus()
    await user.keyboard('{Enter}')

    await expectUrl(router, ODD_NOTE_URL)
    expectSelected('Guía #2 100%?')
  })

  it('opens nothing with Right on a note', async () => {
    const { user, router } = await openLibrary()
    focusEntry('progress')

    await user.keyboard('{ArrowRight}')

    expect(treeItem('progress')).toHaveFocus()
    expect(urlOf(router)).toBe('/library')
  })
})

describe('File tree: open folders are remembered on this device', () => {
  it('keeps the folders open across visits, and forgets one once closed', async () => {
    const first = await openLibrary()
    await clickEntry(first.user, 'sessions')
    await clickEntry(first.user, 'Travel')
    await waitFor(() => {
      expect(window.localStorage.getItem(EXPANDED_KEY)).toContain('Travel')
    })
    expect(window.localStorage.getItem(EXPANDED_KEY)).toContain('sessions')
    first.unmount()

    const second = await openLibrary()
    expect(expanded('sessions')).toBe('true')
    expect(expanded('Travel')).toBe('true')
    expect(expanded('guides')).toBe('false')
    await clickEntry(second.user, 'sessions')
    await waitFor(() => {
      expect(window.localStorage.getItem(EXPANDED_KEY)).not.toContain('sessions')
    })
    second.unmount()

    await openLibrary()
    expect(expanded('sessions')).toBe('false')
    expect(expanded('Travel')).toBe('true')
  })

  it('reads them from the device each time the library opens', async () => {
    const first = await openLibrary()
    await clickEntry(first.user, 'Travel')
    await waitFor(() => {
      expect(window.localStorage.getItem(EXPANDED_KEY)).toContain('Travel')
    })
    const saved = window.localStorage.getItem(EXPANDED_KEY) ?? ''
    first.unmount()

    // Another device's storage: nothing open.
    window.localStorage.clear()
    const second = await openLibrary()
    expect(expanded('Travel')).toBe('false')
    second.unmount()

    window.localStorage.setItem(EXPANDED_KEY, saved)
    await openLibrary()
    expect(expanded('Travel')).toBe('true')
  })

  it('ignores a stored value it cannot read', async () => {
    window.localStorage.setItem(EXPANDED_KEY, '{not json')

    await openLibrary()

    expectShown(ROOT)
  })

  it('works without storage (blocked site data, private windows)', async () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new DOMException('blocked', 'SecurityError')
    })
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new DOMException('blocked', 'SecurityError')
    })
    const { user } = await openLibrary()

    expectShown(ROOT)
    await clickEntry(user, 'guides')
    expect(expanded('guides')).toBe('true')
    focusEntry('guides')
    await user.keyboard('{ArrowLeft}')
    expect(expanded('guides')).toBe('false')
  })
})

describe('File tree: before and without a listing', () => {
  const files = async () => within(await screen.findByRole('navigation', { name: 'Files' }))

  it('shows a placeholder while the folder is being listed', async () => {
    renderApp('/library', fakeApi({ libraryTree: pending }))

    const nav = await files()
    expect(await nav.findByLabelText('Loading')).toBeInTheDocument()
    expect(nav.queryByRole('tree')).not.toBeInTheDocument()
  })

  it('says the folder could not be listed when the api cannot be reached', async () => {
    renderApp('/library', fakeApi({ libraryTree: unreachable }))

    const nav = await files()
    expect(await nav.findByText('The learning folder could not be listed.')).toBeVisible()
    expect(nav.queryByRole('tree')).not.toBeInTheDocument()
    expect(nav.queryByLabelText('Loading')).not.toBeInTheDocument()
  })

  // The api answers 422 with the reason when the folder in use cannot be read (spec "API").
  it("shows the api's reason when it cannot read the learning folder", async () => {
    renderApp(
      '/library',
      fakeApi({
        libraryTree: Response.json(
          { detail: 'The learning folder could not be read: Permission denied.' },
          { status: 422 },
        ),
      }),
    )

    const nav = await files()
    await waitFor(() => {
      expect(nav.queryByLabelText('Loading')).not.toBeInTheDocument()
    })
    expect(nav.queryByRole('tree')).not.toBeInTheDocument()
    expect(nav.getByText(/Permission denied/)).toBeVisible()
  })

  it('shows the tree once the api answers again', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      let down = true
      renderApp('/library', fakeApi({ libraryTree: () => (down ? unreachable() : undefined) }))
      const nav = await files()
      await nav.findByText('The learning folder could not be listed.')

      down = false
      await act(() => vi.advanceTimersByTimeAsync(LIBRARY_TREE_POLL_MS))

      await findTree(nav)
      expectShown(ROOT)
      expect(nav.queryByText('The learning folder could not be listed.')).not.toBeInTheDocument()
    } finally {
      vi.useRealTimers()
    }
  })

  it('keeps showing the tree when a later read fails', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      let down = false
      const api = fakeApi({ libraryTree: () => (down ? unreachable() : undefined) })
      const { user, queryClient } = await openLibrary('/library', api)
      await clickEntry(user, 'guides')
      await waitFor(() => {
        expect(queryClient.isFetching({ queryKey: ['get', '/v1/library/tree'] })).toBe(0)
      })

      down = true
      const before = api.calls('GET /v1/library/tree')
      await act(() => vi.advanceTimersByTimeAsync(LIBRARY_TREE_POLL_MS))
      await waitFor(() => {
        expect(api.calls('GET /v1/library/tree')).toBeGreaterThan(before)
        expect(queryClient.getQueryState(treeQuery.queryKey)?.errorUpdateCount).toBe(1)
      })

      expect(treeItem('guides')).toHaveAttribute('aria-expanded', 'true')
      expect(treeItem('grammar')).toBeInTheDocument()
      expect(screen.queryByText('The learning folder could not be listed.')).not.toBeInTheDocument()
    } finally {
      vi.useRealTimers()
    }
  })

  it('says there are no notes yet in an empty folder, or one with only hidden entries', async () => {
    const api = fakeApi()
    api.library = { folders: ['.trash', '.obsidian'], notes: { '.trash/Old.md': '# Old\n' } }
    renderApp('/library', api)

    const nav = await files()
    expect(await nav.findByText('No notes yet.')).toBeVisible()
    expect(nav.queryByRole('tree')).not.toBeInTheDocument()
  })
})

describe('File tree: what assistive technology hears', () => {
  it("gives each entry its depth, marks only the open note selected, and groups a folder's entries", async () => {
    await openLibrary('/library/guides/grammar/past-simple.md')

    for (const name of ROOT) expect(treeItem(name)).toHaveAttribute('aria-level', '1')
    expect(treeItem('grammar')).toHaveAttribute('aria-level', '2')
    expect(treeItem('Guía #2 100%?')).toHaveAttribute('aria-level', '2')
    expect(treeItem('past-simple')).toHaveAttribute('aria-level', '3')

    for (const item of screen.getAllByRole('treeitem')) {
      expect(item).toHaveAttribute(
        'aria-selected',
        item === treeItem('past-simple') ? 'true' : 'false',
      )
    }

    // An open folder holds its entries in a group; a closed one holds none.
    const [guides, grammar, ...more] = within(treeItem('guides')).getAllByRole('group')
    expect(more).toEqual([])
    expect(guides).toContainElement(treeItem('grammar'))
    expect(guides).toContainElement(treeItem('Guía #2 100%?'))
    expect(treeItem('grammar')).toContainElement(grammar ?? null)
    expect(grammar).toContainElement(treeItem('past-simple'))
    expect(within(treeItem('sessions')).queryByRole('group')).not.toBeInTheDocument()
  })
})

describe('File tree: more keys', () => {
  it('opens and closes a folder with Enter, staying on the page', async () => {
    const { user, router } = await openLibrary()
    focusEntry('Travel')

    await user.keyboard('{Enter}')
    expect(expanded('Travel')).toBe('true')
    expect(treeItem('Airport phrases')).toBeInTheDocument()
    expect(treeItem('Travel')).toHaveFocus()

    await user.keyboard('{Enter}')
    expect(expanded('Travel')).toBe('false')
    expect(queryTreeItem('Airport phrases')).not.toBeInTheDocument()
    expect(urlOf(router)).toBe('/library')
  })

  it('leaves Tab and other keys to the page, and keeps its tab stop on the entry left', async () => {
    const { user, tree } = await openLibrary()
    focusEntry('exercises')
    await user.keyboard('{ArrowDown}')

    // Not the tree's keys: their default (moving focus, typing) is not stopped.
    expect(fireEvent.keyDown(treeItem('guides'), { key: 'Tab' })).toBe(true)
    expect(fireEvent.keyDown(treeItem('guides'), { key: 'a' })).toBe(true)
    // The tree's own keys are.
    expect(fireEvent.keyDown(treeItem('guides'), { key: 'ArrowDown' })).toBe(false)
    focusEntry('guides')

    await user.tab()

    expect(tree).not.toContainElement(document.activeElement as HTMLElement)
    expectTabStop('guides')
  })

  it('opens an empty folder, with nothing to enter', async () => {
    const api = fakeApi()
    api.library.folders.push('Empty')
    const { user } = await openLibrary('/library', api)
    focusEntry('Empty')

    await user.keyboard('{ArrowRight}')
    expect(expanded('Empty')).toBe('true')

    await user.keyboard('{ArrowRight}')
    expect(treeItem('Empty')).toHaveFocus()

    await user.keyboard('{ArrowDown}')
    expect(treeItem('exercises')).toHaveFocus()
  })
})

describe('File tree: pointer and focus', () => {
  it('puts focus on the entry clicked, so the arrow keys go on from there', async () => {
    const { user } = await openLibrary()

    await clickEntry(user, 'Weekly plan')
    expect(treeItem('Weekly plan')).toHaveFocus()
    await user.keyboard('{ArrowUp}')
    expect(treeItem('progress')).toHaveFocus()

    await clickEntry(user, 'Travel')
    expect(treeItem('Travel')).toHaveFocus()
    await user.keyboard('{ArrowRight}')
    expect(treeItem('Airport phrases')).toHaveFocus()
  })

  // Review Focus 3, by pointer.
  it('opens a note named with spaces, an accent, #, % and ? with a click', async () => {
    const { user, router } = await openLibrary()

    await clickEntry(user, 'guides')
    await clickEntry(user, 'Guía #2 100%?')

    await expectUrl(router, ODD_NOTE_URL)
    expectSelected('Guía #2 100%?')
  })

  it('opens a note whose name looks like an escape (%2F, %25), and finds it again by its URL', async () => {
    const name = 'Notes %2F 50%25 #1?.md'
    const api = fakeApi()
    api.library.notes[name] = '# Odd\n'
    const first = await openLibrary('/library', api)

    await clickEntry(first.user, 'Notes %2F 50%25 #1?')

    await expectUrl(first.router, libraryHref(name))
    expectSelected('Notes %2F 50%25 #1?')
    first.unmount()

    // A reload of that URL: the same note, not `Notes / 50% #1?.md`.
    await openLibrary(libraryHref(name), api)
    expectSelected('Notes %2F 50%25 #1?')
    expectShown([
      'exercises',
      'guides',
      'sessions',
      'Travel',
      'Notes %2F 50%25 #1?',
      'progress',
      'Weekly plan',
    ])
  })
})

describe('File tree: odd remembered folders and URLs', () => {
  it('ignores remembered folders that are gone, and values that are not folder names', async () => {
    window.localStorage.setItem(
      EXPANDED_KEY,
      JSON.stringify(['Gone', 'guides/Gone', 'guides', 42, null, { path: 'Travel' }]),
    )

    await openLibrary()

    expectShown([
      'exercises',
      'guides',
      'grammar',
      'Guía #2 100%?',
      'sessions',
      'Travel',
      'progress',
      'Weekly plan',
    ])
    expect(expanded('Travel')).toBe('false')
  })

  it.each(['"guides"', '{"guides":true}', 'null'])(
    'ignores a remembered value that is not a list: %s',
    async (stored) => {
      window.localStorage.setItem(EXPANDED_KEY, stored)

      await openLibrary()

      expectShown(ROOT)
    },
  )

  it('shows the tree, nothing selected, for a note that is not there', async () => {
    await openLibrary('/library/Gone/Old note.md')

    expectShown(ROOT)
    expect(screen.queryAllByRole('treeitem', { selected: true })).toEqual([])
    expectTabStop('exercises')
  })
})

describe("File tree: the keys of an entry's actions", () => {
  const MOVE = 'POST /v1/library/move'
  const TRASH = 'DELETE /v1/library/entries'

  it('renames the focused entry with F2, its name selected, and comes back to it renamed', async () => {
    const { user, api } = await openLibrary()
    focusEntry('Weekly plan')

    await user.keyboard('{F2}')

    const field = await findNameField()
    expect(field).toHaveFocus()
    expect(field).toHaveValue('Weekly plan')
    // Typing replaces the whole name.
    expect((field as HTMLInputElement).selectionStart).toBe(0)
    expect((field as HTMLInputElement).selectionEnd).toBe('Weekly plan'.length)
    await user.keyboard('Monthly plan{Enter}')

    await waitFor(() => {
      expect(treeItem('Monthly plan')).toHaveFocus()
    })
    expect(api.sent.get(MOVE)).toEqual([{ source: 'Weekly plan.md', target: 'Monthly plan.md' }])
    expectTabStop('Monthly plan')
  })

  it('goes back to the entry after Esc in its name field', async () => {
    const { user, api } = await openLibrary()
    focusEntry('Travel')

    await user.keyboard('{F2}')
    await findNameField()
    await user.keyboard('Trips{Escape}')

    expect(queryNameField()).not.toBeInTheDocument()
    expect(treeItem('Travel')).toHaveFocus()
    expect(api.calls(MOVE)).toBe(0)
  })

  it.each([
    ['as it was', ''],
    ['with spaces around it', '{Home}  {End}  '],
  ])('sends nothing for the same name, %s, and goes back to the entry', async (_case, keys) => {
    const { user, api } = await openLibrary()
    focusEntry('Weekly plan')

    await user.keyboard('{F2}')
    await findNameField()
    await user.keyboard(`${keys}{Enter}`)

    expect(queryNameField()).not.toBeInTheDocument()
    expect(treeItem('Weekly plan')).toHaveFocus()
    expect(api.calls(MOVE)).toBe(0)
  })

  it('adds no second .md to a new name typed with one', async () => {
    const { user, api } = await openLibrary()
    focusEntry('Weekly plan')

    await user.keyboard('{F2}')
    await findNameField()
    await user.keyboard('Monthly plan.md{Enter}')

    await waitFor(() => {
      expect(treeItem('Monthly plan')).toHaveFocus()
    })
    expect(api.sent.get(MOVE)).toEqual([{ source: 'Weekly plan.md', target: 'Monthly plan.md' }])
  })

  it.each([
    ['sessions', null],
    ['progress', null],
    ['past-simple-irregular', 'exercises'],
  ])('leaves %s as it is with F2: the note-taker keeps its name', async (name, folder) => {
    const { user, api } = await openLibrary()
    if (folder) await clickEntry(user, folder)
    focusEntry(name)

    await user.keyboard('{F2}')

    expect(queryNameField()).not.toBeInTheDocument()
    expect(treeItem(name)).toHaveFocus()
    expect(api.calls(MOVE)).toBe(0)
  })

  it('asks before moving the focused entry to the trash with Delete; Cancel goes back to it', async () => {
    const { user, api } = await openLibrary()
    focusEntry('Weekly plan')

    await user.keyboard('{Delete}')

    const dialog = await screen.findByRole('alertdialog')
    expect(dialog).toHaveTextContent('Move «Weekly plan» to the trash?')
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))

    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    await waitFor(() => {
      expect(treeItem('Weekly plan')).toHaveFocus()
    })
    expect(api.calls(TRASH)).toBe(0)
  })

  it('goes back to the entry when the confirmation is closed with Esc', async () => {
    const { user, api } = await openLibrary()
    focusEntry('Travel')

    await user.keyboard('{Delete}')
    await screen.findByRole('alertdialog')
    await user.keyboard('{Escape}')

    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    await waitFor(() => {
      expect(treeItem('Travel')).toHaveFocus()
    })
    expect(api.calls(TRASH)).toBe(0)
  })

  it.each(['progress', 'sessions', 'guides', 'exercises'])(
    'leaves %s where it is with Delete: the note-taker keeps it',
    async (name) => {
      const { user, api } = await openLibrary()
      focusEntry(name)

      await user.keyboard('{Delete}')

      expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
      expect(treeItem(name)).toHaveFocus()
      expect(api.calls(TRASH)).toBe(0)
    },
  )

  it('asks before trashing an exercise file with Delete: only its name is kept', async () => {
    const { user } = await openLibrary()
    await clickEntry(user, 'exercises')
    focusEntry('past-simple-irregular')

    await user.keyboard('{Delete}')

    expect(await screen.findByRole('alertdialog')).toHaveTextContent(
      'Move «past-simple-irregular» to the trash?',
    )
  })

  it('puts focus on the folder that held a trashed entry', async () => {
    const { user, api } = await openLibrary()
    await clickEntry(user, 'Travel')
    focusEntry('Airport phrases')

    await user.keyboard('{Delete}')
    const dialog = await screen.findByRole('alertdialog')
    await user.click(within(dialog).getByRole('button', { name: 'Move to trash' }))

    await waitFor(() => {
      expect(queryTreeItem('Airport phrases')).not.toBeInTheDocument()
    })
    await waitFor(() => {
      expect(treeItem('Travel')).toHaveFocus()
    })
    expect(api.library.notes['.trash/Travel/Airport phrases.md']).toBeDefined()
  })

  it('puts focus on the first entry once an entry at the top level is trashed', async () => {
    const { user } = await openLibrary()
    focusEntry('Weekly plan')

    await user.keyboard('{Delete}')
    const dialog = await screen.findByRole('alertdialog')
    await user.click(within(dialog).getByRole('button', { name: 'Move to trash' }))

    await waitFor(() => {
      expect(treeItem('exercises')).toHaveFocus()
    })
    expect(queryTreeItem('Weekly plan')).not.toBeInTheDocument()
  })

  it('puts focus on the first entry shown, not one inside it, when the first folder is open', async () => {
    const { user } = await openLibrary()
    await clickEntry(user, 'exercises')
    focusEntry('Weekly plan')

    await user.keyboard('{Delete}')
    const dialog = await screen.findByRole('alertdialog')
    await user.click(within(dialog).getByRole('button', { name: 'Move to trash' }))

    await waitFor(() => {
      expect(queryTreeItem('Weekly plan')).not.toBeInTheDocument()
    })
    await waitFor(() => {
      expect(treeItem('exercises')).toHaveFocus()
    })
  })

  it.each([
    ['Shift+F10', '{Shift>}{F10}{/Shift}'],
    ['the menu key', '{ContextMenu}'],
  ])(
    "opens the focused entry's menu with %s; Esc closes it and goes back to the entry",
    async (_case, keys) => {
      const { user, router } = await openLibrary()
      focusEntry('Weekly plan')

      await user.keyboard(keys)

      const menu = await screen.findByRole('menu', { name: 'Actions for Weekly plan' })
      expect(within(menu).getByRole('menuitem', { name: 'Rename' })).toBeInTheDocument()
      await user.keyboard('{Escape}')

      expect(screen.queryByRole('menu')).not.toBeInTheDocument()
      await waitFor(() => {
        expect(treeItem('Weekly plan')).toHaveFocus()
      })
      expect(router.history.location.pathname).toBe('/library')
    },
  )

  it('renames from the menu opened by the keyboard, and Enter there does not open the note', async () => {
    const { user, api, router } = await openLibrary()
    focusEntry('Weekly plan')

    await user.keyboard('{Shift>}{F10}{/Shift}')
    const menu = await screen.findByRole('menu', { name: 'Actions for Weekly plan' })
    await waitFor(() => {
      expect(within(menu).getByRole('menuitem', { name: 'Rename' })).toHaveFocus()
    })
    await user.keyboard('{Enter}')

    const field = await findNameField()
    await waitFor(() => {
      expect(field).toHaveFocus()
    })
    expect(router.history.location.pathname).toBe('/library')
    await user.keyboard('Monthly plan{Enter}')

    await waitFor(() => {
      expect(treeItem('Monthly plan')).toHaveFocus()
    })
    expect(api.sent.get(MOVE)).toEqual([{ source: 'Weekly plan.md', target: 'Monthly plan.md' }])
    expect(router.history.location.pathname).toBe('/library')
  })

  it('leaves F10 alone to the browser', async () => {
    await openLibrary()
    focusEntry('Weekly plan')

    expect(fireEvent.keyDown(treeItem('Weekly plan'), { key: 'F10' })).toBe(true)
    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
  })

  it.each([
    ['Alt', { altKey: true }],
    ['Ctrl', { ctrlKey: true }],
    ['Meta', { metaKey: true }],
  ])('leaves %s with an arrow, Home, End or Enter to the browser', async (_case, modifier) => {
    const { router } = await openLibrary()
    focusEntry('guides')

    for (const key of ['ArrowDown', 'ArrowUp', 'ArrowRight', 'ArrowLeft', 'Home', 'End', 'Enter']) {
      expect(fireEvent.keyDown(treeItem('guides'), { key, ...modifier })).toBe(true)
      expect(treeItem('guides')).toHaveFocus()
    }
    expect(fireEvent.keyDown(treeItem('guides'), { key: 'F2', ...modifier })).toBe(true)
    expect(fireEvent.keyDown(treeItem('guides'), { key: 'Delete', ...modifier })).toBe(true)

    expect(expanded('guides')).toBe('false')
    expectTabStop('guides')
    expect(queryNameField()).not.toBeInTheDocument()
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    expect(urlOf(router)).toBe('/library')
  })
})

describe('File tree: a failed listing, and long or odd names', () => {
  it('lists the folder again with Try again', async () => {
    let down = true
    const { user } = renderApp(
      '/library',
      fakeApi({ libraryTree: () => (down ? unreachable() : undefined) }),
    )
    const nav = within(await screen.findByRole('navigation', { name: 'Files' }))
    const alert = await nav.findByRole('alert')

    down = false
    await user.click(within(alert).getByRole('button', { name: 'Try again' }))

    await findTree(nav)
    expectShown(ROOT)
  })

  it('shows a long name whole on hover, where the column cuts it short', async () => {
    const name = `A very long note name ${'about the past simple '.repeat(4).trim()}`
    const api = fakeApi()
    api.library.notes[`${name}.md`] = '# Long\n'

    await openLibrary('/library', api)

    expect(within(treeItem(name)).getByTitle(name)).toHaveTextContent(name)
  })

  it('renames a note whose name ends in .md twice only when the name is changed', async () => {
    const api = fakeApi()
    api.library.notes['Draft.md.md'] = '# Draft\n'
    const { user } = await openLibrary('/library', api)
    focusEntry('Draft.md')

    await user.keyboard('{F2}')
    expect(await findNameField()).toHaveValue('Draft.md')
    await user.keyboard('{Enter}')

    expect(queryNameField()).not.toBeInTheDocument()
    expect(api.calls('POST /v1/library/move')).toBe(0)
    expect(api.library.notes['Draft.md.md']).toBe('# Draft\n')
  })
})
