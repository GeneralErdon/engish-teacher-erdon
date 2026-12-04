import './styles.css'

import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'

import { readLocalBackend } from './lib/local-backend'
import { setLocalBackend } from './lib/platform'
import { initTheme } from './lib/theme'

initTheme()

const root = document.getElementById('root')
if (!root) throw new Error('index.html is missing the #root element')

/** The all-in-one app's api address comes from Tauri: it must be known before the api client
 * (lib/api/client.ts reads it on import) loads with the app. */
async function start(element: HTMLElement) {
  setLocalBackend(await readLocalBackend())
  const { App } = await import('./app/App')
  createRoot(element).render(
    <StrictMode>
      <App />
    </StrictMode>,
  )
}

void start(root)
