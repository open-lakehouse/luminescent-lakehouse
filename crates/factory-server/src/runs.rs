//! Run records the RPCs and the reconciler share: an execution's record,
//! new runs and their next attempts, the places runs hold in capped
//! environments, and a run's PRs as the code host reports them.

use std::collections::{BTreeMap, BTreeSet};

use buffa_types::google::protobuf::Timestamp;
use factory_core::codehost::CodeHost;
use factory_core::executor::{self, stage};
use factory_core::{Error, Factory, Provenance, Result, artifact};
use factory_proto::workgraph::v1 as wg;

/// The event kind of an assessed amendment.
pub const AMENDMENT: &str = "amendment";

/// An execution's record lives with the plan's lifecycle in factory-core.
pub use factory_core::lifecycle::{EXECUTE, Execution, execution, start_execution};

/// A run's open PRs, as the code host reported them ([`read_prs`]).
#[derive(Debug, Default)]
pub struct PrRead {
    /// The PRs it reported, in the run's vocabulary.
    pub found: Vec<wg::PullRequest>,
    /// The URLs it answered for, as asked.
    pub answered: Vec<String>,
    /// The PRs it said it doesn't have.
    pub missing: Vec<String>,
}

/// Ask `host` about each of `run`'s PRs that isn't merged or closed and
/// that it handles: the reconciler's poll and `RefreshPullRequests` alike.
/// A PR the host fails on is logged and left out. [`apply_prs`] folds what
/// it found into a run.
pub async fn read_prs(host: &dyn CodeHost, run: &wg::Run) -> PrRead {
    let open: Vec<String> = executor::pull_requests(run)
        .iter()
        .filter(|p| p.state != "merged" && p.state != "closed" && host.handles(&p.url))
        .map(|p| p.url.clone())
        .collect();
    let mut read = PrRead::default();
    for url in open {
        match host.pull_request(&url).await {
            Ok(status) => {
                read.found.push(artifact::from_status(&status));
                read.answered.push(url);
            }
            Err(Error::NotFound(e)) => {
                tracing::warn!(url, "code host: {e}");
                read.missing.push(url);
            }
            Err(e) => tracing::warn!(url, "code host: {e}"),
        }
    }
    read
}

/// Fold the PRs the code host reported ([`read_prs`]) into `run`. Returns
/// whether its artifacts changed.
pub fn apply_prs(run: &mut wg::Run, found: &[wg::PullRequest]) -> bool {
    let before = run.artifacts.clone();
    artifact::merge_prs(run, found, wg::ArtifactSource::ARTIFACT_SOURCE_CODE_HOST, 0);
    run.artifacts != before
}

pub fn is_live(run: &wg::Run) -> bool {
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

/// A run the reconciler changed after slow work (polling its sessions and
/// the code host) on top of the run as stored now: `before` is the run it
/// read, `mine` its copy since. What it changed wins; what it didn't comes
/// from `stored`, so another writer's change in between (a reported PR, a
/// cancel, a pause, a retry) stands. [`Factory::update_run`] retries it on
/// a fresher record when another process wrote in between.
///
/// - A field the reconciler changed (`mine` differs from `before`) is
///   `mine`'s; any other is `stored`'s.
/// - Artifacts merge one by one (a PR by URL, a release by repo, package
///   and version): the reconciler's changed and new ones over the stored
///   ones, keeping the later `reported_at` and a stored PR's group.
/// - A stored cancel ends a run the reconciler kept live, and a stored pause
///   pauses it: the API's decision stands over the pass's.
pub fn rebase(stored: &wg::Run, before: &wg::Run, mine: wg::Run) -> wg::Run {
    macro_rules! pick {
        ($field:ident) => {
            if $field != before.$field {
                $field
            } else {
                stored.$field.clone()
            }
        };
    }
    // No `..`: a new field must say how it merges.
    let wg::Run {
        r#ref,
        node,
        attempt,
        state,
        session_id,
        lease_expiry,
        prompt_name,
        prompt_version,
        trace_id,
        created_at,
        updated_at,
        executor,
        stage,
        revision,
        steps,
        artifacts,
        cost_usd,
        lease_holder,
        environment,
        profile,
        error,
        executor_state,
        waiting,
        retry_requested,
        pause,
        inbox,
        last_error,
        offline,
        retry_requested_at,
        __buffa_unknown_fields,
    } = mine;
    let artifacts = merge_artifacts(&stored.artifacts, &before.artifacts, artifacts);
    let mut out = wg::Run {
        r#ref: pick!(r#ref),
        node: pick!(node),
        attempt: pick!(attempt),
        state: pick!(state),
        session_id: pick!(session_id),
        lease_expiry: pick!(lease_expiry),
        prompt_name: pick!(prompt_name),
        prompt_version: pick!(prompt_version),
        trace_id: pick!(trace_id),
        created_at: pick!(created_at),
        updated_at: later(&updated_at, &stored.updated_at),
        executor: pick!(executor),
        stage: pick!(stage),
        revision: pick!(revision),
        steps: pick!(steps),
        artifacts,
        cost_usd: if cost_usd.to_bits() != before.cost_usd.to_bits() {
            cost_usd
        } else {
            stored.cost_usd
        },
        lease_holder: pick!(lease_holder),
        environment: pick!(environment),
        profile: pick!(profile),
        error: pick!(error),
        executor_state: pick!(executor_state),
        waiting: pick!(waiting),
        retry_requested: pick!(retry_requested),
        pause: pick!(pause),
        inbox: pick!(inbox),
        last_error: pick!(last_error),
        offline: pick!(offline),
        retry_requested_at: pick!(retry_requested_at),
        __buffa_unknown_fields: pick!(__buffa_unknown_fields),
    };
    if !stored.retry_requested.is_empty() && out.retry_requested.is_empty() && is_live(&out) {
        out.retry_requested.clone_from(&stored.retry_requested);
        out.retry_requested_at = stored.retry_requested_at.clone();
    }
    match stored.state.as_known() {
        Some(wg::RunState::RUN_STATE_CANCELED) if is_live(&out) => {
            out.state = stored.state;
            out.error.clone_from(&stored.error);
            out.lease_holder.clone_from(&stored.lease_holder);
        }
        Some(wg::RunState::RUN_STATE_PAUSED)
            if is_live(&out) && out.state.as_known() != Some(wg::RunState::RUN_STATE_PAUSED) =>
        {
            out.state = stored.state;
            out.pause = stored.pause.clone();
        }
        _ => {}
    }
    out
}

/// An artifact's identity: a PR's URL, a release's repo, package and
/// version.
fn artifact_key(a: &wg::Artifact) -> Option<String> {
    match &a.artifact {
        Some(wg::artifact::Artifact::PullRequest(pr)) => Some(format!("pr {}", pr.url)),
        Some(wg::artifact::Artifact::Release(r)) => {
            Some(format!("release {} {} {}", r.repo, r.package, r.version))
        }
        _ => None,
    }
}

fn merge_artifacts(
    stored: &[wg::Artifact],
    before: &[wg::Artifact],
    mine: Vec<wg::Artifact>,
) -> Vec<wg::Artifact> {
    let mut out = stored.to_vec();
    for a in mine {
        let Some(key) = artifact_key(&a) else {
            if !before.contains(&a) && !out.contains(&a) {
                out.push(a);
            }
            continue;
        };
        let was = before
            .iter()
            .find(|b| artifact_key(b).as_deref() == Some(key.as_str()));
        if was == Some(&a) {
            continue;
        }
        match out
            .iter_mut()
            .find(|o| artifact_key(o).as_deref() == Some(key.as_str()))
        {
            Some(o) => {
                let mut a = a;
                a.reported_at = later(&a.reported_at, &o.reported_at);
                if let (
                    Some(wg::artifact::Artifact::PullRequest(mine)),
                    Some(wg::artifact::Artifact::PullRequest(theirs)),
                ) = (&mut a.artifact, &o.artifact)
                    && mine.group.as_option().is_none()
                {
                    mine.group = theirs.group.clone();
                }
                *o = a;
            }
            None => out.push(a),
        }
    }
    out
}

/// The later of two optional timestamps.
fn later(
    a: &buffa::MessageField<Timestamp>,
    b: &buffa::MessageField<Timestamp>,
) -> buffa::MessageField<Timestamp> {
    match (a.as_option(), b.as_option()) {
        (Some(x), Some(y)) if (y.seconds, y.nanos) > (x.seconds, x.nanos) => b.clone(),
        (None, Some(_)) => b.clone(),
        _ => a.clone(),
    }
}

/// Pause `run` for `info`: a person stepped into one of its sessions, or
/// `PauseRun`. Raises its `intervention`, or, while one is open, updates it.
/// The caller records the run.
pub async fn intervene(
    factory: &Factory,
    root: &str,
    run: &mut wg::Run,
    info: wg::PauseInfo,
    provenance: &Provenance,
) -> Result<()> {
    run.state = wg::RunState::RUN_STATE_PAUSED.into();
    run.pause = info.clone().into();
    let summary = describe(&info);
    let detail = factory_core::payload::pack(&info);
    let open = factory
        .attention(Some(root), false)
        .await?
        .into_iter()
        .find(|a| {
            a.run == run.r#ref
                && a.kind.as_known() == Some(wg::AttentionKind::ATTENTION_KIND_INTERVENTION)
        });
    match open {
        Some(mut item) => {
            item.summary = summary;
            item.detail = detail.into();
            factory.update_attention(root, &item, provenance).await?;
        }
        None => {
            factory
                .raise_attention(
                    wg::Attention {
                        kind: wg::AttentionKind::ATTENTION_KIND_INTERVENTION.into(),
                        node: run.node.clone(),
                        run: run.r#ref.clone(),
                        summary,
                        detail: detail.into(),
                        ..Default::default()
                    },
                    provenance,
                )
                .await?;
        }
    }
    Ok(())
}

/// An intervention's summary. Omnigent names who did it for a message or
/// an interrupt (an item's `created_by`); when it doesn't, nobody is named.
fn describe(info: &wg::PauseInfo) -> String {
    let s = &info.session_id;
    let what = match (info.signal.as_str(), info.actor.as_str()) {
        ("message", "") => format!("{s} got a message, so the run is paused"),
        ("message", who) => format!("{who} messaged {s}, so the run is paused"),
        ("interrupt", "") => format!("{s} was interrupted, so the run is paused"),
        ("interrupt", who) => format!("{who} interrupted {s}, so the run is paused"),
        ("stop", "") => format!("{s} was stopped, so the run is paused"),
        ("stop", who) => format!("{who} stopped {s}, so the run is paused"),
        ("archive", "") => format!("{s} was archived, so the run is paused"),
        ("archive", who) => format!("{who} archived {s}, so the run is paused"),
        (_, "") => "The run was paused".to_owned(),
        (_, who) => format!("{who} paused the run"),
    };
    if info.detail.is_empty() {
        what
    } else {
        format!("{what}: {}", info.detail)
    }
}

/// A new queued run of `node` by `executor`: the node's next attempt.
pub async fn queue_run(
    factory: &Factory,
    root: &str,
    node: &str,
    executor: &str,
    profile: &str,
    environment: &str,
    provenance: &Provenance,
) -> Result<wg::Run> {
    let runs = factory.runs(root).await?;
    if runs.iter().any(|r| r.node == node && is_live(r)) {
        return Err(Error::precondition(format!(
            "{node} already has a live run"
        )));
    }
    let prev = runs
        .iter()
        .filter(|r| r.node == node)
        .max_by_key(|r| r.attempt);
    let attempt = prev.map_or(0, |r| r.attempt) + 1;
    let revision = factory.graph(root).await?.approved.unwrap_or_default();
    let now = Timestamp::now();
    let run = wg::Run {
        r#ref: factory_core::olai::new_ref(),
        node: node.into(),
        attempt,
        state: wg::RunState::RUN_STATE_QUEUED.into(),
        executor: executor.into(),
        revision,
        profile: profile.into(),
        environment: environment.into(),
        created_at: now.clone().into(),
        updated_at: now.into(),
        artifacts: prev.map(carried).unwrap_or_default(),
        ..Default::default()
    };
    factory.create_run(&run, provenance).await?;
    Ok(run)
}

/// What the attempt after `prev` starts with: a failed attempt's open PRs
/// (a stall's retry, `RetryRun`), which the next one continues instead of
/// opening new ones. A canceled or completed attempt's aren't carried.
fn carried(prev: &wg::Run) -> Vec<wg::Artifact> {
    if prev.state.as_known() != Some(wg::RunState::RUN_STATE_FAILED) {
        return Vec::new();
    }
    prev.artifacts
        .iter()
        .filter(|a| {
            matches!(&a.artifact, Some(wg::artifact::Artifact::PullRequest(p))
                if p.state != "merged" && p.state != "closed")
        })
        .map(|a| wg::Artifact {
            // Its step is the earlier attempt's.
            step: 0,
            ..a.clone()
        })
        .collect()
}

/// End a run: `state` with `error`, its active steps closed, its lease
/// released.
pub fn finish(run: &mut wg::Run, state: wg::RunState, error: &str) {
    run.state = state.into();
    if !error.is_empty() {
        error.clone_into(&mut run.error);
    }
    let step_state = match state {
        wg::RunState::RUN_STATE_COMPLETED => wg::StepState::STEP_STATE_SUCCEEDED,
        wg::RunState::RUN_STATE_CANCELED => wg::StepState::STEP_STATE_CANCELED,
        _ => wg::StepState::STEP_STATE_FAILED,
    };
    let now = Timestamp::now();
    for step in &mut run.steps {
        if matches!(
            step.state.as_known(),
            Some(wg::StepState::STEP_STATE_ACTIVE | wg::StepState::STEP_STATE_PENDING)
        ) {
            step.state = step_state.into();
            step.ended_at = now.clone().into();
        }
    }
    run.lease_holder.clear();
    run.lease_expiry = Default::default();
    run.waiting = Default::default();
    run.updated_at = now.into();
}

/// The environments `run` holds a place in: those its sessions ran in, while
/// it's live and not waiting for a merge or a person (`awaiting_merge`,
/// `escalated`), where nothing runs for it. See docs/factory/hosts.md.
pub fn places(run: &wg::Run) -> BTreeSet<String> {
    if !is_live(run) || run.stage == stage::AWAITING_MERGE || run.stage == stage::ESCALATED {
        return BTreeSet::new();
    }
    run.steps
        .iter()
        .filter_map(executor::session_of)
        .filter_map(|s| s.spec.as_option().map(|spec| spec.environment.clone()))
        .filter(|e| !e.is_empty())
        .collect()
}

/// Whether a run may start a session in a capped environment now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Admitted,
    /// Every place is taken, or promised to the runs ahead of it.
    Waiting {
        ahead: usize,
    },
}

/// Who holds and who waits for the places of every environment, across all
/// graphs: built from the runs at the start of a pass and kept current as the
/// pass starts sessions.
#[derive(Debug, Default)]
pub struct Places {
    held: BTreeMap<String, BTreeSet<String>>,
    /// By environment: `(since, run)`, so the order is the line.
    waiting: BTreeMap<String, BTreeSet<(i64, i32, String)>>,
}

impl Places {
    pub fn from_runs<'a>(runs: impl IntoIterator<Item = &'a wg::Run>) -> Self {
        let mut out = Self::default();
        for run in runs {
            for env in places(run) {
                out.take(&run.r#ref, &env);
            }
            if is_live(run)
                && let Some(w) = run.waiting.as_option()
            {
                out.wait(&run.r#ref, &w.environment, &w.since);
            }
        }
        out
    }

    /// Whether `run` may start a session in `env`, which has `max` places.
    /// A run that holds a place anywhere never waits; any other run gets a
    /// free place only once every run that started waiting before it has
    /// one.
    pub fn admit(&self, run: &wg::Run, env: &str, max: u32) -> Admission {
        if max == 0 || !places(run).is_empty() || self.held.values().any(|h| h.contains(&run.r#ref))
        {
            return Admission::Admitted;
        }
        let held = self.held.get(env).map_or(0, BTreeSet::len);
        let free = (max as usize).saturating_sub(held);
        let mine = run
            .waiting
            .as_option()
            .filter(|w| w.environment == env)
            .map(|w| key(&run.r#ref, &w.since));
        let ahead = self.waiting.get(env).map_or(0, |line| {
            line.iter()
                .filter(|k| k.2 != run.r#ref)
                .filter(|k| mine.as_ref().is_none_or(|m| *k < m))
                .count()
        });
        if ahead < free {
            Admission::Admitted
        } else {
            Admission::Waiting { ahead }
        }
    }

    /// `run` took a place in `env`: it holds it, and stops waiting.
    pub fn take(&mut self, run: &str, env: &str) {
        for line in self.waiting.values_mut() {
            line.retain(|k| k.2 != run);
        }
        self.held.entry(env.into()).or_default().insert(run.into());
    }

    /// `run` waits for a place in `env` since `since`.
    pub fn wait(&mut self, run: &str, env: &str, since: &Timestamp) {
        for line in self.waiting.values_mut() {
            line.retain(|k| k.2 != run);
        }
        self.waiting
            .entry(env.into())
            .or_default()
            .insert(key(run, since));
    }
    /// The runs holding a place in `env`, by ref.
    pub fn held(&self, env: &str) -> impl Iterator<Item = &str> {
        self.held.get(env).into_iter().flatten().map(String::as_str)
    }

    /// The runs waiting for a place in `env`, in line (the first gets the
    /// next free place), with when each started waiting.
    pub fn line(&self, env: &str) -> impl Iterator<Item = (&str, Timestamp)> {
        self.waiting
            .get(env)
            .into_iter()
            .flatten()
            .map(|(seconds, nanos, run)| {
                let since = Timestamp {
                    seconds: *seconds,
                    nanos: *nanos,
                    ..Default::default()
                };
                (run.as_str(), since)
            })
    }
}

fn key(run: &str, since: &Timestamp) -> (i64, i32, String) {
    (since.seconds, since.nanos, run.into())
}

/// Retry `run`. A live run is handed to the reconciler, which ends it
/// (interrupts and archives its sessions, fails it with `reason`) and then
/// queues the next attempt: the run comes back with `retry_requested` set.
/// While one of its sub-agents is busy (a fix in flight), the reconciler
/// holds the retry, for at most `RETRY_DRAIN_GRACE`.
/// An ended run's next attempt, with the same executor and overrides, is
/// queued now and comes back.
pub async fn retry(
    factory: &Factory,
    root: &str,
    run: &wg::Run,
    reason: &str,
    provenance: &Provenance,
) -> Result<wg::Run> {
    if is_live(run) {
        let mut ended = false;
        let asked = factory
            .update_run(root, &run.r#ref, provenance, |stored| {
                ended = !is_live(stored);
                if ended {
                    return Ok(false);
                }
                reason.clone_into(&mut stored.retry_requested);
                stored.retry_requested_at = Timestamp::now().into();
                stored.updated_at = Timestamp::now().into();
                Ok(true)
            })
            .await?;
        if !ended {
            return Ok(asked);
        }
    }
    reopen_dropped(factory, root, &run.node, provenance).await?;
    queue_run(
        factory,
        root,
        &run.node,
        &run.executor,
        &run.profile,
        &run.environment,
        provenance,
    )
    .await
}

/// A retry of a dropped node's run (dropped after it was canceled, or by a
/// person) takes the drop back: the node is approved again, while its plan
/// executes. An ended plan has nothing to run it in.
async fn reopen_dropped(
    factory: &Factory,
    root: &str,
    node: &str,
    provenance: &Provenance,
) -> Result<()> {
    let dropped = factory
        .node(node)
        .await?
        .status
        .as_option()
        .and_then(|s| s.phase.as_known())
        == Some(wg::Phase::PHASE_DROPPED);
    if !dropped {
        return Ok(());
    }
    let plan = factory.plan_state(root).await?;
    if factory_core::lifecycle::phase(&plan) != wg::PlanPhase::PLAN_PHASE_EXECUTING {
        return Err(Error::precondition(format!(
            "{node} was dropped, and its plan isn't executing"
        )));
    }
    factory
        .set_phase(node, wg::Phase::PHASE_APPROVED, provenance)
        .await
        .map(drop)
}

#[cfg(test)]
mod tests {
    use factory_core::payload;

    use super::*;

    fn at(seconds: i64) -> Timestamp {
        Timestamp {
            seconds,
            ..Default::default()
        }
    }

    /// A live run with one session in `env`.
    fn working(r: &str, env: &str) -> wg::Run {
        let session = wg::OmnigentSession {
            spec: wg::ResolvedSessionSpec {
                environment: env.into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        wg::Run {
            r#ref: r.into(),
            state: wg::RunState::RUN_STATE_WORKING.into(),
            steps: vec![wg::Step {
                payload: payload::pack(&session).into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn queued(r: &str, wait: Option<(&str, i64)>) -> wg::Run {
        wg::Run {
            r#ref: r.into(),
            state: wg::RunState::RUN_STATE_QUEUED.into(),
            waiting: wait
                .map(|(env, since)| wg::PlaceWait {
                    environment: env.into(),
                    since: at(since).into(),
                    ..Default::default()
                })
                .into(),
            ..Default::default()
        }
    }

    #[test]
    fn an_intervention_names_nobody_it_doesnt_know() {
        let info = |signal: &str, actor: &str| wg::PauseInfo {
            signal: signal.into(),
            actor: actor.into(),
            session_id: "sess-1".into(),
            ..Default::default()
        };
        for (signal, actor, summary) in [
            (
                "interrupt",
                "",
                "sess-1 was interrupted, so the run is paused",
            ),
            (
                "interrupt",
                "alice",
                "alice interrupted sess-1, so the run is paused",
            ),
            ("message", "", "sess-1 got a message, so the run is paused"),
            ("archive", "", "sess-1 was archived, so the run is paused"),
            ("stop", "", "sess-1 was stopped, so the run is paused"),
            ("operator", "", "The run was paused"),
            ("operator", "bob", "bob paused the run"),
        ] {
            let got = describe(&info(signal, actor));
            assert_eq!(got, summary);
            assert!(!got.contains("Someone"), "{got}");
        }
    }

    #[test]
    fn a_run_holds_a_place_while_it_works() {
        let mut run = working("a", "box");
        assert_eq!(places(&run), BTreeSet::from(["box".to_owned()]));
        run.stage = stage::AWAITING_MERGE.into();
        assert!(places(&run).is_empty(), "waiting for a merge gives it back");
        let mut run = working("a", "box");
        finish(&mut run, wg::RunState::RUN_STATE_FAILED, "boom");
        assert!(places(&run).is_empty(), "so does ending");
    }

    #[test]
    fn free_places_go_to_the_runs_that_waited_longest() {
        let runs = [
            working("a", "box"),
            queued("b", Some(("box", 200))),
            queued("c", Some(("box", 300))),
        ];
        let places = Places::from_runs(&runs);
        assert_eq!(places.admit(&runs[1], "box", 2), Admission::Admitted);
        assert_eq!(
            places.admit(&runs[2], "box", 2),
            Admission::Waiting { ahead: 1 },
            "the one place left is b's"
        );
        assert_eq!(places.admit(&runs[2], "box", 3), Admission::Admitted);
        let new = queued("d", None);
        assert_eq!(
            places.admit(&new, "box", 3),
            Admission::Waiting { ahead: 2 },
            "a newcomer is behind everyone waiting"
        );
        assert_eq!(
            places.admit(&runs[0], "box", 1),
            Admission::Admitted,
            "a run that holds a place never waits"
        );
        assert_eq!(
            places.admit(&new, "box", 0),
            Admission::Admitted,
            "no limit"
        );
    }

    #[test]
    fn the_line_is_in_waiting_order() {
        let runs = [
            working("a", "box"),
            queued("c", Some(("box", 30))),
            queued("b", Some(("box", 20))),
            queued("d", Some(("other", 10))),
        ];
        let places = Places::from_runs(&runs);
        assert_eq!(places.held("box").collect::<Vec<_>>(), ["a"]);
        let line: Vec<_> = places.line("box").map(|(r, t)| (r, t.seconds)).collect();
        assert_eq!(line, [("b", 20), ("c", 30)]);
        assert_eq!(places.line("none").count(), 0);
    }

    #[test]
    fn taking_a_place_leaves_the_line() {
        let b = queued("b", Some(("box", 200)));
        let c = queued("c", Some(("box", 300)));
        let mut places = Places::from_runs([&b, &c]);
        places.take("b", "box");
        assert_eq!(places.admit(&c, "box", 2), Admission::Admitted);
        assert_eq!(places.admit(&c, "box", 1), Admission::Waiting { ahead: 0 });
    }
}

#[cfg(test)]
mod rebase_tests {
    use super::*;

    fn pr(url: &str) -> wg::Artifact {
        wg::Artifact {
            artifact: Some(wg::artifact::Artifact::PullRequest(Box::new(
                wg::PullRequest {
                    url: url.into(),
                    ..Default::default()
                },
            ))),
            ..Default::default()
        }
    }

    fn at(seconds: i64) -> buffa::MessageField<Timestamp> {
        Timestamp::from_unix_secs(seconds).into()
    }

    fn base() -> wg::Run {
        wg::Run {
            r#ref: "olai:r".into(),
            node: "olai:n".into(),
            attempt: 1,
            state: wg::RunState::RUN_STATE_WORKING.into(),
            stage: "implementing".into(),
            ..Default::default()
        }
    }

    #[test]
    fn what_the_pass_didnt_change_comes_from_the_store() {
        let before = base();
        let mut stored = before.clone();
        stored.artifacts.push(pr("https://x/pull/1"));
        stored.artifacts[0].reported_at = at(50);
        stored.profile = "other".into();
        let mut mine = before.clone();
        mine.stage = "in_review".into();
        mine.cost_usd = 1.5;
        let out = rebase(&stored, &before, mine);
        assert_eq!(out.stage, "in_review");
        assert_eq!(out.cost_usd, 1.5);
        assert_eq!(out.profile, "other");
        assert_eq!(out.artifacts, stored.artifacts, "the reported PR stands");
        // A pass that changed nothing writes the stored run back as it is.
        assert_eq!(rebase(&stored, &before, before.clone()), stored);
    }

    #[test]
    fn artifacts_merge_one_by_one() {
        let mut before = base();
        before.artifacts = vec![pr("https://x/pull/1")];
        // Since: the agent reported #1 (in a group) and #2.
        let mut stored = before.clone();
        let mut reported = pr("https://x/pull/1");
        reported.reported_at = at(50);
        if let Some(wg::artifact::Artifact::PullRequest(p)) = &mut reported.artifact {
            p.group = wg::Group {
                name: "stack".into(),
                position: 1,
                of: 2,
                ..Default::default()
            }
            .into();
        }
        stored.artifacts = vec![reported, pr("https://x/pull/2")];
        // The pass saw #1 merge, and #3 detected.
        let mut mine = before.clone();
        if let Some(wg::artifact::Artifact::PullRequest(p)) = &mut mine.artifacts[0].artifact {
            p.state = "merged".into();
        }
        mine.artifacts.push(pr("https://x/pull/3"));
        let out = rebase(&stored, &before, mine);
        let urls: Vec<String> = executor::pull_requests(&out)
            .into_iter()
            .map(|p| p.url.clone())
            .collect();
        assert_eq!(
            urls,
            ["https://x/pull/1", "https://x/pull/2", "https://x/pull/3"]
        );
        let first = &executor::pull_requests(&out)[0];
        assert_eq!(first.state, "merged");
        assert_eq!(
            first.group.as_option().map(|g| g.name.as_str()),
            Some("stack")
        );
        assert_eq!(out.artifacts[0].reported_at, at(50));
    }

    #[test]
    fn the_apis_cancel_pause_and_retry_stand() {
        let before = base();
        let mut mine = before.clone();
        mine.state = wg::RunState::RUN_STATE_INPUT_REQUIRED.into();

        let mut canceled = before.clone();
        canceled.state = wg::RunState::RUN_STATE_CANCELED.into();
        canceled.error = "canceled".into();
        let out = rebase(&canceled, &before, mine.clone());
        assert_eq!(out.state.as_known(), Some(wg::RunState::RUN_STATE_CANCELED));
        assert_eq!(out.error, "canceled");

        let mut paused = before.clone();
        paused.state = wg::RunState::RUN_STATE_PAUSED.into();
        paused.pause = wg::PauseInfo {
            signal: "operator".into(),
            ..Default::default()
        }
        .into();
        let out = rebase(&paused, &before, mine.clone());
        assert_eq!(out.state.as_known(), Some(wg::RunState::RUN_STATE_PAUSED));
        assert!(out.pause.as_option().is_some());

        let mut retried = before.clone();
        retried.retry_requested = "retried by a person".into();
        retried.retry_requested_at = at(70);
        let out = rebase(&retried, &before, mine.clone());
        assert_eq!(out.retry_requested, "retried by a person");
        assert_eq!(
            out.state.as_known(),
            Some(wg::RunState::RUN_STATE_INPUT_REQUIRED)
        );

        // A run the pass ended stays ended.
        let mut failed = before.clone();
        finish(&mut failed, wg::RunState::RUN_STATE_FAILED, "idle");
        let out = rebase(&canceled, &before, failed);
        assert_eq!(out.state.as_known(), Some(wg::RunState::RUN_STATE_FAILED));
    }
}
