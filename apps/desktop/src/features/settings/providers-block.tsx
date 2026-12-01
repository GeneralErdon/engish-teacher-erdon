import { KeyRound, Pencil, Plus, Trash2, XCircle } from 'lucide-react'
import { useState } from 'react'

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { api } from '@/lib/api/client'
import { errorMessage } from '@/lib/api/errors'

import { ProviderForm } from './provider-form'
import {
  useSetLlmSettings,
  type LlmSettings,
  type Preset,
  type RegisteredProvider,
} from './use-llm'

type Editing = { mode: 'add' } | { mode: 'edit'; provider: RegisteredProvider }

/**
 * The providers the user registered, each with its key entered once, plus the environment's
 * built-in one. Tasks pick among them.
 */
export function ProvidersBlock({
  settings,
  presets,
  onRemoved,
}: {
  settings: LlmSettings
  presets: readonly Preset[]
  onRemoved: () => void
}) {
  const setSettings = useSetLlmSettings()
  const [editing, setEditing] = useState<Editing>()
  const [confirming, setConfirming] = useState<string>()
  const remove = api.useMutation('delete', '/v1/llm/providers/{provider_id}')

  function deleteProvider(provider: RegisteredProvider) {
    setConfirming(undefined)
    remove.mutate(
      { params: { path: { provider_id: provider.id } } },
      {
        onSuccess: (view) => {
          setSettings(view)
          onRemoved()
        },
      },
    )
  }

  return (
    <section aria-labelledby="providers-title" className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h3 id="providers-title" className="font-display text-lg font-semibold">
          Providers
        </h3>
        {!editing && (
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => {
              remove.reset()
              setEditing({ mode: 'add' })
            }}
          >
            <Plus /> Add provider
          </Button>
        )}
      </div>

      <ul className="divide-y border-y">
        {settings.providers.map((provider) => (
          <li key={provider.id} className="flex flex-col gap-2 py-3 sm:flex-row sm:items-center">
            <div className="flex min-w-0 flex-1 flex-col gap-1">
              <span className="flex flex-wrap items-center gap-2">
                <span className="font-medium break-words">{provider.name}</span>
                {provider.from_environment && <Badge variant="secondary">built-in</Badge>}
              </span>
              <span className="text-muted-foreground flex flex-wrap items-center gap-x-3 gap-y-1 text-xs">
                <code className="font-mono break-all">{provider.base_url}</code>
                <KeyHint provider={provider} />
              </span>
            </div>

            {confirming === provider.id ? (
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-sm">{`Delete ${provider.name}?`}</span>
                <Button
                  type="button"
                  variant="destructive"
                  size="sm"
                  onClick={() => {
                    deleteProvider(provider)
                  }}
                >
                  Delete
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  onClick={() => {
                    setConfirming(undefined)
                  }}
                >
                  Cancel
                </Button>
              </div>
            ) : (
              !provider.from_environment && (
                <div className="flex gap-1">
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    aria-label={`Edit ${provider.name}`}
                    title="Edit"
                    disabled={Boolean(editing)}
                    onClick={() => {
                      remove.reset()
                      setEditing({ mode: 'edit', provider })
                    }}
                  >
                    <Pencil />
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    aria-label={`Delete ${provider.name}`}
                    title="Delete"
                    disabled={remove.isPending || Boolean(editing)}
                    onClick={() => {
                      remove.reset()
                      setConfirming(provider.id)
                    }}
                  >
                    <Trash2 />
                  </Button>
                </div>
              )
            )}
          </li>
        ))}
      </ul>

      {remove.isError && (
        <Alert variant="destructive">
          <XCircle />
          <AlertTitle>Could not delete</AlertTitle>
          <AlertDescription>{errorMessage(remove.error)}</AlertDescription>
        </Alert>
      )}

      {editing && (
        <ProviderForm
          key={editing.mode === 'edit' ? editing.provider.id : 'add'}
          presets={presets}
          provider={editing.mode === 'edit' ? editing.provider : undefined}
          onDone={() => {
            setEditing(undefined)
          }}
        />
      )}
    </section>
  )
}

function KeyHint({ provider }: { provider: RegisteredProvider }) {
  if (!provider.api_key_set) return <span>no key</span>
  return (
    <span className="inline-flex items-center gap-1">
      <KeyRound className="size-3" aria-hidden="true" />
      {provider.api_key_hint ? `key ${provider.api_key_hint}` : 'key saved'}
    </span>
  )
}
