import { AudioLines } from 'lucide-react'

import { cn } from '@/lib/utils'

/** The wordmark, stamped in foil like a passport cover's title. */
export function Brand({ className }: { className?: string }) {
  return (
    <span className={cn('text-foil inline-flex items-center gap-2.5', className)}>
      <span
        aria-hidden="true"
        className="border-foil/70 grid size-8 place-items-center rounded-full border-[1.5px]"
      >
        <AudioLines className="size-4" />
      </span>
      <span className="font-display text-lg font-bold tracking-tight">voice-tutor</span>
    </span>
  )
}
