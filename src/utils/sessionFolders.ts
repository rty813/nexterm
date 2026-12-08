import type { SessionConfig, SessionFolderMeta } from "../types/domain";
import { groupName, isInGroupPath, normalizeGroupPath, parentGroup, remapGroupPath } from "./sessionTree";

/**
 * Session sidebar folders beyond what the sessions' `group` paths give: empty folders the
 * user created, the order folders were dragged into, and folder icons. Keyed by the
 * normalized group path ("A>B"); kept in `settings.sessionFolders`.
 */
export type SessionFolders = Record<string, SessionFolderMeta>;

const isEmptyMeta = (m: SessionFolderMeta) => !m.icon && m.order === undefined && !m.keep;

function withMeta(folders: SessionFolders, path: string, patch: Partial<SessionFolderMeta>): SessionFolders {
  const key = normalizeGroupPath(path);
  if (!key) return folders;
  const next = { ...folders[key], ...patch };
  for (const k of Object.keys(patch) as (keyof SessionFolderMeta)[]) if (patch[k] === undefined) delete next[k];
  const out = { ...folders };
  if (isEmptyMeta(next)) delete out[key];
  else out[key] = next;
  return out;
}

/** Folders the user created; they show even with no session in them. */
export function keptFolders(folders: SessionFolders | undefined): string[] {
  return Object.entries(folders ?? {})
    .filter(([, m]) => m.keep)
    .map(([path]) => path);
}

/** Every group path in use: the sessions' groups and the created folders. */
export function allGroupPaths(sessions: Pick<SessionConfig, "group">[], folders: SessionFolders | undefined): string[] {
  return [...sessions.map((s) => s.group).filter(Boolean), ...keptFolders(folders)];
}

/** A created folder at `path`. */
export function addFolder(folders: SessionFolders, path: string): SessionFolders {
  return withMeta(folders, path, { keep: true });
}

/** The folder's icon set, or cleared with undefined. */
export function setFolderIcon(folders: SessionFolders, path: string, icon: string | undefined): SessionFolders {
  return withMeta(folders, path, { icon });
}

/**
 * The folders after group `from` (with its subgroups) moved to `to`. Merging into an existing
 * folder keeps that folder's settings, filling in what it lacks. A folder that changed parent
 * loses its place among its old siblings.
 */
export function relocateFolders(folders: SessionFolders, from: string, to: string): SessionFolders {
  const f = normalizeGroupPath(from);
  const t = normalizeGroupPath(to);
  if (!f || f === t) return folders;
  const moved: [string, SessionFolderMeta][] = [];
  const out: SessionFolders = {};
  for (const [path, meta] of Object.entries(folders)) {
    if (isInGroupPath(path, f)) moved.push([path, meta]);
    else out[path] = meta;
  }
  if (!moved.length) return folders;
  const reparented = parentGroup(f) !== parentGroup(t);
  for (const [path, meta] of moved) {
    const key = remapGroupPath(path, f, t);
    const own = { ...meta };
    if (path === f && reparented) delete own.order;
    const merged = { ...own, ...out[key] };
    if (own.keep) merged.keep = true;
    if (!key || isEmptyMeta(merged)) continue;
    out[key] = merged;
  }
  return out;
}

/** The folders after group `path` was dissolved: its subfolders move up to its parent. */
export function dissolveFolders(folders: SessionFolders, path: string): SessionFolders {
  const p = normalizeGroupPath(path);
  if (!p) return folders;
  const rest = { ...folders };
  delete rest[p];
  const parent = parentGroup(p);
  const depth = p.split(">").length + 1;
  const out: SessionFolders = {};
  const moved: [string, SessionFolderMeta][] = [];
  for (const [key, meta] of Object.entries(rest)) {
    if (isInGroupPath(key, p)) moved.push([key, meta]);
    else out[key] = meta;
  }
  for (const [key, meta] of moved) {
    const target = remapGroupPath(key, p, parent);
    const own = { ...meta };
    // Direct subfolders join new siblings.
    if (key.split(">").length === depth) delete own.order;
    const merged = { ...own, ...out[target] };
    if (own.keep) merged.keep = true;
    if (!target || isEmptyMeta(merged)) continue;
    out[target] = merged;
  }
  return out;
}

/** The folders after group `path` was deleted with everything in it. */
export function removeFolders(folders: SessionFolders, path: string): SessionFolders {
  const p = normalizeGroupPath(path);
  const out: SessionFolders = {};
  let changed = false;
  for (const [key, meta] of Object.entries(folders)) {
    if (isInGroupPath(key, p)) changed = true;
    else out[key] = meta;
  }
  return changed ? out : folders;
}

/** Sibling folders in this order (their saved positions). */
export function reorderFolders(folders: SessionFolders, paths: string[]): SessionFolders {
  let out = folders;
  [...new Set(paths.map(normalizeGroupPath).filter(Boolean))].forEach((path, i) => {
    out = withMeta(out, path, { order: i });
  });
  return out;
}

/**
 * Sibling folder paths after dropping folder `path` before or after `target`: `siblings` is
 * the target's level as shown, the moved folder ends up as a child of the target's parent.
 */
export function siblingsAfterDrop(siblings: string[], path: string, target: string, after: boolean): string[] {
  const moved = [parentGroup(target), groupName(path)].filter(Boolean).join(">");
  const list = siblings.filter((p) => p !== path && p !== moved);
  const at = list.indexOf(target);
  if (at < 0) return [...list, moved];
  list.splice(at + (after ? 1 : 0), 0, moved);
  return list;
}

/**
 * The sessions after dragging session `id` into `group`: before or after `anchor` (a session
 * shown in the same list), else at the end of that group. The same array when nothing changes.
 */
export function moveSession<T extends Pick<SessionConfig, "id" | "group">>(
  sessions: T[],
  id: string,
  group: string,
  anchor?: { id: string; after: boolean }
): T[] {
  const from = sessions.findIndex((s) => s.id === id);
  if (from < 0) return sessions;
  const original = sessions[from];
  const moved = original.group === group ? original : { ...original, group };
  const list = sessions.filter((_, i) => i !== from);
  let at = anchor && anchor.id !== id ? list.findIndex((s) => s.id === anchor.id) : -1;
  if (at >= 0) {
    at += anchor!.after ? 1 : 0;
  } else if (moved === original) {
    // Already in the group and no place given.
    return sessions;
  } else {
    // End of the group: after its last session, or the end of the list.
    const target = normalizeGroupPath(group);
    const last = list.reduce((found, s, i) => (normalizeGroupPath(s.group) === target ? i : found), -1);
    at = last >= 0 ? last + 1 : list.length;
  }
  list.splice(at, 0, moved);
  return moved === original && list.every((s, i) => s === sessions[i]) ? sessions : list;
}
