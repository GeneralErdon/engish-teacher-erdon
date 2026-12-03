import type { Blockquote, Paragraph, PhrasingContent, Root } from 'mdast'
import { visit } from 'unist-util-visit'

/** Obsidian's callout types; any other renders as a note. */
export const CALLOUT_TYPES = new Set([
  'note',
  'abstract',
  'summary',
  'tldr',
  'info',
  'todo',
  'tip',
  'hint',
  'important',
  'success',
  'check',
  'done',
  'question',
  'help',
  'faq',
  'warning',
  'caution',
  'attention',
  'failure',
  'fail',
  'missing',
  'danger',
  'error',
  'bug',
  'example',
  'quote',
  'cite',
])

/** `[!type]`, then `-` (folded) or `+` (open, foldable), then the title, on the first line. */
const MARKER = /^\[!([^\]\s]+)\]([+-]?)[ \t]*/

/**
 * The first line of `paragraph` (its title, the marker taken off) and what follows it. A text
 * node holds both when no inline formatting separates them: "[!tip] Title\nBody".
 */
function splitFirstLine(children: PhrasingContent[]) {
  const title: PhrasingContent[] = []
  const rest: PhrasingContent[] = []
  let broken = false
  for (const child of children) {
    if (broken) {
      rest.push(child)
    } else if (child.type === 'break') {
      broken = true
    } else if (child.type === 'text' && child.value.includes('\n')) {
      const at = child.value.indexOf('\n')
      if (at > 0) title.push({ type: 'text', value: child.value.slice(0, at) })
      const after = child.value.slice(at + 1)
      if (after) rest.push({ type: 'text', value: after })
      broken = true
    } else {
      title.push(child)
    }
  }
  return { title, rest }
}

const capitalised = (word: string) => word.charAt(0).toUpperCase() + word.slice(1)

/**
 * Obsidian's callouts: a quote whose first line is `[!type] Title`. `[!type]-` folds into a
 * closed `<details>` and `[!type]+` an open one, its title the `<summary>`; any other is an
 * `<aside>` with its title. Both carry `data-callout` (the type, lowercase; `note` when Obsidian
 * has no such type). A callout without a title is titled by its type.
 */
export function remarkCallouts() {
  return (tree: Root) => {
    visit(tree, 'blockquote', (quote: Blockquote) => {
      const [first, ...blocks] = quote.children
      if (first?.type !== 'paragraph') return
      const [lead] = first.children
      if (lead?.type !== 'text') return
      const marker = MARKER.exec(lead.value)
      if (!marker) return
      const written = (marker[1] ?? '').toLowerCase()
      const type = CALLOUT_TYPES.has(written) ? written : 'note'
      const fold = marker[2] ?? ''
      const { title, rest } = splitFirstLine([
        { ...lead, value: lead.value.slice(marker[0].length) },
        ...first.children.slice(1),
      ])
      const titled = title.some((node) => node.type !== 'text' || node.value.trim() !== '')
      const heading: Paragraph = {
        type: 'paragraph',
        children: titled ? title : [{ type: 'text', value: capitalised(written) }],
        data: { hName: fold ? 'summary' : 'p', hProperties: { dataCalloutTitle: '' } },
      }
      const body: Paragraph[] = rest.length > 0 ? [{ type: 'paragraph', children: rest }] : []
      quote.children = [heading, ...body, ...blocks]
      quote.data = {
        hName: fold ? 'details' : 'aside',
        hProperties: { dataCallout: type, ...(fold === '+' ? { open: true } : {}) },
      }
    })
  }
}
