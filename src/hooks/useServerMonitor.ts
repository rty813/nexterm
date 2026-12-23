import { createContext, useCallback, useContext, useEffect, useLayoutEffect, useRef, useState } from "react";
import { monitorDelay, readMonitor, stopMonitor, subscribeServerMonitor, type MonitorState } from "../services/serverMonitor";

/** A hidden dock keeps its subviews mounted without keeping their host requests active. */
export const MonitorVisible = createContext(true);

/** Preserve controls during a quick dock switch. After that, unmount the data
 * view so React also releases the previous render's parsed rows and DOM. */
export function useRetainedMonitorView(visible: boolean) {
  const [retained, setRetained] = useState(visible);
  useEffect(() => {
    if (visible) {
      setRetained(true);
      return;
    }
    const timer = window.setTimeout(() => setRetained(false), 15_000);
    return () => window.clearTimeout(timer);
  }, [visible]);
  return visible || retained;
}

export function useMonitorSnapshot<T>(
  pane: string,
  load: () => Promise<T>,
  intervalMs: number,
  { enabled = true, canPoll, revision = 0 }: {
    enabled?: boolean;
    canPoll?: (value: T) => boolean;
    revision?: number;
  } = {}
) {
  const visible = useContext(MonitorVisible);
  const [value, setValue] = useState<T | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const options = useRef({ load, intervalMs, canPoll });
  options.current = { load, intervalMs, canPoll };
  const controls = useRef<{ run: (silent: boolean) => Promise<void>; schedule: () => void; suspend: () => void } | null>(null);
  const previousInterval = useRef(intervalMs);
  const refresh = useCallback(async (silent = false) => { await controls.current?.run(silent); }, [pane]);

  // Keep the controls mounted across host switches, but never render one
  // host's rows as actionable targets on another host.
  useLayoutEffect(() => {
    setValue(null);
    setError("");
  }, [pane]);

  useEffect(() => {
    if (!visible || !enabled) return;
    let timer: number | undefined;
    let failures = 0;
    let running = false;
    let hasReader = false;
    // Each completed command needs a fresh read, including while paused.
    // If hidden, visibilitychange will satisfy it when the window returns.
    let loaded = false;
    let poll = true;
    let generation = 0;
    const schedule = () => {
      window.clearTimeout(timer);
      const delay = monitorDelay(options.current.intervalMs, failures);
      if (delay && poll && !running && !document.hidden) timer = window.setTimeout(() => void run(true), delay);
    };
    const run = async (silent: boolean) => {
      if (running || document.hidden) return;
      running = true;
      const mine = generation;
      const active = () => mine === generation;
      window.clearTimeout(timer);
      if (!silent) setLoading(true);
      try {
        hasReader = true;
        const data = await readMonitor(pane, false, active, options.current.load);
        if (!active() || data === undefined) return;
        failures = 0;
        loaded = true;
        poll = options.current.canPoll?.(data) ?? true;
        setValue(data);
        setError("");
      } catch (e) {
        if (active()) {
          hasReader = false;
          failures++;
          setError(String(e));
        }
      } finally {
        if (active()) {
          running = false;
          setLoading(false);
          schedule();
        }
      }
    };
    const suspend = () => {
      generation++;
      window.clearTimeout(timer);
      if (hasReader) {
        hasReader = false;
        stopMonitor(pane, false);
      }
      running = false;
      // A cancelled generation skips finally, and manual-only views may
      // have no further request when the document becomes visible again.
      setLoading(false);
    };
    const visibility = () => {
      if (document.hidden) suspend();
      else if ((options.current.intervalMs > 0 && poll) || !loaded) void run(false);
    };
    controls.current = { run, schedule, suspend };
    document.addEventListener("visibilitychange", visibility);
    void run(false);
    return () => {
      suspend();
      controls.current = null;
      document.removeEventListener("visibilitychange", visibility);
    };
  }, [pane, visible, enabled, revision]);
  useEffect(() => {
    if (previousInterval.current > 0 && intervalMs === 0 && value !== null) {
      controls.current?.suspend();
    } else {
      controls.current?.schedule();
    }
    previousInterval.current = intervalMs;
  }, [intervalMs]);

  return { value, loading, error, refresh };
}

/** Pause this subscriber independently of background alerts. Keep the last sample of the same host. */
export function useServerMonitor(paneId: string | null, visible = true): MonitorState | null {
  const [sample, setSample] = useState<{ paneId: string; state: MonitorState } | null>(null);
  useEffect(() => {
    if (!paneId) {
      setSample(null);
      return;
    }
    if (!visible) return;
    return subscribeServerMonitor(paneId, (state) => {
      setSample((prev) => {
        if (state.status === "loading" && prev?.paneId === paneId && prev.state.status === "ok") {
          return { paneId, state: { ...prev.state, stale: true } };
        }
        return { paneId, state };
      });
    });
  }, [paneId, visible]);
  return sample?.paneId === paneId ? sample.state : null;
}
