// Writes a release's `manifest.json`: what a deployer's tooling needs to know
// about each function the release ships, next to the assets themselves
// (docs/deployment.md, "Release assets"). Its format is trestle's distribution
// manifest (olai-stack-topology's `distribution`, schema 1), whose published
// JSON Schema `bun test ./scripts` validates it against. Each fact has one
// source:
//
// - release.ts: the functions, their `env` and triggers, the buckets,
//   `REQUIRES` (the functions each one needs deployed beside it), `CALLERS`
//   (how each authenticates its callers), `READS` and `MIGRATES` (the schemas
//   each reads, and those its step migrates), `OPTIONAL_SECRETS`, and
//   `releaseAuth` (the sign-in pages and the CLI's client);
// - `TENANT.resources` in release.ts: each function's OAuth resource, except
//   for `NO_OAUTH_RESOURCE` (those only other functions call, and those on
//   their own bearer tokens);
// - scripts/function.sh: its secrets, its database, whether it migrates, and
//   so the release's `migrate` steps;
// - the checked-out commit (`git rev-parse HEAD`, else GITHUB_SHA);
// - the root Cargo.toml: the upstream pins the release was built from;
// - the assets in the directory: their names and sha256.
//
// Usage: bun scripts/manifest.ts <version> <assets-dir>
// (`just release-assets`, deploy.yml's release job, and neon-deploy.yml's
// deploy, which deploys the release built from its commit with `trestle
// deploy`).

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

/** Bumped on any change a reader must handle; additions don't bump it. */
export const MANIFEST_SCHEMA = 1;

export const MANIFEST = "manifest.json";
export const SUMS = "SHA256SUMS";

/** A file attached to the release. */
export interface Asset {
  name: string;
  sha256: string;
  size: number;
}

/** What scripts/function.sh says about a function. */
export interface FunctionFacts {
  /**
   * Env vars set once per branch, never in release.ts. `NAME@fn` is `fn`'s
   * own secret, set on this function too (authz's per-caller tokens): the
   * manifest lists it only while `fn` ships and lists `NAME` itself.
   */
  secrets: string[];
  /** The database it lives in on the branch; created when missing. */
  database: string;
  /** Whether `luminescent-migrate <slug>` runs before every deploy (its `migrate` step). */
  migrate: boolean;
}

export interface ManifestFunction extends FunctionFacts {
  name?: string;
  /** The zipped `dist/` that `neon deploy` ships, unbundled. */
  asset: Asset;
  /** Non-secret env, as release.ts deploys it. */
  env: Record<string, string>;
  /**
   * The `aud` of the tokens it accepts. Absent for a function with no OAuth
   * resource (release.ts's `NO_OAUTH_RESOURCE`: `authz`, which only the
   * other functions call).
   */
  oauthResource?: string;
  /** release.ts's triggers that call it, by name. */
  triggers: Record<string, unknown>;
  /**
   * The functions it doesn't work without (release.ts's `REQUIRES`), sorted:
   * a deployment of it has to ship them too. Added within schema 1 after v0.0.7;
   * a reader of an older manifest takes it as empty.
   */
  requires: string[];
  /** How it authenticates its callers (release.ts's `CALLERS`). */
  callers: Callers;
  /** The schemas it reads, its own included (release.ts's `READS`), sorted. */
  schemas: string[];
  /** The secrets it runs without, each with what needs it (release.ts's `OPTIONAL_SECRETS`). */
  optionalSecrets?: Record<string, string>;
}

/**
 * How a function authenticates its callers: the branch's Neon Auth (tokens
 * for its `oauthResource`, or `olk_` API keys), or a token per caller held as
 * its secrets.
 */
export type Callers = "neon-auth" | "token";

/** The manifest's `auth`: the sign-in pages under the web origin, and the CLI's client. */
export interface ReleaseAuth {
  pages: { login: string; consent: string };
  cli_client: { name: string; redirect_uris: string[] };
}

/**
 * A command a deploy runs for a function of the release (trestle's
 * distribution `Step`): a program from the release's CLI tarball, with the
 * env it reads. It runs only when its function is deployed; steps run in
 * order within a phase.
 */
export interface Step {
  phase: "migrate" | "post-apply";
  function: string;
  /** The program (a plain name in the CLI tarball) and its arguments. */
  argv: string[];
  /** What the deploy sets each variable to: `direct-url`, the branch's direct connection string. */
  env: Record<string, "direct-url">;
  /** The schemas it migrates, which its function owns (release.ts's `MIGRATES`). */
  schemas?: string[];
}

/** The migrator in the CLI tarball: `luminescent-migrate <fn|authz>`. */
export const MIGRATOR = "luminescent-migrate";

/**
 * The function whose schema (`authz`) the others' grants and keys live in:
 * migrated first.
 */
export const SHARED_SCHEMA_OWNER = "authz";

export interface Manifest {
  schema: number;
  version: string;
  commit?: string;
  /** The service crates the addons and migrations are built from. */
  upstreams: Record<string, { git: string; rev: string; package?: string }>;
  functions: Record<string, ManifestFunction>;
  /** The buckets the functions need on every branch, as `@neon/config` declares them. */
  buckets: Record<string, Record<string, unknown>>;
  /** `luminescent-<version>-<target>.tar.gz`: luminescent, luminescent-migrate and luminescent-admin, by target. */
  cli: Record<string, Asset>;
  /** `luminescent-web-<version>.tar.gz`: the self-hostable auth pages. */
  web?: Asset;
  /** The deploy steps, in order: each migrating function's migrations, `authz`'s first. */
  steps: Step[];
  auth: ReleaseAuth;
}

interface NeonFunction {
  name?: string;
  env?: Record<string, string>;
}

interface NeonTrigger {
  function?: string;
}

export interface ManifestInput {
  version: string;
  commit?: string;
  functions: Record<string, NeonFunction>;
  triggers: Record<string, NeonTrigger>;
  buckets?: Record<string, Record<string, unknown>>;
  resources: Record<string, string>;
  /** release.ts's `NO_OAUTH_RESOURCE`. */
  internal: ReadonlySet<string>;
  /** release.ts's `REQUIRES`; none when absent. */
  requires?: Readonly<Record<string, readonly string[]>>;
  /** release.ts's `CALLERS`: every function needs one. */
  callers: Readonly<Record<string, Callers>>;
  /** release.ts's `READS`; none when absent. */
  reads?: Readonly<Record<string, readonly string[]>>;
  /** release.ts's `MIGRATES`; none when absent. */
  migrates?: Readonly<Record<string, readonly string[]>>;
  /** release.ts's `OPTIONAL_SECRETS`; none when absent. */
  optionalSecrets?: Readonly<Record<string, Readonly<Record<string, string>>>>;
  /** release.ts's `releaseAuth()`. */
  auth: ReleaseAuth;
  facts: Record<string, FunctionFacts>;
  /** The root Cargo.toml's `[workspace.dependencies]`. */
  dependencies: Record<string, unknown>;
  assets: Asset[];
}

export const functionAsset = (slug: string, version: string): string =>
  `${slug}-${version}-linux-arm64.zip`;
export const webAsset = (version: string): string => `luminescent-web-${version}.tar.gz`;
const cliRe = (version: string): RegExp =>
  new RegExp(`^luminescent-${version.replace(/[.+]/g, "\\$&")}-(.+)\\.tar\\.gz$`);

/** The functions an env refers to as `${<SLUG>_FUNCTION_URL}` (render.rs's rule), by slug. */
export function functionUrlRefs(env: Record<string, string> | undefined): string[] {
  const refs = Object.values(env ?? {}).flatMap((v) =>
    [...v.matchAll(/\$\{([A-Za-z0-9_-]+)_FUNCTION_URL\}/g)].map((m) => (m[1] ?? "").toLowerCase()),
  );
  return [...new Set(refs)].toSorted();
}

/**
 * The release's `migrate` steps: `luminescent-migrate <fn>` over the branch's
 * direct connection string for each function that migrates, `authz` first
 * (the others' grants and keys are in its schema), then the rest in release
 * order.
 */
export function migrateSteps(
  functions: Record<string, { migrate: boolean }>,
  migrates: Readonly<Record<string, readonly string[]>> = {},
): Step[] {
  const migrating = Object.keys(functions).filter((slug) => functions[slug]?.migrate);
  const ordered = [
    ...migrating.filter((slug) => slug === SHARED_SCHEMA_OWNER),
    ...migrating.filter((slug) => slug !== SHARED_SCHEMA_OWNER),
  ];
  return ordered.map((slug) => {
    const schemas = [...(migrates[slug] ?? [])].toSorted();
    return {
      phase: "migrate",
      function: slug,
      argv: [MIGRATOR, slug],
      env: { DATABASE_URL: "direct-url" },
      ...(schemas.length ? { schemas } : {}),
    };
  });
}

/** The functions `slug` requires, directly or through another (itself excluded). */
export function requiresClosure(slug: string, functions: Record<string, { requires: string[] }>): Set<string> {
  const closure = new Set<string>();
  const todo = [slug];
  for (let next = todo.pop(); next !== undefined; next = todo.pop()) {
    for (const r of functions[next]?.requires ?? []) {
      if (r !== slug && !closure.has(r)) {
        closure.add(r);
        todo.push(r);
      }
    }
  }
  return closure;
}

/**
 * Trestle's rule for the steps (olai-stack-topology's `check_schema_owners`):
 * a step runs only when its own function is deployed, so each schema a step
 * migrates has one owner, and a function that reads it is that owner or
 * requires it.
 */
export function checkSchemaOwners(m: Pick<Manifest, "functions" | "steps">): void {
  const owners = new Map<string, string>();
  for (const step of m.steps) {
    for (const schema of step.schemas ?? []) {
      const owner = owners.get(schema);
      if (owner !== undefined && owner !== step.function) {
        throw new Error(`MIGRATES: schema '${schema}' is migrated by both '${owner}' and '${step.function}' (release.ts)`);
      }
      owners.set(schema, step.function);
    }
  }
  for (const [slug, fn] of Object.entries(m.functions)) {
    const required = requiresClosure(slug, m.functions);
    for (const schema of fn.schemas) {
      const owner = owners.get(schema);
      if (owner !== undefined && owner !== slug && !required.has(owner)) {
        throw new Error(
          `'${slug}' reads schema '${schema}', which '${owner}''s step migrates, but REQUIRES doesn't list '${owner}' for it, so a deployment of '${slug}' alone would never migrate it (release.ts)`,
        );
      }
    }
  }
}

/** `slug`'s `requires`: sorted, each a function of the release, and covering its env's function URLs. */
function requiresOf(slug: string, input: ManifestInput): string[] {
  const requires = [...new Set(input.requires?.[slug] ?? [])].toSorted();
  for (const r of requires) {
    if (r === slug) throw new Error(`REQUIRES: '${slug}' requires itself (release.ts)`);
    if (!(r in input.functions)) {
      throw new Error(`REQUIRES: '${slug}' requires '${r}', which the release doesn't ship (release.ts)`);
    }
  }
  for (const ref of functionUrlRefs(input.functions[slug]?.env)) {
    if (!requires.includes(ref)) {
      throw new Error(`'${slug}''s env refers to '${ref}''s URL, but REQUIRES doesn't list '${ref}' for it (release.ts)`);
    }
  }
  return requires;
}

export function buildManifest(input: ManifestInput): Manifest {
  const { version } = input;
  const byName = new Map(input.assets.map((a) => [a.name, a]));
  for (const slug of Object.keys(input.requires ?? {})) {
    if (!(slug in input.functions)) throw new Error(`REQUIRES names '${slug}', which the release doesn't ship (release.ts)`);
  }

  const functions: Record<string, ManifestFunction> = {};
  for (const [slug, fn] of Object.entries(input.functions)) {
    const asset = byName.get(functionAsset(slug, version));
    if (!asset) throw new Error(`no ${functionAsset(slug, version)} for function '${slug}'`);
    const facts = input.facts[slug];
    if (!facts) throw new Error(`scripts/function.sh has nothing for function '${slug}'`);
    const oauthResource = input.resources[slug];
    if (!oauthResource && !input.internal.has(slug)) {
      throw new Error(`TENANT.resources has no OAuth resource for '${slug}' (release.ts)`);
    }
    const callers = input.callers[slug];
    if (!callers) throw new Error(`CALLERS says nothing about '${slug}' (release.ts)`);
    if (callers === "neon-auth" && !oauthResource) {
      throw new Error(`'${slug}' authenticates its callers with Neon Auth, but has no OAuth resource (release.ts)`);
    }
    const secrets = shippedSecrets(facts.secrets, input);
    if (callers === "token" && secrets.length === 0) {
      throw new Error(`'${slug}' authenticates its callers with a token each, but holds no secrets (scripts/function.sh)`);
    }
    const optionalSecrets = input.optionalSecrets?.[slug];
    for (const name of Object.keys(optionalSecrets ?? {})) {
      if (!secrets.includes(name)) {
        throw new Error(`OPTIONAL_SECRETS: '${slug}' holds no secret '${name}' (release.ts, scripts/function.sh)`);
      }
    }
    functions[slug] = {
      ...(fn.name ? { name: fn.name } : {}),
      asset,
      env: fn.env ?? {},
      ...facts,
      secrets,
      ...(oauthResource ? { oauthResource } : {}),
      triggers: Object.fromEntries(
        Object.entries(input.triggers).filter(([, t]) => t.function === slug),
      ),
      requires: requiresOf(slug, input),
      callers,
      schemas: [...new Set(input.reads?.[slug] ?? [])].toSorted(),
      ...(optionalSecrets && Object.keys(optionalSecrets).length ? { optionalSecrets: { ...optionalSecrets } } : {}),
    };
  }
  for (const map of ["callers", "reads", "migrates", "optionalSecrets"] as const) {
    for (const slug of Object.keys(input[map] ?? {})) {
      if (!(slug in input.functions)) throw new Error(`${map} names '${slug}', which the release doesn't ship (release.ts)`);
    }
  }

  const cli: Record<string, Asset> = {};
  for (const asset of input.assets) {
    const target = cliRe(version).exec(asset.name)?.[1];
    if (target) cli[target] = asset;
  }

  const upstreams: Manifest["upstreams"] = {};
  for (const [key, dep] of Object.entries(input.dependencies)) {
    if (typeof dep !== "object" || dep === null) continue;
    const { git, rev, package: pkg } = dep as { git?: string; rev?: string; package?: string };
    if (git && rev) upstreams[key] = { git, rev, ...(pkg ? { package: pkg } : {}) };
  }

  const web = byName.get(webAsset(version));
  const steps = migrateSteps(functions, input.migrates);
  checkSchemaOwners({ functions, steps });
  return {
    schema: MANIFEST_SCHEMA,
    version,
    ...(input.commit ? { commit: input.commit } : {}),
    upstreams,
    functions,
    buckets: input.buckets ?? {},
    cli,
    ...(web ? { web } : {}),
    steps,
    auth: input.auth,
  };
}

/**
 * `secrets`, with each `NAME@fn` kept as `NAME` only while the release ships
 * `fn` and `fn` lists `NAME` itself: authz's token for a caller that isn't
 * shipped, or doesn't call it yet, is no secret of this release.
 */
function shippedSecrets(secrets: string[], input: ManifestInput): string[] {
  return secrets.flatMap((secret) => {
    const [name, owner] = secret.split("@") as [string, string | undefined];
    if (owner === undefined) return [secret];
    return owner in input.functions && input.facts[owner]?.secrets.includes(name) ? [name] : [];
  });
}

/** Every asset the manifest names. */
export function listed(m: Manifest): Asset[] {
  return [...Object.values(m.functions).map((f) => f.asset), ...Object.values(m.cli), ...(m.web ? [m.web] : [])];
}

/** `sha256sum`'s format, which `sha256sum -c` and `shasum -a 256 -c` check. */
export function sums(assets: Asset[]): string {
  return [...assets]
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((a) => `${a.sha256}  ${a.name}\n`)
    .join("");
}

/** The files in `dir`, but for those named in `except`. */
function readAssets(dir: string, except: string[]): Asset[] {
  return readdirSync(dir)
    .filter((name) => !except.includes(name) && statSync(join(dir, name)).isFile())
    .map((name) => {
      const bytes = readFileSync(join(dir, name));
      return { name, sha256: createHash("sha256").update(bytes).digest("hex"), size: bytes.length };
    });
}

/** `git rev-parse HEAD`, or nothing outside a checkout. */
function gitHead(): string | undefined {
  try {
    return execFileSync("git", ["rev-parse", "HEAD"], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
  } catch {
    return undefined;
  }
}

/** What scripts/function.sh says about `slug` (run from the repository root). */
export function functionFacts(slug: string): FunctionFacts {
  const out = execFileSync(
    "bash",
    ["-c", 'source scripts/function.sh "$1" && printf "%s\\n%s\\n%s" "$SECRETS" "$DATABASE" "$NEEDS_PG"', "_", slug],
    { encoding: "utf8" },
  );
  const [secrets = "", database = "", needsPg = ""] = out.split("\n");
  if (!database) throw new Error(`scripts/function.sh sets no DATABASE for '${slug}'`);
  return { secrets: secrets.split(" ").filter(Boolean), database, migrate: needsPg === "1" };
}

if (import.meta.main) {
  const [version, dir] = process.argv.slice(2);
  if (!version || !dir) {
    console.error("usage: bun scripts/manifest.ts <version> <assets-dir>");
    process.exit(2);
  }
  process.chdir(join(import.meta.dir, ".."));
  const { release, TENANT, NO_OAUTH_RESOURCE, REQUIRES, CALLERS, READS, MIGRATES, OPTIONAL_SECRETS, releaseAuth } =
    await import("../release.ts");
  const cargo = Bun.TOML.parse(readFileSync("Cargo.toml", "utf8")) as {
    workspace?: { dependencies?: Record<string, unknown> };
  };
  const functions = release.functions as Record<string, NeonFunction>;
  // The checked-out commit, which the CLI built from the same checkout records
  // (crates/migrate/build.rs). Not GITHUB_SHA first, which a run checking out
  // another commit (production.yml promoting a staged one) doesn't move.
  const commit = gitHead() ?? process.env.GITHUB_SHA;
  const assets = readAssets(dir, [MANIFEST, SUMS]);
  const facts = Object.fromEntries(Object.keys(functions).map((slug) => [slug, functionFacts(slug)]));
  // A `NAME@fn` naming no function in scripts/function.sh is a typo there.
  for (const owner of new Set(Object.values(facts).flatMap((f) => f.secrets.flatMap((x) => x.split("@").slice(1))))) {
    functionFacts(owner);
  }
  const manifest = buildManifest({
    version,
    commit,
    functions,
    triggers: release.triggers as Record<string, NeonTrigger>,
    buckets: release.buckets,
    resources: TENANT.resources,
    internal: NO_OAUTH_RESOURCE,
    requires: REQUIRES,
    callers: CALLERS,
    reads: READS,
    migrates: MIGRATES,
    optionalSecrets: OPTIONAL_SECRETS,
    auth: releaseAuth(TENANT),
    facts,
    dependencies: cargo.workspace?.dependencies ?? {},
    assets,
  });
  writeFileSync(join(dir, MANIFEST), `${JSON.stringify(manifest, null, 2)}\n`);
  // The release's assets, the manifest included; anything else in `dir`
  // (another version's leftovers) is not part of it.
  const self = readAssets(dir, []).find((a) => a.name === MANIFEST);
  if (!self) throw new Error(`${MANIFEST} not written`);
  writeFileSync(join(dir, SUMS), sums([...listed(manifest), self]));
  console.log(`→ ${join(dir, MANIFEST)}: ${Object.keys(manifest.functions).join(", ")}; ${join(dir, SUMS)}`);
}
