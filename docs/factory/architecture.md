# The factory's target architecture

Status: designed on 2026-12-01. Built so far: A1 (the `authorize` seam and
the grant map, in log mode by default), A2–A3 (`PlanState` and its
transitions, `ApprovePlan`, returns to a planning run's planner) and A4
(`CreatePlan` and `create_plan`, with `Plan.workflow`; no envelope yet);
[execution.md](execution.md#a-plans-lifecycle) describes them as built. The
rest isn't built. This doc fixes where the factory goes next:

- **Plans have a lifecycle.** A plan is a draft, then submitted, then
  approved and executing, then done. One approval starts it.
- **Workflows.** The stored graph is the *logical* plan. A workflow lays out
  its *physical* plan, the stages each node runs through.
- **The autonomy envelope.** An approved plan grants a scope in which agents
  act without asking, with budgets.

It builds on what runs today: [execution.md](execution.md) (runs, executors,
amendments), [operating.md](operating.md) (asks, pauses, proposals),
[workgraph-mcp.md](workgraph-mcp.md) (the agents' tools and grants) and
[hosts.md](hosts.md) (where sessions run). lakehouse-data's
`omnigent/docs/factory/prototype.md` is the prototype these decisions serve,
and its `plan.md` (M2, Cedar) is the policy design the envelope plugs into.

## Why

The code fixes things that should be choices:

- **One executor per node kind.** `Extensions::executor(kind)` dispatches by
  `node.kind`, and `FactoryBuilder::merge` refuses a second executor for a
  kind (`claim("executor", …)`), so a composition can't replace `task.v1` for
  some of its tasks. The docs workflow in prototype.md is `task.v1` with the
  author profile and the `docs` review pack. Today it has to pretend to be
  implementation.
- **Stages and limits are code.** `task.v1`'s stages are a `match` on
  `run.stage`. An unknown stage fails the run, so a hook can't name its own
  wait (#190). `max_review_rounds` (3) and `max_attempts` (2) are
  `TaskExecutor::default()`.
- **Hooks reach into actions.** factory-ext's `StackHook` and `ReleaseHook`
  hold `Complete` by filtering the executor's actions in `TaskHook::react`,
  and write `Wait` steps to say what they wait on. They can't clear the
  attention items they raise (#190). Nothing outside the graph can be
  observed (#189).
- **No plan state.** A plan's "state" is spread across node phases, the
  approved revision, an `execute` event and open `approval` items. "Submitted"
  is a `ReconcileNote` plus an `approval` item. A declined approval does
  nothing: `apply_resolutions` ends with `_ => {}` (#192).
- **Two calls to start.** `ApproveRevision` and `StartExecution` are separate
  RPCs. The control room calls both, and nothing checks who calls either:
  factory.v1 has no authorization, and any caller the Apps proxy lets through
  may approve.
- **No envelope.** Agents ask for every push, and an operator answers each
  one from the inbox: the "Say Hello" run had two push approvals for a
  one-line change. `Plan.budget_usd` is recorded and never checked.

## Decisions

### 1. Plan lifecycle

**Every source produces a draft.** A person in an Omnigent session with
workgraph-mcp, an autonomous agent (a scout), a factory planning run, or the
control room. They all end the same way: a draft Plan root with items under
it.

**The state is one record, written only by transitions.** `PlanState` lives
next to the graph, like runs. Conditions stay derived. Only the transition
RPCs and tools write it, so one read answers "where is this plan", and the
control room needs no inference.

```
              create_plan / StartPlanning / CreateNode(root)
                              │
                              ▼
                ┌────────► DRAFT ◄──────────────┐
                │             │ submit           │ a write to the plan
                │             ▼                  │ (the approval item is
     return     │      SUBMITTED (revision R) ───┘  withdrawn)
   (with notes) │             │
                └── RETURNED ◄┤ ReturnPlan
                              │ ApprovePlan(R)
                              ▼
                          EXECUTING ──── amendments: revisions R', R'' …
                              │          (assessed, never a state change)
                              ▼
                            DONE      every node done or dropped

          any state ──── AbandonPlan ───► ABANDONED (live runs canceled)
```

- **Submit** records the revision submitted, and raises one `approval` item
  that names it. In a planning run (`plan.v1`), the run submits when its
  planner's session goes idle, as it raises the approval today.
- **A write to a submitted plan reopens it.** It goes back to `DRAFT`, its
  `approval` item is resolved as `withdrawn`, and it has to be submitted
  again. So what's approved is always exactly what was submitted.
- **Return** goes back to `RETURNED`, with the notes as a `ReconcileNote` on
  the root and as the approval item's comment. With a `plan.v1` run on the
  plan, the notes go to its planner session as a follow-up. That session's
  next idle turn submits again (#192). A plan without one, such as a chat
  planner's or the control room's, waits for whoever edits it. The first
  write moves it to `DRAFT`. A chat planner reads the notes with `item_read`,
  or from `<mcp-app-context>` as now.
- **Executing is one state.** Amendments move the revision while the plan
  executes, and the reconciler approves accepted ones itself as today. An
  escalated one raises an `approval` that holds only the changed nodes
  (`Drifted`). The plan stays `EXECUTING`. A declined amendment holds its
  revision until the plan changes again, as now.
- **Hold.** `PlanState.hold` (a reason: `budget`, `operator`) stops dispatch
  and new sessions without leaving `EXECUTING`. Live runs keep their places.
  Raising the budget or `ResumePlan` clears it.

### 2. What approval covers

**One action.** `ApprovePlan(root, revision, choice?)` does three things.

1. It approves revision R, which must be the submitted one.
2. It records the execution with the placement choice. Without a choice, the
   choice is defaulted: each session goes where the placement rules put it,
   as `ResolvePlacements` showed. It refuses a plan it can't place, as
   `StartExecution` does.
3. It grants the plan's autonomy envelope (§5), which is part of the plan's
   content and so of R's hash.

`StartExecution` stays, for re-placing an executing plan ("move it to the
sandbox"). It approves nothing.

**What still needs a person, whatever the envelope says:**

| Action | Why |
|---|---|
| Merging a PR | The factory never merges. `awaiting_merge` waits on a person. |
| Pushing to a repo's default branch | Only non-default branches can be in scope. |
| Raising the budget | A plan at its cap is held (`budget`). |
| A `HumanGate` | It exists to ask. |
| A review escalation | K rounds without a pass need someone to take the PR over. |
| An amendment the policies escalate | §3. |
| Approving the plan itself | Only principals with `approve` (§7). Agents never. |

**Gates inside the plan stay.** They're plan content, approved with it, and
they hold what depends on them while the rest of the plan runs.

### 3. Amendments inside an approved plan

A plan that executes keeps changing. The planner folds lessons into tasks
that haven't run, an implementer proposes work it found, and work turns up in
another repo (a trestle fix a mangrove task needs). Most of it shouldn't need
a person. The safeguards are the envelope and a seam that decides.

**Policies stay pure and ordered.** `AmendmentPolicy::assess` still runs per
changed node, extensions first, then the default, and the first answer that
isn't `Abstain` decides. Its context gains:

- the approved envelope (§5);
- the plan's usage against it: the tasks added since approval, the repos
  they added, the spend so far.

**A third answer: `Decide`.** A policy may hand the choice to a registered
`AmendmentDecider`: async, outside the pure pass, an LLM judge or a
composition's rule. The reconciler asks it once per (revision, node), and
records the answer, its confidence, its rationale and whether a fallback was
used as an `AmendmentDecision` annotation on the node. A decider that's down,
slow or unsure falls back to `Escalate`. So nothing new runs unless something
said yes, and every yes leaves a record.

```rust
pub enum Assessment {
    Abstain,
    Accept,
    Escalate(String),
    Decide(DecideQuestion), // new: ask the decider registered for `question.kind`
}

#[async_trait]
pub trait AmendmentDecider: Send + Sync {
    fn kind(&self) -> &str; // the question kind it answers
    async fn decide(&self, q: &DecideQuestion, cx: &DecideContext<'_>) -> Result<Decision>;
}
```

**The default policy**, given the envelope:

| Change | Default |
|---|---|
| A task on one of the plan's repos, within `max_added_tasks` and the budget | accept |
| A task on a repo in the envelope's `grow_repos`, with its release gate | accept |
| A task on any other repo | escalate |
| Past `max_added_tasks`, or a plan over its budget | escalate |
| A change to the root's content (repos, envelope, budget, workflow) | escalate |
| Removing a node that has a run | escalate |
| A changed workflow on a task that hasn't run | accept |
| A `Goal` on the plan's repos or `grow_repos`, within `max_added_tasks` (a goal counts as one) | accept: its detailing stage runs, and the tasks it writes are assessed again |

A composition tightens or loosens this with its own policies, and uses
`Decide` where a rule isn't enough ("is this new task part of the same
change?").

**An escalated amendment shows how it would run.** Its `approval` item's
`AmendmentDetail` carries the delta's explain: the new or changed nodes'
layouts (§4), their placements, and what they add against the envelope
(tasks, repos, the budget so far). The person approves the logical change
and sees its physical cost with it.

### 4. Workflows: logical and physical plans

As in a query engine: the stored graph says *what* (the logical plan), and
the workflow decides *how* each node runs (the physical plan). Approval
covers both. The logical plan is hashed. The physical plan is derived from it
and the registry, and shown before approval.

**A workflow** is a named stage pipeline, the profiles per role, and limits.
It's composed in the registry YAML from **stages** that code registers.

```yaml
workflows:
  implementation:                    # the default; today's task.v1
    kinds: [Task]
    stages: [implement, review_loop, await_merge]
    roles: { executor: implementer, reviewer: reviewer }
    limits: { max_review_rounds: 3, max_attempts: 2, budget_usd: 20 }
    envelope: { branches: "factory/*", open_prs: true, stack_layers: true }
  docs:
    kinds: [Task]
    stages: [implement, review_loop, await_merge]
    roles: { executor: author, reviewer: reviewer }
    params: { review_pack: docs }
    limits: { max_review_rounds: 2, max_attempts: 2 }
  stacked-release:                   # factory-ext's
    extends: implementation
    stages: [implement, review_loop, await_merge, await_stack, await_release]
defaults: { workflow: implementation, … }
```

- **Naming.** `Plan.workflow` names the plan's default, and `Task.workflow`
  may override it. Both are hashed, so approval covers the choice. An epic
  with code tasks and a docs page stays one plan.
- **Stages are code.** A `Stage` is a pure state machine over a slice of the
  run, the same shape as `NodeExecutor::next`, but scoped. It returns actions
  and an outcome: `Continue` (not done), `Done` (move to the next stage),
  `Again(stage)` (loop back, counted against that stage's limit), or
  `Fail`/`Retry`. The framework's workflow executor walks the pipeline and
  keeps the run's position in it. It hands each stage its params, limits and
  the observations it asked for.
- **The built-in stages** are `task.v1`'s pieces: `implement`, `review_loop`
  (review, then fix, up to `max_review_rounds`, then escalate), and
  `await_merge`. `implementation` is the default workflow, and runs record
  `workflow: implementation` where they recorded `executor: task.v1`. Stage
  names stay the same (`implementing`, `in_review`, `fixing`,
  `awaiting_merge`), so the canvas and old runs read as before.
- **Limits come from the workflow**, and a Task can't override them. That's
  what an approver approves.
- **Stages name their own wait** (`Run.stage` is the stage's, with the wait's
  `observed`). They resolve the attention items they raised once the cause is
  gone (`Action::ResolveAttention`). Those are #190's first two points.
- **Plan and Gate** keep their kind executors (`plan.v1`, `gate.v1`): their
  lines don't differ per workflow. `NodeExecutor` stays the seam for a new
  kind, and a kind with workflows gets the framework's workflow executor.
  They still get layouts (below): the root's `plan` and `follow`, and a
  gate's `await_gate`. So the coordinator is in the physical plan, not
  beside it.

**How compositions register them (#190).** An `Extension` adds `stages()`,
and its registry adds workflows that use them. factory-ext's hooks split:

| Today | Becomes |
|---|---|
| `StackHook::group` (order a stack's PRs) | stays a `TaskHook::group` on `StackPosition` |
| `StackHook::prompt`, `ReleaseHook::prompt` | stay `TaskHook::prompt` |
| `StackHook::react` (start a layer once the one below has a PR, hold until every layer merges, ask a person to merge) | stage `await_stack`, which raises and resolves its own `review the stack` item |
| `ReleaseHook::react` (hold after the merge until the release is out) | stage `await_release`, on an observer (below) |

`TaskHook::react` is retired once factory-ext has moved. It keeps working
for one release.

**External observations (#189).** An extension registers async `Observer`s,
each keyed by the type URL of what it observes (a gate condition, or what a
stage asks for: `ReleasePublished`, `AvailableOnProxy`). The reconciler polls
each on its own cadence, outside the pure pass, as it polls the code host. It
stores the latest result as an `Observation` record (subject, type, value,
`observed_at`, error), which survives a restart and which the UI shows.
`GateContext` and the stage context carry the observations. So
`GateEvaluator::evaluate` and `Stage::next` stay pure and table-testable, and
the fake world stays deterministic. A `ReleaseSource` beside `CodeHost` is
then just the built-in observer for releases.

**The physical plan is records of its own.** Each node has a `NodeLayout`
record: its workflow and version, and the stages with their role, profile,
environment, limits and envelope. `PhysicalPlan` is the read model over a
plan's layouts (`GetPhysicalPlan`), not a record that's rewritten whole.

- **Written incrementally.** `ApprovePlan` lays out every node. Each revision
  an amendment approves lays out only the nodes it added or changed, and
  marks the layouts of dropped nodes. A layout records the revision it was
  made for, so the history of how execution changed sits next to the
  revision history.
- **Progress isn't in the layout.** Each stage's state (pending, active,
  done, skipped, rounds n of K) comes from the node's run, which records its
  position in the pipeline (`Run.position`). Layouts are written per
  revision, never on every pass. Steps stay append-only. A step's index is
  still its session's dedupe key, and records its stage.
- **A live run keeps its layout.** A run snapshots the layout it started
  with (`Run.layout_revision`, and the workflow's resolved version). A
  changed layout applies from the node's next attempt. A planner that splits
  a running task drops the node and adds new ones, so nothing is re-laid
  out under a run.

**New work flows from logical to physical.** Discovered work never edits a
layout. It changes the logical plan (a planner's `add_item`, an accepted
proposal, a detailing stage's writes), the amendment policies assess the
change, and an accepted revision gets its layouts. So the physical plan
stays something you can recompute from the logical plan and the registry.

**Goals: work that has to be detailed first.** A gap found while executing
is often a goal, not a task: "trestle needs a release API first" has to be
broken into tasks before anything implements it. That's a `Goal` node, a
new built-in kind:

- Its payload is the goal, a rubric, and the repos it may touch. It needs no
  repo of its own, so it isn't held to the task repo rule. It can sit under
  the root or another goal, and its children are Tasks, Decisions, Gates and
  Goals.
- Its default workflow, `detail`, is `[detail, follow]`. `detail` is a
  planner session scoped to the goal's subtree: its grant's amendment scope
  is the goal, and it writes the goal's children. `follow` keeps that
  session and sends it the subtree's stage reports, as `plan.v1` does for
  the root. It's done when every child is done or dropped.
- A stage boundary can re-plan. The detailing stage's output is graph
  changes, not PRs. They go through the amendment policies like any other,
  and its children get layouts once they're accepted. This is a query
  engine's adaptive execution: the physical plan is extended at the points
  where execution learns something.
- The root's planner can also detail a gap itself, as the following planner
  does today. A `Goal` is for when the gap needs its own session, or its own
  approval (a policy may escalate a goal in a repo outside the plan, and the
  approver sees its explain).

This is recursive by design: a coordinating session plans, the factory
dispatches the implementing and reviewing sessions, their stage reports go
back to the coordinator, and a gap becomes a goal with a coordinator of its
own. Each level is a layout, so the whole execution shows in one place. A
fixed fan-out inside one agent (Polly's sub-agents) stays inside its
session, as [execution.md](execution.md#profiles-thin-pointers-into-agent-specs)
says, and the factory sees its top session.

**Shown before approval.** `ExplainPlan` extends `ResolvePlacements`. For a
graph, a revision and a choice, it returns the physical plan that approving
would write, with each session's placement, problems and notes, and the
envelope with its budgets. Plan review and the approve dialog show it, and
`ApprovePlan` refuses a revision whose explain has problems. The control
room shows the record of an executing plan: a stage strip on each node's card
and the stages in the run view, with their steps nested.

### 5. The autonomy envelope

**What it is.** The envelope is part of the plan's content: `Plan.envelope`,
hashed and approved with it. The workflow's defaults fill in what the plan
leaves empty, and `ExplainPlan` shows the result.

| Field | Means |
|---|---|
| repos | the plan's repos (`Plan.repos`): where agents work |
| `grow_repos` | repos (or patterns) amendments may add tasks in without a person |
| `branches` | the branches agents may create and push: never a default branch (`factory/*` by default) |
| `open_prs`, `stack_layers` | open PRs from those branches; submit stack layers |
| `max_added_tasks` | how far amendments may grow the plan unasked |
| `budget_usd` | the plan's cap (`Plan.budget_usd`), and each workflow's per-task cap |

Everything outside it asks, as today.

**Enforcement depends on the deployment.** Omnigent comes first: what it can
enforce, it should. Deployments differ, though. Some can customize the
Omnigent install and add our policy function, and some can't (hosted
Omnigent's managed sandboxes). So one envelope record has three tiers of
enforcement, and a deployment uses the ones it has:

| Tier | Where | How | Where it works |
|---|---|---|---|
| 1. Per tool call | the Omnigent host | M2's Cedar shim (lakehouse-data `plan.md`): a Python function policy that asks the PDP about each push, PR and write. The PDP reads the session's run, plan and envelope from the factory's records. In scope: allow. Outside: ask | hosts the deployment controls: connected hosts with our image, a customizable Omnigent |
| 2. Per session | Omnigent session create | if Omnigent takes session-scoped policies at create, the factory adds the envelope's (allowed branches, PR rules) to each session it starts | wherever Omnigent accepts them (to check, below) |
| 3. Fallback | the factory | agent specs keep asking for every push (`gate_pushes`). The asks reach the factory's inbox, and a registered `AskPolicy` resolves the ones inside the envelope itself: `resolved_by: envelope`, recorded like any resolution, and counted | everywhere, including hosted managed sandboxes |

The server is the backstop in every tier. factory.v1 and workgraph-mcp check
each write against the caller's grant (§7), and amendments against the
envelope (§3).

**The framework's half:** the envelope in the plan's content; budgets
enforced by the reconciler (no new session or follow-up past a cap, a
`budget` item and a hold); interrupt counters per run (`Run.interrupts`: asks
raised, asks answered by the envelope, proposals, interventions, rolled up
per node in the run view); the `AskPolicy` and `AmendmentDecider` seams; and
the envelope served to the PDP.

**The composition's half:** the agent specs' Omnigent policies (CEL path
allowlists, `blast_radius`, `gate_pushes`), the shim where the deployment has
it, and an `AskPolicy` that knows its own policy names (`factory_pushes`) and
reads the command preview to decide whether a push is in scope.

```rust
pub trait AskPolicy: Send + Sync {
    /// Resolve an ask inside the envelope, or leave it to a person.
    fn assess(&self, ask: &wg::AskDetail, cx: &AskContext<'_>) -> AskAnswer; // Accept | Person
}
```

### 6. Creating plans

- **`create_plan`** is a workgraph-mcp tool, with `CreatePlan` as its RPC.
  It takes `title`, `goal`, `repos`, and optionally `workflow` and
  `envelope`, and makes a `DRAFT` root owned by the caller. Then come
  `add_item`, `update_item` and `submit`, as now. It needs the `draft`
  action (§7).
- **Interactive planners.** A person's Omnigent session with workgraph-mcp
  creates and submits a plan. It has no `plan.v1` run, so it gets no stage
  reports. Binding the calling session as the plan's planner needs Omnigent
  to tell the MCP server which session calls, and it doesn't (below).
- **Scouts** are agents the composition schedules, with `draft` and `submit`
  and never `approve`. What they submit waits in the inbox like any plan.
- **`StartPlanning`** stays: the factory runs the planner, which follows the
  plan with stage reports.
- **The control room** creates through `CreatePlan`, and the one-task form
  keeps using it.

### 7. Authorization

**Actions, not RPCs.** Every factory.v1 RPC and workgraph-mcp tool calls one
seam, `authorize(caller, action, plan)`:

| Action | Covers |
|---|---|
| `read` | reads, `WatchGraph`, `ExplainPlan` |
| `draft` | `CreatePlan`, node and edge writes on a draft, `annotate`, `propose` |
| `submit` | `SubmitPlan` |
| `approve` | `ApprovePlan`, `ReturnPlan`, accepting an `approval` item |
| `operate` | run control (start, cancel, retry, pause, resume), resolving asks, gates, stalled and proposals, `StartExecution`, `ResumePlan` |
| `administer` | `AbandonPlan`, raising a budget |

- **A grant map now, Cedar later.** The first implementation reuses
  workgraph-mcp's principals grammar (`Roles`, `Principals`, groups through
  `authz` or SCIM) and maps each principal to actions instead of tools. The
  hosted `workgraph` function ships the reference map (`auth::REFERENCE`: a
  role per `factory-<role>s` group, MCP Apps and `approve` for the people in
  `factory-approvers`), so who holds what is already `authz` membership, not
  configuration.
- **Cedar in two steps.** K1 puts olai-pdp's `Factory` namespace behind the
  seam, with only what the grant map decides today: the principal (and its
  groups), the action, and the plan as the resource. Its policies are
  `crates/authz-neon/function/policies/factory.cedar`, next to
  `unitycatalog.cedar`, and the reference map becomes policies over the
  same `authz` groups. workgraph asks the branch's `authz` function the way
  unitycatalog does: `AUTHZ_URL` (`${AUTHZ_FUNCTION_URL}`, which `trestle
  deploy` fills in) and its own `AUTHZ_TOKEN_WORKGRAPH`. A host without a
  reachable PDP (factory-server on its own) keeps the grant map. Once N1
  lands, K4 adds the plan's envelope and usage to the request's context, so
  the `dispatch` and `amend` actions plan.md names (M2) can be decided
  against them; `approve` and `create_plan` need neither.
- **Four eyes is a policy.** Whether a person may approve a plan they
  drafted is a Cedar policy, not a seam change: the plan's resource carries
  its drafters (the principals of its draft revisions' provenance), and
  `factory.cedar` holds a `forbid` on `approve` when the principal is among
  them, off by default and switched on per deployment: the request's
  context carries `four_eyes` where the `workgraph` function's
  `FACTORY_FOUR_EYES` is set. The grant map can't express it, so it starts
  with K1. Provenance doesn't yet say which writes drafted (an approval's
  revision is the approver's too), so the drafters are every person among
  the plan's revision authors, and the rule errs toward refusing until it
  does.
- **Agents never approve.** A `service-account:` principal holding `approve`
  is refused when the config loads, as an apps principal that's a service
  account is today, and a service account in an app group gets nothing from
  it. On hosted, every agent arrives as the App's service principal, so this
  holds whatever the map says about groups. Under Cedar it is a `forbid` in
  `factory.cedar`, beside olai-pdp's baseline.
- **Local development** keeps today's behavior: without an authenticator, on
  localhost, the caller is `operator` with every action.
- `x-factory-actor` is ignored once a caller is authenticated, as Apps mode
  does now.

## Proto and API sketches

New enum values are appended, and new fields take new numbers.

```proto
// records.proto: the plan's lifecycle, one per root.
message PlanState {
  string root = 1;
  PlanPhase phase = 2;
  string submitted_revision = 3;   // SUBMITTED: what the approval item names
  string approval = 4;             // the open approval item
  string approved_revision = 5;    // the revision ApprovePlan approved (amendments move graph.approved)
  PlanHold hold = 6;               // set while dispatch is held
  Provenance changed_by = 7;
  google.protobuf.Timestamp changed_at = 8;
}
enum PlanPhase {
  PLAN_PHASE_UNSPECIFIED = 0; PLAN_PHASE_DRAFT = 1; PLAN_PHASE_SUBMITTED = 2;
  PLAN_PHASE_RETURNED = 3; PLAN_PHASE_EXECUTING = 4; PLAN_PHASE_DONE = 5;
  PLAN_PHASE_ABANDONED = 6;
}
message PlanHold { string reason = 1; string detail = 2; google.protobuf.Timestamp since = 3; }

// kinds.proto
message Plan { /* … */ string workflow = 8; Envelope envelope = 9; }
message Task { /* … */ string workflow = 13; }
message Envelope {
  repeated string grow_repos = 1;   // owner/name or owner/*
  string branches = 2;              // glob; never a default branch
  bool open_prs = 3;
  bool stack_layers = 4;
  uint32 max_added_tasks = 5;       // 0: the workflow's default
}

// kinds.proto: a goal to detail into tasks while the plan runs.
message Goal {
  string goal = 1;                  // markdown
  repeated string rubric = 2;
  repeated string repos = 3;        // where its tasks may go; within the plan's envelope
  string workflow = 4;              // empty: `detail`
}

// records.proto: one node's layout, written for the revision that added or
// changed it. `PhysicalPlan` is the read model over a root's latest layouts.
message NodeLayout {
  string root = 1;
  string node = 2;
  string revision = 3;              // the approved revision it was laid out for
  string workflow = 4;              // `implementation`, `detail`, `plan`
  string workflow_version = 5;      // the registry's, as resolved
  repeated StageLayout stages = 6;
  Envelope envelope = 7;            // resolved: the plan's over the workflow's defaults
  bool dropped = 8;                 // its node was dropped in `revision`
}
message StageLayout {
  string name = 1;                  // `review_loop`
  string role = 2;                  // `reviewer`
  string profile = 3;
  string environment = 4;           // with its placement source and note, as ResolvePlacements
  map<string, string> limits = 5;   // `max_review_rounds: 3`
  string note = 6;
  bool expands = 7;                 // its output is graph changes (`detail`, `plan`)
}
message PhysicalPlan {              // a response, not a record
  string root = 1;
  string revision = 2;
  repeated NodeLayout nodes = 3;
}

// execution.proto: AmendmentDetail gains the delta's explain.
//   repeated NodeLayout layouts = 4;  // the new or changed nodes, as they would run
//   EnvelopeUsage usage = 5;          // added tasks, added repos, spend, against the envelope

// records.proto: Run gains
//   string workflow = 28;            // `implementation`; old runs: `executor`
//   RunPosition position = 29;       // the stage it's at, and the rounds of a loop stage
//   InterruptCounts interrupts = 30;
//   string layout_revision = 31;     // the layout it started with: a live run keeps it
message RunPosition { uint32 stage = 1; uint32 round = 2; }
message InterruptCounts { uint32 asks = 1; uint32 asks_by_envelope = 2; uint32 proposals = 3; uint32 interventions = 4; }

// records.proto: what an observer last saw (#189).
message Observation {
  string subject = 1;               // the node (gate or task) it's for
  string type = 2;                  // the observed type URL
  google.protobuf.Any value = 3;
  string error = 4;
  google.protobuf.Timestamp observed_at = 5;
}

// records.proto: an annotation the decider's answer leaves.
message AmendmentDecision {
  string revision = 1; bool accept = 2; double confidence = 3;
  string rationale = 4; string decider = 5; bool fallback = 6;
}
```

```proto
// service.proto
rpc CreatePlan(CreatePlanRequest) returns (CreatePlanResponse);   // title, goal, repos, workflow, envelope
rpc SubmitPlan(SubmitPlanRequest) returns (SubmitPlanResponse);   // root, note → PlanState
rpc ExplainPlan(ExplainPlanRequest) returns (ExplainPlanResponse); // root, revision, choice → PhysicalPlan + placements
rpc ApprovePlan(ApprovePlanRequest) returns (ApprovePlanResponse); // root, revision, choice? → PlanState
rpc ReturnPlan(ReturnPlanRequest) returns (ReturnPlanResponse);   // root, revision, notes
rpc AbandonPlan(AbandonPlanRequest) returns (AbandonPlanResponse);
rpc ResumePlan(ResumePlanRequest) returns (ResumePlanResponse);   // clears a hold
rpc GetPlanState(GetPlanStateRequest) returns (GetPlanStateResponse);
rpc GetPhysicalPlan(GetPhysicalPlanRequest) returns (GetPhysicalPlanResponse); // root → latest layouts + each run's position
// Kept: ApproveRevision (amendment approvals, and old clients for one release),
// StartExecution (re-placing), ResolvePlacements (ExplainPlan's placements).
// ListGraphs returns each root's PlanState; WatchGraph carries a changed PlanState.
```

workgraph-mcp: `create_plan` (new), `submit` writes `PlanState`, `plan_read`
shows the phase and the envelope, and the app-only `approve_revision` /
`return_plan` call `ApprovePlan` / `ReturnPlan`.

## What each piece becomes

| Today | Becomes |
|---|---|
| `TaskExecutor` (`executor/task.rs`) | the built-in stages `implement`, `review_loop`, `await_merge`, and the `implementation` workflow; its `Default` limits move to the registry |
| `NodeExecutor` per kind | the seam for a kind's line. `Task` gets the framework's workflow executor, and `Plan` and `Gate` keep `plan.v1` and `gate.v1` |
| `FactoryBuilder::merge`'s one executor per kind | still one executor per kind, plus stages (refused twice, like everything else) and workflows from the registry |
| `TaskHook` | `prompt` and `group` only; `react` retired after factory-ext moves |
| `GateEvaluator::evaluate` | unchanged and pure, with observations in `GateContext` |
| `AmendmentPolicy` | the same, with the envelope and usage in its context, and `Decide` |
| `reconciler::amend` | asks deciders, lays out the nodes an accepted revision added or changed (`NodeLayout`), puts the delta's explain on an escalated approval, and honours a hold |
| `reconciler::dispatch` | queues runs only for an `EXECUTING` plan that isn't held, with the node's workflow |
| `apply_resolutions` | a declined approval of a submitted plan returns it (#192); an ask resolved by the envelope is applied like a person's |
| `plan.v1` | submits instead of raising the approval itself; on a return it sends the notes and submits again on the next idle turn. Its stages (`plan`, `follow`) get a layout; its stage reports become a stage the `detail` workflow reuses for a goal's subtree |
| `Plan`'s children (Task, Decision, Gate) | also `Goal`, which nests |
| `ApproveRevision` + `StartExecution` | `ApprovePlan`; both kept, as above |
| `ResolvePlacements` | inside `ExplainPlan` |
| `Plan.budget_usd` | enforced, with the workflow's per-task cap |
| factory.v1's no-auth router | the `authorize` seam on every RPC |
| workgraph-mcp `Principals` | also factory.v1's grant map |
| `executor::testkit` (`#[cfg(test)]`) | exported under `testing`, with a `GateContext` and stage-context builder (#190, 3) |
| factory-ext `StackHook` / `ReleaseHook` `react` | stages `await_stack` and `await_release`; `ReleasePublished` and `AvailableOnProxy` on observers |
| lakehouse-data `registry.yaml` | gains `workflows:` (`implementation`, `docs`, `stacked-release`) and `defaults.workflow` |

## Migration from today's records

Nothing is rewritten in place. Each record is read the old way until the new
one exists.

- **PlanState.** A root without one reads as follows, and the record is
  written the first time a transition touches the plan:

  | Today | Reads as |
  |---|---|
  | an `execute` event | `EXECUTING` |
  | an open `approval` item on the root without `AmendmentDetail` | `SUBMITTED` at the current revision |
  | an approved revision, no execution | `SUBMITTED` at that revision: `ApprovePlan` starts it |
  | every node done or dropped, with an execution | `DONE` |
  | anything else | `DRAFT` |

- **Runs.** A run with `executor: task.v1` and no `workflow` is
  `implementation`. Its `stage` gives its position, since the stage names are
  the same. Live runs carry on under the new executor without a restart of
  their sessions.
- **Layouts.** An executing plan without any gets every node laid out from
  its approved revision on the reconciler's next pass. Its live runs pin
  that layout.
- **Goals.** None exist, so nothing migrates. A server without the `Goal`
  kind refuses one on write, as for any unregistered kind.
- **Registry.** Without `workflows:`, the server has the built-in
  `implementation`, with today's limits (3 review rounds, 2 attempts), so a
  registry that worked keeps working.
- **Envelope.** A plan without one gets the workflow's default. The default
  `implementation` envelope is empty (no `branches`), so nothing is answered
  by the envelope until a registry or a plan opts in. Behaviour is the same
  until then.
- **API.** `ApproveRevision` and `StartExecution` keep working for one
  factory-v release. factory-ui switches to `ApprovePlan`, and the Factory
  pages follow with their pin.
- **Authorization** ships off by default for one release, in log mode
  (decisions logged, everything allowed), then on.

## Implementation order

LL is luminescent-lakehouse. OA is lakehouse-data's `omnigent/` (the agents,
factory-ext, its registry and the pin). C1, C4 and C7 are prototype.md's
items. Each item is one PR, or one stack
where it says so.

| Id | Repo | Work | Blocked by |
|---|---|---|---|
| A1 | LL | The `authorize(caller, action, plan)` seam on every factory.v1 RPC and workgraph-mcp tool; the grant map over workgraph-mcp's principals; `approve` refused to service accounts at load; log mode | |
| A2 | LL | `PlanState` and its transitions: `SubmitPlan`, `ApprovePlan` (approve + execution with defaulted placements), `ReturnPlan`, `AbandonPlan`, writes reopening a submitted plan, the derivation for old roots; `ListGraphs` and `WatchGraph` carry it | A1 |
| A3 | LL | `plan.v1` on returns (#192): the notes to the planner, submit again when it's idle; table tests | A2 |
| A4 | LL | `create_plan` and `CreatePlan`; `plan_read` shows the phase | A1, A2 |
| W0 | LL | Export `executor::testkit` under `testing`, with context builders (#190, 3) | |
| W1 | LL | The workflow seam, one stack: `Stage` and the workflow executor; the registry's `workflows:` and `defaults.workflow`; `Plan.workflow`/`Task.workflow`; `task.v1` rebuilt as the `implementation` workflow on the built-in stages, its limits from the registry; `Run.workflow` and `position`; stages naming their wait and resolving their items (#190, 1–2) | W0 |
| W2 | LL | `Observer`s and `Observation` records, polled on a cadence, in `GateContext` and stage contexts; the built-in release observer beside `CodeHost` (#189) | W1 for stages; gates can go first |
| W3 | LL | `NodeLayout` records: every node at `ApprovePlan`, the added and changed ones per amended revision, live runs pinned to theirs; `GetPhysicalPlan`; `ExplainPlan` over `ResolvePlacements`; the delta's explain on an escalated amendment | A2, W1 |
| W4 | LL | `Goal` and the `detail` workflow: the kind, its `detail` and `follow` stages (a planner session scoped to the goal's subtree, the subtree's stage reports), the default policy's row for goals; layouts for `plan.v1` and `gate.v1` | W3, N1 |
| N1 | LL | The envelope: `Plan.envelope` with workflow defaults; budgets enforced, with `PlanState.hold`; `Run.interrupts`; amendment context with the envelope and usage, `Decide` and `AmendmentDecider`; the `AskPolicy` seam | A2, W1 |
| V1 | LL | factory-ui: plan phases on the list and canvas, the approve dialog on `ExplainPlan` (approve, return with notes), stage strips and the run view's stages; a factory-v release | A2, W3 |
| X1 | OA | factory-ext on the workflow seam: stages `await_stack` and `await_release`, observers for `ReleasePublished` and `AvailableOnProxy`, `react` removed; `workflows:` in `registry.yaml` (`implementation`, `docs`, `stacked-release`); the pin past W1–W2 | W1, W2 |
| X2 | OA | The docs workflow: the author profile under `docs`, the reviewer with the `docs` pack (C4 in prototype.md) | X1, C1 |
| X3 | OA | The planner's agent: `create_plan` and `submit`, what to do with returned notes, when to propose, when to amend under the envelope, and when a gap is a `Goal` rather than tasks it details itself; a goal planner profile for `detail` (extends C7) | A3, A4, W4 |
| X4 | OA | The hosted fallback: an `AskPolicy` for `factory_pushes` that accepts pushes to in-scope branches, an envelope in the registry's workflows, and the grant map for the App's principals (operators approve, the App's principal drafts and submits) | N1, A1 |
| X5 | OA | The Factory pages on V1's release (approve, return, plan phases), with the pin | V1 |
| K1 | LL | Cedar behind the seam: olai-pdp's `Factory` namespace in `factory.cedar` over the principal, its groups and the action, the plan as the resource; the four-eyes `forbid` (off by default); workgraph asks `AUTHZ_URL`; the grant map stays where no PDP is reachable | A1 |
| K4 | LL | The plan's envelope and usage in K1's context, for `dispatch` and `amend` | K1, N1 |
| K2 | OA | M2's shim in shadow mode against K1, on hosts the deployment controls (tier 1): it asks about pushes and writes against the envelope | K4 |
| K3 | LL | Tier 2: envelope policies on session create, if Omnigent takes them (open question 1) | N1 |

A1, W0 and W1 can start at once, and so can K1, since A1 is in. A2–A4 and
W1–W3 are two lines that meet at W3 and N1, and W4 comes after both. K4
waits on N1 only for the envelope. The prototype's epics (E1 in prototype.md) don't wait on any of
this. X1 and X4 are what make them cheaper to operate: stacks and releases as
stages, and pushes in scope answered without a person.

## Open questions

| Question | Blocks |
|---|---|
| Does Omnigent (hosted, and 0.23 self-hosted) accept session-scoped policies at create? | K3, and whether tier 3 is the only option on hosted |
| Can a deployment we don't control run the shim at all? Hosted's managed sandboxes have no custom image or policy plug-in. | K2's reach |
| Can workgraph-mcp learn the calling Omnigent session? That would bind an interactive planner as the plan's planner, so it gets stage reports. | a follow-on to A4 |
| Which decider answers `Decide` first: the M4 `Decider` on Jev, a model on the AI Gateway, or only composition rules? Its fallback is `Escalate` either way. | N1's first decider, not the seam |
| May a person approve a plan they drafted? Decided as policy, not code: a `forbid` in `factory.cedar` (§7), off by default; a deployment switches it on. | |
| How should `grow_repos` be written: explicit repos, an owner's `*`, or the registry's repos? | N1 |
| Should `plan.v1` and `gate.v1` become workflows too, so a composition can change the planner's line (a scout's)? They get layouts either way. Nothing needs more yet. | |
| A `Goal` kind, or a Task with a `detail` workflow? Chosen: a kind, since a goal may span repos and the task repo rule would refuse it. Revisit once real runs have discovered gaps. | W4 |
| When does a coordinator detail a gap itself, and when does it add a `Goal`? A rule of thumb for the planner's agent (one repo and a few tasks: itself), to be tuned on real epics. | X3 |
| How deep may goals nest, and does each level take a place in a capped environment for its whole life, as a planner does? | W4 |
| A budget hold stops new sessions. Should it also interrupt live ones at the cap, or let their turns finish? The design lets them finish. | N1 |
