# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

The same React UI ships as a Tauri 2 desktop app (Linux, Windows; macOS later) and in the browser for home-lab use, including phones. An Android build is planned. Mobile web is a first-class size: the shell already switches to a bottom tab bar below `md`.

## Users

Adults practising spoken English on their own, at their computer or phone, outside any class. They know some English and want speaking confidence: small talk, job interviews, ordering food, tech talks. Their first language is not English; mistakes are explained in the language they choose (Spanish is the maintainer's own case).

## Product Purpose

voice-tutor is a private, self-hosted English speaking coach. The learner talks to an AI tutor by voice or text, gets a natural reply out loud, and sees gentle corrections of what they said under their own message. Success: the learner keeps talking, notices their mistakes without being interrupted, and comes back.

## Positioning

Everything runs on the learner's own machine: speech recognition, the tutor's voice and, if they want, the language model. Their voice never leaves the computer. No accounts, no telemetry, no subscriptions. They bring their own model (local Ollama, a free cloud tier or their own API key).

## Operating Context

- Practice: a chat with the tutor. Typed or push-to-talk voice turns, streamed replies, Tandem-style corrections (wrong words struck through, right ones added, one short explanation per mistake), per-turn latency metrics.
- Call mode: hands-free full-screen voice call, an orb that follows whoever is talking, live captions, corrections kept for after the call.
- Settings: language model provider and model, speech recognition model and tutor voice (download, preview, uninstall), turn length, learner level and explanation language, theme, backend address.
- Home: welcome, backend / model / voice status, getting-started steps.
- Library: the learning folder. A progress panel (streak, the week's figures, exercises, goals, frequent mistakes, recent notes, Generate material), a file tree with search and Obsidian-like actions (new note or folder, rename, delete to the trash), notes in reading mode (sanitised Markdown, callouts, `[[links]]`, tasks, exercise blanks with Check answers) and editing mode (CodeMirror live preview, autosave, a conflict banner when the note changed elsewhere).
- Sessions are personal and repeated, often in a quiet room, sometimes with headphones in the evening.

## Capabilities and Constraints

- Existing behaviour, copy, accessible names and roles must survive visual work: the UI tests (97 % coverage floor) find elements by role, label and text.
- Stack: React 19, TanStack Router and Query, Tailwind CSS v4 with shadcn/ui tokens in `src/styles.css`, Radix primitives, Motion, lucide icons.
- Light and dark themes, plus "follow the system" (`src/lib/theme.ts`).
- WCAG AA contrast in both themes; `prefers-reduced-motion` respected.
- Planned, not built: pronunciation drills with phoneme-level feedback, weak phonemes in the progress panel, a first-run setup screen. Do not design them as if they existed.

## Brand Commitments

- Name: `voice-tutor`, lower case.
- Voice: plain, warm, honest English; short sentences; no hype.

## Evidence on Hand

No testimonials, users, press or benchmarks yet. Latency numbers come from the learner's own machine at runtime. Do not invent any.

## Product Principles

1. Keep the learner talking: nothing in the UI should make speaking feel like a test.
2. Corrections help, never shame: visible, specific, kind, and after the fact.
3. Private by construction, and say so plainly.
4. The learner's machine, the learner's choice: models and voices are theirs to pick.

## Accessibility & Inclusion

WCAG 2.2 AA in both themes, full keyboard use, screen-reader labels on every control, reduced motion honoured. Learners read English as a second language, so labels stay short and literal.
