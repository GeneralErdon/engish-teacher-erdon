import { describe, expect, it } from 'vitest'

import capabilities from '../../src-tauri/capabilities/main.json'

/**
 * The desktop app's only capability file (least privilege): what the UI may ask Tauri for.
 * - Links in notes open through the opener's `open_url`, for http(s) and mail only.
 * - The all-in-one app's UI listens to the `local-backend` event (the Starting and Failed screens,
 *   Settings → Backend): the event plugin's `listen` and `unlisten`, nothing else of it. Both
 *   flavours share this file; the client app never emits the event, so listening there is harmless.
 *
 * The app's own commands (`local_backend`, `use_another_server`…) need no permission here: the
 * app declares no app manifest, so they are allowed. Nothing else is granted.
 */

interface Scope {
  url: string
}

/** A capability's permission: an identifier alone, or one with its scope. */
type Permission = string | { identifier: string; allow?: Scope[]; deny?: Scope[] }

const permissions: Permission[] = capabilities.permissions
const identifier = (permission: Permission) =>
  typeof permission === 'string' ? permission : permission.identifier

describe('Tauri capabilities: least privilege', () => {
  it("grants the main window the opener's open_url and listening to events, nothing else", () => {
    expect(capabilities.windows).toEqual(['main'])
    expect(permissions.map(identifier).sort()).toEqual([
      'core:event:allow-listen',
      'core:event:allow-unlisten',
      'opener:allow-open-url',
    ])
  })

  it('grants nothing to remote pages or other webviews, and no event emit', () => {
    // `remote` would let a web page call Tauri; `webviews` and `platforms` widen the grant.
    expect(Object.keys(capabilities).sort()).toEqual([
      '$schema',
      'description',
      'identifier',
      'permissions',
      'windows',
    ])
    expect(permissions.map(identifier)).not.toContain('core:event:default')
    expect(permissions.map(identifier)).not.toContain('core:event:allow-emit')
  })

  it('lets open_url open only http(s) and mailto URLs', () => {
    const opener = permissions.find(
      (permission) => identifier(permission) === 'opener:allow-open-url',
    )
    if (opener === undefined || typeof opener === 'string') throw new Error('open_url has no scope')
    const urls = (opener.allow ?? []).map((scope) => scope.url).sort()

    expect(urls).toEqual(['http://*', 'https://*', 'mailto:*'])
    expect(Object.keys(opener).sort()).toEqual(['allow', 'identifier'])
  })
})
