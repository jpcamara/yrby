// End-to-end: yrby-client, unchanged, against a Laravel Rust app.
//
//   clients (DocumentSessionStore + createLaravelConsumer + laravel-echo/pusher-js)
//     -> HTTP: examples/laravel-demo (laravel-yrby) -> SQLite: yrby_updates
//     <- Reverb (the app's own `reverb:start`), Pusher protocol
//
// Each client has its own Echo, so its own WebSocket, the way two browser tabs
// would. Needs Rust 1.99 (RUST_TOOLCHAIN, default 1.99.1), and sqlite3 or a
// Postgres with psql on PATH. Run from packages/client after `npm run build`:
//
//   node e2e/laravel.mjs                   # SQLite
//   E2E_DB=postgres node e2e/laravel.mjs   # Postgres at PG_URL
//
// PG_URL names a server whose user can create databases (default
// postgres://yrby@127.0.0.1:55433).
import { execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import path from "node:path";
import Echo from "laravel-echo";
import Pusher from "pusher-js";
import { DocumentSessionStore, createLaravelConsumer } from "../dist/index.js";
import { check, healthy, measureLatency, run, sleep, start, type, verbose, waitFor } from "./harness.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const app = path.resolve(here, "../../../examples/laravel-demo");
const TOOLCHAIN = process.env.RUST_TOOLCHAIN || "1.99.1";
const TARGET = process.env.CARGO_TARGET_DIR || path.join(app, "target");
const HTTP_PORT = Number(process.env.HTTP_PORT || 5171);
const WS_PORT = Number(process.env.WS_PORT || 8171);
const API = `http://127.0.0.1:${HTTP_PORT}`;
const REVERB_KEY = "yrby-e2e-key";
const scratch = mkdtempSync(path.join(tmpdir(), "yrby-laravel-"));
const SQLITE = path.join(scratch, "e2e.sqlite");
const BACKEND = process.env.E2E_DB === "postgres" ? "postgres" : "sqlite";
const PG_URL = process.env.PG_URL || "postgres://yrby@127.0.0.1:55433";
const PG_DATABASE = `yrby_laravel_e2e_${process.pid}`;
const DATABASE_URL = BACKEND === "postgres" ? `${PG_URL}/${PG_DATABASE}` : `sqlite://${SQLITE}?mode=rwc`;
const COMPACT_EVERY = 16;
// run() exits the process, so clean up on exit.
process.on("exit", () => {
  rmSync(scratch, { recursive: true, force: true });
  if (BACKEND === "postgres") psql("postgres", `DROP DATABASE IF EXISTS ${PG_DATABASE} WITH (FORCE)`);
});

const env = {
  APP_ENV: "local",
  APP_DEBUG: "true",
  APP_KEY: `base64:${randomBytes(32).toString("base64")}`,
  LOG_CHANNEL: "stderr",
  YRBY_SECRET: randomBytes(32).toString("hex"),
  DB_CONNECTION: BACKEND,
  DATABASE_URL,
  YRBY_COMPACT_EVERY: String(COMPACT_EVERY),
  CACHE_STORE: "memory",
  SESSION_DRIVER: "memory",
  QUEUE_CONNECTION: "sync",
  BROADCAST_CONNECTION: "reverb",
  REVERB_APP_ID: "1",
  REVERB_APP_KEY: REVERB_KEY,
  REVERB_APP_SECRET: randomBytes(16).toString("hex"),
  REVERB_HOST: "127.0.0.1",
  REVERB_PORT: String(WS_PORT),
  REVERB_SCHEME: "http",
  REVERB_SERVER_HOST: "127.0.0.1",
  REVERB_SERVER_PORT: String(WS_PORT),
  SERVER_HOST: "127.0.0.1",
  SERVER_PORT: String(HTTP_PORT),
};

function psql(database, query) {
  return execFileSync("psql", [`${PG_URL}/${database}`, "-At", "-c", query], { encoding: "utf8" });
}
const sql = (query) => {
  if (BACKEND === "postgres") return JSON.parse(psql(PG_DATABASE, `SELECT coalesce(json_agg(t), '[]') FROM (${query}) t`));
  const out = execFileSync("sqlite3", ["-json", SQLITE, query], { encoding: "utf8" }).trim();
  return out ? JSON.parse(out) : [];
};
const DOCUMENT = "(SELECT id FROM y_documents WHERE key = 'posts/1/body')";

// --- clients -----------------------------------------------------------------
const clients = [];
// Each client is a browser tab: a page visit gives it a session cookie and an
// XSRF-TOKEN cookie, which Echo's channel authorization needs.
async function visit() {
  const response = await fetch(`${API}/`);
  const cookies = response.headers.getSetCookie().map((cookie) => cookie.split(";")[0]);
  const xsrf = cookies.find((cookie) => cookie.startsWith("XSRF-TOKEN="))?.slice("XSRF-TOKEN=".length);
  return { cookie: cookies.join("; "), xsrf: decodeURIComponent(xsrf ?? "") };
}

async function client(label) {
  const tab = await visit();
  const echo = new Echo({
    broadcaster: "reverb",
    key: REVERB_KEY,
    wsHost: "127.0.0.1",
    wsPort: WS_PORT,
    forceTLS: false,
    enabledTransports: ["ws"],
    Pusher,
    authorizer: (channel) => ({
      authorize: (socketId, callback) => {
        fetch(`${API}/broadcasting/auth`, {
          method: "POST",
          headers: { "content-type": "application/json", accept: "application/json", cookie: tab.cookie, "x-xsrf-token": tab.xsrf },
          body: JSON.stringify({ socket_id: socketId, channel_name: channel.name }),
        })
          .then(async (response) => {
            if (!response.ok) throw new Error(`auth ${response.status}: ${await response.text()}`);
            callback(null, await response.json());
          })
          .catch((error) => callback(error, null));
      },
    }),
  });
  // Count the relayed updates this client hears, to check it never hears its own.
  const heard = { updates: 0 };
  const counted = {
    private: (name) => {
      const channel = echo.private(name);
      const listen = channel.listen.bind(channel);
      channel.listen = (event, callback) => listen(event, (data) => { heard.updates++; callback(data); });
      return channel;
    },
    leave: (name) => echo.leave(name),
    socketId: () => echo.socketId(),
    connector: echo.connector,
  };
  const consumer = createLaravelConsumer({ echo: counted, endpoint: `${API}/api/yrby` });
  const store = DocumentSessionStore.for(consumer);
  const self = {
    label,
    echo,
    heard,
    open(grant) {
      const lease = store.acquire({ channel: "yrby", grant, name: "body" });
      return { lease, session: lease.session, text: () => lease.session.doc.getText("content").toString() };
    },
  };
  if (verbose) echo.connector.pusher.connection.bind("state_change", (s) => console.log(label, s.previous, "->", s.current));
  clients.push(self);
  return self;
}

// "synced" follows "connected" once the first sync completes.
const live = (view) => ["connected", "synced"].includes(view.session.provider.status);
const grantFor = async (id) => (await (await fetch(`${API}/api/demo/grant/${id}`)).json()).grant;

// --- run ---------------------------------------------------------------------
console.log(`building examples/laravel-demo with Rust ${TOOLCHAIN}...`);
execFileSync("cargo", [`+${TOOLCHAIN}`, "build", "-q"], { cwd: app, stdio: "inherit", env: { ...process.env, CARGO_TARGET_DIR: TARGET } });
const binary = path.join(TARGET, "debug", "laravel-demo");
if (BACKEND === "postgres") psql("postgres", `CREATE DATABASE ${PG_DATABASE}`);
execFileSync(binary, ["migrate"], { cwd: app, env: { ...process.env, ...env }, stdio: verbose ? "inherit" : "ignore" });

await run(`yrby-client syncs with a Laravel Rust app (${BACKEND}, Reverb)`, async () => {
  start("reverb", binary, ["reverb:start"], { cwd: app, env });
  start("app", binary, [], { cwd: app, env });
  await healthy(`${API}/up`);
  await sleep(500);

  const grant = await grantFor(1);
  const a = await client("a");
  const b = await client("b");
  const va = a.open(grant);
  const vb = b.open(grant);
  await waitFor("both clients open the document", () => live(va) && live(vb));

  type(va, "hello");
  await waitFor("b sees a's typing through Reverb", () => vb.text() === "hello");
  await waitFor("a's change is stored", () => sql(`SELECT count(*) AS n FROM y_document_updates WHERE document_id = ${DOCUMENT}`)[0].n >= 1);
  await waitFor("a's change is acknowledged", () => !va.session.provider.hasPending);
  await sleep(300);
  check(`a never hears its own change relayed back (heard ${a.heard.updates})`, a.heard.updates === 0);
  check(`b hears a's change once (heard ${b.heard.updates})`, b.heard.updates === 1);

  type(vb, " world");
  await waitFor("a sees b's typing", () => va.text() === "hello world");

  const c = await client("c");
  const vc = c.open(grant);
  await waitFor("a late joiner loads the document from the store", () => vc.text() === "hello world");

  va.session.provider.awareness.setLocalState({ user: { name: "A" } });
  await waitFor("b sees a's presence, whispered through Reverb", () =>
    [...vb.session.provider.awareness.getStates().values()].some((state) => state?.user?.name === "A"));

  // b drops off; a keeps typing; b reconnects and catches up from the store.
  b.echo.connector.pusher.disconnect();
  await waitFor("b notices it is offline", () => !live(vb));
  type(va, "!");
  await sleep(300);
  check("b missed the change while offline", vb.text() === "hello world");
  b.echo.connector.pusher.connect();
  await waitFor("b catches up after reconnecting", () => vb.text() === "hello world!", 15_000);

  // A paste bigger than Reverb's default 10 KB publish limit.
  type(va, "x".repeat(12_000));
  await waitFor("a large paste reaches b", () => vb.text().length === "hello world!".length + 12_000, 15_000);
  await waitFor("a large paste is acknowledged", () => !va.session.provider.hasPending, 15_000);

  // Keystrokes one at a time, past the compaction threshold.
  for (const char of "compaction-threshold") {
    type(va, char);
    await waitFor(`'${char}' is acknowledged`, () => !va.session.provider.hasPending);
  }
  const expected = va.text();
  await waitFor("b sees every keystroke", () => vb.text() === expected);
  const [doc] = sql(`SELECT state IS NOT NULL AS snapshot FROM y_documents WHERE id = ${DOCUMENT}`);
  const [tail] = sql(`SELECT count(*) AS n FROM y_document_updates WHERE document_id = ${DOCUMENT}`);
  check(`the tail folded into a snapshot (${tail.n} rows left, threshold ${COMPACT_EVERY})`, !!doc.snapshot && Number(tail.n) < COMPACT_EVERY);
  const d = await client("d");
  const vd = d.open(grant);
  await waitFor("a joiner after compaction loads the whole document", () => vd.text() === expected);

  const other = (await client("other")).open(await grantFor(2));
  await waitFor("another post's document opens empty", () => other.session.provider.status === "synced");
  check("documents stay apart", other.text() === "");

  const forged = (await client("forged")).open("forged");
  await waitFor("a forged grant is refused", () => forged.session.state === "blocked" || forged.session.provider.status === "disconnected");

  // LATENCY=1: time keystrokes between two clients on one document.
  if (process.env.LATENCY) {
    const timing = await grantFor(3);
    const ta = (await client("ta")).open(timing);
    const tb = (await client("tb")).open(timing);
    await waitFor("the timing clients open", () => live(ta) && live(tb));
    await measureLatency(`laravel HTTP + Reverb (${BACKEND})`, ta, tb);
  }

  for (const c of clients) c.echo.disconnect();
});
