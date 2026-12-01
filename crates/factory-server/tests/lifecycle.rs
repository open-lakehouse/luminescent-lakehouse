//! A plan's lifecycle under the reconciler, on the fake driver: submitted,
//! returned with notes to its planner and submitted again (#192), approved
//! and started in one step, reopened by a write, abandoned, done.

use factory_core::Provenance;
use factory_core::lifecycle::{self, WITHDRAWN};
use factory_core::payload::spec;
use factory_core::schema::TASK;
use factory_proto::workgraph::v1 as wg;
use factory_server::runs;

mod common;

use common::*;

use wg::PlanPhase::*;

async fn phase_of(w: &World, root: &str) -> wg::PlanPhase {
    lifecycle::phase(&w.factory.plan_state(root).await.unwrap())
}

fn person() -> Provenance {
    Provenance::new("ada@example.com", "control-room")
}

async fn approvals(w: &World, root: &str) -> Vec<wg::Attention> {
    attention(&w.factory, root, wg::AttentionKind::ATTENTION_KIND_APPROVAL).await
}

/// The inbox's answer to the plan's open approval item.
async fn decide(w: &World, root: &str, resolution: &str, comment: &str) {
    let item = w.factory.plan_state(root).await.unwrap().approval;
    w.factory
        .resolve_attention_with(&item, resolution, comment, None, &person())
        .await
        .unwrap();
}

#[tokio::test]
async fn one_approval_starts_the_plan() {
    let w = World::new().await;
    let f = &w.factory;
    let root = plan(f).await;
    let task = add_task(f, &root, "Build it", REPO).await;
    let r = w.reconciler("r1");
    assert_eq!(phase_of(&w, &root).await, PLAN_PHASE_DRAFT);

    // Submitted, nothing runs.
    let (submitted, item) = f.submit_plan(&root, "Ready.", &who()).await.unwrap();
    r.pass().await.unwrap();
    assert!(f.runs(&root).await.unwrap().is_empty());

    // A stale revision is refused, and so is a plan that isn't submitted.
    let err = f
        .approve_plan(&root, "stale", &Default::default(), &person())
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("isn't the submitted revision"),
        "{err}"
    );

    let (state, placements) = f
        .approve_plan(
            &root,
            &submitted.submitted_revision,
            &Default::default(),
            &person(),
        )
        .await
        .unwrap();
    assert_eq!(lifecycle::phase(&state), PLAN_PHASE_EXECUTING);
    assert_eq!(state.approved_revision, submitted.submitted_revision);
    assert_eq!(state.changed_by.actor, "ada@example.com");
    assert!(placements.iter().all(|p| p.problem.is_empty()));
    let graph = f.graph(&root).await.unwrap();
    assert_eq!(graph.approved.as_deref(), Some(graph.revision.as_str()));
    let execution = runs::execution(f, &root).await.unwrap().unwrap();
    assert_eq!(execution.revision, submitted.submitted_revision);
    let decided = approvals(&w, &root).await;
    let decided = decided.iter().find(|a| a.r#ref == item.r#ref).unwrap();
    assert!(decided.resolved && decided.applied && decided.resolution == "accept");

    r.pass().await.unwrap();
    assert_eq!(run_of(f, &root, &task).await.steps.len(), 1, "dispatched");
    assert!(matches!(
        f.approve_plan(
            &root,
            &submitted.submitted_revision,
            &Default::default(),
            &person()
        )
        .await,
        Err(factory_core::Error::FailedPrecondition(_))
    ));
}

#[tokio::test]
async fn a_plan_that_cant_be_placed_isnt_approved() {
    let w = World::new().await;
    let f = &w.factory;
    let root = plan(f).await;
    add_task(f, &root, "Elsewhere", "someone/unregistered").await;
    let (submitted, _) = f.submit_plan(&root, "", &who()).await.unwrap();
    let err = f
        .approve_plan(
            &root,
            &submitted.submitted_revision,
            &Default::default(),
            &person(),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("can't place"), "{err}");
    // Nothing was written: still submitted, nothing approved or executed.
    assert_eq!(phase_of(&w, &root).await, PLAN_PHASE_SUBMITTED);
    assert!(f.graph(&root).await.unwrap().approved.is_none());
    assert!(runs::execution(f, &root).await.unwrap().is_none());

    // Accepted from the inbox, it goes back to its planner with the reason.
    decide(&w, &root, "accept", "").await;
    w.reconciler("r1").pass().await.unwrap();
    let state = f.plan_state(&root).await.unwrap();
    assert_eq!(lifecycle::phase(&state), PLAN_PHASE_RETURNED);
    assert!(state.notes.contains("couldn't start"), "{}", state.notes);
}

#[tokio::test]
async fn a_write_reopens_a_submitted_plan() {
    let w = World::new().await;
    let f = &w.factory;
    let root = plan(f).await;
    add_task(f, &root, "Build it", REPO).await;
    let (submitted, item) = f.submit_plan(&root, "", &who()).await.unwrap();
    // A phase or an annotation isn't the plan's content.
    f.annotate(
        &root,
        factory_core::schema::RECONCILE_NOTE,
        Some(factory_core::payload::pack(&wg::ReconcileNote {
            text: "a note".into(),
            ..Default::default()
        })),
        &who(),
    )
    .await
    .unwrap();
    assert_eq!(phase_of(&w, &root).await, PLAN_PHASE_SUBMITTED);

    add_task(f, &root, "Test it", REPO).await;
    assert_eq!(phase_of(&w, &root).await, PLAN_PHASE_DRAFT);
    let withdrawn = approvals(&w, &root).await;
    let withdrawn = withdrawn.iter().find(|a| a.r#ref == item.r#ref).unwrap();
    assert_eq!(withdrawn.resolution, WITHDRAWN);
    // What was submitted can't be approved any more.
    assert!(
        f.approve_plan(
            &root,
            &submitted.submitted_revision,
            &Default::default(),
            &person()
        )
        .await
        .is_err()
    );
    // The reconciler leaves a withdrawn item alone.
    w.reconciler("r1").pass().await.unwrap();
    assert_eq!(phase_of(&w, &root).await, PLAN_PHASE_DRAFT);
}

/// A planning run submits once its planner is idle; a declined approval
/// brings the notes back to that planner, and its next idle turn submits
/// again; the next approval from the inbox starts the plan.
#[tokio::test]
async fn a_returned_plan_goes_back_to_its_planner() {
    let w = World::new().await;
    let f = &w.factory;
    let root = plan(f).await;
    let task = add_task(f, &root, "Build it", REPO).await;
    runs::queue_run(
        f,
        &root,
        &root,
        factory_core::executor::plan::NAME,
        "",
        "",
        &who(),
    )
    .await
    .unwrap();
    let r = w.reconciler("r1");
    r.pass().await.unwrap();
    w.driver.turn("sess-1");
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    let state = f.plan_state(&root).await.unwrap();
    assert_eq!(lifecycle::phase(&state), PLAN_PHASE_SUBMITTED);
    let planning = run_of(f, &root, &root).await;
    let first = approvals(&w, &root).await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].run, planning.r#ref, "the planning run submitted");

    // Idle passes while it waits change nothing.
    r.pass().await.unwrap();
    assert_eq!(approvals(&w, &root).await.len(), 1);

    decide(&w, &root, "decline", "Split the task in two.").await;
    r.pass().await.unwrap();
    assert_eq!(phase_of(&w, &root).await, PLAN_PHASE_RETURNED);
    r.pass().await.unwrap();
    let sent = w.driver.session("sess-1").unwrap().sent;
    assert_eq!(sent.len(), 2, "the prompt, then the notes: {sent:?}");
    assert!(sent[1].contains("Split the task in two."), "{}", sent[1]);
    // Sent once, while the planner works on them.
    r.pass().await.unwrap();
    assert_eq!(w.driver.session("sess-1").unwrap().sent.len(), 2);
    assert_eq!(phase_of(&w, &root).await, PLAN_PHASE_RETURNED);

    // The planner edits the plan (a draft again) and goes idle: submitted
    // again, with a new item.
    w.driver.turn("sess-1");
    f.create_node(
        Some(&root),
        TASK,
        spec("Build the other half", "", &task_on(REPO)),
        Default::default(),
        &Provenance::new("factory-planner", "workgraph-mcp"),
    )
    .await
    .unwrap();
    assert_eq!(phase_of(&w, &root).await, PLAN_PHASE_DRAFT);
    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    let state = f.plan_state(&root).await.unwrap();
    assert_eq!(lifecycle::phase(&state), PLAN_PHASE_SUBMITTED);
    assert_ne!(state.approval, first[0].r#ref);
    assert!(
        f.runs(&root).await.unwrap().len() == 1,
        "nothing dispatched yet"
    );

    // Accepted in the inbox: approved and started with the default
    // placements, and the planner follows the plan.
    decide(&w, &root, "accept", "").await;
    r.pass().await.unwrap();
    let state = f.plan_state(&root).await.unwrap();
    assert_eq!(lifecycle::phase(&state), PLAN_PHASE_EXECUTING);
    assert_eq!(state.changed_by.actor, "ada@example.com");
    r.pass().await.unwrap();
    assert_eq!(run_of(f, &root, &root).await.stage, "following");
    assert_eq!(run_of(f, &root, &task).await.steps.len(), 1, "dispatched");
}

#[tokio::test]
async fn abandoning_cancels_the_live_runs() {
    let w = World::new().await;
    let f = &w.factory;
    let root = plan(f).await;
    let task = add_task(f, &root, "Build it", REPO).await;
    execute(f, &root).await;
    let r = w.reconciler("r1");
    r.pass().await.unwrap();
    assert!(runs::is_live(&run_of(f, &root, &task).await));

    let state = f
        .abandon_plan(&root, "not needed", &person())
        .await
        .unwrap();
    assert_eq!(lifecycle::phase(&state), PLAN_PHASE_ABANDONED);
    let run = run_of(f, &root, &task).await;
    assert_eq!(run.state.as_known(), Some(wg::RunState::RUN_STATE_CANCELED));
    assert!(run.error.contains("not needed"), "{}", run.error);
    // Nothing more is dispatched.
    add_task(f, &root, "Later", REPO).await;
    r.pass().await.unwrap();
    r.pass().await.unwrap();
    assert_eq!(f.runs(&root).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_plan_is_done_when_every_node_is() {
    let w = World::new().await;
    let f = &w.factory;
    let root = plan(f).await;
    let a = add_task(f, &root, "Build it", REPO).await;
    let b = add_task(f, &root, "Test it", REPO).await;
    execute(f, &root).await;
    let r = w.reconciler("r1");
    f.set_phase(&a, wg::Phase::PHASE_DONE, &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    assert_eq!(phase_of(&w, &root).await, PLAN_PHASE_EXECUTING);
    f.set_phase(&b, wg::Phase::PHASE_DROPPED, &who())
        .await
        .unwrap();
    r.pass().await.unwrap();
    assert_eq!(phase_of(&w, &root).await, PLAN_PHASE_DONE);
}

/// A root from before the lifecycle reads as derived, and its first
/// transition writes the record.
#[tokio::test]
async fn an_old_root_derives_its_phase() {
    let w = World::new().await;
    let f = &w.factory;
    let root = plan(f).await;
    add_task(f, &root, "Build it", REPO).await;
    // Submitted the old way: an approval item, no record.
    let item = f
        .raise_attention(
            wg::Attention {
                kind: wg::AttentionKind::ATTENTION_KIND_APPROVAL.into(),
                node: root.clone(),
                summary: "Review the plan".into(),
                ..Default::default()
            },
            &who(),
        )
        .await
        .unwrap();
    let state = f.plan_state(&root).await.unwrap();
    assert_eq!(lifecycle::phase(&state), PLAN_PHASE_SUBMITTED);
    assert_eq!(state.approval, item.r#ref);
    assert_eq!(
        state.submitted_revision,
        f.graph(&root).await.unwrap().revision
    );
    // Accepted from the inbox, as before: it starts.
    w.factory
        .resolve_attention_with(&item.r#ref, "accept", "", None, &person())
        .await
        .unwrap();
    w.reconciler("r1").pass().await.unwrap();
    assert_eq!(phase_of(&w, &root).await, PLAN_PHASE_EXECUTING);

    // Executed the old way (approve, then StartExecution's record): executing.
    let other = plan(f).await;
    add_task(f, &other, "Build it", REPO).await;
    let revision = f.graph(&other).await.unwrap().revision;
    f.approve(&other, &revision, &who()).await.unwrap();
    assert_eq!(phase_of(&w, &other).await, PLAN_PHASE_SUBMITTED);
    runs::start_execution(f, &other, &revision, &Default::default(), &who())
        .await
        .unwrap();
    assert_eq!(phase_of(&w, &other).await, PLAN_PHASE_EXECUTING);
}

fn task_on(repo: &str) -> wg::Task {
    task(repo)
}
