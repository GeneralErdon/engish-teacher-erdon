import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Loader2, XCircle } from 'lucide-react'
import { useEffect, useState } from 'react'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { localModelsQuery } from '@/features/settings/use-local-models'
import { errorMessage } from '@/lib/api/errors'

import { ChatChoice, type Chat } from './chat-choice'
import { DownloadProgress } from './download-progress'
import { HardwareSummary } from './hardware-summary'
import {
  gigabytes,
  setupQuery,
  systemQuery,
  useCancelSetup,
  useStartSetup,
  type SetupChoice,
} from './use-setup'

const OFFLINE = 'voice-tutor needs the internet once, to download the models.'

/**
 * The all-in-one app's first run: this computer, the chat model (here or an API), the voice
 * (always here), then Start downloads what is missing, one model at a time, with Cancel. A failed
 * download says why and offers Try again, which resumes it.
 */
export function FirstRun() {
  const queryClient = useQueryClient()
  const setup = useQuery(setupQuery)
  const system = useQuery(systemQuery)
  const localModels = useQuery(localModelsQuery)
  const start = useStartSetup()
  const cancel = useCancelSetup()
  const [picked, setPicked] = useState<Chat>()
  const [apiReady, setApiReady] = useState(false)

  const items = setup.data?.items ?? []
  const running = setup.data?.running === true
  const failed = items.filter((item) => item.state === 'failed')
  const failedKeys = failed.map((item) => item.key).join(' ')

  // A download stopped: show the free disk as it is now (a full disk may be why).
  useEffect(() => {
    if (failedKeys) void queryClient.invalidateQueries({ queryKey: systemQuery.queryKey })
  }, [failedKeys, queryClient])

  const recommendation = system.data?.recommendation
  const chat = picked ?? recommendation?.choice
  const tier = recommendation?.tier
  const localModel = localModels.data?.models.find((model) => model.tier === tier)
  const chatKeys = new Set(localModels.data?.models.map((model) => model.key))
  const voiceMb = items
    .filter((item) => !chatKeys.has(item.key))
    .reduce((sum, item) => sum + item.approx_mb, 0)

  // The conversation already has its model (an API tested earlier, or the local tier, before the
  // app closed mid-download): only the voice is left, and the chat is not asked again.
  const chatReady = setup.data?.chat_ready === true
  let body: SetupChoice | undefined
  if (chatReady || chat === 'api') body = { chat: 'api' }
  else if (chat === 'local' && tier) body = { chat: 'local', tier }
  const canStart =
    body !== undefined && (chatReady || chat !== 'api' || apiReady) && !start.isPending
  const begin = () => {
    if (!body) return
    start.mutate(
      { body },
      {
        // Refused (507: not enough space): show the free disk as it is now.
        onError: () => void queryClient.invalidateQueries({ queryKey: systemQuery.queryKey }),
      },
    )
  }

  const choiceReady =
    chat !== undefined &&
    recommendation !== undefined &&
    (localModels.data !== undefined || localModels.isError)
  // The very first request failed, with no connection: nothing could be downloaded.
  const offline =
    failed.length > 0 && !items.some((item) => item.state === 'done') && !navigator.onLine

  return (
    <main className="flex min-h-dvh items-center justify-center p-6">
      <div className="flex w-full max-w-xl flex-col gap-6">
        <h1 className="text-2xl font-bold tracking-tight">Welcome to voice-tutor</h1>
        {system.isError ? (
          <Alert variant="destructive">
            <XCircle />
            <AlertTitle>Could not look at this computer</AlertTitle>
            <AlertDescription>{errorMessage(system.error)}</AlertDescription>
          </Alert>
        ) : (
          <HardwareSummary system={system.data} />
        )}

        {chatReady && !running && <p className="text-sm">Chat model: ready</p>}
        {!chatReady && !running && choiceReady && (
          <ChatChoice
            chat={chat}
            onChat={setPicked}
            local={
              localModel
                ? `${localModel.label} · ${gigabytes(localModel.approx_mb)}`
                : `the ${String(tier)} model`
            }
            recommended={recommendation.choice}
            disabled={start.isPending}
            onApiReady={setApiReady}
          />
        )}

        <p className="text-sm">
          Voice (always on this computer): Whisper + Kokoro ·{' '}
          {voiceMb > 0 ? gigabytes(voiceMb) : 'ready'}
        </p>

        {(running || failed.length > 0) && <DownloadProgress items={items} />}
        {offline && (
          <p role="alert" className="text-destructive text-sm">
            {OFFLINE}
          </p>
        )}
        {start.isError && (
          <Alert variant="destructive">
            <XCircle />
            <AlertTitle>Could not start</AlertTitle>
            <AlertDescription>{errorMessage(start.error)}</AlertDescription>
          </Alert>
        )}
        {cancel.isError && (
          <Alert variant="destructive">
            <XCircle />
            <AlertTitle>Could not cancel</AlertTitle>
            <AlertDescription>{errorMessage(cancel.error)}</AlertDescription>
          </Alert>
        )}

        <div className="flex justify-end gap-2">
          {running ? (
            <Button
              variant="outline"
              disabled={cancel.isPending}
              onClick={() => {
                cancel.mutate({})
              }}
            >
              Cancel
            </Button>
          ) : (
            <Button disabled={!canStart} onClick={begin}>
              {start.isPending && <Loader2 className="animate-spin" />}
              {failed.length > 0 ? 'Try again' : 'Start'}
            </Button>
          )}
        </div>
      </div>
    </main>
  )
}
