import { createContext, useContext } from 'react'

/** What the links of the open note need: where it is, the library's notes, and a way to grow. */
export interface NoteLinks {
  /** The open note's path. */
  path: string
  /** Its folder (`''` at the root): relative links start there. */
  folder: string
  /** The library's notes (`.md` paths), or null while the tree is read: nothing resolves yet. */
  files: readonly string[] | null
  /** Create the note an unresolved `[[link]]` points at, and open it in editing mode. */
  create: (target: string) => void
}

export const NoteLinksContext = createContext<NoteLinks>({
  path: '',
  folder: '',
  files: null,
  create: () => undefined,
})

export const useNoteLinks = () => useContext(NoteLinksContext)

/** Ticking a task: where its list item starts in the note's body, and what it says. */
export interface TaskItem {
  start: number
  label: string
}

export const TaskItemContext = createContext<TaskItem | null>(null)

/** Toggles the task whose list item starts at `start` in the body; ignored while one saves. */
export const TaskToggleContext = createContext<{ toggle: (start: number) => void; busy: boolean }>({
  toggle: () => undefined,
  busy: false,
})

/** The segment decoded; a bare `%` (not valid percent-encoding) stays as it is. */
function decoded(segment: string): string {
  try {
    return decodeURIComponent(segment)
  } catch {
    return segment
  }
}

/**
 * The note a relative Markdown link points at (`../Weekly%20plan.md`, `<Gate numbers.md>`),
 * from the note's `folder`: its path and the heading after `#`. Null for anything else: an
 * absolute or root-relative URL, a file that is not a note, or a path that climbs out of the
 * learning folder.
 */
export function relativeNote(
  href: string,
  folder: string,
): { path: string; heading: string } | null {
  if (!href || /^[a-z][a-z\d+.-]*:/i.test(href) || href.startsWith('/') || href.startsWith('#')) {
    return null
  }
  const hashAt = href.indexOf('#')
  const pathPart = (hashAt === -1 ? href : href.slice(0, hashAt)).replace(/\?.*$/, '')
  const heading = hashAt === -1 ? '' : decoded(href.slice(hashAt + 1))
  // Decoded before it is split: an encoded slash (`..%2F`) is a slash, and cannot climb out.
  let whole: string
  try {
    whole = decodeURIComponent(pathPart)
  } catch {
    whole = pathPart.split('/').map(decoded).join('/')
  }
  const segments = whole.split('/')
  if (!segments.at(-1)?.toLowerCase().endsWith('.md')) return null
  const parts = folder ? folder.split('/') : []
  for (const segment of segments) {
    if (segment === '' || segment === '.') continue
    if (segment === '..') {
      if (parts.length === 0) return null
      parts.pop()
    } else {
      parts.push(segment)
    }
  }
  return { path: parts.join('/'), heading }
}

/** The answers being typed into an exercise's blanks, by item id, and how they are saved. */
export interface Answers {
  drafts: Readonly<Record<string, string>>
  setDraft: (itemId: string, value: string) => void
  /** Saves `value` in place of the item's blank; ignored while that item saves. */
  submit: (itemId: string, value: string) => void
  /** The items whose answer is being saved. */
  saving: ReadonlySet<string>
}

export const AnswersContext = createContext<Answers>({
  drafts: {},
  setDraft: () => undefined,
  submit: () => undefined,
  saving: new Set(),
})
