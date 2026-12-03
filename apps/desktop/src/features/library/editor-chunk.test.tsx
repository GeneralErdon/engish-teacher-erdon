import { screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { modeControl, openNote } from '@/test/note'

/**
 * The CodeMirror packages a module of the app imported, in the order it did. Each mock hands back
 * the real package: it only notes the import. A static import anywhere on the note page's path
 * would note it as soon as the page is imported; a lazy one, once the editor is first shown.
 */
const loaded = vi.hoisted(() => new Set<string>())

vi.mock('@codemirror/view', async (importOriginal) => {
  loaded.add('@codemirror/view')
  return importOriginal()
})
vi.mock('@codemirror/state', async (importOriginal) => {
  loaded.add('@codemirror/state')
  return importOriginal()
})
vi.mock('@codemirror/lang-markdown', async (importOriginal) => {
  loaded.add('@codemirror/lang-markdown')
  return importOriginal()
})

describe('Editing mode: CodeMirror is loaded lazily', () => {
  it('is not imported with the note page, nor for reading, only when a note is edited', async () => {
    await import('./note-page')
    expect([...loaded]).toEqual([])

    const { user } = await openNote('Weekly plan.md')
    expect([...loaded]).toEqual([])

    await user.click(modeControl().getByRole('radio', { name: 'Editing' }))

    expect(await screen.findByRole('textbox', { name: 'Note text' })).toBeInTheDocument()
    expect(loaded).toContain('@codemirror/view')
  })
})
