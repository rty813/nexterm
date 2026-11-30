import type { EnvVar } from "../types/domain";

/** Names bash, zsh and fish accept for a variable (the backend skips any other). */
const NAME = /^[A-Za-z_][A-Za-z0-9_]*$/;

export interface ParsedEnv {
  vars: EnvVar[];
  /** 1-based numbers of the lines that are not `NAME=value` with a valid name. */
  invalid: number[];
}

/**
 * The session form's text: one `NAME=value` per line, blank lines and `#` comments
 * ignored. The value is everything after the first `=`, kept as typed (spaces included);
 * a later line for the same name replaces the earlier one.
 */
export function parseEnvText(text: string): ParsedEnv {
  const byName = new Map<string, EnvVar>();
  const invalid: number[] = [];
  text.split(/\r?\n/).forEach((line, i) => {
    if (!line.trim() || line.trimStart().startsWith("#")) return;
    const eq = line.indexOf("=");
    const name = (eq < 0 ? line : line.slice(0, eq)).trim();
    if (eq < 0 || !NAME.test(name)) {
      invalid.push(i + 1);
      return;
    }
    byName.delete(name);
    byName.set(name, { name, value: line.slice(eq + 1) });
  });
  return { vars: [...byName.values()], invalid };
}

export function formatEnvText(vars: EnvVar[] | undefined): string {
  return (vars ?? []).map((v) => `${v.name}=${v.value}`).join("\n");
}
