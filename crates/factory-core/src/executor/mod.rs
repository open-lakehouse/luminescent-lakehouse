//! Executors: what a run does next.
//!
//! An executor is a pure state machine. Given the node, its run and what's
//! been observed ([`Observations`]), it returns the next [`Action`]s, and the
//! reconciler applies them through the `OmnigentDriver` and records the
//! result. No LLM makes a scheduling decision.
//!
//! The reference executors, which the built-in extension registers:
//!
//! - [`task::TaskExecutor`] (`task.v1`): implementing → in_review → fixing
//!   (up to K rounds) → awaiting_merge, which raises a `merge` item.
//! - [`gate::GateExecutor`] (`gate.v1`): no session; asks the condition's
//!   evaluator until the gate opens.
//! - [`plan::PlanExecutor`] (`plan.v1`): a planner session that submits the
//!   plan, gets a returned plan's notes and submits again; then, while the
//!   plan executes, the finished task stages reported back to it
//!   ([`report`]).
//!
//! Stalls are shared: a session that fails, goes missing, or goes idle
//! without what its stage needs retries the run once (a new attempt), and
//! the second time fails it and raises a `stalled` attention item.

use std::collections::BTreeMap;

use buffa::{Message, MessageName};
use buffa_types::google::protobuf::Any;
use chrono::{DateTime, Duration, Utc};
use factory_proto::workgraph::v1 as wg;

use crate::driver::SessionStatus;
use crate::extension::Extensions;
use crate::registry::Registry;

pub mod gate;
pub mod plan;
pub mod report;
pub mod task;

/// The stages the reference executors set (`Run.stage`).
pub mod stage {
    pub const IMPLEMENTING: &str = "implementing";
    pub const IN_REVIEW: &str = "in_review";
    pub const FIXING: &str = "fixing";
    pub const AWAITING_MERGE: &str = "awaiting_merge";
    /// Every PR merged, and the run completed: what `awaiting_merge` (or
    /// `escalated`) becomes once the reconciler applies the completion.
    pub const MERGED: &str = "merged";
    /// K review rounds without a pass: a person takes over.
    pub const ESCALATED: &str = "escalated";
    pub const AWAITING_GATE: &str = "awaiting_gate";
    pub const PLANNING: &str = "planning";
    /// The plan is approved: its planner session hears about finished task
    /// stages.
    pub const FOLLOWING: &str = "following";
}

/// The step names the reference executors use (`Step.name`).
pub mod step {
    pub const IMPLEMENT: &str = "implement";
    pub const REVIEW: &str = "review";
    pub const PLAN: &str = "plan";
    pub const GATE: &str = "gate";
}

/// The roles a session is started in, as placement names them.
pub mod role {
    pub const EXECUTOR: &str = "executor";
    pub const REVIEWER: &str = "reviewer";
    pub const PLANNER: &str = "planner";
}

/// How long an idle implementing session may go without a detected PR
/// before Omnigent's sync is given up on.
pub const PR_SYNC_GRACE: Duration = Duration::minutes(10);

/// How long a stage report may go without starting a turn in an idle
/// planner session before it's taken as lost and sent again.
pub const REPORT_GRACE: Duration = Duration::minutes(2);

/// One step's session, as last seen.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionView {
    pub status: SessionStatus,
    /// The turns started so far.
    pub turns: u32,
    /// Omnigent no longer has it.
    pub missing: bool,
    pub error: String,
    pub cost_usd: f64,
    /// Whether Omnigent has synced the session's PRs from the forge.
    pub prs_synced: bool,
    /// When it was first seen idle after its last turn.
    pub idle_since: Option<DateTime<Utc>>,
    /// Its sub-agents' statuses as read from Omnigent this pass, by session
    /// id: they win over the step's recorded ones ([`sub_agents_busy_now`]).
    /// Empty when they weren't read.
    pub sub_agents: BTreeMap<String, SessionStatus>,
}

impl SessionView {
    /// Whether the session is idle after a turn that started after its
    /// first `before` ([`turns_before`]).
    pub fn done(&self, before: u32) -> bool {
        self.status == SessionStatus::Idle && self.turns > before
    }

    pub fn failed(&self) -> bool {
        self.missing || self.status == SessionStatus::Failed
    }
}

/// What the reconciler has observed for a run.
#[derive(Debug, Clone, PartialEq)]
pub struct Observations {
    pub now: DateTime<Utc>,
    /// The sessions of the run's session steps, by step index.
    pub sessions: BTreeMap<u32, SessionView>,
    /// Review verdicts on the node, oldest first.
    pub verdicts: Vec<wg::ReviewVerdict>,
    /// The node's attention items, resolved or not.
    pub attention: Vec<wg::Attention>,
    /// The run's asks and proposals, on any node, resolved or not: what its
    /// sessions (and their sub-agents) wait on a person for ([`held`]).
    pub inbox: Vec<wg::Attention>,
    /// For a plan root: the `Learning` and `ReviewVerdict` annotations of
    /// every node of its graph, oldest first. For a Task: its own
    /// `Learning`s, oldest first, which its prompts quote. Empty for other
    /// nodes.
    pub annotations: Vec<wg::Annotation>,
    /// The lifecycle of the run's plan ([`crate::lifecycle`]): what a
    /// planning run submits, waits on and is returned with.
    pub plan: wg::PlanState,
    /// The run's open PRs a code host handles whose head commit it hasn't
    /// reported yet: a review started now would record no head (#434).
    pub heads_pending: Vec<String>,
}

impl Observations {
    pub fn at(now: DateTime<Utc>) -> Self {
        Self {
            now,
            sessions: BTreeMap::new(),
            verdicts: Vec::new(),
            attention: Vec::new(),
            inbox: Vec::new(),
            annotations: Vec::new(),
            plan: wg::PlanState::default(),
            heads_pending: Vec::new(),
        }
    }
}

/// What an executor sees.
pub struct ExecContext<'a> {
    pub graph: &'a wg::Graph,
    /// Every run of the graph.
    pub runs: &'a [wg::Run],
    pub node: &'a wg::Node,
    pub run: &'a wg::Run,
    pub seen: &'a Observations,
    pub extensions: &'a Extensions,
    pub registry: &'a Registry,
}

impl ExecContext<'_> {
    /// The node's payload as `M`, or its default.
    pub fn payload<M: Message + MessageName + Default>(&self) -> M {
        payload(self.node)
    }
}

/// What the reconciler does next for a run.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Start a session as a new step named `step`, placed for `role` with
    /// `profile`, and sent `prompt`.
    StartSession {
        step: String,
        role: String,
        profile: String,
        prompt: String,
    },
    /// Send a message into a step's session (a follow-up turn).
    SendMessage {
        step: u32,
        text: String,
    },
    SetStep {
        step: u32,
        state: wg::StepState,
    },
    /// Stop a step's session: its runner ends and its transcript stays, and
    /// a later [`Action::SendMessage`] starts it again. For a session
    /// nothing waits on (a reviewer past its verdict, an implementer whose
    /// PRs await their merge), so it gives up its sandbox.
    StopSession {
        step: u32,
    },
    /// Record what a gate step waits on (its one `GateWait` step).
    Wait {
        observed: String,
    },
    SetStage(String),
    RaiseAttention {
        kind: wg::AttentionKind,
        summary: String,
        step: Option<u32>,
    },
    /// Resolve the run's open attention items of `kind` with `resolution`,
    /// as applied and with nobody named: the cause is gone (a merge item
    /// once its PRs are merged). A run that ends resolves the kinds that
    /// [`closes_with_run`] names anyway.
    ResolveAttention {
        kind: wg::AttentionKind,
        resolution: String,
    },
    /// Submit the run's plan for approval at its current revision, with
    /// `note` for the reviewer ([`Factory::submit_plan`](crate::Factory::submit_plan)).
    SubmitPlan {
        note: String,
    },
    /// The run is complete; with `node_done`, so is its node.
    Complete {
        node_done: bool,
    },
    Fail {
        reason: String,
    },
    /// Fail this attempt and start the next.
    Retry {
        reason: String,
    },
    /// Replace the run's `executor_state`. The reconciler records the run
    /// at once, before it applies the actions that follow, so state that
    /// says what's about to be sent is never lost behind the send.
    SetState(Any),
}

/// A node's payload as `M`, or its default.
pub fn payload<M: Message + MessageName + Default>(node: &wg::Node) -> M {
    node.spec
        .as_option()
        .and_then(|s| s.payload.as_option())
        .filter(|a| a.type_url == M::TYPE_URL)
        .and_then(|a| a.unpack_unchecked::<M>().ok())
        .unwrap_or_default()
}

pub fn phase(node: &wg::Node) -> wg::Phase {
    node.status
        .as_option()
        .and_then(|s| s.phase.as_known())
        .unwrap_or(wg::Phase::PHASE_UNSPECIFIED)
}

/// The latest run of `node`: the highest attempt.
pub fn latest_run<'a>(runs: &'a [wg::Run], node: &str) -> Option<&'a wg::Run> {
    runs.iter()
        .filter(|r| r.node == node)
        .max_by_key(|r| r.attempt)
}

/// A run's `executor_state` as `M`, or its default.
pub fn executor_state<M: Message + MessageName + Default>(run: &wg::Run) -> M {
    run.executor_state
        .as_option()
        .filter(|a| a.type_url == M::TYPE_URL)
        .and_then(|a| a.unpack_unchecked::<M>().ok())
        .unwrap_or_default()
}

/// A run's PRs, in its artifacts' order.
pub fn pull_requests(run: &wg::Run) -> Vec<&wg::PullRequest> {
    run.artifacts
        .iter()
        .filter_map(|a| match &a.artifact {
            Some(wg::artifact::Artifact::PullRequest(pr)) => Some(pr.as_ref()),
            _ => None,
        })
        .collect()
}

/// The last step of `run` named `name`.
pub fn last_step<'a>(run: &'a wg::Run, name: &str) -> Option<&'a wg::Step> {
    run.steps.iter().rev().find(|s| s.name == name)
}

/// A session step's payload.
pub fn session_of(step: &wg::Step) -> Option<wg::OmnigentSession> {
    step.payload
        .as_option()
        .filter(|a| a.type_url == wg::OmnigentSession::TYPE_URL)
        .and_then(|a| a.unpack_unchecked().ok())
}

/// How many follow-up messages a session step has been sent.
pub fn follow_ups(step: &wg::Step) -> u32 {
    session_of(step).map_or(0, |s| s.follow_ups)
}

/// The turns before the one the step's session has to finish: those it had
/// when its last follow-up was sent, so the follow-up's is a later one. An
/// orchestrator also takes turns of its own (a sub-agent's "finished" notice
/// wakes it), which a count of the follow-ups doesn't see (#434). A step
/// recorded before the factory kept that count counts its follow-ups.
pub fn turns_before(step: &wg::Step) -> u32 {
    session_of(step).map_or(0, |s| s.follow_ups.max(s.turns_at_follow_up))
}

fn busy(status: &SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Launching | SessionStatus::Running | SessionStatus::Waiting
    )
}

/// Whether one of the step's sub-agents is busy (launching, running or
/// waiting), as last recorded. An archived one isn't, whatever it last said.
pub fn sub_agents_busy(step: &wg::Step) -> bool {
    session_of(step).is_some_and(|s| {
        s.children
            .iter()
            .any(|c| !c.archived && busy(&SessionStatus::parse(&c.status)))
    })
}

/// [`sub_agents_busy`], with the statuses `holder` read this pass winning
/// over the recorded ones: the recording can lag Omnigent (#434). A
/// sub-agent read but not recorded yet counts too; an archived one never.
pub fn sub_agents_busy_now(step: &wg::Step, holder: &SessionView) -> bool {
    let children = session_of(step).map(|s| s.children).unwrap_or_default();
    let recorded = children.iter().filter(|c| !c.archived).any(|c| {
        holder
            .sub_agents
            .get(&c.session_id)
            .map_or_else(|| busy(&SessionStatus::parse(&c.status)), busy)
    });
    let new = holder
        .sub_agents
        .iter()
        .filter(|(id, _)| !children.iter().any(|c| &c.session_id == *id))
        .any(|(_, status)| busy(status));
    recorded || new
}

/// Whether the step's session tree is busy: its own session runs or waits,
/// or one of its sub-agents does. The tree is what the stop and archive
/// rules follow: an orchestrating session ends its turn while its
/// sub-agents work.
pub fn tree_busy(step: &wg::Step, holder: &SessionView) -> bool {
    matches!(
        holder.status,
        SessionStatus::Running | SessionStatus::Waiting
    ) || sub_agents_busy_now(step, holder)
}

/// When the step's session tree went quiet: the latest of its own session's
/// and its sub-agents' `idle_since`.
pub fn tree_idle_since(step: &wg::Step, holder: &SessionView) -> Option<DateTime<Utc>> {
    let children: Vec<DateTime<Utc>> = session_of(step)
        .map(|s| s.children)
        .unwrap_or_default()
        .iter()
        .filter_map(|c| c.idle_since.as_option())
        .filter_map(|t| DateTime::<Utc>::from_timestamp(t.seconds, 0))
        .collect();
    holder.idle_since.into_iter().chain(children).max()
}

/// A profile name, or the registry's default for `role`.
pub fn profile_or_default(name: &str, role: &str, registry: &Registry) -> String {
    if !name.is_empty() {
        return name.to_owned();
    }
    let d = registry.defaults();
    match role {
        role::EXECUTOR => d.executor.clone(),
        role::REVIEWER => d.reviewer.clone(),
        role::PLANNER => d.planner.clone(),
        _ => String::new(),
    }
}

/// The actions for a stalled run: retry once, then fail with attention.
pub fn stall(run: &wg::Run, max_attempts: u32, reason: impl Into<String>) -> Vec<Action> {
    let reason = reason.into();
    if run.attempt < max_attempts {
        vec![Action::Retry { reason }]
    } else {
        vec![
            Action::Fail {
                reason: reason.clone(),
            },
            Action::RaiseAttention {
                kind: wg::AttentionKind::ATTENTION_KIND_STALLED,
                summary: format!("stalled after {} attempts: {reason}", run.attempt),
                step: None,
            },
        ]
    }
}

/// Whether an inbox item is one a run's session waits on: an ask, or a
/// proposal. A proposal names its run (the `run` that `propose` is given,
/// or the proposing session's grant's), and it holds every session of the
/// run, whatever step it records.
pub fn waits_on(item: &wg::Attention) -> bool {
    matches!(
        item.kind.as_known(),
        Some(wg::AttentionKind::ATTENTION_KIND_ASK | wg::AttentionKind::ATTENTION_KIND_PROPOSAL)
    )
}

/// The run's inbox items nobody has resolved yet, oldest first.
pub fn open_inbox<'a>(seen: &'a Observations, run: &wg::Run) -> Vec<&'a wg::Attention> {
    seen.inbox
        .iter()
        .filter(|a| a.run == run.r#ref && waits_on(a) && !a.resolved)
        .collect()
}

/// Whether `session` waits on the inbox rather than being idle: the run
/// has an open ask or proposal, or one was resolved and the session hasn't
/// gone idle since. A resolution that starts no turn (an accept without a
/// comment) leaves the session as idle as it was, so it gets
/// [`PR_SYNC_GRACE`] from the resolution to act on it.
pub fn held(seen: &Observations, run: &wg::Run, session: &SessionView) -> bool {
    if !open_inbox(seen, run).is_empty() {
        return true;
    }
    let last_resolved = seen
        .inbox
        .iter()
        .filter(|a| a.run == run.r#ref && waits_on(a) && a.resolved)
        .filter_map(|a| a.resolved_at.as_option())
        .filter_map(|t| DateTime::<Utc>::from_timestamp(t.seconds, 0))
        .max();
    match last_resolved {
        Some(at) => {
            let idle_since_then = session.idle_since.is_some_and(|i| i > at);
            !idle_since_then && seen.now - at < PR_SYNC_GRACE
        }
        None => false,
    }
}

/// Whether an item of `kind` only means something while its run is live,
/// so it resolves itself when the run ends (`merged` when it completed,
/// `dismiss` otherwise): an ask or an intervention has nobody left to act
/// on it, and a gate, merge or review escalation nothing left to wait on.
pub fn closes_with_run(kind: Option<wg::AttentionKind>) -> bool {
    use wg::AttentionKind as K;
    matches!(
        kind,
        Some(
            K::ATTENTION_KIND_ASK
                | K::ATTENTION_KIND_INTERVENTION
                | K::ATTENTION_KIND_GATE
                | K::ATTENTION_KIND_MERGE
                | K::ATTENTION_KIND_REVIEW_ESCALATION
        )
    )
}

/// The resolution a run's own item gets when the run ends.
pub fn closing_resolution(run: &wg::Run) -> &'static str {
    if run.state.as_known() == Some(wg::RunState::RUN_STATE_COMPLETED) {
        resolution::MERGED
    } else {
        resolution::DISMISS
    }
}

/// Resolutions the reference executors and the reconciler record
/// (`Attention.resolution`).
pub mod resolution {
    pub const DISMISS: &str = "dismiss";
    /// The run completed: its PRs are merged.
    pub const MERGED: &str = "merged";
    /// A person takes a review escalation's PRs over.
    pub const TAKE_OVER: &str = "take_over";
}

/// Whether the run has an unresolved attention item of `kind`.
pub fn has_open(seen: &Observations, run: &wg::Run, kind: wg::AttentionKind) -> bool {
    seen.attention
        .iter()
        .any(|a| a.run == run.r#ref && !a.resolved && a.kind.as_known() == Some(kind))
}

#[cfg(test)]
pub(crate) mod testkit {
    //! Building runs and observations for the executors' table tests.

    use super::*;
    use crate::payload::pack;

    pub fn session_step(index: u32, name: &str, follow_ups: u32) -> wg::Step {
        wg::Step {
            index,
            kind: wg::StepKind::STEP_KIND_SESSION.into(),
            state: wg::StepState::STEP_STATE_ACTIVE.into(),
            name: name.into(),
            payload: pack(&wg::OmnigentSession {
                session_id: format!("sess-{index}"),
                follow_ups,
                ..Default::default()
            })
            .into(),
            ..Default::default()
        }
    }

    /// `step` whose last follow-up was sent when its session had `turns`.
    pub fn with_turns_at(mut step: wg::Step, turns: u32) -> wg::Step {
        let mut s = session_of(&step).unwrap_or_default();
        s.turns_at_follow_up = turns;
        step.payload = pack(&s).into();
        step
    }

    /// `step` with a sub-agent `id` last seen `status`.
    pub fn with_child(mut step: wg::Step, id: &str, status: &str, archived: bool) -> wg::Step {
        let mut s = session_of(&step).unwrap_or_default();
        s.children.push(wg::SubSession {
            session_id: id.into(),
            parent_session_id: s.session_id.clone(),
            name: "implementer".into(),
            status: status.into(),
            archived,
            ..Default::default()
        });
        step.payload = pack(&s).into();
        step
    }

    /// A PR at head commit `sha`.
    pub fn pr_at(url: &str, state: &str, sha: &str) -> wg::Artifact {
        let mut a = pr(url, state);
        if let Some(wg::artifact::Artifact::PullRequest(p)) = &mut a.artifact {
            p.head_sha = sha.into();
            p.head = format!("feat/{url}");
        }
        a
    }

    pub fn pr(url: &str, state: &str) -> wg::Artifact {
        wg::Artifact {
            artifact: Some(wg::artifact::Artifact::PullRequest(Box::new(
                wg::PullRequest {
                    url: url.into(),
                    state: state.into(),
                    ..Default::default()
                },
            ))),
            ..Default::default()
        }
    }

    pub fn run(attempt: u32, stage: &str, steps: Vec<wg::Step>, prs: &[(&str, &str)]) -> wg::Run {
        wg::Run {
            r#ref: "run".into(),
            node: "n".into(),
            attempt,
            state: wg::RunState::RUN_STATE_WORKING.into(),
            stage: stage.into(),
            steps,
            artifacts: prs.iter().map(|(u, s)| pr(u, s)).collect(),
            ..Default::default()
        }
    }

    pub fn view(status: SessionStatus, turns: u32) -> SessionView {
        SessionView {
            status,
            turns,
            prs_synced: true,
            ..Default::default()
        }
    }

    pub fn node<M: Message + MessageName>(kind: &str, payload: &M) -> wg::Node {
        wg::Node {
            r#ref: "n".into(),
            kind: kind.into(),
            spec: wg::NodeSpec {
                title: "Build it".into(),
                body: "The body.".into(),
                payload: pack(payload).into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
    }
}
