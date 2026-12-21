//! FactoryService end to end: the router on a real port over an olai-store
//! backend, driven by the generated Connect client.

use std::sync::Arc;

use connectrpc::ErrorCode;
use connectrpc::client::{ClientConfig, HttpClient};
use factory_core::extension::{Declared, Extension, GateEvaluator, KindSpec};
use factory_core::payload::{self, task};
use factory_core::schema::{BLOCKED_BY, PLAN, RELATES_TO, TASK};
use factory_core::{Factory, FactoryBuilder, Provenance, Registry, olai};
use factory_proto::connect_gen::factory::v1::FactoryServiceClient;
use factory_proto::v1;
use factory_proto::workgraph::v1 as wg;

type Client = FactoryServiceClient<HttpClient>;

async fn serve() -> Client {
    serve_with(Registry::default()).await.0
}

async fn serve_with(registry: Registry) -> (Client, Arc<Factory>) {
    serve_built(FactoryBuilder::new(), registry).await
}

async fn serve_built(builder: FactoryBuilder, registry: Registry) -> (Client, Arc<Factory>) {
    let schema = builder.schema().unwrap();
    let backend = olai::sqlite("sqlite::memory:", &schema).await.unwrap();
    let factory = Arc::new(
        builder
            .build(Arc::new(backend))
            .unwrap()
            .with_registry(registry),
    );
    let served = factory.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, factory_server::router(served))
            .await
            .unwrap();
    });
    let uri = format!("http://{addr}").parse().unwrap();
    (
        FactoryServiceClient::new(HttpClient::plaintext(), ClientConfig::new(uri)),
        factory,
    )
}

async fn create(c: &Client, parent: &str, kind: &str, spec: wg::NodeSpec) -> String {
    c.create_node(v1::CreateNodeRequest {
        parent: parent.into(),
        kind: kind.into(),
        spec: spec.into(),
        ..Default::default()
    })
    .await
    .unwrap()
    .into_owned()
    .node
    .r#ref
    .clone()
}

/// A plan on one repo: its tasks inherit it.
fn on_repo() -> wg::Plan {
    wg::Plan {
        repos: vec![wg::Repo {
            slug: "o/r".into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn edge(kind: &str, from: &str, to: &str) -> wg::Edge {
    wg::Edge {
        kind: kind.into(),
        from: from.into(),
        to: to.into(),
        ..Default::default()
    }
}

async fn revision(c: &Client, root: &str) -> String {
    c.get_graph(v1::GetGraphRequest {
        root: root.into(),
        ..Default::default()
    })
    .await
    .unwrap()
    .into_owned()
    .revision
}

/// An extension the server has no code for: a node kind and a gate
/// condition, from messages outside the reference set.
struct Notes;

impl Extension for Notes {
    fn name(&self) -> &'static str {
        "notes"
    }
    fn kinds(&self) -> Vec<KindSpec> {
        vec![KindSpec::of::<wg::Learning>(wg::NodeKind {
            display_name: "Note".into(),
            ..Default::default()
        })]
    }
    fn gates(&self) -> Vec<Box<dyn GateEvaluator>> {
        vec![Box::new(Declared::<wg::DecisionOutcome>::new(
            "Decided",
            "A decision has an outcome.",
        ))]
    }
}

#[tokio::test]
async fn schema_lists_what_extensions_register() {
    let (c, _) = serve_built(FactoryBuilder::new().extension(Notes), Registry::default()).await;
    let resp = c
        .get_schema(v1::GetSchemaRequest::default())
        .await
        .unwrap()
        .into_owned();
    let schema = resp.schema.as_option().unwrap();
    let note = schema
        .node_kinds
        .iter()
        .find(|k| k.kind == wg::Learning::TYPE_URL)
        .expect("the extension's kind");
    assert_eq!(note.extension, "notes");
    let task = schema.node_kinds.iter().find(|k| k.kind == TASK).unwrap();
    assert_eq!(task.extension, "builtin");
    assert!(task.display.as_option().is_some_and(|d| !d.icon.is_empty()));
    let decided = schema
        .gate_conditions
        .iter()
        .find(|k| k.type_url == wg::DecisionOutcome::TYPE_URL)
        .expect("the extension's gate condition");
    assert_eq!(decided.display_name, "Decided");
    assert!(
        schema
            .gate_conditions
            .iter()
            .any(|k| k.type_url == wg::PrMerged::TYPE_URL && k.extension == "builtin")
    );
    let set = buffa_descriptor::DescriptorPool::decode(&resp.file_descriptor_set).unwrap();
    assert!(set.message_by_name("factory.workgraph.v1.Task").is_some());
    assert!(set.message_by_name("google.protobuf.Timestamp").is_some());
}

#[tokio::test]
async fn plans_edits_and_revisions() {
    let c = serve().await;

    let schema = c
        .get_schema(v1::GetSchemaRequest::default())
        .await
        .unwrap()
        .into_owned();
    assert_eq!(
        schema.schema.node_kinds.len(),
        4,
        "Plan, Task, Decision, Gate"
    );

    let root = create(&c, "", PLAN, payload::spec("P", "", &on_repo())).await;
    let a = create(
        &c,
        &root,
        TASK,
        payload::spec("A", "", &task("a", &["a.rs"])),
    )
    .await;
    let b = create(
        &c,
        &root,
        TASK,
        payload::spec("B", "", &task("b", &["b.rs"])),
    )
    .await;
    let a1 = create(&c, &a, TASK, payload::spec("A1", "", &task("a1", &[]))).await;

    // Schema rejections come back with their Connect codes.
    let err = c
        .create_node(v1::CreateNodeRequest {
            parent: root.clone(),
            kind: TASK.into(),
            spec: payload::spec("bad", "", &wg::Plan::default()).into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument);
    // A task needs a repo: under a plan that names none, its own.
    let bare = create(&c, "", PLAN, payload::spec("Q", "", &wg::Plan::default())).await;
    let err = c
        .create_node(v1::CreateNodeRequest {
            parent: bare,
            kind: TASK.into(),
            spec: payload::spec("no repo", "", &task("x", &[])).into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument);
    assert!(
        err.message
            .as_deref()
            .unwrap_or_default()
            .contains("needs a repo"),
        "{err:?}"
    );
    c.add_edge(v1::AddEdgeRequest {
        edge: edge(BLOCKED_BY, &b, &a).into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let err = c
        .add_edge(v1::AddEdgeRequest {
            edge: edge(BLOCKED_BY, &a, &b).into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition, "a cycle");

    // Approve, then change the plan in three ways.
    let approved = revision(&c, &root).await;
    c.approve_revision(v1::ApproveRevisionRequest {
        root: root.clone(),
        root_hash: approved.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    c.move_node(v1::MoveNodeRequest {
        r#ref: a1.clone(),
        new_parent: b.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    let node = c
        .get_graph(v1::GetGraphRequest {
            root: root.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .graph
        .nodes
        .iter()
        .find(|n| n.r#ref == a)
        .cloned()
        .unwrap();
    let mut spec = node.spec.clone().into_option().unwrap();
    spec.title = "A, sharper".into();
    c.update_node(v1::UpdateNodeRequest {
        r#ref: a.clone(),
        spec: spec.clone().into(),
        etag: node.metadata.etag.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    let err = c
        .update_node(v1::UpdateNodeRequest {
            r#ref: a.clone(),
            spec: spec.into(),
            etag: node.metadata.etag.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Aborted, "a stale etag");

    // A network edge isn't plan content.
    let before = c
        .list_revisions(v1::ListRevisionsRequest {
            root: root.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .revisions
        .len();
    c.add_edge(v1::AddEdgeRequest {
        edge: edge(RELATES_TO, &a, &b).into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let revisions = c
        .list_revisions(v1::ListRevisionsRequest {
            root: root.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .revisions;
    assert_eq!(revisions.len(), before);
    assert!(
        revisions
            .iter()
            .any(|r| r.approved && r.root_hash == approved)
    );
    assert_eq!(revisions[0].parent_root_hash, revisions[1].root_hash);
    assert_eq!(revisions[0].provenance.actor, "operator");

    // The diff against the approval, and the drift it implies.
    let diff = c
        .diff_revisions(v1::DiffRevisionsRequest {
            root: root.clone(),
            base: approved.clone(),
            compact: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .entries;
    let change = |key: &str| {
        diff.iter()
            .find(|e| e.key == key)
            .map(|e| e.change.as_known().unwrap())
    };
    assert_eq!(change(&a1), Some(v1::ChangeKind::CHANGE_KIND_MOVED));
    assert_eq!(change(&a), Some(v1::ChangeKind::CHANGE_KIND_MODIFIED));
    let moved = diff.iter().find(|e| e.key == a1).unwrap();
    assert_eq!(
        (moved.from_parent.as_str(), moved.to_parent.as_str()),
        (a.as_str(), b.as_str())
    );

    let state = c
        .get_graph(v1::GetGraphRequest {
            root: root.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(state.approved_revision, approved);
    assert!(state.drifted.contains(&a));

    let rev = c
        .get_revision(v1::GetRevisionRequest {
            root: root.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(rev.tree.subtree_hash, state.revision);
    assert!(rev.text.contains("## Task: A, sharper"));
    assert!(rev.sections.iter().any(|s| s.key == a1));
}

#[tokio::test]
async fn watch_streams_changes() {
    let c = serve().await;
    let root = create(&c, "", PLAN, payload::spec("P", "", &on_repo())).await;
    let mut stream = c
        .watch_graph(v1::WatchGraphRequest {
            root: root.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    let first = stream.message().await.unwrap().unwrap().to_owned_message();
    assert_eq!(first.revision, revision(&c, &root).await);

    create(&c, &root, TASK, payload::spec("A", "", &task("a", &[]))).await;
    let next = stream.message().await.unwrap().unwrap().to_owned_message();
    assert_ne!(next.revision, first.revision);
    assert!(next.sequence > first.sequence);
}

#[tokio::test]
async fn registry_and_runs() {
    let registry =
        Registry::from_yaml(include_str!("../../factory-core/registry.example.yaml")).unwrap();
    let (c, factory) = serve_with(registry).await;

    let profiles = c
        .list_profiles(v1::ListProfilesRequest::default())
        .await
        .unwrap()
        .into_owned()
        .profiles;
    let executor = profiles.iter().find(|p| p.name == "executor").unwrap();
    assert_eq!(executor.agent, "factory-executor");
    let repos = c
        .list_repos(v1::ListReposRequest::default())
        .await
        .unwrap()
        .into_owned()
        .repos;
    assert!(
        repos
            .iter()
            .any(|r| r.slug == "open-lakehouse/luminescent-lakehouse")
    );

    let root = factory_core::demo::seed(&factory).await.unwrap();
    let runs = c
        .list_runs(v1::ListRunsRequest {
            root: root.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .runs;
    let run = c
        .get_run(v1::GetRunRequest {
            root: root.clone(),
            run: runs[0].r#ref.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .run
        .into_option()
        .unwrap();
    assert_eq!(run.stage, "in_review");
    assert_eq!(run.steps.len(), 2);
    assert_eq!(run.artifacts.len(), 2);

    let err = c
        .start_run(v1::StartRunRequest {
            node: run.node.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition, "{err:?}");
    assert!(err.message.unwrap_or_default().contains("live run"));

    // A reported PR group lands on the run, numbered in order.
    let pr = |url: &str| wg::Artifact {
        artifact: Some(wg::artifact::Artifact::PullRequest(Box::new(
            wg::PullRequest {
                url: url.into(),
                ..Default::default()
            },
        ))),
        ..Default::default()
    };
    let reported = c
        .report_artifact(v1::ReportArtifactRequest {
            run: run.r#ref.clone(),
            artifacts: vec![pr("https://example.com/1"), pr("https://example.com/2")],
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .run
        .into_option()
        .unwrap();
    assert_eq!(reported.artifacts.len(), 4);
    match &reported.artifacts[3].artifact {
        Some(wg::artifact::Artifact::PullRequest(p)) => {
            assert_eq!((p.group.position, p.group.of), (2, 2));
        }
        other => panic!("expected a PR, got {other:?}"),
    }
    let err = c
        .report_artifact(v1::ReportArtifactRequest {
            run: "nope".into(),
            artifacts: vec![pr("https://example.com/1")],
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    let run = factory.run(&root, &run.r#ref).await.unwrap();

    // A run update reaches watchers with the run attached.
    let mut stream = c
        .watch_graph(v1::WatchGraphRequest {
            root: root.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    stream.message().await.unwrap().unwrap();
    let mut fixing = run.clone();
    fixing.stage = "fixing".into();
    factory
        .put_run(&fixing, &Provenance::new("reconciler", "test"))
        .await
        .unwrap();
    let next = stream.message().await.unwrap().unwrap().to_owned_message();
    match next.change {
        Some(v1::watch_graph_response::Change::Run(r)) => assert_eq!(r.stage, "fixing"),
        other => panic!("expected a run change, got {other:?}"),
    }
}

#[tokio::test]
async fn placements_are_chosen_at_submission() {
    let registry =
        Registry::from_yaml(include_str!("../../factory-core/registry.example.yaml")).unwrap();
    let (c, factory) = serve_with(registry).await;
    let envs = c
        .list_environments(v1::ListEnvironmentsRequest::default())
        .await
        .unwrap()
        .into_owned();
    assert_eq!(envs.default_environment, "local");
    assert!(envs.environments.iter().any(|e| e.name == "sandbox"));

    let root = factory_core::demo::seed(&factory).await.unwrap();
    let resolve = |environment: &str| {
        let c = c.clone();
        let root = root.clone();
        let environment = environment.to_owned();
        async move {
            c.resolve_placements(v1::ResolvePlacementsRequest {
                root,
                choice: wg::PlacementChoice {
                    environment,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned()
        }
    };
    let local = resolve("").await;
    assert!(local.placeable, "{:?}", local.placements);
    let exec = local
        .placements
        .iter()
        .find(|p| p.role == "executor")
        .unwrap();
    assert_eq!(exec.environment, "local");
    assert!(exec.requires.contains(&"gh-stack".to_owned()));
    let sandbox = resolve("sandbox").await;
    assert!(
        sandbox
            .placements
            .iter()
            .filter(|p| p.role == "executor")
            .all(|p| p.environment == "sandbox")
    );

    // Execution is refused against a stale revision, and a strict per-node
    // choice that misses a requirement names the node.
    let state = factory.graph(&root).await.unwrap();
    let err = c
        .start_execution(v1::StartExecutionRequest {
            root: root.clone(),
            revision: "stale".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition);
    let approved = state.approved.clone().unwrap();
    let task = exec.node.clone();
    let err = c
        .start_execution(v1::StartExecutionRequest {
            root: root.clone(),
            revision: approved.clone(),
            choice: wg::PlacementChoice {
                nodes: [(task.clone(), "nowhere".to_owned())].into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition);
    assert!(err.message.as_deref().unwrap_or_default().contains(&task));
    let placed = c
        .start_execution(v1::StartExecutionRequest {
            root,
            revision: approved,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert!(
        placed.placements.iter().all(|p| p.problem.is_empty()),
        "placeable: the execution starts"
    );
}

#[tokio::test]
async fn run_rpcs_record_what_the_reconciler_acts_on() {
    let registry =
        Registry::from_yaml(include_str!("../../factory-core/registry.example.yaml")).unwrap();
    let (c, factory) = serve_with(registry).await;

    let planning = c
        .start_planning(v1::StartPlanningRequest {
            goal: "# Typed graphs\n\nStore them.".into(),
            repos: vec!["open-lakehouse/luminescent-lakehouse".into()],
            environment: "local".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    let root = planning.root.into_option().unwrap();
    assert_eq!(root.spec.title, "Typed graphs");
    let run = planning.run.into_option().unwrap();
    assert_eq!(
        (run.executor.as_str(), run.environment.as_str()),
        ("plan.v1", "local")
    );
    assert_eq!(run.state.as_known(), Some(wg::RunState::RUN_STATE_QUEUED));
    let err = c
        .start_planning(v1::StartPlanningRequest {
            goal: "x".into(),
            repos: vec!["nobody/nothing".into()],
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument);

    let canceled = c
        .cancel_run(v1::CancelRunRequest {
            run: run.r#ref.clone(),
            reason: "not now".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .run
        .into_option()
        .unwrap();
    assert_eq!(
        canceled.state.as_known(),
        Some(wg::RunState::RUN_STATE_CANCELED)
    );
    assert_eq!(canceled.error, "not now");
    let retried = c
        .retry_run(v1::RetryRunRequest {
            run: run.r#ref.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .run
        .into_option()
        .unwrap();
    assert_eq!(
        (retried.attempt, retried.environment.as_str()),
        (2, "local")
    );

    // StartExecution records the execution.
    let t = create(
        &c,
        &root.r#ref,
        TASK,
        payload::spec(
            "Build",
            "",
            &wg::Task {
                repo: "open-lakehouse/luminescent-lakehouse".into(),
                ..Default::default()
            },
        ),
    )
    .await;
    let rev = factory.graph(&root.r#ref).await.unwrap().revision;
    c.approve_revision(v1::ApproveRevisionRequest {
        root: root.r#ref.clone(),
        root_hash: rev.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    let started = c
        .start_execution(v1::StartExecutionRequest {
            root: root.r#ref.clone(),
            revision: rev.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert!(started.placements.iter().any(|p| p.node == t));
    let execution = factory_server::runs::execution(&factory, &root.r#ref)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(execution.revision, rev);

    // StartRun with an environment that can't place it is refused.
    let err = c
        .start_run(v1::StartRunRequest {
            node: t.clone(),
            environment: "nowhere".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition, "{err:?}");
    let task_run = c
        .start_run(v1::StartRunRequest {
            node: t.clone(),
            profile: "executor".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .run
        .into_option()
        .unwrap();
    assert_eq!(
        (task_run.executor.as_str(), task_run.profile.as_str()),
        ("task.v1", "executor")
    );

    // A PR group reported in order.
    let pr = |n: u32, position: u32| wg::Artifact {
        artifact: Some(wg::artifact::Artifact::PullRequest(Box::new(
            wg::PullRequest {
                url: format!("https://github.com/o/r/pull/{n}"),
                group: wg::Group {
                    name: "stack".into(),
                    position,
                    of: 2,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            },
        ))),
        ..Default::default()
    };
    let reported = c
        .report_artifact(v1::ReportArtifactRequest {
            run: task_run.r#ref.clone(),
            artifacts: vec![pr(1, 1), pr(2, 2)],
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .run
        .into_option()
        .unwrap();
    assert_eq!(reported.artifacts.len(), 2);

    // The inbox.
    let item = factory
        .raise_attention(
            wg::Attention {
                kind: wg::AttentionKind::ATTENTION_KIND_GATE.into(),
                node: t.clone(),
                summary: "Confirm".into(),
                ..Default::default()
            },
            &Provenance::new("reconciler", "test"),
        )
        .await
        .unwrap();
    let inbox = c
        .list_attention(v1::ListAttentionRequest {
            root: root.r#ref.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .items;
    assert_eq!(inbox.len(), 1);
    let err = c
        .resolve_attention(v1::ResolveAttentionRequest {
            r#ref: item.r#ref.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument);
    // Only a review escalation's PRs can be taken over.
    let err = c
        .resolve_attention(v1::ResolveAttentionRequest {
            r#ref: item.r#ref.clone(),
            resolution: v1::Resolution::RESOLUTION_TAKE_OVER.into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument);
    let resolved = c
        .resolve_attention(v1::ResolveAttentionRequest {
            r#ref: item.r#ref.clone(),
            resolution: v1::Resolution::RESOLUTION_ACCEPT.into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .item
        .into_option()
        .unwrap();
    assert!(resolved.resolved && resolved.resolution == "accept");
    assert_eq!(resolved.resolved_by, "operator");
    assert!(
        c.list_attention(v1::ListAttentionRequest::default())
            .await
            .unwrap()
            .into_owned()
            .items
            .is_empty()
    );
}

/// A run of `node`: holding a place in `env` (a session there), or waiting
/// for one since `since`.
fn place_run(r: &str, node: &str, env: &str, since: Option<i64>) -> wg::Run {
    let mut run = wg::Run {
        r#ref: r.into(),
        node: node.into(),
        attempt: 1,
        ..Default::default()
    };
    match since {
        None => {
            let session = wg::OmnigentSession {
                spec: wg::ResolvedSessionSpec {
                    environment: env.into(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            };
            run.state = wg::RunState::RUN_STATE_WORKING.into();
            run.steps = vec![wg::Step {
                payload: payload::pack(&session).into(),
                ..Default::default()
            }];
        }
        Some(seconds) => {
            run.state = wg::RunState::RUN_STATE_QUEUED.into();
            run.waiting = wg::PlaceWait {
                environment: env.into(),
                since: buffa_types::google::protobuf::Timestamp {
                    seconds,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }
            .into();
        }
    }
    run
}

#[tokio::test]
async fn list_places_orders_the_line_across_graphs() {
    let registry =
        Registry::from_yaml(include_str!("../../factory-core/registry.example.yaml")).unwrap();
    let (c, factory) = serve_with(registry).await;
    let places = || async {
        c.list_places(v1::ListPlacesRequest::default())
            .await
            .unwrap()
            .into_owned()
            .environments
    };
    // Only the capped environment has places, empty while nothing runs.
    let envs = places().await;
    assert_eq!(envs.len(), 1);
    assert_eq!(
        (envs[0].environment.as_str(), envs[0].max_sessions),
        ("sandbox", 4)
    );
    assert!(envs[0].held.is_empty() && envs[0].waiting.is_empty());

    let ga = create(&c, "", PLAN, payload::spec("A", "", &on_repo())).await;
    let gb = create(&c, "", PLAN, payload::spec("B", "", &on_repo())).await;
    let a1 = create(&c, &ga, TASK, payload::spec("a1", "", &task("a1", &[]))).await;
    let a2 = create(&c, &ga, TASK, payload::spec("a2", "", &task("a2", &[]))).await;
    let b1 = create(&c, &gb, TASK, payload::spec("b1", "", &task("b1", &[]))).await;
    let (ra1, ra2, rb1) = (olai::new_ref(), olai::new_ref(), olai::new_ref());
    let p = Provenance::new("reconciler", "test");
    for run in [
        place_run(&ra1, &a1, "sandbox", None),
        place_run(&ra2, &a2, "sandbox", Some(300)),
        place_run(&rb1, &b1, "sandbox", Some(200)),
    ] {
        factory.put_run(&run, &p).await.unwrap();
    }

    let envs = places().await;
    let sandbox = &envs[0];
    let held: Vec<_> = sandbox
        .held
        .iter()
        .map(|r| (r.run.as_str(), r.root.as_str()))
        .collect();
    assert_eq!(held, [(ra1.as_str(), ga.as_str())]);
    let line: Vec<_> = sandbox
        .waiting
        .iter()
        .map(|r| {
            (
                r.run.as_str(),
                r.root.as_str(),
                r.node.as_str(),
                r.since.seconds,
            )
        })
        .collect();
    assert_eq!(
        line,
        [
            (rb1.as_str(), gb.as_str(), b1.as_str(), 200),
            (ra2.as_str(), ga.as_str(), a2.as_str(), 300)
        ],
        "first come, first served, whichever graph"
    );
}

#[tokio::test]
async fn pause_and_resume_a_run() {
    let registry =
        Registry::from_yaml(include_str!("../../factory-core/registry.example.yaml")).unwrap();
    let (c, factory) = serve_with(registry).await;
    let root = factory_core::demo::seed(&factory).await.unwrap();
    let runs = c
        .list_runs(v1::ListRunsRequest {
            root: root.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .runs;
    let live = runs[0].r#ref.clone();

    let err = c
        .resume_run(v1::ResumeRunRequest {
            run: live.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::FailedPrecondition, "not paused");

    let paused = c
        .pause_run(v1::PauseRunRequest {
            run: live.clone(),
            reason: "checking the plan".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .run
        .into_option()
        .unwrap();
    assert_eq!(
        paused.state.as_known(),
        Some(wg::RunState::RUN_STATE_PAUSED)
    );
    let pause = paused.pause.into_option().unwrap();
    assert_eq!(
        (pause.signal.as_str(), pause.detail.as_str()),
        ("operator", "checking the plan")
    );
    // Pausing again changes nothing, and there's one intervention.
    c.pause_run(v1::PauseRunRequest {
        run: live.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    let interventions = || async {
        factory
            .attention(Some(&root), true)
            .await
            .unwrap()
            .into_iter()
            .filter(|a| a.kind.as_known() == Some(wg::AttentionKind::ATTENTION_KIND_INTERVENTION))
            .collect::<Vec<_>>()
    };
    let items = interventions().await;
    assert_eq!(items.len(), 1);
    assert!(
        items[0]
            .summary
            .contains("paused the run: checking the plan")
    );

    // Resuming resolves it; the reconciler acts on that. The answer is the
    // resumed run, not the paused one.
    let resumed = c
        .resume_run(v1::ResumeRunRequest {
            run: live.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .run
        .into_option()
        .unwrap();
    assert_eq!(
        resumed.state.as_known(),
        Some(wg::RunState::RUN_STATE_WORKING)
    );
    assert!(resumed.pause.as_option().is_none());
    let items = interventions().await;
    assert_eq!(
        (items[0].resolved, items[0].resolution.as_str()),
        (true, "resume")
    );

    // An intervention resolves with resume or cancel.
    let other = factory
        .raise_attention(
            wg::Attention {
                kind: wg::AttentionKind::ATTENTION_KIND_INTERVENTION.into(),
                node: root.clone(),
                summary: "x".into(),
                ..Default::default()
            },
            &Provenance::new("operator", "test"),
        )
        .await
        .unwrap();
    let item = c
        .resolve_attention(v1::ResolveAttentionRequest {
            r#ref: other.r#ref.clone(),
            resolution: v1::Resolution::RESOLUTION_CANCEL.into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .item
        .into_option()
        .unwrap();
    assert_eq!(item.resolution, "cancel");
}

/// The plan lifecycle's RPCs end to end: submit, return with notes, a write
/// that reopens, submit again, approve and start in one call; the phase on
/// `ListGraphs` and in `WatchGraph`.
#[tokio::test]
async fn a_plans_lifecycle() {
    use wg::PlanPhase::*;
    let registry =
        Registry::from_yaml(include_str!("../../factory-core/registry.example.yaml")).unwrap();
    let (c, factory) = serve_with(registry).await;
    let on_registry = wg::Plan {
        repos: vec![
            factory
                .registry()
                .repo("open-lakehouse/luminescent-lakehouse")
                .unwrap()
                .clone(),
        ],
        ..Default::default()
    };
    let root = create(&c, "", PLAN, payload::spec("P", "", &on_registry)).await;
    create(&c, &root, TASK, payload::spec("A", "", &task("a", &[]))).await;
    let phase = |p: &wg::PlanState| p.phase.as_known().unwrap();
    let state = || async {
        c.get_plan_state(v1::GetPlanStateRequest {
            root: root.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .plan
        .clone()
    };
    assert_eq!(phase(&*state().await), PLAN_PHASE_DRAFT);

    let mut stream = c
        .watch_graph(v1::WatchGraphRequest {
            root: root.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    stream.message().await.unwrap().unwrap();

    let submitted = c
        .submit_plan(v1::SubmitPlanRequest {
            root: root.clone(),
            note: "Ready.".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(phase(&submitted.plan), PLAN_PHASE_SUBMITTED);
    assert_eq!(submitted.plan.approval, submitted.approval.r#ref);
    // Its approval item and the new phase reach the watcher.
    let mut saw_plan = false;
    for _ in 0..4 {
        let msg = stream.message().await.unwrap().unwrap().to_owned_message();
        if let Some(v1::watch_graph_response::Change::Plan(p)) = msg.change {
            assert_eq!(phase(&p), PLAN_PHASE_SUBMITTED);
            saw_plan = true;
            break;
        }
    }
    assert!(saw_plan, "the watcher hears the transition");
    let graphs = c
        .list_graphs(v1::ListGraphsRequest::default())
        .await
        .unwrap()
        .into_owned();
    let summary = graphs.graphs.iter().find(|g| g.root.r#ref == root).unwrap();
    assert_eq!(phase(&summary.plan), PLAN_PHASE_SUBMITTED);

    let revision = submitted.plan.submitted_revision.clone();
    let err = c
        .return_plan(v1::ReturnPlanRequest {
            root: root.clone(),
            revision: revision.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument, "notes are required");
    let returned = c
        .return_plan(v1::ReturnPlanRequest {
            root: root.clone(),
            revision: revision.clone(),
            notes: "Add tests.".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(phase(&returned.plan), PLAN_PHASE_RETURNED);
    assert_eq!(returned.plan.notes, "Add tests.");
    let err = c
        .approve_plan(v1::ApprovePlanRequest {
            root: root.clone(),
            revision: revision.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(
        err.code,
        ErrorCode::FailedPrecondition,
        "returned, not submitted"
    );

    create(&c, &root, TASK, payload::spec("Tests", "", &task("t", &[]))).await;
    assert_eq!(phase(&*state().await), PLAN_PHASE_DRAFT);
    let submitted = c
        .submit_plan(v1::SubmitPlanRequest {
            root: root.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    let approved = c
        .approve_plan(v1::ApprovePlanRequest {
            root: root.clone(),
            revision: submitted.plan.submitted_revision.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(phase(&approved.plan), PLAN_PHASE_EXECUTING);
    assert!(!approved.placements.is_empty());
    assert_eq!(
        revision_approved(&c, &root).await,
        submitted.plan.submitted_revision
    );
    let execution = factory_server::runs::execution(&factory, &root)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(execution.revision, submitted.plan.submitted_revision);

    let abandoned = c
        .abandon_plan(v1::AbandonPlanRequest {
            root: root.clone(),
            reason: "superseded".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(phase(&abandoned.plan), PLAN_PHASE_ABANDONED);
}

async fn revision_approved(c: &Client, root: &str) -> String {
    c.get_graph(v1::GetGraphRequest {
        root: root.into(),
        ..Default::default()
    })
    .await
    .unwrap()
    .into_owned()
    .approved_revision
    .clone()
}
