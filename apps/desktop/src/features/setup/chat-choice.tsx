import { zodResolver } from '@hookform/resolvers/zod'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { CheckCircle2, Loader2, PlugZap, XCircle } from 'lucide-react'
import { RadioGroup as RadioGroupPrimitive } from 'radix-ui'
import { useState } from 'react'
import { useForm, useWatch } from 'react-hook-form'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { api } from '@/lib/api/client'
import { errorMessage } from '@/lib/api/errors'
import { cn } from '@/lib/utils'
import { ModelPicker } from '@/features/settings/model-picker'
import { ProviderForm, type ProviderFormResult } from '@/features/settings/provider-form'
import { taskModelSchema, type TaskModelValues } from '@/features/settings/schema'
import {
  providerModelsQuery,
  settingsQuery,
  useLlmSettings,
  usePresets,
  useSetLlmSettings,
  type LlmSettings,
} from '@/features/settings/use-llm'

export type Chat = 'local' | 'api'

/**
 * The chat model: on this computer (a tier the api recommends, or the smallest when the computer
 * is not fit), or an API, whose provider is added, tested and given the conversation here.
 */
export function ChatChoice({
  chat,
  onChat,
  local,
  recommended,
  disabled,
  onApiReady,
}: {
  chat: Chat
  onChat: (chat: Chat) => void
  /** The local tier offered: "Gemma 3 4B (medium) · 2.3 GB". */
  local: string
  recommended: Chat
  disabled: boolean
  /** An API provider passed its test and runs the conversation (or no longer does). */
  onApiReady: (ready: boolean) => void
}) {
  const localNote = recommended === 'local' ? '(recommended)' : '— may be slow on this computer'
  return (
    <div className="flex flex-col gap-3">
      <h2 id="chat-model" className="text-sm font-medium">
        Chat model
      </h2>
      <RadioGroupPrimitive.Root
        aria-labelledby="chat-model"
        value={chat}
        disabled={disabled}
        onValueChange={(next) => {
          onChat(next as Chat)
        }}
        className="grid gap-2"
      >
        <Option value="local" title={`On this computer: ${local} ${localNote}`} />
        <Option
          value="api"
          title="An API"
          hint="Anthropic, OpenAI, Gemini, Ollama… with your own key"
        />
      </RadioGroupPrimitive.Root>
      {chat === 'api' && (
        <ApiProvider
          onReady={onApiReady}
          onCancel={() => {
            onChat('local')
          }}
        />
      )}
    </div>
  )
}

function Option({ value, title, hint }: { value: Chat; title: string; hint?: string }) {
  const titleId = `chat-${value}`
  return (
    <RadioGroupPrimitive.Item
      value={value}
      aria-labelledby={titleId}
      aria-describedby={hint ? `${titleId}-hint` : undefined}
      className={cn(
        'focus-visible:ring-ring/50 flex flex-col gap-1 rounded-lg border p-3 text-left text-sm outline-none focus-visible:ring-[3px] disabled:opacity-60',
        'data-[state=checked]:border-primary',
      )}
    >
      <span id={titleId} className="font-medium">
        {title}
      </span>
      {hint && (
        <span id={`${titleId}-hint`} className="text-muted-foreground text-xs">
          {hint}
        </span>
      )}
    </RadioGroupPrimitive.Item>
  )
}

/** The provider form of Settings → Language model, inline; then the model, tested. */
function ApiProvider({
  onReady,
  onCancel,
}: {
  onReady: (ready: boolean) => void
  onCancel: () => void
}) {
  const presets = usePresets()
  const settings = useLlmSettings()
  const queryClient = useQueryClient()
  const [providerId, setProviderId] = useState<string>()

  if (providerId !== undefined) return <ProviderTest providerId={providerId} onReady={onReady} />
  if (!presets.data || !settings.data) {
    return <p className="text-muted-foreground text-sm">Loading the providers…</p>
  }
  return (
    <ProviderForm
      presets={presets.data}
      existing={settings.data.providers.map((provider) => provider.id)}
      onDone={(result?: ProviderFormResult) => {
        if (!result) {
          onCancel()
          return
        }
        // The form stored the api's settings: the provider is there, under its stored name.
        const stored = queryClient.getQueryData<LlmSettings>(settingsQuery.queryKey)
        const provider = stored?.providers.find((candidate) => candidate.name === result.name)
        if (provider) setProviderId(provider.id)
      }}
    />
  )
}

/** The provider's model, then Test: a passing test gives it the conversation. */
function ProviderTest({
  providerId,
  onReady,
}: {
  providerId: string
  onReady: (ready: boolean) => void
}) {
  const setSettings = useSetLlmSettings()
  const form = useForm<TaskModelValues>({
    resolver: zodResolver(taskModelSchema),
    defaultValues: { model: '' },
    mode: 'onTouched',
  })
  const model = useWatch({ control: form.control, name: 'model' })
  const models = useQuery(providerModelsQuery(providerId))
  const test = api.useMutation('post', '/v1/llm/test')
  const assign = api.useMutation('put', '/v1/llm/tasks/{task}')
  const busy = test.isPending || assign.isPending

  const runTest = form.handleSubmit((values) => {
    const chosen = values.model.trim()
    assign.reset()
    onReady(false)
    test.mutate(
      { body: { provider_id: providerId, model: chosen } },
      {
        onSuccess: (result) => {
          if (!result.ok) return
          assign.mutate(
            {
              params: { path: { task: 'conversation' } },
              body: { provider_id: providerId, model: chosen, same_as_conversation: false },
            },
            {
              onSuccess: (stored) => {
                setSettings(stored)
                onReady(true)
              },
            },
          )
        },
      },
    )
  })

  const failure = describeFailure()
  function describeFailure() {
    if (test.data && !test.data.ok) return { title: 'The test failed', message: test.data.error }
    if (test.isError) return { title: 'The test failed', message: errorMessage(test.error) }
    if (assign.isError) {
      return { title: 'Could not use it for the conversation', message: errorMessage(assign.error) }
    }
    return undefined
  }

  return (
    <form
      onSubmit={(event) => void runTest(event)}
      noValidate
      className="flex flex-col gap-3 rounded-lg border p-3"
    >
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
      {assign.isSuccess && test.data?.ok && (
        <Alert>
          <CheckCircle2 className="text-success" />
          <AlertTitle>{`Replied in ${String(test.data.latency_ms)} ms`}</AlertTitle>
          <AlertDescription>The conversation will use {model.trim()}.</AlertDescription>
        </Alert>
      )}
      {failure && (
        <Alert variant="destructive">
          <XCircle />
          <AlertTitle>{failure.title}</AlertTitle>
          <AlertDescription>{failure.message}</AlertDescription>
        </Alert>
      )}
      <div className="flex justify-end">
        <Button type="submit" variant="outline" disabled={busy}>
          {busy ? <Loader2 className="animate-spin" /> : <PlugZap />}
          Test and use
        </Button>
      </div>
    </form>
  )
}
