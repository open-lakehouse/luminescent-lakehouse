// release.ts (what a release ships, and this repository's deployment of it)
// and deploy.toml: `bun test ./scripts` (`just tooling-test`).

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  authPages,
  authSetup,
  deployment,
  type Lakehouse,
  release,
  releaseAuth,
  TENANT,
  type Tenant,
  unityCatalogConfig,
  vending,
} from "../release.ts";

/** A `.trestle/release.ts` as `trestle deploy` renders it. */
const lakehouse = (): Lakehouse => ({
  functions: {
    headwaters: { name: "headwaters (OpenLineage)", source: ".trestle/v1.2.3/dist/headwaters", bundler: "none", env: {} },
    unitycatalog: {
      source: ".trestle/v1.2.3/dist/unitycatalog",
      bundler: "none",
      env: { EXTRA: "1", UC_SERVER_CONFIG_YAML: unityCatalogConfig(vending(undefined)) },
    },
  },
  triggers: {},
  buckets: { lakehouse: {} },
  branch: () => ({}),
});

const AUTH_URL = "https://ep-cool-darkness-a1b2c3d4.neonauth.c-7.eu-central-1.aws.neon.tech/neondb/auth";
const PAGES =
  "https://luminescent-lakehouse.vercel.app/a/ep-cool-darkness-a1b2c3d4.neonauth.c-7.eu-central-1.aws.neon.tech/neondb/auth";

describe("authPages", () => {
  test("is /a/ plus the Auth URL without the scheme", () => {
    expect(authPages(TENANT.webOrigin, AUTH_URL)).toBe(PAGES);
    expect(authPages(`${TENANT.webOrigin}/`, `${AUTH_URL}/`)).toBe(PAGES);
  });

  test("refuses what isn't a Neon Auth URL", () => {
    for (const bad of [
      "http://ep-x.neonauth.c-7.eu-central-1.aws.neon.tech/neondb/auth",
      "https://ep-x.neonauth.c-7.eu-central-1.aws.neon.tech:8443/neondb/auth",
      "https://ep-x.neonauth.c-7.eu-central-1.aws.neon.tech/neondb",
      "https://ep-x.neonauth.c-7.eu-central-1.aws.neon.tech/a/b/auth",
    ]) {
      expect(() => authPages(TENANT.webOrigin, bad)).toThrow("not a Neon Auth URL");
    }
  });
});

describe("authSetup", () => {
  const branch = { name: "staging", isDefault: false, authUrl: AUTH_URL };

  test("points the OAuth server at this lakehouse's pages for the branch", () => {
    const setup = authSetup(branch);
    expect(setup.oauthServer).toEqual({
      loginPage: `${PAGES}/sign-in`,
      consentPage: `${PAGES}/consent`,
    });
    expect(setup.trustedDomains).toEqual([TENANT.webOrigin]);
    expect(setup.resources).toBe(TENANT.resources);
  });

  test("another lakehouse brings its own origin, resources and client", () => {
    const theirs: Tenant = {
      webOrigin: "https://auth.example.com",
      resources: { headwaters: "https://lineage.example.com" },
      cliClient: { name: "example CLI", redirectUris: ["http://127.0.0.1:9000/cb"] },
      neonProjectId: "example-project-12345678",
    };
    const setup = authSetup(branch, theirs);
    expect(setup.oauthServer?.loginPage).toStartWith("https://auth.example.com/a/ep-cool-darkness-a1b2c3d4.");
    expect(setup.trustedDomains).toEqual(["https://auth.example.com"]);
    expect(setup.resources).toEqual(theirs.resources);
    expect(setup.cliClient).toEqual(theirs.cliClient);
  });
});

describe("unitycatalog", () => {
  const yaml = release.functions.unitycatalog.env.UC_SERVER_CONFIG_YAML;

  test("authenticates callers for its own OAuth resource", () => {
    const resource = JSON.stringify(TENANT.resources.unitycatalog);
    expect(yaml).toContain("mode: olai-auth");
    expect(yaml).toContain(`audiences: [${resource}]`);
    expect(yaml).toContain(`resource: ${resource}`);
    expect(yaml).not.toContain("anonymous");
  });

  test("asks the branch's authz function, with its secret", () => {
    expect(yaml).toContain("kind: authorizer");
    expect(yaml).toContain("url: { env: AUTHZ_URL }");
    expect(yaml).toContain("token: { env: AUTHZ_TOKEN_UNITYCATALOG }");
    expect(yaml).not.toContain("constant");
  });

  test("gets the authz function's URL from the deploy", () => {
    // `trestle deploy` resolves it from the branch (olai-stack-host's `deploy::render`).
    expect(release.functions.unitycatalog.env.AUTHZ_URL).toBe("${AUTHZ_FUNCTION_URL}");
  });

  test("reads the identity tables from the branch's neondb, not its own database", () => {
    expect(yaml).toContain("database-url: { env: DATABASE_URL }");
  });
});

describe("vending", () => {
  test("is on for staging and previews, with a shorter TTL on previews", () => {
    expect(vending("staging")).toEqual({ enabled: true, ttlSecs: 3600 });
    expect(vending("preview/pr-42")).toEqual({ enabled: true, ttlSecs: 900 });
  });

  test("is off for production, any other branch, and a deploy that names none", () => {
    for (const name of ["production", "main", "demo", "staging-2", "previews/x", "", undefined]) {
      expect(vending(name).enabled).toBe(false);
    }
  });

  test("lands in the catalog's config, with the project and the branch's own id", () => {
    const yaml = unityCatalogConfig(vending("preview/pr-1"));
    expect(yaml).toContain("vending:\n  neon:\n    enabled: true\n");
    expect(yaml).toContain(`project-id: "${TENANT.neonProjectId}"`);
    expect(yaml).toContain("api-key: { env: NEON_API_KEY }");
    expect(yaml).toContain("branch-id: { env: NEON_BRANCH_ID }");
    expect(yaml).toContain("ttl-secs: 900");
    expect(yaml).toContain("managed_storage_root: s3://lakehouse/managed");
    expect(yaml).toContain("managed_storage_root_credential: neon");
  });

  test("the release ships it off; the deployment turns it on per branch", () => {
    expect(release.functions.unitycatalog.env.UC_SERVER_CONFIG_YAML).toContain("enabled: false");
    for (const name of ["staging", "preview/pr-1"]) {
      const uc = deployment(lakehouse(), name).functions.unitycatalog;
      expect(uc?.env?.UC_SERVER_CONFIG_YAML).toBe(unityCatalogConfig(vending(name)));
      expect(uc?.env?.UC_SERVER_CONFIG_YAML).toContain("enabled: true");
      // The rest of the function, and its other env, is the release's.
      expect(uc?.source).toBe(".trestle/v1.2.3/dist/unitycatalog");
      expect(uc?.env?.EXTRA).toBe("1");
    }
  });

  test("where vending is off, the catalog's config is the release's own", () => {
    // Production deploys deploy.toml's pinned release from a later main: a
    // config the release didn't ship could be one its server can't read.
    const shipped = "managed_storage_root: s3://from-the-release";
    const pinned = lakehouse();
    pinned.functions.unitycatalog = {
      ...pinned.functions.unitycatalog,
      env: { EXTRA: "1", UC_SERVER_CONFIG_YAML: shipped },
    };
    for (const name of ["main", "production", undefined]) {
      expect(deployment(pinned, name).functions.unitycatalog).toEqual(pinned.functions.unitycatalog);
    }
  });

  test("the deployment is the release, with Neon Auth on", () => {
    const d = deployment(lakehouse(), "staging");
    expect(d.auth).toBe(true);
    expect(d.buckets).toEqual({ lakehouse: {} });
    expect(Object.keys(d.functions)).toEqual(["headwaters", "unitycatalog"]);
    expect(d.functions.headwaters).toEqual(lakehouse().functions.headwaters);
    // No unitycatalog, nothing to tune.
    const { unitycatalog: _, ...rest } = lakehouse().functions;
    expect(deployment({ ...lakehouse(), functions: rest }, "staging").functions).toEqual(rest);
  });

  test("the bucket the managed root names is declared", () => {
    expect(Object.keys(release.buckets)).toContain("lakehouse");
  });
});

describe("trusted compute", () => {
  const issuer = "https://oidc.eks.example.com/id/EXAMPLE";
  const theirs = (trustedCompute: Tenant["trustedCompute"]): Tenant => ({ ...TENANT, trustedCompute });
  const olai = (yaml: string) =>
    (Bun.YAML.parse(yaml) as { auth: { olai: Record<string, unknown> } }).auth.olai;

  test("this lakehouse trusts no compute yet", () => {
    expect(TENANT.trustedCompute).toBeUndefined();
    expect(olai(unityCatalogConfig(vending("staging")))).not.toHaveProperty("trusted-compute");
  });

  test("no issuer is no trusted compute", () => {
    const yaml = unityCatalogConfig(vending("staging"), theirs({ issuers: [], compute: [] }));
    expect(olai(yaml)).not.toHaveProperty("trusted-compute");
  });

  test("lands under auth.olai as the server reads it", () => {
    const yaml = unityCatalogConfig(
      vending("staging"),
      theirs({
        maxLifetimeSecs: 600,
        issuers: [
          { issuer, jwksUrl: `${issuer}/keys` },
          { issuer: "https://spire.example.com", jwksUrl: "https://spire.example.com/keys", audiences: ["uc"] },
        ],
        compute: [
          { id: "spark", match: { prefix: `${issuer}#system:serviceaccount:etl:` } },
          { id: "nightly", match: { exact: "spiffe://prod.example/nightly" }, issuer: "https://spire.example.com" },
        ],
      }),
    );
    expect(olai(yaml)["trusted-compute"]).toEqual({
      "max-lifetime-secs": 600,
      issuers: [
        { issuer, "jwks-url": `${issuer}/keys` },
        { issuer: "https://spire.example.com", "jwks-url": "https://spire.example.com/keys", audiences: ["uc"] },
      ],
      compute: [
        { id: "spark", match: { prefix: `${issuer}#system:serviceaccount:etl:` } },
        { id: "nightly", match: { exact: "spiffe://prod.example/nightly" }, issuer: "https://spire.example.com" },
      ],
    });
    // The rest of auth.olai is untouched.
    expect(olai(yaml).resource).toBe(TENANT.resources.unitycatalog);
  });

  test("issuers without rules trust nothing yet", () => {
    const yaml = unityCatalogConfig(
      vending("staging"),
      theirs({ issuers: [{ issuer, jwksUrl: `${issuer}/keys` }], compute: [] }),
    );
    expect(olai(yaml)["trusted-compute"]).toEqual({ issuers: [{ issuer, "jwks-url": `${issuer}/keys` }], compute: [] });
  });
});

describe("deploy.toml", () => {
  const toml = Bun.TOML.parse(readFileSync(join(import.meta.dir, "..", "deploy.toml"), "utf8")) as {
    functions?: string[];
    neon?: { project_id?: string };
    web: { origin: string };
    auth?: { cli_client?: unknown };
    release: { version: string; repository?: string };
    branches: { match: string; protected?: boolean; parent?: string; ttl?: string; compute?: Record<string, unknown> }[];
  };

  test("deploys every function the release ships", () => {
    expect(toml.functions?.toSorted()).toEqual(Object.keys(release.functions).toSorted());
  });

  test("names this lakehouse's project and web origin", () => {
    expect(toml.neon?.project_id).toBe(TENANT.neonProjectId);
    expect(toml.web.origin).toBe(TENANT.webOrigin);
  });

  test("leaves the CLI client at the release's, which is TENANT's", () => {
    expect(toml.auth?.cli_client).toBeUndefined();
    expect(TENANT.cliClient).toEqual({ name: "luminescent CLI", redirectUris: ["http://127.0.0.1:8765/callback"] });
    expect(releaseAuth().cli_client).toEqual({ name: "luminescent CLI", redirect_uris: ["http://127.0.0.1:8765/callback"] });
  });

  test("deploys this repository's releases", () => {
    expect(toml.release.repository).toBe("open-lakehouse/luminescent-lakehouse");
  });

  // The branch policy (first match wins), as preview.yml, deploy.yml and
  // production.yml rely on it: production.yml deploys `@default` without
  // --allow-protected, so the rule must mark it protected.
  test("production is protected; staging comes off it with Neon's defaults", () => {
    expect(toml.branches[0]).toEqual({ match: "@default", protected: true });
    expect(toml.branches[1]).toEqual({ match: "staging" });
  });

  test("previews come off staging, expire, and run on a small compute", () => {
    expect(toml.branches[2]).toEqual({
      match: "preview/*",
      parent: "staging",
      ttl: "7d",
      compute: { min_cu: 0.25, max_cu: 1, suspend_timeout: "5m" },
    });
    expect(toml.branches).toHaveLength(3);
  });
});
