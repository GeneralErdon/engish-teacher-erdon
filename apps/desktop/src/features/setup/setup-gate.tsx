import { useQuery } from '@tanstack/react-query'
import { useEffect, useState, type ReactNode } from 'react'

import { localBackend } from '@/lib/platform'

import { FirstRun } from './first-run'
import { setupQuery } from './use-setup'

/**
 * The all-in-one app's first run: the app opens once its models are there.
 *
 * - No local backend (a browser, the client and phone apps), or another server in use: the app,
 *   without asking (those apis have no `/v1/setup`).
 * - While the api is asked: nothing, so the app never loads against a missing model.
 * - Something missing: the first-run screen; when the setup turns ready, the app, and
 *   `onFirstRunDone` (the app goes to Practice). Once open, the app stays: a later refetch never
 *   takes it back to the first-run screen.
 */
export function SetupGate({
  children,
  onFirstRunDone,
}: {
  children: ReactNode
  /** Called once, when the app opens after the first-run screen showed. */
  onFirstRunDone?: () => void
}) {
  const local = localBackend()
  const asks = local !== null && local.choice === 'this_computer'
  const setup = useQuery({ ...setupQuery, enabled: asks })
  const [opened, setOpened] = useState(false)
  const [firstRunShown, setFirstRunShown] = useState(false)
  const ready = setup.data?.ready === true
  // The api could not say before any answer: the app opens, and its own status says what is
  // wrong. A poll failing during the downloads is not that: the first-run screen stays.
  const unknown = setup.isError && setup.data === undefined
  if ((ready || unknown) && !opened) setOpened(true)
  const showsFirstRun = asks && !ready && !unknown && !opened && setup.data !== undefined
  if (showsFirstRun && !firstRunShown) setFirstRunShown(true)

  // After the children (the router) mounted: a navigation, not a first location.
  const doneAfterFirstRun = firstRunShown && opened
  useEffect(() => {
    if (doneAfterFirstRun) onFirstRunDone?.()
  }, [doneAfterFirstRun, onFirstRunDone])

  if (!asks || ready || unknown || opened) return children
  if (!showsFirstRun) return null
  return <FirstRun />
}
