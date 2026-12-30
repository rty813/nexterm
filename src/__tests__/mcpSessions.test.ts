import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { AiSessionDialog } from "../components/AiSessionDialog";
import i18n from "../i18n";
import { mcpSessionResources } from "../i18n.mcpSessions";
import type { AiSessionRequest } from "../types/domain";
import rustSource from "../../src-tauri/src/mcp_sessions.rs?raw";

const render = (request: Partial<AiSessionRequest>) =>
  renderToStaticMarkup(
    createElement(AiSessionDialog, {
      request: { requestId: "r", client: "Codex", reason: "because", action: "update", name: "web", target: "root@h:22", rows: [], warnings: [], ...request },
      more: 0,
      onAnswer: () => {},
    })
  );

describe("MCP session changes", () => {
  it("names every field and warning the backend sends", () => {
    const rust = rustSource.split("#[cfg(test)]")[0];
    const fields = [...rust.matchAll(/\bput\("(\w+)"/g)].map((m) => m[1]).filter((f) => !f.startsWith("has"));
    const warnings = [...rust.matchAll(/(?:warning\(|kind: )"(\w+)"/g)].map((m) => m[1]);
    expect(fields.length).toBeGreaterThan(20);
    expect(new Set(warnings).size).toBe(4);
    for (const lng of ["zh-CN", "en-US"] as const) {
      const { field, warning } = mcpSessionResources[lng].ai.session;
      expect(fields.filter((f) => !(f in field))).toEqual([]);
      expect(warnings.filter((w) => !(w in warning))).toEqual([]);
    }
  });

  it("shows old and new values, and what was not set", async () => {
    await i18n.changeLanguage("zh-CN");
    const html = render({
      rows: [
        { field: "host", before: "10.0.0.1", after: "10.0.0.2" },
        { field: "auth", before: "password", after: "private_key" },
        { field: "group", before: null, after: "生产" },
      ],
      warnings: [{ kind: "loginFollows" }],
    });
    expect(html).toContain("<del>10.0.0.1</del>");
    expect(html).toContain("<ins>10.0.0.2</ins>");
    expect(html).toContain("<ins>私钥</ins>");
    expect(html).toContain("<i>未设置</i>");
    expect(html).toContain("今后会用于新的地址");
    expect(html).toContain("btn-primary");
  });

  it("deletes with a danger button and lists the sessions losing their route", async () => {
    await i18n.changeLanguage("en-US");
    const html = render({ action: "delete", rows: [{ field: "host", before: "h", after: null }], warnings: [{ kind: "referrers", sessions: ["a", "b"] }] });
    expect(html).toContain("btn-danger");
    expect(html).toContain("<td>h</td>");
    expect(html).toContain("a, b");
    await i18n.changeLanguage("zh-CN");
  });
});
