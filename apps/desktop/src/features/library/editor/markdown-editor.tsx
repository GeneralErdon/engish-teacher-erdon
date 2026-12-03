import { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands'
import { markdown, markdownLanguage } from '@codemirror/lang-markdown'
import { EditorState } from '@codemirror/state'
import { searchKeymap } from '@codemirror/search'
import { EditorView, keymap } from '@codemirror/view'
import { useEffect, useImperativeHandle, useRef, type Ref } from 'react'

import { editorTheme } from './editor-theme'
import { livePreview } from './live-preview'

/** What the page can do to the editor: load another text (the other version). */
export interface EditorHandle {
  replaceText: (text: string) => void
}

/**
 * The note's text in CodeMirror 6, with Obsidian-style live preview: Markdown (GFM), history,
 * search (Ctrl/Cmd+F), Enter continuing lists, Tab indenting, lines wrapped. Created once per
 * note; `onChange` hears the learner's edits only, not a text loaded through `replaceText`.
 * Loaded on its own (a separate chunk) when editing mode opens.
 */
export default function MarkdownEditor({
  initialText,
  onChange,
  ref,
}: {
  initialText: string
  onChange: (text: string) => void
  ref?: Ref<EditorHandle>
}) {
  const parent = useRef<HTMLDivElement>(null)
  const view = useRef<EditorView | null>(null)
  const listener = useRef(onChange)
  const loading = useRef(false)
  const first = useRef(initialText)

  useEffect(() => {
    listener.current = onChange
  }, [onChange])

  useEffect(() => {
    if (!parent.current) return undefined
    const editor = new EditorView({
      parent: parent.current,
      state: EditorState.create({
        doc: first.current,
        extensions: [
          // Its own Enter (continuing lists) and Backspace come first.
          markdown({ base: markdownLanguage }),
          history(),
          keymap.of([...defaultKeymap, ...historyKeymap, ...searchKeymap, indentWithTab]),
          EditorView.lineWrapping,
          EditorView.contentAttributes.of({ 'aria-label': 'Note text', spellcheck: 'true' }),
          editorTheme,
          livePreview(),
          EditorView.updateListener.of((update) => {
            if (update.docChanged && !loading.current) {
              listener.current(update.state.doc.toString())
            }
          }),
        ],
      }),
    })
    view.current = editor
    return () => {
      editor.destroy()
      view.current = null
    }
  }, [])

  useImperativeHandle(
    ref,
    () => ({
      replaceText: (text: string) => {
        const editor = view.current
        if (!editor) return
        loading.current = true
        try {
          editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: text } })
        } finally {
          loading.current = false
        }
      },
    }),
    [],
  )

  return <div ref={parent} className="min-h-64" />
}
