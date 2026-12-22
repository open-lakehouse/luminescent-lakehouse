//! A reviewed PR waiting on a person's merge reaches the inbox, and a
//! review escalation can be taken over (#433). Passes driven by hand on the
//! fake driver and code host. `RefreshPullRequests` re-reads the PRs on
//! demand (#451).

use std::sync::Arc;

use connectrpc::ErrorCode;
use connectrpc::client::{ClientConfig, HttpClient};
use factory_core::Factory;
use factory_core::codehost::CodeHost;
use factory_core::condition;
use factory_core::driver::fake::Call;
use factory_proto::connect_gen::factory::v1::FactoryServiceClient;
use factory_proto::v1;
use factory_proto::workgraph::v1 as wg;
use factory_server::FactoryApi;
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

/// factory.v1 over the world's factory on a port, re-reading PRs from
/// `host`.
async fn serve(w: &World, host: Option<Arc<dyn CodeHost>>) -> FactoryServiceClient<HttpClient> {
    let router =
        factory_server::api_router(FactoryApi::new(w.factory.clone()).with_code_host(host));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let uri = format!("http://{addr}").parse().unwrap();
    FactoryServiceClient::new(HttpClient::plaintext(), ClientConfig::new(uri))
}

fn refresh(run: &str) -> v1::RefreshPullRequestsRequest {
    v1::RefreshPullRequestsRequest {
        run: run.into(),
        ..Default::default()
    }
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

#[tokio::test]
async fn refreshing_a_runs_prs_finds_the_merge_before_the_next_poll() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = awaiting_merge(&w).await;
    r.pass().await.unwrap();
    assert!(!attention(f, &root, MERGE).await[0].resolved);
    let host: Arc<dyn CodeHost> = w.host.clone();
    let c = serve(&w, Some(host)).await;
    let run = run_of(f, &root, &t).await;

    // Nothing new on the code host: nothing written.
    let same = c
        .refresh_pull_requests(refresh(&run.r#ref))
        .await
        .unwrap()
        .into_owned();
    assert!(!same.changed);
    let stored = run_of(f, &root, &t).await;
    assert_eq!(
        (stored.artifacts, stored.updated_at),
        (run.artifacts.clone(), run.updated_at.clone())
    );

    w.host.merge(PR);
    let got = c
        .refresh_pull_requests(refresh(&run.r#ref))
        .await
        .unwrap()
        .into_owned();
    assert!(got.changed);
    let state = |run: &wg::Run| {
        factory_core::executor::pull_requests(run)
            .iter()
            .map(|p| p.state.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(state(&got.run), ["merged"]);
    assert_eq!(state(&run_of(f, &root, &t).await), ["merged"]);

    // The next pass acts on it, with no code host of its own to poll: the
    // run completes, and the merge resolves its item.
    w.reconciler_without_code_host("r1").pass().await.unwrap();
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
async fn refreshing_needs_a_code_host_and_a_run() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, _) = awaiting_merge(&w).await;
    let run = run_of(f, &root, &t).await;

    let err = serve(&w, None)
        .await
        .refresh_pull_requests(refresh(&run.r#ref))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition, "{err:?}");

    let host: Arc<dyn CodeHost> = w.host.clone();
    let c = serve(&w, Some(host)).await;
    let err = c.refresh_pull_requests(refresh("")).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument, "{err:?}");
    let err = c
        .refresh_pull_requests(refresh("mem:no-such-run"))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound, "{err:?}");
}
