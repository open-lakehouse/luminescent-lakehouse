//! The factory's one way to Omnigent: the [`OmnigentDriver`] trait.
//!
//! The reconciler starts and follows sessions only through this trait, so its
//! tests run on [`fake::FakeDriver`] and production on
//! [`omnigent::OmnigentAdapter`] (feature `omnigent`), over
//! `omnigent-client`.
//!
//! What the trait models, from Omnigent 0.22:
//!
//! - **Create-or-find.** Omnigent has no idempotency key on create, so every
//!   session carries the `factory.*` labels ([`SessionLabels`]), and
//!   [`OmnigentDriver::create_or_find`] looks one up by its run and step
//!   before creating. A crash between the create and the record then can't
//!   start a second session. The lookup pages through the caller's sessions,
//!   since the server has no label filter.
//! - **The prompt goes with the create** (as the session's initial item), so
//!   a found session never needs it sent again.
//! - **The stream.** A turn starts with `response.in_progress`. The stream
//!   never ends and has no replay, so a step is done when the session's
//!   status is `idle` after its turn started, and after a restart (or a
//!   dropped connection) the state comes from [`OmnigentDriver::snapshot`],
//!   which counts the turns so far ([`SessionSnapshot::turns`]).
//! - **PRs** aren't on the stream or the snapshot. They come from
//!   [`OmnigentDriver::pull_requests`]; the adapter adds a
//!   [`DriverEvent::PullRequests`] whenever a turn ends.
//! - **Agents** resolve by name, the user's own agents (`scope=user`) first.
//! - **Hosts** say which harnesses they're configured for, which gates
//!   placement ([`HostInfo::check_harness`]).
//! - **Slice keys.** A sharded Omnigent (hosted Omnigent on Databricks)
//!   routes a connected host's traffic to the replica its tunnel is on, by
//!   the header [`SLICE_KEY_HEADER`]`: <host_id>`. Without it, a call for a
//!   session on that host is answered "host is on another replica". A driver
//!   keeps which host each session is on in [`SliceKeys`]: from the create's
//!   [`Target`], from a found session, or, for a session it hasn't seen
//!   (after a restart), from the session's record on the server.

use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde_json::{Map, Value};

use crate::{Error, Result};

#[cfg(any(test, feature = "testing"))]
pub mod fake;
#[cfg(feature = "omnigent")]
pub mod omnigent;

/// The label keys the factory stamps on every session.
pub mod label {
    pub const GRAPH: &str = "factory.graph";
    pub const NODE: &str = "factory.node";
    pub const RUN: &str = "factory.run";
    pub const STEP: &str = "factory.step";
    pub const REVISION: &str = "factory.revision";
}

/// Where a session belongs in the factory: its labels.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionLabels {
    pub graph: String,
    pub node: String,
    pub run: String,
    pub step: u32,
    pub revision: String,
}

impl SessionLabels {
    /// Every label, as stamped on the session.
    pub fn all(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            (label::GRAPH.to_owned(), self.graph.clone()),
            (label::NODE.to_owned(), self.node.clone()),
            (label::RUN.to_owned(), self.run.clone()),
            (label::STEP.to_owned(), self.step.to_string()),
            (label::REVISION.to_owned(), self.revision.clone()),
        ])
    }

    /// The labels that identify the session: its run and step. A step has
    /// one session, whichever revision it was started against.
    pub fn identity(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            (label::RUN.to_owned(), self.run.clone()),
            (label::STEP.to_owned(), self.step.to_string()),
        ])
    }
}

/// An agent, resolved from its spec name at dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRef {
    /// The server's id for it (`ag_…`).
    pub id: String,
    pub name: String,
    pub version: String,
    /// The spec's harness, when it names one.
    pub harness: Option<String>,
}

/// Whether a host can run a harness, from its `configured_harnesses`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessState {
    Ready,
    /// Configured off.
    Disabled,
    /// Not usable, and why (`needs-auth`, `binary-missing`).
    Unavailable(String),
}

/// A registered host, as placement sees it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostInfo {
    pub id: String,
    pub name: String,
    pub online: bool,
    /// Set for a managed sandbox provider's host.
    pub sandbox_provider: Option<String>,
    pub harnesses: BTreeMap<String, HarnessState>,
}

impl HostInfo {
    /// Whether the host matches a registry placement's `host`, by id or
    /// name.
    pub fn is(&self, host: &str) -> bool {
        self.id == host || self.name == host
    }

    /// Whether a session on `harness` can run here; the reason if not.
    pub fn check_harness(&self, harness: &str) -> std::result::Result<(), String> {
        if !self.online {
            return Err(format!("host {} is offline", self.name_or_id()));
        }
        match self.harnesses.get(harness) {
            Some(HarnessState::Ready) => Ok(()),
            Some(HarnessState::Disabled) => Err(format!(
                "host {} has harness {harness} turned off",
                self.name_or_id()
            )),
            Some(HarnessState::Unavailable(why)) => Err(format!(
                "host {} can't run harness {harness}: {why}",
                self.name_or_id()
            )),
            None => Err(format!(
                "host {} isn't configured for harness {harness}",
                self.name_or_id()
            )),
        }
    }

    fn name_or_id(&self) -> &str {
        if self.name.is_empty() {
            &self.id
        } else {
            &self.name
        }
    }
}

/// Where a session runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A registered host (`host_type: external`), in an absolute workspace.
    Host { host_id: String, workspace: String },
    /// A managed sandbox. `workspace` is a git URL, optionally `#branch`.
    Managed {
        provider: String,
        sandbox_profile: String,
        workspace: String,
    },
}

impl Target {
    /// The host the session is created on, when it's a connected one: its
    /// calls carry this as their slice key. A managed sandbox's host isn't
    /// known until the server provisions it.
    pub fn host_id(&self) -> Option<&str> {
        match self {
            Self::Host { host_id, .. } => Some(host_id),
            Self::Managed { .. } => None,
        }
    }
}

/// What [`SliceKeys`] holds for a session it never keys; no host id is empty.
const UNKEYED: &str = "";

/// The header that routes a call to the replica of a connected host, in a
/// sharded Omnigent; its value is the host's id.
pub const SLICE_KEY_HEADER: &str = "X-Databricks-Omnigent-Slice-Key";

/// Which host each session is on, for its calls' slice key
/// ([`SLICE_KEY_HEADER`]). `None` for a session on no connected host, which
/// any replica serves.
#[derive(Debug, Default)]
pub struct SliceKeys {
    by_session: std::sync::Mutex<std::collections::HashMap<String, Option<String>>>,
}

impl SliceKeys {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that `session` is on `host` (or on none). A session
    /// [`unkey`](Self::unkey)ed stays on none.
    pub fn record(&self, session: &str, host: Option<&str>) {
        let host = host.filter(|h| !h.is_empty()).map(str::to_owned);
        let mut by_session = self.lock();
        if by_session
            .get(session)
            .is_some_and(|k| k.as_deref() == Some(UNKEYED))
        {
            return;
        }
        by_session.insert(session.to_owned(), host);
    }

    /// Never send a slice key for `session`: a managed sandbox's session, or
    /// one whose server answered `wrong_replica` to its key. Its record keeps
    /// a host id, but hosted Omnigent routes such a session by itself.
    pub fn unkey(&self, session: &str) {
        self.lock()
            .insert(session.to_owned(), Some(UNKEYED.to_owned()));
    }

    /// The slice key of `session`: `Some(None)` for a session on no connected
    /// host, `None` for one this process hasn't seen.
    pub fn get(&self, session: &str) -> Option<Option<String>> {
        let key = self.lock().get(session).cloned()?;
        Some(key.filter(|k| k != UNKEYED))
    }

    /// Forget every session (what a restart does).
    pub fn clear(&self) {
        self.lock().clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, Option<String>>> {
        self.by_session.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Everything a session is created with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRequest {
    pub agent_id: String,
    pub title: String,
    pub labels: SessionLabels,
    pub target: Target,
    /// A new branch for the session's worktree, and what it branches from.
    pub branch: Option<String>,
    pub base_branch: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    /// The server's MCP registry services the session may call, by id: an
    /// environment's egress routes, so the session holds no credential.
    pub mcp_registry_services: Vec<String>,
    /// Environment variables for the session (its environment's and
    /// profile's `env`). Only a driver that
    /// [`supports_session_env`](OmnigentDriver::supports_session_env) takes
    /// them.
    pub env: BTreeMap<String, String>,
    /// The first user message, sent with the create.
    pub prompt: String,
}

/// A session's status.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SessionStatus {
    #[default]
    Launching,
    Running,
    /// Waiting on a person (an elicitation) or a client tool.
    Waiting,
    Idle,
    Failed,
    Other(String),
}

impl SessionStatus {
    pub fn parse(status: &str) -> Self {
        match status {
            "launching" | "" => Self::Launching,
            "running" => Self::Running,
            "waiting" => Self::Waiting,
            "idle" => Self::Idle,
            "failed" => Self::Failed,
            other => Self::Other(other.to_owned()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Launching => "launching",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Idle => "idle",
            Self::Failed => "failed",
            Self::Other(s) => s,
        }
    }
}

/// A pending question from a session to a person.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ask {
    pub elicitation_id: String,
    pub message: String,
    /// What it gates: `AskUserQuestion` for Claude's questions, otherwise
    /// the policy asking, when known.
    pub tool: String,
    /// The descendant that asked, when the ask is listed on an ancestor's
    /// snapshot; `None` for the session's own. It's resolved there.
    pub target: Option<String>,
    /// `url` (an approval) or `form`.
    pub mode: String,
    /// A form's JSON Schema.
    pub requested_schema: Option<Map<String, Value>>,
    /// `AskUserQuestion`'s questions.
    pub questions: Vec<AskQuestion>,
    /// What is asked about (a tool call's arguments).
    pub content_preview: String,
    pub policy_name: String,
    /// The policy-engine phase (`tool_call`, `pre_tool_use`).
    pub phase: String,
}

/// One of `AskUserQuestion`'s questions.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AskQuestion {
    pub question: String,
    pub header: String,
    pub multi_select: bool,
    /// (label, description).
    pub options: Vec<(String, String)>,
}

impl Ask {
    /// The session it's resolved on, given the session it was listed on.
    pub fn target_or<'a>(&'a self, holder: &'a str) -> &'a str {
        self.target.as_deref().unwrap_or(holder)
    }
}

/// A session's state, from a snapshot.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionSnapshot {
    pub id: String,
    pub status: SessionStatus,
    pub labels: BTreeMap<String, String>,
    pub cost_usd: f64,
    /// Why the last task failed (`code`, `message`, …); empty otherwise.
    pub last_error: BTreeMap<String, String>,
    pub harness: Option<String>,
    pub branch: Option<String>,
    pub asks: Vec<Ask>,
    /// How many turns have started: a fresh session is idle before its
    /// first, which isn't "done", and a follow-up message is done only once
    /// the turn it started has ended.
    pub turns: u32,
    /// Whether a runner serves the session. False once it's stopped, until the
    /// next message starts one.
    pub runner_online: bool,
    /// The connected host the session runs on; `None` for a managed
    /// sandbox's session before it's provisioned.
    pub host_id: Option<String>,
    /// Whether that host is connected. A sleeping or disconnected host takes
    /// its runners with it, and nobody stopped them.
    pub host_online: bool,
    pub archived: bool,
    /// Its user messages, oldest first: the initial input, the factory's
    /// follow-ups, a person's, and the `[System: …]` notices.
    pub items: Vec<SessionItem>,
    /// Whether its last turn was cancelled (an interrupt, a declined ask)
    /// and no turn has started since.
    pub last_turn_cancelled: bool,
    /// Its tool calls that failed because its MCP client lost the server
    /// ([`dead_mcp`]), oldest first.
    pub mcp_failures: Vec<McpFailure>,
}

/// A tool call that failed because the session's MCP client has no
/// connection to the server any more.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct McpFailure {
    pub call_id: String,
    /// The tool as the agent called it, e.g. `workgraph__item_read`.
    pub tool: String,
    /// The MCP server, e.g. `workgraph`.
    pub server: String,
    pub output: String,
    /// Epoch seconds.
    pub created_at: i64,
}

/// What Omnigent's MCP client raises once its connection's lifecycle task
/// has failed: it never reconnects, so every later call fails the same way
/// (`omnigent/tools/mcp.py`, #410).
pub const MCP_NO_SESSION: &str = "has no live session";

/// What the runner tells the agent instead of a tool call's own error,
/// which it logs (`runner/app_support.py`).
pub const RUNNER_MASKED: &str = "Request failed on the runner";

/// The MCP server whose client is dead, if a tool call to `tool` with
/// `output` reads as one: the client's own error, which names it, or the
/// runner's masked one on an MCP tool (`<server>__<tool>`, or Claude Code's
/// `mcp__<server>__<tool>`). The masked error also hides a call's own
/// failures (a bad argument), so a caller caps what it does about one.
pub fn dead_mcp(tool: &str, output: &str) -> Option<String> {
    let named = || {
        let at = output.find("MCP server '")? + "MCP server '".len();
        let len = output[at..].find('\'')?;
        Some(output[at..at + len].to_owned())
    };
    let prefix = || {
        let name = tool.strip_prefix("mcp__").unwrap_or(tool);
        let (server, rest) = name.split_once("__")?;
        (!server.is_empty() && !rest.is_empty()).then(|| server.to_owned())
    };
    if output.contains(MCP_NO_SESSION) {
        named().or_else(prefix)
    } else if output.contains(RUNNER_MASKED) {
        prefix()
    } else {
        None
    }
}

/// A user message in a session's history.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionItem {
    pub id: String,
    /// The principal it was sent as; empty on a server without accounts.
    pub created_by: String,
    /// Sent as a user's message, which a `[System: interrupted]` notice
    /// isn't.
    pub user_authored: bool,
    pub text: String,
    /// Epoch seconds.
    pub created_at: i64,
}

/// The text an interrupt adds to the history.
pub const INTERRUPTED: &str = "[System: interrupted]";

impl SessionSnapshot {
    /// Who sent the session's initial input: the factory's own identity.
    pub fn initial_author(&self) -> &str {
        self.items.first().map_or("", |i| i.created_by.as_str())
    }
}

/// A sub-agent's session under a step's session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChildSession {
    pub id: String,
    /// The session it was spawned from: the step's or another child's.
    pub parent: String,
    /// The sub-agent's name, e.g. `explore`.
    pub name: String,
    pub status: SessionStatus,
}

/// The `last_task_error` codes a harness reports when the model provider
/// refused its credential: Claude Code's (`claude_sdk_auth_failed`, a 403
/// from the gateway), and Codex's, for a token command that gave it none
/// or a login that expired. On a laptop the credential is renewed by the
/// host, and isn't while it sleeps, so these mean "wait for the host", not
/// "the session failed".
pub const CREDENTIAL_FAILURES: &[&str] = &[
    "claude_sdk_auth_failed",
    "codex_provider_auth_failed",
    "codex_reauth_required",
];

/// `HostOutage.cause` for a turn that failed on the model's credential.
pub const OUTAGE_CREDENTIAL: &str = "credential";

impl SessionSnapshot {
    /// Whether the session's last turn failed on the model provider's
    /// credential ([`CREDENTIAL_FAILURES`]).
    pub fn credential_failed(&self) -> bool {
        self.status == SessionStatus::Failed
            && self
                .last_error
                .get("code")
                .is_some_and(|c| CREDENTIAL_FAILURES.contains(&c.as_str()))
    }

    /// The last error as one line, empty when there's none.
    pub fn error_text(&self) -> String {
        match (self.last_error.get("code"), self.last_error.get("message")) {
            (Some(c), Some(m)) => format!("{c}: {m}"),
            (None, Some(m)) => m.clone(),
            (Some(c), None) => c.clone(),
            (None, None) => self
                .last_error
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", "),
        }
    }
}

/// A PR Omnigent detected for a session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DetectedPr {
    pub url: String,
    /// `owner/name`.
    pub repo: String,
    pub number: u32,
    pub title: String,
    /// `open`, `merged` or `closed`.
    pub state: String,
    pub draft: bool,
    /// `created`, `worked_on`, `attached` or `inferred`.
    pub relationship: String,
}

/// A session's PRs, and whether Omnigent has synced them from the forge. An
/// empty unsynced list means "not known yet", not "none".
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DetectedPrs {
    pub prs: Vec<DetectedPr>,
    pub synced: bool,
}

/// What happens in a session, as the reconciler follows it.
#[derive(Debug, Clone, PartialEq)]
pub enum DriverEvent {
    /// A turn started (`response.in_progress`).
    TurnStarted,
    Status(SessionStatus),
    /// The turn ended in an error (`response.failed`).
    TurnFailed(String),
    Ask(Box<Ask>),
    /// An ask left the pending list (`response.elicitation_resolved`):
    /// `answered` when someone answered it, false when Omnigent withdrew it
    /// unanswered (`reason: unanswered`), as a runner reconnect does before
    /// it raises the same call's ask again under a new id.
    AskResolved {
        elicitation_id: String,
        answered: bool,
    },
    PullRequests(DetectedPrs),
    /// Someone interrupted the session (`session.interrupted`); no actor.
    Interrupted,
    /// The turn was cancelled (`response.cancelled`): by an interrupt, or
    /// a declined ask.
    TurnCancelled,
    /// The connection dropped. Reconnect, and resync from a snapshot.
    Disconnected,
}

/// How an [`Ask`] is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskAction {
    Accept,
    Decline,
    Cancel,
}

/// The status codes Omnigent answers a create with that might go away by
/// themselves: a token to refresh, a slow or conflicting request, a limit.
const TRANSIENT: [u16; 6] = [401, 404, 408, 409, 425, 429];

/// Whether Omnigent refused a session create for good: a 4xx other than
/// the transient ones (and the `wrong_replica` code, which another replica
/// answers). Retrying the create can't succeed, so the run stalls once with
/// Omnigent's message ([`Error::FailedPrecondition`]) instead of retrying it
/// on every pass.
pub fn create_refused(status: u16, code: Option<&str>, message: &str) -> Option<Error> {
    let permanent = (400..500).contains(&status)
        && !TRANSIENT.contains(&status)
        && code != Some("wrong_replica");
    permanent.then(|| Error::precondition(format!("Omnigent refused the session: {message}")))
}

/// The created or found session.
#[derive(Debug, Clone, PartialEq)]
pub struct Created {
    pub session: SessionSnapshot,
    /// False when a session with the request's run and step already
    /// existed.
    pub created: bool,
}

/// The start of the error a server without Omnigent's workspace API extra
/// answers [`OmnigentDriver::worktree_state`] with (HTTP 501).
pub const WORKSPACE_API_MISSING: &str =
    "the Omnigent server answered 501 to the workspace API: it needs omnigent[workspace-api]";

/// A session's worktree as its host reads it: whether removing it, with its
/// branch, can lose work ([`OmnigentDriver::worktree_state`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorktreeState {
    /// HEAD's commit.
    pub head: String,
    /// The uncommitted changes: tracked files changed, and untracked files
    /// Git doesn't ignore.
    pub changed: u32,
    /// The commits HEAD has that the base it was read against doesn't.
    pub unpushed: u32,
}

impl WorktreeState {
    /// Whether everything in it is on the base: nothing uncommitted, and no
    /// commit of its own.
    pub fn clean_on_base(&self) -> bool {
        self.changed == 0 && self.unpushed == 0
    }
}

/// The factory's view of Omnigent.
#[async_trait]
pub trait OmnigentDriver: Send + Sync + 'static {
    /// Whether a session's create carries its [`SessionRequest::env`].
    /// Omnigent has no field for it yet (#398), so by default it doesn't,
    /// and a request with env is refused rather than started without it.
    fn supports_session_env(&self) -> bool {
        false
    }
    /// The agent named `name`: the user's own first, then the server's.
    async fn resolve_agent(&self, name: &str) -> Result<AgentRef>;
    async fn hosts(&self) -> Result<Vec<HostInfo>>;
    /// The session of the request's run and step, created if there's none.
    async fn create_or_find(&self, request: &SessionRequest) -> Result<Created>;
    async fn snapshot(&self, session: &str) -> Result<SessionSnapshot>;
    async fn pull_requests(&self, session: &str) -> Result<DetectedPrs>;
    /// A user message: starts a turn, or queues behind the running one.
    async fn send(&self, session: &str, text: &str) -> Result<()>;
    async fn interrupt(&self, session: &str) -> Result<()>;
    /// End the session's runner and keep its transcript; the next message
    /// starts a new one. A child runs in its parent's runner, so stopping a
    /// child changes nothing.
    async fn stop(&self, session: &str) -> Result<()>;
    /// Archive the session, keeping its worktree and branch. An archived
    /// child drops out of [`Self::children`].
    async fn archive(&self, session: &str) -> Result<()>;
    /// Delete the session, its sub-agents' sessions with it, history and
    /// all. With `delete_branch`, Omnigent also removes the worktree it
    /// created for the session and deletes its branch. It skips both while
    /// another session (an archived one too, such as a sub-agent's) works in
    /// the directory, and once the worktree is on another branch than the
    /// session's. An offline host fails the delete and keeps the session.
    async fn delete(&self, session: &str, delete_branch: bool) -> Result<()>;
    /// The session's worktree against `base`, a commit or a ref the host
    /// has (the PR's head, `origin/<branch>`), read on its host with no
    /// runner. `None` when it can't be told: the server doesn't serve
    /// Omnigent's workspace API, the host doesn't have `base`, or a driver
    /// that can't read worktrees (the default). A server that lacks the
    /// API's extra fails with [`Error::FailedPrecondition`], naming it
    /// ([`WORKSPACE_API_MISSING`]). A deletion goes ahead on
    /// [`WorktreeState::clean_on_base`] only.
    async fn worktree_state(&self, session: &str, base: &str) -> Result<Option<WorktreeState>> {
        let _ = (session, base);
        Ok(None)
    }
    /// The session's unarchived descendants, parents before their children.
    async fn children(&self, session: &str) -> Result<Vec<ChildSession>>;
    async fn resolve_ask(
        &self,
        session: &str,
        elicitation_id: &str,
        action: AskAction,
        content: Option<Map<String, Value>>,
    ) -> Result<()>;
    /// The session's events from now on. Ends after
    /// [`DriverEvent::Disconnected`].
    async fn events(&self, session: &str) -> Result<BoxStream<'static, DriverEvent>>;
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_lasting_4xx_refuses_a_create() {
        use super::create_refused;
        assert!(create_refused(422, None, "no workspace").is_some());
        assert!(create_refused(400, None, "bad").is_some());
        assert!(create_refused(403, None, "forbidden").is_some());
        for transient in [401, 404, 408, 409, 425, 429, 500, 503] {
            assert!(create_refused(transient, None, "").is_none(), "{transient}");
        }
        assert!(create_refused(400, Some("wrong_replica"), "").is_none());
        let Some(crate::Error::FailedPrecondition(m)) = create_refused(422, None, "HTTP 422: x")
        else {
            panic!()
        };
        assert_eq!(m, "Omnigent refused the session: HTTP 422: x");
    }

    use super::*;

    #[test]
    fn labels_identify_by_run_and_step() {
        let labels = SessionLabels {
            graph: "g".into(),
            node: "n".into(),
            run: "r".into(),
            step: 2,
            revision: "h".into(),
        };
        assert_eq!(labels.all().len(), 5);
        assert_eq!(labels.all()[label::STEP], "2");
        assert_eq!(
            labels.identity().keys().collect::<Vec<_>>(),
            [label::RUN, label::STEP]
        );
    }

    #[test]
    fn harnesses_gate_a_host() {
        let host = HostInfo {
            id: "h1".into(),
            name: "local".into(),
            online: true,
            sandbox_provider: None,
            harnesses: BTreeMap::from([
                ("claude-sdk".into(), HarnessState::Ready),
                (
                    "codex".into(),
                    HarnessState::Unavailable("needs-auth".into()),
                ),
                ("pi".into(), HarnessState::Disabled),
            ]),
        };
        assert!(host.is("local") && host.is("h1"));
        host.check_harness("claude-sdk").unwrap();
        assert!(
            host.check_harness("codex")
                .unwrap_err()
                .contains("needs-auth")
        );
        assert!(host.check_harness("pi").unwrap_err().contains("turned off"));
        assert!(
            host.check_harness("x")
                .unwrap_err()
                .contains("isn't configured")
        );
        let offline = HostInfo {
            online: false,
            ..host
        };
        assert!(
            offline
                .check_harness("claude-sdk")
                .unwrap_err()
                .contains("offline")
        );
    }

    #[test]
    fn slice_keys_come_from_connected_hosts_only() {
        let host = Target::Host {
            host_id: "h1".into(),
            workspace: "/w".into(),
        };
        let managed = Target::Managed {
            provider: "p".into(),
            sandbox_profile: String::new(),
            workspace: "https://github.com/o/r".into(),
        };
        assert_eq!(host.host_id(), Some("h1"));
        assert_eq!(managed.host_id(), None);

        let keys = SliceKeys::new();
        assert_eq!(keys.get("s1"), None, "unknown");
        keys.record("s1", host.host_id());
        keys.record("s2", managed.host_id());
        keys.record("s3", Some(""));
        assert_eq!(keys.get("s1"), Some(Some("h1".into())));
        assert_eq!(keys.get("s2"), Some(None));
        assert_eq!(keys.get("s3"), Some(None), "an empty host id is none");
        keys.clear();
        assert_eq!(keys.get("s1"), None);
    }

    #[test]
    fn statuses_round_trip() {
        for s in [
            "launching",
            "running",
            "waiting",
            "idle",
            "failed",
            "paused",
        ] {
            assert_eq!(SessionStatus::parse(s).as_str(), s);
        }
    }

    #[test]
    fn a_dead_mcp_reads_from_the_call() {
        let gone = "RuntimeError: MCP server 'workgraph' has no live session — call connect() \
                    before call_tool()";
        let masked =
            "Request failed on the runner; see the runner log for details: ~/.omnigent/logs/r.log";
        assert_eq!(
            dead_mcp("workgraph__item_read", gone).as_deref(),
            Some("workgraph")
        );
        assert_eq!(dead_mcp("anything", gone).as_deref(), Some("workgraph"));
        assert_eq!(
            dead_mcp("workgraph__propose", masked).as_deref(),
            Some("workgraph")
        );
        assert_eq!(
            dead_mcp("mcp__workgraph__annotate", masked).as_deref(),
            Some("workgraph")
        );
        assert_eq!(dead_mcp("bash", masked), None, "not an MCP tool");
        assert_eq!(dead_mcp("workgraph__item_read", "{\"ok\": true}"), None);
    }

    #[test]
    fn errors_read_as_one_line() {
        let snap = SessionSnapshot {
            last_error: BTreeMap::from([
                ("code".into(), "llm".into()),
                ("message".into(), "rate limited".into()),
            ]),
            ..Default::default()
        };
        assert_eq!(snap.error_text(), "llm: rate limited");
        assert_eq!(SessionSnapshot::default().error_text(), "");
    }
}
