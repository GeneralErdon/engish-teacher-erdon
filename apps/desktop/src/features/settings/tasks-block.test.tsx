import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import type { Schemas } from '@/lib/api/client'
import {
  ANTHROPIC_AT_WORK,
  LLAMA_AT_HOME,
  fakeApi,
  pending,
  savedSettings,
  type FakeApi,
} from '@/test/fake-api'
import {
  field,
  modelField,
  openLanguageModel,
  optionsOf,
  precedes,
  providerForm,
  providerSelect,
  providersBlock,
  taskRow,
  tasksBlock,
} from '@/test/language-model'

import { taskLabel } from './use-llm'

const modelButtons = (list: HTMLElement) =>
  within(list)
    .getAllByRole('button')
    .map((button) => button.textContent)

describe('taskLabel', () => {
  it.each([
    ['conversation', 'Conversation'],
    ['corrections', 'Corrections'],
    ['notes', 'Notes'],
    ['material', 'Material'],
  ] as const)('names %s as %s, as the api does', (task, label) => {
    expect(taskLabel(task)).toBe(label)
  })
})

describe('Tasks', () => {
  it('lists the four tasks in display order, Notes and Material following the conversation', async () => {
    await openLanguageModel()

    // Global Constraints: four rows, added by the new tasks with no layout change.
    const rows = tasksBlock().getAllByRole('group')
    expect(rows.map((row) => row.querySelector('legend')?.textContent)).toEqual([
      'Conversation',
      'Corrections',
      'Notes',
      'Material',
    ])

    for (const task of ['Notes', 'Material'] as const) {
      expect(providerSelect(task)).toHaveDisplayValue('Same as conversation')
      expect(optionsOf(providerSelect(task))).toEqual([
        'Same as conversation',
        'OpenAI-compatible (environment)',
      ])
      expect(taskRow(task).queryByRole('textbox')).not.toBeInTheDocument()
      const lower = task.toLowerCase()
      expect(screen.queryByRole('button', { name: `Save ${lower}` })).not.toBeInTheDocument()
      expect(screen.queryByRole('button', { name: `Test ${lower}` })).not.toBeInTheDocument()
    }
  })

  it('saving Material on another provider sends it to that task only', async () => {
    const api = fakeApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
    })
    const { user } = await openLanguageModel(api)

    await user.selectOptions(providerSelect('Material'), 'Anthropic at work')
    await user.clear(modelField('Material'))
    await user.click(await taskRow('Material').findByRole('button', { name: 'claude-haiku-4-5' }))
    await user.click(screen.getByRole('button', { name: 'Save material' }))

    await waitFor(() => {
      expect(api.sent.get('PUT /v1/llm/tasks/material')).toHaveLength(1)
    })
    expect(api.sent.get('PUT /v1/llm/tasks/material')?.[0]).toMatchObject({
      provider_id: 'anthropic-work',
      model: 'claude-haiku-4-5',
    })
    expect(api.settings.tasks[3]).toEqual({
      task: 'material',
      provider_id: 'anthropic-work',
      model: 'claude-haiku-4-5',
      same_as_conversation: false,
    })
    // Notes still follows the conversation.
    expect(providerSelect('Notes')).toHaveDisplayValue('Same as conversation')
    expect(api.sent.has('PUT /v1/llm/tasks/notes')).toBe(false)
  })

  it('corrections start as same as conversation, with no model field', async () => {
    await openLanguageModel()

    expect(tasksBlock().getByRole('heading', { name: 'Tasks', level: 3 })).toBeInTheDocument()

    // Conversation: the environment's provider and model, and only real providers to pick.
    const conversation = providerSelect('Conversation')
    expect(conversation).toHaveDisplayValue('OpenAI-compatible (environment)')
    expect(optionsOf(conversation)).toEqual(['OpenAI-compatible (environment)'])
    expect(modelField('Conversation')).toHaveValue('gemma-3-4b-it-q4')
    expect(screen.getByRole('button', { name: 'Test conversation' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Save conversation' })).toBeInTheDocument()

    // Corrections: "Same as conversation" comes first, and needs no model, test or save.
    const corrections = providerSelect('Corrections')
    expect(corrections).toHaveDisplayValue('Same as conversation')
    expect(optionsOf(corrections)).toEqual([
      'Same as conversation',
      'OpenAI-compatible (environment)',
    ])
    expect(taskRow('Corrections').queryByRole('textbox')).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Test corrections' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Save corrections' })).not.toBeInTheDocument()
  })

  it('picking a provider loads its models and filters as you type', async () => {
    const api = fakeApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
    })
    const { user } = await openLanguageModel(api)

    await user.selectOptions(providerSelect('Corrections'), 'Anthropic at work')
    await user.clear(modelField('Corrections'))

    // The list loads on its own, from the provider's saved connection.
    const corrections = taskRow('Corrections')
    expect(await corrections.findByText('3 models available.')).toBeInTheDocument()
    const list = corrections.getByRole('list', { name: 'Available models' })
    expect(modelButtons(list)).toEqual(['claude-haiku-4-5', 'claude-opus-5-5', 'claude-sonnet-4-5'])

    // Typing filters what was loaded: one request per provider, not per keystroke.
    await user.type(modelField('Corrections'), 'haiku')
    expect(modelButtons(list)).toEqual(['claude-haiku-4-5'])
    expect(api.calls('GET /v1/llm/providers/anthropic-work/models')).toBe(1)

    // The list is kept per provider: another task picking it asks no more.
    await user.selectOptions(providerSelect('Conversation'), 'Anthropic at work')
    await user.clear(modelField('Conversation'))
    expect(await taskRow('Conversation').findByText('3 models available.')).toBeInTheDocument()
    expect(api.calls('GET /v1/llm/providers/anthropic-work/models')).toBe(1)
  })

  it('a typed model is saved when the provider cannot list models', async () => {
    const down = 'Could not connect to http://localhost:8080/v1.'
    const api = fakeApi({
      providerModels: (request) =>
        request.url.includes('/v1/llm/providers/llama-home/')
          ? Response.json({ detail: down }, { status: 502 })
          : undefined,
    })
    api.settings = savedSettings([LLAMA_AT_HOME], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
    })
    const { user } = await openLanguageModel(api)

    await user.selectOptions(providerSelect('Conversation'), 'llama.cpp at home')

    // The provider's message is the field's hint, and typing stays possible.
    await waitFor(() => {
      expect(modelField('Conversation')).toHaveAccessibleDescription(
        /Could not connect to http:\/\/localhost:8080\/v1\./,
      )
    })
    expect(
      taskRow('Conversation').queryByRole('list', { name: 'Available models' }),
    ).not.toBeInTheDocument()
    expect(modelField('Conversation')).toBeEnabled()
    await user.clear(modelField('Conversation'))
    await user.type(modelField('Conversation'), 'my-local-model')
    await user.click(screen.getByRole('button', { name: 'Save conversation' }))

    await waitFor(() => {
      expect(api.settings.tasks[0]).toEqual({
        task: 'conversation',
        provider_id: 'llama-home',
        model: 'my-local-model',
        same_as_conversation: false,
      })
    })
    const [saved] = api.sent.get('PUT /v1/llm/tasks/conversation') ?? []
    expect(saved).toMatchObject({ provider_id: 'llama-home', model: 'my-local-model' })
    expect((saved as Schemas['TaskInput']).same_as_conversation).not.toBe(true)
    expect(providerSelect('Conversation')).toHaveDisplayValue('llama.cpp at home')
    expect(modelField('Conversation')).toHaveValue('my-local-model')
  })

  it('test runs the model on screen before saving', async () => {
    const missing = 'Not found (HTTP 404): check the base URL and the model name.'
    const api = fakeApi({
      test: (_request, body) =>
        (body as Schemas['TaskTestRequest']).model === 'missing-model'
          ? Response.json({ ok: false, latency_ms: null, reply: null, error: missing })
          : undefined,
    })
    const { user } = await openLanguageModel(api)

    await user.clear(modelField('Conversation'))
    await user.type(modelField('Conversation'), 'qwen3:8b')
    await user.click(screen.getByRole('button', { name: 'Test conversation' }))

    expect(await screen.findByText(/Replied in 842 ms/)).toBeInTheDocument()
    expect(screen.getByText(/Hello! Ready to practise\?/)).toBeInTheDocument()
    expect(api.sent.get('POST /v1/llm/test')).toEqual([
      { provider_id: 'environment', model: 'qwen3:8b' },
    ])
    // Testing saves nothing.
    expect(api.sent.has('PUT /v1/llm/tasks/conversation')).toBe(false)
    expect(api.settings.tasks[0]?.model).toBe('gemma-3-4b-it-q4')

    // A failed test says so, with the provider's message.
    await user.clear(modelField('Conversation'))
    await user.type(modelField('Conversation'), 'missing-model')
    await user.click(screen.getByRole('button', { name: 'Test conversation' }))
    expect(await screen.findByText('The test failed')).toBeInTheDocument()
    expect(screen.getByText(missing)).toBeInTheDocument()
  })

  it('saving corrections on another provider shows it after reload', async () => {
    const api = fakeApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
    })
    const first = await openLanguageModel(api)

    await first.user.selectOptions(providerSelect('Corrections'), 'Anthropic at work')
    await first.user.clear(modelField('Corrections'))
    await first.user.click(
      await taskRow('Corrections').findByRole('button', { name: 'claude-haiku-4-5' }),
    )
    expect(modelField('Corrections')).toHaveValue('claude-haiku-4-5')
    await first.user.click(screen.getByRole('button', { name: 'Save corrections' }))

    await waitFor(() => {
      expect(api.sent.get('PUT /v1/llm/tasks/corrections')).toHaveLength(1)
    })
    expect(api.sent.get('PUT /v1/llm/tasks/corrections')?.[0]).toMatchObject({
      provider_id: 'anthropic-work',
      model: 'claude-haiku-4-5',
    })
    first.unmount()

    // A fresh app reads it back from the api.
    const { user } = await openLanguageModel(api)
    expect(providerSelect('Corrections')).toHaveDisplayValue('Anthropic at work')
    expect(modelField('Corrections')).toHaveValue('claude-haiku-4-5')
    expect(providerSelect('Conversation')).toHaveDisplayValue('OpenAI-compatible (environment)')
    expect(modelField('Conversation')).toHaveValue('gemma-3-4b-it-q4')

    // Back to following the conversation: saved at once, and the model field goes.
    await user.selectOptions(providerSelect('Corrections'), 'Same as conversation')
    await waitFor(() => {
      expect(api.sent.get('PUT /v1/llm/tasks/corrections')).toHaveLength(2)
    })
    expect(api.sent.get('PUT /v1/llm/tasks/corrections')?.[1]).toMatchObject({
      same_as_conversation: true,
    })
    expect(api.settings.tasks[1]).toEqual({
      task: 'corrections',
      provider_id: null,
      model: null,
      same_as_conversation: true,
    })
    expect(taskRow('Corrections').queryByRole('textbox')).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Save corrections' })).not.toBeInTheDocument()
  })
})

const SAVED_NOTICE = 'Saved. It applies from the next conversation.'
const failure = (status: number, detail: string) => () => Response.json({ detail }, { status })

describe('Tasks: audit', () => {
  it('says a saved task applies from the next conversation, under that task', async () => {
    const { user } = await openLanguageModel()

    await user.clear(modelField('Conversation'))
    await user.type(modelField('Conversation'), 'qwen3:8b')
    await user.click(screen.getByRole('button', { name: 'Save conversation' }))

    const notice = () => screen.getByText(SAVED_NOTICE)
    expect(await screen.findByText(SAVED_NOTICE)).toHaveAttribute('role', 'status')
    expect(precedes(screen.getByRole('group', { name: 'Conversation' }), notice())).toBe(true)
    expect(precedes(notice(), screen.getByRole('group', { name: 'Corrections' }))).toBe(true)
    expect(modelField('Conversation')).toHaveValue('qwen3:8b')

    // Saving corrections moves it there: one notice, under the task saved last.
    await user.selectOptions(providerSelect('Corrections'), 'OpenAI-compatible (environment)')
    await user.click(await taskRow('Corrections').findByRole('button', { name: 'qwen3:8b' }))
    await user.click(screen.getByRole('button', { name: 'Save corrections' }))
    await waitFor(() => {
      expect(precedes(screen.getByRole('group', { name: 'Corrections' }), notice())).toBe(true)
    })
    expect(screen.getAllByText(SAVED_NOTICE)).toHaveLength(1)
  })

  it('reloads the model list on demand', async () => {
    const { user, api } = await openLanguageModel()
    const row = taskRow('Conversation')
    expect(await row.findByText('2 models available.')).toBeInTheDocument()
    expect(api.calls('GET /v1/llm/providers/environment/models')).toBe(1)

    api.models['http://llm:8080/v1'] = ['gemma-3-4b-it-q4', 'qwen3:8b', 'llama3.2:3b']
    await user.click(row.getByRole('button', { name: 'Reload' }))

    expect(await row.findByText('3 models available.')).toBeInTheDocument()
    expect(api.calls('GET /v1/llm/providers/environment/models')).toBe(2)
  })

  it('reports a failed save, keeps what was typed, and a test clears it', async () => {
    const api = fakeApi({ assignTask: failure(500, 'disk full') })
    const { user } = await openLanguageModel(api)

    await user.clear(modelField('Conversation'))
    await user.type(modelField('Conversation'), 'qwen3:8b')
    await user.click(screen.getByRole('button', { name: 'Save conversation' }))

    expect(await screen.findByText('Could not save')).toBeInTheDocument()
    expect(screen.getByText('disk full')).toBeInTheDocument()
    expect(modelField('Conversation')).toHaveValue('qwen3:8b')
    expect(api.settings.tasks[0]?.model).toBe('gemma-3-4b-it-q4')
    expect(screen.queryByText(SAVED_NOTICE)).not.toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'Test conversation' }))
    expect(await screen.findByText(/Replied in 842 ms/)).toBeInTheDocument()
    expect(screen.queryByText('Could not save')).not.toBeInTheDocument()
  })

  it('holds the row while a test runs', async () => {
    const { user } = await openLanguageModel(fakeApi({ test: pending }))

    await user.click(screen.getByRole('button', { name: 'Test conversation' }))

    expect(screen.getByRole('button', { name: 'Test conversation' })).toBeDisabled()
    expect(screen.getByRole('button', { name: 'Save conversation' })).toBeDisabled()
    expect(providerSelect('Conversation')).toBeDisabled()
    // The other task is not held.
    expect(providerSelect('Corrections')).toBeEnabled()
  })

  it('holds the row while a save runs', async () => {
    const { user } = await openLanguageModel(fakeApi({ assignTask: pending }))

    await user.click(screen.getByRole('button', { name: 'Save conversation' }))

    expect(screen.getByRole('button', { name: 'Save conversation' })).toBeDisabled()
    expect(screen.getByRole('button', { name: 'Test conversation' })).toBeDisabled()
    expect(providerSelect('Conversation')).toBeDisabled()
  })

  it('shows a test that replied with no text as just the time', async () => {
    const { user } = await openLanguageModel(
      fakeApi({
        test: () => Response.json({ ok: true, latency_ms: 120, reply: null, error: null }),
      }),
    )

    await user.click(screen.getByRole('button', { name: 'Test conversation' }))

    expect(await screen.findByText('Replied in 120 ms')).toBeInTheDocument()
    expect(screen.queryByText(/“/)).not.toBeInTheDocument()
  })

  it('shows a failed switch to "Same as conversation"', async () => {
    const api = fakeApi({ assignTask: failure(500, 'disk full') })
    api.settings = savedSettings([LLAMA_AT_HOME], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
      corrections: ['llama-home', 'qwen3:8b'],
    })
    const { user } = await openLanguageModel(api)

    await user.selectOptions(providerSelect('Corrections'), 'Same as conversation')
    await waitFor(() => {
      expect(api.calls('PUT /v1/llm/tasks/corrections')).toBe(1)
    })

    // Nothing was saved: the learner must be told, or the screen claims a change the api refused.
    expect(api.settings.tasks[1]).toMatchObject({ provider_id: 'llama-home', model: 'qwen3:8b' })
    expect(await screen.findByText('disk full')).toBeInTheDocument()
    expect(screen.getByText('Could not save')).toBeInTheDocument()
  })

  it('shows a refused switch back to "Same as conversation" when that is still what is saved', async () => {
    const api = fakeApi({ assignTask: failure(500, 'disk full') })
    api.settings = savedSettings([LLAMA_AT_HOME], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
    })
    const { user } = await openLanguageModel(api)

    // An unsaved pick, then back: the api refuses, and the saved choice is following anyway.
    await user.selectOptions(providerSelect('Corrections'), 'llama.cpp at home')
    await user.selectOptions(providerSelect('Corrections'), 'Same as conversation')

    expect(await screen.findByText('disk full')).toBeInTheDocument()
    expect(screen.getByText('Could not save')).toBeInTheDocument()
    expect(providerSelect('Corrections')).toHaveDisplayValue('Same as conversation')
    expect(taskRow('Corrections').queryByRole('textbox')).not.toBeInTheDocument()
    expect(api.settings.tasks[1]).toMatchObject({ same_as_conversation: true })
  })

  it('coming back to the saved provider brings back its saved model', async () => {
    const api = fakeApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK, LLAMA_AT_HOME], {
      conversation: ['anthropic-work', 'claude-sonnet-4-5'],
    })
    const { user } = await openLanguageModel(api)

    await user.selectOptions(providerSelect('Conversation'), 'llama.cpp at home')
    expect(modelField('Conversation')).toHaveValue('')

    await user.selectOptions(providerSelect('Conversation'), 'Anthropic at work')
    expect(modelField('Conversation')).toHaveValue('claude-sonnet-4-5')
    // Nothing was saved along the way.
    expect(api.sent.has('PUT /v1/llm/tasks/conversation')).toBe(false)
  })

  it('picking another provider offers its whole list, without clearing the old model first', async () => {
    const api = fakeApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
    })
    const { user } = await openLanguageModel(api)
    expect(await taskRow('Conversation').findByText('2 models available.')).toBeInTheDocument()

    // The environment's model means nothing to Anthropic: picking from its list takes one click.
    await user.selectOptions(providerSelect('Conversation'), 'Anthropic at work')
    await waitFor(() => {
      expect(api.calls('GET /v1/llm/providers/anthropic-work/models')).toBe(1)
    })
    await waitFor(() => {
      const list = taskRow('Conversation').getByRole('list', { name: 'Available models' })
      expect(modelButtons(list)).toEqual([
        'claude-haiku-4-5',
        'claude-opus-5-5',
        'claude-sonnet-4-5',
      ])
    })
    await user.click(taskRow('Conversation').getByRole('button', { name: 'claude-haiku-4-5' }))
    expect(modelField('Conversation')).toHaveValue('claude-haiku-4-5')
  })

  it('a provider deleted while a row has it picked, unsaved, leaves the row consistent', async () => {
    const api = fakeApi()
    api.settings = savedSettings([ANTHROPIC_AT_WORK, LLAMA_AT_HOME], {
      conversation: ['anthropic-work', 'claude-sonnet-4-5'],
    })
    const { user } = await openLanguageModel(api)

    // Both rows pick llama.cpp at home without saving, so no task uses it and it can go.
    await user.selectOptions(providerSelect('Corrections'), 'llama.cpp at home')
    await user.selectOptions(providerSelect('Conversation'), 'llama.cpp at home')
    await user.click(providersBlock().getByRole('button', { name: 'Delete llama.cpp at home' }))
    await user.click(screen.getByRole('button', { name: 'Delete' }))
    await waitFor(() => {
      expect(providersBlock().queryByText('llama.cpp at home')).not.toBeInTheDocument()
    })
    expect(api.calls('DELETE /v1/llm/providers/llama-home')).toBe(1)

    // Corrections: a row that shows "Same as conversation" has no model, test or save.
    expect(providerSelect('Corrections')).toHaveDisplayValue('Same as conversation')
    expect(taskRow('Corrections').queryByRole('textbox')).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Save corrections' })).not.toBeInTheDocument()

    // Conversation: Save sends the provider the select shows, never the deleted one.
    const shown = (providerSelect('Conversation') as HTMLSelectElement).selectedOptions[0]?.value
    await user.clear(modelField('Conversation'))
    await user.type(modelField('Conversation'), 'some-model')
    await user.click(screen.getByRole('button', { name: 'Save conversation' }))
    await waitFor(() => {
      expect(api.calls('PUT /v1/llm/tasks/conversation')).toBe(1)
    })
    expect(api.sent.get('PUT /v1/llm/tasks/conversation')?.[0]).toMatchObject({
      provider_id: shown,
    })
    expect(screen.queryByText('Could not save')).not.toBeInTheDocument()
  })

  it("editing a provider's connection refreshes the model list of the tasks on it", async () => {
    const before = 'http://localhost:8080/v1'
    const down = `Could not connect to ${before}.`
    let api: FakeApi | undefined = undefined
    api = fakeApi({
      // The provider's old URL is down; the new one answers.
      providerModels: (request) =>
        request.url.includes('/llama-home/') &&
        api?.settings.providers.find((p) => p.id === 'llama-home')?.base_url === before
          ? Response.json({ detail: down }, { status: 502 })
          : undefined,
    })
    api.settings = savedSettings([LLAMA_AT_HOME], { conversation: ['llama-home', 'qwen3:8b'] })
    api.models['http://gpu-box:8080/v1'] = ['qwen3:8b', 'qwen3:32b', 'qwen3:235b']
    const { user } = await openLanguageModel(api)
    await waitFor(() => {
      expect(modelField('Conversation')).toHaveAccessibleDescription(down)
    })

    // The learner fixes the provider's URL.
    await user.click(providersBlock().getByRole('button', { name: 'Edit llama.cpp at home' }))
    await user.clear(field('Base URL'))
    await user.type(field('Base URL'), 'http://gpu-box:8080/v1')
    await user.click(providerForm().getByRole('button', { name: 'Save' }))
    expect(await providersBlock().findByText('http://gpu-box:8080/v1')).toBeInTheDocument()

    // The conversation's list now comes from the new server, without a Reload.
    expect(await taskRow('Conversation').findByText('3 models available.')).toBeInTheDocument()
    expect(modelField('Conversation')).not.toHaveAccessibleDescription(down)
  })
})

describe('Tasks: focus', () => {
  it("a saved task leaves focus on that task's provider select", async () => {
    const { user, api } = await openLanguageModel()

    await user.clear(modelField('Conversation'))
    await user.type(modelField('Conversation'), 'qwen3:8b')
    await user.click(screen.getByRole('button', { name: 'Save conversation' }))
    expect(await tasksBlock().findByText(SAVED_NOTICE)).toHaveAttribute('role', 'status')
    expect(api.settings.tasks[0]?.model).toBe('qwen3:8b')
    await waitFor(() => {
      expect(providerSelect('Conversation')).toHaveFocus()
    })

    await user.selectOptions(providerSelect('Corrections'), 'OpenAI-compatible (environment)')
    await user.click(
      await taskRow('Corrections').findByRole('button', { name: 'gemma-3-4b-it-q4' }),
    )
    await user.click(screen.getByRole('button', { name: 'Save corrections' }))
    await waitFor(() => {
      expect(api.settings.tasks[1]).toMatchObject({
        provider_id: 'environment',
        model: 'gemma-3-4b-it-q4',
      })
    })
    await waitFor(() => {
      expect(providerSelect('Corrections')).toHaveFocus()
    })
  })

  it('following the conversation again leaves focus on the Corrections provider select', async () => {
    const api = fakeApi()
    api.settings = savedSettings([LLAMA_AT_HOME], {
      conversation: ['environment', 'gemma-3-4b-it-q4'],
      corrections: ['llama-home', 'qwen3:8b'],
    })
    const { user } = await openLanguageModel(api)

    await user.selectOptions(providerSelect('Corrections'), 'Same as conversation')

    await waitFor(() => {
      expect(api.settings.tasks[1]).toMatchObject({ same_as_conversation: true })
    })
    await waitFor(() => {
      expect(taskRow('Corrections').queryByRole('textbox')).not.toBeInTheDocument()
    })
    await waitFor(() => {
      expect(providerSelect('Corrections')).toHaveFocus()
    })
  })
})
