# Hosts for factory sessions

Status: managed sandboxes are built, and a first task ran end to end on them
(lakehouse-data's factory, mangrove#372 → mangrove#390, 2026-11-28).
Factory-provisioned pools are still a design, for later.

[execution.md](execution.md#environments-chosen-at-submission) places each
session in an environment. An environment is either a connected host that
someone else started (`placement.host`) or a sandbox Omnigent provisions for
the session (`placement.managed`). This doc covers what the factory needs to
run its sessions in sandboxes on hosted Omnigent:

- a cap on how many runs work in an environment at once, with a queue;
- a GitHub credential for the factory's own identity;
- the toolchain setup each session needs.

A third kind of environment, a **pool** of hosts the factory provisions and
keeps itself, stays designed [below](#later-pools-of-factory-hosts) for when
managed sandboxes stop being enough.

## Why

- **The factory has one identity.** A hosted factory works as its Databricks
  App's service principal. Whatever runs its sessions has to work as that
  principal, or with credentials it hands out.
- **Parallelism.** How many runs work at once should be a setting. Today
  nothing limits it: dispatch starts a session for every ready task.
- **GitHub.** Sessions clone private repos, push branches and open PRs as the
  factory's GitHub App, not as a person.
- **Isolation.** One run's checkout, build output and shell stay away from
  another's.

## What hosted Omnigent's managed sandboxes do

Checked on 2026-11-27 against our hosted Omnigent, with a throwaway service
principal and the operator, all cleaned up afterwards:

- **A service principal gets one.** `POST /v1/sessions` with
  `host_type: managed`, `sandbox_provider: databricks-lakebox`, and the
  repo as `workspace` (`https://github.com/<repo>.git#<branch>`), made with
  the principal's M2M token, provisions a sandbox in about 20 seconds. The
  first turn answered within a minute. Inside the sandbox,
  `databricks current-user me` is the service principal, and the harness
  reaches models with that principal's own credential.
- **The repo is cloned before the session starts**, into
  `~/workspace/<repo>`. That's the URL the reconciler already sends for a
  managed target.
- **GitHub comes from the creator's Databricks Git credential.** The
  sandbox's git credential helper fetches it from the workspace
  (`/api/2.0/git-credentials`), and `gh` is logged in with it. A service
  principal can hold one. With a `gitHub` credential holding an installation
  token of the factory's GitHub App (`open-lakehouse-factory`), the sandbox
  cloned the private `lakehouse-data` repo. `gh api`, `gh pr list` and a
  `git push --dry-run` all worked. Without a credential that reaches the repo,
  the launch fails with a clone error.
- **One sandbox per session.** Each managed session gets a new sandbox and a
  new host. Deleting the session removes its host. There's no cap, no queue
  and no warm pool.
- **The default image only.** `GET /v1/sandbox-profiles` lists no profiles,
  so there's no custom image and no setup step. The image has git, `gh`,
  `uv`, Node, the Databricks CLI and the harnesses, but Rust is Ubuntu's 1.75.
  That's too old for our repos.

The open-source Omnigent's `databricks` provider differs. It creates the
sandbox with the creator's browser-linked Databricks connection, which a
service principal can't have. Hosted runs its own provider, `databricks-lakebox`.

## Managed sandboxes for the factory

```yaml
environments:
  - name: sandbox
    capabilities: [gh, "toolchain:rust", isolated]
    max_sessions: 4            # runs that work here at once (default: unlimited)
    placement:
      managed: { provider: databricks-lakebox }
```

Placement doesn't change:
[`placement::resolve`](../../crates/factory-core/src/placement.rs) picks
environments by name and capabilities, and never reads the placement kind.
The managed target already maps onto Omnigent's create fields
([execution.md](execution.md#environments-chosen-at-submission)).

### A cap per environment

`max_sessions` applies to any environment, not just managed ones. It bounds a
named host as well.

- **A run takes a place** when its first session starts in the environment
  (`start_session`), and **holds it for the run**, not the session. A task
  run has at most one active session at a time. The implementer's session
  goes idle when its PR opens, and the reviewer's sessions follow it in the
  same environment, so a review doesn't need a second place.
- **It gives the place back** when the run finishes, fails, is canceled or
  escalates (`runs::finish`), and when it reaches `awaiting_merge`. Waiting
  for a person to merge can take days, and nothing runs meanwhile.
- **The count comes from the runs.** A place is a run in the environment
  that has started a session and hasn't given its place back. That's already
  in the run records, so a restarted server counts the same places without a
  record of its own.

### Waiting for a place

A run that would start a session while its environment is full waits instead
of failing. Today `start_session` fails the run with a stall when it can't
build a target.

- The run stays `QUEUED`, and its `waiting` field (a `PlaceWait`) names the
  environment and when it started waiting. That's a field of the run rather
  than a step, because the executors number a run's next session by its
  steps. The control room shows the run as queued there, with its place in
  line, which `ListPlaces` reports across every graph
  ([packages.md](packages.md#queued-runs)).
- Runs get places first come, first served, in the order they started
  waiting, across every graph. A free place goes to a newcomer only once
  every run that waited longer has one, so the order holds however the pass
  walks the graphs.
- The actions after the session that has to wait (the stage it would set)
  wait with it, so the run's stage doesn't run ahead of a session that
  hasn't started.
- A wait isn't an attention item: it's normal, and it ends by itself.
- A run that's already working never waits: its place stays until it ends.
  A run that was retried is a new attempt, and it waits behind the runs
  already in line.

A planner session follows its plan for the plan's whole life
([`plan.v1`](execution.md#planv1-planning)), so in a capped environment it
holds a place that long. Planner profiles should default to an environment of
their own.

### The factory's GitHub credential

The sandbox gets GitHub from its creator's Databricks Git credential, so the
factory's service principal holds one. The factory sets it up itself, with
its own Databricks credential:

- The credential is a `gitHub` credential (user `x-access-token`) holding an
  installation token of the factory's GitHub App, scoped to the repos the App
  is installed on. The factory already holds the App's key for `CodeHost`
  (`--github app`).
- An installation token lasts an hour. So a background task in the factory
  (`--git-credential-refresh`) mints a new one ten minutes before the old one
  expires and updates the credential (`PATCH /api/2.0/git-credentials/{id}`).
  It creates the credential if it's missing. When the next one is due goes by
  the wall clock, checked every minute, not by one sleep until then: tokio's
  timer stops while a laptop sleeps (#449). The task runs outside the
  reconciler's pass. A failed refresh is retried and logged, as an error once
  the current token is close to expiring. An attention item for it waits for
  attention that isn't tied to a graph, since every attention item belongs to
  a graph's root today.
- **One owner.** A token covers one installation, the App's on one owner. The
  API allows a principal several Git credentials, but only one is the default
  for GitHub, and that's the one the sandbox gets. So the sessions reach one
  owner's repos (`--git-credential-owner`), and the credential is that
  owner's: `factory-github-app:<owner>`, the principal's default.
- Any process in the sandbox can use the credential through the helper,
  including the agent's shell. That's the same exposure the hand-run sandbox
  hosts have, and the App's permissions bound it. Approval gates on pushes and
  GitHub writes stay in the agent specs.

A long-lived token of a bot account would avoid the refresh, but it can't be
scoped to an installation, and it would need rotating by hand.

**On an external host.** A host the operator runs (the local factory, owner
mode) has no Databricks Git credential to read, so without the App's token
its sessions push with the operator's own `gh` and git credentials. Those
reach every repo the person can push to, and only push asks bound them. So
the same task also keeps the token in a file (`--git-credential-file`): the
token and a newline, mode 0600, replaced by a rename ten minutes before it
expires. On a laptop that slept through that, the file is replaced within a
minute of waking: until then, a token that expired during the sleep is the
one on disk, and a session's `gh` gets 401 (#449). The host reads it through a git config and a `gh` config directory
of its own, which an Omnigent session only sees through
`OMNIGENT_RUNNER_ENV_PASSTHROUGH` and `GH_CONFIG_DIR`
([factory-server's README](../../crates/factory-server/README.md#running-as-a-databricks-app)
has the recipe, #407). The same one-owner limit applies, and with both sinks
on, both get the same token.

- **A file, not an endpoint.** A loopback `git credential` endpoint on
  factory-server, behind `/mcp`'s static tokens, was the alternative. `gh`
  doesn't use git's credential helpers, so either way it needs the token
  in its own config (`hosts.yml`) or `GH_TOKEN`. With an endpoint, that
  takes a client and a second secret, the endpoint's own token, stored where
  the session can read it, which guards nothing more on one user's machine.
  The endpoint would also be a route that hands out a push credential, which
  the `/mcp` token policies (workgraph tools) don't describe. And a file
  keeps working while the server restarts: its token is good until it
  expires.
- **A default, not a boundary.** The session still runs as the operator, so
  it could read their keychain, `~/.config/gh` or ssh-agent. Giving the host
  only this credential makes the App's token the path every agent takes.
  Running the host as a dedicated user, with none of the operator's
  credentials, would enforce it. The file then has to be readable by that
  user, so the server runs as that user, or a later change gives the file a
  group.
- The composition wires it up: `omni host` with only this credential, and
  pushes through the API so GitHub signs the commits as the App
  (lakehouse-data's `docs/proposals/factory-push-credentials.md`).

**The App's installation is the factory's boundary.** The factory can only
clone, push to and open PRs on repos the factory App is installed on, so
setting it up includes picking those repos. That limit is intended: the
installation decides where the factory may work, and its permissions decide
what it may do there. The same goes for a person's own managed sessions.
Their credential is a token from the Databricks GitHub App, so a private repo
works only if that App's installation in the org includes it.

### Setup

Hosted Omnigent offers no image or setup step, so each session sets up what
the default image lacks, mostly a current Rust toolchain. That lives with the
agents the composition ships: a skill the executor and reviewer follow first
(`rustup` with the repo's pinned toolchain, then `cargo-nextest`, `just` and
`gh-stack`). A session also starts with a cold build. Both costs come with
every session. Measured on the first task (mangrove, one crate's change):

| | Time |
|---|---|
| Submit to a running managed session | about 23 s |
| The setup skill | 19–20 s per session |
| The first `cargo nextest` of one crate's tests, in a fresh sandbox | 2 min 49 s |
| The implementer's change, tests and checks | 12½ min |
| A review round (its own sandbox, its own setup) | about 13 min |
| Submit to awaiting merge, two review rounds | 46 min |

Setup is cheap. The cold build is the cost a pool would save, and each
reviewer pays its own, since every session gets a new sandbox. A session's
later shells see only what the setup wrote to its rc files, so an agent's
shell may run the image's old `cargo` until it sources the skill's
environment file.

When hosted offers sandbox profiles with a custom image and a setup step, the
environment names a profile (`sandbox_profile`) and the skill shrinks to a
check.

## Later: pools of factory hosts

If per-session setup and cold builds cost too much, or a session needs
something a managed sandbox can't give it, the factory can provision hosts
itself. It would run them as fixed slots that keep their home across runs, so
clones, toolchains and build caches stay warm. lakehouse-data's hand-run
factory hosts (its `omnigent/docs/factory/sandbox.md`) are this, operated by
hand. The design is kept here so it can be picked up later.

```yaml
environments:
  - name: rust
    capabilities: [gh, toolchain:rust]
    placement:
      pool:
        provider: databricks-sandbox
        max_hosts: 4          # also the environment's max_sessions
        warm_hosts: 1         # kept started while idle (default 0)
        restart_after: 12h    # restart a ready host started longer ago
        setup: sandbox/       # the composition's setup directory
        workspace_root: /home/sandbox-agent/work
```

- **Slots and leases.** Hosts are fixed slots, `<environment>-1` to
  `<environment>-N`. A run's place in the environment becomes a **lease** on
  one ready slot, taken and given back exactly like a place above. The
  reviewer uses the run's host after the implementer. A lease is a record of
  its own (pool, slot, host id, run, when it was taken), written in the same
  pass as the run, so a restarted server never gives a host to two runs.
- **The keeper.** A cold sandbox takes about 2½ minutes to set up, and a start
  about 30 seconds, so a background task per pool does the slow work. The
  reconciler only leases a host that's already ready. Each round, the keeper:
  - keeps `warm_hosts` ready, plus one per waiting run, up to `max_hosts`;
  - restarts a ready host started more than `restart_after` ago, before it's
    leased again, so a lease starts with at least half of the platform's 24
    hours left (a leased host is never restarted);
  - stops idle hosts above `warm_hosts`;
  - marks a leased host that went offline `broken` and starts it again (the
    session's failure is the run's, and its retry takes a new lease);
  - raises `HOST_UNAVAILABLE` when a slot keeps failing setup.
  Slot states (`absent`, `starting`, `ready`, `leased`, `stopping`,
  `stopped`, `broken`) live in the slot records beside the leases.
- **The provider seam.** The pool logic is generic. A provider only does the
  cloud operations:

  ```rust
  #[async_trait]
  pub trait HostProvider: Send + Sync + 'static {
      fn name(&self) -> &str;
      async fn status(&self, slot: &Slot) -> Result<SlotStatus>;
      /// Create or start `slot`, run the pool's setup, and return its
      /// Omnigent host id once the host is online. Idempotent.
      async fn ready(&self, pool: &PoolSpec, slot: &Slot) -> Result<HostId>;
      async fn checkout(&self, pool: &PoolSpec, slot: &Slot, repo: &RepoRef) -> Result<()>;
      async fn stop(&self, slot: &Slot) -> Result<()>;
      async fn delete(&self, slot: &Slot) -> Result<()>;
  }
  ```

  `cli::run` builds the providers the registry's pools name, through
  `FactoryBuilder`, and refuses a pool whose provider isn't there. A
  `FakeProvider` beside `FakeDriver` covers leases, waiting, release and
  restart in the reconciler tests. The first provider would be Databricks
  Sandboxes (`/api/2.0/sandboxes`, `sandbox-files` and `sandbox-exec`),
  created by the factory's service principal so the hosts register as it.

## Work

1. **`max_sessions` and the queue** in the framework: the registry field and
   its proto, taking and giving back places in `start_session` and
   `runs::finish` (and at `awaiting_merge`), waiting runs, and reconciler
   tests with `FakeDriver`.
2. **The GitHub credential refresher** in factory-server, beside
   `--github app`, tested against a fake Git credentials API. Built:
   `--git-credential-refresh` ([factory-server's README](../../crates/factory-server/README.md#running-as-a-databricks-app)),
   and `--git-credential-file` for an external host (#388).
3. **lakehouse-data:** a managed `sandbox` environment in its registry, the
   factory service principal's grants, and the setup skill for the executor
   and reviewer. Then one task end to end on it. Built, and the task ran:
   implement, a signed push, two review rounds with a fix round between,
   and the merge. Its runs found and fixed: the session's branch on a managed
   sandbox (#257), the slice key for a managed session (#258), MCP sessions
   that idled out (#259), a closed PR on a reused branch name (#260), and
   the implement prompt's missing node (#261).
4. **The control room:** queued runs with their place in line: `ListPlaces`
   in factory.v1, and the run's card and inspector
   ([packages.md](packages.md#queued-runs)).
5. **Later, if needed:** pools, as above.

## Open questions

- **Does a running sandbox see a refreshed token?** The git helper fetches
  the credential per operation, so it should. `gh`'s token is written at
  launch (under `/dev/shm`), so lakehouse-data's setup skill points `gh` at
  `git credential fill` on every call. The refresher kept the workspace's
  credential current through the first task, but no session of it ran past
  an hour, so a long session is still untested.
- **Idle sandboxes.** A managed sandbox suspends after the deployment's
  `keep_warm_s`, and a message to its session provisions a new one. The
  factory stops a session when nothing waits on it (a reviewer after its
  verdict, the implementer at `awaiting_merge`) and archives a run's sessions
  when the run ends ([operating.md](operating.md#sessions-while-a-run-waits-and-after-it-ends)).
  Hosted's `keep_warm_s`, and whether a stop frees the sandbox at once, are
  still to be checked.
- **Branches.** Answered on 2026-11-27, on the first factory task on
  managed sandboxes: hosted refuses `git {branch_name, base_branch}` on a
  managed session (HTTP 422, "git worktree creation requires host_id"). So
  the driver sends the session's branch only to a connected host, and on a
  managed sandbox, cloned at the base branch, the agent creates its branch
  itself. The run still records the branch it would have had.
- **Worktrees on a connected host** (#387, #383). Every session there with a
  repo works in a worktree of its own, so nothing changes the repo's checkout.
  An implementer's branch is cut from the base branch's head as GitHub has it
  now. The factory sends that commit as `<sha>^{commit}`, so the host
  fetches it when it lacks it (`ResolvedSessionSpec.base_ref`). Without a
  code host it sends `origin/<base>`, which Omnigent fetches only when the
  host has none. A review's worktree is at the reviewed PR's head, on a
  scratch `factory/review-…` branch, since Omnigent has no detached
  worktree. Omnigent's side of it is #398. The run's end removes them
  ([operating.md](operating.md#worktrees-and-branches-on-a-connected-host)).
- **Setup cost.** Measured ([Setup](#setup)): setup is about 20 s, a cold
  build of one crate's tests about 3 minutes, paid by every session. Whether
  that's enough for pools depends on how often the factory builds a whole
  workspace cold (#263).
- **Answering an agent's question.** A sub-agent's ask is raised on its
  parent session, and resolving it there doesn't reach the sub-agent. A
  declined Claude tool permission reaches the agent as "Tool call denied by
  user", without the resolution's comment (#264). The design that fixes both
  is [operating.md](operating.md#answering-an-agents-question).
- **Tool errors through the AI Gateway.** The gateway in front of `/mcp`
  replaces an `isError` result's text with "The external MCP tool failed".
  So workgraph-mcp sends the errors an agent can fix as JSON-RPC errors,
  whose message the gateway keeps
  ([workgraph-mcp.md](workgraph-mcp.md#errors), #265). An internal error
  still arrives as the gateway's text.
- **Signed commits.** lakehouse-data's implementer publishes its commits
  through GitHub's API, which GitHub signs as the App (mangrove's ruleset
  requires signed commits). A stack layer, pushed by `gh stack`, is still
  unsigned (lakehouse-data#118).
