//! `luminescent`: the programs a luminescent lakehouse release's deploy runs
//! on a Neon branch, and the permission data's administration. Deploys
//! themselves are `trestle deploy` (docs/deployment.md), which runs the
//! release's migrate steps (`luminescent-migrate <fn>`) from this tarball.
//!
//! ```text
//! luminescent migrate-service <fn>     one service over DATABASE_URL (luminescent-migrate)
//! luminescent admin …                  the authz data (luminescent-admin)
//! ```

use clap::{Parser, Subcommand};
use luminescent_migrate::cli::{admin, service};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "luminescent",
    version = luminescent_migrate::RELEASE_VERSION,
    about = "Migrate a luminescent lakehouse's Neon branch, and manage its permission data"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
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
        #[arg(long)]
        reset: bool,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    match Cli::parse().command {
        Command::Admin { command } => admin::run(command).await,
        Command::MigrateService {
            service: name,
            reset,
        } => {
            let mut args = vec![name];
            if reset {
                args.push("--reset".into());
            }
            service::run(&args).await
        }
    }
}
