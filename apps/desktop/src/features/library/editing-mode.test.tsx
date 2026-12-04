import { createHashHistory } from '@tanstack/react-router'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import type { UserEvent } from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest'

import { App } from '@/app/App'
import { createAppQueryClient } from '@/app/query-client'
import { createAppRouter } from '@/app/router'
import {
  AUTOSAVE_MS,
  CONFLICT,
  DELETED,
  DIRTY,
  LEAVE_QUESTION,
  SAVED,
  SAVING,
  UNWRITABLE,
  USE_THEIRS_QUESTION,
  currentEditor,
  elapse,
  findBanner,
  findEditor,
  findStatus,
  focusEditor,
  hidePage,
  notSaved,
  placeCursor,
  press,
  queryBanner,
  queryEditorBox,
  refuseWrites,
  showPage,
  textOf,
  typeIn,
  unloadPage,
  versionFor,
  writeStatuses,
  writeTimes,
} from '@/test/editor'
import { fakeApi, type FakeApi } from '@/test/fake-api'
import {
  actionsButton,
  chooseAction,
  clickEntry,
  expectRefused,
  expectUrl,
  findNameField,
  queryNameField,
  treeItem,
} from '@/test/library'
import {
  FILE_ROUTE,
  WRITE_ROUTE,
  expectMode,
  holdAnswers,
  modeControl,
  noteRegion,
  noteView,
  openNote,
  writes,
} from '@/test/note'
import { holding, pause, settled } from '@/test/panel'
import { renderApp } from '@/test/render-app'

import { libraryHref } from './use-library'

const PLAN = 'Weekly plan.md'
const PLAN_TITLE = 'Weekly plan'
const PLAN_TEXT = '# Weekly plan\n\n- Monday: phrasal verbs\n- Friday: a call with the tutor\n'
const SESSION = 'sessions/2026-12-02-1532.md'
const SESSION_TITLE = 'A job interview'
/**
 * What the learner types, at the end of the plan. With no blank line before it, Markdown reads it
 * as a lazy continuation of the last list item ("Friday: a call with the tutor\nSunday: rest").
 */
const TYPED = 'Sunday: rest'
/** The typed text as reading mode shows it: inside the last item's text. */
const TYPED_SHOWN = /Sunday: rest/
const MINE = `${PLAN_TEXT}${TYPED}`
/** The plan as another app (the note-taker, Obsidian) wrote it while the editor was open. */
const THEIRS = `${PLAN_TEXT}- Thursday: from the note-taker\n`

/** The note at `path` opened straight in editing mode (`?mode=edit`), once its editor shows. */
async function openEditing(path: string = PLAN, api: FakeApi = fakeApi()) {
  const view = await openNote(path, { api, url: `${libraryHref(path)}?mode=edit` })
  const editor = await findEditor()
  return { ...view, editor }
}

/** The plan in editing mode, changed elsewhere (`theirs`, or deleted), then typed in: a 409. */
async function conflicted(theirs: string | null = THEIRS, api: FakeApi = fakeApi()) {
  const opened = await openEditing(PLAN, api)
  if (theirs === null) Reflect.deleteProperty(api.library.notes, PLAN)
  else api.library.notes[PLAN] = theirs
  typeIn(opened.editor, TYPED)
  await elapse(AUTOSAVE_MS)
  const banner = await findBanner(theirs === null ? DELETED : CONFLICT)
  return { ...opened, banner }
}

/** The "Leave without saving?" question, once asked. */
const findLeaveQuestion = () => screen.findByRole('alertdialog', { name: LEAVE_QUESTION })

beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: true })
})

afterEach(() => {
  vi.useRealTimers()
})

describe('Editing mode: the editor', () => {
  it('opens from a URL with mode=edit, as a textbox named "Note text"', async () => {
    const { router, editor } = await openEditing()

    await expectMode(router, 'Editing')
    expect(textOf(editor)).toBe(PLAN_TEXT)
  })

  it('opens when Editing is chosen, with the note as it is', async () => {
    const { user, router } = await openNote(PLAN)
    expect(queryEditorBox()).not.toBeInTheDocument()

    await user.click(modeControl().getByRole('radio', { name: 'Editing' }))

    await expectMode(router, 'Editing')
    expect(textOf(await findEditor())).toBe(PLAN_TEXT)
  })

  it('shows the whole text, the front matter as raw YAML', async () => {
    const { editor, file } = await openEditing(SESSION)

    expect(textOf(editor)).toBe(file.text)
    expect(file.text.startsWith('---\ntype: session\n')).toBe(true)
    const box = screen.getByRole('textbox', { name: 'Note text' })
    expect(box).toHaveTextContent('type: session')
    expect(box).toHaveTextContent(`title: ${SESSION_TITLE}`)
    expect(box).toHaveTextContent('notes: done')
  })

  it('undoes with Ctrl+Z and redoes with Ctrl+Y', async () => {
    const { editor } = await openEditing()
    typeIn(editor, TYPED)
    focusEditor(editor)

    press('z', { ctrl: true })

    expect(textOf(editor)).toBe(PLAN_TEXT)

    press('y', { ctrl: true })

    expect(textOf(editor)).toBe(MINE)
  })

  it('continues a list on Enter', async () => {
    const { editor } = await openEditing()
    const endOfList = PLAN_TEXT.indexOf('the tutor') + 'the tutor'.length
    placeCursor(editor, endOfList)

    press('Enter')

    expect(textOf(editor)).toBe(`${PLAN_TEXT.slice(0, endOfList)}\n- ${PLAN_TEXT.slice(endOfList)}`)
  })
})

describe('Editing mode: autosave', () => {
  it('saves 1 s after the last change, not before, and says where it stands', async () => {
    const { api, editor, file } = await openEditing()
    await findStatus(SAVED)

    typeIn(editor, TYPED)
    await elapse(AUTOSAVE_MS - 100)

    expect(writes(api)).toEqual([])
    await findStatus(DIRTY)

    await elapse(200)

    await findStatus(SAVED)
    expect(writes(api)).toEqual([{ path: PLAN, text: MINE, version: file.version }])
    expect(api.library.notes[PLAN]).toBe(MINE)
  })

  it('says "Saving…" while the save is on its way', async () => {
    const api = fakeApi()
    const held = holding(api, WRITE_ROUTE)
    const { editor } = await openEditing(PLAN, api)

    typeIn(editor, TYPED)
    await elapse(AUTOSAVE_MS)

    await waitFor(() => {
      expect(held.arrived).toHaveLength(1)
    })
    await findStatus(SAVING)

    held.release()

    await findStatus(SAVED)
  })

  it('says why a save failed, "Not saved: <reason>", and keeps the text', async () => {
    const { api, editor } = await openEditing(PLAN, fakeApi({ writeFile: refuseWrites }))

    typeIn(editor, TYPED)
    await elapse(AUTOSAVE_MS)

    await findStatus(notSaved(UNWRITABLE))
    expect(textOf(editor)).toBe(MINE)
    expect(api.library.notes[PLAN]).toBe(PLAN_TEXT)
    expect(queryBanner()).toBeUndefined()
  })

  it('keeps what is typed during a save, and saves it next on the version that save returned (Review Focus 1)', async () => {
    const api = fakeApi()
    const statuses = writeStatuses(api)
    const held = holding(api, WRITE_ROUTE)
    const { editor, file } = await openEditing(PLAN, api)

    typeIn(editor, TYPED)
    await elapse(AUTOSAVE_MS)
    await waitFor(() => {
      expect(held.arrived).toHaveLength(1)
    })

    // The learner keeps typing while the first save is held at the api.
    typeIn(editor, '\n\nSaturday: films')
    await elapse(AUTOSAVE_MS * 3)
    expect(held.arrived).toHaveLength(1)

    held.release()
    await elapse(AUTOSAVE_MS)

    const last = `${MINE}\n\nSaturday: films`
    await waitFor(() => {
      expect(writes(api)).toHaveLength(2)
    })
    expect(writes(api)).toEqual([
      { path: PLAN, text: MINE, version: file.version },
      { path: PLAN, text: last, version: await versionFor(PLAN, MINE) },
    ])
    // The first answer did not put its text back in the editor.
    expect(textOf(await findEditor())).toBe(last)
    await findStatus(SAVED)
    expect(statuses).toEqual([200, 200])
    expect(queryBanner()).toBeUndefined()
    expect(api.library.notes[PLAN]).toBe(last)
  })
})

describe('Editing mode: a note changed elsewhere', () => {
  it("shows the spec's banner and pauses autosave: nothing is written over the other version", async () => {
    const { api, editor, banner } = await conflicted()

    expect(banner).toHaveTextContent(CONFLICT)
    const choices = within(banner)
    expect(choices.getByRole('button', { name: 'Keep my version' })).toBeInTheDocument()
    expect(choices.getByRole('button', { name: 'Use the other version' })).toBeInTheDocument()

    typeIn(editor, '\n\nSaturday: films')
    await elapse(AUTOSAVE_MS * 5)

    expect(writes(api)).toHaveLength(1)
    expect(api.library.notes[PLAN]).toBe(THEIRS)
    expect(textOf(editor)).toBe(`${MINE}\n\nSaturday: films`)
  })

  it("Keep my version writes the editor's text over the other version", async () => {
    const { api, user, banner } = await conflicted()

    await user.click(within(banner).getByRole('button', { name: 'Keep my version' }))

    await waitFor(() => {
      expect(writes(api)).toHaveLength(2)
    })
    expect(writes(api)[1]).toEqual({
      path: PLAN,
      text: MINE,
      version: await versionFor(PLAN, THEIRS),
    })
    expect(api.library.notes[PLAN]).toBe(MINE)
    await waitFor(() => {
      expect(queryBanner()).toBeUndefined()
    })
    await findStatus(SAVED)
  })

  it('Use the other version asks first, then loads it, writes nothing, and saves on it after', async () => {
    const api = fakeApi()
    const statuses = writeStatuses(api)
    const { user, banner, editor } = await conflicted(THEIRS, api)

    await user.click(within(banner).getByRole('button', { name: 'Use the other version' }))
    const question = await screen.findByRole('alertdialog', { name: USE_THEIRS_QUESTION })
    expect(textOf(editor)).toBe(MINE)

    await user.click(within(question).getByRole('button', { name: 'Use the other version' }))

    await waitFor(() => {
      expect(textOf(currentEditor())).toBe(THEIRS)
    })
    expect(queryBanner()).toBeUndefined()
    await elapse(AUTOSAVE_MS * 3)
    expect(writes(api)).toHaveLength(1)
    expect(api.library.notes[PLAN]).toBe(THEIRS)

    // Autosave is back, based on the version it loaded.
    typeIn(await findEditor(), TYPED)
    await elapse(AUTOSAVE_MS + 100)
    await waitFor(() => {
      expect(writes(api)).toHaveLength(2)
    })
    expect(writes(api)[1]).toEqual({
      path: PLAN,
      text: `${THEIRS}${TYPED}`,
      version: await versionFor(PLAN, THEIRS),
    })
    expect(statuses).toEqual([409, 200])
  })

  it('a note deleted elsewhere offers Save it again, which creates it with the text', async () => {
    const { api, user, banner } = await conflicted(null)
    const choices = within(banner)
    expect(choices.queryByRole('button', { name: 'Keep my version' })).not.toBeInTheDocument()
    expect(choices.getByRole('button', { name: 'Close' })).toBeInTheDocument()

    await user.click(choices.getByRole('button', { name: 'Save it again' }))

    await waitFor(() => {
      expect(writes(api)).toHaveLength(2)
    })
    expect(writes(api)[1]).toEqual({ path: PLAN, text: MINE, version: null })
    expect(api.library.notes[PLAN]).toBe(MINE)
    await waitFor(() => {
      expect(queryBanner(DELETED)).toBeUndefined()
    })
  })

  it('Close leaves the deleted note for the library, without writing and without asking', async () => {
    const { api, user, router, banner } = await conflicted(null)

    await user.click(within(banner).getByRole('button', { name: 'Close' }))

    await expectUrl(router, '/library')
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    expect(writes(api)).toHaveLength(1)
    expect(api.library.notes[PLAN]).toBeUndefined()
  })
})

describe('Editing mode: keys', () => {
  it('saves at once on Ctrl+S, taking the key from the browser', async () => {
    const api = fakeApi()
    const times = writeTimes(api)
    const { editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)
    const typedAt = Date.now()
    focusEditor(editor)

    const key = press('s', { ctrl: true })

    expect(key.defaultPrevented).toBe(true)
    await waitFor(() => {
      expect(writes(api)).toHaveLength(1)
    })
    expect((times[0] ?? Infinity) - typedAt).toBeLessThan(AUTOSAVE_MS)
    expect(writes(api)[0]?.text).toBe(MINE)
    await findStatus(SAVED)
  })

  it('switches to reading mode on Ctrl+E, once what is pending is saved', async () => {
    const api = fakeApi()
    const held = holding(api, WRITE_ROUTE)
    const { router, editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)
    focusEditor(editor)

    press('e', { ctrl: true })

    await waitFor(() => {
      expect(held.arrived).toHaveLength(1)
    })
    await pause(200)
    // Still editing while the save is on its way.
    expect(modeControl().getByRole('radio', { name: 'Editing' })).toBeChecked()
    expect(textOf(await findEditor())).toBe(MINE)

    held.release()

    await expectMode(router, 'Reading')
    expect(await noteView(PLAN_TITLE).findByText(TYPED_SHOWN)).toBeInTheDocument()
    expect(api.library.notes[PLAN]).toBe(MINE)
  })

  it('switches from reading to editing on Ctrl+E, writing nothing', async () => {
    const { api, router } = await openNote(PLAN)

    press('e', { ctrl: true })

    await expectMode(router, 'Editing')
    expect(textOf(await findEditor())).toBe(PLAN_TEXT)
    expect(writes(api)).toEqual([])
  })
})

describe('Editing mode: saving on the way out', () => {
  it('saves at once when the mode switches to Reading, and reading mode shows it', async () => {
    const api = fakeApi()
    const times = writeTimes(api)
    const { user, router, editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)
    const typedAt = Date.now()

    await user.click(modeControl().getByRole('radio', { name: 'Reading' }))

    await expectMode(router, 'Reading')
    expect(await noteView(PLAN_TITLE).findByText(TYPED_SHOWN)).toBeInTheDocument()
    expect(writes(api).map((write) => write.text)).toEqual([MINE])
    expect((times[0] ?? Infinity) - typedAt).toBeLessThan(AUTOSAVE_MS)
  })

  it('saves at once when another note is opened', async () => {
    const api = fakeApi()
    const times = writeTimes(api)
    const { user, router, editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)
    const typedAt = Date.now()

    await clickEntry(user, 'progress')

    await expectUrl(router, '/library/progress.md')
    expect(writes(api).map((write) => write.text)).toEqual([MINE])
    expect((times[0] ?? Infinity) - typedAt).toBeLessThan(AUTOSAVE_MS)
    expect(api.library.notes[PLAN]).toBe(MINE)
  })

  it('saves at once when the window is hidden', async () => {
    const api = fakeApi()
    const times = writeTimes(api)
    const { editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)
    const typedAt = Date.now()

    hidePage()

    await waitFor(() => {
      expect(writes(api)).toHaveLength(1)
    })
    expect((times[0] ?? Infinity) - typedAt).toBeLessThan(AUTOSAVE_MS)
    expect(api.library.notes[PLAN]).toBe(MINE)
  })

  it('saves at once when the window loses focus', async () => {
    const api = fakeApi()
    const times = writeTimes(api)
    const { editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)
    const typedAt = Date.now()

    act(() => {
      window.dispatchEvent(new FocusEvent('blur'))
    })

    await waitFor(() => {
      expect(writes(api)).toHaveLength(1)
    })
    expect((times[0] ?? Infinity) - typedAt).toBeLessThan(AUTOSAVE_MS)
    expect(api.library.notes[PLAN]).toBe(MINE)
  })

  it('leaves without asking or writing when nothing is pending', async () => {
    const api = fakeApi({ writeFile: refuseWrites })
    const { user, router } = await openEditing(PLAN, api)

    await clickEntry(user, 'progress')

    await expectUrl(router, '/library/progress.md')
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    expect(writes(api)).toEqual([])
  })

  it('asks "Leave without saving?" when the save fails on the way to another note', async () => {
    const api = fakeApi({ writeFile: refuseWrites })
    const { user, router, editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)

    await clickEntry(user, 'progress')

    let question = await findLeaveQuestion()
    expect(router.history.location.pathname).toBe(libraryHref(PLAN))

    // Stay: the note and the typed text are still there.
    await user.click(within(question).getByRole('button', { name: 'Stay' }))

    await waitFor(() => {
      expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    })
    expect(router.history.location.pathname).toBe(libraryHref(PLAN))
    expect(textOf(await findEditor())).toBe(MINE)

    // Leave: the other note opens, and the api's note is as it was.
    await clickEntry(user, 'progress')
    question = await findLeaveQuestion()
    await user.click(within(question).getByRole('button', { name: 'Leave' }))

    await expectUrl(router, '/library/progress.md')
    expect(api.library.notes[PLAN]).toBe(PLAN_TEXT)
  })

  it('asks the same when the save fails on the way to reading mode', async () => {
    const api = fakeApi({ writeFile: refuseWrites })
    const { user, router, editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)

    await user.click(modeControl().getByRole('radio', { name: 'Reading' }))

    let question = await findLeaveQuestion()
    await user.click(within(question).getByRole('button', { name: 'Stay' }))

    await expectMode(router, 'Editing')
    expect(textOf(await findEditor())).toBe(MINE)

    await user.click(modeControl().getByRole('radio', { name: 'Reading' }))
    question = await findLeaveQuestion()
    await user.click(within(question).getByRole('button', { name: 'Leave' }))

    await expectMode(router, 'Reading')
    expect(noteView(PLAN_TITLE).queryByText(TYPED_SHOWN)).not.toBeInTheDocument()
    expect(api.library.notes[PLAN]).toBe(PLAN_TEXT)
  })
})

/** Keyboard focus off the editor, on the page itself. */
function focusPage() {
  act(() => {
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur()
  })
  expect(document.activeElement).toBe(document.body)
}

/** The "Settings" link of the app's main navigation: another page, out of the library. */
const settingsLink = () =>
  within(screen.getAllByRole('navigation', { name: 'Main' })[0] ?? document.body).getByRole(
    'link',
    { name: 'Settings' },
  )

describe('Editing mode: keys, wherever the focus is', () => {
  it('saves on Ctrl+S with the focus outside the editor', async () => {
    const api = fakeApi()
    const times = writeTimes(api)
    const { editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)
    const typedAt = Date.now()
    focusPage()

    const key = press('s', { ctrl: true })

    expect(key.defaultPrevented).toBe(true)
    await waitFor(() => {
      expect(writes(api)).toHaveLength(1)
    })
    expect((times[0] ?? Infinity) - typedAt).toBeLessThan(AUTOSAVE_MS)
    expect(api.library.notes[PLAN]).toBe(MINE)
  })

  it('saves on Cmd+S (macOS)', async () => {
    const api = fakeApi()
    const times = writeTimes(api)
    const { editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)
    const typedAt = Date.now()
    focusEditor(editor)

    const key = press('s', { meta: true })

    expect(key.defaultPrevented).toBe(true)
    await waitFor(() => {
      expect(writes(api)).toHaveLength(1)
    })
    expect((times[0] ?? Infinity) - typedAt).toBeLessThan(AUTOSAVE_MS)
  })

  it('switches to reading mode on Ctrl+E with the focus outside the editor, saving first', async () => {
    const { api, router, editor } = await openEditing()
    typeIn(editor, TYPED)
    focusPage()

    const key = press('e', { ctrl: true })

    expect(key.defaultPrevented).toBe(true)
    await expectMode(router, 'Reading')
    expect(await noteView(PLAN_TITLE).findByText(TYPED_SHOWN)).toBeInTheDocument()
    expect(api.library.notes[PLAN]).toBe(MINE)
  })

  it('switches both ways on Cmd+E (macOS)', async () => {
    const { router } = await openNote(PLAN)

    press('e', { meta: true })
    await expectMode(router, 'Editing')
    focusEditor(await findEditor())

    press('e', { meta: true })
    await expectMode(router, 'Reading')
  })

  it.each([
    ['Ctrl+Shift+E', 'e', { ctrl: true, shift: true }],
    ['Ctrl+Alt+E (AltGr+E types a letter on some layouts)', 'e', { ctrl: true, alt: true }],
    ['Cmd+Shift+E', 'e', { meta: true, shift: true }],
    ['Ctrl+Shift+S', 's', { ctrl: true, shift: true }],
    ['Ctrl+Alt+S', 's', { ctrl: true, alt: true }],
  ])('leaves %s to the browser: no mode switch and no save', async (_, letter, modifiers) => {
    const { api, router, editor } = await openEditing()
    typeIn(editor, TYPED)
    focusEditor(editor)

    const key = press(letter, modifiers)
    await pause(100)

    expect(key.defaultPrevented).toBe(false)
    await expectMode(router, 'Editing')
    expect(writes(api)).toEqual([])
  })

  it('leaves Ctrl+Shift+E to the browser in reading mode too', async () => {
    const { router } = await openNote(PLAN)

    const key = press('e', { ctrl: true, shift: true })
    await pause(100)

    expect(key.defaultPrevented).toBe(false)
    await expectMode(router, 'Reading')
  })

  it('opens find and replace on Ctrl+F, taken from the browser; replacing saves on its own', async () => {
    const { api, user, editor } = await openEditing()
    focusEditor(editor)

    const key = press('f', { ctrl: true })

    expect(key.defaultPrevented).toBe(true)
    const find = await screen.findByRole('textbox', { name: 'Find' })
    const replace = screen.getByRole('textbox', { name: 'Replace' })

    await user.type(find, 'Monday')
    await user.type(replace, 'Tuesday')
    await user.click(screen.getByRole('button', { name: /replace all/i }))

    expect(textOf(editor)).toBe(PLAN_TEXT.replace('Monday', 'Tuesday'))
    await elapse(AUTOSAVE_MS + 100)
    await waitFor(() => {
      expect(api.library.notes[PLAN]).toBe(PLAN_TEXT.replace('Monday', 'Tuesday'))
    })
  })

  it('indents a list item with Tab and brings it back with Shift+Tab', async () => {
    const { editor } = await openEditing()
    placeCursor(editor, PLAN_TEXT.indexOf('- Friday') + 4)

    const tab = press('Tab')

    expect(tab.defaultPrevented).toBe(true)
    const indented = editor.state.doc.lineAt(editor.state.selection.main.head).text
    expect(indented).toMatch(/^\s+- Friday: a call with the tutor$/)

    const back = press('Tab', { shift: true })

    expect(back.defaultPrevented).toBe(true)
    expect(textOf(editor)).toBe(PLAN_TEXT)
  })

  it('lets Tab leave the editor after Escape: the keyboard is not trapped', async () => {
    const { editor } = await openEditing()
    focusEditor(editor)

    press('Escape')
    const tab = press('Tab')

    expect(tab.defaultPrevented).toBe(false)
    expect(textOf(editor)).toBe(PLAN_TEXT)
  })
})

describe('Editing mode: leaving for another page', () => {
  it('saves at once when the learner leaves the library', async () => {
    const api = fakeApi()
    const times = writeTimes(api)
    const { user, router, editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)
    const typedAt = Date.now()

    await user.click(settingsLink())

    await expectUrl(router, '/settings')
    expect(writes(api).map((write) => write.text)).toEqual([MINE])
    expect((times[0] ?? Infinity) - typedAt).toBeLessThan(AUTOSAVE_MS)
    expect(api.library.notes[PLAN]).toBe(MINE)
  })

  it('asks "Leave without saving?" when that save fails: Stay keeps the note, Leave goes', async () => {
    const api = fakeApi({ writeFile: refuseWrites })
    const { user, router, editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)

    await user.click(settingsLink())

    let question = await findLeaveQuestion()
    await user.click(within(question).getByRole('button', { name: 'Stay' }))
    await waitFor(() => {
      expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    })
    expect(router.history.location.pathname).toBe(libraryHref(PLAN))
    expect(textOf(await findEditor())).toBe(MINE)

    await user.click(settingsLink())
    question = await findLeaveQuestion()
    await user.click(within(question).getByRole('button', { name: 'Leave' }))

    await expectUrl(router, '/settings')
    expect(api.library.notes[PLAN]).toBe(PLAN_TEXT)
  })

  it('Close on a deleted note leaves without asking, even with more typed after the banner', async () => {
    const { api, user, router, editor, banner } = await conflicted(null)
    typeIn(editor, '\n\nSaturday: films')
    await elapse(AUTOSAVE_MS * 2)

    await user.click(within(banner).getByRole('button', { name: 'Close' }))

    await expectUrl(router, '/library')
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    expect(writes(api)).toHaveLength(1)
    expect(api.library.notes[PLAN]).toBeUndefined()
  })
})

describe('Editing mode: the page unloading (beforeunload)', () => {
  /**
   * The app in the window's own URL, with the hash history it uses for real (the memory history
   * of the other tests has no `beforeunload`): at `#/library/<path>?mode=edit`.
   */
  async function openInWindow(api: FakeApi = fakeApi()) {
    window.history.replaceState(null, '', `/#${libraryHref(PLAN)}?mode=edit`)
    vi.stubGlobal('fetch', api.fetch)
    const queryClient = createAppQueryClient()
    queryClient.setDefaultOptions({
      queries: { retry: false, staleTime: 30_000 },
      mutations: { retry: false },
    })
    const history = createHashHistory()
    const router = createAppRouter(queryClient, history)
    render(<App queryClient={queryClient} router={router} />)
    onTestFinished(() => {
      history.destroy()
      window.history.replaceState(null, '', '/')
    })
    const editor = await findEditor()
    return { api, router, editor }
  }

  it('asks the browser to stay while a change is unsaved, and not once it is saved', async () => {
    const { editor } = await openInWindow()
    await findStatus(SAVED)
    expect(unloadPage().defaultPrevented).toBe(false)

    typeIn(editor, TYPED)
    await findStatus(DIRTY)

    expect(unloadPage().defaultPrevented).toBe(true)

    await elapse(AUTOSAVE_MS)
    await findStatus(SAVED)

    expect(unloadPage().defaultPrevented).toBe(false)
  })

  it('asks it to stay while a save has failed, and while a conflict is open', async () => {
    const refusing = { now: true }
    const api = fakeApi({ writeFile: () => (refusing.now ? refuseWrites() : undefined) })
    const { editor } = await openInWindow(api)

    typeIn(editor, TYPED)
    await elapse(AUTOSAVE_MS)
    await findStatus(notSaved(UNWRITABLE))

    expect(unloadPage().defaultPrevented).toBe(true)

    refusing.now = false
    api.library.notes[PLAN] = THEIRS
    typeIn(editor, '\n\nSaturday: films')
    await elapse(AUTOSAVE_MS)
    await findBanner(CONFLICT)

    expect(unloadPage().defaultPrevented).toBe(true)
  })
})

describe('Editing mode: the note read again while it is edited', () => {
  it('keeps the same editor and what is typed when the note is read again (the window comes back)', async () => {
    const { api, editor, queryClient } = await openEditing()
    typeIn(editor, '\n\nSaturday')
    await settled(queryClient)
    const reads = api.calls(FILE_ROUTE)
    // Changed elsewhere, so the read brings a new note into the page.
    api.library.notes[PLAN] = THEIRS

    showPage()
    await waitFor(() => {
      expect(api.calls(FILE_ROUTE)).toBeGreaterThan(reads)
    })
    await settled(queryClient)
    typeIn(currentEditor(), ' and films')

    expect(currentEditor()).toBe(editor)
    expect(textOf(editor)).toBe(`${PLAN_TEXT}\n\nSaturday and films`)
  })

  it('a note changed elsewhere and read again: the next save is a conflict, not a silent overwrite', async () => {
    const api = fakeApi()
    const statuses = writeStatuses(api)
    const { editor, file, queryClient } = await openEditing(PLAN, api)
    api.library.notes[PLAN] = THEIRS

    showPage()
    await settled(queryClient)
    // The editor was not reloaded with their version (nothing was unsaved: the ruling).
    expect(textOf(editor)).toBe(PLAN_TEXT)

    typeIn(editor, TYPED)
    await elapse(AUTOSAVE_MS)

    await findBanner(CONFLICT)
    expect(writes(api)).toEqual([{ path: PLAN, text: MINE, version: file.version }])
    expect(statuses).toEqual([409])
    expect(api.library.notes[PLAN]).toBe(THEIRS)
  })

  it('the window coming back does not save: only hiding it does', async () => {
    const { api, editor } = await openEditing()
    typeIn(editor, TYPED)

    showPage()
    await pause(100)

    expect(writes(api)).toEqual([])
  })

  it('a note deleted elsewhere and read again while a change is unsaved: the text stays, and saving offers Save it again', async () => {
    const { api, editor, queryClient } = await openEditing()
    await settled(queryClient)
    typeIn(editor, TYPED)
    Reflect.deleteProperty(api.library.notes, PLAN)

    showPage()
    await settled(queryClient)
    await elapse(AUTOSAVE_MS)

    expect(textOf(currentEditor())).toBe(MINE)
    await findBanner(DELETED)
  })

  it('a read on its way when a save answers does not put the older note back (reading mode shows the save)', async () => {
    const { api, user, router, editor, queryClient } = await openEditing()
    await settled(queryClient)
    const reads = holdAnswers(api, FILE_ROUTE)
    typeIn(editor, TYPED)

    // The window comes back: a read of the note as it is now (without the typed text) is on its way.
    showPage()
    await waitFor(() => {
      expect(reads.held()).toBe(1)
    })
    // Ctrl+S: the typed text is saved while that read is still out.
    focusEditor(editor)
    press('s', { ctrl: true })
    await findStatus(SAVED)
    reads.release()
    await settled(queryClient)

    await user.click(modeControl().getByRole('radio', { name: 'Reading' }))

    await expectMode(router, 'Reading')
    expect(api.library.notes[PLAN]).toBe(MINE)
    expect(await noteView(PLAN_TITLE).findByText(TYPED_SHOWN)).toBeInTheDocument()
  })
})

describe('Editing mode: renaming the note being edited', () => {
  it('keeps a change not yet saved: it ends up in the renamed note, without asking', async () => {
    const { api, user, router, editor } = await openEditing()
    typeIn(editor, TYPED)

    await user.click(actionsButton(PLAN_TITLE, noteView(PLAN_TITLE)))
    await user.click(
      within(await screen.findByRole('menu')).getByRole('menuitem', { name: 'Rename' }),
    )
    const field = await findNameField()
    await user.clear(field)
    await user.type(field, 'Week plan{Enter}')

    await expectUrl(router, libraryHref('Week plan.md'))
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    await waitFor(() => {
      expect(api.library.notes['Week plan.md']).toBe(MINE)
    })
    expect(api.library.notes[PLAN]).toBeUndefined()
  })
})

/** A move asked of the api (`POST /v1/library/move`): a rename. */
const MOVE = 'POST /v1/library/move'
/** What the header's name field says when the note's last changes cannot be saved first. */
const UNSAVED_HEADER = 'The note’s last changes are not saved yet: save them first.'
/** What the tree's name field says when the open note's last changes cannot be saved first. */
const UNSAVED_TREE = 'The open note’s last changes are not saved yet: save them first.'
/** What the api says when a rename would land on a note that exists. */
const TAKEN = 'progress.md already exists.'

/** Rename from the "⋯" menu in the open note's header: the name field, once focused. */
async function renameFromHeader(user: UserEvent, title: string = PLAN_TITLE) {
  await user.click(actionsButton(title, noteView(title)))
  await user.click(
    within(await screen.findByRole('menu')).getByRole('menuitem', { name: 'Rename' }),
  )
  const field = await findNameField()
  await waitFor(() => {
    expect(field).toHaveFocus()
  })
  return field
}

/** Rename the entry called `name` from its menu in the tree: the name field, once focused. */
async function renameInTree(user: UserEvent, name: string) {
  await chooseAction(user, name, 'Rename')
  const field = await findNameField()
  await waitFor(() => {
    expect(field).toHaveFocus()
  })
  return field
}

/** Types `next` over the name in `field` and commits it with Enter. */
async function commitName(user: UserEvent, field: HTMLElement, next: string) {
  await user.clear(field)
  await user.type(field, `${next}{Enter}`)
}

/** The routes among `routes` the UI called, in the order it called them. */
const callsTo = (api: FakeApi, ...routes: string[]) =>
  api.fetch.mock.calls
    .map(([request]) => `${request.method} ${new URL(request.url).pathname}`)
    .filter((route) => routes.includes(route))

describe('Editing mode: a rename when the last changes cannot be saved', () => {
  it('from the header: nothing moves, the name field says why, and the text stays in the editor', async () => {
    const api = fakeApi({ writeFile: refuseWrites })
    const { user, router, editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)

    const field = await renameFromHeader(user)
    await commitName(user, field, 'Week plan')

    await waitFor(() => {
      expectRefused(field, UNSAVED_HEADER)
    })
    expect(api.calls(MOVE)).toBe(0)
    expect(router.history.location.pathname).toBe(libraryHref(PLAN))
    expect(api.library.notes[PLAN]).toBe(PLAN_TEXT)
    expect(api.library.notes['Week plan.md']).toBeUndefined()
    expect(textOf(currentEditor())).toBe(MINE)
    await findStatus(notSaved(UNWRITABLE))
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
  })

  it('from the header, started again: the message is gone, and the api has its say once it saves', async () => {
    const refusing = { now: true }
    const api = fakeApi({ writeFile: () => (refusing.now ? refuseWrites() : undefined) })
    const { user, router, editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)
    let field = await renameFromHeader(user)
    await commitName(user, field, 'progress')
    await waitFor(() => {
      expectRefused(field, UNSAVED_HEADER)
    })
    await user.keyboard('{Escape}')

    refusing.now = false
    field = await renameFromHeader(user)
    await commitName(user, field, 'progress')

    // The change is saved first, then the api refuses the name itself: that is what it says now.
    await waitFor(() => {
      expectRefused(field, TAKEN)
    })
    expect(field).not.toHaveAccessibleDescription(expect.stringContaining(UNSAVED_HEADER))
    expect(api.library.notes[PLAN]).toBe(MINE)
    expect(callsTo(api, WRITE_ROUTE, MOVE).slice(-2)).toEqual([WRITE_ROUTE, MOVE])
    expect(router.history.location.pathname).toBe(libraryHref(PLAN))
  })

  it('from the tree: nothing moves, the name field says why, and the text stays in the editor', async () => {
    const api = fakeApi({ writeFile: refuseWrites })
    const { user, router, editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)

    const field = await renameInTree(user, PLAN_TITLE)
    await commitName(user, field, 'Week plan')

    await waitFor(() => {
      expectRefused(field, UNSAVED_TREE)
    })
    expect(api.calls(MOVE)).toBe(0)
    expect(treeItem(PLAN_TITLE)).toBeInTheDocument()
    expect(router.history.location.pathname).toBe(libraryHref(PLAN))
    expect(api.library.notes[PLAN]).toBe(PLAN_TEXT)
    expect(textOf(currentEditor())).toBe(MINE)
    await findStatus(notSaved(UNWRITABLE))
  })

  it('from the tree, started again: the message is gone, and the api has its say once it saves', async () => {
    const refusing = { now: true }
    const api = fakeApi({ writeFile: () => (refusing.now ? refuseWrites() : undefined) })
    const { user, editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)
    let field = await renameInTree(user, PLAN_TITLE)
    await commitName(user, field, 'progress')
    await waitFor(() => {
      expectRefused(field, UNSAVED_TREE)
    })
    await user.keyboard('{Escape}')
    expect(queryNameField()).not.toBeInTheDocument()

    refusing.now = false
    field = await renameInTree(user, PLAN_TITLE)
    await commitName(user, field, 'progress')

    await waitFor(() => {
      expectRefused(field, TAKEN)
    })
    expect(field).not.toHaveAccessibleDescription(expect.stringContaining(UNSAVED_TREE))
    expect(api.library.notes[PLAN]).toBe(MINE)
    expect(callsTo(api, WRITE_ROUTE, MOVE).slice(-2)).toEqual([WRITE_ROUTE, MOVE])
  })

  it('renaming another note from the tree does not wait for the open one: it moves all the same', async () => {
    const api = fakeApi({ writeFile: refuseWrites })
    api.library.notes['Ideas.md'] = '# Ideas\n\nA podcast in English every week.\n'
    const { user, router, editor } = await openEditing(PLAN, api)
    typeIn(editor, TYPED)

    const field = await renameInTree(user, 'Ideas')
    await commitName(user, field, 'Thoughts')

    await waitFor(() => {
      expect(treeItem('Thoughts')).toBeInTheDocument()
    })
    expect(api.sent.get(MOVE)).toEqual([{ source: 'Ideas.md', target: 'Thoughts.md' }])
    expect(queryNameField()).not.toBeInTheDocument()
    // The open note stays open, in editing mode, with what was typed.
    expect(router.history.location.pathname).toBe(libraryHref(PLAN))
    expect(router.state.location.search).toEqual({ mode: 'edit' })
    expect(textOf(currentEditor())).toBe(MINE)
  })
})

describe('Editing mode: renaming the folder that holds the note being edited', () => {
  const AIRPORT = 'Travel/Airport phrases.md'
  const AIRPORT_TITLE = 'Airport phrases'
  const MOVED = 'Trips/Airport phrases.md'
  const ASKED = '\nWhere is the taxi rank?\n'

  it('saves the change first, where the note was, then the note follows its folder, still editing', async () => {
    const api = fakeApi()
    const { user, router, editor, file } = await openEditing(AIRPORT, api)
    typeIn(editor, ASKED)

    const field = await renameInTree(user, 'Travel')
    await commitName(user, field, 'Trips')

    await expectUrl(router, libraryHref(MOVED))
    expect(router.state.location.search).toEqual({ mode: 'edit' })
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    expect(writes(api)).toEqual([
      { path: AIRPORT, text: `${file.text}${ASKED}`, version: file.version },
    ])
    expect(api.sent.get(MOVE)).toEqual([{ source: 'Travel', target: 'Trips' }])
    expect(callsTo(api, WRITE_ROUTE, MOVE)).toEqual([WRITE_ROUTE, MOVE])
    expect(api.library.notes[MOVED]).toBe(`${file.text}${ASKED}`)
    expect(api.library.notes[AIRPORT]).toBeUndefined()
    await screen.findByRole('region', { name: AIRPORT_TITLE })
    await waitFor(() => {
      expect(textOf(currentEditor())).toBe(`${file.text}${ASKED}`)
    })
  })

  it('moves nothing while that change cannot be saved, and says so in the tree', async () => {
    const api = fakeApi({ writeFile: refuseWrites })
    const { user, router, editor, file } = await openEditing(AIRPORT, api)
    typeIn(editor, ASKED)

    const field = await renameInTree(user, 'Travel')
    await commitName(user, field, 'Trips')

    await waitFor(() => {
      expectRefused(field, UNSAVED_TREE)
    })
    expect(api.calls(MOVE)).toBe(0)
    expect(router.history.location.pathname).toBe(libraryHref(AIRPORT))
    expect(api.library.notes[AIRPORT]).toBe(file.text)
    expect(textOf(currentEditor())).toBe(`${file.text}${ASKED}`)
  })
})

describe('Editing mode: a note that is not there', () => {
  it('a URL with mode=edit for a note that does not exist says so: no editor, no mode', async () => {
    renderApp(`${libraryHref('Nowhere.md')}?mode=edit`)

    expect(await screen.findByText(/This note does not exist/)).toBeInTheDocument()
    expect(queryEditorBox()).not.toBeInTheDocument()
    expect(screen.queryByRole('radiogroup', { name: 'Mode' })).not.toBeInTheDocument()
  })
})

describe('Editing mode: tasks', () => {
  it('ticking a task box in the editor saves the note on its own', async () => {
    const text = '# Tasks\n\n- [ ] Buy bread\n- [x] Call mum\n'
    const api = fakeApi()
    api.library.notes['Tasks.md'] = text
    const { user } = await openNote('Tasks.md', {
      api,
      url: `${libraryHref('Tasks.md')}?mode=edit`,
    })
    const editor = await findEditor()

    await user.click(within(noteRegion('Tasks')).getByRole('checkbox', { name: 'To do' }))

    expect(textOf(editor)).toBe(text.replace('- [ ] Buy bread', '- [x] Buy bread'))
    await elapse(AUTOSAVE_MS + 100)
    await waitFor(() => {
      expect(api.library.notes['Tasks.md']).toBe(text.replace('- [ ]', '- [x]'))
    })
  })
})

describe('Editing mode: accessibility', () => {
  it('the save status is a polite live region inside the note, and the conflict banner an alert', async () => {
    const { editor } = await openEditing()

    const status = await findStatus(SAVED)
    expect(noteRegion(PLAN_TITLE)).toContainElement(status)
    expect(status.getAttribute('aria-live') ?? 'polite').toBe('polite')
    expect(status).toHaveAttribute('role', 'status')

    typeIn(editor, TYPED)
    await findStatus(DIRTY)
  })

  it('the conflict banner is an alert inside the note', async () => {
    const { banner } = await conflicted()

    expect(banner).toHaveAttribute('role', 'alert')
    expect(noteRegion(PLAN_TITLE)).toContainElement(banner)
  })
})

describe('Editing mode: Keep my version when it goes wrong', () => {
  it('refused by the api: the banner stays, the text is kept, and it works once the api takes it', async () => {
    const refusing = { now: false }
    const api = fakeApi({ writeFile: () => (refusing.now ? refuseWrites() : undefined) })
    const { user, editor, banner } = await conflicted(THEIRS, api)

    refusing.now = true
    await user.click(within(banner).getByRole('button', { name: 'Keep my version' }))

    const again = await findBanner(CONFLICT)
    expect(textOf(currentEditor())).toBe(MINE)
    expect(api.library.notes[PLAN]).toBe(THEIRS)

    refusing.now = false
    await user.click(within(again).getByRole('button', { name: 'Keep my version' }))

    await findStatus(SAVED)
    expect(queryBanner()).toBeUndefined()
    expect(api.library.notes[PLAN]).toBe(MINE)
    expect(textOf(editor)).toBe(MINE)
  })

  it('the note changed once more meanwhile: the banner stays, and the next Keep my version writes over the newest', async () => {
    const api = fakeApi()
    const statuses = writeStatuses(api)
    const { user, banner } = await conflicted(THEIRS, api)
    const newest = `${THEIRS}- Friday: the note-taker again\n`
    api.library.notes[PLAN] = newest

    await user.click(within(banner).getByRole('button', { name: 'Keep my version' }))
    await waitFor(() => {
      expect(statuses).toEqual([409, 409])
    })
    const again = await findBanner(CONFLICT)
    expect(api.library.notes[PLAN]).toBe(newest)

    await user.click(within(again).getByRole('button', { name: 'Keep my version' }))

    await findStatus(SAVED)
    expect(writes(api).at(-1)).toEqual({
      path: PLAN,
      text: MINE,
      version: await versionFor(PLAN, newest),
    })
    expect(api.library.notes[PLAN]).toBe(MINE)
  })
})
