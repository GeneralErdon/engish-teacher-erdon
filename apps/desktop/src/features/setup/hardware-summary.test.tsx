import { screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { SYSTEM, pending } from '@/test/fake-api'
import { resetTauri } from '@/test/fake-tauri'
import { firstRunApi, renderLocal, welcome } from '@/test/first-run'

import { FirstRun } from './first-run'

afterEach(resetTauri)

/**
 * The "This computer" summary, through the first-run screen. The api reports memory and disk in
 * MiB: 10240 MiB of free GPU memory is 10 GB, 32768 MiB of RAM 32 GB, 122880 MiB of disk 120 GB.
 */
async function thisComputer(api = firstRunApi()) {
  renderLocal(<FirstRun />, { api })
  await welcome()
  return { region: await screen.findByRole('region', { name: 'This computer' }) }
}

describe('HardwareSummary', () => {
  it('shows the GPU with its free memory, the RAM and the free disk', async () => {
    const { region } = await thisComputer()

    await waitFor(() => {
      expect(region).toHaveTextContent('Intel(R) Graphics (LNL)')
    })
    expect(region).toHaveTextContent(/\b10(\.0)? GB\b/)
    expect(region).toHaveTextContent(/\b32(\.0)? GB\b/)
    expect(region).toHaveTextContent(/RAM/)
    expect(region).toHaveTextContent(/\b120(\.0)? GB\b/)
    expect(region).toHaveTextContent(/disk/i)
  })

  it('without a GPU, still shows the RAM and the free disk', async () => {
    const api = firstRunApi()
    api.system = { ...SYSTEM, gpus: [], recommendation: { choice: 'api', tier: 'small' } }

    const { region } = await thisComputer(api)

    await waitFor(() => {
      expect(region).toHaveTextContent(/RAM/)
    })
    expect(region).toHaveTextContent(/\b32(\.0)? GB\b/)
    expect(region).toHaveTextContent(/\b120(\.0)? GB\b/)
    expect(region).not.toHaveTextContent('Intel')
  })
})

describe('HardwareSummary: the details', () => {
  it('lists every GPU the engines can use, each with its free memory', async () => {
    const api = firstRunApi()
    const discrete = {
      name: 'AMD Radeon RX 7600',
      total_mb: 8192,
      free_mb: 7680,
      integrated: false,
    }
    api.system = { ...SYSTEM, gpus: [...SYSTEM.gpus, discrete] }

    const { region } = await thisComputer(api)

    await waitFor(() => {
      expect(region).toHaveTextContent('AMD Radeon RX 7600 · 7.5 GB free')
    })
    expect(region).toHaveTextContent('Intel(R) Graphics (LNL) · 10 GB free')
  })

  it('says it is still looking until the api answers', async () => {
    const { region } = await thisComputer(firstRunApi({ system: pending }))

    expect(region).toHaveTextContent(/looking/)
    expect(region).not.toHaveTextContent(/GB/)
  })
})
