//! `luminescent-admin`: an alias of `luminescent admin`; manages the `authz`
//! permission data of a Neon branch (`DATABASE_URL`). See
//! [`luminescent_migrate::cli::admin`].

use clap::Parser;
use luminescent_migrate::cli::admin::{self, Command};

#[derive(Parser)]
#[command(
    version = luminescent_migrate::RELEASE_VERSION,
    about = "Manage the authz permission data of a Neon branch (DATABASE_URL)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    admin::run(Cli::parse().command).await
}
