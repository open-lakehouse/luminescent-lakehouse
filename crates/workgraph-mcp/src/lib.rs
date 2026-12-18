//! `workgraph-mcp`: the factory's MCP server for agents.
//!
//! Agents read and write the work graph through these tools only, never
//! through a tracker's CLI, so the factory stays the one place that checks
//! their writes. It serves the same [`Factory`](factory_core::Factory) as
//! `factory.v1`, over Streamable HTTP ([`http::router`], mounted by
//! factory-server at `/mcp`), or stdio with the `stdio` feature.
//!
//! - [`auth`]: who the caller is and what it may do ([`CallerAuth`]), as a
//!   [`Grant`]: who the caller is, what it works on, and its [`ToolPolicy`].
//!   Per-session bearer tokens ([`Tokens`]), or principals of the host's
//!   identity provider mapped to grants by configuration ([`Principals`];
//!   olai-auth's with the `olai-auth` feature).
//! - [`authz`]: asking a policy decision point what the caller may do
//!   ([`Decide`](authz::Decide)), with the grant map's actions as the
//!   fallback where there is none.
//! - [`policy`]: which tools a token may use. There are no built-in roles:
//!   the composition decides who may do what.
//! - [`tools`]: the built-in tools. Extensions add theirs as
//!   [`ToolSpec`](factory_core::tool::ToolSpec)s
//!   ([`Extension::mcp_tools`](factory_core::Extension::mcp_tools)).
//! - [`render`]: the results' text, compact markdown for hosts that show
//!   the model only text (a header, at most one Mermaid graph, a table).
//! - [`review`]: plan review as an MCP App (`ui://factory/plan`), with
//!   app-only approval.
//! - [`server`]: the MCP side: listing per grant and per client, MCP Apps
//!   gating, results without embedded resources.
//!
//! `docs/factory/workgraph-mcp.md` has the whole picture.

pub mod auth;
pub mod authz;
pub mod http;
mod payloads;
pub mod policy;
pub mod render;
pub mod review;
pub mod server;
#[cfg(feature = "stdio")]
pub mod stdio;
pub mod tools;

pub use auth::{CallerAuth, Grant, Principal, PrincipalAuth, Principals, Rejection, Tokens};
pub use policy::{Selector, ToolPolicy};
pub use server::{UI_EXTENSION, WorkgraphMcp};
