//! The MCP wire: listing and calling tools for one caller.
//!
//! A client sees the tools its grant's policy allows. App-only tools
//! ([`Visibility::App`]) and the MCP Apps' views (`ui://` resources) are
//! listed, and callable or readable, only for a client that declared the MCP
//! Apps extension, per request or session, *and* holds an apps grant
//! ([`Grant::apps`]), so one HTTP server can serve an agent and an MCP Apps
//! host (the desktop's side channel) at once, and no agent's token reaches
//! approval whatever its client declares. A tool a client may not use doesn't exist for it: it's
//! not listed, and calling it is an unknown tool.
//!
//! Results are text and `structuredContent`, never an embedded resource
//! (see [`factory_core::tool`]).

use std::collections::HashSet;
use std::sync::Arc;

use axum::http::request::Parts;
use factory_core::authz::{self, Action, AuthzMode};
use factory_core::tool::{
    Client, MCP_APP_MIME_TYPE, ToolCall, ToolOutput, ToolSpec, UiResource, Visibility,
};
use factory_core::{Error as CoreError, Factory};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    InitializeResult, JsonObject, ListResourcesResult, ListToolsResult, MetaObject,
    PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult,
    Resource, ResourceContents, ServerCapabilities, Tool, ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::{Value, json};

use crate::auth::Grant;
use crate::authz::{Ask, Decide, EntityRef, drafters};
use crate::{review, tools};

/// The MCP Apps extension id, as clients declare it in their capabilities.
pub const UI_EXTENSION: &str = "io.modelcontextprotocol/ui";

const INSTRUCTIONS: &str = "\
The factory's work graph: plans, their items, and the edges between them. Read a \
plan with `plan_read`, an item with `item_read`, and what can start with `ready`. \
Items you add land proposed and run only once the plan's revision is approved. \
Refs are opaque: copy them from earlier results, never build one.";

/// Building the server failed: an extension's tool, or view, clashes with a
/// built-in one (the name, or the `ui://` URI).
#[derive(Debug)]
pub struct ToolClash(pub String);

impl std::fmt::Display for ToolClash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "an extension's MCP tool or view {:?} clashes with a built-in one",
            self.0
        )
    }
}

impl std::error::Error for ToolClash {}

/// The work-graph MCP server over one [`Factory`]. Cheap to clone.
#[derive(Clone)]
pub struct WorkgraphMcp {
    factory: Arc<Factory>,
    tools: Arc<[ToolSpec]>,
    resources: Arc<[UiResource]>,
    /// The grant of a client that presents no token (stdio, one process per
    /// client). Over HTTP every request brings its own.
    fixed: Option<Arc<Grant>>,
    /// The control room's base URL, linked from results for clients that
    /// can't show plan review.
    control_room: Option<Arc<str>>,
    /// What a call outside the caller's actions does
    /// ([`factory_core::authz`]): logged by default.
    authz: AuthzMode,
    /// The policy decision point that decides for callers it knows
    /// ([`crate::authz`]), instead of their grant's actions.
    pdp: Option<Arc<dyn Decide>>,
    /// Ask the PDP for the four-eyes rule on `approve`.
    four_eyes: bool,
}

impl std::fmt::Debug for WorkgraphMcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.tools.iter().map(|t| t.name.as_str()).collect();
        f.debug_struct("WorkgraphMcp")
            .field("tools", &names)
            .finish_non_exhaustive()
    }
}

impl WorkgraphMcp {
    /// The built-in tools and every extension's (`factory.extensions()`),
    /// in that order. Fails when an extension reuses a built-in tool's name
    /// (extensions among themselves are checked by the `FactoryBuilder`).
    pub fn new(factory: Arc<Factory>) -> Result<Self, ToolClash> {
        let mut all = tools::builtin();
        let builtin: HashSet<&str> = tools::BUILTIN.into_iter().collect();
        for tool in factory.extensions().mcp_tools() {
            if builtin.contains(tool.name.as_str()) {
                return Err(ToolClash(tool.name.clone()));
            }
            all.push(tool.clone());
        }
        let mut resources = vec![review::resource()];
        for resource in factory.extensions().ui_resources() {
            if resources.iter().any(|r| r.uri == resource.uri) {
                return Err(ToolClash(resource.uri.clone()));
            }
            resources.push(resource.clone());
        }
        Ok(Self {
            factory,
            tools: all.into(),
            resources: resources.into(),
            fixed: None,
            control_room: None,
            authz: AuthzMode::default(),
            pdp: None,
            four_eyes: false,
        })
    }

    /// Serve every client as `grant`, without tokens (stdio).
    #[must_use]
    pub fn with_grant(mut self, grant: Grant) -> Self {
        self.fixed = Some(Arc::new(grant));
        self
    }

    /// Link results to the control room at `url` (its base URL; plans open
    /// at `?plan=<root>`), for clients that can't show plan review.
    #[must_use]
    pub fn with_control_room(mut self, url: impl Into<String>) -> Self {
        let url: String = url.into();
        self.control_room = (!url.is_empty()).then(|| url.into());
        self
    }

    /// What a call outside the caller's actions does: logged
    /// ([`AuthzMode::Log`], the default) or refused ([`AuthzMode::Enforce`]).
    /// The tool policy is checked first either way.
    #[must_use]
    pub fn with_authz(mut self, mode: AuthzMode) -> Self {
        self.authz = mode;
        self
    }

    /// Ask `pdp` what a caller may do, for every caller whose grant names
    /// its PDP principal ([`Grant::entity`]); the others keep their grant's
    /// actions. With `four_eyes`, an `approve` carries the plan's drafters
    /// and asks for the four-eyes rule. The tool policy is checked first
    /// either way, and [`with_authz`](Self::with_authz) still says what a
    /// refusal does.
    #[must_use]
    pub fn with_pdp(mut self, pdp: Arc<dyn Decide>, four_eyes: bool) -> Self {
        self.pdp = Some(pdp);
        self.four_eyes = four_eyes;
        self
    }

    /// Whether `principal` (`actor`) may do `action` on `plan`, as `pdp`
    /// answers. A PDP that fails to answer is a deny.
    async fn ask(
        &self,
        pdp: &dyn Decide,
        principal: &EntityRef,
        actor: &str,
        action: Action,
        plan: Option<&str>,
    ) -> bool {
        let four_eyes = self.four_eyes && action == Action::Approve && plan.is_some();
        let drafters = match plan.filter(|_| four_eyes) {
            Some(root) => match self.factory.revisions(root).await {
                Ok(revisions) => drafters(revisions.iter().map(|r| r.provenance.actor.as_str())),
                Err(err) => {
                    tracing::warn!(actor, root, %err, "the plan's drafters are unknown; refusing");
                    return false;
                }
            },
            None => Vec::new(),
        };
        let ask = Ask {
            principal,
            action,
            plan,
            drafters: &drafters,
            four_eyes,
        };
        match pdp.decide(&ask).await {
            Ok(allowed) => allowed,
            Err(error) => {
                tracing::warn!(actor, %action, %error, "the policy decision point failed; refusing");
                false
            }
        }
    }

    pub fn factory(&self) -> &Arc<Factory> {
        &self.factory
    }

    /// Every tool, before any policy.
    pub fn tools(&self) -> &[ToolSpec] {
        &self.tools
    }

    /// Every MCP App's view: plan review's, then the extensions'.
    pub fn resources(&self) -> &[UiResource] {
        &self.resources
    }

    /// The tools `grant` may see, for a client with (`apps`) or without the
    /// MCP Apps extension. App-only tools need both the client's declaration
    /// and an apps grant.
    pub fn visible<'a>(
        &'a self,
        grant: &'a Grant,
        apps: bool,
    ) -> impl Iterator<Item = &'a ToolSpec> {
        let apps = apps && grant.apps;
        self.tools
            .iter()
            .filter(move |t| apps || t.visibility != Visibility::App)
            .filter(move |t| grant.policy.allows(t))
    }

    fn grant(&self, context: &RequestContext<RoleServer>) -> Option<Grant> {
        if let Some(fixed) = &self.fixed {
            return Some((**fixed).clone());
        }
        context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.extensions.get::<Grant>())
            .cloned()
    }
}

fn meta(value: Value) -> MetaObject {
    match value {
        Value::Object(map) => MetaObject(map),
        _ => unreachable!("_meta is an object"),
    }
}

fn input_schema(value: &Value) -> Arc<JsonObject> {
    match value {
        Value::Object(map) => Arc::new(map.clone()),
        // A tool without a usable schema takes no arguments.
        _ => Arc::new(
            json!({ "type": "object" })
                .as_object()
                .cloned()
                .unwrap_or_default(),
        ),
    }
}

/// A tool as MCP lists it.
pub fn mcp_tool(spec: &ToolSpec) -> Tool {
    let annotations = ToolAnnotations::new()
        .read_only(spec.read_only)
        .destructive(false);
    let mut tool = Tool::new(
        spec.name.clone(),
        spec.description.clone(),
        input_schema(&spec.input_schema),
    )
    .with_title(spec.title.clone())
    .with_annotations(annotations);
    let visibility = match spec.visibility {
        Visibility::Both => None,
        Visibility::Model => Some(json!(["model"])),
        Visibility::App => Some(json!(["app"])),
    };
    let mut ui = serde_json::Map::new();
    if let Some(uri) = &spec.ui_resource {
        ui.insert("resourceUri".into(), uri.clone().into());
    }
    if let Some(v) = visibility {
        ui.insert("visibility".into(), v);
    }
    if !ui.is_empty() {
        tool = tool.with_meta(meta(json!({ "ui": ui })));
    }
    tool
}

/// A view as MCP lists it.
pub fn mcp_resource(resource: &UiResource) -> Resource {
    let mut listed = Resource::new(resource.uri.clone(), resource.name.clone())
        .with_title(resource.title.clone())
        .with_mime_type(MCP_APP_MIME_TYPE);
    if !resource.description.is_empty() {
        listed = listed.with_description(resource.description.clone());
    }
    listed
}

/// A tool's output as an MCP result: its text, and `structuredContent` when
/// it has one. Never a resource.
pub fn tool_result(output: ToolOutput) -> CallToolResult {
    let content = vec![ContentBlock::text(output.text)];
    let mut result = if output.is_error {
        CallToolResult::error(content)
    } else {
        CallToolResult::success(content)
    };
    result.structured_content = output.structured;
    result
}

/// A tool's failure on the wire.
///
/// A domain error (not found, already exists, invalid, precondition,
/// conflict) is a JSON-RPC error, `-32602` with the error's text, because the
/// AI Gateway in front of a hosted `/mcp` replaces an `isError` result's text
/// with its own "The external MCP tool failed" and keeps a JSON-RPC error's
/// message. The caller can then fix its call. An internal error stays an
/// `isError` result: the caller can't fix it, and the server logs it.
pub fn tool_error(err: CoreError) -> Result<CallToolResult, McpError> {
    match err {
        CoreError::NotFound(_)
        | CoreError::AlreadyExists(_)
        | CoreError::InvalidArgument(_)
        | CoreError::MissingRepo(_)
        | CoreError::FailedPrecondition(_)
        | CoreError::Conflict(_)
        | CoreError::PermissionDenied(_) => Err(McpError::invalid_params(err.to_string(), None)),
        CoreError::Internal(_) => Ok(tool_result(ToolOutput::error(err.to_string()))),
    }
}

/// Whether the client behind this request declared the MCP Apps extension:
/// in the request's `_meta` (the stateless protocol), else in its session's
/// `initialize`.
fn supports_apps(context: &RequestContext<RoleServer>) -> bool {
    context
        .client_capabilities()
        .and_then(|capabilities| capabilities.extensions)
        .is_some_and(|extensions| extensions.contains_key(UI_EXTENSION))
}

fn no_grant() -> McpError {
    // The HTTP layer refuses requests without a token before they get here;
    // this is a server wired up without it.
    McpError::invalid_request("no grant for this request", None)
}

impl ServerHandler for WorkgraphMcp {
    fn get_info(&self) -> InitializeResult {
        InitializeResult::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(
            Implementation::new("workgraph", env!("CARGO_PKG_VERSION"))
                .with_title("Factory work graph"),
        )
        .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let grant = self.grant(&context).ok_or_else(no_grant)?;
        let apps = supports_apps(&context);
        Ok(ListToolsResult::with_all_items(
            self.visible(&grant, apps).map(mcp_tool).collect(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let grant = self.grant(&context).ok_or_else(no_grant)?;
        let apps = supports_apps(&context);
        let Some(spec) = self
            .visible(&grant, apps)
            .find(|t| t.name == request.name.as_ref())
        else {
            return Err(McpError::invalid_params(
                format!("unknown tool `{}`", request.name),
                None,
            ));
        };
        let caller = grant.caller();
        let arguments = request
            .arguments
            .clone()
            .map(Value::Object)
            .unwrap_or_else(|| json!({}));
        let plan = arguments
            .get("root")
            .and_then(Value::as_str)
            .or(caller.root.as_deref());
        // The PDP decides for the callers it knows; the grant's actions for
        // the others (a token's grant), and where there is no PDP.
        let decided = match (&self.pdp, &grant.entity) {
            (Some(pdp), Some(principal)) if self.authz != AuthzMode::Off => {
                let allowed = self
                    .ask(pdp.as_ref(), principal, &caller.actor, spec.action, plan)
                    .await;
                authz::decide(&caller.actor, spec.action, plan, allowed, self.authz)
            }
            _ => authz::authorize(&caller.actor, caller.actions, spec.action, plan, self.authz),
        };
        if let Err(err) = decided {
            return tool_error(err).map(Into::into);
        }
        let client = Client {
            apps: apps && grant.apps,
            control_room: self.control_room.as_deref().map(str::to_owned),
        };
        let call = ToolCall {
            factory: &self.factory,
            caller: &caller,
            client: &client,
            arguments,
        };
        let result = match spec.handler.call(call).await {
            Ok(output) => Ok(tool_result(output)),
            Err(err) => {
                if matches!(err, CoreError::Internal(_)) {
                    tracing::warn!(tool = %spec.name, actor = %caller.actor, %err, "tool failed");
                }
                tool_error(err)
            }
        };
        tracing::debug!(
            tool = %spec.name,
            actor = %caller.actor,
            role = %caller.role,
            error = result.as_ref().map_or(true, |r| r.is_error == Some(true)),
            "tool called"
        );
        result.map(Into::into)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let grant = self.grant(&context).ok_or_else(no_grant)?;
        if !(grant.apps && supports_apps(&context)) {
            return Ok(ListResourcesResult::with_all_items(Vec::new()));
        }
        Ok(ListResourcesResult::with_all_items(
            self.resources.iter().map(mcp_resource).collect(),
        ))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let grant = self.grant(&context).ok_or_else(no_grant)?;
        let found = (grant.apps && supports_apps(&context))
            .then(|| self.resources.iter().find(|r| r.uri == request.uri))
            .flatten();
        let Some(resource) = found else {
            return Err(McpError::resource_not_found(
                format!("no resource `{}`", request.uri),
                None,
            ));
        };
        Ok(
            ReadResourceResult::new(vec![ResourceContents::TextResourceContents {
                uri: resource.uri.clone(),
                mime_type: Some(MCP_APP_MIME_TYPE.into()),
                text: resource.html.to_string(),
                meta: resource.meta().map(|ui| meta(json!({ "ui": ui }))),
            }])
            .into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use rmcp::model::ErrorCode;

    use super::*;

    fn text(result: &CallToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(ContentBlock::as_text)
            .map(|t| t.text.clone())
            .collect()
    }

    #[test]
    fn domain_errors_are_json_rpc_errors_with_their_text() {
        for err in [
            CoreError::NotFound("olai:nope".into()),
            CoreError::AlreadyExists("olai:x".into()),
            CoreError::invalid("unknown kind `Nope`"),
            CoreError::precondition("a second parent"),
            CoreError::Conflict("the item changed".into()),
        ] {
            let message = err.to_string();
            let error = tool_error(err).expect_err(&message);
            assert_eq!(error.code, ErrorCode::INVALID_PARAMS, "{message}");
            assert_eq!(error.message, message);
        }
    }

    #[test]
    fn internal_errors_stay_tool_errors() {
        let result = tool_error(CoreError::Internal("the store is down".into())).unwrap();
        assert_eq!(result.is_error, Some(true));
        assert_eq!(text(&result), "internal: the store is down");
    }
}
