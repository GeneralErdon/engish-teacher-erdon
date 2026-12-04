import type { Emphasis, Paragraph, PhrasingContent, Root } from 'mdast'
import { visit } from 'unist-util-visit'

/** As the api writes them under an exercise item: `✓`, or `✗ <expected>: <why>`. */
const VERDICT = /^[ \t]*([✓✗])/

/**
 * The note-taker's verdicts under exercise items: a line of a list item's paragraph that starts
 * with `✓` or `✗` becomes its own line, marked `data-verdict="right"` or `"wrong"`, the whole
 * line in it (formatting in the reason included).
 */
export function remarkVerdicts() {
  return (tree: Root) => {
    visit(tree, 'listItem', (item) => {
      for (const child of item.children) {
        if (child.type === 'paragraph') markVerdicts(child)
      }
    })
  }
}

function markVerdicts(paragraph: Paragraph) {
  const out: PhrasingContent[] = []
  /** The verdict line being gathered, until the line ends. */
  const line: { verdict: Emphasis | null; changed: boolean } = { verdict: null, changed: false }

  /** Text where the line is: in the verdict, or in the paragraph. */
  const put = (value: string) => {
    if (!value) return
    const into = line.verdict ? line.verdict.children : out
    const last = into.at(-1)
    if (last?.type === 'text') last.value += value
    else into.push({ type: 'text', value })
  }

  /** A new line starts with `line`: a verdict, or more of the paragraph. */
  const startLine = (text: string) => {
    const mark = VERDICT.exec(text)
    if (!mark) {
      put(`\n${text}`)
      return
    }
    line.changed = true
    out.push({ type: 'break' })
    const verdict: Emphasis = {
      type: 'emphasis',
      children: [],
      data: { hName: 'span', hProperties: { dataVerdict: mark[1] === '✓' ? 'right' : 'wrong' } },
    }
    out.push(verdict)
    line.verdict = verdict
    put(text.trimStart())
  }

  let lineStartsNext = false
  for (const node of paragraph.children) {
    if (node.type === 'break') {
      line.verdict = null
      lineStartsNext = true
      out.push(node)
      continue
    }
    if (node.type !== 'text') {
      if (lineStartsNext) lineStartsNext = false
      if (line.verdict) line.verdict.children.push(node)
      else out.push(node)
      continue
    }
    const [head = '', ...lines] = node.value.split('\n')
    if (lineStartsNext) {
      lineStartsNext = false
      // After a hard break: the break is already out, so a verdict only adds its own.
      if (VERDICT.test(head)) {
        out.pop()
        startLine(head)
      } else {
        put(head)
      }
    } else {
      put(head)
    }
    for (const next of lines) {
      line.verdict = null
      startLine(next)
    }
  }
  if (line.changed) paragraph.children = out
}
