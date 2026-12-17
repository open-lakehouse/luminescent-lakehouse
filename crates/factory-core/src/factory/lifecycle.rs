//! A plan's lifecycle (docs/factory/architecture.md §1): one
//! [`wg::PlanState`] per root, written only by its transitions.
//!
//! ```text
//!   DRAFT ── submit ──► SUBMITTED ── approve ──► EXECUTING ──► DONE
//!     ▲                  │    │
//!     └── a write ───────┘    └── return ──► RETURNED ── a write ──► DRAFT
//!
//!   any phase ── abandon ──► ABANDONED
//! ```
//!
//! - [`Factory::submit_plan`] records the revision submitted and raises the
//!   one `approval` item that names it.
//! - A content write to a submitted plan reopens it: back to DRAFT, its
//!   approval item resolved as `withdrawn`. So what's approved is always what
//!   was submitted. A write to a returned plan moves it to DRAFT too.
//! - [`Factory::approve_plan`] approves the submitted revision and records
//!   its execution (where each session runs) in one call. It changes nothing
//!   when it refuses.
//! - [`Factory::return_plan`] sends it back with notes: a `ReconcileNote` on
//!   the root, and the approval item declined with them. A planning run
//!   (`plan.v1`) forwards them to its planner and submits again.
//! - [`Factory::abandon_plan`] cancels its live runs and withdraws its open
//!   approvals.
//! - [`Factory::finish_plan`] marks an executing plan done once every node
//!   is done or dropped (the reconciler's job).
//!
//! A root without a record (one from before the lifecycle) reads as
//! [derived](Factory::plan_state) from its execution and approvals, and gets
//! its record the first time a transition touches it.

use buffa_types::google::protobuf::Timestamp;
use factory_proto::workgraph::v1 as wg;
use serde::{Deserialize, Serialize};

use super::{Factory, phase_of};
use crate::backend::Provenance;
use crate::schema::{PLAN as PLAN_KIND, RECONCILE_NOTE};
use crate::{Error, Result};

/// The event kind an execution is recorded as.
pub const EXECUTE: &str = "execute";
/// The event kind of a lifecycle transition (its detail: the new phase).
pub const PLAN: &str = "plan";
/// The resolution of an approval item whose plan changed before anyone
/// decided it.
pub const WITHDRAWN: &str = "withdrawn";

/// What starting an execution recorded: an approved revision and where to
/// place it. The latest one is the graph's execution.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Execution {
    pub revision: String,
    /// The `PlacementChoice` as proto-JSON.
    #[serde(default)]
    pub choice: serde_json::Value,
}

impl Execution {
    pub fn choice(&self) -> wg::PlacementChoice {
        serde_json::from_value(self.choice.clone()).unwrap_or_default()
    }
}

/// Record that the graph under `root` executes `revision` with `choice`.
pub async fn start_execution(
    factory: &Factory,
    root: &str,
    revision: &str,
    choice: &wg::PlacementChoice,
    provenance: &Provenance,
) -> Result<()> {
    let execution = Execution {
        revision: revision.into(),
        choice: serde_json::to_value(choice)?,
    };
    factory
        .append_event(
            root,
            root,
            EXECUTE,
            serde_json::to_string(&execution)?,
            provenance,
        )
        .await
}

/// The graph's execution, if it has one.
pub async fn execution(factory: &Factory, root: &str) -> Result<Option<Execution>> {
    Ok(factory
        .events(root)
        .await?
        .into_iter()
        .rev()
        .find(|e| e.kind == EXECUTE)
        .and_then(|e| serde_json::from_str(&e.detail).ok()))
}

/// The phase of `state`.
pub fn phase(state: &wg::PlanState) -> wg::PlanPhase {
    state
        .phase
        .as_known()
        .unwrap_or(wg::PlanPhase::PLAN_PHASE_UNSPECIFIED)
}

/// A phase's name, as events and messages say it (`submitted`).
pub fn phase_name(phase: wg::PlanPhase) -> &'static str {
    match phase {
        wg::PlanPhase::PLAN_PHASE_UNSPECIFIED | wg::PlanPhase::PLAN_PHASE_DRAFT => "draft",
        wg::PlanPhase::PLAN_PHASE_SUBMITTED => "submitted",
        wg::PlanPhase::PLAN_PHASE_RETURNED => "returned",
        wg::PlanPhase::PLAN_PHASE_EXECUTING => "executing",
        wg::PlanPhase::PLAN_PHASE_DONE => "done",
        wg::PlanPhase::PLAN_PHASE_ABANDONED => "abandoned",
    }
}

/// Whether `item` asks for the approval of a submitted plan (on its root,
/// without an amendment's detail), not of an amendment.
pub fn is_submission(item: &wg::Attention, root: &str) -> bool {
    item.node == root
        && item.kind.as_known() == Some(wg::AttentionKind::ATTENTION_KIND_APPROVAL)
        && item
            .detail
            .as_option()
            .is_none_or(|d| d.type_url != wg::AmendmentDetail::TYPE_URL)
}

/// Whether every node but the root is done or dropped (and there is one).
fn finished(graph: &wg::Graph, root: &str) -> bool {
    let mut nodes = graph.nodes.iter().filter(|n| n.r#ref != root).peekable();
    nodes.peek().is_some()
        && nodes.all(|n| {
            matches!(
                phase_of(n),
                wg::Phase::PHASE_DONE | wg::Phase::PHASE_DROPPED
            )
        })
}

fn live(run: &wg::Run) -> bool {
    matches!(
        run.state.as_known(),
        Some(
            wg::RunState::RUN_STATE_QUEUED
                | wg::RunState::RUN_STATE_WORKING
                | wg::RunState::RUN_STATE_INPUT_REQUIRED
                | wg::RunState::RUN_STATE_PAUSED
        )
    )
}

/// What [`Factory::create_plan`] makes.
#[derive(Debug, Clone, Default)]
pub struct NewPlan {
    /// Markdown: what the plan should achieve.
    pub goal: String,
    /// Empty for the goal's first line.
    pub title: String,
    /// Registry slugs (`owner/name`). A planning run may start without
    /// any; `CreatePlan` and `create_plan` ask for one.
    pub repos: Vec<String>,
    /// The spend cap; 0 for none.
    pub budget_usd: f64,
    /// Empty for the default workflow.
    pub workflow: String,
    /// The profile a planning run uses; empty for the default.
    pub planner_profile: String,
}

/// A plan's title from its goal: the first line, without a heading's `#`s.
pub fn default_title(goal: &str) -> String {
    goal.lines()
        .next()
        .unwrap_or(goal)
        .trim_start_matches('#')
        .trim()
        .to_owned()
}

fn precondition_phase(state: &wg::PlanState, wants: &str) -> Error {
    Error::precondition(format!(
        "the plan {} is {}, not {wants}",
        state.root,
        phase_name(phase(state))
    ))
}

impl Factory {
    /// The plan's lifecycle: its record, or for a root without one, what its
    /// execution and approvals say:
    ///
    /// | Today | Reads as |
    /// |---|---|
    /// | an execution | EXECUTING (DONE once every node is done or dropped) |
    /// | an open (or decided, unapplied) approval on the root without an amendment's detail | SUBMITTED at the current revision |
    /// | an approved revision that's still the current one, no execution | SUBMITTED at that revision |
    /// | anything else | DRAFT |
    pub async fn plan_state(&self, root: &str) -> Result<wg::PlanState> {
        if let Some(state) = self.backend.plan_state(root).await? {
            return Ok(state);
        }
        let graph = self.backend.graph(root).await?;
        let mut state = wg::PlanState {
            root: root.into(),
            phase: wg::PlanPhase::PLAN_PHASE_DRAFT.into(),
            ..Default::default()
        };
        if let Some(exec) = execution(self, root).await? {
            state.approved_revision = exec.revision;
            state.phase = if finished(&graph, root) {
                wg::PlanPhase::PLAN_PHASE_DONE
            } else {
                wg::PlanPhase::PLAN_PHASE_EXECUTING
            }
            .into();
            return Ok(state);
        }
        let open = self
            .backend
            .attention(root)
            .await?
            .into_iter()
            // Open, or decided in the inbox and not yet applied: the
            // reconciler applies the decision to the submitted plan.
            .find(|a| !(a.resolved && a.applied) && is_submission(a, root));
        if let Some(item) = open {
            state.phase = wg::PlanPhase::PLAN_PHASE_SUBMITTED.into();
            state.submitted_revision = self.hash(&graph)?.subtree_hash;
            state.approval = item.r#ref;
        } else if let Some(approved) = self.backend.approved(root).await?
            && approved == self.hash(&graph)?.subtree_hash
        {
            // Approved as it is, never started: ApprovePlan starts it. One
            // that changed since its approval is a draft again.
            state.phase = wg::PlanPhase::PLAN_PHASE_SUBMITTED.into();
            state.submitted_revision = approved;
        }
        Ok(state)
    }

    /// Record `state`, as a transition by `provenance`, and tell watchers.
    async fn transition(
        &self,
        mut state: wg::PlanState,
        revision: &str,
        provenance: &Provenance,
    ) -> Result<wg::PlanState> {
        state.changed_by = provenance.to_proto().into();
        state.changed_at = Timestamp::now().into();
        self.backend.put_plan_state(&state).await?;
        self.event(
            &state.root,
            &state.root,
            PLAN,
            phase_name(phase(&state)).into(),
            provenance,
        )
        .await?;
        tracing::info!(root = %state.root, phase = phase_name(phase(&state)), "plan");
        self.publish_plan(&state.root, revision, &state).await;
        Ok(state)
    }

    /// Resolve an open item as the transition decides (`withdrawn`, `accept`,
    /// `decline`), applied: nothing is left for the reconciler.
    async fn settle(
        &self,
        root: &str,
        item_ref: &str,
        resolution: &str,
        comment: &str,
        provenance: &Provenance,
    ) -> Result<()> {
        let Some(mut item) = self
            .backend
            .attention(root)
            .await?
            .into_iter()
            .find(|a| a.r#ref == item_ref)
        else {
            return Ok(());
        };
        if !item.resolved {
            item.resolved = true;
            item.resolution = resolution.into();
            item.comment = comment.into();
            item.resolved_by = provenance.actor.clone();
            item.resolved_at = Timestamp::now().into();
        }
        item.applied = true;
        self.put_attention_unlocked(root, &item, provenance).await
    }

    /// The root of `root`'s graph, refusing a ref that isn't one.
    async fn plan_root(&self, root: &str) -> Result<()> {
        if self.backend.root_of(root).await? != root {
            return Err(Error::invalid(format!("{root} isn't a plan's root")));
        }
        Ok(())
    }

    /// Make a draft plan: a root owned by `provenance`'s actor, with its
    /// DRAFT record written, and no planning run. Its repos are registry
    /// slugs; its workflow, when named, must be a known one.
    pub async fn create_plan(
        &self,
        new: NewPlan,
        provenance: &Provenance,
    ) -> Result<(wg::Node, wg::PlanState)> {
        let goal = new.goal.trim();
        if goal.is_empty() {
            return Err(Error::invalid("a plan needs a goal"));
        }
        let repos = new
            .repos
            .iter()
            .map(|slug| {
                self.registry()
                    .repo(slug)
                    .cloned()
                    .ok_or_else(|| Error::invalid(format!("repo {slug} isn't in the registry")))
            })
            .collect::<Result<Vec<_>>>()?;
        if !new.budget_usd.is_finite() || new.budget_usd < 0.0 {
            return Err(Error::invalid("budget_usd must be 0 (none) or more"));
        }
        crate::builtin::check_workflow(&new.workflow)?;
        let title = match new.title.trim() {
            "" => default_title(goal),
            t => t.to_owned(),
        };
        let plan = wg::Plan {
            goal: goal.into(),
            repos,
            planner_profile: new.planner_profile,
            budget_usd: new.budget_usd,
            workflow: new.workflow,
            ..Default::default()
        };
        let _w = self.writes.lock().await;
        let root = self
            .create_node_unlocked(
                None,
                PLAN_KIND,
                crate::payload::spec(&title, goal, &plan),
                Default::default(),
                provenance,
            )
            .await?;
        let revision = self.record(&root.r#ref, provenance).await?;
        let state = wg::PlanState {
            root: root.r#ref.clone(),
            phase: wg::PlanPhase::PLAN_PHASE_DRAFT.into(),
            ..Default::default()
        };
        let state = self.transition(state, &revision, provenance).await?;
        Ok((root, state))
    }

    /// Hand the plan in for approval at its current revision, with `note`
    /// for the reviewer: SUBMITTED, with one open `approval` item that names
    /// the revision (attributed to `provenance`'s run, if any). A plan
    /// submitted again at the same revision keeps its item.
    pub async fn submit_plan(
        &self,
        root: &str,
        note: &str,
        provenance: &Provenance,
    ) -> Result<(wg::PlanState, wg::Attention)> {
        let _w = self.writes.lock().await;
        self.plan_root(root).await?;
        let mut state = self.plan_state(root).await?;
        let revision = self.record(root, provenance).await?;
        match phase(&state) {
            wg::PlanPhase::PLAN_PHASE_SUBMITTED => {
                let open = self
                    .backend
                    .attention(root)
                    .await?
                    .into_iter()
                    .find(|a| a.r#ref == state.approval && !a.resolved);
                match open {
                    Some(item) if state.submitted_revision == revision => {
                        return Ok((state, item));
                    }
                    Some(item) => {
                        self.settle(root, &item.r#ref, WITHDRAWN, "", provenance)
                            .await?;
                    }
                    None => {}
                }
            }
            wg::PlanPhase::PLAN_PHASE_UNSPECIFIED
            | wg::PlanPhase::PLAN_PHASE_DRAFT
            | wg::PlanPhase::PLAN_PHASE_RETURNED => {}
            _ => return Err(precondition_phase(&state, "a draft")),
        }
        let title = self.backend.node(root).await?.spec.title.clone();
        let short: String = revision.chars().take(12).collect();
        let item = self
            .raise_unlocked(
                wg::Attention {
                    kind: wg::AttentionKind::ATTENTION_KIND_APPROVAL.into(),
                    node: root.into(),
                    run: provenance.run_ref.clone(),
                    summary: format!("Review the plan {title} at revision {short}"),
                    ..Default::default()
                },
                provenance,
            )
            .await?;
        state.root = root.into();
        state.phase = wg::PlanPhase::PLAN_PHASE_SUBMITTED.into();
        state.submitted_revision = revision.clone();
        state.approval = item.r#ref.clone();
        state.notes = note.into();
        let state = self.transition(state, &revision, provenance).await?;
        Ok((state, item))
    }

    /// Approve the submitted revision and start executing it, each session
    /// placed by `choice` (empty: the placement rules' defaults). Refused,
    /// with nothing written, unless the plan is submitted at `revision`, or
    /// when a session can't be placed or a task has no repo.
    pub async fn approve_plan(
        &self,
        root: &str,
        revision: &str,
        choice: &wg::PlacementChoice,
        provenance: &Provenance,
    ) -> Result<(wg::PlanState, Vec<wg::NodePlacement>)> {
        self.plan_root(root).await?;
        let state = self.plan_state(root).await?;
        if phase(&state) != wg::PlanPhase::PLAN_PHASE_SUBMITTED {
            return Err(precondition_phase(&state, "submitted"));
        }
        if state.submitted_revision != revision {
            return Err(Error::precondition(format!(
                "{revision} isn't the submitted revision ({})",
                state.submitted_revision
            )));
        }
        let placements = self.placements(root, choice, None).await?;
        let problems: Vec<String> = placements
            .iter()
            .filter(|p| !p.problem.is_empty())
            .map(|p| format!("{} ({}): {}", p.node, p.role, p.problem))
            .collect();
        if !problems.is_empty() {
            return Err(Error::precondition(format!(
                "can't place every session: {}",
                problems.join("; ")
            )));
        }
        // An approved revision that's still the submitted one (an older
        // client's ApproveRevision) needn't be approved again.
        if self.backend.approved(root).await?.as_deref() != Some(revision) {
            self.approve(root, revision, provenance).await?;
        }
        start_execution(self, root, revision, choice, provenance).await?;
        let _w = self.writes.lock().await;
        let mut state = self.plan_state(root).await?;
        if !state.approval.is_empty() {
            self.settle(root, &state.approval, "accept", "", provenance)
                .await?;
        }
        state.root = root.into();
        state.phase = wg::PlanPhase::PLAN_PHASE_EXECUTING.into();
        state.approved_revision = revision.into();
        state.notes.clear();
        let state = self.transition(state, revision, provenance).await?;
        Ok((state, placements))
    }

    /// Mark an executing plan whose revision is already approved as started:
    /// what `StartExecution` does for a submitted plan an older client
    /// approved with `ApproveRevision`. The execution itself is recorded by
    /// [`start_execution`].
    pub async fn started(
        &self,
        root: &str,
        revision: &str,
        provenance: &Provenance,
    ) -> Result<wg::PlanState> {
        let _w = self.writes.lock().await;
        let mut state = self.plan_state(root).await?;
        match phase(&state) {
            wg::PlanPhase::PLAN_PHASE_EXECUTING => return Ok(state),
            wg::PlanPhase::PLAN_PHASE_ABANDONED | wg::PlanPhase::PLAN_PHASE_DONE => {
                return Err(precondition_phase(&state, "executing"));
            }
            _ => {}
        }
        if !state.approval.is_empty() {
            self.settle(root, &state.approval, "accept", "", provenance)
                .await?;
        }
        state.root = root.into();
        state.phase = wg::PlanPhase::PLAN_PHASE_EXECUTING.into();
        state.approved_revision = revision.into();
        state.notes.clear();
        self.transition(state, revision, provenance).await
    }

    /// Send a submitted plan back with `notes` (required): RETURNED, the
    /// notes on the root as a `ReconcileNote` and on the approval item, which
    /// is declined with them (if nobody had decided it yet). `revision`, when
    /// given, must be the submitted one.
    pub async fn return_plan(
        &self,
        root: &str,
        revision: Option<&str>,
        notes: &str,
        provenance: &Provenance,
    ) -> Result<wg::PlanState> {
        if notes.trim().is_empty() {
            return Err(Error::invalid("say what to change: notes are required"));
        }
        let _w = self.writes.lock().await;
        self.plan_root(root).await?;
        let mut state = self.plan_state(root).await?;
        if phase(&state) != wg::PlanPhase::PLAN_PHASE_SUBMITTED {
            return Err(precondition_phase(&state, "submitted"));
        }
        if let Some(r) = revision.filter(|r| !r.is_empty())
            && r != state.submitted_revision
        {
            return Err(Error::precondition(format!(
                "{r} isn't the submitted revision ({})",
                state.submitted_revision
            )));
        }
        let note = crate::payload::pack(&wg::ReconcileNote {
            text: format!(
                "Returned at revision {}:\n\n{notes}",
                state.submitted_revision
            ),
            ..Default::default()
        });
        self.annotate_unlocked(root, root, RECONCILE_NOTE, Some(note), provenance)
            .await?;
        if !state.approval.is_empty() {
            self.settle(root, &state.approval, "decline", notes, provenance)
                .await?;
        }
        state.root = root.into();
        state.phase = wg::PlanPhase::PLAN_PHASE_RETURNED.into();
        state.notes = notes.into();
        let revision = state.submitted_revision.clone();
        self.transition(state, &revision, provenance).await
    }

    /// Give the plan up: ABANDONED, its live runs canceled (the reconciler
    /// interrupts their sessions) and its open approvals withdrawn.
    pub async fn abandon_plan(
        &self,
        root: &str,
        reason: &str,
        provenance: &Provenance,
    ) -> Result<wg::PlanState> {
        let _w = self.writes.lock().await;
        self.plan_root(root).await?;
        let mut state = self.plan_state(root).await?;
        if phase(&state) == wg::PlanPhase::PLAN_PHASE_ABANDONED {
            return Ok(state);
        }
        let why = if reason.is_empty() {
            "the plan was abandoned".to_owned()
        } else {
            format!("the plan was abandoned: {reason}")
        };
        for run in self.backend.runs(root).await? {
            if !live(&run) {
                continue;
            }
            self.update_run_unlocked(root, &run.r#ref, &mut |run: &mut wg::Run| {
                if !live(run) {
                    return Ok(false);
                }
                run.state = wg::RunState::RUN_STATE_CANCELED.into();
                run.error = why.clone();
                run.lease_holder.clear();
                run.updated_at = Timestamp::now().into();
                Ok(true)
            })
            .await?;
        }
        for item in self.backend.attention(root).await? {
            if !item.resolved
                && item.node == root
                && item.kind.as_known() == Some(wg::AttentionKind::ATTENTION_KIND_APPROVAL)
            {
                self.settle(root, &item.r#ref, WITHDRAWN, &why, provenance)
                    .await?;
            }
        }
        let revision = self.record(root, provenance).await?;
        state.root = root.into();
        state.phase = wg::PlanPhase::PLAN_PHASE_ABANDONED.into();
        state.notes = reason.into();
        self.transition(state, &revision, provenance).await
    }

    /// Mark an executing plan DONE once every node but its root is done or
    /// dropped. Returns the new state when it changed.
    pub async fn finish_plan(
        &self,
        root: &str,
        provenance: &Provenance,
    ) -> Result<Option<wg::PlanState>> {
        let _w = self.writes.lock().await;
        let mut state = self.plan_state(root).await?;
        if phase(&state) != wg::PlanPhase::PLAN_PHASE_EXECUTING {
            return Ok(None);
        }
        let graph = self.backend.graph(root).await?;
        if !finished(&graph, root) {
            return Ok(None);
        }
        let revision = self.hash(&graph)?.subtree_hash;
        state.root = root.into();
        state.phase = wg::PlanPhase::PLAN_PHASE_DONE.into();
        self.transition(state, &revision, provenance)
            .await
            .map(Some)
    }

    /// After a content write at `revision`: a submitted plan whose revision
    /// moved goes back to DRAFT, its approval item withdrawn, and a returned
    /// one goes to DRAFT. Executing plans aren't touched: their writes are
    /// amendments. Runs under the write lock.
    pub(super) async fn reopen(
        &self,
        root: &str,
        revision: &str,
        provenance: &Provenance,
    ) -> Result<()> {
        let Some(mut state) = self.stored_or_open(root).await? else {
            return Ok(());
        };
        if state.submitted_revision == revision {
            return Ok(());
        }
        match phase(&state) {
            wg::PlanPhase::PLAN_PHASE_SUBMITTED => {
                if !state.approval.is_empty() {
                    self.settle(
                        root,
                        &state.approval,
                        WITHDRAWN,
                        "the plan changed after it was submitted",
                        provenance,
                    )
                    .await?;
                }
                state.approval.clear();
            }
            wg::PlanPhase::PLAN_PHASE_RETURNED => {}
            _ => return Ok(()),
        }
        state.phase = wg::PlanPhase::PLAN_PHASE_DRAFT.into();
        self.transition(state, revision, provenance).await?;
        Ok(())
    }

    /// The plan's state when a write may reopen it: its record, or, for a
    /// root without one, the derived state only when it has an open
    /// submission (cheap to tell, and the only derived state a write
    /// changes).
    async fn stored_or_open(&self, root: &str) -> Result<Option<wg::PlanState>> {
        if let Some(state) = self.backend.plan_state(root).await? {
            return Ok(Some(state));
        }
        let open = self
            .backend
            .attention(root)
            .await?
            .into_iter()
            .any(|a| !a.resolved && is_submission(&a, root));
        if !open {
            return Ok(None);
        }
        // An old submission's revision is wherever the plan was before this
        // write: the derived state names the current one, so take the item's
        // record of it instead, and let any write reopen it.
        let mut state = self.plan_state(root).await?;
        if phase(&state) == wg::PlanPhase::PLAN_PHASE_SUBMITTED {
            state.submitted_revision.clear();
            return Ok(Some(state));
        }
        Ok(None)
    }
}
