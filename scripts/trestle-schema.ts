// The JSON Schemas trestle publishes for the files a release and a deploy
// repository exchange with it (olai-stack-topology's `schema/`): the
// distribution manifest (`distribution.v1.schema.json`, what
// scripts/manifest.ts writes) and the deploy config
// (`deploy-config.v1.schema.json`, deploy.toml). Always the copy at the
// trestle release this repository deploys with (scripts/trestle.ts), from
// GitHub at its commit.

import { TRESTLE_COMMIT, TRESTLE_REPOSITORY } from "./trestle.ts";

const SCHEMA_DIR = "crates/stack-topology/schema";

/** The schema `name` (e.g. `distribution.v1.schema.json`) at the pinned trestle. */
export async function trestleSchema(name: string): Promise<Record<string, unknown>> {
  const url = `https://raw.githubusercontent.com/${TRESTLE_REPOSITORY}/${TRESTLE_COMMIT}/${SCHEMA_DIR}/${name}`;
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url}: ${response.status}`);
  return (await response.json()) as Record<string, unknown>;
}
