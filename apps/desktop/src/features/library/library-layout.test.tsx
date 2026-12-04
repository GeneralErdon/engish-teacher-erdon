import type { QueryClient } from '@tanstack/react-query'
import { act, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { fakeApi } from '@/test/fake-api'
import {
  ROOT,
  clickEntry,
  expectShown,
  expectUrl,
  findNameField,
  findTree,
  openLibrary,
  queryNameField,
  queryTreeItem,
  searchBox,
  treeItem,
} from '@/test/library'
import { setViewportWidth } from '@/test/match-media'
import { renderApp } from '@/test/render-app'

import { LIBRARY_TREE_POLL_MS } from './use-library'

const TREE = 'GET /v1/library/tree'
/** A phone: below `md`, where the tree moves into a drawer. */
const PHONE_WIDTH = 390

const sidebar = () => {
  const [main] = screen.getAllByRole('navigation', { name: 'Main' })
  if (!main) throw new Error('no navigation')
  return within(main)
}

/**
 * No read of the tree in flight, so a change to the folder made now can only show through the
 * next read (one already sent would answer without it, and a new one would join it).
 */
async function settled(queryClient: QueryClient) {
  await waitFor(() => {
    expect(queryClient.isFetching({ queryKey: ['get', '/v1/library/tree'] })).toBe(0)
  })
}

/** The shell's 5xl column, if the page sits in one. */
const column = () => screen.getByRole('main').querySelector('.max-w-5xl')

describe('Library layout', () => {
  it('opens from the menu with the learning folder in a Files column', async () => {
    const { user, router } = renderApp('/')
    await screen.findAllByRole('navigation', { name: 'Main' })

    await user.click(sidebar().getByRole('link', { name: 'Library' }))

    const files = within(await screen.findByRole('navigation', { name: 'Files' }))
    await findTree(files)
    expectShown(ROOT, files)
    expect(router.history.location.pathname).toBe('/library')
  })

  it('shows a note inside the same layout, its URL holding the path', async () => {
    await openLibrary('/library/sessions/2026-12-02-1532.md')

    expect(screen.queryByRole('heading', { name: 'Page not found' })).not.toBeInTheDocument()
    expect(screen.getByRole('navigation', { name: 'Files' })).toBeInTheDocument()
    expect(treeItem('2026-12-02-1532')).toHaveAttribute('aria-selected', 'true')
  })

  it('uses the whole width beside the menu, while the other pages keep their column', async () => {
    const panel = await openLibrary('/library')
    expect(screen.queryByRole('heading', { name: 'Page not found' })).not.toBeInTheDocument()
    expect(column()).toBeNull()
    panel.unmount()

    const note = await openLibrary('/library/progress.md')
    expect(column()).toBeNull()
    note.unmount()

    renderApp('/settings')
    expect(await screen.findByRole('heading', { name: 'Settings', level: 1 })).toBeInTheDocument()
    expect(column()).not.toBeNull()
  })
})

describe('Library layout on a phone', () => {
  it('opens the tree in a drawer from the Files button; choosing a note goes there and closes it', async () => {
    setViewportWidth(PHONE_WIDTH)
    const { user, router } = renderApp('/library')

    await user.click(await screen.findByRole('button', { name: 'Files' }))

    const dialog = await screen.findByRole('dialog')
    const drawer = within(dialog)
    await findTree(drawer)
    expectShown(ROOT, drawer)

    // Opening a folder is not choosing a note: the drawer stays.
    await clickEntry(user, 'sessions', drawer)
    expect(dialog).toBeInTheDocument()
    expect(treeItem('sessions', drawer)).toHaveAttribute('aria-expanded', 'true')

    await clickEntry(user, '2026-12-01-1810', drawer)

    await waitFor(() => {
      expect(router.history.location.pathname).toBe('/library/sessions/2026-12-01-1810.md')
    })
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    })
  })

  it('shows the open note selected in the drawer, its folders open', async () => {
    setViewportWidth(PHONE_WIDTH)
    const { user } = renderApp('/library/guides/grammar/past-simple.md')

    await user.click(await screen.findByRole('button', { name: 'Files' }))

    const drawer = within(await screen.findByRole('dialog'))
    await findTree(drawer)
    expect(treeItem('guides', drawer)).toHaveAttribute('aria-expanded', 'true')
    expect(treeItem('grammar', drawer)).toHaveAttribute('aria-expanded', 'true')
    expect(treeItem('past-simple', drawer)).toHaveAttribute('aria-selected', 'true')
  })
})

describe('Library layout: keeping the tree up to date', () => {
  const ZOO = 'Zoo animals.md'

  it('reads the tree every 10 s while the library is open, and stops once it is left', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const { api, user, queryClient } = await openLibrary()
      await settled(queryClient)
      const before = api.calls(TREE)

      // The note-taker (or Obsidian) writes a note.
      api.library.notes[ZOO] = '# Zoo animals\n'
      await act(() => vi.advanceTimersByTimeAsync(LIBRARY_TREE_POLL_MS))

      await waitFor(() => {
        expect(treeItem('Zoo animals')).toBeInTheDocument()
      })
      expect(api.calls(TREE)).toBeGreaterThan(before)

      await user.click(sidebar().getByRole('link', { name: 'Settings' }))
      await screen.findByRole('heading', { name: 'Settings', level: 1 })
      const left = api.calls(TREE)

      await act(() => vi.advanceTimersByTimeAsync(LIBRARY_TREE_POLL_MS * 3))

      expect(api.calls(TREE)).toBe(left)
    } finally {
      vi.useRealTimers()
    }
  })

  it('reads the tree again each time the library opens', async () => {
    const { api, user, queryClient } = await openLibrary()
    await settled(queryClient)
    const before = api.calls(TREE)
    await user.click(sidebar().getByRole('link', { name: 'Settings' }))
    await screen.findByRole('heading', { name: 'Settings', level: 1 })

    api.library.notes[ZOO] = '# Zoo animals\n'
    await user.click(sidebar().getByRole('link', { name: 'Library' }))

    await findTree()
    await waitFor(() => {
      expect(treeItem('Zoo animals')).toBeInTheDocument()
    })
    expect(api.calls(TREE)).toBeGreaterThan(before)
  })

  it('reads the tree again when the window regains focus', async () => {
    const { api, queryClient } = await openLibrary()
    await settled(queryClient)
    const before = api.calls(TREE)
    api.library.notes[ZOO] = '# Zoo animals\n'
    expect(queryTreeItem('Zoo animals')).not.toBeInTheDocument()

    act(() => {
      window.dispatchEvent(new Event('visibilitychange'))
    })

    await waitFor(() => {
      expect(treeItem('Zoo animals')).toBeInTheDocument()
    })
    expect(api.calls(TREE)).toBeGreaterThan(before)
  })

  it('shows a note the note-taker adds to an open folder', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const api = fakeApi()
      const { user, queryClient } = await openLibrary('/library', api)
      await clickEntry(user, 'sessions')
      await settled(queryClient)

      api.library.notes['sessions/2026-12-02-1900.md'] = '---\ntype: session\n---\n'
      await act(() => vi.advanceTimersByTimeAsync(LIBRARY_TREE_POLL_MS))

      await waitFor(() => {
        expect(treeItem('2026-12-02-1900')).toBeInTheDocument()
      })
      expectShown([
        'exercises',
        'guides',
        'sessions',
        '2026-12-02-1900',
        '2026-12-02-1532',
        '2026-12-01-1810',
        '2026-11-30-0900',
        'Travel',
        'progress',
        'Weekly plan',
      ])
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('Library layout on a phone: the drawer', () => {
  async function openDrawer(path = '/library') {
    setViewportWidth(PHONE_WIDTH)
    const view = renderApp(path)
    const files = await screen.findByRole('button', { name: 'Files' })
    await view.user.click(files)
    const dialog = await screen.findByRole('dialog', { name: 'Files' })
    await findTree(within(dialog))
    return { ...view, files, dialog }
  }

  it('has no Files column on a phone, only the button', async () => {
    setViewportWidth(PHONE_WIDTH)
    renderApp('/library')

    expect(await screen.findByRole('button', { name: 'Files' })).toBeInTheDocument()
    expect(screen.queryByRole('navigation', { name: 'Files' })).not.toBeInTheDocument()
    expect(screen.queryByRole('tree')).not.toBeInTheDocument()
  })

  it('closes with its Close button, giving focus back to Files', async () => {
    const { user, files, dialog } = await openDrawer()

    await user.click(within(dialog).getByRole('button', { name: 'Close' }))

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    expect(files).toHaveFocus()
  })

  it('closes with Escape, even from an entry of the tree, giving focus back to Files', async () => {
    const { user, files, dialog } = await openDrawer()
    act(() => {
      treeItem('guides', within(dialog)).focus()
    })

    await user.keyboard('{Escape}')

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    expect(files).toHaveFocus()
  })

  it('keeps keyboard focus inside while open', async () => {
    const { user, dialog } = await openDrawer()

    expect(dialog).toContainElement(document.activeElement as HTMLElement)
    for (let step = 0; step < 3; step += 1) {
      await user.tab()
      expect(dialog).toContainElement(document.activeElement as HTMLElement)
    }
    await user.tab({ shift: true })
    expect(dialog).toContainElement(document.activeElement as HTMLElement)
  })

  it('opens a note with the keyboard, then closes and gives focus back to Files', async () => {
    const { user, router, files, dialog } = await openDrawer()
    const drawer = within(dialog)
    act(() => {
      treeItem('Weekly plan', drawer).focus()
    })

    await user.keyboard('{Enter}')

    await waitFor(() => {
      expect(router.history.location.pathname).toBe('/library/Weekly%20plan.md')
    })
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    })
    expect(files).toHaveFocus()
  })

  it('stays open when a note is not chosen: moving and opening folders by keyboard', async () => {
    const { user, dialog } = await openDrawer()
    const drawer = within(dialog)
    act(() => {
      treeItem('guides', drawer).focus()
    })

    await user.keyboard('{ArrowRight}{ArrowRight}{ArrowDown}')

    expect(treeItem('Guía #2 100%?', drawer)).toHaveFocus()
    expect(screen.getByRole('dialog', { name: 'Files' })).toBeInTheDocument()
  })
})

describe('Library layout: moving between notes', () => {
  it('keeps the same tree, its open folders and its place, from the panel to a note and on', async () => {
    const { user, router, tree } = await openLibrary()
    await clickEntry(user, 'Travel')
    await clickEntry(user, 'Weekly plan')
    await waitFor(() => {
      expect(router.history.location.pathname).toBe('/library/Weekly%20plan.md')
    })

    // Elsewhere (the panel, a link in a note) opens another note.
    await act(() =>
      router.navigate({ to: '/library/$', params: { _splat: 'guides/grammar/past-simple.md' } }),
    )

    expect(screen.getByRole('tree', { name: 'Learning folder' })).toBe(tree)
    expect(treeItem('Travel')).toHaveAttribute('aria-expanded', 'true')
    expect(treeItem('guides')).toHaveAttribute('aria-expanded', 'true')
    expect(treeItem('grammar')).toHaveAttribute('aria-expanded', 'true')
    expect(treeItem('past-simple')).toHaveAttribute('aria-selected', 'true')
    expect(treeItem('Weekly plan')).toHaveAttribute('aria-selected', 'false')
    // The tree's tab stop stays where the learner left it.
    expect(treeItem('Weekly plan')).toHaveAttribute('tabindex', '0')

    await act(() => router.navigate({ to: '/library' }))

    expect(screen.getByRole('tree', { name: 'Learning folder' })).toBe(tree)
    expect(screen.queryAllByRole('treeitem', { selected: true })).toEqual([])
    expect(treeItem('Travel')).toHaveAttribute('aria-expanded', 'true')
  })
})

describe('Library layout: the window crossing the md breakpoint', () => {
  it('leaves the page usable when the window widens with the drawer open', async () => {
    setViewportWidth(PHONE_WIDTH)
    const { user, router } = renderApp('/library')
    await user.click(await screen.findByRole('button', { name: 'Files' }))
    await screen.findByRole('dialog', { name: 'Files' })

    act(() => {
      setViewportWidth(1024)
    })

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    const files = within(await screen.findByRole('navigation', { name: 'Files' }))
    await findTree(files)
    // Nothing of the modal is left behind: the menu is reachable and the page takes clicks.
    expect(document.body.style.pointerEvents).not.toBe('none')
    expect(screen.getAllByRole('navigation', { name: 'Main' })).toHaveLength(2)
    await clickEntry(user, 'Weekly plan', files)
    await waitFor(() => {
      expect(router.history.location.pathname).toBe('/library/Weekly%20plan.md')
    })
    expect(treeItem('Weekly plan', files)).toHaveAttribute('aria-selected', 'true')
  })
})

describe('Library layout on a phone: the drawer, its fields and Ctrl+K', () => {
  async function openDrawer(path = '/library') {
    setViewportWidth(PHONE_WIDTH)
    const view = renderApp(path)
    const files = await screen.findByRole('button', { name: 'Files' })
    await view.user.click(files)
    const dialog = await screen.findByRole('dialog', { name: 'Files' })
    const drawer = within(dialog)
    await findTree(drawer)
    return { ...view, files, dialog, drawer }
  }

  const drawerOpen = () => screen.queryByRole('dialog', { name: 'Files' }) !== null

  it('opens on the drawer itself, not the search field: no phone keyboard pops up', async () => {
    const { dialog, drawer } = await openDrawer()

    expect(dialog).toHaveFocus()
    expect(searchBox(drawer)).not.toHaveFocus()
  })

  it('opens the drawer on the search field with Ctrl+K', async () => {
    setViewportWidth(PHONE_WIDTH)
    const { user } = renderApp('/library')
    await screen.findByRole('button', { name: 'Files' })

    await user.keyboard('{Control>}k{/Control}')

    const drawer = within(await screen.findByRole('dialog', { name: 'Files' }))
    await waitFor(() => {
      expect(searchBox(drawer)).toHaveFocus()
    })
  })

  it('goes to the search field with Ctrl+K while the drawer is open', async () => {
    const { user, drawer } = await openDrawer()
    act(() => {
      treeItem('guides', drawer).focus()
    })

    await user.keyboard('{Control>}k{/Control}')

    expect(searchBox(drawer)).toHaveFocus()
    expect(drawerOpen()).toBe(true)
  })

  it('opens on the search field after Ctrl+K once only: Files opens it on the drawer again', async () => {
    setViewportWidth(PHONE_WIDTH)
    const { user } = renderApp('/library')
    const files = await screen.findByRole('button', { name: 'Files' })
    await user.keyboard('{Control>}k{/Control}')
    await screen.findByRole('dialog', { name: 'Files' })
    await user.keyboard('{Escape}')
    await waitFor(() => {
      expect(drawerOpen()).toBe(false)
    })

    await user.click(files)

    const dialog = await screen.findByRole('dialog', { name: 'Files' })
    expect(dialog).toHaveFocus()
  })

  it('stays open when Esc cancels a rename, and focus goes back to the entry', async () => {
    const { user, api, drawer } = await openDrawer()
    act(() => {
      treeItem('Weekly plan', drawer).focus()
    })

    await user.keyboard('{F2}')
    await findNameField()
    await user.keyboard('Monthly{Escape}')

    expect(queryNameField()).not.toBeInTheDocument()
    expect(drawerOpen()).toBe(true)
    expect(treeItem('Weekly plan', drawer)).toHaveFocus()
    expect(api.calls('POST /v1/library/move')).toBe(0)
  })

  it('stays open when Esc cancels a new note, and focus goes back to "New note"', async () => {
    const { user, drawer } = await openDrawer()
    const newNote = drawer.getByRole('button', { name: 'New note' })

    await user.click(newNote)
    await findNameField()
    await user.keyboard('Hotel{Escape}')

    expect(queryNameField()).not.toBeInTheDocument()
    expect(drawerOpen()).toBe(true)
    expect(newNote).toHaveFocus()
  })

  it('stays open when Esc clears the search field, and closes on the next Esc', async () => {
    const { user, files, drawer } = await openDrawer()

    await user.type(searchBox(drawer), 'went')
    await user.keyboard('{Escape}')

    expect(drawerOpen()).toBe(true)
    expect(searchBox(drawer)).toHaveValue('')
    expect(searchBox(drawer)).toHaveFocus()

    await user.keyboard('{Escape}')

    expect(drawerOpen()).toBe(false)
    expect(files).toHaveFocus()
  })

  it("stays open when Esc closes an entry's menu, and focus goes back to the entry", async () => {
    const { user, drawer } = await openDrawer()
    act(() => {
      treeItem('Travel', drawer).focus()
    })

    await user.keyboard('{Shift>}{F10}{/Shift}')
    await screen.findByRole('menu', { name: 'Actions for Travel' })
    await user.keyboard('{Escape}')

    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
    expect(drawerOpen()).toBe(true)
    await waitFor(() => {
      expect(treeItem('Travel', drawer)).toHaveFocus()
    })
  })

  it('stays open when Esc closes the delete confirmation', async () => {
    const { user, drawer } = await openDrawer()
    act(() => {
      treeItem('Weekly plan', drawer).focus()
    })

    await user.keyboard('{Delete}')
    await screen.findByRole('alertdialog')
    await user.keyboard('{Escape}')

    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    expect(drawerOpen()).toBe(true)
    await waitFor(() => {
      expect(treeItem('Weekly plan', drawer)).toHaveFocus()
    })
  })

  it('stays open after a note is deleted from it, focus on the folder that held it', async () => {
    const { user, api, drawer } = await openDrawer()
    await clickEntry(user, 'Travel', drawer)
    act(() => {
      treeItem('Airport phrases', drawer).focus()
    })

    await user.keyboard('{Delete}')
    const confirm = await screen.findByRole('alertdialog')
    await user.click(within(confirm).getByRole('button', { name: 'Move to trash' }))

    await waitFor(() => {
      expect(queryTreeItem('Airport phrases', drawer)).not.toBeInTheDocument()
    })
    expect(drawerOpen()).toBe(true)
    await waitFor(() => {
      expect(treeItem('Travel', drawer)).toHaveFocus()
    })
    expect(api.library.notes['.trash/Travel/Airport phrases.md']).toBeDefined()
  })

  it('closes once a search result is opened with a tap', async () => {
    const { user, router, drawer } = await openDrawer()

    await user.type(searchBox(drawer), 'went')
    const [first] = await within(await screen.findByRole('listbox')).findAllByRole('option')
    await user.click(first as HTMLElement)

    await expectUrl(router, '/library/guides/Gu%C3%ADa%20%232%20100%25%3F.md')
    await waitFor(() => {
      expect(drawerOpen()).toBe(false)
    })
  })

  it('closes once the first search result is opened with Enter', async () => {
    const { user, router, drawer } = await openDrawer()

    await user.type(searchBox(drawer), 'went')
    await screen.findByRole('listbox')
    await user.keyboard('{Enter}')

    await expectUrl(router, '/library/guides/Gu%C3%ADa%20%232%20100%25%3F.md')
    await waitFor(() => {
      expect(drawerOpen()).toBe(false)
    })
  })

  it('closes once a new note is created, and the note opens in editing mode', async () => {
    const { user, router, api, drawer } = await openDrawer()

    await user.click(drawer.getByRole('button', { name: 'New note' }))
    await user.type(await findNameField(), 'Hotel{Enter}')

    await expectUrl(router, '/library/Hotel.md')
    expect(router.state.location.search).toEqual({ mode: 'edit' })
    await waitFor(() => {
      expect(drawerOpen()).toBe(false)
    })
    expect(api.library.notes['Hotel.md']).toBe('')
  })

  it('stays open once a new folder is made, the folder shown in it', async () => {
    const { user, router, drawer } = await openDrawer()

    await user.click(drawer.getByRole('button', { name: 'New folder' }))
    await user.type(await findNameField(), 'Peru{Enter}')

    await waitFor(() => {
      expect(treeItem('Peru', drawer)).toBeInTheDocument()
    })
    expect(drawerOpen()).toBe(true)
    expect(router.history.location.pathname).toBe('/library')
  })
})

describe('Library layout in a narrow window: Ctrl+K with text in the field', () => {
  it('selects the text in the drawer as it does in the Files column', async () => {
    setViewportWidth(PHONE_WIDTH)
    const { user } = renderApp('/library')
    await user.click(await screen.findByRole('button', { name: 'Files' }))
    const drawer = within(await screen.findByRole('dialog', { name: 'Files' }))
    await user.type(searchBox(drawer), 'went')
    await user.click(drawer.getByRole('button', { name: 'New folder' }))
    await user.keyboard('{Escape}')
    expect(searchBox(drawer)).not.toHaveFocus()

    await user.keyboard('{Control>}k{/Control}')

    const field = searchBox(drawer) as HTMLInputElement
    expect(field).toHaveFocus()
    expect([field.selectionStart, field.selectionEnd]).toEqual([0, 'went'.length])
  })

  it('selects the text when Ctrl+K opens the drawer', async () => {
    setViewportWidth(PHONE_WIDTH)
    const { user } = renderApp('/library')
    const files = await screen.findByRole('button', { name: 'Files' })
    await user.click(files)
    const first = within(await screen.findByRole('dialog'))
    await user.type(searchBox(first), 'went')
    await user.click(first.getByRole('button', { name: 'Close' }))
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    })

    await user.keyboard('{Control>}k{/Control}')

    const drawer = within(await screen.findByRole('dialog', { name: 'Files' }))
    const field = searchBox(drawer) as HTMLInputElement
    await waitFor(() => {
      expect(field).toHaveFocus()
    })
    expect(field).toHaveValue('went')
    expect([field.selectionStart, field.selectionEnd]).toEqual([0, 'went'.length])
  })
})
