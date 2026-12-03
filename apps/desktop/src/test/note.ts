import { screen, waitFor, within } from '@testing-library/react'
import { expect } from 'vitest'

import { libraryHref } from '@/features/library/use-library'
import type { Schemas } from '@/lib/api/client'

import { fakeApi, type FakeApi } from './fake-api'
import { findTree } from './library'
import { renderApp } from './render-app'

type LibraryFile = Schemas['LibraryFile']

/** A note read (`GET /v1/library/file`). */
export const FILE_ROUTE = 'GET /v1/library/file'
/** A note written (`PUT /v1/library/file`). */
export const WRITE_ROUTE = 'PUT /v1/library/file'
/** The spec: a note is read every 5 s while its notes are pending or a check is running. */
export const NOTE_POLL_MS = 5_000
/** What a task checkbox says when the note changed since it was read (a 409). */
export const CHANGED = 'This note changed; try again.'

/**
 * The note at `path` as the fake api answers it now, read without the UI: its `title` and
 * `version` (the read is counted in `api.calls`, like any other).
 */
export async function readFile(api: FakeApi, path: string): Promise<LibraryFile> {
  const url = `${window.location.origin}/v1/library/file?path=${encodeURIComponent(path)}`
  const response = await api.fetch(new Request(url))
  expect(response.status, `${path} cannot be read`).toBe(200)
  return (await response.json()) as LibraryFile
}

/**
 * Every answer of `GET /v1/library/file` for `path` passes through `change` (fields the fake
 * does not derive from the text: `checking`, `properties_error`, list properties…). Works
 * before or after the app is rendered: it wraps the fake's own `fetch`.
 */
export function withFile(
  api: FakeApi,
  path: string,
  change: (file: LibraryFile) => LibraryFile,
): FakeApi {
  const answer = api.fetch.getMockImplementation()
  if (!answer) throw new Error('The fake api has no fetch implementation')
  api.fetch.mockImplementation(async (request: Request) => {
    const response = await answer(request)
    const url = new URL(request.url)
    const read = `${request.method} ${url.pathname}` === FILE_ROUTE
    if (!read || url.searchParams.get('path') !== path || response.status !== 200) {
      return response
    }
    return Response.json(change((await response.json()) as LibraryFile))
  })
  return api
}

/** The open note: a region named by its title (the page's `h1`). */
export const noteRegion = (title: string) => screen.getByRole('region', { name: title })

/** Queries inside the open note (its header and body), not the tree beside it. */
export const noteView = (title: string) => within(noteRegion(title))

/**
 * The whole app at the note `path` (with `text` as its content, when given), once the tree is
 * listed and the page shows the note: the region named by the note's title.
 */
export async function openNote(
  path: string,
  { text, api = fakeApi(), url }: { text?: string; api?: FakeApi; url?: string } = {},
) {
  if (text !== undefined) api.library.notes[path] = text
  const file = await readFile(api, path)
  const view = renderApp(url ?? libraryHref(path), api)
  await findTree() // wikilinks resolve against the tree's notes
  await screen.findByRole('region', { name: file.title })
  return { ...view, file, note: () => noteView(file.title) }
}

/** The bodies the UI sent to `PUT /v1/library/file`, in order. */
export const writes = (api: FakeApi) => (api.sent.get(WRITE_ROUTE) ?? []) as Schemas['FileWrite'][]

/**
 * The checkbox of a task list item whose own text is `text`: the `index`-th such item (from 0)
 * when the note has several.
 */
export function taskBox(title: string, text: string, index = 0) {
  const items = noteView(title)
    .getAllByRole('listitem')
    .filter((item) => item.textContent.trim() === text)
  const item = items[index]
  if (!item) throw new Error(`The note has no task "${text}" number ${String(index + 1)}`)
  return within(item).getByRole('checkbox')
}

/** The callout (`<details>` or `<aside>`) whose title is `title`. */
export function callout(title: string) {
  const found = screen.getByText(title).closest('details, aside')
  if (!(found instanceof HTMLElement)) throw new Error(`No callout is titled "${title}"`)
  return found
}

/** A verdict line of the open note: `data-verdict="right"` or `"wrong"`. */
export const verdicts = (region: HTMLElement) => [
  ...region.querySelectorAll<HTMLElement>('[data-verdict]'),
]

/** The page's "Reading | Editing" control: a radio group named "Mode". */
export const modeControl = () => within(screen.getByRole('radiogroup', { name: 'Mode' }))

/** The note shows in `mode` (Reading or Editing), as the control and the URL say. */
export async function expectMode(
  router: ReturnType<typeof renderApp>['router'],
  mode: 'Reading' | 'Editing',
) {
  await waitFor(() => {
    expect(modeControl().getByRole('radio', { name: mode })).toBeChecked()
  })
  const other = mode === 'Reading' ? 'Editing' : 'Reading'
  expect(modeControl().getByRole('radio', { name: other })).not.toBeChecked()
  const search: { mode?: string | undefined } = router.state.location.search
  expect(search.mode ?? 'read').toBe(mode === 'Reading' ? 'read' : 'edit')
}

/**
 * An element of the note whose attributes could run code: an `on*` handler, or a link, source or
 * form target with a `javascript:`, `vbscript:` or `data:` URL.
 */
export function scriptable(region: HTMLElement): string[] {
  const found: string[] = []
  for (const element of region.querySelectorAll('*')) {
    for (const { name, value } of element.attributes) {
      const url = ['href', 'src', 'action', 'formaction', 'xlink:href', 'srcset'].includes(name)
      if (name.startsWith('on') || (url && /^\s*(javascript|vbscript|data):/i.test(value))) {
        found.push(`<${element.tagName.toLowerCase()} ${name}="${value}">`)
      }
    }
  }
  return found
}

/**
 * Holds the fake's answers to `route` ("METHOD /path") until `release()`: the request reaches the
 * fake at once (it is counted and acted on), but the UI waits for its answer meanwhile, as it
 * would for a slow disk. `held()` is how many requests are waiting.
 */
export function holdAnswers(api: FakeApi, route: string) {
  const answer = api.fetch.getMockImplementation()
  if (!answer) throw new Error('The fake api has no fetch implementation')
  let open = false
  const waiting: (() => void)[] = []
  api.fetch.mockImplementation(async (request: Request) => {
    const response = answer(request)
    if (open || `${request.method} ${new URL(request.url).pathname}` !== route) return response
    await new Promise<void>((resolve) => waiting.push(resolve))
    return response
  })
  return {
    held: () => waiting.length,
    release: () => {
      open = true
      for (const resolve of waiting.splice(0)) resolve()
    },
  }
}

/**
 * The note's rendered body (its Markdown), without the page's header: what a note's own text
 * produced, apart from the app's icons, breadcrumbs and buttons.
 */
export function noteBody(title: string): HTMLElement {
  const region = noteRegion(title)
  const header = region.querySelector('header')
  const body = [...region.children].find(
    (child): child is HTMLElement => child !== header && child instanceof HTMLElement,
  )
  if (!body) throw new Error(`The note "${title}" shows no body`)
  return body
}
