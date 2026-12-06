# workgraph-neon

The factory's work-graph MCP server for agents
([`workgraph-mcp`](../workgraph-mcp)) as a Node-API addon, deployed as the
Neon Function `workgraph`. `function/index.ts` forwards each fetch `Request`
into the in-process router (`workgraph_mcp::http::hosted_router`) and streams
tool calls' SSE responses back. Nothing lives in an isolate: MCP is served
without sessions, the work graph is in the branch's Postgres, callers
authenticate with the branch's Neon Auth or a service account's API key, and
what each may do is the `authz` groups it is in.
[docs/factory/workgraph-mcp.md](../../docs/factory/workgraph-mcp.md#hosted-the-workgraph-function)
covers the design, and the gateway auth model with it.

## Build and test

```bash
just test workgraph        # host-native debug addon, two isolates on the local Postgres
just test-arm64 workgraph  # the linux-arm64 bundle in node:24-bookworm-slim
just build workgraph       # the deployable zip, size-gated
```

The tests migrate the `workgraph` database first (`luminescent-migrate
workgraph`), as a deploy does, and seed the callers in the test database
(`function/fixtures/identity.sql`: Neon Auth users, service accounts and their
keys, one revoked and one expired). `function/fixtures/auth.mjs` stands in for
the branch's Neon Auth and signs the users' tokens. `function/fixtures/isolate.mjs` runs the built
handler in a process of its own behind a loopback HTTP server, so two of them
share nothing but the database.

The zip is 6.8 MiB of Neon's 10 MiB (2026-12-06, `release-neon`; 15.3 MiB
unzipped), with olai-auth (its JWKS and PDP clients) and plan review's view
(`assets/plan-review.html`, 2.4 MB) included.

## Its own database

olai-store's Postgres tables (`objects`, `associations`) and its migration
ledger are unqualified, so the work graph gets a `workgraph` database on the
branch, as Unity Catalog gets `unitycatalog`. `luminescent migrate` creates it
when it's missing and migrates it before each deploy. The addon points
`DATABASE_URL` (pooled, for requests) and `DATABASE_URL_UNPOOLED` (direct, for
the startup schema check) at it. `WORKGRAPH_NEON_DATABASE` names another one.

## Runtime configuration

| Variable | |
|---|---|
| `DATABASE_URL`, `DATABASE_URL_UNPOOLED` | Set by Neon for the branch. The users and keys are read from `DATABASE_URL`'s own database (`neondb`) |
| `NEON_AUTH_BASE_URL`, `NEON_AUTH_JWKS_URL` | Set by Neon for a branch with Neon Auth: the issuer of the tokens accepted |
| `WORKGRAPH_RESOURCE` | `release.ts` (`TENANT.resources.workgraph`): the OAuth resource, the access tokens' audience |
| `FACTORY_MCP_ROLES` | Optional override of the [reference](#groups) roles, `NAME=POLICY;…`, which `GET /roles` publishes |
| `FACTORY_ROLE_ACTIONS` | Optional override of the reference roles' actions, `NAME=ACTIONS;…` |
| `FACTORY_MCP_PRINCIPALS` | Optional override of the reference map, `SUBJECT=ROLE;…` (or `SUBJECT=ROLE:POLICY`) |
| `FACTORY_MCP_APP_PRINCIPALS` | Optional override of who gets MCP Apps, `user:<id>` or `group:<name>`, `;`-separated |
| `FACTORY_MCP_APP_TOKENS` | Secret, optional and interim. The desktop's apps token, `[ROLE:]SECRET=POLICY`, until the desktop signs in to Neon Auth ([#27](https://github.com/open-lakehouse/luminescent-lakehouse/issues/27)) |
| `FACTORY_CONTROL_ROOM_URL` | Optional. The control room that results link a plan to |
| `FACTORY_REGISTRY_YAML` | Optional. The registry `list_repos` and `list_profiles` read (`factory-server --registry`'s YAML) |
| `WORKGRAPH_NEON_POOL_SIZE` | Optional. Connections per isolate (default 5) |

### Callers and their grants

A caller presents one of these as its bearer token
([docs/factory/workgraph-mcp.md, "Principals"](../../docs/factory/workgraph-mcp.md#principals-from-configuration)):

- a Neon Auth OAuth access token for the `workgraph` resource (an MCP client
  a person signed in with), or the web app's session token: `user:<id>`;
- a service account's `olk_` API key (an agent, the key on its gateway
  route): `service-account:<name>`. A revoked or expired key is a 401.

Then the `authz` groups it is in, directly or through other groups, decide
what the principal may do ([Groups](#groups)): they must agree on one role.
A principal in none is a 403, as is a banned user. `FACTORY_MCP_TOKENS` is
no longer read (the function logs that it ignores it).

`GET /roles` answers without a token: each role, its policy, and the tools
it reaches, expanded against the server's tool set (app-only tools never).
It names no principal and no credential. The desktop builds an
environment's egress routes from it, one per role, so a route's tool
allowlist is what the function enforces.

### Groups

The function ships its grants, the same on every branch
(`workgraph_mcp::auth::REFERENCE`): a role per group, and MCP Apps for
approvers. `luminescent-migrate workgraph`, the release's deploy step,
creates the groups in the branch's `authz` when they're missing, so granting
is adding a member, and a child branch (a preview of staging) inherits the
members.

| Group | Role | Who |
|---|---|---|
| `factory-operators` | `operator`: every tool a model sees, every action | people |
| `factory-planners` | `planner`: read, `create_plan`, `add_item`, `update_item`, `add_edge`, `annotate`, `submit` | agents (the desktop adds them) |
| `factory-executors` | `executor`: read, `add_item`, `add_edge`, `annotate`, `propose`, `report_change` | agents |
| `factory-reviewers` | `reviewer`: read, `annotate` | agents |
| `factory-approvers` | no role of its own: MCP Apps (plan review) and `approve` for its people who hold one | people, with a role group too |

A person needs a role group and, to approve, `factory-approvers`. Being only
in `factory-approvers` grants nothing, and a service account in it gets
nothing from it: agents never approve.

With `AUTHZ_TOKEN_WORKGRAPH` set (and `AUTHZ_URL`, which the release sets to
the branch's `authz`), the `authz` function decides what each Neon Auth user
and service account may do, with the same groups:
[`factory.cedar`](../authz-neon/function/policies/factory.cedar) is this
table's actions as Cedar policies. The roles still decide which tools a
caller sees, and `GET /roles`. A refusal is logged, not enforced, unless
`FACTORY_AUTHZ=enforce` (`log` is the default for this release). With
`FACTORY_FOUR_EYES=true`, nobody approves a plan they drafted. The desktop's
apps token isn't a principal `authz` knows, so its grant's actions decide.

```bash
# Their Neon Auth user id: `id` in neon_auth."user", e.g.
#   psql "$(bunx neon connection-string <branch> --database-name neondb)" \
#     -c "select id, email from neon_auth.\"user\""
just admin <branch> group add factory-operators user:<user id>
just admin <branch> group add factory-approvers user:<user id>
just admin <branch> group members factory-operators   # who is in it
just admin <branch> group remove factory-approvers user:<user id>
```

Each environment's agents are service accounts of their own, which the
desktop creates in the role's group when you turn on its work graph agents
([docs/desktop.md](../../docs/desktop.md#work-graph-agents)). By hand:
`just admin <branch> service-account create <name>`, `group add
factory-planners service-account:<name>`, `api-key issue <name>`.

A branch may still override the grants with the four variables above (set
like secrets, `bunx neon functions deploy workgraph … --env NAME=…`). Each
replaces its default whole: an override of `FACTORY_MCP_ROLES` keeps the
role names the reference map names, or `FACTORY_MCP_PRINCIPALS` is replaced
too.

The apps token, while it lasts, belongs to the desktop's direct connection
only. Never put it, or an app principal's credentials, on a gateway route:
everything behind the route would get approval.
