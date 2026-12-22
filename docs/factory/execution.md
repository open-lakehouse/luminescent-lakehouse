# Executing a work graph on Omnigent

[work-graph.md](work-graph.md) fixes what a plan is. This doc fixes how a plan
runs: what the control plane needs to know to start an Omnigent session for a
node, which records it keeps while the session works, how PRs, reviews and
releases come back into the graph, and what the operator sees.

Two workflows come first:

- **Planning.** A planner agent turns a goal into a graph through the
  work-graph MCP server, split by target repo and release unit.
- **Execution.** The control plane walks the approved graph. A Task becomes an
  implementing session, then one or more PRs (possibly a stack), then review
  sessions, then a wait for the merge. Gates hold the rest of the plan until a
  PR merges or a release is out.

## Generic line, specific messages

The factory is generic in its *production line* and specific in the
*messages* that travel along it.

- **The line** is the same for every kind of work: a node gets a `Run` (one
  attempt) in an environment chosen at submission, the run is a sequence of
  `Step`s, steps produce `Artifact`s, gates
  hold nodes back, and anything a person must act on becomes an `Attention`
  item. A per-kind executor drives the line.
- **The messages** are typed and allowed to be specific. A Task names its
  repo, and an extension can add intent to it (a gh-stack layer). A step that
  ran a session carries the Omnigent session id, agent version, host, harness
  and model. A PR artifact carries its place in a PR group.

The split between the two is a code boundary: see
[The extension seam](#the-extension-seam).

Omnigent is the execution substrate, and we lean on it instead of abstracting
it away. Sessions, agent specs and their versions, hosts and managed
sandboxes, harness and model overrides, PR detection, ASKs, cost tracking and
sub-agents all come from Omnigent. The factory records them in typed fields and
adds only what Omnigent doesn't have: the plan, its ordering, PR groups, gates,
and the operator's single inbox.

## What Omnigent gives us

Checked against omnigent 0.22.0, the installed package, on 2026-11-16.

| Need | Omnigent | Consequence |
|---|---|---|
| Start a session | `POST /v1/sessions`: `agent_id` (an `ag_…` id), `host_type` (`external` or `managed`), `host_id` + absolute `workspace`, or a managed `workspace` as a git URL with `#branch`; `sandbox_provider`, `sandbox_profile_id`; `git {branch_name, base_branch}`; `model_override`, `harness_override`, `reasoning_effort`; `labels`; `parent_session_id`; `project_id` | Everything a profile needs is a create field |
| Idempotent create | none | Dedupe by label (`factory.run`, `factory.step`) and look up before creating |
| Observe | status `launching`, `running`, `waiting`, `idle`, `failed`; an SSE stream without replay; a snapshot with `total_cost_usd` and `last_task_error` | SSE for liveness, the snapshot to reconcile after a restart |
| PRs | detected from `gh pr create` on the runner, many per session, with `state` and `relationship` | Detection is free; stacks aren't modeled |
| ASKs | `ElicitationRequestEvent` on the stream (a sub-agent's mirrored to its ancestors, naming its own session), resolved by `POST /v1/sessions/{id}/elicitations/{eid}/resolve` on that session | No list-pending route, so the factory keeps its own list from the stream and the snapshot ([operating.md](operating.md#answering-an-agents-question)) |
| Budgets | the agent policy's `cost_budget` | Per-session limits stay in agent specs |
| Push to us | none (no webhooks) | SSE plus polling |
| Visibility | a session belongs to its creator; `PUT /v1/sessions/{id}/permissions` grants a user or group read, edit or manage (0.23), and hosted Omnigent allows read only | The factory's sessions are its own, so it shares them with `--omnigent-share` (read on hosted) |

The factory talks to Omnigent through one trait,
`factory_core::driver::OmnigentDriver`, so tests use a deterministic fake
(`driver::fake::FakeDriver`) and production the adapter over
`crates/omnigent-client` (`driver::omnigent::OmnigentAdapter`, feature
`omnigent`). How it models 0.22:

- **Create-or-find.** Before creating a step's session, the driver looks it up
  by its `factory.run` and `factory.step` labels with `find_sessions`, which
  pages through the caller's sessions and filters on the client (0.22 has no
  label filter). The prompt goes with the create, as its initial item, so a
  found session never needs it again.
- **The stream.** A turn starts with `response.in_progress`. The stream never
  ends and has no replay, so a step's session is done when its status is
  `idle` after its turn (or its follow-up's turn) started, and after a restart
  or a dropped connection the state comes from the snapshot, which counts the
  turns so far. `last_task_error` stays a string map.
- **PRs** aren't on the stream or the snapshot: the adapter reads
  `pull_requests()` whenever a turn ends.
- **Sharing.** The factory starts sessions under its own identity, a service
  principal on Databricks. On a server with accounts, the people who sign in
  to Omnigent's UI see only their own sessions and the ones shared with them,
  so they wouldn't see the factory's. With `--omnigent-share`
  (`principal=level,…`), the adapter grants each principal its level on every
  session it creates or finds again, with `ensure_minimum`, so a grant raised by
  hand stays. A refused grant is logged and the session runs anyway. A group
  works only where the server's permission store resolves group membership,
  and Omnigent's default store doesn't, so name users where groups don't
  reach.
- **Agents** resolve by name, the user's own (`scope=user`) first. **Hosts**
  report `configured_harnesses`, and a session is only placed on a host that
  has its harness ready.

## What a node says (hashed intent)

A node must say enough to be dispatched without guessing. Anything that changes
what gets built is in the payload, so it's hashed into the revision and
covered by approval.

**`Plan`** adds:

- `repos`: the target repositories. Each has its base branch, criteria file and
  release tool (`release-plz`, `release-please`).
- `planner_profile`: the profile its planning runs use.
- `budget_usd`: the plan's spend cap.

**`Task`** adds:

- `repo` and `base_branch`.
- `change_title`: the title of the PR.
- `extensions`: extra intent, each a `google.protobuf.Any` of a type a
  registered task hook interprets, hashed in order. An extension might add a
  stack layer (the tasks of one stack share its name) or a release intent
  (the package the change releases and a bump hint).
- `profile` and `review_profile`: profile names, see below.
- `prompt`: a `PromptRef`, either inline markdown (by default, the node body)
  or a prompt-registry name and alias.
- `requires`: capability labels the task needs from wherever it runs (`gpu`),
  beyond what its repo and profile need. They narrow where it can run, so
  they're intent. *Which* environment it runs in isn't: that's chosen at
  submission (see [Environments](#environments-chosen-at-submission)).

**`Gate`** is a new kind, described [below](#gates).

The resolved values (which agent version ran, in which environment, with which
prompt version) aren't intent. They go on the step.

## Profiles: thin pointers into agent specs

Agent behavior lives in Omnigent agent specs. They're maintained with the
composition that deploys the factory and versioned on the server: tools, policies, budgets,
skills, MCP servers, sub-agents. The factory doesn't re-model any of that.

A **profile** names an agent and the per-session overrides Omnigent accepts at
create time, and nothing else. Profiles live in the execution registry, a YAML
file next to the target repos and the environments (see
[`crates/factory-core/registry.example.yaml`](../../crates/factory-core/registry.example.yaml)). It's
loaded at start (`factory-server --registry`), checked (unique names, a known
reasoning effort, defaults and environments that exist), and served read-only
by `ListProfiles`, `ListRepos` and `ListEnvironments`:

```yaml
defaults: { planner: planner, executor: executor, reviewer: reviewer, environment: local }
profiles:
  executor:
    agent: factory-executor        # spec name; resolved to its ag_ id and version
    model: opus                    # model_override, optional
    reasoning_effort: high
    requires: [gh-stack]           # what the agent's tools need
    mcp_registry_services: [workgraph-executor]  # registry MCP services, by id
  reviewer:
    agent: factory-reviewer
    environment: decide            # a default only
```

A node that names no profile uses the matching default.

- `agent` is the spec `name`, which is the agent's identity on the server.
  The factory
  resolves it to the current `ag_…` id and version at dispatch.
- `harness`, `model` and `reasoning_effort` are set only to override the spec.
- `environment` is the profile's *default* environment, or `decide`. Where a
  session actually runs is chosen when the work is submitted (below).
- `requires` lists what the agent needs from any environment it runs in.
- `mcp_registry_services` names the MCP services of the Omnigent server's
  registry that the profile's sessions may call (Omnigent 0.23's
  `mcp_registry_services`; ids as Omnigent checks them, at most 40). An
  environment's egress routes are such services: the gateway adds the route's
  credential, so a session names its route and holds no token
  ([workgraph-mcp](workgraph-mcp.md#agents-never-hold-a-credential-the-gateway-injects-it)).
  The resolved session spec records them.
- **`decide`.** A choice can be left to the `Decider`, a quick
  classification of typed questions rather than a full agent turn. It answers from the node,
  the repo and the run so far, with a deterministic fallback, and only ever
  among the environments that meet the requirements. The question, the
  answer, its confidence and whether the fallback was used are recorded on the
  step.

A workflow that is a fixed sequence of agent steps belongs in an Omnigent
agent: one orchestrating spec with sub-agents. The factory sees its top
session. The reviewer is the example: the factory starts one review session,
and that agent may fan out to sub-agents on other harnesses and models. The
factory reads only its verdict.

At dispatch the factory snapshots a **`ResolvedSessionSpec`** onto the step:
agent id and version, harness, model, effort, the environment and the rule
that chose it, host or sandbox, workspace and branch, prompt name and version,
and the labels it stamped. That's what traceability points at. It isn't
hashed.

## Environments, chosen at submission

We want to run work locally first and on sandboxes later, without editing
agents or plans. Some work can only run in some places, though: it needs a
custom image with the right toolchain, or a network that reaches a private
codebase. So where a session runs is a choice made when the work is
submitted, constrained by what the work needs.

**An environment** is a named place sessions run, with the capabilities it
offers:

```yaml
environments:
  - name: local
    placement: { host: local, workspace_root: /workspace }       # host_type: external
    capabilities: [gh, gh-stack, "toolchain:rust", "toolchain:node"]
  - name: sandbox
    placement: { managed: { provider: example, sandbox_profile: factory-host } }
    capabilities: [gh, gh-stack, "toolchain:rust", "toolchain:node", isolated]
```

[hosts.md](hosts.md) designs a cap on how many runs work in an environment
at once (`max_sessions`), the GitHub credential managed sandboxes need, and a
third kind, a pool of hosts the factory provisions itself. None of it is
built.

- `placement` maps straight onto Omnigent's create fields: a registered host
  and a workspace root, or a managed sandbox provider and sandbox profile. A
  custom image is a sandbox profile, so "the image with our tools" is an
  environment.
- Capabilities are plain labels. The factory only matches them; it doesn't
  interpret them. Conventions: `toolchain:<lang>`, `net:<network>`,
  `repo:<owner/name>` for access to a codebase only some places have, and a
  bare name for a tool (`gh-stack`, `gpu`).
- `env` sets environment variables for the sessions that run there, and a
  profile's `env` wins over it name by name (#382). One `CARGO_TARGET_DIR`
  for a host's worktrees, say, so a fresh worktree doesn't build its
  workspace from scratch. The names are POSIX ones, never `OMNIGENT_*`, and
  the values are plain, since the registry is served read-only; a secret
  goes through an egress route. The session's spec records what it got
  (`ResolvedSessionSpec.env`). Omnigent's create has no env field yet
  (#398). Until it does, factory-server refuses a registry that sets one,
  rather than start sessions without it.

**Requirements** come from three places, and a session needs all of them:

| Source | Example | Why it lives there |
|---|---|---|
| the repo (registry) | `net:corp` for a private codebase | true of every task on that repo |
| the profile (registry) | `gh-stack` for the executor's tools | true of every session of that agent |
| the Task (`requires`, hashed) | `gpu` | true of this piece of work |

**The choice** is a `PlacementChoice`: an environment for the whole
submission, and optional per-node choices. `StartPlanning` takes an
environment for the planner, `ApprovePlan` (and `StartExecution`) takes a
choice for the revision it starts, and `StartRun` can override one node's run. Each session
is placed by the first rule that names an environment:

| # | Rule | If it misses a requirement |
|---|---|---|
| 1 | the run's environment (`StartRun`) | a problem: refused |
| 2 | the submission's choice for the node | a problem: refused |
| 3 | the submission's environment | fall through, with a note (`local lacks gpu`) |
| 4 | the profile's default environment | fall through |
| 5 | the registry's default environment | fall through |
| 6 | the first eligible environment, in registry order | — |

`decide` at any rule hands the pick to the Decider, among the eligible
environments. A session with nothing eligible is a problem.

A whole-plan choice is a preference so that "run this plan in the sandbox"
works even when one task has to run elsewhere. The note makes that visible.
A per-node or per-run choice says exactly where, so a miss is an error rather
than a silent move.

**Checking before starting.** `ResolvePlacements` is a dry run: for a graph
and a choice, it returns every session the graph would start (the planner on
the root, the executor and reviewer of each open Task) with the environment,
the rule that chose it, the requirements, the eligible environments, and any
note or problem. `ApprovePlan` and `StartExecution` run the same check and
refuse the plan if anything can't be placed, so a plan never stalls halfway
on a task no environment can run. The control room uses the dry run to show
where each node will run before the operator approves it.

**One approval starts it.** Approving a plan says *what* to build, and
*that it should start, and where*: `ApprovePlan(root, revision, choice?)`
approves the submitted revision and records its execution in one call, with
each session placed by the rules above when `choice` is empty. It refuses
the plan, with nothing written, if the revision isn't the submitted one or a
session can't be placed. Nothing is dispatched until the plan executes, and
the choice is recorded with the execution, not hashed into the plan.
`StartExecution` stays for re-placing an executing plan ("move it to the
sandbox"), and approves nothing. See [the plan's lifecycle](#a-plans-lifecycle).

## A plan's lifecycle

Each root has one `PlanState` record (`factory_core::lifecycle`), written
only by its transitions, so one read (`GetPlanState`, or `ListGraphs`'
summaries) says where the plan is, and `WatchGraph` carries each change:

```
DRAFT ── SubmitPlan ──► SUBMITTED ── ApprovePlan ──► EXECUTING ──► DONE
  ▲                       │    │
  └──── a content write ──┘    └── ReturnPlan ──► RETURNED ── a write ──► DRAFT

any phase ── AbandonPlan ──► ABANDONED
```

- **Create** (`CreatePlan`, workgraph-mcp's `create_plan`, or
  `StartPlanning`, which also queues the planning run) makes the root and
  writes its DRAFT record, attributed to the caller. A root made with
  `CreateNode` reads as DRAFT until its first transition.
- **Submit** (`SubmitPlan`, workgraph-mcp's `submit`, or a planning run once
  its planner is idle) records the revision submitted and raises the one
  `approval` item that names it. Submitting again unchanged keeps the item.
- **A write reopens a submitted plan.** A content write moves it back to
  DRAFT and resolves its approval item as `withdrawn`, so what's approved is
  always what was submitted. Phases and annotations aren't content. A write
  to a returned plan moves it to DRAFT too.
- **Approve** (`ApprovePlan`, plan review's `approve_revision`, or accepting
  the item in the inbox) approves and starts it, as above. Accepted in the
  inbox, the reconciler approves it with the default placements; a plan
  that can't start that way goes back to its planner with the reason.
- **Return** (`ReturnPlan`, plan review's `return_plan`, or declining the
  item in the inbox, its comment as the notes) puts the notes on the root as
  a `ReconcileNote` and on the item. A planning run sends them to its planner
  session ([below](#planv1-planning)), which submits again when it's idle.
  A plan without one, a chat planner's or the control room's, waits for
  whoever edits it.
- **Executing is one state.** Amendments move the approved revision while it
  executes ([Amendments](#amendments-a-plan-that-changes-while-it-runs)).
  The reconciler amends and dispatches only an executing plan, and marks it
  DONE once every node is done or dropped.
- **Abandon** (`AbandonPlan`) cancels its live runs, withdraws its open
  approvals, and stops dispatch.

A root from before the lifecycle has no record, and reads as derived until
its first transition writes one: an execution reads as EXECUTING (DONE when
everything is), an open approval item on the root (not an amendment's) as
SUBMITTED at the current revision, an approved revision that's still the
current one as SUBMITTED at it, and anything else as DRAFT.


## Runs, steps and artifacts

All three are records next to the graph (see
[Outside the graph](work-graph.md#outside-the-graph)), never node fields.

- **`Run`**: one attempt at a node. It keeps its A2A-style `state` (`queued`,
  `working`, `input_required`, `paused`, `completed`, `failed`, `canceled`;
  the first four are live) and adds:
  - `executor` (`task.v1`)
  - `stage`, an executor-defined label for the canvas (`implementing`,
    `in_review`, `fixing`, `awaiting_merge`)
  - the `revision` it was dispatched against
  - `steps` and `artifacts`, inline (runs are small)
  - `cost_usd`, the sum over its steps
  - `executor_state`, an `Any` its executor keeps across passes (`plan.v1`'s
    `PlannerReports`); the reconciler stores it and never reads it
  - `pause` (`PauseInfo`: the signal, the actor, the session, when, a detail)
    while it's `paused`. The reconciler follows a paused run's sessions and
    raises their asks, but doesn't call its executor, and only `ResumeRun`
    (or resolving its `intervention`) moves it on
    ([operating.md](operating.md#a-person-steps-in-the-paused-run))
  - `last_error` (`DriveError`: the message, the passes in a row, since and
    last when, whether a `stalled` item was raised) while driving it keeps
    failing (Omnigent unreachable, a 5xx). The reconciler retries those every
    pass, and after ten minutes raises one `stalled` item while the run stays
    live; the first pass that drives it cleanly clears it. A refusal that
    can't go away fails the run instead, as its `error`
  - `inbox` (`InboxWait`: the open items' refs, since when) while one of its
    sessions waits on an ask or a proposal; the run reads `input_required`
    meanwhile ([operating.md](operating.md#waiting-on-the-inbox))
- **`Step`**: one unit inside a run. Its kind is a session, a wait on a gate,
  or a decision. Its payload is typed:
  - **`OmnigentSession`**: the session id, the agent id and version, harness,
    model, host type and id, sandbox provider, workspace, branch, parent
    session, its last status and error, cost, a UI link, and the resolved
    spec; its sub-agents' sessions (`children`), whether the factory stopped
    or archived it, when it last interrupted it, and how far its history
    has been read for a person stepping in (`items_cursor`).
  - **`GateWait`**: which gate, and the last observation.
  - **`DecisionRecord`**: a `Decider` answer.
- **`Artifact`**: what a run produced.
  - **`PullRequest`**: url, repo, number, head and base, state, draft, review
    decision, checks, its place in a PR group (`group`: `name`, `position`,
    `of`; a gh stack is one use), and its source: Omnigent's detection, a
    report through the work-graph MCP, or `CodeHost` polling.
  - **`Release`**: repo, package, version, url, and when it becomes
    resolvable downstream (a registry mirror may lag the release).

**How PRs come back.** Omnigent detects the PRs a session opens, which covers
the single-PR case for free. It doesn't know about stacks, so the executor
calls [`report_change`](workgraph-mcp.md#tools) on the work-graph MCP after `gh stack submit`, with the
layers in order as one PR group. `CodeHost` polling then keeps state, checks, review decision
and merge current. The control plane merges the three sources by PR URL.

**Labels on every session.** `factory.graph`, `factory.node`, `factory.run`,
`factory.step`, `factory.revision`. Omnigent has no idempotency key on create,
so before creating a step's session the driver looks one up by its run and
step labels. A crash between create and record then can't start a second
session.

The work-graph MCP server is [`workgraph-mcp`](workgraph-mcp.md): a bearer
token per client, with the tool policy its starter chose. Per session once
Omnigent can hand a session its token.

## Executors per node kind

An executor is a pure state machine: given the node, its run and what's been
observed (session status, PRs, gates), it returns the next actions. The
reconciler applies them through the `OmnigentDriver` and `CodeHost`, and
records the result. An LLM makes no scheduling decision; the `Decider` only
fills in choices a profile leaves open.

```rust
trait NodeExecutor {
    fn kind(&self) -> &str;
    fn name(&self) -> &str;                          // what runs record: `task.v1`
    fn next(&self, cx: &ExecContext) -> Vec<Action>; // node, run, graph, runs, Observations
}

enum Action {
    StartSession { step: String, role: String, profile: String, prompt: String },
    SendMessage { step: u32, text: String },          // a follow-up turn
    SetStep { step: u32, state: StepState },
    StopSession { step: u32 },                        // end its runner; a later message restarts it
    Wait { observed: String },                        // a gate's GateWait step
    SetStage(String),
    RaiseAttention { kind: AttentionKind, summary: String, step: Option<u32> },
    Complete { node_done: bool },
    Fail { reason: String },
    Retry { reason: String },                         // fail this attempt, start the next
    SetState(Any),                                    // the run's executor_state, recorded at once
}
```

`Observations` hold each active step's session as last seen (status, turns,
error, cost, whether its PRs are synced), the node's `ReviewVerdict`
annotations and its attention items. A following plan root's also hold the
`Learning` and `ReviewVerdict` annotations of its whole graph. The reconciler merges the run's PRs
itself (see [How PRs come back](#runs-steps-and-artifacts)), so there's no
action for it.

### `plan.v1`: planning

```
StartPlanning(goal, repos, planner_profile)
  └─► Plan root (proposed) + run ──► planner session
        tools: list_repos, list_profiles, plan_read, add_item, add_edge, submit
        items land as proposed; the planner sets repo, change_title, extensions,
        profile per Task, and Gates for cross-repo release order
  └─► idle ──► SubmitPlan ──► Attention(approval)
        ├─► returned with notes ──► notes to the planner ──► idle ──► SubmitPlan
        └─► approved (ApprovePlan): the plan executes
  └─► following: finished task stages ──► reports to the same planner session
```

- The planner sees the repos and profiles through the MCP, so it assigns
  them from a known list instead of inventing names.
- The run follows the plan's [lifecycle](#a-plans-lifecycle). Once the
  planner's session is idle, a draft is submitted (`Action::SubmitPlan`). A
  submitted plan waits for a person. A returned one's notes go to the session
  once, as a follow-up (`PlannerReports.answered_return` remembers which
  return it answered), and its next idle turn submits again (#192). A write
  that reopens the plan is submitted again the same way.
- Partitioning follows the release units. One PR per `type(scope)`, a stack
  when one coherent change spans several, and a Gate where a downstream repo
  needs an upstream release.
- Re-planning is a new run on the same root. The revision diff shows what it
  changed. Changes while the plan executes are assessed rather than paused:
  see [Amendments](#amendments-a-plan-that-changes-while-it-runs). While the
  planning run follows the plan it's live, so cancel it before you start a
  new one; the new run starts from what the old one reported.

#### Stage reports: the planner follows the plan

Once the plan is approved, the run moves to `following` instead of
completing. Its `plan` step stays active, so
the reconciler keeps following the session, and the run reports the plan's
finished task stages to it until every other node is done or dropped and
everything is reported.

| Event | Key | When |
|---|---|---|
| implemented | `{run}:implemented` | the run's first review step exists: the implementing session went idle with its PRs |
| verdict | `{run}:verdict:{step}` | a `ReviewVerdict` for one of its review steps |
| fix round ended | `{run}:fixed:{n}` | review step n + 1 exists |
| escalated | `{run}:escalated` | the stage is `escalated` |
| stalled or failed | `{run}:failed` | the attempt failed, with its error |
| merged | `{run}:merged` | the run completed: every PR merged |
| learning | `learning:{annotation}` | a `Learning` annotated on any task |
| proposal | `proposal:{annotation}` | a resolved proposal that added a task or has a comment: the `ProposalOutcome` the reconciler annotates on the item proposed on, the plan root included |

The keys come from what's recorded, so a pass after a restart derives the
same ones (`factory_core::executor::report`).

- **One report per pass.** Everything not yet reported goes into one digest,
  grouped by task: its ref, the stages, the PR URLs, the findings, errors and
  lessons. It's sent as a follow-up only when the session is idle, so the next
  report waits until the planner has handled the last one.
- **Exactly once.** The run's `executor_state` is a `PlannerReports`: the
  keys reported, and the report in flight (its keys, the step it went to, the
  turn it starts, when it was sent). `SetState` records the run before the
  message is sent. The report counts once the session has started that turn.
  The turn count comes from Omnigent's snapshot, so this holds across
  restarts. A report that was recorded but never sent is still unstarted
  after `REPORT_GRACE` (2 minutes) with the session idle, and goes again.
- **A gone session.** If the planner session is archived, failed or past its
  budget when there's something to report, its step fails and a new `plan`
  step starts a session on the same plan. That session gets a resume prompt
  and the digest, and the next report goes to it. A report in flight that
  never started goes along.
- **Data, not instructions.** Task titles, findings, lessons, errors and URLs
  come from people and agents. The digest quotes each one in a fence longer
  than any backtick run inside it, and says first that the fenced text is data.
- **Plan changes keep the approval rules.** The planner folds a report's
  lessons into the tasks that haven't run yet with workgraph-mcp's
  `update_item`. What it changes goes
  through [amendments](#amendments-a-plan-that-changes-while-it-runs). On an
  executing plan, `submit` hands nothing in.
- **Switching it off.** `Plan.stage_reports` (`STAGE_REPORTS_ON`/`_OFF`), else
  the registry's `defaults.stage_reports` (on unless `false`). With reports
  off, the run completes once the plan is approved: until then it waits, so
  a returned plan's notes still reach its planner.

### `task.v1`: implementation, review and merge

| Stage | Step | Leaves when |
|---|---|---|
| `implementing` | a session on `profile`, a new worktree branch from `base_branch`'s remote head | the session and its sub-agents are idle, and it has at least one PR |
| `in_review` | a session on `review_profile`, given the PRs, in a worktree at the PR's head | it posts a verdict |
| `fixing` | a message into the implementing session with the findings, up to K rounds | the change moves (a PR's head commit, or `report_change` reports again) once the message's turn has ended, then back to `in_review` |
| `awaiting_merge` | a wait on the PRs, and one `merge` item naming them | every PR is merged: the node is `done`, and the item resolves itself (`merged`) |
| `escalated` | K rounds without a pass: a `review_escalation` item | a retry or cancel ends the run; `take_over` stops the implementing session and moves to `awaiting_merge`, with no `merge` item; every PR merged completes it |
| `merged` | none: the run is completed | |

- The implementing and review prompts end with the task's `Learning`
  annotations, oldest first, each quoted in a fence no line of it can close
  and introduced as data. A lesson the planner or an earlier attempt
  recorded on the task reaches the sessions that run it.
- Every task works in a repo: its own `repo`, or its plan's when the plan
  names exactly one (`factory_core::repo`). `CreateNode` and `UpdateNode`
  refuse a task with neither, and `ApproveRevision` a graph that has one
  (`invalid_argument`, "every task needs a repo"). An amendment that adds
  one escalates, and accepting a proposal whose draft has none adds nothing.
- A session that goes idle without a PR, fails, or loses its lease stalls the
  run. It retries once, then raises attention. A session waiting on the
  inbox isn't idle: while the run has an open ask or proposal, and for
  `PR_SYNC_GRACE` after one is resolved unless the session has gone idle
  again since, neither "idle without a PR" nor "ended without a verdict"
  fires.
- A session create Omnigent refuses for good (a 4xx other than 401, 404,
  408, 409, 425 and 429, such as hosted's 422 for a workspace that isn't a
  repository URL) fails the run once, with Omnigent's message as its error,
  and raises a `stalled` item. Retrying the create can't succeed, so it
  isn't retried on every pass; a person's `retry` starts the next attempt.
- A fix round ends when the change does, not when the implementing
  session's turn does. An orchestrating implementer ends its turn while its
  sub-agent writes the fix (#390). The code host reports each PR's head
  commit (`PullRequest.head_sha`), and the run records the heads each review
  started on (`TaskReviews`, its `executor_state`). Once the session's
  follow-up turn has ended, a moved head, a new PR, or a `report_change`
  after the findings went out starts the next review, even while a
  sub-agent still runs. Until then the round waits while the session tree
  (the session and its unarchived sub-agents, as the stop rules follow it)
  is busy or the inbox holds it. Once the whole tree has been quiet for
  `PR_SYNC_GRACE` it stalls: "the implementing session went idle without
  changing the PR(s)". Without a code host no head is known, and the tree
  going idle ends the round.
- The follow-up's turn is the one after the message, not any turn past a
  count of the factory's messages: an orchestrator also takes turns of its
  own, as a sub-agent's "finished" notice wakes it (#434). The step records
  the turns its session had started when the message went
  (`OmnigentSession.turns_at_follow_up`), and the round waits for a later
  one to end.
- While the implementing session is idle, each pass reads its unarchived
  sub-agents' own status from Omnigent (`SessionView.sub_agents`), which
  wins over the child listing's: that one can say idle while the sub-agent
  runs (#434). A sub-agent whose status can't be read counts as running
  for that pass.
- A review doesn't start while the code host handles one of the run's open
  PRs and hasn't reported its head commit yet (`Observations.heads_pending`),
  so every review records the heads it saw. A PR the code host says it
  doesn't have isn't waited on, nor one it hasn't reported once the
  session tree has been quiet for `PR_SYNC_GRACE`. A head recorded without
  its commit can't be compared, so it doesn't end a fix round either: the
  round waits for `report_change`, or stalls by the idle rule.
- A review of the heads the last one reviewed, or of heads it recorded
  without a commit, doesn't count as a round (`TaskReviews.rounds`), so K
  counts reviews of new changes.
- The fix-round message names the PRs' head branches, which an agent may
  have renamed from the branch Omnigent created.
- The attempt after one that failed in review (a stall's retry, `RetryRun`)
  continues it. The next attempt starts with the failed one's open PRs
  (`runs::queue_run`), and its prompt lists them with their branches, says
  to push there rather than open new PRs, and quotes the last review's
  findings as data. With findings open, it starts from the heads that review
  saw: it goes to review once they move, and stalls like a fix round
  otherwise.
- Review escalation after K rounds is an attention item, not a failure.
- On a connected host, every session of a task works in a worktree of its
  own, and the repo's checkout stays on its default branch. The implementer's
  branch is cut from the base branch's head as the code host has it now, sent
  as `<sha>^{commit}` so the host fetches it, and its prompt ends with a note
  to stay on that branch and push it under the PR's name (`git push -u origin
  HEAD:<name>`). A review's worktree is at the head of the PR it reviews
  (the last open one with a known head, a stack's top), on a scratch
  `factory/review-<run>-<attempt>-<step>` branch, and its prompt says to reset
  that branch to look at another head rather than `gh pr checkout`. Without a
  known head, the worktree is at the base branch's, and the prompt says so.
  The run's end deletes a review's session with its worktree and branch, and
  the implementer's once every PR is merged or closed, keeping them until
  then ([operating.md](operating.md#worktrees-and-branches-on-a-connected-host)).
- For a PR group, the run waits until every member is merged. For a gh stack
  (an extension's task hook), the lower layers merge first, as `gh stack`
  does.

### `gate.v1`

No session. It watches its condition and marks the node `done` when it holds.

## Gates

A `Gate` is a node like any other: a child of the plan, `blocked_by` its
inputs, blocking what depends on it, and hashed. Its payload is one condition,
a `google.protobuf.Any` evaluated by the `GateEvaluator` registered for its
type URL. The built-in extension registers:

- `PrMerged`: a Task's PRs are merged.
- `HumanGate`: someone has to confirm, with a prompt.
- `NotBefore`: a time.

An extension adds its own, for example a gate that holds once a package
version matching a requirement is published, so a downstream task in another
repo waits for the release it builds on.

Gates make cross-repo ordering visible in the plan, and the canvas shows what
each one is waiting on. A `human` gate, and a gate that has waited longer than
expected, raise attention.

## The extension seam

The framework knows the line and the reference kinds. Everything specific to
a workflow comes in through an `Extension`, and a composition root (a
binary) chooses the extensions:

```rust
pub trait Extension {
    fn name(&self) -> &'static str;
    fn kinds(&self) -> Vec<KindSpec>;                    // node kinds, each with its payload check
    fn edge_kinds(&self) -> Vec<EdgeKind>;
    fn gates(&self) -> Vec<Box<dyn GateEvaluator>>;      // keyed by condition type URL
    fn task_hooks(&self) -> Vec<Box<dyn TaskHook>>;      // keyed by task extension type URL
    fn executors(&self) -> Vec<Box<dyn NodeExecutor>>;   // keyed by node kind (with the reconciler)
    fn mcp_tools(&self) -> Vec<ToolSpec>;                // extra workgraph-mcp tools (schema + handler)
    fn types(&self) -> Vec<AddTypes>;                    // proto-JSON for its Any payloads
    fn descriptors(&self) -> &'static [u8];              // a FileDescriptorSet, for clients
}
```

Every method but `name` has an empty default. `FactoryBuilder::new()` holds
the built-in extension (`factory_core::builtin`, the reference kind set), and
`.extension(e)` adds one. The builder merges them and refuses a kind, edge
kind, condition, extension type or tool registered twice. It installs their
proto-JSON types, which payloads need in order to hash, and merges their
descriptors for `GetSchema`. The result is a `Factory` whose writes are
checked against the merged set.

```rust
let builder = FactoryBuilder::new().extension(MyExtension);
let backend = olai::in_memory(&builder.schema()?);
let factory = builder.build(Arc::new(backend))?;
```

`factory_server::cli::run(builder, seeds)` is the standalone server's body.
The reference `factory-server` binary runs it with the built-in extension
alone, and a composition's binary runs it with its own extensions.

The reconciler drives what's registered, and every driving method has a
default, so an extension overrides only what it needs:

- `GateEvaluator::evaluate(condition, &GateContext) -> GateObservation`:
  open, pending (and on what), or needs a person.
- `TaskHook::prompt` (add to a session's prompt or a fix message),
  `TaskHook::group` (group and order the run's PRs: a stack's layers) and
  `TaskHook::react` (amend the executor's actions: hold `Complete` until a
  release is out), in the order of the task's `extensions`.
- `NodeExecutor::next`, above.
- `Extension::amendment_policies`, below.

`Declared<M>` still declares a payload with no behavior: it checks the
payload by decoding `M`, a gate on it holds ("has no evaluator yet"), and a
task hook on it does nothing. A `ToolSpec` is a tool for `workgraph-mcp`:
a JSON Schema, hints and a handler.

### Amendments: a plan that changes while it runs

Agents discover work, split tasks and reshape what's left while a plan runs,
and most of it needs no person. When an executing plan's revision moves past
the approved one, the reconciler assesses each changed node of the compact
diff with the extensions' `AmendmentPolicy`s in registration order, then the
built-in default; the first answer that isn't `Abstain` decides, so a
composition can tighten or loosen the default. The default accepts every
change except a Task on a repo that isn't one of the plan's, a change to the
plan root's own content (its repos, its budget), and removing a node that has
a run.

If every change is accepted, the reconciler approves the new revision itself
(recorded as an `amendment` event) and the plan carries on: discovered work
is dispatched like any other. If one is escalated, one `approval` item asks a
person; the changed nodes stay `Drifted` until it's accepted, and the rest of
the plan keeps running. The item's detail (`AmendmentDetail`) names the
revision it's about: a declined one holds that revision, and isn't asked
again until the plan changes again.

The UI needs no code for an extension. It decodes payloads from `GetSchema`'s
descriptors and shows them as property lists, labelled by the display names
the extension registers. A custom view ships as an MCP App from the
extension's tools.

## Attention: one inbox

Everything a person has to act on is an **`Attention`** item:

| Kind | From | Resolved by |
|---|---|---|
| `ask` | an Omnigent elicitation of a step's session or one of its sub-agents', read from the step's session's snapshot every pass it runs or waits (and its stream). `AskDetail` names the `target_session_id` it's resolved on and the `holder_session_id` the run follows | accept (with an `AskUserQuestion`'s answers or a form, in `content`), decline or dismiss, forwarded to the target. An accept's comment follows as a message to the target. A decline stops the step's session and tells it, as a follow-up. One answered in Omnigent's own UI, by someone who can edit the session, resolves with nobody named (`answered_elsewhere`), and a run that ends dismisses its open asks ([operating.md](operating.md#delivering-the-reply)) |
| `approval` | a submitted plan, or a change an amendment policy escalates | for a plan: `ApprovePlan` or accepting it (approved and started), `ReturnPlan` or declining it (returned with the comment as notes), or a write to the plan (`withdrawn`). For an amendment: `ApproveRevision`, or accepting it |
| `gate` | a `human` gate, or a long wait | confirming the gate |
| `stalled` | a run that stalled twice, that Omnigent refused for good, or that has failed to drive for ten minutes (it stays live) | retry, or drop the node |
| `review_escalation` | K review rounds without a pass | `take_over` (a person has the PRs: the implementing session stops, and the run waits on their merge), retry, or cancel the run. Resolves itself when the run ends |
| `merge` | a task run's reviewed PRs wait on a person's merge (`awaiting_merge`), once per run, not after a take over; its summary names the PRs | merging them (`merged`, automatic), or dismiss. Resolves itself when the run ends ([operating.md](operating.md#waiting-on-a-merge-and-taking-over)) |
| `budget` | spend reaching the plan's cap | raise the cap, or stop |
| `proposal` | an agent's `propose` ([workgraph-mcp](workgraph-mcp.md#tools)) | accepting or declining it, with a comment. Accepting one with a task draft (or with an edited one in `content`) adds the task as an amendment; accepting one without adds nothing, and the item says so. The outcome and the comment go to the plan's planner ([operating.md](operating.md#accepted-proposals)) |
| `intervention` | a person messaged or interrupted one of a run's sessions, or paused the run | resume, or cancel the run ([operating.md](operating.md#a-person-steps-in-the-paused-run)) |

`ListAttention` and `ResolveAttention` serve the inbox. An item carries its
node, run and step, so the canvas can badge the node too. An item that only
means something while its run is live (an ask, an intervention, a gate, a
merge, a review escalation) resolves itself when the run ends: `merged` if it
completed, `dismiss` otherwise, with nobody named. An executor resolves its
run's items of a kind with `Action::ResolveAttention` once their cause is
gone.

## The live view

- **`WatchGraph`** sends typed changes: the revision and sequence as now, plus
  a changed run (with its steps and artifacts), or a raised or resolved
  attention item. The canvas patches its cache and doesn't refetch the graph.
- **Conditions** add `AwaitingGate`, `AwaitingMerge` (its message: "ready to
  merge: <PRs>") and `InReview`, derived like the others,
  and a node's live run gives it the run's state: `Queued` (`RunQueued`, or
  `WaitingForPlace` with its environment), `Starting` (`CreatingSession`,
  while its first session is being created, with the last error as its
  message while that fails), or `Running` (`LiveRun`) once it works, waits on
  a person or is paused; and `WaitingOnInbox` (`OpenItems`) while
  `Run.inbox` is set. A queued run never reads as running. A run whose lease
  ran out reads `Stalled` (`LeaseExpired`).
- **A node card** shows the run's stage, the session status, PR chips (with
  their place in a PR group), chips for a gate's condition and a task's
  extensions, and the cost. It links out to the Omnigent session and the
  PRs.

## API

`factory.v1` adds:

| RPC | Purpose |
|---|---|
| `ListProfiles`, `ListRepos`, `ListEnvironments` | the registries, for the UI and the planner |
| `ResolvePlacements` | where each session would run under a choice, and what can't be placed |
| `StartPlanning` | create a Plan root and its planning run, with the planner's environment |
| `GetPlanState` | the plan's lifecycle: its phase, the submitted and approved revisions, its approval item, a return's notes |
| `SubmitPlan` | hand a draft in for approval at its current revision |
| `ApprovePlan` | approve the submitted revision and start it, with a placement choice (default: the placement rules) |
| `ReturnPlan` | send a submitted plan back with notes |
| `AbandonPlan` | give a plan up: its live runs canceled |
| `StartExecution` | re-place an executing plan; it approves nothing (a submitted plan an older client approved with `ApproveRevision` starts) |
| `StartRun`, `CancelRun`, `RetryRun` | manual control over a node's run, optionally in another environment |
| `PauseRun`, `ResumeRun` | hold a run without touching its sessions, and let it carry on ([operating.md](operating.md#the-paused-state)) |
| `GetRun` | one run, with its steps and artifacts |
| `ReportArtifact` | a PR or PR group from the executor (via the work-graph MCP), or a release |
| `RefreshPullRequests` | re-read a run's open PRs from the code host now, rather than at the next poll ([operating.md](operating.md#waiting-on-a-merge-and-taking-over)) |
| `ListAttention`, `ResolveAttention` | the inbox |

`GetRun` takes the graph's root as well as the run ref, as `ListRuns` does.
The run-driving RPCs only write records: `ApprovePlan` and `StartExecution`
record the execution (after refusing a revision that isn't the submitted or
approved one, or a plan they can't place), `StartPlanning` and `StartRun` queue a run, `CancelRun` marks
one canceled, `RetryRun` queues the next attempt (on a live run it sets
`retry_requested`, and the reconciler interrupts and archives that attempt's
sessions before it queues the next), `ReportArtifact` merges a
PR group or release into a run, and `ResolveAttention` records a resolution.
The reconciler acts on them, so the API works without one, and nothing is
dispatched until one runs (`factory-server --omnigent-url …`).

## The store

The runs, steps, artifacts and attention items are records in the same store
as the graph, so the reconciler resumes from it after a restart.

A run is written read-modify-write (`Factory::update_run`), never replaced
whole. The read and the write happen under the factory's write lock, and the
write is conditional on the version the record had when it was read
(`RecordStore::put_run_if`, olai-store's `Precondition::Version`). So in one
process no two writers interleave, and across processes the writer that loses
gets a conflict and runs its change again on the fresh record. A new run is
created only if its ref isn't taken.

The reconciler can't hold the lock while it polls a run's sessions and the
code host, which can take seconds. So it writes back what it changed since it
read the run, on top of the run as stored then (`runs::rebase`):

- A field the pass changed keeps the pass's value. Every other field keeps
  the stored one.
- Artifacts merge one at a time: a PR by URL, a release by repo, package and
  version.
- A cancel, pause or retry that the API recorded in between stands.

An agent's `report_change` during a pass is therefore kept, along with what
the pass saw (#409). Before this, the pass overwrote the reported PR, and the
attempt then failed as "idle without a PR".
`factory-server --db` (`FACTORY_DB`) selects it:

| `FACTORY_DB` | Store |
|---|---|
| `memory` (the default) | in memory, gone on exit |
| `sqlite://factory.db?mode=rwc` | SQLite, migrated on connect |
| `postgres://…` or `postgresql://…` | Postgres at that URL |
| `postgres` | Postgres from libpq's variables: `PGHOST`, `PGPORT`, `PGDATABASE`, `PGUSER`, `PGPASSWORD`, `PGSSLMODE` (and `.pgpass`) |

Postgres is never migrated implicitly. `luminescent-migrate factory` (over
`FACTORY_DB`) or `factory-server --migrate` (`FACTORY_MIGRATE`) applies the
olai-store schema, the one `luminescent-migrate workgraph` applies to a Neon
branch's `workgraph` database, over a connection of its own: the migrator holds
a session advisory lock, so it needs a direct connection, not a transaction
pooler. The server then checks the schema (`factory_core::olai::postgres_check`)
and refuses to start on a missing, partial or newer one.

`factory_core::pg` holds the connection code. `PgSource` is where it comes from,
and a `Credentials` supplies the password: `apply` returns the options a new
connection uses, and `maintain` keeps an open pool current.
`factory-server --db-credentials` (`FACTORY_DB_CREDENTIALS`) picks one:

- `static` (the default): `StaticCredentials` keeps the URL's password, or
  `PGPASSWORD`'s.
- `lakebase`: `LakebaseCredentials` (factory-core's `lakebase` feature) uses a
  Databricks service principal's OAuth token, as Databricks Apps provide it
  (`DATABRICKS_HOST`, `DATABRICKS_CLIENT_ID`, `DATABRICKS_CLIENT_SECRET`;
  client credentials at `/oidc/v1/token`, scope `all-apis`). The token is
  `factory_core::databricks::DatabricksOAuth`, over trestle's olai-http,
  which caches it and renews it five minutes before it expires. `maintain`
  spawns a task that asks for it every minute and hands the pool each
  renewed one (`PgPool::set_connect_options`), trying a failure again on the
  next tick. The task ends when the pool closes.

A token only has to be valid when a connection opens. A connection outside the
pool, such as a change feed's dedicated `LISTEN` connection, opens with
`pg::connection(source, credentials)` and calls it again to reconnect.
`apply` then returns the cached token while it's current and fetches a new one
once it's due, so a reconnect never uses an expired token. A composition with
another credential implements `Credentials` and opens the store with
`factory_server::cli::open_backend`.

## Watching across processes

`WatchGraph` and the reconciler's wake-ups read one `Factory`'s broadcast.
On Postgres, writes from other processes reach it too: a second
factory-server, or the Neon `workgraph` function. That's
`factory_core::feed`.

- **The feed.** The Postgres backend keeps each graph's latest change as a
  `feed` record: the root, the revision, the writer's origin (a UUID per
  `Factory`), and the run or attention item the change carried. Every write
  that tells watchers replaces it, as its last step. The record's version is
  the graph's sequence, which increases in commit order.
- **The notification.** The factory's own migration (`1000`, in the ledger
  with olai-store's) adds a trigger: committing a feed record runs
  `pg_notify('factory', …)` inside the same transaction. So the notification
  goes out exactly when the record commits. The payload is the root, the
  sequence and the origin, under 200 bytes of NOTIFY's 8000. Listeners read
  what changed from the store.
- **The follower.** Each server remembers the last sequence it saw of every
  graph. It skips its own origin, since it sent those changes when it wrote
  them. For any other origin it reads the graph's feed record, with the run
  or attention item, and sends that on its broadcast. A watcher sees the
  same typed change it would for a local write.
- **`--watch notify`** (`FACTORY_WATCH`, the default) holds one dedicated
  `LISTEN` connection per server, on `--watch-db` (`FACTORY_WATCH_DB`, by
  default `--db`). It connects with `pg::connection`'s rule: each (re)connect
  takes `--db-credentials`' current password, so a Lakebase token that
  rotated is fresh. On every (re)connect it listens first, then reads the
  cursor once and sends what it missed. A connection that's gone quiet is
  pinged every 30 s. A lost one reconnects with backoff, 1 s doubling to
  30 s.
- **A pooler is refused.** On Lakebase, a `NOTIFY` through the pooled host
  reaches a listener on the direct host, but a `LISTEN` through the pooler
  succeeds and never delivers anything. So `--watch notify` refuses a host
  whose first label ends in `-pooler`, and names the direct host to use
  (`ep-x-pooler.…` → `ep-x.…`). `--db` can stay pooled with `--watch-db` set
  to the direct host. Writers need nothing: the Neon function's writes
  through its pooled URL notify like any other.
- **`--watch poll`** reads the same cursor every `--watch-interval` seconds
  (`FACTORY_WATCH_INTERVAL`, default 2) through the store's own pool, for a
  Postgres where `LISTEN` isn't available.
- **`--watch off`** shows this process's writes only, as before. The feed
  is still written, so other servers see this one's writes.

SQLite and memory keep the in-process path: they have no feed, and only one
process can open them anyway.

A write's feed record is its own statement after the write's. If the
process dies between the two, the change shows up with the graph's next
change. A failed feed write is logged, not returned: the change itself
committed.

## Running as a Databricks App

The hosted prototype runs one factory-server as a Databricks App, with its
store on Lakebase and its sessions on hosted Omnigent (lakehouse-data's
`omnigent/docs/factory/prototype.md`, "Where it runs"). The server README's "Running
as a Databricks App" has the flags; what they mean for execution:

- **One factory identity.** The reconciler calls Omnigent as a dedicated
  service principal (`--omnigent-client-id`/`--omnigent-client-secret`),
  whose OAuth token is minted at `$DATABRICKS_HOST/oidc/v1/token` and
  renewed before it expires (`DatabricksOAuth`, the Lakebase password's
  code, as a `factory_core::token::TokenSource`). The App's own service
  principal is used for Lakebase and SCIM only. So the factory keeps running
  with nobody signed in.
- **The driver builds its client per call**, with the token current then.
  A session's stream reads its PRs with a fresh one too, however long it
  stays open.
- **Slice keys.** Hosted Omnigent is sharded by host: a connected host's
  tunnel is on one replica, and a call for a session on that host carries
  `X-Databricks-Omnigent-Slice-Key: <host_id>` to reach it.
  `driver::SliceKeys` records which host each session is on: from the
  create's `Target::Host`, from a found session's `host_id`, or, for a
  session this process hasn't seen (after a restart), from its record,
  which any replica serves. Agents, hosts and the session list are unkeyed.
  Calls for a managed sandbox's session are keyed by the host the server
  reports for it. `FakeDriver` keeps the same map and records each call's
  key (`FakeDriver::routed`).
- **GitHub** is the factory's GitHub App (`--github app`): an installation
  token per repo owner (`codehost::github::GitHubApp`), minted from the
  App's JWT (RS256, signed with ring), cached, and minted again five minutes
  before it expires or when GitHub refuses it.
- **Callers.** The Apps proxy vouches for each caller; `--apps-proxy` maps
  the forwarded identity to a grant with the principals config, for
  factory.v1 (whose writes it attributes to the caller) and `/mcp` alike
  ([workgraph-mcp.md](workgraph-mcp.md#a-databricks-apps-proxy-identity)).
  factory.v1 still has no per-RPC authorization: any caller with a grant may
  call every RPC. Cedar comes later.

## What exists now

- The protos: `crates/factory-proto/proto/factory/workgraph/v1/execution.proto` (steps,
  sessions, artifacts, profiles, attention and how it was resolved), the
  `Task`, `Plan` and `Gate` fields in `kinds.proto` (`Gate.condition` and
  `Task.extensions` as `Any`), the `Run` fields in `records.proto` (with its
  lease holder, `StartRun`'s overrides and its error) and `ReviewVerdict`, and
  the RPCs above in `service.proto`. `Run.executor_state` holds `plan.v1`'s
  `PlannerReports`, and `Plan.stage_reports` switches stage reports.
- The extension seam above, with the built-in extension: the reference kinds,
  the `task.v1`, `gate.v1` and `plan.v1` executors (`factory_core::executor`),
  the `PrMerged`, `HumanGate` and `NotBefore` evaluators
  (`factory_core::gates`), and the default amendment policy
  (`factory_core::amendment`). Each is table-tested over its transitions.
- The registry has environments with capabilities, and requirements on
  repos and profiles. `factory_core::placement` resolves where each session
  runs, by the rules above; at dispatch, a host must have the session's
  harness ready.
- `factory_core::driver`: the `OmnigentDriver`, its fake, and the adapter
  over `omnigent-client` (a token source, and slice keys for connected
  hosts). `factory_core::codehost`: the `CodeHost`, its fake, and the GitHub
  adapter (GraphQL, polled; the token from `GitHubAuth`: given, the gh CLI's,
  or a GitHub App's installation token per owner). `factory_core::artifact` merges a run's PRs from the three
  sources by URL.
- The record store keeps attention items, and `Factory::lease_run` leases a
  run to one reconciler. Every write of a run is `Factory::update_run`, which
  is conditional on the run's version; the conformance suite checks it on
  every backend, two factories on one store included.
- The plan's lifecycle (`factory_core::lifecycle`): the `PlanState` record
  and its transitions, the derivation for older roots, `ApprovePlan` and the
  other lifecycle RPCs, and the reconciler applying inbox decisions on a
  submitted plan. `plan.v1` submits, and answers a return. Its tests run on
  the fakes (`tests/lifecycle.rs`) and on every backend (conformance).
- `factory_server::reconciler`: amendments, dispatch of the ready set, leases,
  placement, create-or-find, observing sessions (streams, snapshots after a
  restart), the code host and verdicts, applying actions, attention from
  elicitations, and acting on resolutions. `factory-server --omnigent-url`
  runs it (`--github gh|token|app|off`). Its tests drive passes by hand on the
  fakes, against the demo plan too, including a crash between a session's
  create and its record. Stage reports have tests too: coalesced digests,
  waiting for an idle planner, no repeats across restarts, a lost send sent
  again, and a gone planner replaced.
- The core registers `Gate` (under a plan or a task, no children, blocking like
  any item), derives `InReview`, `AwaitingGate` and `AwaitingMerge` from a
  live run's stage, and
  sends a changed run or attention item along with its graph change.
- The reference demo plan has a `PrMerged` gate and a run in review with a
  group of two PRs. The control room shows each node's latest run:
  stage, cost and PR chips on the card, and the sessions and PRs in the
  inspector. Payloads it has no code for (an extension's) render from the descriptors.

## Out of scope here

- Cedar on the new actions (`start_run`, `resolve_attention`), and on
  amendments (an agent's amendment scope).
- Webhooks instead of polling, for Omnigent and the code host.
- Several reconcilers on one store. Across processes, a run's writes and its
  lease are compare-and-swap. Dispatch isn't: two reconcilers could each queue
  a node's next run. So run one reconciler per store.
  Watching isn't limited that way: any number of servers on one Postgres
  store see each other's writes ([above](#watching-across-processes)).
- A cache for `find_sessions`, whose lookup is a scan of the caller's sessions.
- `parent_session_id` on create: `omnigent-client` doesn't send it yet, so a
  step's session never names a parent.
- The Decider: `decide` falls back to the first eligible environment, and no
  `DecisionRecord` step is written yet.
- Registry prompts (`PromptRef.registry`): a task's prompt is its inline text
  or its body.
- The `budget` attention item: spend is summed per run, not checked against
  the plan's cap.
