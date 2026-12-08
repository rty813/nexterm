import { describe, expect, it } from "vitest";
import { categoryOf, currentKindKey, kindKey, kindsOf, SESSION_CATEGORIES } from "../utils/sessionKinds";

describe("new-session categories", () => {
  it("puts every protocol in one category", () => {
    expect(categoryOf("ssh")).toBe("terminal");
    expect(categoryOf("powershell")).toBe("terminal");
    expect(categoryOf("adb")).toBe("terminal");
    expect(categoryOf("rdp")).toBe("desktop");
    expect(categoryOf("database")).toBe("database");
    expect(categoryOf("files")).toBe("files");
  });

  it("lists engines and file protocols as their own kinds", () => {
    expect(kindsOf("database").map(kindKey)).toContain("database:mongodb");
    expect(kindsOf("files").map(kindKey)).toEqual(["files:sftp", "files:scp", "files:ftp", "files:ftps", "files:webdav", "files:s3"]);
    for (const c of SESSION_CATEGORIES) for (const k of kindsOf(c)) expect(categoryOf(k.protocol)).toBe(c);
  });

  it("marks the selected tile", () => {
    expect(currentKindKey("database", "redis", "sftp")).toBe("database:redis");
    expect(currentKindKey("files", "mysql", "webdav")).toBe("files:webdav");
    expect(currentKindKey("telnet", "mysql", "sftp")).toBe("telnet");
  });
});
