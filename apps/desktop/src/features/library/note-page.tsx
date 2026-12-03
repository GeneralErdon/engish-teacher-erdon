import { useOpenPath } from './use-open-path'

/** A note of the learning folder, by its path in the URL. */
export function NotePage() {
  const path = useOpenPath() ?? ''
  return (
    <section aria-labelledby="note-title">
      <h1 id="note-title" className="text-2xl font-extrabold break-words">
        {path.split('/').at(-1)?.replace(/\.md$/, '')}
      </h1>
    </section>
  )
}
