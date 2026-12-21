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

/// The driver's stops, archives, deletes and interrupts, in order.
fn lifecycle(w: &World) -> Vec<String> {
    w.driver
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            Call::Stop { session } => Some(format!("stop {session}")),
            Call::Archive { session } => Some(format!("archive {session}")),
            Call::Delete {
                session,
                delete_branch,
            } => Some(if delete_branch {
                format!("delete {session} with its branch")
            } else {
                format!("delete {session}")
            }),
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
/// awaits its merge; the merge completes the run, which ends every session,
/// each step's sub-agents before the step's own. Each works in a worktree
/// of its own, deleted with the session and its branch: the implementer's
/// once its PR merged, the reviewer's scratch one in any case.
#[tokio::test]
async fn sessions_stop_when_nothing_waits_and_are_archived_when_the_run_ends() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    // A busy sub-agent holds the implementing stage: it finishes first.
    w.driver.idle(&explore);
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
            format!("delete {explore}"),
            "delete sess-1 with its branch".into(),
            format!("delete {checker}"),
            "delete sess-2 with its branch".into(),
        ]
    );
    let (implement, review) = (session_of(&run, 0), session_of(&run, 1));
    assert!(implement.archived && review.archived);
    assert!(implement.children[0].deleted && review.children[0].deleted);
    for s in [&implement, &review] {
        assert_eq!(
            s.cleanup.as_known(),
            Some(wg::SessionCleanup::SESSION_CLEANUP_DELETED)
        );
    }
    for id in ["sess-1", "sess-2"] {
        let worktree = w.driver.worktree(id).unwrap();
        assert!(!worktree.present && !worktree.branch_present, "{id}");
    }
    // A gone child stays recorded.
    assert_eq!(implement.children.len(), 1);
    r.pass().await.unwrap();
    assert_eq!(lifecycle(&w).len(), 8, "cleaned up once");
}

/// Changes requested: the reviewer is stopped, and the fix round's message
/// names the branch, since the implementer may restart on a fresh clone:
/// the PR's head, which the agent may have renamed from the branch
/// Omnigent created (#390).
#[tokio::test]
async fn a_fix_round_names_the_branch_to_check_out() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.host.update(PR, |p| {
        p.head = "feat/renamed".into();
        p.head_sha = "a1".into();
    });
    to_review(&w, &r).await;
    let run = run_of(f, &root, &t).await;
    verdict(f, &t, &run.r#ref, 1, false).await;
    r.pass().await.unwrap();

    let run = run_of(f, &root, &t).await;
    assert_eq!(run.stage, "fixing");
    assert_eq!(lifecycle(&w)[2..], ["stop sess-2"]);
    let created = session_of(&run, 0).spec.into_option().unwrap().branch;
    let sent = w.driver.session("sess-1").unwrap().sent;
    let fix = sent.last().unwrap();
    assert!(fix.contains("Check out `feat/renamed`"), "{fix}");
    assert!(
        created.is_empty() || !fix.contains(&format!("`{created}`")),
        "{fix}"
    );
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
    // Idle without a PR, its sub-agent too: the attempt stalls and is
    // retried.
    w.driver.idle(&explore);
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
    w.driver.idle(&explore);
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

/// A run in its fix round whose implementer handed the findings to a
/// sub-agent and ended its turn: the sub-agent is still writing the fix.
/// Returns the run's ref and the sub-agent's session.
async fn mid_fix(
    w: &World,
    root: &str,
    t: &str,
    r: &factory_server::reconciler::Reconciler,
) -> (String, String) {
    let f = &w.factory;
    w.host.update(PR, |p| {
        p.head = "feat/x".into();
        p.head_sha = "a1".into();
    });
    to_review(w, r).await;
    let run = run_of(f, root, t).await;
    verdict(f, t, &run.r#ref, 1, false).await;
    r.pass().await.unwrap();
    assert_eq!(run_of(f, root, t).await.stage, "fixing");
    // The follow-up turn: it dispatches the fix and ends.
    w.driver.turn("sess-1");
    let fixer = w.driver.spawn_child("sess-1", "implementer");
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    let run = run_of(f, root, t).await;
    assert_eq!(run.stage, "fixing", "the round waits for the sub-agent");
    (run.r#ref, fixer)
}

/// #390: the fix round ends when the PR's head moves, not when the
/// implementer's turn does; a moved head starts the next review.
#[tokio::test]
async fn a_fix_round_waits_for_the_head_to_move() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let (_, fixer) = mid_fix(&w, &root, &t, &r).await;
    // The sub-agent finishes without pushing: still waiting, in the grace.
    w.driver.idle(&fixer);
    r.pass().await.unwrap();
    assert_eq!(run_of(f, &root, &t).await.stage, "fixing");
    assert_eq!(
        w.driver.created().len(),
        2,
        "no review of an unchanged head"
    );
    // Its push lands.
    w.host.update(PR, |p| p.head_sha = "b2".into());
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(run.stage, "in_review");
    let state: wg::TaskReviews = factory_core::executor::executor_state(&run);
    assert_eq!(state.heads[0].sha, "b2");
    assert_eq!(state.rounds.len(), 2);
}

/// A head that never moves stalls the run by the idle rule, counted from
/// when the last of the session tree went quiet.
#[tokio::test]
async fn an_unchanged_head_stalls_after_the_grace() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let (run_ref, fixer) = mid_fix(&w, &root, &t, &r).await;
    let start = w.clock.load(std::sync::atomic::Ordering::SeqCst);
    w.at(start + 300);
    w.driver.idle(&fixer);
    r.pass().await.unwrap();
    w.at(start + 601);
    r.pass().await.unwrap();
    assert_eq!(run_of(f, &root, &t).await.stage, "fixing", "quiet for 301s");
    w.at(start + 300 + 601);
    r.pass().await.unwrap();
    let old = f.run(&root, &run_ref).await.unwrap();
    assert_eq!(
        old.error,
        "the implementing session went idle without changing the PR(s)"
    );
}

/// `RetryRun` while a sub-agent is mid-fix waits for it, then ends the
/// attempt. The next attempt carries the PR and the open findings.
#[tokio::test]
async fn a_retry_waits_for_a_busy_sub_agent() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let (run_ref, fixer) = mid_fix(&w, &root, &t, &r).await;
    let run = f.run(&root, &run_ref).await.unwrap();
    runs::retry(f, &root, &run, "retried", &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    let held = f.run(&root, &run_ref).await.unwrap();
    assert!(runs::is_live(&held), "held while the sub-agent works");
    assert_eq!(held.retry_requested, "retried");
    assert!(!lifecycle(&w).iter().any(|c| c.starts_with("interrupt")));
    assert!(!session_of(&held, 0).children[0].archived);

    w.driver.idle(&fixer);
    r.pass().await.unwrap();
    let old = f.run(&root, &run_ref).await.unwrap();
    assert_eq!(old.state.as_known(), Some(wg::RunState::RUN_STATE_FAILED));
    assert!(session_of(&old, 0).children[0].archived);
    let next = run_of(f, &root, &t).await;
    assert_eq!(next.attempt, 2);
    let carried: Vec<&str> = factory_core::executor::pull_requests(&next)
        .iter()
        .map(|p| p.url.as_str())
        .collect();
    assert_eq!(carried, [PR], "the next attempt starts with the open PR");

    r.pass().await.unwrap();
    let prompt = w.driver.created().last().unwrap().prompt.clone();
    assert!(prompt.contains("## Continuing"), "{prompt}");
    assert!(
        prompt.contains(&format!("- {PR} (branch `feat/x`)")),
        "{prompt}"
    );
    assert!(prompt.contains("rename the thing"), "{prompt}");
}

/// A sub-agent that never finishes holds a retry for `RETRY_DRAIN_GRACE`
/// at most.
#[tokio::test]
async fn a_retry_waits_at_most_the_grace() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let (run_ref, _) = mid_fix(&w, &root, &t, &r).await;
    let run = f.run(&root, &run_ref).await.unwrap();
    let asked = runs::retry(f, &root, &run, "retried", &who())
        .await
        .unwrap();
    let at = asked.retry_requested_at.as_option().unwrap().seconds;
    w.at(at + 60);
    r.pass().await.unwrap();
    assert!(runs::is_live(&f.run(&root, &run_ref).await.unwrap()));
    w.at(at + factory_server::reconciler::RETRY_DRAIN_GRACE.num_seconds());
    r.pass().await.unwrap();
    let old = f.run(&root, &run_ref).await.unwrap();
    assert_eq!(old.state.as_known(), Some(wg::RunState::RUN_STATE_FAILED));
    assert!(session_of(&old, 0).children[0].archived);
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

/// A canceled run with an open PR keeps its implementer's worktree and
/// branch: the branch may hold commits the PR doesn't have yet.
#[tokio::test]
async fn a_canceled_run_with_an_open_pr_keeps_its_branch() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.driver.open_pr("sess-1", PR);
    r.pass().await.unwrap();
    let mut run = run_of(f, &root, &t).await;
    run.state = wg::RunState::RUN_STATE_CANCELED.into();
    f.put_run(&run, &who()).await.unwrap();
    r.pass().await.unwrap();
    assert_eq!(
        lifecycle(&w)[1..],
        ["interrupt sess-1".to_owned(), "archive sess-1".into()]
    );
    let s = session_of(&run_of(f, &root, &t).await, 0);
    assert_eq!(
        s.cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_KEPT)
    );
    let worktree = w.driver.worktree("sess-1").unwrap();
    assert!(worktree.present && worktree.branch_present);
    r.pass().await.unwrap();
    assert_eq!(
        lifecycle(&w).len(),
        3,
        "nothing more while the node isn't done"
    );
}

/// A retried attempt's worktree and branch are kept, and go once a later
/// attempt of the node merges: its PRs are merged then.
#[tokio::test]
async fn a_kept_branch_goes_once_the_node_completes() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    // Idle without a PR: the attempt stalls and is retried.
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    let first = f
        .runs(&root)
        .await
        .unwrap()
        .into_iter()
        .find(|x| x.attempt == 1)
        .unwrap();
    assert_eq!(
        session_of(&first, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_KEPT)
    );
    assert!(w.driver.worktree("sess-1").unwrap().present);

    // The second attempt (sess-2) opens its PR, passes review, and merges.
    w.driver.turn("sess-2");
    w.driver.open_pr("sess-2", PR);
    w.driver.idle("sess-2");
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(run.attempt, 2);
    verdict(f, &t, &run.r#ref, 1, true).await;
    r.pass().await.unwrap();
    w.host.merge(PR);
    r.pass().await.unwrap();
    assert_eq!(
        run_of(f, &root, &t).await.state.as_known(),
        Some(wg::RunState::RUN_STATE_COMPLETED)
    );
    assert!(!w.driver.worktree("sess-2").unwrap().present);
    // The next pass deletes the first attempt's too.
    r.pass().await.unwrap();
    let first = f.run(&root, &first.r#ref).await.unwrap();
    assert_eq!(
        session_of(&first, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_DELETED)
    );
    let worktree = w.driver.worktree("sess-1").unwrap();
    assert!(!worktree.present && !worktree.branch_present);
    let deletes = lifecycle(&w)
        .into_iter()
        .filter(|c| c.starts_with("delete"))
        .count();
    r.pass().await.unwrap();
    assert_eq!(
        lifecycle(&w)
            .into_iter()
            .filter(|c| c.starts_with("delete"))
            .count(),
        deletes,
        "deleted once"
    );
}

/// A session whose host is offline when its run ends waits for the host:
/// Omnigent can't remove a worktree on a host it can't reach.
#[tokio::test]
async fn cleanup_waits_for_an_offline_host() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    to_review(&w, &r).await;
    let run = run_of(f, &root, &t).await;
    verdict(f, &t, &run.r#ref, 1, true).await;
    r.pass().await.unwrap();
    w.driver.host_offline("host-local");
    w.host.merge(PR);
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(
        run.state.as_known(),
        Some(wg::RunState::RUN_STATE_COMPLETED)
    );
    assert_eq!(
        session_of(&run, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_PENDING)
    );
    assert!(w.driver.worktree("sess-1").unwrap().present);
    assert!(
        !lifecycle(&w).iter().any(|c| c.starts_with("delete")),
        "{:?}",
        lifecycle(&w)
    );

    // A restarted reconciler finds the pending cleanup in the record.
    w.driver.host_online("host-local");
    let r2 = w.reconciler("r2");
    r2.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(
        session_of(&run, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_DELETED)
    );
    let worktree = w.driver.worktree("sess-1").unwrap();
    assert!(!worktree.present && !worktree.branch_present);
}

/// A managed sandbox's session has no worktree on a host: its run's end
/// archives it, merged or not, and its prompt says nothing about one. (The
/// reviewer's `decide` places it on the host.)
#[tokio::test]
async fn a_managed_sessions_run_end_archives_it() {
    let yaml = EXAMPLE.replace("  environment: local\n", "  environment: sandbox\n");
    assert_ne!(yaml, EXAMPLE);
    let w = World::with_registry(&yaml).await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let req = &w.driver.created()[0];
    assert!(matches!(
        req.target,
        factory_core::driver::Target::Managed { .. }
    ));
    assert!(!req.prompt.contains("## Workspace"), "{}", req.prompt);
    to_review(&w, &r).await;
    let run = run_of(f, &root, &t).await;
    verdict(f, &t, &run.r#ref, 1, true).await;
    r.pass().await.unwrap();
    w.host.merge(PR);
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(
        run.state.as_known(),
        Some(wg::RunState::RUN_STATE_COMPLETED)
    );
    assert!(!lifecycle(&w).iter().any(|c| c.starts_with("delete sess-1")));
    assert!(lifecycle(&w).contains(&"archive sess-1".to_owned()));
    assert_eq!(
        session_of(&run, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_ARCHIVED)
    );
}
