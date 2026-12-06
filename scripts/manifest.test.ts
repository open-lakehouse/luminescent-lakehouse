// The release manifest: `bun test ./scripts` (`just tooling-test`).

import { describe, expect, test } from "bun:test";
import { join } from "node:path";
import { CALLERS, OPTIONAL_SECRETS, READS, release, REQUIRES, releaseAuth, TENANT } from "../release.ts";
import {
  buildManifest,
  functionFacts,
  functionUrlRefs,
  listed,
  type Manifest,
  type ManifestInput,
  migrateSteps,
  requiresClosure,
  sums,
} from "./manifest.ts";
import { asset, thisReleaseInput } from "./this-release.ts";

const AUTH = releaseAuth(TENANT);

/** `authz` holds a token per caller; the rest take Neon Auth. */
const callersOf = (functions: Record<string, unknown>): ManifestInput["callers"] =>
  Object.fromEntries(Object.keys(functions).map((s) => [s, s === "authz" ? "token" : "neon-auth"]));

const input = (over: Partial<ManifestInput> = {}): ManifestInput => ({
  ...baseInput(over),
  ...(over.callers ? {} : { callers: callersOf(over.functions ?? baseInput().functions) }),
});

const baseInput = (over: Partial<ManifestInput> = {}): ManifestInput => ({
  version: "1.2.3",
  commit: "c0ffee",
  functions: {
    headwaters: { name: "headwaters (OpenLineage)" },
    unitycatalog: { env: { UC_SERVER_CONFIG_YAML: "ui: { serve: false }" } },
  },
  triggers: {
    "headwaters-projection": { function: "headwaters", cron: "*/10 * * * *" } as never,
  },
  resources: {
    headwaters: "https://headwaters.example",
    unitycatalog: "https://uc.example",
  },
  internal: new Set(),
  callers: {},
  auth: AUTH,
  facts: {
    headwaters: { secrets: [], database: "neondb", migrate: true },
    unitycatalog: { secrets: ["UC_SERVER_KEK"], database: "unitycatalog", migrate: true },
  },
  dependencies: {
    headwaters: { git: "https://github.com/open-lakehouse/headwaters", rev: "1eee" },
    "unitycatalog-server": {
      package: "olai-uc-server",
      git: "https://github.com/open-lakehouse/mangrove",
      rev: "c22b",
      "default-features": false,
    },
    axum: "0.8",
    tracing: { version: "0.1" },
  },
  assets: [
    asset("headwaters-1.2.3-linux-arm64.zip"),
    asset("unitycatalog-1.2.3-linux-arm64.zip"),
    asset("luminescent-1.2.3-aarch64-apple-darwin.tar.gz"),
    asset("luminescent-1.2.3-x86_64-unknown-linux-gnu.tar.gz"),
    asset("luminescent-web-1.2.3.tar.gz"),
    asset("luminescent-1.2.2-aarch64-apple-darwin.tar.gz"),
  ],
  ...over,
});

describe("buildManifest", () => {
  test("describes each function from its sources", () => {
    const m = buildManifest(input());
    expect(m.schema).toBe(1);
    expect(m.version).toBe("1.2.3");
    expect(m.commit).toBe("c0ffee");
    expect(m.functions.headwaters).toEqual({
      name: "headwaters (OpenLineage)",
      asset: asset("headwaters-1.2.3-linux-arm64.zip"),
      env: {},
      secrets: [],
      database: "neondb",
      migrate: true,
      oauthResource: "https://headwaters.example",
      triggers: { "headwaters-projection": { function: "headwaters", cron: "*/10 * * * *" } },
      requires: [],
      callers: "neon-auth",
      schemas: [],
    });
    expect(m.auth).toEqual({
      pages: { login: "/a/{auth}/sign-in", consent: "/a/{auth}/consent" },
      cli_client: { name: "luminescent CLI", redirect_uris: ["http://127.0.0.1:8765/callback"] },
    });
    expect(m.functions.unitycatalog?.env).toEqual({ UC_SERVER_CONFIG_YAML: "ui: { serve: false }" });
    expect(m.functions.unitycatalog?.secrets).toEqual(["UC_SERVER_KEK"]);
    expect(m.functions.unitycatalog?.triggers).toEqual({});
  });

  test("lists the CLI by target and the web tarball, of this version only", () => {
    const m = buildManifest(input());
    expect(Object.keys(m.cli).sort()).toEqual(["aarch64-apple-darwin", "x86_64-unknown-linux-gnu"]);
    expect(m.web?.name).toBe("luminescent-web-1.2.3.tar.gz");
  });

  test("names every asset of the release, and no other version's", () => {
    expect(listed(buildManifest(input())).map((a) => a.name).sort()).toEqual([
      "headwaters-1.2.3-linux-arm64.zip",
      "luminescent-1.2.3-aarch64-apple-darwin.tar.gz",
      "luminescent-1.2.3-x86_64-unknown-linux-gnu.tar.gz",
      "luminescent-web-1.2.3.tar.gz",
      "unitycatalog-1.2.3-linux-arm64.zip",
    ]);
  });

  test("keeps only the git-pinned upstreams", () => {
    expect(buildManifest(input()).upstreams).toEqual({
      headwaters: { git: "https://github.com/open-lakehouse/headwaters", rev: "1eee" },
      "unitycatalog-server": {
        git: "https://github.com/open-lakehouse/mangrove",
        rev: "c22b",
        package: "olai-uc-server",
      },
    });
  });

  test("fails on a function without its bundle, facts or OAuth resource", () => {
    expect(() => buildManifest(input({ assets: [] }))).toThrow("headwaters-1.2.3-linux-arm64.zip");
    expect(() => buildManifest(input({ facts: {} }))).toThrow("scripts/function.sh");
    expect(() => buildManifest(input({ resources: {} }))).toThrow("TENANT.resources");
  });

  test("an internal function has no OAuth resource", () => {
    const m = buildManifest(
      input({
        functions: { headwaters: {}, authz: {} },
        internal: new Set(["authz"]),
        facts: {
          headwaters: { secrets: [], database: "neondb", migrate: true },
          authz: { secrets: ["AUTHZ_TOKEN_UNITYCATALOG"], database: "neondb", migrate: true },
        },
        assets: [asset("headwaters-1.2.3-linux-arm64.zip"), asset("authz-1.2.3-linux-arm64.zip")],
      }),
    );
    expect(m.functions.authz).not.toHaveProperty("oauthResource");
    expect(m.functions.authz?.secrets).toEqual(["AUTHZ_TOKEN_UNITYCATALOG"]);
    expect(m.functions.headwaters?.oauthResource).toBe("https://headwaters.example");
  });

  test("covers every function release.ts ships, and its buckets", () => {
    const slugs = Object.keys(release.functions);
    const assets = slugs.map((s) => asset(`${s}-1.2.3-linux-arm64.zip`));
    const facts = Object.fromEntries(
      slugs.map((s) => [s, { secrets: [...Object.keys(OPTIONAL_SECRETS[s] ?? {})], database: "neondb", migrate: false }]),
    );
    const m = buildManifest({ ...thisReleaseInput(), facts: { ...facts, authz: { ...facts.authz!, secrets: ["X"] } }, assets });
    expect(Object.keys(m.functions)).toEqual(slugs);
    expect(m.functions.headwaters?.triggers).toHaveProperty("headwaters-projection");
    expect(m.buckets).toEqual({ lakehouse: {} });
  });

  test("a caller's secret on another function is listed only while the caller ships and lists it", () => {
    const m = buildManifest(
      input({
        functions: { headwaters: {}, unitycatalog: {}, authz: {} },
        internal: new Set(["authz"]),
        facts: {
          headwaters: { secrets: [], database: "neondb", migrate: true },
          unitycatalog: { secrets: ["UC_SERVER_KEK", "AUTHZ_TOKEN_UNITYCATALOG"], database: "unitycatalog", migrate: true },
          authz: {
            secrets: [
              "AUTHZ_TOKEN_UNITYCATALOG@unitycatalog",
              // Ships, but doesn't ask authz.
              "AUTHZ_TOKEN_HEADWATERS@headwaters",
              // Not shipped.
              "AUTHZ_TOKEN_OPENSHARING@opensharing",
              "PLAIN",
            ],
            database: "neondb",
            migrate: true,
          },
        },
        assets: [
          asset("headwaters-1.2.3-linux-arm64.zip"),
          asset("unitycatalog-1.2.3-linux-arm64.zip"),
          asset("authz-1.2.3-linux-arm64.zip"),
        ],
      }),
    );
    expect(m.functions.authz?.secrets).toEqual(["AUTHZ_TOKEN_UNITYCATALOG", "PLAIN"]);
    expect(m.functions.unitycatalog?.secrets).toEqual(["UC_SERVER_KEK", "AUTHZ_TOKEN_UNITYCATALOG"]);
  });

  test("this release's secrets name no function it doesn't ship (scripts/function.sh)", () => {
    const m = buildManifest(thisReleaseInput());
    expect(m.functions.authz?.secrets).toEqual(["AUTHZ_TOKEN_UNITYCATALOG", "AUTHZ_TOKEN_WORKGRAPH"]);
    for (const f of Object.values(m.functions)) {
      for (const secret of f.secrets) expect(secret).not.toContain("@");
    }
  });

  test("says which functions a function requires (#304)", () => {
    const fns = {
      headwaters: {},
      authz: {},
      unitycatalog: { env: { AUTHZ_URL: "${AUTHZ_FUNCTION_URL}" } },
    };
    const base = {
      functions: fns,
      internal: new Set(["authz"]),
      resources: { headwaters: "https://headwaters.example", unitycatalog: "https://uc.example" },
      facts: Object.fromEntries(
        Object.keys(fns).map((s) => [s, { secrets: s === "authz" ? ["T"] : [], database: "neondb", migrate: false }]),
      ),
      assets: Object.keys(fns).map((s) => asset(`${s}-1.2.3-linux-arm64.zip`)),
    };
    const m = buildManifest(input({ ...base, requires: { unitycatalog: ["authz", "authz"] } }));
    expect(m.functions.unitycatalog?.requires).toEqual(["authz"]);
    expect(m.functions.headwaters?.requires).toEqual([]);
    expect(m.functions.authz?.requires).toEqual([]);

    // An env reference must be declared, and a requirement must ship.
    expect(() => buildManifest(input(base))).toThrow("REQUIRES doesn't list 'authz'");
    expect(() => buildManifest(input({ ...base, requires: { unitycatalog: ["authz", "opensharing"] } }))).toThrow(
      "requires 'opensharing', which the release doesn't ship",
    );
    expect(() => buildManifest(input({ ...base, requires: { unitycatalog: ["authz"], authz: ["authz"] } }))).toThrow(
      "requires itself",
    );
    expect(() => buildManifest(input({ ...base, requires: { unitycatalog: ["authz"], opensharing: ["authz"] } }))).toThrow(
      "REQUIRES names 'opensharing'",
    );
  });

  test("this release: every function URL is required", () => {
    for (const [slug, fn] of Object.entries(release.functions) as [string, { env?: Record<string, string> }][]) {
      for (const ref of functionUrlRefs(fn.env)) expect(REQUIRES[slug] ?? []).toContain(ref);
    }
  });

  test("migrates authz first, then each function that migrates, in release order", () => {
    expect(buildManifest(input()).steps).toEqual([
      { phase: "migrate", function: "headwaters", argv: ["luminescent-migrate", "headwaters"], env: { DATABASE_URL: "direct-url" } },
      { phase: "migrate", function: "unitycatalog", argv: ["luminescent-migrate", "unitycatalog"], env: { DATABASE_URL: "direct-url" } },
    ]);
    const steps = migrateSteps({ headwaters: { migrate: true }, opensharing: { migrate: false }, authz: { migrate: true } });
    expect(steps.map((s) => s.function)).toEqual(["authz", "headwaters"]);
    expect(steps[0]?.argv).toEqual(["luminescent-migrate", "authz"]);
  });

  test("this release: authz's migrations run first, and only migrating functions get a step", () => {
    process.chdir(join(import.meta.dir, ".."));
    const slugs = Object.keys(release.functions);
    const facts = Object.fromEntries(slugs.map((s) => [s, functionFacts(s)]));
    const steps = migrateSteps(facts);
    expect(steps[0]?.function).toBe("authz");
    expect(steps.map((s) => s.function).sort()).toEqual(slugs.filter((s) => facts[s]?.migrate).sort());
  });

  test("every function says how it authenticates its callers", () => {
    expect(() => buildManifest(input({ callers: { headwaters: "neon-auth" } }))).toThrow(
      "CALLERS says nothing about 'unitycatalog'",
    );
    expect(() =>
      buildManifest(input({ resources: { headwaters: "https://headwaters.example" }, internal: new Set(["unitycatalog"]) })),
    ).toThrow("'unitycatalog' authenticates its callers with Neon Auth, but has no OAuth resource");
    // A token per caller needs the tokens.
    expect(() =>
      buildManifest(input({ callers: { headwaters: "neon-auth", unitycatalog: "token" }, facts: {
        headwaters: { secrets: [], database: "neondb", migrate: true },
        unitycatalog: { secrets: [], database: "unitycatalog", migrate: true },
      } })),
    ).toThrow("holds no secrets");
    expect(() => buildManifest(input({ callers: { ...input().callers, workgraph: "token" } }))).toThrow(
      "callers names 'workgraph'",
    );
  });

  test("marks the secrets a function runs without, and only its own", () => {
    const m = buildManifest(input({ optionalSecrets: { unitycatalog: { UC_SERVER_KEK: "nothing" } } }));
    expect(m.functions.unitycatalog?.optionalSecrets).toEqual({ UC_SERVER_KEK: "nothing" });
    expect(m.functions.headwaters).not.toHaveProperty("optionalSecrets");
    expect(() => buildManifest(input({ optionalSecrets: { unitycatalog: { NEON_API_KEY: "vending" } } }))).toThrow(
      "holds no secret 'NEON_API_KEY'",
    );
  });

  test("a function reading a schema another's step migrates must require it (trestle#520)", () => {
    const fns = { authz: {}, workgraph: {}, unitycatalog: {} };
    const base: Partial<ManifestInput> = {
      functions: fns,
      triggers: {},
      internal: new Set(["authz"]),
      resources: { workgraph: "https://wg.example", unitycatalog: "https://uc.example" },
      callers: { authz: "token", workgraph: "neon-auth", unitycatalog: "neon-auth" },
      facts: {
        authz: { secrets: ["T"], database: "neondb", migrate: true },
        workgraph: { secrets: [], database: "workgraph", migrate: true },
        unitycatalog: { secrets: [], database: "unitycatalog", migrate: true },
      },
      migrates: { authz: ["authz", "luminescent"] },
      reads: { authz: ["authz"], workgraph: ["authz"], unitycatalog: ["authz"] },
      assets: Object.keys(fns).map((s) => asset(`${s}-1.2.3-linux-arm64.zip`)),
    };
    const m = buildManifest(input({ ...base, requires: { workgraph: ["authz"], unitycatalog: ["authz"] } }));
    expect(m.steps[0]).toEqual({
      phase: "migrate",
      function: "authz",
      argv: ["luminescent-migrate", "authz"],
      env: { DATABASE_URL: "direct-url" },
      schemas: ["authz", "luminescent"],
    });
    expect(m.steps[1]).not.toHaveProperty("schemas");
    expect(m.functions.workgraph?.schemas).toEqual(["authz"]);

    // v0.0.8's manifest: workgraph read authz without requiring it.
    expect(() => buildManifest(input({ ...base, requires: { unitycatalog: ["authz"] } }))).toThrow(
      "'workgraph' reads schema 'authz', which 'authz''s step migrates, but REQUIRES doesn't list 'authz'",
    );
    // Through another function is enough.
    expect(() =>
      buildManifest(input({ ...base, requires: { workgraph: ["unitycatalog"], unitycatalog: ["authz"] } })),
    ).not.toThrow();
    // One owner per schema.
    expect(() =>
      buildManifest(input({ ...base, requires: { workgraph: ["authz"], unitycatalog: ["authz"] }, migrates: { authz: ["authz"], workgraph: ["authz"] } })),
    ).toThrow("migrated by both 'authz' and 'workgraph'");
  });

  test("this release: wherever a function reading authz is deployed, authz's migrations run", () => {
    const m = buildManifest(thisReleaseInput());
    const readers = Object.entries(m.functions).filter(([, f]) => f.schemas.includes("authz")).map(([s]) => s);
    expect(readers.sort()).toEqual(["authz", "headwaters", "unitycatalog", "workgraph"]);
    for (const slug of readers) {
      expect(slug === "authz" || requiresClosure(slug, m.functions).has("authz")).toBe(true);
      // trestle deploys a function with what it requires, and runs only the
      // deployed functions' steps (`steps_for`).
      const deployed = new Set([slug, ...requiresClosure(slug, m.functions)]);
      const ran = m.steps.filter((step) => deployed.has(step.function));
      expect(ran[0]?.schemas).toContain("authz");
    }
    expect(Object.keys(READS).sort()).toEqual(Object.keys(release.functions).sort());
  });

  test("this release: every function says how it authenticates its callers", () => {
    const m = buildManifest(thisReleaseInput());
    expect(Object.keys(CALLERS).sort()).toEqual(Object.keys(release.functions).sort());
    for (const [slug, f] of Object.entries(m.functions) as [string, Manifest["functions"][string]][]) {
      if (f.callers === "neon-auth") expect(f.oauthResource, slug).toBeTruthy();
      else expect(f.secrets.length, slug).toBeGreaterThan(0);
    }
    expect(m.functions.unitycatalog?.optionalSecrets).toEqual({ NEON_API_KEY: "credential vending" });
    expect(REQUIRES.unitycatalog).toEqual(["authz"]);
    // workgraph's grants ship with it (authz groups): its secrets are its
    // caller secret for authz, the same as authz's, and the interim apps
    // token, which is optional.
    expect(m.functions.workgraph?.secrets).toEqual(["FACTORY_MCP_APP_TOKENS", "AUTHZ_TOKEN_WORKGRAPH"]);
    expect(m.functions.workgraph?.env?.AUTHZ_URL).toBe("${AUTHZ_FUNCTION_URL}");
    expect(Object.keys(m.functions.workgraph?.optionalSecrets ?? {})).toEqual(["FACTORY_MCP_APP_TOKENS"]);
  });

  test("no buckets is an empty map", () => {
    expect(buildManifest(input()).buckets).toEqual({});
  });
});

test("sums are sha256sum's format, sorted by name", () => {
  expect(sums([asset("b"), asset("a")])).toBe(`${"ab".repeat(32)}  a\n${"ab".repeat(32)}  b\n`);
});
