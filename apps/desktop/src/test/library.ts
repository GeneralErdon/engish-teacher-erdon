import { act, screen, within } from '@testing-library/react'
import type { UserEvent } from '@testing-library/user-event'
import { expect } from 'vitest'

import { fakeApi, type FakeApi } from './fake-api'
import { renderApp } from './render-app'

/** Where queries look: the whole page, or `within(dialog)` for the phone's drawer. */
export type Scope = Pick<typeof screen, 'getByRole' | 'queryByRole' | 'getAllByRole' | 'findByRole'>

const escapeRegExp = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')

/**
 * An entry's accessible name: its own name and nothing else (not its children's). A note may
 * show its `.md` or not, so `name` is given without it: `'Weekly plan'` finds
 * "Weekly plan" and "Weekly plan.md".
 */
export const entryName = (name: string) => new RegExp(`^${escapeRegExp(name)}(\\.md)?$`)

/** The tree item called `name`, as `entryName` reads it. */
export const treeItem = (name: string, scope: Scope = screen) =>
  scope.getByRole('treeitem', { name: entryName(name) })

/** The tree item called `name`, or null when it is not shown (its folder is closed). */
export const queryTreeItem = (name: string, scope: Scope = screen) =>
  scope.queryByRole('treeitem', { name: entryName(name) })

/** The learning folder's tree, once the api has listed it. */
export async function findTree(scope: Scope = screen) {
  const tree = await scope.findByRole('tree', { name: 'Learning folder' })
  await within(tree).findAllByRole('treeitem')
  return tree
}

/** The whole app at `path` (a `#/library…` route), once its tree is shown. */
export async function openLibrary(path = '/library', api: FakeApi = fakeApi()) {
  const view = renderApp(path, api)
  const tree = await findTree()
  return { ...view, tree }
}

/** Click an entry where a pointer would: on its name. */
export async function clickEntry(user: UserEvent, name: string, scope: Scope = screen) {
  const item = treeItem(name, scope)
  const label = within(item).queryAllByText(entryName(name))[0] ?? item
  await user.click(label)
}

/** Put keyboard focus on an entry, as a Tab into the tree or an earlier arrow key would. */
export function focusEntry(name: string, scope: Scope = screen) {
  const item = treeItem(name, scope)
  act(() => {
    item.focus()
  })
  expect(item).toHaveFocus()
}

/** The entries shown, top to bottom, are exactly `names`. */
export function expectShown(names: readonly string[], scope: Scope = screen) {
  const items = scope.getAllByRole('treeitem')
  const label = (item: HTMLElement) =>
    names.find((name) => queryTreeItem(name, scope) === item) ?? `<unexpected: ${item.textContent}>`
  expect(items.map(label)).toEqual(names)
}

/** Only `name` holds the tree's tab stop (`tabindex="0"`); every other entry has -1. */
export function expectTabStop(name: string, scope: Scope = screen) {
  const stop = treeItem(name, scope)
  for (const item of scope.getAllByRole('treeitem')) {
    expect(item).toHaveAttribute('tabindex', item === stop ? '0' : '-1')
  }
}

/** The root of `LIBRARY`, every folder closed: folders first, then notes, A→Z ignoring case. */
export const ROOT = [
  'exercises',
  'guides',
  'sessions',
  'Travel',
  'progress',
  'Weekly plan',
] as const
