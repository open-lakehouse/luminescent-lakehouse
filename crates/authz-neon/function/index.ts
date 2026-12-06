// Neon Function entry point: a thin fetch handler over the Cedar policy
// decision point's Node-API addon (`../src/lib.rs`). Every request is
// forwarded, whole, into the in-process axum router; there is no background
// work to schedule. The policies and schema fragments are in `policies/` next
// to this file (staged by `just build authz`).
//
// Kept to erasable TypeScript (no enums/namespaces/parameter properties) so the
// build can emit `index.mjs` with Node's built-in type stripping — no bundler,
// no npm dependencies. See `just build authz`.

import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

interface Header {
  name: string;
  value: string;
}

interface NativeRequest {
  method: string;
  url: string;
  headers: Header[];
  body: Buffer;
}

interface NativeResponse {
  status: number;
  headers: Header[];
  body: Buffer;
}

interface Addon {
  logTo(sink: (level: number, line: string) => void): void;
  start(policiesDir: string): Promise<void>;
  handle(request: NativeRequest): Promise<NativeResponse>;
  shutdown(): Promise<void>;
  actions(): { type: string; id: string }[];
}

const addon = createRequire(import.meta.url)("./native/authz.node") as Addon;

// Neon Functions log only `console.*`, not what native code writes to
// stdout/stderr, so the addon hands each tracing event here: its level
// (0 error … 4 trace) and one JSON line (`RUST_LOG`, `LOG_FORMAT`; crates/neon-log).
const CONSOLE = ["error", "warn", "info", "debug", "debug"] as const;
addon.logTo((level, line) => console[CONSOLE[level] ?? "log"](line));

const POLICIES = fileURLToPath(new URL("./policies", import.meta.url));

// Statuses the fetch `Response` constructor rejects a body for.
const NULL_BODY_STATUSES = new Set([101, 204, 205, 304]);

// Start lazily on the first request and share the promise across concurrent
// ones. A failed start (e.g. a policy that doesn't validate) is retried on the
// next request; until then every call answers 503, which callers count as a deny.
let started: Promise<void> | undefined;
function ready(): Promise<void> {
  started ??= addon.start(POLICIES).catch((err: unknown) => {
    started = undefined;
    throw err;
  });
  return started;
}

// Neon sends SIGINT before evicting an isolate and kills it 5 s later.
process.once("SIGINT", () => {
  addon.shutdown().finally(() => process.exit(0));
});

/** The schema's actions, after the first request (for the tests). */
export function actions(): { type: string; id: string }[] {
  return addon.actions();
}

export default {
  async fetch(request: Request): Promise<Response> {
    try {
      await ready();
    } catch (err) {
      console.error("authz failed to start:", err);
      return new Response("authz failed to start; see function logs\n", { status: 503 });
    }

    const url = new URL(request.url);
    const response = await addon.handle({
      method: request.method,
      url: url.pathname + url.search,
      headers: [...request.headers].map(([name, value]) => ({ name, value })),
      body: Buffer.from(await request.arrayBuffer()),
    });

    const body =
      NULL_BODY_STATUSES.has(response.status) || request.method === "HEAD" ? null : response.body;
    return new Response(body, {
      status: response.status,
      headers: response.headers.map(({ name, value }): [string, string] => [name, value]),
    });
  },
};
