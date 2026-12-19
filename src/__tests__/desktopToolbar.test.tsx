import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { DesktopViewMenu } from "../components/DesktopActions";
import { DesktopVideoControl } from "../components/DesktopVideoControl";
import { DesktopQualityField } from "../components/NodeDesktopFields";
import i18n from "../i18n";
import type { DesktopKind } from "../utils/nodeDesktop";
import type { WindowMode } from "../utils/desktopModes";

describe("remote desktop display settings", () => {
  it.each(["zh-CN", "en-US"])("keeps the same toolbar entry across protocols and view modes (%s)", async (language) => {
    const previous = i18n.language;
    await i18n.changeLanguage(language);
    try {
      const render = (kind: DesktopKind, scale: WindowMode, dynamic: boolean) => renderToStaticMarkup(
        <DesktopViewMenu pane="desk" kind={kind} visible scale={scale} dynamic={dynamic} change={vi.fn()}
          initialQuality="auto" canReconnect onRdpReconnect={vi.fn()}
          overlay={{ mode: "panel", corner: "bottomRight", expanded: false }} update={vi.fn()} />
      );
      const native = render("rdp", "dynamic", true);
      expect(native.match(/<button /g)).toHaveLength(1);
      expect(native).toContain(`aria-label="${i18n.t("nodes.desktop.viewMode")}"`);
      expect(native).toContain("lucide-monitor-cog");
      for (const kind of ["node", "vnc"] as const) {
        expect(render(kind, "fit", false)).toBe(native);
        expect(render(kind, "actual", false)).toBe(native);
      }
      expect(render("vnc", "dynamic", true)).toBe(native);
    } finally {
      await i18n.changeLanguage(previous);
    }
  });

  it.each(["zh-CN", "en-US"])("offers the same four presets with no manual limits in the session and live menus (%s)", async (language) => {
    const previous = i18n.language;
    await i18n.changeLanguage(language);
    try {
      const saved = renderToStaticMarkup(<DesktopQualityField quality="custom" onChange={vi.fn()} />);
      expect(saved.match(/<option /g)).toHaveLength(4);
      expect(saved).toMatch(/<option value="auto" selected=""/);
      expect(saved).not.toMatch(/<input|custom|desktop-limits/);
      for (const kind of ["rdp", "node", "vnc"] as const) {
        const menu = renderToStaticMarkup(
          <DesktopVideoControl kind={kind} quality={{ active: "quality", pending: null, apply: vi.fn() }}
            canReconnect onRdpReconnect={vi.fn()} />
        );
        expect(menu.match(/<button /g)).toHaveLength(4);
        expect(menu.match(/aria-pressed="true"/g)).toHaveLength(1);
        expect(menu).not.toMatch(/<input|<select|custom|desktop-limits|desktop-quality-apply/);
        for (const preset of ["auto", "speed", "quality", "text"]) {
          const label = i18n.t("nodes.desktop.mode." + preset);
          expect(saved).toContain(label);
          expect(menu).toContain(label);
        }
      }
    } finally {
      await i18n.changeLanguage(previous);
    }
  });

  it("disables only the RDP preset group when reconnect is unavailable", () => {
    const render = (kind: DesktopKind) => renderToStaticMarkup(
      <DesktopVideoControl kind={kind} quality={{ active: "auto", pending: null, apply: vi.fn() }}
        canReconnect={false} onRdpReconnect={vi.fn()} />
    );
    expect(render("rdp").match(/ disabled=/g)).toHaveLength(4);
    expect(render("node")).not.toContain(" disabled=");
    expect(render("vnc")).not.toContain(" disabled=");
  });
});
