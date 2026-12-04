import { screen, waitFor, within } from '@testing-library/react'
import { expect } from 'vitest'

import type { FakeApi } from './fake-api'

/** The folder browser's heading (the spec, "The folder browser"). */
export const FOLDER_BROWSER_TITLE = 'Folders on the computer that runs the api'
/** `errorMessage` for an api that does not answer at all. */
export const UNREACHABLE_MESSAGE = 'Could not reach the api. Is it running?'

/** The button that opens the folder browser. */
export const browseButton = () => screen.getByRole('button', { name: 'Browse…' })
/** The open folder browser, if it is open. */
export const browserShown = () => screen.queryByRole('dialog', { name: FOLDER_BROWSER_TITLE })

const text = (element: Element) => element.textContent.trim()

/** One `GET /v1/notebook/folders` the UI sent, as it went on the wire. */
export interface FolderRequest {
  /** The query string as sent, without its `?`: `""` when there is none. */
  query: string
  /** The parameters' names, in order. */
  keys: string[]
  /** `path`, decoded; `null` when it was not sent at all. */
  path: string | null
}

/** Every `GET /v1/notebook/folders` the UI sent, in order. */
export function folderRequests(api: FakeApi): FolderRequest[] {
  return api.fetch.mock.calls
    .map(([request]) => request)
    .filter(
      (request) =>
        request.method === 'GET' && new URL(request.url).pathname === '/v1/notebook/folders',
    )
    .map((request) => {
      const { url } = request
      const params = new URL(url).searchParams
      return {
        query: url.includes('?') ? url.slice(url.indexOf('?') + 1) : '',
        keys: [...params.keys()],
        path: params.get('path'),
      }
    })
}

/** The `path` of each `GET /v1/notebook/folders`, in order: `null` when none was sent. */
export const pathsSent = (api: FakeApi) => folderRequests(api).map((request) => request.path)

/**
 * Every `GET /v1/notebook/folders` from now on waits until it is let go on its own, so a test can
 * answer them in any order. The fake answers each one as it is when let go. Works before or
 * after the UI is rendered: it wraps the fake's own `fetch`.
 */
export function holdingFolders(api: FakeApi) {
  const answer = api.fetch.getMockImplementation()
  if (!answer) throw new Error('The fake api has no fetch implementation')
  /** The requests held so far, in the order they came: each with its `path` (`null`: none). */
  const held: { path: string | null; release: () => void }[] = []
  api.fetch.mockImplementation(async (request: Request) => {
    const url = new URL(request.url)
    if (request.method === 'GET' && url.pathname === '/v1/notebook/folders') {
      await new Promise<void>((resolve) => {
        held.push({ path: url.searchParams.get('path'), release: resolve })
      })
    }
    return answer(request)
  })
  return {
    held,
    /** Waits until `count` requests are held. */
    arrived: (count: number) =>
      waitFor(() => {
        expect(held).toHaveLength(count)
      }),
    /** Lets the `index`th request held (from 0, in the order they came) be answered. */
    release: (index: number) => {
      const request = held[index]
      if (!request) throw new Error(`No folder listing #${String(index)} is held`)
      request.release()
    },
  }
}

/** The breadcrumb: a navigation landmark named "Breadcrumb", inside the dialog. */
export const breadcrumb = (dialog: HTMLElement) =>
  within(dialog).getByRole('navigation', { name: 'Breadcrumb' })

/** The crumb of the folder shown: the one marked `aria-current`. */
const currentCrumb = (nav: HTMLElement) =>
  nav.querySelector<HTMLElement>('[aria-current]:not([aria-current="false"])')

/** The crumbs above the folder shown, root first: buttons that go there. */
export function crumbButtons(dialog: HTMLElement) {
  const nav = breadcrumb(dialog)
  const current = currentCrumb(nav)
  return within(nav)
    .queryAllByRole('button')
    .filter((button) => !current || (!button.contains(current) && !current.contains(button)))
}

/**
 * The dialog shows the folder `path` (absolute, POSIX): one crumb button per folder above it, the
 * root first (whatever it shows), then `path`'s own name, marked `aria-current`.
 */
export function expectAt(dialog: HTMLElement, path: string) {
  const parts = path.split('/').filter(Boolean)
  const nav = breadcrumb(dialog)
  const current = currentCrumb(nav)
  expect(current, 'the crumb of the folder shown, marked aria-current').not.toBeNull()
  const above = crumbButtons(dialog)
  expect(above, `a button for the root and each folder above ${path}`).toHaveLength(parts.length)
  expect(above.slice(1).map(text)).toEqual(parts.slice(0, -1))
  if (current && parts.length > 0) expect(text(current)).toBe(parts.at(-1))
}

/** Waits until the dialog shows the folder `path`. */
export const shownAt = (dialog: HTMLElement, path: string) =>
  waitFor(() => {
    expectAt(dialog, path)
  })

/** The list of the folders in the folder shown: a list named "Folders". */
export const folderList = (dialog: HTMLElement) =>
  within(dialog).getByRole('list', { name: 'Folders' })

/** The folders listed, top to bottom, as their buttons say them; none if there is no list. */
export function folderNames(dialog: HTMLElement) {
  const list = within(dialog).queryByRole('list', { name: 'Folders' })
  return list ? within(list).queryAllByRole('button').map(text) : []
}

/** The button of the folder `name` in the list. */
export const folderButton = (dialog: HTMLElement, name: string) =>
  within(folderList(dialog)).getByRole('button', { name })

/** "Up": to the parent folder. */
export const upButton = (dialog: HTMLElement) => within(dialog).getByRole('button', { name: 'Up' })

/** "Use this folder": hands the folder shown to the field. */
export const useThisFolder = (dialog: HTMLElement) =>
  within(dialog).getByRole('button', { name: 'Use this folder' })

/** Waits until the folder browser has gone. */
export const browserClosed = () =>
  waitFor(() => {
    expect(browserShown()).not.toBeInTheDocument()
  })
