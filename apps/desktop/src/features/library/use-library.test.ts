import { createMemoryHistory } from '@tanstack/react-router'
import { describe, expect, it, vi } from 'vitest'

import { createAppQueryClient } from '@/app/query-client'
import { createAppRouter } from '@/app/router'
import { DASHBOARD, LIBRARY, ODD_NOTE, ODD_NOTE_URL, fakeApi } from '@/test/fake-api'

import {
  LIBRARY_TREE_POLL_MS,
  dashboardQuery,
  fileQuery,
  libraryHref,
  pathFromSplat,
  searchQuery,
  treeQuery,
} from './use-library'

/** What follows `/library/` in a note's URL: what the `$` route matches. */
const splatOf = (path: string) => libraryHref(path).replace(/^\/library\//, '')

/** A query client talking to a fresh fake api. */
function withApi() {
  const api = fakeApi()
  vi.stubGlobal('fetch', api.fetch)
  return { api, queryClient: createAppQueryClient() }
}

describe('libraryHref and pathFromSplat', () => {
  it('encode each segment of a path and keep the slashes between them', () => {
    expect(libraryHref('progress.md')).toBe('/library/progress.md')
    expect(libraryHref('guides/grammar/past-simple.md')).toBe(
      '/library/guides/grammar/past-simple.md',
    )
    expect(libraryHref('Travel/Airport phrases.md')).toBe('/library/Travel/Airport%20phrases.md')
    expect(libraryHref(ODD_NOTE)).toBe(ODD_NOTE_URL)
  })

  it('read a path back from its URL', () => {
    expect(pathFromSplat('guides/Gu%C3%ADa%20%232%20100%25%3F.md')).toBe(ODD_NOTE)
    expect(pathFromSplat('Travel/Airport%20phrases.md')).toBe('Travel/Airport phrases.md')
    expect(pathFromSplat('sessions/2026-12-02-1532.md')).toBe('sessions/2026-12-02-1532.md')
  })

  // Review Focus 3: names with spaces, accents, capitals, `#`, `%` and `?` open by their URL.
  it.each([
    ODD_NOTE,
    'Guía #2 100%?.md',
    'sessions/2026-12-02-1532.md',
    'My notes/Q&A: a + b = c.md',
    'Travel/Ünïcode/🙂 Ayer fui.md',
    // An encoded slash in a name is part of the name, not a folder.
    'a%2Fb.md',
    'Notes/50% off?#deal.md',
  ])('round-trip %s', (path) => {
    expect(splatOf(path).split('/')).toHaveLength(path.split('/').length)
    expect(pathFromSplat(splatOf(path))).toBe(path)
  })

  const ODD_PATHS = [
    ODD_NOTE,
    'My notes/Q&A: a + b = c.md',
    'a%2Fb.md',
    'Notes %2F 50%25 #1?.md',
    'Notes/50% off?#deal.md',
  ]

  it("give the same URL the router builds for a note's route", () => {
    const router = createAppRouter(createAppQueryClient(), createMemoryHistory())

    for (const path of ODD_PATHS) {
      const built = router.buildLocation({ to: '/library/$', params: { _splat: path } })
      expect(libraryHref(path)).toBe(built.href)
    }
  })

  // The router decodes the `$` param once: its `_splat` is the path itself, to use as is.
  it.each(ODD_PATHS)('lead the router to the note itself: %s', async (path) => {
    const router = createAppRouter(createAppQueryClient(), createMemoryHistory())

    await router.navigate({ href: libraryHref(path) })

    const match = router.state.matches.at(-1)
    expect(match?.routeId).toBe('/library/$')
    expect(match?.params).toMatchObject({ _splat: path })
  })

  // A URL typed or pasted by hand: a `%` that starts no escape is part of the name.
  it('read a bare % as itself instead of throwing', () => {
    expect(pathFromSplat('Notes/100%.md')).toBe('Notes/100%.md')
    expect(pathFromSplat('Gu%C3%ADa/50%off.md')).toBe('Guía/50%off.md')
  })

  it('leave nothing in a URL that would end its path: no ?, # or bare %', () => {
    for (const path of [ODD_NOTE, 'Notes/50% off?#deal.md', 'a%2Fb.md']) {
      expect(libraryHref(path)).not.toMatch(/[?#]|%(?![0-9A-F]{2})/)
    }
  })
})

describe('library queries', () => {
  it('poll the tree every 10 s', async () => {
    const { api, queryClient } = withApi()

    expect(LIBRARY_TREE_POLL_MS).toBe(10_000)
    expect(treeQuery.queryKey).toEqual(['get', '/v1/library/tree'])
    const tree = await queryClient.query(treeQuery)
    expect(tree.entries).toHaveLength(LIBRARY.folders.length + Object.keys(LIBRARY.notes).length)
    expect(api.calls('GET /v1/library/tree')).toBe(1)
  })

  it('read a note by its path, never from an old copy', async () => {
    const { queryClient } = withApi()

    expect(fileQuery(ODD_NOTE).queryKey).toEqual([
      'get',
      '/v1/library/file',
      { params: { query: { path: ODD_NOTE } } },
    ])
    expect(fileQuery(ODD_NOTE).staleTime).toBe(0)
    // The path survives the query string: spaces, the accent, `#`, `%` and `?` included.
    const note = await queryClient.query(fileQuery(ODD_NOTE))
    expect(note).toMatchObject({ path: ODD_NOTE, title: 'Guía número 2', kind: 'guide' })
  })

  it("read the progress panel's figures", async () => {
    const { queryClient } = withApi()

    expect(dashboardQuery.queryKey).toEqual(['get', '/v1/library/dashboard'])
    expect(await queryClient.query(dashboardQuery)).toEqual(DASHBOARD)
  })

  it('search by name and content', async () => {
    const { queryClient } = withApi()

    expect(searchQuery('guía').queryKey).toEqual([
      'get',
      '/v1/library/search',
      { params: { query: { q: 'guía' } } },
    ])
    const found = await queryClient.query(searchQuery('guía'))
    expect(found.results.map((result) => result.path)).toEqual([ODD_NOTE])
  })
})
