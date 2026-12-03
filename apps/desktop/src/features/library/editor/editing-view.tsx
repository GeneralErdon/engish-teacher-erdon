import { useBlocker, useNavigate } from '@tanstack/react-router'
import { AlertDialog as AlertDialogPrimitive } from 'radix-ui'
import { Suspense, lazy, useEffect, useRef, useState } from 'react'

import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import type { Schemas } from '@/lib/api/client'

import { registerFlush } from '../note-writes'
import { ConflictBanner } from './conflict-banner'
import type { EditorHandle } from './markdown-editor'
import { SaveStatus } from './save-status'
import { useAutosave } from './use-autosave'

type LibraryFile = Schemas['LibraryFile']

// CodeMirror is loaded with editing mode, in a chunk of its own.
const MarkdownEditor = lazy(() => import('./markdown-editor'))

/** "Leave without saving?": the last changes could not be saved, and the learner is leaving. */
function LeaveQuestion({ onAnswer }: { onAnswer: ((leave: boolean) => void) | null }) {
  return (
    <AlertDialogPrimitive.Root
      open={onAnswer !== null}
      onOpenChange={(open) => {
        if (!open) onAnswer?.(false)
      }}
    >
      <AlertDialogPrimitive.Portal>
        <AlertDialogPrimitive.Overlay className="fixed inset-0 z-40 bg-black/45" />
        <AlertDialogPrimitive.Content className="bg-card text-card-foreground fixed top-1/2 left-1/2 z-50 flex w-[calc(100vw-2rem)] max-w-md -translate-x-1/2 -translate-y-1/2 flex-col gap-4 rounded-xl border p-6 shadow-lg outline-none">
          <AlertDialogPrimitive.Title className="font-display text-lg font-semibold">
            Leave without saving?
          </AlertDialogPrimitive.Title>
          <AlertDialogPrimitive.Description className="text-muted-foreground text-sm">
            Your last changes to this note could not be saved. If you leave, they are lost.
          </AlertDialogPrimitive.Description>
          <div className="flex justify-end gap-2">
            <AlertDialogPrimitive.Cancel asChild>
              <Button variant="outline">Stay</Button>
            </AlertDialogPrimitive.Cancel>
            <AlertDialogPrimitive.Action asChild>
              <Button
                variant="destructive"
                onClick={() => {
                  onAnswer?.(true)
                }}
              >
                Leave
              </Button>
            </AlertDialogPrimitive.Action>
          </div>
        </AlertDialogPrimitive.Content>
      </AlertDialogPrimitive.Portal>
    </AlertDialogPrimitive.Root>
  )
}

/**
 * A note in editing mode: the editor, what saving is doing, and the conflict banner. The note
 * saves on its own, and at once when the learner leaves it (another note, reading mode, another
 * page), hides the window or presses Ctrl/Cmd+S; when that save fails, leaving asks first.
 */
export function EditingView({ file }: { file: LibraryFile }) {
  const navigate = useNavigate()
  const { state, change, flush, keepMine, useTheirs: takeTheirs } = useAutosave(file)
  const editor = useRef<EditorHandle>(null)
  /** Closing a deleted note: leaving needs no save and no question. */
  const closing = useRef(false)
  const unsaved = useRef(false)
  const [answer, setAnswer] = useState<((leave: boolean) => void) | null>(null)

  useEffect(() => {
    unsaved.current = state.kind !== 'saved'
  }, [state])

  // A rename (from the header or the tree) saves this note first, at its current path.
  useEffect(() => registerFlush(file.path, flush), [file.path, flush])

  useBlocker({
    shouldBlockFn: async () => {
      if (closing.current) return false
      if (await flush()) return false
      const leave = await new Promise<boolean>((resolve) => {
        setAnswer(() => resolve)
      })
      setAnswer(null)
      return !leave
    },
    enableBeforeUnload: () => unsaved.current,
  })

  useEffect(() => {
    const onHidden = () => {
      if (document.visibilityState === 'hidden') void flush()
    }
    const onBlur = () => {
      void flush()
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (!(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) return
      if (event.key.toLowerCase() !== 's') return
      event.preventDefault() // not the browser's "Save page"
      void flush()
    }
    document.addEventListener('visibilitychange', onHidden)
    window.addEventListener('blur', onBlur)
    document.addEventListener('keydown', onKeyDown)
    return () => {
      document.removeEventListener('visibilitychange', onHidden)
      window.removeEventListener('blur', onBlur)
      document.removeEventListener('keydown', onKeyDown)
    }
  }, [flush])

  return (
    <div className="flex flex-col gap-3">
      <SaveStatus state={state} />
      {state.kind === 'conflict' && (
        <ConflictBanner
          current={state.current}
          onKeepMine={() => {
            void keepMine()
          }}
          onUseTheirs={() => {
            const theirs = state.current
            takeTheirs()
            if (theirs) editor.current?.replaceText(theirs.text)
          }}
          onClose={() => {
            closing.current = true
            void navigate({ to: '/library' })
          }}
        />
      )}
      <div className="bg-card rounded-xl border px-3">
        <Suspense fallback={<Skeleton aria-label="Loading the editor" className="my-3 h-64" />}>
          <MarkdownEditor ref={editor} initialText={file.text} onChange={change} />
        </Suspense>
      </div>
      <LeaveQuestion onAnswer={answer} />
    </div>
  )
}
