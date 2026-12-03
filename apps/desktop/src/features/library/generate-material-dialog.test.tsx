import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import type { UserEvent } from '@testing-library/user-event'
import { describe, expect, it } from 'vitest'

import { fakeApi, unreachable, unusableFolder, type FakeApi } from '@/test/fake-api'
import {
  REQUEST_ROUTE,
  announced,
  holding,
  liveRegions,
  openPanel,
  panel,
  pause,
  phrase,
} from '@/test/panel'

const QUESTION = 'What would you like?'
const PLACEHOLDER = 'Exercises on phrasal verbs with get'
const ANNOUNCEMENT = 'Requested. The note-taker will make it when it is free.'
const LIMIT = 500
const WANTED = 'A guide to the present perfect'

const generate = () => within(panel()).getByRole('button', { name: 'Generate material' })
const dialogShown = () => screen.queryByRole('dialog', { name: 'Generate material' })
const textArea = (dialog: HTMLElement) => within(dialog).getByRole('textbox', { name: QUESTION })
const send = (dialog: HTMLElement) => within(dialog).getByRole('button', { name: 'Send' })

/** The counter for `typed` characters: "35/500", "35 / 500", or "465 characters left". */
const counter = (typed: number) =>
  new RegExp(
    `(?<!\\d)${String(typed)}\\s*/\\s*${String(LIMIT)}(?!\\d)|(?<!\\d)${String(LIMIT - typed)} characters? (left|remaining)`,
  )

/** The panel with the Generate material dialog open. */
async function openDialog(api: FakeApi = fakeApi()) {
  const view = await openPanel(api)
  await view.user.click(generate())
  const dialog = await screen.findByRole('dialog', { name: 'Generate material' })
  return { ...view, dialog }
}

async function closed() {
  await waitFor(() => {
    expect(dialogShown()).not.toBeInTheDocument()
  })
}

const saysRequested = () =>
  liveRegions().some((region) => region.textContent.includes(ANNOUNCEMENT))

describe('Generate material', () => {
  it('opens from the panel and asks what the learner would like', async () => {
    const { dialog } = await openDialog()

    const field = textArea(dialog)
    expect(field).toBeInstanceOf(HTMLTextAreaElement)
    expect(field).toHaveValue('')
    expect(field).toHaveAttribute('placeholder', PLACEHOLDER)
    await waitFor(() => {
      expect(field).toHaveFocus()
    })
    expect(dialog).toHaveTextContent(counter(0))
    expect(send(dialog)).toBeDisabled()
  })

  it('can Send only once something is written', async () => {
    const { user, dialog } = await openDialog()

    // Spaces are nothing to ask for: the api would refuse them.
    await user.type(textArea(dialog), '   ')
    expect(send(dialog)).toBeDisabled()

    await user.type(textArea(dialog), 'Exercises')
    expect(send(dialog)).toBeEnabled()

    await user.clear(textArea(dialog))
    expect(send(dialog)).toBeDisabled()
  })

  it('counts the characters, and takes at most 500', async () => {
    const { user, dialog } = await openDialog()

    await user.type(textArea(dialog), PLACEHOLDER)
    expect(dialog).toHaveTextContent(counter(PLACEHOLDER.length))

    await user.clear(textArea(dialog))
    await user.click(textArea(dialog))
    await user.paste('a'.repeat(LIMIT + 100))

    expect(textArea(dialog)).toHaveValue('a'.repeat(LIMIT))
    expect(dialog).toHaveTextContent(counter(LIMIT))
    expect(send(dialog)).toBeEnabled()
  })

  it('sends the request, closes, and says it was requested', async () => {
    const { user, api, dialog } = await openDialog()
    // A live region is only heard if it was there before it speaks.
    const regions = liveRegions()

    await user.type(textArea(dialog), WANTED)
    await user.click(send(dialog))

    await closed()
    expect(api.sent.get(REQUEST_ROUTE)).toEqual([{ text: WANTED }])
    const region = await announced(ANNOUNCEMENT)
    expect(regions).toContain(region)
    // Focus goes back where it was.
    await waitFor(() => {
      expect(generate()).toHaveFocus()
    })
    // The request waits for the note-taker, and the status line says so.
    await waitFor(() => {
      expect(panel()).toHaveTextContent(phrase('The note-taker is working on 1 request'))
    })
  })

  it.each([
    {
      case: 'the api refuses it',
      reply: () => Response.json({ detail: unusableFolder() }, { status: 422 }),
      says: unusableFolder(),
    },
    {
      case: 'the api cannot be reached',
      reply: unreachable,
      says: 'Could not reach the api. Is it running?',
    },
  ])('stays open and says why when $case, and sends once it can', async ({ reply, says }) => {
    let failing = true
    const api = fakeApi({ requestMaterial: () => (failing ? reply() : undefined) })
    const { user, dialog } = await openDialog(api)

    await user.type(textArea(dialog), WANTED)
    await user.click(send(dialog))

    await waitFor(() => {
      expect(dialog).toHaveTextContent(says)
    })
    expect(dialogShown()).toBe(dialog)
    expect(textArea(dialog)).toHaveValue(WANTED)
    expect(saysRequested()).toBe(false)

    // The api is back: Send again.
    failing = false
    await waitFor(() => {
      expect(send(dialog)).toBeEnabled()
    })
    await user.click(send(dialog))

    await closed()
    await announced(ANNOUNCEMENT)
    expect(api.sent.get(REQUEST_ROUTE)).toEqual([{ text: WANTED }, { text: WANTED }])
  })

  it('closes with Escape without sending anything', async () => {
    const { user, api, dialog } = await openDialog()

    await user.type(textArea(dialog), WANTED)
    await user.keyboard('{Escape}')

    await closed()
    expect(api.calls(REQUEST_ROUTE)).toBe(0)
    expect(saysRequested()).toBe(false)
    await waitFor(() => {
      expect(generate()).toHaveFocus()
    })
  })
})

describe('Generate material: the audit', () => {
  /** The dialog opened again from the panel. */
  async function reopen(user: UserEvent) {
    await user.click(generate())
    return screen.findByRole('dialog', { name: 'Generate material' })
  }

  it('the counter describes the field, for a screen reader', async () => {
    const { user, dialog } = await openDialog()

    expect(textArea(dialog)).toHaveAccessibleDescription(counter(0))

    await user.type(textArea(dialog), WANTED)

    expect(textArea(dialog)).toHaveAccessibleDescription(counter(WANTED.length))
  })

  it('sends the text without the spaces and blank lines around it, and keeps the lines inside', async () => {
    const { user, api, dialog } = await openDialog()

    await user.type(textArea(dialog), `  {Enter}Exercises on get{Enter}and on take  {Enter}{Enter}`)
    await user.click(send(dialog))

    await closed()
    expect(api.sent.get(REQUEST_ROUTE)).toEqual([{ text: 'Exercises on get\nand on take' }])
  })

  // Send is disabled then, but the form itself must not send spaces either (the api refuses them).
  it('sends nothing when the form is submitted with only spaces written', async () => {
    const { user, api, dialog } = await openDialog()
    await user.type(textArea(dialog), '   ')
    const form = textArea(dialog).closest('form')
    if (!form) throw new Error('the field is not in a form')

    fireEvent.submit(form)
    await pause()

    expect(api.calls(REQUEST_ROUTE)).toBe(0)
    expect(dialogShown()).toBe(dialog)
    expect(saysRequested()).toBe(false)
  })

  it('sends all 500 characters when the learner writes that many', async () => {
    const { user, api, dialog } = await openDialog()

    await user.click(textArea(dialog))
    await user.paste('b'.repeat(LIMIT + 1))
    await user.click(send(dialog))

    await closed()
    expect(api.sent.get(REQUEST_ROUTE)).toEqual([{ text: 'b'.repeat(LIMIT) }])
  })

  it('locks Send and shows it is busy while the request is on its way, then closes', async () => {
    const { user, api, dialog } = await openDialog()
    const request = holding(api, REQUEST_ROUTE)
    await user.type(textArea(dialog), WANTED)
    // Send has no icon of its own: one appears only while it sends.
    expect(send(dialog).querySelector('svg')).toBeNull()

    await user.click(send(dialog))

    await waitFor(() => {
      expect(send(dialog)).toBeDisabled()
    })
    expect(send(dialog).querySelector('svg')).not.toBeNull()
    expect(request.arrived).toHaveLength(1)
    // Pressed again: nothing more is sent, and the dialog waits.
    await user.click(send(dialog))
    expect(request.arrived).toHaveLength(1)
    expect(dialogShown()).toBe(dialog)
    expect(saysRequested()).toBe(false)

    request.release()

    await closed()
    await announced(ANNOUNCEMENT)
    expect(api.sent.get(REQUEST_ROUTE)).toEqual([{ text: WANTED }])
  })

  it('closed with Escape while it sends: the request still goes once, and is announced', async () => {
    const { user, api, dialog } = await openDialog()
    const request = holding(api, REQUEST_ROUTE)
    await user.type(textArea(dialog), WANTED)
    await user.click(send(dialog))
    await waitFor(() => {
      expect(request.arrived).toHaveLength(1)
    })

    await user.keyboard('{Escape}')
    await closed()
    request.release()

    await announced(ANNOUNCEMENT)
    await waitFor(() => {
      expect(panel()).toHaveTextContent(phrase('The note-taker is working on 1 request'))
    })
    expect(api.sent.get(REQUEST_ROUTE)).toEqual([{ text: WANTED }])
    // It was sent: opening the dialog again starts with an empty field.
    const again = await reopen(user)
    expect(textArea(again)).toHaveValue('')
    expect(send(again)).toBeDisabled()
  })

  it('opened again after a request was sent, starts with an empty field', async () => {
    const { user, dialog } = await openDialog()
    await user.type(textArea(dialog), WANTED)
    await user.click(send(dialog))
    await closed()

    const again = await reopen(user)

    expect(textArea(again)).toHaveValue('')
    expect(again).toHaveTextContent(counter(0))
    expect(send(again)).toBeDisabled()
  })

  it('opened again after an error, no longer shows the error', async () => {
    const api = fakeApi({
      requestMaterial: () => Response.json({ detail: unusableFolder() }, { status: 422 }),
    })
    const { user, dialog } = await openDialog(api)
    await user.type(textArea(dialog), WANTED)
    await user.click(send(dialog))
    await waitFor(() => {
      expect(dialog).toHaveTextContent(unusableFolder())
    })
    await user.keyboard('{Escape}')
    await closed()

    const again = await reopen(user)

    expect(again).not.toHaveTextContent(unusableFolder())
    expect(within(again).queryByRole('alert')).not.toBeInTheDocument()
  })

  // A live region speaks when its content changes: the same words set again say nothing.
  it('announces a second request too', async () => {
    const { user, dialog } = await openDialog()
    await user.type(textArea(dialog), WANTED)
    await user.click(send(dialog))
    await closed()
    const region = await announced(ANNOUNCEMENT)

    const again = await reopen(user)
    await user.type(textArea(again), 'Exercises on articles')
    let changes = 0
    const observer = new MutationObserver((records) => {
      changes += records.length
    })
    observer.observe(region, { childList: true, characterData: true, subtree: true })
    try {
      await user.click(send(again))
      await closed()

      await waitFor(() => {
        expect(changes, 'the live region did not change for the second request').toBeGreaterThan(0)
      })
      expect(region).toBeInTheDocument()
      await waitFor(() => {
        expect(region).toHaveTextContent(ANNOUNCEMENT)
      })
    } finally {
      observer.disconnect()
    }
  })
})
