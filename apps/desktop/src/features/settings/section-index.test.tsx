import { act, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'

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

describe('SectionIndex', () => {
  afterEach(() => {
    vi.unstubAllGlobals()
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

  it('marks the section in view', () => {
    let notify: IntersectionObserverCallback = () => undefined
    class FakeObserver {
      constructor(callback: IntersectionObserverCallback) {
        notify = callback
      }
      observe = vi.fn()
      disconnect = vi.fn()
    }
    vi.stubGlobal('IntersectionObserver', FakeObserver)
    render(<Page />)

    act(() => {
      notify(
        [{ target: document.getElementById('learning'), isIntersecting: true }] as never,
        {} as IntersectionObserver,
      )
    })

    expect(screen.getByRole('button', { name: 'Learning' })).toHaveAttribute('aria-current', 'true')
    expect(screen.getByRole('button', { name: 'Voice' })).not.toHaveAttribute('aria-current')
  })
})
