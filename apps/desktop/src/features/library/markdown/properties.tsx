import type { ReactNode } from 'react'

/** A property's value as text: `a: 1, b: 2` for a mapping, `—` for nothing. */
function asText(value: unknown): string {
  if (value === null || value === undefined) return '—'
  if (Array.isArray(value)) return value.map(asText).join(', ')
  if (typeof value === 'object') {
    return Object.entries(value)
      .map(([key, inner]) => `${key}: ${asText(inner)}`)
      .join(', ')
  }
  if (typeof value === 'string') return value
  if (typeof value === 'number' || typeof value === 'boolean') return String(value)
  return '—'
}

function Value({ value }: { value: unknown }): ReactNode {
  if (Array.isArray(value)) {
    return (
      <ul className="flex flex-wrap gap-1">
        {value.map((item, index) => (
          <li
            key={index}
            className="bg-muted text-muted-foreground rounded-md px-2 py-0.5 text-xs font-medium"
          >
            {asText(item)}
          </li>
        ))}
      </ul>
    )
  }
  return <span className="break-words">{asText(value)}</span>
}

/**
 * A note's front matter, as the api read it: each property and its value, a list as chips. In
 * reading mode only; editing mode shows the YAML as it is.
 */
export function Properties({
  properties,
  error,
}: {
  properties: Record<string, unknown> | null | undefined
  error: string | null | undefined
}) {
  if (error) {
    return (
      <p role="alert" className="text-destructive text-sm">
        Properties cannot be read: {error}
      </p>
    )
  }
  const entries = Object.entries(properties ?? {})
  if (entries.length === 0) return null
  return (
    <dl className="bg-muted/40 grid grid-cols-[minmax(6rem,max-content)_minmax(0,1fr)] gap-x-4 gap-y-1.5 rounded-lg border px-4 py-3 text-sm">
      {entries.map(([key, value]) => (
        <div key={key} className="contents">
          <dt className="text-muted-foreground font-medium break-words">{key}</dt>
          <dd className="min-w-0">
            <Value value={value} />
          </dd>
        </div>
      ))}
    </dl>
  )
}
