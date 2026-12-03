import { waitFor } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { fakeApi, type FakeApi } from '@/test/fake-api'
import {
  chooseAction,
  expectRefused,
  filesColumn,
  findNameField,
  openLibrary,
  queryNameField,
  treeItem,
} from '@/test/library'

const WRITE = 'PUT /v1/library/file'
const FOLDERS = 'POST /v1/library/folders'
const MOVE = 'POST /v1/library/move'

async function newEntry(kind: 'New note' | 'New folder') {
  const view = await openLibrary()
  await view.user.click(filesColumn().getByRole('button', { name: kind }))
  const field = await findNameField()
  return { ...view, field }
}

describe('Name field: committing and cancelling', () => {
  it('says nothing is wrong until something is', async () => {
    const { field } = await newEntry('New note')

    expect(field).not.toHaveAttribute('aria-invalid', 'true')
  })

  it('commits with Enter, once', async () => {
    const { user, api, field } = await newEntry('New folder')

    await user.type(field, 'Peru{Enter}')

    await waitFor(() => {
      expect(treeItem('Peru')).toBeInTheDocument()
    })
    expect(api.calls(FOLDERS)).toBe(1)
    expect(queryNameField()).not.toBeInTheDocument()
  })

  it('cancels with Esc, whatever was typed', async () => {
    const { user, api, field } = await newEntry('New note')

    await user.type(field, 'Half a na')
    await user.keyboard('{Escape}')

    expect(queryNameField()).not.toBeInTheDocument()
    expect(api.calls(WRITE)).toBe(0)
  })
})

describe('Name field: names the library refuses', () => {
  it('refuses an empty name without asking the api', async () => {
    const { user, api, field } = await newEntry('New folder')

    await user.type(field, '   {Enter}')

    expectRefused(field, /empty/i)
    expect(api.calls(FOLDERS)).toBe(0)
  })

  // A slash would make folders on the way: the api takes `Travel/a/b.md` as a path.
  it.each([
    ['a slash', 'Spain/Madrid', /slash/i],
    ['a backslash', 'Spain\\Madrid', /backslash/i],
    ['a leading dot', '.hidden', /dot/i],
  ])('refuses %s without asking the api', async (_case, name, why) => {
    const { user, api, field } = await newEntry('New note')

    await user.type(field, `${name}{Enter}`)

    expectRefused(field, why)
    expect(api.calls(WRITE)).toBe(0)
    expect(Object.keys(api.library.notes).filter((path) => path.includes('Madrid'))).toEqual([])
    // Still there, as typed, to be corrected.
    expect(field).toHaveValue(name)
  })

  it('says a name is too long: at most 120 characters, .md included', async () => {
    const { user, api, field } = await newEntry('New note')
    // With `.md` added, 121 characters.
    const name = 'a'.repeat(118)

    await user.click(field)
    await user.paste(name)
    await user.keyboard('{Enter}')

    await waitFor(() => {
      expectRefused(field, /120 characters/)
    })
    expect(api.library.notes[`${name}.md`]).toBeUndefined()
  })

  it('takes the field back to normal once a refused name is corrected and committed', async () => {
    const { user, api, field } = await newEntry('New folder')

    await user.type(field, 'Travel{Enter}')
    await waitFor(() => {
      expectRefused(field, 'Travel already exists.')
    })
    await user.clear(field)
    await user.type(field, 'Trips{Enter}')

    await waitFor(() => {
      expect(treeItem('Trips')).toBeInTheDocument()
    })
    expect(api.sent.get(FOLDERS)).toEqual([{ path: 'Travel' }, { path: 'Trips' }])
    expect(queryNameField()).not.toBeInTheDocument()
  })
})

describe('Name field: its keys are its own, not the tree', () => {
  it('moves the caret with Home, End and the arrows while naming a new note', async () => {
    const { user, api, router, field } = await newEntry('New note')

    await user.type(
      field,
      'Hotel{Home}My {End}s{ArrowLeft}{ArrowLeft}{ArrowLeft}{ArrowLeft}{ArrowLeft}{ArrowLeft}big ',
    )

    expect(field).toHaveValue('My big Hotels')
    expect(field).toHaveFocus()
    await user.keyboard('{Enter}')

    await waitFor(() => {
      expect(api.sent.get(WRITE)).toEqual([{ path: 'My big Hotels.md', text: '', version: null }])
    })
    await waitFor(() => {
      expect(router.history.location.pathname).toBe('/library/My%20big%20Hotels.md')
    })
  })

  it('renames in place without the tree taking Enter, Home or the arrows', async () => {
    const { user, api, router } = await openLibrary()

    await chooseAction(user, 'Weekly plan', 'Rename')
    const field = await findNameField()
    await waitFor(() => {
      expect(field).toHaveFocus()
    })
    await user.clear(field)
    await user.type(field, 'plan{Home}Monthly {ArrowRight}{End}')

    expect(field).toHaveValue('Monthly plan')
    expect(field).toHaveFocus()
    await user.keyboard('{Enter}')

    await waitFor(() => {
      expect(api.sent.get(MOVE)).toEqual([{ source: 'Weekly plan.md', target: 'Monthly plan.md' }])
    })
    // Enter renamed the note; it did not open it.
    expect(router.history.location.pathname).toBe('/library')
  })
})

describe('Name field: how long a name may be, as the api counts it', () => {
  it('counts an emoji as one character: 117 of them and .md make 120', async () => {
    const { user, api, router, field } = await newEntry('New note')
    const name = '🙂'.repeat(117)

    await user.click(field)
    await user.paste(name)
    await user.keyboard('{Enter}')

    await waitFor(() => {
      expect(router.history.location.pathname).not.toBe('/library')
    })
    expect(field).not.toHaveAttribute('aria-invalid', 'true')
    expect(api.sent.get(WRITE)).toEqual([{ path: `${name}.md`, text: '', version: null }])
    expect(api.library.notes[`${name}.md`]).toBe('')
  })

  it('refuses 118 emoji and .md, without asking the api', async () => {
    const { user, api, field } = await newEntry('New note')

    await user.click(field)
    await user.paste('🙂'.repeat(118))
    await user.keyboard('{Enter}')

    expectRefused(field, 'A name has at most 120 characters, .md included.')
    expect(api.calls(WRITE)).toBe(0)
  })

  it('takes a folder name of 120 characters: a folder has no .md', async () => {
    const { user, api, field } = await newEntry('New folder')
    const name = 'a'.repeat(120)

    await user.click(field)
    await user.paste(name)
    await user.keyboard('{Enter}')

    await waitFor(() => {
      expect(api.sent.get(FOLDERS)).toEqual([{ path: name }])
    })
    await waitFor(() => {
      expect(queryNameField()).not.toBeInTheDocument()
    })
  })

  it('refuses a folder name of 121 characters, saying nothing of .md', async () => {
    const { user, api, field } = await newEntry('New folder')

    await user.click(field)
    await user.paste('a'.repeat(121))
    await user.keyboard('{Enter}')

    expectRefused(field, 'A name has at most 120 characters.')
    expect(field).not.toHaveAccessibleDescription(/\.md/)
    expect(api.calls(FOLDERS)).toBe(0)
  })

  it('leaves out the spaces around a name, before counting and sending it', async () => {
    const { user, api, router, field } = await newEntry('New note')
    // 117 characters and .md: 120 once the spaces are gone.
    const name = 'b'.repeat(117)

    await user.click(field)
    await user.paste(`   ${name}   `)
    await user.keyboard('{Enter}')

    await waitFor(() => {
      expect(router.history.location.pathname).not.toBe('/library')
    })
    expect(api.sent.get(WRITE)).toEqual([{ path: `${name}.md`, text: '', version: null }])
  })

  it('takes away the refusal once the name is changed', async () => {
    const { user, field } = await newEntry('New folder')

    await user.type(field, 'a/b{Enter}')
    expectRefused(field, /slash/i)

    await user.type(field, '{Backspace}')

    expect(field).not.toHaveAttribute('aria-invalid')
    expect(field).not.toHaveAccessibleDescription()
  })
})

describe('Name field: while the name is being sent', () => {
  it('sends it once, however often Enter is pressed', async () => {
    let release: () => void = () => undefined
    const held = new Promise<void>((resolve) => {
      release = resolve
    })
    const api: FakeApi = fakeApi({
      // The api makes the folder once it answers.
      newFolder: () =>
        held.then(() => {
          api.library.folders.push('Peru')
          return new Response(null, { status: 201 })
        }),
    })
    const { user } = await openLibrary('/library', api)
    await user.click(filesColumn().getByRole('button', { name: 'New folder' }))
    const field = await findNameField()

    await user.type(field, 'Peru{Enter}')
    await user.keyboard('{Enter}{Enter}')

    expect(api.calls(FOLDERS)).toBe(1)
    expect(field).toHaveAttribute('readonly')
    release()
    await waitFor(() => {
      expect(treeItem('Peru')).toBeInTheDocument()
    })
    expect(api.calls(FOLDERS)).toBe(1)
  })
})
