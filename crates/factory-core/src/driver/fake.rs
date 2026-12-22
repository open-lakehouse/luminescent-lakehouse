//! A deterministic [`OmnigentDriver`] for tests: sessions in memory, ids in
//! order (`sess-1`, `sess-2`, …), and every transition scripted by the test.
//!
//! ```
//! # use factory_core::driver::fake::FakeDriver;
//! let fake = FakeDriver::new();
//! // … the reconciler creates sess-1 …
//! # fake.seed_session("sess-1", Default::default());
//! fake.turn("sess-1");
//! fake.open_pr("sess-1", "https://github.com/o/r/pull/1");
//! fake.idle("sess-1");
//! ```
//!
//! Any agent name resolves (to `ag_<name>`, version `1`, unless
//! [`FakeDriver::with_agent`] says otherwise), and there's one online host,
//! `local`, configured for `claude-sdk` and `codex`, unless
//! [`FakeDriver::with_hosts`] replaces it.
//!
//! The fake keeps [`SliceKeys`] as the adapter does, and records the slice
//! key each session call would carry ([`FakeDriver::routed`]).
//!
//! A session created on a connected host with a branch gets a worktree on
//! that branch ([`FakeDriver::worktree`]), which deleting the session with
//! `delete_branch` removes as Omnigent does: not while another session of
//! its tree (an archived sub-agent too) is in it, and not once it's on
//! another branch ([`FakeDriver::switch_branch`]). An offline host refuses
//! the delete.
//!
//! [`FakeDriver::hold_polls`] makes session polls wait until the test lets
//! them go: a slow Omnigent, for interleaving another write with a pass.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use futures::stream::BoxStream;
use serde_json::{Map, Value};

use super::{
    AgentRef, Ask, AskAction, ChildSession, Created, DetectedPr, DetectedPrs, DriverEvent,
    HarnessState, HostInfo, INTERRUPTED, McpFailure, OmnigentDriver, SessionItem, SessionLabels,
    SessionRequest, SessionSnapshot, SessionStatus, SliceKeys, WorktreeState,
};
use crate::{Error, Result};

/// The principal the fake's factory acts as: the author of each session's
/// initial input, of the factory's messages, and of a parent's message to
/// its child.
pub const FACTORY: &str = "factory-app";

/// A call the driver received, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Create {
        session: String,
        request: Box<SessionRequest>,
    },
    Found {
        session: String,
    },
    /// A create answered with an error status (`refuse_creates`).
    Refused {
        status: u16,
    },
    Send {
        session: String,
        text: String,
    },
    Interrupt {
        session: String,
    },
    Resolve {
        session: String,
        elicitation_id: String,
        action: AskAction,
        content: Option<Map<String, Value>>,
    },
    Stop {
        session: String,
    },
    Archive {
        session: String,
    },
    Delete {
        session: String,
        delete_branch: bool,
    },
    /// A read of the session's worktree against `base`.
    WorktreeState {
        session: String,
        base: String,
    },
}

/// A session's worktree on its host, and its branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeWorktree {
    pub host: String,
    /// The branch Omnigent created for the session.
    pub branch: String,
    /// The branch the worktree has checked out: the session's, unless its
    /// agent switched.
    pub checked_out: String,
    /// Whether the directory is there.
    pub present: bool,
    /// Whether the branch is there.
    pub branch_present: bool,
    /// What its host tells of it, against any base: unknown (a server
    /// without the workspace API) until [`FakeDriver::worktree_is`] says.
    pub state: Option<WorktreeState>,
    /// What it tells against a given base instead
    /// ([`FakeDriver::worktree_against`]).
    pub against: BTreeMap<String, Option<WorktreeState>>,
}

/// A session call, with the slice key it carried ([`super::SLICE_KEY_HEADER`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routed {
    /// The trait method: `snapshot`, `pull_requests`, `send`, `interrupt`,
    /// `resolve_ask` or `events`.
    pub call: &'static str,
    pub session: String,
    pub slice_key: Option<String>,
}

/// A session the fake holds.
#[derive(Debug, Clone, Default)]
pub struct FakeSession {
    pub request: Option<SessionRequest>,
    pub snapshot: SessionSnapshot,
    pub prs: DetectedPrs,
    pub sent: Vec<String>,
    /// The session it was spawned from, for a sub-agent's session.
    pub parent: Option<String>,
    /// The sub-agent's name, for a sub-agent's session.
    pub name: String,
    /// A root's runner lost its tools: a turn was cancelled (a declined
    /// ask, an interrupt). Every turn a message starts fails at once, until
    /// a stop.
    pub broken: bool,
    /// The turns that started on a broken runner.
    pub dead_turns: u32,
    /// For a sub-agent's session: the status its parent's listing reports
    /// instead of its own ([`FakeDriver::list_as`]).
    pub listed: Option<SessionStatus>,
}

#[derive(Default)]
struct State {
    agents: BTreeMap<String, AgentRef>,
    hosts: Vec<HostInfo>,
    sessions: BTreeMap<String, FakeSession>,
    next: u32,
    next_child: u32,
    next_item: u32,
    /// The time new history items carry (epoch seconds); the wall clock
    /// when unset.
    now: Option<i64>,
    calls: Vec<Call>,
    routes: Vec<Routed>,
    watchers: BTreeMap<String, Vec<UnboundedSender<DriverEvent>>>,
    /// Fail the next create *after* the session exists: a crash between
    /// the create and its record.
    crash_after_create: bool,
    /// Answer every create with this status and message, until cleared.
    refuse_create: Option<(u16, String)>,
    /// Each session's worktree, by session; kept after the session goes.
    worktrees: BTreeMap<String, FakeWorktree>,
    /// Apply a stop only after the next message ([`FakeDriver::lazy_stops`]).
    lazy_stops: bool,
    /// The stops not applied yet, by session.
    pending_stops: BTreeSet<String>,
}

/// See the [module docs](self).
pub struct FakeDriver {
    state: Mutex<State>,
    slices: SliceKeys,
    gate: Mutex<Option<Arc<PollGate>>>,
}

/// Holds the fake's session polls ([`FakeDriver::hold_polls`]).
pub struct PollGate {
    entered: tokio::sync::Notify,
    open: tokio::sync::watch::Sender<bool>,
}

impl PollGate {
    /// Wait until a poll is held.
    pub async fn entered(&self) {
        self.entered.notified().await;
    }

    /// Let the held polls, and every later one, go.
    pub fn release(&self) {
        self.open.send_replace(true);
    }

    async fn pass(&self) {
        let mut open = self.open.subscribe();
        if *open.borrow() {
            return;
        }
        self.entered.notify_one();
        let _ = open.wait_for(|o| *o).await;
    }
}

impl Default for FakeDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDriver {
    pub fn new() -> Self {
        let local = HostInfo {
            id: "host-local".into(),
            name: "local".into(),
            online: true,
            sandbox_provider: None,
            harnesses: BTreeMap::from([
                ("claude-sdk".into(), HarnessState::Ready),
                ("codex".into(), HarnessState::Ready),
            ]),
        };
        Self {
            state: Mutex::new(State {
                hosts: vec![local],
                ..Default::default()
            }),
            slices: SliceKeys::new(),
            gate: Mutex::new(None),
        }
    }

    /// Hold every session poll (`snapshot`) from now on until the gate's
    /// [`release`](PollGate::release): a slow Omnigent.
    pub fn hold_polls(&self) -> Arc<PollGate> {
        let gate = Arc::new(PollGate {
            entered: tokio::sync::Notify::new(),
            open: tokio::sync::watch::channel(false).0,
        });
        *self.gate.lock().expect("fake driver gate") = Some(gate.clone());
        gate
    }

    fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.state.lock().expect("fake driver lock"))
    }

    /// Resolve `agent.name` to `agent`.
    #[must_use]
    pub fn with_agent(self, agent: AgentRef) -> Self {
        self.with(|s| s.agents.insert(agent.name.clone(), agent));
        self
    }

    /// Replace the hosts.
    #[must_use]
    pub fn with_hosts(self, hosts: Vec<HostInfo>) -> Self {
        self.with(|s| s.hosts = hosts);
        self
    }

    /// Apply each stop late, as Omnigent can: only after the next message
    /// to the session, whose turn starts and is then cancelled by it (#435).
    /// Until then the session runs on as it was.
    pub fn lazy_stops(&self) {
        self.with(|s| s.lazy_stops = true);
    }

    /// Make the next create fail after creating the session.
    pub fn crash_after_next_create(&self) {
        self.with(|s| s.crash_after_create = true);
    }

    /// Answer every create (not a find) with `status` and `message`, as
    /// Omnigent's API would, until cleared with `None`. A lasting 4xx maps
    /// to the error the real driver returns ([`super::create_refused`]);
    /// anything else is internal.
    pub fn refuse_creates(&self, answer: Option<(u16, &str)>) {
        self.with(|s| s.refuse_create = answer.map(|(c, m)| (c, m.to_owned())));
    }

    /// Add a session that exists already (a demo's, or one from before a
    /// restart).
    pub fn seed_session(&self, id: &str, labels: SessionLabels) {
        self.with(|s| {
            s.sessions.insert(
                id.into(),
                FakeSession {
                    snapshot: SessionSnapshot {
                        id: id.into(),
                        status: SessionStatus::Running,
                        labels: labels.all(),
                        turns: 1,
                        runner_online: true,
                        host_online: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            );
        });
    }

    /// Every session call so far, with its slice key.
    pub fn routed(&self) -> Vec<Routed> {
        self.with(|s| s.routes.clone())
    }

    /// Forget which host each session is on, as a restarted driver would:
    /// the next call for a session reads it from the session.
    pub fn forget_slice_keys(&self) {
        self.slices.clear();
    }

    /// The slice key a call for `session` carries: the one recorded, or the
    /// session's own host (the server's record of it), recorded now.
    fn route(&self, call: &'static str, session: &str) {
        let slice_key = match self.slices.get(session) {
            Some(key) => key,
            None => {
                let known = self.with(|s| {
                    s.sessions.get(session).map(|x| {
                        x.request
                            .as_ref()
                            .and_then(|r| r.target.host_id())
                            .map(str::to_owned)
                    })
                });
                if let Some(host) = &known {
                    self.slices.record(session, host.as_deref());
                }
                known.flatten()
            }
        };
        self.with(|s| {
            s.routes.push(Routed {
                call,
                session: session.into(),
                slice_key,
            })
        });
    }

    /// Every call so far.
    pub fn calls(&self) -> Vec<Call> {
        self.with(|s| s.calls.clone())
    }

    /// The sessions created so far (not found, not seeded).
    pub fn created(&self) -> Vec<SessionRequest> {
        self.calls()
            .into_iter()
            .filter_map(|c| match c {
                Call::Create { request, .. } => Some(*request),
                _ => None,
            })
            .collect()
    }

    pub fn session(&self, id: &str) -> Option<FakeSession> {
        self.with(|s| s.sessions.get(id).cloned())
    }

    /// The sessions whose labels include all of `labels`.
    pub fn sessions_with(&self, labels: &BTreeMap<String, String>) -> Vec<String> {
        self.with(|s| find(&s.sessions, labels))
    }

    fn emit(&self, id: &str, events: Vec<DriverEvent>) {
        self.with(|s| {
            if let Some(ws) = s.watchers.get_mut(id) {
                ws.retain(|w| events.iter().all(|e| w.unbounded_send(e.clone()).is_ok()));
            }
        });
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut FakeSession)) {
        self.with(|s| f(s.sessions.get_mut(id).expect("no such fake session")));
    }

    /// A turn starts: the session runs.
    pub fn turn(&self, id: &str) {
        self.update(id, |s| {
            s.snapshot.turns += 1;
            s.snapshot.status = SessionStatus::Running;
            s.snapshot.last_turn_cancelled = false;
        });
        self.emit(
            id,
            vec![
                DriverEvent::Status(SessionStatus::Running),
                DriverEvent::TurnStarted,
            ],
        );
    }

    /// Omnigent detects a PR the session opened (synced).
    pub fn open_pr(&self, id: &str, url: &str) {
        let (repo, number) = parse_pr_url(url);
        self.update(id, |s| {
            s.prs.synced = true;
            s.prs.prs.push(DetectedPr {
                url: url.into(),
                repo,
                number,
                state: "open".into(),
                relationship: "created".into(),
                ..Default::default()
            });
        });
    }

    /// Omnigent associates a PR with the session that it didn't open: one in
    /// `state` (`open`, `merged`, `closed`) with `relationship` (`inferred`,
    /// say, from its branch name).
    pub fn detect_pr(&self, id: &str, url: &str, state: &str, relationship: &str) {
        let (repo, number) = parse_pr_url(url);
        self.update(id, |s| {
            s.prs.synced = true;
            s.prs.prs.push(DetectedPr {
                url: url.into(),
                repo,
                number,
                state: state.into(),
                relationship: relationship.into(),
                ..Default::default()
            });
        });
    }

    /// The turn ends: the session is idle, and its PRs are sent along.
    pub fn idle(&self, id: &str) {
        let prs = self.with(|s| {
            let session = s.sessions.get_mut(id).expect("no such fake session");
            session.snapshot.status = SessionStatus::Idle;
            session.prs.synced = true;
            session.prs.clone()
        });
        self.emit(
            id,
            vec![
                DriverEvent::Status(SessionStatus::Idle),
                DriverEvent::PullRequests(prs),
            ],
        );
    }

    /// The session asks a person something.
    pub fn ask(&self, id: &str, elicitation_id: &str, message: &str) {
        self.ask_with(
            id,
            Ask {
                elicitation_id: elicitation_id.into(),
                message: message.into(),
                mode: "url".into(),
                ..Default::default()
            },
        );
    }

    /// A session asks `ask`. A sub-agent's ask is listed, with its
    /// `target`, only in its root's snapshot, which waits: neither stream
    /// carries it. The session's own ask is in its snapshot and on its
    /// stream.
    pub fn ask_with(&self, id: &str, mut ask: Ask) {
        let (root, child) = self.with(|s| {
            let root = root_of(&s.sessions, id);
            (root.clone(), root != id)
        });
        if child {
            ask.target = Some(id.into());
        }
        self.update(&root, |s| {
            s.snapshot.status = SessionStatus::Waiting;
            s.snapshot.asks.push(ask.clone());
        });
        if child {
            self.update(id, |s| s.snapshot.status = SessionStatus::Waiting);
        } else {
            self.emit(
                id,
                vec![
                    DriverEvent::Status(SessionStatus::Waiting),
                    DriverEvent::Ask(Box::new(ask)),
                ],
            );
        }
    }

    /// New history items carry `seconds` (epoch) from now on.
    pub fn at(&self, seconds: i64) {
        self.with(|s| s.now = Some(seconds));
    }

    /// A person (`who`) messages the session in Omnigent: a user-authored
    /// item, and a turn starts.
    pub fn message_from(&self, id: &str, who: &str, text: &str) {
        self.with(|s| s.push_item(id, who, true, text));
        self.turn(id);
    }

    /// `who` interrupts the session: the turn is cancelled, a
    /// `[System: interrupted]` notice (not user-authored) joins the
    /// history, and the runner, its root's, loses its tools.
    pub fn interrupt_by(&self, id: &str, who: &str) {
        self.with(|s| {
            let notice = format!(
                "{INTERRUPTED}\nThe user interrupted and abandoned their previous request."
            );
            s.push_item(id, who, false, &notice);
            let root = root_of(&s.sessions, id);
            let x = s.sessions.get_mut(id).expect("no such fake session");
            x.snapshot.status = SessionStatus::Idle;
            x.snapshot.last_turn_cancelled = true;
            s.sessions.get_mut(&root).expect("a root").broken = true;
        });
        self.emit(
            id,
            vec![
                DriverEvent::Interrupted,
                DriverEvent::TurnCancelled,
                DriverEvent::Status(SessionStatus::Idle),
            ],
        );
    }

    /// The session's runner goes away while it runs, without the factory
    /// stopping it and with nobody named: what a crashed runner looks like,
    /// or a stop Omnigent records no actor for. Its host stays online.
    pub fn runner_lost(&self, id: &str) {
        self.update(id, |x| x.snapshot.runner_online = false);
    }

    /// The host goes offline (a laptop sleeps): its sessions lose their
    /// runners, and their status stays what it was.
    pub fn host_offline(&self, host: &str) {
        self.set_host(host, false);
    }

    /// The host reconnects, and its sessions' runners with it.
    pub fn host_online(&self, host: &str) {
        self.set_host(host, true);
    }

    fn set_host(&self, host: &str, online: bool) {
        self.with(|s| {
            for h in s.hosts.iter_mut().filter(|h| h.id == host) {
                h.online = online;
            }
            for x in s.sessions.values_mut() {
                if x.snapshot.host_id.as_deref() == Some(host) {
                    x.snapshot.host_online = online;
                    x.snapshot.runner_online = online;
                }
            }
        });
    }

    /// Someone other than the factory archives the session.
    pub fn archive_by_person(&self, id: &str) {
        self.update(id, |x| x.snapshot.archived = true);
    }

    /// A person answers an ask in Omnigent's own UI: it leaves the
    /// pending list without the factory resolving it, and the session runs.
    pub fn answered_elsewhere(&self, holder: &str, elicitation_id: &str) {
        self.update(holder, |s| {
            s.snapshot
                .asks
                .retain(|a| a.elicitation_id != elicitation_id);
            s.snapshot.status = SessionStatus::Running;
        });
        self.emit(
            holder,
            vec![DriverEvent::AskResolved {
                elicitation_id: elicitation_id.into(),
                answered: true,
            }],
        );
    }

    /// Omnigent withdraws an ask unanswered (`reason: unanswered`), as a
    /// runner reconnect does: it leaves the pending list of its root
    /// (`holder`), and the root's stream says so.
    pub fn withdraw(&self, holder: &str, elicitation_id: &str) {
        self.update(holder, |s| {
            s.snapshot
                .asks
                .retain(|a| a.elicitation_id != elicitation_id);
        });
        self.emit(
            holder,
            vec![DriverEvent::AskResolved {
                elicitation_id: elicitation_id.into(),
                answered: false,
            }],
        );
    }

    /// A runner reconnect: Omnigent withdraws the ask `old` listed on
    /// `holder` and raises the same tool call's ask again as `new`, the
    /// same in everything but its id.
    pub fn reraise(&self, holder: &str, old: &str, new: &str) {
        let ask = self.with(|s| {
            s.sessions[holder]
                .snapshot
                .asks
                .iter()
                .find(|a| a.elicitation_id == old)
                .cloned()
                .expect("no such pending ask")
        });
        self.withdraw(holder, old);
        let asker = ask.target.clone().unwrap_or_else(|| holder.to_owned());
        self.ask_with(
            &asker,
            Ask {
                elicitation_id: new.into(),
                ..ask
            },
        );
    }

    /// Whether `holder` lists `elicitation_id` as pending.
    pub fn pending(&self, holder: &str, elicitation_id: &str) -> bool {
        self.with(|s| {
            s.sessions[holder]
                .snapshot
                .asks
                .iter()
                .any(|a| a.elicitation_id == elicitation_id)
        })
    }

    /// The session fails.
    pub fn fail(&self, id: &str, message: &str) {
        self.update(id, |s| {
            s.snapshot.status = SessionStatus::Failed;
            s.snapshot.last_error = BTreeMap::from([("message".into(), message.into())]);
        });
        self.emit(
            id,
            vec![
                DriverEvent::TurnFailed(message.into()),
                DriverEvent::Status(SessionStatus::Failed),
            ],
        );
    }

    /// The session fails with an error `code`, as Omnigent's
    /// `last_task_error` names it (`claude_sdk_auth_failed`, …).
    pub fn fail_with(&self, id: &str, code: &str, message: &str) {
        self.update(id, |s| {
            s.snapshot.status = SessionStatus::Failed;
            s.snapshot.last_error = BTreeMap::from([
                ("code".into(), code.into()),
                ("message".into(), message.into()),
            ]);
        });
        self.emit(
            id,
            vec![
                DriverEvent::TurnFailed(message.into()),
                DriverEvent::Status(SessionStatus::Failed),
            ],
        );
    }

    /// A tool call of the session's fails with `output`: Omnigent records
    /// the call and its output, and the snapshot lists it if it reads as a
    /// dead MCP client ([`super::dead_mcp`]).
    pub fn tool_failed(&self, id: &str, tool: &str, output: &str) {
        self.with(|s| {
            s.next_item += 1;
            let failure = super::dead_mcp(tool, output).map(|server| McpFailure {
                call_id: format!("call-{}", s.next_item),
                tool: tool.into(),
                server,
                output: output.into(),
                created_at: s.now.unwrap_or_else(|| chrono::Utc::now().timestamp()),
            });
            let x = s.sessions.get_mut(id).expect("no such fake session");
            x.snapshot.mcp_failures.extend(failure);
        });
    }

    /// The session's spend so far.
    pub fn cost(&self, id: &str, usd: f64) {
        self.update(id, |s| s.snapshot.cost_usd = usd);
    }

    /// Drop every stream of the session.
    pub fn disconnect(&self, id: &str) {
        self.emit(id, vec![DriverEvent::Disconnected]);
        self.with(|s| s.watchers.remove(id));
    }

    /// A sub-agent's session spawned from `parent` (a step's session or
    /// another child), running: `child-1`, `child-2`, … It runs in its
    /// root's runner, so stopping the root stops it.
    /// Make the listing of sub-agent `id` report `status` instead of its
    /// session's own, as Omnigent's can lag it (#434); `None` stops it.
    pub fn list_as(&self, id: &str, status: Option<SessionStatus>) {
        self.update(id, |s| s.listed = status);
    }

    pub fn spawn_child(&self, parent: &str, name: &str) -> String {
        self.with(|s| {
            assert!(s.sessions.contains_key(parent), "no such fake session");
            s.next_child += 1;
            let id = format!("child-{}", s.next_child);
            s.sessions.insert(
                id.clone(),
                FakeSession {
                    snapshot: SessionSnapshot {
                        id: id.clone(),
                        status: SessionStatus::Running,
                        turns: 1,
                        runner_online: true,
                        host_online: true,
                        ..Default::default()
                    },
                    parent: Some(parent.into()),
                    name: name.into(),
                    ..Default::default()
                },
            );
            s.push_item(&id, FACTORY, true, &format!("Do the {name} part."));
            id
        })
    }

    /// Forget a session, as if it was deleted on the server.
    pub fn remove(&self, id: &str) {
        self.disconnect(id);
        self.with(|s| s.sessions.remove(id));
    }

    /// The worktree Omnigent created for the session, if it made one.
    pub fn worktree(&self, id: &str) -> Option<FakeWorktree> {
        self.with(|s| s.worktrees.get(id).cloned())
    }

    /// The session's worktree reads as `changed` uncommitted files and
    /// `unpushed` commits past any base, at HEAD `head`.
    pub fn worktree_is(&self, id: &str, head: &str, changed: u32, unpushed: u32) {
        self.with(|s| {
            s.worktrees
                .get_mut(id)
                .expect("no worktree for the session")
                .state = Some(WorktreeState {
                head: head.into(),
                changed,
                unpushed,
            });
        });
    }

    /// Against `base`, the session's worktree reads as `state` (`None`: a
    /// base its host lacks), whatever [`worktree_is`](Self::worktree_is)
    /// says for the others.
    pub fn worktree_against(&self, id: &str, base: &str, state: Option<WorktreeState>) {
        self.with(|s| {
            s.worktrees
                .get_mut(id)
                .expect("no worktree for the session")
                .against
                .insert(base.into(), state);
        });
    }

    /// Omnigent forgets a host: it's no longer listed.
    pub fn forget_host(&self, host: &str) {
        self.with(|s| s.hosts.retain(|h| h.id != host));
    }

    /// The session's agent checks out `branch` in its worktree.
    pub fn switch_branch(&self, id: &str, branch: &str) {
        self.with(|s| {
            s.worktrees
                .get_mut(id)
                .expect("no worktree for the session")
                .checked_out = branch.into();
        });
    }
}

impl State {
    /// End `session`'s runner: it and its sub-agents go idle, their asks
    /// with them. A child has no runner of its own.
    fn apply_stop(&mut self, session: &str) {
        if self
            .sessions
            .get(session)
            .is_none_or(|x| x.parent.is_some())
        {
            return;
        }
        let mut ended = descendants(&self.sessions, session);
        ended.push(session.into());
        for id in ended {
            let x = self.sessions.get_mut(&id).expect("listed");
            if x.snapshot.status != SessionStatus::Failed {
                x.snapshot.status = SessionStatus::Idle;
            }
            x.snapshot.asks.clear();
        }
        let x = self.sessions.get_mut(session).expect("checked");
        x.snapshot.runner_online = false;
        x.broken = false;
    }

    fn host_online(&self, host: &str) -> bool {
        self.hosts.iter().any(|h| h.id == host && h.online)
    }

    /// Remove `id`'s worktree and its branch where Omnigent would: no other
    /// session of its tree is left, and the worktree is still there, on the
    /// session's branch. Otherwise nothing.
    fn remove_worktree(&mut self, id: &str) {
        let shared = !descendants(&self.sessions, id).is_empty();
        if let Some(w) = self.worktrees.get_mut(id)
            && !shared
            && w.present
            && w.checked_out == w.branch
        {
            w.present = false;
            w.branch_present = false;
        }
    }
}

impl FakeDriver {
    fn create_or_find_inner(&self, request: &SessionRequest) -> Result<Created> {
        self.with(|s| {
            if let Some(id) = find(&s.sessions, &request.labels.identity())
                .into_iter()
                .next()
            {
                s.calls.push(Call::Found {
                    session: id.clone(),
                });
                return Ok(Created {
                    session: s.sessions[&id].snapshot.clone(),
                    created: false,
                });
            }
            if let Some((status, message)) = &s.refuse_create {
                s.calls.push(Call::Refused { status: *status });
                let message = format!("HTTP {status}: {message}");
                return Err(super::create_refused(*status, None, &message)
                    .unwrap_or_else(|| Error::internal(format!("omnigent: {message}"))));
            }
            s.next += 1;
            let id = format!("sess-{}", s.next);
            let session = FakeSession {
                request: Some(request.clone()),
                snapshot: SessionSnapshot {
                    id: id.clone(),
                    status: SessionStatus::Launching,
                    labels: request.labels.all(),
                    harness: request.harness.clone(),
                    branch: request.branch.clone(),
                    runner_online: true,
                    host_id: request.target.host_id().map(str::to_owned),
                    host_online: true,
                    ..Default::default()
                },
                sent: vec![request.prompt.clone()],
                ..Default::default()
            };
            s.sessions.insert(id.clone(), session);
            if let (Some(host), Some(branch)) = (request.target.host_id(), &request.branch) {
                s.worktrees.insert(
                    id.clone(),
                    FakeWorktree {
                        host: host.into(),
                        branch: branch.clone(),
                        checked_out: branch.clone(),
                        present: true,
                        branch_present: true,
                        state: None,
                        against: BTreeMap::new(),
                    },
                );
            }
            s.push_item(&id, FACTORY, true, &request.prompt);
            let snapshot = s.sessions[&id].snapshot.clone();
            s.calls.push(Call::Create {
                session: id,
                request: Box::new(request.clone()),
            });
            if std::mem::take(&mut s.crash_after_create) {
                return Err(Error::internal("the fake crashed after the create"));
            }
            Ok(Created {
                session: snapshot,
                created: true,
            })
        })
    }
}

fn find(
    sessions: &BTreeMap<String, FakeSession>,
    labels: &BTreeMap<String, String>,
) -> Vec<String> {
    sessions
        .iter()
        .filter(|(_, s)| {
            labels
                .iter()
                .all(|(k, v)| s.snapshot.labels.get(k).is_some_and(|have| have == v))
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// `https://github.com/<owner>/<name>/pull/<n>` → (`owner/name`, n).
fn parse_pr_url(url: &str) -> (String, u32) {
    let parts: Vec<&str> = url.trim_end_matches('/').rsplit('/').collect();
    match parts.as_slice() {
        [n, "pull", name, owner, ..] => (format!("{owner}/{name}"), n.parse().unwrap_or(0)),
        _ => (String::new(), 0),
    }
}

impl State {
    /// Append a user message to `id`'s history.
    fn push_item(&mut self, id: &str, created_by: &str, user_authored: bool, text: &str) {
        self.next_item += 1;
        let item = SessionItem {
            id: format!("item-{}", self.next_item),
            created_by: created_by.into(),
            user_authored,
            text: text.into(),
            created_at: self.now.unwrap_or_else(|| chrono::Utc::now().timestamp()),
        };
        let x = self.sessions.get_mut(id).expect("no such fake session");
        x.snapshot.items.push(item);
    }
}

/// The root of `id`'s tree: the step's session whose runner it runs in.
fn root_of(sessions: &BTreeMap<String, FakeSession>, id: &str) -> String {
    let mut at = id.to_owned();
    while let Some(parent) = sessions.get(&at).and_then(|x| x.parent.clone()) {
        at = parent;
    }
    at
}

/// `id`'s descendants, parents before their children.
fn descendants(sessions: &BTreeMap<String, FakeSession>, id: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut queue = vec![id.to_owned()];
    while let Some(parent) = queue.pop() {
        for (child, x) in sessions {
            if x.parent.as_deref() == Some(parent.as_str()) {
                found.push(child.clone());
                queue.insert(0, child.clone());
            }
        }
    }
    found
}

fn not_found(id: &str) -> Error {
    Error::NotFound(format!("session {id}"))
}

#[async_trait]
impl OmnigentDriver for FakeDriver {
    fn supports_session_env(&self) -> bool {
        true
    }

    async fn resolve_agent(&self, name: &str) -> Result<AgentRef> {
        Ok(self.with(|s| {
            s.agents.get(name).cloned().unwrap_or_else(|| AgentRef {
                id: format!("ag_{name}"),
                name: name.into(),
                version: "1".into(),
                harness: None,
            })
        }))
    }

    async fn hosts(&self) -> Result<Vec<HostInfo>> {
        Ok(self.with(|s| s.hosts.clone()))
    }

    async fn create_or_find(&self, request: &SessionRequest) -> Result<Created> {
        let created = self.create_or_find_inner(request);
        if let Ok(c) = &created {
            let host = self.with(|s| {
                s.sessions
                    .get(&c.session.id)
                    .and_then(|x| x.request.as_ref())
                    .and_then(|r| r.target.host_id())
                    .map(str::to_owned)
            });
            self.slices.record(&c.session.id, host.as_deref());
        }
        created
    }

    async fn snapshot(&self, session: &str) -> Result<SessionSnapshot> {
        let gate = self.gate.lock().expect("fake driver gate").clone();
        if let Some(gate) = gate {
            gate.pass().await;
        }
        self.route("snapshot", session);
        self.with(|s| {
            s.sessions
                .get(session)
                .map(|x| x.snapshot.clone())
                .ok_or_else(|| not_found(session))
        })
    }

    async fn pull_requests(&self, session: &str) -> Result<DetectedPrs> {
        self.route("pull_requests", session);
        self.with(|s| {
            s.sessions
                .get(session)
                .map(|x| x.prs.clone())
                .ok_or_else(|| not_found(session))
        })
    }

    async fn send(&self, session: &str, text: &str) -> Result<()> {
        self.route("send", session);
        self.with(|s| {
            let x = s
                .sessions
                .get_mut(session)
                .ok_or_else(|| not_found(session))?;
            x.sent.push(text.into());
            // A message to a stopped session starts a new runner.
            x.snapshot.runner_online = true;
            s.push_item(session, FACTORY, true, text);
            s.calls.push(Call::Send {
                session: session.into(),
                text: text.into(),
            });
            let root = root_of(&s.sessions, session);
            // A stop applied late lands after the message has started its
            // turn, and cancels it; the message's new runner stays.
            if s.pending_stops.remove(session) {
                s.apply_stop(session);
                let x = s.sessions.get_mut(session).expect("checked");
                x.snapshot.turns += 1;
                x.snapshot.last_turn_cancelled = true;
                x.snapshot.runner_online = true;
                return Ok((false, true));
            }
            Ok((s.sessions[&root].broken, false))
        })
        .map(|(broken, cancelled)| {
            if cancelled {
                self.emit(
                    session,
                    vec![
                        DriverEvent::TurnStarted,
                        DriverEvent::TurnCancelled,
                        DriverEvent::Status(SessionStatus::Idle),
                    ],
                );
            }
            // A broken runner's turn fails at its first tool call: it
            // starts and ends at once, having done nothing.
            if broken {
                self.update(session, |x| {
                    x.snapshot.turns += 1;
                    x.dead_turns += 1;
                    x.snapshot.status = SessionStatus::Idle;
                });
                self.emit(
                    session,
                    vec![
                        DriverEvent::TurnStarted,
                        DriverEvent::Status(SessionStatus::Idle),
                    ],
                );
            }
        })
    }

    async fn interrupt(&self, session: &str) -> Result<()> {
        self.route("interrupt", session);
        self.with(|s| {
            s.sessions.get(session).ok_or_else(|| not_found(session))?;
            s.calls.push(Call::Interrupt {
                session: session.into(),
            });
            Ok(())
        })
    }

    async fn stop(&self, session: &str) -> Result<()> {
        self.route("stop", session);
        self.with(|s| {
            s.sessions.get(session).ok_or_else(|| not_found(session))?;
            s.calls.push(Call::Stop {
                session: session.into(),
            });
            if s.lazy_stops {
                s.pending_stops.insert(session.into());
            } else {
                s.apply_stop(session);
            }
            Ok(())
        })
    }

    async fn archive(&self, session: &str) -> Result<()> {
        self.route("archive", session);
        self.with(|s| {
            let x = s
                .sessions
                .get_mut(session)
                .ok_or_else(|| not_found(session))?;
            x.snapshot.archived = true;
            s.calls.push(Call::Archive {
                session: session.into(),
            });
            Ok(())
        })
    }

    async fn delete(&self, session: &str, delete_branch: bool) -> Result<()> {
        self.route("delete", session);
        let gone = self.with(|s| {
            s.sessions.get(session).ok_or_else(|| not_found(session))?;
            s.calls.push(Call::Delete {
                session: session.into(),
                delete_branch,
            });
            if delete_branch {
                let offline = s
                    .worktrees
                    .get(session)
                    .is_some_and(|w| w.present && !s.host_online(&w.host));
                if offline {
                    return Err(Error::internal(
                        "omnigent: HTTP 409: the session's host is offline; retry, or delete it \
                         without delete_branch",
                    ));
                }
                s.remove_worktree(session);
            }
            let mut gone = descendants(&s.sessions, session);
            gone.push(session.into());
            for id in &gone {
                s.sessions.remove(id);
            }
            Ok(gone)
        })?;
        for id in gone {
            self.disconnect(&id);
        }
        Ok(())
    }

    async fn worktree_state(&self, session: &str, base: &str) -> Result<Option<WorktreeState>> {
        self.route("worktree_state", session);
        self.with(|s| {
            s.sessions.get(session).ok_or_else(|| not_found(session))?;
            s.calls.push(Call::WorktreeState {
                session: session.into(),
                base: base.into(),
            });
            let Some(w) = s.worktrees.get(session).filter(|w| w.present) else {
                return Ok(None);
            };
            if !s.host_online(&w.host) {
                return Err(Error::internal(
                    "omnigent: HTTP 409: the session's host is offline",
                ));
            }
            Ok(w.against
                .get(base)
                .cloned()
                .unwrap_or_else(|| w.state.clone()))
        })
    }

    async fn children(&self, session: &str) -> Result<Vec<ChildSession>> {
        self.route("children", session);
        self.with(|s| {
            s.sessions.get(session).ok_or_else(|| not_found(session))?;
            Ok(descendants(&s.sessions, session)
                .into_iter()
                .filter_map(|id| {
                    let x = &s.sessions[&id];
                    (!x.snapshot.archived).then(|| ChildSession {
                        id: id.clone(),
                        parent: x.parent.clone().unwrap_or_default(),
                        name: x.name.clone(),
                        status: x
                            .listed
                            .clone()
                            .unwrap_or_else(|| x.snapshot.status.clone()),
                    })
                })
                .collect())
        })
    }

    async fn resolve_ask(
        &self,
        session: &str,
        elicitation_id: &str,
        action: AskAction,
        content: Option<Map<String, Value>>,
    ) -> Result<()> {
        self.route("resolve_ask", session);
        let root = self.with(|s| {
            s.sessions.get(session).ok_or_else(|| not_found(session))?;
            let root = root_of(&s.sessions, session);
            // The ask is listed on the root, with its target when a
            // sub-agent asked; resolving it on the root answers nothing.
            let x = s.sessions.get_mut(&root).expect("a root");
            let before = x.snapshot.asks.len();
            x.snapshot
                .asks
                .retain(|a| !(a.elicitation_id == elicitation_id && a.target_or(&root) == session));
            let found = x.snapshot.asks.len() < before;
            s.calls.push(Call::Resolve {
                session: session.into(),
                elicitation_id: elicitation_id.into(),
                action,
                content,
            });
            // Omnigent answers `202` for an id it doesn't have (a stale
            // one), and nothing happens.
            Ok::<_, Error>(found.then_some(root))
        })?;
        let Some(root) = root else {
            return Ok(());
        };
        // An accept or a cancel lets the turn go on. A decline cancels it,
        // and the runner, the root's, loses its tools.
        let declined = action == AskAction::Decline;
        let mut idle = Vec::new();
        self.with(|s| {
            for id in std::iter::once(root.clone()).chain(descendants(&s.sessions, &root)) {
                let x = s.sessions.get_mut(&id).expect("listed");
                if x.snapshot.status == SessionStatus::Waiting || (declined && id == root) {
                    x.snapshot.status = if declined {
                        SessionStatus::Idle
                    } else {
                        SessionStatus::Running
                    };
                    if declined {
                        idle.push(id.clone());
                    }
                }
            }
            if declined {
                let x = s.sessions.get_mut(&root).expect("a root");
                x.broken = true;
                x.snapshot.last_turn_cancelled = true;
            }
        });
        for id in idle {
            self.emit(
                &id,
                vec![
                    DriverEvent::TurnCancelled,
                    DriverEvent::Status(SessionStatus::Idle),
                ],
            );
        }
        Ok(())
    }

    async fn events(&self, session: &str) -> Result<BoxStream<'static, DriverEvent>> {
        self.route("events", session);
        let (tx, rx) = unbounded();
        self.with(|s| {
            s.sessions.get(session).ok_or_else(|| not_found(session))?;
            s.watchers.entry(session.into()).or_default().push(tx);
            Ok::<_, Error>(())
        })?;
        Ok(rx.boxed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::Target;

    fn request(run: &str, step: u32) -> SessionRequest {
        SessionRequest {
            agent_id: "ag_executor".into(),
            title: "t".into(),
            labels: SessionLabels {
                graph: "g".into(),
                node: "n".into(),
                run: run.into(),
                step,
                revision: "h".into(),
            },
            target: Target::Host {
                host_id: "host-local".into(),
                workspace: "/workspace".into(),
            },
            branch: None,
            base_branch: None,
            harness: None,
            model: None,
            reasoning_effort: None,
            mcp_registry_services: Vec::new(),
            env: BTreeMap::new(),
            prompt: "do it".into(),
        }
    }

    #[tokio::test]
    async fn worktrees_go_where_omnigent_removes_them() {
        let fake = FakeDriver::new();
        let branched = |run: &str| SessionRequest {
            branch: Some(format!("factory/{run}-1")),
            base_branch: Some("main".into()),
            ..request(run, 0)
        };
        // Archived: both stay.
        fake.create_or_find(&branched("r1")).await.unwrap();
        fake.archive("sess-1").await.unwrap();
        let w = fake.worktree("sess-1").unwrap();
        assert!(w.present && w.branch_present);

        // A sub-agent's session, archived or not, keeps the worktree.
        fake.create_or_find(&branched("r2")).await.unwrap();
        let child = fake.spawn_child("sess-2", "explore");
        fake.archive(&child).await.unwrap();
        fake.delete("sess-2", true).await.unwrap();
        assert!(fake.worktree("sess-2").unwrap().present);
        assert!(fake.session(&child).is_none(), "the subtree is deleted");

        // Deleted with `delete_branch`, once nothing else is in it: both go.
        fake.create_or_find(&branched("r3")).await.unwrap();
        let child = fake.spawn_child("sess-3", "explore");
        fake.delete(&child, false).await.unwrap();
        fake.delete("sess-3", true).await.unwrap();
        let w = fake.worktree("sess-3").unwrap();
        assert!(!w.present && !w.branch_present);
        assert!(fake.session("sess-3").is_none());

        // An offline host refuses the delete and keeps the session.
        fake.create_or_find(&branched("r4")).await.unwrap();
        fake.host_offline("host-local");
        assert!(fake.delete("sess-4", true).await.is_err());
        assert!(fake.session("sess-4").is_some());
        assert!(fake.worktree("sess-4").unwrap().present);
        fake.host_online("host-local");

        // A worktree on another branch than the session's is left.
        fake.create_or_find(&branched("r5")).await.unwrap();
        fake.switch_branch("sess-5", "my-feature");
        fake.delete("sess-5", true).await.unwrap();
        assert!(fake.worktree("sess-5").unwrap().present);

        // No branch, no worktree.
        fake.create_or_find(&request("r6", 0)).await.unwrap();
        assert!(fake.worktree("sess-6").is_none());
    }

    #[tokio::test]
    async fn creates_once_per_run_and_step() {
        let fake = FakeDriver::new();
        let a = fake.create_or_find(&request("r1", 0)).await.unwrap();
        assert!(a.created);
        assert_eq!(a.session.id, "sess-1");
        let again = fake.create_or_find(&request("r1", 0)).await.unwrap();
        assert!(!again.created);
        assert_eq!(again.session.id, "sess-1");
        let b = fake.create_or_find(&request("r1", 1)).await.unwrap();
        assert_eq!(b.session.id, "sess-2");
        assert_eq!(fake.created().len(), 2);
        assert_eq!(fake.session("sess-1").unwrap().sent, ["do it"]);
    }

    #[tokio::test]
    async fn session_calls_carry_their_hosts_slice_key() {
        let fake = FakeDriver::new();
        let on_host = fake.create_or_find(&request("r1", 0)).await.unwrap();
        let mut managed = request("r2", 0);
        managed.target = Target::Managed {
            provider: "lakebox".into(),
            sandbox_profile: String::new(),
            workspace: "https://github.com/o/r".into(),
        };
        let in_sandbox = fake.create_or_find(&managed).await.unwrap();
        let (a, b) = (on_host.session.id.as_str(), in_sandbox.session.id.as_str());

        fake.snapshot(a).await.unwrap();
        fake.send(a, "more").await.unwrap();
        let _events = fake.events(a).await.unwrap();
        fake.snapshot(b).await.unwrap();
        // After a restart the key comes from the session itself.
        fake.forget_slice_keys();
        fake.interrupt(a).await.unwrap();
        fake.pull_requests(b).await.unwrap();

        let routed = fake.routed();
        let keys: Vec<(&str, &str, Option<&str>)> = routed
            .iter()
            .map(|r| {
                let which = if r.session == a { "a" } else { "b" };
                (r.call, which, r.slice_key.as_deref())
            })
            .collect();
        assert_eq!(
            keys,
            [
                ("snapshot", "a", Some("host-local")),
                ("send", "a", Some("host-local")),
                ("events", "a", Some("host-local")),
                ("snapshot", "b", None),
                ("interrupt", "a", Some("host-local")),
                ("pull_requests", "b", None),
            ]
        );
    }

    #[tokio::test]
    async fn a_crash_after_create_leaves_the_session_to_find() {
        let fake = FakeDriver::new();
        fake.crash_after_next_create();
        assert!(fake.create_or_find(&request("r1", 0)).await.is_err());
        let found = fake.create_or_find(&request("r1", 0)).await.unwrap();
        assert!(!found.created);
        assert_eq!(
            fake.sessions_with(&request("r1", 0).labels.identity())
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn children_run_in_their_roots_runner() {
        let fake = FakeDriver::new();
        let root = fake
            .create_or_find(&request("r", 0))
            .await
            .unwrap()
            .session
            .id;
        let a = fake.spawn_child(&root, "explore");
        let b = fake.spawn_child(&a, "grep");
        let ids = |cs: Vec<ChildSession>| cs.into_iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(
            ids(fake.children(&root).await.unwrap()),
            [a.clone(), b.clone()]
        );

        // Stopping a child changes nothing.
        fake.stop(&a).await.unwrap();
        assert_eq!(
            fake.session(&a).unwrap().snapshot.status,
            SessionStatus::Running
        );
        // Stopping the root stops them all, and a message starts it again.
        fake.stop(&root).await.unwrap();
        assert!(!fake.snapshot(&root).await.unwrap().runner_online);
        assert_eq!(
            fake.session(&b).unwrap().snapshot.status,
            SessionStatus::Idle
        );
        fake.send(&root, "go on").await.unwrap();
        assert!(fake.snapshot(&root).await.unwrap().runner_online);

        // An archived child drops out of the list.
        fake.archive(&b).await.unwrap();
        assert_eq!(
            ids(fake.children(&root).await.unwrap()),
            std::slice::from_ref(&a)
        );
    }

    #[tokio::test]
    async fn scripted_events_stream() {
        let fake = FakeDriver::new();
        let id = fake
            .create_or_find(&request("r", 0))
            .await
            .unwrap()
            .session
            .id;
        let mut events = fake.events(&id).await.unwrap();
        fake.turn(&id);
        fake.open_pr(&id, "https://github.com/o/r/pull/7");
        fake.idle(&id);
        fake.ask(&id, "e1", "may I?");
        fake.disconnect(&id);
        let got: Vec<DriverEvent> = events.by_ref().collect().await;
        assert_eq!(got[0], DriverEvent::Status(SessionStatus::Running));
        assert_eq!(got[1], DriverEvent::TurnStarted);
        assert_eq!(got[2], DriverEvent::Status(SessionStatus::Idle));
        let DriverEvent::PullRequests(prs) = &got[3] else {
            panic!("{got:?}")
        };
        assert_eq!((prs.prs[0].repo.as_str(), prs.prs[0].number), ("o/r", 7));
        assert!(matches!(&got[5], DriverEvent::Ask(a) if a.elicitation_id == "e1"));
        assert_eq!(got.last(), Some(&DriverEvent::Disconnected));
        fake.resolve_ask(&id, "e1", AskAction::Accept, None)
            .await
            .unwrap();
        assert!(fake.snapshot(&id).await.unwrap().asks.is_empty());
    }
}
