import type { TurnMetrics } from './use-conversation'

export type TimingMetrics = Pick<TurnMetrics, 'first_token_ms' | 'first_audio_ms' | 'reply_ms'>

const percent = (part: number, whole: number) => Math.round((part / whole) * 1000) / 10

/**
 * Where each moment of a turn falls on one scale, as percentages of the whole (speech
 * recognition, then the reply): the width of the heard segment and the positions of the first
 * word and the first sound. `null` when the turn took no measurable time.
 */
export function timingParts(
  sttMs: number | null,
  metrics: TimingMetrics,
): { heard: number; firstWord: number | null; firstSound: number | null } | null {
  const heard = sttMs ?? 0
  const total = heard + metrics.reply_ms
  if (total <= 0) return null
  return {
    heard: percent(heard, total),
    firstWord:
      metrics.first_token_ms === null ? null : percent(heard + metrics.first_token_ms, total),
    firstSound:
      metrics.first_audio_ms === null ? null : percent(heard + metrics.first_audio_ms, total),
  }
}
