//! The app's own commands: what no Host operation is. Agent sessions on an instance's
//! Omnigent, the work graph's agents, the query engine, the app's settings, the current
//! environment and the service UIs' windows and embeds, the service proxy, and the shell
//! (the folder picker, links, the smoke run). The host's operations are
//! [`crate::host_api`]'s.

pub mod agent;
pub mod instances;
pub mod query;
pub mod services;
pub mod shell;
pub mod workgraph_agents;
