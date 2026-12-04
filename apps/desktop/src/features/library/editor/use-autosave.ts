import { useQueryClient } from '@tanstack/react-query'
import { useCallback, useEffect, useRef, useState } from 'react'

import { fetchClient, type Schemas } from '@/lib/api/client'
import { ApiError, errorMessage } from '@/lib/api/errors'

import { fileQuery } from '../use-library'

type LibraryFile = Schemas['LibraryFile']

/** The pause after the last keystroke before the note saves on its own. */
export const AUTOSAVE_MS = 1000

export type SaveState =
  | { kind: 'saved' }
  | { kind: 'saving' }
  | { kind: 'dirty' }
  | { kind: 'failed'; reason: string }
  | { kind: 'conflict'; current: LibraryFile | null }

/** The note as it is now, from a 409's `LibraryConflict` (null: deleted). */
function currentOf(error: ApiError): LibraryFile | null {
  const body = error.body
  if (typeof body === 'object' && body !== null && 'current' in body) {
    return (body as { current: LibraryFile | null }).current
  }
  return null
}

/**
 * Saves the editor's text on its own, 1 s after the last change, and never over a change it
 * did not see.
 *
 * - The version it writes over is its own: the one the note was loaded with, then each save's
 *   answer (never a re-read: that would write over another app's change unseen).
 * - At most one save is in flight; what changes meanwhile is saved right after it, on the
 *   version it returned (Review Focus 1).
 * - A 409 opens a conflict and autosave waits: `keepMine` writes over the version there now,
 *   `useTheirs` drops the editor's text.
 */
export function useAutosave(file: LibraryFile) {
  const queryClient = useQueryClient()
  const [state, setState] = useState<SaveState>({ kind: 'saved' })
  const path = file.path
  const version = useRef<string | null>(file.version)
  /** The editor's latest text not yet written, or null when everything is. */
  const pending = useRef<string | null>(null)
  /** The editor's latest text, written or not. */
  const latest = useRef(file.text)
  const conflict = useRef<{ current: LibraryFile | null } | null>(null)
  const failed = useRef(false)
  const inFlight = useRef<Promise<void> | null>(null)
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)

  const put = useCallback(
    async (text: string, base: string | null) => {
      const { data } = await fetchClient.PUT('/v1/library/file', {
        body: { path, text, version: base },
      })
      if (!data) throw new Error('The api did not answer the save.')
      version.current = data.version
      // A read that started before this save must not put the older note back.
      await queryClient.cancelQueries({ queryKey: fileQuery(path).queryKey })
      queryClient.setQueryData(fileQuery(path).queryKey, data)
    },
    [path, queryClient],
  )

  /** Saves what is pending, one save at a time, until nothing is (or a save goes wrong). */
  const run = useCallback(async () => {
    while (pending.current !== null && conflict.current === null) {
      const text = pending.current
      pending.current = null
      setState({ kind: 'saving' })
      try {
        await put(text, version.current)
        failed.current = false
      } catch (error) {
        // Still unsaved: the latest text, whichever came last.
        pending.current ??= text
        if (error instanceof ApiError && error.status === 409) {
          conflict.current = { current: currentOf(error) }
          setState({ kind: 'conflict', current: conflict.current.current })
        } else {
          failed.current = true
          setState({ kind: 'failed', reason: errorMessage(error) })
        }
        return
      }
    }
    if (conflict.current === null) setState({ kind: 'saved' })
  }, [put])

  const start = useCallback(() => {
    clearTimeout(timer.current)
    if (inFlight.current) return inFlight.current
    const saving = run().finally(() => {
      inFlight.current = null
    })
    inFlight.current = saving
    return saving
  }, [run])

  const change = useCallback(
    (text: string) => {
      latest.current = text
      pending.current = text
      if (conflict.current !== null) return
      failed.current = false
      if (!inFlight.current) setState({ kind: 'dirty' })
      clearTimeout(timer.current)
      timer.current = setTimeout(() => {
        void start()
      }, AUTOSAVE_MS)
    },
    [start],
  )

  const flush = useCallback(async () => {
    clearTimeout(timer.current)
    // Read afresh after each wait: a save may have opened a conflict meanwhile.
    const conflicted = () => conflict.current !== null
    if (conflicted()) return false
    // A save in flight first; then whatever changed meanwhile.
    if (inFlight.current) await inFlight.current
    if (pending.current !== null && !conflicted()) await start()
    return pending.current === null && !conflicted() && !failed.current
  }, [start])

  const keepMine = useCallback(async () => {
    const open = conflict.current
    if (open === null) return
    clearTimeout(timer.current)
    const text = latest.current
    setState({ kind: 'saving' })
    try {
      await put(text, open.current?.version ?? null)
      conflict.current = null
      failed.current = false
      if (pending.current === text) pending.current = null
      if (pending.current === null) setState({ kind: 'saved' })
      else void start()
    } catch (error) {
      if (error instanceof ApiError && error.status === 409) {
        conflict.current = { current: currentOf(error) }
        setState({ kind: 'conflict', current: conflict.current.current })
      } else {
        setState({ kind: 'conflict', current: open.current })
      }
    }
  }, [put, start])

  const useTheirs = useCallback(() => {
    const open = conflict.current
    if (open === null) return
    clearTimeout(timer.current)
    conflict.current = null
    failed.current = false
    pending.current = null
    if (open.current) {
      version.current = open.current.version
      latest.current = open.current.text
      queryClient.setQueryData(fileQuery(path).queryKey, open.current)
    }
    setState({ kind: 'saved' })
  }, [path, queryClient])

  useEffect(
    () => () => {
      clearTimeout(timer.current)
    },
    [],
  )

  return { state, change, flush, keepMine, useTheirs }
}
