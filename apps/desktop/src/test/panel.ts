import type { QueryClient } from '@tanstack/react-query'
import { act, screen, waitFor, within } from '@testing-library/react'
import { expect } from 'vitest'

import type { Schemas } from '@/lib/api/client'

import { DASHBOARD, NOTEBOOK, fakeApi, type FakeApi } from './fake-api'
import { renderApp } from './render-app'

/** The panel's figures. */
export const DASHBOARD_ROUTE = 'GET /v1/library/dashboard'
/** The note-taker's status, which says whether the panel reads its figures again. */
export const NOTEBOOK_ROUTE = 'GET /v1/notebook'
/** Where a material request goes. */
export const REQUEST_ROUTE = 'POST /v1/notebook/requests'
/** The spec: the panel refreshes every 5 s while the note-taker has pending work. */
export const PANEL_POLL_MS = 5_000

const escapeRegExp = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')

/**
 * A figure and its unit as a tile shows them, with or without space between them ("3 days",
 * "75%", or a big "48" beside a small "min"), and no digit right before it ("13 days" is not
 * "3 days").
 */
export const figure = (value: number | string, unit = '') =>
  new RegExp(`(?<![\\d.,])${escapeRegExp(String(value))}\\s*${escapeRegExp(unit)}`)

/** `text` as a whole word or phrase: "1 request" is not part of "1 requests". */
export const phrase = (text: string) => new RegExp(`${escapeRegExp(text)}(?![a-z])`)

/** An api whose dashboard is `DASHBOARD` with `change`. */
export function withDashboard(change: Partial<Schemas['Dashboard']>, api: FakeApi = fakeApi()) {
  api.dashboard = { ...DASHBOARD, ...change }
  return api
}

/** An api whose notebook view (the note-taker's status) is `NOTEBOOK` with `change`. */
export function withNotebook(change: Partial<Schemas['NotebookView']>, api: FakeApi = fakeApi()) {
  api.notebook = { ...NOTEBOOK, ...change }
  return api
}

/** The progress panel: the library's first screen, a region named by its `h1` "Progress". */
export const panel = () => screen.getByRole('region', { name: 'Progress' })

/**
 * A tile (Streak, This week, Practice time, Exercises) or a list (Active goals, Frequent
 * mistakes, Recent) of the panel: a group or a region named by its label.
 */
export function part(name: string) {
  const scope = within(panel())
  const found = scope.queryByRole('group', { name }) ?? scope.queryByRole('region', { name })
  if (!found) throw new Error(`The panel has no group or region named "${name}"`)
  return found
}

/** The items of one of the panel's lists, top to bottom. */
export const itemsOf = (name: string) => within(part(name)).getAllByRole('listitem')

/** The library at `/library`, once the panel shows the dashboard's figures. */
export async function openPanel(api: FakeApi = fakeApi()) {
  const view = renderApp('/library', api)
  await screen.findByRole('heading', { level: 1, name: 'Progress' })
  const sessions = new RegExp(`(?<![\\d.])${String(api.dashboard.week_sessions)}(?![\\d.])`)
  await waitFor(() => {
    expect(part('This week')).toHaveTextContent(sessions)
  })
  return view
}

/**
 * Requests to `route` ("METHOD /path") wait until `release()`; the fake answers them then, as it
 * is at that moment. Works before or after the app is rendered: it wraps the fake's own `fetch`.
 */
export function holding(api: FakeApi, route: string) {
  const answer = api.fetch.getMockImplementation()
  if (!answer) throw new Error('The fake api has no fetch implementation')
  let open: () => void = () => undefined
  const held = new Promise<void>((resolve) => {
    open = resolve
  })
  const arrived: Request[] = []
  api.fetch.mockImplementation(async (request: Request) => {
    if (`${request.method} ${new URL(request.url).pathname}` === route) {
      arrived.push(request)
      await held
    }
    return answer(request)
  })
  return {
    arrived,
    release: () => {
      open()
    },
  }
}

/** Lets the app run for `ms` (requests answered, renders done) without waiting on anything. */
export const pause = (ms = 50) =>
  act(
    () =>
      new Promise<void>((resolve) => {
        setTimeout(resolve, ms)
      }),
  )

/** No request in flight: a change made now can only show through the next read. */
export async function settled(queryClient: QueryClient) {
  await waitFor(() => {
    expect(queryClient.isFetching()).toBe(0)
  })
}

/** Polite live regions: `role="status"` (polite by default) or `aria-live="polite"`. */
export const liveRegions = () =>
  [...document.querySelectorAll<HTMLElement>('[role="status"], [aria-live="polite"]')].filter(
    (region) => region.getAttribute('aria-live') !== 'assertive',
  )

/** The polite live region that says `text`, once it does. */
export function announced(text: string) {
  return waitFor(() => {
    const region = liveRegions().find((candidate) => candidate.textContent.includes(text))
    if (!region) throw new Error(`No polite live region says "${text}"`)
    return region
  })
}
