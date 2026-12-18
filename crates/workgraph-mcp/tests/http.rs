//! workgraph-mcp end to end: the demo plan on the in-memory backend, served
//! over Streamable HTTP behind bearer tokens, and driven by rmcp's client,
//! as an agent (and the desktop's side channel) would.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use factory_core::authz::{Action, ActionSet, AuthzMode};
use factory_core::tool::{
    MCP_APP_MIME_TYPE, ToolCall, ToolHandler, ToolOutput, ToolSpec, UiResource,
};
use factory_core::{Extension, Factory, FactoryBuilder, condition, olai};
use factory_proto::workgraph::v1 as wg;
use rmcp::ServiceExt;
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, ContentBlock,
    ErrorCode, ExtensionCapabilities, Implementation, ReadResourceRequestParams, ResourceContents,
};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};
use workgraph_mcp::authz::{Ask, Decide, EntityRef};
use workgraph_mcp::{Grant, Tokens, ToolPolicy, UI_EXTENSION, WorkgraphMcp, http};

// An extension that adds a tool for the model and one for an MCP App.

struct Whoami;
#[async_trait]
impl ToolHandler for Whoami {
    async fn call(&self, call: ToolCall<'_>) -> factory_core::Result<ToolOutput> {
        Ok(ToolOutput::json(json!({
            "actor": call.caller.actor,
            "role": call.caller.role,
            "graphs": call.factory.list_graphs().await?.len(),
            "arguments": call.arguments,
        })))
    }
}

struct Audit;
impl Extension for Audit {
    fn name(&self) -> &'static str {
        "audit"
    }
    fn mcp_tools(&self) -> Vec<ToolSpec> {
        let any = json!({ "type": "object" });
        vec![
            ToolSpec::new("audit_whoami", "Who's calling.", any.clone(), Whoami).read_only(),
            ToolSpec::new("audit_approve", "Approve, from the app.", any, Whoami)
                .app_only()
                .ui("ui://audit/view"),
        ]
    }
    fn ui_resources(&self) -> Vec<UiResource> {
        vec![
            UiResource::new("ui://audit/view", "audit", "<!doctype html><p>audit</p>")
                .prefers_border(false),
        ]
    }
}

/// An extension whose view takes plan review's URI.
struct ViewClash;
impl Extension for ViewClash {
    fn name(&self) -> &'static str {
        "view-clash"
    }
    fn ui_resources(&self) -> Vec<UiResource> {
        vec![UiResource::new(
            workgraph_mcp::review::PLAN_VIEW,
            "mine",
            "",
        )]
    }
}

struct Clash;
impl Extension for Clash {
    fn name(&self) -> &'static str {
        "clash"
    }
    fn mcp_tools(&self) -> Vec<ToolSpec> {
        vec![ToolSpec::new("plan_read", "", json!({}), Whoami)]
    }
}

struct Served {
    url: String,
    tokens: Tokens,
    factory: Arc<Factory>,
    root: String,
    run: wg::Run,
}

async fn factory(builder: FactoryBuilder) -> Arc<Factory> {
    let backend = Arc::new(olai::in_memory(&builder.schema().unwrap()));
    Arc::new(builder.build(backend).unwrap())
}

async fn serve() -> Served {
    serve_with(None).await
}

/// The demo, served with `control_room` as the control room's URL.
async fn serve_with(control_room: Option<&str>) -> Served {
    serve_authz(control_room, AuthzMode::default()).await
}

/// The demo, checking each tool's action in `mode`.
async fn serve_authz(control_room: Option<&str>, mode: AuthzMode) -> Served {
    serve_full(control_room, mode, None).await
}

/// The demo, checking each tool's action in `mode`, with `pdp` (and whether
/// to ask for four eyes) deciding for the callers it knows.
async fn serve_full(
    control_room: Option<&str>,
    mode: AuthzMode,
    pdp: Option<(Arc<dyn Decide>, bool)>,
) -> Served {
    // The example registry, so an approved plan's sessions can be placed.
    let builder = FactoryBuilder::new().extension(Audit);
    let backend = Arc::new(olai::in_memory(&builder.schema().unwrap()));
    let factory = Arc::new(
        builder
            .build(backend)
            .unwrap()
            .with_registry(factory_core::Registry::from_yaml(EXAMPLE_REGISTRY).unwrap()),
    );
    let root = factory_core::demo::seed(&factory).await.unwrap();
    let run = factory.runs(&root).await.unwrap().remove(0);
    let tokens = Tokens::new();
    let mut server = WorkgraphMcp::new(factory.clone()).unwrap().with_authz(mode);
    if let Some((pdp, four_eyes)) = pdp {
        server = server.with_pdp(pdp, four_eyes);
    }
    if let Some(url) = control_room {
        server = server.with_control_room(url);
    }
    let router = http::router(server, tokens.clone(), http::PATH, http::config(&[]));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    Served {
        url: format!("http://{addr}{}", http::PATH),
        tokens,
        factory,
        root,
        run,
    }
}

const EXAMPLE_REGISTRY: &str = include_str!("../../factory-core/registry.example.yaml");

type Client = RunningService<RoleClient, ClientConfig>;

fn client_config(apps: bool) -> ClientConfig {
    let capabilities = if apps {
        let mut extensions = ExtensionCapabilities::new();
        extensions.insert(
            UI_EXTENSION.into(),
            serde_json::from_value(json!({ "mimeTypes": ["text/html;profile=mcp-app"] })).unwrap(),
        );
        ClientCapabilities::builder()
            .enable_extensions_with(extensions)
            .build()
    } else {
        ClientCapabilities::default()
    };
    ClientConfig::new(capabilities, Implementation::new("test-agent", "0"))
}

/// An agent's client (2025-11-25, as Omnigent's), or with `apps` an MCP Apps
/// host's: on 2026-07-28, whose capabilities travel with every request. The
/// server keeps no session, so a 2025-11-25 client's `initialize` declaration
/// wouldn't reach its next request (the desktop repeats it in each `_meta`).
async fn connect(served: &Served, token: &str, apps: bool) -> Client {
    let transport =
        StreamableHttpClientTransportConfig::with_uri(served.url.as_str()).auth_header(token);
    if apps {
        connect_versioned(transport, true, rmcp::model::ProtocolVersion::LATEST).await
    } else {
        client_config(false)
            .serve(StreamableHttpClientTransport::from_config(transport))
            .await
            .unwrap()
    }
}

async fn names(client: &Client) -> Vec<String> {
    let mut names: Vec<String> = client
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    names.sort();
    names
}

/// Every result is text plus structured content: never a resource.
fn checked(result: CallToolResult) -> CallToolResult {
    for block in &result.content {
        assert!(
            matches!(block, ContentBlock::Text(_)),
            "only text content reaches a client: {block:?}"
        );
    }
    result
}

async fn try_call(
    client: &Client,
    name: &str,
    args: Value,
) -> Result<CallToolResult, rmcp::ServiceError> {
    let Value::Object(args) = args else {
        panic!("arguments are an object")
    };
    client
        .call_tool(CallToolRequestParams::new(name.to_owned()).with_arguments(args))
        .await
        .map(checked)
}

/// A successful call's structured result.
async fn call(client: &Client, name: &str, args: Value) -> Value {
    let result = try_call(client, name, args).await.unwrap();
    assert_ne!(result.is_error, Some(true), "{name}: {:?}", result.content);
    result.structured_content.expect("structured content")
}

/// A successful call's text and structured result.
async fn call_text(client: &Client, name: &str, args: Value) -> (String, Value) {
    let result = try_call(client, name, args).await.unwrap();
    assert_ne!(result.is_error, Some(true), "{name}: {:?}", result.content);
    let text = result
        .content
        .iter()
        .filter_map(ContentBlock::as_text)
        .map(|t| t.text.clone())
        .collect();
    (text, result.structured_content.expect("structured content"))
}

/// A call that fails on a domain error (not found, invalid, precondition,
/// conflict): a JSON-RPC `-32602`, whose message the AI Gateway keeps, unlike
/// an `isError` result's text. Returns the message.
async fn call_err(client: &Client, name: &str, args: Value) -> String {
    match try_call(client, name, args).await {
        Err(rmcp::ServiceError::McpError(error)) => {
            assert_eq!(error.code, ErrorCode::INVALID_PARAMS, "{name}: {error:?}");
            error.message.into_owned()
        }
        other => panic!("{name} should fail with a JSON-RPC error: {other:?}"),
    }
}

/// The built-in tools every policy-allowed client sees.
const BUILTIN: [&str; 14] = [
    "add_edge",
    "add_item",
    "annotate",
    "create_plan",
    "item_read",
    "list_profiles",
    "list_repos",
    "open_plan_review",
    "plan_read",
    "propose",
    "ready",
    "report_change",
    "submit",
    "update_item",
];

/// The built-in app-only tools: an MCP Apps client with an apps grant only.
const APP_ONLY: [&str; 2] = ["approve_revision", "return_plan"];

#[tokio::test]
async fn requests_need_a_live_token() {
    let served = serve().await;
    let init = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": { "name": "curl", "version": "0" } }
    });
    let post = |token: Option<&str>| {
        let mut req = reqwest::Client::new()
            .post(&served.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body(init.to_string());
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.send()
    };
    for token in [None, Some("nope")] {
        let res = post(token).await.unwrap();
        assert_eq!(res.status(), 401, "{token:?}");
        let challenge = res.headers()["www-authenticate"].to_str().unwrap();
        assert!(challenge.starts_with("Bearer "), "{challenge}");
    }
    let token = served
        .tokens
        .mint(Grant::new("operator", ToolPolicy::all()));
    assert_eq!(post(Some(&token)).await.unwrap().status(), 200);

    // Revoking a token ends its session's access at once.
    let client = connect(&served, &token, false).await;
    call(&client, "list_repos", json!({})).await;
    assert!(served.tokens.revoke(&token));
    assert!(try_call(&client, "list_repos", json!({})).await.is_err());
}

#[tokio::test]
async fn the_policy_decides_what_a_token_sees() {
    let served = serve().await;
    // `apps`: the client declares MCP Apps; `host`: the grant is an apps
    // host's (the desktop's), not an agent's.
    let list = async |policy: &str, apps: bool, host: bool| {
        let mut grant = Grant::new("someone", policy.parse().unwrap()).role("whatever");
        if host {
            grant = grant.apps();
        }
        let token = served.tokens.mint(grant);
        names(&connect(&served, &token, apps).await).await
    };

    let mut everything: Vec<String> = BUILTIN.iter().map(|s| (*s).to_owned()).collect();
    everything.push("audit_whoami".into());
    everything.sort();
    assert_eq!(list("*", false, false).await, everything);

    // App-only tools exist only for an apps host's grant on a client that
    // declares MCP Apps: an agent's token never sees them, whatever its
    // client declares.
    assert_eq!(list("*", true, false).await, everything);
    assert_eq!(list("*", false, true).await, everything);
    let mut with_app = everything.clone();
    with_app.push("audit_approve".into());
    with_app.extend(APP_ONLY.map(String::from));
    with_app.sort();
    assert_eq!(list("*", true, true).await, with_app);

    assert_eq!(
        list("@read", true, true).await,
        [
            "audit_whoami",
            "item_read",
            "list_profiles",
            "list_repos",
            "open_plan_review",
            "plan_read",
            "ready"
        ]
    );
    assert_eq!(
        list("plan_read,ready,report_change", false, false).await,
        ["plan_read", "ready", "report_change"]
    );
    assert_eq!(
        list("audit_*", true, true).await,
        ["audit_approve", "audit_whoami"]
    );
    assert_eq!(list("audit_*", true, false).await, ["audit_whoami"]);
    assert_eq!(
        list("@write,!add_*,!audit_*", true, true).await,
        [
            "annotate",
            "approve_revision",
            "create_plan",
            "propose",
            "report_change",
            "return_plan",
            "submit",
            "update_item"
        ]
    );
    assert!(
        list("", false, false).await.is_empty(),
        "an empty policy allows nothing"
    );

    // A tool outside the policy doesn't exist for the caller.
    let token = served
        .tokens
        .mint(Grant::new("reader", ToolPolicy::read_only()));
    let client = connect(&served, &token, false).await;
    let err = try_call(&client, "add_item", json!({})).await.unwrap_err();
    assert!(err.to_string().contains("unknown tool"), "{err}");
    let err = try_call(&client, "audit_approve", json!({}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("unknown tool"), "{err}");

    // An extension's tool runs with the caller's grant.
    let who = call(&client, "audit_whoami", json!({ "x": 1 })).await;
    assert_eq!(who["actor"], "reader");
    assert_eq!(who["arguments"]["x"], 1);
}

#[tokio::test]
async fn app_tools_carry_their_ui_metadata() {
    let served = serve().await;
    let token = served
        .tokens
        .mint(Grant::new("operator", ToolPolicy::all()).apps());
    let client = connect(&served, &token, true).await;
    let tools = client.list_all_tools().await.unwrap();
    let review = tools.iter().find(|t| t.name == "open_plan_review").unwrap();
    let meta = serde_json::to_value(review.meta.as_ref().unwrap()).unwrap();
    assert_eq!(
        meta,
        json!({ "ui": { "resourceUri": "ui://factory/plan" } })
    );
    assert_eq!(
        review.annotations.as_ref().unwrap().read_only_hint,
        Some(true)
    );
    for name in APP_ONLY {
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        let meta = serde_json::to_value(tool.meta.as_ref().unwrap()).unwrap();
        assert_eq!(meta, json!({ "ui": { "visibility": ["app"] } }), "{name}");
    }
    let approve = tools.iter().find(|t| t.name == "audit_approve").unwrap();
    let meta = serde_json::to_value(approve.meta.as_ref().unwrap()).unwrap();
    assert_eq!(meta["ui"]["visibility"], json!(["app"]));
    assert_eq!(meta["ui"]["resourceUri"], "ui://audit/view");
    let read = tools.iter().find(|t| t.name == "plan_read").unwrap();
    assert_eq!(
        read.annotations.as_ref().unwrap().read_only_hint,
        Some(true)
    );
    assert!(read.meta.is_none());
    call(&client, "audit_approve", json!({})).await;
}

#[tokio::test]
async fn an_agent_reads_and_amends_its_plan() {
    let served = serve().await;
    let (root, run) = (&served.root, &served.run);
    let grant = Grant::new("factory-executor", ToolPolicy::all())
        .role("executor")
        .root(root.clone())
        .run(run.r#ref.clone())
        .node(run.node.clone());
    let client = connect(&served, &served.tokens.mint(grant), false).await;

    // Reads default to the session's plan.
    let plan = call(&client, "plan_read", json!({})).await;
    assert_eq!(plan["root"], root.as_str());
    let state = served.factory.graph(root).await.unwrap();
    assert_eq!(
        plan["items"].as_array().unwrap().len(),
        state.graph.nodes.len()
    );
    assert_eq!(plan["revision"], state.revision.as_str());
    assert!(
        plan["edges"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["kind"] != "child_of")
    );

    let ready = call(&client, "ready", json!({})).await;
    let expected = state
        .graph
        .nodes
        .iter()
        .filter(|n| {
            n.status
                .conditions
                .iter()
                .any(|c| c.r#type == condition::READY && c.status)
        })
        .count();
    assert_eq!(ready["ready"].as_array().unwrap().len(), expected);

    let item = call(&client, "item_read", json!({ "ref": run.node })).await;
    assert_eq!(item["item"]["ref"], run.node.as_str());
    assert_eq!(item["runs"][0]["ref"], run.r#ref.as_str());

    // add_item lands proposed, attributed to the session's run.
    let added = call(
        &client,
        "add_item",
        json!({
            "parent": root,
            "kind": "task",
            "title": "Document the MCP server",
            "payload": { "acceptance": "docs/factory/workgraph-mcp.md exists" }
        }),
    )
    .await;
    let new_ref = added["item"]["ref"].as_str().unwrap().to_owned();
    let node = served.factory.node(&new_ref).await.unwrap();
    assert_eq!(
        node.status.phase.as_known(),
        Some(wg::Phase::PHASE_PROPOSED)
    );
    let wg::Task { acceptance, .. } = node
        .spec
        .payload
        .unpack_if::<wg::Task>(factory_core::schema::TASK)
        .unwrap()
        .unwrap();
    assert_eq!(acceptance, "docs/factory/workgraph-mcp.md exists");
    let latest = served.factory.revision(root, None).await.unwrap();
    assert_eq!(latest.provenance.actor, "factory-executor");
    assert_eq!(latest.provenance.via, "workgraph-mcp");
    assert_eq!(latest.provenance.run_ref, run.r#ref);

    call(
        &client,
        "add_edge",
        json!({ "kind": "blocked_by", "from": new_ref, "to": run.node }),
    )
    .await;
    let plan = call(&client, "plan_read", json!({})).await;
    assert!(
        plan["edges"]
            .as_array()
            .unwrap()
            .contains(&json!({ "kind": "blocked_by", "from": new_ref, "to": run.node })),
        "{plan}"
    );

    let note = call(
        &client,
        "annotate",
        json!({
            "node": new_ref, "kind": "learning",
            "payload": { "lesson": "Tokens are per session.", "evidence": ["test"] }
        }),
    )
    .await;
    assert_eq!(note["annotation"]["kind"], factory_core::schema::LEARNING);
    // `evidence` is a list, and the schema says so; one given as a string is
    // refused with the shape (#412).
    let tools = client.list_all_tools().await.unwrap();
    let annotate = tools.iter().find(|t| t.name == "annotate").unwrap();
    let learning = &annotate.input_schema["properties"]["payload"]["anyOf"][0];
    assert_eq!(learning["title"], "Learning");
    assert_eq!(learning["properties"]["evidence"]["type"], "array");
    let err = call_err(
        &client,
        "annotate",
        json!({
            "node": new_ref, "kind": "Learning",
            "payload": { "lesson": "Lists are lists.", "evidence": "https://example.com/pr/1" }
        }),
    )
    .await;
    assert!(err.contains("expected a sequence"), "{err}");
    assert!(err.contains("evidence: [string]"), "{err}");
    let err = call_err(
        &client,
        "add_item",
        json!({ "parent": root, "kind": "Nope", "title": "x" }),
    )
    .await;
    assert!(err.contains("unknown kind"), "{err}");

    let proposed = call(
        &client,
        "propose",
        json!({ "node": run.node, "summary": "Split this task.", "changes": { "split": 2 } }),
    )
    .await;
    assert_eq!(proposed["status"], "proposed");
    // A proposal asks a person, without approving anything.
    let item = proposed["attention"].as_str().unwrap().to_owned();
    let raised = served
        .factory
        .attention(Some(root), false)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.r#ref == item)
        .unwrap();
    assert_eq!(
        raised.kind.as_known(),
        Some(wg::AttentionKind::ATTENTION_KIND_PROPOSAL)
    );
    assert_eq!(
        (raised.node.as_str(), raised.run.as_str()),
        (run.node.as_str(), run.r#ref.as_str())
    );
    assert_eq!(raised.summary, "Split this task.");
    let detail: wg::ProposalDetail = raised
        .detail
        .unpack_if(factory_core::schema::PROPOSAL_DETAIL)
        .unwrap()
        .unwrap();
    assert!(detail.text.contains("\"split\": 2"), "{}", detail.text);
    assert!(detail.draft.as_option().is_none(), "no draft given");

    // A draft is kept for accepting; one without a title is refused.
    let drafted = call(
        &client,
        "propose",
        json!({
            "node": run.node, "summary": "Docs are missing.",
            "draft": { "title": "Document the store", "repo": "o/r", "body": "Write it." }
        }),
    )
    .await;
    let drafted_ref = drafted["attention"].as_str().unwrap().to_owned();
    let with_draft = served
        .factory
        .attention(Some(root), false)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.r#ref == drafted_ref)
        .unwrap();
    let draft = factory_core::proposal::detail(&with_draft)
        .unwrap()
        .draft
        .into_option()
        .unwrap();
    assert_eq!(
        (
            draft.title.as_str(),
            draft.repo.as_str(),
            draft.body.as_str()
        ),
        ("Document the store", "o/r", "Write it.")
    );
    let err = call_err(
        &client,
        "propose",
        json!({ "node": run.node, "summary": "x", "draft": { "repo": "o/r" } }),
    )
    .await;
    assert!(err.contains("needs a `title`"), "{err}");
    // Its outcome reaches the agent through the item.
    served
        .factory
        .resolve_attention(
            &item,
            "decline",
            "Keep it whole.",
            &factory_core::Provenance::new("operator", "test"),
        )
        .await
        .unwrap();
    let read = call(&client, "item_read", json!({ "ref": run.node })).await;
    let outcome = read["attention"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["ref"] == item.as_str())
        .unwrap()
        .clone();
    assert_eq!(outcome["resolution"], "decline");
    assert_eq!(outcome["comment"], "Keep it whole.");

    // A reviewer's verdict is an annotation the reconciler reads.
    let verdict = call(
        &client,
        "annotate",
        json!({
            "node": run.node, "kind": "ReviewVerdict",
            "payload": { "run": run.r#ref, "step": 2, "pass": true }
        }),
    )
    .await;
    assert_eq!(verdict["annotation"]["kind"], wg::ReviewVerdict::TYPE_URL);

    // Outside a planning run, submit asks for the approval itself, once.
    let approvals = async || {
        served
            .factory
            .attention(Some(root), false)
            .await
            .unwrap()
            .into_iter()
            .filter(|a| {
                a.node == *root
                    && a.kind.as_known() == Some(wg::AttentionKind::ATTENTION_KIND_APPROVAL)
            })
            .count()
    };
    let before = approvals().await;
    let submitted = call(&client, "submit", json!({ "note": "Ready for review." })).await;
    assert_eq!(submitted["status"], "awaiting_approval");
    assert_eq!(
        submitted["revision"],
        served.factory.graph(root).await.unwrap().revision.as_str()
    );
    assert_eq!(approvals().await, before.max(1));
    call(&client, "submit", json!({})).await;
    assert_eq!(approvals().await, before.max(1), "asked once");
}

/// A planner in a `plan.v1` run leaves the approval to its executor, which
/// asks once the session is idle.
#[tokio::test]
async fn a_planning_runs_submit_is_the_one_submission() {
    let served = serve().await;
    let mut planning = served.run.clone();
    planning.r#ref = factory_core::olai::new_ref();
    planning.node = served.root.clone();
    planning.executor = factory_core::executor::plan::NAME.into();
    planning.artifacts.clear();
    served
        .factory
        .put_run(
            &planning,
            &factory_core::Provenance::new("reconciler", "test"),
        )
        .await
        .unwrap();
    let grant = Grant::new("factory-planner", ToolPolicy::all())
        .root(served.root.clone())
        .run(planning.r#ref.clone());
    let client = connect(&served, &served.tokens.mint(grant), false).await;
    let submitted = call(&client, "submit", json!({})).await;
    assert_eq!(submitted["status"], "awaiting_approval");
    // The submission's one approval item, which the planning run's own
    // submit (once its session is idle) keeps rather than raising another.
    let item = submitted["attention"].as_str().unwrap().to_owned();
    let (state, again) = served
        .factory
        .submit_plan(
            &served.root,
            "",
            &factory_core::Provenance::new("reconciler", "test"),
        )
        .await
        .unwrap();
    assert_eq!(again.r#ref, item);
    assert_eq!(state.approval, item);
    assert_eq!(
        state.submitted_revision,
        submitted["revision"].as_str().unwrap()
    );
}

#[tokio::test]
async fn report_change_records_a_pr_group_in_order() {
    let served = serve().await;
    let run = &served.run;
    let grant = Grant::new("factory-executor", ToolPolicy::names(["report_change"]))
        .root(served.root.clone())
        .run(run.r#ref.clone());
    let client = connect(&served, &served.tokens.mint(grant), false).await;
    let before = run.artifacts.len();

    let prs = |state: &str| {
        json!([
            { "url": "https://example.com/pr/1", "repo": "o/r", "number": 1, "state": state },
            { "url": "https://example.com/pr/2", "repo": "o/r", "number": 2, "state": state },
            { "url": "https://example.com/pr/3", "repo": "o/r", "number": 3, "state": state }
        ])
    };
    let got = call(
        &client,
        "report_change",
        json!({ "group": "stack", "prs": prs("open") }),
    )
    .await;
    assert_eq!(got["run"], run.r#ref.as_str());
    let reported: Vec<&Value> = got["artifacts"].as_array().unwrap()[before..]
        .iter()
        .collect();
    assert_eq!(reported.len(), 3);
    for (i, a) in reported.iter().enumerate() {
        let group = &a["pullRequest"]["group"];
        assert_eq!(group["name"], "stack");
        assert_eq!(group["position"], i + 1);
        assert_eq!(group["of"], 3);
        assert_eq!(a["source"], "ARTIFACT_SOURCE_REPORTED");
    }
    // Reporting again updates by URL.
    let again = call(
        &client,
        "report_change",
        json!({ "group": "stack", "prs": prs("merged") }),
    )
    .await;
    let artifacts = again["artifacts"].as_array().unwrap();
    assert_eq!(artifacts.len(), before + 3);
    assert!(
        artifacts[before..]
            .iter()
            .all(|a| a["pullRequest"]["state"] == "merged")
    );

    // Several PRs without a group name are one group, named after the run.
    let more = json!([
        { "url": "https://example.com/pr/4" },
        { "url": "https://example.com/pr/5" }
    ]);
    let got = call(&client, "report_change", json!({ "prs": more })).await;
    let last = &got["artifacts"].as_array().unwrap()[before + 4]["pullRequest"]["group"];
    assert_eq!(last["name"], run.r#ref.as_str());
    assert_eq!(
        (last["position"].as_u64(), last["of"].as_u64()),
        (Some(2), Some(2))
    );

    // A session reports only for its own run.
    let err = call_err(
        &client,
        "report_change",
        json!({ "run": "other", "prs": prs("open") }),
    )
    .await;
    assert!(err.contains("its own run"), "{err}");
    let stored = served.factory.run(&served.root, &run.r#ref).await.unwrap();
    assert_eq!(stored.artifacts.len(), before + 5);
}

/// A proposal names the run proposing it (#414), so the run waits on the
/// decision: the run given, or the grant's. A role token's session (no run
/// in its grant) names it; a run-bound session can't name another; the run
/// must be in the node's plan; and a plan-level proposal has none.
#[tokio::test]
async fn a_proposal_names_its_run() {
    let served = serve().await;
    let run = &served.run;
    let last_step = run.steps.last().map_or(0, |s| s.index);

    // A role token's session, as the local factory's: it names its run.
    let role = Grant::new("factory-executor", ToolPolicy::all()).root(served.root.clone());
    let client = connect(&served, &served.tokens.mint(role), false).await;
    let named = call(
        &client,
        "propose",
        json!({ "node": run.node, "run": run.r#ref, "summary": "Push it as is?" }),
    )
    .await;
    let raised = raised_by(&served, &named).await;
    assert_eq!(
        (raised.run.as_str(), raised.step),
        (run.r#ref.as_str(), last_step)
    );
    // Without one: a plan-level proposal, which holds no run.
    let plan_level = call(
        &client,
        "propose",
        json!({ "node": served.root, "summary": "Add a docs task." }),
    )
    .await;
    assert_eq!(raised_by(&served, &plan_level).await.run, "");
    // A run of another plan isn't this node's.
    let other_root = factory_core::demo::seed(&served.factory).await.unwrap();
    let other = served.factory.runs(&other_root).await.unwrap().remove(0);
    let err = call_err(
        &client,
        "propose",
        json!({ "node": run.node, "run": other.r#ref, "summary": "x" }),
    )
    .await;
    assert!(err.contains("isn't in the plan"), "{err}");

    // A run-bound session: its grant's run, and no other.
    let bound = Grant::new("factory-executor", ToolPolicy::all())
        .root(served.root.clone())
        .run(run.r#ref.clone());
    let client = connect(&served, &served.tokens.mint(bound), false).await;
    let own = call(
        &client,
        "propose",
        json!({ "node": run.node, "summary": "Split it." }),
    )
    .await;
    assert_eq!(raised_by(&served, &own).await.run, run.r#ref);
    let err = call_err(
        &client,
        "propose",
        json!({ "node": run.node, "run": other.r#ref, "summary": "x" }),
    )
    .await;
    assert!(err.contains("its own run"), "{err}");
}

/// The attention item a `propose` call raised.
async fn raised_by(served: &Served, proposed: &Value) -> wg::Attention {
    let item = proposed["attention"].as_str().unwrap();
    served
        .factory
        .attention(Some(&served.root), true)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.r#ref == item)
        .unwrap()
}

/// update_item merges what it's given onto the item's spec, and returns the
/// item as item_read does.
#[tokio::test]
async fn update_item_changes_only_the_fields_given() {
    let served = serve().await;
    let grant = Grant::new("factory-planner", "@read,update_item".parse().unwrap())
        .root(served.root.clone());
    let client = connect(&served, &served.tokens.mint(grant), false).await;
    let task = served.run.node.clone();
    let before = served.factory.node(&task).await.unwrap();
    let old: wg::Task = before
        .spec
        .payload
        .unpack_if(factory_core::schema::TASK)
        .unwrap()
        .unwrap();

    // The body alone: the title and the payload stay.
    let (text, updated) = call_text(
        &client,
        "update_item",
        json!({ "ref": task, "body": "Mind the lesson: tokens are per session." }),
    )
    .await;
    assert_eq!(updated["item"]["ref"], task.as_str());
    assert_eq!(updated["root"], served.root.as_str());
    let node = served.factory.node(&task).await.unwrap();
    assert_eq!(node.spec.title, before.spec.title);
    assert_eq!(node.spec.body, "Mind the lesson: tokens are per session.");
    assert_eq!(node.spec.payload, before.spec.payload);
    assert!(text.contains(&before.spec.title), "{text}");
    assert!(text.contains("tokens are per session"), "{text}");
    let latest = served.factory.revision(&served.root, None).await.unwrap();
    assert_eq!(latest.provenance.actor, "factory-planner");

    // A payload replaces the payload whole, its `@type` from the kind.
    let etag = node.metadata.etag.clone();
    call(
        &client,
        "update_item",
        json!({
            "ref": task,
            "payload": { "repo": old.repo, "acceptance": "the lesson is applied" },
            "labels": { "lesson": "applied" },
            "etag": etag
        }),
    )
    .await;
    let node = served.factory.node(&task).await.unwrap();
    let new: wg::Task = node
        .spec
        .payload
        .unpack_if(factory_core::schema::TASK)
        .unwrap()
        .unwrap();
    assert_eq!(new.acceptance, "the lesson is applied");
    assert_eq!(new.repo, old.repo);
    assert_eq!(new.change_title, "", "replaced, not merged");
    assert_eq!(
        node.metadata.labels.get("lesson").map(String::as_str),
        Some("applied")
    );

    // A stale etag is refused, and so is a kind change or nothing to do.
    let err = call_err(
        &client,
        "update_item",
        json!({ "ref": task, "title": "stale", "etag": etag }),
    )
    .await;
    assert!(err.contains("changed"), "{err}");
    let err = call_err(
        &client,
        "update_item",
        json!({ "ref": task, "payload": { "@type": factory_core::schema::GATE } }),
    )
    .await;
    assert!(err.contains("kind can't change"), "{err}");
    let err = call_err(&client, "update_item", json!({ "ref": task })).await;
    assert!(err.contains("nothing to change"), "{err}");
    assert_eq!(
        served.factory.node(&task).await.unwrap().spec.title,
        before.spec.title
    );

    // It's a write: a read-only grant doesn't have it.
    let reader = served
        .tokens
        .mint(Grant::new("reader", ToolPolicy::read_only()));
    let client = connect(&served, &reader, false).await;
    let err = try_call(&client, "update_item", json!({ "ref": task, "title": "x" }))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("unknown tool"), "{err}");
}

#[tokio::test]
async fn a_session_stays_in_its_plan() {
    let served = serve().await;
    let other = served
        .factory
        .create_node(
            None,
            factory_core::schema::PLAN,
            factory_core::payload::spec("Another plan", "", &wg::Plan::default()),
            Default::default(),
            &factory_core::Provenance::new("operator", "test"),
        )
        .await
        .unwrap()
        .r#ref;
    let grant = Grant::new("factory-executor", ToolPolicy::all()).root(other.clone());
    let client = connect(&served, &served.tokens.mint(grant), false).await;

    let err = call_err(&client, "plan_read", json!({ "root": served.root })).await;
    assert!(err.contains("works on"), "{err}");
    let err = call_err(&client, "item_read", json!({ "ref": served.run.node })).await;
    assert!(err.contains("isn't in the plan"), "{err}");
    let err = call_err(
        &client,
        "add_item",
        json!({ "parent": served.root, "kind": "Task", "title": "sneaky" }),
    )
    .await;
    assert!(err.contains("isn't in the plan"), "{err}");
    let err = call_err(
        &client,
        "annotate",
        json!({ "node": served.run.node, "kind": "reconcile_note", "payload": { "text": "x" } }),
    )
    .await;
    assert!(err.contains("isn't in the plan"), "{err}");
    let err = call_err(
        &client,
        "update_item",
        json!({ "ref": served.run.node, "title": "sneaky" }),
    )
    .await;
    assert!(err.contains("isn't in the plan"), "{err}");

    // Its own plan is fine.
    let plan = call(&client, "plan_read", json!({})).await;
    assert_eq!(plan["root"], other.as_str());
}

#[tokio::test]
async fn an_extension_cant_shadow_a_builtin_tool() {
    let factory = factory(FactoryBuilder::new().extension(Clash)).await;
    let err = WorkgraphMcp::new(factory).unwrap_err();
    assert!(err.to_string().contains("plan_read"), "{err}");
}

/// A client with a grant fixed for the process (stdio), over an in-memory
/// pipe: no token involved.
#[tokio::test]
async fn a_fixed_grant_serves_without_tokens() {
    let factory = factory(FactoryBuilder::new()).await;
    let root = factory_core::demo::seed(&factory).await.unwrap();
    let server = WorkgraphMcp::new(factory)
        .unwrap()
        .with_grant(Grant::new("planner", ToolPolicy::read_only()).root(root.clone()));
    let (server_io, client_io) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        if let Ok(running) = server.serve(server_io).await {
            let _ = running.waiting().await;
        }
    });
    let client = client_config(false).serve(client_io).await.unwrap();
    assert_eq!(
        names(&client).await,
        [
            "item_read",
            "list_profiles",
            "list_repos",
            "open_plan_review",
            "plan_read",
            "ready"
        ]
    );
    let plan = call(&client, "plan_read", json!({})).await;
    assert_eq!(plan["root"], root.as_str());
}

// --- plan review (MCP App) --------------------------------------------------

/// An apps host's client: the desktop's side channel.
async fn desktop(served: &Served) -> Client {
    let token = served
        .tokens
        .mint(Grant::new("person@example.com", ToolPolicy::all()).apps());
    connect(served, &token, true).await
}

async fn read_view(client: &Client, uri: &str) -> Result<ResourceContents, rmcp::ServiceError> {
    let mut read = client
        .read_resource(ReadResourceRequestParams::new(uri))
        .await?;
    Ok(read.contents.remove(0))
}

#[tokio::test]
async fn views_are_served_to_apps_hosts_only() {
    let served = serve().await;
    let host = desktop(&served).await;
    let uris: Vec<String> = host
        .list_all_resources()
        .await
        .unwrap()
        .into_iter()
        .map(|r| {
            assert_eq!(r.mime_type.as_deref(), Some(MCP_APP_MIME_TYPE));
            r.uri.clone()
        })
        .collect();
    assert_eq!(uris, ["ui://factory/plan", "ui://audit/view"]);

    let ResourceContents::TextResourceContents {
        mime_type, text, ..
    } = read_view(&host, "ui://factory/plan").await.unwrap()
    else {
        panic!("a view is text");
    };
    assert_eq!(mime_type.as_deref(), Some(MCP_APP_MIME_TYPE));
    assert_eq!(text, workgraph_mcp::review::PLAN_VIEW_HTML);
    let ResourceContents::TextResourceContents { meta, .. } =
        read_view(&host, "ui://audit/view").await.unwrap()
    else {
        panic!("a view is text");
    };
    let meta = serde_json::to_value(meta.unwrap()).unwrap();
    assert_eq!(meta, json!({ "ui": { "prefersBorder": false } }));

    // An agent's token sees no views, even on a client declaring MCP Apps,
    // and neither does an apps grant on a client that doesn't.
    let agent = served.tokens.mint(Grant::new("planner", ToolPolicy::all()));
    let host_grant = served
        .tokens
        .mint(Grant::new("person", ToolPolicy::all()).apps());
    for client in [
        connect(&served, &agent, true).await,
        connect(&served, &host_grant, false).await,
    ] {
        assert!(client.list_all_resources().await.unwrap().is_empty());
        let err = read_view(&client, "ui://factory/plan").await.unwrap_err();
        assert!(err.to_string().contains("no resource"), "{err}");
    }
}

#[tokio::test]
async fn an_extensions_view_cant_take_a_builtin_uri() {
    let factory = factory(FactoryBuilder::new().extension(ViewClash)).await;
    let err = WorkgraphMcp::new(factory).unwrap_err();
    assert!(err.to_string().contains("ui://factory/plan"), "{err}");
}

fn decode<M: buffa::Message + Default>(b64: &Value) -> M {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.as_str().unwrap())
        .unwrap();
    M::decode_from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn a_plan_review_shows_the_drift_and_approves_what_was_reviewed() {
    use factory_proto::v1;
    let served = serve().await;
    let root = served.root.as_str();
    let planner = served.tokens.mint(
        Grant::new("factory-planner", ToolPolicy::all())
            .role("planner")
            .root(root),
    );
    let agent = connect(&served, &planner, false).await;
    let submitted = call(&agent, "submit", json!({ "note": "Ready." })).await;
    let revision = submitted["revision"].as_str().unwrap().to_owned();

    // The agent opens the review: text for the model, the snapshot for the view.
    let result = try_call(&agent, "open_plan_review", json!({}))
        .await
        .unwrap();
    let text = result.content[0].as_text().unwrap().text.clone();
    assert!(text.contains("Nothing is approved"), "{text}");
    let review = result.structured_content.unwrap();
    assert_eq!(review["status"], "awaiting_user");
    assert_eq!(review["revision"], revision.as_str());
    let approved = review["approved_revision"].as_str().unwrap().to_owned();
    assert_ne!(approved, revision, "the demo drifted from its approval");
    assert!(review["changes"]["added"].as_u64().unwrap() > 0, "{review}");

    let snapshot = &review["snapshot"];
    let graph: v1::GetGraphResponse = decode(&snapshot["graph"]);
    assert_eq!(graph.revision, revision);
    assert_eq!(graph.approved_revision, approved);
    let target: v1::GetRevisionResponse = decode(&snapshot["target"]);
    assert_eq!(target.revision.root_hash, revision);
    let base: v1::GetRevisionResponse = decode(&snapshot["base"]);
    assert_eq!(base.revision.root_hash, approved);
    assert!(base.revision.approved);
    let diff: v1::DiffRevisionsResponse = decode(&snapshot["diff"]);
    let full: v1::DiffRevisionsResponse = decode(&snapshot["diff_full"]);
    assert!(!diff.entries.is_empty() && full.entries.len() >= diff.entries.len());
    let schema: v1::GetSchemaResponse = decode(&snapshot["schema"]);
    assert!(!schema.schema.node_kinds.is_empty());

    // The agent can't approve: the tools don't exist for it.
    let err = try_call(&agent, "approve_revision", json!({ "revision": revision }))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("unknown tool"), "{err}");

    // The person approves from the view, at the revision they reviewed.
    let host = desktop(&served).await;
    let stale = call_err(
        &host,
        "approve_revision",
        json!({ "root": root, "revision": approved }),
    )
    .await;
    assert!(stale.contains("isn't the current revision"), "{stale}");
    let done = call(
        &host,
        "approve_revision",
        json!({ "root": root, "revision": revision }),
    )
    .await;
    assert_eq!(done["status"], "approved");
    assert_eq!(done["phase"], "executing", "approving starts it: {done}");
    let plan = call(&host, "plan_read", json!({ "root": root })).await;
    assert_eq!(plan["approved_revision"], revision.as_str());
    assert_eq!(plan["phase"], "executing");
    assert!(
        plan["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["phase"] != "proposed"),
        "{plan}"
    );
    let approvals: Vec<wg::Attention> = served
        .factory
        .attention(Some(root), true)
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.kind.as_known() == Some(wg::AttentionKind::ATTENTION_KIND_APPROVAL))
        .collect();
    assert!(!approvals.is_empty());
    assert!(
        approvals.iter().all(|a| a.resolved
            && a.resolution == "accept"
            && a.resolved_by == "person@example.com")
    );
}

#[tokio::test]
async fn tools_need_their_action_when_enforced() {
    let served = serve_authz(None, AuthzMode::Enforce).await;
    let root = served.root.as_str();
    // An apps grant whose actions leave out `approve` sees approve_revision
    // (the tool policy allows it) but can't call it.
    let reviewer = served.tokens.mint(
        Grant::new("person@example.com", ToolPolicy::all())
            .apps()
            .actions(ActionSet::agent()),
    );
    let host = connect(&served, &reviewer, true).await;
    let revision = call(&host, "plan_read", json!({ "root": root })).await["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let err = call_err(
        &host,
        "approve_revision",
        json!({ "root": root, "revision": revision }),
    )
    .await;
    assert!(err.contains("may not approve"), "{err}");
    // A reader can read and can't write.
    let reader = served
        .tokens
        .mint(Grant::new("reader", ToolPolicy::all()).actions(ActionSet::of([Action::Read])));
    let reader = connect(&served, &reader, false).await;
    call(&reader, "plan_read", json!({ "root": root })).await;
    let err = call_err(
        &reader,
        "annotate",
        json!({ "root": root, "node": root, "kind": "note", "text": "hi" }),
    )
    .await;
    assert!(err.contains("may not draft"), "{err}");
    // A person's apps grant approves.
    let person = served
        .tokens
        .mint(Grant::new("person@example.com", ToolPolicy::all()).apps());
    let host = connect(&served, &person, true).await;
    let done = call(
        &host,
        "approve_revision",
        json!({ "root": root, "revision": revision }),
    )
    .await;
    assert_eq!(done["status"], "approved");
}

#[tokio::test]
async fn a_person_creates_and_submits_a_draft() {
    let served = serve_authz(None, AuthzMode::Enforce).await;
    // A person's planning session: their own token, bound to no plan, with
    // the agent actions (draft and submit, never approve).
    let person = served
        .tokens
        .mint(Grant::new("person@example.com", ToolPolicy::all()));
    let client = connect(&served, &person, false).await;
    let (text, created) = call_text(
        &client,
        "create_plan",
        json!({
            "goal": "# Say hello\n\nAdd a greeting to the README.",
            "repos": ["open-lakehouse/trestle"],
            "budget_usd": 5,
        }),
    )
    .await;
    assert_eq!(created["phase"], "draft");
    let root = created["root"].as_str().unwrap().to_owned();
    assert!(text.starts_with("## Draft: Say hello"), "{text}");
    assert!(text.contains("`add_item`"), "{text}");

    // Owned by the caller, with its record written by the creation.
    let node = served.factory.node(&root).await.unwrap();
    assert_eq!(node.metadata.created_by, "person@example.com");
    assert_eq!(node.spec.title, "Say hello");
    let state = served.factory.plan_state(&root).await.unwrap();
    assert_eq!(state.changed_by.actor, "person@example.com");
    let plan: wg::Plan = node.spec.payload.unpack_unchecked().unwrap();
    assert_eq!(plan.budget_usd, 5.0);
    assert_eq!(plan.repos[0].slug, "open-lakehouse/trestle");

    // Unbound, it names the plan on every call. The task takes the plan's
    // one repo.
    call(
        &client,
        "add_item",
        json!({ "parent": root, "kind": "Task", "title": "Greet" }),
    )
    .await;
    let read = call(&client, "plan_read", json!({ "root": root })).await;
    assert_eq!(read["phase"], "draft");
    let submitted = call(
        &client,
        "submit",
        json!({ "root": root, "note": "One task." }),
    )
    .await;
    assert_eq!(submitted["status"], "awaiting_approval");
    let read = call(&client, "plan_read", json!({ "root": root })).await;
    assert_eq!(read["phase"], "submitted");

    // Its approval waits for someone who may approve: their plan review
    // shows the tool, and refuses them.
    let reviewer = served.tokens.mint(
        Grant::new("person@example.com", ToolPolicy::all())
            .apps()
            .actions(ActionSet::agent()),
    );
    let host = connect(&served, &reviewer, true).await;
    let err = call_err(
        &host,
        "approve_revision",
        json!({ "root": root, "revision": submitted["revision"] }),
    )
    .await;
    assert!(err.contains("may not approve"), "{err}");
}

#[tokio::test]
async fn create_plan_refuses_what_it_cant_make() {
    let served = serve_authz(None, AuthzMode::Enforce).await;
    let person = served
        .tokens
        .mint(Grant::new("person@example.com", ToolPolicy::all()));
    let client = connect(&served, &person, false).await;
    let goal = "Say hello";
    let err = call_err(
        &client,
        "create_plan",
        json!({ "goal": goal, "repos": ["someone/elsewhere"] }),
    )
    .await;
    assert!(
        err.contains("isn't in the registry") && err.contains("list_repos"),
        "{err}"
    );
    let err = call_err(&client, "create_plan", json!({ "goal": goal, "repos": [] })).await;
    assert!(err.contains("at least one"), "{err}");
    let err = call_err(
        &client,
        "create_plan",
        json!({ "goal": goal, "repos": ["open-lakehouse/trestle"], "workflow": "docs" }),
    )
    .await;
    assert!(err.contains("unknown workflow"), "{err}");
    let ok = call(
        &client,
        "create_plan",
        json!({ "goal": goal, "repos": ["open-lakehouse/trestle"], "workflow": "implementation" }),
    )
    .await;
    assert_eq!(ok["phase"], "draft");

    // A run's session works on its plan; it doesn't start another.
    let bound = served
        .tokens
        .mint(Grant::new("factory-planner", ToolPolicy::all()).root(served.root.clone()));
    let bound = connect(&served, &bound, false).await;
    let err = call_err(
        &bound,
        "create_plan",
        json!({ "goal": goal, "repos": ["open-lakehouse/trestle"] }),
    )
    .await;
    assert!(err.contains("can't start another plan"), "{err}");

    // Creating is drafting.
    let reader = served
        .tokens
        .mint(Grant::new("reader", ToolPolicy::all()).actions(ActionSet::of([Action::Read])));
    let reader = connect(&served, &reader, false).await;
    let err = call_err(
        &reader,
        "create_plan",
        json!({ "goal": goal, "repos": ["open-lakehouse/trestle"] }),
    )
    .await;
    assert!(err.contains("may not draft"), "{err}");
}

#[tokio::test]
async fn a_returned_plan_carries_the_notes() {
    let served = serve().await;
    let root = served.root.as_str();
    let host = desktop(&served).await;
    call(&host, "submit", json!({ "root": root })).await;

    let missing = call_err(&host, "return_plan", json!({ "root": root })).await;
    assert!(missing.contains("notes"), "{missing}");
    let returned = call(
        &host,
        "return_plan",
        json!({ "root": root, "notes": "Split the server task." }),
    )
    .await;
    assert_eq!(returned["status"], "returned");

    let approval = served
        .factory
        .attention(Some(root), true)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.kind.as_known() == Some(wg::AttentionKind::ATTENTION_KIND_APPROVAL))
        .unwrap();
    assert!(approval.resolved);
    assert_eq!(approval.resolution, "decline");
    assert_eq!(approval.comment, "Split the server task.");
    let notes = served.factory.annotations(root).await.unwrap();
    let note = notes
        .iter()
        .filter_map(|a| {
            a.payload
                .as_option()?
                .unpack_unchecked::<wg::ReconcileNote>()
                .ok()
        })
        .find(|n| n.text.contains("Returned at revision"))
        .expect("the notes are on the plan");
    assert!(
        note.text.ends_with("Split the server task."),
        "{}",
        note.text
    );
    let plan = call(&host, "plan_read", json!({ "root": root })).await;
    assert_ne!(
        plan["approved_revision"], plan["revision"],
        "nothing approved"
    );
    assert_eq!(plan["phase"], "returned");
    assert_eq!(plan["returned_notes"], "Split the server task.");
    // The first write moves it back to draft.
    call(
        &host,
        "add_item",
        json!({ "root": root, "parent": root, "kind": "Decision", "title": "Split it" }),
    )
    .await;
    let plan = call(&host, "plan_read", json!({ "root": root })).await;
    assert_eq!(plan["phase"], "draft");
}

/// `open_plan_review`'s result on the demo plan, as the desktop's e2e fakes
/// serve it to the real view (`apps/desktop/e2e/fixtures/open_plan_review.json`).
/// Revisions carry times, so the fixture can't match byte for byte: it is
/// rewritten with `UPDATE_FIXTURES=1`, and otherwise checked for the same
/// shape and a snapshot that still decodes.
#[tokio::test]
async fn the_desktop_fixture_is_current() {
    use factory_proto::v1;
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../apps/desktop/e2e/fixtures/open_plan_review.json"
    );
    let served = serve().await;
    let host = desktop(&served).await;
    let result = try_call(&host, "open_plan_review", json!({ "root": served.root }))
        .await
        .unwrap();
    let current = serde_json::to_value(&result).unwrap();
    if std::env::var_os("UPDATE_FIXTURES").is_some() {
        let text = serde_json::to_string_pretty(&current).unwrap() + "\n";
        std::fs::write(path, text).unwrap();
        return;
    }
    let committed: Value = serde_json::from_str(
        &std::fs::read_to_string(path).expect("UPDATE_FIXTURES=1 writes the fixture"),
    )
    .unwrap();
    let keys = |v: &Value| -> Vec<String> {
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    let (now, then) = (
        &current["structuredContent"],
        &committed["structuredContent"],
    );
    assert_eq!(keys(now), keys(then), "rerun with UPDATE_FIXTURES=1");
    assert_eq!(
        keys(&now["snapshot"]),
        keys(&then["snapshot"]),
        "rerun with UPDATE_FIXTURES=1"
    );
    assert_eq!(then["status"], "awaiting_user");
    let graph: v1::GetGraphResponse = decode(&then["snapshot"]["graph"]);
    assert_eq!(graph.revision, then["revision"].as_str().unwrap());
    let _: v1::GetRevisionResponse = decode(&then["snapshot"]["target"]);
    let _: v1::DiffRevisionsResponse = decode(&then["snapshot"]["diff"]);
}

#[tokio::test]
async fn agents_get_markdown_and_the_json_stays_structured() {
    let served = serve_with(Some("http://cr.test")).await;
    let root = served.root.as_str();
    let planner = served.tokens.mint(
        Grant::new("factory-planner", ToolPolicy::all())
            .role("planner")
            .root(root),
    );
    let agent = connect(&served, &planner, false).await;

    // The whole plan: a header, one graph, a row per item with its ref.
    let (text, plan) = call_text(&agent, "plan_read", json!({})).await;
    assert!(text.starts_with("## Plan: "), "{text}");
    assert_eq!(text.matches("```mermaid").count(), 1, "{text}");
    let items = plan["items"].as_array().unwrap();
    assert!(items.len() > 3, "{plan}");
    for item in items.iter().filter(|i| i["ref"] != root) {
        let r = item["ref"].as_str().unwrap();
        assert!(text.contains(&format!("`{r}`")), "{r} missing:\n{text}");
    }
    assert_eq!(
        plan["revision"].as_str().map(|r| text.contains(r)),
        Some(true)
    );
    assert!(plan.get("under").is_none(), "{plan}");

    // A subtree: the item, what's below it, and the edges touching them.
    let task = items
        .iter()
        .find(|i| i["kind"] == "Task")
        .and_then(|i| i["ref"].as_str())
        .unwrap()
        .to_owned();
    let (text, part) = call_text(&agent, "plan_read", json!({ "under": task })).await;
    assert!(text.contains("(part of the plan"), "{text}");
    assert_eq!(part["under"], task.as_str());
    assert!(
        part["items"].as_array().unwrap().len() < items.len(),
        "{part}"
    );
    let err = call_err(&agent, "plan_read", json!({ "under": "olai:nope" })).await;
    assert!(err.contains("olai:nope"), "{err}");

    let (text, _) = call_text(&agent, "ready", json!({})).await;
    assert!(text.starts_with("## Ready: "), "{text}");
    let (text, item) = call_text(&agent, "item_read", json!({ "ref": task })).await;
    assert!(text.starts_with("## Task "), "{text}");
    assert_eq!(item["item"]["ref"], task.as_str());

    // Writes: the revision, the diff, and the control room to approve in.
    let (text, submitted) = call_text(&agent, "submit", json!({})).await;
    let revision = submitted["revision"].as_str().unwrap();
    assert!(text.contains(revision), "{text}");
    assert!(
        text.contains("Changes since the approved revision"),
        "{text}"
    );
    let link = format!("http://cr.test/?plan={}", root.replace(':', "%3A"));
    assert!(text.contains(&link), "{text}");
    let (text, review) = call_text(&agent, "open_plan_review", json!({})).await;
    assert!(text.contains("can't be shown in this client"), "{text}");
    assert!(text.contains(&link), "{text}");
    assert_eq!(review["status"], "awaiting_user");
    let (text, proposal) = call_text(
        &agent,
        "propose",
        json!({ "node": task, "summary": "Split it." }),
    )
    .await;
    assert!(
        text.contains(proposal["attention"].as_str().unwrap()) && text.contains(&link),
        "{text}"
    );

    // An MCP Apps host gets plan review's wording, not the link.
    let desktop = served
        .tokens
        .mint(Grant::new("operator", ToolPolicy::all()).apps());
    let host = connect(&served, &desktop, true).await;
    let (text, _) = call_text(&host, "open_plan_review", json!({ "root": root })).await;
    assert!(
        text.contains("Nothing is approved until the person decides"),
        "{text}"
    );
    assert!(!text.contains("http://cr.test"), "{text}");
}

#[tokio::test]
async fn without_a_control_room_the_text_says_where_to_approve() {
    let served = serve().await;
    let planner = served.tokens.mint(
        Grant::new("factory-planner", ToolPolicy::all())
            .role("planner")
            .root(served.root.as_str()),
    );
    let agent = connect(&served, &planner, false).await;
    let (text, _) = call_text(&agent, "submit", json!({})).await;
    assert!(text.contains("in the factory's control room"), "{text}");
    assert!(!text.contains("http"), "{text}");
}

// The hosted router: stateless, POST only, tokens from configuration.

/// The demo behind `http::hosted_router`, with a planner role token, a
/// reviewer one given as its hash, and an apps token.
async fn serve_hosted() -> (String, String) {
    let factory = factory(FactoryBuilder::new()).await;
    let root = factory_core::demo::seed(&factory).await.unwrap();
    let reviewer = {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(b"wg_reviewer"))
    };
    let tokens = Tokens::from_config(
        &[
            "planner:wg_planner=@read,add_item".into(),
            format!("reviewer:sha256:{reviewer}=@read,annotate"),
        ],
        &["wg_desk=*".into()],
    )
    .unwrap();
    let server = WorkgraphMcp::new(factory).unwrap();
    let router = http::hosted_router(server, tokens, http::PATH);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    (format!("http://{addr}{}", http::PATH), root)
}

/// A client of `url` on `version`: a 2025-11-25 one by `initialize`, a
/// 2026-07-28 one by `server/discover`, with its capabilities in every
/// request's `_meta`. Neither has a session.
async fn connect_hosted(
    url: &str,
    token: &str,
    apps: bool,
    version: rmcp::model::ProtocolVersion,
) -> Client {
    let transport = StreamableHttpClientTransportConfig::with_uri(url).auth_header(token);
    connect_versioned(transport, apps, version).await
}

/// A client over `transport` on `version`, as [`connect_hosted`].
async fn connect_versioned(
    transport: StreamableHttpClientTransportConfig,
    apps: bool,
    version: rmcp::model::ProtocolVersion,
) -> Client {
    use rmcp::service::{ClientLifecycleMode, ClientServiceExt};

    let transport = StreamableHttpClientTransport::from_config(transport);
    let config = client_config(apps);
    if version.has_initialize() {
        config
            .with_protocol_version(version)
            .serve(transport)
            .await
            .unwrap()
    } else {
        let lifecycle = ClientLifecycleMode::Discover {
            preferred_versions: vec![version],
        };
        config
            .serve_with_lifecycle(transport, lifecycle)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn the_hosted_router_is_post_only_and_token_first() {
    let (url, _) = serve_hosted().await;
    let http = reqwest::Client::new();
    for method in [reqwest::Method::GET, reqwest::Method::DELETE] {
        let res = http.request(method.clone(), &url).send().await.unwrap();
        assert_eq!(res.status(), 405, "{method}");
        assert_eq!(res.headers()["allow"], "POST");
    }
    let res = http
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
}

#[tokio::test]
async fn the_hosted_router_serves_both_protocol_versions_without_sessions() {
    use rmcp::model::ProtocolVersion;

    let (url, root) = serve_hosted().await;
    for version in [ProtocolVersion::V_2025_11_25, ProtocolVersion::LATEST] {
        let planner = connect_hosted(&url, "wg_planner", false, version.clone()).await;
        let mut seen = names(&planner).await;
        seen.sort();
        assert!(seen.contains(&"add_item".to_owned()), "{version:?}");
        assert!(!seen.contains(&"annotate".to_owned()), "{version:?}");
        let plan = call(&planner, "plan_read", json!({ "root": root })).await;
        assert!(plan["items"].as_array().unwrap().len() > 1, "{version:?}");

        // The hashed entry stands for its token.
        let reviewer = connect_hosted(&url, "wg_reviewer", false, version.clone()).await;
        let seen = names(&reviewer).await;
        assert!(seen.contains(&"annotate".to_owned()) && !seen.contains(&"add_item".to_owned()));
    }

    // On 2026-07-28 the capabilities travel with each request, so the apps
    // token gets the app-only tools; an agent's token doesn't, declared or not.
    let desk = connect_hosted(&url, "wg_desk", true, ProtocolVersion::LATEST).await;
    let seen = names(&desk).await;
    for tool in APP_ONLY {
        assert!(seen.contains(&tool.to_owned()), "{tool}");
    }
    let agent = connect_hosted(&url, "wg_planner", true, ProtocolVersion::LATEST).await;
    let seen = names(&agent).await;
    for tool in APP_ONLY {
        assert!(!seen.contains(&tool.to_owned()), "{tool}");
    }

    // A 2025-11-25 client's `initialize` declaration doesn't survive to its
    // next request: the desktop's connection declares it per request instead.
    let legacy = connect_hosted(&url, "wg_desk", true, ProtocolVersion::V_2025_11_25).await;
    assert!(
        !names(&legacy)
            .await
            .contains(&"approve_revision".to_owned())
    );
}

// A policy decision point behind `authorize`.

/// What a fake PDP was asked: principal id, action, plan, drafters, four eyes.
type Asked = (String, Action, Option<String>, Vec<String>, bool);

/// A PDP that allows what `rule` says and records every question.
struct FakePdp {
    rule: fn(&Ask<'_>) -> Result<bool, String>,
    asked: Mutex<Vec<Asked>>,
}

impl FakePdp {
    fn new(rule: fn(&Ask<'_>) -> Result<bool, String>) -> Arc<Self> {
        Arc::new(Self {
            rule,
            asked: Mutex::new(Vec::new()),
        })
    }

    fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }
}

#[async_trait]
impl Decide for FakePdp {
    async fn decide(&self, ask: &Ask<'_>) -> Result<bool, String> {
        self.asked.lock().unwrap().push((
            ask.principal.id.clone(),
            ask.action,
            ask.plan.map(str::to_owned),
            ask.drafters.to_vec(),
            ask.four_eyes,
        ));
        (self.rule)(ask)
    }
}

/// A token's grant for `actor`, the PDP's `principal`: as olai-auth's
/// callers arrive.
fn known(actor: &str, principal: EntityRef, actions: ActionSet) -> Grant {
    let mut grant = Grant::new(actor, ToolPolicy::all()).actions(actions);
    grant.entity = Some(principal);
    grant
}

#[tokio::test]
async fn the_pdp_decides_for_the_callers_it_knows() {
    // Readers may read, whatever their grant's actions say.
    let pdp = FakePdp::new(|ask| Ok(ask.action == Action::Read));
    let served = serve_full(None, AuthzMode::Enforce, Some((pdp.clone(), false))).await;
    let root = served.root.as_str();

    // The grant map would let this caller do anything; the PDP lets it read.
    let everything = served
        .tokens
        .mint(known("user:u1", EntityRef::user("u1"), ActionSet::all()));
    let client = connect(&served, &everything, false).await;
    call(&client, "plan_read", json!({ "root": root })).await;
    let err = call_err(
        &client,
        "annotate",
        json!({ "root": root, "node": root, "kind": "note", "text": "hi" }),
    )
    .await;
    assert!(err.contains("user:u1 may not draft"), "{err}");

    // The grant map would refuse this one; the PDP lets it read.
    let nothing = served.tokens.mint(known(
        "service-account:bot",
        EntityRef::service_account("b1"),
        ActionSet::NONE,
    ));
    let client = connect(&served, &nothing, false).await;
    call(&client, "plan_read", json!({ "root": root })).await;

    let asked = pdp.asked();
    assert_eq!(
        asked[0],
        (
            "u1".into(),
            Action::Read,
            Some(served.root.clone()),
            vec![],
            false
        )
    );
    assert_eq!(asked[1].1, Action::Draft);
    assert_eq!(asked[2].0, "b1");

    // A token's grant names no PDP principal: its actions decide, unasked.
    let reader = served
        .tokens
        .mint(Grant::new("reader", ToolPolicy::all()).actions(ActionSet::of([Action::Read])));
    let client = connect(&served, &reader, false).await;
    call(&client, "plan_read", json!({ "root": root })).await;
    let err = call_err(
        &client,
        "annotate",
        json!({ "root": root, "node": root, "kind": "note", "text": "hi" }),
    )
    .await;
    assert!(err.contains("reader may not draft"), "{err}");
    assert_eq!(pdp.asked().len(), 3);
}

#[tokio::test]
async fn a_pdp_refusal_is_only_logged_in_log_mode() {
    let pdp = FakePdp::new(|_| Ok(false));
    let served = serve_full(None, AuthzMode::Log, Some((pdp.clone(), false))).await;
    let token = served
        .tokens
        .mint(known("user:u1", EntityRef::user("u1"), ActionSet::NONE));
    let client = connect(&served, &token, false).await;
    call(&client, "plan_read", json!({ "root": served.root })).await;
    assert_eq!(pdp.asked().len(), 1);
}

#[tokio::test]
async fn a_pdp_that_fails_is_a_deny() {
    let pdp = FakePdp::new(|_| Err("policy decision point unreachable".into()));
    let served = serve_full(None, AuthzMode::Enforce, Some((pdp, false))).await;
    let token = served
        .tokens
        .mint(known("user:u1", EntityRef::user("u1"), ActionSet::all()));
    let client = connect(&served, &token, false).await;
    let err = call_err(&client, "plan_read", json!({ "root": served.root })).await;
    assert!(err.contains("may not read"), "{err}");
}

#[tokio::test]
async fn four_eyes_sends_the_plans_drafters_with_approve() {
    for four_eyes in [true, false] {
        let pdp = FakePdp::new(|ask| Ok(!ask.drafters.contains(&ask.principal.id)));
        let served = serve_full(None, AuthzMode::Enforce, Some((pdp.clone(), four_eyes))).await;
        let root = served.root.clone();

        // u2 drafts an item; u1 and u2 may approve, as their grants say.
        let drafter = served
            .tokens
            .mint(known("user:u2", EntityRef::user("u2"), ActionSet::all()).apps());
        let drafter = connect(&served, &drafter, true).await;
        call(
            &drafter,
            "add_item",
            json!({ "parent": root, "kind": "Task", "title": "Greet" }),
        )
        .await;
        let revision = call(&drafter, "plan_read", json!({ "root": root })).await["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let args = json!({ "root": root, "revision": revision });

        if four_eyes {
            let err = call_err(&drafter, "approve_revision", args.clone()).await;
            assert!(err.contains("user:u2 may not approve"), "{err}");
        }
        let approver = served
            .tokens
            .mint(known("user:u1", EntityRef::user("u1"), ActionSet::all()).apps());
        let approver = connect(&served, &approver, true).await;
        let done = call(&approver, "approve_revision", args).await;
        assert_eq!(done["status"], "approved");

        let approvals: Vec<Asked> = pdp
            .asked()
            .into_iter()
            .filter(|a| a.1 == Action::Approve)
            .collect();
        let last = approvals.last().unwrap();
        assert_eq!(last.0, "u1");
        assert_eq!(last.4, four_eyes);
        if four_eyes {
            assert_eq!(approvals.len(), 2);
            assert_eq!(last.3, ["u2"]);
        } else {
            assert_eq!(approvals.len(), 1);
            assert!(last.3.is_empty(), "no drafters without four eyes");
        }
        // Only approve carries them.
        assert!(
            pdp.asked()
                .iter()
                .filter(|a| a.1 != Action::Approve)
                .all(|a| a.3.is_empty() && !a.4)
        );
    }
}

// A restart under a connected client (#389).

/// A factory-server process's `/mcp`: its own runtime, so stopping it ends
/// the listener and every open connection, as a restart does. The work graph
/// and the configured tokens outlive it, as the store and the command line do.
struct Process(Option<tokio::runtime::Runtime>);

impl Process {
    /// Serve `config`'s endpoint over a fresh server on `addr` (port 0: any).
    async fn start(
        factory: &Arc<Factory>,
        tokens: &Tokens,
        config: rmcp::transport::streamable_http_server::StreamableHttpServerConfig,
        addr: std::net::SocketAddr,
    ) -> (Self, std::net::SocketAddr) {
        let server = WorkgraphMcp::new(factory.clone()).unwrap();
        let router = http::router(server, tokens.clone(), http::PATH, config);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (bound, listening) = tokio::sync::oneshot::channel();
        runtime.spawn(async move {
            // The old process's port. Its connections linger in TIME_WAIT
            // (`SO_REUSEADDR`), and its listener closes only once its
            // runtime has shut down in the background: until then, try again.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let listener = loop {
                let socket = tokio::net::TcpSocket::new_v4().unwrap();
                socket.set_reuseaddr(true).unwrap();
                match socket.bind(addr).and_then(|()| socket.listen(64)) {
                    Ok(listener) => break listener,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::AddrInUse
                            && std::time::Instant::now() < deadline =>
                    {
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                    Err(e) => panic!("binding {addr}: {e}"),
                }
            };
            bound.send(listener.local_addr().unwrap()).unwrap();
            axum::serve(listener, router).await
        });
        let addr = listening.await.unwrap();
        (Self(Some(runtime)), addr)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

/// An executor's client speaking `version` on a server in `config`, which is
/// restarted between two calls; the result of the call after the restart.
async fn across_a_restart(
    config: impl Fn() -> rmcp::transport::streamable_http_server::StreamableHttpServerConfig,
    version: rmcp::model::ProtocolVersion,
) -> (Value, Result<CallToolResult, rmcp::ServiceError>) {
    let builder = FactoryBuilder::new();
    let factory = factory(builder).await;
    let root = factory_core::demo::seed(&factory).await.unwrap();
    let tokens = Tokens::new();
    let token = tokens.mint(
        Grant::new("factory-executor", ToolPolicy::all())
            .role("executor")
            .root(root.clone()),
    );
    let (process, addr) =
        Process::start(&factory, &tokens, config(), ([127, 0, 0, 1], 0).into()).await;
    // Omnigent's MCP client doesn't open a new session on `404 Session not
    // found`, unlike rmcp's by default.
    let transport =
        StreamableHttpClientTransportConfig::with_uri(format!("http://{addr}{}", http::PATH))
            .auth_header(token)
            .reinit_on_expired_session(false);
    let client = connect_versioned(transport, false, version).await;
    let before = call(&client, "plan_read", json!({})).await;

    drop(process);
    let (_restarted, again) = Process::start(&factory, &tokens, config(), addr).await;
    assert_eq!(again, addr);
    let after = try_call(
        &client,
        "add_item",
        json!({ "parent": root, "kind": "task", "title": "After the restart" }),
    )
    .await;
    (before, after)
}

#[tokio::test]
async fn a_restart_is_invisible_to_a_connected_client() {
    use rmcp::model::ProtocolVersion;

    // factory-server's `/mcp` (token mode): no session to lose, so the same
    // client's next call reaches the restarted server. Omnigent's client
    // speaks 2025-11-25, whose `initialize` used to open a session.
    for version in [ProtocolVersion::V_2025_11_25, ProtocolVersion::LATEST] {
        let (before, after) = across_a_restart(|| http::config(&[]), version.clone()).await;
        let after = after.unwrap_or_else(|e| panic!("{version:?}: {e}"));
        assert_ne!(
            after.is_error,
            Some(true),
            "{version:?}: {:?}",
            after.content
        );
        assert!(before["items"].as_array().unwrap().len() > 1);
    }
}

#[tokio::test]
async fn a_session_does_not_survive_a_restart() {
    // The control: with sessions kept in memory, as `/mcp` had them, the
    // restarted server doesn't know a 2025-11-25 client's `Mcp-Session-Id`.
    let (_, after) = across_a_restart(
        || http::config(&[]).with_legacy_session_mode(true),
        rmcp::model::ProtocolVersion::V_2025_11_25,
    )
    .await;
    assert!(after.is_err(), "{after:?}");
}
