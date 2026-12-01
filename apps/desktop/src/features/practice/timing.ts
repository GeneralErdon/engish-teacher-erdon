import type { TurnMetrics } from './use-conversation'

export type TimingMetrics = Pick<TurnMetrics, 'first_token_ms' | 'first_audio_ms' | 'reply_ms'>

const percent = (part: number, whole: number) => Math.round((part / whole) * 1000) / 10

/**
 * Where each moment of a turn falls on one scale, as percentages of the whole: the end of the
 * heard segment (speech recognition), the end of the reply's text, and the positions of the
 * first word and the first sound. The scale ends at whichever comes last: a short reply's first
 * sound can come after its text is done, because its first sentence reaches the voice only when
 * the text stream ends. `null` when the turn took no measurable time.
 */
export function timingParts(
  sttMs: number | null,
  metrics: TimingMetrics,
): { heard: number; replyEnd: number; firstWord: number | null; firstSound: number | null } | null {
  const heard = sttMs ?? 0
  const total =
    heard + Math.max(metrics.reply_ms, metrics.first_audio_ms ?? 0, metrics.first_token_ms ?? 0)
  if (total <= 0) return null
  return {
    heard: percent(heard, total),
    replyEnd: percent(heard + metrics.reply_ms, total),
    firstWord:
      metrics.first_token_ms === null ? null : percent(heard + metrics.first_token_ms, total),
    firstSound:
      metrics.first_audio_ms === null ? null : percent(heard + metrics.first_audio_ms, total),
  }
}
