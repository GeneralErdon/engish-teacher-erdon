import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useState, type SyntheticEvent } from 'react'
import { describe, expect, it, vi } from 'vitest'

import { Switch } from './switch'

/** A switch that keeps its own state, labelled and described the way Settings does it. */
function Labelled({
  initial = false,
  disabled,
  onChange,
}: {
  initial?: boolean
  disabled?: boolean
  onChange?: (checked: boolean) => void
}) {
  const [checked, setChecked] = useState(initial)
  return (
    <div>
      <span id="automatic-label">Automatic material</span>
      <p id="automatic-description">Off: only what you ask for.</p>
      <Switch
        id="automatic"
        checked={checked}
        disabled={disabled}
        aria-labelledby="automatic-label"
        aria-describedby="automatic-description"
        onCheckedChange={(next: boolean) => {
          onChange?.(next)
          setChecked(next)
        }}
      />
    </div>
  )
}

const toggle = () => screen.getByRole('switch', { name: 'Automatic material' })

describe('Switch', () => {
  it('switch toggles and reports state', async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    render(<Labelled onChange={onChange} />)

    // A real button, named and described by the elements it points at.
    expect(toggle().tagName).toBe('BUTTON')
    expect(toggle()).toHaveAttribute('id', 'automatic')
    expect(toggle()).toHaveAccessibleDescription('Off: only what you ask for.')
    expect(toggle()).toHaveAttribute('aria-checked', 'false')

    await user.click(toggle())
    expect(toggle()).toHaveAttribute('aria-checked', 'true')
    expect(toggle()).toHaveFocus()

    // Space from the keyboard, as the WAI-ARIA switch pattern asks.
    await user.keyboard(' ')
    expect(toggle()).toHaveAttribute('aria-checked', 'false')
    await user.keyboard(' ')
    expect(toggle()).toHaveAttribute('aria-checked', 'true')

    expect(onChange.mock.calls).toEqual([[true], [false], [true]])
  })

  it('reaches the keyboard with Tab', async () => {
    const user = userEvent.setup()
    render(<Labelled />)

    await user.tab()

    expect(toggle()).toHaveFocus()
  })

  it('is controlled: it shows `checked`, not its own idea of the state', async () => {
    const user = userEvent.setup()
    const onCheckedChange = vi.fn()
    const view = (checked: boolean) => (
      <>
        <span id="on-label">On</span>
        <Switch checked={checked} aria-labelledby="on-label" onCheckedChange={onCheckedChange} />
      </>
    )
    const { rerender } = render(view(true))
    const on = screen.getByRole('switch', { name: 'On' })
    expect(on).toHaveAttribute('aria-checked', 'true')

    // It asks for the opposite, and waits for its owner to agree.
    await user.click(on)
    expect(onCheckedChange).toHaveBeenCalledExactlyOnceWith(false)
    expect(on).toHaveAttribute('aria-checked', 'true')

    rerender(view(false))
    expect(on).toHaveAttribute('aria-checked', 'false')
  })

  it('disabled blocks both the pointer and the keyboard', async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    render(<Labelled initial disabled onChange={onChange} />)
    expect(toggle()).toHaveAttribute('aria-checked', 'true')

    await user.click(toggle())
    toggle().focus()
    await user.keyboard(' ')
    await user.keyboard('{Enter}')

    expect(onChange).not.toHaveBeenCalled()
    expect(toggle()).toHaveAttribute('aria-checked', 'true')
  })

  it('never submits the form it sits in', async () => {
    const user = userEvent.setup()
    const submit = vi.fn((event: SyntheticEvent) => {
      event.preventDefault()
    })
    render(
      <form onSubmit={submit}>
        <Labelled />
      </form>,
    )

    await user.click(toggle())
    await user.keyboard(' ')

    expect(toggle()).toHaveAttribute('aria-checked', 'false')
    expect(submit).not.toHaveBeenCalled()
  })
})
