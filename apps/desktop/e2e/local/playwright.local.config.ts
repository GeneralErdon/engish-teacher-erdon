import { defineConfig, devices } from '@playwright/test'

/**
 * End-to-end flows of the all-in-one app: the built UI in a browser, against the real api in
 * local mode running the real engines (llama.cpp and whisper.cpp) with tiny models from a local
 * Hugging Face mirror, Tauri stood in by a bridge (`tauri-bridge.ts`). `global-setup.local.ts`
 * starts what they share. Run with `just e2e-local`, which fetches the engines and builds the UI
 * first.
 */

// Set by global-setup.local.ts once the app's api answers. The runner loads this file before the
// setup runs, and each worker loads it again afterwards, with the variable inherited.
const baseURL = process.env.VT_E2E_LOCAL_BASE_URL

export default defineConfig({
  testDir: '.',
  testMatch: '*.spec.ts',
  outputDir: '../../test-results/local',
  globalSetup: './global-setup.local.ts',
  // The engines are the heavy part: one flow at a time, each on as few processes as it needs.
  fullyParallel: false,
  workers: 1,
  forbidOnly: Boolean(process.env.CI),
  // A flow may load a model or two on a CI runner's CPU, or on a laptop under load.
  timeout: 6 * 60_000,
  expect: { timeout: 15_000 },
  reporter: [['list'], ['html', { outputFolder: '../../playwright-report/local', open: 'never' }]],
  use: {
    ...(baseURL ? { baseURL } : {}),
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'], headless: true } }],
})
