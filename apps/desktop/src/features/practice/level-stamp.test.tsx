import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { LevelStamp } from './level-stamp'

describe('LevelStamp', () => {
  it('reads as the level and shows its code in a blue round stamp', () => {
    render(<LevelStamp level="B1" />)

    expect(screen.getByText('Level B1')).toHaveClass('sr-only')
    const stamp = screen.getByText('B1').closest('[data-slot="stamp"]')
    expect(stamp).toHaveAttribute('data-ink', 'blue')
    expect(stamp).toHaveAttribute('data-shape', 'round')
  })
})
