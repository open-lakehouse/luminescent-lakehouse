//! `luminescent`: deploy a luminescent lakehouse release to a Neon branch from
//! your own repository (docs/deployment.md, "Deploying from your own
//! repository").
//!
//! ```text
//! luminescent init                     luminescent.toml, neon.ts, package.json, .gitignore, workflow
//! luminescent fetch                    the pinned release into .luminescent/, and lakehouse.ts
//! luminescent migrate <branch>         authz, then each service's schema
//! luminescent auth-setup <branch>      the branch's Neon Auth
//! luminescent secrets check <branch>   the secrets the branch lacks
//! luminescent deploy <branch>          all of the above, then `neon deploy` and /health
//!
//! `--release <version>` (fetch and the branch commands) deploys another release
//! than luminescent.toml pins.
//! luminescent admin …                  the authz data (luminescent-admin)
//! luminescent migrate-service <fn>     one service over DATABASE_URL (luminescent-migrate)
//! ```

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use clap::{Args, Parser, Subcommand};
use luminescent_migrate::cli::{admin, service};
use luminescent_migrate::config::Config;
use luminescent_migrate::release::{DirRelease, GithubRelease, ReleaseSource};
use luminescent_migrate::{auth_setup, deploy, init, migrate_branch, release, secrets};
use olai_stack_runtime::neon::{self, NeonCli};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "luminescent",
    version = luminescent_migrate::RELEASE_VERSION,
    about = "Deploy a luminescent lakehouse release to a Neon branch"
)]
struct Cli {
    /// The deploy repository (where luminescent.toml and neon.ts are).
    #[arg(long, short = 'C', global = true, default_value = ".")]
    dir: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Project {
    /// The Neon project, over luminescent.toml's and NEON_PROJECT_ID.
    #[arg(long)]
    project_id: Option<String>,
    #[command(flatten)]
    release: ReleaseArg,
}

#[derive(Args)]
struct ReleaseArg {
    /// The release, over luminescent.toml's pin (e.g. one built from this
    /// commit, with `--assets`).
    #[arg(long = "release", value_name = "VERSION")]
    version: Option<String>,
}

#[derive(Args)]
struct Source {
    /// Locally built `dist/`s (`<dir>/<fn>/index.mjs`), in place of the
    /// release's.
    #[arg(long)]
    bundles: Option<PathBuf>,
    /// A directory of release assets (`just release-assets`), in place of the
    /// GitHub release.
    #[arg(long)]
    assets: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Write luminescent.toml, a starter neon.ts, package.json, .gitignore and
    /// the deploy workflow: the ones missing. An existing luminescent.toml is
    /// kept when valid (the workflow follows its release) and refused when not.
    Init {
        #[arg(long)]
        project_id: Option<String>,
        /// Where the Neon Auth pages are served; the shared deployment by
        /// default.
        #[arg(long)]
        web_origin: Option<String>,
        /// The release to pin; this CLI's by default.
        #[arg(long)]
        release: Option<String>,
        /// Overwrite existing files, an invalid luminescent.toml included.
        #[arg(long)]
        force: bool,
    },
    /// Download the pinned release into .luminescent/, check its sums, and
    /// write .luminescent/lakehouse.ts.
    Fetch {
        #[command(flatten)]
        source: Source,
        #[command(flatten)]
        release: ReleaseArg,
    },
    /// Apply the migrations of the deployed functions to a branch, `authz`
    /// first.
    Migrate {
        branch: String,
        #[command(flatten)]
        project: Project,
    },
    /// Reconcile a branch's Neon Auth with luminescent.toml and the release.
    AuthSetup {
        branch: String,
        #[command(flatten)]
        project: Project,
    },
    /// The deployed functions' secrets.
    #[command(subcommand)]
    Secrets(SecretsCmd),
    /// Fetch, create the branch if missing, migrate, `neon deploy`, set up
    /// Neon Auth, and check each function's /health.
    Deploy {
        branch: String,
        #[command(flatten)]
        project: Project,
        #[command(flatten)]
        source: Source,
        /// The branch a missing one is created from, over luminescent.toml's
        /// rule.
        #[arg(long)]
        parent: Option<String>,
        /// Pass `--allow-protected` to `neon deploy` even where no rule marks
        /// the branch `protected`.
        #[arg(long)]
        allow_protected: bool,
    },
    /// Manage the authz permission data of a Neon branch (DATABASE_URL); the
    /// same as `luminescent-admin`.
    Admin {
        #[command(subcommand)]
        command: admin::Command,
    },
    /// Apply one service's migrations over DATABASE_URL; the same as
    /// `luminescent-migrate`.
    MigrateService {
        /// headwaters, opensharing, unitycatalog, workgraph, factory or authz.
        service: String,
        /// authz: drop the schema first.
        #[arg(long, conflicts_with = "reset_legacy")]
        reset: bool,
        /// authz: drop a schema from before olai-auth's migrations first.
        #[arg(long)]
        reset_legacy: bool,
    },
}

#[derive(Subcommand)]
enum SecretsCmd {
    /// List the secrets a branch lacks, with the command that sets each.
    Check {
        branch: String,
        #[command(flatten)]
        project: Project,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let root = cli.dir.as_path();
    match cli.command {
        Command::Init {
            project_id,
            web_origin,
            release,
            force,
        } => {
            let done = init::init(
                root,
                &init::Options {
                    project_id,
                    web_origin,
                    release,
                    force,
                },
            )?;
            for path in &done.written {
                println!("→ wrote {}", path.display());
            }
            for path in &done.kept {
                println!("→ kept {} (--force overwrites it)", path.display());
            }
            if done.written.is_empty() {
                println!("nothing to write");
            } else {
                println!("next: `npm install`, then `luminescent deploy <branch>`");
            }
        }
        Command::Fetch { source, release } => {
            let config = Config::load(root)?.with_release(release.version.as_deref())?;
            let assets = release_source(&config, source.assets.as_deref())?;
            let (fetched, got) =
                release::fetch(root, &config, assets.as_ref(), source.bundles.as_deref()).await?;
            for (slug, how) in got {
                println!("  {slug}: {how:?} ({})", fetched.sources[&slug]);
            }
            println!(
                "→ release v{} in {}; wrote {}",
                fetched.manifest.version,
                fetched.dir.display(),
                luminescent_migrate::render::LAKEHOUSE_TS
            );
            if !fetched.pending.is_empty() {
                println!(
                    "  without {}: they refer to function URLs, which `luminescent deploy` fills in from the branch",
                    fetched.pending.join(", ")
                );
            }
        }
        Command::Migrate { branch, project } => {
            let (config, project, neon) = setup(root, &project)?;
            let manifest = fetched_manifest(root, &config)?;
            let b = neon::find_branch(&neon, &project, &branch).await?;
            migrate_branch::migrate_branch(
                &neon,
                &migrate_branch::Exec::from_env()?,
                &project,
                &b.name,
                b.default,
                &config,
                &manifest,
            )
            .await?;
        }
        Command::AuthSetup { branch, project } => {
            let (config, project, neon) = setup(root, &project)?;
            let manifest = fetched_manifest(root, &config)?;
            let b = neon::find_branch(&neon, &project, &branch).await?;
            auth_setup::auth_setup(&neon, &project, &b.name, b.default, &config, &manifest).await?;
        }
        Command::Secrets(SecretsCmd::Check { branch, project }) => {
            let (config, project, neon) = setup(root, &project)?;
            let manifest = fetched_manifest(root, &config)?;
            let missing = secrets::check(&neon, &project, &branch, &config, &manifest).await?;
            let dist = Path::new(release::STATE_DIR)
                .join(format!("v{}", config.release.version()))
                .join("dist");
            if secrets::report(&missing, &project, &branch, |slug| dist.join(slug)) {
                return Ok(ExitCode::FAILURE);
            }
        }
        Command::Deploy {
            branch,
            project,
            source,
            parent,
            allow_protected,
        } => {
            let (config, project, neon) = setup(root, &project)?;
            let assets = release_source(&config, source.assets.as_deref())?;
            let prober = deploy::HttpProber::new()?;
            let migrate = migrate_branch::Exec::from_env()?;
            deploy::deploy(
                &deploy::Deps {
                    neon: &neon,
                    migrator: &migrate,
                    release: assets.as_ref(),
                    prober: &prober,
                },
                root,
                &project,
                &branch,
                &config,
                &deploy::Options {
                    bundles: source.bundles.as_deref(),
                    parent: parent.as_deref(),
                    allow_protected,
                },
            )
            .await?;
        }
        Command::Admin { command } => admin::run(command).await?,
        Command::MigrateService {
            service: name,
            reset,
            reset_legacy,
        } => {
            let mut args = vec![name];
            if reset {
                args.push("--reset".into());
            }
            if reset_legacy {
                args.push("--reset-legacy".into());
            }
            service::run(&args).await?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// luminescent.toml, the Neon project, and the Neon CLI.
fn setup(root: &Path, project: &Project) -> anyhow::Result<(Config, String, NeonCli)> {
    let config = Config::load(root)?.with_release(project.release.version.as_deref())?;
    let project = config.project_id(project.project_id.as_deref())?;
    let neon = NeonCli::with_program(locate_neon(root)?);
    Ok((config, project, neon))
}

/// The `neon` the deploy repository pins (`node_modules/.bin/neon`, which
/// `neon deploy` needs anyway to load neon.ts's `@neon/config`), else one
/// trestle's `locate_neon` finds.
fn locate_neon(root: &Path) -> anyhow::Result<PathBuf> {
    let pinned = root.join("node_modules/.bin/neon");
    neon::locate_neon(pinned.is_file().then_some(pinned.as_path())).context(
        "the Neon CLI isn't installed: run `npm install` (or `bun install`) in the deploy repository, or set NEON_CLI",
    )
}

fn release_source(
    config: &Config,
    assets: Option<&Path>,
) -> anyhow::Result<Box<dyn ReleaseSource>> {
    Ok(match assets {
        Some(dir) => Box::new(DirRelease(dir.to_owned())),
        None => Box::new(GithubRelease::new(
            config.release.repository(),
            config.release.version(),
        )?),
    })
}

/// The manifest `fetch` left for the pinned release.
fn fetched_manifest(
    root: &Path,
    config: &Config,
) -> anyhow::Result<luminescent_migrate::manifest::Manifest> {
    let path = root
        .join(release::STATE_DIR)
        .join(format!("v{}", config.release.version()))
        .join(luminescent_migrate::manifest::MANIFEST);
    let bytes = std::fs::read(&path)
        .with_context(|| format!("reading {} (run `luminescent fetch` first)", path.display()))?;
    luminescent_migrate::manifest::Manifest::parse(&bytes)
}
