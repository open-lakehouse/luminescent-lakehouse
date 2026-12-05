// The release manifest and deploy.toml against the JSON Schemas trestle
// publishes for them, at the trestle release this repository deploys with
// (scripts/trestle.ts), and that release pinned the same everywhere: `bun test
// ./scripts` (`just tooling-test`).

import { beforeAll, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import Ajv2020, { type ValidateFunction } from "ajv/dist/2020.js";
import { buildManifest } from "./manifest.ts";
import { asset, thisReleaseInput } from "./this-release.ts";
import { TRESTLE_COMMIT, TRESTLE_REPOSITORY, TRESTLE_VERSION } from "./trestle.ts";
import { trestleSchema } from "./trestle-schema.ts";

const ROOT = join(import.meta.dir, "..");
// Formats (`uint32`, `double`) are schemars annotations; the ranges carry the checks.
const ajv = new Ajv2020({ allErrors: true, strict: false, validateFormats: false });
const errors = (validate: ValidateFunction, value: unknown): string[] =>
  validate(value) ? [] : (validate.errors ?? []).map((e) => `${e.instancePath} ${e.message}`);

/** This release's manifest, as scripts/manifest.ts builds it from release.ts and scripts/function.sh. */
function thisRelease() {
  const input = thisReleaseInput("1.2.3", [
    asset("luminescent-1.2.3-aarch64-apple-darwin.tar.gz"),
    asset("luminescent-web-1.2.3.tar.gz"),
  ]);
  // As written to disk.
  return JSON.parse(JSON.stringify(buildManifest(input))) as Record<string, unknown>;
}

describe("manifest.json against trestle's distribution schema", () => {
  let validate: ValidateFunction;
  beforeAll(async () => {
    validate = ajv.compile(await trestleSchema("distribution.v1.schema.json"));
  });

  test("this release's manifest is valid, steps, requires, callers and auth included", () => {
    const m = thisRelease();
    expect(errors(validate, m)).toEqual([]);
    expect((m.steps as unknown[]).length).toBeGreaterThan(0);
    expect(m.auth).toBeDefined();
  });

  test("the schema refuses what trestle's reader would", () => {
    const m = thisRelease();
    const bad = (edit: (v: Record<string, any>) => void) => {
      const v = structuredClone(m) as Record<string, any>;
      edit(v);
      return errors(validate, v).length > 0;
    };
    expect(bad((v) => (v.schema = 2))).toBe(true);
    expect(bad((v) => (v.steps[0].phase = "later"))).toBe(true);
    expect(bad((v) => (v.steps[0].env.DATABASE_URL = "pooled"))).toBe(true);
    expect(bad((v) => (v.steps[0].argv = []))).toBe(true);
    expect(bad((v) => delete v.functions.authz.database)).toBe(true);
    expect(bad((v) => (v.functions.authz.asset.sha256 = "x"))).toBe(true);
    expect(bad((v) => (v.functions.authz.callers = "anyone"))).toBe(true);
    expect(bad((v) => (v.auth.pages.login = "sign-in"))).toBe(true);
    // T1's fields (olai-trestle v0.0.46): schema names, and a reason per optional secret.
    expect(bad((v) => (v.steps[0].schemas = ["Authz"]))).toBe(true);
    expect(bad((v) => (v.functions.workgraph.schemas = ["1x"]))).toBe(true);
    expect(bad((v) => (v.functions.unitycatalog.optionalSecrets = ["NEON_API_KEY"]))).toBe(true);
    // Unknown fields are additions within schema 1.
    expect(bad((v) => (v.later = true))).toBe(false);
  });
});

describe("deploy.toml against trestle's deploy config schema", () => {
  test("this repository's deploy.toml is valid, and authz_reset is gone", async () => {
    const validate = ajv.compile(await trestleSchema("deploy-config.v1.schema.json"));
    const config = Bun.TOML.parse(readFileSync(join(ROOT, "deploy.toml"), "utf8")) as Record<string, any>;
    expect(errors(validate, config)).toEqual([]);
    const reset = structuredClone(config);
    reset.branches[1].authz_reset = "legacy";
    expect(errors(validate, reset).length).toBeGreaterThan(0);
  });
});

describe("the trestle release, pinned the same everywhere", () => {
  const files = [
    ...[...new Bun.Glob(".github/workflows/*.yml").scanSync(ROOT)],
    "docs/deployment.md",
    "AGENTS.md",
  ];

  test("every use of its deploy action is the pinned commit, labelled with its version", () => {
    const uses = files.flatMap((f) =>
      [...readFileSync(join(ROOT, f), "utf8").matchAll(/open-lakehouse\/trestle\/deploy@([0-9a-f]+)(?:\s+#\s+(\S+))?/g)].map(
        (m) => ({ f, commit: m[1], label: m[2] }),
      ),
    );
    expect(uses.length).toBeGreaterThan(0);
    for (const u of uses) {
      expect(u, u.f).toEqual({ f: u.f, commit: TRESTLE_COMMIT, label: `olai-trestle-v${TRESTLE_VERSION}` });
    }
  });

  test("every trestle-version is the pinned release", () => {
    const versions = files.flatMap((f) =>
      [...readFileSync(join(ROOT, f), "utf8").matchAll(/trestle-version:\s*"?([0-9.]+)"?/g)].map((m) => ({ f, v: m[1] })),
    );
    expect(versions.length).toBeGreaterThan(0);
    for (const { f, v } of versions) expect({ f, v }).toEqual({ f, v: TRESTLE_VERSION });
  });

  test("the pin is trestle's", () => {
    expect(TRESTLE_REPOSITORY).toBe("open-lakehouse/trestle");
    expect(TRESTLE_COMMIT).toMatch(/^[0-9a-f]{40}$/);
  });
});
