import type { Ink } from '@/components/ink'

/** A Settings section: its anchor id, its title (the section's heading) and its ink. */
export interface SettingsSectionRef {
  id: string
  title: string
  ink: Ink
}

/** The sections of Settings, in page order, each with its own stamp ink. */
export const SETTINGS_SECTIONS: readonly SettingsSectionRef[] = [
  { id: 'language-model', title: 'Language model', ink: 'blue' },
  { id: 'voice', title: 'Voice', ink: 'green' },
  { id: 'learning', title: 'Learning', ink: 'violet' },
  { id: 'appearance', title: 'Appearance', ink: 'ochre' },
  { id: 'backend', title: 'Backend', ink: 'black' },
]
