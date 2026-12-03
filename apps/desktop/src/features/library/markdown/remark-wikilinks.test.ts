import { describe, expect, it } from 'vitest'

import { LIBRARY } from '@/test/fake-api'

import { parseWikilink, resolveWikilink } from './remark-wikilinks'

/**
 * `resolveWikilink` gets the target alone: `[[target#heading|alias]]` is taken apart by the
 * plugin, and `[[Folder/Note]]`, `#heading` and `|alias` are tested through the reading view
 * (reading-view.test.tsx), where the plugin does that.
 */

/** The sample folder's notes, as the tree lists them. */
const FILES = Object.keys(LIBRARY.notes)

describe('resolveWikilink: as Obsidian does', () => {
  it('finds a note by its file name without ".md"', () => {
    expect(resolveWikilink('Airport phrases', FILES)).toBe('Travel/Airport phrases.md')
    expect(resolveWikilink('past-simple', FILES)).toBe('guides/grammar/past-simple.md')
    expect(resolveWikilink('Weekly plan', FILES)).toBe('Weekly plan.md')
  })

  it('ignores case, accents included', () => {
    expect(resolveWikilink('AIRPORT PHRASES', FILES)).toBe('Travel/Airport phrases.md')
    expect(resolveWikilink('weekly Plan', FILES)).toBe('Weekly plan.md')
    expect(resolveWikilink('árbol de familia', ['Family/Árbol de familia.md'])).toBe(
      'Family/Árbol de familia.md',
    )
  })

  it('finds a note whose name holds "%", "?", spaces and an accent', () => {
    const odd = 'guides/Guía 100% ¿sí?.md'

    expect(resolveWikilink('GUÍA 100% ¿SÍ?', [...FILES, odd])).toBe(odd)
  })

  it('takes only the final ".md" off: a stem may hold dots', () => {
    expect(resolveWikilink('v1.2 notes', ['Drafts/v1.2 notes.md'])).toBe('Drafts/v1.2 notes.md')
    expect(resolveWikilink('v1', ['Drafts/v1.2 notes.md'])).toBeNull()
  })

  it('lets the shortest path win, whatever the order of the files', () => {
    const files = ['guides/grammar/past-simple.md', 'past-simple.md', 'Travel/past-simple.md']

    expect(resolveWikilink('past-simple', files)).toBe('past-simple.md')
    expect(resolveWikilink('past-simple', [...files].reverse())).toBe('past-simple.md')
  })

  it('lets the shortest path win among notes in folders', () => {
    const files = ['guides/grammar/Notes.md', 'Travel/Notes.md', 'sessions/old/2025/Notes.md']

    expect(resolveWikilink('notes', files)).toBe('Travel/Notes.md')
    expect(resolveWikilink('notes', [...files].reverse())).toBe('Travel/Notes.md')
  })

  it('matches the whole name, not a part of it', () => {
    const files = ['Notebook.md', 'My Note.md', 'Note/Other.md']

    expect(resolveWikilink('Note', files)).toBeNull()
    expect(resolveWikilink('Airport', FILES)).toBeNull()
    expect(resolveWikilink('phrases', FILES)).toBeNull()
  })

  it('gives null when no note has that name', () => {
    expect(resolveWikilink('Restaurant words', FILES)).toBeNull()
    expect(resolveWikilink('Weekly plan', [])).toBeNull()
  })

  it('does not take a folder for a note', () => {
    expect(resolveWikilink('Travel', FILES)).toBeNull()
    expect(resolveWikilink('grammar', FILES)).toBeNull()
  })
})

describe('resolveWikilink: what it does not take', () => {
  it('resolves nothing for an empty target, or one that is only ".md"', () => {
    expect(resolveWikilink('', FILES)).toBeNull()
    expect(resolveWikilink('   ', FILES)).toBeNull()
    expect(resolveWikilink('.md', ['.md', 'Notes/.md'])).toBeNull()
  })

  it('looks only at notes: a file that is not ".md" never resolves', () => {
    const files = ['Travel/Airport phrases.txt', 'Travel/Airport phrases', 'Travel/photo.png']

    expect(resolveWikilink('Airport phrases', files)).toBeNull()
    expect(resolveWikilink('photo.png', files)).toBeNull()
  })

  it('takes a target written with its ".md", in any case', () => {
    expect(resolveWikilink('Weekly plan.md', FILES)).toBe('Weekly plan.md')
    expect(resolveWikilink('Weekly plan.MD', FILES)).toBe('Weekly plan.md')
  })

  it('matches a decomposed accent with a composed one (NFC)', () => {
    const composed = 'Family/Árbol de familia.md'
    const decomposed = 'A\u0301rbol de familia'

    expect(resolveWikilink(decomposed, [composed])).toBe(composed)
  })

  it('matches the end of a path on whole folder names only', () => {
    const files = ['MyTravel/Airport phrases.md']

    expect(resolveWikilink('Travel/Airport phrases', files)).toBeNull()
    expect(resolveWikilink('mytravel/airport phrases', files)).toBe(files[0])
  })
})

describe('parseWikilink: the parts of [[target#heading|alias]]', () => {
  it.each([
    ['Airport phrases', { target: 'Airport phrases', heading: '', text: 'Airport phrases' }],
    [
      'Airport phrases|the phrasebook',
      { target: 'Airport phrases', heading: '', text: 'the phrasebook' },
    ],
    ['progress#Goals', { target: 'progress', heading: 'Goals', text: 'progress > Goals' }],
    ['progress#Goals|my goals', { target: 'progress', heading: 'Goals', text: 'my goals' }],
    ['#Goals', { target: '', heading: 'Goals', text: 'Goals' }],
    ['#Goals|the goals', { target: '', heading: 'Goals', text: 'the goals' }],
    [
      ' Travel/Airport phrases # At the gate | gate ',
      { target: 'Travel/Airport phrases', heading: 'At the gate', text: 'gate' },
    ],
    ['progress|', { target: 'progress', heading: '', text: 'progress' }],
    ['a|b|c', { target: 'a', heading: '', text: 'b|c' }],
  ])('reads [[%s]]', (inside, parts) => {
    expect(parseWikilink(inside)).toEqual(parts)
  })

  it('finds neither a target nor a heading in [[ ]] or [[|alias]]', () => {
    expect(parseWikilink(' ')).toMatchObject({ target: '', heading: '' })
    expect(parseWikilink('|alias')).toMatchObject({ target: '', heading: '' })
  })
})
