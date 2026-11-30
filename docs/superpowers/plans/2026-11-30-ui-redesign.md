# Pasaporte UI Redesign Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Restyle every current screen of the desktop/browser UI into the approved "Pasaporte" world (oxblood cover shell, security-sage page, entry stamps, guilloché, Schibsted Grotesk + Red Hat Mono), light and dark, responsive, with no change in behaviour.

**Architecture:** The palette lives as shadcn-named tokens plus a few world tokens in `apps/desktop/src/styles.css`; every component restyles through them. Three new presentational components (`Stamp`, `Guilloche`, `TimingBar`) and one navigation component (`SectionIndex`) carry the world's signature; the rest is class changes in existing components. Copy, roles and accessible names stay identical, so the existing tests prove behaviour did not change.

**Tech Stack:** React 19, TanStack Router (hash history) and Query, Tailwind CSS v4 (`@theme inline`), shadcn/ui on Radix, Motion (`m.*` under `LazyMotion strict`, `MotionConfig reducedMotion="user"`), lucide-react, Vitest + Testing Library, impeccable (design review tooling).

**Spec:** `docs/superpowers/specs/2026-11-30-ui-redesign-design.md`. Visual reference: `docs/superpowers/specs/2026-11-30-ui-redesign-sketch.html` (open with `#practice`, `#home`, `#settings`, `#call`, optionally `/dark`; where it disagrees with the spec, the spec wins). Direction contract: `apps/desktop/.impeccable/surfaces/src-components-layout-app-shell-tsx.md`.

All commands run from `apps/desktop` unless stated. Branch: `feat/ui-redesign`.

## Global Constraints

- Behaviour, data, API calls, routes, storage keys and settings do not change.
- Every visible string, `aria-label`, role and `title` stays identical. The one new string is the corrections stamp: "1 correction" / "N corrections".
- Existing tests pass without edits. A test may change only if it asserts something purely visual that the spec replaces; list each such change in the PR.
- Keep `line-through` on the removed diff word and `text-success` on the added one (`practice-page.test.tsx:112,189`).
- "Looks good" stays in the DOM in its current case; uppercase only via CSS. The metrics line stays one element with today's exact string (e.g. `first word 0.8 s · reply 2.1 s`); the bar is an extra `aria-hidden` element.
- Fonts ship as packages: `@fontsource-variable/schibsted-grotesk` and `@fontsource-variable/red-hat-mono` (5.3.0). Remove `@fontsource-variable/geist` and `@fontsource-variable/space-grotesk`. No Google Fonts at runtime.
- Colours in `styles.css` in OKLCH, every text pair WCAG AA in both themes; update the header comment's contrast notes.
- No gradient text, no glow blobs, no glassmorphism, no violet or cyan, no cream ground.
- Stamps appear only on: the level (Practice header, call), "Looks good", the corrections count, the Home steps. Guilloché only behind the Home hero, the Practice empty state and in the call.
- `prefers-reduced-motion`: stamp press-in, orb and rosette motion off (Motion handles `m.*` via `MotionConfig`; CSS animations need `@media (prefers-reduced-motion: reduce)`).
- DOM order stays: the sidebar `nav[aria-label="Main"]` comes before the tab bar's; the sidebar's `BackendStatus` is the first `role="status"` on the page (`App.test.tsx`).
- The router uses hash history (`#/settings`): never use `href="#…"` anchors for in-page jumps.
- Gate for every task: `pnpm test`, `pnpm typecheck`, `pnpm lint`, `pnpm format:check` all pass.

## Review Focus

1. Overlong content (a 600-character learner message, an unbroken model id like `openai-compatible · Qwen/Qwen2.5-72B-Instruct-AWQ`, a long Spanish explanation) wraps inside its page and header at 390 px and across the fold; nothing scrolls sideways. Owner: Task 4 (test) and Task 11 (visual).
2. A tutor turn that failed (`turn.error`) or was interrupted, and a reply still streaming, render on the tutor page with no timing bar. Owner: Task 4.
3. Partial metrics (typed turn: `sttMs` null; voice off: `first_audio_ms` null; `first_token_ms` null) draw only the parts that exist, and a zero total draws nothing. Owner: Task 4.
4. One correction versus many: the stamp says "1 correction" or "N corrections" and never covers the explanation text. Owner: Task 5.
5. Tablet widths (768–1023 px): sidebar present, conversation single column (no fold), status strip and steps stacked. Owner: Task 11 (visual at 1024×768 and 768×1024).

---

### Task 1: Tokens, fonts and shared variants

**Files:**
- Modify: `apps/desktop/package.json` (fonts), `pnpm-lock.yaml`
- Modify: `apps/desktop/src/styles.css`
- Modify: `apps/desktop/src/components/ui/button.tsx`, `apps/desktop/src/components/ui/badge.tsx`
- Modify: `apps/desktop/src/features/home/home-page.tsx:51` (drop `text-gradient`), `apps/desktop/src/features/practice/call-view.tsx:68` (drop the `--glow-1` radial background)

**Interfaces:**
- Produces (CSS tokens, light on `:root`, dark on `.dark`): every current shadcn token with the spec's palette table values; new `--destructive-solid`, `--foil`, `--ink-green`, `--ink-blue`, `--ink-violet`, `--ink-red`, `--ink-ochre`, `--ink-black`, `--bubble`, `--bubble-foreground`, `--guilloche-ink`, `--fold`, `--page-iris`. Tailwind colours for each via `@theme inline` (`--color-foil`, `--color-ink-green`, …, `--color-bubble`, `--color-bubble-foreground`, `--color-destructive-solid`, `--color-fold`). Fonts: `--font-sans` and `--font-display` = `'Schibsted Grotesk Variable'`, `--font-mono` = `'Red Hat Mono Variable'`. `--radius: 0.75rem`.
- Removes: `--glow-1`, `--glow-2`, `@utility text-gradient`, the body's radial-gradient background.

- [ ] **Step 1: Swap the font packages**

Run: `pnpm add @fontsource-variable/schibsted-grotesk@5.3.0 @fontsource-variable/red-hat-mono@5.3.0 && pnpm remove @fontsource-variable/geist @fontsource-variable/space-grotesk`
Expected: both added, both removed, lockfile updated.

- [ ] **Step 2: Rewrite the tokens in `styles.css`**

Replace the two font imports; rewrite `:root` and `.dark` with the spec's palette table (convert each hex to OKLCH; `--ink-black` is `#1B1E2B` light / `#DCCBC1` dark, `--destructive-solid` is `#B3261E` light / `#B83A2E` dark); add the world tokens and their `--color-*` mappings; body background becomes `var(--background)` plus `var(--page-iris)` (the spec's low-contrast horizontal sage-to-rose shift, fixed); `h1, h2, h3` keep `font-display`. Rewrite the header comment: Pasaporte palette and the measured contrast ratios. Measure contrast with a throwaway script in the scratchpad, never committed.

- [ ] **Step 3: Solid destructive fills**

In `button.tsx` the `destructive` variant becomes `bg-destructive-solid text-white hover:bg-destructive-solid/90` (drop the `dark:bg-destructive/60`); same in `badge.tsx`. Outline and secondary keep their token classes.

- [ ] **Step 4: Remove the two old-world usages**

`home-page.tsx`: the `<span className="text-gradient">` becomes plain text inside the `h1` (same words). `call-view.tsx`: drop the `bg-[radial-gradient(…var(--glow-1)…)]` class (Task 7 restyles the call).

- [ ] **Step 5: Run the gate**

Run: `pnpm test && pnpm typecheck && pnpm lint && pnpm format:check && pnpm build`
Expected: all pass; `grep -rn "glow-\|text-gradient\|geist\|space-grotesk" src` prints nothing.

- [ ] **Step 6: Commit**

```bash
git add package.json ../../pnpm-lock.yaml src/styles.css src/components/ui/button.tsx src/components/ui/badge.tsx src/features/home/home-page.tsx src/features/practice/call-view.tsx
git commit -m "feat(ui): pasaporte tokens, fonts and solid destructive fills"
```

### Task 2: Stamp and Guilloche

**Files:**
- Create: `apps/desktop/src/components/stamp.tsx`, `apps/desktop/src/components/stamp.test.tsx`
- Create: `apps/desktop/src/components/guilloche.tsx`, `apps/desktop/src/components/guilloche.test.tsx`

**Interfaces:**
- Consumes: Task 1 ink tokens (`text-ink-*`, `border-ink-*`).
- Produces:
  - `export type Ink = 'green' | 'blue' | 'violet' | 'red' | 'ochre' | 'black'`
  - `export function Stamp(props: { ink: Ink; shape?: 'rect' | 'round'; pending?: boolean; label?: string; className?: string; children: ReactNode }): JSX.Element` (default `shape="rect"`). Root is an `m.span` with `data-slot="stamp"`, `data-ink`, `data-shape`, and `data-pending` when pending. With `label`, it renders `<span className="sr-only">{label}</span>` and wraps `children` in an `aria-hidden="true"` span; without `label`, `children` is the accessible text.
  - `export function Guilloche(props: { className?: string }): JSX.Element`: an `aria-hidden="true"` `<svg>` with `viewBox="-100 -100 200 200"`, strokes in `var(--guilloche-ink)`, `fill="none"`, `vector-effect: non-scaling-stroke`.
  - `export function rosettePath(R: number, r: number, d: number, steps?: number): string` (exported for the test).

- [ ] **Step 1: Write the failing tests**

```tsx
// stamp.test.tsx
it('is plain text when it has no label', () => {
  render(<Stamp ink="green">Looks good</Stamp>)
  expect(screen.getByText('Looks good')).toHaveAttribute('data-ink', 'green')
})
it('reads its label and hides the artwork from assistive technology', () => {
  render(<Stamp ink="blue" shape="round" label="Level B1"><span>Level</span><span>B1</span></Stamp>)
  expect(screen.getByText('Level B1')).toHaveClass('sr-only')
  expect(screen.getByText('B1').closest('[aria-hidden="true"]')).not.toBeNull()
})
it('marks a pending stamp', () => {
  render(<Stamp ink="ochre" pending>3</Stamp>)
  expect(screen.getByText('3')).toHaveAttribute('data-pending')
})

// guilloche.test.tsx
it('draws a hidden rosette', () => {
  const { container } = render(<Guilloche />)
  expect(container.querySelector('svg')).toHaveAttribute('aria-hidden', 'true')
  expect(container.querySelectorAll('path').length).toBeGreaterThanOrEqual(3)
})
it('closes each curve', () => {
  const path = rosettePath(90, 30, 60)
  expect(path.startsWith('M')).toBe(true)
  expect(path.endsWith('Z')).toBe(true)
})
```

- [ ] **Step 2: Run them to see them fail**

Run: `pnpm vitest run src/components/stamp.test.tsx src/components/guilloche.test.tsx`
Expected: FAIL, modules not found.

- [ ] **Step 3: Implement `Stamp`**

Ink text and a 2 px border in `currentColor` from `text-ink-<ink>`; `rect` is a rounded rectangle with an inner hairline (double rule), `round` a circle with a double ring; uppercase tracked small caps via `uppercase tracking-[0.14em] text-[0.6875rem] font-bold`; slight rotation (`-rotate-3`); `mix-blend-multiply` in light only (`dark:mix-blend-normal`); `pending` switches the border to dashed. Press-in: `initial={{ opacity: 0, scale: 1.15 }}`, `animate={{ opacity: 1, scale: 1 }}`, `transition={{ duration: 0.12, ease: 'easeOut' }}` (MotionConfig removes the scale under reduced motion).

- [ ] **Step 4: Implement `Guilloche` and `rosettePath`**

A hypotrochoid per layer, sampled `steps` (default 720) times over one full period and closed with `Z`:

```ts
// t runs from 0 to 2π · r / gcd(R, r) (integer R and r), so the curve closes.
x = (R - r) * Math.cos(t) + d * Math.cos(((R - r) / r) * t)
y = (R - r) * Math.sin(t) - d * Math.sin(((R - r) / r) * t)
```

Layers (computed once at module level, not per render): `(90, 30, 60)`, `(90, 18, 45)`, `(84, 21, 70)`, `(60, 12, 36)`, each scaled to fit the viewBox, stroke width 0.6.

- [ ] **Step 5: Run the tests and the gate**

Run: `pnpm vitest run src/components && pnpm typecheck && pnpm lint && pnpm format:check`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add src/components/stamp.tsx src/components/stamp.test.tsx src/components/guilloche.tsx src/components/guilloche.test.tsx
git commit -m "feat(ui): add the stamp and guilloche components"
```

### Task 3: Shell

**Files:**
- Modify: `apps/desktop/src/components/layout/app-shell.tsx`, `nav-link.tsx`, `apps/desktop/src/components/brand.tsx`, `apps/desktop/src/features/status/backend-status.tsx`, `apps/desktop/src/components/theme-toggle.tsx` (only if its button needs the sidebar ink)

**Interfaces:**
- Consumes: Task 1 tokens (`bg-sidebar`, `text-sidebar-foreground`, `bg-sidebar-accent`, `text-foil`, `font-mono`).
- Produces: nothing new; `AppShell`, `NavLink`, `Brand`, `BackendStatus` keep their signatures.

- [ ] **Step 1: Restyle**

Sidebar (`md` up): solid `bg-sidebar` (no `backdrop-blur`, no transparency), the wordmark `voice-tutor` in `text-foil` with the `AudioLines` mark inside a thin foil ring (no gradient tile), nav rows with the existing sliding `layoutId` highlight in `bg-sidebar-accent`, `BackendStatus` and `ThemeToggle` at the foot. The status pill's version uses `font-mono`. Below `md`: the top bar and the bottom tab bar in solid `bg-sidebar` with `text-sidebar-foreground`, safe-area padding kept. `main` keeps its padding and `max-w-5xl` except where later tasks widen Practice. Keep the DOM order of both `nav[aria-label="Main"]` and the status pill.

- [ ] **Step 2: Run the gate**

Run: `pnpm test && pnpm typecheck && pnpm lint && pnpm format:check`
Expected: PASS, `App.test.tsx` unchanged.

- [ ] **Step 3: Look at it**

Run `pnpm dev` and open `http://localhost:1420/#/` at 1440 and 390 wide, light and dark (Playwright MCP or `../../.github/skills/impeccable/scripts/impeccable shot "http://localhost:1420/#/" --viewport 1440x900,390x844 --out <scratchpad>/shell`). Expected: oxblood (light) or cover-black (dark) shell, foil wordmark, readable nav at AA.

- [ ] **Step 4: Commit**

```bash
git add src/components src/features/status/backend-status.tsx
git commit -m "feat(ui): passport-cover shell"
```

### Task 4: Conversation layout and timing bar

**Files:**
- Create: `apps/desktop/src/features/practice/timing-bar.tsx`, `apps/desktop/src/features/practice/timing-bar.test.tsx`
- Modify: `apps/desktop/src/features/practice/turn-view.tsx`, `apps/desktop/src/features/practice/practice-page.tsx:205` (the conversation `ol`)
- Test: `apps/desktop/src/features/practice/turn-view.test.tsx` (create)

**Interfaces:**
- Consumes: `Turn`, `TurnMetrics` from `use-conversation.ts`; Task 1 tokens (`bg-bubble`, `text-bubble-foreground`, `border-fold`, `font-mono`).
- Produces: `export type TimingMetrics = Pick<TurnMetrics, 'first_token_ms' | 'first_audio_ms' | 'reply_ms'>` (so tests need no `turn_id`), `export function TimingBar(props: { sttMs: number | null; metrics: TimingMetrics }): JSX.Element | null` and `export function timingParts(sttMs: number | null, metrics: TimingMetrics): { heard: number; firstWord: number | null; firstSound: number | null } | null`: percentages of the whole (one decimal), `heard` the width of the speech-recognition segment, `firstWord`/`firstSound` the marker positions; `null` when the total is 0. The total is `(sttMs ?? 0) + metrics.reply_ms`; markers sit at `(sttMs ?? 0) + first_token_ms` and `(sttMs ?? 0) + first_audio_ms`.

- [ ] **Step 1: Write the failing tests**

```ts
// timing-bar.test.tsx
it('places each part on one scale', () => {
  expect(timingParts(600, { first_token_ms: 900, first_audio_ms: 1300, reply_ms: 3800 })).toEqual({ heard: 13.6, firstWord: 34.1, firstSound: 43.2 })
})
it('draws only the parts that exist', () => {
  expect(timingParts(null, { first_token_ms: 800, first_audio_ms: null, reply_ms: 2100 })).toEqual({ heard: 0, firstWord: 38.1, firstSound: null })
})
it('draws nothing for an instant reply', () => {
  expect(timingParts(null, { first_token_ms: null, first_audio_ms: null, reply_ms: 0 })).toBeNull()
})
it('is hidden from assistive technology', () => {
  const { container } = render(<TimingBar sttMs={600} metrics={{ first_token_ms: 900, first_audio_ms: 1300, reply_ms: 3800 }} />)
  expect(container.firstElementChild).toHaveAttribute('aria-hidden', 'true')
})

// turn-view.test.tsx: render <ol><TurnView turn={…} /></ol> with a base Turn
it('shows no timing bar while the reply streams', …)          // replyDone false, no metrics → no [data-slot="timing-bar"]
it('shows the error on the tutor side without timings', …)    // turn.error 'Bad event.' → text present, no timing bar
it('keeps the metrics as one line of text', …)                // metrics {first_token_ms: 800, first_audio_ms: null, reply_ms: 2100}, sttMs null → getByText('first word 0.8 s · reply 2.1 s')
it('wraps an unbroken word instead of overflowing', …)        // text 'x'.repeat(300) → the learner bubble has class 'break-words' (or 'wrap-anywhere')
```

- [ ] **Step 2: Run them to see them fail**

Run: `pnpm vitest run src/features/practice/timing-bar.test.tsx src/features/practice/turn-view.test.tsx`
Expected: FAIL (module missing; the bar and the wrap class do not exist yet).

- [ ] **Step 3: Implement `timingParts` and `TimingBar`**

Root `div` with `data-slot="timing-bar"`, `aria-hidden="true"`, a 3 px hairline track in `--fold`; the heard segment in `--ink-blue`, the rest of the reply in `--ink-ochre` at low opacity, two 1 px ticks for first word (`--ink-green`) and first sound (`--ink-violet`). Returns `null` when `timingParts` does.

- [ ] **Step 4: Rebuild `TurnView` on the fold**

The `li` becomes a two-column grid only when the conversation is wide: the `ol` in `practice-page.tsx` gets `@container/conversation`, and the `li` uses `@[46rem]/conversation:grid @[46rem]/conversation:grid-cols-2` with a dashed `border-fold` centre line (a pseudo-element or the `ol`'s background, so it runs the whole list). Order in the DOM stays learner block, then tutor block (screen readers keep the exchange order); on the fold the tutor block is placed in column 1 and the learner block in column 2 (`order` or explicit `col-start`), both on row 1. Narrower: one column, learner right, tutor left, as today. Learner bubble: `bg-bubble text-bubble-foreground`, `break-words` (or `wrap-anywhere`), `min-w-0`. Tutor reply: `bg-card` with a hairline border. Under the reply: the existing metrics `span` (same text nodes) in `font-mono uppercase tracking-[0.12em] text-[11px]`, then `<TimingBar>` when `turn.metrics` exists. `Interrupted` badge, speaking icon and the `cut` notice stay.

- [ ] **Step 5: Run the tests and the gate**

Run: `pnpm test && pnpm typecheck && pnpm lint && pnpm format:check`
Expected: PASS, practice tests unchanged.

- [ ] **Step 6: Commit**

```bash
git add src/features/practice/timing-bar.tsx src/features/practice/timing-bar.test.tsx src/features/practice/turn-view.tsx src/features/practice/turn-view.test.tsx src/features/practice/practice-page.tsx
git commit -m "feat(ui): conversation across a centre fold, with a timing bar"
```

### Task 5: Corrections with stamps

**Files:**
- Create: `apps/desktop/src/features/practice/corrections.ts`, `apps/desktop/src/features/practice/correction-view.test.tsx`
- Modify: `apps/desktop/src/features/practice/correction-view.tsx`, `apps/desktop/src/features/practice/call-view.tsx:126-131` (reuse the plural)

**Interfaces:**
- Consumes: `Stamp` (Task 2), `Correction` from `use-conversation.ts`.
- Produces: `export function correctionCount(count: number): string` returning `"1 correction"` or `` `${count} corrections` ``.

- [ ] **Step 1: Write the failing tests**

```tsx
it('counts one correction in the singular', () => {
  expect(correctionCount(1)).toBe('1 correction')
  expect(correctionCount(3)).toBe('3 corrections')
})
it('stamps the number of corrections', () => {
  render(<CorrectionView text="I have went home" correction={{ corrected: 'I went home', items: [item('have went', 'went'), item('home', 'home')] }} />)
  expect(screen.getByText('2 corrections')).toHaveAttribute('data-ink', 'violet')
})
it('stamps a clean sentence', () => {
  render(<CorrectionView text="Hi" correction={{ corrected: 'Hi', items: [] }} />)
  expect(screen.getByText('Looks good')).toHaveAttribute('data-ink', 'green')
})
```

(`item(original, suggestion)` is a local helper building a `Correction['items'][number]` with an explanation; read the schema in `src/generated/api.d.ts` for its fields.)

- [ ] **Step 2: Run them to see them fail**

Run: `pnpm vitest run src/features/practice/correction-view.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement**

`corrections.ts` holds `correctionCount`. `CorrectionView`: "Looks good" becomes `<Stamp ink="green">` with the check icon and the same text; the card gets `relative`, the diff and items as today (keep `line-through` and `text-success` on the diff spans; removed words in `text-ink-red decoration-ink-red/70`), and `<Stamp ink="violet" className="absolute -right-2 -bottom-3">{correctionCount(items.length)}</Stamp>` with bottom padding on the card so it never covers the last explanation. "Checking your English…" keeps its spinner. `CallView` builds its line with `correctionCount(corrections)` + `" to review after the call"` (same text).

- [ ] **Step 4: Run the tests and the gate**

Run: `pnpm test && pnpm typecheck && pnpm lint && pnpm format:check`
Expected: PASS, including `practice-page.test.tsx:112,189` and `practice-call.test.tsx:206,264` unchanged.

- [ ] **Step 5: Commit**

```bash
git add src/features/practice/corrections.ts src/features/practice/correction-view.tsx src/features/practice/correction-view.test.tsx src/features/practice/call-view.tsx
git commit -m "feat(ui): stamp corrections and clean sentences"
```

### Task 6: Practice header, empty state and composer

**Files:**
- Modify: `apps/desktop/src/features/practice/practice-page.tsx`, `apps/desktop/src/features/practice/composer.tsx`
- Create: `apps/desktop/src/features/practice/level-stamp.tsx`

**Interfaces:**
- Consumes: `Stamp`, `Guilloche` (Task 2).
- Produces: `export function LevelStamp(props: { level: string; className?: string }): JSX.Element`, a `<Stamp ink="blue" shape="round" label={`Level ${level}`}>` showing a small "Level" caption over the level code in large type (used again in Task 7).

- [ ] **Step 1: Header**

`h1` "Practice" at poster scale (`text-4xl sm:text-6xl font-extrabold tracking-tight`); with a session, `<LevelStamp level={session.level} />` replaces the "Level" badge and the provider · model badge uses `font-mono` with `break-all` so a long id wraps; Call (primary) and Voice (ghost) stay on the right and wrap under the title on phones. `screen.getByText('Level B1')` must still find exactly one element.

- [ ] **Step 2: Empty state**

`<Guilloche>` absolutely behind the existing icon tile (icon tile now solid `bg-primary text-primary-foreground`, no gradient, no coloured shadow); title, copy, "Start a call" and the starter buttons unchanged.

- [ ] **Step 3: Composer and alerts**

Composer: `bg-card` with a hairline border and `--shadow-soft`-like shadow, full width under both pages (the page container widens to `max-w-6xl` for Practice only if the fold needs it; keep the sticky offsets `bottom-24 md:bottom-6`). Recording keeps `border-destructive/60`, the red dot and the meter. Alerts keep their variants.

- [ ] **Step 4: Run the gate and look**

Run: `pnpm test && pnpm typecheck && pnpm lint && pnpm format:check`, then open `http://localhost:1420/#/practice` with the backend running (`just dev` from the repo root, or ask the maintainer to start it) at 1440, 1024 and 390 wide, light and dark. Expected: tests pass; first viewport matches the direction contract's FIRST VIEWPORT.

- [ ] **Step 5: Commit**

```bash
git add src/features/practice
git commit -m "feat(ui): practice header with the level stamp, empty state and composer"
```

### Task 7: Call view and orb

**Files:**
- Modify: `apps/desktop/src/features/practice/call-view.tsx`, `apps/desktop/src/features/practice/orb.tsx`, `apps/desktop/src/styles.css` (the `.orb` rules)

**Interfaces:**
- Consumes: `Guilloche`, `LevelStamp` (Tasks 2, 6). `Orb` keeps `{ phase, level, className }` and the per-frame `--orb-level` write.

- [ ] **Step 1: Orb**

`Orb` renders, inside the same `aria-hidden` root with `data-phase`, a `<Guilloche className="orb-rosette" />` and a solid centre disc (`orb-core`, `bg-primary`, mic glyph in `text-primary-foreground`). CSS: `.orb` keeps `transform: scale(calc(0.9 + var(--orb-level) * 0.22))` and the breathe; `.orb-rosette` rotates with `orb-swirl` (14 s, 2.5 s thinking, 6 s speaking); `starting` keeps its greyscale filter; the old radial and conic gradients go. Reduced motion: no animation, no transform.

- [ ] **Step 2: Call screen**

Ground `bg-background` with a large faint `<Guilloche>` behind the orb; header: green live dot, "Call" + duration in `font-mono`, `<LevelStamp>` instead of the badge; status, error, notice, captions and the corrections line unchanged; footer buttons round as today, End call `bg-destructive-solid` in both themes (drop the `dark:bg-[oklch(...)]` override).

- [ ] **Step 3: Run the gate**

Run: `pnpm test && pnpm typecheck && pnpm lint && pnpm format:check`
Expected: PASS, `practice-call.test.tsx` unchanged (it reads `dialog.getByText('Level B1')`).

- [ ] **Step 4: Commit**

```bash
git add src/features/practice/call-view.tsx src/features/practice/orb.tsx src/styles.css
git commit -m "feat(ui): call screen with a guilloche orb"
```

### Task 8: Home

**Files:**
- Modify: `apps/desktop/src/features/home/home-page.tsx`, `apps/desktop/src/styles.css` (drop `--animate-voice-wave` and its keyframes)
- Delete: `apps/desktop/src/features/home/voice-wave.tsx`

**Interfaces:**
- Consumes: `Stamp`, `Guilloche` (Task 2).

- [ ] **Step 1: Hero**

Privacy badge, `h1` "Speak English with confidence." at poster scale in plain ink, subtitle, the two buttons; `<Guilloche>` behind the hero's right side replaces `VoiceWave`.

- [ ] **Step 2: Status strip**

One `Card` split into three cells (`lg:grid-cols-3`, stacked below `lg`, dividers between cells); each cell keeps `StatusCard`'s content: icon, title as a tracked uppercase label, the same badge, text, skeleton, Retry and links.

- [ ] **Step 3: Steps**

Three steps in a row from `lg`. The marker: done → `<Stamp ink="green" shape="round">` containing the `Check` icon with `aria-label="Done"` (keep that label on the icon: `App.test.tsx:34` counts them); open → `<Stamp ink="ochre" shape="round" pending>{n}</Stamp>`.

- [ ] **Step 4: Remove the voice wave**

Delete `voice-wave.tsx` and its keyframes; `grep -rn VoiceWave src` prints nothing.

- [ ] **Step 5: Run the gate**

Run: `pnpm test && pnpm typecheck && pnpm lint && pnpm format:check`
Expected: PASS, `App.test.tsx` unchanged.

- [ ] **Step 6: Commit**

```bash
git add -A src/features/home src/styles.css
git commit -m "feat(ui): home with a guilloche hero, status strip and sealed steps"
```

### Task 9: Settings frame and section index

**Files:**
- Create: `apps/desktop/src/features/settings/section-index.tsx`, `apps/desktop/src/features/settings/section-index.test.tsx`
- Modify: `apps/desktop/src/features/settings/settings-page.tsx`

**Interfaces:**
- Consumes: `Ink` (Task 2).
- Produces:
  - `export interface SettingsSectionRef { id: string; title: string; ink: Ink }`
  - `export const SETTINGS_SECTIONS: readonly SettingsSectionRef[]` in `settings-page.tsx` order: `language-model` "Language model" blue, `voice` "Voice" green, `learning` "Learning" violet, `appearance` "Appearance" ochre, `backend` "Backend" black.
  - `export function SectionIndex(props: { sections: readonly SettingsSectionRef[] }): JSX.Element`: `<nav aria-label="Settings sections">` with one `<button type="button">` per section (hash history rules out `#id` links). Activating one calls `document.getElementById(id)?.scrollIntoView({ block: 'start' })` (smooth unless reduced motion) and focuses the section's heading (`tabIndex={-1}`). With `IntersectionObserver` available, the button of the section most in view gets `aria-current="true"`; without it, none does.

- [ ] **Step 1: Write the failing tests**

```tsx
it('lists every section by name', () => {
  render(<SectionIndex sections={SETTINGS_SECTIONS} />)
  const nav = screen.getByRole('navigation', { name: 'Settings sections' })
  expect(within(nav).getAllByRole('button').map((b) => b.textContent)).toEqual(['Language model', 'Voice', 'Learning', 'Appearance', 'Backend'])
})
it('moves focus to the chosen section', async () => {
  // render the index plus <h2 id="voice-title" tabIndex={-1}> inside <section id="voice">
  // click 'Voice' → the heading has focus
})
it('marks the section in view', () => {
  // vi.stubGlobal('IntersectionObserver', FakeObserver) that records the callback;
  // fire an entry for #learning with isIntersecting true → 'Learning' has aria-current="true"
})
```

- [ ] **Step 2: Run them to see them fail**

Run: `pnpm vitest run src/features/settings/section-index.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement `SectionIndex`**

Each button shows a small square in its ink (`bg-ink-<ink>`) and the title. From `lg`: a vertical list, `sticky top-10`. Below `lg`: a horizontal row of chips that scrolls sideways inside itself (`overflow-x-auto`, never the page). The observer watches the five `section` elements by id with `rootMargin: '-30% 0px -60% 0px'` and is disconnected on unmount.

- [ ] **Step 4: Frame the page**

`Section` gets `id` and `ink` props and renders `<section id={id} aria-labelledby={`${id}-title`}>` with a `scroll-mt-6`, the section mark (a small square in its ink) beside the `h2` (`id={`${id}-title`}`, `tabIndex={-1}`), the description, then the same child. Page layout: poster-scale `h1` "Settings" and its description, then `lg:grid lg:grid-cols-[12rem_1fr] lg:gap-10` with `<SectionIndex>` in the first column and the five sections in the second; below `lg` the index sits under the header. Section titles and order unchanged.

- [ ] **Step 5: Run the tests and the gate**

Run: `pnpm test && pnpm typecheck && pnpm lint && pnpm format:check`
Expected: PASS, every `settings/*.test.tsx` unchanged (they find sections by `heading` role).

- [ ] **Step 6: Commit**

```bash
git add src/features/settings/section-index.tsx src/features/settings/section-index.test.tsx src/features/settings/settings-page.tsx
git commit -m "feat(ui): settings section index with one ink per section"
```

### Task 10: Settings forms

**Files:**
- Modify (classes only): `apps/desktop/src/features/settings/provider-picker.tsx`, `model-picker.tsx`, `language-model-form.tsx`, `speech-section.tsx`, `speech-models.tsx`, `engine-choice.tsx`, `voice-picker.tsx`, `voice-settings.tsx`, `turn-length.tsx`, `learning-section.tsx`, `appearance-section.tsx`, `server-section.tsx`, `field.tsx`, `load-error.tsx`; `apps/desktop/src/components/segmented-control.tsx`, `apps/desktop/src/components/ui/input.tsx`, `card.tsx`, `alert.tsx`

**Interfaces:**
- Consumes: Task 1 tokens, `font-mono`. No new exports.

- [ ] **Step 1: Restyle**

Match the sketch's Settings: provider cards as selectable tiles with a 2 px `--primary` outline when chosen and the "Active"/"Saved" badges; model ids, URLs, sizes and download progress in `font-mono`; progress bars in `--ink-blue`; installed in `--success`; the segmented control's track `bg-muted` with the sliding thumb `bg-card`; inputs with a 1 px `--input` border and `--ring` focus. No control is added, removed or reordered, no text changes.

- [ ] **Step 2: Run the gate**

Run: `pnpm test && pnpm typecheck && pnpm lint && pnpm format:check`
Expected: PASS, all settings tests unchanged.

- [ ] **Step 3: Look at it**

Open `http://localhost:1420/#/settings` at 1440 and 390 wide, light and dark, with a model downloading if the backend allows. Expected: nothing clipped, every state readable at AA.

- [ ] **Step 4: Commit**

```bash
git add src/features/settings src/components
git commit -m "feat(ui): pasaporte settings forms"
```

### Task 11: Visual verification and finish review

**Files:**
- Modify: `apps/desktop/src/components/not-found.tsx` (poster-scale title only)
- Modify: whatever the review finds
- Output (not committed): `apps/desktop/.impeccable/review/`

- [ ] **Step 1: Not found**

`h1` "Page not found" at poster scale; text and the "Back home" link unchanged.

- [ ] **Step 2: Capture every screen**

With `just dev` running (ask the maintainer if the backend or a model cannot start), from `apps/desktop` run `../../.github/skills/impeccable/scripts/impeccable first-viewport "http://localhost:1420/#/practice" --capture .impeccable/review` and capture Home, Practice (empty, with a correction, streaming, recording), Call, Settings and Not found in light and dark at 1440×900, 1024×768, 768×1024 and 390×844. Include the Review Focus cases: a 600-character message, an unbroken long model id, one correction and many. Open each file once and confirm it shows what its name says (fonts loaded, entrance motion settled).

- [ ] **Step 3: Detector**

Run: `../../.github/skills/impeccable/scripts/impeccable detect --json src` and fix every mechanical finding.

- [ ] **Step 4: Finish review**

Spawn a fresh general-purpose subagent (no forked history) with: the original request (premium, language world, light and dark, responsive, not generic, no behaviour change), `PRODUCT.md`, the direction contract, the spec, the screenshot paths, the detector output, the sketch as the critique reference, `../../.github/skills/impeccable/reference/craft-floor.md`, the line "code-led, no image generation", and the instruction to follow `../../.github/skills/impeccable/reference/degraded/finish-reviewer.md`. Act on its disposition (`ship`, `fix`, `rebuild`, `recapture`) as `reference/new-work.md` section 7 says; fix rounds re-run the gate and recapture the same files.

- [ ] **Step 5: Run the gate and commit**

Run: `pnpm test && pnpm typecheck && pnpm lint && pnpm format:check && pnpm build`
Expected: PASS.

```bash
git add src
git commit -m "fix(ui): finish review fixes"
```

### Task 12: DESIGN.md and design.json

**Files:**
- Create: `apps/desktop/DESIGN.md`, `apps/desktop/.impeccable/design.json`
- Modify: `docs/roadmap.md` (one line under Phase 1: the Pasaporte redesign, with the date)

- [ ] **Step 1: Document the built world**

Spawn a fresh general-purpose subagent with the project root `apps/desktop`, `PRODUCT.md`, the direction contract, the built `src/styles.css` and components, and the instruction to follow `../../.github/skills/impeccable/reference/degraded/documenter.md` with `../../.github/skills/impeccable/reference/document.md` (no DESIGN.md exists, so it writes a new one). Expected: a token-bearing `DESIGN.md` and `.impeccable/design.json` in the format `document.md` defines.

- [ ] **Step 2: Check and commit**

Run: `pnpm format:check` (both files are outside prettier's reach or already formatted) and read `DESIGN.md` once against `styles.css`: every token it names exists.

```bash
git add DESIGN.md .impeccable/design.json ../../docs/roadmap.md
git commit -m "docs(ui): record the pasaporte design system"
```
