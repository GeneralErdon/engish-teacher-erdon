import type { PhrasingContent, Root } from 'mdast'
import { SKIP, visit } from 'unist-util-visit'

import type { BlankSpot } from '../exercises'

const BLANK = '____'

/** Where each `____` of `text` starts, after `from`, without overlaps. */
function blanksIn(text: string, from = 0): number[] {
  const found: number[] = []
  for (let at = text.indexOf(BLANK, from); at !== -1; at = text.indexOf(BLANK, at + BLANK.length)) {
    found.push(at)
  }
  return found
}

/**
 * The blanks the learner can fill become fields: a `____` in the text whose place in the note
 * (`bodyStart` plus the node's UTF-16 position) is one of `blanks`. Other underscores stay text.
 * The source decides where a blank is: a text node's value may differ from it (escapes).
 */
export function remarkBlanks({
  blanks,
  bodyStart,
  source,
}: {
  blanks: readonly BlankSpot[]
  bodyStart: number
  source: string
}) {
  const byOffset = new Map(blanks.map((spot) => [spot.offset, spot]))
  const field = (spot: BlankSpot): PhrasingContent => ({
    type: 'emphasis',
    children: [{ type: 'text', value: BLANK }],
    data: { hName: 'span', hProperties: { dataItem: spot.itemId, dataNumber: spot.number } },
  })
  return (tree: Root) => {
    if (byOffset.size === 0) return
    // `1. ____` alone reads as a rule inside the item: it is the item's blank.
    visit(tree, 'thematicBreak', (node, index, parent) => {
      const start = node.position?.start.offset
      const end = node.position?.end.offset
      if (index === undefined || !parent || start === undefined || end === undefined) return
      const from = bodyStart + start
      const at = source.slice(from, bodyStart + end).indexOf(BLANK)
      const spot = at === -1 ? undefined : byOffset.get(from + at)
      if (!spot) return
      parent.children.splice(index, 1, { type: 'paragraph', children: [field(spot)] })
    })
    visit(tree, 'text', (node, index, parent) => {
      const start = node.position?.start.offset
      const end = node.position?.end.offset
      if (index === undefined || !parent || start === undefined || end === undefined) return
      const from = bodyStart + start
      const inSource = blanksIn(source.slice(from, bodyStart + end)).map((at) => from + at)
      const inValue = blanksIn(node.value)
      if (inSource.length !== inValue.length || !inSource.some((at) => byOffset.has(at))) return
      const parts: PhrasingContent[] = []
      let last = 0
      inSource.forEach((at, k) => {
        const spot = byOffset.get(at)
        const local = inValue[k]
        if (!spot || local === undefined) return
        if (local > last) parts.push({ type: 'text', value: node.value.slice(last, local) })
        parts.push(field(spot))
        last = local + BLANK.length
      })
      if (last < node.value.length) parts.push({ type: 'text', value: node.value.slice(last) })
      parent.children.splice(index, 1, ...parts)
      return [SKIP, index + parts.length]
    })
  }
}
