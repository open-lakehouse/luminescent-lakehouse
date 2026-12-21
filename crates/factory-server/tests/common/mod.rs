//! What the reconciler's tests share: a world of the fake driver and code
//! host over an in-memory factory, and the steps a test takes in it.
#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use chrono::{DateTime, TimeZone, Utc};
use factory_core::backend::Backend;
use factory_core::codehost::FakeCodeHost;
use factory_core::driver::OmnigentDriver;
use factory_core::driver::fake::FakeDriver;
use factory_core::payload::{pack, spec};
use factory_core::schema::{PLAN, TASK};
use factory_core::{Factory, FactoryBuilder, Provenance, Registry, Schema, olai};
use factory_proto::workgraph::v1 as wg;
use factory_server::reconciler::{Config, Reconciler};

pub const REPO: &str = "open-lakehouse/luminescent-lakehouse";
pub const OTHER: &str = "open-lakehouse/trestle";

pub struct World {
    pub factory: Arc<Factory>,
    pub driver: Arc<FakeDriver>,
    pub host: Arc<FakeCodeHost>,
    pub clock: Arc<AtomicI64>,
}

pub const EXAMPLE: &str = include_str!("../../../factory-core/registry.example.yaml");

impl World {
    pub async fn new() -> Self {
        Self::with_registry(EXAMPLE).await
    }

    pub async fn with_registry(yaml: &str) -> Self {
        let backend = olai::in_memory(&FactoryBuilder::new().schema().unwrap());
        Self::with_backend(Arc::new(backend), yaml)
    }

    /// The world over `backend`, opened with [`schema`], and `yaml`'s
    /// registry.
    pub fn with_backend(backend: Arc<dyn Backend>, yaml: &str) -> Self {
        let registry = Registry::from_yaml(yaml).unwrap();
        let factory = Arc::new(
            FactoryBuilder::new()
                .build(backend)
                .unwrap()
                .with_registry(registry),
        );
        Self {
            factory,
            driver: Arc::new(FakeDriver::new()),
            host: Arc::new(FakeCodeHost::new()),
            clock: Arc::new(AtomicI64::new(Utc::now().timestamp())),
        }
    }

    /// A reconciler over the world; `holder` names the process.
    pub fn reconciler(&self, holder: &str) -> Reconciler {
        self.reconciler_with(holder, |_| {})
    }

    /// A reconciler whose config `tune` changes.
    pub fn reconciler_with(&self, holder: &str, tune: impl FnOnce(&mut Config)) -> Reconciler {
        let clock = self.clock.clone();
        let mut config = Config {
            poll_every: 1,
            holder: holder.into(),
            clock: Arc::new(move || -> DateTime<Utc> {
                Utc.timestamp_opt(clock.load(Ordering::SeqCst), 0).unwrap()
            }),
            stop_settle: STOP_SETTLE,
            ..Default::default()
        };
        tune(&mut config);
        Reconciler::new(
            self.factory.clone(),
            self.driver.clone(),
            Some(self.host.clone()),
            config,
        )
    }

    /// A reconciler over the world's factory and code host, driving
    /// Omnigent through `driver` (the world's fake, wrapped); `tune` changes
    /// its config.
    pub fn reconciler_on(
        &self,
        holder: &str,
        driver: Arc<dyn OmnigentDriver>,
        tune: impl FnOnce(&mut Config),
    ) -> Reconciler {
        let clock = self.clock.clone();
        let mut config = Config {
            poll_every: 1,
            holder: holder.into(),
            clock: Arc::new(move || -> DateTime<Utc> {
                Utc.timestamp_opt(clock.load(Ordering::SeqCst), 0).unwrap()
            }),
            stop_settle: STOP_SETTLE,
            ..Default::default()
        };
        tune(&mut config);
        Reconciler::new(
            self.factory.clone(),
            driver,
            Some(self.host.clone()),
            config,
        )
    }

    /// A reconciler with no code host (`--github off`): no PR heads, no
    /// branch heads.
    pub fn reconciler_without_code_host(&self, holder: &str) -> Reconciler {
        let clock = self.clock.clone();
        Reconciler::new(
            self.factory.clone(),
            self.driver.clone(),
            None,
            Config {
                holder: holder.into(),
                clock: Arc::new(move || -> DateTime<Utc> {
                    Utc.timestamp_opt(clock.load(Ordering::SeqCst), 0).unwrap()
                }),
                stop_settle: STOP_SETTLE,
                ..Default::default()
            },
        )
    }

    pub fn at(&self, seconds: i64) {
        self.clock.store(seconds, Ordering::SeqCst);
    }
}

/// How long a test's restart waits for its stop to show: the fake's stops
/// show at once, unless they're lazy ([`FakeDriver::lazy_stops`]).
pub const STOP_SETTLE: std::time::Duration = std::time::Duration::from_millis(100);

pub fn who() -> Provenance {
    Provenance::new("operator", "test")
}

pub fn task(repo: &str) -> wg::Task {
    wg::Task {
        repo: repo.into(),
        change_title: "feat(x): y".into(),
        ..Default::default()
    }
}

pub async fn plan(f: &Factory) -> String {
    let plan = wg::Plan {
        goal: "Ship it".into(),
        repos: vec![f.registry().repo(REPO).unwrap().clone()],
        ..Default::default()
    };
    f.create_node(
        None,
        PLAN,
        spec("Plan", "", &plan),
        Default::default(),
        &who(),
    )
    .await
    .unwrap()
    .r#ref
}

pub async fn add_task(f: &Factory, root: &str, title: &str, repo: &str) -> String {
    f.create_node(
        Some(root),
        TASK,
        spec(title, "Do it.", &task(repo)),
        Default::default(),
        &who(),
    )
    .await
    .unwrap()
    .r#ref
}

/// Submit the plan unless it is already, then approve and start it with
/// the default placements, as a person's one approval does.
pub async fn execute(f: &Factory, root: &str) {
    use factory_core::lifecycle::phase;
    let mut state = f.plan_state(root).await.unwrap();
    if phase(&state) != wg::PlanPhase::PLAN_PHASE_SUBMITTED {
        state = f.submit_plan(root, "", &who()).await.unwrap().0;
    }
    f.approve_plan(root, &state.submitted_revision, &Default::default(), &who())
        .await
        .unwrap();
}

pub async fn run_of(f: &Factory, root: &str, node: &str) -> wg::Run {
    f.runs(root)
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.node == node)
        .max_by_key(|r| r.attempt)
        .expect("a run")
}

pub async fn phase(f: &Factory, node: &str) -> wg::Phase {
    f.node(node).await.unwrap().status.phase.as_known().unwrap()
}

pub async fn verdict(f: &Factory, node: &str, run: &str, step: u32, pass: bool) {
    let v = wg::ReviewVerdict {
        run: run.into(),
        step,
        pass,
        findings: "rename the thing".into(),
        ..Default::default()
    };
    f.annotate(
        node,
        wg::ReviewVerdict::TYPE_URL,
        Some(pack(&v)),
        &Provenance::new("reviewer", "workgraph-mcp"),
    )
    .await
    .unwrap();
}

pub fn session_of(run: &wg::Run, step: usize) -> wg::OmnigentSession {
    factory_core::executor::session_of(&run.steps[step]).unwrap()
}

pub async fn attention(f: &Factory, root: &str, kind: wg::AttentionKind) -> Vec<wg::Attention> {
    f.attention(Some(root), true)
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.kind.as_known() == Some(kind))
        .collect()
}

/// The schema a world's backend is opened with.
pub fn schema() -> Schema {
    FactoryBuilder::new().schema().unwrap()
}

/// #409: a PR its session reports while a pass polls that session (a slow
/// Omnigent) survives the pass's write of the run, and so does what the
/// pass saw. Its session going idle then is the change going to review,
/// not "idle without a PR".
pub async fn a_report_during_a_drive_survives(w: World) {
    let f = &w.factory;
    let root = plan(f).await;
    let t = add_task(f, &root, "Build it", REPO).await;
    execute(f, &root).await;
    let r = w.reconciler("r1");
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(run.stage, "implementing");
    w.driver.turn("sess-1");
    w.driver.cost("sess-1", 1.5);

    let pr = "https://github.com/open-lakehouse/luminescent-lakehouse/pull/7";
    let gate = w.driver.hold_polls();
    let report = async {
        gate.entered().await;
        let reported = wg::Artifact {
            artifact: Some(wg::artifact::Artifact::PullRequest(Box::new(
                wg::PullRequest {
                    url: pr.into(),
                    ..Default::default()
                },
            ))),
            ..Default::default()
        };
        f.report_artifacts(
            &run.r#ref,
            &[reported],
            &Provenance::new("executor", "workgraph-mcp"),
        )
        .await
        .unwrap();
        gate.release();
    };
    let (passed, ()) = tokio::join!(r.pass(), report);
    passed.unwrap();

    let run = run_of(f, &root, &t).await;
    let got = factory_core::executor::pull_requests(&run);
    assert_eq!(got.len(), 1, "the reported PR survives the pass: {run:?}");
    assert_eq!(got[0].url, pr);
    assert!(run.artifacts[0].reported_at.as_option().is_some());
    assert_eq!(run.cost_usd, 1.5, "and what the pass saw is recorded too");

    w.driver.idle("sess-1");
    r.pass().await.unwrap();
    let run = run_of(f, &root, &t).await;
    assert_eq!(run.attempt, 1, "{}", run.error);
    assert_eq!(run.stage, "in_review");
}
