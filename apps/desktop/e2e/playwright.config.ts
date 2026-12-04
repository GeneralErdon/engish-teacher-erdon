import { defineConfig, devices } from '@playwright/test'

/**
 * End-to-end tests: the built UI, served by the real api, with the providers mocked by WireMock
 * (`global-setup.ts` starts both). Run with `just e2e`, which builds the UI first.
 */

// Set by global-setup.ts once the api answers. The runner loads this file before the setup runs,
// and each worker loads it again afterwards, with the variable inherited.
const baseURL = process.env.VT_E2E_BASE_URL

export default defineConfig({
  testDir: '.',
  // The all-in-one app's flows have their own config, setup and engines (`just e2e-local`).
  testIgnore: 'local/**',
  outputDir: '../test-results',
  globalSetup: './global-setup.ts',
  // One api and one database for the whole run: tests share its state, so they run one at a time.
  fullyParallel: false,
  workers: 1,
  forbidOnly: Boolean(process.env.CI),
  reporter: [['list'], ['html', { outputFolder: '../playwright-report', open: 'never' }]],
  use: {
    ...(baseURL ? { baseURL } : {}),
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'], headless: true } }],
})
