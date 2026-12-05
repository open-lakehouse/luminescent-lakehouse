// This repository's release as scripts/manifest.ts reads it (release.ts and
// scripts/function.sh), for the tooling tests: `bun test ./scripts`.

import { join } from "node:path";
import {
  CALLERS,
  MIGRATES,
  NO_OAUTH_RESOURCE,
  OPTIONAL_SECRETS,
  READS,
  REQUIRES,
  release,
  releaseAuth,
  TENANT,
} from "../release.ts";
import { type Asset, functionAsset, functionFacts, type ManifestInput } from "./manifest.ts";

export const asset = (name: string): Asset => ({ name, sha256: "ab".repeat(32), size: 1 });

/** The manifest input of this release at `version`, with a stand-in asset for each function. */
export function thisReleaseInput(version = "1.2.3", extra: Asset[] = []): ManifestInput {
  process.chdir(join(import.meta.dir, ".."));
  const slugs = Object.keys(release.functions);
  return {
    version,
    commit: "c0ffee",
    functions: release.functions,
    triggers: release.triggers,
    buckets: release.buckets,
    resources: TENANT.resources,
    internal: NO_OAUTH_RESOURCE,
    requires: REQUIRES,
    callers: CALLERS,
    reads: READS,
    migrates: MIGRATES,
    optionalSecrets: OPTIONAL_SECRETS,
    auth: releaseAuth(TENANT),
    facts: Object.fromEntries(slugs.map((s) => [s, functionFacts(s)])),
    dependencies: {},
    assets: [...slugs.map((s) => asset(functionAsset(s, version))), ...extra],
  };
}
