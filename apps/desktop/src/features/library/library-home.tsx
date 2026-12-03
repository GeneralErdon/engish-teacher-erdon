/** The library's first screen: the progress panel and the index (filled in by the panel). */
export function LibraryHome() {
  return (
    <section aria-labelledby="library-title" className="flex flex-col gap-2">
      <p className="text-muted-foreground text-xs font-semibold tracking-[0.14em] uppercase">
        Your notebook
      </p>
      <h1 id="library-title" className="text-3xl font-extrabold">
        Progress
      </h1>
    </section>
  )
}
