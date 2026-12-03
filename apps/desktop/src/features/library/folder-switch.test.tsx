import { act, screen, waitFor, within } from '@testing-library/react'
import type { UserEvent } from '@testing-library/user-event'
import { describe, expect, it } from 'vitest'

import type { Schemas } from '@/lib/api/client'
import { currentEditor, findEditor, textOf } from '@/test/editor'
import {
  API_HOME,
  DASHBOARD,
  LIBRARY,
  NOTES_DIR,
  fakeApi,
  type FakeApi,
  type LibraryFolder,
} from '@/test/fake-api'
import {
  ROOT,
  clickEntry,
  expectShown,
  findTree,
  openLibrary,
  queryTreeItem,
  searchBox,
} from '@/test/library'
import { FILE_ROUTE, openNote } from '@/test/note'
import { DASHBOARD_ROUTE, figure, holding, itemsOf, openPanel, panel, part } from '@/test/panel'

import { libraryHref } from './use-library'

/**
 * The library after the learning folder is switched in Settings: what it shows is the new
 * folder's, read anew, never what the cache kept of the folder before (its tree, its figures,
 * its notes, its search results), even for a moment, and even when the new folder cannot be read.
 */

const TREE_ROUTE = 'GET /v1/library/tree'

/** Another learning folder, saved in Settings. */
const SPANISH_FOLDER = `${API_HOME}/spanish`
/** `Weekly plan.md` there: the same path as in `LIBRARY`, other text. */
const SPANISH_PLAN = '# Weekly plan\n\n- Lunes: los verbos irregulares\n- Viernes: el dictado\n'
const SPANISH: LibraryFolder = {
  notes: {
    'Weekly plan.md': SPANISH_PLAN,
    'Viajes/Phrases for the hotel.md': '# Phrases for the hotel\n\n¿A qué hora es el desayuno?\n',
  },
  folders: ['Viajes'],
}
/** `SPANISH` at its root, as the tree shows it. */
const SPANISH_ROOT = ['Viajes', 'Weekly plan'] as const
const SPANISH_DASHBOARD: Schemas['Dashboard'] = {
  ...DASHBOARD,
  streak_days: 1,
  week_sessions: 1,
  week_minutes: 9,
  exercises: { judged: 0, right: 0, to_do: 0 },
  goals: [{ id: null, title: 'Pedir comida en un restaurante' }],
  mistakes: [],
  recent: [],
}

/** Entries of `LIBRARY` that `SPANISH` does not have. */
const ONLY_IN_LIBRARY = ['exercises', 'guides', 'sessions', 'Travel', 'progress'] as const
/** Words of `DASHBOARD` that `SPANISH_DASHBOARD` does not have. */
const ONLY_IN_DASHBOARD = [
  'Order food at a restaurant',
  'Past simple: irregular verbs',
  'A job interview',
] as const

/** The api with `LIBRARY` in use (the environment's folder) and `SPANISH` at `SPANISH_FOLDER`. */
function twoFolders(api: FakeApi = fakeApi()) {
  api.learningFolders.set(SPANISH_FOLDER, {
    library: structuredClone(SPANISH),
    dashboard: structuredClone(SPANISH_DASHBOARD),
  })
  return api
}

/** The api with `SPANISH_FOLDER` saved and in use, and `LIBRARY` back at the default folder. */
function spanishInUse() {
  const api = fakeApi()
  api.notebook = { ...api.notebook, folder: SPANISH_FOLDER, folder_source: 'saved' }
  api.library = structuredClone(SPANISH)
  api.dashboard = structuredClone(SPANISH_DASHBOARD)
  api.learningFolders.set(NOTES_DIR, {
    library: structuredClone(LIBRARY),
    dashboard: structuredClone(DASHBOARD),
  })
  return api
}

/** The api's 422 when the folder in use cannot be read. */
const UNREADABLE = 'The learning folder could not be read: Permission denied.'
const refused = () => Response.json({ detail: UNREADABLE }, { status: 422 })

const sidebar = () => {
  const [main] = screen.getAllByRole('navigation', { name: 'Main' })
  if (!main) throw new Error('no navigation')
  return within(main)
}

/** Settings' Learning folder block. */
const folderBlock = () => within(screen.getByRole('region', { name: 'Learning folder' }))

/** To Settings by the sidebar, once the Learning folder block shows the folder in use. */
async function toSettings(user: UserEvent) {
  await user.click(sidebar().getByRole('link', { name: 'Settings' }))
  await screen.findByRole('heading', { name: 'Learning folder', level: 3 })
  await screen.findByRole('textbox', { name: 'Folder' })
}

/** Settings saves `folder` as the learning folder, and says so (Use default is offered). */
async function saveFolder(user: UserEvent, folder: string) {
  await toSettings(user)
  const field = folderBlock().getByRole('textbox', { name: 'Folder' })
  await user.clear(field)
  await user.type(field, folder)
  await user.click(folderBlock().getByRole('button', { name: 'Save' }))
  await waitFor(() => {
    expect(folderBlock().getByRole('textbox', { name: 'Folder' })).toHaveValue(folder)
  })
  await folderBlock().findByRole('button', { name: 'Use default' })
}

/** Settings goes back to the default folder ("Use default"), and says so. */
async function useDefault(user: UserEvent) {
  await toSettings(user)
  await user.click(folderBlock().getByRole('button', { name: 'Use default' }))
  await waitFor(() => {
    expect(folderBlock().queryByRole('button', { name: 'Use default' })).not.toBeInTheDocument()
  })
  expect(folderBlock().getByRole('textbox', { name: 'Folder' })).toHaveValue('')
}

/** Back to the library by the sidebar, once its panel's heading shows. */
async function toLibrary(user: UserEvent) {
  await user.click(sidebar().getByRole('link', { name: 'Library' }))
  await screen.findByRole('heading', { level: 1, name: 'Progress' })
}

/** The entries of `names` the page shows (none, when they are all gone). */
const shownOf = (names: readonly string[]) => names.filter((name) => queryTreeItem(name) !== null)

describe('The library after the learning folder is switched in Settings', () => {
  it("shows the new folder's tree and figures, never the old folder's, while they are read", async () => {
    const api = twoFolders()
    const { user } = await openPanel(api)
    await findTree()
    expectShown(ROOT)
    // A note opened too: its read is in the cache as well.
    await clickEntry(user, 'Weekly plan')
    await screen.findByRole('region', { name: 'Weekly plan' })

    await saveFolder(user, SPANISH_FOLDER)
    const tree = holding(api, TREE_ROUTE)
    const figures = holding(api, DASHBOARD_ROUTE)
    await toLibrary(user)
    await waitFor(() => {
      expect(tree.arrived.length + figures.arrived.length).toBeGreaterThanOrEqual(2)
    })

    // The new folder is being read: nothing of the old one stands in for it meanwhile.
    expect(shownOf(ONLY_IN_LIBRARY)).toEqual([])
    for (const words of ONLY_IN_DASHBOARD) expect(panel()).not.toHaveTextContent(words)

    tree.release()
    figures.release()
    await waitFor(() => {
      expectShown(SPANISH_ROOT)
    })
    await waitFor(() => {
      expect(part('This week')).toHaveTextContent(figure(1, 'conversation'))
    })
    expect(itemsOf('Active goals').map((item) => item.textContent)).toEqual([
      'Pedir comida en un restaurante',
    ])
    for (const words of ONLY_IN_DASHBOARD) expect(panel()).not.toHaveTextContent(words)
  })

  it("shows the default folder's tree and figures again after Use default, never the saved folder's", async () => {
    const api = spanishInUse()
    const { user } = await openPanel(api)
    await findTree()
    expectShown(SPANISH_ROOT)

    await useDefault(user)
    const tree = holding(api, TREE_ROUTE)
    const figures = holding(api, DASHBOARD_ROUTE)
    await toLibrary(user)
    await waitFor(() => {
      expect(tree.arrived.length + figures.arrived.length).toBeGreaterThanOrEqual(2)
    })

    expect(shownOf(['Viajes'])).toEqual([])
    expect(panel()).not.toHaveTextContent('Pedir comida en un restaurante')

    tree.release()
    figures.release()
    await waitFor(() => {
      expectShown(ROOT)
    })
    await waitFor(() => {
      expect(part('This week')).toHaveTextContent(figure(3, 'conversations'))
    })
    expect(panel()).not.toHaveTextContent('Pedir comida en un restaurante')
  })

  it("says the new folder cannot be read, in the api's words, instead of showing the old tree and figures", async () => {
    const BROKEN = `${API_HOME}/broken`
    const api: FakeApi = fakeApi({
      libraryTree: () => (api.notebook.folder === BROKEN ? refused() : undefined),
      dashboard: () => (api.notebook.folder === BROKEN ? refused() : undefined),
    })
    const { user } = await openPanel(api)
    await findTree()

    await saveFolder(user, BROKEN)
    const reads = api.calls(TREE_ROUTE)
    await toLibrary(user)
    await waitFor(() => {
      expect(api.calls(TREE_ROUTE)).toBeGreaterThan(reads)
    })

    const files = within(screen.getByRole('navigation', { name: 'Files' }))
    await waitFor(() => {
      expect(shownOf(ROOT)).toEqual([])
      expect(files.getByText('The learning folder could not be listed.')).toBeVisible()
    })
    expect(files.getByText(UNREADABLE)).toBeVisible()
    expect(files.queryByRole('tree')).not.toBeInTheDocument()

    await waitFor(() => {
      for (const words of ONLY_IN_DASHBOARD) expect(panel()).not.toHaveTextContent(words)
      expect(within(panel()).getByText(UNREADABLE)).toBeVisible()
    })
  })

  it('reads a note of the old folder anew when its editing-mode URL is opened again', async () => {
    const api = twoFolders()
    const PLAN = 'Weekly plan.md'
    const { user, router } = await openNote(PLAN, { api, url: `${libraryHref(PLAN)}?mode=edit` })
    expect(textOf(await findEditor())).toBe(LIBRARY.notes[PLAN])

    await saveFolder(user, SPANISH_FOLDER)
    const reads = api.calls(FILE_ROUTE)
    // Back to the note, as it was left: in editing mode.
    act(() => {
      router.history.back()
    })

    await findEditor()
    await waitFor(() => {
      expect(textOf(currentEditor())).toBe(SPANISH_PLAN)
    })
    expect(api.calls(FILE_ROUTE)).toBeGreaterThan(reads)
  })

  it("finds the new folder's notes when the same words are searched again", async () => {
    const api = twoFolders()
    const { user } = await openLibrary('/library', api)
    const titles = async () => {
      const listbox = await screen.findByRole('listbox', { name: 'Search results' })
      return within(listbox)
        .getAllByRole('option')
        .map((option) => option.firstElementChild?.textContent)
    }
    await user.type(searchBox(), 'phrases')
    await waitFor(async () => {
      expect(await titles()).toEqual(['Airport phrases'])
    })

    await saveFolder(user, SPANISH_FOLDER)
    await toLibrary(user)
    await findTree()
    await user.type(searchBox(), 'phrases')

    await waitFor(async () => {
      expect(await titles()).toEqual(['Phrases for the hotel'])
    })
  })
})
