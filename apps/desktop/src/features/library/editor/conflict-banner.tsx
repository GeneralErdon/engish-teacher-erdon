import { AlertDialog as AlertDialogPrimitive } from 'radix-ui'
import { useState } from 'react'

import { Button } from '@/components/ui/button'
import type { Schemas } from '@/lib/api/client'

type LibraryFile = Schemas['LibraryFile']

/**
 * The note changed outside the editor since it was loaded (`current`), or was deleted (null).
 * Nothing is merged: the learner keeps their version, takes the other one (after a question),
 * saves a deleted note again, or closes it. Autosave waits meanwhile.
 */
export function ConflictBanner({
  current,
  onKeepMine,
  onUseTheirs,
  onClose,
}: {
  current: LibraryFile | null
  onKeepMine: () => void
  onUseTheirs: () => void
  onClose: () => void
}) {
  const [asking, setAsking] = useState(false)
  return (
    <div
      role="alert"
      className="border-warning bg-warning/10 flex flex-col gap-3 rounded-lg border px-4 py-3 text-sm"
    >
      {current ? (
        <>
          <p>This note changed outside the editor (the note-taker or another app).</p>
          <div className="flex flex-wrap gap-2">
            <Button size="sm" onClick={onKeepMine}>
              Keep my version
            </Button>
            <Button
              size="sm"
              variant="outline"
              onClick={() => {
                setAsking(true)
              }}
            >
              Use the other version
            </Button>
          </div>
        </>
      ) : (
        <>
          <p>This note was deleted outside the editor (the note-taker or another app).</p>
          <div className="flex flex-wrap gap-2">
            <Button size="sm" onClick={onKeepMine}>
              Save it again
            </Button>
            <Button size="sm" variant="outline" onClick={onClose}>
              Close
            </Button>
          </div>
        </>
      )}
      <AlertDialogPrimitive.Root open={asking} onOpenChange={setAsking}>
        <AlertDialogPrimitive.Portal>
          <AlertDialogPrimitive.Overlay className="fixed inset-0 z-40 bg-black/45" />
          <AlertDialogPrimitive.Content className="bg-card text-card-foreground fixed top-1/2 left-1/2 z-50 flex w-[calc(100vw-2rem)] max-w-md -translate-x-1/2 -translate-y-1/2 flex-col gap-4 rounded-xl border p-6 shadow-lg outline-none">
            <AlertDialogPrimitive.Title className="font-display text-lg font-semibold">
              Use the other version?
            </AlertDialogPrimitive.Title>
            <AlertDialogPrimitive.Description className="text-muted-foreground text-sm">
              What you wrote here since the note changed will be dropped.
            </AlertDialogPrimitive.Description>
            <div className="flex justify-end gap-2">
              <AlertDialogPrimitive.Cancel asChild>
                <Button variant="outline">Cancel</Button>
              </AlertDialogPrimitive.Cancel>
              <AlertDialogPrimitive.Action asChild>
                <Button variant="destructive" onClick={onUseTheirs}>
                  Use the other version
                </Button>
              </AlertDialogPrimitive.Action>
            </div>
          </AlertDialogPrimitive.Content>
        </AlertDialogPrimitive.Portal>
      </AlertDialogPrimitive.Root>
    </div>
  )
}
