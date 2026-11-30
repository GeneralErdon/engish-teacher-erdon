import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { CorrectionView } from './correction-view'
import { correctionCount } from './corrections'
import type { Correction } from './use-conversation'

type Item = Correction['items'][number]

const item = (original: string, suggestion: string): Item => ({
  original,
  suggestion,
  explanation: 'Usa el pasado simple para acciones terminadas.',
  kind: 'grammar',
})

const correction = (corrected: string, items: Item[]): Correction => ({
  type: 'correction',
  v: 1,
  turn_id: 'turn-1',
  corrected,
  items,
  latency_ms: 300,
})

describe('correctionCount', () => {
  it('counts one correction in the singular', () => {
    expect(correctionCount(1)).toBe('1 correction')
    expect(correctionCount(3)).toBe('3 corrections')
  })
})

describe('CorrectionView', () => {
  it('stamps the number of corrections', () => {
    render(
      <CorrectionView
        text="I have went home"
        correction={correction('I went home', [item('have went', 'went'), item('home', 'home')])}
      />,
    )

    expect(screen.getByText('2 corrections')).toHaveAttribute('data-ink', 'violet')
  })

  it('stamps a clean sentence', () => {
    render(<CorrectionView text="Hi" correction={correction('Hi', [])} />)

    expect(screen.getByText('Looks good')).toHaveAttribute('data-ink', 'green')
  })
})
