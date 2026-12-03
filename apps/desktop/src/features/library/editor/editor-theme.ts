import { EditorView } from '@codemirror/view'

/** The editor in the Pasaporte look: the app's type and inks, live preview's own classes. */
export const editorTheme = EditorView.theme({
  '&': {
    color: 'var(--foreground)',
    backgroundColor: 'transparent',
    fontSize: '0.9375rem',
  },
  '&.cm-focused': { outline: 'none' },
  '.cm-scroller': { fontFamily: 'var(--font-sans)', lineHeight: '1.75' },
  '.cm-content': { padding: '0.75rem 0', caretColor: 'var(--primary)', minHeight: '16rem' },
  '.cm-line': { padding: '0 0.25rem' },
  '.cm-cursor': { borderLeftColor: 'var(--primary)' },
  '&.cm-focused .cm-selectionBackground, .cm-selectionBackground, ::selection': {
    backgroundColor: 'color-mix(in oklch, var(--primary) 22%, transparent)',
  },
  '.cm-heading-1': { fontSize: '1.6em', fontWeight: '800', letterSpacing: '-0.01em' },
  '.cm-heading-2': { fontSize: '1.35em', fontWeight: '700' },
  '.cm-heading-3': { fontSize: '1.15em', fontWeight: '650' },
  '.cm-heading-4, .cm-heading-5, .cm-heading-6': { fontWeight: '650' },
  '.cm-link': {
    color: 'var(--primary)',
    textDecoration: 'underline',
    textUnderlineOffset: '0.2em',
  },
  '.cm-quote-mark': { color: 'var(--muted-foreground)', opacity: '0.7' },
  '.cm-front-matter': {
    color: 'var(--muted-foreground)',
    fontFamily: 'var(--font-mono)',
    fontSize: '0.85em',
  },
  '.cm-rule': {
    display: 'inline-block',
    width: '100%',
    border: 'none',
    borderTop: '1px solid var(--border)',
    verticalAlign: 'middle',
    margin: '0',
  },
  '.cm-task-box': {
    accentColor: 'var(--primary)',
    margin: '0 0.25rem 0 0',
    verticalAlign: 'middle',
    cursor: 'pointer',
  },
  '.cm-panels': {
    backgroundColor: 'var(--card)',
    color: 'var(--card-foreground)',
    borderColor: 'var(--border)',
  },
})
