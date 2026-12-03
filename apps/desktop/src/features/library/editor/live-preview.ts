import { syntaxTree } from '@codemirror/language'
import type { EditorState, Extension, Range } from '@codemirror/state'
import {
  Decoration,
  ViewPlugin,
  WidgetType,
  type DecorationSet,
  type EditorView,
  type ViewUpdate,
} from '@codemirror/view'

/** A task's `[ ]` or `[x]`, drawn as a checkbox that ticks it in the text. */
class TaskBox extends WidgetType {
  readonly checked: boolean

  constructor(checked: boolean) {
    super()
    this.checked = checked
  }

  override eq(other: TaskBox) {
    return other.checked === this.checked
  }

  override toDOM(view: EditorView) {
    const box = document.createElement('input')
    box.type = 'checkbox'
    box.checked = this.checked
    box.className = 'cm-task-box'
    box.setAttribute('aria-label', this.checked ? 'Done' : 'To do')
    box.addEventListener('mousedown', (event) => {
      event.preventDefault() // the editor keeps its selection and focus
    })
    box.addEventListener('click', (event) => {
      event.preventDefault()
      // The marker's place now (the text before it may have changed since it was drawn).
      const at = view.posAtDOM(box)
      const mark = view.state.doc.sliceString(at, at + 3)
      if (!/^\[[ xX]\]$/.test(mark)) return
      view.dispatch({
        changes: { from: at + 1, to: at + 2, insert: mark[1] === ' ' ? 'x' : ' ' },
        userEvent: 'input.toggle',
      })
    })
    return box
  }
}

/** A horizontal rule, drawn as a line in place of its marks. */
class Rule extends WidgetType {
  override eq() {
    return true
  }

  override toDOM() {
    const rule = document.createElement('hr')
    rule.className = 'cm-rule'
    return rule
  }
}

const hidden = Decoration.replace({})
const link = Decoration.mark({ class: 'cm-link' })
const quoteMark = Decoration.mark({ class: 'cm-quote-mark' })
const calloutMark = Decoration.mark({ class: 'cm-quote-mark' })
const frontMatterLine = Decoration.line({ class: 'cm-front-matter' })
const headingLine = (level: number) => Decoration.line({ class: `cm-heading-${String(level)}` })

/** `[[target]]`, as Obsidian writes a link to a note. */
const WIKILINK = /\[\[[^[\]\n]+\]\]/g
/** `[!type]` and its fold sign, at the start of a callout's first line. */
const CALLOUT = /^(\s*>\s*)(\[![^\]\s]+\][+-]?)/

/** The front matter's last line (from 1), or 0: a first line `---` closed by another. */
function frontMatterEnd(state: EditorState): number {
  const doc = state.doc
  if (doc.lines < 2 || doc.line(1).text !== '---') return 0
  for (let number = 2; number <= doc.lines; number += 1) {
    if (doc.line(number).text === '---') return number
  }
  return 0
}

/** The lines a selection range touches: they show as typed. */
function activeLines(state: EditorState): Set<number> {
  const lines = new Set<number>()
  for (const range of state.selection.ranges) {
    const last = state.doc.lineAt(range.to).number
    for (let number = state.doc.lineAt(range.from).number; number <= last; number += 1) {
      lines.add(number)
    }
  }
  return lines
}

function build(view: EditorView): DecorationSet {
  const { state } = view
  const doc = state.doc
  const active = activeLines(state)
  const lastFrontMatterLine = frontMatterEnd(state)
  const frontMatterTo = lastFrontMatterLine > 0 ? doc.line(lastFrontMatterLine).to : -1
  const ranges: Range<Decoration>[] = []
  const replaced: [number, number][] = []

  const onActiveLine = (at: number) => active.has(doc.lineAt(at).number)
  /** A selection is on one of the lines from `from` to `to`. */
  const touchesActive = (from: number, to: number) => {
    const last = doc.lineAt(to).number
    for (let number = doc.lineAt(from).number; number <= last; number += 1) {
      if (active.has(number)) return true
    }
    return false
  }
  const hide = (from: number, to: number) => {
    if (from >= to || replaced.some(([a, b]) => from < b && a < to)) return
    replaced.push([from, to])
    ranges.push(hidden.range(from, to))
  }
  const replace = (decoration: Decoration, from: number, to: number) => {
    if (from >= to || replaced.some(([a, b]) => from < b && a < to)) return
    replaced.push([from, to])
    ranges.push(decoration.range(from, to))
  }

  for (let number = 1; number <= lastFrontMatterLine; number += 1) {
    ranges.push(frontMatterLine.range(doc.line(number).from))
  }

  for (const { from, to } of view.visibleRanges) {
    syntaxTree(state).iterate({
      from,
      to,
      enter: (node) => {
        // The front matter is YAML, not Markdown: nothing in it is drawn.
        if (node.from <= frontMatterTo && node.name !== 'Document') return false
        if (node.name === 'Document') return undefined
        if (onActiveLine(node.from)) {
          // A container (a quote, a list) may run past the active line: look inside it.
          return doc.lineAt(node.to).number === doc.lineAt(node.from).number ? false : undefined
        }
        const heading = /^ATXHeading(\d)$/.exec(node.name)
        if (heading) {
          ranges.push(headingLine(Number(heading[1])).range(doc.lineAt(node.from).from))
          return undefined
        }
        switch (node.name) {
          case 'HeaderMark': {
            if (!node.node.parent?.name.startsWith('ATXHeading')) return undefined
            const space = doc.sliceString(node.to, node.to + 1) === ' ' ? 1 : 0
            hide(node.from, node.to + space)
            return undefined
          }
          case 'EmphasisMark':
          case 'StrikethroughMark':
            hide(node.from, node.to)
            return undefined
          case 'CodeMark':
            // Inline code only: code blocks stay as source.
            if (node.node.parent?.name === 'InlineCode') hide(node.from, node.to)
            return undefined
          case 'Link': {
            // A link with its address only: `[text]` alone (a callout's `[!tip]`, `[[x]]`'s
            // inside, "[a/an]") is text, as reading mode shows it.
            const [open, close] = node.node.getChildren('LinkMark')
            if (!open || !close || !node.node.getChild('URL')) return undefined
            if (doc.sliceString(open.from, open.to) !== '[') return undefined
            // Wrapped onto the line being edited: all of it shows as typed.
            if (touchesActive(node.from, node.to)) return undefined
            hide(node.from, open.to)
            hide(close.from, node.to)
            ranges.push(link.range(open.to, close.from))
            // Its text may hold emphasis or code: their marks go too.
            return undefined
          }
          case 'TaskMarker': {
            const checked = doc.sliceString(node.from + 1, node.from + 2) !== ' '
            replace(Decoration.replace({ widget: new TaskBox(checked) }), node.from, node.to)
            return undefined
          }
          case 'HorizontalRule':
            replace(Decoration.replace({ widget: new Rule() }), node.from, node.to)
            return undefined
          case 'QuoteMark':
            ranges.push(quoteMark.range(node.from, node.to))
            return undefined
          case 'Table':
            // Tables stay as source (the spec).
            return false
          case 'InlineCode':
          case 'FencedCode':
          case 'CodeBlock':
            // Their text is code: no `[[link]]` in it, and only inline code's marks go.
            return node.name === 'InlineCode' ? undefined : false
          default:
            return undefined
        }
      },
    })

    // `[[links]]` and callout marks, line by line: the Markdown grammar knows neither.
    for (let at = from; at <= to;) {
      const line = doc.lineAt(at)
      if (!active.has(line.number) && line.number > lastFrontMatterLine) {
        for (const match of line.text.matchAll(WIKILINK)) {
          const start = line.from + match.index
          const end = start + match[0].length
          const inside = syntaxTree(state).resolveInner(start + 2, 1)
          if (inside.name.includes('Code')) continue
          hide(start, start + 2)
          hide(end - 2, end)
          ranges.push(link.range(start + 2, end - 2))
        }
        const callout = CALLOUT.exec(line.text)
        if (callout) {
          const start = line.from + (callout[1] ?? '').length
          ranges.push(calloutMark.range(start, start + (callout[2] ?? '').length))
        }
      }
      at = line.to + 1
    }
  }
  return Decoration.set(ranges, true)
}

/**
 * Obsidian's live preview: Markdown drawn as it reads (headings sized, marks hidden, links as
 * links, tasks as checkboxes, rules as lines, quote marks dimmed) on every line but those the
 * selection is on, which show as typed. The front matter stays raw YAML, muted.
 */
export function livePreview(): Extension {
  return ViewPlugin.fromClass(
    class {
      decorations: DecorationSet

      constructor(view: EditorView) {
        this.decorations = build(view)
      }

      update(update: ViewUpdate) {
        if (
          update.docChanged ||
          update.selectionSet ||
          update.viewportChanged ||
          syntaxTree(update.startState) !== syntaxTree(update.state)
        ) {
          this.decorations = build(update.view)
        }
      }
    },
    { decorations: (plugin) => plugin.decorations },
  )
}
