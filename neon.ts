// What `neon deploy` applies to a branch of this repository's lakehouse. It is
// a deploy repository like any other (docs/deployment.md, "Deploying from your
// own repository"): `luminescent deploy <branch>` fetches the release into
// `.luminescent/` (CI and `just deploy`: the one built from this commit,
// `--release <version> --assets target/release-assets`), migrates the branch,
// runs `neon deploy` on this file, and configures Neon Auth after it.
//
// The functions, triggers, buckets and branch policy come from
// `.luminescent/lakehouse.ts`, rendered from the release's manifest, which
// release.ts defines; the branch policy is luminescent.toml's `[[branches]]`.
// `deployment` (release.ts) adds what luminescent.toml can't say: Unity
// Catalog's credential vending on the branch being deployed.

import { defineConfig } from "@neon/config/v1";
import lakehouse from "./.luminescent/lakehouse.ts";
import { deployment } from "./release.ts";

export default defineConfig(deployment(lakehouse, process.env.LUMINESCENT_NEON_BRANCH));
