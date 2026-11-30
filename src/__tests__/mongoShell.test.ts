import { describe, expect, it } from "vitest";
import { ShellError, collectionRef, planStatement, shellValue, splitShell, statementAt } from "../utils/mongoShell";

const texts = (src: string) => splitShell(src).map((r) => src.slice(r.start, r.end));

describe("mongosh statements", () => {
  it("splits at semicolons and line ends, keeping chained calls together", () => {
    const src = `// users\nuse shop\ndb.users.find({ a: 1 })\n  .sort({ b: -1 })\n  .limit(5);db.users.countDocuments()\n\n/* done */`;
    expect(texts(src)).toEqual(["use shop", "db.users.find({ a: 1 })\n  .sort({ b: -1 })\n  .limit(5)", "db.users.countDocuments()"]);
  });

  it("keeps brackets, strings and regexes spanning what looks like an end", () => {
    const src = `db.a.insertOne({\n  s: "x;y",\n  r: /a;b/i\n})\ndb.b.find()`;
    expect(texts(src)).toEqual([`db.a.insertOne({\n  s: "x;y",\n  r: /a;b/i\n})`, "db.b.find()"]);
  });

  it("finds the statement under the cursor", () => {
    const src = "db.a.find()\ndb.b.find()";
    const ranges = splitShell(src);
    expect(statementAt(ranges, 14)).toEqual(ranges[1]);
    expect(statementAt(ranges, 0)).toEqual(ranges[0]);
  });
});

describe("shell values", () => {
  it("reads JavaScript literals as Extended JSON, keys in order", () => {
    expect(shellValue(`{ b: 1, a: 'x', "c d": [true, null, -2.5], $gt: .5 }`)).toBe(`{"b": 1, "a": "x", "c d": [true, null, -2.5], "$gt": 0.5}`);
    expect(JSON.parse(shellValue(`{ z: 1, a: 2, }`))).toEqual({ z: 1, a: 2 });
  });

  it("reads the shell's helpers", () => {
    expect(shellValue(`ObjectId("5F1D7C9E8B3A2C1D0E4F5A6B")`)).toBe(`{"$oid": "5f1d7c9e8b3a2c1d0e4f5a6b"}`);
    expect(shellValue(`ISODate("2024-01-02T03:04:05Z")`)).toBe(`{"$date": {"$numberLong": "1704164645000"}}`);
    expect(shellValue(`new Date("2024-01-02T03:04:05Z")`)).toBe(`{"$date": {"$numberLong": "1704164645000"}}`);
    expect(shellValue(`NumberLong("9007199254740993")`)).toBe(`{"$numberLong": "9007199254740993"}`);
    expect(shellValue(`NumberDecimal("1.10")`)).toBe(`{"$numberDecimal": "1.10"}`);
    expect(shellValue(`/^ab\\/c/ig`)).toBe(`{"$regularExpression": {"pattern": "^ab\\\\/c", "options": "i"}}`);
    expect(JSON.parse(shellValue("ObjectId()")).$oid).toMatch(/^[0-9a-f]{24}$/);
  });

  it("says what is wrong", () => {
    expect(() => shellValue(`ObjectId("xyz")`)).toThrow(ShellError);
    expect(() => shellValue(`{ a: foo }`)).toThrow(/unknownName/);
    expect(() => shellValue(`{ a: "x }`)).toThrow(/unclosedString/);
  });
});

describe("statements as plans", () => {
  it("runs finds with their cursor methods", () => {
    expect(planStatement(`db.users.find({ age: { $gt: 18 } }, { name: 1 }).sort({ name: -1 }).skip(10).limit(5)`, "shop")).toEqual({
      op: "find",
      database: "shop",
      collection: "users",
      filter: `{"age": {"$gt": 18}}`,
      sort: `{"name": -1}`,
      projection: `{"name": 1}`,
      skip: 10,
      limit: 5,
      one: false,
    });
    expect(planStatement(`db.getCollection("my-logs").findOne()`, "x")).toMatchObject({ op: "find", collection: "my-logs", filter: "", limit: 1, one: true });
    expect(planStatement(`db["a.b"].find().count()`, "x")).toEqual({ op: "count", database: "x", collection: "a.b", filter: "{}" });
    expect(planStatement(`db.getSiblingDB("other").c.find()`, "x")).toMatchObject({ database: "other", collection: "c" });
  });

  it("turns writes into commands and flags the risky ones", () => {
    expect(planStatement(`db.u.updateMany({ a: 1 }, { $set: { b: 2 } }, { upsert: true })`, "d")).toEqual({
      op: "command",
      database: "d",
      command: `{"update": "u", "updates": [{"q": {"a": 1}, "u": {"$set": {"b": 2}}, "multi": true, "upsert": true}]}`,
    });
    expect(planStatement(`db.u.deleteMany({})`, "d")).toMatchObject({ risk: "deleteAll", target: "u" });
    expect(planStatement(`db.u.deleteOne({ _id: 1 })`, "d")).not.toHaveProperty("risk");
    expect(planStatement(`db.u.drop()`, "d")).toMatchObject({ command: `{"drop": "u"}`, risk: "dropCollection" });
    expect(planStatement(`db.u.insertOne({ n: 1 })`, "d")).toMatchObject({ command: `{"insert": "u", "documents": [{"n": 1}]}` });
    expect(planStatement(`db.u.createIndex({ ts: -1, dev: 1 }, { unique: true })`, "d")).toMatchObject({
      command: `{"createIndexes": "u", "indexes": [{"key": {"ts": -1, "dev": 1}, "name": "ts_-1_dev_1", "unique": true}]}`,
    });
    expect(() => planStatement(`db.u.updateOne({}, { b: 2 })`, "d")).toThrow(/updateOperators/);
  });

  it("reads db methods, show and use", () => {
    expect(planStatement("use logs", "d")).toEqual({ op: "use", database: "logs" });
    expect(planStatement("show dbs", "d")).toMatchObject({ database: "admin", pick: "databases" });
    expect(planStatement("show collections", "d")).toMatchObject({ names: true });
    expect(planStatement(`db.runCommand({ ping: 1 })`, "d")).toEqual({ op: "command", database: "d", command: `{"ping": 1}` });
    expect(planStatement(`db.adminCommand("listDatabases")`, "d")).toMatchObject({ database: "admin", command: `{"listDatabases": 1}` });
    expect(planStatement(`db.users.distinct("city", { a: 1 })`, "d")).toMatchObject({ pick: "values" });
    expect(planStatement(`db.u.aggregate([{ $match: {} }, { $count: "n" }])`, "d")).toEqual({ op: "aggregate", database: "d", collection: "u", pipeline: `[{"$match": {}}, {"$count": "n"}]` });
    expect(() => planStatement(`print(1)`, "d")).toThrow(/notDb/);
    expect(() => planStatement(`db.u.frobnicate()`, "d")).toThrow(/unknownMethod/);
  });

  it("names collections the way the shell can read them", () => {
    expect(collectionRef("users")).toBe("db.users");
    expect(collectionRef("my-logs")).toBe('db.getCollection("my-logs")');
    expect(collectionRef("stats")).toBe('db.getCollection("stats")');
  });
});

import { formatOrderBy, parseOrderBy } from "../utils/dbFilter";

describe("ORDER BY box", () => {
  it("reads and writes column lists", () => {
    expect(parseOrderBy("id DESC, `my col`, name asc")).toEqual([["id", true], ["my col", false], ["name", false]]);
    expect(parseOrderBy("ORDER BY [a b] desc")).toEqual([["a b", true]]);
    expect(parseOrderBy("")).toEqual([]);
    expect(parseOrderBy("a b c")).toBeNull();
    expect(formatOrderBy([["id", true], ["my col", false]])).toBe('id DESC, "my col"');
  });
});

import { connReason, tidyConnError, topologyAddresses } from "../utils/dbConnError";

describe("connection errors", () => {
  const mongo =
    "无法连接 MongoDB: Kind: Server selection timeout: No available servers. Topology: { Type: Single, Servers: [ { Address: 175.27.169.136:27017, Type: Unknown } ] }, labels: {}, source: None, server response: None";
  it("drops the driver's debugging tail", () => {
    expect(tidyConnError(mongo)).toBe("无法连接 MongoDB: Server selection timeout: No available servers. Topology: { Type: Single, Servers: [ { Address: 175.27.169.136:27017, Type: Unknown } ] }");
  });
  it("names the likely reason", () => {
    expect(connReason(mongo)).toBe("unreachable");
    expect(connReason("Access denied for user 'root'@'1.2.3.4' (using password: YES)")).toBe("auth");
    expect(connReason("error connecting: Connection refused (os error 10061)")).toBe("refused");
    expect(connReason("failed to lookup address information: No such host is known.")).toBe("dns");
    expect(connReason("Unknown database 'app'")).toBe("database");
    expect(connReason("something else")).toBe("other");
    expect(topologyAddresses(mongo)).toEqual(["175.27.169.136:27017"]);
  });
});
