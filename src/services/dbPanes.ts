// Database panes with work that closing them would lose (unsaved grid edits, an open
// transaction). The app asks before closing such a tab even when it would not ask otherwise.

const dirty = new Map<string, string>();

/** `reason`: "edits" | "transaction"; null when there is nothing to lose. */
export function setDbPaneDirty(paneId: string, reason: string | null): void {
  if (reason) dirty.set(paneId, reason);
  else dirty.delete(paneId);
}

export function dbPaneDirty(paneId: string): string | null {
  return dirty.get(paneId) ?? null;
}
