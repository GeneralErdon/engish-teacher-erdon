import { screen, within } from '@testing-library/react'

import { fakeApi, type FakeApi } from './fake-api'
import { renderApp } from './render-app'

type TaskLabel = 'Conversation' | 'Corrections' | 'Notes' | 'Material'

/** A test key, built at runtime: secret scanners flag key-like literals. Its hint is `…3456`. */
export const TEST_KEY = 'fake'.repeat(3) + '3456'

/** The note the section shows while nothing is saved. */
export const ENVIRONMENT_NOTE = 'Using the defaults from the environment (VT_LLM_*) until you save.'

/** Settings, once the Language model section has loaded its providers. */
export async function openLanguageModel(api: FakeApi = fakeApi()) {
  const view = renderApp('/settings', api)
  await screen.findByRole('region', { name: 'Providers' })
  return view
}

/** The Providers block: `<section aria-labelledby="providers-title">`. */
export const providersBlock = () => within(screen.getByRole('region', { name: 'Providers' }))

/** The Tasks block: `<section aria-labelledby="tasks-title">`. */
export const tasksBlock = () => within(screen.getByRole('region', { name: 'Tasks' }))

/** One task's row, a group labelled with the task's name. */
export const taskRow = (task: TaskLabel) => within(screen.getByRole('group', { name: task }))

/** A task's provider select ("<Task> provider"). */
export const providerSelect = (task: TaskLabel) =>
  screen.getByRole('combobox', { name: `${task} provider` })

/** A task's model field. */
export const modelField = (task: TaskLabel) =>
  taskRow(task).getByRole('textbox', { name: /model/i })

/** The options of a select, by their text. */
export const optionsOf = (select: HTMLElement) =>
  within(select)
    .getAllByRole('option')
    .map((option) => option.textContent)

/**
 * A provider form by its name ("Add a provider" or "Edit <name>"), or the one open. Settings has
 * another Save button (the Learning folder's), so the form's own are looked up inside it.
 */
export const providerForm = (name: string | RegExp = /^(Add a provider|Edit .+)$/) =>
  within(screen.getByRole('form', { name }))

/** A field of the provider form (or any field), by its label. */
export const field = (name: RegExp | string) => screen.getByLabelText(name)

/**
 * Matches the innermost element whose whole text is `text`, even when the text spans elements
 * (a `<code>` inside a sentence).
 */
export const fullText = (text: string) => (_content: string, element: Element | null) =>
  element?.textContent === text &&
  Array.from(element.children).every((child) => child.textContent !== text)

/** Whether `first` comes before `second` in the document. */
export const precedes = (first: Node, second: Node) =>
  Boolean(first.compareDocumentPosition(second) & Node.DOCUMENT_POSITION_FOLLOWING)
