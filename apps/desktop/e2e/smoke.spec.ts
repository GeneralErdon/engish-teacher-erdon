import { expect, test } from '@playwright/test'

test('the app opens against the real api', async ({ page }) => {
  await page.goto('/')

  await expect(page.getByRole('heading', { name: 'Speak English with confidence.' })).toBeVisible()
  await expect(
    page.getByRole('region', { name: 'Status' }).getByText('Online', { exact: true }),
  ).toBeVisible()
})
