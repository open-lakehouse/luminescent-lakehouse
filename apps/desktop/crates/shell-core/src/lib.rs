//! The desktop shell's logic, kept free of Tauri so it builds and tests with plain
//! `cargo test`. `src-tauri` is a thin layer of commands and events over it.
//!
//! - [`agent`]: agent sessions on an instance's Omnigent, folded into chat messages.
//! - [`state`]: trestle's shared state store, as the environment editor sees it.
//! - [`instances`]: running environments, on `olai-stack-host`'s runner, as `trestle up` /
//!   `down` run them.
//! - [`neon`]: a Neon branch's functions as the current environment.
//! - [`planner`]: the editor's planner, on the native `olai-stack-topology`.
//! - [`query`]: what the query engine and the UI exchange, and where it finds Unity Catalog.
//! - [`toolchain`], [`databricks`], [`token_endpoint`]: `olai-stack-host`'s doctor (Docker,
//!   Compose, the daemon, the Neon and Databricks CLIs, `kubectl`, `helm`, `kind`, `PATH`),
//!   the Databricks CLI's profiles and the tokens it mints, and those tokens for an
//!   instance's containers as the Databricks SDK's metadata service.
//! - [`secrets`]: `olai-stack-host`'s minted secrets and keyrings, which a start makes per
//!   environment in the keychain.
//! - [`models`]: an environment's Models choice (provider keys, a Databricks profile, the
//!   Neon AI Gateway of its branch), `olai-stack-host`'s, answering with the app's revisions.
//! - [`gateway`]: a branch's Neon AI Gateway: its plan, region and credit problems, its models.
//! - [`factory`]: the reference factory, an in-process service.
//! - [`services`]: `olai-stack-host`'s service directory and the proxy behind the UI's
//!   `fetch`: the keys the views address services by (an API, else a module id), the current
//!   environment's services, and the app's variables that bind them by hand.
//! - [`settings`]: the app's own settings (quit policy, switch mode).
//! - [`vars`]: the variable editors' writes (workspace, environment, draft, this machine's,
//!   an instance's), and an instance's effective environment as the view shows it.

pub mod agent;
pub mod external;
pub mod factory;
pub mod gateway;
pub mod instances;
mod json;
pub mod models;
pub mod neon;
pub mod planner;
pub mod query;
pub mod release;
pub mod services;
pub mod settings;
pub mod state;
pub mod vars;
pub mod workgraph_agents;

pub use json::Json;
pub use olai_stack_host::run::secrets;
pub use olai_stack_host::{databricks, token_endpoint, toolchain};
