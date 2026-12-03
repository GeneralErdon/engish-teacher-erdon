import type { Schemas } from '@/lib/api/client'

import { bare, linesOf } from './markdown/front-matter'

/** A line without its `\r\n` (the api's `rstrip("\r\n")`: other breaks stay). */
const withoutCrLf = (line: string) => line.replace(/[\r\n]+$/, '')

type ExerciseItemView = Schemas['ExerciseItemView']

/** As the api writes a blank in an exercise prompt. */
const BLANK = '____'

/** Where an exercise item's blank is in the note: an answer goes there. */
export interface BlankSpot {
  itemId: string
  set: number
  number: number
  /** Where its `____` starts in the whole text (front matter included), in UTF-16 units. */
  offset: number
}

/** Item `number`'s line in `## Set <set>` (the api's `_item_line`): where it starts, and its text. */
function itemLine(lines: readonly string[], set: number, number: number) {
  let inSet = false
  let start = 0
  for (const line of lines) {
    if (line.startsWith('## ')) {
      const heading = withoutCrLf(line)
      inSet = heading === `## Set ${String(set)}` || heading.startsWith(`## Set ${String(set)} `)
    } else if (inSet && line.startsWith(`${String(number)}. `)) {
      return { start, text: withoutCrLf(line) }
    }
    start += line.length
  }
  return null
}

/** Where `____` is in `line`, when it is there exactly once. */
function onlyBlank(line: string): number | null {
  const first = line.indexOf(BLANK)
  if (first === -1 || line.includes(BLANK, first + BLANK.length)) return null
  return first
}

/**
 * The blanks the learner can fill: the recorded items without a verdict whose line, in its
 * set, still holds exactly one `____`. Blanks the note-taker has no record of are only text.
 */
export function recordedBlanks(text: string, items: readonly ExerciseItemView[]): BlankSpot[] {
  const lines = linesOf(text)
  const spots: BlankSpot[] = []
  for (const item of items) {
    if (item.verdict !== null) continue
    const line = itemLine(lines, item.set, item.number)
    const at = line ? onlyBlank(line.text) : null
    if (line && at !== null) {
      spots.push({ itemId: item.id, set: item.set, number: item.number, offset: line.start + at })
    }
  }
  return spots
}

/**
 * `text` with `answer` in place of the `____` at `offset`: trimmed, and on one line (the item
 * stays one line). Unchanged when no blank is there.
 */
export function fillBlank(text: string, offset: number, answer: string): string {
  if (!text.startsWith(BLANK, offset)) return text
  const oneLine = linesOf(answer)
    .map((line) => bare(line).trim())
    .filter(Boolean)
    .join(' ')
  return `${text.slice(0, offset)}${oneLine}${text.slice(offset + BLANK.length)}`
}
