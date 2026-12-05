//! The environment editor's `Planner`, native: the same `olai-stack-topology`
//! projection the in-browser wasm planner wraps (`catalog`, `plan`, `bundle` in
//! trestle's `stack-topology-wasm`), so the editor previews exactly what the runtime
//! will run, planned by the same version.
//!
//! Inputs and outputs are the editor's JSON (`Selection`, `PlanContext`,
//! `CatalogDto`, `PlanResult`, `Bundle` in `@open-lakehouse/stack-wasm`'s types); the
//! DTOs are trestle's own, serialized with `serde_json` (plain objects, as the TS
//! types declare).

use std::collections::BTreeMap;

use crate::Json;
use crate::release::{self, ReleaseError};
use crate::state::SharedState;
use olai_stack_topology::distribution::DistributionManifest;
use olai_stack_topology::projection::{bundle_result_in, catalog_dto, plan_result_in};
use olai_stack_topology::{LocalCredentials, PlanCtx, Selection, TargetId, baseline_catalog};
use serde::Serialize;

/// Why planning failed: bad input, or the planner's own error (unknown, conflicting or
/// cyclic modules, …), whose message the editor shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, thiserror::Error)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PlanError {
    #[error("{message}")]
    Input { message: String },
    #[error("{message}")]
    Plan { message: String },
    /// The release an environment on Neon plans from couldn't be fetched.
    #[error("{message}")]
    Release { message: String },
}

impl From<ReleaseError> for PlanError {
    fn from(e: ReleaseError) -> Self {
        PlanError::Release { message: e.message }
    }
}

type Result<T> = std::result::Result<T, PlanError>;

fn input<T: serde::de::DeserializeOwned>(what: &str, value: Json) -> Result<T> {
    serde_json::from_value(value.0).map_err(|e| PlanError::Input {
        message: format!("invalid {what}: {e}"),
    })
}

fn output(dto: &impl Serialize) -> Json {
    Json(serde_json::to_value(dto).expect("the planner's DTOs serialize"))
}

fn plan_error(e: impl std::fmt::Display) -> PlanError {
    PlanError::Plan {
        message: e.to_string(),
    }
}

/// The environment context: `context` (a JSON `PlanCtx`; omitted fields keep their
/// defaults), with `target`, if given, as its deploy target. As the wasm planner does.
fn plan_ctx(context: Option<Json>, target: Option<&str>) -> Result<PlanCtx> {
    let mut ctx: PlanCtx = match context {
        Some(value) => input("context", value)?,
        None => PlanCtx::default(),
    };
    if let Some(target) = target {
        ctx.target = TargetId::from(target);
    }
    Ok(ctx)
}

/// Give `ctx` the release `selection` plans from when it runs on Neon, as the store's
/// plans do: the release the environment's draft pins (found by the context's project
/// and env name, as the editor plans a workspace's member) and the manifest it holds,
/// else the context's own pin or the default release, fetched. The editor's context
/// carries no release manifest (trestle never serializes one).
fn with_release(
    state: Option<&SharedState>,
    selection: &Selection,
    ctx: &mut PlanCtx,
) -> Result<()> {
    let Some(state) = state else { return Ok(()) };
    if ctx.release_manifest.is_some() || !release::on_neon(selection, &baseline_catalog()) {
        return Ok(());
    }
    let (pin, held) = match state.draft_release(ctx.project_name.as_deref(), &ctx.env_name) {
        Some(found) => found,
        None => (
            ctx.neon_release
                .clone()
                .unwrap_or_else(release::default_release),
            None,
        ),
    };
    let parsed = held
        .as_deref()
        .and_then(|t| DistributionManifest::from_json(t).ok())
        .filter(|m| m.version() == pin.version());
    let manifest = match parsed {
        Some(m) => m,
        None => {
            let text = state.releases().manifest(&pin)?;
            DistributionManifest::from_json(&text).map_err(plan_error)?
        }
    };
    ctx.neon_release = Some(pin);
    ctx.release_manifest = Some(manifest);
    Ok(())
}

/// The selectable catalog (`CatalogDto`).
pub fn catalog() -> Json {
    output(&catalog_dto())
}

/// Plan `selection` (`PlanResult`), from its release when it runs on Neon (see
/// [`with_release`]; none without a store).
pub fn plan(
    selection: Json,
    target: Option<&str>,
    context: Option<Json>,
    state: Option<&SharedState>,
) -> Result<Json> {
    let selection: Selection = input("selection", selection)?;
    let mut ctx = plan_ctx(context, target)?;
    with_release(state, &selection, &mut ctx)?;
    plan_result_in(&selection, &ctx)
        .map(|dto| output(&dto))
        .map_err(plan_error)
}

/// The deployable bundle for `selection`, with `credentials` for its local
/// services (`Bundle`), from its release as [`plan`] plans.
pub fn bundle(
    selection: Json,
    target: Option<&str>,
    credentials: BTreeMap<String, String>,
    context: Option<Json>,
    state: Option<&SharedState>,
) -> Result<Json> {
    let selection: Selection = input("selection", selection)?;
    let credentials = LocalCredentials::from_map(credentials).map_err(plan_error)?;
    let mut ctx = plan_ctx(context, target)?;
    with_release(state, &selection, &mut ctx)?;
    bundle_result_in(&selection, ctx, &credentials)
        .map(|dto| output(&dto))
        .map_err(plan_error)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn default_selection() -> Json {
        Json(catalog().0["default_selection"].clone())
    }

    fn plan_of(selection: Json, context: Option<Value>) -> Value {
        plan(selection, None, context.map(Json), None).unwrap().0
    }

    #[test]
    fn the_catalog_has_modules_and_a_default_selection() {
        let catalog = catalog().0;
        let modules = catalog["modules"].as_array().expect("modules");
        assert!(modules.len() > 5, "{} modules", modules.len());
        assert!(modules.iter().all(|m| m["id"].is_string()));
        assert!(default_selection().0["modules"].is_array());
    }

    #[test]
    fn the_default_selection_plans_into_a_graph_and_files() {
        let plan = plan_of(default_selection(), None);
        assert!(
            plan["graph"]["nodes"]
                .as_array()
                .is_some_and(|n| !n.is_empty()),
            "{plan:#}"
        );
        let files = plan["files"].as_array().expect("files");
        assert!(
            files.iter().any(|f| f["path"] == "compose.yaml"),
            "{:?}",
            files.iter().map(|f| &f["path"]).collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_plan_follows_the_selection() {
        let mut selection = default_selection();
        let all = plan_of(selection.clone(), None);
        let dropped = selection.0["modules"]
            .as_array_mut()
            .unwrap()
            .pop()
            .unwrap();
        let fewer = plan_of(selection, None);
        assert_ne!(all, fewer, "dropping {dropped} changes the plan");
    }

    #[test]
    fn the_context_reaches_the_plan() {
        let a = plan_of(default_selection(), Some(json!({ "env_name": "alpha" })));
        let b = plan_of(default_selection(), Some(json!({ "env_name": "beta" })));
        assert_ne!(a, b);
    }

    #[test]
    fn bad_input_and_plan_errors_are_typed() {
        assert!(matches!(
            plan(Json(json!({ "modules": 1 })), None, None, None),
            Err(PlanError::Input { .. })
        ));
        assert!(matches!(
            plan(
                Json(json!({ "modules": ["no-such-module"] })),
                None,
                None,
                None
            ),
            Err(PlanError::Plan { .. })
        ));
    }

    fn uc_on_neon() -> Json {
        Json(json!({
            "modules": ["unity-catalog-rs", "olai-pdp"],
            "hosted": {
                "unity-catalog-rs": { "vendor": "neon-function", "connection": { "kind": "function" } },
                "olai-pdp": { "vendor": "neon-function", "connection": { "kind": "function" } },
            }
        }))
    }

    fn temp_state() -> (tempfile::TempDir, SharedState) {
        let dir = tempfile::tempdir().unwrap();
        let state = SharedState::open(Some(dir.path())).unwrap();
        (dir, state)
    }

    #[test]
    fn the_editor_plans_an_environment_on_neon_from_its_release() {
        let (_dir, state) = temp_state();
        // Without the store (and so a release), the function is refused.
        let refused = plan(uc_on_neon(), None, None, None).unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("without authenticating its callers"),
            "{refused}"
        );
        // With it: the default release, fetched.
        plan(uc_on_neon(), None, None, Some(&state)).unwrap();
        bundle(uc_on_neon(), None, BTreeMap::new(), None, Some(&state)).unwrap();
        // A workspace member's context finds its draft's release.
        let ws = state.create_workspace("local", false, "dev").unwrap();
        state
            .create_environment(&ws.id, "lake", Some(uc_on_neon()))
            .unwrap();
        let context = json!({ "env_name": "lake", "project_name": "local-lake" });
        plan(uc_on_neon(), None, Some(Json(context)), Some(&state)).unwrap();
    }

    #[test]
    fn a_release_that_can_t_be_fetched_is_the_editor_s_error() {
        let (_dir, state) = temp_state();
        let state = state.with_releases(crate::release::tests::offline_releases());
        let err = plan(uc_on_neon(), None, None, Some(&state)).unwrap_err();
        let PlanError::Release { message } = &err else {
            panic!("{err:?}");
        };
        assert!(message.contains("Configure → Neon"), "{message}");
        // A local environment needs no release.
        plan(default_selection(), None, None, Some(&state)).unwrap();
    }

    #[test]
    fn bundles_carry_files() {
        let bundle = bundle(default_selection(), None, BTreeMap::new(), None, None)
            .unwrap()
            .0;
        assert!(
            bundle["files"].as_array().is_some_and(|f| !f.is_empty()),
            "{bundle:#}"
        );
    }
}
