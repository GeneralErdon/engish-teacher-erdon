import type { PhrasingContent, Root, Text } from 'mdast'
import { SKIP, visit } from 'unist-util-visit'

/** Names compared as Obsidian does: without regard to case (an accented capital included). */
const key = (name: string) => name.normalize('NFC').toLowerCase()

/**
 * The note `[[target]]` points at, among the library's `files` (paths of `.md` notes): by its
 * name without `.md` (`[[Airport phrases]]`), or by the end of its path (`[[Travel/Airport
 * phrases]]`), case aside. When several notes match, the shortest path wins; none gives null.
 */
export function resolveWikilink(target: string, files: readonly string[]): string | null {
  const wanted = key(target.trim().replace(/\.md$/i, ''))
  if (!wanted) return null
  let found: string | null = null
  for (const file of files) {
    if (!file.endsWith('.md')) continue
    const name = key(file.slice(0, -'.md'.length))
    if (name !== wanted && !name.endsWith(`/${wanted}`)) continue
    if (found === null || file.length < found.length) found = file
  }
  return found
}

/** `[[target#heading|alias]]`, the heading and the alias optional. */
const WIKILINK = /\[\[([^[\]\n]+?)\]\]/g

/** The parts of a wikilink's inside: what it points at, the heading, and the text shown. */
export function parseWikilink(inside: string): { target: string; heading: string; text: string } {
  const bar = inside.indexOf('|')
  const link = bar === -1 ? inside : inside.slice(0, bar)
  const alias = bar === -1 ? '' : inside.slice(bar + 1).trim()
  const hash = link.indexOf('#')
  const target = (hash === -1 ? link : link.slice(0, hash)).trim()
  const heading = hash === -1 ? '' : link.slice(hash + 1).trim()
  const shown = heading ? (target ? `${target} > ${heading}` : heading) : target
  return { target, heading, text: alias || shown }
}

/**
 * `[[links]]` in the text become links marked `data-wikilink` (with `data-heading`), resolved
 * when they render, against the library's notes. Code and the text of other links are left as
 * they are.
 */
export function remarkWikilinks() {
  return (tree: Root) => {
    // The text of a link, at any depth (`[*see [[x]]*](url)`): a link inside a link is not one.
    const inLinks = new Set<Text>()
    visit(tree, (node) => {
      if (node.type !== 'link' && node.type !== 'linkReference') return
      visit(node, 'text', (text: Text) => {
        inLinks.add(text)
      })
    })
    visit(tree, 'text', (node: Text, index, parent) => {
      if (index === undefined || !parent || inLinks.has(node)) return
      const parts: PhrasingContent[] = []
      let last = 0
      for (const match of node.value.matchAll(WIKILINK)) {
        const { target, heading, text } = parseWikilink(match[1] ?? '')
        if (!target && !heading) continue
        if (match.index > last)
          parts.push({ type: 'text', value: node.value.slice(last, match.index) })
        parts.push({
          type: 'link',
          url: '',
          children: [{ type: 'text', value: text }],
          data: { hProperties: { dataWikilink: target, dataHeading: heading } },
        })
        last = match.index + match[0].length
      }
      if (parts.length === 0) return
      if (last < node.value.length) parts.push({ type: 'text', value: node.value.slice(last) })
      parent.children.splice(index, 1, ...parts)
      return [SKIP, index + parts.length]
    })
  }
}
