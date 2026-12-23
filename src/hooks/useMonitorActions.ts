import { createContext, useContext, useEffect, useMemo, useState, useSyncExternalStore } from "react";
import i18n from "../i18n";

type View = "processes" | "ports" | "services" | "docker" | "compose";
type DockerTab = "containers" | "images" | "networks" | "volumes" | "compose";
type Note = { text: string; error: boolean };
type Status = { unit: string; text: string };
type ActionState = { target: string | null; note: Note | null; revision: number };
const idle: ActionState = { target: null, note: null, revision: 0 };

// Keep the command label and the last lines of a verbose Docker/Compose log.
function boundedText(text: string) {
  if (text.length <= 16_384) return text;
  return text.slice(0, 512) + "\n…\n" + text.slice(-15_869);
}

/** Only command state survives a view unmount. Never retain a list, DOM node,
 * or refresh callback here. Old completions update their original pane. */
class MonitorActions {
  private listeners = new Set<() => void>();
  private state = {
    actions: {} as Partial<Record<View, ActionState>>,
    dockerTab: "containers" as DockerTab,
    serviceStatus: null as Status | null,
  };

  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };
  snapshot = () => this.state;

  private update(patch: Partial<typeof this.state>) {
    this.state = { ...this.state, ...patch };
    for (const listener of this.listeners) listener();
  }

  private change(view: View, patch: Partial<ActionState>) {
    const actions = this.state.actions;
    this.update({ actions: { ...actions, [view]: { ...(actions[view] ?? idle), ...patch } } });
  }

  // Check synchronously, including commands from menus opened before the rerender.
  begin(view: View, target = "") {
    if (this.state.actions[view]?.target != null) {
      this.note(view, { text: i18n.t("monitor.actionBusy"), error: true });
      return false;
    }
    this.change(view, { target, note: null });
    return true;
  }
  // Invalidate the current view, even if the initiating component is gone.
  // A list reload must not keep the operation buttons locked.
  finish(view: View, reload: boolean) {
    const revision = this.state.actions[view]?.revision ?? 0;
    this.change(view, { target: null, revision: reload ? revision + 1 : revision });
  }
  note(view: View, note: Note | null) {
    this.change(view, { note: note && { ...note, text: boundedText(note.text) } });
  }
  setDockerTab = (dockerTab: DockerTab) => this.update({ dockerTab });
  setServiceStatus = (status: Status | null) => this.update({
    serviceStatus: status && { ...status, text: boundedText(status.text) },
  });
}

export const MonitorActionContext = createContext<MonitorActions | null>(null);

export function usePaneActions(targets: { paneId: string }[], pane?: string) {
  const [stores] = useState(() => new Map<string, MonitorActions>());
  const store = useMemo(() => pane ? stores.get(pane) ?? new MonitorActions() : null, [stores, pane]);
  useEffect(() => {
    if (pane && store) stores.set(pane, store);
    const active = new Set(targets.map(t => t.paneId));
    for (const id of stores.keys()) {
      if (!active.has(id)) stores.delete(id);
    }
  }, [stores, targets, pane, store]);
  return store;
}

export function useMonitorAction(view: View) {
  const store = useContext(MonitorActionContext);
  if (!store) throw new Error("Missing monitor action provider");
  const state = useSyncExternalStore(store.subscribe, store.snapshot, store.snapshot);
  const { target, note, revision } = state.actions[view] ?? idle;
  const commands = useMemo(() => ({
    begin: (name?: string) => store.begin(view, name),
    finish: (reload = true) => store.finish(view, reload),
    setNote: (value: Note | null) => store.note(view, value),
  }), [store, view]);
  return {
    busy: target !== null, target, note, revision, ...commands,
    subTab: state.dockerTab, setSubTab: store.setDockerTab,
    statusText: state.serviceStatus, setStatusText: store.setServiceStatus,
  };
}
