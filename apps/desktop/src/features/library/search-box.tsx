import { Search } from 'lucide-react'
import type { KeyboardEvent, Ref } from 'react'

import { Input } from '@/components/ui/input'

/**
 * The library's search field, above the tree. Ctrl/Cmd+K focuses it (the layout listens); Esc
 * clears it; Enter opens the first result; Down moves into the results.
 */
export function SearchBox({
  value,
  onChange,
  onSubmit,
  onDown,
  inputRef,
}: {
  value: string
  onChange: (value: string) => void
  /** Enter: open the first result. */
  onSubmit: () => void
  /** Down: into the results. */
  onDown: () => void
  inputRef?: Ref<HTMLInputElement>
}) {
  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === 'Escape' && value) {
      event.preventDefault()
      onChange('')
    } else if (event.key === 'Enter') {
      event.preventDefault()
      onSubmit()
    } else if (event.key === 'ArrowDown') {
      event.preventDefault()
      onDown()
    }
  }
  return (
    <div className="relative">
      <Search
        aria-hidden="true"
        className="text-muted-foreground pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2"
      />
      <Input
        ref={inputRef}
        type="search"
        aria-label="Search notes"
        aria-keyshortcuts="Control+K Meta+K"
        placeholder="Search notes"
        autoComplete="off"
        spellCheck={false}
        value={value}
        onChange={(event) => {
          onChange(event.target.value)
        }}
        onKeyDown={onKeyDown}
        className="h-8 pl-8"
      />
    </div>
  )
}
