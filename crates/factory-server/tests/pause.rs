//! A person stepping in: the paused run (docs/factory/operating.md, "A
//! person steps in: the paused run"). One test per row of its detection
//! table, and the paused run's rules, on the fake driver.

use factory_core::driver::fake::{Call, FACTORY};
use factory_proto::workgraph::v1 as wg;
use factory_server::reconciler::Reconciler;
use factory_server::runs;

mod common;

use common::*;

const PR: &str = "https://github.com/open-lakehouse/luminescent-lakehouse/pull/7";
const ALICE: &str = "alice@example.com";

/// A task executing, its implementer `sess-1` running its first turn and
/// followed.
async fn started(w: &World) -> (String, String, Reconciler) {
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

fn state(run: &wg::Run) -> wg::RunState {
    run.state.as_known().unwrap()
}

fn pause(run: &wg::Run) -> wg::PauseInfo {
    run.pause.as_option().cloned().expect("paused")
}

async fn interventions(w: &World, root: &str) -> Vec<wg::Attention> {
    attention(
        &w.factory,
        root,
        wg::AttentionKind::ATTENTION_KIND_INTERVENTION,
    )
    .await
}

#[tokio::test]
async fn a_persons_message_pauses_the_run() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.driver
        .message_from("sess-1", ALICE, "Use the v2 endpoint instead.");
    r.pass().await.unwrap();

    let run = run_of(f, &root, &t).await;
    assert_eq!(state(&run), wg::RunState::RUN_STATE_PAUSED);
    let p = pause(&run);
    assert_eq!(
        (
            p.signal.as_str(),
            p.actor.as_str(),
            p.session_id.as_str(),
            p.detail.as_str()
        ),
        ("message", ALICE, "sess-1", "Use the v2 endpoint instead.")
    );
    let items = interventions(&w, &root).await;
    assert_eq!(items.len(), 1);
    assert!(items[0].summary.starts_with(ALICE), "{}", items[0].summary);
    let detail: wg::PauseInfo = items[0].detail.unpack_unchecked().unwrap();
    assert_eq!(detail.signal, "message");

    // The executor isn't asked: a PR and an idle session start no review.
    w.driver.open_pr("sess-1", PR);
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(
        (state(&run), run.stage.as_str()),
        (wg::RunState::RUN_STATE_PAUSED, "implementing")
    );
    assert_eq!(w.driver.created().len(), 1, "no reviewer");
    assert!(runs::is_live(&run));
}

#[tokio::test]
async fn a_persons_message_to_a_sub_agent_pauses_the_run() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    r.pass().await.unwrap();
    w.driver
        .message_from(&explore, ALICE, "Look in src/v2 too.");
    r.pass().await.unwrap();
    let p = pause(&run_of(f, &root, &t).await);
    assert_eq!(
        (p.signal.as_str(), p.actor.as_str(), p.session_id.as_str()),
        ("message", ALICE, explore.as_str())
    );
}

/// The factory's messages, a parent's message to its child and a
/// sub-agent's finished notice all carry the factory's identity.
#[tokio::test]
async fn the_factory_messages_dont_pause() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    r.pass().await.unwrap();
    w.driver.message_from(
        "sess-1",
        FACTORY,
        "[System: sub-agent explore finished (cancelled)]",
    );
    w.driver.message_from(&explore, FACTORY, "Now the tests.");
    r.pass().await.unwrap();
    // A fix round's message too, once the sub-agent is done.
    w.driver.idle(&explore);
    w.driver.open_pr("sess-1", PR);
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    verdict(f, &t, &run.r#ref, 1, false).await;
    r.pass().await.unwrap();
    w.driver.turn("sess-1");
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(run.stage, "fixing");
    assert_ne!(state(&run), wg::RunState::RUN_STATE_PAUSED);
    assert!(interventions(&w, &root).await.is_empty());
}

#[tokio::test]
async fn a_persons_interrupt_pauses_the_run() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.driver.interrupt_by("sess-1", ALICE);
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    let p = pause(&run);
    assert_eq!((p.signal.as_str(), p.actor.as_str()), ("interrupt", ALICE));
    assert!(session_of(&run, 0).last_turn_cancelled);
    assert_eq!(
        interventions(&w, &root).await.len(),
        1,
        "one item for both signs"
    );
}

/// An interrupt notice in the minute after the factory's own interrupt is
/// the factory's; later, it's a person's.
#[tokio::test]
async fn the_factory_interrupt_doesnt_pause() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let now = chrono::Utc::now().timestamp();
    let mut run = run_of(f, &root, &t).await;
    let step = &mut run.steps[0];
    let mut s = factory_core::executor::session_of(step).unwrap();
    s.factory_interrupt_at = buffa_types::google::protobuf::Timestamp {
        seconds: now,
        ..Default::default()
    }
    .into();
    step.payload = factory_core::payload::pack(&s).into();
    f.put_run(&run, &who()).await.unwrap();
    w.at(now + 10);
    w.driver.at(now + 10);
    w.driver.interrupt_by("sess-1", "omnigent-system");
    r.pass().await.unwrap();
    assert_ne!(
        state(&run_of(f, &root, &t).await),
        wg::RunState::RUN_STATE_PAUSED
    );

    w.at(now + 120);
    w.driver.at(now + 120);
    w.driver.turn("sess-1");
    r.pass().await.unwrap();
    w.driver.interrupt_by("sess-1", ALICE);
    r.pass().await.unwrap();
    assert_eq!(pause(&run_of(f, &root, &t).await).signal, "interrupt");
}

/// A runner the factory didn't stop isn't a person stepping in: Omnigent
/// names nobody for a stop, and a host that goes offline looks the same
/// (tests/outage.rs has the wait).
#[tokio::test]
async fn a_runner_the_factory_didnt_stop_doesnt_pause_the_run() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.driver.runner_lost("sess-1");
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(state(&run), wg::RunState::RUN_STATE_WORKING);
    assert!(run.pause.as_option().is_none());
    assert!(run.offline.as_option().is_some());
    assert!(interventions(&w, &root).await.is_empty());
}

#[tokio::test]
async fn an_archive_the_factory_didnt_make_pauses_the_run() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.driver.archive_by_person("sess-1");
    r.pass().await.unwrap();
    assert_eq!(pause(&run_of(f, &root, &t).await).signal, "archive");
}

/// While paused, the run keeps its place, its sessions are followed and
/// their asks raised, and another intervention updates the same item.
#[tokio::test]
async fn a_paused_run_keeps_following_its_sessions() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.driver.message_from("sess-1", ALICE, "Hold on.");
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert!(!runs::places(&run).is_empty(), "it keeps its place");

    w.driver.ask("sess-1", "e1", "Push to main?");
    w.driver.cost("sess-1", 2.5);
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(
        attention(f, &root, wg::AttentionKind::ATTENTION_KIND_ASK)
            .await
            .len(),
        1
    );
    assert_eq!(
        state(&run),
        wg::RunState::RUN_STATE_PAUSED,
        "not input_required"
    );
    assert_eq!(run.cost_usd, 2.5);
    assert_eq!(session_of(&run, 0).status, "waiting");

    w.driver
        .message_from("sess-1", "bob@example.com", "And use v2.");
    r.pass().await.unwrap();
    let items = interventions(&w, &root).await;
    assert_eq!(items.len(), 1, "the same item");
    assert!(
        items[0].summary.starts_with("bob@example.com"),
        "{}",
        items[0].summary
    );
    assert!(!items[0].resolved);
}

/// The person's interrupt left the holder's runner without tools: resuming
/// stops it and tells it to carry on, as a follow-up, and the run goes on
/// to review once that turn opens the PR.
#[tokio::test]
async fn a_resume_restarts_the_holder_and_goes_on_to_review() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.driver.interrupt_by("sess-1", ALICE);
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(state(&run), wg::RunState::RUN_STATE_PAUSED);
    assert_eq!(
        run.stage, "implementing",
        "an idle holder isn't done while paused"
    );

    let item = &interventions(&w, &root).await[0];
    let before = w.driver.calls().len();
    f.resolve_attention(&item.r#ref, "resume", "", &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    let after: Vec<Call> = w.driver.calls()[before..]
        .iter()
        .filter(|c| matches!(c, Call::Stop { .. } | Call::Send { .. }))
        .cloned()
        .collect();
    assert_eq!(
        after,
        [
            Call::Stop {
                session: "sess-1".into()
            },
            Call::Send {
                session: "sess-1".into(),
                text: "An operator resumed the run; carry on with the task".into(),
            },
        ]
    );
    let run = run_of(f, &root, &t).await;
    assert_eq!(state(&run), wg::RunState::RUN_STATE_WORKING);
    assert!(run.pause.as_option().is_none());
    let s = session_of(&run, 0);
    assert_eq!((s.follow_ups, s.last_turn_cancelled), (1, false));
    assert_eq!(w.driver.session("sess-1").unwrap().dead_turns, 0);

    // Its idle session isn't done until the new turn ends.
    r.pass().await.unwrap();
    assert_eq!(run_of(f, &root, &t).await.stage, "implementing");
    w.driver.turn("sess-1");
    w.driver.open_pr("sess-1", PR);
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    assert_eq!(run_of(f, &root, &t).await.stage, "in_review");
}

/// A message leaves the turn as it was: resuming sends nothing.
#[tokio::test]
async fn a_resume_after_a_message_sends_nothing() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.driver.message_from("sess-1", ALICE, "Use v2.");
    r.pass().await.unwrap();
    let item = &interventions(&w, &root).await[0];
    let before = w.driver.calls().len();
    f.resolve_attention(&item.r#ref, "resume", "", &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    assert!(
        !w.driver.calls()[before..]
            .iter()
            .any(|c| matches!(c, Call::Stop { .. } | Call::Send { .. }))
    );
    assert_eq!(
        state(&run_of(f, &root, &t).await),
        wg::RunState::RUN_STATE_WORKING
    );
    // The person's message is read once: no pause again.
    r.pass().await.unwrap();
    assert_eq!(
        state(&run_of(f, &root, &t).await),
        wg::RunState::RUN_STATE_WORKING
    );
}

#[tokio::test]
async fn canceling_the_intervention_cancels_the_run() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.driver.message_from("sess-1", ALICE, "Stop, wrong repo.");
    r.pass().await.unwrap();
    let item = &interventions(&w, &root).await[0];
    f.resolve_attention(&item.r#ref, "cancel", "", &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(state(&run), wg::RunState::RUN_STATE_CANCELED);
    assert!(session_of(&run, 0).archived);
    assert!(w.driver.calls().contains(&Call::Archive {
        session: "sess-1".into()
    }));
}
