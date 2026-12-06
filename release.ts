// What a release ships: its functions, their non-secret env and triggers, the
// buckets they need, and what makes the lakehouse this one (`TENANT`).
// scripts/manifest.ts writes it into the release's `manifest.json`, which
// `trestle deploy` renders into `.trestle/release.ts` for neon.ts (this
// repository's own deploys included; see neon.ts and docs/deployment.md).
//
// Each function ships the prebuilt `dist/` from `just build <fn>` as-is
// (`bundler: "none"`): the native addon can't go through esbuild. Adding a
// service here is what makes CI build and deploy it (scripts/deployed.mjs).
//
// Function `env` is for non-secret tuning only. A secret is never declared
// here: `neon deploy` leaves undeclared keys alone, so secrets are set once
// per branch on Neon and never pass through GitHub (scripts/function.sh lists
// them for the manifest).
//
// Neon Auth (Managed Better Auth) is on for every branch; `authSetup` below is
// what `trestle deploy` makes true on it, from the manifest's `auth` and the
// functions' OAuth resources (see docs/auth.md).

/** A function as `@neon/config` takes it, of the fields a release sets. */
export interface ReleaseFunction {
  name?: string;
  source: string;
  bundler: "none";
  env?: Record<string, string>;
}

/** What a release ships, in `@neon/config`'s shapes. */
export interface Release {
  functions: Record<string, ReleaseFunction>;
  triggers: Record<string, { type: string; function: string; [key: string]: unknown }>;
  buckets: Record<string, Record<string, unknown>>;
}

/**
 * What makes a lakehouse this one, rather than another deployed from its own
 * repository: the origin of the web pages its OAuth server sends users to, the
 * OAuth resource identifiers, and the CLI's client. A deployer sets their own
 * here (docs/web.md, "Self-hosting"); the rest of `authSetup` follows from it.
 */
export interface Tenant {
  /**
   * The origin serving apps/web's pages: the shared deployment, or one of the
   * deployer's (the release's `luminescent-web` tarball on any static host).
   * The pages keep nothing; the users and their sessions stay in each
   * branch's Neon Auth.
   */
  webOrigin: string;
  /**
   * The OAuth protected resource of each function, by slug: the `aud` of the
   * tokens it accepts. An identifier, so it needn't resolve. Every branch, and
   * every lakehouse, has its own issuer, so sharing these is safe.
   */
  resources: Record<string, string>;
  /** The CLI's public client (see `AuthSetup.cliClient`). */
  cliClient: { name: string; redirectUris: string[] };
  /**
   * The Neon project the branches are in. Unity Catalog's credential vending
   * needs it (`vending.neon.project-id`): Neon Functions get their branch id,
   * but not their project's.
   */
  neonProjectId: string;
  /**
   * The compute the catalog trusts to enforce governance itself, so its
   * requests get credentials without EXTERNAL USE (docs/auth.md, "Trusted
   * compute"). Unset, or with no issuer, nothing is trusted compute.
   */
  trustedCompute?: TrustedCompute;
}

/**
 * Unity Catalog's `auth.olai.trusted-compute`: who may vouch for a workload,
 * and which workloads are trusted compute. A request names its workload with
 * that workload's own token (`X-Olai-Actor-Token`); the user's grants still
 * decide everything else. Never list compute that runs on a user's machine,
 * such as the in-browser engine.
 */
export interface TrustedCompute {
  /** The longest accepted `exp - iat` of a workload token (server default 3600). */
  maxLifetimeSecs?: number;
  /** The workload token issuers, never the branch's Neon Auth. */
  issuers: { issuer: string; jwksUrl: string; audiences?: string[] }[];
  /**
   * The trusted compute: an id (`context.actor.compute` in the policies) and
   * the workload ids it covers (a SPIFFE ID, or `<iss>#<sub>`). A `spiffe://`
   * match names its `issuer` when there are several.
   */
  compute: { id: string; match: { exact: string } | { prefix: string }; issuer?: string }[];
}

/**
 * Functions only the other functions call, with a per-service secret: no
 * OAuth resource, and no user ever holds a token for them.
 */
export const INTERNAL_FUNCTIONS: ReadonlySet<string> = new Set(["authz"]);

/** The functions with no OAuth resource in `TENANT.resources`. */
export const NO_OAUTH_RESOURCE: ReadonlySet<string> = INTERNAL_FUNCTIONS;

/**
 * How each function authenticates its callers: the manifest's `callers`.
 * `trestle deploy` refuses a function that doesn't say, because a Neon
 * Function's URL is reachable from the internet. `neon-auth`: the branch's
 * Neon Auth (tokens for its `TENANT.resources` entry) or an `olk_` API key;
 * `token`: a token per caller, which it holds as secrets.
 */
export const CALLERS: Readonly<Record<string, "neon-auth" | "token">> = {
  headwaters: "neon-auth",
  authz: "token",
  workgraph: "neon-auth",
  unitycatalog: "neon-auth",
};

/**
 * The schema the functions' grants and keys live in, and the functions that
 * own it: `luminescent-migrate authz` migrates `authz` (olai-auth's tables)
 * and `luminescent` (the lakehouse's ledger), as the `authz` function's step.
 */
export const SHARED_SCHEMA = "authz";

/**
 * The database schemas each function's `migrate` step migrates, by slug: the
 * manifest's `steps[].schemas`. Only the schemas other functions read are
 * listed; each function's own tables live in its own database or in schemas
 * no other function touches.
 */
export const MIGRATES: Readonly<Record<string, readonly string[]>> = {
  authz: [SHARED_SCHEMA, "luminescent"],
};

/**
 * The schemas each function reads, by slug, its own included: the manifest's
 * `functions.<slug>.schemas`. Every function here checks its callers' API keys
 * in `authz.api_keys` (and authz's decisions read the grants), so each needs
 * the `authz` step to have run: a schema another function's step migrates
 * must come with a `requires` of that function (trestle refuses the manifest
 * otherwise, and `just tooling-test` checks it here).
 */
export const READS: Readonly<Record<string, readonly string[]>> = {
  headwaters: [SHARED_SCHEMA],
  authz: [SHARED_SCHEMA],
  workgraph: [SHARED_SCHEMA],
  unitycatalog: [SHARED_SCHEMA],
};

/**
 * The functions a function doesn't work without, by slug: the manifest's
 * `requires`, which `trestle deploy` checks a deploy.toml `functions` list
 * against (#304). A step runs only when its own function is deployed, so a
 * function reading a schema another's step migrates (`READS`, `MIGRATES`)
 * requires that function, and every `${<SLUG>_FUNCTION_URL}` in a function's
 * env names one of them (scripts/manifest.ts checks both).
 */
export const REQUIRES: Readonly<Record<string, readonly string[]>> = {
  // Their API keys are in `authz.api_keys`, which the `authz` step migrates.
  headwaters: ["authz"],
  // Also: it asks authz what each caller may do (AUTHZ_URL).
  workgraph: ["authz"],
  // Also: its `authorizer` asks authz about every request (AUTHZ_URL); without
  // it, the function answers 503.
  unitycatalog: ["authz"],
};

/**
 * The secrets a function runs without, each with what needs it: the
 * manifest's `optionalSecrets`, which a secrets check notes instead of
 * failing on.
 */
export const OPTIONAL_SECRETS: Readonly<Record<string, Readonly<Record<string, string>>>> = {
  // Its vending key: vending is on for staging and previews only (`vending`).
  unitycatalog: { NEON_API_KEY: "credential vending" },
  // Interim, until the desktop signs in to Neon Auth (#27); people and agents
  // are granted through `authz` groups.
  workgraph: { FACTORY_MCP_APP_TOKENS: "the desktop's apps token, until it signs in to Neon Auth (#27)" },
};

/** This repository's lakehouse. */
export const TENANT: Tenant = {
  webOrigin: "https://luminescent-lakehouse.vercel.app",
  resources: {
    headwaters: "https://headwaters.luminescent-lakehouse.dev",
    opensharing: "https://opensharing.luminescent-lakehouse.dev",
    unitycatalog: "https://unitycatalog.luminescent-lakehouse.dev",
    workgraph: "https://workgraph.luminescent-lakehouse.dev",
  },
  cliClient: { name: "luminescent CLI", redirectUris: ["http://127.0.0.1:8765/callback"] },
  neonProjectId: "cool-poetry-28343550",
};

/**
 * The bucket every branch has for its tables: Unity Catalog's managed storage
 * root and the external location the deploy registers over it
 * (scripts/storage-seed.ts). A child branch inherits its parent's objects,
 * copy-on-write.
 */
export const LAKEHOUSE_BUCKET = "lakehouse";

/** Unity Catalog's credential for the branch's storage (scripts/storage-seed.ts). */
export const STORAGE_CREDENTIAL = "neon";

/** Trusted Neon credential vending on one branch: `vending.neon` of the catalog's config. */
export interface Vending {
  enabled: boolean;
  /** How long a vended key lives (900 to 43200). Revocation lags, so this is the control. */
  ttlSecs: number;
}

/**
 * Whether the `unitycatalog` function vends Neon storage keys on a branch
 * (docs/auth.md, "Credential vending on Neon"). A key reaches all of the
 * branch's storage, so it's on only where that is meant: staging, and the
 * previews off it, with a short TTL so expired keys show up across runs.
 * Production, and a deploy that doesn't name its branch, stay off.
 *
 * Function env can't vary per branch in neon.ts (the `branch` closure only
 * tunes runtimes and domains), nor in deploy.toml's `[[branches]]`, so
 * the release ships it off and neon.ts turns it on (`deployment`) for the
 * branch `trestle deploy` names in TRESTLE_NEON_BRANCH.
 */
export function vending(branchName: string | undefined): Vending {
  if (branchName === "staging") return { enabled: true, ttlSecs: 3600 };
  if (branchName?.startsWith("preview/")) return { enabled: true, ttlSecs: 900 };
  return { enabled: false, ttlSecs: 3600 };
}

/**
 * The Unity Catalog server's configuration document (UC_SERVER_CONFIG_YAML)
 * for a branch. The same document trestle deploys `unity-catalog-rs` with
 * (stack-topology's templates/modules/unity-catalog-rs/uc-server.yaml,
 * `NeonRequirements.functions[].env`); keep the two in step.
 */
export function unityCatalogConfig(v: Vending, tenant: Tenant = TENANT): string {
  const trusted = tenant.trustedCompute?.issuers.length ? tenant.trustedCompute : undefined;
  return [
    `managed_storage_root: s3://${LAKEHOUSE_BUCKET}/managed`,
    `managed_storage_root_credential: ${STORAGE_CREDENTIAL}`,
    "ui: { serve: false }",
    "auth:",
    "  mode: olai-auth",
    "  olai:",
    "    issuer: { env: NEON_AUTH_BASE_URL }",
    "    jwks-url: { env: NEON_AUTH_JWKS_URL }",
    `    audiences: [${JSON.stringify(tenant.resources.unitycatalog)}]`,
    "    accept-session-tokens: true",
    "    database-url: { env: DATABASE_URL }",
    `    resource: ${JSON.stringify(tenant.resources.unitycatalog)}`,
    ...(trusted ? trustedComputeConfig(trusted) : []),
    "policy:",
    "  kind: authorizer",
    "  url: { env: AUTHZ_URL }",
    "  token: { env: AUTHZ_TOKEN_UNITYCATALOG }",
    "encryption:",
    "  active: { id: kek-1, key: { env: UC_SERVER_KEK } }",
    "vending:",
    "  neon:",
    `    enabled: ${v.enabled}`,
    `    project-id: ${JSON.stringify(tenant.neonProjectId)}`,
    "    api-key: { env: NEON_API_KEY }",
    "    branch-id: { env: NEON_BRANCH_ID }",
    `    ttl-secs: ${v.ttlSecs}`,
  ].join("\n");
}

/** `trusted-compute` under `auth.olai`, in flow style (JSON is YAML). */
function trustedComputeConfig(trusted: TrustedCompute): string[] {
  const j = JSON.stringify;
  const issuer = (i: TrustedCompute["issuers"][number]) =>
    `{ issuer: ${j(i.issuer)}, jwks-url: ${j(i.jwksUrl)}${i.audiences ? `, audiences: ${j(i.audiences)}` : ""} }`;
  const rule = (c: TrustedCompute["compute"][number]) => {
    const match = "exact" in c.match ? `{ exact: ${j(c.match.exact)} }` : `{ prefix: ${j(c.match.prefix)} }`;
    return `{ id: ${j(c.id)}, match: ${match}${c.issuer ? `, issuer: ${j(c.issuer)}` : ""} }`;
  };
  return [
    "    trusted-compute:",
    ...(trusted.maxLifetimeSecs ? [`      max-lifetime-secs: ${trusted.maxLifetimeSecs}`] : []),
    "      issuers:",
    ...trusted.issuers.map((i) => `        - ${issuer(i)}`),
    ...(trusted.compute.length
      ? ["      compute:", ...trusted.compute.map((c) => `        - ${rule(c)}`)]
      : ["      compute: []"]),
  ];
}

export const release = {
  buckets: {
    // Private: only the functions' own key and vended keys reach it.
    [LAKEHOUSE_BUCKET]: {},
  },

  functions: {
    headwaters: {
      // Callers authenticate like unitycatalog's (headwaters' `olai-auth`
      // mode): an OAuth access token for the `headwaters` resource from the
      // branch's Neon Auth (issuer and JWKS from NEON_AUTH_BASE_URL and
      // NEON_AUTH_JWKS_URL), or a service account's `olk_` API key from
      // `authz.api_keys` in `neondb`. `/health` stays public, and the
      // projection trigger is settled in the handler on Neon's trigger header.
      name: "headwaters (OpenLineage)",
      source: "crates/headwaters-neon/function/dist",
      bundler: "none",
      env: {
        HEADWATERS__AUTH__MODE: "olai-auth",
        HEADWATERS__AUTH__OLAI__AUDIENCES: TENANT.resources.headwaters,
        HEADWATERS__AUTH__OLAI__RESOURCE: TENANT.resources.headwaters,
      },
    },
    authz: {
      // The Cedar policy decision point the other functions ask
      // (crates/authz-neon). No secret here: each calling service's
      // AUTHZ_TOKEN_<SERVICE> is set once per branch on Neon
      // (docs/deployment.md, "Secrets"); with none set, it answers every
      // request with a 401.
      name: "authz (Cedar PDP)",
      source: "crates/authz-neon/function/dist",
      bundler: "none",
    },
    workgraph: {
      // The factory's work-graph MCP server for agents (crates/workgraph-neon,
      // docs/factory/workgraph-mcp.md "Hosted"), in the branch's `workgraph`
      // database.
      //
      // Callers authenticate like unitycatalog's: the branch's Neon Auth (an
      // OAuth access token for the `workgraph` resource, or a web session
      // token) or a service account's `olk_` API key (the agents, through a
      // gateway). Users and keys are read from `neondb`. What each principal
      // may do ships with the function, the same on every branch: a role per
      // `authz` group (factory-operators, -planners, -executors, -reviewers),
      // and MCP Apps for the people in factory-approvers, groups the `migrate`
      // step creates. A grant is `luminescent-admin group add`; a caller in no
      // group is a 403 (crates/workgraph-neon/README.md, "Groups").
      // FACTORY_MCP_APP_TOKENS, the desktop's apps token, is interim and
      // optional (OPTIONAL_SECRETS).
      //
      // The `authz` function decides what each caller may do (policies in
      // crates/authz-neon/function/policies/factory.cedar, over the same
      // groups); the groups' roles still say which tools it sees. AUTHZ_URL
      // is the branch's own `authz`, and AUTHZ_TOKEN_WORKGRAPH a secret, the
      // same value on both functions (docs/deployment.md). Without the
      // secret, the roles' actions decide. FACTORY_AUTHZ is `log` (the
      // default) for this release: a refusal is logged, not enforced.
      name: "workgraph (factory MCP)",
      source: "crates/workgraph-neon/function/dist",
      bundler: "none",
      env: {
        WORKGRAPH_RESOURCE: TENANT.resources.workgraph,
        // The branch's `authz` function, as for unitycatalog.
        AUTHZ_URL: "${AUTHZ_FUNCTION_URL}",
      },
    },
    unitycatalog: {
      name: "Unity Catalog",
      source: "crates/unitycatalog-neon/function/dist",
      bundler: "none",
      env: {
        // No secret here: the key-encryption key (`openssl rand -base64 32`)
        // is UC_SERVER_KEK, set once per branch on Neon. Child branches copy
        // it with the function. The catalog lives in the branch's
        // `unitycatalog` database (crates/unitycatalog-neon/README.md).
        //
        // Callers authenticate with the branch's Neon Auth (an OAuth access
        // token for the `unitycatalog` resource, or a web session token) or an
        // `olk_` API key from `authz.api_keys` (docs/auth.md). Admin and ban
        // status come from `neon_auth."user"`. Those tables are in `neondb`,
        // so `database-url` names the branch's own DATABASE_URL: the addon
        // points only the catalog's backend at `unitycatalog`, never the
        // variable. The function connects as `neondb_owner` until the
        // least-privilege role (#26).
        //
        // The `authz` function decides every request (policies in
        // crates/authz-neon/function/policies/unitycatalog.cedar). AUTHZ_URL
        // (below) is that branch's own `authz`; AUTHZ_TOKEN_UNITYCATALOG is a
        // secret, the same value on both functions (docs/deployment.md).
        //
        // With vending on (staging and previews, `vending` above, which
        // `deployment` applies; the release ships it off), it also
        // vends Neon storage keys to callers holding EXTERNAL USE (or on
        // trusted compute, `TENANT.trustedCompute`), with
        // NEON_API_KEY, a project-scoped Neon API key set once per branch
        // like the KEK (docs/deployment.md, "Secrets").
        UC_SERVER_CONFIG_YAML: unityCatalogConfig(vending(undefined)),
        // The branch's `authz` function: `trestle deploy` puts its URL in
        // (docs/deployment.md, "Function URLs"), as trestle wires a PDP.
        AUTHZ_URL: "${AUTHZ_FUNCTION_URL}",
      },
    },
  },

  triggers: {
    // Folds what an evicted isolate left unprojected (headwaters ADR 0016).
    // A cadence under Neon's 5 min scale-to-zero window keeps the branch
    // compute awake; see crates/headwaters-neon/README.md, "Choosing the
    // cadence".
    "headwaters-projection": {
      type: "schedule",
      function: "headwaters",
      cron: "*/10 * * * *",
      functionPath: "/internal/projection/run",
    },
  },
} satisfies Release;

/**
 * What `trestle deploy` makes true on a branch's Neon Auth (olai-stack-host's
 * `deploy::auth_setup`, from `releaseAuth` and deploy.toml), for the tests
 * that check a branch against it (apps/web/e2e).
 */
export interface AuthSetup {
  /** `Tenant.resources`: every deployed function needs one, except `INTERNAL_FUNCTIONS`. */
  resources: Record<string, string>;
  /** Origins Neon Auth may redirect to: the web app and its login and consent pages. */
  trustedDomains: string[];
  /**
   * The OAuth server for the CLI, MCP and partner apps. It can only be enabled
   * with a login and a consent page to send users to: the web app's pages for
   * this branch (apps/web, docs/web.md).
   */
  oauthServer?: { loginPage: string; consentPage: string; mcpResource?: string };
  /**
   * The public client the CLI signs in with: authorization code + PKCE with a
   * loopback redirect, which has to match exactly, port included. Created once
   * the OAuth server is on; child branches inherit it, client id included.
   */
  cliClient: { name: string; redirectUris: string[] };
}

/**
 * Where the web app serves a branch's auth pages: `/a/` + its Auth URL
 * without the scheme (`/a/<auth-host>/<db>/auth`), so one deployment serves
 * every branch, of any project, in any region (docs/web.md).
 */
export function authPages(webOrigin: string, authUrl: string): string {
  const url = new URL(authUrl);
  const path = url.pathname.replace(/\/+$/, "");
  if (url.protocol !== "https:" || url.port || !/^\/[A-Za-z0-9_-]+\/auth$/.test(path)) {
    throw new Error(`not a Neon Auth URL: ${authUrl}`);
  }
  return `${webOrigin.replace(/\/+$/, "")}/a/${url.host}${path}`;
}

/**
 * The manifest's `auth`: the web app's sign-in and consent pages, as paths
 * under the deployment's web origin (`{auth}` is the branch's Auth URL
 * without its scheme, as `authPages` builds them), and the CLI's client.
 * `trestle deploy` turns the branch's OAuth server on with them.
 */
export function releaseAuth(tenant: Tenant = TENANT) {
  return {
    pages: { login: "/a/{auth}/sign-in", consent: "/a/{auth}/consent" },
    cli_client: { name: tenant.cliClient.name, redirect_uris: tenant.cliClient.redirectUris },
  };
}

/** `authUrl` is the branch's Neon Auth URL (`neon neon-auth status`'s `base_url`). */
export function authSetup(
  branch: { name: string; isDefault: boolean; authUrl: string },
  tenant: Tenant = TENANT,
): AuthSetup {
  const pages = authPages(tenant.webOrigin, branch.authUrl);
  return {
    resources: tenant.resources,
    trustedDomains: [tenant.webOrigin],
    oauthServer: { loginPage: `${pages}/sign-in`, consentPage: `${pages}/consent` },
    cliClient: tenant.cliClient,
  };
}

/** `.trestle/release.ts`'s default export, of what `deployment` reads. */
export interface Lakehouse {
  functions: Record<string, { env?: Record<string, string>; [key: string]: unknown }>;
  [key: string]: unknown;
}

/**
 * This repository's neon.ts: the release `trestle deploy` rendered, plus
 * the one thing deploy.toml can't say, Unity Catalog's credential
 * vending on the branch being deployed (`vending`).
 *
 * Only where vending is on (staging and previews, which deploy the release
 * built from their own commit) is the catalog's config this checkout's.
 * Elsewhere, production included, it stays the one the release shipped:
 * production deploys deploy.toml's pinned release from a later main, and
 * main's config may not be what that release's server reads.
 */
export function deployment(lakehouse: Lakehouse, branchName: string | undefined) {
  const uc = lakehouse.functions.unitycatalog;
  const v = vending(branchName);
  return {
    auth: true,
    ...lakehouse,
    functions: {
      ...lakehouse.functions,
      ...(uc && v.enabled
        ? {
            unitycatalog: {
              ...uc,
              env: { ...uc.env, UC_SERVER_CONFIG_YAML: unityCatalogConfig(v) },
            },
          }
        : {}),
    },
  };
}
