import { House, LibraryBig, MessagesSquare, Settings2, type LucideIcon } from 'lucide-react'

export interface NavItem {
  to: '/' | '/practice' | '/library' | '/settings'
  label: string
  icon: LucideIcon
  /** Active on its own route only; `false`: on the routes below it too (a library note). */
  exact?: boolean
}

export const NAV_ITEMS: readonly NavItem[] = [
  { to: '/', label: 'Home', icon: House },
  { to: '/practice', label: 'Practice', icon: MessagesSquare },
  { to: '/library', label: 'Library', icon: LibraryBig, exact: false },
  { to: '/settings', label: 'Settings', icon: Settings2 },
]
