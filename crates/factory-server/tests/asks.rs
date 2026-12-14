//! Answering an agent's question (docs/factory/operating.md, "Answering an
//! agent's question"): an ask raised on the session that asked, and each
//! resolution delivered as its table says, on the fake driver.

use factory_core::driver::fake::Call;
use factory_core::driver::{Ask, AskAction, AskQuestion};
use factory_core::executor;
use factory_proto::workgraph::v1 as wg;
use factory_server::reconciler::{ASK_GONE_GRACE, Reconciler};
use factory_server::runs;
use serde_json::json;

mod common;

use common::*;

const PR: &str = "https://github.com/open-lakehouse/luminescent-lakehouse/pull/7";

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

fn push_gate(id: &str) -> Ask {
    Ask {
        elicitation_id: id.into(),
        message: "factory_pushes: factory-push publishes the branch's commits to GitHub; approve to proceed.".into(),
        tool: "factory_pushes".into(),
        mode: "url".into(),
        content_preview: r#"{"command": "factory-push"}"#.into(),
        policy_name: "factory_pushes".into(),
        ..Default::default()
    }
}

fn questions(id: &str) -> Ask {
    Ask {
        elicitation_id: id.into(),
        message: "Claude wants to use **AskUserQuestion**".into(),
        tool: "AskUserQuestion".into(),
        mode: "form".into(),
        policy_name: "claude_sdk_permission".into(),
        questions: vec![
            AskQuestion {
                question: "Which color?".into(),
                header: "Color".into(),
                multi_select: false,
                options: vec![("Red".into(), "Red".into()), ("Blue".into(), "Blue".into())],
            },
            AskQuestion {
                question: "Which fruits?".into(),
                header: "Fruits".into(),
                multi_select: true,
                options: vec![("Apple".into(), "".into()), ("Plum".into(), "".into())],
            },
        ],
        ..Default::default()
    }
}

async fn the_ask(w: &World, root: &str) -> (wg::Attention, wg::AskDetail) {
    let asks = attention(&w.factory, root, wg::AttentionKind::ATTENTION_KIND_ASK).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    let detail = asks[0].detail.unpack_unchecked().unwrap();
    (asks[0].clone(), detail)
}

async fn resolve(
    w: &World,
    item: &wg::Attention,
    resolution: &str,
    comment: &str,
    content: Option<serde_json::Value>,
) {
    let content = content.map(|c| serde_json::from_value(c).unwrap());
    w.factory
        .resolve_attention_with(&item.r#ref, resolution, comment, content, &who())
        .await
        .unwrap();
}

/// What the driver was asked to do after the `skip` first calls: resolves,
/// stops, sends and interrupts.
fn calls_after(w: &World, skip: usize) -> Vec<Call> {
    w.driver
        .calls()
        .into_iter()
        .skip(skip)
        .filter(|c| {
            matches!(
                c,
                Call::Resolve { .. }
                    | Call::Stop { .. }
                    | Call::Send { .. }
                    | Call::Interrupt { .. }
            )
        })
        .collect()
}

#[tokio::test]
async fn a_sub_agents_question_is_answered_on_its_session() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    r.pass().await.unwrap();
    // Listed only on the holder's snapshot, with its target.
    w.driver.ask_with(&explore, questions("e1"));
    r.pass().await.unwrap();

    let (item, d) = the_ask(&w, &root).await;
    assert_eq!(
        (
            d.target_session_id.as_str(),
            d.holder_session_id.as_str(),
            d.sub_agent.as_str(),
            d.tool.as_str(),
            d.mode.as_str()
        ),
        (
            explore.as_str(),
            "sess-1",
            "explore",
            "AskUserQuestion",
            "form"
        )
    );
    assert_eq!(
        d.session_id, explore,
        "older readers resolve on the target too"
    );
    assert_eq!(d.questions.len(), 2);
    assert!(d.questions[1].multi_select);
    assert_eq!(d.questions[0].options[1].label, "Blue");
    assert_eq!(item.step, 0);
    assert_eq!(
        run_of(f, &root, &t).await.state.as_known(),
        Some(wg::RunState::RUN_STATE_INPUT_REQUIRED)
    );
    r.pass().await.unwrap();
    assert_eq!(
        attention(f, &root, wg::AttentionKind::ATTENTION_KIND_ASK)
            .await
            .len(),
        1,
        "raised once"
    );

    let before = w.driver.calls().len();
    let answers = json!({"Which color?": "Blue", "Which fruits?": ["Apple", "Plum"]});
    resolve(&w, &item, "accept", "", Some(answers.clone())).await;
    r.pass().await.unwrap();
    assert_eq!(
        calls_after(&w, before),
        [Call::Resolve {
            session: explore.clone(),
            elicitation_id: "e1".into(),
            action: AskAction::Accept,
            content: answers.as_object().cloned(),
        }]
    );
    assert!(w.driver.session("sess-1").unwrap().snapshot.asks.is_empty());
    let (item, _) = the_ask(&w, &root).await;
    assert!(item.applied && item.resolved_by == "operator");
}

#[tokio::test]
async fn an_accepted_form_sends_its_values() {
    let w = World::new().await;
    let (root, _, r) = started(&w).await;
    let schema = json!({"type": "object", "properties": {"count": {"type": "integer"}}});
    w.driver.ask_with(
        "sess-1",
        Ask {
            elicitation_id: "e1".into(),
            message: "How many?".into(),
            mode: "form".into(),
            requested_schema: schema.as_object().cloned(),
            ..Default::default()
        },
    );
    r.pass().await.unwrap();
    let (item, d) = the_ask(&w, &root).await;
    assert_eq!(
        serde_json::to_value(d.requested_schema.as_option().unwrap()).unwrap(),
        schema
    );
    assert_eq!(d.target_session_id, "sess-1");

    let before = w.driver.calls().len();
    resolve(&w, &item, "accept", "", Some(json!({"count": 2}))).await;
    r.pass().await.unwrap();
    assert_eq!(
        calls_after(&w, before),
        [Call::Resolve {
            session: "sess-1".into(),
            elicitation_id: "e1".into(),
            action: AskAction::Accept,
            content: json!({"count": 2}).as_object().cloned(),
        }]
    );
}

#[tokio::test]
async fn an_accepted_push_approves_and_nothing_more() {
    let w = World::new().await;
    let (root, _, r) = started(&w).await;
    w.driver.ask_with("sess-1", push_gate("e1"));
    r.pass().await.unwrap();
    let (item, d) = the_ask(&w, &root).await;
    assert_eq!(
        (d.mode.as_str(), d.tool.as_str()),
        ("url", "factory_pushes")
    );
    assert!(d.content_preview.contains("factory-push"));

    let before = w.driver.calls().len();
    resolve(&w, &item, "accept", "", None).await;
    r.pass().await.unwrap();
    assert_eq!(
        calls_after(&w, before),
        [Call::Resolve {
            session: "sess-1".into(),
            elicitation_id: "e1".into(),
            action: AskAction::Accept,
            content: None,
        }]
    );
}

#[tokio::test]
async fn an_accept_with_a_comment_messages_the_target() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    r.pass().await.unwrap();
    w.driver.ask_with(&explore, push_gate("e1"));
    r.pass().await.unwrap();
    let (item, _) = the_ask(&w, &root).await;

    let before = w.driver.calls().len();
    resolve(&w, &item, "accept", "push to the task's branch only", None).await;
    r.pass().await.unwrap();
    assert_eq!(
        calls_after(&w, before),
        [
            Call::Resolve {
                session: explore.clone(),
                elicitation_id: "e1".into(),
                action: AskAction::Accept,
                content: None,
            },
            Call::Send {
                session: explore.clone(),
                text: "Operator on factory_pushes: push to the task's branch only".into(),
            },
        ]
    );
    // It steers the turn that goes on: no follow-up to wait for.
    assert_eq!(session_of(&run_of(f, &root, &t).await, 0).follow_ups, 0);
}

#[tokio::test]
async fn a_dismissed_ask_is_cancelled() {
    let w = World::new().await;
    let (root, _, r) = started(&w).await;
    w.driver.ask_with("sess-1", push_gate("e1"));
    r.pass().await.unwrap();
    let (item, _) = the_ask(&w, &root).await;
    let before = w.driver.calls().len();
    resolve(&w, &item, "dismiss", "", None).await;
    r.pass().await.unwrap();
    assert_eq!(
        calls_after(&w, before),
        [Call::Resolve {
            session: "sess-1".into(),
            elicitation_id: "e1".into(),
            action: AskAction::Cancel,
            content: None,
        }]
    );
}

/// A decline cancels the asking turn, and the runner the sub-agent shares
/// with its parent loses its tools. The holder is stopped first, so the
/// message lands on a new runner, and counted as a follow-up.
#[tokio::test]
async fn a_decline_stops_and_tells_the_holder() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    r.pass().await.unwrap();
    w.driver.ask_with(&explore, push_gate("e1"));
    r.pass().await.unwrap();
    let (item, _) = the_ask(&w, &root).await;

    let before = w.driver.calls().len();
    resolve(&w, &item, "decline", "the staging bucket has it", None).await;
    r.pass().await.unwrap();
    assert_eq!(
        calls_after(&w, before),
        [
            Call::Resolve {
                session: explore.clone(),
                elicitation_id: "e1".into(),
                action: AskAction::Decline,
                content: None,
            },
            Call::Stop {
                session: "sess-1".into()
            },
            Call::Send {
                session: "sess-1".into(),
                text: "Operator declined factory_pushes in explore: the staging bucket has it. \
                       Don't retry it; carry on another way, or propose."
                    .into(),
            },
        ]
    );
    let held = w.driver.session("sess-1").unwrap();
    assert_eq!(held.dead_turns, 0, "the message reached a new runner");
    assert_eq!(session_of(&run_of(f, &root, &t).await, 0).follow_ups, 1);
}

/// A comment that ends its sentence gets no second stop.
#[tokio::test]
async fn a_decline_comment_keeps_its_own_stop() {
    for (comment, want) in [
        (
            "Use the Mac.",
            "Operator declined factory_pushes: Use the Mac. Don't retry it",
        ),
        (
            "Why push now?",
            "Operator declined factory_pushes: Why push now? Don't retry it",
        ),
        (
            "use the Mac",
            "Operator declined factory_pushes: use the Mac. Don't retry it",
        ),
    ] {
        let w = World::new().await;
        let (root, _, r) = started(&w).await;
        w.driver.ask_with("sess-1", push_gate("e1"));
        r.pass().await.unwrap();
        let (item, _) = the_ask(&w, &root).await;
        resolve(&w, &item, "decline", comment, None).await;
        r.pass().await.unwrap();
        let sent = w.driver.session("sess-1").unwrap().sent;
        let last = sent.last().unwrap();
        assert!(last.starts_with(want), "{last}");
        assert!(!last.contains(".."), "{last}");
    }
}

#[tokio::test]
async fn a_decline_without_a_comment_still_tells_the_holder() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.driver.ask_with("sess-1", push_gate("e1"));
    r.pass().await.unwrap();
    let (item, _) = the_ask(&w, &root).await;
    resolve(&w, &item, "decline", "", None).await;
    r.pass().await.unwrap();
    let sent = w.driver.session("sess-1").unwrap().sent;
    assert_eq!(
        sent.last().unwrap(),
        "Operator declined factory_pushes. Don't retry it; carry on another way, or propose."
    );
    assert_eq!(session_of(&run_of(f, &root, &t).await, 0).follow_ups, 1);
    assert_eq!(w.driver.session("sess-1").unwrap().dead_turns, 0);
}

/// The race: the decline's cancel lands after the pass that resolved it,
/// and the holder goes idle at its old turn count. The executor must not
/// read that as done (it would stall the run without a PR and retry); it
/// waits for the turn the message starts.
#[tokio::test]
async fn a_declines_cancel_between_passes_isnt_the_end_of_the_turn() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.driver.ask_with("sess-1", push_gate("e1"));
    r.pass().await.unwrap();
    let (item, _) = the_ask(&w, &root).await;
    resolve(&w, &item, "decline", "", None).await;
    r.pass().await.unwrap();

    // Next passes see the cancelled turn's idle session.
    w.driver.idle("sess-1");
    for _ in 0..3 {
        r.pass().await.unwrap();
        let run = run_of(f, &root, &t).await;
        assert_eq!((run.attempt, run.stage.as_str()), (1, "implementing"));
        assert!(runs::is_live(&run));
    }
    assert!(
        attention(f, &root, wg::AttentionKind::ATTENTION_KIND_STALLED)
            .await
            .is_empty()
    );

    // The message's turn opens the PR, and review starts.
    w.driver.turn("sess-1");
    w.driver.open_pr("sess-1", PR);
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    assert_eq!(run_of(f, &root, &t).await.stage, "in_review");
}

/// A person with `manage` answered in Omnigent's own UI: the item is
/// resolved with nobody named, and nothing is forwarded.
#[tokio::test]
async fn an_ask_answered_elsewhere_resolves_its_item() {
    let w = World::new().await;
    let (root, _, r) = started(&w).await;
    let explore = w.driver.spawn_child("sess-1", "explore");
    r.pass().await.unwrap();
    w.driver.ask_with(&explore, questions("e1"));
    r.pass().await.unwrap();
    let before = w.driver.calls().len();

    w.driver.answered_elsewhere("sess-1", "e1");
    r.pass().await.unwrap();
    let (item, _) = the_ask(&w, &root).await;
    assert!(item.resolved && item.applied);
    assert_eq!(
        (item.resolution.as_str(), item.resolved_by.as_str()),
        ("answered_elsewhere", "")
    );
    assert!(calls_after(&w, before).is_empty(), "nothing forwarded");
}

/// A run that ends dismisses its open asks, and an answer to an ask of an
/// ended run isn't forwarded: its sessions are archived.
#[tokio::test]
async fn asks_on_a_finished_run_are_dismissed() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.driver.ask_with("sess-1", push_gate("e1"));
    w.driver.ask_with("sess-1", push_gate("e2"));
    r.pass().await.unwrap();
    let asks = attention(f, &root, wg::AttentionKind::ATTENTION_KIND_ASK).await;
    assert_eq!(asks.len(), 2);
    // One is answered, and the run is canceled before the answer goes out.
    resolve(&w, &asks[0], "accept", "", None).await;
    let mut run = run_of(f, &root, &t).await;
    run.state = wg::RunState::RUN_STATE_CANCELED.into();
    f.put_run(&run, &who()).await.unwrap();
    let before = w.driver.calls().len();
    r.pass().await.unwrap();

    let asks = attention(f, &root, wg::AttentionKind::ATTENTION_KIND_ASK).await;
    assert!(asks.iter().all(|a| a.resolved && a.applied), "{asks:?}");
    let dismissed = asks.iter().find(|a| a.r#ref != asks[0].r#ref).unwrap();
    assert_eq!(dismissed.resolution, "dismiss");
    assert!(
        !calls_after(&w, before)
            .iter()
            .any(|c| matches!(c, Call::Resolve { .. })),
        "nothing forwarded"
    );
    r.pass().await.unwrap();
    assert!(
        !calls_after(&w, before)
            .iter()
            .any(|c| matches!(c, Call::Resolve { .. })),
        "nor retried"
    );
}

/// A retry that can't start (the node has a live run already) no longer
/// keeps the root's later resolutions from being applied.
#[tokio::test]
async fn a_failing_retry_holds_up_nothing_else() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    // Two stalls: the second asks a person.
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    let retry = run_of(f, &root, &t).await;
    let session = session_of(&retry, 0).session_id;
    w.driver.turn(&session);
    w.driver.idle(&session);
    r.pass().await.unwrap();
    let stalled = attention(f, &root, wg::AttentionKind::ATTENTION_KIND_STALLED).await;
    assert_eq!(stalled.len(), 1);

    // Someone retried by hand already, so the item's retry can't start.
    runs::retry(f, &root, &run_of(f, &root, &t).await, "retried", &who())
        .await
        .unwrap();
    f.resolve_attention(&stalled[0].r#ref, "retry", "", &who())
        .await
        .unwrap();
    let approval = f
        .raise_attention(
            wg::Attention {
                kind: wg::AttentionKind::ATTENTION_KIND_APPROVAL.into(),
                node: root.clone(),
                summary: "Changes to the plan need a review".into(),
                ..Default::default()
            },
            &who(),
        )
        .await
        .unwrap();
    f.resolve_attention(&approval.r#ref, "accept", "", &who())
        .await
        .unwrap();
    r.pass().await.unwrap();

    let items = f.attention(Some(&root), true).await.unwrap();
    let get = |r: &str| items.iter().find(|a| a.r#ref == r).unwrap();
    assert!(get(&approval.r#ref).applied, "the approval went through");
    assert!(!get(&stalled[0].r#ref).applied, "the retry waits");
    assert_eq!(
        executor::session_of(&retry.steps[0]).unwrap().session_id,
        session
    );
}

// --- one ask, one item (#385) -------------------------------------------

const T0: i64 = 1_800_000_000;

async fn ask_items(w: &World, root: &str) -> Vec<(wg::Attention, wg::AskDetail)> {
    attention(&w.factory, root, wg::AttentionKind::ATTENTION_KIND_ASK)
        .await
        .into_iter()
        .map(|a| {
            let d = a.detail.unpack_unchecked().unwrap();
            (a, d)
        })
        .collect()
}

/// A runner reconnect withdraws the ask and raises the same tool call's
/// again under a new id, on every wake: one item, which follows the id, and
/// an accept answers the current one.
#[tokio::test]
async fn a_reconnect_raises_the_same_ask_again_and_keeps_its_item() {
    let w = World::new().await;
    w.at(T0);
    let (root, _, r) = started(&w).await;
    w.driver.ask_with("sess-1", push_gate("e1"));
    r.pass().await.unwrap();
    for (was, now) in [("e1", "e2"), ("e2", "e3"), ("e3", "e4")] {
        w.driver.reraise("sess-1", was, now);
        r.pass().await.unwrap();
    }
    let items = ask_items(&w, &root).await;
    assert_eq!(items.len(), 1, "{items:?}");
    let (item, d) = &items[0];
    assert!(!item.resolved);
    assert_eq!(d.elicitation_id, "e4");
    assert_eq!(d.superseded_ids, ["e1", "e2", "e3"]);
    assert!(d.gone_at.as_option().is_none());

    let before = w.driver.calls().len();
    resolve(&w, item, "accept", "", None).await;
    r.pass().await.unwrap();
    assert_eq!(
        calls_after(&w, before),
        [Call::Resolve {
            session: "sess-1".into(),
            elicitation_id: "e4".into(),
            action: AskAction::Accept,
            content: None,
        }]
    );
}

/// Two asks for the same call at once are two asks: a re-raise is only
/// one whose earlier id has left the pending list.
#[tokio::test]
async fn two_pending_asks_alike_are_two_items() {
    let w = World::new().await;
    let (root, _, r) = started(&w).await;
    w.driver.ask_with("sess-1", push_gate("e1"));
    w.driver.ask_with("sess-1", push_gate("e2"));
    r.pass().await.unwrap();
    assert_eq!(ask_items(&w, &root).await.len(), 2);
}

/// An ask Omnigent withdraws and doesn't raise again stays open for the
/// grace, then closes as `expired`, with nothing forwarded.
#[tokio::test]
async fn a_withdrawn_ask_closes_after_the_grace() {
    let w = World::new().await;
    w.at(T0);
    let (root, _, r) = started(&w).await;
    w.driver.ask_with("sess-1", push_gate("e1"));
    r.pass().await.unwrap();
    let before = w.driver.calls().len();
    w.driver.withdraw("sess-1", "e1");
    r.pass().await.unwrap();
    let (item, d) = &ask_items(&w, &root).await[0];
    assert!(!item.resolved);
    assert_eq!(d.gone_at.seconds, T0);

    w.at(T0 + ASK_GONE_GRACE.num_seconds() - 1);
    r.pass().await.unwrap();
    assert!(
        !ask_items(&w, &root).await[0].0.resolved,
        "inside the grace"
    );

    w.at(T0 + ASK_GONE_GRACE.num_seconds());
    r.pass().await.unwrap();
    let (item, d) = &ask_items(&w, &root).await[0];
    assert!(item.resolved && item.applied);
    assert_eq!(
        (item.resolution.as_str(), item.resolved_by.as_str()),
        ("expired", "")
    );
    assert!(!d.outcome.is_empty());
    assert!(calls_after(&w, before).is_empty(), "nothing forwarded");
}

/// The reconnect's withdraw and its new ask can land in different passes:
/// the item waits, and takes the new id.
#[tokio::test]
async fn a_reraise_inside_the_grace_keeps_the_item() {
    let w = World::new().await;
    w.at(T0);
    let (root, _, r) = started(&w).await;
    w.driver.ask_with("sess-1", push_gate("e1"));
    r.pass().await.unwrap();
    w.driver.withdraw("sess-1", "e1");
    r.pass().await.unwrap();
    w.at(T0 + 60);
    w.driver.ask_with("sess-1", push_gate("e2"));
    r.pass().await.unwrap();
    w.at(T0 + 10 * ASK_GONE_GRACE.num_seconds());
    r.pass().await.unwrap();
    let items = ask_items(&w, &root).await;
    assert_eq!(items.len(), 1, "{items:?}");
    let (item, d) = &items[0];
    assert!(!item.resolved);
    assert_eq!(
        (d.elicitation_id.as_str(), d.superseded_ids.as_slice()),
        ("e2", ["e1".to_owned()].as_slice())
    );
    assert!(d.gone_at.as_option().is_none());
}

/// The holder started a turn since the ask's: its tool call has ended (it
/// timed out, and the agent moved on). The leftover wait is cancelled, so
/// it stops coming back, and the item closes. The same push in the new
/// turn is a new call, with its own item.
#[tokio::test]
async fn an_ask_whose_turn_ended_is_cancelled_and_closed() {
    let w = World::new().await;
    let (root, _, r) = started(&w).await;
    w.driver.ask_with("sess-1", push_gate("e1"));
    r.pass().await.unwrap();
    let before = w.driver.calls().len();
    w.driver.turn("sess-1");
    r.pass().await.unwrap();
    assert_eq!(
        calls_after(&w, before),
        [Call::Resolve {
            session: "sess-1".into(),
            elicitation_id: "e1".into(),
            action: AskAction::Cancel,
            content: None,
        }]
    );
    assert!(!w.driver.pending("sess-1", "e1"));
    let (item, _) = &ask_items(&w, &root).await[0];
    assert!(item.resolved && item.applied);
    assert_eq!(item.resolution, "expired");

    w.driver.ask_with("sess-1", push_gate("e2"));
    r.pass().await.unwrap();
    let items = ask_items(&w, &root).await;
    assert_eq!(items.len(), 2);
    let (fresh, d) = items.iter().find(|(a, _)| !a.resolved).unwrap();
    assert_eq!(d.elicitation_id, "e2");
    assert!(d.superseded_ids.is_empty());
    assert!(!fresh.resolved);
}

/// An accept that lands after the call ended isn't sent (Omnigent would
/// take it and do nothing): the leftover wait is cancelled, the item says
/// so, and the holder is told, as a follow-up.
#[tokio::test]
async fn a_late_accept_isnt_sent_and_the_agent_is_told() {
    let w = World::new().await;
    let f = &w.factory;
    let (root, t, r) = started(&w).await;
    w.driver.ask_with("sess-1", push_gate("e1"));
    r.pass().await.unwrap();
    let (item, _) = the_ask(&w, &root).await;
    // The call times out, the agent moves on, and the operator accepts
    // before the reconciler sees the new turn.
    w.driver.turn("sess-1");
    resolve(&w, &item, "accept", "", None).await;
    let before = w.driver.calls().len();
    r.pass().await.unwrap();
    assert_eq!(
        calls_after(&w, before),
        [
            Call::Resolve {
                session: "sess-1".into(),
                elicitation_id: "e1".into(),
                action: AskAction::Cancel,
                content: None,
            },
            Call::Send {
                session: "sess-1".into(),
                text: "Operator approved factory_pushes, but that call had already ended. \
                       Run it again if it's still needed."
                    .into(),
            },
        ]
    );
    let (item, d) = the_ask(&w, &root).await;
    assert!(item.applied);
    assert_eq!(
        d.outcome,
        "its tool call had ended, so the accept wasn't sent"
    );
    assert_eq!(session_of(&run_of(f, &root, &t).await, 0).follow_ups, 1);
    r.pass().await.unwrap();
    assert_eq!(calls_after(&w, before).len(), 2, "once");
}

/// A decline of an ask that's gone isn't sent either, and nothing is
/// stopped or told: there's no turn of its to cancel.
#[tokio::test]
async fn a_late_decline_is_neither_sent_nor_followed_up() {
    let w = World::new().await;
    let (root, _, r) = started(&w).await;
    w.driver.ask_with("sess-1", push_gate("e1"));
    r.pass().await.unwrap();
    let (item, _) = the_ask(&w, &root).await;
    w.driver.withdraw("sess-1", "e1");
    resolve(&w, &item, "decline", "not now", None).await;
    let before = w.driver.calls().len();
    r.pass().await.unwrap();
    assert!(
        calls_after(&w, before).is_empty(),
        "{:?}",
        calls_after(&w, before)
    );
    let (item, d) = the_ask(&w, &root).await;
    assert!(item.applied);
    assert_eq!(
        d.outcome,
        "its tool call had ended, so the decline wasn't sent"
    );
}
