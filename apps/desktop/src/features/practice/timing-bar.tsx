import { timingParts, type TimingMetrics } from './timing'

/**
 * The turn's timings drawn to scale, under the metrics line that says them in words: the heard
 * segment in blue, the reply after it, ticks at the first word (green) and the first sound
 * (violet). Decoration only: the line above is what assistive technology reads.
 */
export function TimingBar({ sttMs, metrics }: { sttMs: number | null; metrics: TimingMetrics }) {
  const parts = timingParts(sttMs, metrics)
  if (!parts) return null

  return (
    <div
      data-slot="timing-bar"
      aria-hidden="true"
      className="bg-fold relative h-[3px] w-40 rounded-full"
    >
      <span
        className="bg-ink-blue absolute inset-y-0 left-0 rounded-full"
        style={{ width: `${String(parts.heard)}%` }}
      />
      <span
        className="bg-ink-ochre/40 absolute inset-y-0 rounded-full"
        style={{
          left: `${String(parts.heard)}%`,
          width: `${String(Math.max(0, parts.replyEnd - parts.heard))}%`,
        }}
      />
      {parts.firstWord !== null && (
        <span
          className="bg-ink-green absolute -inset-y-1 w-px"
          style={{ left: `${String(parts.firstWord)}%` }}
        />
      )}
      {parts.firstSound !== null && (
        <span
          className="bg-ink-violet absolute -inset-y-1 w-px"
          style={{ left: `${String(parts.firstSound)}%` }}
        />
      )}
    </div>
  )
}
