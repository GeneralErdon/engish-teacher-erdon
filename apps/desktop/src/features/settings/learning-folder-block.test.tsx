import { act, screen, waitFor, within } from '@testing-library/react'
import type { UserEvent } from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { Schemas } from '@/lib/api/client'
import { setThemePreference } from '@/lib/theme'
import {
  API_HOME,
  NOTEBOOK,
  NOTES_DIR,
  fakeApi,
  pending,
  unusableFolder,
  type FakeApi,
} from '@/test/fake-api'
import { blurOnDisable } from '@/test/focus-fixup'
import {
  FOLDER_BROWSER_TITLE,
  breadcrumb,
  browseButton,
  browserClosed,
  browserShown,
  expectAt,
  folderButton,
  folderRequests,
  pathsSent,
  shownAt,
  upButton,
  useThisFolder,
} from '@/test/folder-browser'
import { fullText } from '@/test/language-model'
import { pause } from '@/test/panel'
import { PHONE_ON_ANOTHER_SERVER, THIS_PHONE, asPhone, resetTauri } from '@/test/fake-tauri'
import { renderApp } from '@/test/render-app'

import { NOTEBOOK_POLL_MS, notebookQuery } from './use-notebook'

const HINT =
  'Where conversations, notes and study material are saved, on the machine that runs the api.'
const DESCRIPTION =
  'Also create exercises when a mistake keeps coming back, and a guide for each new goal. Off: only what you ask for.'
const NOTICE =
  'Conversations and notes are saved in this folder as plain text, not encrypted like your settings.'
const ERROR_TITLE = 'The note-taker could not finish'
const WHERE_TO_LOOK = 'Check the Notes and Material tasks under Language model.'
const REBUILT =
  "The agent's records in .tutor/ were rebuilt: files already in the folder now count as yours."

/** A folder saved in Settings, with automatic material on. */
const SAVED_FOLDER = `${API_HOME}/english`

const PAST_SIMPLE: Schemas['FailedRequestView'] = {
  id: 'r1',
  text: 'Exercises on the past simple',
  error: 'The Material provider did not answer: Could not connect to http://localhost:11434.',
}
const PHRASAL_VERBS: Schemas['FailedRequestView'] = {
  id: 'r2',
  text: 'A guide to phrasal verbs',
  error: 'The Material model did not answer in JSON.',
}

/** An api whose notebook view is `NOTEBOOK` with `change`. */
function withNotebook(change: Partial<Schemas['NotebookView']>, api: FakeApi = fakeApi()) {
  api.notebook = { ...NOTEBOOK, ...change }
  return api
}

const savedFolder = () =>
  withNotebook({ folder: SAVED_FOLDER, folder_source: 'saved', auto_material: true })

/** Settings, once the Learning folder block has its view. */
async function openFolder(api: FakeApi = fakeApi()) {
  const view = renderApp('/settings', api)
  await screen.findByRole('heading', { name: 'Learning folder', level: 3 })
  await screen.findByRole('switch', { name: 'Automatic material' })
  return view
}

const folderField = () => screen.getByRole('textbox', { name: 'Folder' })
const automatic = () => screen.getByRole('switch', { name: 'Automatic material' })
/** With no provider form open, the block's Save is the only one in Settings. */
const save = () => screen.getByRole('button', { name: 'Save' })
const useDefault = () => screen.queryByRole('button', { name: 'Use default' })
const failedList = () => screen.queryByRole('list', { name: 'Requests that failed' })

/** The live region (`role="status"`) that says `text`. */
function announced(text: string) {
  return waitFor(() => {
    const region = screen.getAllByRole('status').find((status) => status.textContent.includes(text))
    if (!region) throw new Error(`No status says "${text}"`)
    return region
  })
}

describe('Learning folder', () => {
  it('shows the effective folder and the plain-text notice', async () => {
    await openFolder()

    // Nothing saved: the field is empty, with the folder in use as its placeholder.
    expect(folderField()).toHaveValue('')
    expect(folderField()).toHaveAttribute('placeholder', NOTES_DIR)
    expect(folderField()).toHaveAccessibleDescription(expect.stringContaining(HINT))
    expect(folderField()).not.toHaveAttribute('aria-invalid', 'true')
    expect(save()).toBeInTheDocument()
    expect(useDefault()).not.toBeInTheDocument()
    expect(screen.getByText(NOTICE)).toBeInTheDocument()

    expect(automatic()).toHaveAttribute('aria-checked', 'false')
    expect(automatic()).toHaveAccessibleDescription(DESCRIPTION)

    // Nothing waiting, failed or rebuilt: nothing more to say.
    expect(screen.queryByText(/waiting/)).not.toBeInTheDocument()
    expect(screen.queryByText(ERROR_TITLE)).not.toBeInTheDocument()
    expect(screen.queryByText(WHERE_TO_LOOK)).not.toBeInTheDocument()
    expect(failedList()).not.toBeInTheDocument()
    expect(screen.queryByText('Requests that failed')).not.toBeInTheDocument()
    expect(screen.queryByText(fullText(REBUILT))).not.toBeInTheDocument()
  })

  it('shows a saved folder in the field, with Use default', async () => {
    await openFolder(savedFolder())

    expect(folderField()).toHaveValue(SAVED_FOLDER)
    expect(useDefault()).toBeInTheDocument()
    expect(automatic()).toHaveAttribute('aria-checked', 'true')
  })

  it('saves a folder and shows it as saved', async () => {
    const { user, api, queryClient } = await openFolder()

    await user.type(folderField(), '/tmp/x')
    await user.click(save())

    expect(await screen.findByRole('button', { name: 'Use default' })).toBeInTheDocument()
    expect(api.sent.get('PUT /v1/notebook')).toEqual([{ folder: '/tmp/x', auto_material: false }])
    expect(api.notebook).toMatchObject({ folder: '/tmp/x', folder_source: 'saved' })
    expect(folderField()).toHaveValue('/tmp/x')
    expect(folderField()).not.toHaveAttribute('aria-invalid', 'true')
    expect(automatic()).toHaveAttribute('aria-checked', 'false')
    // The PUT answers with the whole view, and that is what Settings holds now.
    await waitFor(() => {
      expect(queryClient.getQueryData(notebookQuery.queryKey)).toEqual(api.notebook)
    })
  })

  it('shows the folder as the api saved it: ~ expanded, the trailing slash gone', async () => {
    const { user, api } = await openFolder()

    await user.type(folderField(), '~/english/')
    await user.click(save())

    expect(await screen.findByRole('button', { name: 'Use default' })).toBeInTheDocument()
    expect(api.sent.get('PUT /v1/notebook')).toEqual([
      { folder: '~/english/', auto_material: false },
    ])
    expect(folderField()).toHaveValue(SAVED_FOLDER)
  })

  it('use default sends folder null', async () => {
    const api = savedFolder()
    const { user } = await openFolder(api)

    await user.click(screen.getByRole('button', { name: 'Use default' }))

    await waitFor(() => {
      expect(useDefault()).not.toBeInTheDocument()
    })
    // Only the folder changes: automatic material stays on.
    expect(api.sent.get('PUT /v1/notebook')).toEqual([{ folder: null, auto_material: true }])
    expect(api.notebook).toMatchObject({ folder: NOTES_DIR, folder_source: 'environment' })
    expect(folderField()).toHaveValue('')
    expect(folderField()).toHaveAttribute('placeholder', NOTES_DIR)
    expect(automatic()).toHaveAttribute('aria-checked', 'true')
  })

  it('shows a 422 detail under the field', async () => {
    const api = fakeApi()
    api.unusableFolders.add('/root/notes')
    const { user } = await openFolder(api)

    // Saved from the field itself: Enter, and the focus never leaves it.
    await user.type(folderField(), '/root/notes{Enter}')

    expect(await screen.findByText(unusableFolder())).toBeInTheDocument()
    expect(folderField()).toHaveAttribute('aria-invalid', 'true')
    expect(folderField()).toHaveAccessibleDescription(expect.stringContaining(unusableFolder()))
    expect(folderField()).toHaveFocus()

    // Nothing was saved; the learner's text stays, to be fixed.
    expect(api.sent.get('PUT /v1/notebook')).toEqual([
      { folder: '/root/notes', auto_material: false },
    ])
    expect(api.notebook).toEqual(NOTEBOOK)
    expect(folderField()).toHaveValue('/root/notes')
    expect(useDefault()).not.toBeInTheDocument()
  })

  it('toggles automatic material', async () => {
    const { user, api } = await openFolder()

    await user.click(automatic())

    await waitFor(() => {
      expect(api.sent.get('PUT /v1/notebook')).toEqual([{ folder: null, auto_material: true }])
    })
    await waitFor(() => {
      expect(automatic()).toHaveAttribute('aria-checked', 'true')
    })
    expect(api.notebook.auto_material).toBe(true)
    expect(api.notebook.folder_source).toBe('environment')
  })

  it('keeps the saved folder when it toggles automatic material', async () => {
    const api = savedFolder()
    const { user } = await openFolder(api)

    await user.click(automatic())

    await waitFor(() => {
      expect(api.sent.get('PUT /v1/notebook')).toEqual([
        { folder: SAVED_FOLDER, auto_material: false },
      ])
    })
    await waitFor(() => {
      expect(automatic()).toHaveAttribute('aria-checked', 'false')
    })
    expect(api.notebook).toMatchObject({ folder: SAVED_FOLDER, folder_source: 'saved' })
  })

  it('lists failed requests and dismisses one', async () => {
    const api = withNotebook({ failed_requests: [PAST_SIMPLE, PHRASAL_VERBS] })
    const { user, queryClient } = await openFolder(api)

    const list = failedList()
    expect(list).not.toBeNull()
    const [first, second, ...more] = within(list as HTMLElement).getAllByRole('listitem')
    expect(more).toEqual([])
    if (!first || !second) throw new Error('two failed requests')
    expect(first).toHaveTextContent('“Exercises on the past simple”')
    expect(first).toHaveTextContent(PAST_SIMPLE.error)
    expect(
      within(first).getByRole('button', { name: 'Dismiss “Exercises on the past simple”' }),
    ).toBeInTheDocument()
    expect(second).toHaveTextContent('“A guide to phrasal verbs”')
    expect(second).toHaveTextContent(PHRASAL_VERBS.error)
    expect(
      within(second).getByRole('button', { name: 'Dismiss “A guide to phrasal verbs”' }),
    ).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'Dismiss “Exercises on the past simple”' }))

    await waitFor(() => {
      expect(screen.queryByText('“Exercises on the past simple”')).not.toBeInTheDocument()
    })
    expect(api.calls('DELETE /v1/notebook/requests/r1')).toBe(1)
    expect(
      screen.queryByRole('button', { name: 'Dismiss “Exercises on the past simple”' }),
    ).not.toBeInTheDocument()
    expect(within(failedList() as HTMLElement).getAllByRole('listitem')).toHaveLength(1)
    expect(
      screen.getByRole('button', { name: 'Dismiss “A guide to phrasal verbs”' }),
    ).toBeInTheDocument()
    await announced('Dismissed.')

    // The last one goes, and the list with it.
    await user.click(screen.getByRole('button', { name: 'Dismiss “A guide to phrasal verbs”' }))
    await waitFor(() => {
      expect(failedList()).not.toBeInTheDocument()
    })
    expect(screen.queryByText('Requests that failed')).not.toBeInTheDocument()
    expect(api.calls('DELETE /v1/notebook/requests/r2')).toBe(1)
    expect(api.notebook.failed_requests).toEqual([])
    await waitFor(() => {
      expect(queryClient.getQueryData(notebookQuery.queryKey)).toEqual(api.notebook)
    })
  })

  // Each part only when its count is not zero, singular for one.
  it.each([
    { notes: 1, requests: 0, says: ['1 conversation waiting for notes.'], never: /request|s wa/ },
    { notes: 3, requests: 0, says: ['3 conversations waiting for notes.'], never: /request/ },
    { notes: 0, requests: 1, says: ['1 request waiting.'], never: /conversation|s wa/ },
    { notes: 0, requests: 4, says: ['4 requests waiting.'], never: /conversation/ },
    {
      notes: 2,
      requests: 5,
      says: ['2 conversations waiting for notes.', '5 requests waiting.'],
      never: /conversation waiting|request waiting/,
    },
  ])(
    'status line counts pending notes and requests: $notes notes, $requests requests',
    async ({ notes, requests, says, never }) => {
      await openFolder(withNotebook({ pending_notes: notes, pending_requests: requests }))

      const [firstPart = ''] = says
      const status = await announced(firstPart)
      for (const part of says) expect(status).toHaveTextContent(part)
      expect(status).not.toHaveTextContent(never)
    },
  )

  it("shows the note-taker's last error and where to look", async () => {
    const error = 'The Notes provider did not answer: Could not connect to http://localhost:11434.'
    await openFolder(withNotebook({ pending_notes: 2, last_error: error }))

    const alert = screen.getByText(ERROR_TITLE).closest('[role="alert"]')
    expect(alert).not.toBeNull()
    expect(alert).toHaveTextContent(error)
    expect(alert).toHaveTextContent(WHERE_TO_LOOK)
    // The message first, then where to look.
    const text = alert?.textContent ?? ''
    expect(text.indexOf(error)).toBeLessThan(text.indexOf(WHERE_TO_LOOK))
  })

  it("notes, quietly, that the agent's records were rebuilt", async () => {
    await openFolder(withNotebook({ state_rebuilt: true }))

    const note = screen.getByText(fullText(REBUILT))
    expect(note.closest('[role="alert"]')).toBeNull()
  })
})

// ---------------------------------------------------------------------------------- audit

/** The block itself: a `<section aria-labelledby>` is a region named by its heading. */
const region = () => screen.getByRole('region', { name: 'Learning folder' })
const failure = (status: number, detail: string) => () => Response.json({ detail }, { status })
const dismissPast = () =>
  screen.getByRole('button', { name: 'Dismiss “Exercises on the past simple”' })
const dismissPhrasal = () =>
  screen.getByRole('button', { name: 'Dismiss “A guide to phrasal verbs”' })
const withTwoFailed = (api?: FakeApi) =>
  withNotebook({ failed_requests: [PAST_SIMPLE, PHRASAL_VERBS] }, api)

/** Holds every `route` ("METHOD /path") request until `release()`, counting them as they come. */
function holding(api: FakeApi, route: string) {
  let open: () => void = () => undefined
  const held = new Promise<void>((resolve) => {
    open = resolve
  })
  const arrived: Request[] = []
  vi.stubGlobal('fetch', async (request: Request) => {
    if (`${request.method} ${new URL(request.url).pathname}` === route) {
      arrived.push(request)
      await held
    }
    return api.fetch(request)
  })
  return {
    arrived,
    release: () => {
      open()
    },
  }
}

describe('Learning folder: loading', () => {
  it('shows a placeholder while the folder loads, and nothing to press yet', async () => {
    renderApp('/settings', fakeApi({ notebook: pending }))
    await screen.findByRole('heading', { name: 'Learning folder', level: 3 })

    const block = within(region())
    expect(block.getByLabelText('Loading')).toBeInTheDocument()
    expect(block.queryByRole('textbox')).not.toBeInTheDocument()
    expect(block.queryByRole('switch')).not.toBeInTheDocument()
    expect(block.queryByRole('button')).not.toBeInTheDocument()
    expect(block.queryByRole('status')).not.toBeInTheDocument()
  })

  it('says why the folder could not load, and loads it on Try again', async () => {
    let down = true
    const api = fakeApi({
      notebook: () =>
        down
          ? Response.json({ detail: 'The notebook is not available.' }, { status: 503 })
          : undefined,
    })
    const { user } = renderApp('/settings', api)
    await screen.findByRole('heading', { name: 'Learning folder', level: 3 })

    const block = within(region())
    expect(await block.findByRole('alert')).toHaveTextContent('The notebook is not available.')
    expect(block.queryByRole('switch')).not.toBeInTheDocument()
    expect(block.queryByRole('textbox')).not.toBeInTheDocument()
    // The rest of Learning is not held back by the folder.
    expect(screen.getByRole('radiogroup', { name: 'Level' })).toBeInTheDocument()

    down = false
    await user.click(block.getByRole('button', { name: 'Try again' }))

    expect(await block.findByRole('switch', { name: 'Automatic material' })).toBeInTheDocument()
    expect(block.queryByRole('alert')).not.toBeInTheDocument()
    expect(block.getByRole('textbox', { name: 'Folder' })).toHaveAttribute('placeholder', NOTES_DIR)
    expect(api.calls('GET /v1/notebook')).toBe(2)
  })
})

describe('Learning folder: saving', () => {
  it('shows the folder in use as a placeholder only while it comes from the environment', async () => {
    await openFolder(savedFolder())

    expect(folderField()).toHaveValue(SAVED_FOLDER)
    expect(folderField()).not.toHaveAttribute('placeholder')
  })

  it('clearing a saved folder and pressing Save goes back to the default', async () => {
    const api = savedFolder()
    const { user } = await openFolder(api)

    await user.clear(folderField())
    await user.click(save())

    await waitFor(() => {
      expect(useDefault()).not.toBeInTheDocument()
    })
    expect(api.sent.get('PUT /v1/notebook')).toEqual([{ folder: null, auto_material: true }])
    expect(api.notebook).toMatchObject({ folder: NOTES_DIR, folder_source: 'environment' })
    expect(folderField()).toHaveValue('')
    expect(folderField()).toHaveAttribute('placeholder', NOTES_DIR)
    expect(automatic()).toHaveAttribute('aria-checked', 'true')
  })

  it('sends the folder without the spaces around it; only spaces means the default', async () => {
    const api = fakeApi()
    const { user } = await openFolder(api)

    await user.type(folderField(), '   {Enter}')
    await waitFor(() => {
      expect(api.sent.get('PUT /v1/notebook')).toHaveLength(1)
    })
    await user.clear(folderField())
    await user.type(folderField(), '  /tmp/x  {Enter}')

    expect(await screen.findByRole('button', { name: 'Use default' })).toBeInTheDocument()
    expect(api.sent.get('PUT /v1/notebook')).toEqual([
      { folder: null, auto_material: false },
      { folder: '/tmp/x', auto_material: false },
    ])
    expect(folderField()).toHaveValue('/tmp/x')
  })

  it('locks Save, Use default and the switch while it saves, with a spinner on Save', async () => {
    const api = savedFolder()
    const { user } = await openFolder(api)
    const put = holding(api, 'PUT /v1/notebook')

    await user.clear(folderField())
    await user.type(folderField(), '/tmp/x')
    await user.click(save())

    await waitFor(() => {
      expect(save()).toBeDisabled()
    })
    expect(useDefault()).toBeDisabled()
    expect(automatic()).toBeDisabled()
    expect(save().querySelector('svg.animate-spin')).not.toBeNull()
    // The field stays editable: only what would send a second save is locked.
    expect(folderField()).toBeEnabled()

    put.release()

    await waitFor(() => {
      expect(save()).toBeEnabled()
    })
    expect(useDefault()).toBeEnabled()
    expect(automatic()).toBeEnabled()
    expect(save().querySelector('svg.animate-spin')).toBeNull()
    expect(folderField()).toHaveValue('/tmp/x')
  })

  it('sends one PUT however often Enter or Save is pressed while it saves', async () => {
    const api = fakeApi()
    const { user } = await openFolder(api)
    const put = holding(api, 'PUT /v1/notebook')

    await user.type(folderField(), '/tmp/x{Enter}')
    await waitFor(() => {
      expect(save()).toBeDisabled()
    })
    await user.keyboard('{Enter}{Enter}')
    await user.click(save())
    expect(put.arrived).toHaveLength(1)

    put.release()

    expect(await screen.findByRole('button', { name: 'Use default' })).toBeInTheDocument()
    expect(api.sent.get('PUT /v1/notebook')).toEqual([{ folder: '/tmp/x', auto_material: false }])
  })

  it('the error goes once the folder is fixed and saved', async () => {
    const api = fakeApi()
    api.unusableFolders.add('/root/notes')
    const { user } = await openFolder(api)

    await user.type(folderField(), '/root/notes{Enter}')
    expect(await screen.findByText(unusableFolder())).toBeInTheDocument()

    await user.clear(folderField())
    await user.type(folderField(), '/tmp/x{Enter}')

    expect(await screen.findByRole('button', { name: 'Use default' })).toBeInTheDocument()
    expect(screen.queryByText(unusableFolder())).not.toBeInTheDocument()
    expect(folderField()).not.toHaveAttribute('aria-invalid', 'true')
    expect(folderField()).toHaveValue('/tmp/x')
  })

  // The implementer's ruling: the switch saves the folder already saved, never what is typed.
  it.each([
    { source: 'environment', make: () => fakeApi(), folder: null, on: false },
    { source: 'saved', make: savedFolder, folder: SAVED_FOLDER, on: true },
  ])(
    'the switch sends the saved folder, never the unsaved draft ($source)',
    async ({ make, folder, on }) => {
      const api = make()
      const { user } = await openFolder(api)
      const hadUseDefault = useDefault() !== null

      await user.clear(folderField())
      await user.type(folderField(), '/tmp/not-saved-yet')
      await user.click(automatic())

      await waitFor(() => {
        expect(automatic()).toHaveAttribute('aria-checked', String(!on))
      })
      expect(api.sent.get('PUT /v1/notebook')).toEqual([{ folder, auto_material: !on }])
      expect(api.notebook.folder).toBe(folder ?? NOTES_DIR)
      // The draft is still there, still unsaved.
      expect(folderField()).toHaveValue('/tmp/not-saved-yet')
      expect(useDefault() !== null).toBe(hadUseDefault)
    },
  )
})

describe('Learning folder: when a toggle fails', () => {
  it('a 422 for the saved folder leaves the switch as it was and says why under the folder', async () => {
    const api = savedFolder()
    const { user } = await openFolder(api)
    // The saved folder went away after Settings loaded (a drive unplugged, a permission changed).
    api.unusableFolders.add(SAVED_FOLDER)

    await user.click(automatic())

    const reason = await screen.findByText(unusableFolder())
    expect(reason).toHaveAttribute('role', 'alert')
    expect(automatic()).toHaveAttribute('aria-checked', 'true')
    expect(automatic()).toBeEnabled()
    expect(folderField()).toHaveAttribute('aria-invalid', 'true')
    expect(folderField()).toHaveAccessibleDescription(expect.stringContaining(unusableFolder()))
    expect(api.notebook).toMatchObject({ folder: SAVED_FOLDER, auto_material: true })
  })

  it('a toggle that fails for another reason says why, without marking the folder invalid', async () => {
    const api = fakeApi({ saveNotebook: failure(500, 'The settings could not be saved.') })
    const { user } = await openFolder(api)

    await user.click(automatic())

    const reason = await screen.findByText('The settings could not be saved.')
    expect(reason.closest('[role="alert"]')).not.toBeNull()
    expect(automatic()).toHaveAttribute('aria-checked', 'false')
    // Nothing is wrong with the folder: the field is not marked invalid for it.
    expect(folderField()).not.toHaveAttribute('aria-invalid', 'true')
  })
})

describe('Learning folder: failed requests', () => {
  it('a dismissal the api refuses says why, keeps the request, and can be tried again', async () => {
    let refuse = true
    const api = withTwoFailed(
      fakeApi({
        dismissRequest: () => (refuse ? failure(422, unusableFolder())() : undefined),
      }),
    )
    const { user } = await openFolder(api)

    await user.click(dismissPast())

    const reason = await within(region()).findByText(unusableFolder())
    expect(reason).toHaveAttribute('role', 'alert')
    expect(within(failedList() as HTMLElement).getAllByRole('listitem')).toHaveLength(2)
    expect(dismissPast()).toBeEnabled()
    expect(within(region()).getByRole('status')).not.toHaveTextContent('Dismissed.')

    refuse = false
    await user.click(dismissPast())

    await announced('Dismissed.')
    expect(screen.queryByText(unusableFolder())).not.toBeInTheDocument()
    expect(within(failedList() as HTMLElement).getAllByRole('listitem')).toHaveLength(1)
    expect(api.calls('DELETE /v1/notebook/requests/r1')).toBe(2)
  })

  it('locks Dismiss while a request is dismissed: one DELETE however often it is pressed', async () => {
    const api = withTwoFailed()
    const { user } = await openFolder(api)
    const dismissal = holding(api, 'DELETE /v1/notebook/requests/r1')

    await user.click(dismissPast())
    await waitFor(() => {
      expect(dismissPast()).toBeDisabled()
    })
    expect(dismissPhrasal()).toBeDisabled()
    await user.click(dismissPast())
    expect(dismissal.arrived).toHaveLength(1)

    dismissal.release()

    await waitFor(() => {
      expect(screen.queryByText('“Exercises on the past simple”')).not.toBeInTheDocument()
    })
    expect(dismissPhrasal()).toBeEnabled()
    expect(api.calls('DELETE /v1/notebook/requests/r1')).toBe(1)
  })

  it('says Dismissed. once: the next change clears it', async () => {
    const api = withTwoFailed()
    const { user } = await openFolder(api)

    await user.click(dismissPast())
    const status = await announced('Dismissed.')
    await user.click(automatic())

    await waitFor(() => {
      expect(automatic()).toHaveAttribute('aria-checked', 'true')
    })
    expect(status).not.toHaveTextContent('Dismissed.')
  })
})

describe('Learning folder: keyboard and screen reader', () => {
  // As in a browser: a control that becomes disabled while focused loses focus.
  let stopBlurring: () => void = () => undefined
  beforeEach(() => {
    stopBlurring = blurOnDisable()
  })
  afterEach(() => {
    stopBlurring()
  })

  /** The folder form's controls: where focus belongs after the folder is saved or reset. */
  const folderControls = () =>
    [folderField(), save(), screen.queryByRole('button', { name: 'Use default' })].filter(Boolean)

  it('Enter in the field saves the folder and leaves focus in the field', async () => {
    const { user } = await openFolder()

    await user.type(folderField(), '/tmp/x{Enter}')

    expect(await screen.findByRole('button', { name: 'Use default' })).toBeInTheDocument()
    expect(folderField()).toHaveFocus()
  })

  it('Save leaves focus in the folder form once the folder is saved', async () => {
    const { user } = await openFolder()

    await user.type(folderField(), '/tmp/x')
    await user.click(save())

    expect(await screen.findByRole('button', { name: 'Use default' })).toBeInTheDocument()
    expect(folderControls()).toContain(document.activeElement)
  })

  it('Use default leaves focus in the folder form, not on the page', async () => {
    const { user } = await openFolder(savedFolder())

    useDefault()?.focus()
    await user.keyboard('{Enter}')

    await waitFor(() => {
      expect(useDefault()).not.toBeInTheDocument()
    })
    expect(folderControls()).toContain(document.activeElement)
  })

  it('a folder refused from the Save button puts focus in the field, to fix it', async () => {
    const api = fakeApi()
    api.unusableFolders.add('/root/notes')
    const { user } = await openFolder(api)

    await user.type(folderField(), '/root/notes')
    await user.click(save())

    expect(await screen.findByText(unusableFolder())).toBeInTheDocument()
    expect(folderField()).toHaveFocus()
  })

  it('the switch keeps focus while its change is saved, so Space works again', async () => {
    const { user, api } = await openFolder()
    const put = holding(api, 'PUT /v1/notebook')

    automatic().focus()
    await user.keyboard(' ')
    // Locked while it saves (no second PUT), and still where the keyboard user left it.
    await waitFor(() => {
      expect(put.arrived).toHaveLength(1)
    })
    await waitFor(() => {
      expect(automatic()).toBeDisabled()
    })
    put.release()
    await waitFor(() => {
      expect(automatic()).toHaveAttribute('aria-checked', 'true')
    })
    expect(automatic()).toHaveFocus()

    await user.keyboard(' ')
    await waitFor(() => {
      expect(automatic()).toHaveAttribute('aria-checked', 'false')
    })
    expect(api.sent.get('PUT /v1/notebook')).toEqual([
      { folder: null, auto_material: true },
      { folder: null, auto_material: false },
    ])
  })

  it('dismissing moves focus to the other request, and the last one leaves it in the block', async () => {
    const api = withTwoFailed()
    const { user } = await openFolder(api)

    dismissPast().focus()
    await user.keyboard('{Enter}')
    await waitFor(() => {
      expect(screen.queryByText('“Exercises on the past simple”')).not.toBeInTheDocument()
    })
    expect(dismissPhrasal()).toHaveFocus()

    // The keyboard user goes on: Enter again dismisses the next one.
    await user.keyboard('{Enter}')
    await waitFor(() => {
      expect(failedList()).not.toBeInTheDocument()
    })
    expect(api.notebook.failed_requests).toEqual([])
    expect(document.activeElement).not.toBe(document.body)
    expect(region()).toContainElement(document.activeElement as HTMLElement)
  })

  it('the status region changes only when what it says changes', async () => {
    const api = withNotebook({ pending_notes: 2 })
    const { user, queryClient } = await openFolder(api)
    const status = within(region()).getByRole('status')
    expect(status).toHaveTextContent('2 conversations waiting for notes.')
    const changes: MutationRecord[] = []
    const observer = new MutationObserver((records) => {
      changes.push(...records)
    })
    observer.observe(status, { childList: true, characterData: true, subtree: true })
    try {
      // Typing, a toggle and a refetch that brings the same counts: nothing to say again.
      await user.type(folderField(), '/tmp/x')
      await user.click(automatic())
      await waitFor(() => {
        expect(automatic()).toHaveAttribute('aria-checked', 'true')
      })
      await act(() => queryClient.invalidateQueries({ queryKey: notebookQuery.queryKey }))
      expect(changes).toEqual([])
      expect(status).toBeInTheDocument()

      // A note is written: the region says the new count.
      api.notebook = { ...api.notebook, pending_notes: 1 }
      await act(() => queryClient.invalidateQueries({ queryKey: notebookQuery.queryKey }))
      await waitFor(() => {
        expect(status).toHaveTextContent('1 conversation waiting for notes.')
      })
      expect(changes.length).toBeGreaterThan(0)
    } finally {
      observer.disconnect()
    }
  })
})

describe('Learning folder: 390 px and dark mode', () => {
  const LONG_URL = 'http://gpu-box.home.arpa:11434/v1/chat/completions?model=gemma4-31b-instruct'
  const LONG: Schemas['FailedRequestView'] = {
    id: 'r3',
    text: `Ejercicios sobre ${LONG_URL}`,
    error: `The Material provider did not answer: Could not connect to ${LONG_URL}.`,
  }
  const LAST_ERROR = `The Notes provider did not answer: Could not connect to ${LONG_URL}.`
  /** Every part of the block at once. */
  const everything = () =>
    withNotebook({
      folder: `${API_HOME}/${'very-long-folder-name-'.repeat(8)}`,
      folder_source: 'saved',
      auto_material: true,
      pending_notes: 2,
      pending_requests: 1,
      failed_requests: [PAST_SIMPLE, LONG],
      last_error: LAST_ERROR,
      state_rebuilt: true,
    })

  /** Whether `element` or one above it has one of `classes` (overflow-wrap and word-break inherit). */
  function inherits(element: Element, classes: string[]) {
    for (let node: Element | null = element; node; node = node.parentElement) {
      if (classes.some((name) => node.classList.contains(name))) return true
    }
    return false
  }

  it('stacks its rows on a phone and wraps long words instead of widening the page', async () => {
    await openFolder(everything())

    // Failed requests: the text above its Dismiss on a phone, side by side from `sm`.
    const items = within(failedList() as HTMLElement).getAllByRole('listitem')
    const item = items.at(-1) as HTMLElement
    expect(item).toHaveClass('flex-col', 'sm:flex-row')
    const words = ['break-words', 'wrap-anywhere', 'break-all']
    expect(inherits(within(item).getByText(`“${LONG.text}”`), words)).toBe(true)
    expect(inherits(within(item).getByText(LONG.error), words)).toBe(true)

    // Save and Use default stack, Save first, and line up at the end from `sm`.
    const buttons = save().parentElement as HTMLElement
    expect(buttons).toContainElement(useDefault())
    expect(buttons).toHaveClass('flex-col-reverse', 'sm:flex-row')
    // The switch keeps its size beside a description that wraps.
    expect(automatic()).toHaveClass('shrink-0')

    // The note-taker's error sits in the Alert's grid, whose column grows to the longest word:
    // `break-words` is not enough there (checked in Chromium at 390 px), only breaking anywhere.
    expect(inherits(screen.getByText(LAST_ERROR), ['wrap-anywhere', 'break-all'])).toBe(true)
  })

  it('in dark mode every colour comes from the theme', async () => {
    const api = everything()
    api.unusableFolders.add(`${API_HOME}/elsewhere`)
    const { user } = await openFolder(api)
    try {
      const theme = screen.getByRole('radiogroup', { name: 'Theme' })
      await user.click(within(theme).getByRole('radio', { name: 'Dark' }))
      expect(document.documentElement).toHaveClass('dark')

      // The error state too.
      await user.clear(folderField())
      await user.type(folderField(), '~/elsewhere{Enter}')
      expect(await screen.findByText(unusableFolder())).toBeInTheDocument()

      const palette =
        /(?:^|[\s:])(?:bg|text|border|ring|fill|stroke|outline|divide|shadow|placeholder|caret|accent|decoration)-(?:white|black|(?:slate|gray|zinc|neutral|stone|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose)-\d{2,3})(?:\/\d+)?(?=\s|$)|-\[(?:#|rgb|hsl|oklch)/
      const elements = [region(), ...region().querySelectorAll('*')]
      expect(elements.length).toBeGreaterThan(20)
      for (const element of elements) {
        expect(element.getAttribute('class') ?? '').not.toMatch(palette)
        expect(element.getAttribute('style') ?? '').not.toMatch(/colou?r|background/)
      }
      // The switch's track and thumb are theme colours, on and off.
      expect(automatic()).toHaveClass('bg-primary')
      expect(automatic().firstElementChild).toHaveClass('bg-background')
    } finally {
      setThemePreference('system')
    }
  })
})

describe('Learning folder: a status that keeps up with the note-taker', () => {
  // The note-taker works after a conversation, while Settings may be open or cached: what the
  // block says must not be the view of whenever it was last read.
  const gets = (api: FakeApi) => api.calls('GET /v1/notebook')

  it('reads the status again when Settings opens, even right after a save', async () => {
    const api = fakeApi()
    const { user, router } = await openFolder(api)
    await user.type(folderField(), '/tmp/x')
    await user.click(save())
    await screen.findByRole('button', { name: 'Use default' })
    expect(gets(api)).toBe(1) // the PUT answered with the view: nothing read since

    // Elsewhere, a conversation whose notes failed; then back to Settings, seconds later (the
    // app's queries count as fresh for 30 s).
    await act(() => router.navigate({ to: '/' }))
    await screen.findByRole('heading', { name: 'Speak English with confidence.' })
    const before = gets(api)
    const error = 'Notes for sessions/2026-12-02-1015.md could not be taken: HTTP 500.'
    api.notebook = { ...api.notebook, pending_notes: 1, last_error: error }
    await act(() => router.navigate({ to: '/settings' }))

    await announced('1 conversation waiting for notes.')
    expect(screen.getByText(ERROR_TITLE).closest('[role="alert"]')).toHaveTextContent(error)
    expect(gets(api)).toBe(before + 1)
  })

  it('reads it again every few seconds while something waits, until nothing does', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      const api = withNotebook({ pending_notes: 2, pending_requests: 1 })
      await openFolder(api)
      const status = within(region()).getByRole('status')
      expect(status).toHaveTextContent('2 conversations waiting for notes. 1 request waiting.')
      expect(gets(api)).toBe(1)

      // One note done.
      api.notebook = { ...api.notebook, pending_notes: 1 }
      await act(() => vi.advanceTimersByTimeAsync(NOTEBOOK_POLL_MS))
      await waitFor(() => {
        expect(status).toHaveTextContent('1 conversation waiting for notes. 1 request waiting.')
      })
      expect(gets(api)).toBe(2)

      // Everything done: the counts go, and the status says nothing.
      api.notebook = { ...api.notebook, pending_notes: 0, pending_requests: 0 }
      await act(() => vi.advanceTimersByTimeAsync(NOTEBOOK_POLL_MS))
      await waitFor(() => {
        expect(status).toHaveTextContent(/^$/)
      })
      expect(gets(api)).toBe(3)

      // Nothing waits any more: it stops asking.
      await act(() => vi.advanceTimersByTimeAsync(NOTEBOOK_POLL_MS * 4))
      expect(gets(api)).toBe(3)
    } finally {
      vi.useRealTimers()
    }
  })

  it('does not ask again while nothing waits', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      // A failure on its own is not something waiting: it stays until the next change.
      const api = withNotebook({ last_error: 'The Material model did not answer in JSON.' })
      await openFolder(api)
      expect(within(region()).getByRole('status')).toHaveTextContent(/^$/)

      await act(() => vi.advanceTimersByTimeAsync(NOTEBOOK_POLL_MS * 4))

      expect(gets(api)).toBe(1)
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('Learning folder: browsing for a folder', () => {
  const NOTES = `${API_HOME}/notes`

  /** The folder browser, opened from the block with "Browse…". */
  async function browse(user: UserEvent) {
    await user.click(browseButton())
    return screen.findByRole('dialog', { name: FOLDER_BROWSER_TITLE })
  }

  /** The folder field has focus, and keeps it once the dialog's own focus handling is done. */
  async function fieldKeepsFocus() {
    await waitFor(() => {
      expect(folderField()).toHaveFocus()
    })
    await pause()
    expect(folderField()).toHaveFocus()
  }

  it('Browse… comes right after the folder field, and opens the folder browser', async () => {
    const { user, api } = await openFolder()

    expect(within(region()).getByRole('button', { name: 'Browse…' })).toBe(browseButton())
    folderField().focus()
    await user.tab()
    expect(browseButton()).toHaveFocus()

    await user.keyboard('{Enter}')

    expect(await screen.findByRole('dialog', { name: FOLDER_BROWSER_TITLE })).toBeInTheDocument()
    // Browse… is not the form's submit button.
    expect(api.sent.get('PUT /v1/notebook')).toBeUndefined()
  })

  it('a blank field opens at the folder in use, and sends no path', async () => {
    const { user, api } = await openFolder()
    expect(folderField()).toHaveValue('')

    const dialog = await browse(user)

    await shownAt(dialog, NOTES_DIR)
    expect(folderRequests(api)[0]).toEqual({ query: '', keys: [], path: null })
  })

  it('opens at the folder in the field: the saved one, or what is typed', async () => {
    const { user, api } = await openFolder(savedFolder())

    let dialog = await browse(user)
    await shownAt(dialog, SAVED_FOLDER)
    expect(pathsSent(api)).toEqual([SAVED_FOLDER])
    await user.keyboard('{Escape}')
    await browserClosed()

    await user.clear(folderField())
    await user.type(folderField(), '~/notes')
    dialog = await browse(user)

    await shownAt(dialog, NOTES)
    expect(pathsSent(api).at(-1)).toBe('~/notes')
  })

  it('Use this folder fills the field and focuses it; nothing is saved until Save', async () => {
    const { user, api } = await openFolder()
    await user.type(folderField(), '~')
    const dialog = await browse(user)
    await shownAt(dialog, API_HOME)
    await user.click(folderButton(dialog, 'notes'))
    await shownAt(dialog, NOTES)

    await user.click(useThisFolder(dialog))

    await browserClosed()
    expect(folderField()).toHaveValue(NOTES)
    await fieldKeepsFocus()
    // Picked, not saved.
    expect(api.sent.get('PUT /v1/notebook')).toBeUndefined()
    expect(api.notebook).toEqual(NOTEBOOK)
    expect(useDefault()).not.toBeInTheDocument()

    await user.click(save())

    expect(await screen.findByRole('button', { name: 'Use default' })).toBeInTheDocument()
    expect(api.sent.get('PUT /v1/notebook')).toEqual([{ folder: NOTES, auto_material: false }])
    expect(api.notebook).toMatchObject({ folder: NOTES, folder_source: 'saved' })
    expect(folderField()).toHaveValue(NOTES)
  })

  it('Enter right after picking saves the folder picked', async () => {
    const { user, api } = await openFolder(savedFolder())
    const dialog = await browse(user)
    await shownAt(dialog, SAVED_FOLDER)
    await user.click(upButton(dialog))
    await shownAt(dialog, API_HOME)
    await user.click(folderButton(dialog, 'Documents'))
    await shownAt(dialog, `${API_HOME}/Documents`)
    await user.click(useThisFolder(dialog))
    await browserClosed()
    await fieldKeepsFocus()
    expect(api.sent.get('PUT /v1/notebook')).toBeUndefined()

    await user.keyboard('{Enter}')

    await waitFor(() => {
      expect(api.sent.get('PUT /v1/notebook')).toEqual([
        { folder: `${API_HOME}/Documents`, auto_material: true },
      ])
    })
    await waitFor(() => {
      expect(api.notebook.folder).toBe(`${API_HOME}/Documents`)
    })
    expect(folderField()).toHaveValue(`${API_HOME}/Documents`)
  })

  it.each([
    { how: 'Escape', close: (user: UserEvent) => user.keyboard('{Escape}') },
    {
      how: 'the Close button',
      close: (user: UserEvent) => user.click(screen.getByRole('button', { name: 'Close' })),
    },
  ])('$how leaves the field as it was, and focus goes back to Browse…', async ({ close }) => {
    const { user, api } = await openFolder()
    await user.type(folderField(), '~/notes')
    const dialog = await browse(user)
    await shownAt(dialog, NOTES)
    await user.click(folderButton(dialog, 'Spanish'))
    await shownAt(dialog, `${NOTES}/Spanish`)

    await close(user)

    await browserClosed()
    expect(folderField()).toHaveValue('~/notes')
    await waitFor(() => {
      expect(browseButton()).toHaveFocus()
    })
    expect(api.sent.get('PUT /v1/notebook')).toBeUndefined()
  })

  // ------------------------------------------------------------------------------ audit

  it.each([
    { key: 'Enter', press: '{Enter}' },
    { key: 'Space', press: ' ' },
  ])(
    'keys in the folder browser browse and pick, and never save the settings ($key on Use this folder)',
    async ({ press }) => {
      const { user, api } = await openFolder()
      await user.type(folderField(), '~')
      const dialog = await browse(user)
      await shownAt(dialog, API_HOME)

      folderButton(dialog, 'notes').focus()
      await user.keyboard('{Enter}')
      await shownAt(dialog, NOTES)
      folderButton(dialog, 'Spanish').focus()
      await user.keyboard(' ')
      await shownAt(dialog, `${NOTES}/Spanish`)
      upButton(dialog).focus()
      await user.keyboard('{Enter}')
      await shownAt(dialog, NOTES)
      within(breadcrumb(dialog)).getByRole('button', { name: 'learner' }).focus()
      await user.keyboard('{Enter}')
      await shownAt(dialog, API_HOME)
      await pause()
      expect(api.calls('PUT /v1/notebook')).toBe(0)

      useThisFolder(dialog).focus()
      await user.keyboard(press)

      await browserClosed()
      await fieldKeepsFocus()
      // The key that picked typed nothing into the field, and sent nothing.
      expect(folderField()).toHaveValue(API_HOME)
      expect(api.calls('PUT /v1/notebook')).toBe(0)
      expect(api.notebook).toEqual(NOTEBOOK)
    },
  )

  it('Browse… opens again at the folder just picked', async () => {
    const { user, api } = await openFolder()
    let dialog = await browse(user)
    await shownAt(dialog, NOTES_DIR)
    await user.click(folderButton(dialog, 'sessions'))
    await shownAt(dialog, `${NOTES_DIR}/sessions`)
    await user.click(useThisFolder(dialog))
    await browserClosed()
    await fieldKeepsFocus()

    dialog = await browse(user)

    await shownAt(dialog, `${NOTES_DIR}/sessions`)
    expect(pathsSent(api)).toEqual([null, `${NOTES_DIR}/sessions`, `${NOTES_DIR}/sessions`])
  })

  describe('while the status is read again every few seconds', () => {
    beforeEach(() => {
      vi.useFakeTimers({ shouldAdvanceTime: true })
    })
    afterEach(() => {
      vi.useRealTimers()
    })

    /** One more read of the status, with a new count, once its interval has passed. */
    async function readAgain(api: FakeApi) {
      const reads = api.calls('GET /v1/notebook')
      api.notebook = { ...api.notebook, pending_notes: api.notebook.pending_notes + 1 }
      await act(() => vi.advanceTimersByTimeAsync(NOTEBOOK_POLL_MS))
      await waitFor(() => {
        expect(api.calls('GET /v1/notebook')).toBe(reads + 1)
      })
      await pause()
    }

    it('the folder picked stays in the field, with focus, when the status is read again', async () => {
      const api = withNotebook({ pending_notes: 1 })
      const { user } = await openFolder(api)
      const dialog = await browse(user)
      await shownAt(dialog, NOTES_DIR)
      await user.click(upButton(dialog))
      await shownAt(dialog, '/data')
      await user.click(useThisFolder(dialog))
      await browserClosed()
      await fieldKeepsFocus()

      await readAgain(api)

      await announced('2 conversations waiting for notes.')
      expect(folderField()).toHaveValue('/data')
      expect(folderField()).toHaveFocus()
      expect(api.calls('PUT /v1/notebook')).toBe(0)
    })

    it('a status read while browsing leaves the folder browser where it was', async () => {
      const api = withNotebook({ pending_notes: 1 })
      const { user } = await openFolder(api)
      const dialog = await browse(user)
      await shownAt(dialog, NOTES_DIR)
      await user.click(folderButton(dialog, 'guides'))
      await shownAt(dialog, `${NOTES_DIR}/guides`)
      const focused = document.activeElement

      await readAgain(api)

      expect(browserShown()).toBe(dialog)
      expectAt(dialog, `${NOTES_DIR}/guides`)
      expect(pathsSent(api)).toEqual([null, `${NOTES_DIR}/guides`])
      expect(document.activeElement).toBe(focused)
    })
  })
})

describe('Learning folder: a request dismissed elsewhere', () => {
  it('reads the status again and leaves the list, keeping the other request', async () => {
    const api = withTwoFailed()
    const { user } = await openFolder(api)
    const reads = api.calls('GET /v1/notebook')
    // Dismissed in another window after Settings read the status: the api no longer has it.
    api.notebook = { ...api.notebook, failed_requests: [PHRASAL_VERBS] }

    await user.click(dismissPast())

    await waitFor(() => {
      expect(screen.queryByText('“Exercises on the past simple”')).not.toBeInTheDocument()
    })
    expect(api.calls('DELETE /v1/notebook/requests/r1')).toBe(1)
    expect(api.calls('GET /v1/notebook')).toBe(reads + 1)
    expect(within(failedList() as HTMLElement).getAllByRole('listitem')).toHaveLength(1)
    expect(dismissPhrasal()).toBeEnabled()
  })
})

describe('Learning folder in the phone app', () => {
  afterEach(resetTauri)

  it('the phone has no folder picker', async () => {
    // The api inside the app keeps the notes in the app's own folder: there is no computer's
    // folder to browse.
    asPhone(THIS_PHONE)
    const api = fakeApi()
    await openFolder(api)

    expect(screen.queryByRole('button', { name: 'Browse…' })).not.toBeInTheDocument()
    expect(automatic()).toBeInTheDocument()
    expect(
      api.requests.filter((request) => request.startsWith('GET /v1/notebook/folders')),
    ).toEqual([])
  })

  it('the phone on another server keeps the picker, as the client app does', async () => {
    asPhone(PHONE_ON_ANOTHER_SERVER)
    await openFolder()

    expect(browseButton()).toBeInTheDocument()
  })
})
