// Which chat panes the person is watching as their terminal instead. A chat
// opens as its chat (paneRoute), but switching to the terminal pins the pane
// there: it stays a terminal while open and on return, and the terminal's
// Chat toggle unpins it, so the chat is its default again.

const terminalPins = new Set<string>();

/** True while a chat pane stays in the terminal view. */
export function isTerminalPinned(paneId: string): boolean {
  return terminalPins.has(paneId);
}

/** The terminal view takes the pane from its chat, as its header's toggle asks. */
export function pinTerminal(paneId: string): void {
  terminalPins.add(paneId);
}

/** The chat view takes the pane back, and with it the route's default. */
export function unpinTerminal(paneId: string): void {
  terminalPins.delete(paneId);
}
