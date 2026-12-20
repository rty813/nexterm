import { describe, expect, it } from "vitest";
import { fileName, savePath } from "../utils/dbFile";

describe("SQL editor file save", () => {
  it("reuses the open file's path instead of asking again", async () => {
    let asked = 0;
    const pick = async () => {
      asked++;
      return "D:\\other.sql";
    };
    expect(await savePath("C:\\work\\query.sql", pick)).toBe("C:\\work\\query.sql");
    expect(asked).toBe(0);
  });

  it("asks for a path only when the file is not saved yet", async () => {
    const picked = await savePath(null, async () => "C:\\work\\new.sql");
    expect(picked).toBe("C:\\work\\new.sql");
    expect(await savePath("", async () => "C:\\work\\new.sql")).toBe("C:\\work\\new.sql");
  });

  it("stays unsaved when the dialog is cancelled", async () => {
    expect(await savePath(null, async () => null)).toBeNull();
  });

  it("names the file from a Windows or POSIX path", () => {
    expect(fileName("C:\\work\\query.sql")).toBe("query.sql");
    expect(fileName("/home/me/query.sql")).toBe("query.sql");
    expect(fileName("query.sql")).toBe("query.sql");
  });
});
