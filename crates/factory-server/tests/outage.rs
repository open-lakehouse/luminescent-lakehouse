//! A session that loses its runner without the factory stopping it: its
//! host went offline (a laptop asleep), or the runner died
//! (docs/factory/operating.md, "When the host goes offline"). Nobody
//! stepped in, so the run doesn't pause: it waits, and carries on.

use factory_core::driver::fake::Call;
use factory_proto::workgraph::v1 as wg;
use factory_server::reconciler::{OUTAGE_GRACE, Reconciler};

mod common;

use common::*;

const PR: &str = "https://github.com/open-lakehouse/luminescent-lakehouse/pull/7";

/// A task executing, its implementer `sess-1` running its first turn and
/// followed, at `t0`; and the host it runs on.
async fn started(w: &World, t0: i64) -> (String, String, Reconciler, String) {
    w.at(t0);
    let f = &w.factory;
    let root = plan(f).await;
    let t = add_task(f, &root, "Build it", REPO).await;
    execute(f, &root).await;
    let r = w.reconciler("r1");
    r.pass().await.unwrap();
    w.driver.turn("sess-1");
    r.pass().await.unwrap();
    let host = w
        .driver
        .session("sess-1")
        .unwrap()
        .snapshot
        .host_id
        .expect("the implementer runs on a connected host");
    (root, t, r, host)
}

fn state(run: &wg::Run) -> wg::RunState {
    run.state.as_known().unwrap()
}

fn offline(run: &wg::Run) -> Option<wg::HostOutage> {
    run.offline.as_option().cloned()
}

/// The conditions of `node` that hold, as `type/reason`.
async fn holds(w: &World, root: &str, node: &str) -> Vec<String> {
    w.factory
        .graph(root)
        .await
        .unwrap()
        .graph
        .nodes
        .iter()
        .find(|n| n.r#ref == node)
        .unwrap()
        .status
        .conditions
        .iter()
        .filter(|c| c.status)
        .map(|c| format!("{}/{}", c.r#type, c.reason))
        .collect()
}

async fn interventions(w: &World, root: &str) -> Vec<wg::Attention> {
    attention(
        &w.factory,
        root,
        wg::AttentionKind::ATTENTION_KIND_INTERVENTION,
    )
    .await
}

fn restarts(w: &World) -> Vec<Call> {
    w.driver
        .calls()
        .into_iter()
        .filter(|c| matches!(c, Call::Stop { .. } | Call::Send { .. }))
        .collect()
}

/// The laptop sleeps overnight: the run waits without pausing, nothing goes
/// to the inbox, the session's stale view moves nothing, and after the wake
/// the run carries on to review.
#[tokio::test]
async fn a_sleeping_host_holds_the_run_until_it_wakes() {
    let w = World::new().await;
    let t0 = 1_800_000_000;
    let (root, t, r, host) = started(&w, t0).await;
    w.driver.host_offline(&host);
    r.pass().await.unwrap();

    let run = run_of(&w.factory, &root, &t).await;
    assert_eq!(state(&run), wg::RunState::RUN_STATE_WORKING, "not paused");
    let out = offline(&run).expect("the outage is recorded");
    assert_eq!(
        (
            out.session_id.as_str(),
            out.host_id.as_str(),
            out.host_online,
            out.since.seconds
        ),
        ("sess-1", host.as_str(), false, t0)
    );
    assert!(interventions(&w, &root).await.is_empty());
    assert!(
        holds(&w, &root, &t)
            .await
            .contains(&"HostOffline/HostOffline".to_owned()),
        "{:?}",
        holds(&w, &root, &t).await
    );

    // Hours pass. The session reads idle with a PR the agent opened before
    // the host slept; the run neither moves on nor stalls, and its runner
    // isn't restarted while the host is away.
    w.driver.open_pr("sess-1", PR);
    w.driver.idle("sess-1");
    w.at(t0 + 8 * 3600);
    r.pass().await.unwrap();
    let run = run_of(&w.factory, &root, &t).await;
    assert_eq!(
        (state(&run), run.stage.as_str()),
        (wg::RunState::RUN_STATE_WORKING, "implementing")
    );
    assert_eq!(offline(&run).unwrap().since.seconds, t0, "keeps its start");
    assert_eq!(w.driver.created().len(), 1, "no reviewer, no retry");
    assert!(restarts(&w).is_empty());
    assert!(
        attention(&w.factory, &root, wg::AttentionKind::ATTENTION_KIND_STALLED)
            .await
            .is_empty()
    );

    w.driver.host_online(&host);
    r.pass().await.unwrap();
    let run = run_of(&w.factory, &root, &t).await;
    assert!(offline(&run).is_none());
    assert!(
        !holds(&w, &root, &t)
            .await
            .iter()
            .any(|c| c.starts_with("HostOffline"))
    );
    assert_eq!(run.stage, "in_review");
    assert!(interventions(&w, &root).await.is_empty());
}

/// A runner gone while its host stays online is waited on for the grace,
/// then restarted once: stopped and told to carry on, as a follow-up.
#[tokio::test]
async fn a_dead_runner_is_restarted_after_the_grace() {
    let w = World::new().await;
    let t0 = 1_800_000_000;
    let (root, t, r, _) = started(&w, t0).await;
    w.driver.runner_lost("sess-1");
    r.pass().await.unwrap();
    let run = run_of(&w.factory, &root, &t).await;
    assert_eq!(state(&run), wg::RunState::RUN_STATE_WORKING);
    assert!(offline(&run).unwrap().host_online);
    assert!(
        holds(&w, &root, &t)
            .await
            .contains(&"HostOffline/RunnerOffline".to_owned())
    );

    w.at(t0 + OUTAGE_GRACE.num_seconds() - 1);
    r.pass().await.unwrap();
    assert!(restarts(&w).is_empty(), "inside the grace");

    w.at(t0 + OUTAGE_GRACE.num_seconds());
    r.pass().await.unwrap();
    assert_eq!(
        restarts(&w),
        [
            Call::Stop {
                session: "sess-1".into()
            },
            Call::Send {
                session: "sess-1".into(),
                text: "The session's runner went away; carry on with the task".into(),
            },
        ]
    );
    let run = run_of(&w.factory, &root, &t).await;
    assert!(offline(&run).is_none());
    assert_eq!(session_of(&run, 0).follow_ups, 1);

    r.pass().await.unwrap();
    assert_eq!(restarts(&w).len(), 2, "once");
    assert!(interventions(&w, &root).await.is_empty());
}

/// A runner back inside the grace (a host reconnecting) isn't restarted.
#[tokio::test]
async fn a_runner_back_inside_the_grace_isnt_restarted() {
    let w = World::new().await;
    let t0 = 1_800_000_000;
    let (root, t, r, host) = started(&w, t0).await;
    w.driver.runner_lost("sess-1");
    r.pass().await.unwrap();
    w.at(t0 + 30);
    w.driver.host_online(&host);
    r.pass().await.unwrap();
    assert!(offline(&run_of(&w.factory, &root, &t).await).is_none());
    w.at(t0 + OUTAGE_GRACE.num_seconds() * 3);
    r.pass().await.unwrap();
    assert!(restarts(&w).is_empty());
}
