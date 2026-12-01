# UI redesign: the "Pasaporte" visual world

Status: approved on 2026-11-30, in conversation ("si"), including the decisions listed below. Direction chosen the same day on the decision page ("Pasaporte"). One pull request into `develop` from its own branch, `feat/ui-redesign`, containing this document and the implementation.

## Why

The maintainer finds the current UI generic, "like everybody makes it with AI": violet and cyan on a night-sky indigo, two blurred glow blobs behind every page, gradient text in the hero, Space Grotesk headings, and stock shadcn cards stacked in a column. They want a visual rework of every current screen, especially Settings and the conversation, that feels **premium** and belongs to the world of **languages**, in light and dark, responsive, **without changing what the app does**.

## Goals

1. A new visual world, **Pasaporte**, applied to every current screen: the shell (sidebar, mobile top bar and tab bar), Home, Practice (conversation, corrections, composer, alerts, empty state), the Call overlay, Settings (all five sections and their sub-forms) and Not found.
2. A complete new palette for light and dark, defined once as tokens in `src/styles.css`, every text pair at WCAG AA.
3. New type: Schibsted Grotesk for the interface, Red Hat Mono for machine values.
4. One signature move, entry stamps, plus the timing line and the guilloché, each in its fixed places (below).
5. Better layout where today's is weak: Settings gets a section index; Home's three status cards become one status strip; Practice mirrors learner and tutor across a centre fold.
6. Responsive from 390 px phones to wide desktops, light and dark, with reduced motion honoured.

## Non-goals

- Any change in behaviour, data, API calls, routes, storage keys or settings.
- Translating the UI. Product copy stays in English (explanations stay in the learner's chosen language, as today).
- Designing screens that do not exist yet (pronunciation drills, session notes, progress, first-run setup).
- A new logo or app icon. The brand mark is restyled with the same `AudioLines` glyph; `app-icon.svg` and the Tauri icons stay.

## Anti-goals

- A costume: fake passport fields, invented document numbers, stamps or guilloché everywhere. The world lends type, palette, density and one signature move; layout, navigation and controls stay standard web controls.
- Falling back into the old look under new colours: no gradient text, no glow blobs, no glassmorphism, no violet or cyan.
- Cream paper plus a serif. The page is a cool security sage, never cream.
- Anything that makes speaking feel like a test or makes corrections feel like a red pen (PRODUCT.md principles 1 and 2).
- A regression in accessibility, keyboard use or performance (the orb still animates only `transform` and `filter`).

## Constraints

- The UI tests (97 % coverage floor) find elements by role, accessible name and text. Every visible string, `aria-label`, role and `title` stays identical. Two tests assert classes: `line-through` on a removed diff word and `text-success` on an added one (`practice-page.test.tsx:112,189`); keep those classes on those spans.
- Stamp text such as "Looks good" stays in the DOM in its current case; uppercase comes from CSS (`uppercase`), so `getByText('Looks good')` still matches.
- The metrics line stays one text node with today's exact string (e.g. `first word 0.8 s · reply 2.1 s`); the proportional timing bar is an extra `aria-hidden` element.
- The app runs offline (Tauri, home lab): fonts ship as packages (`@fontsource-variable/schibsted-grotesk`, `@fontsource-variable/red-hat-mono`, both 5.3.0 on npm), never from Google Fonts. Remove `@fontsource-variable/geist` and `@fontsource-variable/space-grotesk`.
- Stack stays: Tailwind CSS v4 with shadcn tokens, Radix, Motion, lucide. Tokens keep the shadcn names so `components/ui/*` restyle through them.
- Colours in `styles.css` stay in OKLCH, as today, with the contrast notes in its header comment updated.
- `prefers-reduced-motion`: stamp-down, orb and nav animations turn off.

## Approaches

Three directions were rolled with impeccable (`concept-seed`, operate mode, seed:b9c2452aa4496c97) and shown as interactive mockups of the real screens on 2026-11-30:

| Direction | World | Trade-off |
|---|---|---|
| **Pasaporte** (chosen) | Machine-readable passports and entry stamps: oxblood cover, gold foil, security-print page, rubber-stamp inks | Most premium and most personal ("your document, on your machine"). Risk: tips into a fake-document costume if stamps and guilloché leave their places. |
| Correo aéreo | Airmail envelopes and pen-pal letters: airmail blue and red, onion-skin paper, postmarks | The classic language exchange; most familiar travel metaphor, kitsch if the chevrons spread. |
| Terminal | Airport wayfinding (Schiphol yellow, black pictograms) | Clearest of the three; reads loud rather than luxurious. |

Also offered: the category standard (clean white, graphite and one blue), and five declined catalog worlds whose disciplines were folded into Pasaporte (mirrored sides, timing to scale, one ink per Settings section, state in form as well as colour, poster-scale titles).

The maintainer picked **Pasaporte**. The approved sketch is committed next to this document as [`2026-11-30-ui-redesign-sketch.html`](2026-11-30-ui-redesign-sketch.html) (reference only, never shipped; it loads its fonts from Google Fonts; open it with `#practice`, `#home`, `#settings`, `#call`, optionally `/dark`). Where the sketch and this document disagree, this document wins. The direction contract lives in `apps/desktop/.impeccable/surfaces/src-components-layout-app-shell-tsx.md`.

## The design

### Palette (from the approved sketch; convert to OKLCH, keep AA)

| Token | Light | Dark |
|---|---|---|
| `--background` | `#E9EEE8` security sage | `#1A0E13` cover black |
| `--foreground` | `#1B1E2B` blue-black ink | `#F2E9E1` |
| `--card` / `--popover` | `#F8FAF7` | `#25151C` |
| `--primary` / `-foreground` | `#5A1A2B` oxblood / `#F8EFE4` | `#D8B56A` foil gold / `#23101A` |
| `--secondary` / `-foreground` | `#DCE4DD` / `#22302A` | `#34212A` / `#EFE0D6` |
| `--muted` / `-foreground` | `#E0E6E0` / `#4B5751` | `#2D1B23` / `#BFAEA7` |
| `--accent` / `-foreground` | `#EFE3E3` / `#5A1A2B` | `#3B2531` / `#F3E1BD` |
| `--destructive` | `#B3261E` | `#F0806F` (solid fills `#B83A2E`) |
| `--border` / `--input` | `#C9D3CB` / `#B3C0B6` | `#3E2A33` / `#574049` |
| `--ring` | `#2448A8` | `#93ABF2` |
| `--success` / `--warning` | `#1F7A55` / `#8A5A00` | `#6FD0A0` / `#EBBB5E` |
| `--highlight` | `#7A5A12` | `#D8B56A` |
| `--sidebar` / `-foreground` | `#5A1A2B` / `#E9D8C6` | `#13090D` / `#DCCBC1` |
| `--sidebar-accent` / `-foreground` | `#702A3C` / `#F6E6C4` | `#2F1B24` / `#F0D9A4` |
| `--sidebar-border` | `#73303F` | `#2C1921` |

World tokens (new): `--foil` (`#C8A256` / `#D8B56A`), the stamp inks `--ink-green`, `--ink-blue`, `--ink-violet`, `--ink-red`, `--ink-ochre` (light values above for green, blue `#2448A8`, violet `#5B3FA0`, red `#B3261E`, ochre `#7A5A12`; dark `#6FD0A0`, `#93ABF2`, `#BBA6F0`, `#F0806F`, `#D8B56A`), `--bubble` / `--bubble-foreground` for the learner's message (`#5A1A2B` / `#F8EFE4`; dark `#4E1F2D` / `#F7EADF`), `--guilloche-ink`, `--fold`, and `--page-iris`, a very low-contrast horizontal tint shift on the page ground (sage to a hint of rose) that replaces the glow blobs. `--glow-1`, `--glow-2` and the `text-gradient` utility are removed.

### Type

- Interface and titles: Schibsted Grotesk (variable). Page titles at poster scale (about 3.5–4 rem on desktop, 2.25 rem on phones), tight tracking, weight 800.
- Data labels (status strip, section index, stamp captions): small, uppercase, tracked, like a passport data page.
- Machine values in Red Hat Mono: model names, latencies, timers, the backend URL, versions.

### Signature move: entry stamps

A `Stamp` component: inked text in a double ring (round) or a rounded rectangle, slight rotation, ink colour by meaning, no date line and no other extra text (turns carry no timestamp, and adding one would change the conversation state), drawn with CSS borders and SVG, `mix-blend-mode: multiply` in light. It presses in once (scale 1.15 → 1, opacity 0 → 1, about 120 ms) when it first appears; no animation under reduced motion. State is readable in form as well as ink: a pending stamp has a dashed ring.

Stamps appear only here:
- the learner's level, a round blue stamp showing the level code large with a small "Level" caption, in the Practice header and on the call screen (the DOM text stays "Level B1"; the sketch's "CEFR" caption is dropped);
- "Looks good", a green stamp under the learner's message;
- the corrections count, a violet stamp on the correction card ("2 corrections"; one new string, see Decisions);
- the Home getting-started steps: done steps a solid green seal, open ones a dashed seal.

### Guilloché

One inline-SVG rosette component (thin oxblood or gold lines at `--guilloche-ink`). Only behind the Home hero, the Practice empty state and the call screen, where it also becomes the orb. Nowhere else.

### Shell

- Sidebar (from `md` up): the oxblood cover, `voice-tutor` wordmark in foil gold with the `AudioLines` mark in a small foil ring, nav rows with the sliding highlight kept, API status and theme toggle at the foot.
- Below `md`: a top bar in the cover colour with the wordmark and theme toggle, and the bottom tab bar in the cover colour, safe-area padding kept.
- Page ground: `--background` with `--page-iris`.

### Practice

- Header: poster-scale "Practice", the round level stamp, the provider and model badge in mono, then Call (primary) and Voice on/off (ghost) on the right. Wraps cleanly on phones.
- Conversation, when the conversation itself is at least about 46 rem wide (a container query on the conversation list, so the sidebar is accounted for; in practice windows from roughly 1024 px): two pages around a dashed centre fold (`--fold`). The tutor's reply sits on the left page, the learner's message and its correction on the right page; each turn is one row, so the eye reads across the fold. Narrower than that (tablets, phones) the fold disappears and messages stack in one column as today (learner right, tutor left).
- Learner message: `--bubble` fill; voice turns keep the mic icon.
- Correction card: `--card` with a hairline border, the word diff (removed words struck through in `--ink-red` with `line-through`, added words in `--success` with `text-success`), the items with original → suggestion and the explanation, and the violet corrections stamp in its bottom-right corner. "Checking your English…" keeps its spinner. "Cut at the turn limit" keeps its link.
- Tutor reply: `--card`, streaming cursor in `--primary`, speaking indicator, "Interrupted" badge.
- Timing line: today's metrics string in Red Hat Mono, uppercase via CSS, letter-spaced like a passport's machine line, with an `aria-hidden` proportional bar under it (segments for heard, first word, first sound, reply, in the stamp inks).
- Composer: full width under both pages, sticky as today, rounded card with a hairline border; recording state keeps the red border, the "Listening…" timer and the level meter.
- Empty state: the guilloché rosette behind the existing icon, title, copy, "Start a call" and the starter prompts.
- Alerts (disconnected, timed out, notices, errors, recorder errors): standard alerts in the new tokens.

### Call

Full-screen overlay on `--background` with a large guilloché field. The orb becomes a guilloché rosette disc (the same `--orb-level` drives its scale, and the `data-phase` states keep their effect), with a mic glyph in a solid centre. Header: a green live dot, "Call 02:14" in mono, the round level stamp. Status line, error and notice lines, captions and "N corrections to review after the call" as today. Footer: Mute, End call (solid red in both themes, white icon at AA), Captions, round buttons.

### Home

- Hero: the privacy badge, "Speak English with confidence." at poster scale in plain ink (no gradient), the subtitle, "Start a conversation" (primary) and "Choose a language model" (outline). The guilloché rosette sits behind the right side of the hero instead of the voice wave. `voice-wave.tsx` is no longer used on Home; delete it if nothing else imports it.
- Status: one strip card divided into three cells (Backend, Language model, Voice) with tracked uppercase labels, the same badges, texts, skeletons, Retry and links. Three cells in a row from `lg`; below it the cells stack.
- Getting started: three steps in a row from `lg` (stacked below), each with its seal.

### Settings

- Header: poster-scale "Settings" and its description.
- From `lg` up, a sticky section index on the left: Language model, Voice, Learning, Appearance, Backend, each with its own ink square (one ink per section), linking to the section's anchor and marking the section in view. Below `lg`, the index becomes a horizontal, scrollable row of chips under the header. It is navigation only (a `nav` with links); every section stays on the page.
- Sections: a section mark in that section's ink beside the title, the description, then the current forms unchanged in content. Provider cards, model picker, speech models (download progress, installed, uninstall), voice picker with preview, speed, turn length, engine choice, level and explanation language, theme segmented control, backend address with Check: restyled through tokens and the shared components, no control removed or reordered.
- The segmented control's sliding highlight is kept.

### Shared components

- `Button`, `Badge`, `Card`, `Input`, `Alert`, `Skeleton`, `Label`, `SegmentedControl`: restyle through tokens and their variants. Radius drops to about 0.75 rem.
- New: `Stamp`, `Guilloche`, `TimingBar`, `SectionIndex` (Settings). Place them with the existing structure (`components/` for shared ones, `features/settings/` for the index).

### Motion

Keep the page fade-and-rise, the nav and segmented-control spring highlights, the message appear animation. Add only the stamp press-in. Remove the voice-wave animation from Home. All of it off under `prefers-reduced-motion`.

## Decisions taken in this design (the maintainer can overrule any)

1. The corrections stamp adds one visible string, "N corrections" (singular "1 correction"), derived from the correction's item count. Nothing else in the copy changes.
2. Home's three status cards become one strip with three cells; content and states unchanged.
3. Settings gains a section index (sticky on wide screens, chips on narrow ones).
4. Practice mirrors learner and tutor across a centre fold from `md` up; phones keep one column.
5. The Home voice wave is replaced by the guilloché rosette.
6. Fonts: Schibsted Grotesk and Red Hat Mono, bundled via fontsource.
7. Stamps carry no date or time line and no "CEFR" caption, unlike the sketch.
8. The centre fold switches on by the conversation's own width (about 46 rem), not at `md`, so tablets keep one readable column.

## Testing and verification

- `pnpm --filter @voice-tutor/desktop test`, `typecheck`, `lint`, `format:check` pass. Existing tests pass without edits; a test may change only if it asserts something purely visual that this design replaces, and each such change is listed in the pull request.
- New components get tests for what they render to assistive technology (the level stamp keeps "Level B1", the corrections stamp text, the section index links).
- Visual check: every screen in light and dark at 1440×900, 1024×768, 768×1024 and 390×844 (the app on `pnpm dev`), using the impeccable `first-viewport` capture, then `impeccable detect --json` on the changed files, then the finish review against the direction contract.
- Impeccable is installed in this repo: the launcher is `.github/skills/impeccable/scripts/impeccable`, run from `apps/desktop` (it downloads its checksum-verified engine on first run, and `concept-seed` needs network for the roll). Its playbooks are in `.github/skills/impeccable/reference/`. Its shipped reviewer and documenter are GitHub Copilot agents (`.github/agents/`), not Claude Code subagent types, so in Claude Code each runs as a fresh general-purpose subagent following `reference/degraded/finish-reviewer.md` and `reference/degraded/documenter.md` with `reference/document.md`; that substitution is stated in the pull request.
- At the end, the documenter writes `apps/desktop/DESIGN.md` and `apps/desktop/.impeccable/design.json` (format in `reference/document.md`) from the built world.

## What the pull request contains

This document and the sketch; the code; `apps/desktop/PRODUCT.md`; `apps/desktop/.impeccable/surfaces/src-components-layout-app-shell-tsx.md` (the direction contract); `apps/desktop/DESIGN.md` and `apps/desktop/.impeccable/design.json`. Impeccable's runtime folders (`questions/`, `mocks/`, `review/`) ignore themselves and stay out.

## Left to the builder

- Exact OKLCH values matching the hex above while holding AA; exact spacing and type scale steps.
- How the stamp's ring and texture are drawn, within the rules above.
- How the centre fold is laid out in CSS grid and how long tutor replies align.
- Commit granularity (suggested: tokens and fonts; shell; Practice; Call; Home; Settings; docs).
