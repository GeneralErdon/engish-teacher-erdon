import { act, screen, waitFor, within } from '@testing-library/react'
import type { UserEvent } from '@testing-library/user-event'
import { expect } from 'vitest'

import { fakeApi, type FakeApi } from './fake-api'
import { renderApp } from './render-app'

/** Where queries look: the whole page, or `within(dialog)` for the phone's drawer. */
export type Scope = Pick<typeof screen, 'getByRole' | 'queryByRole' | 'getAllByRole' | 'findByRole'>

/** The app's router, as `renderApp` hands it to a test. */
export type Router = ReturnType<typeof renderApp>['router']

/** `text` as a regular expression that matches it literally: every special character escaped. */
export const escapeRegExp = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')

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

/** The Files column (from `md` up): the search field, "New note", "New folder" and the tree. */
export const filesColumn = () => within(screen.getByRole('navigation', { name: 'Files' }))

/** The URL's path is `url` (`#/library/<path>`, each segment encoded), once it is. */
export async function expectUrl(router: Router, url: string) {
  await waitFor(() => {
    expect(router.history.location.pathname).toBe(url)
  })
}

/** `a` comes before `b` in the page. */
export function expectBefore(a: Element, b: Element) {
  expect(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
}

/**
 * The field a name is typed in, in place (a new note or folder, a rename): a textbox whose name
 * says what it names ("Name of the new note", "New name for Weekly plan"…).
 */
export const nameField = () => screen.getByRole('textbox', { name: /name/i })
export const queryNameField = () => screen.queryByRole('textbox', { name: /name/i })
export const findNameField = () => screen.findByRole('textbox', { name: /name/i })

/** The field refuses what it holds, saying why under it: `aria-invalid` and its description. */
export function expectRefused(field: HTMLElement, why: string | RegExp) {
  expect(field).toHaveAttribute('aria-invalid', 'true')
  expect(field).toHaveAccessibleDescription(
    typeof why === 'string' ? expect.stringContaining(why) : expect.stringMatching(why),
  )
}

/** Queries inside the learning folder's tree (not the open note's header beside it). */
export const inTree = (): Scope => within(screen.getByRole('tree', { name: 'Learning folder' }))

/**
 * An entry's "⋯" button, "Actions for <name>" (a note's `.md` shown or not): the tree's, unless
 * `scope` says where else (the open note's header has one of the same name).
 */
export const actionsButton = (name: string, scope: Scope = inTree()) =>
  scope.getByRole('button', { name: new RegExp(`^Actions for ${escapeRegExp(name)}(\\.md)?$`) })

/** An entry's menu, from its "⋯" button (shown on hover or focus, so hovered first). */
export async function openEntryMenu(user: UserEvent, name: string) {
  await user.hover(treeItem(name))
  await user.click(actionsButton(name))
  return within(await screen.findByRole('menu'))
}

/** An entry's menu, from a right click on its name: the context menu. */
export async function openContextMenu(user: UserEvent, name: string) {
  const item = treeItem(name)
  const label = within(item).queryAllByText(entryName(name))[0] ?? item
  await user.pointer({ keys: '[MouseRight]', target: label })
  return within(await screen.findByRole('menu'))
}

/** Choose `action` ("Rename", "Delete") in the menu of the entry called `name`. */
export async function chooseAction(user: UserEvent, name: string, action: 'Rename' | 'Delete') {
  const menu = await openEntryMenu(user, name)
  await user.click(menu.getByRole('menuitem', { name: action }))
}

/** A menu item the learner cannot choose: Radix marks it `aria-disabled`, a button `disabled`. */
export function expectUnavailable(item: HTMLElement) {
  expect(item.getAttribute('aria-disabled') === 'true' || item.hasAttribute('disabled')).toBe(true)
}

/** A menu item the learner can choose. */
export function expectAvailable(item: HTMLElement) {
  expect(item).not.toHaveAttribute('aria-disabled', 'true')
  expect(item).not.toHaveAttribute('disabled')
}

/** The search field above the tree. */
export const searchBox = (scope: Scope = screen) =>
  scope.getByRole('searchbox', { name: /search/i })

/** The root of `LIBRARY`, every folder closed: folders first, then notes, A→Z ignoring case. */
export const ROOT = [
  'exercises',
  'guides',
  'sessions',
  'Travel',
  'progress',
  'Weekly plan',
] as const
