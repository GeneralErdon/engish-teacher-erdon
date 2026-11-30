import { useEffect, useState } from 'react'

import { INK_FILL } from '@/components/ink'
import { cn } from '@/lib/utils'

import type { SettingsSectionRef } from './sections'

/**
 * The index of Settings, like the coloured tabs of a passport's sections: a sticky column on wide
 * screens, a row of chips that scrolls sideways on narrow ones. Each entry scrolls to its section
 * and moves focus to its heading. They are buttons, not `#id` links: the router owns the hash.
 * With `IntersectionObserver`, the entry of the section being read is marked current.
 */
export function SectionIndex({ sections }: { sections: readonly SettingsSectionRef[] }) {
  const [current, setCurrent] = useState<string>()

  useEffect(() => {
    if (typeof IntersectionObserver === 'undefined') return
    const observer = new IntersectionObserver(
      (entries) => {
        const inView = entries.filter((entry) => entry.isIntersecting).at(-1)
        if (inView) setCurrent(inView.target.id)
      },
      // A band across the upper middle of the screen: the section crossing it is the one read.
      { rootMargin: '-30% 0px -60% 0px' },
    )
    for (const { id } of sections) {
      const section = document.getElementById(id)
      if (section) observer.observe(section)
    }
    return () => {
      observer.disconnect()
    }
  }, [sections])

  const go = (id: string) => {
    const reduce = window.matchMedia('(prefers-reduced-motion: reduce)').matches
    document
      .getElementById(id)
      ?.scrollIntoView({ block: 'start', behavior: reduce ? 'auto' : 'smooth' })
    document.getElementById(`${id}-title`)?.focus({ preventScroll: true })
    setCurrent(id)
  }

  return (
    <nav aria-label="Settings sections" className="xl:sticky xl:top-10">
      <ul className="-mx-1 flex gap-2 overflow-x-auto px-1 pb-1 xl:mx-0 xl:flex-col xl:gap-0.5 xl:overflow-visible xl:px-0">
        {sections.map(({ id, title, ink }) => (
          <li key={id} className="shrink-0">
            <button
              type="button"
              aria-current={current === id ? 'true' : undefined}
              onClick={() => {
                go(id)
              }}
              className={cn(
                'text-muted-foreground hover:text-foreground focus-visible:ring-ring/50 flex w-full items-center gap-2.5 rounded-lg border px-3 py-1.5 text-sm font-medium whitespace-nowrap outline-none focus-visible:ring-[3px] xl:border-transparent xl:py-2',
                'aria-[current=true]:bg-card aria-[current=true]:text-foreground aria-[current=true]:border-border aria-[current=true]:shadow-xs',
              )}
            >
              <span
                aria-hidden="true"
                className={cn('size-2.5 shrink-0 rounded-[3px]', INK_FILL[ink])}
              />
              {title}
            </button>
          </li>
        ))}
      </ul>
    </nav>
  )
}
