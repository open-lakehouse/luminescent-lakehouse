// What `neon deploy` applies to a branch of this repository's lakehouse. It is
// a deploy repository like any other (docs/deployment.md, "Deploying from your
// own repository"): `trestle deploy <branch>` fetches the release into
// `.trestle/` (CI and `just deploy`: the one built from this commit,
// `--release <version> --assets target/release-assets`), runs its migrations,
// runs `neon deploy` on this file, and configures Neon Auth after it.
//
// The functions, triggers, buckets and branch policy come from
// `.trestle/release.ts`, rendered from the release's manifest, which
// release.ts defines; the branch policy is deploy.toml's `[[branches]]`.
// `deployment` (release.ts) adds what deploy.toml can't say: Unity
// Catalog's credential vending on the branch being deployed, which `trestle
// deploy` names in TRESTLE_NEON_BRANCH.

import { defineConfig } from "@neon/config/v1";
import lakehouse from "./.trestle/release.ts";
import { deployment } from "./release.ts";

export default defineConfig(deployment(lakehouse, process.env.TRESTLE_NEON_BRANCH));
