//! `luminescent deploy <branch>`: deploy the pinned release to a Neon branch.
//!
//! 1. `fetch`: the release into `.luminescent/`, and `lakehouse.ts`;
//! 2. the branch, created when missing (from its rule's `parent`, with its
//!    `ttl`), owned by trestle's annotation;
//! 3. Neon Auth, enabled when the branch has none yet, so `neon_auth` exists
//!    for the `authz` migration that grants the PDP its users (neon.ts's
//!    `auth: true` would only enable it at step 5);
//! 4. `migrate`: `authz`, then each service's schema;
//! 5. `neon deploy --update-existing` of the repository's neon.ts, its env's
//!    `${<SLUG>_FUNCTION_URL}` references resolved from the branch's
//!    functions; again when one of them was only deployed by it (a new
//!    branch), so the env that waited on its URL is set;
//! 6. `auth-setup`: the branch's Neon Auth;
//! 7. `secrets check` (a warning here: the functions that need them fail
//!    their health check below);
//! 8. `GET /health` of each deployed function.
//!
//! Each step is idempotent, so a failed deploy is retried by running it again.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use async_trait::async_trait;
use olai_stack_runtime::neon::{self, DeployOptions, NeonControl, NeonError};

use crate::config::Config;
use crate::migrate_branch::{ServiceMigrator, migrate_branch};
use crate::release::{Fetched, Got, ReleaseSource, fetch};

/// Checks a function's health.
#[async_trait]
pub trait Prober: Send + Sync {
    /// `GET <url>/health`, retried while the function starts.
    async fn healthy(&self, slug: &str, url: &str) -> anyhow::Result<()>;
}

/// [`Prober`] over HTTP: five tries, five seconds apart, a minute each.
pub struct HttpProber {
    client: reqwest::Client,
    tries: u32,
    delay: Duration,
}

impl HttpProber {
    pub fn new() -> anyhow::Result<Self> {
        Ok(HttpProber {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()?,
            tries: 6,
            delay: Duration::from_secs(5),
        })
    }
}

#[async_trait]
impl Prober for HttpProber {
    async fn healthy(&self, slug: &str, url: &str) -> anyhow::Result<()> {
        let url = format!("{}/health", url.trim_end_matches('/'));
        let mut last = String::new();
        for attempt in 0..self.tries {
            if attempt > 0 {
                tokio::time::sleep(self.delay).await;
            }
            match self.client.get(&url).send().await {
                Ok(r) if r.status().is_success() => return Ok(()),
                Ok(r) => last = r.status().to_string(),
                Err(e) => last = e.to_string(),
            }
        }
        bail!("{slug}: GET {url}: {last}")
    }
}

/// What `deploy` drives.
pub struct Deps<'a> {
    pub neon: &'a dyn NeonControl,
    pub migrator: &'a dyn ServiceMigrator,
    pub release: &'a dyn ReleaseSource,
    pub prober: &'a dyn Prober,
}

/// `deploy`'s options.
#[derive(Clone, Debug, Default)]
pub struct Options<'a> {
    /// Locally built `dist/`s, in place of the release's.
    pub bundles: Option<&'a Path>,
    /// The parent a missing branch is created from, over its rule's.
    pub parent: Option<&'a str>,
    /// `neon deploy --allow-protected` even where no rule marks the branch
    /// `protected` (one protected on Neon only). A `protected` rule implies it.
    pub allow_protected: bool,
}

/// A step `deploy` took, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Fetched,
    CreatedBranch {
        parent: Option<String>,
    },
    EnabledAuth,
    Migrated,
    Deployed {
        allow_protected: bool,
    },
    /// `neon deploy` again, with the env (`<slug>.<VAR>`) that referred to
    /// functions the first one created.
    Redeployed {
        resolved: Vec<String>,
    },
    AuthSetup {
        changes: usize,
    },
    SecretsMissing(usize),
    Healthy(String),
}

/// Deploy `config`'s release to the branch `name` of `project`, from the deploy
/// repository at `root`.
pub async fn deploy(
    deps: &Deps<'_>,
    root: &Path,
    project: &str,
    name: &str,
    config: &Config,
    options: &Options<'_>,
) -> anyhow::Result<Vec<Step>> {
    let mut steps = Vec::new();
    if !["neon.ts", "neon.mts", "neon.js", "neon.mjs"]
        .iter()
        .any(|f| root.join(f).is_file())
    {
        bail!(
            "{} has no neon.ts (`luminescent init` writes one)",
            root.display()
        );
    }

    println!(
        "→ fetching release v{} from {}",
        config.release.version(),
        deps.release.describe()
    );
    let (mut fetched, got) = fetch(root, config, deps.release, options.bundles).await?;
    for (slug, how) in &got {
        let how = match how {
            Got::Downloaded => "downloaded",
            Got::Cached => "cached",
            Got::Local => "local bundle",
        };
        println!("  {slug}: {how} ({})", fetched.sources[slug]);
    }
    steps.push(Step::Fetched);

    let branch = match neon::find_branch(deps.neon, project, name).await {
        Ok(b) => b,
        Err(NeonError::NoSuchBranch(_)) => {
            let treatment = crate::branch::treatment(config, name, false);
            let parent = options
                .parent
                .map(str::to_owned)
                .or(treatment.parent.clone());
            let expires = treatment.ttl.map(neon::expires_in);
            println!(
                "→ creating branch {name} from {}{}",
                parent.as_deref().unwrap_or("the default branch"),
                expires
                    .as_deref()
                    .map(|e| format!(", expiring {e}"))
                    .unwrap_or_default()
            );
            let b = neon::create_owned_branch(
                deps.neon,
                project,
                name,
                parent.as_deref(),
                expires,
                None,
            )
            .await
            .with_context(|| format!("creating branch {name}"))?;
            steps.push(Step::CreatedBranch { parent });
            b
        }
        Err(e) => return Err(e.into()),
    };
    let treatment = crate::branch::treatment(config, &branch.name, branch.default);

    if deps.neon.neon_auth(project, &branch.name).await?.is_none() {
        println!("→ enabling Neon Auth on {}", branch.name);
        deps.neon
            .enable_neon_auth(project, &branch.name, crate::migrate_branch::MAIN_DATABASE)
            .await?;
        steps.push(Step::EnabledAuth);
    }

    migrate_branch(
        deps.neon,
        deps.migrator,
        project,
        &branch.name,
        config,
        &fetched.manifest,
    )
    .await?;
    steps.push(Step::Migrated);

    println!("→ neon deploy to {}", branch.name);
    let allow_protected = treatment.protected || options.allow_protected;
    let urls = function_urls(deps.neon, project, &branch.name).await?;
    let pending = fetched.render(root, config, &urls)?.to_vec();
    neon_deploy(deps.neon, project, &branch.name, root, allow_protected).await?;
    steps.push(Step::Deployed { allow_protected });
    if !pending.is_empty() {
        let urls = function_urls(deps.neon, project, &branch.name).await?;
        let still = fetched.render(root, config, &urls)?;
        ensure!(
            still.is_empty(),
            "{} refer to functions that aren't on {} after `neon deploy`",
            still.join(", "),
            branch.name
        );
        println!(
            "→ neon deploy to {} again, with {} (the functions' URLs are new)",
            branch.name,
            pending.join(", ")
        );
        neon_deploy(deps.neon, project, &branch.name, root, allow_protected).await?;
        steps.push(Step::Redeployed { resolved: pending });
    }

    let changes = crate::auth_setup::auth_setup(
        deps.neon,
        project,
        &branch.name,
        branch.default,
        config,
        &fetched.manifest,
    )
    .await?;
    steps.push(Step::AuthSetup { changes });

    let missing =
        crate::secrets::check(deps.neon, project, &branch.name, config, &fetched.manifest).await?;
    let required = missing.iter().filter(|m| !m.optional).count();
    if !missing.is_empty() {
        crate::secrets::report(&missing, project, &branch.name, |slug| {
            source(root, &fetched, slug)
        });
    }
    steps.push(Step::SecretsMissing(required));

    let deployed = deps.neon.functions(project, &branch.name).await?;
    for slug in config.deployed(&fetched.manifest)? {
        let function = deployed.iter().find(|f| f.slug == slug).with_context(|| {
            format!(
                "{slug} isn't deployed on {} after `neon deploy`",
                branch.name
            )
        })?;
        deps.prober
            .healthy(slug, &function.invocation_url)
            .await
            .with_context(|| {
                if required > 0 {
                    "unhealthy, and secrets are missing (above)".to_owned()
                } else {
                    "unhealthy".to_owned()
                }
            })?;
        println!("  {slug}: healthy ({})", function.invocation_url);
        steps.push(Step::Healthy(slug.to_owned()));
    }
    println!(
        "→ deployed v{} to {}",
        fetched.manifest.version, branch.name
    );
    Ok(steps)
}

/// The branch's function URLs, by slug.
async fn function_urls(
    neon: &dyn NeonControl,
    project: &str,
    branch: &str,
) -> anyhow::Result<std::collections::BTreeMap<String, String>> {
    Ok(neon
        .functions(project, branch)
        .await?
        .into_iter()
        .map(|f| (f.slug, f.invocation_url))
        .collect())
}

/// `neon deploy --update-existing` of the deploy repository at `root` (its
/// neon.ts) to `branch`, printing what the CLI reported.
async fn neon_deploy(
    neon: &dyn NeonControl,
    project: &str,
    branch: &str,
    root: &Path,
    allow_protected: bool,
) -> anyhow::Result<()> {
    let out = neon
        .deploy(
            project,
            branch,
            &DeployOptions {
                dir: root.to_owned(),
                update_existing: true,
                allow_protected,
                // neon.ts may read it (as the lakehouse's own does, for
                // per-branch settings).
                env: [("LUMINESCENT_NEON_BRANCH".to_owned(), branch.to_owned())].into(),
            },
        )
        .await
        .with_context(|| format!("`neon deploy` to {branch}"))?;
    for line in out.lines().filter(|l| !l.trim().is_empty()) {
        println!("  {line}");
    }
    Ok(())
}

/// The function `slug`'s source in the deploy repository, for printed commands.
pub fn source(root: &Path, fetched: &Fetched, slug: &str) -> std::path::PathBuf {
    let path = fetched
        .source(root, slug)
        .unwrap_or_else(|| fetched.dir.join("dist").join(slug));
    path.strip_prefix(root)
        .map(Path::to_path_buf)
        .unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use olai_stack_runtime::neon::{FakeNeon, NeonCall};

    use super::*;
    use crate::release::tests::release;

    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);

    #[async_trait]
    impl ServiceMigrator for Recorder {
        fn commit(&self) -> Option<&str> {
            None
        }

        async fn migrate(&self, url: &str, args: &[&str]) -> anyhow::Result<()> {
            assert!(!url.contains("-pooler"), "a direct URL: {url}");
            assert!(url.contains("/neondb"), "the main database: {url}");
            self.0.lock().unwrap().push(args.join(" "));
            Ok(())
        }

        async fn wait_for_database(&self, _url: &str, database: &str) -> anyhow::Result<()> {
            self.0.lock().unwrap().push(format!("wait {database}"));
            Ok(())
        }
    }

    #[derive(Default)]
    struct Probes(Mutex<Vec<String>>);

    #[async_trait]
    impl Prober for Probes {
        async fn healthy(&self, slug: &str, _url: &str) -> anyhow::Result<()> {
            self.0.lock().unwrap().push(slug.to_owned());
            Ok(())
        }
    }

    const SLUGS: [&str; 4] = ["headwaters", "authz", "unitycatalog", "workgraph"];

    fn config() -> Config {
        Config::parse(
            r#"
schema = 1
[release]
version = "1.2.3"
[web]
origin = "https://pages.example.com"
[function.unitycatalog]
optional_secrets = ["NEON_API_KEY"]
env = { AUTHZ_URL = "${AUTHZ_FUNCTION_URL}" }
[[branches]]
match = "@default"
protected = true
[[branches]]
match = "preview/*"
parent = "staging"
ttl = "7d"
"#,
        )
        .unwrap()
    }

    fn repo() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("neon.ts"), "export default {};\n").unwrap();
        root
    }

    #[tokio::test]
    async fn creates_migrates_deploys_and_is_idempotent() {
        let root = repo();
        let neon = Arc::new(FakeNeon::new("p"));
        neon.create_branch(
            "p",
            &olai_stack_runtime::neon::CreateBranch {
                name: "staging".into(),
                parent: None,
                expires_at: None,
                annotations: Default::default(),
            },
        )
        .await
        .unwrap();
        neon.on_deploy(&SLUGS.map(|s| (s, &[][..])));
        let migrator = Recorder::default();
        let probes = Probes::default();
        let rel = release("1.2.3", &SLUGS);
        let deps = Deps {
            neon: neon.as_ref(),
            migrator: &migrator,
            release: &rel,
            prober: &probes,
        };
        let config = config();

        let steps = deploy(
            &deps,
            root.path(),
            "p",
            "preview/pr-7",
            &config,
            &Options::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            steps,
            [
                Step::Fetched,
                Step::CreatedBranch {
                    parent: Some("staging".into())
                },
                Step::EnabledAuth,
                Step::Migrated,
                Step::Deployed {
                    allow_protected: false
                },
                // A new branch: authz's URL is only known after the first.
                Step::Redeployed {
                    resolved: vec!["unitycatalog.AUTHZ_URL".into()]
                },
                Step::AuthSetup { changes: 4 },
                // The fake deploys with no env: UC's KEK and token, authz's
                // and workgraph's.
                Step::SecretsMissing(9),
                Step::Healthy("authz".into()),
                Step::Healthy("headwaters".into()),
                Step::Healthy("unitycatalog".into()),
                Step::Healthy("workgraph".into()),
            ]
        );
        // authz first, then each service, and the databases they live in
        // created on the new branch.
        assert_eq!(
            *migrator.0.lock().unwrap(),
            [
                "authz",
                "headwaters",
                "wait unitycatalog",
                "unitycatalog",
                "wait workgraph",
                "workgraph"
            ]
        );
        let preview = neon::find_branch(neon.as_ref(), "p", "preview/pr-7")
            .await
            .unwrap();
        let ts = std::fs::read_to_string(root.path().join(crate::render::LAKEHOUSE_TS)).unwrap();
        assert!(
            ts.contains(&format!(
                r#""AUTHZ_URL": "https://{}-authz.compute.fake.neon.tech""#,
                preview.id
            )),
            "{ts}"
        );
        assert!(preview.is_owned());
        assert!(preview.expires_at.is_some());
        let created: Vec<_> = neon
            .calls()
            .into_iter()
            .filter(|c| matches!(c, NeonCall::CreateDatabase(..) | NeonCall::CreateBranch(_)))
            .collect();
        assert_eq!(
            created,
            [
                NeonCall::CreateBranch("staging".into()),
                NeonCall::CreateBranch("preview/pr-7".into()),
                NeonCall::CreateDatabase(preview.id.clone(), "unitycatalog".into()),
                NeonCall::CreateDatabase(preview.id.clone(), "workgraph".into()),
            ]
        );

        // Again: no branch or database created, Neon Auth up to date; only
        // the deploy.
        let changes = || -> Vec<NeonCall> {
            neon.calls()
                .into_iter()
                .filter(|c| !matches!(c, NeonCall::Deploy(..)))
                .collect()
        };
        let calls = changes().len();
        let steps = deploy(
            &deps,
            root.path(),
            "p",
            "preview/pr-7",
            &config,
            &Options::default(),
        )
        .await
        .unwrap();
        assert!(
            !steps
                .iter()
                .any(|s| matches!(s, Step::CreatedBranch { .. }))
        );
        assert!(steps.contains(&Step::AuthSetup { changes: 0 }));
        // authz is there now: one `neon deploy`, with the same file.
        assert!(!steps.iter().any(|s| matches!(s, Step::Redeployed { .. })));
        assert_eq!(
            std::fs::read_to_string(root.path().join(crate::render::LAKEHOUSE_TS)).unwrap(),
            ts
        );
        assert!(!steps.contains(&Step::EnabledAuth));
        assert_eq!(changes().len(), calls, "{:?}", &changes()[calls..]);
        assert_eq!(
            neon.calls()
                .iter()
                .filter(|c| matches!(c, NeonCall::Deploy(..)))
                .count(),
            3
        );
    }

    /// The deploy.toml trestle's Neon renderer writes (its neon-hybrid
    /// scenario): a subset of the release's functions, on a new preview
    /// branch off the default one and then on the default branch.
    #[tokio::test]
    async fn deploys_trestles_rendered_config() {
        let config = crate::config::parse(include_str!(
            "../tests/fixtures/trestle-neon-hybrid.deploy.toml"
        ))
        .unwrap();
        let root = repo();
        let neon = Arc::new(FakeNeon::new("p"));
        neon.on_deploy(&SLUGS.map(|s| (s, &[][..])));
        let migrator = Recorder::default();
        let probes = Probes::default();
        let rel = release(config.release.version(), &SLUGS);
        let deps = Deps {
            neon: neon.as_ref(),
            migrator: &migrator,
            release: &rel,
            prober: &probes,
        };

        let steps = deploy(
            &deps,
            root.path(),
            "p",
            "preview/pr-1",
            &config,
            &Options::default(),
        )
        .await
        .unwrap();
        assert!(steps.contains(&Step::CreatedBranch { parent: None }));
        assert!(steps.contains(&Step::Deployed {
            allow_protected: false
        }));
        // Only the functions it lists: no workgraph.
        assert_eq!(
            *migrator.0.lock().unwrap(),
            ["authz", "headwaters", "wait unitycatalog", "unitycatalog"]
        );
        // Probed in deploy.toml's order.
        assert_eq!(
            *probes.0.lock().unwrap(),
            ["headwaters", "authz", "unitycatalog"]
        );
        let preview = neon::find_branch(neon.as_ref(), "p", "preview/pr-1")
            .await
            .unwrap();
        assert!(preview.expires_at.is_some(), "the preview rule's TTL");

        // The default branch: protected, authz migrated in place.
        migrator.0.lock().unwrap().clear();
        let steps = deploy(
            &deps,
            root.path(),
            "p",
            "main",
            &config,
            &Options::default(),
        )
        .await
        .unwrap();
        assert!(steps.contains(&Step::Deployed {
            allow_protected: true
        }));
        assert_eq!(
            *migrator.0.lock().unwrap(),
            ["authz", "headwaters", "wait unitycatalog", "unitycatalog"]
        );
    }

    #[tokio::test]
    async fn the_default_branch_is_protected() {
        let root = repo();
        let neon = Arc::new(FakeNeon::new("p"));
        neon.on_deploy(&[("headwaters", &[])]);
        let migrator = Recorder::default();
        let probes = Probes::default();
        let rel = release("1.2.3", &["headwaters"]);
        let deps = Deps {
            neon: neon.as_ref(),
            migrator: &migrator,
            release: &rel,
            prober: &probes,
        };
        let mut config = config();
        config.function.clear();
        let steps = deploy(
            &deps,
            root.path(),
            "p",
            "main",
            &config,
            &Options::default(),
        )
        .await
        .unwrap();
        assert!(steps.contains(&Step::Deployed {
            allow_protected: true
        }));
        // The default branch migrates authz without resetting it.
        assert_eq!(*migrator.0.lock().unwrap(), ["authz", "headwaters"]);
    }

    #[tokio::test]
    async fn allow_protected_is_passed_where_no_rule_says_so() {
        let root = repo();
        let neon = Arc::new(FakeNeon::new("p"));
        neon.on_deploy(&[("headwaters", &[])]);
        let rel = release("1.2.3", &["headwaters"]);
        let deps = Deps {
            neon: neon.as_ref(),
            migrator: &Recorder::default(),
            release: &rel,
            prober: &Probes::default(),
        };
        let mut config = config();
        config.function.clear();
        for (flag, expected) in [(false, false), (true, true)] {
            let steps = deploy(
                &deps,
                root.path(),
                "p",
                "dev",
                &config,
                &Options {
                    allow_protected: flag,
                    ..Options::default()
                },
            )
            .await
            .unwrap();
            assert!(
                steps.contains(&Step::Deployed {
                    allow_protected: expected
                }),
                "{steps:?}"
            );
        }
    }

    #[tokio::test]
    async fn needs_a_neon_ts() {
        let root = tempfile::tempdir().unwrap();
        let neon = FakeNeon::new("p");
        let rel = release("1.2.3", &[]);
        let deps = Deps {
            neon: &neon,
            migrator: &Recorder::default(),
            release: &rel,
            prober: &Probes::default(),
        };
        let e = deploy(
            &deps,
            root.path(),
            "p",
            "dev",
            &config(),
            &Options::default(),
        )
        .await
        .unwrap_err();
        assert!(e.to_string().contains("no neon.ts"), "{e}");
    }
}
