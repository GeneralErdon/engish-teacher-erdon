import { keepPreviousData, useQuery } from '@tanstack/react-query'

import { api } from '@/lib/api/client'
import { useDebouncedValue } from '@/lib/use-debounced-value'

import { foldedLength } from './search-text'

/** How often the tree is read again while the library is open: the note-taker adds notes. */
export const LIBRARY_TREE_POLL_MS = 10_000

/**
 * The learning folder's folders and notes (`GET /v1/library/tree`). Listing touches no note's
 * content, so it is read whenever the library opens or the window comes back, and every few
 * seconds while it is open.
 */
export const treeQuery = {
  ...api.queryOptions('get', '/v1/library/tree'),
  staleTime: 0,
  refetchOnMount: 'always' as const,
  refetchOnWindowFocus: 'always' as const,
  refetchInterval: LIBRARY_TREE_POLL_MS,
}

/** A query of the library's routes (`/v1/library/…`): its data belongs to one learning folder. */
export const isLibraryQuery = (key: readonly unknown[]) =>
  typeof key[1] === 'string' && key[1].startsWith('/v1/library/')

/** How often an open note is read again while the note-taker writes its notes or checks it. */
export const NOTE_POLL_MS = 5_000

/** One note as it is on disk now (`GET /v1/library/file`). */
export function fileQuery(path: string) {
  return {
    ...api.queryOptions('get', '/v1/library/file', { params: { query: { path } } }),
    staleTime: 0,
  }
}

/** The progress panel's figures (`GET /v1/library/dashboard`). */
export const dashboardQuery = {
  ...api.queryOptions('get', '/v1/library/dashboard'),
  staleTime: 0,
  refetchOnMount: 'always' as const,
}

/** Notes whose name or text holds `q` (`GET /v1/library/search`). */
export function searchQuery(q: string) {
  return api.queryOptions('get', '/v1/library/search', { params: { query: { q } } })
}

/** The pause after the last keystroke before the library is searched. */
export const SEARCH_DEBOUNCE_MS = 250
/** The fewest characters searched for, accents and case aside (as the api counts them). */
export const SEARCH_MIN = 2

/**
 * The search for what the learner typed: asked once they pause, and only from `SEARCH_MIN`
 * characters. `settled` is the text the results are for; while new ones load, the last stay.
 */
export function useLibrarySearch(typed: string) {
  const wanted = typed.trim()
  const settled = useDebouncedValue(wanted, SEARCH_DEBOUNCE_MS)
  const results = useQuery({
    ...searchQuery(settled),
    enabled: foldedLength(settled) >= SEARCH_MIN,
    placeholderData: keepPreviousData,
  })
  return { wanted, settled, enough: foldedLength(wanted) >= SEARCH_MIN, results }
}

/**
 * The app's URL for a note or folder: `/library/` and the path, each segment encoded, so a name
 * with `#`, `%` or `?` stays one path. The router encodes a `_splat` param the same way.
 */
export function libraryHref(path: string): string {
  return `/library/${path.split('/').map(encodeURIComponent).join('/')}`
}

/** The path `libraryHref` encoded, from the part of the URL after `/library/`. */
export function pathFromSplat(splat: string): string {
  return splat.split('/').map(decodeSegment).join('/')
}

/** One segment decoded; one that is not valid percent-encoding (a bare `%`) stays as it is. */
function decodeSegment(segment: string): string {
  try {
    return decodeURIComponent(segment)
  } catch {
    return segment
  }
}
