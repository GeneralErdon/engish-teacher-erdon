import { cn } from '@/lib/utils'

import type { SetupItem } from './use-setup'

/** Bytes in a megabyte, as the other download rows count them. */
const MB = 1_000_000

function percentOf(item: SetupItem): number {
  if (item.state === 'done') return 100
  if (!item.total_bytes) return 0
  return Math.min(100, Math.round((item.done_bytes / item.total_bytes) * 100))
}

function detailOf(item: SetupItem): string {
  const approx = `${String(item.approx_mb)} MB`
  switch (item.state) {
    case 'done':
      return `Done · ${approx}`
    case 'waiting':
      return `Waiting · ${approx}`
    case 'downloading':
      return item.total_bytes
        ? `${String(Math.round(item.done_bytes / MB))} of ${String(Math.round(item.total_bytes / MB))} MB`
        : 'Starting…'
    case 'failed':
      return 'Stopped'
    case 'needed':
      return approx
  }
}

/** One row per model the first run downloads: its progress, and its error when it failed. */
export function DownloadProgress({ items }: { items: readonly SetupItem[] }) {
  return (
    <ul className="flex flex-col gap-3">
      {items.map((item) => {
        const percent = percentOf(item)
        return (
          <li key={item.key} className="flex flex-col gap-1 text-sm">
            <div className="flex items-baseline justify-between gap-2">
              <span className="font-medium">{item.label}</span>
              <span className="text-muted-foreground font-mono text-xs tabular-nums">
                {detailOf(item)}
              </span>
            </div>
            <div
              role="progressbar"
              aria-label={item.label}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={percent}
              className="bg-muted relative h-2 overflow-hidden rounded-full"
            >
              <div
                className={cn(
                  'h-full rounded-full transition-[width]',
                  item.state === 'failed' ? 'bg-destructive' : 'bg-ink-blue',
                )}
                style={{ width: `${String(percent)}%` }}
              />
            </div>
            {item.state === 'failed' && item.error && (
              <p role="alert" className="text-destructive text-sm">
                {item.error}
              </p>
            )}
          </li>
        )
      })}
    </ul>
  )
}
