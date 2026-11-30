import { describe, expect, it } from "vitest";
import { formatEnvText, parseEnvText } from "../utils/sessionEnv";

describe("session environment variables", () => {
  it("parses NAME=value lines", () => {
    const text = "# comment\nAPP_ENV=prod\n\n  JAVA_OPTS=-Xmx1g -Dx=y\nEMPTY=\nAPP_ENV=dev\r\n";
    expect(parseEnvText(text)).toEqual({
      vars: [
        { name: "JAVA_OPTS", value: "-Xmx1g -Dx=y" },
        { name: "EMPTY", value: "" },
        { name: "APP_ENV", value: "dev" },
      ],
      invalid: [],
    });
  });

  it("reports lines the shells would reject", () => {
    expect(parseEnvText("NOEQUALS\n1BAD=x\nBAD-NAME=x\nOK=1\n=x").invalid).toEqual([1, 2, 3, 5]);
  });

  it("round-trips through the form text", () => {
    const vars = [{ name: "A", value: "it's $HOME" }, { name: "B", value: "" }];
    expect(parseEnvText(formatEnvText(vars)).vars).toEqual(vars);
    expect(formatEnvText(undefined)).toBe("");
  });
});
