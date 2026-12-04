---
version: 1
slug: "src-components-layout-app-shell-tsx"
primary_target: "src/components/layout/app-shell.tsx"
related_targets: ["src/features/practice/practice-page.tsx","src/features/practice/call-view.tsx","src/features/settings/settings-page.tsx","src/features/home/home-page.tsx"]
---

# Surface brief: the whole app (shell, Home, Practice, Call, Settings)

Mode: Operate. Learners practise speaking; the screens are working tools, the world lends type, palette, density and one signature move.

Scope: visual redesign of every current screen in light and dark, responsive down to 390 px. Behaviour, copy, accessible names and roles stay as they are (the UI tests find elements by them).

Why: the maintainer finds the current look generic, "made by AI" (violet and cyan, glow blobs, gradient text, Space Grotesk). It must feel premium and belong to the world of languages and travel.

Chosen direction: Pasaporte, picked on the decision page (2026-11-30). Approved sketch: `.impeccable/mocks/decision/passport.html` (code-led; working material, not shipped).

Open decisions: none blocking; see the design doc `docs/superpowers/specs/2026-11-30-ui-redesign-design.md`.

## Direction contract

THESIS: Practice as a travel document: private, yours, and stamped as you go. Refuses the AI-chat default of a violet gradient, glowing blobs and anonymous bubbles.

OWN-WORLD: Oxblood passport-cover shell with a foil-gold wordmark; a cool security-sage page with a faint iris shift (never cream); blue-black ink; rubber-stamp inks by meaning (green good, blue level, violet corrections, red errors); a guilloché rosette only behind the Home hero, empty states and the call; Schibsted Grotesk with tracked uppercase data labels; Red Hat Mono for every machine value. Dark: the cover becomes the ground, gold takes the primary.

STORY: The learner opens Practice, talks, sees their sentence corrected under it with the fix stamped, the tutor answers on the other page, and timings read like a passport's machine line. They trust it because it says, plainly, that it stays on their machine.

FIRST VIEWPORT: Practice. Oxblood sidebar left (wordmark, Home, Practice, Settings; API status and theme at the foot). Poster-scale "Practice" title with the round B1 level stamp and the model in mono; Call and Voice on at the right. The conversation mirrors across a dashed centre fold: tutor on the left page, learner on the right; correction card under the learner's message with a violet corrections stamp; "Looks good" as a green stamp. Composer pinned at the bottom, full width of the pages.

FORM: Passport and entry stamps, candidate 5 of 7 on the ordered list, seed:b9c2452aa4496c97.

FINISH: unreviewed and undocumented is unfinished; this build ends with the finish review, the verdict, DESIGN.md, and every shipping raster carrying its provenance
