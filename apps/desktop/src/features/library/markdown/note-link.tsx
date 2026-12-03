import { Link } from '@tanstack/react-router'
import type { ComponentProps, ReactNode } from 'react'
import type { ExtraProps } from 'react-markdown'

import { openExternal } from '@/lib/open-external'

import { relativeNote, useNoteLinks } from './reading-context'
import { resolveWikilink } from './remark-wikilinks'

const LINK =
  'text-primary underline underline-offset-4 decoration-primary/40 hover:decoration-primary'
const EXTERNAL = /^(?:https?:\/\/|mailto:)/i

/** A link to a note of the library, at `heading` when there is one. */
function LibraryLink({
  path,
  heading,
  children,
}: {
  path: string
  heading: string
  children: ReactNode
}) {
  return (
    <Link
      to="/library/$"
      params={{ _splat: path }}
      {...(heading ? { hash: heading } : {})}
      className={LINK}
    >
      {children}
    </Link>
  )
}

/**
 * `[[target#heading|alias]]`: a link to the note it resolves to among the library's notes, or,
 * muted, a button that creates it (as Obsidian does). Plain text while the tree is read.
 */
function Wikilink({
  target,
  heading,
  children,
}: {
  target: string
  heading: string
  children: ReactNode
}) {
  const { path, files, create } = useNoteLinks()
  if (!target) {
    return (
      <LibraryLink path={path} heading={heading}>
        {children}
      </LibraryLink>
    )
  }
  if (files === null) return <span>{children}</span>
  const resolved = resolveWikilink(target, files)
  if (resolved) {
    return (
      <LibraryLink path={resolved} heading={heading}>
        {children}
      </LibraryLink>
    )
  }
  return (
    <button
      type="button"
      data-unresolved=""
      title={`Create ${target}`}
      onClick={() => {
        create(target)
      }}
      className="text-muted-foreground hover:text-foreground cursor-pointer underline decoration-dotted underline-offset-4"
    >
      {children}
    </button>
  )
}

/**
 * Every link of a note: `[[links]]` and relative `.md` links open notes in the app; http(s)
 * and mailto open outside it (the system browser); anything else is shown as its text.
 */
export function NoteLink({ href = '', children, ...props }: ComponentProps<'a'> & ExtraProps) {
  const { folder } = useNoteLinks()
  const data = props as Record<string, unknown>
  const wikilink = data['data-wikilink']
  if (typeof wikilink === 'string') {
    const heading = data['data-heading']
    return (
      <Wikilink target={wikilink} heading={typeof heading === 'string' ? heading : ''}>
        {children}
      </Wikilink>
    )
  }
  if (EXTERNAL.test(href)) {
    return (
      <a
        href={href}
        rel="noreferrer"
        onClick={(event) => {
          event.preventDefault()
          openExternal(href)
        }}
        className={LINK}
      >
        {children}
      </a>
    )
  }
  const note = relativeNote(href, folder)
  if (note) {
    return (
      <LibraryLink path={note.path} heading={note.heading}>
        {children}
      </LibraryLink>
    )
  }
  return <span>{children}</span>
}
