import { describe, expect, it } from 'vitest'

import { NAME_MAX, codePoints, nameProblem } from './names'

describe('codePoints', () => {
  it("counts characters as the api does (Python's len), not UTF-16 units", () => {
    expect(codePoints('')).toBe(0)
    expect(codePoints('Guía')).toBe(4)
    expect(codePoints('🙂')).toBe(1)
    // An accent written as its own mark is a character of its own, as in Python.
    expect(codePoints('é')).toBe(2)
    expect(codePoints('a\nb')).toBe(3)
  })
})

describe('nameProblem', () => {
  it('takes a note of 120 characters with its .md, and a folder of 120 without', () => {
    expect(nameProblem('a'.repeat(NAME_MAX - 3), 'file')).toBeNull()
    expect(nameProblem('a'.repeat(NAME_MAX - 3) + '.md', 'file')).toBeNull()
    expect(nameProblem('a'.repeat(NAME_MAX), 'folder')).toBeNull()
  })

  it('refuses one character more, for a note and for a folder', () => {
    expect(nameProblem('a'.repeat(NAME_MAX - 2), 'file')).toBe(
      'A name has at most 120 characters, .md included.',
    )
    expect(nameProblem('a'.repeat(NAME_MAX + 1), 'folder')).toBe(
      'A name has at most 120 characters.',
    )
  })

  it('counts the name without the spaces around it', () => {
    expect(nameProblem(`  ${'a'.repeat(NAME_MAX)}  `, 'folder')).toBeNull()
  })
})
