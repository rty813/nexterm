import type { NodeDesktopMonitors } from "../services/backend";

/** Windows numbers displays independently of their physical order. Keep
 * that number even after a display is unplugged or moved left of the origin. */
export function acceptNodeMonitors(
  paneId: string,
  current: NodeDesktopMonitors | null,
  next: NodeDesktopMonitors,
): NodeDesktopMonitors | null {
  if (next.instanceId !== paneId || !Number.isSafeInteger(next.revision) || next.revision <= (current?.revision ?? 0)
      || !Array.isArray(next.monitors) || !next.monitors.length) return current;
  const ids = new Set<number>();
  for (const m of next.monitors) {
    if (!m || ![m.id, m.x, m.y, m.width, m.height].every(Number.isSafeInteger)
        || m.id <= 0 || ids.has(m.id) || m.width <= 0 || m.height <= 0) return current;
    ids.add(m.id);
  }
  if (next.selected !== 0 && !ids.has(next.selected)) return current;
  return { ...next, monitors: [...next.monitors].sort((a, b) => a.x - b.x || a.y - b.y || a.id - b.id) };
}

export function canSelectMonitor(
  current: NodeDesktopMonitors | null,
  revision: number,
  id: number,
  blocked: boolean,
): boolean {
  return !blocked && current !== null && current.revision === revision && current.monitors.length > 1
    && id !== current.selected && (id === 0 || current.monitors.some((m) => id === m.id));
}

/** Quick Connect creates a fresh session ID each time. Saved profiles, on
 * the other hand, may intentionally open different displays on one device. */
export function monitorPreferenceKey(session: { node?: string | null; group?: string; id: string }): string | null {
  if (!session.node) return null;
  return "nexterm.desktop.monitor." + JSON.stringify([session.node, session.group === "Quick Connect" ? null : session.id]);
}

export function storedMonitor(value: string | null): number | null {
  if (!value || !/^(0|[1-9][0-9]{0,9})$/.test(value)) return null;
  const id = Number(value);
  return id <= 0xffff_ffff ? id : null;
}

export function preferredMonitor(value: string | null, layout: NodeDesktopMonitors): number | null {
  const id = storedMonitor(value);
  if (id === null || layout.monitors.length < 2) return null;
  if (id === 0 || layout.monitors.some((monitor) => monitor.id === id)) return id;
  return layout.monitors.find((monitor) => monitor.primary)?.id ?? null;
}

/** Physical desktop pixels represented by a monitor layout. Quality scaling
 * changes the transmitted canvas dimensions, while Actual size remains tied
 * to the selected Windows monitor or virtual-desktop bounds. */
export function nodeDesktopSourceSize(
  layout: NodeDesktopMonitors | null,
  selected = layout?.selected,
): { width: number; height: number } | null {
  if (!layout || selected === undefined) return null;
  if (selected !== 0) {
    const monitor = layout.monitors.find((item) => item.id === selected);
    return monitor ? { width: monitor.width, height: monitor.height } : null;
  }
  if (!layout.monitors.length) return null;
  const left = Math.min(...layout.monitors.map((monitor) => monitor.x));
  const top = Math.min(...layout.monitors.map((monitor) => monitor.y));
  const right = Math.max(...layout.monitors.map((monitor) => monitor.x + monitor.width));
  const bottom = Math.max(...layout.monitors.map((monitor) => monitor.y + monitor.height));
  return right > left && bottom > top ? { width: right - left, height: bottom - top } : null;
}
