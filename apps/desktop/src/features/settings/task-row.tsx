import { zodResolver } from '@hookform/resolvers/zod'
import { useQuery } from '@tanstack/react-query'
import { CheckCircle2, Loader2, PlugZap, Save, XCircle } from 'lucide-react'
import { useState } from 'react'
import { useForm, useWatch } from 'react-hook-form'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { NativeSelect } from '@/components/ui/native-select'
import { api } from '@/lib/api/client'
import { errorMessage } from '@/lib/api/errors'

import { ModelPicker } from './model-picker'
import { taskModelSchema, type TaskModelValues } from './schema'
import {
  providerModelsQuery,
  taskLabel,
  useSetLlmSettings,
  type LlmSettings,
  type RegisteredProvider,
  type TaskView,
} from './use-llm'

/** No provider of its own: follows the conversation, or, for the conversation, none chosen yet. */
const UNASSIGNED = ''

/**
 * One AI task: which registered provider it runs on, and which model. Every task but the
 * conversation can follow the conversation instead. Changes apply from the next conversation.
 */
export function TaskRow({
  task,
  providers,
  onSaved,
  selectRef,
}: {
  task: TaskView
  providers: readonly RegisteredProvider[]
  onSaved: () => void
  /** The provider select, so the Tasks block can return focus to it after a save. */
  selectRef?: (element: HTMLSelectElement | null) => void
}) {
  const setSettings = useSetLlmSettings()
  const label = taskLabel(task.task)
  const canFollow = task.task !== 'conversation'
  const [providerId, setProviderId] = useState(task.provider_id ?? UNASSIGNED)
  const form = useForm<TaskModelValues>({
    resolver: zodResolver(taskModelSchema),
    defaultValues: { model: task.model ?? '' },
    mode: 'onTouched',
  })
  const model = useWatch({ control: form.control, name: 'model' })
  const unassigned = providerId === UNASSIGNED
  const models = useQuery({ ...providerModelsQuery(providerId), enabled: !unassigned })
  const test = api.useMutation('post', '/v1/llm/test')
  const assign = api.useMutation('put', '/v1/llm/tasks/{task}')
  const busy = test.isPending || assign.isPending

  function saved(settings: LlmSettings) {
    setSettings(settings)
    onSaved()
  }

  function choose(next: string) {
    test.reset()
    assign.reset()
    setProviderId(next)
    if (next === UNASSIGNED) {
      assign.mutate(
        { params: { path: { task: task.task } }, body: { same_as_conversation: true } },
        {
          onSuccess: saved,
          // Refused: show what is still saved, with the reason.
          onError: () => {
            setProviderId(task.provider_id ?? UNASSIGNED)
          },
        },
      )
      return
    }
    // Another provider's models are other names: start from its whole list, or from the saved
    // model when coming back to the saved provider.
    form.reset({ model: next === task.provider_id ? (task.model ?? '') : '' })
  }

  const runTest = form.handleSubmit((values) => {
    assign.reset()
    test.mutate({ body: { provider_id: providerId, model: values.model.trim() } })
  })

  const onSubmit = form.handleSubmit((values) => {
    test.reset()
    assign.mutate(
      {
        params: { path: { task: task.task } },
        body: { provider_id: providerId, model: values.model.trim(), same_as_conversation: false },
      },
      { onSuccess: saved },
    )
  })

  const failure = describeFailure()
  function describeFailure() {
    if (test.data && !test.data.ok) return { title: 'The test failed', message: test.data.error }
    if (test.isError) return { title: 'The test failed', message: errorMessage(test.error) }
    if (assign.isError) return { title: 'Could not save', message: errorMessage(assign.error) }
    return undefined
  }

  return (
    <form onSubmit={(event) => void onSubmit(event)} noValidate>
      <fieldset className="flex flex-col gap-4 py-5">
        <legend className="float-left w-full font-medium">{label}</legend>

        <NativeSelect
          ref={selectRef}
          aria-label={`${label} provider`}
          value={providerId}
          disabled={busy}
          onChange={(event) => {
            choose(event.target.value)
          }}
        >
          {canFollow && <option value={UNASSIGNED}>Same as conversation</option>}
          {!canFollow && unassigned && (
            <option value={UNASSIGNED} disabled>
              Choose a provider
            </option>
          )}
          {providers.map((provider) => (
            <option key={provider.id} value={provider.id}>
              {provider.name}
            </option>
          ))}
        </NativeSelect>

        {unassigned ? (
          <>
            <p className="text-muted-foreground text-sm">
              {canFollow ? (
                <>Runs on the conversation&rsquo;s provider and model.</>
              ) : providers.length === 0 ? (
                'Add a provider above, then choose it here.'
              ) : (
                'Choose the provider your tutor talks with.'
              )}
            </p>
            {failure && <Failure {...failure} />}
          </>
        ) : (
          <>
            <ModelPicker
              error={form.formState.errors.model?.message}
              register={form.register('model')}
              models={models.data?.models}
              loading={models.isFetching}
              loadError={models.isError ? errorMessage(models.error) : undefined}
              onLoad={() => void models.refetch()}
              onPick={(id) => {
                form.setValue('model', id, { shouldValidate: true, shouldDirty: true })
              }}
              current={model}
              disabled={busy}
            />

            {test.data?.ok && (
              <Alert>
                <CheckCircle2 className="text-success" />
                <AlertTitle>{`Replied in ${String(test.data.latency_ms)} ms`}</AlertTitle>
                {test.data.reply && <AlertDescription>“{test.data.reply}”</AlertDescription>}
              </Alert>
            )}
            {failure && <Failure {...failure} />}

            <div className="flex flex-col gap-3 sm:flex-row sm:justify-end">
              <Button
                type="button"
                variant="outline"
                disabled={busy}
                aria-label={`Test ${task.task}`}
                onClick={() => void runTest()}
              >
                {test.isPending ? <Loader2 className="animate-spin" /> : <PlugZap />}
                Test
              </Button>
              <Button type="submit" disabled={busy} aria-label={`Save ${task.task}`}>
                {assign.isPending ? <Loader2 className="animate-spin" /> : <Save />}
                Save
              </Button>
            </div>
          </>
        )}
      </fieldset>
    </form>
  )
}

function Failure({ title, message }: { title: string; message: string | null | undefined }) {
  return (
    <Alert variant="destructive">
      <XCircle />
      <AlertTitle>{title}</AlertTitle>
      <AlertDescription>{message}</AlertDescription>
    </Alert>
  )
}
