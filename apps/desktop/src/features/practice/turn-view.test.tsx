import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { TurnView } from './turn-view'
import type { Turn } from './use-conversation'

const turn = (overrides: Partial<Turn> = {}): Turn => ({
  id: 'turn-1',
  text: 'I went home',
  source: 'text',
  sttMs: null,
  cut: false,
  reply: 'Nice! What did you do?',
  replyDone: true,
  interrupted: false,
  correction: {
    type: 'correction',
    turn_id: 'turn-1',
    corrected: 'I went home',
    items: [],
    latency_ms: 300,
    v: 1,
  },
  ...overrides,
})

const metrics = (overrides: Partial<NonNullable<Turn['metrics']>> = {}) => ({
  type: 'turn.metrics' as const,
  v: 1 as const,
  turn_id: 'turn-1',
  first_token_ms: 800,
  first_audio_ms: null,
  reply_ms: 2100,
  ...overrides,
})

function renderTurn(value: Turn) {
  return render(
    <ol>
      <TurnView turn={value} />
    </ol>,
  )
}

describe('TurnView', () => {
  it('shows no timing bar while the reply streams', () => {
    const { container } = renderTurn(turn({ reply: 'Nice', replyDone: false }))

    expect(container.querySelector('[data-slot="timing-bar"]')).toBeNull()
  })

  it('shows the error on the tutor side without timings', () => {
    const { container } = renderTurn(turn({ reply: '', error: 'Bad event.' }))

    expect(screen.getByText('Bad event.')).toBeInTheDocument()
    expect(container.querySelector('[data-slot="timing-bar"]')).toBeNull()
  })

  it('keeps the metrics as one line of text, with a bar under it', () => {
    const { container } = renderTurn(turn({ metrics: metrics() }))

    expect(screen.getByText('first word 0.8 s · reply 2.1 s')).toBeInTheDocument()
    expect(container.querySelector('[data-slot="timing-bar"]')).not.toBeNull()
  })

  it('draws each timing as a segment that never breaks inside, its dot at its end, and reads the line whole', () => {
    const { container } = renderTurn(
      turn({
        source: 'voice',
        sttMs: 600,
        metrics: metrics({ first_token_ms: 900, first_audio_ms: 1300, reply_ms: 3800 }),
      }),
    )

    expect(
      screen.getByText('heard 0.6 s · first word 0.9 s · first sound 1.3 s · reply 3.8 s'),
    ).toHaveClass('sr-only')
    const line = container.querySelector('[data-slot="timing-line"]')
    expect(line).toHaveAttribute('aria-hidden', 'true')
    const segments = [...(line?.querySelectorAll('.whitespace-nowrap') ?? [])].map(
      (segment) => segment.textContent,
    )
    expect(segments).toEqual([
      'heard 0.6 s ·',
      'first word 0.9 s ·',
      'first sound 1.3 s ·',
      'reply 3.8 s',
    ])
  })

  it('wraps an unbroken word instead of overflowing', () => {
    const long = 'x'.repeat(300)
    renderTurn(turn({ text: long }))

    expect(screen.getByText(long)).toHaveClass('wrap-anywhere')
  })
})
