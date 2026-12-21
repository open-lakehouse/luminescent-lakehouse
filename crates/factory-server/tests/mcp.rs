//! A session whose MCP client lost the factory's server (#410): Omnigent's
//! client doesn't reconnect once its connection fails (a factory-server
//! restart), so every later workgraph call fails. The factory restarts the
//! session, which gets a new runner and a new client
//! (docs/factory/operating.md, "When a session's workgraph MCP dies").

use factory_core::driver::fake::Call;
use factory_proto::workgraph::v1 as wg;
use factory_server::reconciler::{MCP_LOST, MCP_RESTARTS, Reconciler};

mod common;

use common::*;

const PR: &str = "https://github.com/open-lakehouse/luminescent-lakehouse/pull/7";

/// What the client raises once its lifecycle task failed.
const NO_SESSION: &str = "RuntimeError: MCP server 'workgraph' has no live session — call \
                          connect() before call_tool()";

/// What the runner tells the agent instead.
const MASKED: &str =
    "Request failed on the runner; see the runner log for details: ~/.omnigent/logs/runner.log";

/// A task executing, its implementer `sess-1` running its first turn and
/// followed, at `t0`.
async fn started(w: &World, t0: i64) -> (String, String, Reconciler) {
    at(w, t0);
    let f = &w.factory;
    let root = plan(f).await;
    let t = add_task(f, &root, "Build it", REPO).await;
    execute(f, &root).await;
    let r = w.reconciler("r1");
    r.pass().await.unwrap();
    w.driver.turn("sess-1");
    r.pass().await.unwrap();
    (root, t, r)
}

/// The time, for the reconciler and for Omnigent's items alike: a failure
/// is told from the one a restart was for by when it happened.
fn at(w: &World, seconds: i64) {
    w.at(seconds);
    w.driver.at(seconds);
}

fn restarts(w: &World) -> Vec<Call> {
    w.driver
        .calls()
        .into_iter()
        .filter(|c| matches!(c, Call::Stop { .. } | Call::Send { .. }))
        .collect()
}

fn relaunched(session: &str) -> [Call; 2] {
    [
        Call::Stop {
            session: session.into(),
        },
        Call::Send {
            session: session.into(),
            text: MCP_LOST.into(),
        },
    ]
}

async fn stalled(w: &World, root: &str) -> Vec<wg::Attention> {
    attention(&w.factory, root, wg::AttentionKind::ATTENTION_KIND_STALLED).await
}

/// #410's session A: after the restart its workgraph calls fail. The
/// factory restarts it once for that failure, without spending an attempt,
/// and the run carries on to review.
#[tokio::test]
async fn a_dead_workgraph_mcp_relaunches_the_session() {
    let w = World::new().await;
    let t0 = 1_800_000_000;
    let (root, t, r) = started(&w, t0).await;
    at(&w, t0 + 60);
    w.driver
        .tool_failed("sess-1", "workgraph__item_read", NO_SESSION);
    r.pass().await.unwrap();
    assert_eq!(restarts(&w), relaunched("sess-1"));
    let run = run_of(&w.factory, &root, &t).await;
    let s = session_of(&run, 0);
    assert_eq!((s.follow_ups, s.mcp_restarts, s.stopped), (1, 1, false));
    assert_eq!(
        (run.attempt, run.state.as_known()),
        (1, Some(wg::RunState::RUN_STATE_WORKING))
    );

    // The same failure, still in the history, doesn't restart it again.
    at(&w, t0 + 120);
    r.pass().await.unwrap();
    assert_eq!(restarts(&w).len(), 2, "once");

    // The relaunched implementer reports its PR, and review starts.
    w.driver.turn("sess-1");
    w.driver.open_pr("sess-1", PR);
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    let run = run_of(&w.factory, &root, &t).await;
    assert_eq!((run.attempt, run.stage.as_str()), (1, "in_review"));
    assert!(stalled(&w, &root).await.is_empty());
}

/// The agent sees only the runner's masked error: on a workgraph tool it
/// counts, and on another server's tool, or a built-in, it doesn't.
#[tokio::test]
async fn a_masked_runner_error_counts_only_on_workgraph() {
    let w = World::new().await;
    let t0 = 1_800_000_000;
    let (_root, _t, r) = started(&w, t0).await;
    at(&w, t0 + 60);
    w.driver.tool_failed("sess-1", "github__create_pr", MASKED);
    w.driver.tool_failed("sess-1", "bash", MASKED);
    w.driver
        .tool_failed("sess-1", "workgraph__item_read", "{\"ok\": true}");
    r.pass().await.unwrap();
    assert!(restarts(&w).is_empty());

    at(&w, t0 + 120);
    w.driver
        .tool_failed("sess-1", "workgraph__report_change", MASKED);
    r.pass().await.unwrap();
    assert_eq!(restarts(&w), relaunched("sess-1"));
}

/// A sub-agent's workgraph call failing restarts its root: it runs in the
/// root's runner, with the root's MCP client.
#[tokio::test]
async fn a_sub_agents_dead_mcp_restarts_its_root() {
    let w = World::new().await;
    let t0 = 1_800_000_000;
    let (_root, _t, r) = started(&w, t0).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    r.pass().await.unwrap();
    at(&w, t0 + 60);
    w.driver
        .tool_failed(&explore, "workgraph__item_read", NO_SESSION);
    r.pass().await.unwrap();
    assert_eq!(restarts(&w), relaunched("sess-1"));
}

/// A call that keeps failing however often the session is restarted (a
/// masked bad argument) stops being restarted after `MCP_RESTARTS`, and one
/// `stalled` item tells a person.
#[tokio::test]
async fn mcp_restarts_stop_at_the_cap_and_raise_once() {
    let w = World::new().await;
    let t0 = 1_800_000_000;
    let (root, t, r) = started(&w, t0).await;
    for n in 1..=MCP_RESTARTS + 2 {
        at(&w, t0 + 60 * i64::from(n));
        // Each restart's message starts a turn, which fails the same way.
        w.driver.turn("sess-1");
        w.driver
            .tool_failed("sess-1", "workgraph__annotate", MASKED);
        r.pass().await.unwrap();
    }
    let sends = restarts(&w)
        .into_iter()
        .filter(|c| matches!(c, Call::Send { .. }))
        .count();
    assert_eq!(sends, MCP_RESTARTS as usize);
    let items = stalled(&w, &root).await;
    assert_eq!(items.len(), 1);
    assert!(
        items[0].summary.contains("workgraph keeps failing"),
        "{}",
        items[0].summary
    );
    let run = run_of(&w.factory, &root, &t).await;
    assert!(session_of(&run, 0).mcp_raised);
    assert_eq!(run.state.as_known(), Some(wg::RunState::RUN_STATE_WORKING));
}

/// A paused run's sessions are a person's: a dead MCP doesn't restart them.
#[tokio::test]
async fn a_paused_run_isnt_restarted() {
    let w = World::new().await;
    let t0 = 1_800_000_000;
    let (root, t, r) = started(&w, t0).await;
    at(&w, t0 + 60);
    w.driver.message_from(
        "sess-1",
        "alice@example.com",
        "Use the v2 endpoint instead.",
    );
    w.driver
        .tool_failed("sess-1", "workgraph__item_read", NO_SESSION);
    r.pass().await.unwrap();
    at(&w, t0 + 120);
    r.pass().await.unwrap();
    let run = run_of(&w.factory, &root, &t).await;
    assert_eq!(run.state.as_known(), Some(wg::RunState::RUN_STATE_PAUSED));
    assert!(restarts(&w).is_empty());
}

/// #435: Omnigent applies a stop after it answers, so a restart's stop can
/// land after its message has started the new turn, and cancel it. On a
/// review step that turn's verdict is the whole step: the cancelled turn is
/// sent the message again, and the review isn't taken as ended without a
/// verdict, so no attempt is spent.
#[tokio::test]
async fn a_restarts_late_stop_doesnt_cost_the_review() {
    let w = World::new().await;
    let t0 = 1_800_000_000;
    let (root, t, r) = started(&w, t0).await;
    w.driver.open_pr("sess-1", PR);
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    let run = run_of(&w.factory, &root, &t).await;
    assert_eq!(run.stage, "in_review");
    w.driver.turn("sess-2");
    r.pass().await.unwrap();

    // factory-server restarted: the reviewer can't post its verdict.
    w.driver.lazy_stops();
    at(&w, t0 + 60);
    w.driver
        .tool_failed("sess-2", "workgraph__annotate", NO_SESSION);
    r.pass().await.unwrap();
    assert_eq!(restarts(&w), relaunched("sess-2"));
    // The stop landed after the message, and cancelled its turn.
    let s = w.driver.session("sess-2").unwrap().snapshot;
    assert!(s.last_turn_cancelled);

    at(&w, t0 + 70);
    r.pass().await.unwrap();
    let mut want = relaunched("sess-2").to_vec();
    want.push(Call::Send {
        session: "sess-2".into(),
        text: MCP_LOST.into(),
    });
    assert_eq!(restarts(&w), want, "the message again, without a stop");
    let run = run_of(&w.factory, &root, &t).await;
    assert_eq!(
        (run.attempt, run.stage.as_str(), run.state.as_known()),
        (1, "in_review", Some(wg::RunState::RUN_STATE_WORKING))
    );
    let s = session_of(&run, 1);
    assert_eq!((s.follow_ups, s.relaunch_resent), (2, true));

    // That turn runs, and its verdict lands.
    w.driver.turn("sess-2");
    verdict(&w.factory, &t, &run.r#ref, 1, true).await;
    w.driver.idle("sess-2");
    at(&w, t0 + 80);
    r.pass().await.unwrap();
    let run = run_of(&w.factory, &root, &t).await;
    assert_eq!((run.attempt, run.stage.as_str()), (1, "awaiting_merge"));
    assert!(stalled(&w, &root).await.is_empty());
    let sends = restarts(&w)
        .into_iter()
        .filter(|c| matches!(c, Call::Send { .. }))
        .count();
    assert_eq!(sends, 2, "nothing sent since");
}

/// A restart whose stop shows (the runner gone) sends its message once,
/// and its turn ending uncancelled ends the restart.
#[tokio::test]
async fn a_restart_whose_turn_runs_isnt_sent_again() {
    let w = World::new().await;
    let t0 = 1_800_000_000;
    let (root, t, r) = started(&w, t0).await;
    at(&w, t0 + 60);
    w.driver
        .tool_failed("sess-1", "workgraph__item_read", NO_SESSION);
    r.pass().await.unwrap();
    let s = session_of(&run_of(&w.factory, &root, &t).await, 0);
    assert_eq!(s.relaunch_message, MCP_LOST);
    w.driver.turn("sess-1");
    w.driver.open_pr("sess-1", PR);
    w.driver.idle("sess-1");
    at(&w, t0 + 120);
    r.pass().await.unwrap();
    assert_eq!(restarts(&w), relaunched("sess-1"));
    let s = session_of(&run_of(&w.factory, &root, &t).await, 0);
    assert!(s.relaunch_message.is_empty() && !s.relaunch_resent);
}
