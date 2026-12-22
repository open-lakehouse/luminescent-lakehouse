//! The factory.v1 Connect API over [`factory_core::Factory`].
//!
//! [`router`] is what an embedder mounts, over a [`Factory`] built with
//! whichever extensions the composition root chooses
//! ([`factory_core::FactoryBuilder`]). [`cli::run`] is the standalone
//! binary's body, for a composition root that wants the same flags; the
//! reference binary runs it with the built-in extension alone.
//!
//! The standalone binary serves the router on
//! a port, and the desktop app can drive the same router in-process (as
//! luminescent-lakehouse's Neon hosts do with `Router::oneshot`) or put it
//! behind its `service_fetch` proxy. Clients speak Connect, JSON or binary,
//! at `/factory.v1.FactoryService/<Method>`.
//!
//! A plan's lifecycle (`SubmitPlan`, `ApprovePlan`, `ReturnPlan`,
//! `AbandonPlan`, `GetPlanState`) is factory-core's ([`factory_core::lifecycle`]):
//! `ApprovePlan` approves the submitted revision and records its execution in
//! one call, so the inbox and plan review start a plan with one action.
//!
//! The run-driving RPCs (`StartPlanning`, `StartExecution`, `StartRun`,
//! `CancelRun`, `RetryRun`, `ReportArtifact`) and the attention inbox only
//! write records: an execution, a queued run, a canceled run, a resolution.
//! The [`reconciler`] acts on them, so the router works without one (nothing
//! is dispatched until a reconciler runs over the same factory). See
//! docs/factory/execution.md.
//!
//! Every RPC needs one action ([`factory_core::authz`]: `read`, `draft`,
//! `approve`, `operate`, …), which [`router_with`] checks against the
//! request's [`Caller`] in log or enforce mode. [`router`] checks nothing,
//! for a host whose only caller is its operator. The actor comes from the
//! `x-factory-actor` header, defaulting to `operator`, and the path from
//! `x-factory-via`, defaulting to `control-room`. A host that authenticates
//! its callers sets both the actor and the [`Caller`] itself: the standalone
//! binary's Apps mode ([`apps::require_caller`]) replaces them with the
//! caller the Databricks Apps proxy forwarded and its grant.

#[cfg(feature = "bin")]
pub mod apps;
pub mod bounded;
#[cfg(feature = "bin")]
pub mod cli;
mod convert;
#[cfg(feature = "bin")]
pub mod git_credential;
pub mod reconciler;
pub mod runs;

use std::sync::Arc;

use connectrpc::{
    ConnectError, RequestContext, Response, ServiceRequest, ServiceResult, ServiceStream,
};
use factory_core::authz::{self, Action, ActionSet, AuthzMode};
use factory_core::codehost::CodeHost;
use factory_core::lifecycle::NewPlan;
use factory_core::tool::Caller;
use factory_core::{Error, Factory, Provenance};
use factory_proto::connect_gen::factory::v1::{FactoryService, FactoryServiceExt};
use factory_proto::v1;
use factory_proto::workgraph::v1 as wg;
use futures::StreamExt;

pub use convert::error;

/// The path prefix the Connect service routes under.
pub const SERVICE_PATH: &str = "/factory.v1.FactoryService";

/// The axum router serving `FactoryService` for `factory`, without
/// authorization ([`AuthzMode::Off`]): for a host whose only caller is its
/// operator (the desktop in-process, a local server).
pub fn router(factory: Arc<Factory>) -> axum::Router {
    router_with(factory, AuthzMode::Off)
}

/// The axum router serving `FactoryService` for `factory`, checking each
/// call's action against its caller ([`factory_core::authz`]) in `mode`.
///
/// The caller is the [`Caller`] in the request's extensions, which the
/// host's authentication puts there ([`apps::require_caller`] in Apps
/// mode). A request without one is the local operator's, with every action.
pub fn router_with(factory: Arc<Factory>, mode: AuthzMode) -> axum::Router {
    api_router(FactoryApi::new(factory).with_authz(mode))
}

/// The axum router serving `api`, for a host that sets more than the
/// authorization mode ([`FactoryApi::with_code_host`]).
pub fn api_router(api: FactoryApi) -> axum::Router {
    let connect = Arc::new(api).register(connectrpc::Router::new());
    axum::Router::new().route_service(
        &format!("{SERVICE_PATH}/{{*rest}}"),
        connect.into_axum_service(),
    )
}

/// The `FactoryService` implementation.
pub struct FactoryApi {
    factory: Arc<Factory>,
    authz: AuthzMode,
    code_host: Option<Arc<dyn CodeHost>>,
}

impl FactoryApi {
    pub fn new(factory: Arc<Factory>) -> Self {
        Self {
            factory,
            authz: AuthzMode::Off,
            code_host: None,
        }
    }

    /// Re-read runs' PRs from `host` on `RefreshPullRequests`: the code host
    /// the reconciler polls. Without one, that RPC is refused.
    #[must_use]
    pub fn with_code_host(mut self, host: Option<Arc<dyn CodeHost>>) -> Self {
        self.code_host = host;
        self
    }

    /// Check each call's action in `mode` (see [`router_with`]).
    #[must_use]
    pub fn with_authz(mut self, mode: AuthzMode) -> Self {
        self.authz = mode;
        self
    }

    /// Whether the caller may do `action` (on `plan`, when the call names one).
    fn check(
        &self,
        ctx: &RequestContext,
        action: Action,
        plan: Option<&str>,
    ) -> Result<(), ConnectError> {
        let (actor, actions) = match ctx.extensions().get::<Caller>() {
            Some(caller) => (caller.actor.as_str(), caller.actions),
            None => ("operator", ActionSet::all()),
        };
        authz::authorize(actor, actions, action, plan, self.authz).map_err(error)
    }
}

fn provenance(ctx: &RequestContext) -> Provenance {
    let header = |name: &str, default: &str| {
        ctx.header(name)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
            .unwrap_or(default)
            .to_owned()
    };
    Provenance::new(
        header("x-factory-actor", "operator"),
        header("x-factory-via", "control-room"),
    )
}

fn required<'a>(field: &str, value: &'a str) -> Result<&'a str, ConnectError> {
    if value.is_empty() {
        Err(ConnectError::invalid_argument(format!(
            "{field} is required"
        )))
    } else {
        Ok(value)
    }
}

fn opt(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}

type R<T> = ServiceResult<T>;

#[allow(refining_impl_trait)]
impl FactoryService for FactoryApi {
    async fn get_schema(
        &self,
        ctx: RequestContext,
        _req: ServiceRequest<'_, v1::GetSchemaRequest>,
    ) -> R<v1::GetSchemaResponse> {
        self.check(&ctx, Action::Read, None)?;
        Response::ok(factory_core::wire::schema_response(
            self.factory.extensions(),
        ))
    }

    async fn list_graphs(
        &self,
        ctx: RequestContext,
        _req: ServiceRequest<'_, v1::ListGraphsRequest>,
    ) -> R<v1::ListGraphsResponse> {
        self.check(&ctx, Action::Read, None)?;
        let graphs = self.factory.list_graphs().await.map_err(error)?;
        Response::ok(v1::ListGraphsResponse {
            graphs: graphs.into_iter().map(convert::summary).collect(),
            ..Default::default()
        })
    }

    async fn get_graph(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::GetGraphRequest>,
    ) -> R<v1::GetGraphResponse> {
        let req = req.to_owned_message();
        self.check(&ctx, Action::Read, opt(&req.root))?;
        let state = self
            .factory
            .graph(required("root", &req.root)?)
            .await
            .map_err(error)?;
        Response::ok(factory_core::wire::graph_response(state))
    }

    async fn watch_graph(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::WatchGraphRequest>,
    ) -> R<ServiceStream<v1::WatchGraphResponse>> {
        self.check(&ctx, Action::Read, None)?;
        let req = req.to_owned_message();
        let root = required("root", &req.root)?.to_owned();
        // Subscribe before reading, so no change between the two is lost.
        let rx = self.factory.subscribe();
        let current = self.factory.graph(&root).await.map_err(error)?;
        let first = v1::WatchGraphResponse {
            revision: current.revision,
            sequence: self.factory.sequence(),
            ..Default::default()
        };
        let changes = futures::stream::unfold(rx, move |mut rx| {
            let root = root.clone();
            async move {
                loop {
                    match rx.recv().await {
                        Ok(change) if change.root == root => {
                            let msg = v1::WatchGraphResponse {
                                revision: change.revision,
                                sequence: change.sequence,
                                change: change
                                    .run
                                    .map(|run| v1::watch_graph_response::Change::Run(Box::new(run)))
                                    .or(change.attention.map(|item| {
                                        v1::watch_graph_response::Change::Attention(Box::new(item))
                                    }))
                                    .or(change.plan.map(|plan| {
                                        v1::watch_graph_response::Change::Plan(Box::new(plan))
                                    })),
                                ..Default::default()
                            };
                            return Some((Ok(msg), rx));
                        }
                        Ok(_) => continue,
                        // A slow watcher only needs to know something
                        // changed; it reloads the graph either way.
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                    }
                }
            }
        });
        let stream = futures::stream::once(async move { Ok(first) }).chain(changes);
        Response::ok(Box::pin(stream) as ServiceStream<v1::WatchGraphResponse>)
    }

    async fn create_node(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::CreateNodeRequest>,
    ) -> R<v1::CreateNodeResponse> {
        self.check(&ctx, Action::Draft, None)?;
        let req = req.to_owned_message();
        let spec = req.spec.into_option().unwrap_or_default();
        let node = self
            .factory
            .create_node(
                opt(&req.parent),
                required("kind", &req.kind)?,
                spec,
                req.labels.into_iter().collect(),
                &provenance(&ctx),
            )
            .await
            .map_err(error)?;
        Response::ok(v1::CreateNodeResponse {
            node: node.into(),
            ..Default::default()
        })
    }

    async fn update_node(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::UpdateNodeRequest>,
    ) -> R<v1::UpdateNodeResponse> {
        self.check(&ctx, Action::Draft, None)?;
        let req = req.to_owned_message();
        let labels = (!req.labels.is_empty()).then(|| req.labels.into_iter().collect());
        let node = self
            .factory
            .update_node(
                required("ref", &req.r#ref)?,
                req.spec.into_option(),
                labels,
                opt(&req.etag).map(str::to_owned),
                &provenance(&ctx),
            )
            .await
            .map_err(error)?;
        Response::ok(v1::UpdateNodeResponse {
            node: node.into(),
            ..Default::default()
        })
    }

    async fn move_node(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::MoveNodeRequest>,
    ) -> R<v1::MoveNodeResponse> {
        self.check(&ctx, Action::Draft, None)?;
        let req = req.to_owned_message();
        let node = self
            .factory
            .move_node(
                required("ref", &req.r#ref)?,
                required("new_parent", &req.new_parent)?,
                &provenance(&ctx),
            )
            .await
            .map_err(error)?;
        Response::ok(v1::MoveNodeResponse {
            node: node.into(),
            ..Default::default()
        })
    }

    async fn delete_node(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::DeleteNodeRequest>,
    ) -> R<v1::DeleteNodeResponse> {
        self.check(&ctx, Action::Draft, None)?;
        let req = req.to_owned_message();
        self.factory
            .delete_node(
                required("ref", &req.r#ref)?,
                req.recursive,
                &provenance(&ctx),
            )
            .await
            .map_err(error)?;
        Response::ok(v1::DeleteNodeResponse::default())
    }

    async fn add_edge(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::AddEdgeRequest>,
    ) -> R<v1::AddEdgeResponse> {
        self.check(&ctx, Action::Draft, None)?;
        let edge: wg::Edge = req
            .to_owned_message()
            .edge
            .into_option()
            .ok_or_else(|| ConnectError::invalid_argument("edge is required"))?;
        self.factory
            .add_edge(&edge, &provenance(&ctx))
            .await
            .map_err(error)?;
        Response::ok(v1::AddEdgeResponse::default())
    }

    async fn remove_edge(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::RemoveEdgeRequest>,
    ) -> R<v1::RemoveEdgeResponse> {
        self.check(&ctx, Action::Draft, None)?;
        let edge: wg::Edge = req
            .to_owned_message()
            .edge
            .into_option()
            .ok_or_else(|| ConnectError::invalid_argument("edge is required"))?;
        self.factory
            .remove_edge(&edge, &provenance(&ctx))
            .await
            .map_err(error)?;
        Response::ok(v1::RemoveEdgeResponse::default())
    }

    async fn set_phase(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::SetPhaseRequest>,
    ) -> R<v1::SetPhaseResponse> {
        self.check(&ctx, Action::Draft, None)?;
        let req = req.to_owned_message();
        let phase = req
            .phase
            .as_known()
            .ok_or_else(|| ConnectError::invalid_argument("unknown phase"))?;
        let node = self
            .factory
            .set_phase(required("ref", &req.r#ref)?, phase, &provenance(&ctx))
            .await
            .map_err(error)?;
        Response::ok(v1::SetPhaseResponse {
            node: node.into(),
            ..Default::default()
        })
    }

    async fn annotate(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::AnnotateRequest>,
    ) -> R<v1::AnnotateResponse> {
        self.check(&ctx, Action::Draft, None)?;
        let req = req.to_owned_message();
        let annotation = self
            .factory
            .annotate(
                required("node", &req.node)?,
                required("kind", &req.kind)?,
                req.payload.into_option(),
                &provenance(&ctx),
            )
            .await
            .map_err(error)?;
        Response::ok(v1::AnnotateResponse {
            annotation: annotation.into(),
            ..Default::default()
        })
    }

    async fn list_annotations(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::ListAnnotationsRequest>,
    ) -> R<v1::ListAnnotationsResponse> {
        self.check(&ctx, Action::Read, None)?;
        let req = req.to_owned_message();
        let annotations = self
            .factory
            .annotations(required("node", &req.node)?)
            .await
            .map_err(error)?;
        Response::ok(v1::ListAnnotationsResponse {
            annotations,
            ..Default::default()
        })
    }

    async fn list_runs(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::ListRunsRequest>,
    ) -> R<v1::ListRunsResponse> {
        self.check(&ctx, Action::Read, None)?;
        let req = req.to_owned_message();
        let runs = self
            .factory
            .runs(required("root", &req.root)?)
            .await
            .map_err(error)?;
        Response::ok(v1::ListRunsResponse {
            runs,
            ..Default::default()
        })
    }

    async fn list_places(
        &self,
        ctx: RequestContext,
        _req: ServiceRequest<'_, v1::ListPlacesRequest>,
    ) -> R<v1::ListPlacesResponse> {
        self.check(&ctx, Action::Read, None)?;
        let capped: Vec<_> = self
            .factory
            .registry()
            .environments()
            .iter()
            .filter(|e| e.max_sessions > 0)
            .cloned()
            .collect();
        let mut environments = Vec::new();
        if !capped.is_empty() {
            // The same walk as the reconciler's pass: every graph's runs.
            let mut all = Vec::new();
            let mut roots = std::collections::HashMap::new();
            for summary in self.factory.list_graphs().await.map_err(error)? {
                let root = summary.root.r#ref;
                for run in self.factory.runs(&root).await.map_err(error)? {
                    roots.insert(run.r#ref.clone(), (root.clone(), run.node.clone()));
                    all.push(run);
                }
            }
            let places = runs::Places::from_runs(&all);
            let place = |run: &str, since: Option<buffa_types::google::protobuf::Timestamp>| {
                let (root, node) = roots.get(run).cloned().unwrap_or_default();
                v1::PlaceRun {
                    run: run.into(),
                    root,
                    node,
                    since: since.into(),
                    ..Default::default()
                }
            };
            for env in capped {
                environments.push(v1::EnvironmentPlaces {
                    held: places.held(&env.name).map(|r| place(r, None)).collect(),
                    waiting: places
                        .line(&env.name)
                        .map(|(r, since)| place(r, Some(since)))
                        .collect(),
                    environment: env.name,
                    max_sessions: env.max_sessions,
                    ..Default::default()
                });
            }
        }
        Response::ok(v1::ListPlacesResponse {
            environments,
            ..Default::default()
        })
    }

    async fn list_revisions(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::ListRevisionsRequest>,
    ) -> R<v1::ListRevisionsResponse> {
        let req = req.to_owned_message();
        self.check(&ctx, Action::Read, opt(&req.root))?;
        let root = required("root", &req.root)?;
        let approved = self.factory.graph(root).await.map_err(error)?.approved;
        let revisions = self.factory.revisions(root).await.map_err(error)?;
        Response::ok(v1::ListRevisionsResponse {
            revisions: revisions
                .iter()
                .map(|r| convert::revision(r, approved.as_deref()))
                .collect(),
            ..Default::default()
        })
    }

    async fn get_revision(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::GetRevisionRequest>,
    ) -> R<v1::GetRevisionResponse> {
        self.check(&ctx, Action::Read, None)?;
        let req = req.to_owned_message();
        let root = required("root", &req.root)?;
        let approved = self.factory.graph(root).await.map_err(error)?.approved;
        let rev = self
            .factory
            .revision(root, opt(&req.root_hash))
            .await
            .map_err(error)?;
        Response::ok(factory_core::wire::revision_response(
            &rev,
            approved.as_deref(),
        ))
    }

    async fn diff_revisions(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::DiffRevisionsRequest>,
    ) -> R<v1::DiffRevisionsResponse> {
        self.check(&ctx, Action::Read, None)?;
        let req = req.to_owned_message();
        let entries = self
            .factory
            .diff(
                required("root", &req.root)?,
                opt(&req.base),
                opt(&req.target),
                req.compact,
            )
            .await
            .map_err(error)?;
        Response::ok(v1::DiffRevisionsResponse {
            entries: entries.into_iter().map(convert::diff_entry).collect(),
            ..Default::default()
        })
    }

    async fn approve_revision(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::ApproveRevisionRequest>,
    ) -> R<v1::ApproveRevisionResponse> {
        let req = req.to_owned_message();
        self.check(&ctx, Action::Approve, opt(&req.root))?;
        let rev = self
            .factory
            .approve(
                required("root", &req.root)?,
                required("root_hash", &req.root_hash)?,
                &provenance(&ctx),
            )
            .await
            .map_err(error)?;
        Response::ok(v1::ApproveRevisionResponse {
            revision: convert::revision(&rev, Some(&rev.root_hash)).into(),
            ..Default::default()
        })
    }

    async fn get_plan_state(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::GetPlanStateRequest>,
    ) -> R<v1::GetPlanStateResponse> {
        let req = req.to_owned_message();
        self.check(&ctx, Action::Read, opt(&req.root))?;
        let plan = self
            .factory
            .plan_state(required("root", &req.root)?)
            .await
            .map_err(error)?;
        Response::ok(v1::GetPlanStateResponse {
            plan: plan.into(),
            ..Default::default()
        })
    }

    async fn submit_plan(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::SubmitPlanRequest>,
    ) -> R<v1::SubmitPlanResponse> {
        let req = req.to_owned_message();
        self.check(&ctx, Action::Submit, opt(&req.root))?;
        let (plan, approval) = self
            .factory
            .submit_plan(required("root", &req.root)?, &req.note, &provenance(&ctx))
            .await
            .map_err(error)?;
        Response::ok(v1::SubmitPlanResponse {
            plan: plan.into(),
            approval: approval.into(),
            ..Default::default()
        })
    }

    async fn approve_plan(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::ApprovePlanRequest>,
    ) -> R<v1::ApprovePlanResponse> {
        let req = req.to_owned_message();
        self.check(&ctx, Action::Approve, opt(&req.root))?;
        let choice = req.choice.into_option().unwrap_or_default();
        let (plan, placements) = self
            .factory
            .approve_plan(
                required("root", &req.root)?,
                required("revision", &req.revision)?,
                &choice,
                &provenance(&ctx),
            )
            .await
            .map_err(error)?;
        Response::ok(v1::ApprovePlanResponse {
            plan: plan.into(),
            placements,
            ..Default::default()
        })
    }

    async fn return_plan(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::ReturnPlanRequest>,
    ) -> R<v1::ReturnPlanResponse> {
        let req = req.to_owned_message();
        self.check(&ctx, Action::Approve, opt(&req.root))?;
        let plan = self
            .factory
            .return_plan(
                required("root", &req.root)?,
                opt(&req.revision),
                &req.notes,
                &provenance(&ctx),
            )
            .await
            .map_err(error)?;
        Response::ok(v1::ReturnPlanResponse {
            plan: plan.into(),
            ..Default::default()
        })
    }

    async fn abandon_plan(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::AbandonPlanRequest>,
    ) -> R<v1::AbandonPlanResponse> {
        let req = req.to_owned_message();
        self.check(&ctx, Action::Administer, opt(&req.root))?;
        let plan = self
            .factory
            .abandon_plan(required("root", &req.root)?, &req.reason, &provenance(&ctx))
            .await
            .map_err(error)?;
        Response::ok(v1::AbandonPlanResponse {
            plan: plan.into(),
            ..Default::default()
        })
    }

    async fn list_profiles(
        &self,
        ctx: RequestContext,
        _req: ServiceRequest<'_, v1::ListProfilesRequest>,
    ) -> R<v1::ListProfilesResponse> {
        self.check(&ctx, Action::Read, None)?;
        Response::ok(v1::ListProfilesResponse {
            profiles: self.factory.registry().profiles().to_vec(),
            ..Default::default()
        })
    }

    async fn list_repos(
        &self,
        ctx: RequestContext,
        _req: ServiceRequest<'_, v1::ListReposRequest>,
    ) -> R<v1::ListReposResponse> {
        self.check(&ctx, Action::Read, None)?;
        Response::ok(v1::ListReposResponse {
            repos: self.factory.registry().repos().to_vec(),
            ..Default::default()
        })
    }

    async fn list_environments(
        &self,
        ctx: RequestContext,
        _req: ServiceRequest<'_, v1::ListEnvironmentsRequest>,
    ) -> R<v1::ListEnvironmentsResponse> {
        self.check(&ctx, Action::Read, None)?;
        let registry = self.factory.registry();
        Response::ok(v1::ListEnvironmentsResponse {
            environments: registry.environments().to_vec(),
            default_environment: registry.defaults().environment.clone(),
            ..Default::default()
        })
    }

    async fn resolve_placements(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::ResolvePlacementsRequest>,
    ) -> R<v1::ResolvePlacementsResponse> {
        let req = req.to_owned_message();
        self.check(&ctx, Action::Read, opt(&req.root))?;
        let choice = req.choice.into_option().unwrap_or_default();
        let placements = self
            .factory
            .placements(required("root", &req.root)?, &choice, None)
            .await
            .map_err(error)?;
        Response::ok(v1::ResolvePlacementsResponse {
            placeable: placements.iter().all(|p| p.problem.is_empty()),
            placements,
            ..Default::default()
        })
    }

    async fn start_execution(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::StartExecutionRequest>,
    ) -> R<v1::StartExecutionResponse> {
        let req = req.to_owned_message();
        self.check(&ctx, Action::Operate, opt(&req.root))?;
        let root = required("root", &req.root)?;
        let state = self.factory.graph(root).await.map_err(error)?;
        match state.approved.as_deref() {
            None => {
                return Err(ConnectError::failed_precondition(
                    "the plan has no approved revision",
                ));
            }
            Some(approved) if approved != required("revision", &req.revision)? => {
                return Err(ConnectError::failed_precondition(format!(
                    "{} isn't the approved revision ({approved})",
                    req.revision
                )));
            }
            Some(_) => {}
        }
        let choice = req.choice.into_option().unwrap_or_default();
        let placements = self
            .factory
            .placements(root, &choice, None)
            .await
            .map_err(error)?;
        let problems: Vec<String> = placements
            .iter()
            .filter(|p| !p.problem.is_empty())
            .map(|p| format!("{} ({}): {}", p.node, p.role, p.problem))
            .collect();
        if !problems.is_empty() {
            return Err(ConnectError::failed_precondition(format!(
                "can't place every session: {}",
                problems.join("; ")
            )));
        }
        let by = provenance(&ctx);
        runs::start_execution(&self.factory, root, &req.revision, &choice, &by)
            .await
            .map_err(error)?;
        // A plan an older client approved with ApproveRevision starts here;
        // an executing one is only re-placed.
        self.factory
            .started(root, &req.revision, &by)
            .await
            .map_err(error)?;
        Response::ok(v1::StartExecutionResponse {
            placements,
            ..Default::default()
        })
    }

    async fn get_run(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::GetRunRequest>,
    ) -> R<v1::GetRunResponse> {
        self.check(&ctx, Action::Read, None)?;
        let req = req.to_owned_message();
        let run = self
            .factory
            .run(required("root", &req.root)?, required("run", &req.run)?)
            .await
            .map_err(error)?;
        Response::ok(v1::GetRunResponse {
            run: run.into(),
            ..Default::default()
        })
    }

    async fn create_plan(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::CreatePlanRequest>,
    ) -> R<v1::CreatePlanResponse> {
        self.check(&ctx, Action::Draft, None)?;
        let req = req.to_owned_message();
        required("goal", &req.goal)?;
        if req.repos.is_empty() {
            return Err(ConnectError::invalid_argument(
                "a plan needs at least one repo, from ListRepos",
            ));
        }
        let (root, plan) = self
            .factory
            .create_plan(
                NewPlan {
                    goal: req.goal,
                    title: req.title,
                    repos: req.repos,
                    budget_usd: req.budget_usd,
                    workflow: req.workflow,
                    ..Default::default()
                },
                &provenance(&ctx),
            )
            .await
            .map_err(error)?;
        Response::ok(v1::CreatePlanResponse {
            root: root.into(),
            plan: plan.into(),
            ..Default::default()
        })
    }

    async fn start_planning(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::StartPlanningRequest>,
    ) -> R<v1::StartPlanningResponse> {
        self.check(&ctx, Action::Draft, None)?;
        let req = req.to_owned_message();
        required("goal", &req.goal)?;
        let p = provenance(&ctx);
        let (root, _) = self
            .factory
            .create_plan(
                NewPlan {
                    goal: req.goal.clone(),
                    title: req.title.clone(),
                    repos: req.repos.clone(),
                    planner_profile: req.planner_profile.clone(),
                    ..Default::default()
                },
                &p,
            )
            .await
            .map_err(error)?;
        let executor = self.executor_name(&root.kind)?;
        if let Some(env) = opt(&req.environment) {
            self.check_placement(&root.r#ref, &root.r#ref, env).await?;
        }
        let run = runs::queue_run(
            &self.factory,
            &root.r#ref,
            &root.r#ref,
            &executor,
            "",
            &req.environment,
            &p,
        )
        .await
        .map_err(error)?;
        Response::ok(v1::StartPlanningResponse {
            root: root.into(),
            run: run.into(),
            ..Default::default()
        })
    }

    async fn start_run(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::StartRunRequest>,
    ) -> R<v1::StartRunResponse> {
        self.check(&ctx, Action::Operate, None)?;
        let req = req.to_owned_message();
        let node_ref = required("node", &req.node)?;
        let node = self.factory.node(node_ref).await.map_err(error)?;
        let root = self.factory.root_of(node_ref).await.map_err(error)?;
        let executor = self.executor_name(&node.kind)?;
        if let Some(profile) = opt(&req.profile)
            && self.factory.registry().profile(profile).is_none()
        {
            return Err(ConnectError::invalid_argument(format!(
                "profile {profile} isn't in the registry"
            )));
        }
        if let Some(env) = opt(&req.environment) {
            self.check_placement(&root, node_ref, env).await?;
        }
        let run = runs::queue_run(
            &self.factory,
            &root,
            node_ref,
            &executor,
            &req.profile,
            &req.environment,
            &provenance(&ctx),
        )
        .await
        .map_err(error)?;
        Response::ok(v1::StartRunResponse {
            run: run.into(),
            ..Default::default()
        })
    }

    async fn cancel_run(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::CancelRunRequest>,
    ) -> R<v1::CancelRunResponse> {
        self.check(&ctx, Action::Operate, None)?;
        let req = req.to_owned_message();
        let (root, run) = self
            .factory
            .find_run(required("run", &req.run)?)
            .await
            .map_err(error)?;
        let reason = opt(&req.reason).unwrap_or("canceled").to_owned();
        let run = self
            .factory
            .update_run(&root, &run.r#ref, &provenance(&ctx), |run| {
                if !runs::is_live(run) {
                    return Err(Error::precondition(format!("{} isn't live", run.r#ref)));
                }
                // The steps stay active until the reconciler has interrupted
                // their sessions.
                run.state = wg::RunState::RUN_STATE_CANCELED.into();
                run.error.clone_from(&reason);
                run.lease_holder.clear();
                run.updated_at = buffa_types::google::protobuf::Timestamp::now().into();
                Ok(true)
            })
            .await
            .map_err(error)?;
        Response::ok(v1::CancelRunResponse {
            run: run.into(),
            ..Default::default()
        })
    }

    async fn pause_run(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::PauseRunRequest>,
    ) -> R<v1::PauseRunResponse> {
        self.check(&ctx, Action::Operate, None)?;
        let req = req.to_owned_message();
        let (root, mut run) = self
            .factory
            .find_run(required("run", &req.run)?)
            .await
            .map_err(error)?;
        if !runs::is_live(&run) {
            return Err(ConnectError::failed_precondition(format!(
                "{} isn't live",
                run.r#ref
            )));
        }
        if run.state.as_known() != Some(wg::RunState::RUN_STATE_PAUSED) {
            let who = provenance(&ctx);
            let info = wg::PauseInfo {
                signal: "operator".into(),
                actor: who.actor.clone(),
                at: buffa_types::google::protobuf::Timestamp::now().into(),
                detail: req.reason.clone(),
                ..Default::default()
            };
            runs::intervene(&self.factory, &root, &mut run, info, &who)
                .await
                .map_err(error)?;
            run = self
                .factory
                .update_run(&root, &run.r#ref, &who, |stored| {
                    if !runs::is_live(stored) {
                        return Err(Error::precondition(format!("{} isn't live", stored.r#ref)));
                    }
                    stored.state = run.state;
                    stored.pause = run.pause.clone();
                    stored.updated_at = buffa_types::google::protobuf::Timestamp::now().into();
                    Ok(true)
                })
                .await
                .map_err(error)?;
        }
        Response::ok(v1::PauseRunResponse {
            run: run.into(),
            ..Default::default()
        })
    }

    async fn resume_run(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::ResumeRunRequest>,
    ) -> R<v1::ResumeRunResponse> {
        self.check(&ctx, Action::Operate, None)?;
        let req = req.to_owned_message();
        let (root, run) = self
            .factory
            .find_run(required("run", &req.run)?)
            .await
            .map_err(error)?;
        if run.state.as_known() != Some(wg::RunState::RUN_STATE_PAUSED) {
            return Err(ConnectError::failed_precondition(format!(
                "{} isn't paused",
                run.r#ref
            )));
        }
        // The reconciler resumes it, restarting its session first if a
        // cancelled turn left it without tools.
        let who = provenance(&ctx);
        let open = self
            .factory
            .attention(Some(&root), false)
            .await
            .map_err(error)?
            .into_iter()
            .find(|a| {
                a.run == run.r#ref
                    && a.kind.as_known() == Some(wg::AttentionKind::ATTENTION_KIND_INTERVENTION)
            });
        let item = match open {
            Some(item) => item,
            None => {
                let mut paused = run.clone();
                let info = paused.pause.as_option().cloned().unwrap_or_default();
                runs::intervene(&self.factory, &root, &mut paused, info, &who)
                    .await
                    .map_err(error)?;
                self.factory
                    .attention(Some(&root), false)
                    .await
                    .map_err(error)?
                    .into_iter()
                    .find(|a| {
                        a.run == run.r#ref
                            && a.kind.as_known()
                                == Some(wg::AttentionKind::ATTENTION_KIND_INTERVENTION)
                    })
                    .ok_or_else(|| ConnectError::internal("no intervention to resolve"))?
            }
        };
        self.factory
            .resolve_attention(&item.r#ref, "resume", "", &who)
            .await
            .map_err(error)?;
        // The run as resuming leaves it, as `PauseRun` answers with the
        // paused one: the reconciler writes it (after restarting a session
        // whose turn was cancelled), and it's working from then on.
        let mut resumed = run;
        resumed.state = wg::RunState::RUN_STATE_WORKING.into();
        resumed.pause = Default::default();
        Response::ok(v1::ResumeRunResponse {
            run: resumed.into(),
            ..Default::default()
        })
    }

    async fn retry_run(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::RetryRunRequest>,
    ) -> R<v1::RetryRunResponse> {
        self.check(&ctx, Action::Operate, None)?;
        let req = req.to_owned_message();
        let (root, run) = self
            .factory
            .find_run(required("run", &req.run)?)
            .await
            .map_err(error)?;
        let next = runs::retry(&self.factory, &root, &run, "retried", &provenance(&ctx))
            .await
            .map_err(error)?;
        Response::ok(v1::RetryRunResponse {
            run: next.into(),
            ..Default::default()
        })
    }

    async fn report_artifact(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::ReportArtifactRequest>,
    ) -> R<v1::ReportArtifactResponse> {
        self.check(&ctx, Action::Operate, None)?;
        let req = req.to_owned_message();
        let run = self
            .factory
            .report_artifacts(
                required("run", &req.run)?,
                &req.artifacts,
                &provenance(&ctx),
            )
            .await
            .map_err(error)?;
        Response::ok(v1::ReportArtifactResponse {
            run: run.into(),
            ..Default::default()
        })
    }

    async fn refresh_pull_requests(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::RefreshPullRequestsRequest>,
    ) -> R<v1::RefreshPullRequestsResponse> {
        self.check(&ctx, Action::Operate, None)?;
        let req = req.to_owned_message();
        let (root, run) = self
            .factory
            .find_run(required("run", &req.run)?)
            .await
            .map_err(error)?;
        let Some(host) = &self.code_host else {
            return Err(ConnectError::failed_precondition(
                "this server has no code host to re-read PRs from",
            ));
        };
        // The same read as the reconciler's poll, applied to the run as
        // stored when it's written: what another writer changed meanwhile
        // stands. The write wakes the reconciler, which acts on a merge.
        let read = runs::read_prs(host.as_ref(), &run).await;
        let mut changed = false;
        let run = self
            .factory
            .update_run(&root, &run.r#ref, &provenance(&ctx), |stored| {
                changed = runs::apply_prs(stored, &read.found);
                if changed {
                    stored.updated_at = buffa_types::google::protobuf::Timestamp::now().into();
                }
                Ok(changed)
            })
            .await
            .map_err(error)?;
        Response::ok(v1::RefreshPullRequestsResponse {
            run: run.into(),
            changed,
            ..Default::default()
        })
    }

    async fn list_attention(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::ListAttentionRequest>,
    ) -> R<v1::ListAttentionResponse> {
        self.check(&ctx, Action::Read, None)?;
        let req = req.to_owned_message();
        let items = self
            .factory
            .attention(opt(&req.root), req.include_resolved)
            .await
            .map_err(error)?;
        Response::ok(v1::ListAttentionResponse {
            items,
            ..Default::default()
        })
    }

    async fn resolve_attention(
        &self,
        ctx: RequestContext,
        req: ServiceRequest<'_, v1::ResolveAttentionRequest>,
    ) -> R<v1::ResolveAttentionResponse> {
        let req = req.to_owned_message();
        let resolution = match req.resolution.as_known() {
            Some(v1::Resolution::RESOLUTION_ACCEPT) => "accept",
            Some(v1::Resolution::RESOLUTION_DECLINE) => "decline",
            Some(v1::Resolution::RESOLUTION_RETRY) => "retry",
            Some(v1::Resolution::RESOLUTION_DISMISS) => "dismiss",
            Some(v1::Resolution::RESOLUTION_RESUME) => "resume",
            Some(v1::Resolution::RESOLUTION_CANCEL) => "cancel",
            Some(v1::Resolution::RESOLUTION_DROP) => "drop",
            Some(v1::Resolution::RESOLUTION_TAKE_OVER) => "take_over",
            _ => return Err(ConnectError::invalid_argument("resolution is required")),
        };
        // Accepting or declining an approval decides a plan: `approve`.
        // Everything else the inbox resolves is operating it.
        let (root, found) = self
            .factory
            .find_attention(required("ref", &req.r#ref)?)
            .await
            .map_err(error)?;
        // Only a review escalation's PRs can be taken over.
        if resolution == "take_over"
            && found.kind.as_known() != Some(wg::AttentionKind::ATTENTION_KIND_REVIEW_ESCALATION)
        {
            return Err(ConnectError::invalid_argument(
                "only a review escalation can be taken over",
            ));
        }
        let approval = found.kind.as_known() == Some(wg::AttentionKind::ATTENTION_KIND_APPROVAL)
            && matches!(resolution, "accept" | "decline");
        let action = if approval {
            Action::Approve
        } else {
            Action::Operate
        };
        self.check(&ctx, action, Some(&root))?;
        let item = self
            .factory
            .resolve_attention_with(
                required("ref", &req.r#ref)?,
                resolution,
                &req.comment,
                req.content.into_option(),
                &provenance(&ctx),
            )
            .await
            .map_err(error)?;
        Response::ok(v1::ResolveAttentionResponse {
            item: item.into(),
            ..Default::default()
        })
    }
}

impl FactoryApi {
    fn executor_name(&self, kind: &str) -> Result<String, ConnectError> {
        self.factory
            .extensions()
            .executor(kind)
            .map(|e| e.name().to_owned())
            .ok_or_else(|| {
                ConnectError::failed_precondition(format!(
                    "no executor runs {}",
                    factory_core::schema::short_kind(kind)
                ))
            })
    }

    /// Refuse an environment override that can't place the node's sessions.
    async fn check_placement(&self, root: &str, node: &str, env: &str) -> Result<(), ConnectError> {
        let choice = runs::execution(&self.factory, root)
            .await
            .map_err(error)?
            .map(|e| e.choice())
            .unwrap_or_default();
        let placements = self
            .factory
            .placements(root, &choice, Some((node, env)))
            .await
            .map_err(error)?;
        let problems: Vec<String> = placements
            .iter()
            .filter(|p| p.node == node && !p.problem.is_empty())
            .map(|p| format!("{}: {}", p.role, p.problem))
            .collect();
        if problems.is_empty() {
            Ok(())
        } else {
            Err(ConnectError::failed_precondition(problems.join("; ")))
        }
    }
}
