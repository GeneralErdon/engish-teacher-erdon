import { describe, expect, it } from 'vitest'

import { splitFrontMatter } from './front-matter'

/** The body is what the text holds from `bodyStart` on, in UTF-16 units (JavaScript's indices). */
function expectSplit(
  text: string,
  { frontMatter, body }: { frontMatter: string | null; body: string },
) {
  const split = splitFrontMatter(text)
  expect(split).toEqual({ frontMatter, body, bodyStart: text.length - body.length })
  expect(text.slice(split.bodyStart)).toBe(body)
}

describe('splitFrontMatter: the api\'s rule ("---" first, closed by a line "---")', () => {
  it('reads the lines between the fences as the front matter, and the rest as the body', () => {
    const text = '---\ntype: session\ntitle: A job interview\n---\n## Conversation\n'

    expectSplit(text, {
      frontMatter: 'type: session\ntitle: A job interview\n',
      body: '## Conversation\n',
    })
    expect(splitFrontMatter(text).bodyStart).toBe(text.indexOf('## Conversation'))
  })

  it('keeps the blank line after the closing fence in the body, as the api does', () => {
    const text = '---\ntitle: Plan\n---\n\n# Plan\n'

    expectSplit(text, { frontMatter: 'title: Plan\n', body: '\n# Plan\n' })
  })

  it('is all body without front matter, from offset 0', () => {
    const text = '# Weekly plan\n\n- Monday: phrasal verbs\n'

    expect(splitFrontMatter(text)).toEqual({ frontMatter: null, body: text, bodyStart: 0 })
  })

  it('is all body for an empty note', () => {
    expect(splitFrontMatter('')).toEqual({ frontMatter: null, body: '', bodyStart: 0 })
  })

  it('reads CRLF line endings, keeping them in both parts', () => {
    const text = '---\r\ntitle: Plan\r\nlevel: B1\r\n---\r\nBody\r\n'

    expectSplit(text, { frontMatter: 'title: Plan\r\nlevel: B1\r\n', body: 'Body\r\n' })
    expect(splitFrontMatter(text).bodyStart).toBe(text.indexOf('Body'))
  })

  it.each([
    ['after a blank line', '\n---\ntitle: Plan\n---\nBody\n'],
    ['after text (a setext heading, then a rule)', 'Plan\n---\ntitle: x\n---\nBody\n'],
    ['after a space', ' ---\ntitle: Plan\n---\nBody\n'],
  ])('ignores a "---" that is not at the very start: %s', (_case, text) => {
    expect(splitFrontMatter(text)).toEqual({ frontMatter: null, body: text, bodyStart: 0 })
  })

  it.each([
    ['with a trailing space', '--- \ntitle: Plan\n---\nBody\n'],
    ['with four dashes', '----\ntitle: Plan\n----\nBody\n'],
    ['with text after it', '--- yaml\ntitle: Plan\n---\nBody\n'],
  ])('needs an opening line that is exactly "---": not %s', (_case, text) => {
    expect(splitFrontMatter(text)).toEqual({ frontMatter: null, body: text, bodyStart: 0 })
  })

  it.each([
    ['nothing closes it', '---\ntitle: Plan\nBody\n'],
    ['the closing line has a trailing space', '---\ntitle: Plan\n--- \nBody\n'],
    ['the closing line has four dashes', '---\ntitle: Plan\n----\nBody\n'],
    ['only the opening line, with its newline', '---\n'],
    ['only the opening line', '---'],
  ])('is all body when the block is not closed: %s', (_case, text) => {
    expect(splitFrontMatter(text)).toEqual({ frontMatter: null, body: text, bodyStart: 0 })
  })

  it('reads an empty block', () => {
    expectSplit('---\n---\nBody\n', { frontMatter: '', body: 'Body\n' })
  })

  it('reads an empty block with CRLF', () => {
    expectSplit('---\r\n---\r\nBody\r\n', { frontMatter: '', body: 'Body\r\n' })
  })

  it('closes at the first line that is exactly "---"', () => {
    const text = '---\na: 1\n---\nb: 2\n---\nBody\n'

    expectSplit(text, { frontMatter: 'a: 1\n', body: 'b: 2\n---\nBody\n' })
  })

  it('closes at a last line "---" without a newline: the body is empty', () => {
    const text = '---\ntitle: Plan\n---'

    expectSplit(text, { frontMatter: 'title: Plan\n', body: '' })
    expect(splitFrontMatter(text).bodyStart).toBe(text.length)
  })

  it('counts bodyStart in UTF-16 units when emoji and accents come before the body', () => {
    // "🧳" and "✈️" are two UTF-16 units each (one code point, and one plus a selector).
    const text = '---\ntitle: Packing list 🧳\nwhere: Perú ✈️\n---\n😀 Body\n'

    expectSplit(text, {
      frontMatter: 'title: Packing list 🧳\nwhere: Perú ✈️\n',
      body: '😀 Body\n',
    })
    expect(splitFrontMatter(text).bodyStart).toBe(text.indexOf('😀 Body'))
    expect(splitFrontMatter(text).bodyStart).not.toBe(Array.from(text).indexOf('😀'))
  })
})
