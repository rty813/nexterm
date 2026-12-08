import { describe, expect, it } from "vitest";
import { browserCaps, DEFAULT_FILES, filesDefaultPort, filesHostKey, filesTargetSummary, parseFilesUrl } from "../utils/filesSession";
import { connReason } from "../utils/dbConnError";
import { isTerminalSession } from "../types/domain";
import { credentialsFor } from "../utils/credentials";
import type { CredentialSummary } from "../types/domain";

const files = (patch: Partial<typeof DEFAULT_FILES>) => ({ ...DEFAULT_FILES, ...patch });

describe("file sessions", () => {
  it("default ports", () => {
    expect(filesDefaultPort(files({ backend: "sftp" }))).toBe(22);
    expect(filesDefaultPort(files({ backend: "ftp" }))).toBe(21);
    expect(filesDefaultPort(files({ backend: "ftps", ftpsMode: "implicit" }))).toBe(990);
    expect(filesDefaultPort(files({ backend: "ftps", ftpsMode: "explicit" }))).toBe(21);
    expect(filesDefaultPort(files({ backend: "webdav", https: false }))).toBe(80);
    expect(filesDefaultPort(files({ backend: "s3", https: true }))).toBe(443);
  });

  it("summaries and host keys", () => {
    expect(filesTargetSummary({ host: "h", port: 2121, username: "u", files: files({ backend: "ftp" }) })).toBe("FTP u@h:2121");
    expect(filesTargetSummary({ host: "", port: 443, username: "AK", files: files({ backend: "s3", bucket: "b", region: "eu-west-1" }) })).toBe(
      "S3 b @ s3.eu-west-1.amazonaws.com"
    );
    expect(filesHostKey({ host: "H", port: 22, username: "u", files: files({ backend: "scp" }) })).toBe("u@h:22");
    expect(filesHostKey({ host: "dav", port: 443, username: "u", files: files({ backend: "webdav", basePath: "/d/" }) })).toBe("webdav://u@dav:443/d/");
  });

  it("parses addresses typed into the host box", () => {
    expect(parseFilesUrl("ftp://bob@example.com:2121/pub")).toEqual({ backend: "ftp", host: "example.com", port: 2121, username: "bob", patch: { path: "/pub" } });
    expect(parseFilesUrl("ftps://h:990")?.patch.ftpsMode).toBe("implicit");
    expect(parseFilesUrl("https://dav.example.com/remote.php/dav/")).toMatchObject({ backend: "webdav", host: "dav.example.com", patch: { https: true, basePath: "/remote.php/dav/" } });
    expect(parseFilesUrl("s3://bucket/logs")).toMatchObject({ backend: "s3", host: "", patch: { bucket: "bucket", path: "/logs" } });
    expect(parseFilesUrl("example.com")).toBeNull();
  });

  it("browser capabilities per backend", () => {
    expect(browserCaps("s3")).toMatchObject({ chmod: false, renameCopies: true });
    expect(browserCaps("webdav").chmod).toBe(false);
    expect(browserCaps("sftp")).toMatchObject({ chmod: true, symlink: true });
    expect(browserCaps("scp").editLocal).toBe(false);
  });

  it("file panes are not terminals", () => {
    expect(isTerminalSession({ protocol: "files" })).toBe(false);
  });

  it("only SSH logins take private key credentials", () => {
    const list = [
      { id: "k", name: "k", authType: "privatekey" },
      { id: "p", name: "p", authType: "password" },
    ] as CredentialSummary[];
    expect(credentialsFor("files", list).map((c) => c.id)).toEqual(["p"]);
  });

  it("recognises login failures from the file backends", () => {
    expect(connReason("登录失败（用户名或密码错误）: 530 Login incorrect.")).toBe("auth");
    expect(connReason("无法列出 /: 用户名或密码错误 (HTTP 401)")).toBe("auth");
    expect(connReason("用户 'root' 身份验证失败：密码错误")).toBe("auth");
    expect(connReason("<Code>InvalidAccessKeyId</Code>")).toBe("auth");
  });
});
