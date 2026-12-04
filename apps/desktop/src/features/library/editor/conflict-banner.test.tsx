import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it, vi } from 'vitest'

import type { Schemas } from '@/lib/api/client'
import { CONFLICT, DELETED, USE_THEIRS_QUESTION, fileAt } from '@/test/editor'
import { fakeApi } from '@/test/fake-api'

import { ConflictBanner } from './conflict-banner'

type LibraryFile = Schemas['LibraryFile']

/** The note as another app wrote it meanwhile. */
async function theirs(): Promise<LibraryFile> {
  const api = fakeApi()
  api.library.notes['Weekly plan.md'] = '# Weekly plan\n\n- Thursday: from the note-taker\n'
  return fileAt(api, 'Weekly plan.md')
}

/** The banner for `current` (null: the note was deleted), with spies for its three choices. */
function banner(current: LibraryFile | null) {
  const onKeepMine = vi.fn()
  const onUseTheirs = vi.fn()
  const onClose = vi.fn()
  const user = userEvent.setup()
  render(
    <ConflictBanner
      current={current}
      onKeepMine={onKeepMine}
      onUseTheirs={onUseTheirs}
      onClose={onClose}
    />,
  )
  return { onKeepMine, onUseTheirs, onClose, user, alert: () => screen.getByRole('alert') }
}

describe('ConflictBanner: the note changed elsewhere', () => {
  it("says so in the spec's words, as an alert", async () => {
    const { alert } = banner(await theirs())

    expect(alert()).toHaveTextContent(CONFLICT)
    expect(alert()).not.toHaveTextContent(DELETED)
  })

  it('offers Keep my version and Use the other version, and nothing for a deleted note', async () => {
    const { alert } = banner(await theirs())
    const choices = within(alert())

    expect(choices.getByRole('button', { name: 'Keep my version' })).toBeEnabled()
    expect(choices.getByRole('button', { name: 'Use the other version' })).toBeEnabled()
    expect(choices.queryByRole('button', { name: 'Save it again' })).not.toBeInTheDocument()
    expect(choices.queryByRole('button', { name: 'Close' })).not.toBeInTheDocument()
  })

  it('keeps mine at once', async () => {
    const { alert, user, onKeepMine, onUseTheirs } = banner(await theirs())

    await user.click(within(alert()).getByRole('button', { name: 'Keep my version' }))

    expect(onKeepMine).toHaveBeenCalledTimes(1)
    expect(onUseTheirs).not.toHaveBeenCalled()
  })

  it('asks before using the other version, and uses it once confirmed', async () => {
    const { alert, user, onUseTheirs, onKeepMine } = banner(await theirs())

    await user.click(within(alert()).getByRole('button', { name: 'Use the other version' }))

    const question = await screen.findByRole('alertdialog', { name: USE_THEIRS_QUESTION })
    expect(onUseTheirs).not.toHaveBeenCalled()

    await user.click(within(question).getByRole('button', { name: 'Use the other version' }))

    expect(onUseTheirs).toHaveBeenCalledTimes(1)
    expect(onKeepMine).not.toHaveBeenCalled()
  })

  it('keeps everything as it is when the question is cancelled', async () => {
    const { alert, user, onUseTheirs, onKeepMine } = banner(await theirs())

    await user.click(within(alert()).getByRole('button', { name: 'Use the other version' }))
    const question = await screen.findByRole('alertdialog', { name: USE_THEIRS_QUESTION })
    await user.click(within(question).getByRole('button', { name: 'Cancel' }))

    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    expect(onUseTheirs).not.toHaveBeenCalled()
    expect(onKeepMine).not.toHaveBeenCalled()
    expect(alert()).toHaveTextContent(CONFLICT)
  })
})

describe('ConflictBanner: the note was deleted elsewhere', () => {
  it('says the note was deleted, not that it changed', () => {
    const { alert } = banner(null)

    expect(alert()).toHaveTextContent(DELETED)
    expect(alert()).not.toHaveTextContent(CONFLICT)
  })

  it('offers Save it again and Close, and not the two versions', () => {
    const { alert } = banner(null)
    const choices = within(alert())

    expect(choices.getByRole('button', { name: 'Save it again' })).toBeEnabled()
    expect(choices.getByRole('button', { name: 'Close' })).toBeEnabled()
    expect(choices.queryByRole('button', { name: 'Keep my version' })).not.toBeInTheDocument()
    expect(choices.queryByRole('button', { name: 'Use the other version' })).not.toBeInTheDocument()
  })

  it('saves it again (keeping mine), or closes, without asking', async () => {
    const { alert, user, onKeepMine, onClose, onUseTheirs } = banner(null)

    await user.click(within(alert()).getByRole('button', { name: 'Save it again' }))

    expect(onKeepMine).toHaveBeenCalledTimes(1)
    expect(onClose).not.toHaveBeenCalled()

    await user.click(within(alert()).getByRole('button', { name: 'Close' }))

    expect(onClose).toHaveBeenCalledTimes(1)
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    expect(onUseTheirs).not.toHaveBeenCalled()
  })
})
