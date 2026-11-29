//! A run's Omnigent sessions while it waits and after it ends
//! (docs/factory/operating.md, "Sessions while a run waits, and after it
//! ends"): one test per row of that table, on the fake driver.

use factory_core::driver::fake::Call;
use factory_proto::workgraph::v1 as wg;
use factory_server::reconciler::{SessionSweep, Swept};
use factory_server::runs;

mod common;

use common::*;

const PR: &str = "https://github.com/open-lakehouse/luminescent-lakehouse/pull/7";

/// The driver's stops, archives and interrupts, in order.
fn lifecycle(w: &World) -> Vec<String> {
    w.driver
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            Call::Stop { session } => Some(format!("stop {session}")),
            Call::Archive { session } => Some(format!("archive {session}")),
            Call::Interrupt { session } => Some(format!("interrupt {session}")),
            Call::Create { session, .. } => Some(format!("create {session}")),
            _ => None,
        })
        .collect()
}

/// A task with a plan, executing, and the reconciler past its first pass:
/// the implementer is `sess-1`.
async fn started(w: &World) -> (String, String, factory_server::reconciler::Reconciler) {
    let f = &w.factory;
    let root = plan(f).await;
    let t = add_task(f, &root, "Build it", REPO).await;
    execute(f, &root).await;
    let r = w.reconciler("r1");
    r.pass().await.unwrap();
    w.driver.turn("sess-1");
    (root, t, r)
}

/// The implementer opens its PR and goes idle: review starts on `sess-2`.
async fn to_review(w: &World, r: &factory_server::reconciler::Reconciler) {
    w.driver.open_pr("sess-1", PR);
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    w.driver.turn("sess-2");
}

#[tokio::test]
async fn sub_agents_are_recorded_as_the_session_is_followed() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    let grep = w.driver.spawn_child(&explore, "grep");
    r.pass().await.unwrap();

    let children = session_of(&run_of(f, &root, &t).await, 0).children;
    let got: Vec<(&str, &str, &str, &str)> = children
        .iter()
        .map(|c| {
            (
                c.session_id.as_str(),
                c.parent_session_id.as_str(),
                c.name.as_str(),
                c.status.as_str(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (explore.as_str(), "sess-1", "explore", "running"),
            (grep.as_str(), explore.as_str(), "grep", "running"),
        ]
    );
}

/// The reviewer is stopped at its verdict and the implementer when the run
/// awaits its merge; the merge completes the run, which archives every
/// session, each step's sub-agents before the step's own.
#[tokio::test]
async fn sessions_stop_when_nothing_waits_and_are_archived_when_the_run_ends() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    to_review(&w, &r).await;
    let checker = w.driver.spawn_child("sess-2", "checker");
    r.pass().await.unwrap();
    assert_eq!(lifecycle(&w), ["create sess-1", "create sess-2"]);

    let run = run_of(f, &root, &t).await;
    verdict(f, &t, &run.r#ref, 1, true).await;
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(run.stage, "awaiting_merge");
    assert_eq!(
        lifecycle(&w)[2..],
        ["stop sess-2", "stop sess-1"],
        "the reviewer at its verdict, then the implementer"
    );
    let (implement, review) = (session_of(&run, 0), session_of(&run, 1));
    assert!(implement.stopped && review.stopped);
    assert!(implement.children[0].stopped, "a child stops with its root");
    assert!(!w.driver.session("sess-1").unwrap().snapshot.runner_online);
    // Waiting for the merge holds no session: nothing more happens.
    r.pass().await.unwrap();
    assert_eq!(lifecycle(&w).len(), 4);

    w.host.merge(PR);
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(
        run.state.as_known(),
        Some(wg::RunState::RUN_STATE_COMPLETED)
    );
    assert_eq!(
        lifecycle(&w)[4..],
        [
            format!("archive {explore}"),
            "archive sess-1".into(),
            format!("archive {checker}"),
            "archive sess-2".into(),
        ]
    );
    let (implement, review) = (session_of(&run, 0), session_of(&run, 1));
    assert!(implement.archived && review.archived);
    assert!(implement.children[0].archived && review.children[0].archived);
    // An archived child left the list, and stays recorded.
    assert_eq!(implement.children.len(), 1);
    r.pass().await.unwrap();
    assert_eq!(lifecycle(&w).len(), 8, "archived once");
}

/// Changes requested: the reviewer is stopped, and the fix round's message
/// names the branch, since the implementer may restart on a fresh clone.
#[tokio::test]
async fn a_fix_round_names_the_branch_to_check_out() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    to_review(&w, &r).await;
    let run = run_of(f, &root, &t).await;
    verdict(f, &t, &run.r#ref, 1, false).await;
    r.pass().await.unwrap();

    let run = run_of(f, &root, &t).await;
    assert_eq!(run.stage, "fixing");
    assert_eq!(lifecycle(&w)[2..], ["stop sess-2"]);
    let branch = session_of(&run, 0).spec.into_option().unwrap().branch;
    let sent = w.driver.session("sess-1").unwrap().sent;
    let fix = sent.last().unwrap();
    assert!(fix.contains(&format!("Check out `{branch}`")), "{fix}");
    assert!(fix.contains("rename the thing"));
}

/// A message to a stopped session relaunches it: nothing more is needed,
/// and the session reads as running again.
#[tokio::test]
async fn a_message_relaunches_a_stopped_session() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    to_review(&w, &r).await;
    let run = run_of(f, &root, &t).await;
    verdict(f, &t, &run.r#ref, 1, true).await;
    r.pass().await.unwrap();
    assert!(session_of(&run_of(f, &root, &t).await, 0).stopped);

    // A person reopens review by hand: the run goes back to fixing.
    let mut run = run_of(f, &root, &t).await;
    run.stage = "in_review".into();
    run.steps.truncate(2);
    f.put_run(&run, &who()).await.unwrap();
    verdict(f, &t, &run.r#ref, 1, false).await;
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(run.stage, "fixing");
    assert!(!session_of(&run, 0).stopped);
    assert!(w.driver.session("sess-1").unwrap().snapshot.runner_online);
}

/// A failed attempt that's retried archives its sessions, children first,
/// before the next attempt's session starts.
#[tokio::test]
async fn a_retried_attempt_archives_its_sessions_first() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    r.pass().await.unwrap();
    // Idle without a PR: the attempt stalls and is retried.
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    assert_eq!(run_of(f, &root, &t).await.attempt, 2);
    assert_eq!(
        lifecycle(&w),
        [
            "create sess-1".to_owned(),
            "interrupt sess-1".into(),
            format!("archive {explore}"),
            "archive sess-1".into(),
            "create sess-2".into(),
        ]
    );
}

/// A canceled run interrupts what still runs, then archives every session.
#[tokio::test]
async fn a_canceled_run_is_interrupted_then_archived() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    r.pass().await.unwrap();
    let mut run = run_of(f, &root, &t).await;
    run.state = wg::RunState::RUN_STATE_CANCELED.into();
    f.put_run(&run, &who()).await.unwrap();
    r.pass().await.unwrap();
    assert_eq!(
        lifecycle(&w)[1..],
        [
            "interrupt sess-1".to_owned(),
            format!("archive {explore}"),
            "archive sess-1".into(),
        ]
    );
    let s = session_of(&run_of(f, &root, &t).await, 0);
    assert!(s.archived && s.factory_interrupt_at.as_option().is_some());
}

/// `RetryRun` on a live run hands it to the reconciler: the old attempt is
/// interrupted and archived before the next one exists.
#[tokio::test]
async fn retrying_a_live_run_ends_it_first() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    r.pass().await.unwrap();

    let run = run_of(f, &root, &t).await;
    let asked = runs::retry(f, &root, &run, "retried", &who())
        .await
        .unwrap();
    assert_eq!(
        (asked.r#ref.as_str(), asked.retry_requested.as_str()),
        (run.r#ref.as_str(), "retried")
    );
    assert_eq!(f.runs(&root).await.unwrap().len(), 1, "not queued yet");

    r.pass().await.unwrap();
    let old = f.run(&root, &run.r#ref).await.unwrap();
    assert_eq!(
        (old.state.as_known(), old.error.as_str()),
        (Some(wg::RunState::RUN_STATE_FAILED), "retried")
    );
    assert!(old.retry_requested.is_empty());
    assert!(session_of(&old, 0).archived);
    assert_eq!(run_of(f, &root, &t).await.attempt, 2);
    r.pass().await.unwrap();
    assert_eq!(
        lifecycle(&w),
        [
            "create sess-1".to_owned(),
            "interrupt sess-1".into(),
            format!("archive {explore}"),
            "archive sess-1".into(),
            "create sess-2".into(),
        ]
    );
}

/// A run whose sessions an earlier version left: ended, not archived.
async fn left_behind(w: &World) -> (String, String, String) {
    let f = &w.factory;
    let (root, t, r) = started(w).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    drop(r);
    let mut run = run_of(f, &root, &t).await;
    runs::finish(&mut run, wg::RunState::RUN_STATE_FAILED, "old");
    f.put_run(&run, &who()).await.unwrap();
    (root, run.r#ref, explore)
}

#[tokio::test]
async fn the_sweep_logs_what_it_would_archive() {
    let w = World::new().await;
    let (root, run, explore) = left_behind(&w).await;
    // Off by default: the first pass leaves them.
    w.reconciler("r2").pass().await.unwrap();
    assert_eq!(lifecycle(&w), ["create sess-1"]);

    let r = w.reconciler_with("r3", |c| c.session_sweep = SessionSweep::Log);
    let found = r.sweep(&root, SessionSweep::Log).await.unwrap();
    assert_eq!(
        found,
        [
            Swept {
                run: run.clone(),
                step: 0,
                session: explore.clone(),
                status: "running".into(),
            },
            Swept {
                run: run.clone(),
                step: 0,
                session: "sess-1".into(),
                status: "launching".into(),
            },
        ]
    );
    r.pass().await.unwrap();
    assert_eq!(lifecycle(&w), ["create sess-1"], "log archives nothing");
    // The children are recorded, though.
    let s = session_of(&w.factory.run(&root, &run).await.unwrap(), 0);
    assert_eq!(s.children[0].session_id, explore);
    assert!(!s.archived);
}

#[tokio::test]
async fn the_sweep_archives_and_is_idempotent() {
    let w = World::new().await;
    let (root, run, explore) = left_behind(&w).await;
    w.reconciler_with("r2", |c| c.session_sweep = SessionSweep::Archive)
        .pass()
        .await
        .unwrap();
    assert_eq!(
        lifecycle(&w),
        [
            "create sess-1".to_owned(),
            format!("archive {explore}"),
            "archive sess-1".into(),
        ]
    );
    let s = session_of(&w.factory.run(&root, &run).await.unwrap(), 0);
    assert!(s.archived && s.children[0].archived);

    // A restart sweeps again and finds nothing.
    let again = w.reconciler_with("r3", |c| c.session_sweep = SessionSweep::Archive);
    assert!(
        again
            .sweep(&root, SessionSweep::Archive)
            .await
            .unwrap()
            .is_empty()
    );
    again.pass().await.unwrap();
    assert_eq!(lifecycle(&w).len(), 3);
}
