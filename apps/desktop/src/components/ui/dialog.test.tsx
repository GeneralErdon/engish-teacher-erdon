import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it } from 'vitest'

import { Button } from './button'
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from './dialog'

/** A centred confirmation, as the library asks before moving a note to the trash. */
function Confirm({ closeLabel }: { closeLabel?: string }) {
  return (
    <div>
      <Dialog>
        <DialogTrigger asChild>
          <Button>Delete</Button>
        </DialogTrigger>
        <DialogContent {...(closeLabel === undefined ? {} : { closeLabel })}>
          <DialogTitle>Move «Weekly plan» to the trash?</DialogTitle>
          <DialogDescription>It goes to .trash in your learning folder.</DialogDescription>
          <div>
            <DialogClose asChild>
              <Button variant="outline">Cancel</Button>
            </DialogClose>
            <Button variant="destructive">Move to trash</Button>
          </div>
        </DialogContent>
      </Dialog>
      <a href="#elsewhere">Elsewhere on the page</a>
    </div>
  )
}

async function open(closeLabel?: string) {
  const user = userEvent.setup()
  render(<Confirm {...(closeLabel === undefined ? {} : { closeLabel })} />)
  await user.click(screen.getByRole('button', { name: 'Delete' }))
  const dialog = await screen.findByRole('dialog', { name: 'Move «Weekly plan» to the trash?' })
  return { user, dialog }
}

const trigger = () => screen.getByRole('button', { name: 'Delete' })

describe('Dialog (centred)', () => {
  it('opens from its trigger, named by its title and described by its text', async () => {
    const { dialog } = await open()

    expect(dialog).toHaveAccessibleDescription('It goes to .trash in your learning folder.')
    // Modal: the page behind is out of reach for a screen reader until it closes.
    expect(screen.queryByRole('link', { name: 'Elsewhere on the page' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Delete' })).not.toBeInTheDocument()
  })

  it('closes with its Close button, and gives focus back to the trigger', async () => {
    const { user, dialog } = await open()

    await user.click(within(dialog).getByRole('button', { name: 'Close' }))

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    expect(trigger()).toHaveFocus()
  })

  it('closes with Escape, and gives focus back to the trigger', async () => {
    const { user } = await open()

    await user.keyboard('{Escape}')

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    expect(trigger()).toHaveFocus()
  })

  it('closes from a button of its own (Cancel)', async () => {
    const { user, dialog } = await open()

    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  })

  it('keeps keyboard focus inside while open', async () => {
    const { user, dialog } = await open()

    expect(dialog).toContainElement(document.activeElement as HTMLElement)
    // Cancel, Move to trash, Close, and round again: never the page behind.
    for (let step = 0; step < 4; step += 1) {
      await user.tab()
      expect(dialog).toContainElement(document.activeElement as HTMLElement)
    }
    await user.tab({ shift: true })
    expect(dialog).toContainElement(document.activeElement as HTMLElement)
  })

  it('names its close button as asked', async () => {
    const { dialog } = await open('Keep it')

    expect(within(dialog).getByRole('button', { name: 'Keep it' })).toBeInTheDocument()
    expect(within(dialog).queryByRole('button', { name: 'Close' })).not.toBeInTheDocument()
  })
})
