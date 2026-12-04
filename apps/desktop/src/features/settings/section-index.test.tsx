import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi, type MockInstance } from 'vitest'

import { setPrefersReducedMotion } from '@/test/match-media'

import { SectionIndex } from './section-index'
import { SETTINGS_SECTIONS } from './sections'

function Page() {
  return (
    <>
      <SectionIndex sections={SETTINGS_SECTIONS} />
      {SETTINGS_SECTIONS.map(({ id, title }) => (
        <section key={id} id={id}>
          <h2 id={`${id}-title`} tabIndex={-1}>
            {title}
          </h2>
        </section>
      ))}
    </>
  )
}

/**
 * Puts each section's top at `tops[id]` px from the top of a 768px-tall window. Returns each
 * section's `getBoundingClientRect`, to count the reads.
 */
function placeSections(tops: Record<string, number>) {
  const reads: Record<string, MockInstance<() => DOMRect>> = {}
  for (const [id, top] of Object.entries(tops)) {
    const section = document.getElementById(id)
    if (section) {
      reads[id] = vi.spyOn(section, 'getBoundingClientRect').mockReturnValue({ top } as DOMRect)
    }
  }
  return reads
}

/** A page `height` px tall, scrolled to its end. */
function scrollTo(height: number) {
  Object.defineProperty(document.documentElement, 'scrollHeight', {
    configurable: true,
    value: height,
  })
  Object.defineProperty(window, 'scrollY', {
    configurable: true,
    value: height - window.innerHeight,
  })
}

describe('SectionIndex', () => {
  afterEach(() => {
    vi.restoreAllMocks()
    Reflect.deleteProperty(document.documentElement, 'scrollHeight')
    Reflect.deleteProperty(window, 'scrollY')
  })

  it('lists every section by name', () => {
    render(<SectionIndex sections={SETTINGS_SECTIONS} />)

    const nav = screen.getByRole('navigation', { name: 'Settings sections' })
    expect(
      within(nav)
        .getAllByRole('button')
        .map((button) => button.textContent),
    ).toEqual(['Language model', 'Voice', 'Learning', 'Appearance', 'Backend'])
  })

  it('moves focus to the chosen section', async () => {
    const user = userEvent.setup()
    render(<Page />)

    await user.click(screen.getByRole('button', { name: 'Voice' }))

    expect(screen.getByRole('heading', { name: 'Voice' })).toHaveFocus()
  })

  it('marks the last section whose top has passed the upper third of the screen', async () => {
    render(<Page />)
    placeSections({
      'language-model': -900,
      voice: -300,
      learning: 400,
      appearance: 700,
      backend: 1100,
    })

    fireEvent.scroll(window)

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Voice' })).toHaveAttribute('aria-current', 'true')
    })
    expect(screen.getByRole('button', { name: 'Learning' })).not.toHaveAttribute('aria-current')
  })

  it('marks the last section at the bottom of the page, even when it is short', async () => {
    render(<Page />)
    placeSections({
      'language-model': -2400,
      voice: -1500,
      learning: -200,
      appearance: 300,
      backend: 560,
    })
    // Not at the end yet: Learning is the last whose top passed the line (Backend's is far below).
    fireEvent.scroll(window)
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Learning' })).toHaveAttribute(
        'aria-current',
        'true',
      )
    })

    scrollTo(3000)
    fireEvent.scroll(window)

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Backend' })).toHaveAttribute(
        'aria-current',
        'true',
      )
    })
    expect(screen.getByRole('button', { name: 'Learning' })).not.toHaveAttribute('aria-current')
  })

  it('reads where the sections are once per frame, however many scroll events come', async () => {
    render(<Page />)
    const reads = placeSections({
      'language-model': -900,
      voice: -300,
      learning: 400,
      appearance: 700,
      backend: 1100,
    })

    fireEvent.scroll(window)
    fireEvent.scroll(window)
    fireEvent.scroll(window)

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Voice' })).toHaveAttribute('aria-current', 'true')
    })
    expect(reads['voice']).toHaveBeenCalledTimes(1)
  })

  it.each([
    { reduce: false, behavior: 'smooth' },
    { reduce: true, behavior: 'auto' },
  ])(
    'scrolls to the chosen section with $behavior scrolling (less motion asked: $reduce)',
    async ({ reduce, behavior }) => {
      setPrefersReducedMotion(reduce)
      const scroll = vi.spyOn(Element.prototype, 'scrollIntoView')
      const user = userEvent.setup()
      render(<Page />)

      await user.click(screen.getByRole('button', { name: 'Voice' }))

      expect(scroll).toHaveBeenCalledTimes(1)
      expect(scroll.mock.contexts[0]).toBe(document.getElementById('voice'))
      expect(scroll).toHaveBeenCalledWith({ block: 'start', behavior })
    },
  )

  it('keeps the chosen section marked while the page scrolls to it', () => {
    vi.useFakeTimers()
    render(<Page />)

    fireEvent.click(screen.getByRole('button', { name: 'Backend' }))
    placeSections({
      'language-model': -900,
      voice: -300,
      learning: 100,
      appearance: 500,
      backend: 900,
    })
    fireEvent.scroll(window)
    act(() => {
      vi.runAllTimers()
    })

    expect(screen.getByRole('button', { name: 'Backend' })).toHaveAttribute('aria-current', 'true')
    vi.useRealTimers()
  })
})
