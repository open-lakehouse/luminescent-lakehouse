// Smoke test for the built function bundle (`dist/`): load the addon through
// the real fetch handler and drive a provider → recipient round trip on the
// in-memory store. Run with `just test opensharing` (host) or
// `just test-arm64 opensharing` (the shipped linux-arm64 bundle).

import assert from "node:assert/strict";
import { test } from "node:test";

process.env.SHARING_SERVER_CONFIG_YAML ??= [
  "public_url: https://sharing.example.com",
  "provider_tokens: [smoke-provider]",
].join("\n");

const { default: handler } = await import("./dist/index.mjs");

const logs = consoleRecords();

async function call(method, path, { token, body } = {}) {
  const headers = { "content-type": "application/json" };
  if (token) headers.authorization = `Bearer ${token}`;
  const response = await handler.fetch(
    new Request(`https://sharing.example.com${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    }),
  );
  const text = await response.text();
  const isJson = response.headers.get("content-type")?.includes("json");
  return { status: response.status, json: isJson ? JSON.parse(text) : undefined, text };
}

test("health", async () => {
  const response = await call("GET", "/health");
  assert.equal(response.status, 200);
  assert.equal(response.text, "ok");
});

test("the addon's tracing is a structured record on the console, which Neon logs", async () => {
  const record = await logs.find((r) => r.target === "opensharing_neon" && r.message === "sharing server started");
  assert.equal(record.method, "info");
  assert.equal(record.level, "INFO");
});

test("provider creates a share, recipient activates and lists it", async () => {
  const admin = (method, path, body) =>
    call(method, `/api/2.1/unity-catalog${path}`, { token: "smoke-provider", body });

  assert.equal((await call("GET", "/api/2.1/unity-catalog/shares")).status, 401);
  assert.equal((await admin("POST", "/shares", { name: "smoke" })).status, 200);
  const recipient = await admin("POST", "/recipients", {
    name: "acme",
    authentication_type: "TOKEN",
  });
  assert.equal(recipient.status, 200, recipient.text);
  const grant = await admin("PATCH", "/shares/smoke/permissions", {
    changes: [{ principal: "acme", add: ["SELECT"] }],
  });
  assert.equal(grant.status, 200, grant.text);

  const link = new URL(recipient.json.tokens[0].activation_url);
  const profile = await call("GET", link.pathname);
  assert.equal(profile.status, 200, profile.text);
  assert.equal(profile.json.endpoint, "https://sharing.example.com/api/v1/delta-sharing");

  const shares = await call("GET", "/api/v1/delta-sharing/shares", {
    token: profile.json.bearerToken,
  });
  assert.equal(shares.status, 200, shares.text);
  assert.deepEqual(
    shares.json.items.map((s) => s.name),
    ["smoke"],
  );
});

/**
 * Record the addon's tracing as the handler writes it to `console`, which is
 * all Neon Functions log (crates/neon-log): one JSON object per event, with its
 * `level`, `target`, `message` and fields, plus the console `method` it went
 * to. `find(match)` waits for the first record `match` accepts: the addon's
 * events reach JS through a threadsafe function, so on a later tick.
 */
function consoleRecords() {
  const records = [];
  for (const method of ["error", "warn", "info", "debug"]) {
    const original = console[method];
    console[method] = (line, ...rest) => {
      try {
        records.push({ method, ...JSON.parse(line) });
      } catch {
        // Not one of the addon's records.
      }
      return original.call(console, line, ...rest);
    };
  }
  return {
    records,
    async find(match, timeoutMs = 5000) {
      const deadline = Date.now() + timeoutMs;
      for (;;) {
        const record = records.find(match);
        if (record) return record;
        if (Date.now() > deadline) throw new Error(`no matching record among ${records.length}`);
        await new Promise((resolve) => setTimeout(resolve, 10));
      }
    },
  };
}
