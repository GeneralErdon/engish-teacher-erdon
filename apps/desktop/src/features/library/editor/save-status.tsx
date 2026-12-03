import type { SaveState } from './use-autosave'

const TEXT: Record<Exclude<SaveState['kind'], 'failed'>, string> = {
  saved: 'Saved',
  saving: 'Saving…',
  dirty: 'Unsaved changes',
  conflict: 'Unsaved changes',
}

/** Where the note's saving stands, announced politely. */
export function SaveStatus({ state }: { state: SaveState }) {
  const text = state.kind === 'failed' ? `Not saved: ${state.reason}` : TEXT[state.kind]
  return (
    <p
      role="status"
      aria-live="polite"
      className={
        state.kind === 'failed' ? 'text-destructive text-xs' : 'text-muted-foreground text-xs'
      }
    >
      {text}
    </p>
  )
}
