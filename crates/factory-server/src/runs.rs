//! Run records the RPCs and the reconciler share: an execution's record,
//! new runs and their next attempts, and the places runs hold in capped
//! environments.

use std::collections::{BTreeMap, BTreeSet};

use buffa_types::google::protobuf::Timestamp;
use factory_core::executor::{self, stage};
use factory_core::{Error, Factory, Provenance, Result};
use factory_proto::workgraph::v1 as wg;

/// The event kind of an assessed amendment.
pub const AMENDMENT: &str = "amendment";

/// An execution's record lives with the plan's lifecycle in factory-core.
pub use factory_core::lifecycle::{EXECUTE, Execution, execution, start_execution};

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
    factory.put_run(&run, provenance).await?;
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
        let mut asked = run.clone();
        reason.clone_into(&mut asked.retry_requested);
        asked.retry_requested_at = Timestamp::now().into();
        asked.updated_at = Timestamp::now().into();
        factory.put_run(&asked, provenance).await?;
        return Ok(asked);
    }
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
