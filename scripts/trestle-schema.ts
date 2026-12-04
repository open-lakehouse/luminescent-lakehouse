// The JSON Schemas trestle publishes for the files a release and a deploy
// repository exchange with it (olai-stack-topology's `schema/`): the
// distribution manifest (`distribution.v1.schema.json`, what
// scripts/manifest.ts writes) and the deploy config
// (`deploy-config.v1.schema.json`, deploy.toml). Always the copy at the
// olai-stack-topology the root Cargo.toml pins, the one `luminescent` reads
// with: from cargo's git checkout when there is one, else from GitHub at that
// commit.

import { existsSync, readdirSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const ROOT = join(import.meta.dir, "..");
const SCHEMA_DIR = "crates/stack-topology/schema";

/** The trestle repository and commit the root Cargo.toml pins olai-stack-topology to. */
export function pinnedTrestle(): { repository: string; rev: string } {
  const cargo = Bun.TOML.parse(readFileSync(join(ROOT, "Cargo.toml"), "utf8")) as {
    workspace?: { dependencies?: Record<string, { git?: string; rev?: string }> };
  };
  const dep = cargo.workspace?.dependencies?.["olai-stack-topology"];
  const repository = dep?.git?.match(/^https:\/\/github\.com\/([^/]+\/[^/.]+)(\.git)?$/)?.[1];
  if (!repository || !dep?.rev) {
    throw new Error("the root Cargo.toml pins no olai-stack-topology by `git` and `rev`");
  }
  return { repository, rev: dep.rev };
}

/** Cargo's checkout of trestle at `rev`, if it has one. */
function checkout(rev: string): string | undefined {
  const checkouts = join(process.env.CARGO_HOME ?? join(homedir(), ".cargo"), "git", "checkouts");
  if (!existsSync(checkouts)) return undefined;
  for (const dir of readdirSync(checkouts).filter((d) => d.startsWith("trestle-"))) {
    const at = join(checkouts, dir, rev.slice(0, 7));
    if (existsSync(join(at, SCHEMA_DIR))) return at;
  }
  return undefined;
}

/** The schema `name` (e.g. `distribution.v1.schema.json`) at the pinned olai-stack-topology. */
export async function trestleSchema(name: string): Promise<Record<string, unknown>> {
  const { repository, rev } = pinnedTrestle();
  const local = checkout(rev);
  if (local) return JSON.parse(readFileSync(join(local, SCHEMA_DIR, name), "utf8"));
  const url = `https://raw.githubusercontent.com/${repository}/${rev}/${SCHEMA_DIR}/${name}`;
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url}: ${response.status}`);
  return (await response.json()) as Record<string, unknown>;
}
