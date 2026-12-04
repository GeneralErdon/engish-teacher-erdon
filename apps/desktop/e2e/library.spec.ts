import { randomBytes } from 'node:crypto'
import { access, mkdir, readFile, rm } from 'node:fs/promises'
import path from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'

import {
  expect,
  test,
  type APIRequestContext,
  type APIResponse,
  type Locator,
  type Page,
} from '@playwright/test'

import type { components } from '../src/generated/api.js'
import {
  daysAgoAt,
  exercisesNote,
  progressNote,
  sessionNote,
  startOfWeek,
  stateJson,
  writeNote,
  type ItemSeed,
  type Mistake,
  type SessionSeed,
} from './library-seed.js'
import {
  journal,
  jsonBody,
  openaiChat,
  PROMPT_PHRASE,
  resetWireMock,
  stub,
  wiremockUrl,
  type Mapping,
  type Prompt,
} from './wiremock.js'

/**
 * The library, end to end (spec: "Test layers", Playwright, the ten flows in its order): the
 * built UI and the real api, the learning folder seeded through the filesystem (`VT_NOTES_DIR`:
 * `<workDir>/notes` in `stack.ts`), and the note-taker's models mocked by WireMock.
 *
 * - Notes and Material have their own mocked providers (`/notes/v1`, `/material/v1`), each
 *   answering only its own key and model, as in `learning-folder.spec.ts`. A call nobody expected
 *   matches no stub and writes nothing.
 * - The folder is checked on disk after each change the UI makes; the note-taker works in the
 *   background, so the flows wait on what the UI shows or poll the folder, never a fixed sleep.
 *
 * Every flow starts with an empty folder (the default one), nothing registered and Automatic
 * material off, and leaves the note-taker idle: it shares the run's api with the other specs.
 *
 * `8b` is not one of the spec's ten: it pins down what flow 8 caught now and then, the open panel
 * missing material the note-taker finished between two of its reads.
 */

type NotebookView = components['schemas']['NotebookView']
type Settings = components['schemas']['LlmSettingsView']
type ProviderCreate = components['schemas']['ProviderCreate']

test.describe.configure({ timeout: 60_000 })

/** The note-taker answers in the background: long enough for a working one under load. */
const NOTE_TAKER_TIMEOUT_MS = 30_000

/** As the editor's banner says it (spec: "A note: editing mode", Conflict). */
const CONFLICT = 'This note changed outside the editor (the note-taker or another app).'

// ---------------------------------------------------------------- the mocked providers

interface Mocked {
  name: string
  /** The path of its base URL on the mock. */
  path: string
  model: string
  /** Built at run time: secret scanners flag key-like literals. */
  key: string
}

const NOTES: Mocked = {
  name: 'Library notes (mock)',
  path: '/notes/v1',
  model: 'm-notes',
  key: 'note'.repeat(3) + randomBytes(6).toString('hex'),
}
const MATERIAL: Mocked = {
  name: 'Library material (mock)',
  path: '/material/v1',
  model: 'm-material',
  key: 'matr'.repeat(3) + randomBytes(6).toString('hex'),
}

const baseUrl = (mocked: Mocked) => `${wiremockUrl()}${mocked.path}`

/** `mocked` answering `prompt` with `answer` (as JSON), to its own key and model. */
function answers(
  mocked: Mocked,
  prompt: Prompt,
  answer: unknown,
  options: { contains?: string[]; delayMs?: number } = {},
): Mapping {
  return openaiChat({
    root: baseUrl(mocked),
    model: mocked.model,
    task: prompt,
    answer: JSON.stringify(answer),
    authorization: `Bearer ${mocked.key}`,
    ...options,
  })
}

// ---------------------------------------------------------------- what the folder holds

const ARTICLES: Mistake = {
  key: 'articles',
  label: 'Articles (a, an, the)',
  examples: ['a hour → an hour'],
}
const PAST_SIMPLE: Mistake = {
  key: 'past-simple',
  label: 'Past simple',
  examples: ['buyed → bought'],
}
const WORD_ORDER: Mistake = {
  key: 'word-order',
  label: 'Word order',
  examples: ['like very much it → like it very much'],
}

const PHRASAL_VERBS = {
  title: 'Phrasal verbs',
  items: [
    {
      prompt: 'Please ____ the lights when you leave. (switch off)',
      answers: ['switch off', 'turn off'],
    },
    { prompt: 'I need to ____ early tomorrow. (get up)', answers: ['get up'] },
    { prompt: 'Can you ____ my cat while I am away? (look after)', answers: ['look after'] },
    { prompt: 'She ____ smoking last year. (give up)', answers: ['gave up'] },
    { prompt: 'We ____ of milk, so I went to the shop. (run out)', answers: ['ran out'] },
  ],
}

/** A note of the learner's own, with a word only its body has. */
const TRAVEL = {
  path: 'Travel.md',
  name: 'Travel',
  title: 'A trip to Spain',
  text: [
    '# A trip to Spain',
    '',
    'We took the overnight ferry to Santander, and the sea was calm.',
    '',
    'Before we go again, read [[Packing list]].',
    '',
  ].join('\n'),
}
/** The note `[[Packing list]]` resolves to, by its name, in a folder of its own. */
const PACKING_LIST = {
  path: 'trips/Packing list.md',
  name: 'Packing list',
  text: '# Packing list\n\n- Passport\n- Phone charger\n',
}

// ---------------------------------------------------------------- the flows' shared state

/** The run's `VT_NOTES_DIR`, as `GET /v1/notebook` reports it: set before each flow. */
let folder = ''
/** Folders a flow made outside the learning folder, removed after it. */
let temporary: string[] = []

test.beforeEach(async ({ request }) => {
  await resetWireMock()
  await json(await request.delete('/v1/llm/settings'))
  const view = await saveNotebook(request, { folder: null, auto_material: false })
  expect(view.folder_source).toBe('environment')
  folder = view.folder
  // The flows share the run's folder: each starts with an empty one (the note-taker is idle).
  await rm(folder, { recursive: true, force: true })
  await mkdir(folder, { recursive: true })
  temporary = []
  await useOwnProviders(request)
})

test.afterEach(async ({ request }) => {
  await json(await request.delete('/v1/llm/settings'))
  await saveNotebook(request, { folder: null, auto_material: false })
  for (const dir of temporary) await rm(dir, { recursive: true, force: true })
})

test.afterAll(async () => {
  // Anti-goal: a key in a log line (the api's log, which CI uploads when a flow fails).
  const log = process.env.VT_E2E_API_LOG
  if (!log) throw new Error('VT_E2E_API_LOG is not set: run the tests with `just e2e`.')
  const text = await readFile(log, 'utf8')
  expect(text).toContain('"GET /v1/library/tree HTTP/1.1" 200') // the right file
  expect(
    [NOTES, MATERIAL].filter((mocked) => text.includes(mocked.key)).map((m) => m.name),
  ).toEqual([])
})

// ---------------------------------------------------------------- the flows

test('1. the panel shows the figures of a seeded folder', async ({ page }) => {
  const today: SessionSeed = {
    started: daysAgoAt(0, 0, 5),
    minutes: 15,
    title: 'Ordering coffee',
    mistakes: [ARTICLES, PAST_SIMPLE],
  }
  const yesterday: SessionSeed = {
    started: daysAgoAt(1, 18),
    minutes: 25,
    title: 'My weekend',
    mistakes: [ARTICLES],
  }
  const twoDaysAgo: SessionSeed = {
    started: daysAgoAt(2, 9),
    minutes: 10,
    title: 'At the airport',
    mistakes: [ARTICLES, PAST_SIMPLE],
  }
  // Last week, and not the day before the others: outside the streak and this week.
  const lastWeek: SessionSeed = {
    started: daysAgoAt(9, 10),
    minutes: 30,
    title: 'A job interview',
    mistakes: [WORD_ORDER],
  }
  const now = Date.now()
  const minutesAgo = (minutes: number) => new Date(now - minutes * 60_000)
  const endOf = (seed: SessionSeed) => new Date(seed.started.getTime() + seed.minutes * 60_000)

  // The figures as the panel must count them: this week starts on Monday, here.
  const monday = startOfWeek()
  const thisWeek = [today, yesterday, twoDaysAgo, lastWeek].filter((s) => s.started >= monday)
  const weekMinutes = thisWeek.reduce((sum, seed) => sum + seed.minutes, 0)

  // The exercises: one right, one wrong, three to do.
  const items: ItemSeed[] = [
    {
      prompt: 'I would like ____ apple, please.',
      answers: ['an'],
      answer: 'an',
      verdict: { correct: true },
    },
    {
      prompt: 'She is ____ engineer.',
      answers: ['an'],
      answer: 'a',
      verdict: { correct: false, why: 'Engineer starts with a vowel sound.' },
    },
    { prompt: 'We saw ____ moon last night.', answers: ['the'] },
    { prompt: 'He has ____ dog and two cats.', answers: ['a'] },
    { prompt: 'It was ____ honest mistake.', answers: ['an'] },
  ]
  const exercises = exercisesNote({
    key: 'articles',
    title: 'Articles',
    created: daysAgoAt(2, 9),
    items,
  })

  // Modification times give the recent list its order; progress.md, the newest, is left out.
  await writeNote(
    folder,
    'progress.md',
    progressNote(
      [
        { id: 'g1', title: 'Tell a story in the past', status: 'active' },
        { id: 'g2', title: 'Order food in a café', status: 'done' },
        { id: 'g3', title: 'Use phrasal verbs at work', status: 'active' },
      ],
      daysAgoAt(9, 10),
    ),
    new Date(now),
  )
  await writeNote(folder, exercises.path, exercises.text, minutesAgo(1))
  for (const [seed, modified] of [
    [today, minutesAgo(2)],
    [yesterday, endOf(yesterday)],
    [twoDaysAgo, endOf(twoDaysAgo)],
    [lastWeek, endOf(lastWeek)],
  ] as const) {
    const note = sessionNote(seed)
    await writeNote(folder, note.path, note.text, modified)
  }
  await writeNote(folder, '.tutor/state.json', stateJson([exercises]))

  await page.goto('/#/library')
  await expect(page.getByRole('heading', { level: 1, name: 'Progress' })).toBeVisible()

  // Today, yesterday and the day before: a three-day streak, alive (practised today).
  const streak = tile(page, 'Streak')
  await expect(streak.getByText('3 days', { exact: true })).toBeVisible()
  await expect(streak).not.toContainText('Practise today to keep it')
  const week = tile(page, 'This week')
  await expect(week.getByText(String(thisWeek.length), { exact: true })).toBeVisible()
  await expect(
    week.getByText(thisWeek.length === 1 ? 'conversation' : 'conversations', { exact: true }),
  ).toBeVisible()
  const time = tile(page, 'Practice time')
  await expect(time.getByText(`${String(weekMinutes)} min`, { exact: true })).toBeVisible()
  await expect(time.getByText('this week', { exact: true })).toBeVisible()
  const done = tile(page, 'Exercises')
  await expect(done.getByText('50%', { exact: true })).toBeVisible()
  await expect(done.getByText('3 to do', { exact: true })).toBeVisible()

  // The active goals only, in their order.
  const goals = region(page, 'Active goals')
  await expect(goals.getByRole('listitem')).toHaveText([
    'Tell a story in the past',
    'Use phrasal verbs at work',
  ])
  await expect(goals.getByRole('link', { name: 'All goals →' })).toBeVisible()

  // The keys by sessions; one with exercises links to them, the others can ask for some.
  const mistakes = region(page, 'Frequent mistakes').getByRole('listitem')
  await expect(mistakes).toHaveText([
    /^Articles \(a, an, the\) · 3 conversations/,
    /^Past simple · 2 conversations/,
    /^Word order · 1 conversation/,
  ])
  await expect(mistakes.nth(0).getByRole('link', { name: 'Exercises →' })).toHaveAttribute(
    'href',
    /#\/library\/exercises\/articles\.md$/,
  )
  await expect(mistakes.nth(1).getByRole('button', { name: 'Exercises →' })).toBeVisible()

  // The latest notes first, each with its kind and when it changed.
  const recent = region(page, 'Recent').getByRole('listitem')
  await expect(recent.getByRole('link')).toHaveText([
    'Articles',
    'Ordering coffee',
    'My weekend',
    'At the airport',
    'A job interview',
  ])
  await expect(recent.nth(0).getByRole('img', { name: 'Exercises' })).toBeVisible()
  for (const at of [1, 2, 3, 4]) {
    await expect(recent.nth(at).getByRole('img', { name: 'Session' })).toBeVisible()
  }
  await expect(recent.nth(2)).toContainText('yesterday')
  await expect(recent.nth(3)).toContainText('2 days ago')
  await expect(recent.nth(4)).toContainText('9 days ago')
})

test('2. a session edited, saved on its own, and still changed after a reload', async ({
  page,
}) => {
  const session = sessionNote({ started: daysAgoAt(1, 18), minutes: 20, title: 'My weekend' })
  await writeNote(folder, session.path, session.text)
  const added = 'Next time I will tell the story in the past simple.'

  // Opened from the tree, then switched to Editing.
  await page.goto('/#/library')
  const tree = filesTree(page)
  await tree.getByRole('treeitem', { name: 'sessions' }).click()
  await tree.getByRole('treeitem', { name: session.name }).click()
  await expect(page.getByRole('heading', { level: 1, name: 'My weekend' })).toBeVisible()
  await mode(page, 'Editing').click()
  await expect(mode(page, 'Editing')).toBeChecked()
  await expect(page).toHaveURL(/[?&]mode=edit/)

  await typeAtTheEnd(page, added)

  // Saved on its own, after a pause: on disk, and the header says so.
  await expect.poll(() => readNote(session.path)).toBe(session.text + added)
  await expect(saveStatus(page)).toHaveText('Saved')

  // Read again from the api after a reload: still in Editing, with the change.
  await page.reload()
  await expect(mode(page, 'Editing')).toBeChecked()
  await expect(noteText(page)).toContainText(added)
  await mode(page, 'Reading').click()
  await expect(mode(page, 'Reading')).toBeChecked()
  await expect(page.getByRole('main')).toContainText(added)
  expect(await readNote(session.path)).toBe(session.text + added)
})

test('3. a note changed on disk while editing: the banner, and "Keep my version" wins', async ({
  page,
}) => {
  const note = { path: 'Weekly plan.md', text: '# Weekly plan\n\nMonday: phrasal verbs.\n' }
  await writeNote(folder, note.path, note.text)
  const theirs = '# Weekly plan\n\nWritten by another app.\n'
  const mine = 'Tuesday: articles.'

  await page.goto(noteUrl(note.path, 'edit'))
  await expect(noteText(page)).toContainText('Monday: phrasal verbs.')

  // Another app writes the note while it is open in the editor; then the learner types.
  await writeNote(folder, note.path, theirs)
  await typeAtTheEnd(page, mine)

  // The save finds the change: the banner, autosave waits, nothing is written.
  const banner = page.getByRole('alert').filter({ hasText: CONFLICT })
  await expect(banner).toBeVisible()
  await expect(banner.getByText(CONFLICT, { exact: true })).toBeVisible()
  await expect(saveStatus(page)).toHaveText('Unsaved changes')
  expect(await readNote(note.path)).toBe(theirs)

  // "Keep my version": the editor's text over the other one.
  await banner.getByRole('button', { name: 'Keep my version' }).click()
  await expect(banner).toBeHidden()
  await expect(saveStatus(page)).toHaveText('Saved')
  expect(await readNote(note.path)).toBe(note.text + mine)
})

test('4. Check answers: an exact answer right at once, the others by the Notes model', async ({
  page,
}) => {
  const items: ItemSeed[] = PHRASAL_VERBS.items
  const exercises = exercisesNote({
    key: 'phrasal-verbs',
    title: PHRASAL_VERBS.title,
    created: daysAgoAt(1, 18),
    items,
  })
  await writeNote(folder, exercises.path, exercises.text)
  await writeNote(folder, '.tutor/state.json', stateJson([exercises]))
  const why = 'Get up means to leave your bed.'
  // The model takes its time: the exact answer is graded before it answers.
  await stub(
    answers(
      NOTES,
      'check',
      { verdicts: [{ item: 'phrasal-verbs/1/2', correct: false, explanation: why }] },
      { contains: ['phrasal-verbs/1/2'], delayMs: 3000 },
    ),
  )

  await page.goto(noteUrl(exercises.path))
  await expect(page.getByRole('heading', { level: 1, name: 'Phrasal verbs' })).toBeVisible()
  await expect(checkAnswers(page, 0)).toBeDisabled()

  // Two blanks filled in reading mode: an exact answer and a wrong one, each saved with Enter.
  await fillBlank(page, 1, 'switch off')
  await expect(checkAnswers(page, 1)).toBeEnabled()
  await fillBlank(page, 2, 'got on')
  await expect(checkAnswers(page, 2)).toBeEnabled()
  expect(await readNote(exercises.path)).toContain(
    '1. Please switch off the lights when you leave. (switch off)\n',
  )

  await checkAnswers(page, 2).click()

  // The exact answer is right at once; the other waits for the model.
  const first = item(page, 'Please switch off the lights when you leave.')
  const second = item(page, 'I need to got on early tomorrow.')
  await expect(first).toContainText('Right')
  await expect(page.getByRole('status').filter({ hasText: 'Checking…' })).toBeVisible()
  await expect(second).not.toContainText(why)

  // Then the model's verdict, once the note is read again.
  await expect(second).toContainText(`get up: ${why}`, { timeout: NOTE_TAKER_TIMEOUT_MS })
  await expect(page.getByRole('status').filter({ hasText: 'Checking…' })).toHaveCount(0, {
    timeout: NOTE_TAKER_TIMEOUT_MS,
  })

  // On disk: each verdict under its answer, and the records follow (the note-taker is done).
  await expect
    .poll(async () => verdicts(await readState()), { timeout: NOTE_TAKER_TIMEOUT_MS })
    .toEqual(['right', 'wrong', null, null, null])
  const lines = (await readNote(exercises.path)).split('\n')
  const under = (start: string) => lines[lines.findIndex((line) => line.startsWith(start)) + 1]
  expect(under('1. Please switch off the lights')).toBe('   ✓')
  expect(under('2. I need to got on early')).toBe(`   ✗ get up: ${why}`)

  // One call to the Notes model, with only the answer the code could not match.
  const checks = (await journal()).filter((logged) => logged.body.includes(PROMPT_PHRASE.check))
  expect(checks.map((logged) => new URL(logged.url, wiremockUrl()).pathname)).toEqual([
    `${NOTES.path}/chat/completions`,
  ])
  const [check] = checks
  expect(check && jsonBody(check).model).toBe(NOTES.model)
  expect(check?.body).toContain(
    'phrasal-verbs/1/2 | I need to ____ early tomorrow. (get up) | get up | got on',
  )
  expect(check?.body).not.toContain('phrasal-verbs/1/1 |')
})

test('5. a note created, renamed and deleted ends up in .trash', async ({ page }) => {
  const text = 'Revise phrasal verbs on Monday.'
  await page.goto('/#/library')
  const files = page.getByRole('navigation', { name: 'Files' })

  // "New note": named in place, created empty at the root, opened in Editing.
  await files.getByRole('button', { name: 'New note' }).click()
  const name = files.getByRole('textbox', { name: 'Name of the new note' })
  await name.fill('Weekly plan')
  await name.press('Enter')
  await expect(page.getByRole('heading', { level: 1, name: 'Weekly plan' })).toBeVisible()
  await expect(mode(page, 'Editing')).toBeChecked()
  expect(await readNote('Weekly plan.md')).toBe('')
  await typeAtTheEnd(page, text)
  await expect.poll(() => readNote('Weekly plan.md')).toBe(text)
  await expect(saveStatus(page)).toHaveText('Saved')

  // Renamed from its menu in the tree: the open note follows.
  const tree = filesTree(page)
  await tree.getByRole('button', { name: 'Actions for Weekly plan' }).click()
  await page.getByRole('menuitem', { name: 'Rename' }).click()
  const rename = tree.getByRole('textbox', { name: 'New name for Weekly plan' })
  await expect(rename).toHaveValue('Weekly plan')
  await rename.fill('Monthly plan')
  await rename.press('Enter')
  await expect(tree.getByRole('treeitem', { name: 'Monthly plan' })).toBeVisible()
  await expect(tree.getByRole('treeitem', { name: 'Weekly plan' })).toHaveCount(0)
  await expect(page).toHaveURL(/#\/library\/Monthly%20plan\.md/)
  await expect(page.getByRole('heading', { level: 1, name: 'Monthly plan' })).toBeVisible()
  expect(await readNote('Monthly plan.md')).toBe(text)
  expect(await exists('Weekly plan.md')).toBe(false)

  // Deleted from its menu, once confirmed: to .trash, and the library goes back to its panel.
  await tree.getByRole('button', { name: 'Actions for Monthly plan' }).click()
  await page.getByRole('menuitem', { name: 'Delete' }).click()
  const confirm = page.getByRole('alertdialog', { name: 'Delete Monthly plan?' })
  await expect(confirm).toContainText(
    'Move «Monthly plan» to the trash? It goes to .trash in your learning folder.',
  )
  await confirm.getByRole('button', { name: 'Move to trash' }).click()
  await expect(confirm).toBeHidden()
  await expect(page.getByRole('heading', { level: 1, name: 'Progress' })).toBeVisible()
  await expect(tree).toHaveCount(0) // nothing left to list
  await expect(files.getByText('No notes yet.')).toBeVisible()
  expect(await exists('Monthly plan.md')).toBe(false)
  expect(await readNote('.trash/Monthly plan.md')).toBe(text)
})

test("6. search finds a word in a note's body, marked, and opens the note", async ({ page }) => {
  await writeNote(folder, TRAVEL.path, TRAVEL.text)
  await writeNote(folder, PACKING_LIST.path, PACKING_LIST.text)

  await page.goto('/#/library')
  await expect(filesTree(page).getByRole('treeitem', { name: TRAVEL.name })).toBeVisible()

  // Ctrl+K goes to the field; the word is only in Travel's text.
  await page.keyboard.press('Control+k')
  const search = page.getByRole('searchbox', { name: 'Search notes' })
  await expect(search).toBeFocused()
  await page.keyboard.type('ferry')
  const results = page.getByRole('listbox', { name: 'Search results' })
  const option = results.getByRole('option')
  await expect(option).toHaveCount(1)
  await expect(option).toContainText(TRAVEL.title)
  await expect(option).toContainText('Travel')
  await expect(option.locator('mark')).toHaveText(['ferry'])
  await expect(option).toContainText('We took the overnight ferry to Santander')
  await expect(filesTree(page)).toHaveCount(0) // the results stand in for the tree

  await option.click()
  await expect(page.getByRole('heading', { level: 1, name: TRAVEL.title })).toBeVisible()
  await expect(page).toHaveURL(/#\/library\/Travel\.md$/)
})

test('7. a [[link]] opens its target', async ({ page }) => {
  await writeNote(folder, TRAVEL.path, TRAVEL.text)
  await writeNote(folder, PACKING_LIST.path, PACKING_LIST.text)

  await page.goto('/#/library')
  await filesTree(page).getByRole('treeitem', { name: TRAVEL.name }).click()
  await expect(page.getByRole('heading', { level: 1, name: TRAVEL.title })).toBeVisible()

  // Resolved by its name, in another folder.
  await page.getByRole('main').getByRole('link', { name: 'Packing list', exact: true }).click()
  await expect(page.getByRole('heading', { level: 1, name: 'Packing list' })).toBeVisible()
  await expect(page).toHaveURL(/#\/library\/trips\/Packing%20list\.md$/)
  await expect(page.getByRole('main').getByText('Phone charger')).toBeVisible()
})

test('8. Generate material: the file appears once the note-taker writes it', async ({
  page,
  request,
}) => {
  const asked = 'Exercises on phrasal verbs'
  await stub(...phrasalVerbsOnRequest(asked))

  await page.goto('/#/library')
  await expect(page.getByText(/^Your notebook is empty\./)).toBeVisible()
  await generateMaterial(page, asked)

  // The tree (read every 10 s) shows it once the note-taker has written it.
  const tree = filesTree(page)
  await expect(tree.getByRole('treeitem', { name: 'exercises' })).toBeVisible({
    timeout: NOTE_TAKER_TIMEOUT_MS,
  })

  // Opened from the tree: the agent's exercises, every blank a field.
  await tree.getByRole('treeitem', { name: 'exercises' }).click()
  await tree.getByRole('treeitem', { name: 'phrasal-verbs' }).click()
  await expect(page.getByRole('heading', { level: 1, name: 'Phrasal verbs' })).toBeVisible()
  for (const number of [1, 2, 3, 4, 5]) {
    await expect(answerField(page, number)).toBeVisible()
  }
  await expect(checkAnswers(page, 0)).toBeDisabled()

  // The request is done, and was made by the Material provider: a plan, then the exercises.
  await expect
    .poll(async () => (await notebook(request)).pending_requests, {
      timeout: NOTE_TAKER_TIMEOUT_MS,
    })
    .toBe(0)
  const text = await readNote('exercises/phrasal-verbs.md')
  expect(text).toContain('\ntype: exercises\n')
  for (const exercise of PHRASAL_VERBS.items) expect(text).toContain(`. ${exercise.prompt}\n`)
  const calls = (await journal()).filter((logged) => logged.method === 'POST')
  expect(calls.map((logged) => new URL(logged.url, wiremockUrl()).pathname)).toEqual([
    `${MATERIAL.path}/chat/completions`,
    `${MATERIAL.path}/chat/completions`,
  ])
  expect(calls[0]?.body).toContain(PROMPT_PHRASE.plan)
  expect(calls[0]?.body).toContain(asked)
  expect(calls[1]?.body).toContain(PROMPT_PHRASE.exercises)

  // Back on the panel, its index lists them, with their five blanks to do.
  await page.getByRole('navigation', { name: 'Breadcrumb' }).getByRole('link').click()
  await expect(region(page, 'Recent').getByRole('link', { name: 'Phrasal verbs' })).toBeVisible()
  await expect(tile(page, 'Exercises').getByText('5 to do', { exact: true })).toBeVisible()
})

test('8b. the open panel shows the new material, even when its last read came first', async ({
  page,
  request,
}) => {
  // The panel reads its figures every 5 s while the note-taker works, and stops once the
  // note-taker's status (`GET /v1/notebook`) says it is idle. Here the material is written
  // between the panel's read and the status's: the status answers slowly (a busy api, a phone's
  // network), the exercises model takes 6 s. The panel must still show what was made.
  const session = sessionNote({ started: daysAgoAt(1, 18), minutes: 20, title: 'My weekend' })
  await writeNote(folder, session.path, session.text)
  const asked = 'Exercises on phrasal verbs'
  await stub(...phrasalVerbsOnRequest(asked, { exercisesDelayMs: 6000 }))
  let slowStatus = false
  await page.route('**/v1/notebook', async (route) => {
    if (slowStatus && route.request().method() === 'GET') await delay(3500)
    await route.continue().catch(() => undefined) // the page may be gone by then
  })

  // The panel's first status read is over before the slow ones start: the request's own answer
  // (busy) is the latest the panel has when it starts waiting on the note-taker.
  const firstStatus = page.waitForResponse(
    (response) =>
      new URL(response.url()).pathname === '/v1/notebook' && response.request().method() === 'GET',
  )
  await page.goto('/#/library')
  await firstStatus
  const recent = region(page, 'Recent')
  await expect(recent.getByRole('link', { name: 'My weekend' })).toBeVisible()
  slowStatus = true
  await generateMaterial(page, asked)

  // The tree shows it (it is read every 10 s whatever the note-taker does)...
  await expect(filesTree(page).getByRole('treeitem', { name: 'exercises' })).toBeVisible({
    timeout: NOTE_TAKER_TIMEOUT_MS,
  })
  await expect
    .poll(async () => (await notebook(request)).pending_requests, {
      timeout: NOTE_TAKER_TIMEOUT_MS,
    })
    .toBe(0)
  // ...and so must the panel, still open.
  await expect(recent.getByRole('link', { name: 'Phrasal verbs' })).toBeVisible({
    timeout: NOTE_TAKER_TIMEOUT_MS,
  })
  await expect(tile(page, 'Exercises').getByText('5 to do', { exact: true })).toBeVisible()
})

test('9. the folder browser in Settings picks a folder, and the library shows its notes', async ({
  page,
  request,
}) => {
  await writeNote(folder, 'Default note.md', '# Default note\n')
  // Beside the folder in use: one level up, then into it.
  const picked = path.join(path.dirname(folder), 'library-picked')
  temporary.push(picked)
  await rm(picked, { recursive: true, force: true })
  await writeNote(picked, 'Picked note.md', '# Picked note\n\nFrom the other folder.\n')

  await page.goto('/#/settings')
  const block = page.getByRole('region', { name: 'Learning folder' })
  const field = block.getByRole('textbox', { name: 'Folder' })
  await expect(field).toHaveValue('')

  // "Browse…" starts in the folder in use.
  await block.getByRole('button', { name: 'Browse…' }).click()
  const browser = page.getByRole('dialog', { name: 'Folders on the computer that runs the api' })
  const here = browser.getByRole('navigation', { name: 'Breadcrumb' }).locator('[aria-current]')
  await expect(here).toHaveText(path.basename(folder))
  await browser.getByRole('button', { name: 'Up', exact: true }).click()
  await expect(here).toHaveText(path.basename(path.dirname(folder)))
  await browser
    .getByRole('list', { name: 'Folders' })
    .getByRole('button', { name: 'library-picked', exact: true })
    .click()
  await expect(here).toHaveText('library-picked')
  await browser.getByRole('button', { name: 'Use this folder' }).click()
  await expect(browser).toBeHidden()

  // In the field, not saved until Save.
  await expect(field).toHaveValue(picked)
  expect((await notebook(request)).folder_source).toBe('environment')
  await block.getByRole('button', { name: 'Save', exact: true }).click()
  await expect(block.getByRole('button', { name: 'Use default' })).toBeVisible()
  expect(await notebook(request)).toMatchObject({ folder: picked, folder_source: 'saved' })

  // The library now lists that folder.
  await page.getByRole('link', { name: 'Library', exact: true }).click()
  const tree = filesTree(page)
  await expect(tree.getByRole('treeitem', { name: 'Picked note' })).toBeVisible()
  await expect(tree.getByRole('treeitem', { name: 'Default note' })).toHaveCount(0)
  await tree.getByRole('treeitem', { name: 'Picked note' }).click()
  await expect(page.getByRole('main').getByText('From the other folder.')).toBeVisible()
})

test.describe('at phone width', () => {
  test.use({ viewport: { width: 390, height: 844 } })

  test('10. the tree is in a drawer: "Files" opens it, opening a note closes it', async ({
    page,
  }) => {
    await writeNote(folder, TRAVEL.path, TRAVEL.text)
    await writeNote(folder, PACKING_LIST.path, PACKING_LIST.text)

    await page.goto('/#/library')
    await expect(page.getByRole('heading', { level: 1, name: 'Progress' })).toBeVisible()
    await expect(page.getByRole('tree')).toHaveCount(0)

    await page.getByRole('button', { name: 'Files', exact: true }).click()
    const drawer = page.getByRole('dialog', { name: 'Files' })
    await expect(drawer).toBeVisible()
    const tree = drawer.getByRole('tree', { name: 'Learning folder' })

    // Opening a folder keeps the drawer open; opening a note closes it, and the note shows.
    await tree.getByRole('treeitem', { name: 'trips' }).click()
    await expect(drawer).toBeVisible()
    await tree.getByRole('treeitem', { name: PACKING_LIST.name }).click()
    await expect(drawer).toBeHidden()
    await expect(page.getByRole('heading', { level: 1, name: 'Packing list' })).toBeVisible()
    await expect(page.getByRole('main').getByText('Phone charger')).toBeVisible()

    // And again, for another note.
    await page.getByRole('button', { name: 'Files', exact: true }).click()
    await expect(drawer).toBeVisible()
    await drawer.getByRole('treeitem', { name: TRAVEL.name }).click()
    await expect(drawer).toBeHidden()
    await expect(page.getByRole('heading', { level: 1, name: TRAVEL.title })).toBeVisible()
  })
})

// ---------------------------------------------------------------- the library's UI

/** The tree of the learning folder (beside the content from `md` up). */
const filesTree = (page: Page) => page.getByRole('tree', { name: 'Learning folder' })

/** A figure of the progress panel. */
const tile = (page: Page, label: string) => page.getByRole('group', { name: label })

/** A list of the progress panel. */
const region = (page: Page, title: string) => page.getByRole('region', { name: title })

const mode = (page: Page, name: 'Reading' | 'Editing') =>
  page.getByRole('radiogroup', { name: 'Mode' }).getByRole('radio', { name })

/** CodeMirror's content. */
const noteText = (page: Page) => page.getByRole('textbox', { name: 'Note text' })

/** "Saved", "Saving…", "Unsaved changes" or "Not saved: …", above the editor. */
const saveStatus = (page: Page) =>
  page.getByRole('status').filter({ hasText: /^(Saved|Saving…|Unsaved changes|Not saved: .*)$/ })

const checkAnswers = (page: Page, count: number) =>
  page.getByRole('button', { name: `Check answers (${String(count)})` })

const answerField = (page: Page, number: number) =>
  page.getByRole('textbox', { name: `Answer to item ${String(number)}` })

/** An exercise item in reading mode, by its text. */
const item = (page: Page, text: string): Locator =>
  page.getByRole('main').getByRole('listitem').filter({ hasText: text })

/** `/#/library/<path>`, each segment encoded as the router does; `edit` opens Editing. */
function noteUrl(note: string, open?: 'edit'): string {
  const encoded = note.split('/').map(encodeURIComponent).join('/')
  return `/#/library/${encoded}${open === 'edit' ? '?mode=edit' : ''}`
}

/** Types `text` at the end of the open note, in the editor. */
async function typeAtTheEnd(page: Page, text: string) {
  const editor = noteText(page)
  await expect(editor).toBeVisible()
  await editor.focus()
  await page.keyboard.press('Control+End')
  await page.keyboard.type(text)
}

/** Writes `answer` in item `number`'s blank and saves it with Enter (the field goes). */
async function fillBlank(page: Page, number: number, answer: string) {
  const field = answerField(page, number)
  await field.fill(answer)
  await field.press('Enter')
  await expect(field).toHaveCount(0)
}

/** The Material provider making `PHRASAL_VERBS` for `asked`: a plan, then the exercises. */
function phrasalVerbsOnRequest(
  asked: string,
  { exercisesDelayMs }: { exercisesDelayMs?: number } = {},
): Mapping[] {
  const plan = {
    kind: 'exercises',
    title: PHRASAL_VERBS.title,
    key: 'phrasal-verbs',
    category: null,
    outline: [],
  }
  return [
    answers(MATERIAL, 'plan', plan, { contains: [asked] }),
    answers(
      MATERIAL,
      'exercises',
      PHRASAL_VERBS,
      exercisesDelayMs === undefined ? {} : { delayMs: exercisesDelayMs },
    ),
  ]
}

/** "Generate material" on the panel: asks for `asked`, and the dialog says it is requested. */
async function generateMaterial(page: Page, asked: string) {
  await page.getByRole('button', { name: 'Generate material' }).click()
  const dialog = page.getByRole('dialog', { name: 'Generate material' })
  await dialog.getByRole('textbox', { name: 'What would you like?' }).fill(asked)
  await dialog.getByRole('button', { name: 'Send' }).click()
  await expect(dialog).toBeHidden()
  await expect(
    page.getByText(/^Requested\. The note-taker will make it when it is free\./),
  ).toBeAttached()
}

// ---------------------------------------------------------------- the folder and the api

async function readNote(file: string): Promise<string> {
  return readFile(path.join(folder, ...file.split('/')), 'utf8')
}

async function exists(file: string): Promise<boolean> {
  try {
    await access(path.join(folder, ...file.split('/')))
    return true
  } catch {
    return false
  }
}

interface State {
  items: { id: string; verdict: 'right' | 'wrong' | null }[]
}

async function readState(): Promise<State> {
  return JSON.parse(await readNote('.tutor/state.json')) as State
}

const verdicts = (state: State) => state.items.map((record) => record.verdict)

/** Notes and Material on their own providers, each with its own key and model. */
async function useOwnProviders(request: APIRequestContext) {
  for (const [task, mocked] of [
    ['notes', NOTES],
    ['material', MATERIAL],
  ] as const) {
    const provider: ProviderCreate = {
      name: mocked.name,
      kind: 'openai_compatible',
      base_url: baseUrl(mocked),
      api_key: mocked.key,
    }
    const settings = await json<Settings>(
      await request.post('/v1/llm/providers', { data: provider }),
    )
    const registered = settings.providers.find((candidate) => candidate.name === mocked.name)
    if (!registered) throw new Error(`${mocked.name} is not in the registry after adding it`)
    await json(
      await request.put(`/v1/llm/tasks/${task}`, {
        data: { provider_id: registered.id, model: mocked.model, same_as_conversation: false },
      }),
    )
  }
}

async function notebook(request: APIRequestContext): Promise<NotebookView> {
  return json<NotebookView>(await request.get('/v1/notebook'))
}

async function saveNotebook(
  request: APIRequestContext,
  settings: { folder: string | null; auto_material: boolean },
): Promise<NotebookView> {
  return json<NotebookView>(await request.put('/v1/notebook', { data: settings }))
}

async function json<T = unknown>(response: APIResponse): Promise<T> {
  if (!response.ok()) {
    throw new Error(`${response.url()}: HTTP ${String(response.status())} ${await response.text()}`)
  }
  return (await response.json()) as T
}
