import { act, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import {
  LIBRARY,
  ODD_NOTE,
  ODD_NOTE_URL,
  PROTECTED_REASON,
  fakeApi,
  type FakeApi,
} from '@/test/fake-api'
import {
  ROOT,
  actionsButton,
  chooseAction,
  clickEntry,
  entryName,
  expectAvailable,
  expectRefused,
  expectTabStop,
  expectUnavailable,
  expectUrl,
  findNameField,
  focusEntry,
  openContextMenu,
  openEntryMenu,
  openLibrary,
  queryNameField,
  queryTreeItem,
  searchBox,
  treeItem,
} from '@/test/library'

import { libraryHref } from './use-library'

const MOVE = 'POST /v1/library/move'
const TRASH = 'DELETE /v1/library/entries'
const EXPANDED_KEY = 'vt.library.expanded'

const escapeRegExp = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')

/** The confirmation, word for word (a note's `.md` shown or not). */
const confirmation = (name: string) =>
  new RegExp(
    `Move «${escapeRegExp(name)}(\\.md)?» to the trash\\?\\s*It goes to \\.trash in your learning folder\\.`,
  )

/** The confirmation asked before `name` goes to the trash. */
async function askToDelete(user: Parameters<typeof chooseAction>[0], name: string) {
  await chooseAction(user, name, 'Delete')
  return screen.findByRole('alertdialog')
}

/** Rename `name` in place to `next`, committed with Enter. */
async function rename(user: Parameters<typeof chooseAction>[0], name: string, next: string) {
  await chooseAction(user, name, 'Rename')
  const field = await findNameField()
  await waitFor(() => {
    expect(field).toHaveFocus()
  })
  await user.clear(field)
  await user.type(field, `${next}{Enter}`)
  return field
}

describe('Entry menu: where it is', () => {
  it('gives every entry a "⋯" button, "Actions for <name>"', async () => {
    const { user } = await openLibrary()
    await clickEntry(user, 'guides')

    for (const name of [...ROOT, 'grammar', 'Guía #2 100%?']) {
      await user.hover(treeItem(name))
      expect(actionsButton(name)).toBeInTheDocument()
    }
  })

  it('opens a menu with Rename and Delete, and opens nothing else', async () => {
    const { user, router } = await openLibrary()

    const note = await openEntryMenu(user, 'Weekly plan')
    expect(note.getAllByRole('menuitem')).toEqual([
      note.getByRole('menuitem', { name: 'Rename' }),
      note.getByRole('menuitem', { name: 'Delete' }),
    ])
    // The "⋯" is not the note: the note stays closed.
    expect(router.history.location.pathname).toBe('/library')
    await user.keyboard('{Escape}')
    expect(screen.queryByRole('menu')).not.toBeInTheDocument()

    // Nor the folder: it stays closed.
    await openEntryMenu(user, 'Travel')
    expect(treeItem('Travel')).toHaveAttribute('aria-expanded', 'false')
  })

  it('opens the same menu with a right click', async () => {
    const { user, router } = await openLibrary()

    const menu = await openContextMenu(user, 'Weekly plan')

    expect(menu.getByRole('menuitem', { name: 'Rename' })).toBeInTheDocument()
    expect(menu.getByRole('menuitem', { name: 'Delete' })).toBeInTheDocument()
    expect(router.history.location.pathname).toBe('/library')
  })
})

describe("Entry menu: the note-taker's places", () => {
  it.each(['sessions', 'exercises', 'guides', 'progress'])(
    'cannot rename or delete %s, and says why',
    async (name) => {
      const { user } = await openLibrary()

      const menu = await openEntryMenu(user, name)

      for (const action of ['Rename', 'Delete']) {
        const item = menu.getByRole('menuitem', { name: action })
        expectUnavailable(item)
        expect(item).toHaveAccessibleDescription(PROTECTED_REASON)
      }
    },
  )

  it('can delete an exercise file, but not rename it: its name is the mistake key', async () => {
    const { user } = await openLibrary()
    await clickEntry(user, 'exercises')

    const menu = await openEntryMenu(user, 'past-simple-irregular')

    const renaming = menu.getByRole('menuitem', { name: 'Rename' })
    expectUnavailable(renaming)
    expect(renaming).toHaveAccessibleDescription(PROTECTED_REASON)
    const deleting = menu.getByRole('menuitem', { name: 'Delete' })
    expectAvailable(deleting)
    expect(deleting).not.toHaveAccessibleDescription(PROTECTED_REASON)
  })

  it.each([
    ['a session note', 'sessions', '2026-12-02-1532'],
    ['a guide category', 'guides', 'grammar'],
    ["the learner's folder", null, 'Travel'],
    ["the learner's note", null, 'Weekly plan'],
  ])('can rename and delete %s', async (_case, folder, name) => {
    const { user } = await openLibrary()
    if (folder) await clickEntry(user, folder)

    const menu = await openEntryMenu(user, name)

    for (const action of ['Rename', 'Delete']) {
      const item = menu.getByRole('menuitem', { name: action })
      expectAvailable(item)
      expect(item).not.toHaveAccessibleDescription(PROTECTED_REASON)
    }
  })

  it('does nothing when a refused action is chosen', async () => {
    const { user, api } = await openLibrary()

    const menu = await openEntryMenu(user, 'sessions')
    await user.click(menu.getByRole('menuitem', { name: 'Rename' }))
    expect(queryNameField()).not.toBeInTheDocument()

    const again = await openEntryMenu(user, 'progress')
    await user.click(again.getByRole('menuitem', { name: 'Delete' }))
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()

    expect(api.calls(MOVE)).toBe(0)
    expect(api.calls(TRASH)).toBe(0)
    expect(treeItem('sessions')).toBeInTheDocument()
    expect(treeItem('progress')).toBeInTheDocument()
  })
})

describe('Entry menu: Rename', () => {
  it('renames a note in place, starting from its name', async () => {
    const { user, api, router } = await openLibrary()

    await chooseAction(user, 'Weekly plan', 'Rename')
    const field = await findNameField()
    await waitFor(() => {
      expect(field).toHaveFocus()
    })
    expect((field as HTMLInputElement).value).toMatch(entryName('Weekly plan'))
    await user.clear(field)
    await user.type(field, 'Monthly plan{Enter}')

    await waitFor(() => {
      expect(treeItem('Monthly plan')).toBeInTheDocument()
    })
    expect(queryTreeItem('Weekly plan')).not.toBeInTheDocument()
    expect(api.sent.get(MOVE)).toEqual([{ source: 'Weekly plan.md', target: 'Monthly plan.md' }])
    expect(api.library.notes['Monthly plan.md']).toBe(LIBRARY.notes['Weekly plan.md'])
    expect(queryNameField()).not.toBeInTheDocument()
    expect(router.history.location.pathname).toBe('/library')
  })

  it('renames a folder within its own folder, without .md', async () => {
    const { user, api } = await openLibrary()
    await clickEntry(user, 'guides')

    await rename(user, 'grammar', 'Grammar notes')

    await waitFor(() => {
      expect(treeItem('Grammar notes')).toHaveAttribute('aria-level', '2')
    })
    expect(api.sent.get(MOVE)).toEqual([
      { source: 'guides/grammar', target: 'guides/Grammar notes' },
    ])
    expect(api.library.notes['guides/Grammar notes/past-simple.md']).toBeDefined()
  })

  it('follows the open note to its new name', async () => {
    const { user, router } = await openLibrary(libraryHref('Weekly plan.md'))

    await rename(user, 'Weekly plan', 'Monthly plan')

    await expectUrl(router, '/library/Monthly%20plan.md')
    await waitFor(() => {
      expect(treeItem('Monthly plan')).toHaveAttribute('aria-selected', 'true')
    })
  })

  it('follows the open note when its folder is renamed', async () => {
    const { user, router } = await openLibrary(libraryHref('Travel/Airport phrases.md'))

    await rename(user, 'Travel', 'Trips')

    await expectUrl(router, '/library/Trips/Airport%20phrases.md')
    await waitFor(() => {
      expect(treeItem('Airport phrases')).toHaveAttribute('aria-selected', 'true')
    })
    expect(treeItem('Trips')).toHaveAttribute('aria-expanded', 'true')
  })

  // Review Focus 3: the new name reaches the api as typed and the URL encoded.
  it('renames the open note named with spaces, an accent, #, % and ?', async () => {
    const { user, api, router } = await openLibrary(ODD_NOTE_URL)

    await rename(user, 'Guía #2 100%?', 'Guía #3 50%?')

    await expectUrl(router, libraryHref('guides/Guía #3 50%?.md'))
    expect(api.sent.get(MOVE)).toEqual([{ source: ODD_NOTE, target: 'guides/Guía #3 50%?.md' }])
  })

  it('stays on the open note when another entry is renamed', async () => {
    const { user, router } = await openLibrary(libraryHref('progress.md'))

    await rename(user, 'Weekly plan', 'Monthly plan')

    await waitFor(() => {
      expect(treeItem('Monthly plan')).toBeInTheDocument()
    })
    expect(router.history.location.pathname).toBe('/library/progress.md')
  })

  it('cancels with Esc: nothing is sent, and the name is back', async () => {
    const { user, api } = await openLibrary()

    await chooseAction(user, 'Weekly plan', 'Rename')
    const field = await findNameField()
    await user.clear(field)
    await user.type(field, 'Monthly')
    await user.keyboard('{Escape}')

    expect(queryNameField()).not.toBeInTheDocument()
    expect(treeItem('Weekly plan')).toBeInTheDocument()
    expect(api.calls(MOVE)).toBe(0)
  })

  it("shows the api's refusal under the field, and the entry keeps its name", async () => {
    const { user, api, router } = await openLibrary(libraryHref('Weekly plan.md'))

    const field = await rename(user, 'Weekly plan', 'progress')

    await waitFor(() => {
      expectRefused(field, 'progress.md already exists.')
    })
    expect(field).toHaveValue('progress')
    expect(api.library.notes['Weekly plan.md']).toBe(LIBRARY.notes['Weekly plan.md'])
    expect(router.history.location.pathname).toBe('/library/Weekly%20plan.md')

    await user.clear(field)
    await user.type(field, 'Monthly plan{Enter}')

    await expectUrl(router, '/library/Monthly%20plan.md')
  })
})

describe('Entry menu: Delete', () => {
  it('asks first, naming the entry and where it goes', async () => {
    const { user, api } = await openLibrary()

    const dialog = await askToDelete(user, 'Weekly plan')

    expect(dialog).toHaveTextContent(confirmation('Weekly plan'))
    expect(within(dialog).getByRole('button', { name: 'Move to trash' })).toBeInTheDocument()
    expect(api.calls(TRASH)).toBe(0)
  })

  it('keeps the entry when the learner cancels', async () => {
    const { user, api } = await openLibrary()

    const dialog = await askToDelete(user, 'Weekly plan')
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))

    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    expect(api.calls(TRASH)).toBe(0)
    expect(treeItem('Weekly plan')).toBeInTheDocument()
  })

  it('moves the entry to .trash once confirmed, and the tree drops it', async () => {
    const { user, api, router } = await openLibrary()

    const dialog = await askToDelete(user, 'Weekly plan')
    await user.click(within(dialog).getByRole('button', { name: 'Move to trash' }))

    await waitFor(() => {
      expect(queryTreeItem('Weekly plan')).not.toBeInTheDocument()
    })
    expect(api.calls(TRASH)).toBe(1)
    expect(api.library.notes['.trash/Weekly plan.md']).toBe(LIBRARY.notes['Weekly plan.md'])
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    expect(router.history.location.pathname).toBe('/library')
  })

  it('leaves the note once it is deleted, back to the panel', async () => {
    const { user, router } = await openLibrary(libraryHref('Weekly plan.md'))

    const dialog = await askToDelete(user, 'Weekly plan')
    await user.click(within(dialog).getByRole('button', { name: 'Move to trash' }))

    await expectUrl(router, '/library')
  })

  it('leaves the note when the folder holding it is deleted', async () => {
    const { user, api, router } = await openLibrary(libraryHref('Travel/Airport phrases.md'))

    const dialog = await askToDelete(user, 'Travel')
    expect(dialog).toHaveTextContent(confirmation('Travel'))
    await user.click(within(dialog).getByRole('button', { name: 'Move to trash' }))

    await expectUrl(router, '/library')
    expect(api.library.notes['.trash/Travel/Airport phrases.md']).toBeDefined()
    await waitFor(() => {
      expect(queryTreeItem('Travel')).not.toBeInTheDocument()
    })
  })

  it('stays on the open note when another entry is deleted', async () => {
    const { user, router } = await openLibrary(libraryHref('progress.md'))

    const dialog = await askToDelete(user, 'Weekly plan')
    await user.click(within(dialog).getByRole('button', { name: 'Move to trash' }))

    await waitFor(() => {
      expect(queryTreeItem('Weekly plan')).not.toBeInTheDocument()
    })
    expect(router.history.location.pathname).toBe('/library/progress.md')
  })

  it('deletes an exercise file', async () => {
    const { user, api } = await openLibrary()
    await clickEntry(user, 'exercises')

    const dialog = await askToDelete(user, 'past-simple-irregular')
    await user.click(within(dialog).getByRole('button', { name: 'Move to trash' }))

    await waitFor(() => {
      expect(queryTreeItem('past-simple-irregular')).not.toBeInTheDocument()
    })
    expect(api.library.notes['.trash/exercises/past-simple-irregular.md']).toBeDefined()
  })

  it("keeps the confirmation open with the api's reason when the trash is refused", async () => {
    const reason = 'The learning folder could not be written: Permission denied.'
    const api = fakeApi({ trashEntry: Response.json({ detail: reason }, { status: 422 }) })
    const { user, router } = await openLibrary(libraryHref('Weekly plan.md'), api)

    const dialog = await askToDelete(user, 'Weekly plan')
    await user.click(within(dialog).getByRole('button', { name: 'Move to trash' }))

    await waitFor(() => {
      expect(dialog).toHaveTextContent(reason)
    })
    expect(screen.getByRole('alertdialog')).toBe(dialog)
    expect(router.history.location.pathname).toBe('/library/Weekly%20plan.md')

    // The tree sits behind the modal confirmation: once it is gone, the entry is still there.
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(treeItem('Weekly plan')).toBeInTheDocument()
    expect(router.history.location.pathname).toBe('/library/Weekly%20plan.md')
  })
})

describe('Entry menu: the right-click menu', () => {
  it('renames from the right-click menu, without opening the note', async () => {
    const { user, api, router } = await openLibrary()

    const menu = await openContextMenu(user, 'Weekly plan')
    await user.click(menu.getByRole('menuitem', { name: 'Rename' }))
    const field = await findNameField()
    await waitFor(() => {
      expect(field).toHaveFocus()
    })
    await user.clear(field)
    await user.type(field, 'Monthly plan{Enter}')

    await waitFor(() => {
      expect(treeItem('Monthly plan')).toHaveFocus()
    })
    expect(api.sent.get(MOVE)).toEqual([{ source: 'Weekly plan.md', target: 'Monthly plan.md' }])
    expect(router.history.location.pathname).toBe('/library')
  })

  it('deletes from the right-click menu, once confirmed', async () => {
    const { user, api } = await openLibrary()

    const menu = await openContextMenu(user, 'Travel')
    await user.click(menu.getByRole('menuitem', { name: 'Delete' }))
    const dialog = await screen.findByRole('alertdialog')
    expect(dialog).toHaveTextContent(confirmation('Travel'))
    await user.click(within(dialog).getByRole('button', { name: 'Move to trash' }))

    await waitFor(() => {
      expect(queryTreeItem('Travel')).not.toBeInTheDocument()
    })
    expect(api.library.notes['.trash/Travel/Airport phrases.md']).toBeDefined()
  })

  it('opens on a long press, as on a phone', async () => {
    const { user, router } = await openLibrary()
    const label = within(treeItem('Weekly plan')).getByText(entryName('Weekly plan'))

    await user.pointer({ keys: '[TouchA>]', target: label })

    const menu = await screen.findByRole('menu', {}, { timeout: 2_000 })
    expect(within(menu).getByRole('menuitem', { name: 'Rename' })).toBeInTheDocument()
    expect(within(menu).getByRole('menuitem', { name: 'Delete' })).toBeInTheDocument()
    expect(router.history.location.pathname).toBe('/library')
  })

  it('disables the actions on a place the note-taker keeps, with the reason', async () => {
    const { user } = await openLibrary()

    const menu = await openContextMenu(user, 'progress')

    for (const action of ['Rename', 'Delete']) {
      const item = menu.getByRole('menuitem', { name: action })
      expectUnavailable(item)
      expect(item).toHaveAccessibleDescription(PROTECTED_REASON)
    }
  })
})

describe('Entry menu: a click or a key in the menu stays in the menu', () => {
  it('opens and toggles nothing when Rename or Delete is clicked', async () => {
    const { user, router } = await openLibrary()

    await chooseAction(user, 'Travel', 'Rename')
    expect(await findNameField()).toBeInTheDocument()
    await user.keyboard('{Escape}')
    expect(treeItem('Travel')).toHaveAttribute('aria-expanded', 'false')

    await chooseAction(user, 'Weekly plan', 'Delete')
    const dialog = await screen.findByRole('alertdialog')
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))

    expect(router.history.location.pathname).toBe('/library')
    expect(treeItem('Weekly plan')).toHaveAttribute('aria-selected', 'false')
    expect(treeItem('Travel')).toHaveAttribute('aria-expanded', 'false')
  })

  it('opens and toggles nothing when the menu is used by keyboard', async () => {
    const { user, router } = await openLibrary()

    const menu = await openEntryMenu(user, 'Travel')
    await user.keyboard('{ArrowDown}{ArrowDown}{End}{Home}{ArrowRight}{ArrowLeft}')
    expect(treeItem('Travel')).toHaveAttribute('aria-expanded', 'false')
    expect(menu.getByRole('menuitem', { name: 'Rename' })).toBeInTheDocument()
    await waitFor(() => {
      expect(menu.getByRole('menuitem', { name: 'Rename' })).toHaveFocus()
    })
    await user.keyboard('{Enter}')

    expect(await findNameField()).toHaveAccessibleName('New name for Travel')
    expect(treeItem('Travel')).toHaveAttribute('aria-expanded', 'false')
    expect(router.history.location.pathname).toBe('/library')
  })

  it('opens and toggles nothing when the right-click menu is used by keyboard', async () => {
    const { user, router } = await openLibrary()

    const menu = await openContextMenu(user, 'Travel')
    await user.keyboard('{ArrowDown}{ArrowRight}{ArrowLeft}{Home}')
    await waitFor(() => {
      expect(menu.getByRole('menuitem', { name: 'Rename' })).toHaveFocus()
    })
    await user.keyboard('{ArrowDown}{Enter}')

    const dialog = await screen.findByRole('alertdialog')
    expect(dialog).toHaveTextContent(confirmation('Travel'))
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(treeItem('Travel')).toHaveAttribute('aria-expanded', 'false')
    expect(router.history.location.pathname).toBe('/library')
  })

  it('leaves the tree as it is for keys pressed in the confirmation', async () => {
    const { user, api } = await openLibrary()

    const dialog = await askToDelete(user, 'Weekly plan')
    await waitFor(() => {
      expect(dialog).toContainElement(document.activeElement as HTMLElement)
    })
    await user.keyboard('{F2}{ArrowUp}{Home}{Delete}')

    expect(queryNameField()).not.toBeInTheDocument()
    expect(screen.getAllByRole('alertdialog')).toHaveLength(1)
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => {
      expect(treeItem('Weekly plan')).toHaveFocus()
    })
    expect(api.calls(TRASH)).toBe(0)
  })
})

describe('Entry menu: where focus goes', () => {
  it('goes back to the entry when the menu is closed with Esc', async () => {
    const { user } = await openLibrary()

    await openEntryMenu(user, 'Weekly plan')
    await user.keyboard('{Escape}')

    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
    await waitFor(() => {
      expect(treeItem('Weekly plan')).toHaveFocus()
    })
    expectTabStop('Weekly plan')
  })

  it('goes back to the entry when the right-click menu is closed with Esc', async () => {
    const { user } = await openLibrary()

    await openContextMenu(user, 'Travel')
    await user.keyboard('{Escape}')

    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
    await waitFor(() => {
      expect(treeItem('Travel')).toHaveFocus()
    })
  })

  it('goes where the learner clicks when a menu is left by clicking another entry', async () => {
    const { user, router } = await openLibrary()

    await openEntryMenu(user, 'Weekly plan')
    await clickEntry(user, 'progress')

    await expectUrl(router, '/library/progress.md')
    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
    await waitFor(() => {
      expect(treeItem('progress')).toHaveFocus()
    })
  })

  it("opens another entry's menu while one is open, and acts on that entry", async () => {
    const { user, router } = await openLibrary()

    await openEntryMenu(user, 'Weekly plan')
    await user.hover(treeItem('Travel'))
    await user.click(actionsButton('Travel'))

    const menu = await screen.findByRole('menu', { name: 'Actions for Travel' })
    expect(screen.getAllByRole('menu')).toEqual([menu])
    await user.click(within(menu).getByRole('menuitem', { name: 'Rename' }))

    const field = await findNameField()
    expect(field).toHaveAccessibleName('New name for Travel')
    await waitFor(() => {
      expect(field).toHaveFocus()
    })
    expect(treeItem('Travel')).toHaveAttribute('aria-expanded', 'false')
    expect(router.history.location.pathname).toBe('/library')
  })

  it('never makes the "⋯" a stop for Tab: the tree has one, its entry', async () => {
    const { user } = await openLibrary()
    focusEntry('guides')
    await user.keyboard('{ArrowRight}{ArrowDown}')

    const visited: Element[] = []
    act(() => {
      searchBox().focus()
    })
    for (let step = 0; step < 6; step += 1) {
      await user.tab()
      if (document.activeElement) visited.push(document.activeElement)
    }

    const menuButtons = screen.getAllByRole('button', { name: /^Actions for/ })
    expect(visited.filter((element) => menuButtons.includes(element as HTMLElement))).toEqual([])
    expect(visited).toContain(treeItem('grammar'))
    for (const button of menuButtons) expect(button).toHaveAttribute('tabindex', '-1')
  })
})

describe('Entry menu: Delete while it is sent', () => {
  it('sends one request however often "Move to trash" is pressed, and keeps focus on it', async () => {
    let release: () => void = () => undefined
    const held = new Promise<void>((resolve) => {
      release = resolve
    })
    const api: FakeApi = fakeApi({
      trashEntry: () =>
        held.then(() => {
          api.library.notes['.trash/Weekly plan.md'] = api.library.notes['Weekly plan.md'] ?? ''
          delete api.library.notes['Weekly plan.md']
          return Response.json({ trashed_to: '.trash/Weekly plan.md' })
        }),
    })
    const { user } = await openLibrary('/library', api)

    const dialog = await askToDelete(user, 'Weekly plan')
    const confirm = within(dialog).getByRole('button', { name: 'Move to trash' })
    await user.click(confirm)
    await waitFor(() => {
      expect(confirm).toHaveAttribute('aria-disabled', 'true')
    })
    expect(confirm).toHaveFocus()
    await user.click(confirm)
    await user.keyboard('{Enter}')

    expect(api.calls(TRASH)).toBe(1)
    release()
    await waitFor(() => {
      expect(queryTreeItem('Weekly plan')).not.toBeInTheDocument()
    })
    expect(api.calls(TRASH)).toBe(1)
  })
})

describe('Entry menu: what a rename changes besides the name', () => {
  it('keeps a renamed folder open, and remembers it open under its new name', async () => {
    const api = fakeApi()
    api.library.folders.push('Travel/Peru')
    api.library.notes['Travel/Peru/Lima.md'] = '# Lima\n'
    const { user } = await openLibrary('/library', api)
    await clickEntry(user, 'Travel')
    await clickEntry(user, 'Peru')

    await rename(user, 'Travel', 'Trips')

    await waitFor(() => {
      expect(treeItem('Trips')).toHaveAttribute('aria-expanded', 'true')
    })
    expect(treeItem('Peru')).toHaveAttribute('aria-expanded', 'true')
    expect(treeItem('Lima')).toBeInTheDocument()
    const stored = JSON.parse(window.localStorage.getItem(EXPANDED_KEY) ?? '[]') as string[]
    expect(stored).toEqual(expect.arrayContaining(['Trips', 'Trips/Peru']))
    expect(stored).not.toContain('Travel')
    expect(stored).not.toContain('Travel/Peru')
  })

  it('keeps editing mode on the renamed open note, and Back does not lead to its old name', async () => {
    const { user, router } = await openLibrary()
    await act(() =>
      router.navigate({
        to: '/library/$',
        params: { _splat: 'Weekly plan.md' },
        search: { mode: 'edit' },
      }),
    )

    await rename(user, 'Weekly plan', 'Monthly plan')

    await expectUrl(router, '/library/Monthly%20plan.md')
    expect(router.state.location.search).toEqual({ mode: 'edit' })
    act(() => {
      router.history.back()
    })
    await expectUrl(router, '/library')
  })

  it('gives focus to the entry under its new name', async () => {
    const { user } = await openLibrary()

    await rename(user, 'Travel', 'Trips')

    await waitFor(() => {
      expect(treeItem('Trips')).toHaveFocus()
    })
    expectTabStop('Trips')
  })

  it("shows the api's refusal only while the field holds the name it refused", async () => {
    const { user } = await openLibrary()

    const field = await rename(user, 'Weekly plan', 'progress')
    await waitFor(() => {
      expectRefused(field, 'progress.md already exists.')
    })

    await user.type(field, 'x')
    expect(field).not.toHaveAttribute('aria-invalid')
    expect(field).not.toHaveAccessibleDescription()

    await user.type(field, '{Backspace}')
    expectRefused(field, 'progress.md already exists.')
  })
})

describe('Entry menu: names with spaces, accents, capitals, #, % and ? (Review Focus 3)', () => {
  it('renames the open note to such a name, and its URL opens it again', async () => {
    const odd = 'Plan #1: 100% sí?.md'
    const { user, api, router, unmount } = await openLibrary(libraryHref('Weekly plan.md'))

    await rename(user, 'Weekly plan', 'Plan #1: 100% sí?')

    await expectUrl(router, libraryHref(odd))
    expect(api.sent.get(MOVE)).toEqual([{ source: 'Weekly plan.md', target: odd }])
    expect(api.library.notes[odd]).toBe(LIBRARY.notes['Weekly plan.md'])
    unmount()

    await openLibrary(libraryHref(odd), api)
    expect(treeItem('Plan #1: 100% sí?')).toHaveAttribute('aria-selected', 'true')
  })

  it('deletes the open note from its right-click menu, and leaves it', async () => {
    const { user, api, router } = await openLibrary(ODD_NOTE_URL)

    const menu = await openContextMenu(user, 'Guía #2 100%?')
    await user.click(menu.getByRole('menuitem', { name: 'Delete' }))
    const dialog = await screen.findByRole('alertdialog')
    expect(dialog).toHaveTextContent(confirmation('Guía #2 100%?'))
    await user.click(within(dialog).getByRole('button', { name: 'Move to trash' }))

    await expectUrl(router, '/library')
    expect(api.library.notes[`.trash/${ODD_NOTE}`]).toBe(LIBRARY.notes[ODD_NOTE])
    expect(api.library.notes[ODD_NOTE]).toBeUndefined()
    await waitFor(() => {
      expect(queryTreeItem('Guía #2 100%?')).not.toBeInTheDocument()
    })
  })

  it('renames a folder with such a name, holding the open note, and the URL follows', async () => {
    const api = fakeApi()
    api.library.folders.push('Más #1 50%?')
    api.library.notes['Más #1 50%?/Ñandú.md'] = '# Ñandú\n'
    const { user, router } = await openLibrary(libraryHref('Más #1 50%?/Ñandú.md'), api)

    await rename(user, 'Más #1 50%?', 'Menos #2 5%?')

    await expectUrl(router, libraryHref('Menos #2 5%?/Ñandú.md'))
    expect(api.sent.get(MOVE)).toEqual([{ source: 'Más #1 50%?', target: 'Menos #2 5%?' }])
    await waitFor(() => {
      expect(treeItem('Ñandú')).toHaveAttribute('aria-selected', 'true')
    })
  })
})
