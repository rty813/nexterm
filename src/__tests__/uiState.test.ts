import { describe, expect, it } from "vitest";
import { UI_DEFAULTS, clampMonitorWidth, clampPanelWidth, mergeUiState, normalizeMonitorInterval } from "../hooks/usePersistentUiState";

describe("mergeUiState", () => {
  it("restores side panels left open", () => {
    const next = mergeUiState(UI_DEFAULTS, { senderOpen: true, filesOpen: true, monitorOpen: false });
    expect(next.senderOpen).toBe(true);
    expect(next.filesOpen).toBe(true);
    expect(next.monitorOpen).toBe(false);
    expect(next.historyOpen).toBe(false);
  });

  it("restores Agent panel view and width while accepting older saved UI", () => {
    const next = mergeUiState(UI_DEFAULTS, {agentOpen:true, agentTasks:false, panelWidths:{agent:410}});
    expect(next.agentOpen).toBe(true);
    expect(next.agentTasks).toBe(false);
    expect(next.panelWidths.agent).toBe(410);
    expect(clampPanelWidth("agent", 100)).toBe(260);
    expect(clampPanelWidth("agent", 2000)).toBe(640);
    expect(mergeUiState(UI_DEFAULTS, {}).agentTasks).toBe(false);
    expect(mergeUiState(UI_DEFAULTS, {agentTasks:true}).agentTasks).toBe(true);
  });

  it("keeps defaults for files written before panels were saved", () => {
    expect(mergeUiState(UI_DEFAULTS, { sidebarOpen: false, sidebarWidth: 300 })).toEqual({
      ...UI_DEFAULTS,
      sidebarOpen: false,
      sidebarWidth: 300,
    });
  });

  it("ignores malformed values and clamps the sidebar width", () => {
    const next = mergeUiState(UI_DEFAULTS, { senderOpen: "yes", tmuxOpen: 1, sidebarWidth: 9999, other: true });
    expect(next.senderOpen).toBe(false);
    expect(next.tmuxOpen).toBe(false);
    expect(next.sidebarWidth).toBe(480);
    expect("other" in next).toBe(false);
    expect(mergeUiState(UI_DEFAULTS, null)).toBe(UI_DEFAULTS);
  });

  it("restores the quick bar row count within limits", () => {
    expect(mergeUiState(UI_DEFAULTS, { quickBarRows: 3 }).quickBarRows).toBe(3);
    expect(mergeUiState(UI_DEFAULTS, { quickBarRows: 50 }).quickBarRows).toBe(8);
    expect(mergeUiState(UI_DEFAULTS, { quickBarRows: "2" }).quickBarRows).toBe(1);
  });

  it("restores the monitor panel width within limits", () => {
    expect(mergeUiState(UI_DEFAULTS, { monitorWidth: 420 }).monitorWidth).toBe(420);
    expect(mergeUiState(UI_DEFAULTS, { monitorWidth: 9999 }).monitorWidth).toBe(640);
    expect(mergeUiState(UI_DEFAULTS, { monitorWidth: 40 }).monitorWidth).toBe(260);
    expect(mergeUiState(UI_DEFAULTS, {}).monitorWidth).toBe(330);
    expect(clampMonitorWidth("nope")).toBe(330);
    expect(clampMonitorWidth(-1)).toBe(330);
  });

  it("keeps a valid monitor refresh interval and falls back to 3s otherwise", () => {
    expect(UI_DEFAULTS.monitorIntervalMs).toBe(3000);
    expect(mergeUiState(UI_DEFAULTS, { monitorIntervalMs: 5000 }).monitorIntervalMs).toBe(5000);
    expect(mergeUiState(UI_DEFAULTS, { monitorIntervalMs: 0 }).monitorIntervalMs).toBe(0);
    expect(mergeUiState(UI_DEFAULTS, { monitorIntervalMs: 1234 }).monitorIntervalMs).toBe(3000);
    expect(normalizeMonitorInterval("x")).toBe(3000);
    expect(clampMonitorWidth(400.6)).toBe(401);
  });

  it("restores docked panel widths per panel within each panel's limits", () => {
    expect(UI_DEFAULTS.panelWidths).toEqual({});
    const merged = mergeUiState(UI_DEFAULTS, { panelWidths: { sftp: 520, sender: 9999, tmux: 10, mirror: "x", bogus: 400 } });
    expect(merged.panelWidths).toEqual({ sftp: 520, sender: 720, tmux: 260 });
    expect(mergeUiState(UI_DEFAULTS, { panelWidths: "nope" }).panelWidths).toEqual({});
    expect(clampPanelWidth("sftp", Number.NaN)).toBe(400);
    expect(clampPanelWidth("mirror", 1000)).toBe(900);
    expect(clampPanelWidth("history", 300.4)).toBe(300);
  });
});
