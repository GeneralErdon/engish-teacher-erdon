import { execFile } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { mkdir, mkdtemp, readFile, rm, unlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import { promisify } from 'node:util'

import { expect, test, type APIRequestContext, type APIResponse, type Page } from '@playwright/test'

import type { components } from '../src/generated/api.js'
import { repoRoot } from './stack.js'
import {
  journal,
  jsonBody,
  noMistakes,
  openaiChat,
  openaiChatFails,
  PROMPT_PHRASE,
  resetWireMock,
  stub,
  wiremockUrl,
  type Mapping,
  type Prompt,
} from './wiremock.js'

/**
 * The learning folder, end to end (spec: "Test layers", Playwright). A conversation held in
 * Practice is saved as a note in the api's folder (`VT_NOTES_DIR`: `<workDir>/notes` in
 * `stack.ts`) when the learner leaves; the note-taker then completes it and makes study material;
 * Settings moves the folder and reports what the note-taker could not do.
 *
 * - The flows read and write the folder's files as the learner's editor would, through
 *   `services/api/tests/folder_snapshot.py` (the e2e has no YAML reader of its own).
 * - The conversation and its corrections run on the environment's provider (`/env/v1`). Notes
 *   and Material have their own mocked providers (`/notes/v1`, `/material/v1`), each answering
 *   only its own key and model, so the note-taker never waits on an open conversation's provider.
 * - Each stub answers one prompt, told apart by a phrase of it (`PROMPT_PHRASE`), some also by
 *   the request's text. A call nobody expected matches no stub and writes nothing.
 * - The note-taker works in the background after the conversation closes: the flows poll the
 *   folder with a bounded timeout, never a fixed sleep.
 *
 * Every flow starts with an empty folder, nothing registered and Automatic material off, and
 * leaves the note-taker idle: it shares the run's api with the other specs.
 */

type NotebookView = components['schemas']['NotebookView']
type Settings = components['schemas']['LlmSettingsView']
type ProviderCreate = components['schemas']['ProviderCreate']

test.describe.configure({ timeout: 60_000 })

/** The built-in provider: `VT_LLM_*` in `stack.ts`. */
const ENVIRONMENT = 'OpenAI-compatible (environment)'
const ENVIRONMENT_MODEL = 'env-model'

const PLAIN_TEXT =
  'Conversations and notes are saved in this folder as plain text, not encrypted like your settings.'

const NOTE_TAKER_TIMEOUT_MS = 20_000
/** Long enough never to fire on a working note-taker; a broken one fails instead of hanging. */
const POLL_MS = 100

const SNAPSHOT = path.join(repoRoot, 'services', 'api', 'tests', 'folder_snapshot.py')
const DAY_MS = 24 * 60 * 60 * 1000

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
  name: 'Notes (mock)',
  path: '/notes/v1',
  model: 'm-notes',
  key: 'note'.repeat(3) + randomBytes(6).toString('hex'),
}
const MATERIAL: Mocked = {
  name: 'Material (mock)',
  path: '/material/v1',
  model: 'm-material',
  key: 'matr'.repeat(3) + randomBytes(6).toString('hex'),
}

const baseUrl = (mocked: Mocked) => `${wiremockUrl()}${mocked.path}`

/** `mocked` answering `prompt` with `answer` (JSON unless a string), to its own key and model. */
function answers(
  mocked: Mocked,
  prompt: Prompt,
  answer: unknown,
  options: { contains?: string[]; priority?: number; delayMs?: number } = {},
): Mapping {
  return openaiChat({
    root: baseUrl(mocked),
    model: mocked.model,
    task: prompt,
    answer: typeof answer === 'string' ? answer : JSON.stringify(answer),
    authorization: `Bearer ${mocked.key}`,
    ...options,
  })
}

interface CorrectionAnswer {
  corrected: string
  items: { original: string; suggestion: string; kind: string; explanation: string }[]
}

/** One thing the learner types, and what the correction model says about it (none: no mistake). */
interface Turn {
  text: string
  correction?: CorrectionAnswer
}

/** The environment's provider: `reply` to every turn, and each turn's own correction. */
function conversation(reply: string, turns: Turn[]): Mapping[] {
  const root = `${wiremockUrl()}/env/v1`
  return [
    openaiChat({ root, model: ENVIRONMENT_MODEL, task: 'conversation', answer: reply }),
    ...turns.map((turn) =>
      openaiChat({
        root,
        model: ENVIRONMENT_MODEL,
        task: 'corrections',
        answer: turn.correction ? JSON.stringify(turn.correction) : noMistakes(turn.text),
        contains: [turn.text],
      }),
    ),
  ]
}

// ---------------------------------------------------------------- what the models say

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
const ARTICLES = {
  title: 'Articles',
  items: [
    { prompt: 'I would like ____ apple, please.', answers: ['an'] },
    { prompt: 'She is ____ engineer.', answers: ['an'] },
    { prompt: 'We saw ____ moon last night.', answers: ['the'] },
    { prompt: 'He has ____ dog and two cats.', answers: ['a'] },
    { prompt: 'It was ____ honest mistake.', answers: ['an'] },
  ],
}
const WORD_ORDER = {
  title: 'Word order',
  items: [
    { prompt: 'I like ____ very much. (it)', answers: ['it'] },
    { prompt: 'She ____ goes to the gym. (always)', answers: ['always'] },
    { prompt: 'We ____ been to Paris. (have never)', answers: ['have never'] },
    { prompt: 'They speak ____ well. (English)', answers: ['English'] },
    { prompt: 'He ____ late for work. (is often)', answers: ['is often'] },
  ],
}

function exercisesPlan(title: string, key: string) {
  return { kind: 'exercises', title, key, category: null, outline: [] }
}

/** What the plan call answers for anything not asked for by name: a guide. Stubbed so that a
 * guide made unasked would be written, and seen. */
const UNASKED_GUIDE_PLAN = {
  kind: 'guide',
  title: 'Phrasal verbs at work',
  key: null,
  category: 'Work',
  outline: ['Meetings', 'Emails'],
}
const UNASKED_GUIDE = '# Phrasal verbs at work\n\n## Meetings\n\nSet up a meeting.\n'

const ARTICLES_LABEL = 'Articles (a, an, the)'

// ---------------------------------------------------------------- the flows' shared state

/** The run's `VT_NOTES_DIR`, as `GET /v1/notebook` reports it: set before each flow. */
let folder = ''
/** Temporary folders a flow made, removed after it. */
let temporary: string[] = []

test.beforeEach(async ({ request }) => {
  await resetWireMock()
  await json(await request.delete('/v1/llm/settings'))
  const view = await saveNotebook(request, { folder: null, auto_material: false })
  expect(view.folder_source).toBe('environment')
  expect(view.folder).toBe(path.join(path.dirname(builtUi()), 'notes'))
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
  expect(text).toContain('"GET /v1/notebook HTTP/1.1" 200') // the right file
  expect(keysIn({ 'api log': { text } })).toEqual([])
})

// ---------------------------------------------------------------- the flows

test('a conversation is saved when the learner leaves, then the note-taker completes it', async ({
  page,
  request,
}) => {
  const reply = 'That sounds lovely! What else did you see there?'
  const turns: Turn[] = [
    {
      text: 'Yesterday I goed to the market with my sister.',
      correction: {
        corrected: 'Yesterday I went to the market with my sister.',
        items: [
          {
            original: 'goed',
            suggestion: 'went',
            kind: 'grammar',
            explanation: 'Irregular past: go, went.',
          },
        ],
      },
    },
    { text: 'We bought apples and a big watermelon.' },
  ]
  const notes = {
    title: 'A trip to the market',
    summary: 'The learner told how they went shopping with their sister.',
    topic: 'Shopping at the market',
    mistakes: [
      { key: 'past-simple-irregular', label: 'Irregular past simple', examples: ['goed → went'] },
    ],
    vocabulary: [
      { term: 'watermelon', meaning: 'a big fruit', example: 'We bought a big watermelon.' },
    ],
    progress: {
      add_goals: ['Tell a story in the past'],
      close_goals: [],
      focus: 'Irregular past forms when telling stories.',
      advice: ['Think of the past form before you start the sentence.'],
    },
    verdicts: [],
    requests: [],
  }
  await stub(
    ...conversation(reply, turns),
    // The Notes model takes its time: long enough to see the note saved before it answers.
    answers(NOTES, 'notes', notes, { delayMs: 1500 }),
  )

  await openPractice(page)
  for (const turn of turns) await say(page, turn, reply)
  await leavePractice(page, 'Home')

  // Saved first: the whole conversation is on disk before the Notes model has answered.
  const saved = await eventually(
    'saved note',
    async () => notesIn(await readFolder(folder))[0],
    () => diagnosis(request),
  )
  expect(saved.path).toMatch(/^sessions\/\d{4}-\d{2}-\d{2}-\d{4}\.md$/)
  expect(saved.meta).toMatchObject({
    type: 'session',
    level: 'B1',
    conversation_model: `${ENVIRONMENT} · ${ENVIRONMENT_MODEL}`,
    notes: 'pending',
    notes_attempts: 0,
    notes_error: null,
  })
  expect(saved.meta.title).toBeUndefined()
  for (const turn of turns) expect(saved.body).toContain(`**You:** ${turn.text}\n`)
  expect(saved.body.split(`**Tutor:** ${reply}\n`)).toHaveLength(turns.length + 1)
  expect(saved.body).toContain(
    '> **Correction:** Yesterday I went to the market with my sister.\n' +
      '> - ~~goed~~ → **went**: Irregular past: go, went.\n',
  )

  // Then enriched: the Notes pass's keys, and progress.md with its goal, focus and advice.
  const done = await eventually(
    'completed note',
    async () => {
      const read = await readFolder(folder)
      const [note] = notesIn(read)
      const finished = note?.meta.notes === 'done'
      return finished && stateIn(read)?.agent_focus === notes.progress.focus ? read : undefined
    },
    () => diagnosis(request),
  )
  const [note] = notesIn(done)
  expect(note?.path).toBe(saved.path)
  expect(note?.meta).toMatchObject({
    notes: 'done',
    notes_attempts: 0,
    notes_error: null,
    title: notes.title,
    summary: notes.summary,
    topic: 'shopping-at-the-market',
    mistakes: notes.mistakes,
    vocabulary: notes.vocabulary,
    requests: [],
  })
  expect(note?.body).toBe(saved.body) // the transcript is never rewritten
  expect(done['progress.md']?.meta).toMatchObject({
    type: 'progress',
    goals: [{ id: 'g1', title: 'Tell a story in the past', status: 'active' }],
    focus: notes.progress.focus,
    advice: notes.progress.advice,
  })
  expect(files(done)).toEqual(['.tutor/state.json', 'progress.md', saved.path])

  // The Notes pass ran on its own provider, after the conversation, and read all of it.
  const calls = await modelCalls()
  expect(calls.map((call) => `${String(call.prompt)} ${call.path} ${String(call.model)}`)).toEqual(
    expect.arrayContaining([
      `notes ${NOTES.path}/chat/completions ${NOTES.model}`,
      `conversation /env/v1/chat/completions ${ENVIRONMENT_MODEL}`,
      `corrections /env/v1/chat/completions ${ENVIRONMENT_MODEL}`,
    ]),
  )
  expect(calls.map((call) => call.prompt)).toHaveLength(5) // two replies, two corrections, notes
  const [notesCall] = calls.filter((call) => call.prompt === 'notes')
  expect(calls.at(-1)).toBe(notesCall)
  for (const turn of turns) expect(notesCall?.body).toContain(turn.text)
  expect(notesCall?.body).toContain('Yesterday I went to the market with my sister.')

  expect(await notebook(request)).toMatchObject({
    pending_notes: 0,
    pending_requests: 0,
    failed_requests: [],
    last_error: null,
  })
  expect(keysIn(done)).toEqual([])
})

test('material asked for in the conversation is made, and nothing else with the switch off', async ({
  page,
  request,
}) => {
  const asked: Turn = { text: 'Could you make me some exercises on phrasal verbs, please?' }
  const reply = 'Of course! I will leave them in your learning folder after our chat.'
  const notes = {
    title: 'Asking for phrasal verbs',
    summary: 'The learner asked for exercises on phrasal verbs.',
    topic: 'Study material',
    mistakes: [],
    vocabulary: [],
    // A new goal: with Automatic material on, it would get a guide.
    progress: {
      add_goals: ['Use phrasal verbs at work'],
      close_goals: [],
      focus: null,
      advice: null,
    },
    verdicts: [],
    requests: ['exercises on phrasal verbs'],
  }
  await stub(
    ...conversation(reply, [asked]),
    answers(NOTES, 'notes', notes),
    answers(MATERIAL, 'plan', exercisesPlan('Phrasal verbs', 'phrasal-verbs'), {
      contains: ['exercises on phrasal verbs'],
      priority: 1,
    }),
    answers(MATERIAL, 'plan', UNASKED_GUIDE_PLAN, { priority: 9 }),
    answers(MATERIAL, 'exercises', PHRASAL_VERBS),
    answers(MATERIAL, 'guide', UNASKED_GUIDE),
  )

  await openPractice(page)
  await say(page, asked, reply)
  await leavePractice(page, 'Home')

  const file = 'exercises/phrasal-verbs.md'
  await eventually(
    'requested exercises',
    async () => {
      const read = await readFolder(folder)
      const made = stateIn(read)?.created.some((created) => created.path === file)
      return made && stateIn(read)?.requests.length === 0 ? read : undefined
    },
    () => diagnosis(request),
  )
  // The note-taker runs one job at a time: a request queued now is made only once the
  // conversation's job, automatic material included, is over. Its set lands in the same file.
  await json(
    await request.post('/v1/notebook/requests', {
      data: { text: 'More exercises on phrasal verbs' },
    }),
  )
  const read = await eventually(
    'second set',
    async () => {
      const now = await readFolder(folder)
      return stateIn(now)?.items.length === 10 && stateIn(now)?.requests.length === 0
        ? now
        : undefined
    },
    () => diagnosis(request),
  )

  // Only what was asked for: the exercises (twice), no guide for the new goal.
  const [note] = notesIn(read)
  expect(note?.meta).toMatchObject({ notes: 'done', requests: notes.requests })
  expect(files(read)).toEqual(['.tutor/state.json', file, 'progress.md', note?.path])
  expect(read['progress.md']?.meta).toMatchObject({
    goals: [{ id: 'g1', title: 'Use phrasal verbs at work', status: 'active' }],
  })
  const exercises = read[file]
  expect(exercises?.meta).toMatchObject({ type: 'exercises', key: 'phrasal-verbs' })
  expect(exercises?.body).toMatch(/\n## Set 1 · \d{4}-\d{2}-\d{2}\n/)
  expect(exercises?.body).toMatch(/\n## Set 2 · \d{4}-\d{2}-\d{2}\n/)
  for (const [index, item] of PHRASAL_VERBS.items.entries()) {
    expect(exercises?.body).toContain(
      `${String(index + 1)}. ${item.prompt}\n   > [!success]- Solution\n   > ${item.answers.join(' / ')}\n`,
    )
  }
  expect(stateIn(read)?.created).toEqual([
    expect.objectContaining({ path: file, kind: 'exercises', key: 'phrasal-verbs' }),
  ])

  const material = (await modelCalls()).filter((call) => call.path.startsWith(MATERIAL.path))
  expect(material.map((call) => call.prompt)).toEqual(['plan', 'exercises', 'plan', 'exercises'])
  expect(material[0]?.body).toContain('exercises on phrasal verbs')
  expect(material[2]?.body).toContain('More exercises on phrasal verbs')
  expect((await notebook(request)).auto_material).toBe(false)
  expect(keysIn(read)).toEqual([])
})

test('automatic material for a mistake that keeps coming back', async ({ page, request }) => {
  // Turned on in Settings.
  await page.goto('/#/settings')
  const automatic = learningFolder(page).getByRole('switch', { name: 'Automatic material' })
  await expect(automatic).toHaveAttribute('aria-checked', 'false')
  await automatic.click()
  await expect(automatic).toHaveAttribute('aria-checked', 'true')
  expect((await notebook(request)).auto_material).toBe(true)

  // Two earlier conversations, already noted, with the same mistake.
  await seedNote({ daysAgo: 3, title: 'At the bakery', mistakes: [articles('a apple → an apple')] })
  await seedNote({ daysAgo: 2, title: 'My job', mistakes: [articles('a engineer → an engineer')] })
  await seedState()

  const turn: Turn = {
    text: 'I saw a elephant at the zoo yesterday.',
    correction: {
      corrected: 'I saw an elephant at the zoo yesterday.',
      items: [
        {
          original: 'a elephant',
          suggestion: 'an elephant',
          kind: 'grammar',
          explanation: 'Use an before a vowel sound.',
        },
      ],
    },
  }
  const reply = 'How exciting! Which animal did you like most?'
  await stub(
    ...conversation(reply, [turn]),
    answers(NOTES, 'notes', {
      title: 'A day at the zoo',
      summary: 'The learner talked about a visit to the zoo.',
      topic: 'The zoo',
      mistakes: [articles('a elephant → an elephant')],
      vocabulary: [],
      progress: { add_goals: [], close_goals: [], focus: null, advice: null },
      verdicts: [],
      requests: [],
    }),
    answers(MATERIAL, 'exercises', ARTICLES, {
      contains: [`The mistake to practise: ${ARTICLES_LABEL}`],
    }),
  )

  // The third conversation.
  await page.getByRole('link', { name: 'Practice', exact: true }).click()
  await practiceReady(page)
  await say(page, turn, reply)
  await leavePractice(page, 'Home')

  const file = 'exercises/articles.md'
  const read = await eventually(
    'automatic exercises',
    async () => {
      const now = await readFolder(folder)
      return stateIn(now)?.created.some((created) => created.path === file) ? now : undefined
    },
    () => diagnosis(request),
  )
  const notes = notesIn(read)
  expect(notes.map((note) => note.meta.notes)).toEqual(['done', 'done', 'done'])
  expect(read[file]?.meta).toMatchObject({ type: 'exercises', key: 'articles', title: 'Articles' })
  expect(read[file]?.body).toMatch(/\n## Set 1 · \d{4}-\d{2}-\d{2}\n/)
  for (const item of ARTICLES.items) expect(read[file]?.body).toContain(`. ${item.prompt}\n`)
  expect(stateIn(read)?.created).toEqual([
    expect.objectContaining({ path: file, kind: 'exercises', key: 'articles' }),
  ])
  expect(files(read).filter((name) => !name.startsWith('sessions/'))).toEqual([
    '.tutor/state.json',
    file,
    'progress.md',
  ])

  const calls = await modelCalls()
  // The tutor started with the earlier notes in mind, and the Notes pass reused their key.
  const [opening] = calls.filter((call) => call.prompt === 'conversation')
  expect(opening?.body).toContain(`Recurring mistakes: ${ARTICLES_LABEL} (2 sessions)`)
  const [notesCall] = calls.filter((call) => call.prompt === 'notes')
  expect(notesCall?.body).toContain(`articles: ${ARTICLES_LABEL}`)
  // The key picks the exercises: no plan call, one set, with the learner's own examples.
  const material = calls.filter((call) => call.path.startsWith(MATERIAL.path))
  expect(material.map((call) => call.prompt)).toEqual(['exercises'])
  expect(material[0]?.body).toContain('a engineer')
  expect(await notebook(request)).toMatchObject({ pending_notes: 0, last_error: null })
  expect(keysIn(read)).toEqual([])
})

test("the learner's edits win", async ({ page, request }) => {
  await saveNotebook(request, { folder: null, auto_material: true })
  await stub(
    answers(MATERIAL, 'plan', exercisesPlan('Phrasal verbs', 'phrasal-verbs'), {
      contains: ['Exercises on phrasal verbs'],
    }),
    answers(MATERIAL, 'plan', exercisesPlan('Articles', 'articles'), {
      contains: ['Exercises on articles'],
    }),
    answers(MATERIAL, 'exercises', PHRASAL_VERBS, {
      contains: ['The mistake to practise: Phrasal verbs'],
    }),
    // Also what a new set for `articles` would be: if it came back, it would be written.
    answers(MATERIAL, 'exercises', ARTICLES, { contains: ['The mistake to practise: Articles'] }),
    answers(MATERIAL, 'exercises', WORD_ORDER, {
      contains: ['The mistake to practise: Word order'],
    }),
  )
  // Two exercise files the agent made, asked for through the api.
  for (const text of ['Exercises on phrasal verbs', 'Exercises on articles']) {
    await json(await request.post('/v1/notebook/requests', { data: { text } }))
  }
  const phrasal = 'exercises/phrasal-verbs.md'
  const deleted = 'exercises/articles.md'
  const made = await eventually(
    'requested exercises',
    async () => {
      const now = await readFolder(folder)
      const state = stateIn(now)
      return state?.created.length === 2 && state.requests.length === 0 ? now : undefined
    },
    () => diagnosis(request),
  )
  expect(files(made)).toEqual(['.tutor/state.json', deleted, phrasal])

  // The learner's edits: a goal of theirs marked done (and a focus and a paragraph of their own),
  // two blanks filled in, and one exercises file deleted.
  await writeInFolder(
    'progress.md',
    [
      '---',
      'type: progress',
      'goals:',
      '- id: g1',
      '  title: Use articles correctly',
      '  status: done',
      '  since: 2026-11-20',
      'focus: Articles before vowel sounds, in my own words.',
      'advice: []',
      '---',
      '',
      'My own plan: one short story every evening.',
      '',
    ].join('\n'),
  )
  const [switchOff, getUp] = PHRASAL_VERBS.items
  if (!switchOff || !getUp) throw new Error('PHRASAL_VERBS lost its first items')
  const filled = (made[phrasal]?.text ?? '')
    .replace(`1. ${switchOff.prompt}`, `1. ${switchOff.prompt.replace('____', 'switch off')}`)
    .replace(`2. ${getUp.prompt}`, `2. ${getUp.prompt.replace('____', 'got on')}`)
  expect(filled).not.toBe(made[phrasal]?.text)
  await writeInFolder(phrasal, filled)
  await unlink(path.join(folder, deleted))
  // Both mistakes keep coming back: two earlier sessions each, and the next one.
  await seedNote({
    daysAgo: 3,
    title: 'My car',
    mistakes: [articles('a old → an old'), wordOrder()],
  })
  await seedNote({
    daysAgo: 2,
    title: 'My house',
    mistakes: [articles('a hour → an hour'), wordOrder()],
  })

  const turn: Turn = {
    text: 'I have a old car and I like very much it.',
    correction: {
      corrected: 'I have an old car and I like it very much.',
      items: [
        {
          original: 'a old',
          suggestion: 'an old',
          kind: 'grammar',
          explanation: 'An before a vowel.',
        },
        {
          original: 'like very much it',
          suggestion: 'like it very much',
          kind: 'grammar',
          explanation: 'The object goes after the verb.',
        },
      ],
    },
  }
  const reply = 'Old cars have a lot of character! Where do you drive it?'
  const agentAdvice = ['Read your sentence aloud before you send it.']
  await stub(
    ...conversation(reply, [turn]),
    answers(NOTES, 'notes', {
      title: 'My old car',
      summary: 'The learner described their car.',
      topic: 'Cars',
      mistakes: [articles('a old car → an old car'), wordOrder()],
      vocabulary: [],
      progress: {
        // The learner's goal again, and closing it as dropped: neither may undo their "done".
        add_goals: ['Use articles correctly'],
        close_goals: [{ id: 'g1', status: 'dropped' }],
        focus: 'A focus the agent would like.',
        advice: agentAdvice,
      },
      verdicts: [
        {
          item: 'phrasal-verbs/1/2',
          correct: false,
          explanation: 'Get up means to leave your bed.',
        },
      ],
      requests: [],
    }),
  )
  const before = (await modelCalls()).length

  // The next conversation.
  await openPractice(page)
  await say(page, turn, reply)
  await leavePractice(page, 'Home')

  // The other recurring mistake gets its exercises: the pass, automatic material included, is over.
  const after = await eventually(
    'automatic exercises for the other mistake',
    async () => {
      const now = await readFolder(folder)
      const state = stateIn(now)
      return state?.created.some((created) => created.path === 'exercises/word-order.md')
        ? now
        : undefined
    },
    () => diagnosis(request),
  )

  // The goal is still done, and the focus and the paragraph are still theirs; the empty advice
  // was the agent's to fill.
  expect(after['progress.md']?.meta).toMatchObject({
    goals: [{ id: 'g1', title: 'Use articles correctly', status: 'done', since: '2026-11-20' }],
    focus: 'Articles before vowel sounds, in my own words.',
    advice: agentAdvice,
  })
  expect(after['progress.md']?.body).toContain('My own plan: one short story every evening.')

  // Each filled-in blank has its verdict: the code's for the accepted answer, the model's for
  // the other.
  const lines = (after[phrasal]?.text ?? '').split('\n')
  const under = (start: string) => lines[lines.findIndex((line) => line.startsWith(start)) + 1]
  expect(under('1. Please switch off the lights')).toBe('   ✓')
  expect(under('2. I need to got on early')).toBe('   ✗ get up: Get up means to leave your bed.')
  expect(
    stateIn(after)
      ?.items.filter((item) => item.path === phrasal)
      .map((item) => [item.id, item.verdict]),
  ).toEqual([
    ['phrasal-verbs/1/1', 'right'],
    ['phrasal-verbs/1/2', 'wrong'],
    ['phrasal-verbs/1/3', null],
    ['phrasal-verbs/1/4', null],
    ['phrasal-verbs/1/5', null],
  ])
  const calls = (await modelCalls()).slice(before)
  const [notesCall] = calls.filter((call) => call.prompt === 'notes')
  expect(notesCall?.body).toContain(`phrasal-verbs/1/2 | ${getUp.prompt} | get up | got on`)
  expect(notesCall?.body).not.toContain('phrasal-verbs/1/1 |') // matched by the code

  // The deleted file is not back, although its mistake keeps coming back.
  expect(after[deleted]).toBeUndefined()
  expect(stateIn(after)?.deleted).toEqual([expect.objectContaining({ path: deleted })])
  expect(
    calls.filter((call) => call.path.startsWith(MATERIAL.path)).map((call) => call.body),
  ).toEqual([expect.stringContaining('The mistake to practise: Word order')])
  expect(notesIn(after).map((note) => note.meta.notes)).toEqual(['done', 'done', 'done'])
  expect(await notebook(request)).toMatchObject({ pending_notes: 0, last_error: null })
  expect(keysIn(after)).toEqual([])
})

test('Settings: another folder, the plain-text notice, and a note-taker that fails', async ({
  page,
  request,
}) => {
  const turn: Turn = { text: 'I would like to visit London next summer.' }
  const reply = 'London is great in summer! What would you like to see?'
  await stub(
    ...conversation(reply, [turn]),
    // It repeats the key it was sent, as some servers do: the key must still not come out.
    openaiChatFails({
      root: baseUrl(NOTES),
      status: 500,
      message: 'The model crashed while serving {{request.headers.Authorization}}',
      templated: true,
    }),
  )
  const other = path.join(await mkdtemp(path.join(tmpdir(), 'vt-e2e-folder-')), 'learning')
  temporary.push(path.dirname(other))

  // Settings shows where notes go now, and says they are plain text; another folder is saved.
  await page.goto('/#/settings')
  const block = learningFolder(page)
  const field = block.getByRole('textbox', { name: 'Folder' })
  await expect(field).toHaveValue('')
  await expect(field).toHaveAttribute('placeholder', folder)
  await expect(block.getByText(PLAIN_TEXT)).toBeVisible()
  await field.fill(other)
  await block.getByRole('button', { name: 'Save', exact: true }).click()
  await expect(block.getByRole('button', { name: 'Use default' })).toBeVisible()
  await expect(field).toHaveValue(other)
  expect(await notebook(request)).toMatchObject({ folder: other, folder_source: 'saved' })

  // A conversation.
  await page.getByRole('link', { name: 'Practice', exact: true }).click()
  await practiceReady(page)
  await say(page, turn, reply)
  await leavePractice(page, 'Home')

  // The note lands in the new folder, and stays pending: the Notes provider failed.
  const failed = await eventually(
    'failed Notes pass in the new folder',
    async () => {
      const [note] = notesIn(await readFolder(other))
      return note && note.meta.notes_attempts >= 1 ? note : undefined
    },
    () => diagnosis(request, [other]),
  )
  // Keys first: a failing assertion below prints what it got, and that must never be a key.
  expect(keysIn(await readFolder(other))).toEqual([])
  expect(failed.meta).toMatchObject({ notes: 'pending', notes_attempts: 1 })
  expect(failed.meta.notes_error).toContain('The provider failed (HTTP 500)')
  expect(failed.meta.notes_error).toContain('[API key]')
  expect(failed.body).toContain(`**You:** ${turn.text}\n`)
  expect(notesIn(await readFolder(folder))).toEqual([]) // nothing in the old one
  const view = await notebook(request)
  expect(keysIn({ 'GET /v1/notebook': { text: JSON.stringify(view) } })).toEqual([])
  expect(view).toMatchObject({ folder: other, pending_notes: 1, pending_requests: 0 })
  expect(view.last_error).toContain(`Notes for ${failed.path} could not be taken`)

  // Opened once that has happened, Settings says so: one conversation waiting for its notes, and
  // what went wrong, keyless. (The learner moved the folder in Settings a few seconds ago: what
  // it showed then is out of date.)
  await page.getByRole('link', { name: 'Settings', exact: true }).click()
  await expect(block.getByRole('status')).toHaveText('1 conversation waiting for notes.')
  const alert = block.getByRole('alert').filter({ hasText: 'The note-taker could not finish' })
  await expect(alert).toBeVisible()
  expect(keysIn({ 'the alert': { text: (await alert.textContent()) ?? '' } })).toEqual([])
  await expect(alert).toContainText(
    `Notes for ${failed.path} could not be taken: The provider failed (HTTP 500)`,
  )
  await expect(alert).toContainText('[API key]')
  const notesCalls = (await modelCalls()).filter((call) => call.prompt === 'notes')
  expect(notesCalls.map((call) => call.path)).toEqual([`${NOTES.path}/chat/completions`])

  // Back to the default folder.
  await block.getByRole('button', { name: 'Use default' }).click()
  await expect(field).toHaveValue('')
  await expect(field).toHaveAttribute('placeholder', folder)
  expect(await notebook(request)).toMatchObject({ folder, folder_source: 'environment' })
})

// ---------------------------------------------------------------- Practice and Settings

async function openPractice(page: Page) {
  await page.goto('/#/practice')
  await practiceReady(page)
}

/** The conversation has started, on the environment's provider. */
async function practiceReady(page: Page) {
  await expect(page.getByText(`${ENVIRONMENT} · ${ENVIRONMENT_MODEL}`)).toBeVisible()
  await expect(page.getByRole('textbox', { name: 'Message' })).toBeEnabled()
}

/** Type a turn, and wait for the reply and the correction (so none is in flight at the end). */
async function say(page: Page, turn: Turn, reply: string) {
  const message = page.getByRole('textbox', { name: 'Message' })
  await message.fill(turn.text)
  await message.press('Enter')
  const exchange = page
    .getByRole('list', { name: 'Conversation' })
    .getByRole('listitem')
    .filter({ hasText: turn.text })
  await expect(exchange).toContainText(reply)
  const count = turn.correction?.items.length ?? 0
  const verdict =
    count === 0 ? 'Looks good' : count === 1 ? '1 correction' : `${String(count)} corrections`
  await expect(exchange.getByText(verdict, { exact: true })).toBeVisible()
}

/** Leave Practice through the navigation, as the learner does: the conversation ends. */
async function leavePractice(page: Page, to: 'Home' | 'Settings') {
  await page.getByRole('link', { name: to, exact: true }).click()
  await expect(page.getByRole('textbox', { name: 'Message' })).toHaveCount(0)
}

const learningFolder = (page: Page) => page.getByRole('region', { name: 'Learning folder' })

// ---------------------------------------------------------------- the learning folder

/** A file as `folder_snapshot.py` reads it. */
interface FolderFile {
  text: string
  meta?: Record<string, unknown> | null
  body?: string
  json?: unknown
}
/** Every file of a folder, by relative path. */
type Folder = Partial<Record<string, FolderFile>>

interface SessionMeta {
  type: string
  notes: 'pending' | 'done'
  notes_attempts: number
  notes_error: string | null
  title?: string
}
interface Note {
  path: string
  meta: SessionMeta
  body: string
}

interface CreatedFile {
  path: string
  kind: 'exercises' | 'guide'
  key: string
}
interface State {
  created: CreatedFile[]
  deleted: CreatedFile[]
  items: { id: string; path: string; verdict: 'right' | 'wrong' | null }[]
  requests: { id: string; text: string }[]
  agent_focus: string | null
}

const execFileAsync = promisify(execFile)

async function readFolder(root: string): Promise<Folder> {
  const { stdout } = await execFileAsync(
    'uv',
    ['run', '--project', repoRoot, 'python', SNAPSHOT, root],
    { maxBuffer: 64 * 1024 * 1024 },
  )
  return JSON.parse(stdout) as Folder
}

const files = (read: Folder) => Object.keys(read).sort()

/** The session notes, by name. */
function notesIn(read: Folder): Note[] {
  return Object.entries(read)
    .flatMap(([file, entry]) =>
      file.startsWith('sessions/') && entry?.meta
        ? [{ path: file, meta: entry.meta as unknown as SessionMeta, body: entry.body ?? '' }]
        : [],
    )
    .sort((a, b) => a.path.localeCompare(b.path))
}

function stateIn(read: Folder): State | undefined {
  return (read['.tutor/state.json']?.json ?? undefined) as State | undefined
}

async function writeInFolder(file: string, text: string) {
  const target = path.join(folder, file)
  await mkdir(path.dirname(target), { recursive: true })
  await writeFile(target, text, 'utf8')
}

interface Mistake {
  key: string
  label: string
  examples: string[]
}

const articles = (example: string): Mistake => ({
  key: 'articles',
  label: ARTICLES_LABEL,
  examples: [example],
})
const wordOrder = (): Mistake => ({
  key: 'word-order',
  label: 'Word order',
  examples: ['like very much it → like it very much'],
})

/** A note of an earlier conversation, its Notes pass done, as the api leaves one. */
async function seedNote({
  daysAgo,
  title,
  mistakes,
}: {
  daysAgo: number
  title: string
  mistakes: Mistake[]
}) {
  const started = new Date(Date.now() - daysAgo * DAY_MS)
  const iso = (date: Date) => date.toISOString().replace(/\.\d{3}Z$/, '+00:00')
  const name = iso(started).slice(0, 16).replace('T', '-').replace(':', '')
  // JSON strings are YAML strings.
  const q = (text: string) => JSON.stringify(text)
  const text = [
    '---',
    'type: session',
    `started: ${q(iso(started))}`,
    `ended: ${q(iso(new Date(started.getTime() + 10 * 60 * 1000)))}`,
    'level: B1',
    `conversation_model: ${q(`${ENVIRONMENT} · ${ENVIRONMENT_MODEL}`)}`,
    'notes: done',
    'notes_attempts: 0',
    'notes_error: null',
    `title: ${q(title)}`,
    `summary: ${q(`The learner talked about ${title.toLowerCase()}.`)}`,
    `topic: ${q(title.toLowerCase().replaceAll(' ', '-'))}`,
    'mistakes:',
    ...mistakes.flatMap((mistake) => [
      `- key: ${q(mistake.key)}`,
      `  label: ${q(mistake.label)}`,
      '  examples:',
      ...mistake.examples.map((example) => `  - ${q(example)}`),
    ]),
    'vocabulary: []',
    'requests: []',
    '---',
    '',
    '## Conversation',
    '',
    `**You:** Let me tell you about ${title.toLowerCase()}.`,
    '',
    '**Tutor:** Please do!',
    '',
  ].join('\n')
  await writeInFolder(`sessions/${name}.md`, text)
}

/** `.tutor/state.json` as an agent that has made nothing yet leaves it. */
async function seedState() {
  await writeInFolder('.tutor/state.json', `${JSON.stringify({ version: 1 })}\n`)
}

/** Which keys appear where, by whose key they are; never the keys themselves. */
function keysIn(read: Folder): string[] {
  return Object.entries(read).flatMap(([where, entry]) =>
    [NOTES, MATERIAL]
      .filter((mocked) => entry?.text.includes(mocked.key))
      .map((mocked) => `${mocked.name}'s key in ${where}`),
  )
}

/** `check()` once it is not `undefined`; fails after `NOTE_TAKER_TIMEOUT_MS` with `diagnose()`. */
async function eventually<T>(
  what: string,
  check: () => Promise<T | undefined>,
  diagnose: () => Promise<unknown>,
): Promise<T> {
  const deadline = Date.now() + NOTE_TAKER_TIMEOUT_MS
  for (;;) {
    const found = await check()
    if (found !== undefined) return found
    if (Date.now() > deadline) {
      const seconds = String(NOTE_TAKER_TIMEOUT_MS / 1000)
      throw new Error(
        `No ${what} within ${seconds} s:\n${JSON.stringify(await diagnose(), null, 2)}`,
      )
    }
    await delay(POLL_MS)
  }
}

/** What a timeout reports: the notebook's status, the folders' files and the model calls. No
 * keys: the view redacts them, and the calls are prompts, paths and models. */
async function diagnosis(request: APIRequestContext, more: string[] = []) {
  const folders = await Promise.all(
    [folder, ...more].map(async (root) => [root, files(await readFolder(root))] as const),
  )
  return {
    view: await notebook(request),
    files: Object.fromEntries(folders),
    calls: (await modelCalls()).map(
      (call) => `${String(call.prompt)} ${call.path} ${String(call.model)}`,
    ),
  }
}

// ---------------------------------------------------------------- the mock and the api

interface Call {
  prompt: Prompt | undefined
  path: string
  model: unknown
  body: string
}

/** Every model call the mock received since the flow began, oldest first. */
async function modelCalls(): Promise<Call[]> {
  const phrases = Object.entries(PROMPT_PHRASE) as [Prompt, string][]
  return (await journal())
    .filter((logged) => logged.method === 'POST')
    .map((logged) => ({
      prompt: phrases.find(([, phrase]) => logged.body.includes(phrase))?.[0],
      path: new URL(logged.url, wiremockUrl()).pathname,
      model: jsonBody(logged).model,
      body: logged.body,
    }))
}

/** The run's copy of the built UI, made by `global-setup.ts` beside the notes folder. */
function builtUi(): string {
  const ui = process.env.VT_E2E_UI_DIR
  if (!ui) throw new Error('VT_E2E_UI_DIR is not set: run the tests with `just e2e`.')
  return ui
}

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
