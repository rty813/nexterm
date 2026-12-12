import type { Conversation } from "./agentHistory";

export type HistoryFolder = {
  key: string;
  label: string;
  path: string;
  count: number;
  children: HistoryFolder[];
  items: Conversation[];
};

type Branch = Omit<HistoryFolder, "children"> & { branches: Map<string, Branch> };

function folder(key = "", label = "", path = ""): Branch {
  return {key, label, path, count:0, items:[], branches:new Map()};
}

/** Preserve server/share boundaries, drive case folding and POSIX case sensitivity.
 * Compress common prefixes, but never collapse through a directory with sessions. */
export function historyTree(rows: Conversation[], unknown: string): HistoryFolder[] {
  const root = folder();
  for (const row of rows) {
    const raw = row.cwd || "";
    const win = /^(?:[a-z]:[\\/]|\\\\|\/\/)/i.test(raw);
    const cleaned = win ? raw.replace(/^\\\\\?\\/, "").replaceAll("\\","/") : raw;
    const parts = cleaned.split("/").filter(Boolean);
    if (!raw) parts.push(unknown);
    else if (cleaned.startsWith("//")) parts.unshift("//" + parts.splice(0,2).join("/"));
    else if (cleaned.startsWith("/")) parts.unshift("/");
    let branch = root;
    for (const part of parts) {
      const path = branch.path + (branch.path && branch.path !== "/" ? "/" : "") + part;
      const key = !raw ? "?" : win ? "win:" + path.toLowerCase() : "posix:" + path;
      let child = branch.branches.get(key);
      if (!child) {
        child = folder(key,part,path);
        branch.branches.set(key,child);
      }
      child.count++;
      branch = child;
    }
    branch.items.push(row);
  }
  function flatten(b: Branch): HistoryFolder[] {
    return [...b.branches.values()].map(start=>{
      let leaf = start;
      let label = start.label;
      while (leaf.branches.size === 1 && !leaf.items.length) {
        leaf = leaf.branches.values().next().value!;
        label += (label === "/" ? "" : "/") + leaf.label;
      }
      return {key:leaf.key,path:leaf.path,label,count:leaf.count,children:flatten(leaf),items:leaf.items};
    });
  }
  return flatten(root);
}
