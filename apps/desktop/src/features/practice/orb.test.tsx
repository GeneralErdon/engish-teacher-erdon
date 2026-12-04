import { render } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { Orb } from './orb'

describe('Orb', () => {
  it('is a hidden guilloché rosette around a solid centre, keyed by the call phase', () => {
    const { container } = render(<Orb phase="speaking" level={() => 0} />)
    const orb = container.firstElementChild

    expect(orb).toHaveAttribute('aria-hidden', 'true')
    expect(orb).toHaveAttribute('data-phase', 'speaking')
    expect(orb?.querySelector('svg.orb-rosette')).not.toBeNull()
    expect(orb?.querySelector('.orb-core')).not.toBeNull()
  })
})
