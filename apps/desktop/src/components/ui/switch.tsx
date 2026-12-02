import type { Ref } from 'react'

import { cn } from '@/lib/utils'

/**
 * An on/off control: a real button with `role="switch"`, so Space and Enter toggle it and a
 * screen reader says "on" or "off". Controlled: it shows `checked` and asks for the opposite.
 */
export function Switch({
  checked,
  onCheckedChange,
  disabled,
  id,
  className,
  ref,
  'aria-labelledby': labelledBy,
  'aria-describedby': describedBy,
}: {
  checked: boolean
  onCheckedChange: (checked: boolean) => void
  disabled?: boolean | undefined
  id?: string | undefined
  className?: string | undefined
  ref?: Ref<HTMLButtonElement> | undefined
  'aria-labelledby'?: string | undefined
  'aria-describedby'?: string | undefined
}) {
  return (
    <button
      ref={ref}
      type="button"
      role="switch"
      id={id}
      aria-checked={checked}
      aria-labelledby={labelledBy}
      aria-describedby={describedBy}
      disabled={disabled}
      data-state={checked ? 'checked' : 'unchecked'}
      onClick={() => {
        onCheckedChange(!checked)
      }}
      className={cn(
        'peer inline-flex h-6 w-11 shrink-0 items-center rounded-full border-2 border-transparent transition-colors outline-none',
        'focus-visible:ring-ring/50 focus-visible:ring-[3px]',
        'disabled:cursor-not-allowed disabled:opacity-50',
        checked ? 'bg-primary' : 'bg-input',
        className,
      )}
    >
      <span
        aria-hidden="true"
        className={cn(
          'bg-background pointer-events-none block size-5 rounded-full shadow-sm transition-transform',
          checked ? 'translate-x-5' : 'translate-x-0',
        )}
      />
    </button>
  )
}
