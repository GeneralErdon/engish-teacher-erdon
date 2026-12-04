/**
 * Browsers take focus away from a control the moment it becomes disabled (HTML's "focus fixup
 * rule": Chromium, and so WebView2, moves it to <body>). jsdom leaves it where it was, so without
 * this a test cannot see a keyboard user lose their place when a button locks while it saves.
 *
 * Returns a function that stops it.
 */
export function blurOnDisable(): () => void {
  const observer = new MutationObserver(() => {
    const active = document.activeElement
    if (!(active instanceof HTMLElement) || !active.matches(':disabled')) return
    // jsdom's blur() ignores an element that can no longer take focus: hand focus to a stand-in
    // and remove it, which leaves <body> focused, as the browser does.
    const standIn = document.createElement('span')
    standIn.tabIndex = -1
    document.body.append(standIn)
    standIn.focus()
    standIn.remove()
  })
  observer.observe(document.body, {
    attributes: true,
    attributeFilter: ['disabled'],
    subtree: true,
  })
  return () => {
    observer.disconnect()
  }
}
