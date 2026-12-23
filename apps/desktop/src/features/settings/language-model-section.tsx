import { ListRestart, RotateCcw, XCircle } from 'lucide-react'
import { useState } from 'react'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { api } from '@/lib/api/client'
import { errorMessage } from '@/lib/api/errors'
import { localBackend, onThisPhone } from '@/lib/platform'

import { LocalModelsBlock } from './local-models-block'
import { ProvidersBlock } from './providers-block'
import { TasksBlock } from './tasks-block'
import { useSetLlmSettings, type LlmSettings, type Preset } from './use-llm'

/** Settings → Language model: the registered providers, the task each one runs, and a reset. */
export function LanguageModelSettings({
  settings,
  presets,
}: {
  settings: LlmSettings
  presets: readonly Preset[]
}) {
  const setSettings = useSetLlmSettings()
  const [confirmReset, setConfirmReset] = useState(false)
  const [notice, setNotice] = useState<string>()
  // A reset starts both blocks again (open forms, unsaved edits, notices); a deleted provider
  // starts the tasks again, so no row keeps a provider that is gone.
  const [resets, setResets] = useState(0)
  const [removals, setRemovals] = useState(0)
  const reset = api.useMutation('delete', '/v1/llm/settings')

  function resetAll() {
    setConfirmReset(false)
    setNotice(undefined)
    reset.mutate(
      {},
      {
        onSuccess: (restored) => {
          setSettings(restored)
          setResets((count) => count + 1)
          setNotice(
            onThisPhone()
              ? 'Your providers and their keys were deleted.'
              : 'Back to the defaults from the environment. Saved keys were deleted.',
          )
        },
      },
    )
  }

  return (
    <div className="flex flex-col gap-8">
      <ProvidersBlock
        key={`providers-${String(resets)}`}
        settings={settings}
        presets={presets}
        onRemoved={() => {
          setRemovals((count) => count + 1)
        }}
      />
      {/* The all-in-one app on this computer: the chat models its provider "This computer" runs. */}
      {localBackend()?.choice === 'this_computer' && <LocalModelsBlock />}
      <TasksBlock key={`tasks-${String(resets)}-${String(removals)}`} settings={settings} />

      {reset.isError && (
        <Alert variant="destructive">
          <XCircle />
          <AlertTitle>Could not reset</AlertTitle>
          <AlertDescription>{errorMessage(reset.error)}</AlertDescription>
        </Alert>
      )}
      {notice && (
        <p role="status" className="text-success text-sm font-medium">
          {notice}
        </p>
      )}

      <div className="flex flex-col gap-3">
        {confirmReset ? (
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-muted-foreground text-sm">Delete saved settings and keys?</span>
            <Button type="button" variant="destructive" size="sm" onClick={resetAll}>
              Yes, reset
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              onClick={() => {
                setConfirmReset(false)
              }}
            >
              Cancel
            </Button>
          </div>
        ) : (
          <Button
            type="button"
            variant="ghost"
            className="self-start"
            disabled={reset.isPending || settings.source === 'environment'}
            onClick={() => {
              setNotice(undefined)
              setConfirmReset(true)
            }}
          >
            <ListRestart /> Reset to defaults
          </Button>
        )}
        {settings.source === 'environment' && !onThisPhone() && (
          <p className="text-muted-foreground flex items-center gap-1.5 text-xs">
            <RotateCcw className="size-3" aria-hidden="true" />
            Using the defaults from the environment (<code>VT_LLM_*</code>) until you save.
          </p>
        )}
      </div>
    </div>
  )
}
