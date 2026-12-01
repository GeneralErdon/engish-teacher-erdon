import { Mic, Volume2 } from 'lucide-react'
import { Link } from '@tanstack/react-router'
import { m } from 'motion/react'

import { Badge } from '@/components/ui/badge'

import { CorrectionView } from './correction-view'
import { TimingBar } from './timing-bar'
import type { Turn } from './use-conversation'

const seconds = (ms: number) => `${(ms / 1000).toFixed(1)} s`

const appear = { initial: { opacity: 0, y: 8 }, animate: { opacity: 1, y: 0 } }

/**
 * One exchange: the learner's message with its correction, then the tutor's reply.
 *
 * When the conversation is at least 46rem wide (`@container/conversation`, set by the list), the
 * two sit on either side of a dashed centre fold, like the facing pages of a passport: the tutor
 * on the left page, the learner on the right, read across one row. Narrower, they stack as in any
 * chat. The DOM keeps the learner first, so screen readers hear the exchange in order.
 */
export function TurnView({ turn, speaking = false }: { turn: Turn; speaking?: boolean }) {
  const timings = turn.metrics
    ? [
        turn.sttMs !== null && `heard ${seconds(turn.sttMs)}`,
        turn.metrics.first_token_ms !== null &&
          `first word ${seconds(turn.metrics.first_token_ms)}`,
        turn.metrics.first_audio_ms !== null &&
          `first sound ${seconds(turn.metrics.first_audio_ms)}`,
        `reply ${seconds(turn.metrics.reply_ms)}`,
      ].filter((timing): timing is string => Boolean(timing))
    : []

  return (
    <li className="@[46rem]/conversation:before:border-fold relative flex flex-col gap-3 @[46rem]/conversation:grid @[46rem]/conversation:grid-cols-2 @[46rem]/conversation:items-start @[46rem]/conversation:gap-x-14 @[46rem]/conversation:before:absolute @[46rem]/conversation:before:-inset-y-3 @[46rem]/conversation:before:left-1/2 @[46rem]/conversation:before:border-l @[46rem]/conversation:before:border-dashed">
      <m.div
        {...appear}
        className="flex min-w-0 flex-col items-end gap-2 self-end sm:max-w-[80%] @[46rem]/conversation:col-start-2 @[46rem]/conversation:row-start-1 @[46rem]/conversation:max-w-none @[46rem]/conversation:self-start"
      >
        <div className="bg-bubble text-bubble-foreground max-w-full rounded-2xl rounded-br-md px-4 py-2.5 wrap-anywhere shadow-sm">
          {turn.source === 'voice' && (
            <Mic className="mr-1.5 inline size-3.5 opacity-80" aria-label="Spoken" />
          )}
          {turn.text}
        </div>
        {turn.cut && (
          <p className="text-muted-foreground px-1 font-mono text-[11px]">
            <span>Cut at the turn limit</span> ·{' '}
            <Link to="/settings" className="underline underline-offset-4">
              Allow longer turns
            </Link>
          </p>
        )}
        <CorrectionView text={turn.text} correction={turn.correction} />
      </m.div>

      <m.div
        {...appear}
        className="flex min-w-0 flex-col items-start gap-1.5 self-start sm:max-w-[80%] @[46rem]/conversation:col-start-1 @[46rem]/conversation:row-start-1 @[46rem]/conversation:max-w-none @[46rem]/conversation:pt-8"
      >
        <div className="bg-card max-w-full rounded-2xl rounded-bl-md border px-4 py-2.5 wrap-anywhere shadow-sm">
          {turn.error ? (
            <span className="text-destructive">{turn.error}</span>
          ) : (
            <>
              {turn.reply}
              {!turn.replyDone && (
                <span
                  aria-hidden="true"
                  className="bg-primary ml-0.5 inline-block h-4 w-1.5 translate-y-0.5 rounded-sm motion-safe:animate-pulse"
                />
              )}
            </>
          )}
        </div>
        <div className="text-muted-foreground flex flex-wrap items-center gap-2 px-1 font-mono text-[11px] tracking-[0.03em] uppercase">
          {speaking && (
            <Volume2
              role="img"
              aria-label="Speaking"
              className="text-primary size-3.5 motion-safe:animate-pulse"
            />
          )}
          {turn.interrupted && <Badge variant="outline">Interrupted</Badge>}
          {timings.length > 0 && (
            <span title="Latency: speech recognition, then until the tutor's first word, first sound and whole reply. Voice to voice = heard + first sound">
              <span className="sr-only">{timings.join(' · ')}</span>
              {/* The same line for the eye, set like a passport's machine line: it wraps only
                  between timings, never inside one. */}
              <span
                data-slot="timing-line"
                aria-hidden="true"
                className="inline-flex flex-wrap gap-x-1.5"
              >
                {timings.map((timing, index) => (
                  // The dot travels with the timing before it, so no line starts with one.
                  <span key={timing} className="whitespace-nowrap">
                    {timing}
                    {index < timings.length - 1 && ' ·'}
                  </span>
                ))}
              </span>
            </span>
          )}
        </div>
        {turn.metrics && !turn.error && (
          <div className="px-1">
            <TimingBar sttMs={turn.sttMs} metrics={turn.metrics} />
          </div>
        )}
      </m.div>
    </li>
  )
}
