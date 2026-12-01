# Deployment

The functions run on Neon project `cool-poetry-28343550`. Each environment is a
Neon branch with its own functions, its own Postgres and its own URLs, so a
deploy to one never touches another.

| Environment | Neon branch | Deployed by | When |
|---|---|---|---|
| Preview | `preview/pr-<n>`, off `staging` | [`preview.yml`](../.github/workflows/preview.yml) | every push to a same-repo PR, one run at a time per PR; deleted when the PR closes, after any deploy still running |
| Staging | `staging`, off production | [`deploy.yml`](../.github/workflows/deploy.yml) | every push to `main` |
| Production | the project's default branch (protected) | [`production.yml`](../.github/workflows/production.yml) | each release (merging the release PR), or a manual run on `main`; approved in the `production` environment either way |

[`neon.ts`](../neon.ts) says what each branch runs: the functions, their
triggers and the per-branch tuning (preview branches get a small compute and a
7 day TTL; production is protected). All three workflows call
[`neon-deploy.yml`](../.github/workflows/neon-deploy.yml), which:

1. builds the linux-arm64 bundle of every function in `neon.ts`;
2. creates the Neon branch if it doesn't exist yet;
3. migrates the branch ([`scripts/migrate.sh`](../scripts/migrate.sh), over its
   direct connection string, looked up at run time), then runs `neon deploy`,
   which deploys the functions and triggers;
4. applies the branch's Neon Auth settings
   ([`scripts/auth-setup.ts`](../scripts/auth-setup.ts); see [auth.md](auth.md));
5. checks `GET /health` on each deployed function. The handler starts the
   service, and checks its schema, before it answers, so a failed start fails
   the deploy;
6. where Unity Catalog vends Neon storage keys (staging and previews, `vending`
   in `neon.ts`), registers the branch's storage with it
   ([`scripts/storage-seed.ts`](../scripts/storage-seed.ts)): the `neon`
   credential, pointed at this branch, and the `lakehouse` external location
   over the bucket `neon.ts` declares. See [Storage](#storage).

The deploy job runs in the matching GitHub environment, so each PR and commit
links to its deployment. On previews, `preview.yml`'s `e2e` job then runs an
OAuth sign-in through the web app's pages for the branch, with a throwaway user
it deletes afterwards ([web.md](web.md#end-to-end-test)).

## Releases

A release is a version of what is deployed: the functions, their migrations,
`neon.ts` and the web app's pages. [release-plz](https://release-plz.dev)
([`release-plz.toml`](../release-plz.toml)) versions it through
`luminescent-lakehouse`, a placeholder package in the root
[`Cargo.toml`](../Cargo.toml) whose `include` lists the files no crate owns.
Commits to those files or to the four crates count toward the next release.
Commits that touch only `apps/desktop`, the docs or the workflows don't count.

On each push to `main`, [`deploy.yml`](../.github/workflows/deploy.yml) runs:

1. **staging**, as above;
2. **release**: if the commit's version has no `v<version>` tag yet, release-plz
   tags it and creates the GitHub Release from [`CHANGELOG.md`](../CHANGELOG.md).
   Otherwise this step does nothing. Only a commit that staged gets tagged;
3. **production**, only for a release: [`production.yml`](../.github/workflows/production.yml)
   with the released commit, waiting for a reviewer's approval in the
   `production` environment;
4. **release PR**: release-plz opens or updates the `chore: release v<next>` PR,
   which bumps the version and adds the commits since the last release to
   `CHANGELOG.md`. Review the changelog there. It's opened with the default
   token, so no checks run on it (GitHub runs no workflows for that token's PRs);
   push an empty commit to its branch if you want CI on it.

So shipping to production means merging the release PR and approving the
production run. The conventional commit types set the version bump, and release
notes skip `chore`, `ci` and `test` commits. Service releases are never marked as
GitHub's "latest" release, which is kept for the desktop app's updater.

If staging fails, nothing is tagged. Fix it and push again, and the release goes
out with that push.

### Release assets

Each release carries what it takes to deploy it without building anything,
from another repository and another Neon account
([#108](https://github.com/open-lakehouse/luminescent-lakehouse/issues/108)). `deploy.yml`'s
`assets` job attaches them after tagging:

| Asset | What |
|---|---|
| `<fn>-<version>-linux-arm64.zip` | Each `neon.ts` function's `dist/`: the bundle that staged in the same run, as `neon deploy` ships it (unbundled) |
| `luminescent-<version>-<target>.tar.gz` | The [`luminescent` CLI](#deploying-from-your-own-repository), and its aliases `luminescent-migrate` and `luminescent-admin`, for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` (glibc 2.28 or newer) and `aarch64-apple-darwin`. The migrations are embedded, so they apply the schema the release's functions check. `luminescent --version` names the release (`v<version>`) |
| `luminescent-web-<version>.tar.gz` | The self-hostable auth pages ([web.md](web.md#self-hosting)) |
| `manifest.json` | Per function: its asset and sha256, `env`, secrets, database, whether it migrates, OAuth resource and triggers; the CLI tarballs by target; the web tarball; the upstream pins and the commit |
| `SHA256SUMS` | All of the above, for `sha256sum -c` |

Every asset has a build provenance attestation:
`gh attestation verify <file> --repo open-lakehouse/luminescent-lakehouse`.

The manifest takes each fact from one place: the functions, their `env` and
triggers from `neon.ts`, the OAuth resources from `TENANT.resources`, and
`SECRETS`, `DATABASE` and `NEEDS_PG` from
[`scripts/function.sh`](../scripts/function.sh). Its `schema` only changes
for a change a reader has to handle. To assemble the assets locally, after
`just build <fn>` for each function (and optionally
`just cli-archive <version> <target>`):

```bash
just release-assets <version>    # into target/release-assets/
```

## Deploying from your own repository

The `luminescent` CLI deploys a release to a branch of your own Neon project
from a repository of your own, with nothing to build
([#110](https://github.com/open-lakehouse/luminescent-lakehouse/issues/110)).
The repository holds a `luminescent.toml`, a `neon.ts` and a short workflow.

```bash
# The CLI: from a release's luminescent-<version>-<target>.tar.gz (or `cargo
# run -p luminescent-migrate --bin luminescent --` in this repository).
luminescent init --project-id <neon-project>   # luminescent.toml, neon.ts, package.json, .gitignore, workflow
npm install                                    # the Neon CLI and @neon/config it pins
npx neon login                                 # or NEON_API_KEY
luminescent deploy dev                         # creates `dev` if missing
luminescent secrets check dev                  # then set what it lists
```

| Command | What |
|---|---|
| `luminescent init` | Writes `luminescent.toml` (pinned to the CLI's release), a starter `neon.ts`, `package.json` (`neon`, `@neon/config`), `.gitignore` and `.github/workflows/deploy.yml`. Refuses to overwrite without `--force` |
| `luminescent fetch` | Downloads the pinned release's `manifest.json`, `SHA256SUMS` and function zips into `.luminescent/v<version>/` (gitignored). It checks each zip against `SHA256SUMS` and the manifest, unpacks it, and writes `.luminescent/lakehouse.ts`. A zip already unpacked isn't fetched again. `--assets <dir>` reads a release's assets from a directory (`just release-assets`), `--bundles <dir>` takes locally built `dist/`s (`<dir>/<fn>/index.mjs`) |
| `luminescent migrate <branch>` | `authz`, then the schema of each deployed function that has one, over the branch's direct connection string, creating a function's database when missing (the port of `scripts/migrate.sh`) |
| `luminescent auth-setup <branch>` | The branch's Neon Auth: OAuth resources, trusted domains, the OAuth server with the web origin's pages, the CLI's client (the port of `scripts/auth-setup.ts`). A second run changes nothing |
| `luminescent secrets check <branch>` | The manifest's secrets the deployed functions lack, with the command that sets each; exits 1 when a required one is missing |
| `luminescent deploy <branch>` | `fetch`, the branch created when missing (from its rule's `parent`, `--parent`, or the default branch), Neon Auth enabled when the branch has none (before `migrate`, which grants the PDP read access to Neon Auth's users), `migrate`, `neon deploy --update-existing` (`--allow-protected` for a protected rule), `auth-setup`, `secrets check` (a warning), and `GET /health` on each function |
| `luminescent admin …` | The branch's `authz` data over `DATABASE_URL`; the same as `luminescent-admin` ([auth.md](auth.md)) |
| `luminescent migrate-service <fn>` | One service's migrations over `DATABASE_URL`; the same as `luminescent-migrate <fn>` |

`-C <dir>` runs any of them on another directory. The Neon project is
`--project-id`, `neon.project_id` or `NEON_PROJECT_ID`, in that order. The CLI
drives Neon through the repository's own `neon` (`node_modules/.bin/neon`), or
the one on `PATH` or `NEON_CLI`.

The CLI's migrations must be the ones the release's functions expect: a
function refuses a schema with a migration it doesn't know. A release's CLI is
built from the commit its `manifest.json` names, so `migrate` and `deploy`
refuse a CLI built from another commit (a development build, or another
release's). To deploy a release with a development build anyway, point
`LUMINESCENT_MIGRATE` at the release's own `luminescent-migrate`, which then
runs the migrations.

`.luminescent/lakehouse.ts` holds the release's functions (with `source`
pointing at the unpacked `dist/`s), its triggers, and a `branch` hook built
from `[[branches]]`. The starter `neon.ts` spreads it:

```ts
import { defineConfig } from "@neon/config/v1";
import lakehouse from "./.luminescent/lakehouse.ts";

export default defineConfig({ auth: true, ...lakehouse });
```

`@neon/config` loads `neon.ts` with jiti, which resolves the gitignored import
like any other, and `neon deploy` zips each `bundler: "none"` source from disk.
So no npm package of ours is needed, and upgrading is a pin bump.

### `luminescent.toml`

The contract a deployment is described by, which trestle's Neon renderer
([trestle#364](https://github.com/open-lakehouse/trestle/issues/364)) will
emit from a plan. It is typed and strict: unknown keys are errors, and a
`schema` other than `1` is refused before anything else.

```toml
schema = 1
# The functions to deploy; all of the release's when absent.
functions = ["headwaters", "authz", "unitycatalog", "workgraph"]

[release]
version = "0.0.6"                                    # the env release (a leading `v` is fine)
repository = "open-lakehouse/luminescent-lakehouse"  # whose GitHub releases; this one by default

[neon]
project_id = "cool-poetry-28343550"                  # else --project-id or NEON_PROJECT_ID

[web]
origin = "https://luminescent-lakehouse.vercel.app"  # the auth pages: https, no path or port

[function.unitycatalog]                              # per function, all optional
oauth_resource = "https://uc.example.com"            # the `aud` of its tokens, over the release's
env = { KEY = "value" }                              # non-secret env, over the release's
optional_secrets = ["NEON_API_KEY"]                  # `secrets check` notes these instead of failing

[auth]
trusted_domains = ["http://localhost:4322"]          # besides web.origin
cli_client = { name = "luminescent CLI", redirect_uris = ["http://127.0.0.1:8765/callback"] }

# The branch policy, first match wins: `match` is a glob over the name (`*`
# matches anything) or `@default`, the project's default branch.
[[branches]]
match = "@default"
protected = true                                     # Neon's protection; deploy passes --allow-protected

[[branches]]
match = "preview/*"
parent = "staging"                                   # deploy creates a missing branch from it
ttl = "7d"                                           # its expiry when created, and neon.ts's ttl
authz_reset = "legacy"                               # migrate: reset an authz from before olai-auth's migrations
compute = { min_cu = 0.25, max_cu = 1, suspend_timeout = "5m" }
```

Every secret the manifest lists for a deployed function counts as required,
unless `optional_secrets` names it. Secrets are set once per branch, as for
this repository's own ([Secrets](#secrets)): `neon deploy` leaves env it doesn't
declare alone, and child branches inherit their parent's.

The pages at `web.origin` see the branch's Auth URL, and your branch trusts the
JavaScript they serve. With the shared origin, that is ours; self-host the
release's `luminescent-web` tarball to avoid both
([web.md](web.md#self-hosting)).

## Promoting to production by hand

Run **production** from the Actions tab on `main`. It deploys the head of
`main`, or the commit you give it, but only if that commit has a successful
staging deployment. A reviewer approves the run in the `production`
environment. Use this to ship between releases, and to roll back.

To roll back, run it again with an earlier commit that staged cleanly. If the
data is the problem, Neon can
[restore the branch](https://neon.com/docs/postgres/backup-restore/branch-restore) to a
point in time. Migrations only move forward, so redeploying code that predates
a migration fails its schema check: restore the branch first.

## Secrets

GitHub holds one secret and one variable, both written by the
[Neon GitHub integration](https://neon.com/docs/guides/neon-github-integration):
`NEON_API_KEY` and `NEON_PROJECT_ID`. Neon creates the key and revokes it when
the integration is disconnected. No database URL is stored anywhere: Neon
injects `DATABASE_URL` and `DATABASE_URL_UNPOOLED` into each function, and the
migration step looks the direct URL up with the API key and masks it.

The key is account-scoped: it can reach every project on the account. So only
the deploy and cleanup jobs see it, every Neon call names the project, fork PRs
never deploy, and nothing runs under `pull_request_target`. If that is too
broad, create a project-scoped key, store it under a different name in the
three environments, and pass that to `neon-deploy.yml` instead.

A function's own secrets stay on Neon. `neon deploy` only writes the `env` keys
`neon.ts` declares and leaves the rest alone, so a secret is set once per
branch, in the Neon Console or with
`neon functions deploy <slug> --branch <branch> --src <dist> --no-bundle --env KEY=value`,
and is never declared in `neon.ts` or stored in GitHub. headwaters needs none.
unitycatalog needs `UC_SERVER_KEK`, its key-encryption key, and
`AUTHZ_TOKEN_UNITYCATALOG` (below); see
[its README](../crates/unitycatalog-neon/README.md#secrets). Where it vends
storage keys, it also needs `NEON_API_KEY` (next).
workgraph authenticates its callers with the branch's Neon Auth and
`authz`'s API keys. It needs `FACTORY_MCP_ROLES`, the named roles
(`NAME=POLICY;…`), `FACTORY_MCP_PRINCIPALS`, which role each principal or
group gets (`SUBJECT=ROLE;…`), and `FACTORY_MCP_APP_PRINCIPALS`, the people
who get MCP Apps (`user:<id>;…`). They aren't secret, but they are per
branch, so they're set like one. Without them every caller is a 403. The
function publishes the roles at `GET /roles`, and the desktop builds an
environment's routes from them.
`FACTORY_MCP_APP_TOKENS`, the desktop's apps token, is interim, until the
desktop signs in to Neon Auth; it never goes on a gateway or proxy route.
`FACTORY_MCP_TOKENS` is no longer read: unset it once the principals are in
place.

Agents get their role through a group. Each environment's agents are
service accounts of their own, which the desktop creates and adds to the
role's group when you turn on its work graph agents, so the map names the
groups, never the accounts:

```bash
for g in factory-planners factory-executors factory-reviewers; do
  just admin <branch> group create "$g"
done
bunx neon functions deploy workgraph --branch <branch> \
  --src crates/workgraph-neon/function/dist --no-bundle \
  --env FACTORY_MCP_ROLES="planner=@read,add_item,update_item,add_edge,annotate,submit;executor=@read,add_item,add_edge,annotate,propose,report_change;reviewer=@read,annotate" \
  --env FACTORY_MCP_PRINCIPALS="group:factory-planners=planner;group:factory-executors=executor;group:factory-reviewers=reviewer;user:<id>=operator:*" \
  --env FACTORY_MCP_APP_PRINCIPALS="user:<id>"
```

An account made by hand works the same way: `just admin <branch>
service-account create <name>`, `group add factory-planners
service-account:<name>`, and `api-key issue <name>` (shown once).

A user's id is their Neon Auth user id (`id` in `neon_auth."user"`). Revoke
a key with `just admin <branch> api-key revoke <key id>` (`api-key list`
shows the ids); the function stops accepting it within seconds. See
[its README](../crates/workgraph-neon/README.md#callers-and-their-grants).

### The vending key

Unity Catalog mints the storage keys it vends through Neon's API, with
`NEON_API_KEY`, a **project-scoped** Neon API key, on the branches where
vending is on (`vending` in `neon.ts`: staging and previews; production is off
and holds no key). Without it there, the function refuses to start (503).

Its blast radius is the whole project, far beyond storage. Neon has no
credentials-only scope yet. In Neon's words, a project-scoped key "cannot
create projects, mint API keys, or read any other project. It can still change
and delete everything inside that project": every branch, database, role,
function and bucket, production's included. So:

- it is never the GitHub integration's `NEON_API_KEY`, which is
  account-scoped and reaches every project;
- it is a function secret, set once per branch, never in `neon.ts` or the
  function's logs;
- each environment has its own, so one can be revoked alone:
  `luminescent-vending-staging` on staging, and
  `luminescent-vending-preview`, which `neon-deploy.yml` sets on each
  preview's function from the `preview` environment's secret
  `NEON_VENDING_API_KEY` (a preview would otherwise keep the key it inherits
  from staging).

Mint and set one without it passing through your terminal, after
`just build unitycatalog`:

```bash
key=$(bunx neon api-keys create --name luminescent-vending-<env> --project-id <project> -o json |
  sed -n '/^{/,/^}/p' | jq -r .key)
bunx neon functions deploy unitycatalog --branch <branch> \
  --src crates/unitycatalog-neon/function/dist --no-bundle --env NEON_API_KEY="$key"
unset key
```

To rotate, set a new key the same way, then revoke the old one
(`neon api-keys list`, `neon api-keys revoke <id>`). Revoking it stops new
mints at once. Keys already vended stay valid until their TTL runs out
([auth.md](auth.md#credential-vending-on-neon)).

authz, the Cedar policy decision point, takes one secret per service that asks
it: `AUTHZ_TOKEN_UNITYCATALOG`, `AUTHZ_TOKEN_HEADWATERS` and
`AUTHZ_TOKEN_OPENSHARING`. Generate each one with `openssl rand -base64 32`.
Set it on the `authz` function, and the same value, under the same name, on
that service's function: Unity Catalog reads `AUTHZ_TOKEN_UNITYCATALOG` as
`policy.token` of its `authorizer` policy, and refuses to start (503) without
it. A caller may only ask about its own Cedar namespace. A service
without a token gets a 401 from authz, so it denies everything. Set the token
on a branch before turning on that service's authorization there. See
[the README](../crates/authz-neon/README.md#api). For Unity Catalog, whose
authorization is on, set one value on both functions, after building them
(`just build authz`, `just build unitycatalog`):

```bash
token="$(openssl rand -base64 32)"
bunx neon functions deploy authz --branch <branch> \
  --src crates/authz-neon/function/dist --no-bundle --env AUTHZ_TOKEN_UNITYCATALOG="$token"
bunx neon functions deploy unitycatalog --branch <branch> \
  --src crates/unitycatalog-neon/function/dist --no-bundle --env AUTHZ_TOKEN_UNITYCATALOG="$token"
```

opensharing will need its own
(`SHARING_SERVER_CONFIG_YAML`, `SHARING_PROVIDER_TOKEN`, its KEKs); set them on
staging and production before adding it to `neon.ts`.

A branch created from another copies the parent's functions, with their
environment, so previews (and branches `trestle up --neon-branch new` creates)
get staging's secrets. A branch the function is added to later doesn't: set
the secret there by hand.

## Storage

Every branch has a private `lakehouse` bucket (`buckets` in `neon.ts`), which
`neon deploy` creates; a child branch inherits its parent's objects,
copy-on-write. Unity Catalog's managed storage root is `s3://lakehouse/managed`,
on the `neon` credential (both config, in `neon.ts`).

Where vending is on, the deploy then registers the branch's storage through
UC's API ([`scripts/storage-seed.ts`](../scripts/storage-seed.ts)):

- the `neon` credential, an `aws_iam_role` whose ARN is
  `arn:neon:storage::<project>:branch/<this branch>`. A child branch inherits
  its parent's, ARN included, and keys minted on the parent work on the parent
  too, so the step always repoints it at the branch itself: a preview never
  vends staging's keys;
- the `lakehouse` external location, `s3://lakehouse` on `neon`.

It runs as `uc-storage-seed`, a service account with `create` and `manage` on
the metastore, with an API key it issues for the run and revokes at the end.
Running it again changes nothing. By hand: `bun scripts/storage-seed.ts
<branch>`.

## Deploying by hand

```bash
bun install
bunx neon login
just deploy <branch>        # e.g. a personal dev branch; asks before a protected one
```

## Adding a service

Host it as a crate (see [AGENTS.md](../AGENTS.md)), make sure its handler
serves `GET /health`, set its secrets on each branch, and add it to the
`functions` of `neon.ts`, with its OAuth resource in `TENANT.resources` (or in
`INTERNAL_FUNCTIONS`, if only the other functions call it, like `authz`).
The deploy workflows pick it up from there.

## One-time setup

- The Neon GitHub integration, connected to this repository.
- The Neon Auth production checklist ([auth.md](auth.md#production-checklist)).
- The `preview`, `staging` and `production` environments in the repository
  settings. `production` requires a reviewer and only admits `main`; `staging`
  only admits `main`.
- "Allow GitHub Actions to create and approve pull requests" in the repository's
  Actions settings, for the release PR.
- The first staging deploy creates `staging`; previews need it to exist.
