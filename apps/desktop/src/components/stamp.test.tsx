import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { Stamp } from './stamp'

describe('Stamp', () => {
  it('is plain text when it has no label', () => {
    render(<Stamp ink="green">Looks good</Stamp>)

    expect(screen.getByText('Looks good')).toHaveAttribute('data-ink', 'green')
  })

  it('reads its label and hides the artwork from assistive technology', () => {
    render(
      <Stamp ink="blue" shape="round" label="Level B1">
        <span>Level</span>
        <span>B1</span>
      </Stamp>,
    )

    expect(screen.getByText('Level B1')).toHaveClass('sr-only')
    expect(screen.getByText('B1').closest('[aria-hidden="true"]')).not.toBeNull()
  })

  it('marks a pending stamp', () => {
    render(
      <Stamp ink="ochre" pending>
        3
      </Stamp>,
    )

    expect(screen.getByText('3')).toHaveAttribute('data-pending')
  })
})
