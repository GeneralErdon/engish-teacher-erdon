import { render } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { Guilloche } from './guilloche'
import { rosettePath } from './rosette'

describe('Guilloche', () => {
  it('draws a hidden rosette', () => {
    const { container } = render(<Guilloche />)

    expect(container.querySelector('svg')).toHaveAttribute('aria-hidden', 'true')
    expect(container.querySelectorAll('path').length).toBeGreaterThanOrEqual(3)
  })

  it('closes each curve', () => {
    const path = rosettePath(90, 30, 60)

    expect(path.startsWith('M')).toBe(true)
    expect(path.endsWith('Z')).toBe(true)
  })
})
