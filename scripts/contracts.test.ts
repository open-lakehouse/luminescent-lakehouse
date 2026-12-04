// The release manifest and deploy.toml against the JSON Schemas trestle
// publishes for them, at the pinned olai-stack-topology: `bun test ./scripts`
// (`just tooling-test`).

import { beforeAll, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import Ajv2020, { type ValidateFunction } from "ajv/dist/2020.js";
import { NO_OAUTH_RESOURCE, release, REQUIRES, TENANT } from "../release.ts";
import { type Asset, buildManifest, functionFacts, type ManifestInput } from "./manifest.ts";
import { trestleSchema } from "./trestle-schema.ts";

const ROOT = join(import.meta.dir, "..");
// Formats (`uint32`, `double`) are schemars annotations; the ranges carry the checks.
const ajv = new Ajv2020({ allErrors: true, strict: false, validateFormats: false });
const errors = (validate: ValidateFunction, value: unknown): string[] =>
  validate(value) ? [] : (validate.errors ?? []).map((e) => `${e.instancePath} ${e.message}`);

const asset = (name: string): Asset => ({ name, sha256: "ab".repeat(32), size: 1 });

/** This release's manifest, as scripts/manifest.ts builds it from release.ts and scripts/function.sh. */
function thisRelease() {
  process.chdir(ROOT);
  const slugs = Object.keys(release.functions);
  const input: ManifestInput = {
    version: "1.2.3",
    commit: "c0ffee",
    functions: release.functions,
    triggers: release.triggers,
    buckets: release.buckets,
    resources: TENANT.resources,
    internal: NO_OAUTH_RESOURCE,
    requires: REQUIRES,
    facts: Object.fromEntries(slugs.map((s) => [s, functionFacts(s)])),
    dependencies: {},
    assets: [
      ...slugs.map((s) => asset(`${s}-1.2.3-linux-arm64.zip`)),
      asset("luminescent-1.2.3-aarch64-apple-darwin.tar.gz"),
      asset("luminescent-web-1.2.3.tar.gz"),
    ],
  };
  // As written to disk.
  return JSON.parse(JSON.stringify(buildManifest(input))) as Record<string, unknown>;
}

describe("manifest.json against trestle's distribution schema", () => {
  let validate: ValidateFunction;
  beforeAll(async () => {
    validate = ajv.compile(await trestleSchema("distribution.v1.schema.json"));
  });

  test("this release's manifest is valid, steps and requires included", () => {
    const m = thisRelease();
    expect(errors(validate, m)).toEqual([]);
    expect((m.steps as unknown[]).length).toBeGreaterThan(0);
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
