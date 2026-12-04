import { act, screen, waitFor, within } from '@testing-library/react'
import type { UserEvent } from '@testing-library/user-event'
import { describe, expect, it, vi } from 'vitest'

import { ODD_NOTE, ODD_NOTE_URL, PROTECTED_REASON, fakeApi, type FakeApi } from '@/test/fake-api'
import {
  actionsButton,
  clickEntry,
  expectAvailable,
  expectBefore,
  expectRefused,
  expectUnavailable,
  expectUrl,
  findNameField,
  findTree,
  openLibrary,
  queryNameField,
} from '@/test/library'
import {
  FILE_ROUTE,
  NOTE_POLL_MS,
  expectMode,
  holdAnswers,
  modeControl,
  noteRegion,
  noteView,
  openNote,
  withFile,
} from '@/test/note'
import { settled } from '@/test/panel'
import { renderApp } from '@/test/render-app'

import { libraryHref } from './use-library'

/** The paths of the notes the UI read (`GET /v1/library/file`), in order. */
const readPaths = (api: FakeApi) =>
  api.fetch.mock.calls
    .map(([request]) => new URL(request.url))
    .filter((url) => url.pathname === '/v1/library/file')
    .map((url) => url.searchParams.get('path'))

describe('Note page: the header', () => {
  it('shows the folder path as breadcrumbs', async () => {
    await openNote('guides/grammar/past-simple.md')

    const crumbs = within(screen.getByRole('navigation', { name: 'Breadcrumb' }))
    expectBefore(crumbs.getByText('guides'), crumbs.getByText('grammar'))
  })

  it("is titled by the api's title (the front matter's), not the file name", async () => {
    await openNote('sessions/2026-12-02-1532.md')
    const session = noteView('A job interview')

    expect(session.getAllByRole('heading', { level: 1 })[0]).toHaveTextContent('A job interview')
    expect(
      session.queryByRole('heading', { level: 1, name: '2026-12-02-1532' }),
    ).not.toBeInTheDocument()
  })

  it("offers the entry's actions, Rename and Delete, as a tab stop", async () => {
    const { user } = await openNote('Weekly plan.md')
    const button = actionsButton('Weekly plan', noteView('Weekly plan'))
    expect(button).not.toHaveAttribute('tabindex', '-1')

    await user.click(button)

    const menu = within(await screen.findByRole('menu'))
    expectAvailable(menu.getByRole('menuitem', { name: 'Rename' }))
    expectAvailable(menu.getByRole('menuitem', { name: 'Delete' }))
  })

  it('says why a protected note cannot be renamed', async () => {
    const { user } = await openNote('exercises/past-simple-irregular.md')

    await user.click(
      actionsButton('past-simple-irregular', noteView('Past simple: irregular verbs')),
    )

    const menu = within(await screen.findByRole('menu'))
    const rename = menu.getByRole('menuitem', { name: 'Rename' })
    expectUnavailable(rename)
    expect(rename).toHaveAccessibleDescription(PROTECTED_REASON)
    expectAvailable(menu.getByRole('menuitem', { name: 'Delete' }))
  })

  it('moves the note to the trash from its menu, and goes back to the panel', async () => {
    const { user, api, router } = await openNote('Weekly plan.md')

    await user.click(actionsButton('Weekly plan', noteView('Weekly plan')))
    await user.click(
      within(await screen.findByRole('menu')).getByRole('menuitem', { name: 'Delete' }),
    )
    const dialog = within(await screen.findByRole('alertdialog', { name: 'Delete Weekly plan?' }))
    await user.click(dialog.getByRole('button', { name: 'Move to trash' }))

    await expectUrl(router, '/library')
    expect(api.library.notes['Weekly plan.md']).toBeUndefined()
    expect(api.library.notes['.trash/Weekly plan.md']).toBeDefined()
  })
})

describe('Note page: Reading | Editing', () => {
  it('opens in reading mode', async () => {
    const { router } = await openNote('Weekly plan.md')

    await expectMode(router, 'Reading')
    expect(noteView('Weekly plan').getByText('Monday: phrasal verbs')).toBeInTheDocument()
  })

  it('puts mode=edit in the URL when Editing is chosen, and takes it out for Reading', async () => {
    const { user, router } = await openNote('Weekly plan.md')

    await user.click(modeControl().getByRole('radio', { name: 'Editing' }))

    await expectMode(router, 'Editing')
    expect(router.history.location.pathname).toBe('/library/Weekly%20plan.md')

    await user.click(modeControl().getByRole('radio', { name: 'Reading' }))

    await expectMode(router, 'Reading')
    expect(router.history.location.pathname).toBe('/library/Weekly%20plan.md')
  })

  it('opens in editing mode from a URL with mode=edit', async () => {
    const { router } = await openNote('Weekly plan.md', {
      url: `${libraryHref('Weekly plan.md')}?mode=edit`,
    })

    await expectMode(router, 'Editing')
  })
})

describe('Note page: a note that is not there', () => {
  it('says the note does not exist, with a way back to the panel', async () => {
    const { user, router } = renderApp(libraryHref('Nowhere.md'))

    expect(await screen.findByText(/This note does not exist/)).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'Page not found' })).not.toBeInTheDocument()
    expect(screen.queryByRole('radiogroup', { name: 'Mode' })).not.toBeInTheDocument()
    const back = screen.getByRole('link', { name: /back/i })
    expect(back).toHaveAttribute('href', '/library')

    await user.click(back)

    await expectUrl(router, '/library')
    expect(await screen.findByRole('heading', { level: 1, name: 'Progress' })).toBeInTheDocument()
  })

  it('says so when the open note is deleted elsewhere, on its next read', async () => {
    const { api } = await openNote('Weekly plan.md')

    // Deleted in Obsidian; the window comes back.
    delete api.library.notes['Weekly plan.md']
    act(() => {
      window.dispatchEvent(new Event('visibilitychange'))
    })

    expect(await screen.findByText(/This note does not exist/)).toBeInTheDocument()
    expect(screen.queryByText('Monday: phrasal verbs')).not.toBeInTheDocument()
  })

  it('says why a note cannot be read, and reads it again on request', async () => {
    let broken = true
    const api = fakeApi({
      libraryFile: () =>
        broken
          ? Response.json(
              { detail: 'The learning folder could not be read: Permission denied.' },
              { status: 422 },
            )
          : undefined,
    })
    const { user } = renderApp(libraryHref('Weekly plan.md'), api)

    expect(
      await screen.findByText(/The learning folder could not be read: Permission denied\./),
    ).toBeInTheDocument()
    expect(screen.queryByText(/This note does not exist/)).not.toBeInTheDocument()

    broken = false
    await user.click(screen.getByRole('button', { name: 'Try again' }))

    expect(await screen.findByRole('region', { name: 'Weekly plan' })).toBeInTheDocument()
  })
})

describe('Note page: keeping up to date', () => {
  const SESSION = 'sessions/2026-12-02-1900.md'
  const session = (notes: 'pending' | 'done', body: string) =>
    [
      '---',
      'type: session',
      'title: Ordering at a restaurant',
      "started: '2026-12-02T19:00:00+01:00'",
      'level: B1',
      `notes: ${notes}`,
      '---',
      '',
      '## Conversation',
      '',
      '**You:** I would like the fish, please.',
      '',
      body,
    ].join('\n')
  const TITLE = 'Ordering at a restaurant'

  it('reads the note again when the window regains focus', async () => {
    const { api, queryClient } = await openNote('Weekly plan.md')
    await settled(queryClient)
    const before = api.calls(FILE_ROUTE)
    api.library.notes['Weekly plan.md'] =
      '# Weekly plan\n\n- Monday: phrasal verbs\n- Sunday: rest\n'

    act(() => {
      window.dispatchEvent(new Event('visibilitychange'))
    })

    expect(await noteView('Weekly plan').findByText('Sunday: rest')).toBeInTheDocument()
    expect(api.calls(FILE_ROUTE)).toBeGreaterThan(before)
  })

  it("reads a session's note every 5 s while its notes are pending, and stops after", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const { api, queryClient } = await openNote(SESSION, { text: session('pending', '') })
      await settled(queryClient)
      const before = api.calls(FILE_ROUTE)

      // The note-taker writes the notes.
      api.library.notes[SESSION] = session('done', '## Notes\n\n- "fish" is countable here.\n')
      await act(() => vi.advanceTimersByTimeAsync(NOTE_POLL_MS))

      expect(await noteView(TITLE).findByRole('heading', { name: 'Notes' })).toBeInTheDocument()
      expect(api.calls(FILE_ROUTE)).toBeGreaterThan(before)

      // Nothing pending any more: one last read may be on its way, then no more.
      await act(() => vi.advanceTimersByTimeAsync(NOTE_POLL_MS))
      await settled(queryClient)
      const done = api.calls(FILE_ROUTE)
      await act(() => vi.advanceTimersByTimeAsync(NOTE_POLL_MS * 4))
      await settled(queryClient)

      expect(api.calls(FILE_ROUTE)).toBe(done)
    } finally {
      vi.useRealTimers()
    }
  })

  it('reads an exercise file every 5 s while it is being checked, and stops after', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const EXERCISES = 'exercises/past-simple-irregular.md'
      const check = { running: true }
      const api = withFile(fakeApi(), EXERCISES, (file) => ({ ...file, checking: check.running }))
      const { queryClient } = await openNote(EXERCISES, { api })
      await settled(queryClient)
      const before = api.calls(FILE_ROUTE)

      await act(() => vi.advanceTimersByTimeAsync(NOTE_POLL_MS))
      await settled(queryClient)
      expect(api.calls(FILE_ROUTE)).toBeGreaterThan(before)

      // The check is done.
      check.running = false
      await act(() => vi.advanceTimersByTimeAsync(NOTE_POLL_MS))
      await settled(queryClient)
      const done = api.calls(FILE_ROUTE)
      await act(() => vi.advanceTimersByTimeAsync(NOTE_POLL_MS * 4))
      await settled(queryClient)

      expect(api.calls(FILE_ROUTE)).toBe(done)
    } finally {
      vi.useRealTimers()
    }
  })

  it('does not read a note again while nothing is pending', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const { api, queryClient } = await openNote('Weekly plan.md')
      expect(await noteView('Weekly plan').findByText('Monday: phrasal verbs')).toBeInTheDocument()
      await settled(queryClient)
      const before = api.calls(FILE_ROUTE)

      await act(() => vi.advanceTimersByTimeAsync(NOTE_POLL_MS * 4))
      await settled(queryClient)

      expect(api.calls(FILE_ROUTE)).toBe(before)
    } finally {
      vi.useRealTimers()
    }
  })

  it('shows the other note when another one is opened from the tree', async () => {
    const { user, router } = await openNote('Weekly plan.md')

    await clickEntry(user, 'progress')

    await expectUrl(router, '/library/progress.md')
    expect(await noteView('Progress').findByText('Order food at a restaurant')).toBeInTheDocument()
    expect(screen.queryByText('Monday: phrasal verbs')).not.toBeInTheDocument()
  })
})

describe('Note page: names with "#", "%", "?" and an accent (Review Focus 3)', () => {
  it('opens the odd note through its URL, reads it by its exact path and shows its title', async () => {
    const { api } = renderApp(ODD_NOTE_URL)
    await screen.findByRole('region', { name: 'Guía número 2' })
    const odd = noteView('Guía número 2')

    expect(odd.getByText('I am 100% sure: the past simple of "go" is "went".')).toBeInTheDocument()
    expect(readPaths(api)).toContain(ODD_NOTE)
    expect(readPaths(api).filter((path) => path !== ODD_NOTE && path?.includes('Gu'))).toEqual([])
    expect(
      within(screen.getByRole('navigation', { name: 'Breadcrumb' })).getByText('guides'),
    ).toBeInTheDocument()
    expect(actionsButton('Guía #2 100%?', odd)).toBeInTheDocument()
    expect(noteRegion('Guía número 2')).toBeInTheDocument()
  })
})

const MOVE = 'POST /v1/library/move'
const TRASH = 'DELETE /v1/library/entries'

/** The "⋯" button in the header of the open note titled `title` (not the tree's). */
const headerActions = (title: string, name = title) => actionsButton(name, noteView(title))

/** Choose `action` in the header menu of the open note titled `title`. */
async function chooseInHeader(
  user: UserEvent,
  title: string,
  action: 'Rename' | 'Delete',
  name = title,
) {
  await user.click(headerActions(title, name))
  await user.click(within(await screen.findByRole('menu')).getByRole('menuitem', { name: action }))
}

/** Rename the open note from its header: the field, focused, holds its name. */
async function renameInHeader(user: UserEvent, title: string, name = title) {
  await chooseInHeader(user, title, 'Rename', name)
  const field = await findNameField()
  expect(field).toHaveAccessibleName(`New name for ${name}`)
  await waitFor(() => {
    expect(field).toHaveFocus()
  })
  return field
}

describe('Note page: breadcrumbs', () => {
  const crumbs = () =>
    within(screen.getByRole('navigation', { name: 'Breadcrumb' }))
      .getAllByRole('listitem')
      .map((item) => item.textContent.trim())

  it('shows only "Library" for a note at the root, and it leads to the panel', async () => {
    const { user, router } = await openNote('Weekly plan.md')

    expect(crumbs()).toEqual(['Library'])
    const library = within(screen.getByRole('navigation', { name: 'Breadcrumb' })).getByRole(
      'link',
      { name: 'Library' },
    )
    expect(library).toHaveAttribute('href', '/library')

    await user.click(library)

    await expectUrl(router, '/library')
  })

  it("shows the note's folders in order, without the note itself", async () => {
    await openNote('guides/grammar/past-simple.md')

    expect(crumbs()).toEqual(['Library', 'guides', 'grammar'])
  })
})

describe('Note page: the title, once', () => {
  const levelOne = (title: string) =>
    noteView(title)
      .getAllByRole('heading', { level: 1 })
      .map((heading) => heading.textContent.trim())

  it("shows the title once when the note's first heading says it", async () => {
    await openNote('Weekly plan.md')

    expect(levelOne('Weekly plan')).toEqual(['Weekly plan'])
  })

  it('keeps a first heading that says something else than the title', async () => {
    await openNote('Packing.md', {
      text: '---\ntitle: Packing\n---\n\n# Before the trip\n\nWeigh the bag.\n',
    })

    expect(levelOne('Packing')).toEqual(['Packing', 'Before the trip'])
  })

  it('drops a first heading with formatting whose words are the title', async () => {
    await openNote('Grammar.md', {
      text: '---\ntitle: The past simple\n---\n\n# The *past* simple\n\nUse it for finished actions.\n',
    })

    expect(levelOne('The past simple')).toEqual(['The past simple'])
  })

  it('drops a first heading that also holds a picture, when its words are the title', async () => {
    await openNote('Plan.md', {
      text: '---\ntitle: Plan\n---\n\n# Plan ![](https://tracker.example/icon.png)\n\nMonday.\n',
    })

    expect(levelOne('Plan')).toEqual(['Plan'])
  })

  it('shows once a note titled by its first heading, formatting and all', async () => {
    // The api titles it "The *past* simple": the first "# " line as it is written.
    const text = '# The *past* simple\n\nUse it for finished actions.\n'
    const { file } = await openNote('Grammar.md', { text })
    const region = noteRegion(file.title)

    expect(within(region).getAllByRole('heading', { level: 1 })).toHaveLength(1)
  })
})

describe('Note page: Rename and Delete from the header', () => {
  it('renames the open note, follows it in place (Back skips its old name) and keeps mode=edit', async () => {
    const api = fakeApi()
    api.library.notes['Notes.md'] = 'Just a few words.\n'
    const { user, router } = await openLibrary('/library', api)
    await act(() =>
      router.navigate({
        to: '/library/$',
        params: { _splat: 'Notes.md' },
        search: { mode: 'edit' },
      }),
    )
    await screen.findByRole('region', { name: 'Notes' })

    const field = await renameInHeader(user, 'Notes')
    await user.clear(field)
    await user.type(field, 'Ideas{Enter}')

    await expectUrl(router, '/library/Ideas.md')
    expect(router.state.location.search).toEqual({ mode: 'edit' })
    expect(api.sent.get(MOVE)).toEqual([{ source: 'Notes.md', target: 'Ideas.md' }])
    expect(await screen.findByRole('region', { name: 'Ideas' })).toBeInTheDocument()
    expect(queryNameField()).not.toBeInTheDocument()

    act(() => {
      router.history.back()
    })
    await expectUrl(router, '/library')
  })

  it('renames the odd note to another odd name, and its URL opens it (Review Focus 3)', async () => {
    const { user, router, api } = renderApp(ODD_NOTE_URL)
    await screen.findByRole('region', { name: 'Guía número 2' })

    const field = await renameInHeader(user, 'Guía número 2', 'Guía #2 100%?')
    await user.clear(field)
    await user.type(field, 'Guía #3 50%?{Enter}')

    await expectUrl(router, '/library/guides/Gu%C3%ADa%20%233%2050%25%3F.md')
    expect(api.sent.get(MOVE)).toEqual([{ source: ODD_NOTE, target: 'guides/Guía #3 50%?.md' }])
    expect(await screen.findByRole('region', { name: 'Guía número 2' })).toBeInTheDocument()
  })

  it('gives focus back to the "⋯" when the rename is cancelled with Esc', async () => {
    const { user, api } = await openNote('Weekly plan.md')

    await renameInHeader(user, 'Weekly plan')
    await user.keyboard('{Escape}')

    expect(queryNameField()).not.toBeInTheDocument()
    await waitFor(() => {
      expect(headerActions('Weekly plan')).toHaveFocus()
    })
    expect(api.calls(MOVE)).toBe(0)
  })

  it.each([
    ['the same name', '{Enter}'],
    ['the same name with ".md"', '.md{Enter}'],
  ])('sends nothing for %s, and gives focus back to the "⋯"', async (_case, typed) => {
    const { user, api, router } = await openNote('Weekly plan.md')

    const field = await renameInHeader(user, 'Weekly plan')
    await user.type(field, typed)

    expect(queryNameField()).not.toBeInTheDocument()
    await waitFor(() => {
      expect(headerActions('Weekly plan')).toHaveFocus()
    })
    expect(api.calls(MOVE)).toBe(0)
    expect(router.history.location.pathname).toBe('/library/Weekly%20plan.md')
  })

  it("shows the api's refusal under the field, and the note stays where it is", async () => {
    const { user, router } = await openNote('Weekly plan.md')

    const field = await renameInHeader(user, 'Weekly plan')
    await user.clear(field)
    await user.type(field, 'progress{Enter}')

    await waitFor(() => {
      expectRefused(field, 'progress.md already exists.')
    })
    expect(router.history.location.pathname).toBe('/library/Weekly%20plan.md')
    expect(noteView('Weekly plan').getByText('Monday: phrasal verbs')).toBeInTheDocument()
  })

  it('gives focus back to the "⋯" when the trash is cancelled, and keeps the note', async () => {
    const { user, api, router } = await openNote('Weekly plan.md')

    await chooseInHeader(user, 'Weekly plan', 'Delete')
    const dialog = within(await screen.findByRole('alertdialog', { name: 'Delete Weekly plan?' }))
    await user.click(dialog.getByRole('button', { name: 'Cancel' }))

    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    await waitFor(() => {
      expect(headerActions('Weekly plan')).toHaveFocus()
    })
    expect(api.calls(TRASH)).toBe(0)
    expect(router.history.location.pathname).toBe('/library/Weekly%20plan.md')
  })

  it("closes the header's rename when another note opens", async () => {
    // Read before: the other note shows at once, from what the app keeps.
    const { user, api } = await openNote('Travel/Airport phrases.md')
    await clickEntry(user, 'Weekly plan')
    await screen.findByRole('region', { name: 'Weekly plan' })
    await renameInHeader(user, 'Weekly plan')

    await clickEntry(user, 'Airport phrases')

    await screen.findByRole('region', { name: 'Airport phrases' })
    expect(queryNameField()).not.toBeInTheDocument()
    expect(api.calls(MOVE)).toBe(0)
  })
})

describe('Note page: reading and loading', () => {
  it('shows a placeholder while the note is read', async () => {
    const api = fakeApi()
    const reading = holdAnswers(api, FILE_ROUTE)
    renderApp(libraryHref('Weekly plan.md'), api)
    await findTree()

    expect(screen.getByLabelText('Loading')).toBeInTheDocument()
    expect(screen.queryByRole('region', { name: 'Weekly plan' })).not.toBeInTheDocument()

    act(() => {
      reading.release()
    })

    expect(await screen.findByRole('region', { name: 'Weekly plan' })).toBeInTheDocument()
    expect(screen.queryByLabelText('Loading')).not.toBeInTheDocument()
  })

  it('keeps showing the note when reading it again fails (422)', async () => {
    let broken = false
    const api = fakeApi({
      libraryFile: () =>
        broken
          ? Response.json(
              { detail: 'The learning folder could not be read: Permission denied.' },
              { status: 422 },
            )
          : undefined,
    })
    const { queryClient } = await openNote('Weekly plan.md', { api })
    await settled(queryClient)
    const before = api.calls(FILE_ROUTE)
    broken = true

    act(() => {
      window.dispatchEvent(new Event('visibilitychange'))
    })
    await waitFor(() => {
      expect(api.calls(FILE_ROUTE)).toBeGreaterThan(before)
    })
    await settled(queryClient)

    expect(noteView('Weekly plan').getByText('Monday: phrasal verbs')).toBeInTheDocument()
    expect(screen.queryByText(/This note does not exist/)).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Try again' })).not.toBeInTheDocument()
  })
})

describe('Note page: Reading | Editing and the history', () => {
  it('switches modes in place: Back leaves the note instead of toggling them', async () => {
    const { user, router } = await openLibrary()
    await clickEntry(user, 'Weekly plan')
    await screen.findByRole('region', { name: 'Weekly plan' })

    await user.click(modeControl().getByRole('radio', { name: 'Editing' }))
    await expectMode(router, 'Editing')
    await user.click(modeControl().getByRole('radio', { name: 'Reading' }))
    await expectMode(router, 'Reading')

    act(() => {
      router.history.back()
    })
    await expectUrl(router, '/library')
  })

  it('opens in reading mode from a URL whose mode is anything but "edit"', async () => {
    const { router } = await openNote('Weekly plan.md', {
      url: `${libraryHref('Weekly plan.md')}?mode=EDIT`,
    })

    await expectMode(router, 'Reading')
    expect(noteView('Weekly plan').getByText('Monday: phrasal verbs')).toBeInTheDocument()
  })

  it('switches the odd note between modes at its exact path (Review Focus 3)', async () => {
    const { user, router } = renderApp(ODD_NOTE_URL)
    await screen.findByRole('region', { name: 'Guía número 2' })

    await user.click(modeControl().getByRole('radio', { name: 'Editing' }))

    await expectMode(router, 'Editing')
    expect(router.history.location.pathname).toBe(ODD_NOTE_URL)

    await user.click(modeControl().getByRole('radio', { name: 'Reading' }))

    await expectMode(router, 'Reading')
    expect(router.history.location.pathname).toBe(ODD_NOTE_URL)
    expect(
      noteView('Guía número 2').getByText('I am 100% sure: the past simple of "go" is "went".'),
    ).toBeInTheDocument()
  })
})
