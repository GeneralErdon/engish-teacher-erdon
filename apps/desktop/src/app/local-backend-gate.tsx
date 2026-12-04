import { FolderOpen, RotateCcw } from 'lucide-react'
import { useEffect, useState, type ReactNode } from 'react'

import { Button } from '@/components/ui/button'
import {
  onLocalBackend,
  openLogs,
  readLocalBackend,
  restartLocalBackend,
  type LocalBackend,
} from '@/lib/local-backend'
import { localBackend, reloadApp } from '@/lib/platform'

/**
 * The all-in-one app's api, on this computer: the app shows only once it answers.
 *
 * - No local backend (a browser, the client and phone apps), or another server in use: the app.
 * - Starting: a quiet "Starting voice-tutor…".
 * - Failed: why, with Restart and the logs folder.
 * - Ready on the address the page loaded with: the app. On another address (its first start,
 *   or a restart on a new port) the page reloads: the api client keeps the address it was made
 *   with, and another api may answer on the old one.
 */
export function LocalBackendGate({ children }: { children: ReactNode }) {
  const [loaded] = useState(localBackend)
  const [backend, setBackend] = useState(loaded)

  useEffect(() => {
    if (loaded === null) return undefined
    let gone = false
    let unlisten: (() => void) | undefined
    let reloading = false
    let events = 0
    const apply = (next: LocalBackend) => {
      setBackend(next)
      if (next.state === 'ready' && next.url !== loaded.url && !reloading) {
        reloading = true
        reloadApp()
      }
    }
    void onLocalBackend((next) => {
      events += 1
      apply(next)
    }).then((stop) => {
      if (gone) {
        stop()
        return
      }
      unlisten = stop
      // main.tsx read the state before the app loaded: a change Tauri announced in between
      // reached nobody. Catch up, unless an event (newer than this read) came first.
      const before = events
      void readLocalBackend().then((now) => {
        if (!gone && now !== null && events === before) apply(now)
      })
    })
    return () => {
      gone = true
      unlisten?.()
    }
  }, [loaded])

  if (backend === null || backend.state === 'off') return children
  if (backend.state === 'ready' && backend.url === loaded?.url) return children
  if (backend.state === 'failed') {
    return <Failed backend={backend} onRestart={setBackend} />
  }
  return (
    <main className="flex min-h-dvh items-center justify-center p-6">
      <p role="status" className="text-muted-foreground text-sm">
        Starting voice-tutor…
      </p>
    </main>
  )
}

function Failed({
  backend,
  onRestart,
}: {
  backend: LocalBackend
  onRestart: (backend: LocalBackend) => void
}) {
  const [restarting, setRestarting] = useState(false)
  return (
    <main className="flex min-h-dvh items-center justify-center p-6">
      <div className="flex w-full max-w-xl flex-col gap-4">
        <div role="alert" className="flex flex-col gap-2">
          <h1 className="text-2xl font-bold tracking-tight">voice-tutor could not start</h1>
          <pre className="bg-muted max-h-72 overflow-auto rounded-md p-3 font-mono text-xs whitespace-pre-wrap">
            {backend.message}
          </pre>
        </div>
        <div className="flex flex-wrap gap-2">
          <Button
            disabled={restarting}
            onClick={() => {
              setRestarting(true)
              // Refused (the app is closing, say): the Failed screen stays, Restart works again.
              void restartLocalBackend()
                .then(onRestart, () => undefined)
                .finally(() => {
                  setRestarting(false)
                })
            }}
          >
            <RotateCcw /> Restart
          </Button>
          <Button
            variant="outline"
            onClick={() => {
              void openLogs()
            }}
          >
            <FolderOpen /> Open logs folder
          </Button>
        </div>
        <p className="text-muted-foreground font-mono text-xs">{backend.logDir}</p>
      </div>
    </main>
  )
}
