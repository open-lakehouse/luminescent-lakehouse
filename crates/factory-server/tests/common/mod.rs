//! What the reconciler's tests share: a world of the fake driver and code
//! host over an in-memory factory, and the steps a test takes in it.
#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use chrono::{DateTime, TimeZone, Utc};
use factory_core::codehost::FakeCodeHost;
use factory_core::driver::fake::FakeDriver;
use factory_core::payload::{pack, spec};
use factory_core::schema::{PLAN, TASK};
use factory_core::{Factory, FactoryBuilder, Provenance, Registry, olai};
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
        let builder = FactoryBuilder::new();
        let backend = olai::in_memory(&builder.schema().unwrap());
        let registry = Registry::from_yaml(yaml).unwrap();
        let factory = Arc::new(
            builder
                .build(Arc::new(backend))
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
                ..Default::default()
            },
        )
    }

    pub fn at(&self, seconds: i64) {
        self.clock.store(seconds, Ordering::SeqCst);
    }
}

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
