# Deployment

The functions run on Neon project `cool-poetry-28343550`. Each environment is a
Neon branch with its own functions, its own Postgres and its own URLs, so a
deploy to one never touches another.

| Environment | Neon branch | Deployed by | When |
|---|---|---|---|
| Preview | `preview/pr-<n>`, off `staging` | [`preview.yml`](../.github/workflows/preview.yml) | every push to a same-repo PR, one run at a time per PR; deleted when the PR closes, after any deploy still running |
| Staging | `staging`, off production | [`deploy.yml`](../.github/workflows/deploy.yml) | every push to `main` |
| Production | the project's default branch (protected) | [`production.yml`](../.github/workflows/production.yml) | a push to `main` that changes `deploy.toml`'s `[release] version` (merging the promote PR, or a rollback), or a manual run that redeploys the pin; approved in the `production` environment either way |

This repository deploys itself the way any deploy repository does, with
[trestle](https://github.com/open-lakehouse/trestle)'s `trestle deploy`
([Deploying from your own repository](#deploying-from-your-own-repository)).
[`release.ts`](../release.ts) says what a release ships: the functions, their
env and triggers, the buckets, how each authenticates its callers, the schemas
they share, and `TENANT` (OAuth resources, web origin, project).
[`deploy.toml`](../deploy.toml) is our deployment of it: the
functions, the web origin, the project, and the branch policy as `[[branches]]`
rules (production protected; `staging` off production; `preview/*` off
staging, with a 7 day TTL and a small compute).
[`neon.ts`](../neon.ts) spreads the `.trestle/release.ts` trestle renders from
the release, plus the one thing deploy.toml can't say: Unity Catalog's
credential vending on the branch being deployed (`deployment` in release.ts).

Staging and previews deploy the release built from their commit. Production
deploys a published release, the one `deploy.toml` pins
([Promoting to production](#promoting-to-production)). Staging and previews call
[`neon-deploy.yml`](../.github/workflows/neon-deploy.yml), which:

1. builds the linux-arm64 bundle of every function in `release.ts`;
2. builds this runner's `luminescent` CLI tarball from the same commit (`just
   cli-archive-dev`), zips the bundles and writes a `manifest.json` of this
   commit (`just release-functions` + `bun scripts/manifest.ts`): the
   release's own assets but the web tarball;
3. runs trestle's deploy action (`trestle deploy <branch> --release <version>
   --assets target/release-assets`), the path a deploy repository takes but
   the download. It checks each asset against `SHA256SUMS` and the manifest and
   unpacks it, refuses a function that doesn't say how it authenticates its
   callers, creates the branch from its rule's `parent` when missing, enables
   Neon Auth, creates the functions' databases, runs the release's `migrate`
   steps (`luminescent-migrate authz` first, over the branch's direct
   connection string, from the CLI tarball), runs `neon deploy
   --update-existing`, reconciles
   Neon Auth (see [auth.md](auth.md)), reports missing secrets, and checks `GET
   /health` on each function. The handler starts the service, and checks its
   schema, before it answers, so a failed start fails the deploy;
4. on previews, sets the preview's own vending key ([The vending
   key](#the-vending-key));
5. where Unity Catalog vends Neon storage keys (staging and previews, `vending`
   in `release.ts`), registers the branch's storage with it
   ([`scripts/storage-seed.ts`](../scripts/storage-seed.ts)): the `neon`
   credential, pointed at this branch, and the `lakehouse` external location
   over the bucket `release.ts` declares. See [Storage](#storage).

The deploy job runs in the matching GitHub environment, so each PR and commit
links to its deployment. On previews, `preview.yml`'s `e2e` job then runs an
OAuth sign-in through the web app's pages for the branch, with a throwaway user
it deletes afterwards ([web.md](web.md#end-to-end-test)). Its `action` job
then deploys the same release to the preview again with trestle's deploy action
([Using the action](#using-the-action)), and `nothing changed` reads that job's
log to check the second deploy changed nothing: no branch, database or Neon
Auth change, and no second `neon deploy` for a function URL.

## Releases

A release is a version of what is deployed and of the desktop app, released
together: the functions, their migrations, `release.ts`, the web app's pages
and the app ([desktop-release.md](desktop-release.md#3-release-pipeline)).
[release-plz](https://release-plz.dev) ([`release-plz.toml`](../release-plz.toml))
versions it through `luminescent-lakehouse`, a placeholder package in the root
[`Cargo.toml`](../Cargo.toml) whose `include` lists the files no crate owns
(the app's UI among them). Commits to those files or to the crates its
`changelog_include` names (the functions', the CLI's, the app's) count toward
the next release. Commits that touch only the docs, the workflows or
`deploy.toml` don't count.

On each push to `main`, [`deploy.yml`](../.github/workflows/deploy.yml) runs:

1. **staging**, as above;
2. **release**: if the commit's version has no `v<version>` tag yet, release-plz
   tags it and creates the GitHub Release from [`CHANGELOG.md`](../CHANGELOG.md),
   as a draft. Otherwise this step does nothing. Only a commit that staged gets
   tagged;
3. **cli**, **release assets** and **desktop**, only for a release: the
   release's assets ([Release assets](#release-assets)), the app's packages
   ([`desktop-release.yml`](../.github/workflows/desktop-release.yml)), then
   **publish**: one `SHA256SUMS` over all of them, attestations, the upload,
   and the release published as GitHub's "latest". To retry a failed publish,
   re-run the run's failed jobs. **factory**, when the release PR also bumped
   the factory's npm packages and `release` tagged `factory-v<version>`:
   factory-release.yml packs and publishes them, on their own
   ([factory/packages.md](factory/packages.md));
4. **promote PR**, only for a release: the `chore: deploy v<version> to
   production` PR (branch `deploy-production`), which sets `deploy.toml`'s
   `[release] version` to the new release
   ([Promoting to production](#promoting-to-production)). Like the release PR,
   it's opened with the default token, so no checks run on it;
5. **release PR**: release-plz opens or updates the `chore: release v<next>` PR,
   which bumps the version and adds the commits since the last release to
   `CHANGELOG.md`, and does the same for the factory's packages when they
   changed (`packages/Cargo.toml`, `packages/CHANGELOG.md`). It's the one
   release PR for both. Review the changelog there. It's opened with the default
   token, so no checks run on it (GitHub runs no workflows for that token's PRs);
   push an empty commit to its branch if you want CI on it.

A release only publishes: it never deploys production. Shipping to production
means merging the release PR, then the promote PR, and approving the production
run. The conventional commit types set the version bump, and release
notes skip `chore`, `ci` and `test` commits. Every release is GitHub's "latest",
which the desktop app's updater will read; the factory's `factory-v*` releases
never are.

If staging fails, nothing is tagged. Fix it and push again, and the release goes
out with that push.

### Release assets

Each release carries what it takes to deploy it without building anything,
from another repository and another Neon account
([#108](https://github.com/open-lakehouse/luminescent-lakehouse/issues/108)). `deploy.yml`'s
`publish` job attaches them after tagging, with the desktop app's packages:

| Asset | What |
|---|---|
| `<fn>-<version>-linux-arm64.zip` | Each `release.ts` function's `dist/`: the bundle that staged in the same run, as `neon deploy` ships it (unbundled) |
| `luminescent-<version>-<target>.tar.gz` | The programs the release's deploy steps run: `luminescent-migrate` (a service's migrations, `luminescent migrate-service`) and `luminescent-admin` (the `authz` data, `luminescent admin`, [auth.md](auth.md)), for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` (glibc 2.28 or newer) and `aarch64-apple-darwin`. The migrations are embedded, so they apply the schema the release's functions check. `luminescent --version` names the release (`v<version>`) |
| `luminescent-web-<version>.tar.gz` | The self-hostable auth pages ([web.md](web.md#self-hosting)) |
| `manifest.json` | Per function: its asset and sha256, `env`, secrets (and `optionalSecrets`, those it runs without), database, whether it migrates, OAuth resource, `callers` (how it authenticates them), the `schemas` it reads, triggers and `requires` (the functions it doesn't work without); the release's deploy `steps`; its sign-in pages and CLI client (`auth`); the CLI tarballs by target; the web tarball; the upstream pins and the commit |
| `luminescent-desktop-*` | The desktop app's packages: `.dmg` for macOS, AppImage and `.deb` for Linux ([desktop-release.md](desktop-release.md#3-release-pipeline)) |
| `SHA256SUMS` | All of the above, for `sha256sum -c` |

Every asset has a build provenance attestation:
`gh attestation verify <file> --repo open-lakehouse/luminescent-lakehouse`.

The manifest takes each fact from one place: the functions, their `env` and
triggers from `release.ts`, `requires` from its `REQUIRES`, `callers` from
`CALLERS`, the schemas from `READS` and `MIGRATES`, `optionalSecrets` from
`OPTIONAL_SECRETS`, `auth` from `releaseAuth`, the OAuth resources from
`TENANT.resources`, and `SECRETS`, `DATABASE` and `NEEDS_PG` from
[`scripts/function.sh`](../scripts/function.sh). Its `steps` are the commands
a deploy runs from the release's own CLI tarball, in order: in the `migrate`
phase, `luminescent-migrate authz` (which migrates the `authz` and
`luminescent` schemas), then `luminescent-migrate <fn>` for each function that
migrates, each with `DATABASE_URL` set to the branch's direct connection
string (`direct-url`).

A step runs only when its own function is deployed. So a function that reads a
schema another function's step migrates requires that function: every function
checks its callers' API keys in `authz.api_keys`, so headwaters, workgraph and
unitycatalog each require `authz`, and a deployment of any of them migrates
`authz` first. trestle deploys a function with what it requires and refuses a
`functions` list that leaves one out, naming it, before anything is fetched.
`bun scripts/manifest.ts` refuses a release that breaks the rule, as trestle's
reader does from the step and function `schemas`, and `just tooling-test`
checks it for every function of this release.

Every function says how it authenticates its callers (`callers`), because a
Neon Function's URL is reachable from the internet, and trestle deploys no
function that doesn't: headwaters, workgraph and unitycatalog take the
branch's Neon Auth (tokens for their OAuth resource) or an `olk_` API key
(`neon-auth`), and authz a token per calling service (`token`). Releases
before v0.0.9 don't say, so trestle can't deploy them.

The format is trestle's distribution manifest
([`olai_stack_topology::distribution`](https://github.com/open-lakehouse/trestle/blob/main/crates/stack-topology/src/distribution.rs)),
and `just tooling-test` validates the manifest against its published JSON
Schema (`distribution.v1.schema.json`, at the trestle release
[`scripts/trestle.ts`](../scripts/trestle.ts) pins). Its `schema` only changes
for a change a reader has to handle; fields like `requires`, `steps`,
`callers` and `schemas` don't, and older readers ignore them. To assemble the
assets locally, after `just build <fn>` for each function and `just
cli-archive <version> <target>`:

```bash
just release-assets <version>    # into target/release-assets/
```

## Deploying from your own repository

[trestle](https://github.com/open-lakehouse/trestle) deploys a release to a
branch of your own Neon project from a repository of your own, with nothing to
build ([#110](https://github.com/open-lakehouse/luminescent-lakehouse/issues/110)).
The repository holds a `deploy.toml`, a `neon.ts`, a `package.json` pinning
the Neon CLI, and a short workflow. Install trestle from Homebrew (`brew
install open-lakehouse/tap/trestle`) or its release tarball
(`trestle-<target>.tar.gz` on
[trestle's releases](https://github.com/open-lakehouse/trestle/releases), with a
`.sha256`).

```bash
trestle init --release 0.0.9 --repository open-lakehouse/luminescent-lakehouse \
  --web-origin https://luminescent-lakehouse.vercel.app \
  --project-id <neon-project>     # deploy.toml, neon.ts, package.json, .gitignore, workflow
npm install                       # the Neon CLI and @neon/config it pins
npx neon login                    # or NEON_API_KEY
trestle deploy dev                # creates `dev` if missing
trestle secrets check dev         # then set what it lists
```

| Command | What |
|---|---|
| `trestle init` | Writes `deploy.toml`, a starter `neon.ts`, `package.json` (`neon`, `@neon/config`), `.gitignore` and `.github/workflows/deploy.yml`: the ones missing. A new `deploy.toml` needs `--release`, `--repository` and `--web-origin`; an existing valid one is kept. `--force` overwrites the other files |
| `trestle deploy [<branch>]` | Deploys to `<branch>`, or to `@default`, the project's default branch whatever Neon named it. Fetches the pinned release into `.trestle/v<version>/` (gitignored), checks each asset against `SHA256SUMS` and the manifest, and writes `.trestle/release.ts`. Then the branch, created when missing (from its rule's `parent`, `--parent`, or the default branch), Neon Auth enabled when it has none, the functions' databases, the release's `migrate` steps from its CLI tarball, `neon deploy --update-existing` (`--allow-protected` for a protected rule, or with `--allow-protected` on the project's default branch), the release's `post-apply` steps, Neon Auth reconciled (OAuth resources, trusted domains, the OAuth server with the web origin's pages, the CLI's client), the secrets check (a warning), and `GET /health` on each function. A second run changes nothing |
| `trestle secrets check [<branch>]` | The manifest's secrets the deployed functions lack, with the command that sets each, and the optional ones with what needs them; exits 1 when a required one is missing |

`-C <dir>` runs them on another directory, `--release <version>` deploys
another release than deploy.toml pins, and `--assets <dir>` reads a release's
assets from a directory (`just release-assets`) instead of its GitHub release,
as this repository's CI deploys the release built from its commit. The Neon
project is `--project-id`, `neon.project_id` or `NEON_PROJECT_ID`, in that
order. trestle drives Neon through `NEON_CLI`, which the action points at the
repository's own `node_modules/.bin/neon`.

The release's migrations run from its own CLI tarball (`cli` in the
manifest, the one for the host's target), so they are always the ones the
release's functions expect: a function refuses a schema with a migration it
doesn't know.

`.trestle/release.ts` holds the release's functions (with `source` pointing at
the unpacked `dist/`s), its triggers, the buckets its functions need (Unity
Catalog's managed storage is on `lakehouse`), and a `branch` hook built from
`[[branches]]`. The starter `neon.ts` spreads it:

```ts
import { defineConfig } from "@neon/config/v1";
import release from "./.trestle/release.ts";

export default defineConfig({ auth: true, ...release });
```

`@neon/config` loads `neon.ts` with jiti, which resolves the gitignored import
like any other, and `neon deploy` zips each `bundler: "none"` source from disk.
So no npm package of ours is needed, and upgrading is a pin bump.

### `deploy.toml`

The contract a deployment is described by: trestle's deploy config
([`olai_stack_topology::deploy_config`](https://github.com/open-lakehouse/trestle/blob/main/crates/stack-topology/src/deploy_config.rs),
JSON Schema `deploy-config.v1.schema.json`), which trestle's Neon renderer
writes from a plan too. It is typed and strict: unknown keys are errors, and a
`schema` other than `1` is refused before anything else. (It was
`luminescent.toml` before; rename the file, and drop a `[[branches]]` rule's
`authz_reset`, which is gone: reset a branch's `authz` by hand, see
[auth.md](auth.md).)

```toml
schema = 1
# The functions to deploy; all of the release's when absent. A function's
# `requires` (the manifest's) must be in it too: every function needs authz.
functions = ["headwaters", "authz", "unitycatalog", "workgraph"]

[release]
version = "0.0.6"                                    # the env release (a leading `v` is fine)
repository = "open-lakehouse/luminescent-lakehouse"  # whose GitHub releases (required without --assets)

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
cli_client = { name = "luminescent CLI", redirect_uris = ["http://127.0.0.1:8765/callback"] }  # over the release's

# The branch policy, first match wins: `match` is a glob over the name (`*`
# matches anything) or `@default`, the project's default branch.
[[branches]]
match = "@default"
protected = true                                     # Neon's protection; deploy passes --allow-protected

[[branches]]
match = "preview/*"
parent = "staging"                                   # deploy creates a missing branch from it
ttl = "7d"                                           # its expiry when created, and neon.ts's ttl
compute = { min_cu = 0.25, max_cu = 1, suspend_timeout = "5m" }
```

Every secret the manifest lists for a deployed function counts as required,
unless the release marks it optional (`optionalSecrets`: unitycatalog's
`NEON_API_KEY`, which only credential vending needs) or `optional_secrets`
names it. `secrets check` notes an optional one with what needs it. Secrets are set once per branch, as for
this repository's own ([Secrets](#secrets)): `neon deploy` leaves env it doesn't
declare alone, and child branches inherit their parent's.

#### Function URLs

An env value, the release's or `[function.<slug>] env`'s, can refer to
another deployed function's URL as `${<SLUG>_FUNCTION_URL}` (the slug in
capitals, e.g. `${AUTHZ_FUNCTION_URL}`). That is the only substitution, and
the function must be one this deployment ships. Neon only gives a function its
URL when the function is first deployed on a branch, so `trestle deploy`
reads the URLs from the branch before `neon deploy`. On a branch that doesn't
have the function yet, it leaves the variable out, deploys, and runs `neon
deploy` again with it set.

The release's unitycatalog finds its policy decision point this way
(`AUTHZ_URL = "${AUTHZ_FUNCTION_URL}"`), and trestle renders the same
references for the integrations it wires.

The pages at `web.origin` see the branch's Auth URL, and your branch trusts the
JavaScript they serve. With the shared origin, that is ours; self-host the
release's `luminescent-web` tarball to avoid both
([web.md](web.md#self-hosting)).

### Using the action

trestle's deploy action installs Node, bun, the repository's npm dependencies
(`bun.lock`, `package-lock.json` or `package.json`) and trestle's release
tarball (checked against its `.sha256`), then runs `trestle deploy`. Pin it by
the commit of a trestle release:

```yaml
- uses: actions/checkout@<sha>
  with: { persist-credentials: false }
- uses: open-lakehouse/trestle/deploy@074b3cd3e2c0f91a0751ec8906ba97aa2af284db # olai-trestle-v0.0.46
  with:
    trestle-version: "0.0.46"
    # branch: preview/x   # the project's default branch (`@default`) when left out
  env:
    NEON_API_KEY: ${{ secrets.NEON_API_KEY }}
    NEON_PROJECT_ID: ${{ vars.NEON_PROJECT_ID }}
```

NEON_API_KEY and NEON_PROJECT_ID are the secret and variable the Neon GitHub
integration sets.

| Input | |
|---|---|
| `branch` | The Neon branch, created when missing; `@default`, the project's default branch whatever its name, when left out |
| `trestle-version` | The trestle release to install (required unless `trestle-assets`) |
| `release` | The release to deploy; deploy.toml's `release.version` by default |
| `assets` | A release-assets directory in place of the GitHub release (zips, CLI tarball, manifest, `SHA256SUMS`), for testing a release before it is out |
| `parent` | The branch a missing one is created from, over its rule's |
| `allow-protected` | `--allow-protected` on the project's default branch where no rule marks it `protected` (`false`) |
| `project-id` | The Neon project, over deploy.toml's and NEON_PROJECT_ID |
| `working-directory` | The deploy repository (`.`) |
| `install` | Install the npm dependencies (`true`) |
| `trestle-assets` | A directory holding a trestle build's `trestle-<target>.tar.gz` and `.sha256`, instead of a release |

Its output is `trestle`, the installed binary, for later steps such as
`"$TRESTLE" secrets check <branch>`.

#### From luminescent's deploy action

`open-lakehouse/luminescent-lakehouse/deploy` and the `luminescent init`,
`fetch`, `migrate`, `auth-setup`, `secrets check` and `deploy` commands are
gone: trestle deploys a release now, from the same `deploy.toml`. A deploy
repository on them moves like this:

1. Deploy v0.0.9 or later: trestle refuses an earlier release, whose functions
   don't say how they authenticate their callers.
2. In the workflow, replace
   `open-lakehouse/luminescent-lakehouse/deploy@<commit>` with
   `open-lakehouse/trestle/deploy@<commit> # olai-trestle-v<version>`, add
   `trestle-version: "<version>"`, and rename `version` to `release`. The
   `repository` input is gone (deploy.toml's `release.repository`), and so are
   the `version`, `log` and `luminescent` outputs (`trestle` is the binary).
   `trestle init` writes a workflow that installs trestle and runs it, if you
   would rather not use the action.
3. In `deploy.toml`, set `release.repository =
   "open-lakehouse/luminescent-lakehouse"`: trestle has no default.
   `[auth] cli_client` can go, since the release names its own.
4. In `neon.ts`, import `./.trestle/release.ts` instead of
   `./.luminescent/lakehouse.ts`, and read `TRESTLE_NEON_BRANCH` instead of
   `LUMINESCENT_NEON_BRANCH`. In `.gitignore`, replace `.luminescent/` with
   `.trestle/`, and delete the old directory.
5. `luminescent deploy <branch>` and friends become `trestle deploy <branch>`
   and `trestle secrets check <branch>`, with the same `-C`, `--release`,
   `--assets`, `--parent`, `--allow-protected` and `--project-id`.
   `--allow-protected` is now refused on any branch but the project's
   default; a `protected = true` rule still deploys a protected branch.
   `--bundles` and `LUMINESCENT_MIGRATE` are gone: the migrations always run
   from the release's own CLI tarball.

`luminescent-migrate` and `luminescent-admin` (`luminescent migrate-service`
and `luminescent admin`) stay in the release's CLI tarball.

## Promoting to production

Production runs the release [`deploy.toml`](../deploy.toml) pins
(`[release] version`), fetched from its GitHub release and checked against
its `SHA256SUMS`, as any deploy repository runs one: nothing is rebuilt.
[`production.yml`](../.github/workflows/production.yml) runs on a push to
`main` that changes the pin. It checks that `v<version>` is a published
release whose commit deployed cleanly to staging (every release did:
release-plz only tags a commit that staged), then waits for a reviewer's
approval in the `production` environment, and runs trestle's deploy action
with no branch and no release: `trestle deploy @default` of the pin. The
`@default` rule marks the branch protected, so no `--allow-protected` is
needed. Vending is off on production, so the vending key and the storage
registration don't apply; Unity Catalog's config is the one the release
shipped (`deployment` in `release.ts` only replaces it where vending is on).
A push that leaves the version alone (a comment, a branch rule) deploys
nothing.

- **Promote**: after each release, `deploy.yml` opens the `chore: deploy
  v<version> to production` PR. Merge it and approve the run. Leave it open, or
  close it, to keep production where it is; the next release updates it.
- **Roll back**: a PR that sets the pin to an earlier release (v0.0.9 or later:
  trestle refuses releases whose functions don't say how they authenticate
  their callers). If the data is the problem, Neon can
  [restore the branch](https://neon.com/docs/postgres/backup-restore/branch-restore)
  to a point in time. Migrations only move forward, so redeploying a release
  that predates a migration fails its schema check: restore the branch first.
- **Redeploy**: run **production** from the Actions tab on `main`. It deploys
  the current pin again; a second deploy changes nothing.

`deploy.toml` isn't part of a release (the placeholder doesn't `include` it),
so a promote PR releases nothing. One file serves both paths, though: its
`functions` are this commit's `release.ts` functions (`just tooling-test`
checks it), which staging deploys, while production deploys them from the
pinned release. After a change that adds a function, production can't be
redeployed or rolled back to a release without it until the release that has
it is pinned: trestle refuses a function the release doesn't ship.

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
`release.ts` declares and leaves the rest alone, so a secret is set once per
branch, in the Neon Console or with
`neon functions deploy <slug> --branch <branch> --src <dist> --no-bundle --env KEY=value`,
and is never declared in `release.ts` or stored in GitHub. headwaters needs
none: it authenticates its callers with the branch's Neon Auth (tokens for its
`headwaters` resource) and `authz`'s API keys, like unitycatalog.
unitycatalog needs `UC_SERVER_KEK`, its key-encryption key, and
`AUTHZ_TOKEN_UNITYCATALOG` (below); see
[its README](../crates/unitycatalog-neon/README.md#secrets). Where it vends
storage keys, it also needs `NEON_API_KEY` (next).
workgraph authenticates its callers with the branch's Neon Auth and
`authz`'s API keys, and ships its roles, a role per `authz` group, the same
on every branch, and its deploy step (`luminescent-migrate workgraph`)
creates the groups. It needs `AUTHZ_TOKEN_WORKGRAPH`, its caller secret for
the branch's `authz` (below), which then decides what each caller may do
(`FACTORY_AUTHZ`, `log` by default, says whether a refusal is enforced, and
`FACTORY_FOUR_EYES` turns on the four-eyes rule); without it, the roles'
actions decide. A grant is a
membership, which a child branch inherits; a caller in no group is a 403.
`FACTORY_MCP_APP_TOKENS`, the desktop's apps token, is optional and interim,
until the desktop signs in to Neon Auth (#27); it never goes on a gateway or
proxy route. `FACTORY_MCP_ROLES`, `FACTORY_ROLE_ACTIONS`,
`FACTORY_MCP_PRINCIPALS` and `FACTORY_MCP_APP_PRINCIPALS` only override the
shipped grants on a branch. `FACTORY_MCP_TOKENS` is no longer read. The
function publishes the roles at `GET /roles`, and the desktop builds an
environment's routes from them.

People get a role through `factory-operators`, and plan review (MCP Apps,
`approve`) through `factory-approvers` too:

```bash
just admin <branch> group add factory-operators user:<id>
just admin <branch> group add factory-approvers user:<id>
```

Each environment's agents are service accounts of their own, which the
desktop creates and adds to the role's group (`factory-planners`,
`factory-executors`, `factory-reviewers`) when you turn on its work graph
agents. An account made by hand works the same way: `just admin <branch>
service-account create <name>`, `group add factory-planners
service-account:<name>`, and `api-key issue <name>` (shown once).
[The function's README](../crates/workgraph-neon/README.md#groups) lists what
each group grants.

A user's id is their Neon Auth user id (`id` in `neon_auth."user"`). Revoke
a key with `just admin <branch> api-key revoke <key id>` (`api-key list`
shows the ids); the function stops accepting it within seconds. See
[its README](../crates/workgraph-neon/README.md#callers-and-their-grants).

### The vending key

Unity Catalog mints the storage keys it vends through Neon's API, with
`NEON_API_KEY`, a **project-scoped** Neon API key, on the branches where
vending is on (`vending` in `release.ts`: staging and previews; production is off
and holds no key). Without it there, the function refuses to start (503).

Its blast radius is the whole project, far beyond storage. Neon has no
credentials-only scope yet. In Neon's words, a project-scoped key "cannot
create projects, mint API keys, or read any other project. It can still change
and delete everything inside that project": every branch, database, role,
function and bucket, production's included. So:

- it is never the GitHub integration's `NEON_API_KEY`, which is
  account-scoped and reaches every project;
- it is a function secret, set once per branch, never in `release.ts` or the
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
it, `AUTHZ_TOKEN_<SERVICE>`; today Unity Catalog asks, with
`AUTHZ_TOKEN_UNITYCATALOG`, and workgraph, with `AUTHZ_TOKEN_WORKGRAPH`
(headwaters has `AUTHZ_TOKEN_HEADWATERS` reserved, and opensharing gets its
own once a release ships it). The manifest
lists a caller's token under authz only while the release ships that caller and
it uses the token (`NAME@fn` in scripts/function.sh), so a deployment needs no
`optional_secrets` for them. Generate each one with `openssl rand -base64 32`.
Set it on the `authz` function, and the same value, under the same name, on
that service's function: Unity Catalog reads `AUTHZ_TOKEN_UNITYCATALOG` as
`policy.token` of its `authorizer` policy, and refuses to start (503) without
it. workgraph reads `AUTHZ_TOKEN_WORKGRAPH`, and without it falls back to its
roles' actions (and logs that). A caller may only ask about its own Cedar namespace. A service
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

workgraph's the same way, with `AUTHZ_TOKEN_WORKGRAPH` on `authz` and
`workgraph` (`just build workgraph`).

opensharing will need its own
(`SHARING_SERVER_CONFIG_YAML`, `SHARING_PROVIDER_TOKEN`, its KEKs); set them on
staging and production before adding it to `release.ts`.

A branch created from another copies the parent's functions, with their
environment, so previews (and branches `trestle up --neon-branch new` creates)
get staging's secrets. A branch the function is added to later doesn't: set
the secret there by hand.

## Storage

Every branch has a private `lakehouse` bucket (`buckets` in `release.ts`), which
`neon deploy` creates; a child branch inherits its parent's objects,
copy-on-write. Unity Catalog's managed storage root is `s3://lakehouse/managed`,
on the `neon` credential (both config, in `release.ts`).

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
just deploy <branch>        # e.g. a personal dev branch; asks before production
```

`just deploy` is what CI runs: it builds every function and this host's CLI
tarball from the checkout (`just cli-archive-dev`), then `trestle deploy
<branch> --release <version> --assets target/release-assets` with the
trestle on your `PATH` (`brew install open-lakehouse/tap/trestle`, at
[`scripts/trestle.ts`](../scripts/trestle.ts)'s version), then registers the
branch's storage. `trestle secrets check <branch> --release <version> --assets
target/release-assets` reports a branch's missing secrets the same way.

## Logs

Neon Functions log what a handler writes through `console.*`, at the
method's severity (`debug` → `DEBUG`, `log` and `info` → `INFO`, `warn` →
`WARN`, `error` → `ERROR`), plus the platform's `invoke begin` and `invoke
end` (scope `neon.function.request`). They drop whatever is written straight
to stdout or stderr, which is where native code's output goes. So each addon
writes its tracing through [`crates/neon-log`](../crates/neon-log/src/lib.rs):
the handler calls the addon's `logTo` at load, and every event comes back to
the `console` method of its level, under scope `neon.function.app`, as one
JSON object:

```json
{"level":"INFO","message":"decision","caller":"UNITYCATALOG","principal":"Lakehouse::User::\"…\"","action":"UnityCatalog::Action::\"GetTable\"","resource":"UnityCatalog::Table::\"main.sales.orders\"","decision":"Allow","policies":"[\"admin\"]","errors":"[]","target":"olai_pdp::decision"}
```

Neon stamps the time. The same two variables drive every addon, set like
any function's env (`[function.<slug>].env` in `deploy.toml`, or `neon
functions deploy <slug> --env KEY=VALUE` for a one-off):

- `RUST_LOG`: the filter (an `EnvFilter` directive); without it, each addon's
  own `info` defaults (workgraph's include `factory_core`, for log mode);
- `LOG_FORMAT`: `json` (the default) or `text`.

A target, a message or a field value is a substring of the record, so
`--body-contains` finds it. A function's service name is
`neon-function/<slug>`. To filter on a level, use `--severity-text WARN`; Neon's
backend doesn't support `--minimum-severity` for functions yet.

```bash
bunx neon logs query --branch staging --source function --since 1h \
  --service-name neon-function/unitycatalog --severity-text WARN
```

[auth.md](auth.md) has the PDP's decision log, Unity Catalog's audit log and
the factory's log mode.

## Adding a service

Host it as a crate (see [AGENTS.md](../AGENTS.md)), make sure its handler
serves `GET /health` and authenticates its callers, set its secrets on each
branch, and add it to the `functions` of `release.ts`, with its OAuth resource
in `TENANT.resources` (or in `INTERNAL_FUNCTIONS`, if only the other functions
call it, like `authz`), how it authenticates its callers in `CALLERS`, and the
schemas it reads in `READS` (with `authz` in its `REQUIRES` when it reads
`authz`).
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
