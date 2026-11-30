import { render } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { timingParts } from './timing'
import { TimingBar } from './timing-bar'

describe('timingParts', () => {
  it('places each part on one scale', () => {
    expect(timingParts(600, { first_token_ms: 900, first_audio_ms: 1300, reply_ms: 3800 })).toEqual(
      { heard: 13.6, firstWord: 34.1, firstSound: 43.2 },
    )
  })

  it('draws only the parts that exist', () => {
    expect(
      timingParts(null, { first_token_ms: 800, first_audio_ms: null, reply_ms: 2100 }),
    ).toEqual({ heard: 0, firstWord: 38.1, firstSound: null })
  })

  it('draws nothing for an instant reply', () => {
    expect(
      timingParts(null, { first_token_ms: null, first_audio_ms: null, reply_ms: 0 }),
    ).toBeNull()
  })
})

describe('TimingBar', () => {
  it('is hidden from assistive technology', () => {
    const { container } = render(
      <TimingBar
        sttMs={600}
        metrics={{ first_token_ms: 900, first_audio_ms: 1300, reply_ms: 3800 }}
      />,
    )

    expect(container.firstElementChild).toHaveAttribute('aria-hidden', 'true')
  })
})
