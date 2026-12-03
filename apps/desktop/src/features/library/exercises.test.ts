import { describe, expect, it } from 'vitest'

import type { Schemas } from '@/lib/api/client'

import { fillBlank, recordedBlanks, type BlankSpot } from './exercises'

type Item = Schemas['ExerciseItemView']

/** An item the note-taker recorded (`<key>/<set>/<number>`), judged or not. */
const item = (set: number, number: number, verdict: Item['verdict'] = null): Item => ({
  id: `preterito/${String(set)}/${String(number)}`,
  set,
  number,
  verdict,
})

/** Where `item`'s blank is: `offset` in UTF-16 units of the whole text. */
const spot = (of: Item, offset: number): BlankSpot => ({
  itemId: of.id,
  set: of.set,
  number: of.number,
  offset,
})

/** Where each "____" of `text` starts, in UTF-16 units, first to last. */
function blanks(text: string): number[] {
  const found: number[] = []
  for (let at = text.indexOf('____'); at !== -1; at = text.indexOf('____', at + 4)) found.push(at)
  return found
}

/** The spots in the order of the text (the order `recordedBlanks` lists them in is its own). */
const inOrder = (spots: readonly BlankSpot[]) => spots.toSorted((a, b) => a.offset - b.offset)

/** Front matter and a heading with accents and emoji: every offset after them must still hold. */
const FRONT = [
  '---',
  'type: exercises',
  'key: preterito',
  "title: 'Pretérito indefinido 🎬'",
  "created: '2026-12-02'",
  '---',
  '',
  '# Pretérito indefinido 🎬',
  '',
].join('\n')

/** Two items with the same prompt in one set, emoji before the blank (Review Focus 2). */
const TWINS = [
  FRONT,
  'Mi hueco 😀: ____ (mío).',
  '',
  '## Set 1 · 2026-12-02',
  '',
  '1. 🙂 Ayer ____ al cine.',
  '   > [!success]- Solution',
  '   > fui',
  '2. 🙂 Ayer ____ al cine.',
  '   > [!success]- Solution',
  '   > fui',
  '',
].join('\n')

describe('recordedBlanks', () => {
  it("finds a recorded item's blank at its UTF-16 offset in the whole text, front matter included", () => {
    const text = `${FRONT}\n## Set 1 · 2026-12-02\n\n1. 🙂 Ayer ____ al cine.\n   > [!success]- Solution\n   > fui\n`
    const one = item(1, 1)

    const spots = recordedBlanks(text, [one])

    const at = text.indexOf('____')
    expect(spots).toEqual([spot(one, at)])
    expect(text.slice(at, at + 4)).toBe('____')
    // Not a code-point index: each emoji before the blank is two UTF-16 units.
    expect(Array.from(text.slice(0, at)).length).toBeLessThan(at)
  })

  it("ignores the blanks no item records: the learner's own, and an item whose record was lost", () => {
    const text = [
      FRONT,
      'Mi hueco: ____ (mío).',
      '',
      '## Set 1',
      '',
      '1. Ayer ____ al cine.',
      '2. Ella ____ razón.',
      '3. Él ____ tarde.',
      '',
    ].join('\n')
    const two = item(1, 2)

    expect(recordedBlanks(text, [two])).toEqual([spot(two, blanks(text)[2] ?? -1)])
    expect(recordedBlanks(text, [])).toEqual([])
  })

  it('ignores judged items, right or wrong, even with their blank back', () => {
    const text = '## Set 1\n\n1. Ayer ____ al cine.\n2. Ella ____ razón.\n3. Él ____ tarde.\n'
    const three = item(1, 3)

    expect(recordedBlanks(text, [item(1, 1, 'right'), item(1, 2, 'wrong')])).toEqual([])
    expect(recordedBlanks(text, [item(1, 1, 'right'), item(1, 2, 'wrong'), three])).toEqual([
      spot(three, blanks(text)[2] ?? -1),
    ])
  })

  it('ignores an item whose line holds no blank any more, or two, or is not in the text', () => {
    const text = '## Set 1\n\n1. Ayer fui al cine.\n2. Ella ____ razón, ¿no? ____.\n'

    expect(recordedBlanks(text, [item(1, 1), item(1, 2), item(1, 3)])).toEqual([])
  })

  it('maps two items with the same prompt in one set each to its own blank (Review Focus 2)', () => {
    const [one, two] = [item(1, 1), item(1, 2)]
    const [, first, second] = blanks(TWINS)

    expect(inOrder(recordedBlanks(TWINS, [two, one]))).toEqual([
      spot(one, first ?? -1),
      spot(two, second ?? -1),
    ])
    expect(recordedBlanks(TWINS, [two])).toEqual([spot(two, second ?? -1)])
  })

  it('keeps items of two sets with the same number apart', () => {
    const text =
      '## Set 1 · 2026-12-01\n\n1. Ayer ____ al cine.\n\n## Set 2 · 2026-12-02\n\n1. Hoy ____ al cine.\n'
    const [inFirst, inSecond] = [item(1, 1), item(2, 1)]
    const [first, second] = blanks(text)

    expect(inOrder(recordedBlanks(text, [inSecond, inFirst]))).toEqual([
      spot(inFirst, first ?? -1),
      spot(inSecond, second ?? -1),
    ])
    expect(recordedBlanks(text, [inSecond])).toEqual([spot(inSecond, second ?? -1)])
  })

  it('reads "## Set N" alone or with anything after a space, as the api does: Set 12 is not Set 1', () => {
    const text =
      '## Set 12 · 2026-12-02\n\n1. Ayer ____ al cine.\n\n## Set 1\n\n1. Hoy ____ al cine.\n'
    const [one, twelve] = [item(1, 1), item(12, 1)]
    const [first, second] = blanks(text)

    expect(inOrder(recordedBlanks(text, [one, twelve]))).toEqual([
      spot(twelve, first ?? -1),
      spot(one, second ?? -1),
    ])
    expect(recordedBlanks('## Set 12\n\n1. Ayer ____ al cine.\n', [one])).toEqual([])
    expect(recordedBlanks('## Set 1: repaso\n\n1. Ayer ____ al cine.\n', [one])).toEqual([])
  })

  it('ends a set at the next "## " heading, not at a deeper one', () => {
    const text =
      '## Set 1\n\n### Repaso\n\n1. Ayer ____ al cine.\n\n## Notas\n\n2. Ella ____ razón.\n'
    const one = item(1, 1)

    expect(recordedBlanks(text, [one, item(1, 2)])).toEqual([spot(one, blanks(text)[0] ?? -1)])
  })

  it('reads a note with CRLF line breaks', () => {
    const text = TWINS.replaceAll('\n', '\r\n')
    const [one, two] = [item(1, 1), item(1, 2)]
    const [, first, second] = blanks(text)

    expect(inOrder(recordedBlanks(text, [one, two]))).toEqual([
      spot(one, first ?? -1),
      spot(two, second ?? -1),
    ])
  })
})

describe('fillBlank', () => {
  it('writes the answer over the four underscores at the offset, and nothing else', () => {
    const text = '## Set 1\n\n1. Ayer ____ al cine.\n2. Ayer ____ al cine.\n'
    const [, second] = blanks(text)

    expect(fillBlank(text, second ?? -1, 'fui')).toBe(
      '## Set 1\n\n1. Ayer ____ al cine.\n2. Ayer fui al cine.\n',
    )
  })

  it('trims the answer and keeps it on one line', () => {
    const text = '1. Ayer ____ al cine.\n2. Ella ____ razón.\n'
    const at = text.indexOf('____')

    expect(fillBlank(text, at, '  fui \t')).toBe('1. Ayer fui al cine.\n2. Ella ____ razón.\n')

    const written = fillBlank(text, at, '\n fui\nal\r\n')
    expect(written).not.toContain('\r')
    expect(written.split('\n')).toHaveLength(text.split('\n').length)
    expect(written).toMatch(/^1\. Ayer fui[ \t]+al al cine\.\n2\. Ella ____ razón\.\n$/)
  })

  it('lands in place of the right blank after emoji and accents (Review Focus 2)', () => {
    const [, , second] = blanks(TWINS)

    expect(fillBlank(TWINS, second ?? -1, 'fuí 🎬')).toBe(
      TWINS.replace('2. 🙂 Ayer ____', '2. 🙂 Ayer fuí 🎬'),
    )
  })

  it("with recordedBlanks: item 2's answer lands on item 2, which is then no longer a blank", () => {
    const items = [item(1, 1), item(1, 2)]
    const second = recordedBlanks(TWINS, items).find((found: BlankSpot) => found.number === 2)
    expect(second).toBeDefined()

    const filled = fillBlank(TWINS, second?.offset ?? -1, 'fuimos')

    expect(filled).toBe(TWINS.replace('2. 🙂 Ayer ____', '2. 🙂 Ayer fuimos'))
    expect(recordedBlanks(filled, items)).toEqual([spot(item(1, 1), blanks(filled)[1] ?? -1)])
  })
})

describe('recordedBlanks: the line of an item, as the api finds it', () => {
  it('reads "N. " with its space at the very start of the line: not "10. ", not an indented one', () => {
    const one = item(1, 1)

    expect(recordedBlanks('## Set 1\n\n10. Ayer ____ al cine.\n', [one])).toEqual([])
    expect(recordedBlanks('## Set 1\n\n- a\n   1. Ayer ____ al cine.\n', [one])).toEqual([])
    expect(recordedBlanks('## Set 1\n\n> 1. Ayer ____ al cine.\n', [one])).toEqual([])
    expect(recordedBlanks('## Set 1\n\n1.\tAyer ____ al cine.\n', [one])).toEqual([])
    // The first such line of the set is the item's, even with no blank: the api judges that one.
    expect(recordedBlanks('## Set 1\n\n1. Ayer fui.\n1. Hoy ____.\n', [one])).toEqual([])
  })

  it('finds the blank on the last line, without a line break after it', () => {
    const text = '## Set 1\n\n1. 🙂 Ayer ____'
    const one = item(1, 1)

    expect(recordedBlanks(text, [one])).toEqual([spot(one, text.indexOf('____'))])
  })

  it("ends a set's heading only at \\r and \\n, as the api's rstrip does: a heading ending in another line break is not the set", () => {
    // `"## Set 1\x85".rstrip("\r\n")` is not "## Set 1" for the api, which then finds no item 1:
    // a field there could never be checked.
    for (const lineBreak of ['\v', '\f', '\x1c', '\x1d', '\x1e', '\x85', ' ', ' ']) {
      const text = `## Set 1${lineBreak}\n1. Ayer ____ al cine.\n`

      expect(recordedBlanks(text, [item(1, 1)]), JSON.stringify(lineBreak)).toEqual([])
    }
  })

  it('treats an item of a set heading "## Set 1\\r" (an old Mac line break) as the api does', () => {
    const text = '## Set 1\r1. Ayer ____ al cine.\r'
    const one = item(1, 1)

    expect(recordedBlanks(text, [one])).toEqual([spot(one, text.indexOf('____'))])
  })
})

describe('fillBlank: where there is no blank', () => {
  it('leaves the text as it is when the offset does not hold "____"', () => {
    const text = '1. Ayer ____ al cine.\n2. Ella ___ razón.\n'
    const at = text.indexOf('____')

    for (const offset of [
      at + 1,
      at - 1,
      text.indexOf('___ razón'),
      text.length,
      text.length + 4,
    ]) {
      expect(fillBlank(text, offset, 'fui'), String(offset)).toBe(text)
    }
  })
})

describe('fillBlank: the answer stays on one line, for the api too', () => {
  it("joins the answer's lines with spaces at each line break of Python's splitlines()", () => {
    const text = '1. Ayer ____ al cine.\n'
    const at = text.indexOf('____')

    for (const lineBreak of ['\r', '\v', '\f', '\x1c', '\x1d', '\x1e', '\x85', ' ', ' ']) {
      expect(fillBlank(text, at, `fui${lineBreak}al`), JSON.stringify(lineBreak)).toBe(
        '1. Ayer fui al al cine.\n',
      )
    }
    expect(fillBlank(text, at, ' fui\r\n\r\nal ')).toBe('1. Ayer fui al al cine.\n')
  })
})
