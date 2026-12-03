import { describe, expect, it } from 'vitest'

import { relativeNote } from './reading-context'

/**
 * `relativeNote`: where a relative Markdown link of a note points in the library, from the
 * note's folder. The reading view turns what it gives into a link (reading-view.test.tsx).
 */

describe('relativeNote: a link to a note beside this one, or above or below it', () => {
  it.each([
    ['Gate%20numbers.md', 'Travel', 'Travel/Gate numbers.md'],
    ['./Gate%20numbers.md', 'Travel', 'Travel/Gate numbers.md'],
    ['.//./Gate%20numbers.md', 'Travel', 'Travel/Gate numbers.md'],
    ['../Weekly%20plan.md', 'Travel', 'Weekly plan.md'],
    ['../guides/grammar/past-simple.md', 'Travel', 'guides/grammar/past-simple.md'],
    ['../../progress.md', 'guides/grammar', 'progress.md'],
    ['Lima/../Gate%20numbers.md', 'Travel', 'Travel/Gate numbers.md'],
  ])('reads %s from %j as %s', (href, folder, path) => {
    expect(relativeNote(href, folder)).toEqual({ path, heading: '' })
  })

  it('starts at the root for a note at the root (its folder is "")', () => {
    expect(relativeNote('Travel/Airport%20phrases.md', '')).toEqual({
      path: 'Travel/Airport phrases.md',
      heading: '',
    })
    expect(relativeNote('./progress.md', '')).toEqual({ path: 'progress.md', heading: '' })
  })

  it('decodes each segment: spaces, accents, "#", "%" and "?" in a name', () => {
    expect(relativeNote('../guides/Gu%C3%ADa%20%232%20100%25%3F.md', 'Travel')).toEqual({
      path: 'guides/Guía #2 100%?.md',
      heading: '',
    })
  })

  it('keeps a bare "%" (not percent-encoding) as it is written', () => {
    expect(relativeNote('100%.md', '')).toEqual({ path: '100%.md', heading: '' })
    expect(relativeNote('Shop/100%.md', 'Travel')).toEqual({
      path: 'Travel/Shop/100%.md',
      heading: '',
    })
  })

  it('takes the "#heading" after the path, decoded', () => {
    expect(relativeNote('../progress.md#Goals', 'Travel')).toEqual({
      path: 'progress.md',
      heading: 'Goals',
    })
    expect(relativeNote('../progress.md#Metas%20en%20espa%C3%B1ol', 'Travel')).toEqual({
      path: 'progress.md',
      heading: 'Metas en español',
    })
    expect(relativeNote('progress.md#100%', '')).toEqual({ path: 'progress.md', heading: '100%' })
  })

  it('drops a "?query" after the path', () => {
    expect(relativeNote('../Weekly%20plan.md?raw=1', 'Travel')).toEqual({
      path: 'Weekly plan.md',
      heading: '',
    })
    expect(relativeNote('progress.md?v=2#Goals', '')).toEqual({
      path: 'progress.md',
      heading: 'Goals',
    })
  })

  it('takes ".md" in any case', () => {
    expect(relativeNote('Notes.MD', 'Travel')).toEqual({ path: 'Travel/Notes.MD', heading: '' })
  })
})

describe('relativeNote: what is not a note of the library', () => {
  it.each([
    ['an empty link', ''],
    ['a web address', 'https://example.com/notes.md'],
    ['a scheme in capitals', 'HTTPS://example.com/notes.md'],
    ['mail', 'mailto:tutor@example.com'],
    ['javascript:', 'javascript:alert(1)//.md'],
    ['a file: URL', 'file:///home/learner/notes.md'],
    ['a root-relative path', '/etc/notes.md'],
    ['a protocol-relative URL', '//example.com/notes.md'],
    ['only a heading', '#Goals'],
    ['a picture', 'photo.png'],
    ['a folder', '../Travel/'],
    ['a name that only contains ".md"', 'notes.md.txt'],
    ['".md" only in the query', 'notes.txt?.md'],
    ['".md" only in the heading', 'notes.txt#a.md'],
  ])('gives null for %s (%j)', (_case, href) => {
    expect(relativeNote(href, 'Travel')).toBeNull()
  })

  it.each([
    ['../../outside.md', 'Travel'],
    ['../outside.md', ''],
    ['../../../outside.md', 'guides/grammar'],
    ['./../../outside.md', 'Travel'],
    ['%2E%2E/%2E%2E/outside.md', 'Travel'],
  ])('gives null for %j from %j: it climbs out of the learning folder', (href, folder) => {
    expect(relativeNote(href, folder)).toBeNull()
  })

  // Decoded, "%2F" is a "/": "..%2F..%2Foutside.md" must not lead out of the folder either.
  it.each([
    ['..%2F..%2Foutside.md', 'Travel'],
    ['..%2Foutside.md', ''],
    ['Lima%2F..%2F..%2F..%2Foutside.md', 'Travel'],
  ])('never leads out for %j from %j, written with encoded slashes', (href, folder) => {
    const note = relativeNote(href, folder)

    expect(note?.path.split('/') ?? []).not.toContain('..')
  })
})
