import { describe, expect, it } from "vitest";
import { extOf, fileKind, typeLabel } from "../utils/fileTypes";

describe("explorer file types", () => {
  it("picks an icon kind by name", () => {
    expect(fileKind("logs", true)).toBe("folder");
    expect(fileKind("photo.JPG", false)).toBe("image");
    expect(fileKind("backup.tar.gz", false)).toBe("archive");
    expect(fileKind("main.rs", false)).toBe("code");
    expect(fileKind("Dockerfile", false)).toBe("code");
    expect(fileKind("id_ed25519", false)).toBe("key");
    expect(fileKind(".bashrc", false)).toBe("config");
    expect(fileKind("noext", false)).toBe("file");
  });

  it("labels the Type column", () => {
    expect(extOf(".hidden")).toBe("");
    expect(typeLabel("a.txt", false, false)).toEqual({ key: null, ext: "TXT" });
    expect(typeLabel("dir", true, false).key).toBe("folder");
    expect(typeLabel("ln", true, true).key).toBe("link");
    expect(typeLabel("README", false, false).key).toBe("file");
  });
});
