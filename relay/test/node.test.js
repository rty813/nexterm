// Remote nodes: registration, challenge auth, join by id and join rate limit.
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { once } from "node:events";
import crypto from "node:crypto";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import WebSocket from "ws";
import { createRelay, JOIN, LEAVE, DATA, NODE_AUTH_CONTEXT } from "../server.js";

let relay;
let base;
let dataDir;

async function startRelay(opts = {}) {
  const r = createRelay({ hostToken: "tok", dataDir, ...opts });
  r.server.listen(0, "127.0.0.1");
  await once(r.server, "listening");
  return { r, base: `ws://127.0.0.1:${r.server.address().port}/ws` };
}

before(async () => {
  dataDir = await fs.mkdtemp(path.join(os.tmpdir(), "nexterm-nodes-"));
  ({ r: relay, base } = await startRelay());
});

after(async () => {
  relay.server.close();
  await fs.rm(dataDir, { recursive: true, force: true });
});

function identity() {
  const { publicKey, privateKey } = crypto.generateKeyPairSync("ed25519");
  const pub = publicKey.export({ format: "jwk" }).x;
  const sign = (nonce) =>
    crypto.sign(null, Buffer.concat([Buffer.from(NODE_AUTH_CONTEXT), Buffer.from(nonce, "base64url")]), privateKey).toString("base64url");
  return { pub, sign };
}

function open(url, headers) {
  const ws = new WebSocket(url, { headers });
  const queue = [];
  const waiters = [];
  ws.on("message", (data, isBinary) => {
    const msg = isBinary ? new Uint8Array(data) : JSON.parse(data.toString());
    const w = waiters.shift();
    if (w) w(msg);
    else queue.push(msg);
  });
  ws.on("error", () => {});
  ws.next = () => (queue.length ? Promise.resolve(queue.shift()) : new Promise((r) => waiters.push(r)));
  return ws;
}

async function upgradeStatus(url, headers) {
  const ws = new WebSocket(url, { headers });
  const [err] = await once(ws, "error");
  return Number(/Unexpected server response: (\d+)/.exec(err.message)?.[1]);
}

/** Runs the challenge; returns the socket and the relay's reply ({t:"ready"} or {closed: code}). */
async function nodeAuth(url, makeAuth) {
  const ws = open(url);
  const closed = once(ws, "close").then(([code]) => ({ closed: code }));
  const challenge = await ws.next();
  assert.equal(challenge.t, "challenge");
  assert.equal(Buffer.from(challenge.nonce, "base64url").length, 32);
  ws.send(JSON.stringify(makeAuth(challenge.nonce)));
  return { ws, reply: await Promise.race([ws.next(), closed]) };
}

const register = (base, id, extra = "") =>
  nodeAuth(`${base}?role=node&pub=${id.pub}&token=tok${extra}`, (n) => ({ t: "auth", sig: id.sign(n), pub: id.pub }));
const online = (base, nodeId, id) => nodeAuth(`${base}?role=node&id=${nodeId}&token=tok`, (n) => ({ t: "auth", sig: id.sign(n) }));

test("registration: challenge, 10-digit id, persisted; the same key comes online with its id", async () => {
  const me = identity();
  const { ws, reply } = await register(base, me);
  assert.equal(reply.t, "ready");
  assert.match(reply.id, /^[1-9][0-9]{9}$/);
  ws.close();
  const saved = JSON.parse(await fs.readFile(path.join(dataDir, "nodes.json"), "utf8"));
  const entry = saved.nodes.find((n) => n.id === reply.id);
  assert.equal(entry.pub, me.pub);
  assert.ok(entry.createdAt && entry.lastSeen);

  const again = await online(base, reply.id, me);
  assert.deepEqual(again.reply, { t: "ready", id: reply.id });
  again.ws.close();

  // A fresh relay on the same data dir knows the node.
  const second = await startRelay();
  const after = await online(second.base, reply.id, me);
  assert.deepEqual(after.reply, { t: "ready", id: reply.id });
  after.ws.close();
  second.r.server.close();
});

test("a bad signature or someone else's key is refused with 4001", async () => {
  const me = identity();
  const other = identity();
  // Registration signed by the wrong key.
  const bad = await nodeAuth(`${base}?role=node&pub=${me.pub}&token=tok`, (n) => ({ t: "auth", sig: other.sign(n), pub: me.pub }));
  assert.deepEqual(bad.reply, { closed: 4001 });
  // Auth frame naming another key than ?pub=.
  const mismatch = await nodeAuth(`${base}?role=node&pub=${me.pub}&token=tok`, (n) => ({ t: "auth", sig: other.sign(n), pub: other.pub }));
  assert.deepEqual(mismatch.reply, { closed: 4001 });
  // Garbage.
  const garbage = await nodeAuth(`${base}?role=node&pub=${me.pub}&token=tok`, () => "hello");
  assert.deepEqual(garbage.reply, { closed: 4001 });

  // Taking over a registered id with another key.
  const { ws, reply } = await register(base, me);
  ws.close();
  assert.deepEqual((await online(base, reply.id, other)).reply, { closed: 4001 });
  assert.deepEqual((await register(base, other, `&id=${reply.id}`)).reply, { closed: 4001 });
});

test("id= restores a free id and re-binds the same key; bad queries and tokens are refused", async () => {
  const me = identity();
  const { ws, reply } = await register(base, me, "&id=5550001234");
  assert.deepEqual(reply, { t: "ready", id: "5550001234" });
  ws.close();
  const again = await register(base, me, "&id=5550001234");
  assert.deepEqual(again.reply, { t: "ready", id: "5550001234" });
  again.ws.close();
  // Without id= the key gets its existing id back.
  const plain = await register(base, me);
  assert.deepEqual(plain.reply, { t: "ready", id: "5550001234" });
  plain.ws.close();

  assert.equal(await upgradeStatus(`${base}?role=node&pub=${me.pub}&token=nope`), 401);
  assert.equal(await upgradeStatus(`${base}?role=node&pub=${me.pub}&token=tok&id=0123456789`), 400);
  assert.equal(await upgradeStatus(`${base}?role=node&pub=short&token=tok`), 400);
  assert.equal(await upgradeStatus(`${base}?role=node&token=tok`), 400);
  assert.equal(await upgradeStatus(`${base}?role=node&id=9999999999&token=tok`), 404);
});

test("auth must finish in time", async () => {
  const s = await startRelay({ authTimeoutMs: 100 });
  const me = identity();
  const ws = open(`${s.base}?role=node&pub=${me.pub}&token=tok`);
  assert.equal((await ws.next()).t, "challenge");
  const [code] = await once(ws, "close");
  assert.equal(code, 4002);
  s.r.server.close();
});

test("clients join a node by id: unknown 404, offline host-down, then JOIN / DATA / LEAVE routing", async () => {
  assert.equal(await upgradeStatus(`${base}?role=client&node=1111111111`), 404);
  assert.equal(await upgradeStatus(`${base}?role=client&node=abc`), 400);

  const me = identity();
  const reg = await register(base, me);
  const nodeId = reg.reply.id;
  reg.ws.close();
  await once(reg.ws, "close");

  // Offline: the client waits, like a phone waiting for its computer.
  const client = open(`${base}?role=client&node=${nodeId}`);
  assert.deepEqual(await client.next(), { t: "host-down" });

  const { ws: node, reply } = await online(base, nodeId, me);
  assert.equal(reply.t, "ready");
  const join = await node.next();
  assert.equal(join[0], JOIN);
  const cid = new DataView(join.buffer).getUint32(1);
  assert.deepEqual(await client.next(), { t: "host-up" });

  client.send(new Uint8Array([1, 2, 3]));
  const up = await node.next();
  assert.equal(up[0], DATA);
  assert.equal(new DataView(up.buffer).getUint32(1), cid);
  assert.deepEqual(up.subarray(5), new Uint8Array([1, 2, 3]));

  const down = new Uint8Array([DATA, 0, 0, 0, 0, 9, 8]);
  new DataView(down.buffer).setUint32(1, cid);
  node.send(down);
  assert.deepEqual(await client.next(), new Uint8Array([9, 8]));

  // A second socket for the same id replaces the first.
  const closedOld = once(node, "close");
  const { ws: node2 } = await online(base, nodeId, me);
  assert.equal((await closedOld)[0], 4000);
  assert.equal((await node2.next())[0], JOIN);

  client.close();
  assert.equal((await node2.next())[0], LEAVE);
  node2.close();
});

test("node joins are limited per source IP", async () => {
  const s = await startRelay({ joinLimit: 30 });
  for (let i = 0; i < 30; i++) assert.equal(await upgradeStatus(`${s.base}?role=client&node=1111111111`), 404);
  assert.equal(await upgradeStatus(`${s.base}?role=client&node=1111111111`), 429);
  // Room joins are not counted.
  const roomUrl = `${s.base}?role=client&room=${"a".repeat(32)}`;
  const ws = open(roomUrl);
  await once(ws, "open");
  ws.close();
  s.r.server.close();

  // Behind a trusted proxy the forwarded address counts, so other users are not blocked.
  const p = await startRelay({ joinLimit: 2, trustProxy: true });
  const url = `${p.base}?role=client&node=1111111111`;
  for (let i = 0; i < 2; i++) assert.equal(await upgradeStatus(url, { "x-forwarded-for": "203.0.113.1" }), 404);
  assert.equal(await upgradeStatus(url, { "x-forwarded-for": "203.0.113.1" }), 429);
  assert.equal(await upgradeStatus(url, { "x-forwarded-for": "203.0.113.2" }), 404);
  p.r.server.close();
});

test("node registration is rate-limited per source IP and capped by maxNodes", async () => {
  const s = await startRelay({ dataDir: "", regLimit: 2, maxNodes: 2 });
  const a = identity();
  const b = identity();
  const c = identity();
  const ra = await register(s.base, a);
  assert.equal(ra.reply.t, "ready");
  ra.ws.close();
  const rb = await register(s.base, b);
  assert.equal(rb.reply.t, "ready");
  rb.ws.close();
  // 3rd registration from the same IP hits 429.
  assert.equal(await upgradeStatus(`${s.base}?role=node&pub=${c.pub}&token=tok`), 429);
  s.r.server.close();

  // Registry cap rejects new keys with 4001 while allowing existing keys to re-register.
  const cap = await startRelay({ dataDir: "", regLimit: 10, maxNodes: 1 });
  const k1 = identity();
  const k2 = identity();
  const r1 = await register(cap.base, k1);
  assert.equal(r1.reply.t, "ready");
  r1.ws.close();
  const r1Again = await register(cap.base, k1);
  assert.deepEqual(r1Again.reply, { t: "ready", id: r1.reply.id });
  r1Again.ws.close();
  const r2 = await register(cap.base, k2);
  assert.deepEqual(r2.reply, { closed: 4001 });
  cap.r.server.close();
});
