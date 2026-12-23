import { useEffect, useState } from "react";
import type { ProxyProfileSummary } from "../types/domain";
import { backend } from "./backend";

/** Read only the summaries. A later edit or sync supersedes a pending read. */
export function useProxyProfiles(enabled = true) {
  const [state, setState] = useState<{ list: ProxyProfileSummary[]; loaded: boolean; error: string }>({
    list: [], loaded: false, error: "",
  });
  useEffect(() => {
    if (!enabled) return;
    let generation = 0;
    const load = async () => {
      const latest = ++generation;
      try {
        const list = await backend.listProxyProfiles();
        if (latest === generation) setState({ list, loaded: true, error: "" });
      } catch (reason) {
        if (latest === generation) setState({ list: [], loaded: true, error: String(reason) });
      }
    };
    const changed = backend.onProxyProfilesChanged(load);
    const sessionsChanged = backend.onSessionsChanged(load);
    const applied = backend.onConfigApplied((categories) => {
      if (categories.includes("sessions")) void load();
    });
    void load();
    return () => {
      generation++;
      void changed.then((f) => f());
      void sessionsChanged.then((f) => f());
      void applied.then((f) => f());
    };
  }, [enabled]);
  return state;
}
