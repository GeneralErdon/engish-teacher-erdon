import { EditorView } from '@codemirror/view'
import { act, screen, waitFor } from '@testing-library/react'
import { vi } from 'vitest'

import type { Schemas } from '@/lib/api/client'

import { fakeApi, type FakeApi } from './fake-api'
import { WRITE_ROUTE, readFile } from './note'
import { liveRegions } from './panel'

type LibraryFile = Schemas['LibraryFile']

/**
 * The spec's autosave delay: 1 s after the last keystroke. The hook exports its own
 * `AUTOSAVE_MS`, and its test pins that to this.
 */
export const AUTOSAVE_MS = 1000

/** The editor's accessible name: CodeMirror's content element, `role="textbox"`. */
export const NOTE_TEXT = 'Note text'

/** The spec's banner, word for word, when the note changed since the editor loaded it. */
export const CONFLICT = 'This note changed outside the editor (the note-taker or another app).'
/** The banner when the note was deleted elsewhere: its copy is the builder's; it says so. */
export const DELETED = /deleted/i
/** The question asked before leaving a note whose last changes could not be saved. */
export const LEAVE_QUESTION = 'Leave without saving?'
/** The question "Use the other version" asks first: the editor's text would be dropped. */
export const USE_THEIRS_QUESTION = 'Use the other version?'

/** What the save status says (a polite live region in the note's header). */
export const SAVED = 'Saved'
export const SAVING = 'Saving…'
export const DIRTY = 'Unsaved changes'
export const notSaved = (reason: string) => `Not saved: ${reason}`

/** The api's refusal when the folder cannot be written: a 422 with its `detail`. */
export const UNWRITABLE = 'The learning folder could not be written: Permission denied.'
export const refuseWrites = () => Response.json({ detail: UNWRITABLE }, { status: 422 })

/** The CodeMirror view behind the "Note text" textbox (its `.cm-content`). */
export function editorOf(box: HTMLElement): EditorView {
  const root = box.closest<HTMLElement>('.cm-editor') ?? box
  const view = EditorView.findFromDOM(root)
  if (!view) throw new Error(`"${NOTE_TEXT}" is not a CodeMirror editor`)
  return view
}

/** The editor's textbox, or null when the note is not in editing mode. */
export const queryEditorBox = () => screen.queryByRole('textbox', { name: NOTE_TEXT })

/** The editor shown now (it throws when there is none): for `waitFor`. */
export const currentEditor = () => editorOf(screen.getByRole('textbox', { name: NOTE_TEXT }))

/** The editor, once editing mode has loaded it (it is imported lazily). */
export async function findEditor(): Promise<EditorView> {
  return editorOf(await screen.findByRole('textbox', { name: NOTE_TEXT }))
}

/** The editor's whole text, as it would be saved. */
export const textOf = (view: EditorView) => view.state.doc.toString()

/**
 * The learner types `text` at `at` (the end, by default): one transaction, marked as typing
 * (`input.type`), with the cursor after it, as a keystroke makes.
 */
export function typeIn(view: EditorView, text: string, at = view.state.doc.length) {
  act(() => {
    view.dispatch({
      changes: { from: at, insert: text },
      selection: { anchor: at + text.length },
      userEvent: 'input.type',
    })
  })
}

/** Puts the cursor at `at` and the keyboard focus in the editor. */
export function placeCursor(view: EditorView, at: number) {
  act(() => {
    view.focus()
    view.dispatch({ selection: { anchor: at } })
  })
}

/** Keyboard focus in the editor, where the learner types. */
export function focusEditor(view: EditorView) {
  act(() => {
    view.focus()
  })
}

/** The `keyCode`s of the named keys the tests press (CodeMirror reads Tab and Escape by code). */
const KEY_CODES: Record<string, number> = { Enter: 13, Tab: 9, Escape: 27 }

/**
 * A `keydown` on the focused element (the editor's content, or the page), bubbling and
 * cancelable as a real one: `ctrl` for Ctrl (the Linux and Windows "Mod"), `meta` for Cmd (the
 * macOS "Mod"). Returns the event, to see whether the app took it (`defaultPrevented`).
 */
export function press(
  key: string,
  { ctrl = false, shift = false, meta = false, alt = false } = {},
): KeyboardEvent {
  const letter = /^[a-z]$/i.test(key)
  const event = new KeyboardEvent('keydown', {
    key,
    code: letter ? `Key${key.toUpperCase()}` : key,
    keyCode: letter ? key.toUpperCase().charCodeAt(0) : (KEY_CODES[key] ?? 0),
    ctrlKey: ctrl,
    shiftKey: shift,
    metaKey: meta,
    altKey: alt,
    bubbles: true,
    cancelable: true,
  })
  const target = document.activeElement ?? document.body
  act(() => {
    target.dispatchEvent(event)
  })
  return event
}

/** The window is hidden (another app, a minimised window): `visibilitychange` to `hidden`. */
export function hidePage() {
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden')
  vi.spyOn(document, 'hidden', 'get').mockReturnValue(true)
  act(() => {
    document.dispatchEvent(new Event('visibilitychange', { bubbles: true }))
  })
}

/**
 * The window is shown again (the learner comes back): `visibilitychange` to `visible`, on the
 * document. It bubbles to the window, where TanStack Query hears it and reads the note again.
 */
export function showPage() {
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible')
  vi.spyOn(document, 'hidden', 'get').mockReturnValue(false)
  act(() => {
    document.dispatchEvent(new Event('visibilitychange', { bubbles: true }))
  })
}

/**
 * The browser is about to unload the page (a reload, the tab closed): a cancelable
 * `beforeunload` on the window. Returns the event: `defaultPrevented` means the page asked to stay.
 */
export function unloadPage(): Event {
  const event = new Event('beforeunload', { cancelable: true })
  act(() => {
    window.dispatchEvent(event)
  })
  return event
}

/**
 * Requests to `route` ("METHOD /path") wait one by one: `release()` lets the oldest waiting one
 * through, and the fake answers it then, as it is at that moment. `arrived` lists every request
 * that reached the route, released or not. Wraps the fake's own `fetch`.
 */
export function oneByOne(api: FakeApi, route: string) {
  const answer = api.fetch.getMockImplementation()
  if (!answer) throw new Error('The fake api has no fetch implementation')
  const arrived: Request[] = []
  const waiting: (() => void)[] = []
  api.fetch.mockImplementation(async (request: Request) => {
    if (`${request.method} ${new URL(request.url).pathname}` === route) {
      arrived.push(request)
      await new Promise<void>((resolve) => waiting.push(resolve))
    }
    return answer(request)
  })
  return {
    arrived,
    /** How many requests are waiting for their answer. */
    waiting: () => waiting.length,
    release: () => {
      const next = waiting.shift()
      if (!next) throw new Error(`No request to ${route} is waiting`)
      next()
    },
  }
}

/** Lets fake time run for `ms` (timers fire, requests answer). */
export const elapse = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms))

/**
 * The (fake) clock's `Date.now()` each time `PUT /v1/library/file` reached the api, in order:
 * to tell a save made at once from one made by the 1 s timer. Wraps the fake's own `fetch`.
 */
export function writeTimes(api: FakeApi): number[] {
  const answer = api.fetch.getMockImplementation()
  if (!answer) throw new Error('The fake api has no fetch implementation')
  const times: number[] = []
  api.fetch.mockImplementation(async (request: Request) => {
    if (`${request.method} ${new URL(request.url).pathname}` === WRITE_ROUTE) {
      times.push(Date.now())
    }
    return answer(request)
  })
  return times
}

/**
 * The status codes the api answered `PUT /v1/library/file` with, in order (a 409 is a
 * conflict). Wraps the fake's own `fetch`.
 */
export function writeStatuses(api: FakeApi): number[] {
  const answer = api.fetch.getMockImplementation()
  if (!answer) throw new Error('The fake api has no fetch implementation')
  const statuses: number[] = []
  api.fetch.mockImplementation(async (request: Request) => {
    const response = await answer(request)
    if (`${request.method} ${new URL(request.url).pathname}` === WRITE_ROUTE) {
      statuses.push(response.status)
    }
    return response
  })
  return statuses
}

/** The version the api gives the note at `path` when it holds `text` (it depends on nothing else). */
export async function versionFor(path: string, text: string): Promise<string> {
  const scratch = fakeApi()
  scratch.library.notes[path] = text
  return (await readFile(scratch, path)).version
}

/** The note at `path` as the api answers it now: a `LibraryFile`. */
export const fileAt = (api: FakeApi, path: string): Promise<LibraryFile> => readFile(api, path)

/** The polite live region that says exactly `text` ("Saved", "Saving…"…), once one does. */
export function findStatus(text: string) {
  return waitFor(() => {
    const regions = liveRegions()
    const region = regions.find((candidate) => candidate.textContent.trim() === text)
    if (!region) {
      const said = regions.map((candidate) => JSON.stringify(candidate.textContent.trim()))
      throw new Error(`No polite live region says "${text}" (they say ${said.join(', ')})`)
    }
    return region
  })
}

/** The `role="alert"` banner whose text holds `text` (the conflict's copy, by default), once shown. */
export function findBanner(text: string | RegExp = CONFLICT) {
  return waitFor(() => {
    const banner = screen
      .queryAllByRole('alert')
      .find((alert) =>
        typeof text === 'string' ? alert.textContent.includes(text) : text.test(alert.textContent),
      )
    if (!banner) throw new Error(`No alert says ${String(text)}`)
    return banner
  })
}

/** The alert banner that holds `text`, or undefined when none does. */
export const queryBanner = (text: string | RegExp = CONFLICT) =>
  screen
    .queryAllByRole('alert')
    .find((alert) =>
      typeof text === 'string' ? alert.textContent.includes(text) : text.test(alert.textContent),
    )
