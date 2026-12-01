//! `luminescent-migrate <service>`: an alias of `luminescent migrate-service`;
//! applies a hosted service's pending database migrations over `DATABASE_URL`,
//! then exits. See [`luminescent_migrate::cli::service`].

use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("--version" | "-V")) {
        println!(
            "luminescent-migrate {}",
            luminescent_migrate::RELEASE_VERSION
        );
        return Ok(());
    }
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    luminescent_migrate::cli::service::run(&args).await
}
