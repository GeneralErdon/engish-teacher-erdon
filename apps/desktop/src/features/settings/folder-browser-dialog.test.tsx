import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent, { type UserEvent } from '@testing-library/user-event'
import { describe, expect, it, vi } from 'vitest'

import {
  API_HOME,
  API_WORKDIR,
  NOTES_DIR,
  fakeApi,
  notListable,
  pending,
  unreachable,
  type FakeApi,
} from '@/test/fake-api'
import {
  FOLDER_BROWSER_TITLE,
  UNREACHABLE_MESSAGE,
  breadcrumb,
  browseButton,
  browserClosed,
  browserShown,
  crumbButtons,
  folderButton,
  folderList,
  folderNames,
  expectAt,
  folderRequests,
  holdingFolders,
  pathsSent,
  shownAt,
  upButton,
  useThisFolder,
} from '@/test/folder-browser'
import { pause } from '@/test/panel'

import { FolderBrowserDialog } from './folder-browser-dialog'

const NOTES = `${API_HOME}/notes`
const SPANISH = `${NOTES}/Spanish`
/** A folder the api's user cannot open: listed in the home, refused when opened. */
const PRIVATE = `${API_HOME}/private`
/** A name with a space, an accent, `#`, `%` and `?`: each must be sent encoded. */
const ODD_NAME = 'Guía #2 100%?'
const ODD = `${NOTES}/${ODD_NAME}`

/** An api whose home also holds `private`, which its user cannot read. */
function withPrivate(api: FakeApi = fakeApi()) {
  api.computerFolders.push(PRIVATE)
  api.unreadableFolders.add(PRIVATE)
  return api
}

/** The "Browse…" button and its dialog on their own, starting at `start`, against `api`. */
function renderBrowser(start: string, api: FakeApi = fakeApi()) {
  vi.stubGlobal('fetch', api.fetch)
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  })
  const onPick = vi.fn<(path: string) => void>()
  const user = userEvent.setup()
  const ui = (from: string) => (
    <QueryClientProvider client={queryClient}>
      <FolderBrowserDialog start={from} onPick={onPick} />
    </QueryClientProvider>
  )
  const view = render(ui(start))
  /** The field's text changes to `next` (while the dialog is closed, as the field is behind it). */
  const setStart = (next: string) => {
    view.rerender(ui(next))
  }
  return { ...view, api, onPick, user, setStart }
}

/** The folder browser, opened with "Browse…". */
async function openBrowser(start: string, api: FakeApi = fakeApi()) {
  const view = renderBrowser(start, api)
  await view.user.click(browseButton())
  const dialog = await screen.findByRole('dialog', { name: FOLDER_BROWSER_TITLE })
  return { ...view, dialog }
}

/** The last `path` sent, once `count` listings have been asked for. */
async function lastPathSent(api: FakeApi, count: number) {
  await waitFor(() => {
    expect(folderRequests(api)).toHaveLength(count)
  })
  return pathsSent(api).at(-1)
}

/** The query string carries `path` alone, with nothing in it left unencoded. */
function expectEncoded(query: string | undefined) {
  expect(query).toMatch(/^path=[^ #?&]+$/)
  expect(query).not.toMatch(/%(?![0-9A-Fa-f]{2})/)
}

describe('FolderBrowserDialog: opening', () => {
  it('"Browse…" opens a dialog titled "Folders on the computer that runs the api"', async () => {
    const { api, user } = renderBrowser(NOTES)

    // Nothing is listed until the learner asks.
    expect(browserShown()).not.toBeInTheDocument()
    expect(folderRequests(api)).toEqual([])

    await user.click(browseButton())

    const dialog = await screen.findByRole('dialog', { name: FOLDER_BROWSER_TITLE })
    expect(within(dialog).getByRole('heading', { name: FOLDER_BROWSER_TITLE })).toBeInTheDocument()
    await shownAt(dialog, NOTES)
  })

  it('starts at `start`, sent as `path`', async () => {
    const { api, dialog } = await openBrowser(NOTES)

    await shownAt(dialog, NOTES)
    expect(folderNames(dialog)).toEqual(['Spanish'])
    expect(pathsSent(api)[0]).toBe(NOTES)
  })

  it('a blank start sends no `path` at all, and opens at the folder in use', async () => {
    const { api, dialog } = await openBrowser('')

    await shownAt(dialog, NOTES_DIR)
    expect(folderNames(dialog)).toEqual(['exercises', 'guides', 'sessions'])
    // `?path=` would list the api's working folder instead: the parameter is left out.
    const [first] = folderRequests(api)
    expect(first).toEqual({ query: '', keys: [], path: null })
  })

  it.each([
    { start: '   ', sent: null, at: NOTES_DIR },
    { start: '  ~/notes  ', sent: '~/notes', at: NOTES },
  ])(
    'sends `start` without the spaces around it, and only spaces as nothing ($start)',
    async ({ start, sent, at }) => {
      const { api, dialog } = await openBrowser(start)

      // The api's own path is shown: `~` expanded.
      await shownAt(dialog, at)
      expect(pathsSent(api)[0]).toBe(sent)
    },
  )

  it('a start that cannot be read says why, and opens at the folder in use instead', async () => {
    const { api, dialog } = await openBrowser(PRIVATE, withPrivate())

    // The spec: the field's folder if it is readable, else the folder in use, else the home.
    await shownAt(dialog, NOTES_DIR)
    expect(pathsSent(api)).toEqual([PRIVATE, null])
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(notListable(PRIVATE))
    expect(folderNames(dialog)).toEqual(['exercises', 'guides', 'sessions'])
    expect(useThisFolder(dialog)).toBeEnabled()
  })
})

describe('FolderBrowserDialog: browsing', () => {
  it("lists each folder as a button, in the api's order, without dot-folders", async () => {
    const { dialog } = await openBrowser(API_HOME)

    await waitFor(() => {
      expect(folderNames(dialog)).toEqual(['Documents', 'english', 'notes'])
    })
    for (const name of ['Documents', 'english', 'notes']) {
      expect(folderButton(dialog, name)).toBeInTheDocument()
    }
    expect(within(folderList(dialog)).getAllByRole('listitem')).toHaveLength(3)
    expect(within(dialog).queryByText('.cache')).not.toBeInTheDocument()
  })

  it('shows the path as breadcrumbs: the root, each folder above, then this one', async () => {
    const { dialog } = await openBrowser(SPANISH)

    await shownAt(dialog, SPANISH)
    expect(
      crumbButtons(dialog)
        .slice(1)
        .map((button) => button.textContent.trim()),
    ).toEqual(['home', 'learner', 'notes'])
    expect(breadcrumb(dialog)).toHaveTextContent('Spanish')
    // An empty folder: nothing to go into.
    expect(folderNames(dialog)).toEqual([])
  })

  it('a folder goes into it, with a request for its path', async () => {
    const { api, user, dialog } = await openBrowser(API_HOME)
    await shownAt(dialog, API_HOME)

    await user.click(folderButton(dialog, 'notes'))

    expect(await lastPathSent(api, 2)).toBe(NOTES)
    await shownAt(dialog, NOTES)
    await waitFor(() => {
      expect(folderNames(dialog)).toEqual(['Spanish'])
    })

    await user.click(folderButton(dialog, 'Spanish'))

    expect(await lastPathSent(api, 3)).toBe(SPANISH)
    await shownAt(dialog, SPANISH)
  })

  it('Up goes to the parent, and is disabled at the root', async () => {
    const { api, user, dialog } = await openBrowser(NOTES)
    await shownAt(dialog, NOTES)
    expect(upButton(dialog)).toBeEnabled()

    await user.click(upButton(dialog))
    expect(await lastPathSent(api, 2)).toBe(API_HOME)
    await shownAt(dialog, API_HOME)

    await user.click(upButton(dialog))
    await shownAt(dialog, '/home')
    await user.click(upButton(dialog))
    await shownAt(dialog, '/')
    expect(pathsSent(api).at(-1)).toBe('/')

    // The root has no parent.
    await waitFor(() => {
      expect(upButton(dialog)).toBeDisabled()
    })
    expect(folderNames(dialog)).toEqual(['app', 'data', 'home'])

    // From the root, a folder's path has one slash.
    await user.click(folderButton(dialog, 'data'))
    expect(await lastPathSent(api, 5)).toBe('/data')
    await shownAt(dialog, '/data')
    expect(upButton(dialog)).toBeEnabled()
  })

  it('a breadcrumb goes straight to its folder', async () => {
    const { api, user, dialog } = await openBrowser(SPANISH)
    await shownAt(dialog, SPANISH)

    await user.click(within(breadcrumb(dialog)).getByRole('button', { name: 'learner' }))

    expect(await lastPathSent(api, 2)).toBe(API_HOME)
    await shownAt(dialog, API_HOME)

    // The first crumb is the root.
    const [root] = crumbButtons(dialog)
    if (!root) throw new Error('a crumb for the root')
    await user.click(root)

    expect(await lastPathSent(api, 3)).toBe('/')
    await shownAt(dialog, '/')
    await waitFor(() => {
      expect(upButton(dialog)).toBeDisabled()
    })
  })
})

describe('FolderBrowserDialog: choosing', () => {
  it('Use this folder hands the folder shown to onPick, and closes', async () => {
    const { onPick, user, dialog } = await openBrowser(API_HOME)
    await shownAt(dialog, API_HOME)
    await user.click(folderButton(dialog, 'notes'))
    await shownAt(dialog, NOTES)
    await user.click(folderButton(dialog, 'Spanish'))
    await shownAt(dialog, SPANISH)
    expect(onPick).not.toHaveBeenCalled()

    await user.click(useThisFolder(dialog))

    await browserClosed()
    expect(onPick).toHaveBeenCalledTimes(1)
    expect(onPick).toHaveBeenCalledWith(SPANISH)
  })

  it('hands over the path as the api wrote it, not as `start` was typed', async () => {
    const { onPick, user, dialog } = await openBrowser('~/notes/')
    await shownAt(dialog, NOTES)

    await user.click(useThisFolder(dialog))

    await browserClosed()
    expect(onPick).toHaveBeenCalledWith(NOTES)
  })

  it('nothing can be chosen before a folder is listed', async () => {
    const { onPick, dialog } = await openBrowser(NOTES, fakeApi({ folders: pending }))
    await pause()

    expect(useThisFolder(dialog)).toBeDisabled()
    expect(onPick).not.toHaveBeenCalled()
  })

  it('opens at `start` again, not where it was left', async () => {
    const { onPick, user, dialog } = await openBrowser(API_HOME)
    await shownAt(dialog, API_HOME)
    await user.click(folderButton(dialog, 'notes'))
    await shownAt(dialog, NOTES)
    await user.keyboard('{Escape}')
    await browserClosed()

    await user.click(browseButton())

    const again = await screen.findByRole('dialog', { name: FOLDER_BROWSER_TITLE })
    await shownAt(again, API_HOME)
    expect(onPick).not.toHaveBeenCalled()
  })
})

describe('FolderBrowserDialog: errors', () => {
  it('a folder that cannot be read says why in the dialog, and keeps the last folder', async () => {
    const { api, onPick, user, dialog } = await openBrowser(API_HOME, withPrivate())
    await shownAt(dialog, API_HOME)

    await user.click(folderButton(dialog, 'private'))

    const alert = await within(dialog).findByRole('alert')
    expect(alert).toHaveTextContent(
      '/home/learner/private is not a folder that can be read (Permission denied).',
    )
    expect(pathsSent(api).at(-1)).toBe(PRIVATE)
    // Still the home: its crumbs, its folders, and Up to its parent.
    expectAtHome(dialog)
    expect(upButton(dialog)).toBeEnabled()

    await user.click(useThisFolder(dialog))

    await browserClosed()
    expect(onPick).toHaveBeenCalledWith(API_HOME)
  })

  it('the reason goes once another folder lists', async () => {
    const { user, dialog } = await openBrowser(API_HOME, withPrivate())
    await shownAt(dialog, API_HOME)
    await user.click(folderButton(dialog, 'private'))
    await within(dialog).findByText(notListable(PRIVATE))

    await user.click(folderButton(dialog, 'Documents'))

    await shownAt(dialog, `${API_HOME}/Documents`)
    await waitFor(() => {
      expect(within(dialog).queryByText(notListable(PRIVATE))).not.toBeInTheDocument()
    })
  })

  it('an api that cannot be reached says so in the dialog, and nothing can be chosen', async () => {
    const { onPick, dialog } = await openBrowser(NOTES, fakeApi({ folders: unreachable }))

    expect(await within(dialog).findByRole('alert')).toHaveTextContent(UNREACHABLE_MESSAGE)
    expect(useThisFolder(dialog)).toBeDisabled()
    expect(onPick).not.toHaveBeenCalled()
  })

  it('an api that goes away while browsing says so, and keeps the last folder', async () => {
    let down = false
    const api = fakeApi({ folders: () => (down ? unreachable() : undefined) })
    const { user, dialog } = await openBrowser(API_HOME, api)
    await shownAt(dialog, API_HOME)

    down = true
    await user.click(folderButton(dialog, 'notes'))

    expect(await within(dialog).findByRole('alert')).toHaveTextContent(UNREACHABLE_MESSAGE)
    expectAtHome(dialog)
    expect(useThisFolder(dialog)).toBeEnabled()
  })
})

/** The home is shown, with its folders. */
function expectAtHome(dialog: HTMLElement) {
  const crumbs = crumbButtons(dialog).slice(1)
  expect(crumbs.map((button) => button.textContent.trim())).toEqual(['home'])
  expect(breadcrumb(dialog)).toHaveTextContent('learner')
  expect(folderNames(dialog)).toContain('notes')
  expect(folderNames(dialog)).toContain('Documents')
}

describe('FolderBrowserDialog: closing', () => {
  it.each([
    { how: 'Escape', close: (user: UserEvent) => user.keyboard('{Escape}') },
    {
      how: 'the Close button',
      close: (user: UserEvent) => user.click(screen.getByRole('button', { name: 'Close' })),
    },
  ])('$how closes it without choosing, and focus goes back to Browse…', async ({ close }) => {
    const { onPick, user, dialog } = await openBrowser(API_HOME)
    await shownAt(dialog, API_HOME)
    await user.click(folderButton(dialog, 'notes'))
    await shownAt(dialog, NOTES)

    await close(user)

    await browserClosed()
    expect(onPick).not.toHaveBeenCalled()
    await waitFor(() => {
      expect(browseButton()).toHaveFocus()
    })
  })
})

describe('FolderBrowserDialog: odd names', () => {
  it('a name with spaces, accents, #, % and ? is shown as written and sent encoded', async () => {
    const api = fakeApi()
    api.computerFolders.push(`${ODD}/Unidad 1`)
    const { onPick, user, dialog } = await openBrowser(NOTES, api)
    await waitFor(() => {
      expect(folderNames(dialog)).toEqual([ODD_NAME, 'Spanish'])
    })

    await user.click(folderButton(dialog, ODD_NAME))

    await waitFor(() => {
      expect(folderRequests(api)).toHaveLength(2)
    })
    const sent = folderRequests(api)[1]
    expect(sent?.path).toBe(ODD)
    expectEncoded(sent?.query)
    await shownAt(dialog, ODD)
    expect(folderNames(dialog)).toEqual(['Unidad 1'])

    await user.click(folderButton(dialog, 'Unidad 1'))
    expect(await lastPathSent(api, 3)).toBe(`${ODD}/Unidad 1`)
    expectEncoded(folderRequests(api)[2]?.query)
    await shownAt(dialog, `${ODD}/Unidad 1`)
    expect(within(breadcrumb(dialog)).getByRole('button', { name: ODD_NAME })).toBeInTheDocument()

    await user.click(useThisFolder(dialog))

    await browserClosed()
    expect(onPick).toHaveBeenCalledWith(`${ODD}/Unidad 1`)
  })

  it('a start with such a name is sent encoded too', async () => {
    const api = fakeApi()
    api.computerFolders.push(ODD)
    const { dialog } = await openBrowser(ODD, api)

    await shownAt(dialog, ODD)
    const [first] = folderRequests(api)
    expect(first?.path).toBe(ODD)
    expectEncoded(first?.query)
  })
})

describe('FolderBrowserDialog: long lists', () => {
  it('a long list scrolls inside the dialog, and Use this folder stays outside it', async () => {
    const api = fakeApi()
    const names = Array.from(
      { length: 80 },
      (_, index) => `Unit ${String(index + 1).padStart(2, '0')}`,
    )
    api.computerFolders.push(...names.map((name) => `/srv/course/${name}`))
    const { dialog } = await openBrowser('/srv/course', api)

    await waitFor(() => {
      expect(folderNames(dialog)).toEqual(names)
    })

    // The list, or a box around it inside the dialog, scrolls on its own.
    const scrollable = /(?:^|\s)overflow-(?:y-)?(?:auto|scroll)(?=\s|$)/
    let scroller: HTMLElement | null = folderList(dialog)
    while (scroller && scroller !== dialog && !scrollable.test(scroller.className)) {
      scroller = scroller.parentElement
    }
    expect(scroller, 'a scrolling box around the list, inside the dialog').not.toBe(dialog)
    expect(scroller).not.toBeNull()
    expect(scroller).not.toContainElement(useThisFolder(dialog))
  })
})

// ---------------------------------------------------------------------------------- audit

const ROOT_CRUMB = "The computer's root folder"

/** Nothing listed yet: no breadcrumbs, no folders, nothing to choose. */
function expectNothingListed(dialog: HTMLElement) {
  expect(within(dialog).queryByRole('navigation', { name: 'Breadcrumb' })).not.toBeInTheDocument()
  expect(folderNames(dialog)).toEqual([])
  expect(within(dialog).getByRole('button', { name: 'Use this folder' })).toBeDisabled()
  expect(upButton(dialog)).toBeDisabled()
}

/** An api that lists `path`s as usual, and answers a listing with no `path` with `answer`. */
function noPathAnswers(answer: () => Response | Promise<Response>) {
  return withPrivate(
    fakeApi({
      folders: (request) => (new URL(request.url).searchParams.has('path') ? undefined : answer()),
    }),
  )
}

/** The folder browser opened at `start`, its first listing held and then let through. */
async function openHeld(start: string, api: FakeApi = fakeApi()) {
  const folders = holdingFolders(api)
  const view = await openBrowser(start, api)
  await folders.arrived(1)
  folders.release(0)
  await shownAt(view.dialog, start)
  return { ...view, folders }
}

describe('FolderBrowserDialog: answers that come late', () => {
  it('a folder answered after one clicked later does not take its place', async () => {
    const { onPick, user, dialog, folders } = await openHeld(API_HOME)

    // Two clicks quicker than the api, whose first answer comes last.
    await user.click(folderButton(dialog, 'notes'))
    await user.click(folderButton(dialog, 'Documents'))
    await folders.arrived(3)
    folders.release(2)
    await shownAt(dialog, `${API_HOME}/Documents`)
    folders.release(1)
    await pause()

    expectAt(dialog, `${API_HOME}/Documents`)
    expect(folderNames(dialog)).toEqual([])
    await user.click(useThisFolder(dialog))
    await browserClosed()
    expect(onPick).toHaveBeenCalledWith(`${API_HOME}/Documents`)
  })

  it('a refusal answered after a folder clicked later has listed is not shown', async () => {
    const { user, dialog, folders } = await openHeld(API_HOME, withPrivate())

    await user.click(folderButton(dialog, 'private'))
    await user.click(folderButton(dialog, 'Documents'))
    await folders.arrived(3)
    folders.release(2)
    await shownAt(dialog, `${API_HOME}/Documents`)
    folders.release(1)
    await pause()

    expect(within(dialog).queryByRole('alert')).not.toBeInTheDocument()
    expectAt(dialog, `${API_HOME}/Documents`)
  })

  it('a folder answered after a refusal clicked later does not take its place, nor hide why', async () => {
    const { user, dialog, folders } = await openHeld(API_HOME, withPrivate())

    await user.click(folderButton(dialog, 'notes'))
    await user.click(folderButton(dialog, 'private'))
    await folders.arrived(3)
    folders.release(2)
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(notListable(PRIVATE))
    folders.release(1)
    await pause()

    expectAtHome(dialog)
    expect(within(dialog).getByRole('alert')).toHaveTextContent(notListable(PRIVATE))
  })

  it('a double click on a folder goes into that folder, not one inside it', async () => {
    const { api, user, dialog, folders } = await openHeld(API_HOME)

    // Both clicks land before the api answers the first.
    await user.dblClick(folderButton(dialog, 'notes'))
    await pause()
    for (const request of folders.held.slice(1)) request.release()

    await shownAt(dialog, NOTES)
    await pause()
    expectAt(dialog, NOTES)
    expect(folderNames(dialog)).toEqual(['Spanish'])
    expect(pathsSent(api).slice(1)).not.toHaveLength(0)
    for (const path of pathsSent(api).slice(1)) expect(path).toBe(NOTES)
    expect(within(dialog).queryByRole('alert')).not.toBeInTheDocument()
  })
})

describe('FolderBrowserDialog: closing and opening again', () => {
  it('a folder asked for before closing does not show once it is opened again', async () => {
    const api = fakeApi()
    const folders = holdingFolders(api)
    const { user, setStart } = renderBrowser(API_HOME, api)
    await user.click(browseButton())
    await folders.arrived(1)
    await user.keyboard('{Escape}')
    await browserClosed()

    setStart(NOTES)
    await user.click(browseButton())
    const dialog = await screen.findByRole('dialog', { name: FOLDER_BROWSER_TITLE })
    await folders.arrived(2)
    expect(folders.held.map((request) => request.path)).toEqual([API_HOME, NOTES])

    // The answer for the browsing closed comes now.
    folders.release(0)
    await pause()

    expectNothingListed(dialog)
    // Still waiting for its own start.
    expect(within(dialog).getByLabelText('Loading')).toBeInTheDocument()

    folders.release(1)
    await shownAt(dialog, NOTES)
  })

  it('a refusal asked for before closing is not shown once it is opened again, nor followed', async () => {
    const api = withPrivate()
    const folders = holdingFolders(api)
    const { user, setStart } = renderBrowser(PRIVATE, api)
    await user.click(browseButton())
    await folders.arrived(1)
    await user.keyboard('{Escape}')
    await browserClosed()

    setStart(API_HOME)
    await user.click(browseButton())
    const dialog = await screen.findByRole('dialog', { name: FOLDER_BROWSER_TITLE })
    await folders.arrived(2)
    folders.release(0)
    await pause()

    expect(within(dialog).queryByRole('alert')).not.toBeInTheDocument()
    // No fall back to the folder in use for a start no longer asked for.
    expect(pathsSent(api)).toEqual([PRIVATE, API_HOME])
    expectNothingListed(dialog)

    folders.release(1)
    await shownAt(dialog, API_HOME)
    await pause()
    expect(within(dialog).queryByRole('alert')).not.toBeInTheDocument()
    expect(pathsSent(api)).toEqual([PRIVATE, API_HOME])
  })

  it('opening again after a refusal shows no old reason, even while it lists', async () => {
    const { user, dialog, folders } = await openHeld(API_HOME, withPrivate())
    await user.click(folderButton(dialog, 'private'))
    await folders.arrived(2)
    folders.release(1)
    await within(dialog).findByRole('alert')
    await user.keyboard('{Escape}')
    await browserClosed()

    await user.click(browseButton())
    const again = await screen.findByRole('dialog', { name: FOLDER_BROWSER_TITLE })
    await folders.arrived(3)

    expect(within(again).queryByRole('alert')).not.toBeInTheDocument()
    // Nor the folder it was at: nothing to choose until the start lists.
    expectNothingListed(again)
    folders.release(2)
    await shownAt(again, API_HOME)
    expect(within(again).queryByRole('alert')).not.toBeInTheDocument()
  })

  it('opening again once the api is back lists the folder in use, without the old reason', async () => {
    let down = true
    const api = fakeApi({ folders: () => (down ? unreachable() : undefined) })
    const { user, dialog } = await openBrowser('', api)
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(UNREACHABLE_MESSAGE)
    await user.keyboard('{Escape}')
    await browserClosed()

    down = false
    await user.click(browseButton())

    const again = await screen.findByRole('dialog', { name: FOLDER_BROWSER_TITLE })
    await shownAt(again, NOTES_DIR)
    await pause()
    expect(within(again).queryByRole('alert')).not.toBeInTheDocument()
    expect(useThisFolder(again)).toBeEnabled()
    expect(pathsSent(api)).toEqual([null, null])
  })
})

describe('FolderBrowserDialog: when the folder in use cannot be listed either', () => {
  it('an api gone after refusing the start says it cannot be reached, and asks no more', async () => {
    const api = noPathAnswers(unreachable)
    const { dialog } = await openBrowser(PRIVATE, api)

    expect(await within(dialog).findByRole('alert')).toHaveTextContent(UNREACHABLE_MESSAGE)
    await pause()
    expect(pathsSent(api)).toEqual([PRIVATE, null])
    expectNothingListed(dialog)
    expect(within(dialog).queryByLabelText('Loading')).not.toBeInTheDocument()
  })

  it('a refusal of the fallback too says why, and asks no more', async () => {
    const home = notListable(API_HOME)
    const api = noPathAnswers(() => Response.json({ detail: home }, { status: 422 }))
    const { dialog } = await openBrowser(PRIVATE, api)

    await waitFor(() => {
      expect(within(dialog).getByRole('alert')).toHaveTextContent(home)
    })
    await pause()
    expect(pathsSent(api)).toEqual([PRIVATE, null])
    expectNothingListed(dialog)
    expect(within(dialog).queryByLabelText('Loading')).not.toBeInTheDocument()
  })
})

describe('FolderBrowserDialog: a start that fails for another reason', () => {
  it('an api that cannot be reached is not asked again for the folder in use', async () => {
    const api = fakeApi({ folders: unreachable })
    const { dialog } = await openBrowser(NOTES, api)

    expect(await within(dialog).findByRole('alert')).toHaveTextContent(UNREACHABLE_MESSAGE)
    await pause()
    // Only a folder that cannot be read (422) falls back.
    expect(pathsSent(api)).toEqual([NOTES])
    expectNothingListed(dialog)
  })
})

describe('FolderBrowserDialog: paths as the api writes them', () => {
  it("a relative start opens at the api's folder for it, and that path is handed over", async () => {
    const api = fakeApi()
    api.computerFolders.push(`${API_WORKDIR}/course/Unit 1`)
    const { onPick, user, dialog } = await openBrowser('course', api)

    await shownAt(dialog, `${API_WORKDIR}/course`)
    expect(pathsSent(api)).toEqual(['course'])
    expect(folderNames(dialog)).toEqual(['Unit 1'])

    await user.click(useThisFolder(dialog))

    await browserClosed()
    expect(onPick).toHaveBeenCalledWith(`${API_WORKDIR}/course`)
  })
})

describe('FolderBrowserDialog: the root', () => {
  it('at the root, the root is the folder shown: no button for it, and Up is disabled', async () => {
    const { onPick, user, dialog } = await openBrowser('/')

    await shownAt(dialog, '/')
    expect(crumbButtons(dialog)).toEqual([])
    expect(within(dialog).queryByRole('button', { name: ROOT_CRUMB })).not.toBeInTheDocument()
    expect(breadcrumb(dialog)).toHaveTextContent(/^\/$/)
    expect(upButton(dialog)).toBeDisabled()
    expect(folderNames(dialog)).toEqual(['app', 'data', 'home'])

    await user.click(useThisFolder(dialog))

    await browserClosed()
    expect(onPick).toHaveBeenCalledWith('/')
  })

  it("from a folder in the root, Up and the root's crumb both go to the root", async () => {
    const { api, user, dialog } = await openBrowser('/data')
    await shownAt(dialog, '/data')
    const root = within(breadcrumb(dialog)).getByRole('button', { name: ROOT_CRUMB })
    expect(crumbButtons(dialog)).toEqual([root])
    expect(root).toHaveTextContent(/^\/$/)

    await user.click(upButton(dialog))

    expect(await lastPathSent(api, 2)).toBe('/')
    await shownAt(dialog, '/')

    await user.click(folderButton(dialog, 'data'))
    await shownAt(dialog, '/data')
    await user.click(within(breadcrumb(dialog)).getByRole('button', { name: ROOT_CRUMB }))

    expect(await lastPathSent(api, 4)).toBe('/')
    await shownAt(dialog, '/')
  })
})

describe('FolderBrowserDialog: keyboard', () => {
  it('Tab reaches every crumb, folder and button in order, and never leaves the dialog', async () => {
    const api = fakeApi()
    api.computerFolders.push(`${NOTES}/apuntes`)
    const { user, dialog } = await openBrowser(NOTES, api)
    await shownAt(dialog, NOTES)
    await waitFor(() => {
      expect(folderNames(dialog)).toEqual(['apuntes', 'Spanish'])
    })
    const controls = [
      ...crumbButtons(dialog),
      folderButton(dialog, 'apuntes'),
      folderButton(dialog, 'Spanish'),
      upButton(dialog),
      useThisFolder(dialog),
      within(dialog).getByRole('button', { name: 'Close' }),
    ]
    expect(controls.slice(0, 3).map((control) => control.textContent.trim())).toEqual([
      '/',
      'home',
      'learner',
    ])
    // Opening put focus in the dialog.
    expect(dialog).toContainElement(document.activeElement as HTMLElement)

    const [first] = controls
    const steps = controls.length
    first?.focus()
    const forward: Element[] = []
    for (let step = 0; step < steps; step++) {
      await user.tab()
      forward.push(document.activeElement as Element)
    }
    // Round the dialog and back to the first.
    expect(forward).toEqual([...controls.slice(1), first])

    const backward: Element[] = []
    for (let step = 0; step < steps; step++) {
      await user.tab({ shift: true })
      backward.push(document.activeElement as Element)
    }
    expect(backward).toEqual([...controls].reverse())
  })

  it('Enter on a folder goes into it, and focus stays in the dialog to go on', async () => {
    const { user, dialog } = await openBrowser(API_HOME)
    await shownAt(dialog, API_HOME)
    folderButton(dialog, 'notes').focus()

    await user.keyboard('{Enter}')

    await shownAt(dialog, NOTES)
    await pause()
    expect(dialog).toContainElement(document.activeElement as HTMLElement)
    // The keyboard user goes on into the new folder.
    for (let step = 0; step < 10; step++) {
      if (document.activeElement === folderButton(dialog, 'Spanish')) break
      await user.tab()
    }
    expect(folderButton(dialog, 'Spanish')).toHaveFocus()
    await user.keyboard(' ')
    await shownAt(dialog, SPANISH)
  })
})

describe('FolderBrowserDialog: choosing, audited', () => {
  it('every button in the dialog is a plain button: none can submit a form around it', async () => {
    const { dialog } = await openBrowser(NOTES)
    await shownAt(dialog, NOTES)
    await waitFor(() => {
      expect(folderNames(dialog)).toEqual(['Spanish'])
    })

    const buttons = within(dialog).getAllByRole('button', { hidden: true })
    // The crumbs, the folder, Up, Use this folder and Close.
    expect(buttons).toHaveLength(7)
    for (const button of buttons) expect(button).toHaveAttribute('type', 'button')
  })
})
