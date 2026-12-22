# Operating runs: asks, sessions and people stepping in

Status: built ([Work](#work) 1–5): the session lifecycle, asks, paused runs,
accepted proposals, and the control room's inbox, run view and task form. [execution.md](execution.md) covers how a plan
runs. This doc covers what a person does while it runs, and what the factory
does around them:

- answering an agent's question;
- what happens to a run's Omnigent sessions while it waits and when it ends;
- a person working in a run's session directly;
- what accepting a proposal does.

The first task on managed sandboxes (mangrove#372 → #390,
[hosts.md](hosts.md#setup)) needed an operator at every step, and each step
was done through `factory.v1` by hand. That run found:

- push approvals, a false positive, two `AskUserQuestion` questions and a
  proposal, all resolved with `ResolveAttention`;
- a sub-agent's ask raised on its parent's session, where resolving it didn't
  reach the sub-agent (#264);
- a decline's comment lost: the agent read only "Tool call denied by user";
- canceled and retried attempts leaving their sessions running, and about ten
  idle sessions left behind;
- an accepted proposal adding nothing to the plan (#266).

Checked against the Omnigent server source and then on hosted
(factory-staging) on 2026-11-28, with sessions on managed sandboxes running a
copy of `factory-implementer`. [Seen on hosted](#seen-on-hosted) has the
request and response shapes.

## What Omnigent offers

| Need | Omnigent | Notes |
|---|---|---|
| Where an ask lives | `response.elicitation_request` on the asking session's stream. A parent's snapshot lists its descendants' pending asks in `pending_elicitations`, with `params.target_session_id` set to the asking session and `params.url` naming it (`/approve/{target}/{id}`). On the asking session's own stream and snapshot, `target_session_id` is unset. The source also mirrors the ask onto each ancestor's stream, but that wasn't captured on hosted, so the snapshot is what the reconciler relies on. | Resolve on the target, never the parent. |
| Answering | `POST /v1/sessions/{target}/elicitations/{id}/resolve` with `{action: accept\|decline\|cancel, content?}`, answered `202 {queued: false}`. There is no comment field. Resolving on a sub-agent's session reaches the sub-agent. | Only `accept` approves. |
| `AskUserQuestion` | A `form` ask from the `claude_sdk_permission` policy, phase `pre_tool_use`. The questions and options are in `params.ask_user_question.questions` (`question`, `header`, `multiSelect`, `options[{label, description}]`), and `requestedSchema` is null. An accept's `content` is `{<question text>: <label>}`, or a list of labels for a multi-select question. Claude reads it as the tool's result: `"Which color?"="Blue", "Which fruits?"="Apple, Plum"`. | So the inbox can answer it. |
| Free text on a decline | A declined policy ASK, which is what our push gates are, cancels the turn (`response.cancelled`). The agent reads only "Tool call denied by user", and `content.feedback` shows up nowhere, not in the stream and not in the snapshot. A user message afterwards is read in the next turn. | So a comment goes as a message. |
| A cancelled turn | After a turn is cancelled, by a declined ASK or an interrupt, the runner's `omnigent` MCP server is gone. Every later shell or session tool call fails with "SDK MCP server 'omnigent' stopped: its run() returned", until `stop_session` and the next message start a new runner. | So the factory stops a session before it messages it after a decline or an interrupt. |
| Children | `GET /v1/sessions/{id}/child_sessions?descendants=true`, plus `parent_session_id` and `root_conversation_id` on every session. A child (`kind: sub_agent`) isn't in `GET /v1/sessions`, and an archived child drops out of `child_sessions`. | |
| Stopping | `interrupt` (edit) ends the turn. `stop_session` (owner) ends the runner and keeps the transcript, and the next message starts a new runner within seconds. A child has no host of its own and runs in its parent's runner: stopping it leaves `runner_online` true. Archive is `PATCH {archived: true}` (owner). | A session's owner is the root's creator, which is the factory's principal. A child's permissions list only that owner (level 4), and its snapshot's `owner` is null. |
| Idle sandboxes | `stop_session` doesn't free a managed sandbox: the host stays `online` with no runners. The sandbox suspends when idle. Two hours later, a message re-provisioned it in about 12 s (`session.sandbox_status`: provisioning, starting, connecting, ready), on the same host and with the disk intact: the clone, an untracked file and the old runner logs. Hosted's `keep_warm_s` isn't exposed: it isn't in the host's or session's payload or in the sandbox, and managed sandboxes aren't in the user's `GET /api/2.0/sandboxes`. | What was pushed survives. Uncommitted work survived a suspend, but nothing promises it does. |
| A long tool call | The runner reaches hosted through `/v1/sessions/{id}/mcp`, which answers `504 Gateway Timeout` at 300 s. A `sleep 300` fails, and the tool's own timeout doesn't help. | A cold build takes about 3 minutes (hosts.md), close to the cap. |
| Who did what | Every user item and `session.input.consumed` carry `created_by`, the principal the message was sent as. A person's message carries the person. The factory's, a parent's message to its child, and a sub-agent's `[System: sub-agent … finished]` notice all carry the tree's owner, the factory's principal, with `user_authored: true`. An interrupt adds a user item `[System: interrupted] …` whose `created_by` is whoever interrupted, with no `user_authored`. The `omnigent.turn_actor` label follows the same author. `session.interrupted` and `response.elicitation_resolved` carry no actor. | A person's message and interrupt both show who did them. |
| Who may act | `PUT /v1/sessions/{id}/permissions`. Hosted Omnigent refuses shares above read ("Sharing is limited to read-only access on this Omnigent server"), so the factory shares its sessions with the operators read-only. A person can watch a session in Omnigent, but can't message, interrupt or answer it there, and only the owner can stop or archive it. | Operators act on runs from the control room. |

## Answering an agent's question

### Raising it on the right session

The reconciler follows each active step's session. A sub-agent's ask shows up
reliably only in that session's snapshot, so the reconciler reads the snapshot
on every pass while the session is running or waiting, not only when the
stream is stale. Each pending ask names its `target_session_id`, which is a
descendant, or is unset when the ask is the step's session's own. The `ask` item records both:

- `target_session_id`: the session the ask belongs to, where it's resolved;
- `holder_session_id`: the step's session, which the run follows.

Dedupe is on (target, elicitation id). The item also keeps what the inbox
needs in order to render it: the mode, the requested schema, the questions
with their options, the policy name and the content preview.

### One ask, one item

Omnigent gives a tool call's ask a new elicitation id every time it raises
it, and nothing in the ask names the call. The runner raises it again on
every reconnect: it withdraws the old id (`response.elicitation_resolved`,
`reason: "unanswered"`) and re-runs the gated call, which raises a new one.
Its wait isn't tied to the harness's call either, so the ask outlives a call
that timed out. On the local baseline, a laptop's sleep and wake brought one
push approval back seven times, the last hours after its call was gone
(#385). The Omnigent side is filed as #391. So:

- **A re-raise keeps its item.** An ask for the same call as an item's (the
  same target, tool, policy, phase, message, content preview and questions),
  raised in the same turn as the item's (`turn`, the holder's turn count when
  it was raised), whose id has left the pending list, is the same ask raised
  again. The item takes the new id, and the old one goes to
  `superseded_ids`. Two asks for the same call that are pending at once are
  two items.
- **A withdrawn ask waits for its re-raise.** An item whose id left the
  pending list gets `gone_at`. If the stream said someone answered it, it is
  resolved `answered_elsewhere` at once, as before. Otherwise it stays open
  for `ASK_GONE_GRACE` (2 minutes), since a reconnect's withdraw and re-raise
  can land in different passes. Still gone after that, it's closed as
  `expired`, with nothing forwarded.
- **An ask whose call has ended is closed.** A blocked tool call holds its
  turn, and a message queues behind it. So once the holder has started a
  later turn, the call has ended (it timed out, or the agent moved on). The
  reconciler sends `cancel` for the ask, so the runner's leftover wait stops
  coming back. It never sends `decline`, which interrupts the current turn.
  The item is closed as `expired`. The same push in the later turn is a new
  call, with its own item.
- **A late answer isn't sent.** Omnigent accepts an answer to an id it no
  longer has (`202`) and does nothing with it. Before forwarding a
  resolution, the reconciler reads the holder's snapshot. If the ask isn't
  pending (nor raised again), or the holder's turn has moved on, nothing is
  sent except a `cancel` for a leftover wait. The item's `outcome` says "its
  tool call had ended, so the accept wasn't sent". For an accept, the holder
  is told, while its step is active: `Operator approved <tool>, but that call
  had already ended. Run it again if it's still needed.`, counted as a
  follow-up.

### Delivering the reply

`ResolveAttention` gains `content`, a `Struct`:

| Resolution | Sent to the target | Then |
|---|---|---|
| accept an `AskUserQuestion` | `accept`, `content` = the answers by question | |
| accept a form | `accept`, `content` = the form | |
| accept a permission (push) | `accept` | |
| decline | `decline` | stop the holder, then a message to it (below) |
| dismiss | `cancel` | |
| accept, with a comment | | a user message to the target: `Operator on <tool>: <comment>` |

On an accept, the message steers the turn that continues.

A decline needs more. It cancels the asking turn, and a cancelled turn leaves
the runner without its tools ([A cancelled turn](#what-omnigent-offers)). A
sub-agent runs in its parent's runner, so the holder's tools are gone too, even
when only a sub-agent asked. Left alone, the holder goes idle, the executor
reads it as done, and the run stalls and retries. So, for every decline, with or
without a comment, the reconciler does three things in the same pass as the
resolve:

1. it sends `stop_session` to the holder;
2. it sends the holder a message: `Operator declined <tool>` (`in <sub-agent>`
   when a sub-agent asked), the comment if there is one, and "don't retry it;
   carry on another way, or propose";
3. it counts that message as one of the holder's follow-ups.

The message starts a new runner, and the executor waits for that turn before it
reads the session as done. A test covers the race: a decline whose cancel lands
between two passes must not let the executor see the holder as done.

Two more rules close the loops the first task left open:

- **An ask answered elsewhere.** A person who can edit the session can
  answer in Omnigent's own UI. With read-only shares only the factory can, so
  today every ask is answered from the inbox. When an ask leaves the target's
  pending list without the factory resolving it, and the stream says it was
  answered, its item is resolved with no `resolved_by`, marked applied, and
  nothing is forwarded. An ask that left without an answer is a withdraw
  ([One ask, one item](#one-ask-one-item)).
- **An ask on a finished run.** When a run finishes, its open asks are
  dismissed and marked applied. Today a resolution sent to a session that is
  gone fails on every pass.

## Sessions while a run waits, and after it ends

A run's sessions and sandboxes outlive its steps unless the factory ends them.
The rule: **a session gives up its sandbox when nothing waits on it, and is
archived when its run ends. A session in a worktree of its own is deleted with
the worktree and its branch once that can't lose work.**

| When | The factory |
|---|---|
| a reviewer posts its verdict | stops the reviewer's session (its sub-agents run in its runner, so they stop with it) |
| the run reaches `awaiting_merge`, and gives its place back | stops the implementing session (and raises its `merge` item, [above](#waiting-on-a-merge-and-taking-over)) |
| a person takes a review escalation over | stops the implementing session, and the run waits on the merge |
| a fix round or retry messages a stopped session | nothing more: the message relaunches it on a new sandbox |
| the run is completed, failed or canceled | interrupts whatever still runs, then ends every step's session and every descendant, as [below](#worktrees-and-branches-on-a-connected-host) |
| `RetryRun` on a live run | the reconciler interrupts and ends the old attempt's sessions (archived, worktrees and branches kept), then queues the next attempt. While a sub-agent of the run is busy (a fix in flight), the retry waits for it, for at most `RETRY_DRAIN_GRACE` (10 minutes) from the request (`Run.retry_requested_at`). A busy step session alone doesn't hold it. The next attempt starts with the failed one's open PRs. |
| a session's workgraph calls fail on a dead MCP client | stops it and sends it a follow-up, which starts a new runner with a new client, at most `MCP_RESTARTS` times ([below](#when-a-sessions-workgraph-mcp-dies)) |
| the server starts | with `--session-sweep archive`, archives the unarchived sessions of runs that aren't live (an idempotent sweep that cleans up after a crash). It never deletes a worktree or branch. |

Stopping rather than archiving keeps the session's transcript and its place in
Omnigent's UI, and its PRs stay linked. `stop_session` ends the runner but
doesn't free the sandbox, which suspends once idle. A relaunched implementer
may find its old clone, which a suspend keeps, or a fresh one. So the fix-round
message says which branch to check out, and the setup skill fetches it and
resets to it either way. A sub-agent's session runs in its parent's runner, so
stopping the step's session is what ends its children's work. Archiving
the children keeps them out of `child_sessions`.

Each step's session payload gains:

- `children`: id, sub-agent name, status, UI link, stopped and archived, refreshed
  whenever the session is followed;
- `stopped` and `archived` for the session itself, and `cleanup`, what its
  run's end did with it (a child's `deleted`);
- `factory_interrupt_at`, when the factory last interrupted it.

The run view lists the children under their parent.

### Worktrees and branches on a connected host

On a connected host, a session with a branch works in a worktree Omnigent
cut for it (`<root>/<repo>-worktrees/<branch>`). Omnigent removes one only
when the session is deleted with `delete_branch` (`git worktree remove
--force`, then `git branch -D`), and the delete takes the transcript with it.
Archiving keeps both. So a run's end treats each session by where it worked
(`OmnigentSession.cleanup`):

| The session | Its run's end |
|---|---|
| on a managed sandbox, or with no branch (it worked in the repo's checkout) | archives it and its sub-agents (`ARCHIVED`) |
| in its own worktree, every PR of the run merged or closed, or a review's on its scratch branch | deletes its sub-agents, then it with its worktree and branch (`DELETED`) |
| in its own worktree, a PR still open, or no PR, its tree clean and its HEAD on the remote | deletes it as above: removing it can't lose work (#437). That includes a run with no PR whose HEAD is on the branch it was cut from (its change was already there, #450) |
| in its own worktree, a PR still open, or no PR, otherwise | archives it and keeps the worktree and branch (`KEPT`): it has uncommitted changes or commits that aren't on the remote, or the factory can't tell |
| `KEPT`, once a run of the same node completes | deletes it as above: every PR the node had is merged by then, a failed attempt's carried ones too |
| `KEPT`, once every PR of its run is merged or closed | deletes it as above. The reconciler keeps polling a kept run's open PRs on the code host after the run ended (every `poll_every` passes), so a canceled or failed attempt's branch goes once its PR does |
| `KEPT` when the plan is done or abandoned | checks the worktree again, and deletes it as above if it's clean and on the remote now. Otherwise it raises one `cleanup` item for the run, naming its branches and hosts, and saying of each whether it has changes or the factory couldn't tell. Accepting it deletes them as above (an offline host's wait, the item applied once all are gone); dismissing it keeps them, and it isn't raised again |
| `KEPT` or `PENDING`, its host gone | leaves it (`HOST_GONE`), and resolves the run's open `cleanup` item, with the reason as its comment (#438) |

- The sub-agents go first because Omnigent keeps a worktree that any other
  session works in, an archived one too, and a sub-agent works in its root's.
- Omnigent's delete runs `git branch -D`, so a branch goes unasked only on
  evidence: its run's PRs merged or closed, a run of the node completed, or
  its host's word that the worktree is clean and its HEAD on the remote.
  Otherwise a person decides, once the plan has ended.
- That word comes from Omnigent's workspace API, which the server answers
  on the session's host, with no runner (`OmnigentDriver::worktree_state`):
  `ListWorkingCopyChanges` against HEAD (tracked changes, and untracked files
  Git doesn't ignore), and `ListBranchCommits` from a base to HEAD. The bases
  are the head commits of the run's PRs, then `origin/<branch>`, then
  `origin/<base_branch>`, the branch the worktree was cut from (the task's
  `base_branch`, else the repo's default, as the session recorded it): HEAD
  is on the remote when one of them contains it. The last one covers a run
  with no PR and no pushed branch whose change was already on its base
  (#450). The server serves the API only with its
  `workspace_api_server_access` feature on. Without it, or when the host
  can't compare (it lacks every base, it's offline), the factory can't tell,
  and keeps the worktree as before. The `cleanup` item tells the two apart:
  a worktree that has changes (uncommitted, or commits past every base),
  and one the factory couldn't tell about.
- A server installed without the API's extra answers it with 501. The
  factory logs that at `warn`, once per host, naming the missing extra
  (`omnigent[workspace-api]`); a server with the feature off (404) stays at
  `debug`.
- A host Omnigent no longer lists (registered again under another id, say),
  or one offline for `HOST_GONE_AFTER` (7 days, counted from when the
  cleanup first found it offline, `host_offline_since`), is gone: its
  worktree can't be reached, so nothing waits on it or asks about it again.
- The plan's end raises no second `cleanup` item for a run that has one,
  open or resolved, so a restart doesn't ask again. It checks a worktree
  only before it asks: once asked, a person decides.
- Only the session's own branch is deleted. The implementing prompt says to
  commit on it and push it under any name (`git push -u origin HEAD:<name>`),
  without creating or switching branches: Omnigent also keeps a worktree
  that's on another branch than the session's.
- A host that's offline can't remove anything, so the cleanup waits for it
  (`PENDING`), as one whose call failed does, until it's gone. Each pass retries the ended runs
  with a pending session, after a restart too.
- Runs that ended before cleanups were recorded keep their sessions as they
  were.

### A canceled task

`finish_plan` ends a plan once every node is done or dropped, and nothing
but a person's retry runs a node whose run was canceled. So the reconciler
resolves an executing plan's approved node whose last run is canceled, with no
live one:

- **Nothing open waits on it** (no undone, undropped node is `blocked_by` it):
  it drops the node, and the plan can finish.
- **Open nodes wait on it**: it doesn't drop it, since a dropped node counts as
  resolved and they would start without its work. It raises one `stalled`
  item ("canceled with no retry, and these wait on it: …"), which a person
  resolves with `retry` (the next attempt), `drop` (the node is dropped, and
  they start), or `dismiss` (it stays as it is; the item isn't raised again).

`drop` resolves any `stalled` item with a node, a last attempt that failed
too; a run of the node that's still live is canceled first. A retry of a
dropped node's run (`RetryRun`, or `retry` on an item) approves the node
again while its plan executes, and is refused once the plan has ended.

## Waiting on a merge, and taking over

After a passing review the run waits on its PRs' merge (`awaiting_merge`), and
the merge is a person's step. In R2 such a run sat with nothing in the inbox,
and the canvas called it a gate, so the operator couldn't tell a stuck plan
from one waiting on them (#433). Now:

- **One `merge` item per run** says "ready to merge: <PR>, …", naming the PRs
  not merged yet. `task.v1` raises it while the stage is `awaiting_merge` and
  the run has no `merge` item, open or resolved, so a dismissed one doesn't
  come back, and a run already waiting when this shipped gets one too. The
  node's condition is `AwaitingMerge`, with the same message, not
  `AwaitingGate`.
- **Merging resolves it.** When every PR is merged, the executor resolves the
  run's `merge` and `review_escalation` items (`merged`, with nobody named:
  `Action::ResolveAttention`, which an extension's task hook can emit for
  the items it raises too) and completes the run.
- **The merge shows when someone asks.** The reconciler polls a run's open
  PRs on the code host every `poll_every` passes, so a merge used to show 77
  to 98 s later (R3, #451). `RefreshPullRequests(run)` re-reads them now,
  through the same read as the poll (`runs::read_prs`), and writes what it
  finds on the run as stored. That write wakes the reconciler, whose pass
  completes the run and resolves its `merge` item (`merged`) as above,
  within a second when the reconciler runs in the server, or at its next
  change (`--watch`) or tick in another process. It's run control
  (`operate`), and refused (`FAILED_PRECONDITION`) on a server with no code
  host: one started without `--omnigent-url`, or with `--github off`.
- **The card leads to the merge.** In R3 the card's one button was Dismiss,
  and the operator used it after merging, which cost a touch and recorded
  `dismiss` (#451, #452). Now each unmerged PR is the card's primary action
  (**Review and merge on GitHub**), and the card says it clears itself.
  Coming back to the control room after opening a PR from the card calls
  `RefreshPullRequests`, so the card goes within seconds, resolved `merged`.
  Dismiss is now a quiet **Hide**. It's kept for a merge held back on
  purpose (a release window) and still resolves `dismiss`. Merging from the
  card itself waits on who should merge: the factory's App or the person.
- **A review escalation can be taken over.** After K rounds without a pass the
  run is `escalated` and its `review_escalation` item offers retry, cancel,
  or `take_over`: a person takes the PRs over. The reconciler stops the
  implementing session, so no agent pushes to them, and sets the stage to
  `awaiting_merge`. No review round follows, no `merge` item is raised (the
  person is the one merging), and the run completes when they merge, or
  stalls if a PR is closed. `ResolveAttention` refuses `take_over` on any
  other kind.
- **A run's own items close when it ends.** An item that only means something
  while its run is live (an ask, its intervention, a gate, its merge or its
  review escalation) resolves itself when the run ends, however it ended:
  `merged` if it completed, `dismiss` otherwise, applied and with nobody
  named. The reconciler does it when it ends the run's sessions, and once per
  pass for any ended run that still has one open, which covers a canceled
  run waiting on its merge (no session left to end) and items left open
  before this. `stalled`, `cleanup`, `approval` and `proposal` items stay.

## Waiting on the inbox

A session that asks something, or proposes a change, may go idle while it
waits for the answer. Idle isn't done, then: `task.v1` used to stall such a
run as "the implementing session went idle without a PR", retry it with a
new session that had to ask again, and drop the answer when it came (#279).

So a session waits on the inbox, and doesn't stall as idle (without a PR, or
without a verdict), while:

- its run has an open `ask` or `proposal`. A proposal names its run: the
  `run` that `propose` is given (the implement prompt names it), or the
  proposing session's grant's. A role token's grant carries no run, as the
  local factory's tokens don't, so without the argument a proposal held
  nothing (#414). It also records the run's latest step. It holds every
  session of the run, on whichever node it was raised. A proposal that names
  no run (a planner's on the plan) holds none.
- or one was resolved, and the session hasn't gone idle again since. A
  resolution that starts no turn (accepting without a comment) leaves the
  session idle as before, so the idle clock restarts at the resolution:
  `PR_SYNC_GRACE` from then.

The reconciler records the wait on the run as `inbox` (the open items, since
when) and the run reads `RUN_STATE_INPUT_REQUIRED`, as it does while a session
shows a pending ask. The run view shows it as "waiting on the inbox".

## A person steps in: the paused run

A person who can edit a run's sessions can message and interrupt them in
Omnigent. When they do, the reconciler must not retry, restart or move on as
if the agent had finished. So the run **pauses**.

On hosted Omnigent, sessions can only be shared read-only
([Who may act](#what-omnigent-offers)), so operators can't step into a
session there, and the detection below doesn't fire for them. `PauseRun` from
the control room is how an operator pauses a run. The detection stays, for
servers that allow edit shares and for the owner's own sessions.

### Detecting it

For each followed session and its descendants:

| Signal | How it's seen |
|---|---|
| a message | a user item or `session.input.consumed` with `user_authored: true` whose `created_by` isn't the author of the session's initial input, which is the factory's own identity. That needs no configuration. A parent's message to its child and a sub-agent's finished notice carry the factory's identity too, so they don't count. |
| an interrupt | `session.interrupted`, followed by `response.cancelled` (not `incomplete`) and a user item `[System: interrupted] …` without `user_authored`, whose `created_by` is who interrupted. That item is in the snapshot, so a dropped stream doesn't lose it. One whose `created_by` is the factory's identity is the factory's own. Since the factory's own interrupts weren't observed on hosted, `factory_interrupt_at` (no factory interrupt in the 60 s before it) stays as the guard. |
| an archive | a session the factory didn't archive that is archived. Owner-only today, so only the factory can do it, but it's checked in case hosted opens it up. |

A stop isn't on the list. A runner the factory didn't stop that goes away
(`runner_online` false with `include_liveness`) is an outage, not a person
stepping in ([below](#when-the-host-goes-offline)). Omnigent records nobody
for a `stop_session`, and a host that goes offline gives exactly the same
signal. The local baseline's runs (#384) found that on a laptop that slept.
Its run paused with "Someone stopped …" and stayed paused all night. When
Omnigent doesn't say who did something, the inbox and the run view name
nobody ("sess-1 was interrupted"), and never write "someone".

### The `paused` state

`RunState` gains `PAUSED`. `Run` gains `pause`: the signal (`message`,
`interrupt`, `archive` or `operator`; `stop` only on older records), the actor when it's known, the
session, when, and a short detail. A new attention kind, `intervention`, carries
the same record.

```
QUEUED ─► WORKING ⇄ INPUT_REQUIRED
            │            │
            └──► PAUSED ◄┘   a person stepped in, or PauseRun
                   │
                   ├─► WORKING    ResumeRun, or resolve the intervention with resume
                   └─► CANCELED   CancelRun, or resolve with cancel
COMPLETED / FAILED / CANCELED ─► sessions archived
```

While a run is paused:

- it stays live, so nothing else is dispatched to its node, and it keeps its
  place in its environment;
- the reconciler keeps following its sessions, raising their asks and updating
  their status and cost;
- it doesn't call the executor, so the run neither stalls, retries nor advances;
- `drive`'s state rule leaves `PAUSED` alone.

When the run resumes, the executor reads the sessions as they are now. If the
person got the implementer to open its PR, review starts. If the holder's last
turn was cancelled, by the person's interrupt or by a declined ask, its runner
has no tools. So before the executor runs, the reconciler stops the holder and
sends it `An operator resumed the run; carry on with the task`, counted as a
follow-up. Only the factory can do that, because stopping a session is
owner-only. If the holder is idle with no PR after that turn, the usual stall
rule applies. Another intervention while the run is
paused updates the same item and doesn't raise a new one.

`PauseRun` lets an operator pause from the control room without touching a
session (signal `operator`). `PauseRun` never touches the sessions. `ResumeRun`
touches them only to restart a holder whose last turn was cancelled.

## When the host goes offline

A run's sessions run on a host. On the local factory that host is the
operator's laptop, and a laptop sleeps. While its host is offline, a session
has no runner, and its status is whatever it was when the host went away.
Nobody stepped in, so the run doesn't pause. It waits:

- A followed session that lost its runner (`runner_online` false) while it
  ran or waited, and that the factory didn't stop, is an outage. The run
  records it as `offline` (`HostOutage`): the session, its host,
  `host_online`, and since when.
- While `offline` is set, the executor isn't asked, as for a paused run. A
  session that reads idle or failed during the outage can't stall, retry or
  advance the run. The run's state stays what it was (`WORKING` or
  `INPUT_REQUIRED`). Its sessions are still followed and their asks raised,
  and it keeps its place.
- The node shows `HostOffline`, with reason `HostOffline` while the host is
  offline, or `RunnerOffline` while the host is online and only the runner
  is gone. The run view shows "Waiting: the host local is offline since …".
  Nothing goes to the inbox, however long the outage lasts: a laptop asleep
  overnight is normal.
- The outage ends when the runner is back. The record is cleared and the
  executor reads the sessions as they are now. A PR opened before the sleep
  goes on to review.
- A runner that is still gone `OUTAGE_GRACE` (2 minutes) after its host came
  back has died. The reconciler stops the session and sends it `The session's
  runner went away; carry on with the task`, counted as a follow-up. The
  message starts a new runner. A host that is still offline is only waited on.

### A model credential that fails while the host is away

On a laptop, the harness's model credential is renewed by the host (an
`auth_command` reading a token file), and it isn't renewed while the laptop
sleeps. A DarkWake (macOS's power nap) can resume a turn, which then calls the
model with the expired token and fails (#411). That's the host being away, not
the session failing, so it's no reason to spend an attempt.

- A followed session whose last turn failed with one of the harnesses' credential
  codes (`last_task_error.code`: Claude Code's `claude_sdk_auth_failed`,
  Codex's `codex_provider_auth_failed` and `codex_reauth_required`) holds the
  run. It's recorded as `offline` with `cause: credential`, the turn's `error`,
  and since when. As for an outage, the executor isn't asked, so the run neither
  stalls nor retries, and its state stays what it was.
- The factory retries the turn by sending the session `The model's credential
  failed while the host was away; it should be renewed now, so carry on with the
  task`, counted as a follow-up. It sends it as soon as the host reconnects.
  While the host stays online, it sends it after `CREDENTIAL_BACKOFF` (1 minute),
  doubling with each retry up to 15 minutes (`retries`, `retry_at`). It never
  retries while the host is offline. Sleeping again meanwhile keeps the hold.
- The hold lasts while the retried turn runs. A turn that ends any other way
  ends it: idle or waiting, the executor reads the session as usual, and
  another failure is the session failing, with the usual retry.
- The node shows `HostOffline` with reason `CredentialFailed`, and the run view
  shows "Waiting: the model's credential failed on the host local since …".
- Nothing goes to the inbox unless it persists. A retry that fails once the host
  has been online for `CREDENTIAL_GRACE` (10 minutes) raises one `stalled` item:
  "the model's credential keeps failing on the host …". DarkWakes are shorter,
  so a night's sleep raises nothing. The run stays held and keeps retrying, so
  renewing the credential (`codex login`, say) lets it carry on without a retry.
- To see the code, the reconciler reads a failed session's snapshot. The stream's
  failure event carries only the message.

## When a session's workgraph MCP dies

A session reaches the factory's tools through Omnigent's MCP client, one per
runner, connected to the factory's `/mcp` as `workgraph`. When that
connection fails while the session runs, say during a factory-server
restart, Omnigent (0.26) never reconnects it. Every later `workgraph__*`
call fails with `MCP server 'workgraph' has no live session`, for the rest of
the session's life (#410). `/mcp` keeps no sessions (#397), so a new
connection would work at once. Omnigent's fix, reconnecting on the next call,
is #425. Until it lands:

- The reconciler reads each followed session's tool calls, and its busy
  sub-agents' calls, from their histories. A call to a `workgraph__*` tool
  whose output has the client's error, or the runner's masked `Request failed
  on the runner; see the runner log …` that the agent sees in its place, is a
  dead client. A sub-agent's call counts for its root, whose runner it shares.
- Unless the run is paused, or waits for its runner anyway, the reconciler
  stops the step's session and sends it `The session lost its connection to
  the workgraph MCP server, and was restarted to get it back. Call the
  workgraph tools that failed again, then carry on with the task`, counted as
  a follow-up. The message starts a new runner with a new client. No attempt
  is spent.
- Omnigent applies a stop after it answers, so its interrupt can reach the
  new runner after the message has started its turn, and cancel it (#435).
  So the reconciler waits, for a few seconds (`stop_settle`), until the
  session's runner is gone before it sends the message. It records the
  restart's message on the session (`relaunch_message`) until the turn it
  starts has ended. If that turn ended cancelled, the reconciler sends the
  message again, once (`relaunch_resent`) and without a stop, since the new
  runner is up. It does this before the step's executor looks, so a review
  whose restarted turn was cancelled isn't taken as ended without a verdict.
  A runner that died is restarted the same way.
- Each restart records `mcp_restarts` and `mcp_restarted_at` on the session.
  Only a call that failed after that time counts, so a failure still in the
  history doesn't restart the session again.
- The masked error also hides a call's own failure, a bad argument, which a
  restart doesn't fix. So after `MCP_RESTARTS` (3) restarts, the reconciler
  raises one `stalled` item ("workgraph keeps failing in …") and leaves the
  session alone (`mcp_raised`).
- Live sessions aren't restarted when the server starts. A session whose
  client survived the restart (#410's session B) would lose its turn for
  nothing. A dead client shows itself on its first call.

## Accepted proposals

An agent's `propose` used to record only text, and accepting it changed
nothing (#266). Now:

- `propose` takes an optional **task draft**: title, repo, body and base
  branch. The `proposal` item's detail is `ProposalDetail{text, draft}`. Old
  items, whose detail is a `ReconcileNote`, read as the text alone.
- **Accepting a proposal with a draft adds the task.** The reconciler
  creates a Task node from the draft, or from the draft with the
  resolution's `content` over it (its `title`, `repo`, `body` and
  `base_branch` keys), under the proposer's parent and after the proposer's
  node: `blocked_by` it, and `discovered_from` it. The task is labelled
  `factory.proposal=<item>`, so a pass that fails halfway finds it instead of
  adding a second one, and the item's `added` names it. That moves the plan's
  revision, so the amendment policies assess it as usual. The default accepts
  a Task on one of the plan's repos, and the reconciler approves the revision
  and dispatches the task once the proposer is done. Accepting is the
  approval. A Task on a repo outside the plan still raises an `approval`.
- The new node and any comment go into the planner's next stage report, if
  the plan has a planner, through a `ProposalOutcome` annotated on the
  proposer's node. A declined proposal's comment goes there too.
- Accepting a proposal with no draft adds nothing. The item's `outcome` says
  so ("nothing to add"), as it says why when the graph refuses a draft.

## API changes

| Where | Change |
|---|---|
| `AskDetail` | `target_session_id`, `holder_session_id` (the old `session_id` reads as both), `mode`, `requested_schema`, `questions` (`AskQuestion{question, header, multi_select, options[{label, description}]}`), `content_preview`; `phase`, `turn`, `gone_at`, `superseded_ids`, `outcome` ([One ask, one item](#one-ask-one-item)) |
| `Attention.resolution` | `expired`: the factory closed an ask whose tool call ended, with nothing forwarded |
| `Attention`, `ResolveAttentionRequest` | `content` (`google.protobuf.Struct`) |
| `Resolution` | `RESUME`, `CANCEL`; `DROP` (a stalled run's node, [A canceled task](#a-canceled-task)) |
| `RunState` | `PAUSED` |
| `Run` | `offline` (`HostOutage`), while a session's runner is gone and the run waits for it; `pause` (`PauseInfo`); `retry_requested`, the reason `RetryRun` gave for a live run, until the reconciler has ended it and queued the next; `inbox` (`InboxWait`), the open asks and proposals it waits on; `last_error` (`DriveError`), the error driving it keeps failing with |
| `Condition` types | `Queued`, `Starting`, `WaitingOnInbox`, `HostOffline`; `Running` only once the run works |
| `AttentionKind` | `INTERVENTION`, with `PauseInfo` as its detail; `CLEANUP`, a kept worktree once its plan has ended ([Worktrees and branches](#worktrees-and-branches-on-a-connected-host)) |
| `OmnigentSession` | `children` (`SubSession`), `stopped`, `archived`, `cleanup` (`SessionCleanup`; a child's `deleted`), `factory_interrupt_at`; `items_cursor` (on `SubSession` too: how far the history has been read for a person stepping in, so a restart or a resume doesn't read it again) and `last_turn_cancelled` |
| `proposal` detail | `ProposalDetail{text, draft: TaskDraft, added, outcome}` |
| amendment `approval` detail | `AmendmentDetail{revision, reasons, outcome}`; `outcome` says why accepting couldn't approve |
| annotations | `ProposalOutcome{attention, accepted, added, comment}` |
| `factory.v1` | `PauseRun(run, reason)`, `ResumeRun(run)` |
| `OmnigentDriver` | `AskResolved` events (answered or withdrawn); `resolve_ask` sends content, `stop`, `archive`, `delete` (with `delete_branch`), `children`, and the human-authored items since a cursor; a snapshot's `host_id` and `host_online` |
| workgraph-mcp | `propose` takes `task` |

New enum values are appended, so older readers keep unknown values.

## Where the control room reads it

| View | Reads |
|---|---|
| Inbox | `ListAttention` for each root, since an item doesn't name its graph. Each item by kind: an ask's questions or schema as a form, a proposal's draft as an editable form, a pause's signal and actor. The actions are the resolutions above, each with a comment. |
| Run | `GetRun`: the stage, the state and `pause`, `last_error` and `inbox`, its steps with each session's status, cost, UI link and children, the PRs, and `ListPlaces` while it waits. Pause, resume, retry and cancel. |
| Submit | `ListRepos` and `ListEnvironments` for the form; `CreateNode` for the plan and its task, then `ResolvePlacements` on them for the review; `ApproveRevision` and `StartExecution` to start. |
| Live | `WatchGraph` for the run's root, which already carries changed runs and attention items. The inbox spans every root, so it refetches on a timer and on focus. |

## Seen on hosted

The shapes behind [What Omnigent offers](#what-omnigent-offers), from
factory-staging. Paths are under `/api/2.0/omnigent/v1`.

A push gate's ask, on the asking session's stream:

```json
{"type": "response.elicitation_request", "elicitation_id": "elicit_…",
 "method": "elicitation/create",
 "params": {"mode": "url", "phase": "tool_call", "policy_name": "factory_pushes",
   "message": "factory_pushes: factory-push publishes the branch's commits to GitHub; approve to proceed.",
   "requestedSchema": {}, "content_preview": "{\"command\": \"factory-push …\"}",
   "url": "/approve/{session}/elicit_…", "target_session_id": null}}
```

In the parent's snapshot, a sub-agent's ask is the same entry in
`pending_elicitations` with `target_session_id` and `url` naming the child.

Declining it with a comment:

```
POST /sessions/{target}/elicitations/{id}/resolve
{"action": "decline", "content": {"feedback": "…"}}      → 202 {"queued": false}
```

The stream then shows two `response.elicitation_resolved` (the first
`action: decline`, the second `action: null`), `response.cancelled`
(`incomplete_details: null`), and the tool's output, "Tool call denied by
user". The comment appears nowhere.

An `AskUserQuestion` ask:

```json
{"params": {"mode": "form", "phase": "pre_tool_use", "policy_name": "claude_sdk_permission",
   "message": "Claude wants to use **AskUserQuestion**", "requestedSchema": null,
   "ask_user_question": {"questions": [
     {"question": "Which color?", "header": "Color", "multiSelect": false,
      "options": [{"label": "Red", "description": "Red"}, {"label": "Blue", "description": "Blue"}]},
     {"question": "Which fruits?", "header": "Fruits", "multiSelect": true, "options": […]}]}}}
```

Accepted with `{"action": "accept", "content": {"Which color?": "Blue",
"Which fruits?": ["Apple", "Plum"]}}`, the tool returns `Your questions have been
answered: "Which color?"="Blue", "Which fruits?"="Apple, Plum". …`

An operator's interrupt from Omnigent's UI:

```
session.interrupted  {"data": {"requested_at": …, "response_id": null}}
response.cancelled   {"response": {"status": "cancelled", "incomplete_details": null}}
item function_call_output  "[Cancelled — tool execution was interrupted.]"
item message  {"role": "user", "content": [{"text": "[System: interrupted]\nThe user interrupted and abandoned their previous request …"}]}
              created_by: <the operator>   (no user_authored)
```

Stopping a session is an event, owner only:

```
POST /sessions/{id}/events  {"type": "stop_session", "data": {}}   → 202 {"queued": false}
```

`runner_online` turns false at once, and the host (`GET /hosts/{id}`) stays
`online` with `runners: []`. The next message starts a new runner on the same
host. After a suspend it first shows `session.sandbox_status` stages, each
`{"stage": …, "provider": "databricks-lakebox"}`.

Created by: the factory's messages, a parent's message to its child and the
`[System: sub-agent … finished (cancelled)]` notice are `message` items with
`data.user_authored: true` and `created_by` the tree's owner. On the factory's
sessions that is its App principal.

A session create with an empty workspace on a managed host (a task with no
repo, #278):

```
POST /sessions  {"host_type": "managed", "workspace": "", …}
→ 422 host_type 'managed' takes git repository URLs (optionally '#<branch>') as workspace(s): not a supported repository URL
```

Before, the reconciler took it for a transient failure and created again on
every pass (40 times in 4½ minutes), with the run `QUEUED` and nothing in the
inbox. Now a task can't be written or approved without a repo, and a lasting
4xx on create fails the run once with that message and raises a `stalled`
item.

## Work

1. **Session lifecycle**: stop, archive, children, `RetryRun` through the
   reconciler, the start-up sweep. It comes first because the sweep archives
   the sessions earlier runs left behind, on the first deploy that has it.
2. **Asks** (#264): routing, content, the comment message (after a stop),
   asks answered elsewhere, asks on finished runs.
3. **Paused runs**: detection, `PAUSED`, `intervention`, `PauseRun` and
   `ResumeRun`.
4. **Accepted proposals** (#266): the draft, and accepting it as an amendment.
5. **The control room** in factory-ui: inbox, run view and submitting a one-task
   plan, released for olai-sigint's Factory pages
   ([packages.md](packages.md#the-views)). Cancelling a stalled run or a review
   escalation calls `CancelRun` before resolving the item, since the
   reconciler acts on `cancel` only for an intervention.

1–3 build on each other and land as one stack. 4 and 5 are their own PRs, and
5 follows the rest.

Hosted's own gaps go to Omnigent: a cancelled turn's runner loses its tools
([#273](https://github.com/open-lakehouse/luminescent-lakehouse/issues/273)),
a tool call can't outlast the 300 s proxy timeout
([#274](https://github.com/open-lakehouse/luminescent-lakehouse/issues/274)),
and a policy ask is raised again under a new id on every reconnect, long
after its tool call ended
([#391](https://github.com/open-lakehouse/luminescent-lakehouse/issues/391)).
