//! The reconciler: it walks every executing graph, asks each live run's
//! executor what to do next, and does it through the `OmnigentDriver` and
//! the `CodeHost`.
//!
//! A [`Reconciler::pass`] does, for every graph:
//!
//! 1. **Amendments.** If the graph executes and its revision moved past the
//!    approved one, the amendment policies assess the changes. Accepted
//!    ones are approved on the spot, so a plan that changes while it runs
//!    keeps running; escalated ones raise one `approval` item, and the
//!    changed nodes wait (they're `Drifted`) while the rest goes on.
//! 2. **Dispatch.** Every `Ready` node with an executor and no run yet
//!    gets a queued run.
//! 3. **Runs.** Each live run is leased, observed (its sessions' streams,
//!    snapshots after a restart, detected PRs, the code host, review
//!    verdicts, attention) and advanced by its executor's actions.
//!    A plan's planning run follows the plan once it's approved: it reports
//!    the tasks' finished stages to its planner session (`plan.v1`, see
//!    `factory_core::executor::report`), so a plan root's observations
//!    carry the learnings and verdicts of its whole graph.
//! 4. **Resolutions.** Resolved attention items are acted on once: an ASK's
//!    answer goes to the session that asked (a sub-agent's, when one did;
//!    a decline also stops and messages the step's session), a `retry`
//!    starts the next attempt, an accepted `approval` approves the current
//!    revision.
//!
//! A run whose session lost its runner without the factory stopping it
//! (its host went offline, a laptop asleep, or the runner died) isn't one a
//! person stepped into: it records the outage (`Run.offline`) and waits,
//! without asking its executor, and carries on once the runner is back. A
//! runner still gone [`OUTAGE_GRACE`] after its host came back is restarted.
//!
//! A pass that fails to drive a run (Omnigent unreachable, a 5xx) leaves
//! the run as it was, to try again next pass, and keeps the error on it
//! (`Run.last_error`); after [`DRIVE_ERROR_GRACE`] a `stalled` item tells a
//! person. A refusal that can't go away (a lasting 4xx on create) fails the
//! run at once instead.
//!
//! An environment with `max_sessions` caps how many runs work in it at once.
//! A run takes a place with its first session there and holds it until it
//! ends or waits for a merge (`runs::places`). A run that finds every place
//! taken stays queued with a `PlaceWait`, and waiting runs get places first
//! come, first served, across every graph (`runs::Places`).
//!
//! Sessions are created with their run's and step's labels, the step index
//! fixed before the create and the record written after it. A crash between
//! the two leaves a session the next pass finds by its labels, so no step
//! ever gets a second session.
//!
//! A run's sessions give up their sandboxes when nothing waits on them: a
//! reviewer's session is stopped at its verdict, and the implementer's when
//! the run awaits its merge ([`Action::StopSession`]). When a run ends, its
//! sessions are interrupted if they still run, then archived, each step's
//! sub-agents before the step's own session. `RetryRun` on a live run goes
//! through the same: the reconciler ends the attempt, then queues the next.
//! While a sub-agent of the run is busy (a fix in flight) the retry waits,
//! for at most [`RETRY_DRAIN_GRACE`]. The next attempt after a failed one
//! starts with its open PRs (`runs::queue_run`).
//! [`SessionSweep`] does it once at start-up for runs that ended before.
//!
//! Session streams are drained at the start of each pass, so a pass sees
//! exactly what arrived before it: tests drive [`Reconciler::pass`] by hand,
//! and [`Reconciler::spawn`] runs it on every graph change and every tick.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use buffa_types::google::protobuf::Timestamp;
use chrono::{DateTime, TimeZone, Utc};
use factory_core::codehost::CodeHost;
use factory_core::driver::{
    Ask, AskAction, ChildSession, DetectedPrs, DriverEvent, HostInfo, INTERRUPTED, McpFailure,
    OUTAGE_CREDENTIAL, OmnigentDriver, SessionItem, SessionLabels, SessionRequest, SessionSnapshot,
    SessionStatus, Target,
};
use factory_core::executor::{self, Action, ExecContext, Observations, SessionView, role};
use factory_core::{Error, Factory, Provenance, Result, artifact, lifecycle, payload, schema};
use factory_proto::workgraph::v1 as wg;
use futures::StreamExt;
use futures::stream::BoxStream;
use tokio::sync::Mutex;

use crate::runs::{self, Execution};

/// How long driving a run may keep failing (Omnigent unreachable, a 5xx)
/// before a person is told, with a `stalled` item.
pub const DRIVE_ERROR_GRACE: chrono::Duration = chrono::Duration::minutes(10);

/// How long a session's runner may stay gone while its host is online
/// before the reconciler restarts it: a reconnecting host brings its runners
/// back within seconds, so one still gone after this has died.
pub const OUTAGE_GRACE: chrono::Duration = chrono::Duration::minutes(2);

/// How long a `RetryRun` waits for a run's busy sub-agents (a fix in
/// flight) before it ends the attempt anyway.
pub const RETRY_DRAIN_GRACE: chrono::Duration = chrono::Duration::minutes(10);

/// How long an ask may be gone from its session's pending list, without an
/// answer, before its item is closed (`expired`): a runner reconnect
/// withdraws an ask and raises the same tool call's again under a new id,
/// which keeps the item.
pub const ASK_GONE_GRACE: chrono::Duration = chrono::Duration::minutes(2);

/// The first wait before a turn that failed on the model's credential is
/// retried, while its host stays online; it doubles on each retry, up to
/// [`CREDENTIAL_BACKOFF_MAX`]. A host that reconnects is retried at once.
pub const CREDENTIAL_BACKOFF: chrono::Duration = chrono::Duration::minutes(1);

/// The longest wait between retries of a turn that failed on the model's
/// credential.
pub const CREDENTIAL_BACKOFF_MAX: chrono::Duration = chrono::Duration::minutes(15);

/// How long a host may be online, its session's turn still failing on the
/// model's credential, before a person is told (a `stalled` item). A
/// laptop's DarkWake is shorter, so a night's sleep raises nothing.
pub const CREDENTIAL_GRACE: chrono::Duration = chrono::Duration::minutes(10);

/// How many times a session is restarted because its MCP client lost the
/// factory's MCP server, before a person is told instead (a `stalled`
/// item). The runner's masked error also hides a call's own failure (a bad
/// argument), which a restart doesn't fix.
pub const MCP_RESTARTS: u32 = 3;

/// The name the agents give the factory's MCP server: their tools are
/// `workgraph__<tool>`.
pub const WORKGRAPH_MCP: &str = "workgraph";

/// How the reconciler runs.
#[derive(Clone)]
pub struct Config {
    /// The time between passes when nothing happens.
    pub tick: Duration,
    /// How long one pass may take. A pass that runs out (an await that
    /// never returns: a store or HTTP call on a connection the network
    /// dropped) is abandoned, and the next one starts over. Run writes are
    /// conditional, and sessions are found again by their labels, so an
    /// abandoned pass leaves nothing half done that the next can't see.
    pub pass_timeout: Duration,
    /// How long a lease lasts; renewed every pass.
    pub lease: Duration,
    /// Poll the code host every this many passes.
    pub poll_every: u64,
    /// The lease holder's name: one per reconciler process.
    pub holder: String,
    /// The time; a test sets its own.
    pub clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    /// What the first pass does with the sessions of runs that have ended.
    pub session_sweep: SessionSweep,
    /// How long a restart waits for its stop to show (the session's runner
    /// gone) before it sends its message anyway (#435).
    pub stop_settle: Duration,
}

/// The start-up sweep: what the first pass does with the unarchived
/// sessions of runs that aren't live (left by a crash, or by a version that
/// didn't archive them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionSweep {
    /// Leave them.
    #[default]
    Off,
    /// Log one line per session it would archive: run, step, session,
    /// status.
    Log,
    /// Archive them, each step's sub-agents first.
    Archive,
}

/// A session the sweep found: the run and step it belongs to, and its last
/// status seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Swept {
    pub run: String,
    pub step: u32,
    pub session: String,
    pub status: String,
}

impl std::str::FromStr for SessionSweep {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "off" => Ok(Self::Off),
            "log" => Ok(Self::Log),
            "archive" => Ok(Self::Archive),
            other => Err(format!(
                "a session sweep is off, log or archive, not {other:?}"
            )),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tick: Duration::from_secs(5),
            pass_timeout: Duration::from_secs(120),
            lease: Duration::from_secs(30),
            poll_every: 6,
            holder: format!("reconciler-{}", factory_core::olai::new_ref()),
            clock: Arc::new(Utc::now),
            session_sweep: SessionSweep::Off,
            stop_settle: Duration::from_secs(5),
        }
    }
}

/// A followed session: its stream, and what's been seen on it.
#[derive(Default)]
struct Followed {
    stream: Option<BoxStream<'static, DriverEvent>>,
    view: SessionView,
    prs: DetectedPrs,
    asks: Vec<Ask>,
    /// Re-read the snapshot (after the stream went idle: the cost, the
    /// error, the turn count).
    stale: bool,
    /// `session.interrupted` arrived, and its turn's end hasn't.
    interrupted: bool,
    /// An interrupt cancelled a turn (`session.interrupted`, then
    /// `response.cancelled`) since the last pass.
    interrupt: bool,
    /// Whether the last turn was cancelled, as the stream told since the
    /// last pass.
    cancelled: Option<bool>,
    /// The asks the stream said left the pending list, by id: whether
    /// someone answered them, or Omnigent withdrew them unanswered.
    resolved: HashMap<String, bool>,
}

/// What following a session saw this pass.
struct Seen {
    view: SessionView,
    prs: DetectedPrs,
    /// The asks not raised before: the session's own and its sub-agents'.
    asks: Vec<Ask>,
    /// The snapshot, when it was read this pass.
    snapshot: Option<SessionSnapshot>,
    /// An interrupt cancelled a turn since the last pass.
    interrupt: bool,
    cancelled: Option<bool>,
    /// The asks that left the pending list, by id: answered or not.
    resolved: HashMap<String, bool>,
}

/// See the [module docs](self).
pub struct Reconciler {
    factory: Arc<Factory>,
    driver: Arc<dyn OmnigentDriver>,
    code_host: Option<Arc<dyn CodeHost>>,
    config: Config,
    sessions: Mutex<HashMap<String, Followed>>,
    /// The places of the capped environments, rebuilt every pass.
    places: Mutex<runs::Places>,
    passes: std::sync::atomic::AtomicU64,
    who: Provenance,
    /// Ended runs (root, run) whose sessions aren't all archived yet: tried
    /// again every pass.
    cleanup: Mutex<HashSet<(String, String)>>,
    /// The PRs the code host said it doesn't have, as last polled: a review
    /// doesn't wait for their heads.
    unknown_prs: Mutex<HashSet<String>>,
    /// When [`spawn`](Self::spawn)'s loop last finished a pass.
    heartbeat: Arc<Heartbeat>,
    /// The hosts whose server was found without the workspace API's extra:
    /// warned about once.
    no_workspace_api: std::sync::Mutex<HashSet<String>>,
}

/// What a kept worktree's host said of it ([`Reconciler::worktree_verdict`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// Nothing uncommitted, and HEAD on the remote: removing it loses nothing.
    Clean,
    /// Uncommitted changes, or commits none of the bases has.
    Changes,
    /// The host couldn't be asked, or couldn't compare.
    Unknown,
}

/// When the reconciler's loop last finished a pass (done, failed or timed
/// out), for [`Watchdog`]. It's on the monotonic clock on purpose: that clock
/// stops while a laptop sleeps, so waking isn't taken for a stalled loop.
#[derive(Debug)]
pub struct Heartbeat {
    last: std::sync::Mutex<tokio::time::Instant>,
    passes: std::sync::atomic::AtomicU64,
}

impl Heartbeat {
    fn new() -> Self {
        Self {
            last: std::sync::Mutex::new(tokio::time::Instant::now()),
            passes: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn beat(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = tokio::time::Instant::now();
        self.passes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// How long since the last pass finished (or the loop started).
    pub fn since(&self) -> Duration {
        self.last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
    }

    /// How many passes the loop has finished.
    pub fn passes(&self) -> u64 {
        self.passes.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// What the [`Watchdog`] saw: the loop hasn't finished a pass for `since`
/// (after `passes` of them), or it has `stopped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stall {
    pub since: Duration,
    pub passes: u64,
    /// The loop's task ended: it panicked, or the factory was dropped.
    pub stopped: bool,
}

/// Watches the reconciler's loop, which should finish a pass every
/// [`Config::tick`] or so, and at most [`Config::pass_timeout`] apart.
/// When none has finished for [`after`](Self::after), or the loop's task
/// ended, it calls [`on_stall`](Self::on_stall) once (again only after a
/// pass finishes), and [`on_recover`](Self::on_recover) when passes resume.
pub struct Watchdog {
    pub after: Duration,
    pub on_stall: Box<dyn Fn(Stall) + Send + Sync>,
    pub on_recover: Box<dyn Fn(Stall) + Send + Sync>,
}

impl Watchdog {
    /// Logs a stall as an error, and a recovery; with `exit`, exits the
    /// process with status 70 after logging a stall, so a supervisor
    /// restarts it.
    pub fn logging(after: Duration, exit: bool) -> Self {
        Self {
            after,
            on_stall: Box::new(move |stall| {
                if stall.stopped {
                    tracing::error!(passes = stall.passes, "the reconciler's loop stopped");
                } else {
                    tracing::error!(
                        since = ?stall.since,
                        passes = stall.passes,
                        "the reconciler hasn't finished a pass for {:?}",
                        stall.since
                    );
                }
                if exit {
                    tracing::error!(
                        "exiting for the supervisor to restart the server (--watchdog-exit)"
                    );
                    std::process::exit(70);
                }
            }),
            on_recover: Box::new(|stall| {
                tracing::warn!(stalled = ?stall.since, passes = stall.passes, "the reconciler is passing again");
            }),
        }
    }
}

/// Aborts the task when dropped: the watchdog owns the loop it watches.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// What applying an action did to the rest of the run's actions.
enum Applied {
    Done,
    /// The run waits for a place: its session didn't start, so the actions
    /// after it (a stage that assumes it) wait too.
    Waiting,
}

/// Refuse a registry that sets environment variables for sessions when
/// `driver` can't send them (Omnigent, until #398), at start rather than at
/// the first session.
pub fn check_registry(
    registry: &factory_core::Registry,
    driver: &dyn OmnigentDriver,
) -> Result<()> {
    if registry.sets_env() && !driver.supports_session_env() {
        return Err(Error::precondition(
            "the registry sets `env` for sessions, which Omnigent can't take at create yet \
             (#398): remove it",
        ));
    }
    Ok(())
}

impl Reconciler {
    pub fn new(
        factory: Arc<Factory>,
        driver: Arc<dyn OmnigentDriver>,
        code_host: Option<Arc<dyn CodeHost>>,
        config: Config,
    ) -> Self {
        let who = Provenance::new(config.holder.clone(), "reconciler");
        Self {
            factory,
            driver,
            code_host,
            config,
            sessions: Mutex::new(HashMap::new()),
            places: Mutex::new(runs::Places::default()),
            passes: std::sync::atomic::AtomicU64::new(0),
            who,
            cleanup: Mutex::new(HashSet::new()),
            unknown_prs: Mutex::new(HashSet::new()),
            heartbeat: Arc::new(Heartbeat::new()),
            no_workspace_api: std::sync::Mutex::new(HashSet::new()),
        }
    }

    /// When [`spawn`](Self::spawn)'s loop last finished a pass.
    pub fn heartbeat(&self) -> &Arc<Heartbeat> {
        &self.heartbeat
    }

    fn now(&self) -> DateTime<Utc> {
        (self.config.clock)()
    }

    /// Run a pass on every graph change and every tick, until the factory
    /// is dropped. A pass that takes longer than [`Config::pass_timeout`] is
    /// abandoned, and the next one starts over.
    pub fn spawn(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut changes = self.factory.subscribe();
            loop {
                match tokio::time::timeout(self.config.pass_timeout, self.pass()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => tracing::warn!("reconciler pass: {e}"),
                    Err(_) => tracing::warn!(
                        timeout = ?self.config.pass_timeout,
                        "reconciler pass timed out; the next one starts over"
                    ),
                }
                self.heartbeat.beat();
                tokio::select! {
                    () = tokio::time::sleep(self.config.tick) => {}
                    change = changes.recv() => {
                        if matches!(change, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                            return;
                        }
                        // Let a burst of writes settle into one pass.
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        while changes.try_recv().is_ok() {}
                    }
                }
            }
        })
    }

    /// [`spawn`](Self::spawn), watched by `watchdog`, which checks the loop
    /// every tick. The watchdog's task ends with the loop's, after telling
    /// of it; the handle is the watchdog's, and aborting it aborts both.
    pub fn spawn_watched(self: Arc<Self>, watchdog: Watchdog) -> tokio::task::JoinHandle<()> {
        let heartbeat = self.heartbeat.clone();
        let every = self.config.tick;
        let looping = self.spawn();
        tokio::spawn(async move {
            let looping = AbortOnDrop(looping);
            let mut stalled: Option<Stall> = None;
            loop {
                tokio::time::sleep(every).await;
                let stall = Stall {
                    since: heartbeat.since(),
                    passes: heartbeat.passes(),
                    stopped: looping.0.is_finished(),
                };
                if stall.stopped {
                    (watchdog.on_stall)(stall);
                    return;
                }
                match stalled {
                    None if stall.since >= watchdog.after => {
                        (watchdog.on_stall)(stall);
                        stalled = Some(stall);
                    }
                    Some(at) if stall.passes > at.passes => {
                        (watchdog.on_recover)(at);
                        stalled = None;
                    }
                    _ => {}
                }
            }
        })
    }

    /// One pass over every graph.
    pub async fn pass(&self) -> Result<()> {
        let pass = self
            .passes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let graphs = self.factory.list_graphs().await?;
        if self
            .factory
            .registry()
            .environments()
            .iter()
            .any(|e| e.max_sessions > 0)
        {
            let mut all = Vec::new();
            for summary in &graphs {
                all.extend(self.factory.runs(&summary.root.r#ref).await?);
            }
            *self.places.lock().await = runs::Places::from_runs(&all);
        }
        if pass == 0 && self.config.session_sweep != SessionSweep::Off {
            for summary in &graphs {
                let root = &summary.root.r#ref;
                if let Err(e) = self.sweep(root, self.config.session_sweep).await {
                    tracing::warn!(root, "sweeping sessions: {e}");
                }
            }
        }
        for summary in graphs {
            let root = summary.root.r#ref;
            if let Err(e) = self.graph(&root, pass).await {
                tracing::warn!(root, "reconciling: {e}");
            }
        }
        Ok(())
    }

    async fn graph(&self, root: &str, pass: u64) -> Result<()> {
        let execution = runs::execution(&self.factory, root).await?;
        // Only an executing plan is amended and dispatched: a draft, a
        // submitted or returned plan waits for its approval, and a done or
        // abandoned one has nothing left to start.
        let plan = self.factory.plan_state(root).await?;
        if execution.is_some() && lifecycle::phase(&plan) == wg::PlanPhase::PLAN_PHASE_EXECUTING {
            self.amend(root).await?;
            self.dispatch(root).await?;
            self.resolve_canceled(root).await?;
            self.factory.finish_plan(root, &self.who).await?;
        }
        let choice = execution
            .as_ref()
            .map(Execution::choice)
            .unwrap_or_default();
        let runs = self.factory.runs(root).await?;
        // An ended run's own items close, however it ended (a canceled run
        // waiting on its merge has no session left to end): `close_run_items`.
        let open = self.factory.attention(Some(root), false).await?;
        for run in runs.iter().filter(|r| !runs::is_live(r)) {
            if open
                .iter()
                .any(|a| a.run == run.r#ref && executor::closes_with_run(a.kind.as_known()))
                && let Err(e) = self.close_run_items(root, run).await
            {
                tracing::warn!(root, run = %run.r#ref, "closing its items: {e}");
            }
        }
        // A node with a completed run: its earlier attempts' kept branches go.
        let completed: HashSet<String> = runs
            .iter()
            .filter(|r| r.state.as_known() == Some(wg::RunState::RUN_STATE_COMPLETED))
            .map(|r| r.node.clone())
            .collect();
        for run in runs {
            if runs::is_live(&run) {
                if let Err(e) = self.drive(root, run.clone(), &choice, pass).await {
                    tracing::warn!(root, run = %run.r#ref, "driving: {e}");
                    if let Err(e) = self.record_error(root, &run.r#ref, &e).await {
                        tracing::warn!(root, run = %run.r#ref, "recording the error: {e}");
                    }
                }
            } else if run.state.as_known() == Some(wg::RunState::RUN_STATE_CANCELED)
                && has_active(&run)
            {
                self.interrupt_canceled(root, run).await?;
            } else {
                let before = run.clone();
                let mut run = run;
                // A kept branch's PRs, polled after the run ended: once all
                // are merged or closed, its commits are on the remote.
                let mut changed = self.poll_kept(&mut run, pass).await;
                let node_done = completed.contains(&run.node);
                if cleanup_due(&run, node_done)
                    || self
                        .cleanup
                        .lock()
                        .await
                        .contains(&(root.to_owned(), run.r#ref.clone()))
                {
                    changed |= self.end_sessions(root, &mut run, node_done).await;
                }
                if changed {
                    self.write_back(root, &before, run).await?;
                }
            }
        }
        let phase = lifecycle::phase(&self.factory.plan_state(root).await?);
        if matches!(
            phase,
            wg::PlanPhase::PLAN_PHASE_DONE | wg::PlanPhase::PLAN_PHASE_ABANDONED
        ) {
            self.ask_cleanup(root).await?;
        }
        self.apply_resolutions(root).await
    }

    /// Executing nodes whose last run was canceled, with no retry: nothing
    /// else will resolve them, so `finish_plan` would wait for them forever.
    /// One that nothing open waits on is dropped. One that blocks open nodes
    /// isn't, since a dropped node counts as resolved and they would start
    /// without its work: a `stalled` item asks a person to retry or drop it.
    async fn resolve_canceled(&self, root: &str) -> Result<()> {
        let state = self.factory.graph(root).await?;
        let graph = &state.graph;
        let runs = self.factory.runs(root).await?;
        let phase = |r: &str| {
            graph
                .nodes
                .iter()
                .find(|n| n.r#ref == r)
                .and_then(|n| n.status.as_option())
                .and_then(|s| s.phase.as_known())
                .unwrap_or(wg::Phase::PHASE_UNSPECIFIED)
        };
        for node in &graph.nodes {
            if node.r#ref == graph.root || phase(&node.r#ref) != wg::Phase::PHASE_APPROVED {
                continue;
            }
            let mine: Vec<&wg::Run> = runs.iter().filter(|r| r.node == node.r#ref).collect();
            if mine.iter().any(|r| runs::is_live(r)) {
                continue;
            }
            let Some(last) = mine.iter().max_by_key(|r| r.attempt) else {
                continue;
            };
            if last.state.as_known() != Some(wg::RunState::RUN_STATE_CANCELED) {
                continue;
            }
            let waiting: Vec<String> = graph
                .edges
                .iter()
                .filter(|e| e.kind == schema::BLOCKED_BY && e.to == node.r#ref)
                .filter(|e| {
                    !matches!(
                        phase(&e.from),
                        wg::Phase::PHASE_DONE | wg::Phase::PHASE_DROPPED
                    )
                })
                .filter_map(|e| graph.nodes.iter().find(|n| n.r#ref == e.from))
                .map(|n| n.spec.title.clone())
                .collect();
            if waiting.is_empty() {
                self.factory
                    .set_phase(&node.r#ref, wg::Phase::PHASE_DROPPED, &self.who)
                    .await?;
                tracing::info!(root, node = %node.r#ref, run = %last.r#ref, "canceled with no retry: dropped");
            } else {
                let summary = format!(
                    "{CANCELED_SUMMARY}these wait on it: {}. Retry it, or drop it to let them start \
                     without it",
                    waiting.join(", ")
                );
                self.raise_once(
                    root,
                    last,
                    wg::AttentionKind::ATTENTION_KIND_STALLED,
                    summary,
                    |a| a.summary.starts_with(CANCELED_SUMMARY),
                )
                .await?;
            }
        }
        Ok(())
    }

    /// The plan has ended: each run whose worktree is still kept gets one
    /// `cleanup` item, unless the worktree turns out clean and on the
    /// remote, which is deleted instead (#437), or its host is gone, which
    /// leaves it for good (`HOST_GONE`, #438). Omnigent deletes a branch
    /// with `git branch -D`, so only a person decides to lose what may be
    /// only there. A run whose item a person resolved is theirs, and one
    /// with an open item gets no second: the sweep is the same at every
    /// start. An open item whose worktrees are all gone, or whose hosts
    /// are, is resolved with the reason.
    async fn ask_cleanup(&self, root: &str) -> Result<()> {
        let items: Vec<wg::Attention> = self
            .factory
            .attention(Some(root), true)
            .await?
            .into_iter()
            .filter(|a| a.kind.as_known() == Some(wg::AttentionKind::ATTENTION_KIND_CLEANUP))
            .collect();
        let mut hosts: Option<Option<Vec<HostInfo>>> = None;
        let now = self.now();
        for run in self.factory.runs(root).await? {
            if runs::is_live(&run) {
                continue;
            }
            let mine: Vec<&wg::Attention> = items.iter().filter(|a| a.run == run.r#ref).collect();
            if mine.iter().any(|a| a.resolved) {
                continue;
            }
            let open = mine.first().map(|a| (*a).clone());
            let before = run.clone();
            let mut run = run;
            let heads = pr_heads(&run);
            let (mut changes, mut unknown, mut gone) = (Vec::new(), Vec::new(), Vec::new());
            // A deletion waiting on its host: the item stays as it is.
            let mut pending = false;
            let mut changed = false;
            for step in &mut run.steps {
                let Some(mut s) = executor::session_of(step) else {
                    continue;
                };
                match s.cleanup.as_known() {
                    Some(wg::SessionCleanup::SESSION_CLEANUP_HOST_GONE) => gone.push(describe(&s)),
                    Some(wg::SessionCleanup::SESSION_CLEANUP_PENDING) => pending = true,
                    _ => {}
                }
                if s.cleanup.as_known() != Some(wg::SessionCleanup::SESSION_CLEANUP_KEPT) {
                    continue;
                }
                if hosts.is_none() {
                    hosts = Some(self.host_list().await);
                }
                let listed = hosts.as_ref().and_then(Option::as_deref);
                let was = s.clone();
                match host_seen(listed, &mut s, now) {
                    HostSeen::Gone => {
                        tracing::info!(session = %s.session_id, host = %host_of(&s), "the worktree's host is gone: leaving it");
                        s.cleanup = wg::SessionCleanup::SESSION_CLEANUP_HOST_GONE.into();
                        gone.push(describe(&s));
                    }
                    // Checked once, before asking: an asked person decides.
                    HostSeen::Online if open.is_none() => {
                        match self.worktree_verdict(&s, &heads).await {
                            Verdict::Clean if self.delete_session(&mut s).await => {
                                s.cleanup = wg::SessionCleanup::SESSION_CLEANUP_DELETED.into();
                            }
                            Verdict::Changes => changes.push(describe(&s)),
                            Verdict::Clean | Verdict::Unknown => unknown.push(describe(&s)),
                        }
                    }
                    // Asked already (the item's text is set), or offline.
                    HostSeen::Online | HostSeen::Away => unknown.push(describe(&s)),
                }
                if s != was {
                    step.payload = payload::pack(&s).into();
                    changed = true;
                }
            }
            if changed {
                self.write_back(root, &before, run.clone()).await?;
            }
            let kept = changes.is_empty() && unknown.is_empty();
            match (kept, open) {
                (true, Some(_)) if pending => {}
                (true, Some(item)) => {
                    let comment = if gone.is_empty() {
                        "nothing is kept any more: the worktrees were deleted".to_owned()
                    } else {
                        format!(
                            "the host of {} is gone, so its worktree can't be reached or removed",
                            gone.join(", ")
                        )
                    };
                    tracing::info!(root, run = %run.r#ref, item = %item.r#ref, "{comment}: resolving the cleanup item");
                    self.resolve_item(root, item, comment).await?;
                }
                (false, None) => {
                    let summary = cleanup_summary(&changes, &unknown);
                    self.raise_once(
                        root,
                        &run,
                        wg::AttentionKind::ATTENTION_KIND_CLEANUP,
                        summary,
                        |_| true,
                    )
                    .await?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Resolve `item` on the factory's behalf, with `comment` for why: it
    /// can't be acted on any more.
    async fn resolve_item(
        &self,
        root: &str,
        mut item: wg::Attention,
        comment: String,
    ) -> Result<()> {
        item.resolved = true;
        item.resolution = "dismiss".into();
        item.comment = comment;
        item.resolved_at = Timestamp::now().into();
        item.applied = true;
        self.factory
            .update_attention(root, &item, &self.who)
            .await?;
        Ok(())
    }

    /// Poll a kept branch's open PRs on the code host, every
    /// `poll_every` passes, as a live run's are. Returns whether one changed.
    async fn poll_kept(&self, run: &mut wg::Run, pass: u64) -> bool {
        let Some(host) = &self.code_host else {
            return false;
        };
        if !pass.is_multiple_of(self.config.poll_every.max(1)) {
            return false;
        }
        let kept = run
            .steps
            .iter()
            .filter_map(executor::session_of)
            .any(|s| s.cleanup.as_known() == Some(wg::SessionCleanup::SESSION_CLEANUP_KEPT));
        if !kept {
            return false;
        }
        let open: Vec<String> = executor::pull_requests(run)
            .iter()
            .filter(|p| p.state != "merged" && p.state != "closed" && host.handles(&p.url))
            .map(|p| p.url.clone())
            .collect();
        let before = run.artifacts.clone();
        for url in open {
            match host.pull_request(&url).await {
                Ok(status) => artifact::merge_prs(
                    run,
                    &[artifact::from_status(&status)],
                    wg::ArtifactSource::ARTIFACT_SOURCE_CODE_HOST,
                    0,
                ),
                Err(e) => tracing::warn!(url, "code host: {e}"),
            }
        }
        run.artifacts != before
    }

    /// Keep the error driving a run failed with on the run
    /// (`Run.last_error`), counting the passes in a row. After
    /// [`DRIVE_ERROR_GRACE`] of them, raise one `stalled` item; the run stays
    /// live, and the next pass that drives it clears the error.
    async fn record_error(&self, root: &str, run_ref: &str, e: &Error) -> Result<()> {
        let mut run = self.factory.run(root, run_ref).await?;
        if !runs::is_live(&run) || run.lease_holder != self.config.holder {
            return Ok(());
        }
        let before = run.clone();
        let now = self.now();
        let mut last = run.last_error.as_option().cloned().unwrap_or_default();
        if last.count == 0 {
            last.first_at = timestamp(now).into();
        }
        last.count += 1;
        last.message = e.to_string();
        last.at = timestamp(now).into();
        let since = last
            .first_at
            .as_option()
            .map_or(now.timestamp(), |t| t.seconds);
        if !last.raised && now.timestamp() - since >= DRIVE_ERROR_GRACE.num_seconds() {
            self.raise(
                root,
                &run,
                wg::AttentionKind::ATTENTION_KIND_STALLED,
                format!("driving it keeps failing: {}", last.message),
                None,
            )
            .await?;
            last.raised = true;
        }
        run.last_error = last.into();
        run.updated_at = Timestamp::now().into();
        self.write_back(root, &before, run).await.map(drop)
    }

    // --- amendments and dispatch ----------------------------------------

    async fn amend(&self, root: &str) -> Result<()> {
        let state = self.factory.graph(root).await?;
        let Some(approved) = state.approved.clone() else {
            return Ok(());
        };
        if approved == state.revision {
            return Ok(());
        }
        let changes = self
            .factory
            .diff(root, Some(&approved), Some(&state.revision), true)
            .await?;
        let all_runs = self.factory.runs(root).await?;
        let revisions = self.factory.revisions(root).await?;
        let since: Vec<Provenance> = revisions
            .iter()
            .rev()
            .skip_while(|r| r.root_hash != approved)
            .skip(1)
            .map(|r| r.provenance.clone())
            .collect();
        let outcome = factory_core::amendment::assess(
            self.factory.extensions().amendment_policies(),
            &changes,
            &factory_core::amendment::AmendmentContext {
                graph: &state.graph,
                runs: &all_runs,
                registry: self.factory.registry(),
                provenance: &since,
            },
        );
        if outcome.all_accepted() {
            let amended = Provenance::new(self.who.actor.clone(), runs::AMENDMENT);
            match self.factory.approve(root, &state.revision, &amended).await {
                Ok(_) => {
                    self.factory
                        .append_event(
                            root,
                            root,
                            runs::AMENDMENT,
                            format!(
                                "accepted {} change(s): {}",
                                outcome.accepted.len(),
                                outcome.accepted.join(", ")
                            ),
                            &amended,
                        )
                        .await?;
                    tracing::info!(root, revision = %state.revision, "amendment accepted");
                }
                // The plan changed again in between: the next pass sees it.
                Err(Error::FailedPrecondition(_)) => {}
                Err(e) => return Err(e),
            }
            return Ok(());
        }
        // One approval at a time; a declined one, or an accepted one that
        // couldn't approve, holds its revision until the plan changes again.
        let items = self.factory.attention(Some(root), true).await?;
        let asked = items.iter().any(|a| {
            a.node == root
                && a.run.is_empty()
                && a.kind.as_known() == Some(wg::AttentionKind::ATTENTION_KIND_APPROVAL)
                && (!a.resolved
                    || ((a.resolution == "decline" || refused_approval(a))
                        && amendment_revision(a).as_deref() == Some(state.revision.as_str())))
        });
        if !asked {
            let reasons: Vec<String> = outcome
                .escalated
                .iter()
                .map(|(_, _, why)| why.clone())
                .collect();
            self.factory
                .raise_attention(
                    wg::Attention {
                        kind: wg::AttentionKind::ATTENTION_KIND_APPROVAL.into(),
                        node: root.into(),
                        summary: format!(
                            "Changes to the plan need a review: {}",
                            reasons.join("; ")
                        ),
                        detail: payload::pack(&wg::AmendmentDetail {
                            revision: state.revision.clone(),
                            reasons,
                            ..Default::default()
                        })
                        .into(),
                        ..Default::default()
                    },
                    &self.who,
                )
                .await?;
        }
        Ok(())
    }

    async fn dispatch(&self, root: &str) -> Result<()> {
        let state = self.factory.graph(root).await?;
        let all_runs = self.factory.runs(root).await?;
        for node in &state.graph.nodes {
            let ready = node.status.as_option().is_some_and(|s| {
                s.conditions
                    .iter()
                    .any(|c| c.r#type == factory_core::condition::READY && c.status)
            });
            if !ready || all_runs.iter().any(|r| r.node == node.r#ref) {
                continue;
            }
            let Some(executor) = self.factory.extensions().executor(&node.kind) else {
                continue;
            };
            let run = runs::queue_run(
                &self.factory,
                root,
                &node.r#ref,
                executor.name(),
                "",
                "",
                &self.who,
            )
            .await?;
            tracing::info!(root, node = %node.r#ref, run = %run.r#ref, "dispatched");
        }
        Ok(())
    }

    // --- one run --------------------------------------------------------

    async fn drive(
        &self,
        root: &str,
        run: wg::Run,
        choice: &wg::PlacementChoice,
        pass: u64,
    ) -> Result<()> {
        let until = self.now()
            + chrono::Duration::from_std(self.config.lease)
                .unwrap_or(chrono::Duration::seconds(30));
        let Some(mut run) = self
            .factory
            .lease_run(root, &run.r#ref, &self.config.holder, until)
            .await?
        else {
            return Ok(());
        };
        let before = run.clone();
        let state = self.factory.graph(root).await?;
        let node = state
            .graph
            .nodes
            .iter()
            .find(|n| n.r#ref == run.node)
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("node {}", run.node)))?;
        let Some(exec) = self.factory.extensions().executor(&node.kind) else {
            runs::finish(
                &mut run,
                wg::RunState::RUN_STATE_FAILED,
                "no executor for its node kind",
            );
            return self.write_back(root, &before, run).await.map(drop);
        };

        let mut found = Found::default();
        let seen = self
            .observe(root, &node, &mut run, pass, &mut found)
            .await?;
        let Found {
            interventions,
            outages,
            dead,
        } = found;
        if let Some(info) = interventions.into_iter().next() {
            tracing::info!(run = %run.r#ref, signal = %info.signal, actor = %info.actor, session = %info.session_id, "a person stepped in: pausing");
            runs::intervene(&self.factory, root, &mut run, info, &self.who).await?;
        }
        self.record_outage(root, &mut run, outages).await?;
        // A session whose MCP client lost the factory's server is restarted,
        // unless a person is in it or its runner is gone anyway.
        if run.state.as_known() != Some(wg::RunState::RUN_STATE_PAUSED)
            && run.offline.as_option().is_none()
        {
            self.relaunch_dead_mcp(root, &mut run, dead).await?;
            self.resend_cancelled(&mut run, &seen).await?;
        }
        // A retry ends the attempt, unless a sub-agent is mid-fix: then it
        // waits for that to finish (and push), for a while. Its executor
        // isn't asked meanwhile.
        let retrying = !run.retry_requested.is_empty();
        if retrying && !self.drains(&run) {
            return self.retry_requested(root, &before, run).await;
        }
        // A paused run's sessions are followed, but nothing moves it on; nor
        // does anything while a session's runner is gone, whose status is
        // whatever it was when its host went away.
        let paused = run.state.as_known() == Some(wg::RunState::RUN_STATE_PAUSED);
        let offline = run.offline.as_option().is_some();
        let all_runs = self.factory.runs(root).await?;
        let actions = if paused || offline || retrying {
            Vec::new()
        } else {
            exec.next(&ExecContext {
                graph: &state.graph,
                runs: &all_runs,
                node: &node,
                run: &run,
                seen: &seen,
                extensions: self.factory.extensions(),
                registry: self.factory.registry(),
            })
        };
        let mut retry = None;
        for action in actions {
            match self
                .apply(root, &node, &mut run, choice, &seen, action, &mut retry)
                .await
            {
                Ok(Applied::Done) => {}
                Ok(Applied::Waiting) => break,
                Err(e) => {
                    // A transient failure (Omnigent unreachable, a crash) leaves
                    // the run as it was recorded: the next pass repeats the
                    // action, and create-or-find finds a session created in
                    // between.
                    if matches!(e, Error::Internal(_)) {
                        return Err(e);
                    }
                    // A dispatch the registry or Omnigent refuses won't fix
                    // itself: fail the run and tell a person.
                    tracing::warn!(run = %run.r#ref, "applying: {e}");
                    self.interrupt_active(&mut run).await;
                    runs::finish(&mut run, wg::RunState::RUN_STATE_FAILED, &e.to_string());
                    self.raise(
                        root,
                        &run,
                        wg::AttentionKind::ATTENTION_KIND_STALLED,
                        format!("can't continue: {e}"),
                        None,
                    )
                    .await?;
                    break;
                }
            }
        }
        record_inbox(&mut run, &seen);
        // Driven without an error: whatever failed before has stopped.
        run.last_error = Default::default();
        // A paused run's state stays: only resuming changes it. An offline
        // one's stays until its runner is back.
        if paused || offline || !runs::is_live(&run) {
        } else if run.waiting.as_option().is_some() {
            run.state = wg::RunState::RUN_STATE_QUEUED.into();
        } else if !run.steps.is_empty() {
            let waiting = seen
                .sessions
                .values()
                .any(|v| v.status == SessionStatus::Waiting)
                || run.inbox.as_option().is_some();
            run.state = if waiting {
                wg::RunState::RUN_STATE_INPUT_REQUIRED
            } else {
                wg::RunState::RUN_STATE_WORKING
            }
            .into();
        }
        run.cost_usd = run
            .steps
            .iter()
            .filter_map(executor::session_of)
            .map(|s| s.cost_usd)
            .sum();
        if runs::is_live(&before) && !runs::is_live(&run) {
            // A run that completed is this node's run that completed: its
            // PRs are merged, so its branches go whatever their state reads.
            let completed = run.state.as_known() == Some(wg::RunState::RUN_STATE_COMPLETED);
            self.end_sessions(root, &mut run, completed).await;
        }
        if changed(&before, &run) {
            // What another writer recorded since the lease (a reported PR, a
            // cancel, a pause, a retry) stands: `runs::rebase`.
            run.updated_at = Timestamp::now().into();
            run = self.write_back(root, &before, run).await?;
        }
        if let Some(reason) = retry {
            runs::queue_run(
                &self.factory,
                root,
                &run.node,
                &run.executor,
                &run.profile,
                &run.environment,
                &self.who,
            )
            .await?;
            tracing::info!(run = %run.r#ref, "retrying: {reason}");
        }
        Ok(())
    }

    /// Observe the run: its active sessions, their PRs, the code host, the
    /// node's verdicts and attention. Folds what it sees into the run, and
    /// collects what people did in its sessions (`interventions`), the
    /// sessions whose runners are gone (`outages`), and those whose MCP
    /// client lost the factory's server (`dead`).
    async fn observe(
        &self,
        root: &str,
        node: &wg::Node,
        run: &mut wg::Run,
        pass: u64,
        found: &mut Found,
    ) -> Result<Observations> {
        let mut seen = Observations::at(self.now());
        seen.plan = self.factory.plan_state(root).await?;
        let was_offline = run.offline.as_option().cloned();
        let active: Vec<(u32, String)> = run
            .steps
            .iter()
            .filter(|s| s.state.as_known() == Some(wg::StepState::STEP_STATE_ACTIVE))
            .filter_map(|s| executor::session_of(s).map(|o| (s.index, o.session_id)))
            .filter(|(_, id)| !id.is_empty())
            .collect();
        for (index, session) in active {
            let Seen {
                view,
                prs,
                asks,
                snapshot,
                interrupt,
                cancelled,
                resolved,
            } = self.follow(&session).await;
            let mut view = view;
            let pending = snapshot.as_ref().map(|s| s.asks.clone());
            let mut children = if view.missing {
                None
            } else {
                match self.driver.children(&session).await {
                    Ok(children) => Some(children),
                    Err(e) => {
                        tracing::debug!(session, "children: {e}");
                        None
                    }
                }
            };
            if !view.missing && view.status == SessionStatus::Idle {
                let recorded = run
                    .steps
                    .iter()
                    .find(|s| s.index == index)
                    .and_then(executor::session_of)
                    .map(|p| p.children)
                    .unwrap_or_default();
                self.read_sub_agents(&mut view, &mut children, &recorded)
                    .await;
            }
            if let Some(step) = run.steps.iter_mut().find(|s| s.index == index)
                && let Some(mut payload) = executor::session_of(step)
            {
                if let Some(children) = &children {
                    record_children(&mut payload, children, self.now());
                }
                if let Some(c) = cancelled {
                    payload.last_turn_cancelled = c;
                }
                if let Some(snap) = &snapshot {
                    payload.last_turn_cancelled |= snap.last_turn_cancelled;
                    let was = was_offline.as_ref().filter(|o| o.session_id == session);
                    self.detect_in(&session, snap, &mut payload, found, was)
                        .await;
                }
                let guard = payload.factory_interrupt_at.as_option().map(|t| t.seconds);
                let now = self.now();
                if interrupt && !guarded(guard, now.timestamp()) {
                    found
                        .interventions
                        .push(pause_info("interrupt", "", &session, now, ""));
                }
                payload.status = if view.missing {
                    "missing".into()
                } else {
                    view.status.as_str().into()
                };
                view.error.clone_into(&mut payload.last_error);
                if view.cost_usd > 0.0 {
                    payload.cost_usd = view.cost_usd;
                }
                step.payload = payload::pack(&payload).into();
            }
            // A closed PR the run doesn't have yet isn't this session's
            // change: Omnigent also associates PRs by branch name, so a branch
            // name reused after an earlier PR closed brings that PR along. One
            // the run has keeps its state current.
            let known: Vec<String> = executor::pull_requests(run)
                .iter()
                .map(|p| p.url.clone())
                .collect();
            let detected: Vec<wg::PullRequest> = prs
                .prs
                .iter()
                .filter(|p| p.state != "closed" || known.contains(&p.url))
                .map(|p| wg::PullRequest {
                    url: p.url.clone(),
                    repo: p.repo.clone(),
                    number: p.number,
                    title: p.title.clone(),
                    state: p.state.clone(),
                    draft: p.draft,
                    ..Default::default()
                })
                .collect();
            artifact::merge_prs(
                run,
                &detected,
                wg::ArtifactSource::ARTIFACT_SOURCE_OMNIGENT,
                index,
            );
            let names: HashMap<String, String> = run
                .steps
                .iter()
                .find(|s| s.index == index)
                .and_then(executor::session_of)
                .map(|p| {
                    p.children
                        .into_iter()
                        .map(|c| (c.session_id, c.name))
                        .collect()
                })
                .unwrap_or_default();
            // Close the asks whose tool calls have ended first, so a later
            // turn's call with the same arguments gets its own item.
            self.expire_asks(root, run, &session, view.turns, pending.as_deref())
                .await?;
            for ask in asks {
                let sub_agent = ask.target.as_ref().map(|t| {
                    names
                        .get(t)
                        .cloned()
                        .unwrap_or_else(|| "a sub-agent".into())
                });
                let listed = Listed {
                    holder: &session,
                    turn: view.turns,
                    pending: pending.as_deref(),
                    resolved: &resolved,
                };
                self.raise_ask(root, run, index, &listed, &ask, sub_agent)
                    .await?;
            }
            if let Some(pending) = &pending {
                self.answered_elsewhere(root, run, &session, pending, &resolved)
                    .await?;
            }
            seen.sessions.insert(index, view);
        }
        if let Some(host) = &self.code_host
            && pass.is_multiple_of(self.config.poll_every.max(1))
        {
            let open: Vec<String> = executor::pull_requests(run)
                .iter()
                .filter(|p| p.state != "merged" && p.state != "closed" && host.handles(&p.url))
                .map(|p| p.url.clone())
                .collect();
            for url in open {
                match host.pull_request(&url).await {
                    Ok(status) => {
                        self.unknown_prs.lock().await.remove(&url);
                        artifact::merge_prs(
                            run,
                            &[artifact::from_status(&status)],
                            wg::ArtifactSource::ARTIFACT_SOURCE_CODE_HOST,
                            0,
                        );
                    }
                    Err(Error::NotFound(e)) => {
                        tracing::warn!(url, "code host: {e}");
                        self.unknown_prs.lock().await.insert(url);
                    }
                    Err(e) => tracing::warn!(url, "code host: {e}"),
                }
            }
        }
        // A review waits for the heads the code host will report (#434).
        if let Some(host) = &self.code_host {
            let unknown = self.unknown_prs.lock().await;
            seen.heads_pending = executor::pull_requests(run)
                .iter()
                .filter(|p| p.state != "merged" && p.state != "closed" && host.handles(&p.url))
                .filter(|p| p.head_sha.is_empty() && !unknown.contains(&p.url))
                .map(|p| p.url.clone())
                .collect();
        }
        self.group(node, run);
        let annotations = self.factory.annotations(&node.r#ref).await?;
        seen.verdicts = annotations
            .iter()
            .filter(|a| a.kind == wg::ReviewVerdict::TYPE_URL)
            .filter_map(|a| {
                a.payload
                    .as_option()
                    .and_then(|p| p.unpack_unchecked().ok())
            })
            .collect();
        if node.kind == schema::TASK {
            seen.annotations = annotations
                .into_iter()
                .filter(|a| a.kind == wg::Learning::TYPE_URL)
                .collect();
        }
        let items = self.factory.attention(Some(root), true).await?;
        // The run's asks and proposals, on whichever node they were raised.
        seen.inbox = items
            .iter()
            .filter(|a| a.run == run.r#ref && executor::waits_on(a))
            .cloned()
            .collect();
        seen.attention = items.into_iter().filter(|a| a.node == node.r#ref).collect();
        if node.kind == schema::PLAN && run.stage == executor::stage::FOLLOWING {
            for n in &self.factory.graph(root).await?.graph.nodes {
                seen.annotations.extend(
                    self.factory
                        .annotations(&n.r#ref)
                        .await?
                        .into_iter()
                        .filter(|a| {
                            a.kind == wg::Learning::TYPE_URL
                                || a.kind == wg::ReviewVerdict::TYPE_URL
                                || a.kind == wg::ProposalOutcome::TYPE_URL
                        }),
                );
            }
        }
        Ok(seen)
    }

    /// Let the task's hooks group and order its PRs.
    fn group(&self, node: &wg::Node, run: &mut wg::Run) {
        if node.kind != schema::TASK {
            return;
        }
        let task: wg::Task = executor::payload(node);
        let hooks: Vec<_> = task
            .extensions
            .iter()
            .filter_map(|e| {
                self.factory
                    .extensions()
                    .task_hook(&e.type_url)
                    .map(|h| (e, h))
            })
            .collect();
        if hooks.is_empty() {
            return;
        }
        let mut prs: Vec<wg::PullRequest> =
            executor::pull_requests(run).into_iter().cloned().collect();
        for (e, h) in hooks {
            h.group(e, &mut prs);
        }
        let mut others: Vec<wg::Artifact> = Vec::new();
        let mut by_url: BTreeMap<String, wg::Artifact> = BTreeMap::new();
        for a in run.artifacts.drain(..) {
            match &a.artifact {
                Some(wg::artifact::Artifact::PullRequest(p)) => {
                    by_url.insert(p.url.clone(), a);
                }
                _ => others.push(a),
            }
        }
        for pr in prs {
            if let Some(mut a) = by_url.remove(&pr.url) {
                a.artifact = Some(wg::artifact::Artifact::PullRequest(Box::new(pr)));
                run.artifacts.push(a);
            }
        }
        run.artifacts.extend(by_url.into_values());
        run.artifacts.extend(others);
    }

    /// Follow a session: open its stream (and snapshot it) if needed, then
    /// drain what arrived. While it runs or waits, the snapshot is read on
    /// every pass: its sub-agents' asks are listed only there.
    async fn follow(&self, session: &str) -> Seen {
        let now = self.now();
        let mut sessions = self.sessions.lock().await;
        let f = sessions.entry(session.to_owned()).or_default();
        if f.stream.is_none() {
            // The stream first, so nothing falls between it and the snapshot.
            match self.driver.events(session).await {
                Ok(stream) => f.stream = Some(stream),
                Err(Error::NotFound(_)) => {
                    f.view = SessionView {
                        missing: true,
                        ..Default::default()
                    };
                    return Seen {
                        view: f.view.clone(),
                        prs: f.prs.clone(),
                        asks: Vec::new(),
                        snapshot: None,
                        interrupt: false,
                        cancelled: None,
                        resolved: f.resolved.clone(),
                    };
                }
                Err(e) => tracing::warn!(session, "stream: {e}"),
            }
            f.stale = true;
        }
        if let Some(stream) = &mut f.stream {
            while let Some(next) = futures::FutureExt::now_or_never(stream.next()) {
                let Some(event) = next else {
                    f.stream = None;
                    break;
                };
                match event {
                    DriverEvent::TurnStarted => {
                        f.view.turns += 1;
                        f.view.idle_since = None;
                        f.cancelled = Some(false);
                        f.interrupted = false;
                    }
                    DriverEvent::Interrupted => f.interrupted = true,
                    DriverEvent::TurnCancelled => {
                        f.cancelled = Some(true);
                        f.interrupt |= std::mem::take(&mut f.interrupted);
                    }
                    DriverEvent::Status(status) => {
                        if status == SessionStatus::Idle {
                            f.view.idle_since.get_or_insert(now);
                            f.stale = true;
                        }
                        f.view.status = status;
                    }
                    DriverEvent::TurnFailed(e) => f.view.error = e,
                    DriverEvent::Ask(ask) => f.asks.push(*ask),
                    DriverEvent::AskResolved {
                        elicitation_id,
                        answered,
                    } => {
                        f.resolved.insert(elicitation_id, answered);
                    }
                    DriverEvent::PullRequests(prs) => {
                        f.view.prs_synced = prs.synced;
                        f.prs = prs;
                    }
                    DriverEvent::Disconnected => {
                        f.stream = None;
                        break;
                    }
                }
            }
        }
        let busy = matches!(
            f.view.status,
            SessionStatus::Running | SessionStatus::Waiting
        );
        // A failed session too: only the snapshot's `last_task_error` has
        // the error's code (the stream's failure carries the message), and a
        // credential failure holds the run rather than failing it.
        let failed = f.view.status == SessionStatus::Failed;
        let mut snapshot = None;
        if f.stale || busy || failed {
            match self.driver.snapshot(session).await {
                Ok(snap) => {
                    let idle = snap.status == SessionStatus::Idle;
                    f.view.error = snap.error_text();
                    f.view.status = snap.status.clone();
                    f.view.turns = f.view.turns.max(snap.turns);
                    f.view.cost_usd = snap.cost_usd;
                    f.view.missing = false;
                    if idle {
                        f.view.idle_since.get_or_insert(now);
                    }
                    for ask in &snap.asks {
                        if !f.asks.iter().any(|a| same_ask(a, ask, session)) {
                            f.asks.push(ask.clone());
                        }
                    }
                    snapshot = Some(snap);
                }
                Err(Error::NotFound(_)) => f.view.missing = true,
                Err(e) => tracing::warn!(session, "snapshot: {e}"),
            }
        }
        if f.stale {
            f.stale = false;
            match self.driver.pull_requests(session).await {
                Ok(prs) => {
                    f.view.prs_synced = prs.synced;
                    f.prs = prs;
                }
                Err(e) => tracing::debug!(session, "pull requests: {e}"),
            }
        }
        Seen {
            view: f.view.clone(),
            prs: f.prs.clone(),
            asks: std::mem::take(&mut f.asks),
            snapshot,
            interrupt: std::mem::take(&mut f.interrupt),
            cancelled: f.cancelled.take(),
            resolved: f.resolved.clone(),
        }
    }

    /// What people did in the step's session `holder` and the sub-agents
    /// that run under it, from their histories since the payload's
    /// cursors: messages and interrupts that aren't the factory's, and an
    /// archive it didn't make. A runner it didn't stop is an outage; one
    /// already lost (`was`, the run's outage on this session) stays one
    /// until the runner is back. A turn that failed on the model's
    /// credential is one too, until a retried turn ends otherwise.
    ///
    /// A call of the session's, or of a sub-agent's, that failed on a dead
    /// MCP client for the factory's server (`dead`) is one it wasn't
    /// restarted for yet.
    async fn detect_in(
        &self,
        holder: &str,
        snap: &SessionSnapshot,
        payload: &mut wg::OmnigentSession,
        found: &mut Found,
        was: Option<&wg::HostOutage>,
    ) {
        let Found {
            interventions: found,
            outages,
            dead,
        } = found;
        let now = self.now();
        let restarted = payload
            .mcp_restarted_at
            .as_option()
            .map_or(i64::MIN, |t| t.seconds);
        let stopped = payload.stopped;
        let mut lost_mcp = |failures: &[McpFailure]| {
            let latest = failures
                .iter()
                .rfind(|f| f.server == WORKGRAPH_MCP && f.created_at > restarted);
            if let Some(f) = latest
                && !stopped
                && !dead.iter().any(|d| d.holder == holder)
            {
                dead.push(DeadMcp {
                    holder: holder.into(),
                    failure: f.clone(),
                });
            }
        };
        lost_mcp(&snap.mcp_failures);
        let author = snap.initial_author();
        let guard = payload.factory_interrupt_at.as_option().map(|t| t.seconds);
        found.extend(detect(
            holder,
            &snap.items,
            author,
            guard,
            &mut payload.items_cursor,
        ));
        if snap.archived && !payload.archived {
            found.push(pause_info("archive", "", holder, now, ""));
        }
        // A running session whose runner the factory didn't stop has lost
        // it: its host went offline (a laptop sleeps), or the runner died.
        // That isn't a person stepping in. Omnigent records nobody for a
        // stop, and only the owner, the factory, may send one. A suspended
        // sandbox's idle session may have no runner either, and nothing
        // waits on it. Once lost, though, the session's status is whatever
        // it was when the runner went: an idle one isn't done, so the outage
        // lasts until the runner is back.
        //
        // A turn that failed on the model's credential (an expired token
        // during a laptop's DarkWake, #411) isn't the session failing
        // either: the host renews it. The run waits, as for an outage, and
        // the turn is retried. The hold lasts through the retried turn while
        // it runs; a turn that ends any other way ends it. Sleeping again
        // meanwhile keeps the hold: the session's status is still the failed
        // turn's.
        let held = was.is_some_and(|o| o.cause == OUTAGE_CREDENTIAL);
        let lost = was.is_some_and(|o| o.cause != OUTAGE_CREDENTIAL);
        let failed = snap.credential_failed();
        let retrying = held && snap.status == SessionStatus::Running && snap.runner_online;
        if !payload.stopped && (failed || retrying) {
            outages.push(Outage {
                record: wg::HostOutage {
                    session_id: holder.into(),
                    host_id: snap.host_id.clone().unwrap_or_default(),
                    host_online: snap.host_online,
                    since: timestamp(now).into(),
                    cause: OUTAGE_CREDENTIAL.into(),
                    error: if failed {
                        snap.error_text()
                    } else {
                        String::new()
                    },
                    ..Default::default()
                },
                failed,
            });
        } else if !snap.runner_online
            && !payload.stopped
            && (lost || matches!(snap.status, SessionStatus::Running | SessionStatus::Waiting))
        {
            outages.push(Outage {
                record: wg::HostOutage {
                    session_id: holder.into(),
                    host_id: snap.host_id.clone().unwrap_or_default(),
                    host_online: snap.host_online,
                    since: timestamp(now).into(),
                    ..Default::default()
                },
                failed: false,
            });
        }
        // The sub-agents a person may have messaged are the ones running.
        let busy: Vec<String> = payload
            .children
            .iter()
            .filter(|c| !c.archived && (c.status == "running" || c.status == "waiting"))
            .map(|c| c.session_id.clone())
            .collect();
        for id in busy {
            let child = match self.driver.snapshot(&id).await {
                Ok(child) => child,
                Err(e) => {
                    tracing::debug!(session = %id, "a sub-agent's snapshot: {e}");
                    continue;
                }
            };
            if let Some(c) = payload.children.iter_mut().find(|c| c.session_id == id) {
                found.extend(detect(
                    &id,
                    &child.items,
                    author,
                    guard,
                    &mut c.items_cursor,
                ));
            }
            // A sub-agent runs in its root's runner, whose MCP client it
            // shares: restarting the root's runner is what fixes it.
            lost_mcp(&child.mcp_failures);
        }
    }

    /// Restart each step session whose MCP client lost the factory's server
    /// (`dead`, #410): Omnigent's client doesn't reconnect once its
    /// connection fails, say while factory-server restarts, so every later
    /// workgraph call fails. Stopping the session and sending it a message
    /// starts a new runner, with a new client; the message counts as a
    /// follow-up. After [`MCP_RESTARTS`], one `stalled` item is raised
    /// instead.
    async fn relaunch_dead_mcp(
        &self,
        root: &str,
        run: &mut wg::Run,
        dead: Vec<DeadMcp>,
    ) -> Result<()> {
        let now = self.now();
        for DeadMcp { holder, failure } in dead {
            let Some(mut payload) = run
                .steps
                .iter()
                .filter_map(executor::session_of)
                .find(|p| p.session_id == holder)
            else {
                continue;
            };
            if payload.mcp_restarts >= MCP_RESTARTS {
                if !payload.mcp_raised {
                    tracing::warn!(run = %run.r#ref, session = %holder, tool = %failure.tool, "workgraph keeps failing after restarts: telling a person");
                    self.raise(
                        root,
                        run,
                        wg::AttentionKind::ATTENTION_KIND_STALLED,
                        format!(
                            "workgraph keeps failing in {holder} after {} restarts: {}: {}",
                            payload.mcp_restarts, failure.tool, failure.output
                        ),
                        None,
                    )
                    .await?;
                    payload.mcp_raised = true;
                }
            } else {
                tracing::info!(run = %run.r#ref, session = %holder, tool = %failure.tool, output = %failure.output, "the session's workgraph MCP is gone: restarting it");
                self.restart_with(&holder, MCP_LOST, &mut payload).await?;
                payload.mcp_restarts += 1;
                // Omnigent's clock stamps the failure: a restart is never
                // before it, so a clock ahead of ours doesn't count it again.
                let at = now.timestamp().max(failure.created_at);
                payload.mcp_restarted_at = Timestamp {
                    seconds: at,
                    ..Default::default()
                }
                .into();
            }
            if let Some(step) = run
                .steps
                .iter_mut()
                .find(|s| executor::session_of(s).is_some_and(|p| p.session_id == holder))
            {
                step.payload = payload::pack(&payload).into();
            }
        }
        Ok(())
    }

    /// Restart `session`: stop it and send it `text`, which starts a new
    /// runner, and count the message as a follow-up. Omnigent applies a
    /// stop after it answers, so the message waits up to
    /// [`Config::stop_settle`] for the runner to be gone. Should the stop
    /// still land after the message started its turn, and cancel it,
    /// [`Self::resend_cancelled`] sends the message again (#435).
    async fn restart_with(
        &self,
        session: &str,
        text: &str,
        payload: &mut wg::OmnigentSession,
    ) -> Result<()> {
        match self.driver.stop(session).await {
            Ok(()) | Err(Error::NotFound(_)) => {}
            Err(e) => tracing::warn!(session, "stopping: {e}"),
        }
        self.settle(session).await;
        let turns = self.turns_of(session).await;
        self.driver.send(session, text).await?;
        followed_up(payload, turns);
        payload.last_turn_cancelled = false;
        // The stop's interrupt is the factory's, not a person's.
        payload.factory_interrupt_at = timestamp(self.now()).into();
        text.clone_into(&mut payload.relaunch_message);
        payload.relaunch_resent = false;
        Ok(())
    }

    /// Wait, up to [`Config::stop_settle`], until `session`'s runner is
    /// gone after a stop.
    async fn settle(&self, session: &str) {
        let deadline = tokio::time::Instant::now() + self.config.stop_settle;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                tracing::debug!(session, "the stop hasn't shown yet: sending anyway");
                return;
            }
            match tokio::time::timeout(left, self.driver.snapshot(session)).await {
                Ok(Ok(snap)) if snap.runner_online => {}
                // Stopped, gone, or unreadable: nothing to wait for.
                Ok(_) => return,
                Err(_) => continue,
            }
            tokio::time::sleep(STOP_POLL.min(left)).await;
        }
    }

    /// A restarted session whose restart's turn has ended: if the stop
    /// cancelled it (it landed after the message, #435), send the message
    /// again, once, before the executor takes the session for done; the new
    /// runner is up, so without another stop. Otherwise the restart is over.
    async fn resend_cancelled(&self, run: &mut wg::Run, seen: &Observations) -> Result<()> {
        for step in &mut run.steps {
            if step.state.as_known() != Some(wg::StepState::STEP_STATE_ACTIVE) {
                continue;
            }
            let Some(mut payload) = executor::session_of(step) else {
                continue;
            };
            if payload.relaunch_message.is_empty() {
                continue;
            }
            let Some(view) = seen.sessions.get(&step.index) else {
                continue;
            };
            if !view.done(executor::turns_before(step)) {
                continue;
            }
            if payload.last_turn_cancelled && !payload.relaunch_resent {
                tracing::info!(run = %run.r#ref, session = %payload.session_id, "the restart's stop cancelled its turn: sending its message again");
                let text = payload.relaunch_message.clone();
                self.driver.send(&payload.session_id, &text).await?;
                followed_up(&mut payload, view.turns);
                payload.last_turn_cancelled = false;
                payload.relaunch_resent = true;
            } else {
                payload.relaunch_message.clear();
                payload.relaunch_resent = false;
            }
            step.payload = payload::pack(&payload).into();
        }
        Ok(())
    }

    /// Record the run's outage (`Run.offline`), or clear it once every
    /// runner is back. The outage keeps the time it started. A runner still
    /// gone [`OUTAGE_GRACE`] after its host is online has died: the step's
    /// session is stopped and told to carry on, which starts a new one, and
    /// that message counts as a follow-up.
    async fn record_outage(
        &self,
        root: &str,
        run: &mut wg::Run,
        outages: Vec<Outage>,
    ) -> Result<()> {
        let Some(Outage {
            record: mut outage,
            failed,
        }) = outages.into_iter().next()
        else {
            if let Some(was) = run.offline.as_option() {
                if was.cause == OUTAGE_CREDENTIAL {
                    tracing::info!(run = %run.r#ref, session = %was.session_id, retries = was.retries, "the retried turn didn't fail on the credential: carrying on");
                } else {
                    tracing::info!(run = %run.r#ref, session = %was.session_id, "the session's runner is back");
                }
            }
            run.offline = Default::default();
            return Ok(());
        };
        if outage.cause == OUTAGE_CREDENTIAL {
            return self.record_credential(root, run, outage, failed).await;
        }
        match run.offline.as_option() {
            Some(was) if was.session_id == outage.session_id && was.cause != OUTAGE_CREDENTIAL => {
                outage.since = was.since.clone();
            }
            _ => {
                tracing::info!(run = %run.r#ref, session = %outage.session_id, host = %outage.host_id, host_online = outage.host_online, "the session's runner is gone: waiting");
            }
        }
        let since = outage.since.as_option().map_or(0, |t| t.seconds);
        let dead =
            outage.host_online && self.now().timestamp() - since >= OUTAGE_GRACE.num_seconds();
        if !dead {
            run.offline = outage.into();
            return Ok(());
        }
        let Some(step) = run
            .steps
            .iter_mut()
            .find(|s| executor::session_of(s).is_some_and(|p| p.session_id == outage.session_id))
        else {
            run.offline = outage.into();
            return Ok(());
        };
        let mut payload = executor::session_of(step).expect("found by its session");
        tracing::info!(run = %run.r#ref, session = %outage.session_id, "the session's runner died: restarting it");
        self.restart_with(&outage.session_id, RUNNER_GONE, &mut payload)
            .await?;
        step.payload = payload::pack(&payload).into();
        run.offline = Default::default();
        Ok(())
    }

    /// Hold the run on a turn that failed on the model's credential
    /// (`Run.offline`, `cause: credential`), and retry the turn: at once
    /// when the host reconnects, else after [`CREDENTIAL_BACKOFF`],
    /// doubling up to [`CREDENTIAL_BACKOFF_MAX`]. The retry is a follow-up
    /// to the session, which starts a new turn; no attempt is spent. Once a
    /// retry fails on a host online for [`CREDENTIAL_GRACE`], one `stalled`
    /// item is raised; the run stays held and keeps retrying.
    async fn record_credential(
        &self,
        root: &str,
        run: &mut wg::Run,
        mut outage: wg::HostOutage,
        failed: bool,
    ) -> Result<()> {
        let now = self.now();
        let online_since = |online: bool, was: Option<&wg::HostOutage>| match was {
            _ if !online => Default::default(),
            Some(w) if w.host_online => w.host_online_since.clone(),
            _ => timestamp(now).into(),
        };
        let was = run
            .offline
            .as_option()
            .filter(|w| w.session_id == outage.session_id && w.cause == OUTAGE_CREDENTIAL)
            .cloned();
        let woke = was.as_ref().is_some_and(|w| !w.host_online) && outage.host_online;
        outage.host_online_since = online_since(outage.host_online, was.as_ref());
        match &was {
            Some(w) => {
                outage.since = w.since.clone();
                outage.retries = w.retries;
                outage.retry_at = w.retry_at.clone();
                outage.raised = w.raised;
                if outage.error.is_empty() {
                    outage.error.clone_from(&w.error);
                }
            }
            None => {
                tracing::info!(run = %run.r#ref, session = %outage.session_id, host = %outage.host_id, host_online = outage.host_online, error = %outage.error, "the turn failed on the model's credential: holding the run");
                outage.retry_at = timestamp(now + credential_backoff(0)).into();
            }
        }
        if !failed || !outage.host_online {
            run.offline = outage.into();
            return Ok(());
        }
        let online_for = outage
            .host_online_since
            .as_option()
            .map_or(0, |t| now.timestamp() - t.seconds);
        if outage.retries > 0 && !outage.raised && online_for >= CREDENTIAL_GRACE.num_seconds() {
            let host = if outage.host_id.is_empty() {
                format!("the host of {}", outage.session_id)
            } else {
                format!("the host {}", outage.host_id)
            };
            self.raise(
                root,
                run,
                wg::AttentionKind::ATTENTION_KIND_STALLED,
                format!(
                    "the model's credential keeps failing on {host}: {}",
                    outage.error
                ),
                None,
            )
            .await?;
            outage.raised = true;
        }
        let due = outage
            .retry_at
            .as_option()
            .is_none_or(|t| now.timestamp() >= t.seconds);
        if !(woke || due) {
            run.offline = outage.into();
            return Ok(());
        }
        let Some(step) = run
            .steps
            .iter_mut()
            .find(|s| executor::session_of(s).is_some_and(|p| p.session_id == outage.session_id))
        else {
            run.offline = outage.into();
            return Ok(());
        };
        let mut payload = executor::session_of(step).expect("found by its session");
        tracing::info!(run = %run.r#ref, session = %outage.session_id, retry = outage.retries + 1, woke, "retrying the turn that failed on the model's credential");
        let turns = self.turns_of(&outage.session_id).await;
        self.driver
            .send(&outage.session_id, CREDENTIAL_RETRY)
            .await?;
        followed_up(&mut payload, turns);
        step.payload = payload::pack(&payload).into();
        outage.retries += 1;
        outage.retry_at = timestamp(now + credential_backoff(outage.retries)).into();
        run.offline = outage.into();
        Ok(())
    }

    /// Raise `ask`, listed on the step's session, unless an item has it
    /// already: dedupe is on the session it belongs to and its id, or one it
    /// had before. An ask for the same tool call as an item's, in the same
    /// turn, whose id has left the pending list is that call's ask raised
    /// again (a runner reconnect does that, under a new id): the item takes
    /// the new id, and nothing new is raised.
    async fn raise_ask(
        &self,
        root: &str,
        run: &wg::Run,
        step: u32,
        listed: &Listed<'_>,
        ask: &Ask,
        sub_agent: Option<String>,
    ) -> Result<()> {
        let holder = listed.holder;
        let target = ask.target_or(holder);
        let items = self.factory.attention(Some(root), true).await?;
        let known = items.iter().filter_map(ask_detail).any(|d| {
            ask_target(&d) == target
                && (d.elicitation_id == ask.elicitation_id
                    || d.superseded_ids.contains(&ask.elicitation_id))
        });
        if known {
            return Ok(());
        }
        let again = items
            .into_iter()
            .filter(|a| a.run == run.r#ref && !a.applied)
            .filter_map(|a| ask_detail(&a).map(|d| (a, d)))
            .find(|(_, d)| {
                ask_holder(d) == holder
                    && same_call(d, ask, holder)
                    && (d.turn == 0 || d.turn == listed.turn)
                    && listed.gone(d)
            });
        if let Some((mut item, mut d)) = again {
            tracing::info!(item = %item.r#ref, was = %d.elicitation_id, now = %ask.elicitation_id, "the same tool call's ask, raised again");
            let was = std::mem::replace(&mut d.elicitation_id, ask.elicitation_id.clone());
            d.superseded_ids.push(was);
            d.gone_at = Default::default();
            item.detail = payload::pack(&d).into();
            self.factory
                .update_attention(root, &item, &self.who)
                .await?;
            return Ok(());
        }
        let questions = ask
            .questions
            .iter()
            .map(|q| wg::AskQuestion {
                question: q.question.clone(),
                header: q.header.clone(),
                multi_select: q.multi_select,
                options: q
                    .options
                    .iter()
                    .map(|(label, description)| wg::AskOption {
                        label: label.clone(),
                        description: description.clone(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            })
            .collect();
        let summary = match (&sub_agent, ask.questions.first()) {
            (_, Some(q)) if ask.questions.len() == 1 => q.question.clone(),
            (Some(name), _) => format!("{name}: {}", ask.message),
            _ => ask.message.clone(),
        };
        self.factory
            .raise_attention(
                wg::Attention {
                    kind: wg::AttentionKind::ATTENTION_KIND_ASK.into(),
                    node: run.node.clone(),
                    run: run.r#ref.clone(),
                    step,
                    summary,
                    detail: payload::pack(&wg::AskDetail {
                        session_id: target.into(),
                        elicitation_id: ask.elicitation_id.clone(),
                        message: ask.message.clone(),
                        tool: ask.tool.clone(),
                        target_session_id: target.into(),
                        holder_session_id: holder.into(),
                        mode: ask.mode.clone(),
                        requested_schema: ask.requested_schema.clone().and_then(to_struct).into(),
                        questions,
                        content_preview: ask.content_preview.clone(),
                        policy_name: ask.policy_name.clone(),
                        sub_agent: sub_agent.unwrap_or_default(),
                        phase: ask.phase.clone(),
                        turn: listed.turn,
                        ..Default::default()
                    })
                    .into(),
                    ..Default::default()
                },
                &self.who,
            )
            .await?;
        Ok(())
    }

    /// The run's open asks on `holder` that left its pending list without
    /// the factory resolving them. One someone answered (in Omnigent's own
    /// UI) is resolved with nobody named, and nothing is forwarded. One
    /// Omnigent withdrew, or that left without a word, gets `gone_at`: a
    /// reconnect raises the same call's ask again under a new id within
    /// seconds, which [`Self::raise_ask`] gives the item. One still gone
    /// after [`ASK_GONE_GRACE`] is closed as `expired`.
    async fn answered_elsewhere(
        &self,
        root: &str,
        run: &wg::Run,
        holder: &str,
        pending: &[Ask],
        resolved: &HashMap<String, bool>,
    ) -> Result<()> {
        let now = self.now();
        for mut item in self.factory.attention(Some(root), false).await? {
            if item.run != run.r#ref {
                continue;
            }
            let Some(mut d) = ask_detail(&item) else {
                continue;
            };
            if ask_holder(&d) != holder {
                continue;
            }
            if pending.iter().any(|a| {
                a.elicitation_id == d.elicitation_id && a.target_or(holder) == ask_target(&d)
            }) {
                if d.gone_at.as_option().is_some() {
                    d.gone_at = Default::default();
                    item.detail = payload::pack(&d).into();
                    self.factory
                        .update_attention(root, &item, &self.who)
                        .await?;
                }
                continue;
            }
            if resolved.get(&d.elicitation_id) == Some(&true) {
                tracing::info!(item = %item.r#ref, "the ask was answered elsewhere");
                close(&mut item, ANSWERED_ELSEWHERE, d);
                self.factory
                    .update_attention(root, &item, &self.who)
                    .await?;
                continue;
            }
            match d.gone_at.as_option().map(|t| t.seconds) {
                None => {
                    d.gone_at = timestamp(now).into();
                    item.detail = payload::pack(&d).into();
                }
                Some(since) if now.timestamp() - since >= ASK_GONE_GRACE.num_seconds() => {
                    tracing::info!(item = %item.r#ref, "the ask is gone, and wasn't raised again: closing it");
                    d.outcome = "Omnigent withdrew it, and it wasn't raised again".into();
                    close(&mut item, EXPIRED, d);
                }
                Some(_) => continue,
            }
            self.factory
                .update_attention(root, &item, &self.who)
                .await?;
        }
        Ok(())
    }

    /// Close the run's open asks on `holder` whose tool calls have ended:
    /// the holder has started a turn since the one that raised them (a
    /// blocked tool call holds its turn, and a message queues behind it).
    /// Each is cancelled in Omnigent, so the runner's leftover wait stops
    /// raising it again on every reconnect, and its item is `expired`.
    /// `cancel`, never `decline`: a decline interrupts the current turn.
    async fn expire_asks(
        &self,
        root: &str,
        run: &wg::Run,
        holder: &str,
        turns: u32,
        pending: Option<&[Ask]>,
    ) -> Result<()> {
        for mut item in self.factory.attention(Some(root), false).await? {
            if item.run != run.r#ref {
                continue;
            }
            let Some(mut d) = ask_detail(&item) else {
                continue;
            };
            if ask_holder(&d) != holder || d.turn == 0 || turns <= d.turn {
                continue;
            }
            let target = ask_target(&d).to_owned();
            let listed = pending.is_none_or(|p| {
                p.iter()
                    .any(|a| a.elicitation_id == d.elicitation_id && a.target_or(holder) == target)
            });
            if listed
                && let Err(e) = self
                    .driver
                    .resolve_ask(&target, &d.elicitation_id, AskAction::Cancel, None)
                    .await
            {
                tracing::warn!(item = %item.r#ref, "cancelling a stale ask: {e}");
            }
            tracing::info!(item = %item.r#ref, "the ask's tool call has ended: closing it");
            d.outcome = "its tool call ended before anyone answered".into();
            close(&mut item, EXPIRED, d);
            self.factory
                .update_attention(root, &item, &self.who)
                .await?;
        }
        Ok(())
    }

    async fn raise(
        &self,
        root: &str,
        run: &wg::Run,
        kind: wg::AttentionKind,
        summary: String,
        step: Option<u32>,
    ) -> Result<()> {
        let open = self.factory.attention(Some(root), false).await?;
        if open
            .iter()
            .any(|a| a.run == run.r#ref && a.kind.as_known() == Some(kind))
        {
            return Ok(());
        }
        self.factory
            .raise_attention(
                wg::Attention {
                    kind: kind.into(),
                    node: run.node.clone(),
                    run: run.r#ref.clone(),
                    step: step.unwrap_or_default(),
                    summary,
                    ..Default::default()
                },
                &self.who,
            )
            .await?;
        Ok(())
    }

    /// [`Self::raise`], once per run: not again after a person resolved the
    /// item either. `same` picks the run's items of `kind` that count.
    async fn raise_once(
        &self,
        root: &str,
        run: &wg::Run,
        kind: wg::AttentionKind,
        summary: String,
        same: impl Fn(&wg::Attention) -> bool,
    ) -> Result<()> {
        let all = self.factory.attention(Some(root), true).await?;
        if all
            .iter()
            .any(|a| a.run == run.r#ref && a.kind.as_known() == Some(kind) && same(a))
        {
            return Ok(());
        }
        self.factory
            .raise_attention(
                wg::Attention {
                    kind: kind.into(),
                    node: run.node.clone(),
                    run: run.r#ref.clone(),
                    summary,
                    ..Default::default()
                },
                &self.who,
            )
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply(
        &self,
        root: &str,
        node: &wg::Node,
        run: &mut wg::Run,
        choice: &wg::PlacementChoice,
        seen: &Observations,
        action: Action,
        retry: &mut Option<String>,
    ) -> Result<Applied> {
        match action {
            Action::StartSession {
                step,
                role,
                profile,
                prompt,
            } => {
                return self
                    .start_session(root, node, run, choice, &step, &role, &profile, prompt)
                    .await;
            }
            Action::SendMessage { step, text } => {
                let s = run
                    .steps
                    .iter_mut()
                    .find(|s| s.index == step)
                    .ok_or_else(|| Error::internal(format!("no step {step}")))?;
                let mut session = executor::session_of(s)
                    .ok_or_else(|| Error::internal(format!("step {step} has no session")))?;
                let turns = self.turns_of(&session.session_id).await;
                self.driver.send(&session.session_id, &text).await?;
                // The message starts a new runner.
                followed_up(&mut session, turns);
                s.payload = payload::pack(&session).into();
            }
            Action::StopSession { step } => {
                if let Some(s) = run.steps.iter_mut().find(|s| s.index == step) {
                    self.stop_step(s).await;
                }
            }
            Action::SetStep { step, state } => {
                if let Some(s) = run.steps.iter_mut().find(|s| s.index == step) {
                    s.state = state.into();
                    s.ended_at = if state == wg::StepState::STEP_STATE_ACTIVE {
                        Default::default()
                    } else {
                        Timestamp::now().into()
                    };
                }
            }
            Action::Wait { observed } => {
                let wait = wg::GateWait {
                    gate: node.r#ref.clone(),
                    observed,
                    checked_at: Timestamp::from_unix_secs(seen.now.timestamp()).into(),
                    ..Default::default()
                };
                let packed = payload::pack(&wait);
                match run
                    .steps
                    .iter_mut()
                    .find(|s| s.name == executor::step::GATE)
                {
                    Some(s) => {
                        let old = s
                            .payload
                            .as_option()
                            .and_then(|p| p.unpack_unchecked::<wg::GateWait>().ok());
                        // Re-checking isn't news; a new observation is.
                        if old.is_none_or(|o| o.observed != wait.observed) {
                            s.payload = packed.into();
                        }
                    }
                    None => {
                        let index = u32::try_from(run.steps.len()).unwrap_or(u32::MAX);
                        run.steps.push(wg::Step {
                            index,
                            kind: wg::StepKind::STEP_KIND_WAIT.into(),
                            state: wg::StepState::STEP_STATE_ACTIVE.into(),
                            name: executor::step::GATE.into(),
                            payload: packed.into(),
                            started_at: Timestamp::now().into(),
                            ..Default::default()
                        });
                    }
                }
            }
            Action::SetStage(stage) => run.stage = stage,
            Action::SetState(state) => {
                // Recorded before what follows is applied: the state may say
                // what's about to be sent.
                run.executor_state = state.into();
                run.updated_at = Timestamp::now().into();
                let (state, at) = (run.executor_state.clone(), run.updated_at.clone());
                self.factory
                    .update_run(root, &run.r#ref, &self.who, |stored| {
                        stored.executor_state = state.clone();
                        stored.updated_at = at.clone();
                        Ok(true)
                    })
                    .await?;
            }
            Action::RaiseAttention {
                kind,
                summary,
                step,
            } => {
                self.raise(root, run, kind, summary, step).await?;
            }
            Action::ResolveAttention { kind, resolution } => {
                self.resolve_run_items(root, &run.r#ref, &resolution, |k| k == Some(kind))
                    .await?;
            }
            Action::SubmitPlan { note } => {
                let mut by = Provenance::new(self.who.actor.clone(), "planning");
                by.run_ref = run.r#ref.clone();
                match self.factory.submit_plan(root, &note, &by).await {
                    Ok(_) => {}
                    // The plan moved on in between (approved, abandoned):
                    // the next pass sees where it is.
                    Err(e @ Error::FailedPrecondition(_)) => {
                        tracing::info!(root, run = %run.r#ref, "not submitting: {e}");
                    }
                    Err(e) => return Err(e),
                }
            }
            Action::Complete { node_done } => {
                // A run waiting for its merge that completes has merged: its
                // stage says so, not that it still waits. (Set here, not by
                // the executor, since a task hook may hold the completion.)
                if run.stage == executor::stage::AWAITING_MERGE
                    || run.stage == executor::stage::ESCALATED
                {
                    run.stage = executor::stage::MERGED.into();
                }
                runs::finish(run, wg::RunState::RUN_STATE_COMPLETED, "");
                if node_done {
                    self.factory
                        .set_phase(&node.r#ref, wg::Phase::PHASE_DONE, &self.who)
                        .await?;
                }
            }
            Action::Fail { reason } => {
                self.interrupt_active(run).await;
                runs::finish(run, wg::RunState::RUN_STATE_FAILED, &reason);
            }
            Action::Retry { reason } => {
                self.interrupt_active(run).await;
                runs::finish(run, wg::RunState::RUN_STATE_FAILED, &reason);
                *retry = Some(reason);
            }
        }
        Ok(Applied::Done)
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_session(
        &self,
        root: &str,
        node: &wg::Node,
        run: &mut wg::Run,
        choice: &wg::PlacementChoice,
        step_name: &str,
        role_name: &str,
        profile_name: &str,
        prompt: String,
    ) -> Result<Applied> {
        let index = u32::try_from(run.steps.len()).unwrap_or(u32::MAX);
        let registry = self.factory.registry();
        let profile_name = if role_name == role::EXECUTOR && !run.profile.is_empty() {
            run.profile.clone()
        } else {
            profile_name.to_owned()
        };
        let profile = registry.profile(&profile_name).cloned().ok_or_else(|| {
            Error::precondition(format!("profile {profile_name:?} isn't in the registry"))
        })?;
        let run_env = (!run.environment.is_empty())
            .then_some((node.r#ref.as_str(), run.environment.as_str()));
        let placements = self.factory.placements(root, choice, run_env).await?;
        let placement = placements
            .iter()
            .find(|p| p.node == node.r#ref && p.role == role_name)
            .ok_or_else(|| {
                Error::precondition(format!("nothing places the {role_name} of {}", node.r#ref))
            })?;
        if !placement.problem.is_empty() {
            return Err(Error::precondition(placement.problem.clone()));
        }
        // `decide` leaves the pick to the Decider, which isn't built yet: its
        // deterministic fallback is the first eligible environment.
        let env_name = if placement.environment.is_empty() {
            placement.eligible.first().cloned().unwrap_or_default()
        } else {
            placement.environment.clone()
        };
        let env = registry.environment(&env_name).cloned().ok_or_else(|| {
            Error::precondition(format!("no environment can run the {role_name}"))
        })?;
        if !self.take_place(run, &env).await {
            return Ok(Applied::Waiting);
        }
        let agent = self.driver.resolve_agent(&profile.agent).await?;
        let harness = (!profile.harness.is_empty())
            .then(|| profile.harness.clone())
            .or_else(|| agent.harness.clone());
        let mut task: wg::Task = executor::payload(node);
        if task.repo.is_empty() && node.kind == schema::TASK {
            // The plan's only repo, when the task names none.
            let plan: Option<wg::Plan> = self
                .factory
                .node(root)
                .await
                .ok()
                .filter(|n| n.kind == schema::PLAN)
                .map(|n| executor::payload(&n));
            if let Some(repo) = factory_core::repo::effective_repo(&task, plan.as_ref()) {
                task.repo = repo.to_owned();
            }
        }
        let repo_name = task.repo.rsplit('/').next().unwrap_or_default().to_owned();
        let base = if !task.base_branch.is_empty() {
            task.base_branch.clone()
        } else {
            registry
                .repo(&task.repo)
                .map(|r| r.default_branch.clone())
                .filter(|b| !b.is_empty())
                .unwrap_or_else(|| "main".into())
        };
        // A review's worktree, at the PR's head: the last open one's of the
        // task's repo with a known head (a stack's top).
        let reviewed = (role_name == role::REVIEWER)
            .then(|| {
                executor::pull_requests(run)
                    .into_iter()
                    .filter(|p| p.state != "merged" && p.state != "closed")
                    .filter(|p| p.repo.is_empty() || p.repo == task.repo)
                    .rfind(|p| !p.head_sha.is_empty())
                    .cloned()
            })
            .flatten();
        let branch = if task.repo.is_empty() {
            None
        } else if role_name == role::EXECUTOR {
            Some(format!("factory/{}-{}", short(&run.r#ref), run.attempt))
        } else if role_name == role::REVIEWER {
            Some(format!(
                "factory/review-{}-{}-{index}",
                short(&run.r#ref),
                run.attempt
            ))
        } else {
            None
        };
        let (target, host_type, host_id, provider, sandbox_profile, workspace) =
            match env.placement.as_option().and_then(|p| p.target.as_ref()) {
                Some(wg::placement::Target::Host(h)) => {
                    let hosts = self.driver.hosts().await?;
                    let host: HostInfo =
                        hosts.into_iter().find(|x| x.is(&h.host)).ok_or_else(|| {
                            Error::precondition(format!("Omnigent has no host {}", h.host))
                        })?;
                    if let Some(harness) = &harness {
                        host.check_harness(harness).map_err(Error::precondition)?;
                    }
                    let workspace = if repo_name.is_empty() {
                        h.workspace_root.clone()
                    } else {
                        format!("{}/{repo_name}", h.workspace_root.trim_end_matches('/'))
                    };
                    (
                        Target::Host {
                            host_id: host.id.clone(),
                            workspace: workspace.clone(),
                        },
                        "external",
                        host.id,
                        String::new(),
                        String::new(),
                        workspace,
                    )
                }
                Some(wg::placement::Target::Managed(m)) => {
                    let workspace = if task.repo.is_empty() {
                        String::new()
                    } else {
                        format!("https://github.com/{}.git#{base}", task.repo)
                    };
                    (
                        Target::Managed {
                            provider: m.provider.clone(),
                            sandbox_profile: m.sandbox_profile.clone(),
                            workspace: workspace.clone(),
                        },
                        "managed",
                        String::new(),
                        m.provider.clone(),
                        m.sandbox_profile.clone(),
                        workspace,
                    )
                }
                None => {
                    return Err(Error::precondition(format!(
                        "environment {} has no placement",
                        env.name
                    )));
                }
            };
        let labels = SessionLabels {
            graph: root.into(),
            node: node.r#ref.clone(),
            run: run.r#ref.clone(),
            step: index,
            revision: run.revision.clone(),
        };
        // A worktree of its own on a connected host, cut from a commit the
        // host fetches if it lacks it (the base branch's head now, or the
        // reviewed PR's), and a note on keeping it on its branch, which its
        // run's end deletes with it. A managed sandbox's workspace is a clone
        // at the base branch, with no branch of the factory's.
        let on_host = matches!(target, Target::Host { .. });
        let branch = branch.filter(|_| on_host || role_name == role::EXECUTOR);
        let scratch = on_host && branch.is_some() && role_name == role::REVIEWER;
        let base_ref = match (&branch, &reviewed) {
            (None, _) => String::new(),
            _ if !on_host => base.clone(),
            (Some(_), Some(pr)) if scratch => commit_ref(&pr.head_sha),
            (Some(_), _) => self.fresh_base(&task.repo, &base).await,
        };
        let prompt = match &branch {
            Some(branch) if scratch => {
                let at = match &reviewed {
                    Some(pr) => format!("the head of {} (`{}`)", pr.url, pr.head_sha),
                    None => format!("the head of `{base}`, not the PR's"),
                };
                prompt + &executor::task::review_worktree_note(branch, &at)
            }
            Some(branch) if on_host => prompt + &executor::task::worktree_note(branch, &base),
            _ => prompt,
        };
        let env_vars = factory_core::registry::session_env(&env, &profile);
        let request = SessionRequest {
            agent_id: agent.id.clone(),
            title: format!("{} · {step_name}", node.spec.title),
            labels: labels.clone(),
            target,
            branch: branch.clone(),
            base_branch: branch.as_ref().map(|_| base_ref.clone()),
            harness: (!profile.harness.is_empty()).then(|| profile.harness.clone()),
            model: (!profile.model.is_empty()).then(|| profile.model.clone()),
            reasoning_effort: (!profile.reasoning_effort.is_empty())
                .then(|| profile.reasoning_effort.clone()),
            mcp_registry_services: profile.mcp_registry_services.clone(),
            env: env_vars.clone(),
            prompt,
        };
        let created = self.driver.create_or_find(&request).await?;
        let session_id = created.session.id.clone();
        let spec = wg::ResolvedSessionSpec {
            profile: profile.name.clone(),
            agent_id: agent.id,
            agent_name: agent.name,
            agent_version: agent.version,
            harness: harness.unwrap_or_default(),
            model: profile.model.clone(),
            reasoning_effort: profile.reasoning_effort.clone(),
            host_type: host_type.into(),
            host_id,
            sandbox_provider: provider,
            sandbox_profile,
            workspace,
            branch: branch.unwrap_or_default(),
            base_branch: base,
            base_ref,
            scratch_branch: scratch,
            env: env_vars.into_iter().collect(),
            labels: labels.all().into_iter().collect(),
            environment: env.name.clone(),
            placement_source: placement.source,
            mcp_registry_services: profile.mcp_registry_services.clone(),
            ..Default::default()
        };
        run.steps.push(wg::Step {
            index,
            kind: wg::StepKind::STEP_KIND_SESSION.into(),
            state: wg::StepState::STEP_STATE_ACTIVE.into(),
            name: step_name.into(),
            payload: payload::pack(&wg::OmnigentSession {
                session_id: session_id.clone(),
                spec: spec.into(),
                status: created.session.status.as_str().into(),
                ..Default::default()
            })
            .into(),
            started_at: Timestamp::now().into(),
            ..Default::default()
        });
        run.session_id = session_id;
        run.waiting = Default::default();
        if run.state.as_known() == Some(wg::RunState::RUN_STATE_QUEUED) {
            run.state = wg::RunState::RUN_STATE_WORKING.into();
        }
        tracing::info!(run = %run.r#ref, step = index, session = %run.session_id, created = created.created, "session");
        Ok(Applied::Done)
    }

    /// Take a place for `run` in `env`, or put it in line for one. Returns
    /// whether the session may start.
    async fn take_place(&self, run: &mut wg::Run, env: &wg::Environment) -> bool {
        if env.max_sessions == 0 {
            return true;
        }
        let mut places = self.places.lock().await;
        match places.admit(run, &env.name, env.max_sessions) {
            runs::Admission::Admitted => {
                places.take(&run.r#ref, &env.name);
                true
            }
            runs::Admission::Waiting { ahead } => {
                let since = match run.waiting.as_option() {
                    Some(w) if w.environment == env.name => w.since.clone(),
                    _ => timestamp(self.now()).into(),
                };
                places.wait(&run.r#ref, &env.name, &since);
                if run
                    .waiting
                    .as_option()
                    .is_none_or(|w| w.environment != env.name)
                {
                    tracing::info!(run = %run.r#ref, environment = %env.name, ahead, "waiting for a place");
                }
                run.waiting = wg::PlaceWait {
                    environment: env.name.clone(),
                    since,
                    ..Default::default()
                }
                .into();
                false
            }
        }
    }

    /// Interrupt the sessions of the run's active steps, and note when.
    async fn interrupt_active(&self, run: &mut wg::Run) {
        let now = self.now();
        for step in &mut run.steps {
            if step.state.as_known() != Some(wg::StepState::STEP_STATE_ACTIVE) {
                continue;
            }
            let Some(mut s) = executor::session_of(step) else {
                continue;
            };
            if s.status == "failed" || s.status == "missing" || s.archived {
                continue;
            }
            if let Err(e) = self.driver.interrupt(&s.session_id).await {
                tracing::debug!(session = %s.session_id, "interrupt: {e}");
                continue;
            }
            s.factory_interrupt_at = timestamp(now).into();
            step.payload = payload::pack(&s).into();
        }
    }

    /// A canceled run still has active steps: interrupt their sessions,
    /// close them, and archive the sessions.
    async fn interrupt_canceled(&self, root: &str, mut run: wg::Run) -> Result<()> {
        let before = run.clone();
        self.interrupt_active(&mut run).await;
        runs::finish(&mut run, wg::RunState::RUN_STATE_CANCELED, "");
        self.end_sessions(root, &mut run, false).await;
        self.write_back(root, &before, run).await.map(drop)
    }

    /// A `stalled` item resolved with `drop`: drop its node, so the plan can
    /// finish without it, and cancel the node's run if it's still live.
    async fn drop_node(&self, root: &str, item: &wg::Attention) -> Result<()> {
        if !item.run.is_empty() {
            let mut canceled = false;
            let run = self
                .factory
                .update_run(root, &item.run, &self.who, |run| {
                    canceled = runs::is_live(run);
                    if canceled {
                        run.state = wg::RunState::RUN_STATE_CANCELED.into();
                        run.error = "canceled: its node was dropped".into();
                        run.pause = Default::default();
                    }
                    Ok(canceled)
                })
                .await?;
            if canceled {
                self.interrupt_canceled(root, run).await?;
            }
        }
        let by = Provenance::new(item.resolved_by.clone(), "attention");
        self.factory
            .set_phase(&item.node, wg::Phase::PHASE_DROPPED, &by)
            .await?;
        tracing::info!(root, node = %item.node, "dropped by a person");
        Ok(())
    }

    /// A `cleanup` item accepted: delete the run's kept sessions with their
    /// worktrees and branches. Returns whether all are gone; an offline
    /// host's wait for a later pass, and a gone host's are left
    /// (`HOST_GONE`).
    async fn delete_kept(&self, root: &str, run_ref: &str) -> Result<bool> {
        let mut run = self.factory.run(root, run_ref).await?;
        let before = run.clone();
        let hosts = self.host_list().await;
        let now = self.now();
        let mut done = true;
        let mut changed = false;
        for step in &mut run.steps {
            let Some(mut s) = executor::session_of(step) else {
                continue;
            };
            if s.cleanup.as_known() != Some(wg::SessionCleanup::SESSION_CLEANUP_KEPT) {
                continue;
            }
            match host_seen(hosts.as_deref(), &mut s, now) {
                HostSeen::Online => {
                    if self.delete_session(&mut s).await {
                        s.cleanup = wg::SessionCleanup::SESSION_CLEANUP_DELETED.into();
                    } else {
                        done = false;
                    }
                }
                HostSeen::Gone => {
                    tracing::info!(session = %s.session_id, host = %host_of(&s), "the worktree's host is gone: leaving it");
                    s.cleanup = wg::SessionCleanup::SESSION_CLEANUP_HOST_GONE.into();
                }
                HostSeen::Away => {
                    tracing::info!(session = %s.session_id, host = %host_of(&s), "cleanup waits for the host to come back online");
                    done = false;
                }
            }
            step.payload = payload::pack(&s).into();
            changed = true;
        }
        if changed {
            self.write_back(root, &before, run).await?;
        }
        Ok(done)
    }

    /// The hosts Omnigent lists; `None` when they can't be listed, which
    /// tells nothing about any host.
    async fn host_list(&self) -> Option<Vec<HostInfo>> {
        match self.driver.hosts().await {
            Ok(hosts) => Some(hosts),
            Err(e) => {
                tracing::warn!("listing hosts: {e}");
                None
            }
        }
    }

    /// Whether `s`'s worktree holds nothing the remote lacks (#437): its tree
    /// clean, and HEAD in one of `heads` (the run's PRs' head commits), in
    /// `origin/<branch>`, or in `origin/<base_branch>`, the branch it was cut
    /// from (a change already on it, #450). Omnigent deletes a branch with
    /// `git branch -D`, so only [`Verdict::Clean`] deletes: anything it
    /// can't tell (no workspace API, no base the host has) is
    /// [`Verdict::Unknown`].
    async fn worktree_verdict(&self, s: &wg::OmnigentSession, heads: &[String]) -> Verdict {
        let Some(spec) = s.spec.as_option() else {
            return Verdict::Unknown;
        };
        let mut bases: Vec<String> = heads.to_vec();
        bases.push(format!("origin/{}", spec.branch));
        if !spec.base_branch.is_empty() && spec.base_branch != spec.branch {
            bases.push(format!("origin/{}", spec.base_branch));
        }
        let mut compared = false;
        for base in bases {
            match self.driver.worktree_state(&s.session_id, &base).await {
                Ok(Some(state)) if state.clean_on_base() => {
                    tracing::info!(session = %s.session_id, base, head = %state.head, "the worktree is clean and on the remote: deleting it");
                    return Verdict::Clean;
                }
                // Uncommitted changes: no base has them.
                Ok(Some(state)) if state.changed > 0 => {
                    tracing::info!(session = %s.session_id, changed = state.changed, "the worktree has uncommitted changes: keeping it");
                    return Verdict::Changes;
                }
                Ok(Some(_)) => compared = true,
                Ok(None) => {}
                Err(Error::FailedPrecondition(why)) => {
                    let host = host_of(s).to_owned();
                    let first = self
                        .no_workspace_api
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(host.clone());
                    if first {
                        tracing::warn!(session = %s.session_id, host, "reading the worktree: {why}");
                    } else {
                        tracing::debug!(session = %s.session_id, host, "reading the worktree: {why}");
                    }
                    return Verdict::Unknown;
                }
                Err(e) => {
                    tracing::debug!(session = %s.session_id, "reading the worktree: {e}");
                    return Verdict::Unknown;
                }
            }
        }
        if compared {
            tracing::info!(session = %s.session_id, "the worktree has commits that aren't on the remote: keeping it");
            Verdict::Changes
        } else {
            Verdict::Unknown
        }
    }

    /// Write `run` back after this pass's slow work, on top of the run as
    /// stored now ([`runs::rebase`]): `before` is the run as the pass read
    /// it. Returns the run as written.
    async fn write_back(&self, root: &str, before: &wg::Run, run: wg::Run) -> Result<wg::Run> {
        let run_ref = run.r#ref.clone();
        self.factory
            .update_run(root, &run_ref, &self.who, |stored| {
                *stored = runs::rebase(stored, before, run.clone());
                Ok(true)
            })
            .await
    }

    /// `RetryRun` asked for the next attempt of a live run: end this one
    /// (interrupt, archive), then queue the next.
    /// Whether a requested retry waits: one of the run's sub-agents is
    /// busy (as just observed), and the retry was asked for less than
    /// [`RETRY_DRAIN_GRACE`] ago. A busy step session alone doesn't hold it:
    /// interrupting that is what a retry does.
    fn drains(&self, run: &wg::Run) -> bool {
        let Some(at) = run
            .retry_requested_at
            .as_option()
            .and_then(|t| DateTime::<Utc>::from_timestamp(t.seconds, 0))
        else {
            return false;
        };
        let busy = run
            .steps
            .iter()
            .filter(|s| s.state.as_known() == Some(wg::StepState::STEP_STATE_ACTIVE))
            .any(executor::sub_agents_busy);
        if busy && self.now() - at < RETRY_DRAIN_GRACE {
            tracing::debug!(run = %run.r#ref, "retry waits for a busy sub-agent");
            return true;
        }
        false
    }

    async fn retry_requested(&self, root: &str, before: &wg::Run, mut run: wg::Run) -> Result<()> {
        let reason = std::mem::take(&mut run.retry_requested);
        self.interrupt_active(&mut run).await;
        runs::finish(&mut run, wg::RunState::RUN_STATE_FAILED, &reason);
        self.end_sessions(root, &mut run, false).await;
        run.updated_at = Timestamp::now().into();
        let run = self.write_back(root, before, run).await?;
        runs::queue_run(
            &self.factory,
            root,
            &run.node,
            &run.executor,
            &run.profile,
            &run.environment,
            &self.who,
        )
        .await?;
        tracing::info!(run = %run.r#ref, "retrying: {reason}");
        Ok(())
    }

    /// The run has ended: clean up its sessions ([`cleanup_for`]), each
    /// step's sub-agents (recorded first, since an archived child leaves the
    /// list) before the step's own. `node_done` says a run of its node has
    /// completed, so every PR it had is merged. Updates the payloads; the
    /// caller records the run. Returns whether anything changed. What can't
    /// be done yet (an offline host, a failed call) is marked pending and
    /// tried again on a later pass.
    async fn end_sessions(&self, root: &str, run: &mut wg::Run, node_done: bool) -> bool {
        let mut changed = false;
        let mut done = true;
        if let Err(e) = self.close_run_items(root, run).await {
            tracing::warn!(run = %run.r#ref, "closing its items: {e}");
            done = false;
        }
        let settled = prs_settled(run);
        let heads = pr_heads(run);
        let mut hosts: Option<Option<Vec<HostInfo>>> = None;
        let now = self.now();
        for step in &mut run.steps {
            let Some(mut s) = executor::session_of(step) else {
                continue;
            };
            if s.session_id.is_empty() {
                continue;
            }
            let mut how = cleanup_for(&s, settled || node_done);
            let finished = match s.cleanup.as_known() {
                Some(wg::SessionCleanup::SESSION_CLEANUP_DELETED) => true,
                Some(wg::SessionCleanup::SESSION_CLEANUP_KEPT) => how != Cleanup::Delete,
                Some(wg::SessionCleanup::SESSION_CLEANUP_ARCHIVED) => true,
                Some(wg::SessionCleanup::SESSION_CLEANUP_HOST_GONE) => true,
                // From before cleanups were recorded: archived is done.
                Some(wg::SessionCleanup::SESSION_CLEANUP_UNSPECIFIED) | None => s.archived,
                Some(wg::SessionCleanup::SESSION_CLEANUP_PENDING) => false,
            };
            if finished {
                continue;
            }
            let before = s.clone();
            // A worktree with nothing the remote lacks goes, open PR or not.
            if how == Cleanup::Keep && self.worktree_verdict(&s, &heads).await == Verdict::Clean {
                how = Cleanup::Delete;
            }
            let cleaned = match how {
                Cleanup::Archive => self
                    .archive_session(&mut s)
                    .await
                    .then_some(wg::SessionCleanup::SESSION_CLEANUP_ARCHIVED),
                Cleanup::Keep => self
                    .archive_session(&mut s)
                    .await
                    .then_some(wg::SessionCleanup::SESSION_CLEANUP_KEPT),
                Cleanup::Delete => {
                    if hosts.is_none() {
                        hosts = Some(self.host_list().await);
                    }
                    let listed = hosts.as_ref().and_then(Option::as_deref);
                    match host_seen(listed, &mut s, now) {
                        HostSeen::Online => self
                            .delete_session(&mut s)
                            .await
                            .then_some(wg::SessionCleanup::SESSION_CLEANUP_DELETED),
                        HostSeen::Gone => {
                            tracing::info!(session = %s.session_id, host = %host_of(&s), "the worktree's host is gone: leaving it");
                            Some(wg::SessionCleanup::SESSION_CLEANUP_HOST_GONE)
                        }
                        HostSeen::Away => {
                            tracing::info!(session = %s.session_id, host = %host_of(&s), "cleanup waits for the host to come back online");
                            None
                        }
                    }
                }
            };
            match cleaned {
                Some(state) => s.cleanup = state.into(),
                None => {
                    s.cleanup = wg::SessionCleanup::SESSION_CLEANUP_PENDING.into();
                    done = false;
                }
            }
            if s != before {
                step.payload = payload::pack(&s).into();
                changed = true;
            }
        }
        let key = (root.to_owned(), run.r#ref.clone());
        let mut cleanup = self.cleanup.lock().await;
        if done {
            cleanup.remove(&key);
        } else {
            cleanup.insert(key);
        }
        changed
    }

    /// Record `s`'s children, then archive them, deepest first, and `s`
    /// itself. Returns whether everything is archived.
    async fn archive_session(&self, s: &mut wg::OmnigentSession) -> bool {
        if !self.refresh_children(s).await {
            return false;
        }
        let mut done = true;
        for (id, _) in unarchived(s) {
            match self.driver.archive(&id).await {
                Ok(()) | Err(Error::NotFound(_)) => {
                    if id == s.session_id {
                        s.archived = true;
                    } else if let Some(c) = s.children.iter_mut().find(|c| c.session_id == id) {
                        c.archived = true;
                    }
                }
                Err(e) => {
                    tracing::warn!(session = %id, "archiving: {e}");
                    done = false;
                }
            }
        }
        done
    }

    /// Delete `s` with its worktree and branch. Its children go first,
    /// deepest first: Omnigent keeps a worktree any other session works in,
    /// an archived one too, and a child works in its root's. Returns whether
    /// `s` is gone.
    async fn delete_session(&self, s: &mut wg::OmnigentSession) -> bool {
        if !self.refresh_children(s).await {
            return false;
        }
        let children: Vec<String> = s
            .children
            .iter()
            .rev()
            .filter(|c| !c.deleted)
            .map(|c| c.session_id.clone())
            .collect();
        for id in children {
            match self.driver.delete(&id, false).await {
                Ok(()) | Err(Error::NotFound(_)) => {
                    if let Some(c) = s.children.iter_mut().find(|c| c.session_id == id) {
                        c.deleted = true;
                        c.archived = true;
                    }
                }
                Err(e) => {
                    tracing::warn!(session = %id, "deleting a sub-agent's session: {e}");
                    return false;
                }
            }
        }
        match self.driver.delete(&s.session_id, true).await {
            Ok(()) | Err(Error::NotFound(_)) => {
                s.archived = true;
                true
            }
            Err(e) => {
                tracing::warn!(session = %s.session_id, "deleting the session with its worktree and branch: {e}");
                false
            }
        }
    }

    /// What a connected host's new worktree for `repo` is cut from: the
    /// head of `branch` on the code host now, as a commit Omnigent fetches
    /// when the host lacks it ([`commit_ref`]). Without a code host, or when
    /// it can't say, `origin/<branch>`, which Omnigent fetches only when the
    /// host has none, so it may be stale (#398).
    async fn fresh_base(&self, repo: &str, branch: &str) -> String {
        if let Some(host) = &self.code_host {
            match host.branch_head(repo, branch).await {
                Ok(Some(sha)) => return commit_ref(&sha),
                Ok(None) => tracing::warn!(repo, branch, "the code host has no such branch"),
                Err(e) => tracing::warn!(repo, branch, "reading the branch's head: {e}"),
            }
        }
        format!("origin/{branch}")
    }

    /// While the step's session is idle, read each of its unarchived
    /// sub-agents' own status (into `view.sub_agents`, and over the listing
    /// in `children`): the listing's can lag the session's, and an idle
    /// holder is when the executors decide whether its tree is done (#434).
    /// One that can't be read counts as running for this pass.
    async fn read_sub_agents(
        &self,
        view: &mut SessionView,
        children: &mut Option<Vec<ChildSession>>,
        recorded: &[wg::SubSession],
    ) {
        let mut ids: Vec<String> = recorded
            .iter()
            .filter(|c| !c.archived && !c.deleted)
            .map(|c| c.session_id.clone())
            .collect();
        for c in children.iter().flatten() {
            let archived = recorded
                .iter()
                .any(|r| r.session_id == c.id && (r.archived || r.deleted));
            if !archived && !ids.contains(&c.id) {
                ids.push(c.id.clone());
            }
        }
        for id in ids {
            let status = match self.driver.snapshot(&id).await {
                Ok(snap) if snap.archived => continue,
                Ok(snap) => snap.status,
                Err(Error::NotFound(_)) => continue,
                Err(e) => {
                    tracing::debug!(session = %id, "a sub-agent's status: {e}");
                    SessionStatus::Running
                }
            };
            if let Some(c) = children.iter_mut().flatten().find(|c| c.id == id) {
                c.status = status.clone();
            }
            view.sub_agents.insert(id, status);
        }
    }

    /// The turns `session` has started: what a follow-up's turn comes
    /// after. Read from Omnigent too, as the step may not have been followed
    /// lately (an implementer's while its change was reviewed, when a
    /// sub-agent finishing can wake it, #434).
    async fn turns_of(&self, session: &str) -> u32 {
        let followed = self
            .sessions
            .lock()
            .await
            .get(session)
            .map_or(0, |f| f.view.turns);
        match self.driver.snapshot(session).await {
            Ok(snap) => followed.max(snap.turns),
            Err(e) => {
                tracing::debug!(session, "turns: {e}");
                followed
            }
        }
    }

    /// Re-read `s`'s children into its payload. False if they can't be
    /// read (a gone session has none).
    async fn refresh_children(&self, s: &mut wg::OmnigentSession) -> bool {
        match self.driver.children(&s.session_id).await {
            Ok(children) => {
                record_children(s, &children, self.now());
                true
            }
            Err(Error::NotFound(_)) => true,
            Err(e) => {
                tracing::warn!(session = %s.session_id, "children: {e}");
                false
            }
        }
    }

    /// The start-up sweep over one graph: the unarchived sessions of runs
    /// that aren't live, each logged, and archived with
    /// [`SessionSweep::Archive`]. Their children are recorded first. A
    /// canceled run with active steps is left to the pass, which interrupts
    /// it before it archives. Returns what it found, in the order it's
    /// archived.
    pub async fn sweep(&self, root: &str, mode: SessionSweep) -> Result<Vec<Swept>> {
        let archive = mode == SessionSweep::Archive;
        let mut found = Vec::new();
        if mode == SessionSweep::Off {
            return Ok(found);
        }
        for mut run in self.factory.runs(root).await? {
            if runs::is_live(&run) || has_active(&run) {
                continue;
            }
            let read = run.clone();
            let mut changed = false;
            for step in &mut run.steps {
                let Some(mut s) = executor::session_of(step) else {
                    continue;
                };
                if s.archived || s.session_id.is_empty() {
                    continue;
                }
                let before = s.clone();
                if !self.refresh_children(&mut s).await {
                    continue;
                }
                for (id, status) in unarchived(&s) {
                    found.push(Swept {
                        run: run.r#ref.clone(),
                        step: step.index,
                        session: id.clone(),
                        status: status.clone(),
                    });
                    if archive {
                        tracing::info!(run = %run.r#ref, step = step.index, session = %id, status, "sweep: archiving a session of an ended run");
                    } else {
                        tracing::info!(run = %run.r#ref, step = step.index, session = %id, status, "sweep: would archive a session of an ended run");
                    }
                }
                if archive {
                    self.archive_session(&mut s).await;
                }
                if s != before {
                    step.payload = payload::pack(&s).into();
                    changed = true;
                }
            }
            if changed {
                self.write_back(root, &read, run).await?;
            }
        }
        Ok(found)
    }

    // --- resolutions ----------------------------------------------------

    /// Apply a person's decision on a submitted plan's approval item, made
    /// in the inbox (`ResolveAttention`) rather than through `ApprovePlan`
    /// or `ReturnPlan`. Only a store failure is worth another pass: a plan
    /// that can't start goes back to its planner with the reason.
    async fn decide_submission(&self, root: &str, item: &wg::Attention) -> Result<()> {
        let state = self.factory.plan_state(root).await?;
        if lifecycle::phase(&state) != wg::PlanPhase::PLAN_PHASE_SUBMITTED
            || state.approval != item.r#ref
        {
            // Decided another way already, or withdrawn by a write.
            return Ok(());
        }
        let by = Provenance::new(item.resolved_by.clone(), "attention");
        if item.resolution == "decline" {
            let notes = if item.comment.trim().is_empty() {
                "Declined without notes."
            } else {
                item.comment.as_str()
            };
            self.factory
                .return_plan(root, Some(&state.submitted_revision), notes, &by)
                .await?;
            return Ok(());
        }
        match self
            .factory
            .approve_plan(root, &state.submitted_revision, &Default::default(), &by)
            .await
        {
            Ok(_) => Ok(()),
            Err(e @ (Error::FailedPrecondition(_) | Error::MissingRepo(_))) => {
                tracing::warn!(root, "approving the plan: {e}");
                self.factory
                    .return_plan(
                        root,
                        Some(&state.submitted_revision),
                        &format!("Approved, but it couldn't start: {e}"),
                        &by,
                    )
                    .await?;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    async fn apply_resolutions(&self, root: &str) -> Result<()> {
        for mut item in self.factory.attention(Some(root), true).await? {
            if !item.resolved || item.applied {
                continue;
            }
            let kind = item.kind.as_known();
            match (kind, item.resolution.as_str()) {
                (Some(wg::AttentionKind::ATTENTION_KIND_ASK), resolution) => {
                    // An ask on a run that has ended has nobody to answer:
                    // its sessions are archived.
                    let live = self
                        .factory
                        .run(root, &item.run)
                        .await
                        .is_ok_and(|r| runs::is_live(&r));
                    let resolution = resolution.to_owned();
                    if live && let Err(e) = self.answer(root, &mut item, &resolution).await {
                        tracing::warn!(item = %item.r#ref, "forwarding the answer: {e}");
                        continue;
                    }
                }
                (_, "retry") if !item.run.is_empty() => {
                    let retried = match self.factory.run(root, &item.run).await {
                        Ok(run) => {
                            runs::retry(&self.factory, root, &run, "retried by a person", &self.who)
                                .await
                        }
                        Err(e) => Err(e),
                    };
                    // A retry that fails (the node has a live run already)
                    // stays to try again, and holds up nothing else.
                    if let Err(e) = retried {
                        tracing::warn!(item = %item.r#ref, "retrying: {e}");
                        continue;
                    }
                }
                (Some(wg::AttentionKind::ATTENTION_KIND_INTERVENTION), "resume") => {
                    if let Err(e) = self.resume(root, &item.run).await {
                        tracing::warn!(item = %item.r#ref, "resuming: {e}");
                        continue;
                    }
                }
                (Some(wg::AttentionKind::ATTENTION_KIND_INTERVENTION), "cancel") => {
                    let mut canceled = false;
                    let run = self
                        .factory
                        .update_run(root, &item.run, &self.who, |run| {
                            canceled = runs::is_live(run);
                            if canceled {
                                run.state = wg::RunState::RUN_STATE_CANCELED.into();
                                run.error = "canceled after a person stepped in".into();
                                run.pause = Default::default();
                            }
                            Ok(canceled)
                        })
                        .await?;
                    if canceled {
                        self.interrupt_canceled(root, run).await?;
                    }
                }
                (Some(wg::AttentionKind::ATTENTION_KIND_REVIEW_ESCALATION), "take_over")
                    if !item.run.is_empty() =>
                {
                    if let Err(e) = self.take_over(root, &item.run).await {
                        tracing::warn!(item = %item.r#ref, "taking over: {e}");
                        continue;
                    }
                }
                (Some(wg::AttentionKind::ATTENTION_KIND_STALLED), "drop")
                    if !item.node.is_empty() =>
                {
                    if let Err(e) = self.drop_node(root, &item).await {
                        tracing::warn!(item = %item.r#ref, "dropping the node: {e}");
                        continue;
                    }
                }
                (Some(wg::AttentionKind::ATTENTION_KIND_CLEANUP), "accept")
                    if !item.run.is_empty() =>
                {
                    match self.delete_kept(root, &item.run).await {
                        Ok(true) => {}
                        // An offline host, or a failed call: the next pass
                        // tries again.
                        Ok(false) => continue,
                        Err(e) => {
                            tracing::warn!(item = %item.r#ref, "deleting the kept worktrees: {e}");
                            continue;
                        }
                    }
                }
                (Some(wg::AttentionKind::ATTENTION_KIND_PROPOSAL), "accept" | "decline") => {
                    // Only a store failure is worth another pass: a draft the
                    // graph refuses is recorded on the item.
                    if let Err(e) = self.apply_proposal(root, &mut item).await {
                        tracing::warn!(item = %item.r#ref, "applying the proposal: {e}");
                        continue;
                    }
                }
                // A submitted plan's approval: accepting it approves and
                // starts the plan, with the default placements; declining it
                // returns the plan with the comment as its notes (#192).
                (Some(wg::AttentionKind::ATTENTION_KIND_APPROVAL), "accept" | "decline")
                    if lifecycle::is_submission(&item, root) =>
                {
                    if let Err(e) = self.decide_submission(root, &item).await {
                        tracing::warn!(item = %item.r#ref, "deciding the plan: {e}");
                        continue;
                    }
                }
                (Some(wg::AttentionKind::ATTENTION_KIND_APPROVAL), "accept") => {
                    let state = self.factory.graph(root).await?;
                    if state.approved.as_deref() != Some(state.revision.as_str()) {
                        let by = Provenance::new(item.resolved_by.clone(), "attention");
                        match self.factory.approve(root, &state.revision, &by).await {
                            Ok(_) => {}
                            // The revision can't be approved as it is: say
                            // why on the item, and wait for the plan to change.
                            Err(e @ Error::MissingRepo(_)) => {
                                tracing::warn!(root, "approving: {e}");
                                let mut detail: wg::AmendmentDetail = item
                                    .detail
                                    .as_option()
                                    .and_then(|a| a.unpack_unchecked().ok())
                                    .unwrap_or_default();
                                detail.outcome = format!("couldn't approve: {e}");
                                item.detail = payload::pack(&detail).into();
                            }
                            Err(e) => {
                                tracing::warn!(root, "approving: {e}");
                                continue;
                            }
                        }
                    }
                }
                _ => {}
            }
            item.applied = true;
            self.factory
                .update_attention(root, &item, &self.who)
                .await?;
        }
        Ok(())
    }

    /// Act on a resolved proposal. Accepting one with a draft (or with a
    /// draft in its `content`) adds the task, and the amendment policies
    /// take it from there; accepting one without adds nothing, and the item
    /// says so. The outcome goes on the proposer's node as a
    /// `ProposalOutcome`, for the planner's next stage report, when it added
    /// a task or has a comment.
    async fn apply_proposal(&self, root: &str, item: &mut wg::Attention) -> Result<()> {
        let mut detail = factory_core::proposal::detail(item).unwrap_or_default();
        let accepted = item.resolution == "accept";
        if accepted {
            match factory_core::proposal::draft(detail.draft.as_option(), item.content.as_option())
            {
                None => detail.outcome = "nothing to add".into(),
                Some(draft) => match self.add_proposed(root, item, &draft).await {
                    Ok(added) => detail.added = added,
                    Err(e @ Error::Internal(_)) => return Err(e),
                    Err(e) => {
                        tracing::warn!(item = %item.r#ref, "adding the proposed task: {e}");
                        detail.outcome = format!("couldn't add the task: {e}");
                    }
                },
            }
            item.detail = payload::pack(&detail).into();
        }
        let comment = item.comment.trim();
        if detail.added.is_empty() && comment.is_empty() {
            return Ok(());
        }
        let recorded = self
            .factory
            .annotations(&item.node)
            .await?
            .iter()
            .filter(|a| a.kind == wg::ProposalOutcome::TYPE_URL)
            .filter_map(|a| {
                a.payload
                    .as_option()?
                    .unpack_unchecked::<wg::ProposalOutcome>()
                    .ok()
            })
            .any(|o| o.attention == item.r#ref);
        if !recorded {
            let outcome = wg::ProposalOutcome {
                attention: item.r#ref.clone(),
                accepted,
                added: detail.added.clone(),
                comment: comment.into(),
                ..Default::default()
            };
            self.factory
                .annotate(
                    &item.node,
                    wg::ProposalOutcome::TYPE_URL,
                    Some(payload::pack(&outcome)),
                    &self.who,
                )
                .await?;
        }
        Ok(())
    }

    /// Add an accepted proposal's task: under the proposer's parent (the
    /// root's, under the root), after the proposer (`blocked_by` it, and
    /// `discovered_from` it). Labelled with the item's ref, so a pass that
    /// failed halfway finds the task instead of adding a second one.
    async fn add_proposed(
        &self,
        root: &str,
        item: &wg::Attention,
        draft: &wg::TaskDraft,
    ) -> Result<String> {
        let state = self.factory.graph(root).await?;
        let proposer = item.node.as_str();
        let existing = state.graph.nodes.iter().find(|n| {
            n.metadata
                .as_option()
                .and_then(|m| m.labels.get(factory_core::proposal::LABEL))
                == Some(&item.r#ref)
        });
        let added = match existing {
            Some(n) => n.r#ref.clone(),
            None => {
                let parent = if proposer == root {
                    root.to_owned()
                } else {
                    state
                        .graph
                        .edges
                        .iter()
                        .find(|e| e.kind == schema::CHILD_OF && e.from == proposer)
                        .map(|e| e.to.clone())
                        .unwrap_or_else(|| root.to_owned())
                };
                let task = wg::Task {
                    repo: draft.repo.clone(),
                    base_branch: draft.base_branch.clone(),
                    ..Default::default()
                };
                let by = if item.resolved_by.is_empty() {
                    self.who.clone()
                } else {
                    Provenance::new(item.resolved_by.clone(), "proposal")
                };
                self.factory
                    .create_node(
                        Some(&parent),
                        schema::TASK,
                        payload::spec(&draft.title, &draft.body, &task),
                        HashMap::from([(
                            factory_core::proposal::LABEL.to_owned(),
                            item.r#ref.clone(),
                        )]),
                        &by,
                    )
                    .await?
                    .r#ref
            }
        };
        if proposer != root {
            for kind in [schema::BLOCKED_BY, schema::DISCOVERED_FROM] {
                let has = state
                    .graph
                    .edges
                    .iter()
                    .any(|e| e.kind == kind && e.from == added && e.to == proposer);
                if !has {
                    let edge = wg::Edge {
                        kind: kind.into(),
                        from: added.clone(),
                        to: proposer.into(),
                        ..Default::default()
                    };
                    self.factory.add_edge(&edge, &self.who).await?;
                }
            }
        }
        tracing::info!(root, item = %item.r#ref, task = %added, "a proposal added a task");
        Ok(added)
    }

    /// Send an ASK's resolution to the session that asked. A comment on an
    /// accept goes to it as a message. A decline cancels the asking turn,
    /// and with it the holder's tools (a sub-agent runs in its parent's
    /// runner), so the holder is stopped and told, and the message counts
    /// as a follow-up: the executor waits for the turn it starts.
    ///
    /// Only to a call that is still waiting: Omnigent accepts an answer to
    /// an id it no longer has (`202`) and does nothing with it. An ask that
    /// isn't pending (nor raised again under a new id), or whose holder has
    /// started a turn since, belongs to a call that has ended. Nothing is
    /// sent but a `cancel` for a leftover wait, the item says so, and an
    /// accept tells the holder it came too late.
    async fn answer(&self, root: &str, item: &mut wg::Attention, resolution: &str) -> Result<()> {
        let mut detail = ask_detail(item).unwrap_or_default();
        let (target, holder) = (
            ask_target(&detail).to_owned(),
            ask_holder(&detail).to_owned(),
        );
        let (action, content) = match resolution {
            "accept" => (AskAction::Accept, item.content.as_option().map(from_struct)),
            "decline" => (AskAction::Decline, None),
            _ => (AskAction::Cancel, None),
        };
        let tool = if detail.tool.is_empty() {
            "the tool call".to_owned()
        } else {
            detail.tool.clone()
        };
        let within = if detail.sub_agent.is_empty() {
            String::new()
        } else {
            format!(" in {}", detail.sub_agent)
        };
        let snap = match self.driver.snapshot(&holder).await {
            Ok(snap) => snap,
            // Gone already, with its session.
            Err(Error::NotFound(e)) => {
                tracing::info!(item = %item.r#ref, "the ask is gone: {e}");
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let current = snap
            .asks
            .iter()
            .find(|a| a.elicitation_id == detail.elicitation_id && a.target_or(&holder) == target)
            .or_else(|| {
                snap.asks.iter().find(|a| {
                    same_call(&detail, a, &holder)
                        && (detail.turn == 0 || snap.turns == detail.turn)
                })
            })
            .map(|a| a.elicitation_id.clone());
        let ended = detail.turn > 0 && snap.turns > detail.turn;
        let id = match current {
            Some(id) if !ended => id,
            leftover => {
                tracing::info!(item = %item.r#ref, "the ask's tool call had ended: not sending the {resolution}");
                if let Some(id) = leftover
                    && let Err(e) = self
                        .driver
                        .resolve_ask(&target, &id, AskAction::Cancel, None)
                        .await
                {
                    tracing::warn!(item = %item.r#ref, "cancelling a stale ask: {e}");
                }
                detail.outcome =
                    format!("its tool call had ended, so the {resolution} wasn't sent");
                item.detail = payload::pack(&detail).into();
                let active = self.factory.run(root, &item.run).await.is_ok_and(|r| {
                    r.steps.iter().any(|s| {
                        s.index == item.step
                            && s.state.as_known() == Some(wg::StepState::STEP_STATE_ACTIVE)
                    })
                });
                if action == AskAction::Accept && active {
                    let text = format!(
                        "Operator approved {tool}{within}, but that call had already ended. Run it again if it's still needed."
                    );
                    self.message_step(root, &item.run, item.step, &holder, &text, false)
                        .await?;
                }
                return Ok(());
            }
        };
        if id != detail.elicitation_id {
            let was = std::mem::replace(&mut detail.elicitation_id, id.clone());
            detail.superseded_ids.push(was);
            item.detail = payload::pack(&detail).into();
        }
        match self.driver.resolve_ask(&target, &id, action, content).await {
            Ok(()) => {}
            // Gone already: answered elsewhere, or its session is.
            Err(Error::NotFound(e)) => {
                tracing::info!(item = %item.r#ref, "the ask is gone: {e}");
                return Ok(());
            }
            Err(e) => return Err(e),
        }
        let comment = item.comment.trim();
        match action {
            AskAction::Accept if !comment.is_empty() => {
                if let Err(e) = self
                    .driver
                    .send(&target, &format!("Operator on {tool}: {comment}"))
                    .await
                {
                    tracing::warn!(item = %item.r#ref, "sending the comment: {e}");
                }
            }
            AskAction::Decline => {
                // A comment that ends a sentence already gets no second stop.
                let comment = if comment.is_empty() {
                    ".".to_owned()
                } else if comment.ends_with(['.', '!', '?']) {
                    format!(": {comment}")
                } else {
                    format!(": {comment}.")
                };
                let text = format!(
                    "Operator declined {tool}{within}{comment} Don't retry it; carry on another way, or propose."
                );
                self.restart(root, &item.run, item.step, &holder, &text)
                    .await?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Stop the step's session, whose turn was cancelled, and send it
    /// `text`: the message starts a new runner, with its tools. Counted as
    /// a follow-up, so the executor reads the session as done only after
    /// that turn.
    async fn restart(
        &self,
        root: &str,
        run_ref: &str,
        step: u32,
        session: &str,
        text: &str,
    ) -> Result<()> {
        self.message_step(root, run_ref, step, session, text, true)
            .await
    }

    /// Send the step's session `text`, after stopping it if `stop`, and count
    /// the message as one of its follow-ups.
    async fn message_step(
        &self,
        root: &str,
        run_ref: &str,
        step: u32,
        session: &str,
        text: &str,
        stop: bool,
    ) -> Result<()> {
        if stop {
            match self.driver.stop(session).await {
                Ok(()) | Err(Error::NotFound(_)) => {}
                Err(e) => tracing::warn!(session, "stopping: {e}"),
            }
            self.settle(session).await;
        }
        let turns = self.turns_of(session).await;
        self.driver.send(session, text).await?;
        self.factory
            .update_run(root, run_ref, &self.who, |run| {
                let Some(s) = run.steps.iter_mut().find(|s| s.index == step) else {
                    return Ok(false);
                };
                let Some(mut payload) = executor::session_of(s) else {
                    return Ok(false);
                };
                if payload.session_id != session {
                    return Ok(false);
                }
                followed_up(&mut payload, turns);
                payload.last_turn_cancelled = false;
                s.payload = payload::pack(&payload).into();
                run.updated_at = Timestamp::now().into();
                Ok(true)
            })
            .await?;
        Ok(())
    }

    /// Let a paused run carry on. If its step's session's last turn was
    /// cancelled (by the person's interrupt, or a declined ask), its runner
    /// has no tools: it's stopped and told to carry on first, and that
    /// message counts as a follow-up.
    async fn resume(&self, root: &str, run_ref: &str) -> Result<()> {
        let run = self.factory.run(root, run_ref).await?;
        if run.state.as_known() != Some(wg::RunState::RUN_STATE_PAUSED) {
            return Ok(());
        }
        let holder = run
            .steps
            .iter()
            .rev()
            .filter(|s| s.state.as_known() == Some(wg::StepState::STEP_STATE_ACTIVE))
            .find_map(|s| executor::session_of(s).map(|p| (s.index, p)));
        if let Some((index, payload)) = holder
            && payload.last_turn_cancelled
            && !payload.archived
        {
            self.restart(root, run_ref, index, &payload.session_id, RESUMED)
                .await?;
        }
        self.factory
            .update_run(root, run_ref, &self.who, |run| {
                run.state = wg::RunState::RUN_STATE_WORKING.into();
                run.pause = Default::default();
                run.updated_at = Timestamp::now().into();
                Ok(true)
            })
            .await?;
        tracing::info!(run = %run_ref, "resumed");
        Ok(())
    }

    /// A run has ended: its open items that only mean something while it's
    /// live ([`executor::closes_with_run`]: asks, its intervention, gates,
    /// its merge and review escalation) resolve themselves, `merged` if it
    /// completed and `dismiss` otherwise.
    async fn close_run_items(&self, root: &str, run: &wg::Run) -> Result<()> {
        self.resolve_run_items(
            root,
            &run.r#ref,
            executor::closing_resolution(run),
            executor::closes_with_run,
        )
        .await
    }

    /// Resolve `run_ref`'s open items whose kind `which` picks with
    /// `resolution`, as applied and with nobody named.
    async fn resolve_run_items(
        &self,
        root: &str,
        run_ref: &str,
        resolution: &str,
        which: impl Fn(Option<wg::AttentionKind>) -> bool,
    ) -> Result<()> {
        for mut item in self.factory.attention(Some(root), false).await? {
            if item.run != run_ref || !which(item.kind.as_known()) {
                continue;
            }
            item.resolved = true;
            item.resolution = resolution.into();
            item.resolved_at = Timestamp::now().into();
            item.applied = true;
            self.factory
                .update_attention(root, &item, &self.who)
                .await?;
        }
        Ok(())
    }

    /// Stop a step's session, if it's running: its runner ends and its
    /// transcript stays. Stopping only frees the sandbox, so a failure costs
    /// nothing but the sandbox's idle time. Returns whether it's stopped.
    async fn stop_step(&self, step: &mut wg::Step) -> bool {
        let Some(mut session) = executor::session_of(step) else {
            return false;
        };
        if session.stopped || session.archived {
            return true;
        }
        match self.driver.stop(&session.session_id).await {
            Ok(()) | Err(Error::NotFound(_)) => {
                session.stopped = true;
                for child in &mut session.children {
                    child.stopped = true;
                }
                step.payload = payload::pack(&session).into();
                true
            }
            Err(e) => {
                tracing::warn!(session = %session.session_id, "stopping: {e}");
                false
            }
        }
    }

    /// A review escalation taken over: a person has the PRs. The
    /// implementing session stops, so no agent pushes to them, and the run
    /// waits on the merge (`awaiting_merge`), with no more review rounds;
    /// it completes when the person merges.
    async fn take_over(&self, root: &str, run_ref: &str) -> Result<()> {
        let mut run = self.factory.run(root, run_ref).await?;
        if !runs::is_live(&run) || run.stage != executor::stage::ESCALATED {
            return Ok(());
        }
        let mut stopped = None;
        if let Some(step) = run
            .steps
            .iter_mut()
            .rev()
            .find(|s| s.name == executor::step::IMPLEMENT)
            && self.stop_step(step).await
        {
            stopped = Some((step.index, step.payload.clone()));
        }
        self.factory
            .update_run(root, run_ref, &self.who, |stored| {
                if !runs::is_live(stored) || stored.stage != executor::stage::ESCALATED {
                    return Ok(false);
                }
                stored.stage = executor::stage::AWAITING_MERGE.into();
                if let Some((index, payload)) = &stopped
                    && let Some(s) = stored.steps.iter_mut().find(|s| s.index == *index)
                {
                    s.payload = payload.clone();
                }
                stored.updated_at = Timestamp::now().into();
                Ok(true)
            })
            .await?;
        tracing::info!(run = %run_ref, "taken over by a person: awaiting the merge");
        Ok(())
    }
}

/// What a person did in `session`'s history since `cursor`: a message
/// that isn't the factory's (`author` sent the initial input), or an
/// interrupt that isn't (with no factory interrupt in the minute before).
/// Moves the cursor past what it read.
fn detect(
    session: &str,
    items: &[SessionItem],
    author: &str,
    factory_interrupt: Option<i64>,
    cursor: &mut String,
) -> Vec<wg::PauseInfo> {
    let start = items
        .iter()
        .position(|i| i.id == *cursor)
        .map_or(0, |at| at + 1);
    let mut found = Vec::new();
    for item in &items[start..] {
        if item.created_by == author {
            continue;
        }
        let at = Utc
            .timestamp_opt(item.created_at, 0)
            .single()
            .unwrap_or_default();
        if item.text.starts_with(INTERRUPTED) {
            if !guarded(factory_interrupt, item.created_at) {
                found.push(pause_info("interrupt", &item.created_by, session, at, ""));
            }
        } else if item.user_authored && !item.text.starts_with("[System:") {
            let detail: String = item.text.chars().take(120).collect();
            found.push(pause_info(
                "message",
                &item.created_by,
                session,
                at,
                &detail,
            ));
        }
    }
    if let Some(last) = items.last() {
        last.id.clone_into(cursor);
    }
    found
}

/// Whether the factory interrupted in the minute before `at`.
fn guarded(factory_interrupt: Option<i64>, at: i64) -> bool {
    factory_interrupt.is_some_and(|f| f <= at && at - f <= 60)
}

fn pause_info(
    signal: &str,
    actor: &str,
    session: &str,
    at: DateTime<Utc>,
    detail: &str,
) -> wg::PauseInfo {
    wg::PauseInfo {
        signal: signal.into(),
        actor: actor.into(),
        session_id: session.into(),
        at: timestamp(at).into(),
        detail: detail.into(),
        ..Default::default()
    }
}

/// How often a restart polls for its stop to show ([`Config::stop_settle`]).
const STOP_POLL: Duration = Duration::from_millis(250);

/// What a resumed run's restarted session is told.
const RESUMED: &str = "An operator resumed the run; carry on with the task";

/// What a session whose runner died is told when it's restarted.
const RUNNER_GONE: &str = "The session's runner went away; carry on with the task";

/// What a session whose turn failed on the model's credential is told when
/// the turn is retried.
pub const CREDENTIAL_RETRY: &str = "The model's credential failed while the host was away; it \
should be renewed now, so carry on with the task";

/// What a session whose MCP client lost the factory's server is told when
/// it's restarted.
pub const MCP_LOST: &str = "The session lost its connection to the workgraph MCP server, and \
was restarted to get it back. Call the workgraph tools that failed again, then carry on with \
the task";

/// A step's session whose MCP client lost the factory's server: one of its
/// calls, or a sub-agent's, failed on it.
struct DeadMcp {
    holder: String,
    failure: McpFailure,
}

/// What observing a run collects: people stepping in, outages, dead MCP
/// clients.
#[derive(Default)]
struct Found {
    interventions: Vec<wg::PauseInfo>,
    outages: Vec<Outage>,
    dead: Vec<DeadMcp>,
}

/// A session the run waits out, as `detect_in` found it: its record, and
/// whether its turn has failed (on the credential) rather than running a
/// retry.
struct Outage {
    record: wg::HostOutage,
    failed: bool,
}

/// The wait before the turn is retried, after `retries` retries.
fn credential_backoff(retries: u32) -> chrono::Duration {
    let wait = CREDENTIAL_BACKOFF * 2i32.saturating_pow(retries.min(8));
    wait.min(CREDENTIAL_BACKOFF_MAX)
}

/// How an ask answered outside the factory is resolved.
const ANSWERED_ELSEWHERE: &str = "answered_elsewhere";

/// How an ask whose tool call ended unanswered is resolved.
const EXPIRED: &str = "expired";

/// Where an ask is listed: on the step's session `holder`, in its `turn`,
/// with its `pending` list when the snapshot was read this pass, and what
/// its stream said left the list (`resolved`).
struct Listed<'a> {
    holder: &'a str,
    turn: u32,
    pending: Option<&'a [Ask]>,
    resolved: &'a HashMap<String, bool>,
}

impl Listed<'_> {
    /// Whether the item's ask has left the pending list.
    fn gone(&self, d: &wg::AskDetail) -> bool {
        d.gone_at.as_option().is_some()
            || self.resolved.get(&d.elicitation_id) == Some(&false)
            || self.pending.is_some_and(|p| {
                !p.iter().any(|a| {
                    a.elicitation_id == d.elicitation_id
                        && a.target_or(self.holder) == ask_target(d)
                })
            })
    }
}

/// Close an ask item the factory resolves itself, with nothing forwarded.
fn close(item: &mut wg::Attention, resolution: &str, detail: wg::AskDetail) {
    item.resolved = true;
    item.resolution = resolution.into();
    item.resolved_at = Timestamp::now().into();
    item.applied = true;
    item.detail = payload::pack(&detail).into();
}

/// Whether an item's ask and `ask`, listed on `holder`, are for the same
/// tool call: Omnigent gives a call's ask a new id each time it raises it,
/// and nothing else that names the call, so it's the session that asked,
/// the policy and phase, the prompt and the call's arguments.
fn same_call(d: &wg::AskDetail, ask: &Ask, holder: &str) -> bool {
    ask_target(d) == ask.target_or(holder)
        && d.tool == ask.tool
        && d.policy_name == ask.policy_name
        && d.phase == ask.phase
        && d.message == ask.message
        && d.content_preview == ask.content_preview
        && d.questions
            .iter()
            .map(|q| &q.question)
            .eq(ask.questions.iter().map(|q| &q.question))
}

/// An ASK item's detail.
/// The revision an amendment's `approval` is about; `None` for one raised
/// before `AmendmentDetail`, or by a planning run.
fn amendment_revision(item: &wg::Attention) -> Option<String> {
    item.detail
        .as_option()
        .filter(|d| d.type_url == wg::AmendmentDetail::TYPE_URL)
        .and_then(|d| d.unpack_unchecked::<wg::AmendmentDetail>().ok())
        .map(|d| d.revision)
}

/// Record what the run waits on in the inbox (`Run.inbox`), or clear it.
/// A run that has ended waits on nothing.
fn record_inbox(run: &mut wg::Run, seen: &Observations) {
    let open: Vec<String> = if runs::is_live(run) {
        executor::open_inbox(seen, run)
            .iter()
            .map(|a| a.r#ref.clone())
            .collect()
    } else {
        Vec::new()
    };
    if open.is_empty() {
        run.inbox = Default::default();
        return;
    }
    let since = run
        .inbox
        .as_option()
        .and_then(|w| w.since.as_option().cloned())
        .unwrap_or_else(|| timestamp(seen.now));
    run.inbox = wg::InboxWait {
        items: open,
        since: since.into(),
        ..Default::default()
    }
    .into();
}

/// Whether accepting the approval item couldn't approve its revision.
fn refused_approval(item: &wg::Attention) -> bool {
    item.detail
        .as_option()
        .filter(|d| d.type_url == wg::AmendmentDetail::TYPE_URL)
        .and_then(|d| d.unpack_unchecked::<wg::AmendmentDetail>().ok())
        .is_some_and(|d| !d.outcome.is_empty())
}

fn ask_detail(item: &wg::Attention) -> Option<wg::AskDetail> {
    if item.kind.as_known() != Some(wg::AttentionKind::ATTENTION_KIND_ASK) {
        return None;
    }
    Some(
        item.detail
            .as_option()
            .and_then(|d| d.unpack_unchecked::<wg::AskDetail>().ok())
            .unwrap_or_default(),
    )
}

/// The session an ask is resolved on; an item from before the field has
/// only `session_id`.
fn ask_target(d: &wg::AskDetail) -> &str {
    if d.target_session_id.is_empty() {
        &d.session_id
    } else {
        &d.target_session_id
    }
}

/// The step's session an ask is listed on.
fn ask_holder(d: &wg::AskDetail) -> &str {
    if d.holder_session_id.is_empty() {
        &d.session_id
    } else {
        &d.holder_session_id
    }
}

/// Whether two asks listed on `holder` are the same: the same id on the
/// same session.
fn same_ask(a: &Ask, b: &Ask, holder: &str) -> bool {
    a.elicitation_id == b.elicitation_id && a.target_or(holder) == b.target_or(holder)
}

fn to_struct(
    map: serde_json::Map<String, serde_json::Value>,
) -> Option<buffa_types::google::protobuf::Struct> {
    serde_json::from_value(serde_json::Value::Object(map)).ok()
}

/// A `Struct` as JSON. A `Struct` keeps every number as a double, so whole
/// ones come back as integers, as they were sent.
fn from_struct(
    s: &buffa_types::google::protobuf::Struct,
) -> serde_json::Map<String, serde_json::Value> {
    fn whole(v: serde_json::Value) -> serde_json::Value {
        use serde_json::Value;
        match v {
            Value::Number(n) => match n.as_f64() {
                // Exactly representable, so the cast loses nothing.
                #[allow(clippy::cast_possible_truncation)]
                Some(f) if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 => {
                    Value::from(f as i64)
                }
                _ => Value::Number(n),
            },
            Value::Array(a) => Value::Array(a.into_iter().map(whole).collect()),
            Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, whole(v))).collect()),
            other => other,
        }
    }
    match serde_json::to_value(s).map(whole) {
        Ok(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    }
}

/// Whether any of the run's steps is still active.
fn has_active(run: &wg::Run) -> bool {
    run.steps
        .iter()
        .any(|s| s.state.as_known() == Some(wg::StepState::STEP_STATE_ACTIVE))
}

/// The session's unarchived children, deepest first, then the session
/// itself: (id, status), in the order they're archived.
/// How a canceled node's `stalled` item starts ([`Reconciler::resolve_canceled`]).
const CANCELED_SUMMARY: &str = "canceled with no retry, and ";

/// What a run's end does with one of its sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cleanup {
    /// Archive it: it has no worktree of its own.
    Archive,
    /// Archive it and keep its worktree and branch, which may hold work
    /// that isn't on the remote.
    Keep,
    /// Delete it with its worktree and branch.
    Delete,
}

/// How `s` is cleaned up: a session in a worktree of its own (a connected
/// host's, for a branch) is deleted with it once `settled` (every PR the run
/// had is merged or closed, or a run of the node completed), and kept until
/// then; a review's, on a scratch branch, is deleted anyway. Anything else
/// is archived.
fn cleanup_for(s: &wg::OmnigentSession, settled: bool) -> Cleanup {
    let Some(spec) = s.spec.as_option() else {
        return Cleanup::Archive;
    };
    if spec.host_type == "managed" || spec.host_id.is_empty() || spec.branch.is_empty() {
        Cleanup::Archive
    } else if settled || spec.scratch_branch {
        Cleanup::Delete
    } else {
        Cleanup::Keep
    }
}

/// How long a worktree's host may be offline before its cleanup takes it
/// as gone (#438): a laptop away over a long weekend is still coming back.
pub const HOST_GONE_AFTER: chrono::Duration = chrono::Duration::days(7);

/// What the factory knows of a worktree's host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostSeen {
    Online,
    /// Offline, or not known to be either (the hosts couldn't be listed).
    Away,
    /// Omnigent no longer lists it, or it has been offline for
    /// [`HOST_GONE_AFTER`].
    Gone,
}

/// `s`'s host as `hosts` (Omnigent's list, `None` when it couldn't be read)
/// has it, at `now`. Records when it was first seen offline
/// (`host_offline_since`), and clears that once it's back.
fn host_seen(
    hosts: Option<&[HostInfo]>,
    s: &mut wg::OmnigentSession,
    now: DateTime<Utc>,
) -> HostSeen {
    let Some(hosts) = hosts else {
        return HostSeen::Away;
    };
    let host = host_of(s).to_owned();
    match hosts.iter().find(|h| h.id == host) {
        None => HostSeen::Gone,
        Some(h) if h.online => {
            s.host_offline_since = Default::default();
            HostSeen::Online
        }
        Some(_) => {
            let since = match s.host_offline_since.as_option() {
                Some(t) => t.seconds,
                None => {
                    s.host_offline_since = timestamp(now).into();
                    now.timestamp()
                }
            };
            if now.timestamp() - since >= HOST_GONE_AFTER.num_seconds() {
                HostSeen::Gone
            } else {
                HostSeen::Away
            }
        }
    }
}

/// The host `s` worked on; empty for none.
fn host_of(s: &wg::OmnigentSession) -> &str {
    s.spec.as_option().map_or("", |x| x.host_id.as_str())
}

/// `s`'s worktree, as a person reads it.
/// A `cleanup` item's summary: the kept worktrees that have changes, and
/// those the factory couldn't read.
fn cleanup_summary(changes: &[String], unknown: &[String]) -> String {
    let mut why = Vec::new();
    if !changes.is_empty() {
        why.push(format!(
            "{} has changes (uncommitted, or commits that aren't on its PRs, its branch or the \
             branch it was cut from)",
            changes.join(", ")
        ));
    }
    if !unknown.is_empty() {
        why.push(format!(
            "the factory couldn't tell whether {} has any, as its host is offline or Omnigent's \
             workspace API can't read it",
            unknown.join(", ")
        ));
    }
    format!(
        "the plan has ended, and a worktree is kept: {}. Accept to delete the worktree and its \
         branch, or dismiss to keep them",
        why.join("; ")
    )
}

fn describe(s: &wg::OmnigentSession) -> String {
    let branch = s.spec.as_option().map_or("", |x| x.branch.as_str());
    format!("`{branch}` on host `{}`", host_of(s))
}

/// The head commits of the run's PRs, each once: what a kept worktree is
/// compared against.
fn pr_heads(run: &wg::Run) -> Vec<String> {
    let mut heads: Vec<String> = Vec::new();
    for pr in executor::pull_requests(run) {
        if !pr.head_sha.is_empty() && !heads.contains(&pr.head_sha) {
            heads.push(pr.head_sha.clone());
        }
    }
    heads
}

/// Whether the run had PRs and every one is merged or closed: its branches'
/// commits are on the remote, in the PRs.
fn prs_settled(run: &wg::Run) -> bool {
    let mut prs = run.artifacts.iter().filter_map(|a| match &a.artifact {
        Some(wg::artifact::Artifact::PullRequest(p)) => Some(p),
        _ => None,
    });
    let mut any = false;
    let all = prs.all(|p| {
        any = true;
        p.state == "merged" || p.state == "closed"
    });
    any && all
}

/// Whether an ended run's sessions still need cleaning up: one is pending,
/// or kept while `node_done` says a run of its node has completed, or its
/// PRs have all been merged or closed since.
fn cleanup_due(run: &wg::Run, node_done: bool) -> bool {
    run.steps
        .iter()
        .filter_map(executor::session_of)
        .any(|s| match s.cleanup.as_known() {
            Some(wg::SessionCleanup::SESSION_CLEANUP_PENDING) => true,
            Some(wg::SessionCleanup::SESSION_CLEANUP_KEPT) => node_done || prs_settled(run),
            _ => false,
        })
}

fn unarchived(s: &wg::OmnigentSession) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = s
        .children
        .iter()
        .rev()
        .filter(|c| !c.archived)
        .map(|c| (c.session_id.clone(), c.status.clone()))
        .collect();
    if !s.archived {
        out.push((s.session_id.clone(), s.status.clone()));
    }
    out
}

/// Fold the session's listed children into its payload. A child already
/// recorded and no longer listed (archived elsewhere) keeps its record.
/// Record `children` in `s`: their statuses, and when each was first seen
/// idle since it was last busy (`idle_since`, which a fix round's idle rule
/// counts from).
/// Count a message the factory sent into `s` as a follow-up: it starts a
/// new runner, and the follow-up's turn is one after the `turns` the session
/// had started when it was sent ([`executor::turns_before`]).
fn followed_up(s: &mut wg::OmnigentSession, turns: u32) {
    s.follow_ups += 1;
    s.turns_at_follow_up = turns;
    s.stopped = false;
}

fn record_children(s: &mut wg::OmnigentSession, children: &[ChildSession], now: DateTime<Utc>) {
    for c in children {
        let status = c.status.as_str().to_owned();
        let idle = c.status == SessionStatus::Idle;
        let r = match s.children.iter().position(|r| r.session_id == c.id) {
            Some(i) => {
                let r = &mut s.children[i];
                r.status = status;
                if !c.name.is_empty() {
                    r.name.clone_from(&c.name);
                }
                r
            }
            None => {
                s.children.push(wg::SubSession {
                    session_id: c.id.clone(),
                    parent_session_id: c.parent.clone(),
                    name: c.name.clone(),
                    status,
                    stopped: s.stopped,
                    ..Default::default()
                });
                s.children.last_mut().expect("just pushed")
            }
        };
        if !idle {
            r.idle_since = Default::default();
        } else if r.idle_since.as_option().is_none() {
            r.idle_since = timestamp(now).into();
        }
    }
}

fn timestamp(t: DateTime<Utc>) -> Timestamp {
    Timestamp {
        seconds: t.timestamp(),
        nanos: i32::try_from(t.timestamp_subsec_nanos()).unwrap_or(0),
        ..Default::default()
    }
}

/// Whether a run changed in anything but its lease.
fn changed(a: &wg::Run, b: &wg::Run) -> bool {
    let strip = |r: &wg::Run| wg::Run {
        lease_expiry: Default::default(),
        lease_holder: String::new(),
        updated_at: Default::default(),
        ..r.clone()
    };
    strip(a) != strip(b)
}

/// The last eight characters of a ref, for branch names.
/// `sha` as a base Omnigent fetches when the host lacks it: a bare full SHA
/// passes `git rev-parse --verify` without the object, so Omnigent wouldn't
/// fetch and the worktree add would fail; `<sha>^{commit}` resolves only
/// once the commit is there.
fn commit_ref(sha: &str) -> String {
    format!("{sha}^{{commit}}")
}

fn short(r: &str) -> &str {
    let r = r.rsplit(':').next().unwrap_or(r);
    &r[r.len().saturating_sub(8)..]
}
