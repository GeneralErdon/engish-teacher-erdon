import { useEffect, useId, useRef, useState, type KeyboardEvent } from 'react'

import { cn } from '@/lib/utils'

import { nameProblem } from './names'

/**
 * A name typed in place: a new note or folder, or a rename. Enter commits (once the name is one
 * the library can take), Esc cancels; why a name is refused shows under the field. The field's
 * keys are its own: the tree around it never sees them.
 */
export function NameInput({
  label,
  kind,
  initial = '',
  error,
  pending = false,
  onCommit,
  onCancel,
  className,
}: {
  /** The field's accessible name: "Name of the new note", "New name for Weekly plan"… */
  label: string
  kind: 'file' | 'folder'
  initial?: string
  /** The api's refusal of the name last committed, shown while the field still holds it. */
  error?: string | null
  pending?: boolean
  /** The name, trimmed, once it is one the library can take. */
  onCommit: (name: string) => void
  onCancel: () => void
  className?: string
}) {
  const field = useRef<HTMLInputElement>(null)
  const [value, setValue] = useState(initial)
  const [local, setLocal] = useState<string | null>(null)
  const [committed, setCommitted] = useState<string | null>(null)
  const errorId = useId()

  useEffect(() => {
    field.current?.focus()
    field.current?.select()
  }, [])

  const shown = local ?? (error && committed === value.trim() ? error : null)

  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    // Enter, Esc, Home, End and the arrows edit the name; they never reach the tree.
    event.stopPropagation()
    if (event.key === 'Escape') {
      event.preventDefault()
      onCancel()
    } else if (event.key === 'Enter') {
      event.preventDefault()
      if (pending) return
      const problem = nameProblem(value, kind)
      setLocal(problem)
      if (problem) return
      const name = value.trim()
      setCommitted(name)
      onCommit(name)
    }
  }

  return (
    <div className={cn('flex min-w-0 flex-1 flex-col gap-1', className)}>
      <input
        ref={field}
        type="text"
        aria-label={label}
        aria-invalid={shown ? true : undefined}
        aria-describedby={shown ? errorId : undefined}
        value={value}
        readOnly={pending}
        spellCheck={false}
        onChange={(event) => {
          setValue(event.target.value)
          setLocal(null)
        }}
        onKeyDown={onKeyDown}
        onClick={(event) => {
          event.stopPropagation()
        }}
        className="border-input bg-background focus-visible:border-ring focus-visible:ring-ring/50 aria-invalid:border-destructive h-7 w-full min-w-0 rounded-md border px-2 text-sm outline-none focus-visible:ring-[3px]"
      />
      {shown && (
        <p id={errorId} className="text-destructive text-xs">
          {shown}
        </p>
      )}
    </div>
  )
}
