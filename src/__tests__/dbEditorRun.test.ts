import { describe, expect, it } from "vitest";
import { changeCase, explainSql, lineRange, runText } from "../utils/dbEditorRun";

const at = (pos: number) => ({ from: pos, to: pos, head: pos });

describe("lineRange", () => {
  const doc = "select 1;\nselect 2;\n\nselect 3;";
  it("takes the line under the cursor", () => {
    expect(lineRange(doc, 12, 12)).toEqual({ start: 10, end: 19 });
    expect(doc.slice(0, 9)).toBe("select 1;");
    expect(lineRange(doc, 0, 0)).toEqual({ start: 0, end: 9 });
    expect(lineRange(doc, doc.length, doc.length)).toEqual({ start: 21, end: 30 });
  });
  it("is empty on a blank line", () => {
    expect(lineRange(doc, 20, 20)).toEqual({ start: 20, end: 20 });
  });
  it("widens a selection to whole lines", () => {
    expect(lineRange(doc, 3, 12)).toEqual({ start: 0, end: 19 });
  });
  it("does not take the line after a full-line selection", () => {
    expect(lineRange(doc, 0, 10)).toEqual({ start: 0, end: 9 });
  });
  it("drops the CR of CRLF", () => {
    const crlf = "select 1;\r\nselect 2;";
    expect(lineRange(crlf, 2, 2)).toEqual({ start: 0, end: 9 });
    expect(lineRange(crlf, 13, 13)).toEqual({ start: 11, end: 20 });
  });
});

describe("runText", () => {
  const doc = "select 1;\nselect 2; select 3;\nselect 4;";
  const ranges = [
    { start: 0, end: 9 },
    { start: 10, end: 19 },
    { start: 20, end: 29 },
    { start: 30, end: 39 },
  ];
  it("runs the statement at the cursor", () => {
    expect(runText(doc, at(22), ranges, "statement")).toEqual({ text: "select 3;", offset: 20 });
  });
  it("runs the selection as is", () => {
    expect(runText(doc, { from: 3, to: 8, head: 8 }, ranges, "statement")).toEqual({ text: "ect 1", offset: 3 });
  });
  it("runs the whole line, both statements on it", () => {
    expect(runText(doc, at(12), [], "line")).toEqual({ text: "select 2; select 3;", offset: 10 });
  });
  it("runs from the start through the statement at the cursor", () => {
    expect(runText(doc, at(12), ranges, "toCursor")).toEqual({ text: "select 1;\nselect 2;", offset: 0 });
    expect(runText(doc, at(doc.length), ranges, "toCursor").text).toBe(doc);
  });
  it("runs everything", () => {
    expect(runText(doc, at(5), ranges, "all")).toEqual({ text: doc, offset: 0 });
  });
});

describe("explainSql", () => {
  it("prefixes per engine", () => {
    expect(explainSql("mysql", "select * from t;\n")).toBe("EXPLAIN select * from t");
    expect(explainSql("postgres", "select 1")).toBe("EXPLAIN select 1");
    expect(explainSql("sqlite", "select 1;")).toBe("EXPLAIN QUERY PLAN select 1");
    expect(explainSql("clickhouse", "select 1")).toBe("EXPLAIN select 1");
  });
  it("keeps an existing EXPLAIN and skips engines without one", () => {
    expect(explainSql("mysql", "explain analyze select 1")).toBe("explain analyze select 1");
    expect(explainSql("sqlserver", "select 1")).toBeNull();
    expect(explainSql("mysql", "  ;  ")).toBeNull();
  });
});

describe("changeCase", () => {
  it("upper / lower", () => {
    expect(changeCase("Select a From t", "upper")).toBe("SELECT A FROM T");
    expect(changeCase("SELECT A", "lower")).toBe("select a");
  });
});
