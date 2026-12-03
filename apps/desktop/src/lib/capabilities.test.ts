import { describe, expect, it } from 'vitest'

import capabilities from '../../src-tauri/capabilities/main.json'

/**
 * The desktop app's only capability file (least privilege): what the UI may ask Tauri for. Links
 * in notes open through the opener's `open_url`, for http(s) and mail only; nothing else.
 */
describe('Tauri capabilities: least privilege', () => {
  it("grants the main window only the opener's open_url", () => {
    expect(capabilities.windows).toEqual(['main'])
    expect(capabilities.permissions.map((permission) => permission.identifier)).toEqual([
      'opener:allow-open-url',
    ])
  })

  it('lets open_url open only http(s) and mailto URLs', () => {
    const [opener] = capabilities.permissions
    const urls = (opener?.allow ?? []).map((scope) => scope.url).sort()

    expect(urls).toEqual(['http://*', 'https://*', 'mailto:*'])
    expect(Object.keys(opener ?? {}).sort()).toEqual(['allow', 'identifier'])
  })
})
