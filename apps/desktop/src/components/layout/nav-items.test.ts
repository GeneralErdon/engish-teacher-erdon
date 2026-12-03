import { LibraryBig } from 'lucide-react'
import { describe, expect, it } from 'vitest'

import { NAV_ITEMS } from './nav-items'

describe('NAV_ITEMS', () => {
  it('puts Library between Practice and Settings', () => {
    expect(NAV_ITEMS.map((item) => [item.label, item.to])).toEqual([
      ['Home', '/'],
      ['Practice', '/practice'],
      ['Library', '/library'],
      ['Settings', '/settings'],
    ])
  })

  it('shows the library as a book shelf', () => {
    expect(NAV_ITEMS.find((item) => item.label === 'Library')?.icon).toBe(LibraryBig)
  })
})
