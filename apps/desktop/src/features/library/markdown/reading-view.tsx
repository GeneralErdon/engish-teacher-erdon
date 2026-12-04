import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useLocation, useNavigate } from '@tanstack/react-router'
import type { ElementContent, Element as HastElement } from 'hast'
import type { Heading, Root } from 'mdast'
import { useContext, useEffect, useMemo, useRef, useState, type ComponentProps } from 'react'
import Markdown, { type Components, type ExtraProps } from 'react-markdown'
import rehypeSanitize from 'rehype-sanitize'
import remarkGfm from 'remark-gfm'

import { api, type Schemas } from '@/lib/api/client'
import { ApiError, errorMessage } from '@/lib/api/errors'
import { cn } from '@/lib/utils'

import { fillBlank, recordedBlanks } from '../exercises'
import { withMd } from '../names'
import { inOrder } from '../note-writes'
import { parentOf } from '../tree-model'
import { fileQuery, treeQuery } from '../use-library'
import { splitFrontMatter } from './front-matter'
import { NoteLink } from './note-link'
import { Properties } from './properties'
import {
  AnswersContext,
  NoteLinksContext,
  TaskItemContext,
  TaskToggleContext,
  type Answers,
  type NoteLinks,
} from './reading-context'
import { remarkBlanks } from './remark-blanks'
import { remarkCallouts } from './remark-callouts'
import { remarkPlainHtml } from './remark-plain-html'
import { remarkVerdicts } from './remark-verdicts'
import { remarkWikilinks } from './remark-wikilinks'
import { sanitizeSchema } from './sanitize-schema'

type LibraryFile = Schemas['LibraryFile']

/** What a task checkbox says when the note changed since it was read. */
const CHANGED = 'This note changed; try again.'

/**
 * A task's checkbox in the note's source: the list marker, then `[ ]` (a space or a tab) or
 * `[x]`, on the marker's line or on the next one.
 */
const TASK = /^[ \t]*(?:[-*+]|\d{1,9}[.)])(?:[ \t]+|[ \t]*\r?\n[ \t]*)\[([ \txX])\]/

/** The text of a hast node, its nested lists left out (a task's own words). */
function textOf(node: HastElement | ElementContent | undefined): string {
  if (!node) return ''
  if (node.type === 'text') return node.value
  if (node.type !== 'element' || node.tagName === 'ul' || node.tagName === 'ol') return ''
  // A picture shows as its description: it names what it stands for.
  if (node.tagName === 'img') {
    const { alt } = node.properties
    return typeof alt === 'string' ? alt : ''
  }
  return node.children.map(textOf).join('')
}

function headingText(node: Heading): string {
  const text = (child: Heading['children'][number]): string =>
    'value' in child ? child.value : 'children' in child ? child.children.map(text).join('') : ''
  return node.children.map(text).join('').trim()
}

/** A `# Heading` line as written: its text without the marks around it (the api's title). */
function headingSource(node: Heading, source: string): string {
  const start = node.position?.start.offset
  const end = node.position?.end.offset
  if (start === undefined || end === undefined) return ''
  return source
    .slice(start, end)
    .replace(/^#[ \t]+/, '')
    .replace(/[ \t]+#+[ \t]*$/, '')
    .trim()
}

/**
 * The note's first `# Heading`, when it says the title shown above it: not twice. The api takes
 * the title from the heading as written ("The *past* simple"), so both forms are compared.
 */
function remarkDropTitle(title: string) {
  return (tree: Root, file: { value: unknown }) => {
    const [first] = tree.children
    if (first?.type !== 'heading' || first.depth !== 1) return
    const wanted = title.trim()
    const source = typeof file.value === 'string' ? file.value : ''
    if (headingText(first) === wanted || headingSource(first, source) === wanted) {
      tree.children.shift()
    }
  }
}

/** A task list item: its checkbox learns where the item is in the source. */
function ListItem({ node, children, className }: ComponentProps<'li'> & ExtraProps) {
  const start = node?.position?.start.offset
  const task = typeof className === 'string' && className.includes('task-list-item')
  if (!task || start === undefined) return <li className={className}>{children}</li>
  return (
    <li className="flex items-baseline gap-2">
      <TaskItemContext.Provider value={{ start, label: textOf(node).trim() }}>
        {children}
      </TaskItemContext.Provider>
    </li>
  )
}

/** A task's checkbox: enabled, ticking writes `[x]` (or `[ ]`) at its item in the note. */
function TaskBox({ type, checked }: ComponentProps<'input'> & ExtraProps) {
  const item = useContext(TaskItemContext)
  const { toggle, busy } = useContext(TaskToggleContext)
  if (type !== 'checkbox' || !item) return null
  return (
    <input
      type="checkbox"
      checked={Boolean(checked)}
      aria-label={item.label || undefined}
      aria-disabled={busy || undefined}
      onChange={() => {
        if (!busy) toggle(item.start)
      }}
      className="accent-primary size-4 shrink-0 translate-y-0.5 cursor-pointer"
    />
  )
}

/**
 * An exercise item's blank, as a field: Enter, or leaving it, saves the answer in place of the
 * `____` (nothing when it is empty). What is typed is kept while the note is read again.
 */
function BlankField({ itemId, number }: { itemId: string; number: string }) {
  const { drafts, setDraft, submit, saving } = useContext(AnswersContext)
  const value = drafts[itemId] ?? ''
  const busy = saving.has(itemId)
  const save = () => {
    if (value.trim()) submit(itemId, value)
  }
  return (
    <input
      type="text"
      aria-label={`Answer to item ${number}`}
      aria-busy={busy || undefined}
      value={value}
      readOnly={busy}
      autoComplete="off"
      spellCheck={false}
      onChange={(event) => {
        setDraft(itemId, event.target.value)
      }}
      onKeyDown={(event) => {
        if (event.key !== 'Enter') return
        event.preventDefault()
        save()
      }}
      onBlur={save}
      className="border-input bg-background focus-visible:border-ring focus-visible:ring-ring/50 mx-0.5 inline-block h-7 w-36 max-w-full rounded-md border px-2 align-baseline text-sm outline-none focus-visible:ring-[3px]"
    />
  )
}

/**
 * A verdict line under an exercise item (`✓` reads "Right"; `✗ expected: why` is wrong), or an
 * item's blank.
 */
function Span({ node, children, ...props }: ComponentProps<'span'> & ExtraProps) {
  const data = props as Record<string, unknown>
  const item = data['data-item']
  if (typeof item === 'string') {
    return <BlankField itemId={item} number={String(data['data-number'])} />
  }
  const verdict = data['data-verdict']
  if (verdict === 'right') {
    return (
      <span data-verdict="right" className="text-success font-semibold">
        <span aria-hidden="true">✓ </span>Right
      </span>
    )
  }
  if (verdict === 'wrong') {
    return (
      <span data-verdict="wrong" className="text-destructive">
        <span aria-hidden="true">✗ </span>
        <span className="sr-only">Wrong. Expected </span>
        {textOf(node).replace(/^✗\s*/, '')}
      </span>
    )
  }
  return <span>{children}</span>
}

/** Callout inks by Obsidian's type groups. */
const INKS: Record<string, string> = {
  note: 'border-ink-blue bg-ink-blue/5',
  info: 'border-ink-blue bg-ink-blue/5',
  todo: 'border-ink-blue bg-ink-blue/5',
  abstract: 'border-ink-violet bg-ink-violet/5',
  summary: 'border-ink-violet bg-ink-violet/5',
  tldr: 'border-ink-violet bg-ink-violet/5',
  example: 'border-ink-violet bg-ink-violet/5',
  tip: 'border-ink-green bg-ink-green/5',
  hint: 'border-ink-green bg-ink-green/5',
  important: 'border-ink-green bg-ink-green/5',
  success: 'border-success bg-success/5',
  check: 'border-success bg-success/5',
  done: 'border-success bg-success/5',
  question: 'border-ink-ochre bg-ink-ochre/5',
  help: 'border-ink-ochre bg-ink-ochre/5',
  faq: 'border-ink-ochre bg-ink-ochre/5',
  warning: 'border-warning bg-warning/5',
  caution: 'border-warning bg-warning/5',
  attention: 'border-warning bg-warning/5',
  failure: 'border-ink-red bg-ink-red/5',
  fail: 'border-ink-red bg-ink-red/5',
  missing: 'border-ink-red bg-ink-red/5',
  danger: 'border-ink-red bg-ink-red/5',
  error: 'border-ink-red bg-ink-red/5',
  bug: 'border-ink-red bg-ink-red/5',
  quote: 'border-ink-black bg-ink-black/5',
  cite: 'border-ink-black bg-ink-black/5',
}

const CALLOUT = 'my-3 rounded-r-lg border-l-4 px-4 py-2 [&>*:last-child]:mb-0'
const inkOf = (props: object) => {
  const type = (props as Record<string, unknown>)['data-callout']
  return INKS[typeof type === 'string' ? type : 'note'] ?? INKS['note']
}

/** A component's props for its element: without react-markdown's `node`. */
function attributes<T extends ExtraProps>(props: T): Omit<T, 'node'> {
  const rest = { ...props }
  delete rest.node
  return rest
}

const COMPONENTS: Components = {
  a: NoteLink,
  li: ListItem,
  input: TaskBox,
  span: Span,
  details: (props) => <details {...attributes(props)} className={cn(CALLOUT, inkOf(props))} />,
  aside: (props) => <aside {...attributes(props)} className={cn(CALLOUT, inkOf(props))} />,
  summary: (props) => (
    <summary {...attributes(props)} className="cursor-pointer py-1 font-semibold select-none" />
  ),
  p: (props) => (
    <p
      {...attributes(props)}
      className={'data-callout-title' in props ? 'py-1 font-semibold' : undefined}
    />
  ),
  // Pictures are not loaded (a note may point anywhere): their description stands in.
  img: ({ alt }) => (alt ? <span className="text-muted-foreground italic">{alt}</span> : null),
}

/** Typography for the rendered note, in the Pasaporte look. */
const PROSE = cn(
  'text-[0.9375rem] leading-7 break-words',
  '[&_h1]:mt-6 [&_h1]:mb-3 [&_h1]:text-2xl [&_h1]:font-extrabold [&_h1]:tracking-tight',
  '[&_h2]:mt-6 [&_h2]:mb-2 [&_h2]:text-xl [&_h2]:font-bold [&_h2]:tracking-tight',
  '[&_h3]:mt-5 [&_h3]:mb-2 [&_h3]:text-lg [&_h3]:font-semibold',
  '[&_h4]:mt-4 [&_h4]:mb-1 [&_h4]:font-semibold [&_h5]:font-semibold [&_h6]:font-semibold',
  '[&_p]:my-3 [&_ul]:my-3 [&_ol]:my-3 [&_ul]:list-disc [&_ol]:list-decimal [&_ul]:pl-6 [&_ol]:pl-6',
  '[&_li]:my-1 [&_.contains-task-list]:list-none [&_.contains-task-list]:pl-1',
  '[&_blockquote]:border-border [&_blockquote]:text-muted-foreground [&_blockquote]:my-3 [&_blockquote]:border-l-4 [&_blockquote]:pl-4',
  '[&_code]:bg-muted [&_code]:rounded [&_code]:px-1 [&_code]:py-0.5 [&_code]:font-mono [&_code]:text-[0.85em]',
  '[&_pre]:bg-muted [&_pre]:my-3 [&_pre]:overflow-x-auto [&_pre]:rounded-lg [&_pre]:p-3 [&_pre_code]:bg-transparent [&_pre_code]:p-0',
  '[&_hr]:border-border [&_hr]:my-6',
  '[&_table]:my-3 [&_table]:block [&_table]:overflow-x-auto [&_th]:border [&_td]:border [&_th]:px-2 [&_td]:px-2 [&_th]:py-1 [&_td]:py-1 [&_th]:text-left',
  '[&_del]:text-muted-foreground',
)

/**
 * A note in reading mode: its properties, then its Markdown, rendered safely (no raw HTML, only
 * http(s), mailto and relative links), with Obsidian's callouts, `[[links]]`, task checkboxes
 * that can be ticked, and the note-taker's verdicts.
 */
export function ReadingView({ file }: { file: LibraryFile }) {
  const tree = useQuery(treeQuery)
  const queryClient = useQueryClient()
  const navigate = useNavigate()
  const hash = useLocation({ select: (location) => location.hash })
  const body = useRef<HTMLDivElement>(null)
  const [message, setMessage] = useState<string | null>(null)
  const [drafts, setDrafts] = useState<Record<string, string>>({})
  const [saving, setSaving] = useState<ReadonlySet<string>>(new Set())
  /** Saving now, read without waiting for a render: Enter then leaving the field saves once. */
  const inFlight = useRef(new Set<string>())
  const write = api.useMutation('put', '/v1/library/file')
  const answer = api.useMutation('put', '/v1/library/file')
  const create = api.useMutation('put', '/v1/library/file')
  const { body: markdown, bodyStart } = useMemo(() => splitFrontMatter(file.text), [file.text])
  const blanks = useMemo(() => recordedBlanks(file.text, file.items), [file.text, file.items])
  const files = useMemo(
    () =>
      tree.data
        ? tree.data.entries.filter((entry) => entry.kind === 'file').map((entry) => entry.path)
        : null,
    [tree.data],
  )

  // `[[note#heading]]`: once the note shows, its heading scrolls into view (found by its text:
  // the sanitiser prefixes ids).
  useEffect(() => {
    if (!hash || !body.current) return
    let wanted = hash
    try {
      wanted = decodeURIComponent(hash)
    } catch {
      // A bare "%": the heading as written.
    }
    const key = wanted.trim().toLowerCase()
    const heading = [...body.current.querySelectorAll('h1, h2, h3, h4, h5, h6')].find(
      (element) => element.textContent.trim().toLowerCase() === key,
    )
    heading?.scrollIntoView({ block: 'start' })
  }, [hash, markdown])

  const toggle = (start: number) => {
    const from = bodyStart + start
    const task = TASK.exec(file.text.slice(from))
    if (!task) return
    const at = from + task[0].length - 2
    const ticked = /[xX]/.test(file.text.charAt(at))
    const text = `${file.text.slice(0, at)}${ticked ? ' ' : 'x'}${file.text.slice(at + 1)}`
    write.mutate(
      { body: { path: file.path, text, version: file.version } },
      {
        onSuccess: (saved) => {
          // A read that started before this write must not put the older note back.
          void queryClient.cancelQueries({ queryKey: fileQuery(file.path).queryKey }).then(() => {
            queryClient.setQueryData(fileQuery(file.path).queryKey, saved)
            setMessage(null)
          })
        },
        onError: (error) => {
          if (error instanceof ApiError && error.status === 409) {
            setMessage(CHANGED)
            void queryClient.invalidateQueries({ queryKey: fileQuery(file.path).queryKey })
          } else {
            setMessage(errorMessage(error))
          }
        },
      },
    )
  }

  const fileKey = fileQuery(file.path).queryKey
  // Leaving the note (Back, another page) with an answer still in its field saves it.
  const unsaved = useRef<{ drafts: Record<string, string>; submit: Answers['submit'] }>({
    drafts: {},
    submit: () => undefined,
  })
  useEffect(
    () => () => {
      const { drafts: left, submit } = unsaved.current
      for (const [itemId, value] of Object.entries(left)) {
        if (value.trim()) submit(itemId, value)
      }
    },
    [],
  )

  const answers: Answers = {
    drafts,
    saving,
    setDraft: (itemId, value) => {
      setDrafts((current) => ({ ...current, [itemId]: value }))
    },
    submit: (itemId, value) => {
      if (inFlight.current.has(itemId)) return
      inFlight.current.add(itemId)
      setSaving(new Set(inFlight.current))
      const save = async () => {
        try {
          // The note as the last write left it: a blank's place moves when one before it is filled.
          const latest = queryClient.getQueryData<LibraryFile>(fileKey) ?? file
          const spot = recordedBlanks(latest.text, latest.items).find((it) => it.itemId === itemId)
          // Answered meanwhile (elsewhere): nothing to fill.
          if (!spot) return
          const saved = await answer.mutateAsync({
            body: {
              path: latest.path,
              text: fillBlank(latest.text, spot.offset, value),
              version: latest.version,
            },
          })
          // A read that started before this save must not put the older note back.
          await queryClient.cancelQueries({ queryKey: fileKey })
          queryClient.setQueryData(fileKey, saved)
          setMessage(null)
          setDrafts((current) => {
            const rest = { ...current }
            // eslint-disable-next-line @typescript-eslint/no-dynamic-delete -- keyed by item id
            delete rest[itemId]
            return rest
          })
        } catch (error) {
          if (error instanceof ApiError && error.status === 409) {
            setMessage(CHANGED)
            await queryClient.invalidateQueries({ queryKey: fileKey })
          } else {
            setMessage(errorMessage(error))
          }
        } finally {
          inFlight.current.delete(itemId)
          setSaving(new Set(inFlight.current))
        }
      }
      void inOrder(file.path, save)
    },
  }

  useEffect(() => {
    unsaved.current = { drafts, submit: answers.submit }
  })

  const links: NoteLinks = {
    path: file.path,
    folder: parentOf(file.path),
    files,
    create: (target) => {
      const path = withMd(target)
      const open = () => {
        void queryClient.invalidateQueries({ queryKey: treeQuery.queryKey })
        void navigate({ to: '/library/$', params: { _splat: path }, search: { mode: 'edit' } })
      }
      create.mutate(
        { body: { path, text: '', version: null } },
        {
          onSuccess: open,
          // Made meanwhile (the tree was behind): open it as it is.
          onError: (error) => {
            if (error instanceof ApiError && error.status === 409) open()
            else setMessage(errorMessage(error))
          },
        },
      )
    },
  }

  return (
    <div className="flex flex-col gap-4">
      <Properties properties={file.properties} error={file.properties_error} />
      {message && (
        <p role="alert" className="text-destructive text-sm">
          {message}
        </p>
      )}
      <NoteLinksContext.Provider value={links}>
        <AnswersContext.Provider value={answers}>
          <TaskToggleContext.Provider value={{ toggle, busy: write.isPending }}>
            <div ref={body} className={PROSE}>
              <Markdown
                remarkPlugins={[
                  remarkGfm,
                  remarkPlainHtml,
                  [remarkDropTitle, file.title],
                  [remarkBlanks, { blanks, bodyStart, source: file.text }],
                  remarkCallouts,
                  remarkVerdicts,
                  remarkWikilinks,
                ]}
                rehypePlugins={[[rehypeSanitize, sanitizeSchema]]}
                components={COMPONENTS}
              >
                {markdown}
              </Markdown>
            </div>
          </TaskToggleContext.Provider>
        </AnswersContext.Provider>
      </NoteLinksContext.Provider>
    </div>
  )
}
