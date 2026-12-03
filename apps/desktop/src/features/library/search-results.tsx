import { useState, type KeyboardEvent, type Ref } from 'react'

import { LoadError } from '@/components/load-error'
import type { Schemas } from '@/lib/api/client'

import { findFolded } from './search-text'
import type { useLibrarySearch } from './use-library'

type Result = Schemas['SearchResult']

/** `text` with the part that matches `query` (accents and case aside) in a `<mark>`. */
function Marked({ text, query }: { text: string; query: string }) {
  const found = findFolded(text, query)
  if (!found) return text
  const [start, end] = found
  return (
    <>
      {text.slice(0, start)}
      <Mark>{text.slice(start, end)}</Mark>
      {text.slice(end)}
    </>
  )
}

const Mark = ({ children }: { children: string }) => (
  <mark className="bg-primary/20 text-foreground rounded-[2px]">{children}</mark>
)

const plural = (n: number) => `${String(n)} ${n === 1 ? 'note' : 'notes'}`

/**
 * What the search found, in place of the tree: a list of notes, name matches first, each with
 * its title (the part that matched marked), its path and up to two snippets of its text.
 * Up/Down move, Enter or a click opens one.
 */
export function SearchResults({
  search,
  onOpen,
  onLeave,
  listRef,
}: {
  search: ReturnType<typeof useLibrarySearch>
  onOpen: (path: string) => void
  /** Up from the first result: back to the search field. */
  onLeave: () => void
  listRef?: Ref<HTMLUListElement>
}) {
  const { wanted, settled, enough, results } = search
  // The active result, for the text it was chosen in: new results start from the first.
  const [active, setActive] = useState({ query: settled, index: 0 })

  if (!enough) {
    return <p className="text-muted-foreground px-2 text-sm">Type 2 letters or more to search.</p>
  }
  if (!results.data) {
    return results.isError ? (
      <LoadError error={results.error} onRetry={() => void results.refetch()} />
    ) : (
      <p role="status" className="text-muted-foreground px-2 text-sm">
        Searching…
      </p>
    )
  }
  const found = results.data.results
  // New text starts from the first result; fewer results (notes deleted) keep one active.
  const index = Math.min(active.query === settled ? active.index : 0, Math.max(0, found.length - 1))
  const optionId = (at: number) => `library-result-${String(at)}`

  const onKeyDown = (event: KeyboardEvent<HTMLUListElement>) => {
    const last = found.length - 1
    const move = (to: number) => {
      event.preventDefault()
      setActive({ query: settled, index: Math.max(0, Math.min(last, to)) })
    }
    switch (event.key) {
      case 'ArrowDown':
        move(index + 1)
        break
      case 'ArrowUp':
        if (index === 0) {
          event.preventDefault()
          onLeave()
        } else move(index - 1)
        break
      case 'Home':
        move(0)
        break
      case 'End':
        move(last)
        break
      case 'Enter': {
        const result = found[index]
        if (result) {
          event.preventDefault()
          onOpen(result.path)
        }
        break
      }
    }
  }

  return (
    <div className="flex flex-col gap-2">
      <p
        role="status"
        className={found.length > 0 ? 'sr-only' : 'text-muted-foreground px-2 text-sm break-words'}
      >
        {found.length > 0 ? `${plural(found.length)} found` : `No notes match “${wanted}”.`}
      </p>
      {found.length > 0 && (
        <ul
          ref={listRef}
          role="listbox"
          aria-label="Search results"
          tabIndex={0}
          aria-activedescendant={optionId(index)}
          onKeyDown={onKeyDown}
          className="focus-visible:ring-ring/60 flex flex-col gap-0.5 rounded-md outline-none focus-visible:ring-2"
        >
          {found.map((result: Result, at) => {
            // Found by its name: the title is marked, or the path when the title says otherwise.
            const markTitle = result.name_match && findFolded(result.title, settled) !== null
            const markPath = result.name_match && !markTitle
            const shownPath = result.path.replace(/\.md$/, '')
            return (
              <li
                key={result.path}
                id={optionId(at)}
                role="option"
                aria-selected={at === index}
                onClick={() => {
                  onOpen(result.path)
                }}
                className="hover:bg-accent/70 aria-selected:bg-accent/50 flex cursor-pointer flex-col gap-0.5 rounded-md px-2 py-1.5 text-sm"
              >
                <span className="font-medium break-words">
                  {markTitle ? <Marked text={result.title} query={settled} /> : result.title}
                </span>
                <span className="text-muted-foreground text-xs break-all">
                  {markPath ? <Marked text={shownPath} query={settled} /> : shownPath}
                </span>
                {result.snippets.map((snippet, n) => (
                  <span key={n} className="text-muted-foreground text-xs break-words">
                    {snippet.before}
                    <Mark>{snippet.match}</Mark>
                    {snippet.after}
                  </span>
                ))}
              </li>
            )
          })}
        </ul>
      )}
    </div>
  )
}
