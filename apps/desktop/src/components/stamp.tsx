import { m } from 'motion/react'
import type { ReactNode } from 'react'

import { cn } from '@/lib/utils'

/** The stamp inks, by meaning: green good, blue the level, violet corrections, red errors. */
export type Ink = 'green' | 'blue' | 'violet' | 'red' | 'ochre' | 'black'

// Whole class names, so Tailwind finds them.
const INK: Record<Ink, string> = {
  green: 'text-ink-green',
  blue: 'text-ink-blue',
  violet: 'text-ink-violet',
  red: 'text-ink-red',
  ochre: 'text-ink-ochre',
  black: 'text-ink-black',
}

/**
 * An inked rubber stamp, like an entry stamp in a passport: a double rule around tracked
 * capitals, pressed in once when it appears (Motion drops the movement under reduced motion).
 * With `label`, assistive technology reads the label and the artwork is hidden; without it,
 * `children` is the stamp's text. A pending stamp has a dashed rule, so it reads without colour.
 */
export function Stamp({
  ink,
  shape = 'rect',
  pending = false,
  label,
  className,
  children,
}: {
  ink: Ink
  shape?: 'rect' | 'round'
  pending?: boolean
  label?: string
  className?: string
  children: ReactNode
}) {
  return (
    <m.span
      data-slot="stamp"
      data-ink={ink}
      data-shape={shape}
      data-pending={pending ? '' : undefined}
      initial={{ opacity: 0, scale: 1.15 }}
      animate={{ opacity: 1, scale: 1 }}
      transition={{ duration: 0.12, ease: 'easeOut' }}
      className={cn(
        'font-display inline-flex shrink-0 items-center justify-center gap-1 border-[1.5px] border-current text-[0.6875rem] leading-none font-bold tracking-[0.14em] uppercase',
        'outline-1 outline-offset-2 outline-current mix-blend-multiply select-none dark:mix-blend-normal [&_svg]:size-3.5',
        shape === 'round'
          ? 'aspect-square -rotate-6 flex-col rounded-full p-2 text-center'
          : '-rotate-2 rounded-md px-2 py-1',
        pending ? 'border-dashed outline-dashed' : 'outline-solid',
        INK[ink],
        className,
      )}
    >
      {label ? (
        <>
          <span className="sr-only">{label}</span>
          <span aria-hidden="true" className="contents">
            {children}
          </span>
        </>
      ) : (
        children
      )}
    </m.span>
  )
}
