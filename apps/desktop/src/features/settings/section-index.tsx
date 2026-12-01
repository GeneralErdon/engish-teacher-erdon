import { useEffect, useRef, useState } from 'react'

import { INK_FILL } from '@/components/ink'
import { cn } from '@/lib/utils'

import type { SettingsSectionRef } from './sections'

/** The line, as a share of the window's height, that a section's top passes to become current. */
const READ_LINE = 0.35
/** How long the page must stop scrolling before a chosen section lets go of the mark. */
const SETTLE_MS = 150

/**
 * The section being read: the last whose top has passed the read line, or the last section once
 * the page is scrolled to its end (a short last section never reaches the line).
 */
function sectionInView(sections: readonly SettingsSectionRef[]): string | undefined {
  const page = document.documentElement
  const atEnd =
    page.scrollHeight > window.innerHeight &&
    window.innerHeight + window.scrollY >= page.scrollHeight - 2
  if (atEnd) return sections.at(-1)?.id
  let found = sections[0]?.id
  for (const { id } of sections) {
    const top = document.getElementById(id)?.getBoundingClientRect().top
    if (top !== undefined && top <= window.innerHeight * READ_LINE) found = id
  }
  return found
}

/**
 * The index of Settings, like the coloured tabs of a passport's sections: a sticky column on wide
 * screens, a row of chips that scrolls sideways on narrow ones. Each entry scrolls to its section
 * and moves focus to its heading. They are buttons, not `#id` links: the router owns the hash.
 * The entry of the section being read is marked current; a chosen entry keeps the mark while the
 * page scrolls to it.
 */
export function SectionIndex({ sections }: { sections: readonly SettingsSectionRef[] }) {
  const [current, setCurrent] = useState<string>()
  const chosen = useRef<string | undefined>(undefined)

  useEffect(() => {
    let frame = 0
    let settle = 0
    const update = () => {
      frame = 0
      if (!chosen.current) setCurrent(sectionInView(sections))
    }
    const onScroll = () => {
      window.clearTimeout(settle)
      settle = window.setTimeout(() => {
        chosen.current = undefined
      }, SETTLE_MS)
      if (!frame) frame = requestAnimationFrame(update)
    }
    update()
    window.addEventListener('scroll', onScroll, { passive: true })
    return () => {
      window.removeEventListener('scroll', onScroll)
      cancelAnimationFrame(frame)
      window.clearTimeout(settle)
    }
  }, [sections])

  const go = (id: string) => {
    const reduce = window.matchMedia('(prefers-reduced-motion: reduce)').matches
    document
      .getElementById(id)
      ?.scrollIntoView({ block: 'start', behavior: reduce ? 'auto' : 'smooth' })
    document.getElementById(`${id}-title`)?.focus({ preventScroll: true })
    chosen.current = id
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
