import { describe, expect, it } from 'vitest'

import { findFolded, fold, foldedLength } from './search-text'

/** The part of `text` that `findFolded` finds for `query`, or null. */
const found = (text: string, query: string) => {
  const at = findFolded(text, query)
  return at && text.slice(...at)
}

describe('fold', () => {
  it('leaves case and accents aside', () => {
    expect(fold('Guía Número')).toBe('guia numero')
    expect(fold('GUÍA')).toBe('guia')
    expect(fold('Ñandú')).toBe('nandu')
  })
})

describe('foldedLength', () => {
  it('counts letters once their accents are aside, an emoji as one', () => {
    expect(foldedLength('é')).toBe(1)
    expect(foldedLength('é')).toBe(1)
    expect(foldedLength('🙂a')).toBe(2)
    expect(foldedLength('')).toBe(0)
  })
})

describe('findFolded', () => {
  it('finds the query without regard to case or accents, in either', () => {
    expect(found('Guía número 2', 'guia')).toBe('Guía')
    expect(found('Guia numero 2', 'GUÍA')).toBe('Guia')
    expect(found('Lectura del día', 'DEL DIA')).toBe('del día')
  })

  it('finds a word written with separate accent marks, their marks with it', () => {
    // NFD: each accent is its own character after its letter.
    expect(found('Café au lait', 'café')).toBe('Café')
    expect(found('Café au lait', 'cafe')).toBe('Café')
    expect(found('Guía #2', 'guia')).toBe('Guía')
  })

  it('keeps every accent mark that follows the match', () => {
    expect(found('Mã́s', 'ma')).toBe('Mã́')
  })

  it("answers in the text's own UTF-16 positions, past emoji and other wide characters", () => {
    expect(findFolded('🙂 Ayer fui', 'ayer')).toEqual([3, 7])
    expect(found('𝒜 🙂 Ñandú', 'nandu')).toBe('Ñandú')
  })

  it('finds the first place it is', () => {
    expect(findFolded('went, went', 'went')).toEqual([0, 4])
  })

  it('finds nothing when the query is not there', () => {
    expect(findFolded('Guía número 2', 'zebra')).toBeNull()
    expect(findFolded('', 'went')).toBeNull()
    expect(findFolded('Gui', 'guia')).toBeNull()
  })

  it('finds nothing for a query with no letters once folded', () => {
    expect(findFolded('Guía', '')).toBeNull()
    expect(findFolded('Guía', '́')).toBeNull()
  })
})
