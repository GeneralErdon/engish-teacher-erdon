import { useQuery } from '@tanstack/react-query'
import { CheckCircle2, CircleDashed, RotateCw, TriangleAlert } from 'lucide-react'
import { useState } from 'react'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import type { Schemas } from '@/lib/api/client'
import { cn } from '@/lib/utils'

import { LoadError } from '@/components/load-error'
import { SpeedCheck } from './speed-check'
import { speechModelsQuery, useSpeechStatus } from './use-speech'
import { VoiceSettings } from './voice-settings'

type ModelStatus = Schemas['ModelStatus']

function Command({ children }: { children: string }) {
  return (
    <pre className="bg-muted text-foreground overflow-x-auto rounded-md px-3 py-2 font-mono text-xs">
      {children}
    </pre>
  )
}

/** Readiness first, then the choice of models, voice and turn length. */
export function SpeechSection() {
  const device = useQuery(speechModelsQuery).data?.mode === 'device'
  return (
    <div className="flex flex-col gap-6">
      <Readiness />
      <VoiceSettings />
      {device && (
        <>
          <SpeedCheck />
          <Notices />
        </>
      )}
    </div>
  )
}

/** The licences of what speaks and listens inside the phone app, which ships with it. */
function Notices() {
  const [open, setOpen] = useState(false)
  const notices = useQuery({
    queryKey: ['phone-speech-notices'],
    queryFn: async () => {
      const response = await fetch('/phone-speech-notices.txt')
      if (!response.ok) throw new Error('The licences could not be read.')
      return response.text()
    },
    enabled: open,
    staleTime: Infinity,
  })
  return (
    <details
      className="text-muted-foreground text-xs"
      onToggle={(event) => {
        setOpen(event.currentTarget.open)
      }}
    >
      <summary className="cursor-pointer">Licences of the voice and the recognizer</summary>
      <pre className="bg-muted mt-2 max-h-80 overflow-auto rounded-md p-3 whitespace-pre-wrap">
        {notices.data ?? (notices.isError ? notices.error.message : 'Loading…')}
      </pre>
    </details>
  )
}

/**
 * Are local speech recognition and the tutor's voice ready? Both run in Speaches, or recognition
 * runs in whisper.cpp on the GPU; if something is missing, the exact steps to get there.
 */
function Readiness() {
  const speech = useSpeechStatus()
  // The all-in-one app runs whisper.cpp and Kokoro itself, maybe on the processor: no Speaches, no
  // Docker commands, no GPU promised. Each row's detail says why it is not ready.
  const mode = useQuery(speechModelsQuery).data?.mode
  const local = mode === 'local'
  // On the phone both run inside the app: there is no server to name or to start.
  const device = mode === 'device'

  if (!speech.data) {
    return speech.isError ? (
      <LoadError error={speech.error} onRetry={() => void speech.refetch()} />
    ) : (
      <Skeleton aria-label="Loading" className="h-20 rounded-xl" />
    )
  }

  const { recognition, synthesis, recognition_engine: engine } = speech.data
  const gpu = engine === 'whispercpp'
  const missing = [recognition, synthesis].filter((status) => !status.model_ready)
  const stopped = missing.some((status) => !status.reachable)
  // whisper.cpp answers but holds no model: it is loading one, or stuck after a failed load.
  const gpuLoading = gpu && !recognition.model_ready
  // speaches-cli downloads only Speaches models, not whisper.cpp's GGML files.
  const onSpeaches = missing.filter((status) => !(gpu && status === recognition))
  const servers = [...new Set([recognition.base_url, synthesis.base_url])]
  return (
    <div className="flex flex-col gap-4">
      <ul className="flex flex-col gap-2">
        <ModelRow
          label={gpu && !local ? 'Speech recognition · whisper.cpp (GPU)' : 'Speech recognition'}
          status={recognition}
        />
        <ModelRow label="Tutor's voice" status={synthesis} />
      </ul>
      {missing.length > 0 && !local && !device && (
        <Alert>
          <TriangleAlert className="text-warning" />
          <AlertTitle>One-time setup</AlertTitle>
          <AlertDescription className="flex w-full flex-col gap-2">
            {stopped ? (
              <>
                <span>
                  {gpu
                    ? 'Start Speaches and the GPU speech recognition server:'
                    : 'Start Speaches, which runs both on your machine. The first start downloads the models (~700 MB) and waits until they are ready:'}
                </span>
                <Command>{gpu ? 'just voice gpu' : 'just voice'}</Command>
              </>
            ) : (
              <>
                {gpuLoading && (
                  <>
                    <span>
                      The GPU speech recognition server is loading a model, or needs a restart:
                    </span>
                    <Command>docker compose restart stt-gpu</Command>
                  </>
                )}
                {onSpeaches.length > 0 && (
                  <>
                    <span>Run this again: it downloads what is missing.</span>
                    <Command>{gpu ? 'just voice gpu' : 'just voice'}</Command>
                    <span>Or, on a Speaches you started yourself:</span>
                    {onSpeaches.map((status) => (
                      <Command key={status.model}>
                        {`SPEACHES_BASE_URL=http://localhost:8000 uvx speaches-cli model download ${status.model}`}
                      </Command>
                    ))}
                  </>
                )}
              </>
            )}
          </AlertDescription>
        </Alert>
      )}
      <div className="text-muted-foreground flex flex-wrap items-center gap-3 text-xs">
        {!device &&
          servers.map((url) => (
            <code key={url} className="bg-muted rounded-md px-2 py-1">
              {url}
            </code>
          ))}
        <Button
          size="sm"
          variant="outline"
          disabled={speech.isFetching}
          onClick={() => void speech.refetch()}
        >
          <RotateCw className={cn(speech.isFetching && 'animate-spin')} /> Check again
        </Button>
      </div>
    </div>
  )
}

function ModelRow({ label, status }: { label: string; status: ModelStatus }) {
  return (
    <li className="flex items-start gap-2 text-sm">
      {status.model_ready ? (
        <CheckCircle2 className="text-success mt-0.5 size-4 shrink-0" aria-label="Ready" />
      ) : (
        <CircleDashed className="text-warning mt-0.5 size-4 shrink-0" aria-label="Not ready" />
      )}
      <span className="flex flex-col">
        <span className="font-medium">{label}</span>
        <span className="text-muted-foreground break-all">
          {status.model_ready ? status.model : (status.detail ?? 'Not ready.')}
        </span>
      </span>
    </li>
  )
}
