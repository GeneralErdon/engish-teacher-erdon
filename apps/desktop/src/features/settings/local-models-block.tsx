import { Download, Trash2, X, XCircle } from 'lucide-react'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { errorMessage } from '@/lib/api/errors'

import { useLocalModelActions, useLocalModels, type LocalChatModel } from './use-local-models'

/** Bytes in a megabyte, as the other download rows count them. */
const MB = 1_000_000

const TIERS: Record<LocalChatModel['tier'], string> = {
  small: 'Small',
  medium: 'Medium',
  large: 'Large',
}

/**
 * The all-in-one app's chat models on this computer: each tier with its size, its state, and
 * Download, Cancel or Uninstall. The provider "This computer" runs the installed ones.
 */
export function LocalModelsBlock() {
  const models = useLocalModels()
  const actions = useLocalModelActions()
  const busy = actions.download.isPending || actions.cancel.isPending || actions.uninstall.isPending
  const failure = [actions.download, actions.cancel, actions.uninstall].find(
    (action) => action.isError,
  )

  return (
    <section className="flex flex-col gap-3">
      <h3 id="local-models" className="text-sm font-medium">
        Local models
      </h3>
      {models.isError && (
        <Alert variant="destructive">
          <XCircle />
          <AlertTitle>Could not list the local models</AlertTitle>
          <AlertDescription>{errorMessage(models.error)}</AlertDescription>
        </Alert>
      )}
      {/* A download that failed in the background (a full disk, the network): the api keeps why
          until the next one starts. */}
      {models.data?.last_error && (
        <Alert variant="destructive">
          <XCircle />
          <AlertTitle>The last download stopped</AlertTitle>
          <AlertDescription>{models.data.last_error}</AlertDescription>
        </Alert>
      )}
      {models.data && (
        <ul aria-labelledby="local-models" className="flex flex-col gap-2">
          {models.data.models.map((model) => (
            <Row
              key={model.key}
              model={model}
              disabled={busy}
              onDownload={() => {
                resetAll()
                actions.download.mutate({ params: { path: { key: model.key } } })
              }}
              onCancel={() => {
                resetAll()
                actions.cancel.mutate({ params: { path: { key: model.key } } })
              }}
              onUninstall={() => {
                resetAll()
                actions.uninstall.mutate({ params: { path: { key: model.key } } })
              }}
            />
          ))}
        </ul>
      )}
      {failure && (
        <Alert variant="destructive">
          <XCircle />
          <AlertTitle>Could not change the local models</AlertTitle>
          <AlertDescription>{errorMessage(failure.error)}</AlertDescription>
        </Alert>
      )}
    </section>
  )

  function resetAll() {
    actions.download.reset()
    actions.cancel.reset()
    actions.uninstall.reset()
  }
}

function Row({
  model,
  disabled,
  onDownload,
  onCancel,
  onUninstall,
}: {
  model: LocalChatModel
  disabled: boolean
  onDownload: () => void
  onCancel: () => void
  onUninstall: () => void
}) {
  const downloading = model.state === 'downloading'
  const total = model.total_bytes ?? 0
  const done = model.done_bytes ?? 0
  const percent = total > 0 ? Math.min(100, Math.round((done / total) * 100)) : 0
  return (
    <li className="flex flex-col gap-2 rounded-lg border p-3 text-sm">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="flex flex-col">
          <span className="font-medium">{model.label}</span>
          <span className="text-muted-foreground text-xs">
            {TIERS[model.tier]} · {model.approx_mb} MB
            {model.state === 'installed' && ' · Installed'}
          </span>
        </span>
        {model.state === 'installed' && (
          <Button size="sm" variant="outline" disabled={disabled} onClick={onUninstall}>
            <Trash2 /> Uninstall
          </Button>
        )}
        {downloading && (
          <Button size="sm" variant="outline" disabled={disabled} onClick={onCancel}>
            <X /> Cancel
          </Button>
        )}
        {model.state === 'available' && (
          <Button size="sm" variant="outline" disabled={disabled} onClick={onDownload}>
            <Download /> Download
          </Button>
        )}
      </div>
      {downloading && (
        <div className="flex flex-col gap-1">
          <div
            role="progressbar"
            aria-label={model.label}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={percent}
            className="bg-muted relative h-2 overflow-hidden rounded-full"
          >
            <div
              className="bg-ink-blue h-full rounded-full transition-[width]"
              style={{ width: `${String(percent)}%` }}
            />
          </div>
          <span className="text-muted-foreground font-mono text-xs tabular-nums">
            {total > 0
              ? `Downloading ${String(Math.round(done / MB))} of ${String(Math.round(total / MB))} MB`
              : 'Downloading…'}
          </span>
        </div>
      )}
    </li>
  )
}
