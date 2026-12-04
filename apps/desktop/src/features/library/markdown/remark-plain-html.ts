import type { Root } from 'mdast'
import { visit } from 'unist-util-visit'

/**
 * HTML written in a note shows as the text it is: never as markup (the spec: no raw HTML). Inline
 * tags become text where they stand; a block of HTML becomes a paragraph of text.
 */
export function remarkPlainHtml() {
  return (tree: Root) => {
    visit(tree, 'html', (node, index, parent) => {
      if (index === undefined || !parent) return
      const text = { type: 'text' as const, value: node.value }
      if (parent.type === 'root' || parent.type === 'blockquote' || parent.type === 'listItem') {
        parent.children.splice(index, 1, { type: 'paragraph', children: [text] })
      } else {
        parent.children.splice(index, 1, text)
      }
    })
  }
}
