// Nexterm relay: forwards end-to-end encrypted frames between one computer (host)
// and its browsers (clients), and serves the remote access and session share pages. It never sees terminal content:
// rooms are named by a hash of the pairing secret, and the secret stays on the two ends.
//
//   GET  /                   remote access page (public/)
//   GET  /s                  session share page (public/share.html)
//   GET  /store/<path>       public plugin store files from STORE_DIR (off when unset)
//   WS   /ws?role=host&room=<id>[&token=<HOST_TOKEN>]
//   WS   /ws?role=client&room=<id>
//   WS   /ws?role=node&pub=<key>[&token=<HOST_TOKEN>][&id=<node id>]   register a remote node
//   WS   /ws?role=node&id=<node id>[&token=<HOST_TOKEN>]               a registered node comes online
//   WS   /ws?role=client&node=<node id>                                join a node's room
//
// Host <-> relay binary frames: [kind u8][client id u32 BE][payload]
//   relay -> host: JOIN (payload: none), LEAVE, DATA
//   host -> relay: DATA (to that client), KICK
// Client <-> relay: the payload alone, both ways.
//
// Remote nodes (identity = an Ed25519 key that never leaves the node):
//   node id   10 decimal digits, first digit 1-9, random (not sequential); only meaningful on this relay.
//   key       raw 32-byte Ed25519 public key, base64url without padding.
//   1. relay -> node  text  {"t":"challenge","nonce":"<32 random bytes, base64url>"}
//   2. node -> relay  text  {"t":"auth","sig":"<base64url>"}                  (coming online)
//                           {"t":"auth","sig":"<base64url>","pub":"<key>"}   (registration; must equal ?pub=)
//      sig = Ed25519 signature over the bytes "nexterm relay node v1" || nonce (raw 32 bytes, not base64).
//   3. relay -> node  text  {"t":"ready","id":"<node id>"}
//      From then on the socket is exactly a role=host socket for that node's room (JOIN / LEAVE / DATA / KICK
//      above); clients reach it with role=client&node=<id>. Binary frames sent before "ready" are dropped.
//   Registration: ?id= restores that id when it is free or already bound to the same key; without ?id= a key
//   that is already registered gets its existing id back, otherwise a new random id is assigned.
//   Upgrade errors: 400 malformed query, 401 wrong HOST_TOKEN, 404 unknown node id (coming online / joining),
//   429 more than 30 node= joins per minute from one source IP, or the room is full.
//   Close codes: 4000 replaced by a newer socket for the same id, 4001 auth failed (bad signature, malformed
//   auth frame, key mismatch, id taken by another key), 4002 no auth within 10 s, 4003 kicked (clients).
//   Registry: <DATA_DIR>/nodes.json = {"nodes":[{"id","pub","createdAt","lastSeen"}]} (ISO timestamps).
//   Source IP for the join limit is the TCP peer, or the last X-Forwarded-For entry when TRUST_PROXY=1.

import http from "node:http";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { WebSocketServer } from "ws";

export const JOIN = 1;
export const LEAVE = 2;
export const DATA = 3;
export const KICK = 4;

const HERE = path.dirname(fileURLToPath(import.meta.url));
const MAX_FRAME = 4 * 1024 * 1024;
/** A browser that cannot keep up is dropped (it reconnects and gets a fresh screen). */
const CLIENT_BUFFER_LIMIT = 8 * 1024 * 1024;
/** A client flooding a stalled host is dropped before the relay's memory grows without bound. */
const HOST_BUFFER_LIMIT = 16 * 1024 * 1024;
const MAX_CLIENTS_PER_ROOM = 16;
const DEFAULT_MAX_NODES = 10_000;
const SEEN_SAVE_INTERVAL_MS = 60_000;
const ROOM_RE = /^[0-9a-f]{32}$/;
const NODE_ID_RE = /^[1-9][0-9]{9}$/;
const PUB_RE = /^[A-Za-z0-9_-]{43}$/;
export const NODE_AUTH_CONTEXT = "nexterm relay node v1";

/** Ed25519 public key from raw base64url bytes, or null. */
function ed25519Key(pub) {
  if (typeof pub !== "string" || !PUB_RE.test(pub)) return null;
  try {
    return crypto.createPublicKey({ key: { kty: "OKP", crv: "Ed25519", x: pub }, format: "jwk" });
  } catch {
    return null;
  }
}

function verifyNodeSig(pub, nonce, sig) {
  const key = ed25519Key(pub);
  if (!key || typeof sig !== "string" || !/^[A-Za-z0-9_-]+$/.test(sig)) return false;
  try {
    const msg = Buffer.concat([Buffer.from(NODE_AUTH_CONTEXT), nonce]);
    return crypto.verify(null, msg, key, Buffer.from(sig, "base64url"));
  } catch {
    return false;
  }
}

/** id -> {id, pub, createdAt, lastSeen}, kept in <dataDir>/nodes.json (memory only without dataDir). */
function nodeRegistry(dataDir, log, maxNodes = DEFAULT_MAX_NODES) {
  const nodes = new Map();
  const lastSavedSeen = new Map();
  const file = dataDir ? path.join(dataDir, "nodes.json") : "";
  if (file) {
    try {
      const list = JSON.parse(fs.readFileSync(file, "utf8")).nodes ?? [];
      for (const n of list) if (NODE_ID_RE.test(n?.id) && ed25519Key(n.pub)) nodes.set(n.id, n);
    } catch (err) {
      if (err.code !== "ENOENT") log(`cannot read ${file}: ${err.message}`);
    }
  }
  const save = () => {
    if (!file) return;
    try {
      fs.mkdirSync(dataDir, { recursive: true });
      const tmp = `${file}.${process.pid}.tmp`;
      fs.writeFileSync(tmp, JSON.stringify({ nodes: [...nodes.values()] }, null, 1));
      fs.renameSync(tmp, file);
    } catch (err) {
      log(`cannot write ${file}: ${err.message}`);
    }
  };
  const freshId = () => {
    for (;;) {
      const id = String(crypto.randomInt(1_000_000_000, 10_000_000_000));
      if (!nodes.has(id)) return id;
    }
  };
  return {
    nodes,
    get: (id) => nodes.get(id),
    /** Binds pub to an id (wanted when free or already ours); returns the id, or null when taken/full. */
    register(pub, wanted) {
      const now = new Date().toISOString();
      if (wanted) {
        const cur = nodes.get(wanted);
        if (cur && cur.pub !== pub) return null;
        if (!cur && nodes.size >= maxNodes) return null;
        nodes.set(wanted, { id: wanted, pub, createdAt: cur?.createdAt ?? now, lastSeen: now });
        lastSavedSeen.set(wanted, Date.now());
        save();
        return wanted;
      }
      for (const n of nodes.values()) {
        if (n.pub === pub) {
          n.lastSeen = now;
          lastSavedSeen.set(n.id, Date.now());
          save();
          return n.id;
        }
      }
      if (nodes.size >= maxNodes) return null;
      const id = freshId();
      nodes.set(id, { id, pub, createdAt: now, lastSeen: now });
      lastSavedSeen.set(id, Date.now());
      save();
      return id;
    },
    seen(id) {
      const n = nodes.get(id);
      if (!n) return;
      const nowMs = Date.now();
      n.lastSeen = new Date(nowMs).toISOString();
      if (nowMs - (lastSavedSeen.get(id) ?? 0) >= SEEN_SAVE_INTERVAL_MS) {
        lastSavedSeen.set(id, nowMs);
        save();
      }
    },
  };
}

/** At most `max` events per key in any `windowMs` (sliding window). */
function rateLimiter(max, windowMs) {
  const hits = new Map();
  return {
    allow(key, now = Date.now()) {
      const list = (hits.get(key) ?? []).filter((t) => now - t < windowMs);
      if (list.length >= max) {
        hits.set(key, list);
        return false;
      }
      list.push(now);
      hits.set(key, list);
      return true;
    },
    sweep(now = Date.now()) {
      for (const [k, list] of hits) if (list.every((t) => now - t >= windowMs)) hits.delete(k);
    },
  };
}

function clientIp(req, trustProxy) {
  if (trustProxy) {
    // The last entry is the one our own reverse proxy appended; earlier ones are client-controlled.
    const xff = String(req.headers["x-forwarded-for"] ?? "").split(",").map((s) => s.trim()).filter(Boolean);
    if (xff.length) return xff[xff.length - 1];
  }
  return req.socket.remoteAddress ?? "";
}

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json",
  ".webmanifest": "application/manifest+json",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".nexterm-plugin": "application/json",
  ".sig": "text/plain; charset=utf-8",
};

/** URL path -> file. Vendor files come from node_modules so the page needs no CDN. */
function staticFiles() {
  const vendor = (pkg, file) => path.join(HERE, "node_modules", pkg, file);
  return {
    "/vendor/xterm.js": vendor("@xterm/xterm", "lib/xterm.js"),
    "/vendor/xterm.css": vendor("@xterm/xterm", "css/xterm.css"),
    "/vendor/addon-unicode11.js": vendor("@xterm/addon-unicode11", "lib/addon-unicode11.js"),
    "/s": path.join(HERE, "public", "share.html"),
  };
}

function header(kind, id, payload) {
  const out = Buffer.allocUnsafe(5 + (payload ? payload.length : 0));
  out[0] = kind;
  out.writeUInt32BE(id, 1);
  if (payload) payload.copy ? payload.copy(out, 5) : out.set(payload, 5);
  return out;
}

/**
 * Plugin store: a folder of static files signed by the publisher elsewhere (index.json, index.json.sig,
 * packages/<id>/<version>.nexterm-plugin). The relay only serves it: it never signs and accepts no uploads.
 */
function serveStore(req, res, pathname, storeDir) {
  if (!storeDir) return res.writeHead(404).end("not found");
  if (req.method !== "GET" && req.method !== "HEAD") return res.writeHead(405, { allow: "GET, HEAD" }).end();
  let rel;
  try {
    rel = decodeURIComponent(pathname.slice("/store/".length));
  } catch {
    return res.writeHead(400).end();
  }
  const root = path.resolve(storeDir);
  const full = path.normalize(path.join(root, rel));
  if (!rel || /\0/.test(rel) || !full.startsWith(root + path.sep)) return res.writeHead(404).end("not found");
  fs.readFile(full, (err, body) => {
    if (err) return res.writeHead(404).end("not found");
    const etag = `"${crypto.createHash("sha1").update(body).digest("base64url")}"`;
    // A published package never changes (a new version is a new file); the index is revalidated every time.
    const cache = rel.startsWith("packages/") ? "public, max-age=31536000, immutable" : "no-cache";
    if (req.headers["if-none-match"] === etag) return res.writeHead(304, { etag, "cache-control": cache }).end();
    res.writeHead(200, {
      etag,
      "content-type": MIME[path.extname(full)] ?? "application/octet-stream",
      "cache-control": cache,
      "x-content-type-options": "nosniff",
    });
    res.end(body);
  });
}

export function createRelay({
  hostToken = "",
  storeDir = "",
  dataDir = "",
  trustProxy = false,
  joinLimit = 30,
  joinWindowMs = 60_000,
  regLimit = 20,
  regWindowMs = 60_000,
  maxNodes = DEFAULT_MAX_NODES,
  authTimeoutMs = 10_000,
  log = () => {},
  pingMs = 25_000,
} = {}) {
  /** room -> { host: ws | null, clients: Map<id, ws> }. Node rooms are keyed "node:<id>". */
  const rooms = new Map();
  let nextId = 1;
  const files = staticFiles();
  const registry = nodeRegistry(dataDir, log, maxNodes);
  const joins = rateLimiter(joinLimit, joinWindowMs);
  const regs = rateLimiter(regLimit, regWindowMs);
  const nodeRoom = (id) => `node:${id}`;

  const room = (id) => {
    let r = rooms.get(id);
    if (!r) {
      r = { host: null, clients: new Map() };
      rooms.set(id, r);
    }
    return r;
  };
  const prune = (id) => {
    const r = rooms.get(id);
    if (r && !r.host && r.clients.size === 0) rooms.delete(id);
  };

  const server = http.createServer((req, res) => {
    const url = new URL(req.url, "http://x");
    if (url.pathname === "/store" || url.pathname.startsWith("/store/")) {
      serveStore(req, res, url.pathname, storeDir);
      return;
    }
    let file = files[url.pathname];
    if (!file) {
      const rel = url.pathname === "/" ? "index.html" : decodeURIComponent(url.pathname).replace(/^\/+/, "");
      const full = path.normalize(path.join(HERE, "public", rel));
      if (!full.startsWith(path.join(HERE, "public") + path.sep)) {
        res.writeHead(403).end();
        return;
      }
      file = full;
    }
    if (url.pathname === "/healthz") {
      res.writeHead(200, { "content-type": "text/plain" }).end("ok");
      return;
    }
    fs.readFile(file, (err, body) => {
      if (err) {
        res.writeHead(404).end("not found");
        return;
      }
      // Revalidated on every load, so phones pick up a relay update right away.
      const etag = `"${crypto.createHash("sha1").update(body).digest("base64url")}"`;
      if (req.headers["if-none-match"] === etag) {
        res.writeHead(304, { etag }).end();
        return;
      }
      res.writeHead(200, {
        etag,
        "content-type": MIME[path.extname(file)] ?? "application/octet-stream",
        "cache-control": "no-cache",
        "x-content-type-options": "nosniff",
        "referrer-policy": "no-referrer",
        "content-security-policy":
          "default-src 'self'; connect-src 'self' ws: wss:; style-src 'self' 'unsafe-inline'; img-src 'self' data:",
      });
      res.end(body);
    });
  });

  const wss = new WebSocketServer({ noServer: true, maxPayload: MAX_FRAME, perMessageDeflate: false });

  server.on("upgrade", (req, socket, head) => {
    const url = new URL(req.url, "http://x");
    const q = url.searchParams;
    const role = q.get("role");
    const reject = (code, text) => {
      socket.end(`HTTP/1.1 ${code} ${text}\r\nConnection: close\r\n\r\n`);
    };
    const accept = (then) =>
      wss.handleUpgrade(req, socket, head, (ws) => {
        // noServer mode never emits "connection" by itself; the keepalive below relies on it.
        wss.emit("connection", ws, req);
        then(ws);
      });
    if (url.pathname !== "/ws") return reject(400, "Bad Request");

    if (role === "node") {
      const pub = q.get("pub");
      const id = q.get("id");
      if (id !== null && !NODE_ID_RE.test(id)) return reject(400, "Bad Request");
      if (pub !== null ? !ed25519Key(pub) : id === null) return reject(400, "Bad Request");
      if (hostToken && q.get("token") !== hostToken) return reject(401, "Unauthorized");
      if (pub !== null && !regs.allow(clientIp(req, trustProxy))) return reject(429, "Too Many Requests");
      if (pub === null && !registry.get(id)) return reject(404, "Not Found");
      return accept((ws) => onNode(ws, pub, id));
    }

    if (role === "client" && q.has("node")) {
      const id = q.get("node");
      // Counted before the lookup so ids cannot be enumerated quickly.
      if (!joins.allow(clientIp(req, trustProxy))) return reject(429, "Too Many Requests");
      if (!NODE_ID_RE.test(id)) return reject(400, "Bad Request");
      if (!registry.get(id)) return reject(404, "Not Found");
      const key = nodeRoom(id);
      if ((rooms.get(key)?.clients.size ?? 0) >= MAX_CLIENTS_PER_ROOM) return reject(429, "Too Many Clients");
      return accept((ws) => onClient(ws, key));
    }

    const id = q.get("room") ?? "";
    if (!ROOM_RE.test(id) || (role !== "host" && role !== "client")) return reject(400, "Bad Request");
    if (role === "host" && hostToken && q.get("token") !== hostToken) return reject(401, "Unauthorized");
    if (role === "client" && (rooms.get(id)?.clients.size ?? 0) >= MAX_CLIENTS_PER_ROOM) return reject(429, "Too Many Clients");
    accept((ws) => (role === "host" ? onHost(ws, id) : onClient(ws, id)));
  });

  /** Challenge-response with the node's identity key, then the socket acts as the room's host. */
  function onNode(ws, regPub, wantedId) {
    const nonce = crypto.randomBytes(32);
    let done = false;
    const fail = (code, reason) => {
      done = true;
      clearTimeout(timer);
      ws.close(code, reason);
    };
    const timer = setTimeout(() => fail(4002, "auth timeout"), authTimeoutMs);
    ws.on("error", () => {});
    ws.on("close", () => clearTimeout(timer));
    ws.on("message", function onAuth(data, isBinary) {
      if (done || isBinary) return;
      let msg;
      try {
        msg = JSON.parse(data.toString());
      } catch {
        return fail(4001, "bad auth frame");
      }
      if (msg?.t !== "auth") return fail(4001, "bad auth frame");
      let id = wantedId;
      if (regPub !== null) {
        if (msg.pub !== regPub) return fail(4001, "key mismatch");
        if (!verifyNodeSig(regPub, nonce, msg.sig)) return fail(4001, "bad signature");
        id = registry.register(regPub, wantedId);
        if (!id) return fail(4001, "id taken");
        log(`node registered ${id}`);
      } else {
        const entry = registry.get(id);
        if (!entry || (msg.pub !== undefined && msg.pub !== entry.pub)) return fail(4001, "key mismatch");
        if (!verifyNodeSig(entry.pub, nonce, msg.sig)) return fail(4001, "bad signature");
        registry.seen(id);
      }
      done = true;
      clearTimeout(timer);
      ws.off("message", onAuth);
      if (ws.readyState !== ws.OPEN) return;
      ws.send(JSON.stringify({ t: "ready", id }));
      onHost(ws, nodeRoom(id));
    });
    ws.send(JSON.stringify({ t: "challenge", nonce: nonce.toString("base64url") }));
  }

  function onHost(ws, id) {
    const r = room(id);
    if (r.host) r.host.close(4000, "replaced by another host");
    r.host = ws;
    log(`host up   ${id.slice(0, 8)} (${r.clients.size} waiting)`);
    // Phones already waiting introduce themselves again.
    for (const [cid, c] of r.clients) {
      ws.send(header(JOIN, cid));
      c.send(JSON.stringify({ t: "host-up" }));
    }
    ws.on("message", (data, isBinary) => {
      if (!isBinary || data.length < 5) return;
      const cid = data.readUInt32BE(1);
      const client = r.clients.get(cid);
      if (!client) return;
      if (data[0] === KICK) {
        client.close(4003, "removed by the computer");
      } else if (data[0] === DATA) {
        if (client.bufferedAmount > CLIENT_BUFFER_LIMIT) {
          client.terminate();
          return;
        }
        client.send(data.subarray(5), { binary: true });
      }
    });
    ws.on("close", () => {
      if (r.host !== ws) return;
      r.host = null;
      log(`host down ${id.slice(0, 8)}`);
      for (const c of r.clients.values()) c.send(JSON.stringify({ t: "host-down" }));
      prune(id);
    });
    ws.on("error", () => {});
  }

  function onClient(ws, id) {
    const r = room(id);
    const cid = nextId++;
    if (nextId > 0xffffffff) nextId = 1;
    r.clients.set(cid, ws);
    if (r.host) r.host.send(header(JOIN, cid));
    else ws.send(JSON.stringify({ t: "host-down" }));
    ws.on("message", (data, isBinary) => {
      if (!isBinary || !r.host || r.host.readyState !== r.host.OPEN) return;
      if (r.host.bufferedAmount > HOST_BUFFER_LIMIT) {
        ws.terminate();
        return;
      }
      r.host.send(header(DATA, cid, data));
    });
    ws.on("close", () => {
      r.clients.delete(cid);
      r.host?.send(header(LEAVE, cid));
      prune(id);
    });
    ws.on("error", () => {});
  }

  // Keep NAT / proxy mappings alive and notice dead peers.
  const alive = new WeakSet();
  wss.on("connection", (ws) => {
    alive.add(ws);
    ws.on("pong", () => alive.add(ws));
  });
  const timer = setInterval(() => {
    for (const ws of wss.clients) {
      if (!alive.has(ws)) {
        ws.terminate();
        continue;
      }
      alive.delete(ws);
      ws.ping();
    }
    joins.sweep();
    regs.sweep();
  }, pingMs);
  server.on("close", () => clearInterval(timer));

  return { server, rooms, nodes: registry.nodes };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const port = Number(process.env.PORT || 8080);
  const host = process.env.HOST || "0.0.0.0";
  const { server } = createRelay({
    hostToken: process.env.HOST_TOKEN || "",
    storeDir: process.env.STORE_DIR || "",
    dataDir: process.env.DATA_DIR || "./data",
    trustProxy: process.env.TRUST_PROXY === "1",
    log: (m) => console.log(new Date().toISOString(), m),
  });
  server.listen(port, host, () => {
    console.log(`Nexterm relay on http://${host}:${port}${process.env.HOST_TOKEN ? " (host token required)" : ""}`);
    if (process.env.STORE_DIR) console.log("Plugin store at /store/");
  });
}
