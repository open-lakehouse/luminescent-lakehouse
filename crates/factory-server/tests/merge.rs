//! A reviewed PR waiting on a person's merge reaches the inbox, and a
//! review escalation can be taken over (#433). Passes driven by hand on the
//! fake driver and code host.

use factory_core::Factory;
use factory_core::condition;
use factory_core::driver::fake::Call;
use factory_proto::workgraph::v1 as wg;
use factory_server::reconciler::Reconciler;

mod common;

use common::*;

const PR: &str = "https://github.com/open-lakehouse/luminescent-lakehouse/pull/7";
const MERGE: wg::AttentionKind = wg::AttentionKind::ATTENTION_KIND_MERGE;
const ESCALATION: wg::AttentionKind = wg::AttentionKind::ATTENTION_KIND_REVIEW_ESCALATION;

/// A task run to its review: implementing, a PR, the review session
/// started. Returns the root, the task and the reconciler.
async fn in_review(w: &World) -> (String, String, Reconciler) {
    let f = &w.factory;
    let root = plan(f).await;
    let t = add_task(f, &root, "Build it", REPO).await;
    execute(f, &root).await;
    let r = w.reconciler("r1");
    w.host.set_branch(REPO, "main", "abc123");
    r.pass().await.unwrap();
    w.driver.turn("sess-1");
    w.driver.open_pr("sess-1", PR);
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    assert_eq!(run_of(f, &root, &t).await.stage, "in_review");
    (root, t, r)
}

/// [`in_review`], then a passing verdict: the run waits on the merge.
async fn awaiting_merge(w: &World) -> (String, String, Reconciler) {
    let (root, t, r) = in_review(w).await;
    let f = &w.factory;
    let run = run_of(f, &root, &t).await;
    verdict(f, &t, &run.r#ref, 1, true).await;
    r.pass().await.unwrap();
    assert_eq!(run_of(f, &root, &t).await.stage, "awaiting_merge");
    (root, t, r)
}

async fn condition_of(f: &Factory, root: &str, node: &str, kind: &str) -> Option<wg::Condition> {
    f.graph(root)
        .await
        .unwrap()
        .graph
        .nodes
        .into_iter()
        .find(|n| n.r#ref == node)?
        .status
        .into_option()?
        .conditions
        .into_iter()
        .find(|c| c.r#type == kind)
}

#[tokio::test]
async fn a_merge_wait_raises_one_item_that_merging_resolves() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = awaiting_merge(&w).await;

    let cond = condition_of(f, &root, &t, condition::AWAITING_MERGE)
        .await
        .expect("AwaitingMerge");
    assert_eq!(cond.message, format!("ready to merge: {PR}"));
    assert!(
        condition_of(f, &root, &t, condition::AWAITING_GATE)
            .await
            .is_none()
    );

    r.pass().await.unwrap();
    let items = attention(f, &root, MERGE).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].summary, format!("ready to merge: {PR}"));
    assert!(!items[0].resolved);
    // Not again on the next pass.
    r.pass().await.unwrap();
    assert_eq!(attention(f, &root, MERGE).await.len(), 1);

    w.host.merge(PR);
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(
        run.state.as_known(),
        Some(wg::RunState::RUN_STATE_COMPLETED)
    );
    let item = &attention(f, &root, MERGE).await[0];
    assert!(item.resolved && item.applied);
    assert_eq!(item.resolution, "merged");
    assert!(item.resolved_by.is_empty(), "nobody resolved it");
}

#[tokio::test]
async fn a_dismissed_merge_item_isnt_raised_again() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, _, r) = awaiting_merge(&w).await;
    r.pass().await.unwrap();
    let item = attention(f, &root, MERGE).await.remove(0);
    f.resolve_attention(&item.r#ref, "dismiss", "", &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    assert_eq!(attention(f, &root, MERGE).await.len(), 1);
}

#[tokio::test]
async fn a_canceled_merge_wait_dismisses_its_item() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = awaiting_merge(&w).await;
    r.pass().await.unwrap();
    let mut run = run_of(f, &root, &t).await;
    run.state = wg::RunState::RUN_STATE_CANCELED.into();
    f.put_run(&run, &who()).await.unwrap();
    r.pass().await.unwrap();
    let item = &attention(f, &root, MERGE).await[0];
    assert!(item.resolved && item.applied);
    assert_eq!(item.resolution, "dismiss");
}

/// The run [`in_review`] escalated, as `task.v1` leaves it after K rounds:
/// its stage `escalated` and an open escalation item.
async fn escalated(w: &World) -> (String, String, Reconciler, wg::Attention) {
    let (root, t, r) = in_review(w).await;
    let f = &w.factory;
    let mut run = run_of(f, &root, &t).await;
    run.stage = "escalated".into();
    f.put_run(&run, &who()).await.unwrap();
    let item = f
        .raise_attention(
            wg::Attention {
                kind: ESCALATION.into(),
                node: t.clone(),
                run: run.r#ref.clone(),
                summary: "3 review round(s) without a pass on Build it".into(),
                ..Default::default()
            },
            &who(),
        )
        .await
        .unwrap();
    r.pass().await.unwrap();
    assert!(
        attention(f, &root, MERGE).await.is_empty(),
        "an escalated run's item asks"
    );
    (root, t, r, item)
}

#[tokio::test]
async fn a_taken_over_escalation_waits_on_the_persons_merge() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r, item) = escalated(&w).await;
    let reviews = w.driver.created().len();

    f.resolve_attention(&item.r#ref, "take_over", "", &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(run.stage, "awaiting_merge");
    assert!(session_of(&run, 0).stopped, "the implementer stopped");
    assert!(w.driver.calls().contains(&Call::Stop {
        session: "sess-1".into()
    }));
    let item = &attention(f, &root, ESCALATION).await[0];
    assert!(item.applied);
    assert_eq!(item.resolution, "take_over");

    // The person merges: no merge item for them, no more reviews.
    r.pass().await.unwrap();
    assert!(attention(f, &root, MERGE).await.is_empty());
    w.host.merge(PR);
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(
        run.state.as_known(),
        Some(wg::RunState::RUN_STATE_COMPLETED)
    );
    assert_eq!(w.driver.created().len(), reviews, "no review round more");
}

#[tokio::test]
async fn an_escalation_resolves_itself_when_its_run_completes() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r, _) = escalated(&w).await;
    w.host.merge(PR);
    r.pass().await.unwrap();
    assert_eq!(
        run_of(f, &root, &t).await.state.as_known(),
        Some(wg::RunState::RUN_STATE_COMPLETED)
    );
    let item = &attention(f, &root, ESCALATION).await[0];
    assert!(item.resolved && item.applied);
    assert_eq!(item.resolution, "merged");
}
