//! factory.v1's action checks end to end: callers authenticated by bearer
//! tokens through Apps mode's middleware (`apps::require_caller`), each
//! grant's actions checked by `router_with`.
#![cfg(feature = "bin")]

use std::sync::Arc;

use connectrpc::ErrorCode;
use connectrpc::client::{ClientConfig, HttpClient};
use factory_core::authz::{Action, ActionSet, AuthzMode};
use factory_core::payload::{self, task};
use factory_core::schema::{PLAN, TASK};
use factory_core::{Factory, FactoryBuilder, Provenance, olai};
use factory_proto::connect_gen::factory::v1::FactoryServiceClient;
use factory_proto::v1;
use factory_proto::workgraph::v1 as wg;
use workgraph_mcp::auth::CallerAuth;
use workgraph_mcp::{Grant, Tokens, ToolPolicy};

type Client = FactoryServiceClient<HttpClient>;

struct Served {
    addr: std::net::SocketAddr,
    tokens: Tokens,
    factory: Arc<Factory>,
}

impl Served {
    fn client(&self, token: &str) -> Client {
        let uri = format!("http://{}", self.addr).parse().unwrap();
        let config = ClientConfig::new(uri)
            .with_default_header("authorization", format!("Bearer {token}"))
            .with_default_header("x-factory-actor", "someone-else");
        FactoryServiceClient::new(HttpClient::plaintext(), config)
    }
}

async fn serve(mode: AuthzMode) -> Served {
    let builder = FactoryBuilder::new();
    let backend = olai::sqlite("sqlite::memory:", &builder.schema().unwrap())
        .await
        .unwrap();
    let factory: Arc<Factory> = Arc::new(builder.build(Arc::new(backend)).unwrap());
    let tokens = Tokens::new();
    let auth: Arc<dyn CallerAuth> = Arc::new(tokens.clone());
    let router = factory_server::router_with(factory.clone(), mode).layer(
        axum::middleware::from_fn_with_state(auth, factory_server::apps::require_caller),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Served {
        addr,
        tokens,
        factory,
    }
}

fn on_repo() -> wg::Plan {
    wg::Plan {
        repos: vec![wg::Repo {
            slug: "o/r".into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

async fn plan(c: &Client) -> (String, String) {
    let root = c
        .create_node(v1::CreateNodeRequest {
            kind: PLAN.into(),
            spec: payload::spec("P", "", &on_repo()).into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .node
        .r#ref
        .clone();
    c.create_node(v1::CreateNodeRequest {
        parent: root.clone(),
        kind: TASK.into(),
        spec: payload::spec("A", "", &task("a", &[])).into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let revision = c
        .get_graph(v1::GetGraphRequest {
            root: root.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned()
        .revision
        .clone();
    (root, revision)
}

fn approve(root: &str, revision: &str) -> v1::ApproveRevisionRequest {
    v1::ApproveRevisionRequest {
        root: root.into(),
        root_hash: revision.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn an_agent_drafts_and_only_a_person_approves() {
    let served = serve(AuthzMode::Enforce).await;
    let planner = served.client(
        &served
            .tokens
            .mint(Grant::new("factory-planner", ToolPolicy::all()).role("planner")),
    );
    let (root, revision) = plan(&planner).await;

    let err = planner
        .approve_revision(approve(&root, &revision))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PermissionDenied);
    let message = err.message.unwrap_or_default();
    assert!(
        message.contains("factory-planner may not approve"),
        "the grant's actor, not the header's: {message}"
    );

    let reader = served.client(
        &served
            .tokens
            .mint(Grant::new("reader", ToolPolicy::all()).actions(ActionSet::of([Action::Read]))),
    );
    reader
        .list_graphs(v1::ListGraphsRequest::default())
        .await
        .unwrap();
    let err = reader
        .delete_node(v1::DeleteNodeRequest {
            r#ref: root.clone(),
            recursive: true,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PermissionDenied);

    let person = served.client(
        &served
            .tokens
            .mint(Grant::new("person@example.com", ToolPolicy::all()).apps()),
    );
    person
        .approve_revision(approve(&root, &revision))
        .await
        .unwrap();
}

#[tokio::test]
async fn log_mode_lets_everything_through() {
    let served = serve(AuthzMode::Log).await;
    let planner = served.client(
        &served
            .tokens
            .mint(Grant::new("factory-planner", ToolPolicy::all())),
    );
    let (root, revision) = plan(&planner).await;
    planner
        .approve_revision(approve(&root, &revision))
        .await
        .unwrap();
}

#[tokio::test]
async fn accepting_an_approval_item_needs_approve() {
    let served = serve(AuthzMode::Enforce).await;
    let operator = served.client(&served.tokens.mint(
        Grant::new("ops", ToolPolicy::all()).actions(ActionSet::all().without(Action::Approve)),
    ));
    let (root, _) = plan(&operator).await;
    let by = Provenance::new("test", "test");
    let raise = |kind: wg::AttentionKind| {
        served.factory.raise_attention(
            wg::Attention {
                kind: kind.into(),
                node: root.clone(),
                summary: "look".into(),
                ..Default::default()
            },
            &by,
        )
    };
    let approval = raise(wg::AttentionKind::ATTENTION_KIND_APPROVAL)
        .await
        .unwrap();
    let resolve = |item: &str, resolution: v1::Resolution| v1::ResolveAttentionRequest {
        r#ref: item.into(),
        resolution: resolution.into(),
        ..Default::default()
    };
    for resolution in [
        v1::Resolution::RESOLUTION_ACCEPT,
        v1::Resolution::RESOLUTION_DECLINE,
    ] {
        let err = operator
            .resolve_attention(resolve(&approval.r#ref, resolution))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied);
    }
    // Dismissing it, or answering anything else, is operating.
    operator
        .resolve_attention(resolve(&approval.r#ref, v1::Resolution::RESOLUTION_DISMISS))
        .await
        .unwrap();
    let ask = raise(wg::AttentionKind::ATTENTION_KIND_ASK).await.unwrap();
    operator
        .resolve_attention(resolve(&ask.r#ref, v1::Resolution::RESOLUTION_ACCEPT))
        .await
        .unwrap();
}
