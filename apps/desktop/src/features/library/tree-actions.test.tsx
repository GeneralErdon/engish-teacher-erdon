import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { LIBRARY, ODD_NOTE, ODD_NOTE_URL, fakeApi } from '@/test/fake-api'
import {
  expectBefore,
  expectRefused,
  expectUrl,
  filesColumn,
  findNameField,
  findTree,
  openLibrary,
  queryNameField,
  treeItem,
  type Router,
} from '@/test/library'
import { setViewportWidth } from '@/test/match-media'
import { renderApp } from '@/test/render-app'

import { libraryHref } from './use-library'

const WRITE = 'PUT /v1/library/file'
const FOLDERS = 'POST /v1/library/folders'
const PHONE_WIDTH = 390

/** The note opened in editing mode: its URL, and `?mode=edit` (the note page reads it). */
async function expectEditing(router: Router, path: string) {
  await expectUrl(router, libraryHref(path))
  await waitFor(() => {
    expect(router.state.location.search).toMatchObject({ mode: 'edit' })
  })
}

describe('Tree actions: where they are', () => {
  it('puts "New note" and "New folder" above the tree in the Files column', async () => {
    const { tree } = await openLibrary()

    const newNote = filesColumn().getByRole('button', { name: 'New note' })
    const newFolder = filesColumn().getByRole('button', { name: 'New folder' })
    expectBefore(newNote, tree)
    expectBefore(newFolder, tree)
  })

  it("puts them in the phone's drawer too", async () => {
    setViewportWidth(PHONE_WIDTH)
    const { user } = renderApp('/library')

    await user.click(await screen.findByRole('button', { name: 'Files' }))

    const drawer = within(await screen.findByRole('dialog', { name: 'Files' }))
    const tree = await findTree(drawer)
    expectBefore(drawer.getByRole('button', { name: 'New note' }), tree)
    expectBefore(drawer.getByRole('button', { name: 'New folder' }), tree)
  })

  it('offers "New note" in an empty learning folder, so the first note can be made', async () => {
    const api = fakeApi()
    api.library = { folders: [], notes: {} }
    const { user, router } = renderApp('/library', api)
    const column = within(await screen.findByRole('navigation', { name: 'Files' }))
    await column.findByText('No notes yet.')

    await user.click(column.getByRole('button', { name: 'New note' }))
    await user.type(await findNameField(), 'First steps{Enter}')

    await expectEditing(router, 'First steps.md')
    expect(api.library.notes['First steps.md']).toBe('')
    await waitFor(() => {
      expect(treeItem('First steps')).toHaveAttribute('aria-selected', 'true')
    })
  })
})

describe('Tree actions: New note', () => {
  it('creates an empty note at the root from the panel, and opens it in editing mode', async () => {
    const { user, api, router } = await openLibrary()

    await user.click(filesColumn().getByRole('button', { name: 'New note' }))
    const field = await findNameField()
    // The name is typed in place, right away.
    expect(field).toHaveFocus()
    expect(field).toHaveValue('')
    await user.type(field, 'Hotel{Enter}')

    await expectEditing(router, 'Hotel.md')
    expect(api.sent.get(WRITE)).toEqual([{ path: 'Hotel.md', text: '', version: null }])
    expect(api.library.notes['Hotel.md']).toBe('')
    await waitFor(() => {
      expect(treeItem('Hotel')).toHaveAttribute('aria-selected', 'true')
    })
    expect(queryNameField()).not.toBeInTheDocument()
  })

  it("creates in the open note's folder", async () => {
    const { user, api, router } = await openLibrary(libraryHref('Travel/Airport phrases.md'))

    await user.click(filesColumn().getByRole('button', { name: 'New note' }))
    await user.type(await findNameField(), 'Hotel{Enter}')

    await expectEditing(router, 'Travel/Hotel.md')
    expect(api.sent.get(WRITE)).toEqual([{ path: 'Travel/Hotel.md', text: '', version: null }])
    await waitFor(() => {
      expect(treeItem('Hotel')).toHaveAttribute('aria-selected', 'true')
    })
    expect(treeItem('Travel')).toHaveAttribute('aria-expanded', 'true')
  })

  it("creates in a nested folder: the open note's own", async () => {
    const { user, api, router } = await openLibrary(libraryHref('guides/grammar/past-simple.md'))

    await user.click(filesColumn().getByRole('button', { name: 'New note' }))
    await user.type(await findNameField(), 'Irregular verbs{Enter}')

    await expectEditing(router, 'guides/grammar/Irregular verbs.md')
    expect(api.library.notes['guides/grammar/Irregular verbs.md']).toBe('')
  })

  it('adds .md only when the name lacks it', async () => {
    const { user, api, router } = await openLibrary()

    await user.click(filesColumn().getByRole('button', { name: 'New note' }))
    await user.type(await findNameField(), 'Hotel.md{Enter}')

    await expectEditing(router, 'Hotel.md')
    expect(api.sent.get(WRITE)).toEqual([{ path: 'Hotel.md', text: '', version: null }])
  })

  // Review Focus 3: created, then opened by its URL, encoded segment by segment.
  it('creates a note named with spaces, an accent, #, % and ?', async () => {
    const { user, api, router } = await openLibrary(ODD_NOTE_URL)
    const name = 'Guía #3 50%?'

    await user.click(filesColumn().getByRole('button', { name: 'New note' }))
    await user.type(await findNameField(), `${name}{Enter}`)

    await expectEditing(router, `guides/${name}.md`)
    expect(api.sent.get(WRITE)).toEqual([{ path: `guides/${name}.md`, text: '', version: null }])
    await waitFor(() => {
      expect(treeItem(name)).toHaveAttribute('aria-selected', 'true')
    })
  })

  it('creates at the root when the open note is not in the tree', async () => {
    const { user, api, router } = await openLibrary(libraryHref('Gone/Old note.md'))

    await user.click(filesColumn().getByRole('button', { name: 'New note' }))
    await user.type(await findNameField(), 'Hotel{Enter}')

    await expectEditing(router, 'Hotel.md')
    expect(api.library.notes['Hotel.md']).toBe('')
  })

  it('refuses a name that exists, under the field, and changes nothing', async () => {
    const { user, api, router } = await openLibrary(libraryHref('Travel/Airport phrases.md'))
    const before = LIBRARY.notes['Travel/Airport phrases.md']

    await user.click(filesColumn().getByRole('button', { name: 'New note' }))
    const field = await findNameField()
    await user.type(field, 'Airport phrases{Enter}')

    await waitFor(() => {
      expectRefused(field, /Airport phrases(\.md)? already exists/)
    })
    expect(api.library.notes['Travel/Airport phrases.md']).toBe(before)
    expect(router.history.location.pathname).toBe(libraryHref('Travel/Airport phrases.md'))
    // What was typed stays, to be corrected.
    expect(field).toHaveValue('Airport phrases')

    await user.clear(field)
    await user.type(field, 'Airport phrases 2{Enter}')

    await expectEditing(router, 'Travel/Airport phrases 2.md')
    expect(api.library.notes['Travel/Airport phrases 2.md']).toBe('')
  })

  it('cancels with Esc: nothing is created, and focus goes back to "New note"', async () => {
    const { user, api, router } = await openLibrary()
    const newNote = filesColumn().getByRole('button', { name: 'New note' })

    await user.click(newNote)
    await user.type(await findNameField(), 'Hotel')
    await user.keyboard('{Escape}')

    expect(queryNameField()).not.toBeInTheDocument()
    expect(newNote).toHaveFocus()
    expect(api.calls(WRITE)).toBe(0)
    expect(api.library.notes['Hotel.md']).toBeUndefined()
    expect(router.history.location.pathname).toBe('/library')
  })
})

describe('Tree actions: New folder', () => {
  it('makes a folder at the root from the panel, and stays on the panel', async () => {
    const { user, api, router } = await openLibrary()

    await user.click(filesColumn().getByRole('button', { name: 'New folder' }))
    const field = await findNameField()
    expect(field).toHaveFocus()
    await user.type(field, 'Grammar notes{Enter}')

    await waitFor(() => {
      expect(treeItem('Grammar notes')).toHaveAttribute('aria-expanded')
    })
    // A folder gets no `.md`.
    expect(api.sent.get(FOLDERS)).toEqual([{ path: 'Grammar notes' }])
    expect(api.library.folders).toContain('Grammar notes')
    expect(queryNameField()).not.toBeInTheDocument()
    expect(router.history.location.pathname).toBe('/library')
  })

  it("makes it in the open note's folder", async () => {
    const { user, api, router } = await openLibrary(libraryHref('Travel/Airport phrases.md'))

    await user.click(filesColumn().getByRole('button', { name: 'New folder' }))
    await user.type(await findNameField(), 'Peru{Enter}')

    await waitFor(() => {
      expect(treeItem('Peru')).toHaveAttribute('aria-level', '2')
    })
    expect(api.sent.get(FOLDERS)).toEqual([{ path: 'Travel/Peru' }])
    expect(router.history.location.pathname).toBe(libraryHref('Travel/Airport phrases.md'))
  })

  it("refuses a folder that exists with the api's message, under the field", async () => {
    const { user, api } = await openLibrary()

    await user.click(filesColumn().getByRole('button', { name: 'New folder' }))
    const field = await findNameField()
    await user.type(field, 'Travel{Enter}')

    await waitFor(() => {
      expectRefused(field, 'Travel already exists.')
    })
    expect(field).toHaveValue('Travel')
    expect(api.library.folders.filter((folder) => folder === 'Travel')).toEqual(['Travel'])
  })

  it('cancels with Esc', async () => {
    const { user, api } = await openLibrary()

    await user.click(filesColumn().getByRole('button', { name: 'New folder' }))
    await user.type(await findNameField(), 'Peru')
    await user.keyboard('{Escape}')

    expect(queryNameField()).not.toBeInTheDocument()
    expect(api.calls(FOLDERS)).toBe(0)
  })

  // Review Focus 3: the open note's folder, found from a URL with %, # and ?.
  it('makes it beside a note named with spaces, an accent, #, % and ?, which stays open', async () => {
    const { user, api } = await openLibrary(ODD_NOTE_URL)

    await user.click(filesColumn().getByRole('button', { name: 'New folder' }))
    await user.type(await findNameField(), 'Más guías{Enter}')

    await waitFor(() => {
      expect(treeItem('Más guías')).toHaveAttribute('aria-level', '2')
    })
    expect(api.sent.get(FOLDERS)).toEqual([{ path: 'guides/Más guías' }])
    expect(treeItem(ODD_NOTE.slice('guides/'.length, -'.md'.length))).toHaveAttribute(
      'aria-selected',
      'true',
    )
  })
})

describe('Tree actions: where the new entry goes, and refusals', () => {
  it('says under the field which folder the new entry goes in', async () => {
    const { user, unmount } = await openLibrary(libraryHref('guides/grammar/past-simple.md'))

    await user.click(filesColumn().getByRole('button', { name: 'New note' }))
    await findNameField()
    expect(filesColumn().getByText('In guides/grammar')).toBeVisible()
    await user.click(filesColumn().getByRole('button', { name: 'New folder' }))
    expect(await findNameField()).toHaveAccessibleName('Name of the new folder')
    expect(filesColumn().getByText('In guides/grammar')).toBeVisible()
    unmount()

    const root = await openLibrary()
    await root.user.click(filesColumn().getByRole('button', { name: 'New note' }))
    await findNameField()
    expect(filesColumn().getByText('In your learning folder')).toBeVisible()
  })

  it('starts again with an empty field when the other button is pressed', async () => {
    const { user, api } = await openLibrary()

    await user.click(filesColumn().getByRole('button', { name: 'New note' }))
    await user.type(await findNameField(), 'Half')
    await user.click(filesColumn().getByRole('button', { name: 'New folder' }))

    const field = await findNameField()
    expect(field).toHaveAccessibleName('Name of the new folder')
    expect(field).toHaveValue('')
    expect(field).toHaveFocus()
    expect(screen.getAllByRole('textbox', { name: /name/i })).toEqual([field])
    expect(api.calls(WRITE)).toBe(0)
  })

  it("shows the api's reason when the new note cannot be written, and opens nothing", async () => {
    const reason = 'The learning folder could not be written: Permission denied.'
    const api = fakeApi({ writeFile: Response.json({ detail: reason }, { status: 422 }) })
    const { user, router } = await openLibrary('/library', api)

    await user.click(filesColumn().getByRole('button', { name: 'New note' }))
    const field = await findNameField()
    await user.type(field, 'Hotel{Enter}')

    await waitFor(() => {
      expectRefused(field, reason)
    })
    expect(field).not.toHaveAccessibleDescription(/already exists/)
    expect(router.history.location.pathname).toBe('/library')
  })

  it("shows the api's reason when the new folder cannot be made", async () => {
    const reason = 'The learning folder could not be written: Permission denied.'
    const api = fakeApi({ newFolder: Response.json({ detail: reason }, { status: 422 }) })
    const { user } = await openLibrary('/library', api)

    await user.click(filesColumn().getByRole('button', { name: 'New folder' }))
    const field = await findNameField()
    await user.type(field, 'Peru{Enter}')

    await waitFor(() => {
      expectRefused(field, reason)
    })
    expect(field).toHaveValue('Peru')
  })

  it("refuses a name holding a NUL character with the api's reason, and creates nothing", async () => {
    const { user, api, router } = await openLibrary()

    await user.click(filesColumn().getByRole('button', { name: 'New note' }))
    const field = await findNameField()
    await user.click(field)
    await user.paste('Hotel\u0000plan')
    await user.keyboard('{Enter}')

    await waitFor(() => {
      expectRefused(field, /holds a character a path cannot have/)
    })
    expect(Object.keys(api.library.notes).filter((path) => path.startsWith('Hotel'))).toEqual([])
    expect(router.history.location.pathname).toBe('/library')
  })
})

describe('Tree actions: the note page reads only one mode from the URL', () => {
  // What `Route.useSearch()` gives the note page: the route's search, once validated.
  it.each([
    ['?mode=edit', { mode: 'edit' }],
    ['?mode=read', {}],
    ['?mode=EDIT', {}],
    ['', {}],
  ])('reads %s as %o', async (query, search) => {
    const { router } = renderApp(`${libraryHref('Weekly plan.md')}${query}`)

    await findTree()
    const note = router.state.matches.find((match) => match.routeId === '/library/$')
    expect(note?.search).toEqual(search)
  })
})
