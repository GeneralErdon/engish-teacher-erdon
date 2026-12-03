import { ArrowUp, ChevronRight, Folder, FolderSearch } from 'lucide-react'
import { useRef, useState } from 'react'

import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog'
import { Skeleton } from '@/components/ui/skeleton'
import { fetchClient, type Schemas } from '@/lib/api/client'
import { ApiError, errorMessage } from '@/lib/api/errors'

type FolderListing = Schemas['FolderListing']

/** A folder inside `parent` (`/` at the root). */
const inside = (parent: string, name: string) =>
  parent.endsWith('/') ? `${parent}${name}` : `${parent}/${name}`

/** The folders above `path`, root first, each with its own path; then `path` itself. */
function crumbsOf(path: string) {
  const names = path.split('/').filter(Boolean)
  return names.map((name, index) => ({ name, path: `/${names.slice(0, index + 1).join('/')}` }))
}

/**
 * "Browse…": the folders of the computer that runs the api (the ones it can write), from the
 * field's folder. Folder names only; nothing is saved until the learner saves the field.
 */
export function FolderBrowserDialog({
  start,
  onPick,
}: {
  /** Where browsing starts: the field's text (blank: the folder in use). */
  start: string
  onPick: (path: string) => void
}) {
  const [open, setOpen] = useState(false)
  const [listing, setListing] = useState<FolderListing | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [loading, setLoading] = useState(false)
  /** The latest request: an older answer arriving late is dropped. */
  const latest = useRef(0)
  /** The folder chosen: handed over once the dialog has closed, so focus can go to the field. */
  const picked = useRef<string | null>(null)

  /** Lists `path` (none: the api's starting point); a start it cannot list falls back to that. */
  const go = async (path: string | undefined, { start: fromStart = false } = {}) => {
    const request = ++latest.current
    setLoading(true)
    try {
      const { data } = await fetchClient.GET('/v1/notebook/folders', {
        params: { query: path === undefined ? {} : { path } },
      })
      if (request !== latest.current || !data) return
      setListing(data)
      // A start that could not be listed keeps saying why; any other listing clears it.
      if (!fromStart || path !== undefined) setNotice(null)
    } catch (error) {
      if (request !== latest.current) return
      setNotice(errorMessage(error))
      if (fromStart && path !== undefined && error instanceof ApiError && error.status === 422) {
        void go(undefined, { start: true })
      }
    } finally {
      if (request === latest.current) setLoading(false)
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        setOpen(next)
        if (!next) return
        picked.current = null
        setListing(null)
        setNotice(null)
        const from = start.trim()
        void go(from === '' ? undefined : from, { start: true })
      }}
    >
      <DialogTrigger asChild>
        <Button type="button" variant="outline">
          <FolderSearch aria-hidden="true" />
          Browse…
        </Button>
      </DialogTrigger>
      <DialogContent
        onCloseAutoFocus={(event) => {
          const path = picked.current
          if (path === null) return
          picked.current = null
          event.preventDefault() // focus goes where the folder is used: the field
          onPick(path)
        }}
      >
        <DialogTitle>Folders on the computer that runs the api</DialogTitle>
        <DialogDescription>
          Only folders are listed. Choose one, then save to use it.
        </DialogDescription>

        {listing && (
          <nav aria-label="Breadcrumb">
            <ol className="text-muted-foreground flex flex-wrap items-center gap-1 font-mono text-xs">
              {listing.path === '/' ? (
                <li aria-current="location" className="text-foreground">
                  /
                </li>
              ) : (
                <>
                  <li>
                    <button
                      type="button"
                      aria-label="The computer's root folder"
                      className="hover:text-foreground rounded px-1 underline-offset-4 hover:underline"
                      onClick={() => void go('/')}
                    >
                      /
                    </button>
                  </li>
                  {crumbsOf(listing.path).map((crumb, index, all) => (
                    <li key={crumb.path} className="flex items-center gap-1">
                      {index > 0 && <ChevronRight aria-hidden="true" className="size-3" />}
                      {index === all.length - 1 ? (
                        <span aria-current="location" className="text-foreground break-all">
                          {crumb.name}
                        </span>
                      ) : (
                        <button
                          type="button"
                          className="hover:text-foreground rounded px-1 break-all underline-offset-4 hover:underline"
                          onClick={() => void go(crumb.path)}
                        >
                          {crumb.name}
                        </button>
                      )}
                    </li>
                  ))}
                </>
              )}
            </ol>
          </nav>
        )}

        {notice && (
          <p role="alert" className="text-destructive text-sm break-words">
            {notice}
          </p>
        )}

        {listing ? (
          listing.folders.length > 0 ? (
            <ul
              aria-label="Folders"
              className="flex max-h-72 flex-col overflow-y-auto rounded-lg border p-1"
            >
              {listing.folders.map((name) => (
                <li key={name}>
                  <button
                    type="button"
                    className="hover:bg-accent flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm break-all"
                    onClick={() => void go(inside(listing.path, name))}
                  >
                    <Folder aria-hidden="true" className="text-muted-foreground size-4 shrink-0" />
                    {name}
                  </button>
                </li>
              ))}
            </ul>
          ) : (
            <p className="text-muted-foreground text-sm">No folders here.</p>
          )
        ) : (
          loading && <Skeleton aria-label="Loading" className="h-40 rounded-lg" />
        )}

        <div className="flex flex-wrap justify-between gap-2">
          <Button
            type="button"
            variant="ghost"
            disabled={!listing?.parent}
            onClick={() => {
              if (listing?.parent) void go(listing.parent)
            }}
          >
            <ArrowUp aria-hidden="true" />
            Up
          </Button>
          <Button
            type="button"
            disabled={listing === null}
            onClick={() => {
              if (!listing) return
              picked.current = listing.path
              setOpen(false)
            }}
          >
            Use this folder
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  )
}
