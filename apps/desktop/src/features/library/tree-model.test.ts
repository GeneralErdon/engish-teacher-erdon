import { describe, expect, it } from 'vitest'

import type { Schemas } from '@/lib/api/client'
import { LIBRARY_MODIFIED, ODD_NOTE, PROTECTED_REASON } from '@/test/fake-api'

import { ancestors, buildTree, folderOf, type TreeNode } from './tree-model'

type TreeEntry = Schemas['TreeEntry']

const FREE = { rename: null, delete: null }
const FIXED = { rename: PROTECTED_REASON, delete: PROTECTED_REASON }

const folder = (path: string, protection: Schemas['Protection'] = FREE): TreeEntry => ({
  path,
  kind: 'folder',
  modified: LIBRARY_MODIFIED,
  protection,
})
const file = (path: string, protection: Schemas['Protection'] = FREE): TreeEntry => ({
  path,
  kind: 'file',
  modified: LIBRARY_MODIFIED,
  protection,
})

const paths = (nodes: readonly TreeNode[]) => nodes.map((node) => node.path)
const child = (nodes: readonly TreeNode[], path: string) => {
  const found = nodes.find((node) => node.path === path)
  if (!found) throw new Error(`no node ${path} among ${paths(nodes).join(', ')}`)
  return found
}

/** As the api lists them: in the folder's own order, notes before the folders that hold them. */
const ENTRIES: TreeEntry[] = [
  file('sessions/2026-11-30-0900.md'),
  file('Weekly plan.md'),
  file('sessions/2026-12-02-1532.md'),
  file(ODD_NOTE),
  file('progress.md', FIXED),
  file('exercises/past-simple-irregular.md', { rename: PROTECTED_REASON, delete: null }),
  file('sessions/2026-12-01-1810.md'),
  file('guides/grammar/past-simple.md'),
  file('Travel/Airport phrases.md'),
  folder('sessions', FIXED),
  folder('Travel'),
  folder('guides/grammar'),
  folder('guides', FIXED),
  folder('exercises', FIXED),
]

describe('buildTree', () => {
  it('puts folders first, then notes, each A→Z without regard to case', () => {
    const tree = buildTree([
      file('Weekly plan.md'),
      folder('Travel'),
      file('basics.md'),
      folder('exercises'),
      file('progress.md'),
      folder('My notes'),
      file('Agenda.md'),
      folder('guides'),
      folder('sessions'),
    ])

    expect(paths(tree)).toEqual([
      'exercises',
      'guides',
      'My notes',
      'sessions',
      'Travel',
      'Agenda.md',
      'basics.md',
      'progress.md',
      'Weekly plan.md',
    ])
  })

  it('nests every entry under its folder, whatever order the api lists them in', () => {
    const tree = buildTree(ENTRIES)

    expect(paths(tree)).toEqual([
      'exercises',
      'guides',
      'sessions',
      'Travel',
      'progress.md',
      'Weekly plan.md',
    ])
    expect(child(tree, 'guides')).toMatchObject({
      path: 'guides',
      name: 'guides',
      kind: 'folder',
      protection: FIXED,
      children: [
        {
          path: 'guides/grammar',
          name: 'grammar',
          kind: 'folder',
          protection: FREE,
          children: [
            {
              path: 'guides/grammar/past-simple.md',
              name: 'past-simple.md',
              kind: 'file',
              protection: FREE,
              children: [],
            },
          ],
        },
        { path: ODD_NOTE, name: 'Guía #2 100%?.md', kind: 'file', protection: FREE, children: [] },
      ],
    })
    expect(child(tree, 'exercises').children).toMatchObject([
      {
        path: 'exercises/past-simple-irregular.md',
        protection: { rename: PROTECTED_REASON, delete: null },
      },
    ])
    expect(child(tree, 'progress.md')).toMatchObject({ kind: 'file', protection: FIXED })
  })

  it('shows the session notes newest first: their names are their dates', () => {
    const sessions = child(buildTree(ENTRIES), 'sessions')

    expect(paths(sessions.children)).toEqual([
      'sessions/2026-12-02-1532.md',
      'sessions/2026-12-01-1810.md',
      'sessions/2026-11-30-0900.md',
    ])
  })

  it('keeps folders first in sessions, and A→Z below it', () => {
    const tree = buildTree([
      file('sessions/2026-11-30-0900.md'),
      file('sessions/archive/2026-01-05-1000.md'),
      file('sessions/2026-12-02-1532.md'),
      file('sessions/archive/2026-02-01-0900.md'),
      folder('sessions/archive'),
      folder('sessions', FIXED),
    ])
    const sessions = child(tree, 'sessions')

    expect(paths(sessions.children)).toEqual([
      'sessions/archive',
      'sessions/2026-12-02-1532.md',
      'sessions/2026-11-30-0900.md',
    ])
    expect(paths(child(sessions.children, 'sessions/archive').children)).toEqual([
      'sessions/archive/2026-01-05-1000.md',
      'sessions/archive/2026-02-01-0900.md',
    ])
  })

  it("orders only the note-taker's sessions folder by date, not another folder called sessions", () => {
    const tree = buildTree([
      folder('Travel'),
      folder('Travel/sessions'),
      file('Travel/sessions/2026-12-02-1532.md'),
      file('Travel/sessions/2026-11-30-0900.md'),
    ])
    const own = child(child(tree, 'Travel').children, 'Travel/sessions')

    expect(paths(own.children)).toEqual([
      'Travel/sessions/2026-11-30-0900.md',
      'Travel/sessions/2026-12-02-1532.md',
    ])
  })

  it('sorts accented names with their letter, not after Z', () => {
    const tree = buildTree([
      file('Zoo.md'),
      file('Árbol.md'),
      file('banana.md'),
      file('apple.md'),
      file('Église.md'),
    ])

    expect(paths(tree)).toEqual(['apple.md', 'Árbol.md', 'banana.md', 'Église.md', 'Zoo.md'])
  })

  // A case-sensitive disk can hold both; whatever the api's order, the tree shows the same one.
  it('orders names that differ only in case the same way every time', () => {
    const entries = [
      file('notes.md'),
      file('Notes.md'),
      folder('travel'),
      folder('Travel'),
      file('sessions/review.md'),
      file('sessions/Review.md'),
      folder('sessions', FIXED),
    ]

    const forward = buildTree(entries)
    const backward = buildTree(entries.toReversed())

    expect(paths(backward)).toEqual(paths(forward))
    expect(paths(child(backward, 'sessions').children)).toEqual(
      paths(child(forward, 'sessions').children),
    )
    expect(paths(forward)).toHaveLength(5)
  })

  it('builds nothing from an empty folder, and an empty folder has no children', () => {
    expect(buildTree([])).toEqual([])
    expect(buildTree([folder('Travel')])).toMatchObject([
      { path: 'Travel', name: 'Travel', kind: 'folder', children: [] },
    ])
  })
})

describe('ancestors', () => {
  it('lists the folders that hold a path, outermost first', () => {
    expect(ancestors('guides/grammar/past-simple.md')).toEqual(['guides', 'guides/grammar'])
    expect(ancestors(ODD_NOTE)).toEqual(['guides'])
    expect(ancestors('guides/grammar')).toEqual(['guides'])
  })

  it('has none for an entry at the root', () => {
    expect(ancestors('progress.md')).toEqual([])
    expect(ancestors('guides')).toEqual([])
  })
})

describe('folderOf', () => {
  it("creates in the open note's folder", () => {
    expect(folderOf('guides/grammar/past-simple.md', ENTRIES)).toBe('guides/grammar')
    expect(folderOf(ODD_NOTE, ENTRIES)).toBe('guides')
  })

  it('creates at the root with nothing open, or a note open at the root', () => {
    expect(folderOf(undefined, ENTRIES)).toBe('')
    expect(folderOf('progress.md', ENTRIES)).toBe('')
  })

  it('creates inside a selected folder', () => {
    expect(folderOf('guides/grammar', ENTRIES)).toBe('guides/grammar')
    expect(folderOf('Travel', ENTRIES)).toBe('Travel')
  })

  it('creates at the root when the folder is not in the tree (any more)', () => {
    expect(folderOf('Gone/Old note.md', ENTRIES)).toBe('')
  })
})
