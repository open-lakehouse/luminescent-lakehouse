// The release manifest: `bun test ./scripts` (`just tooling-test`).

import { describe, expect, test } from "bun:test";
import { NO_OAUTH_RESOURCE, release, REQUIRES, TENANT } from "../release.ts";
import { join } from "node:path";
import {
  type Asset,
  buildManifest,
  functionFacts,
  functionUrlRefs,
  listed,
  type ManifestInput,
  migrateSteps,
  sums,
} from "./manifest.ts";

const asset = (name: string): Asset => ({ name, sha256: "ab".repeat(32), size: 1 });

const input = (over: Partial<ManifestInput> = {}): ManifestInput => ({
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
    const facts = Object.fromEntries(slugs.map((s) => [s, { secrets: [], database: "neondb", migrate: false }]));
    const m = buildManifest(
      input({
        functions: release.functions,
        triggers: release.triggers,
        buckets: release.buckets,
        resources: TENANT.resources,
        internal: NO_OAUTH_RESOURCE,
        requires: REQUIRES,
        facts,
        assets,
      }),
    );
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
    process.chdir(join(import.meta.dir, ".."));
    const slugs = Object.keys(release.functions);
    const facts = Object.fromEntries(slugs.map((s) => [s, functionFacts(s)]));
    const m = buildManifest(
      input({
        functions: release.functions,
        triggers: release.triggers,
        resources: TENANT.resources,
        internal: NO_OAUTH_RESOURCE,
        requires: REQUIRES,
        facts,
        assets: slugs.map((s) => asset(`${s}-1.2.3-linux-arm64.zip`)),
      }),
    );
    expect(m.functions.authz?.secrets).toEqual(["AUTHZ_TOKEN_UNITYCATALOG"]);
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
      facts: Object.fromEntries(Object.keys(fns).map((s) => [s, { secrets: [], database: "neondb", migrate: false }])),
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

  test("this release: unitycatalog requires authz, and every function URL is required", () => {
    expect(REQUIRES.unitycatalog).toEqual(["authz"]);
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

  test("no buckets is an empty map", () => {
    expect(buildManifest(input()).buckets).toEqual({});
  });
});

test("sums are sha256sum's format, sorted by name", () => {
  expect(sums([asset("b"), asset("a")])).toBe(`${"ab".repeat(32)}  a\n${"ab".repeat(32)}  b\n`);
});
