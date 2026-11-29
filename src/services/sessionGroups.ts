import { backend } from "./backend";
import type { GroupTargets } from "../utils/sessionTree";

/**
 * Rewrite the group targets of every OneKey after a group was renamed, moved, dissolved or
 * deleted (`update` returns null to leave a target alone). Secrets are left out, so the
 * backend keeps the saved ones. Returns how many OneKeys changed.
 */
export async function updateOnekeyTargets(update: (targets: GroupTargets) => GroupTargets | null): Promise<number> {
  const list = await backend.listCredentials();
  let changed = 0;
  for (const c of list) {
    if (!c.onekey || !c.appliesTo) continue;
    const appliesTo = update(c.appliesTo);
    if (!appliesTo) continue;
    await backend.saveCredential({
      id: c.id,
      name: c.name,
      username: c.username,
      authType: c.authType,
      privateKeyPath: c.privateKeyPath ?? undefined,
      login: c.login,
      onekey: c.onekey,
      expect: c.expect,
      appliesTo,
    });
    changed += 1;
  }
  return changed;
}
