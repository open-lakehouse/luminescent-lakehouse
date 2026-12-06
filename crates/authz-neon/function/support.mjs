// Shared by the authz tests: throwaway caller secrets and a client that drives
// the built handler (`dist/index.mjs`) the way Neon does, a fetch `Request` in
// and a `Response` out.

export const TOKENS = {
  UNITYCATALOG: "test-secret-unitycatalog",
  HEADWATERS: "test-secret-headwaters",
  WORKGRAPH: "test-secret-workgraph",
};

export const BASE = "https://authz.example";

/** Import the handler after setting the callers' secrets (each test file runs in its own process). */
export async function load(dist = "./dist/index.mjs") {
  for (const [service, token] of Object.entries(TOKENS)) process.env[`AUTHZ_TOKEN_${service}`] ??= token;
  return import(dist);
}

/** POST `body` (JSON, or a raw string) to `path`, with the `token` as bearer when given. */
export async function post(fn, path, body, token = TOKENS.UNITYCATALOG) {
  const headers = { "content-type": "application/json" };
  if (token) headers.authorization = `Bearer ${token}`;
  const response = await fn.fetch(
    new Request(BASE + path, {
      method: "POST",
      headers,
      body: typeof body === "string" ? body : JSON.stringify(body),
    }),
  );
  const text = await response.text();
  const isJson = response.headers.get("content-type")?.includes("json");
  return { status: response.status, json: isJson && text ? JSON.parse(text) : undefined, text };
}

/** The seed.sql user `aaaaaaaa-0000-0000-0000-<n, hex, 12 digits>`. */
export const user = (n) => ({ type: "Lakehouse::User", id: `aaaaaaaa-0000-0000-0000-${String(n).padStart(12, "0")}` });

/** The seed.sql service account `bbbbbbbb-…-<n>`. */
export const serviceAccount = (n) => ({
  type: "Lakehouse::ServiceAccount",
  id: `bbbbbbbb-0000-0000-0000-${String(n).padStart(12, "0")}`,
});

// Where each kind of Unity Catalog securable sits: its containers, outermost
// first, as the attribute names mangrove's schema gives them.
const CONTAINERS = {
  Catalog: [],
  Schema: [["Catalog", "catalog"]],
  Table: [["Catalog", "catalog"], ["Schema", "schema"]],
  Volume: [["Catalog", "catalog"], ["Schema", "schema"]],
  Function: [["Catalog", "catalog"], ["Schema", "schema"]],
  RegisteredModel: [["Catalog", "catalog"], ["Schema", "schema"]],
  Agent: [["Catalog", "catalog"], ["Schema", "schema"]],
  AgentSkill: [["Catalog", "catalog"], ["Schema", "schema"]],
  StagingTable: [["Catalog", "catalog"], ["Schema", "schema"]],
  ModelVersion: [["Catalog", "catalog"], ["Schema", "schema"], ["RegisteredModel", "registered_model"]],
  Column: [["Catalog", "catalog"], ["Schema", "schema"], ["Table", "table"]],
};

const ucRef = (kind, id) => ({ type: `UnityCatalog::${kind}`, id });

/** The entity of the securable `kind` named by `parts`, as olai-uc-server sends it: its containers as typed attributes, them and the metastore as parents. */
function ucEntity(kind, parts) {
  if (kind === "Metastore") return { uid: ucRef("Metastore", "metastore"), attrs: {}, parents: [] };
  const containers = CONTAINERS[kind] ?? [];
  const attrs = {};
  const parents = [];
  containers.forEach(([k, attr], i) => {
    const ref = ucRef(k, parts.slice(0, i + 1).join("."));
    attrs[attr] = { __entity: ref };
    parents.unshift(ref);
  });
  parents.push(ucRef("Metastore", "metastore"));
  return { uid: ucRef(kind, parts.join(".")), attrs, parents };
}

/**
 * A Unity Catalog request for `action` on the securable `kind` named `name`
 * (a full name; ignored for the metastore), as olai-uc-server asks it: the
 * securable and every ancestor as entities.
 */
export function uc(principal, action, kind = "Table", name = "main.sales.orders", context = {}) {
  const parts = kind === "Metastore" ? [] : name.split(".");
  const containers = CONTAINERS[kind] ?? [];
  const entities = [ucEntity(kind, parts)];
  containers.forEach(([k], i) => entities.push(ucEntity(k, parts.slice(0, i + 1))));
  if (kind !== "Metastore") entities.push(ucEntity("Metastore", []));
  return {
    principal,
    action: { type: "UnityCatalog::Action", id: action },
    resource: entities[0].uid,
    context: { auth_method: "jwt", scopes: [], ...context },
    entities,
  };
}

/** `uc` on the table `main.sales.orders` (or `table`). */
export const ucTable = (principal, action, table = "main.sales.orders", context = {}) =>
  uc(principal, action, "Table", table, context);

const FACTORY = { type: "Factory::Factory", id: "factory" };

/**
 * A factory request for `action` on the plan `plan` (or, `null`, on the
 * factory itself), as workgraph asks it: the plan as an entity with its
 * `drafters` and the factory as its parent, and `four_eyes` in the context
 * when `fourEyes` says.
 */
export function factory(principal, action, plan = "plan-1", { drafters = [], fourEyes } = {}) {
  const entities = [{ uid: FACTORY, attrs: {}, parents: [] }];
  let resource = FACTORY;
  if (plan !== null) {
    resource = { type: "Factory::Plan", id: plan };
    entities.unshift({
      uid: resource,
      attrs: { drafters: drafters.map((d) => ({ __entity: d })) },
      parents: [FACTORY],
    });
  }
  return {
    principal,
    action: { type: "Factory::Action", id: action },
    resource,
    context: fourEyes === undefined ? {} : { four_eyes: fourEyes },
    entities,
  };
}

/**
 * Record the addon's tracing as the handler writes it to `console`, which is
 * all Neon Functions log (crates/neon-log): one JSON object per event, with its
 * `level`, `target`, `message` and fields, plus the console `method` it went
 * to. `find(match)` waits for the first record `match` accepts: the addon's
 * events reach JS through a threadsafe function, so on a later tick.
 */
export function consoleRecords() {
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
