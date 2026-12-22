//! A task whose run is canceled with no retry, and the worktrees ended runs
//! keep (docs/factory/operating.md, "A canceled task" and "Worktrees and
//! branches on a connected host"), on the fake driver.

use factory_core::driver::fake::Call;
use factory_core::lifecycle;
use factory_core::schema::BLOCKED_BY;
use factory_proto::workgraph::v1 as wg;
use factory_server::reconciler::Reconciler;
use factory_server::runs;

mod common;

use common::*;

const PR: &str = "https://github.com/open-lakehouse/luminescent-lakehouse/pull/7";

const STALLED: wg::AttentionKind = wg::AttentionKind::ATTENTION_KIND_STALLED;
const CLEANUP: wg::AttentionKind = wg::AttentionKind::ATTENTION_KIND_CLEANUP;

async fn plan_phase(f: &factory_core::Factory, root: &str) -> wg::PlanPhase {
    lifecycle::phase(&f.plan_state(root).await.unwrap())
}

/// Cancel the node's run, as `CancelRun` does.
async fn cancel(f: &factory_core::Factory, root: &str, node: &str) {
    let mut run = run_of(f, root, node).await;
    run.state = wg::RunState::RUN_STATE_CANCELED.into();
    run.error = "canceled".into();
    f.put_run(&run, &who()).await.unwrap();
}

/// The driver's deletes with a branch, by session.
fn branch_deletes(w: &World) -> Vec<String> {
    w.driver
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            Call::Delete {
                session,
                delete_branch: true,
            } => Some(session),
            _ => None,
        })
        .collect()
}

/// A plan with tasks `titles`, each `blocked_by` the one before when
/// `chained`, executing, past the reconciler's first pass: the first task's
/// implementer is `sess-1`.
async fn started(w: &World, titles: &[&str], chained: bool) -> (String, Vec<String>, Reconciler) {
    let f = &w.factory;
    let root = plan(f).await;
    let mut tasks = Vec::new();
    for title in titles {
        tasks.push(add_task(f, &root, title, REPO).await);
    }
    if chained {
        for pair in tasks.windows(2) {
            let edge = wg::Edge {
                kind: BLOCKED_BY.into(),
                from: pair[1].clone(),
                to: pair[0].clone(),
                ..Default::default()
            };
            f.add_edge(&edge, &who()).await.unwrap();
        }
    }
    execute(f, &root).await;
    let r = w.reconciler("r1");
    r.pass().await.unwrap();
    w.driver.turn("sess-1");
    (root, tasks, r)
}

/// A canceled task that nothing waits on is dropped, so the plan finishes.
/// Its worktree had no PR, so nothing shows its commits are on the remote:
/// the plan's end asks once whether to delete it, and accepting does.
#[tokio::test]
async fn a_canceled_task_is_dropped_and_its_worktree_asked_about() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, tasks, r) = started(&w, &["Build it"], false).await;
    cancel(f, &root, &tasks[0]).await;
    r.pass().await.unwrap();

    assert_eq!(phase(f, &tasks[0]).await, wg::Phase::PHASE_DROPPED);
    assert_eq!(plan_phase(f, &root).await, wg::PlanPhase::PLAN_PHASE_DONE);
    let run = run_of(f, &root, &tasks[0]).await;
    assert_eq!(
        session_of(&run, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_KEPT)
    );
    assert!(w.driver.worktree("sess-1").unwrap().branch_present);
    assert!(branch_deletes(&w).is_empty(), "no PR: not deleted unasked");

    r.pass().await.unwrap();
    let items = attention(f, &root, CLEANUP).await;
    assert_eq!(items.len(), 1, "asked once: {items:?}");
    assert_eq!(items[0].run, run.r#ref);
    assert!(
        items[0].summary.contains("host-local"),
        "{}",
        items[0].summary
    );
    // No workspace API: it says it couldn't tell, not that there are changes.
    assert!(
        items[0].summary.contains("couldn't tell") && !items[0].summary.contains("has changes"),
        "{}",
        items[0].summary
    );

    f.resolve_attention(&items[0].r#ref, "accept", "", &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    assert_eq!(branch_deletes(&w), ["sess-1"]);
    let worktree = w.driver.worktree("sess-1").unwrap();
    assert!(!worktree.present && !worktree.branch_present);
    let run = run_of(f, &root, &tasks[0]).await;
    assert_eq!(
        session_of(&run, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_DELETED)
    );
    r.pass().await.unwrap();
    assert_eq!(attention(f, &root, CLEANUP).await.len(), 1);
    assert_eq!(branch_deletes(&w).len(), 1, "deleted once");
}

/// Dismissing the cleanup item keeps the worktree, and isn't asked again.
#[tokio::test]
async fn a_dismissed_cleanup_keeps_the_worktree() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, tasks, r) = started(&w, &["Build it"], false).await;
    cancel(f, &root, &tasks[0]).await;
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    let items = attention(f, &root, CLEANUP).await;
    f.resolve_attention(&items[0].r#ref, "dismiss", "", &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    assert_eq!(attention(f, &root, CLEANUP).await.len(), 1);
    assert!(w.driver.worktree("sess-1").unwrap().branch_present);
    assert!(branch_deletes(&w).is_empty());
}

/// An accepted cleanup waits for an offline host, then deletes.
#[tokio::test]
async fn an_accepted_cleanup_waits_for_an_offline_host() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, tasks, r) = started(&w, &["Build it"], false).await;
    cancel(f, &root, &tasks[0]).await;
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    let items = attention(f, &root, CLEANUP).await;
    w.driver.host_offline("host-local");
    f.resolve_attention(&items[0].r#ref, "accept", "", &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    assert!(branch_deletes(&w).is_empty());
    assert!(w.driver.worktree("sess-1").unwrap().present);

    w.driver.host_online("host-local");
    r.pass().await.unwrap();
    assert_eq!(branch_deletes(&w), ["sess-1"]);
    assert!(!w.driver.worktree("sess-1").unwrap().present);
}

/// A canceled run whose PR merges later: the PR is polled after the run
/// ended, and once it's merged, the worktree and branch go unasked.
#[tokio::test]
async fn a_canceled_runs_worktree_goes_once_its_pr_merges() {
    let w = World::new().await;
    let f = &w.factory;
    // A second task keeps the plan executing.
    let (root, tasks, r) = started(&w, &["Build it", "Build more"], false).await;
    w.driver.open_pr("sess-1", PR);
    r.pass().await.unwrap();
    cancel(f, &root, &tasks[0]).await;
    r.pass().await.unwrap();
    let canceled = run_of(f, &root, &tasks[0]).await;
    assert_eq!(
        session_of(&canceled, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_KEPT)
    );
    r.pass().await.unwrap();
    assert!(!branch_deletes(&w).contains(&"sess-1".to_owned()));

    w.host.merge(PR);
    r.pass().await.unwrap();
    assert!(branch_deletes(&w).contains(&"sess-1".to_owned()));
    let canceled = f.run(&root, &canceled.r#ref).await.unwrap();
    assert_eq!(
        session_of(&canceled, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_DELETED)
    );
    assert!(attention(f, &root, CLEANUP).await.is_empty());
}

/// A canceled task that another waits on isn't dropped, which would start
/// the other without its work: one `stalled` item asks, and `drop` drops it.
#[tokio::test]
async fn a_canceled_blocker_asks_and_drop_drops_it() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, tasks, r) = started(&w, &["Build it", "Ship it"], true).await;
    assert_eq!(f.runs(&root).await.unwrap().len(), 1, "the second waits");
    cancel(f, &root, &tasks[0]).await;
    r.pass().await.unwrap();
    r.pass().await.unwrap();

    assert_eq!(phase(f, &tasks[0]).await, wg::Phase::PHASE_APPROVED);
    assert_eq!(
        plan_phase(f, &root).await,
        wg::PlanPhase::PLAN_PHASE_EXECUTING
    );
    let items = attention(f, &root, STALLED).await;
    assert_eq!(items.len(), 1, "raised once: {items:?}");
    assert!(items[0].summary.contains("Ship it"), "{}", items[0].summary);

    f.resolve_attention(&items[0].r#ref, "drop", "", &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    assert_eq!(phase(f, &tasks[0]).await, wg::Phase::PHASE_DROPPED);
    r.pass().await.unwrap();
    let next = run_of(f, &root, &tasks[1]).await;
    assert_eq!(next.attempt, 1, "the waiting task starts");
}

/// Dismissing a canceled blocker's item leaves it as it is, and it isn't
/// raised again; retrying it starts the next attempt.
#[tokio::test]
async fn a_canceled_blocker_dismissed_stays_and_retry_runs_it() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, tasks, r) = started(&w, &["Build it", "Ship it"], true).await;
    cancel(f, &root, &tasks[0]).await;
    r.pass().await.unwrap();
    let items = attention(f, &root, STALLED).await;
    f.resolve_attention(&items[0].r#ref, "dismiss", "", &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    assert_eq!(attention(f, &root, STALLED).await.len(), 1, "not again");
    assert_eq!(phase(f, &tasks[0]).await, wg::Phase::PHASE_APPROVED);

    let run = run_of(f, &root, &tasks[0]).await;
    runs::retry(f, &root, &run, "again", &who()).await.unwrap();
    assert_eq!(run_of(f, &root, &tasks[0]).await.attempt, 2);
}

/// A last attempt that failed raises its `stalled` item, which `drop`
/// resolves too: the plan finishes without the node.
#[tokio::test]
async fn a_failed_last_attempt_can_be_dropped() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, tasks, r) = started(&w, &["Build it"], false).await;
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    let retry = run_of(f, &root, &tasks[0]).await;
    let session = session_of(&retry, 0).session_id;
    w.driver.turn(&session);
    w.driver.idle(&session);
    r.pass().await.unwrap();
    let items = attention(f, &root, STALLED).await;
    assert_eq!(items.len(), 1);
    assert_eq!(
        plan_phase(f, &root).await,
        wg::PlanPhase::PLAN_PHASE_EXECUTING
    );

    f.resolve_attention(&items[0].r#ref, "drop", "", &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    assert_eq!(phase(f, &tasks[0]).await, wg::Phase::PHASE_DROPPED);
    assert_eq!(plan_phase(f, &root).await, wg::PlanPhase::PLAN_PHASE_DONE);
}

/// Retrying a dropped node's run takes the drop back while the plan
/// executes, and is refused once the plan has ended.
#[tokio::test]
async fn retrying_a_dropped_node_approves_it_again() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, tasks, r) = started(&w, &["Build it", "Build more"], false).await;
    cancel(f, &root, &tasks[0]).await;
    r.pass().await.unwrap();
    assert_eq!(phase(f, &tasks[0]).await, wg::Phase::PHASE_DROPPED);
    assert_eq!(
        plan_phase(f, &root).await,
        wg::PlanPhase::PLAN_PHASE_EXECUTING
    );

    let run = run_of(f, &root, &tasks[0]).await;
    runs::retry(f, &root, &run, "again", &who()).await.unwrap();
    assert_eq!(phase(f, &tasks[0]).await, wg::Phase::PHASE_APPROVED);
    assert_eq!(run_of(f, &root, &tasks[0]).await.attempt, 2);
}

#[tokio::test]
async fn retrying_a_dropped_node_of_an_ended_plan_is_refused() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, tasks, r) = started(&w, &["Build it"], false).await;
    cancel(f, &root, &tasks[0]).await;
    r.pass().await.unwrap();
    assert_eq!(plan_phase(f, &root).await, wg::PlanPhase::PLAN_PHASE_DONE);
    let run = run_of(f, &root, &tasks[0]).await;
    let err = runs::retry(f, &root, &run, "again", &who())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("isn't executing"), "{err}");
}

/// A task canceled while its PR is open (`sha` its head on the code host),
/// with its implementer's worktree read as `changed` uncommitted files and
/// `unpushed` commits past the PR's head: the plan is done.
async fn canceled_with_open_pr(
    w: &World,
    changed: u32,
    unpushed: u32,
) -> (String, String, Reconciler) {
    let f = &w.factory;
    let (root, tasks, r) = started(w, &["Build it"], false).await;
    w.host.update(PR, |p| p.head_sha = "abc123".into());
    w.driver.open_pr("sess-1", PR);
    r.pass().await.unwrap();
    w.driver.worktree_is("sess-1", "abc123", changed, unpushed);
    cancel(f, &root, &tasks[0]).await;
    r.pass().await.unwrap();
    assert_eq!(plan_phase(f, &root).await, wg::PlanPhase::PLAN_PHASE_DONE);
    (root, tasks[0].clone(), r)
}

/// #437: a canceled task's worktree, clean at its open PR's head, holds
/// nothing the remote lacks: it goes with its branch, and nobody is asked.
#[tokio::test]
async fn a_clean_worktree_at_its_open_prs_head_goes_unasked() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, task, r) = canceled_with_open_pr(&w, 0, 0).await;
    let run = run_of(f, &root, &task).await;
    assert_eq!(
        session_of(&run, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_DELETED)
    );
    assert_eq!(branch_deletes(&w), ["sess-1"]);
    let worktree = w.driver.worktree("sess-1").unwrap();
    assert!(!worktree.present && !worktree.branch_present);
    // Compared against the PR's head.
    assert!(w.driver.calls().contains(&Call::WorktreeState {
        session: "sess-1".into(),
        base: "abc123".into(),
    }));
    r.pass().await.unwrap();
    assert!(attention(f, &root, CLEANUP).await.is_empty());
}

/// A worktree with a commit the remote lacks, or uncommitted changes, is
/// kept, and the plan's end asks about it, once.
#[tokio::test]
async fn unpushed_work_keeps_the_worktree_and_asks() {
    for (changed, unpushed) in [(0, 1), (2, 0)] {
        let w = World::new().await;
        let f = &w.factory;
        let (root, task, r) = canceled_with_open_pr(&w, changed, unpushed).await;
        let run = run_of(f, &root, &task).await;
        assert_eq!(
            session_of(&run, 0).cleanup.as_known(),
            Some(wg::SessionCleanup::SESSION_CLEANUP_KEPT),
            "{changed} changed, {unpushed} unpushed"
        );
        assert!(branch_deletes(&w).is_empty());
        r.pass().await.unwrap();
        r.pass().await.unwrap();
        let items = attention(f, &root, CLEANUP).await;
        assert_eq!(items.len(), 1, "{items:?}");
        assert!(w.driver.worktree("sess-1").unwrap().branch_present);
    }
}

/// #438: a cleanup left on a host Omnigent no longer knows can never be
/// acted on: it's recorded as such, and no item is raised for it, at this
/// start or the next.
#[tokio::test]
async fn a_cleanup_on_a_gone_host_raises_nothing() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, tasks, r) = started(&w, &["Build it"], false).await;
    // The host is registered again under another id (R1's old `local`).
    w.driver.forget_host("host-local");
    cancel(f, &root, &tasks[0]).await;
    r.pass().await.unwrap();
    assert_eq!(plan_phase(f, &root).await, wg::PlanPhase::PLAN_PHASE_DONE);
    for start in ["r2", "r3"] {
        let r = w.reconciler(start);
        r.pass().await.unwrap();
        r.pass().await.unwrap();
        assert!(attention(f, &root, CLEANUP).await.is_empty(), "{start}");
    }
    let run = run_of(f, &root, &tasks[0]).await;
    assert_eq!(
        session_of(&run, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_HOST_GONE)
    );
    assert!(branch_deletes(&w).is_empty());
}

/// An open cleanup item whose host goes away is resolved with the reason;
/// the sweep raises no second item for a run that has one, and none after
/// it's resolved, across server starts.
#[tokio::test]
async fn a_cleanup_item_is_raised_once_and_resolved_when_its_host_goes() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, tasks, r) = started(&w, &["Build it"], false).await;
    cancel(f, &root, &tasks[0]).await;
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    for start in ["r2", "r3"] {
        w.reconciler(start).pass().await.unwrap();
    }
    let items = attention(f, &root, CLEANUP).await;
    assert_eq!(items.len(), 1, "one item: {items:?}");
    assert!(!items[0].resolved);

    // Offline, for less than the cutoff: still waiting on a person.
    let t0 = 1_800_000_000;
    w.at(t0);
    w.driver.host_offline("host-local");
    r.pass().await.unwrap();
    assert!(!attention(f, &root, CLEANUP).await[0].resolved);
    // Offline past it: the host is taken as gone.
    w.at(t0 + factory_server::reconciler::HOST_GONE_AFTER.num_seconds());
    r.pass().await.unwrap();
    let items = attention(f, &root, CLEANUP).await;
    assert_eq!(items.len(), 1);
    assert!(items[0].resolved && items[0].applied, "{items:?}");
    assert!(items[0].comment.contains("is gone"), "{}", items[0].comment);
    let run = run_of(f, &root, &tasks[0]).await;
    assert_eq!(
        session_of(&run, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_HOST_GONE)
    );

    // Back, and two more starts: nothing new.
    w.driver.host_online("host-local");
    for start in ["r4", "r5"] {
        w.reconciler(start).pass().await.unwrap();
    }
    assert_eq!(attention(f, &root, CLEANUP).await.len(), 1);
    assert!(branch_deletes(&w).is_empty());
}

/// A deletion pending on an offline host (its PR merged meanwhile) whose
/// host Omnigent then forgets stops waiting: recorded as gone, never asked
/// about, and not tried again.
#[tokio::test]
async fn a_pending_cleanup_stops_waiting_once_its_host_is_gone() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, tasks, r) = started(&w, &["Build it"], false).await;
    w.driver.open_pr("sess-1", PR);
    r.pass().await.unwrap();
    cancel(f, &root, &tasks[0]).await;
    r.pass().await.unwrap();
    w.driver.host_offline("host-local");
    w.host.merge(PR);
    r.pass().await.unwrap();
    let run = run_of(f, &root, &tasks[0]).await;
    assert_eq!(
        session_of(&run, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_PENDING)
    );

    w.driver.forget_host("host-local");
    for start in ["r2", "r3"] {
        let r = w.reconciler(start);
        r.pass().await.unwrap();
        r.pass().await.unwrap();
    }
    let run = run_of(f, &root, &tasks[0]).await;
    assert_eq!(
        session_of(&run, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_HOST_GONE)
    );
    // The item raised while it was kept is resolved, with the reason.
    let items = attention(f, &root, CLEANUP).await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(items[0].resolved && items[0].comment.contains("is gone"));
    assert!(branch_deletes(&w).is_empty());
}

/// A task canceled with no PR, its implementer's branch never pushed: the
/// host can't compare against `origin/<branch>`, and its worktree reads as
/// `against_base` against the branch it was cut from (`origin/<base>`).
async fn canceled_without_a_pr(
    w: &World,
    against_base: factory_core::driver::WorktreeState,
) -> (String, String, Reconciler, String) {
    let f = &w.factory;
    let (root, tasks, r) = started(w, &["Build it"], false).await;
    let run = run_of(f, &root, &tasks[0]).await;
    let spec = session_of(&run, 0).spec.as_option().cloned().unwrap();
    assert!(!spec.base_branch.is_empty(), "the session records its base");
    assert_ne!(spec.base_branch, spec.branch);
    let base = format!("origin/{}", spec.base_branch);
    w.driver
        .worktree_against("sess-1", &format!("origin/{}", spec.branch), None);
    w.driver
        .worktree_against("sess-1", &base, Some(against_base));
    cancel(f, &root, &tasks[0]).await;
    r.pass().await.unwrap();
    assert_eq!(plan_phase(f, &root).await, wg::PlanPhase::PLAN_PHASE_DONE);
    (root, tasks[0].clone(), r, base)
}

/// #450: a canceled run with no PR whose change was already on its base
/// (its worktree clean, HEAD in `origin/<base>`) loses nothing when its
/// worktree goes: it's deleted with its branch, and nobody is asked.
#[tokio::test]
async fn a_no_pr_canceled_run_at_its_base_goes_unasked() {
    let w = World::new().await;
    let f = &w.factory;
    let at_base = factory_core::driver::WorktreeState {
        head: "def456".into(),
        changed: 0,
        unpushed: 0,
    };
    let (root, task, r, base) = canceled_without_a_pr(&w, at_base).await;
    let run = run_of(f, &root, &task).await;
    assert_eq!(
        session_of(&run, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_DELETED)
    );
    assert_eq!(branch_deletes(&w), ["sess-1"]);
    let worktree = w.driver.worktree("sess-1").unwrap();
    assert!(!worktree.present && !worktree.branch_present);
    assert!(w.driver.calls().contains(&Call::WorktreeState {
        session: "sess-1".into(),
        base,
    }));
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    assert!(attention(f, &root, CLEANUP).await.is_empty());
}

/// The same run with a commit of its own past its base keeps the
/// worktree, and the plan's end asks, saying it has changes.
#[tokio::test]
async fn a_no_pr_canceled_run_with_a_local_commit_still_asks() {
    let w = World::new().await;
    let f = &w.factory;
    let ahead = factory_core::driver::WorktreeState {
        head: "abc123".into(),
        changed: 0,
        unpushed: 1,
    };
    let (root, task, r, _) = canceled_without_a_pr(&w, ahead).await;
    let run = run_of(f, &root, &task).await;
    assert_eq!(
        session_of(&run, 0).cleanup.as_known(),
        Some(wg::SessionCleanup::SESSION_CLEANUP_KEPT)
    );
    assert!(branch_deletes(&w).is_empty());
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    let items = attention(f, &root, CLEANUP).await;
    assert_eq!(items.len(), 1, "{items:?}");
    let summary = &items[0].summary;
    assert!(
        summary.contains("has changes") && !summary.contains("couldn't tell"),
        "{summary}"
    );
    assert!(w.driver.worktree("sess-1").unwrap().branch_present);
}
