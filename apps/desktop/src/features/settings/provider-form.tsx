import { zodResolver } from '@hookform/resolvers/zod'
import { useQueryClient } from '@tanstack/react-query'
import { ExternalLink, Eye, EyeOff, Loader2, PlugZap, Save, XCircle } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { useForm, useWatch, type Resolver } from 'react-hook-form'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { api } from '@/lib/api/client'
import { errorMessage } from '@/lib/api/errors'

import { Field } from './field'
import { ProviderPicker } from './provider-picker'
import { normalizeUrl, providerSchema, type KeyRules, type ProviderValues } from './schema'
import {
  providerModelsQuery,
  useSetLlmSettings,
  type Preset,
  type ProviderKind,
  type RegisteredProvider,
} from './use-llm'

/** Rebuilt on every validation from the latest rules (RHF passes `context` to the resolver). */
const resolver: Resolver<ProviderValues, KeyRules> = (values, rules, options) =>
  zodResolver(providerSchema(rules as KeyRules))(values, rules, options)

export interface ProviderFormResult {
  action: 'added' | 'saved'
  /** The provider's name as the api stored it. */
  name: string
}

/** `null` keeps (or reuses) the saved key: it is only ever sent to the URL it was saved for. */
function keyToSend(apiKey: string) {
  return apiKey.trim() === '' ? null : apiKey.trim()
}

function emptyValues(): ProviderValues {
  return { name: '', kind: 'openai_compatible', base_url: '', api_key: '' }
}

/**
 * Registers a provider (pick a preset, then name, URL and key) or edits one. Its key is entered
 * once; every task that picks the provider uses it.
 */
export function ProviderForm({
  presets,
  provider,
  existing,
  onDone,
}: {
  presets: readonly Preset[]
  /** Ids of the providers registered when the form opened. */
  existing: readonly string[]
  /** The provider being edited; none to add one. */
  provider?: RegisteredProvider | undefined
  /** Closes the form: with what was saved, or nothing when cancelled. */
  onDone: (result?: ProviderFormResult) => void
}) {
  const setSettings = useSetLlmSettings()
  const queryClient = useQueryClient()
  const [kind, setKind] = useState<ProviderKind | undefined>(provider?.kind)
  const [showKey, setShowKey] = useState(false)
  const rules: KeyRules = {
    requiresKey: (candidate) => presets.find((p) => p.kind === candidate)?.api_key === 'required',
    hasSavedKey: (baseUrl) => Boolean(provider?.api_key_set && provider.base_url === baseUrl),
  }
  const form = useForm<ProviderValues, KeyRules>({
    resolver,
    context: rules,
    defaultValues: provider
      ? { name: provider.name, kind: provider.kind, base_url: provider.base_url, api_key: '' }
      : emptyValues(),
    mode: 'onTouched',
  })
  const formElement = useRef<HTMLFormElement>(null)
  // Providers registered before this form opened: the one a save adds is the new one.
  const [knownIds] = useState(() => new Set(existing))

  // Opening the form takes focus there: the preset choice to add, the name to edit.
  useEffect(() => {
    if (provider) form.setFocus('name')
    else formElement.current?.querySelector<HTMLElement>('[role="radio"]')?.focus()
    // Only when the form opens.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const models = api.useMutation('post', '/v1/llm/models')
  const add = api.useMutation('post', '/v1/llm/providers')
  const update = api.useMutation('put', '/v1/llm/providers/{provider_id}')
  const save = provider ? update : add

  const baseUrl = useWatch({ control: form.control, name: 'base_url' })
  const preset = presets.find((p) => p.kind === kind)
  const keyReusable = Boolean(provider?.api_key_set && provider.base_url === normalizeUrl(baseUrl))
  const { errors } = form.formState
  const busy = models.isPending || save.isPending

  function choose(next: ProviderKind) {
    const chosen = presets.find((p) => p.kind === next)
    setKind(next)
    setShowKey(false)
    models.reset()
    add.reset()
    form.reset({
      name: chosen?.label ?? '',
      kind: next,
      base_url: chosen?.default_base_url ?? '',
      api_key: '',
    })
  }

  async function check() {
    models.reset()
    save.reset()
    if (!(await form.trigger(['base_url', 'api_key']))) return
    const values = form.getValues()
    models.mutate({
      body: {
        kind: values.kind,
        base_url: values.base_url.trim(),
        api_key: keyToSend(values.api_key),
        provider_id: provider?.id ?? null,
      },
    })
  }

  const onSubmit = form.handleSubmit((values) => {
    models.reset()
    const body = {
      name: values.name.trim(),
      base_url: values.base_url.trim(),
      api_key: keyToSend(values.api_key),
    }
    const done = {
      onSuccess: (saved: Parameters<typeof setSettings>[0]) => {
        setSettings(saved)
        // The name as the api stored it: the new provider, or this one renamed.
        // Never the environment's, which a phone's `existing` leaves out.
        const stored = provider
          ? saved.providers.find((p) => p.id === provider.id)
          : saved.providers.find((p) => !p.from_environment && !knownIds.has(p.id))
        onDone({ action: provider ? 'saved' : 'added', name: stored?.name ?? body.name })
      },
    }
    if (provider) {
      update.mutate(
        { params: { path: { provider_id: provider.id } }, body },
        {
          onSuccess: (saved) => {
            // A new URL or key may list other models (or answer at all): ask again.
            void queryClient.invalidateQueries({
              queryKey: providerModelsQuery(provider.id).queryKey,
            })
            done.onSuccess(saved)
          },
        },
      )
    } else {
      add.mutate({ body: { ...body, kind: values.kind } }, done)
    }
  })

  return (
    <form
      ref={formElement}
      onSubmit={(event) => void onSubmit(event)}
      noValidate
      aria-label={provider ? `Edit ${provider.name}` : 'Add a provider'}
      className="flex flex-col gap-5 border-t pt-5"
    >
      {provider ? (
        <p className="text-muted-foreground text-sm">Preset: {preset?.label ?? provider.kind}</p>
      ) : (
        <ProviderPicker presets={presets} value={kind} onChange={choose} />
      )}

      {kind && (
        <>
          <div className="grid gap-5 md:grid-cols-2">
            <Field label="Name" error={errors.name?.message}>
              {(control) => (
                <Input
                  autoComplete="off"
                  placeholder="e.g. llama.cpp at home"
                  {...control}
                  {...form.register('name')}
                />
              )}
            </Field>
            <Field label="Base URL" hint={preset?.base_url_hint} error={errors.base_url?.message}>
              {(control) => (
                <Input
                  inputMode="url"
                  autoComplete="off"
                  spellCheck={false}
                  placeholder={preset?.default_base_url || 'https://…'}
                  className="font-mono"
                  {...control}
                  {...form.register('base_url')}
                />
              )}
            </Field>
          </div>

          <Field
            label={preset?.api_key === 'required' ? 'API key' : 'API key (optional)'}
            hint={
              keyReusable
                ? `Saved key ending in ${provider?.api_key_hint ?? '••••'}. Leave empty to keep it.`
                : provider?.api_key_set
                  ? 'The URL changed: enter the key again for this server.'
                  : preset?.api_key_url && (
                      <a
                        href={preset.api_key_url}
                        target="_blank"
                        rel="noreferrer"
                        className="text-primary inline-flex items-center gap-1 underline-offset-4 hover:underline"
                      >
                        Get a key <ExternalLink className="size-3" aria-hidden="true" />
                      </a>
                    )
            }
            error={errors.api_key?.message}
          >
            {(control) => (
              <div className="relative">
                <Input
                  type={showKey ? 'text' : 'password'}
                  autoComplete="off"
                  spellCheck={false}
                  placeholder={keyReusable ? '••••••••••••' : 'Paste your key'}
                  className="pr-10 font-mono"
                  {...control}
                  {...form.register('api_key')}
                />
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  className="absolute top-1/2 right-1 -translate-y-1/2"
                  aria-label={showKey ? 'Hide the key' : 'Show the key'}
                  onClick={() => {
                    setShowKey((shown) => !shown)
                  }}
                >
                  {showKey ? <EyeOff /> : <Eye />}
                </Button>
              </div>
            )}
          </Field>

          {models.data && (
            <p role="status" className="text-success text-sm font-medium">
              {`${String(models.data.models.length)} models available.`}
            </p>
          )}
          {(models.isError || save.isError) && (
            <Alert variant="destructive">
              <XCircle />
              <AlertTitle>{models.isError ? 'The check failed' : 'Could not save'}</AlertTitle>
              <AlertDescription>
                {errorMessage(models.isError ? models.error : save.error)}
              </AlertDescription>
            </Alert>
          )}
        </>
      )}

      <div className="flex flex-col-reverse gap-3 sm:flex-row sm:justify-end">
        <Button
          type="button"
          variant="ghost"
          onClick={() => {
            onDone()
          }}
        >
          Cancel
        </Button>
        {kind && (
          <>
            <Button type="button" variant="outline" disabled={busy} onClick={() => void check()}>
              {models.isPending ? <Loader2 className="animate-spin" /> : <PlugZap />}
              Check
            </Button>
            <Button type="submit" disabled={busy}>
              {save.isPending ? <Loader2 className="animate-spin" /> : <Save />}
              Save
            </Button>
          </>
        )}
      </div>
    </form>
  )
}
