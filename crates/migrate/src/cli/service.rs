//! `luminescent migrate-service <service>` (and its alias
//! `luminescent-migrate <service>`): apply a hosted service's pending database
//! migrations, then exit. `authz` is the permission data the services share
//! (see the crate docs). `factory` is factory-server's Postgres store, at
//! `FACTORY_DB` (falling back to `DATABASE_URL`).
//!
//! The Neon Functions never migrate; they only check the schema at startup.
//! This runs once per schema change, over the branch's *direct* connection
//! string (the migrators hold a session advisory lock, which the pooled
//! `DATABASE_URL` can't keep). It links the same pinned service crates as the
//! function addons, so the schema it applies is the one they expect.
//! A release's `migrate` steps run it once per deployed function that
//! migrates, `authz` first, with `DATABASE_URL` set to the branch's direct
//! connection string (`trestle deploy`; docs/deployment.md).

use anyhow::{Context, bail};

/// The services, in `luminescent-migrate`'s usage line.
pub const USAGE: &str = "usage: luminescent-migrate <headwaters|opensharing|unitycatalog|workgraph|factory|authz [--reset]>";

/// Migrate the service `args` name (`args` as after the program name:
/// `["authz", "--reset"]`).
pub async fn run(args: &[String]) -> anyhow::Result<()> {
    match args.first().map(String::as_str) {
        Some("headwaters") => headwaters().await,
        Some("opensharing") => opensharing().await,
        Some("unitycatalog") => unitycatalog().await,
        Some("workgraph") => workgraph().await,
        Some("factory") => factory().await,
        Some("authz") => match args.get(1).map(String::as_str) {
            None => authz(false).await,
            Some("--reset") => authz(true).await,
            Some(other) => bail!("unknown authz option '{other}'"),
        },
        _ => bail!("{USAGE}"),
    }
}

/// Over `DATABASE_URL`, which the release's step sets to the direct URL.
/// `reset` (`--reset`) drops the schema, and all its data, before migrating.
async fn authz(reset: bool) -> anyhow::Result<()> {
    let url = std::env::var("DATABASE_URL")
        .context("set DATABASE_URL to the branch's direct connection string")?;
    if reset {
        crate::reset(&url).await?;
    }
    crate::migrate(&url).await
}

/// Reads the same `HEADWATERS__*` / `DATABASE_URL` configuration as the function.
async fn headwaters() -> anyhow::Result<()> {
    let cfg = headwaters::config::Config::load(None::<&str>).context("invalid configuration")?;
    headwaters::migrate(cfg).await
}

/// Reads the configuration the function does (`Config::from_env`) and migrates
/// over its migration URL (`DATABASE_URL_UNPOOLED`), falling back to the main URL.
async fn opensharing() -> anyhow::Result<()> {
    use opensharing_server::config::DatabaseConfig;
    use opensharing_server::store::{postgres, postgres_migrator};

    let config = opensharing_server::Config::from_env().map_err(anyhow::Error::msg)?;
    let DatabaseConfig::Postgres {
        url, migration_url, ..
    } = &config.database
    else {
        bail!("set DATABASE_URL to the Neon branch's Postgres connection string");
    };
    let url = migration_url
        .as_ref()
        .and_then(|u| u.value())
        .or_else(|| url.value())
        .context("database url is not set")?;
    let pool = postgres::connect(&url, 1).await?;
    postgres::migrate(&postgres_migrator(), &pool).await?;
    tracing::info!("migrations applied");
    Ok(())
}

/// Reads the configuration the function does (`Config::from_env`), moved to the
/// `unitycatalog` database as the function does, and migrates over its
/// migration URL (`DATABASE_URL_UNPOOLED`), falling back to the main URL.
/// Needs no KEK: migrations don't touch secrets.
async fn unitycatalog() -> anyhow::Result<()> {
    use unitycatalog_server::config::{Backend, Config, ConfigValue};

    let mut config = Config::from_env().map_err(anyhow::Error::msg)?;
    let Backend::Postgres(pg) = &mut config.backend else {
        bail!("set DATABASE_URL to the Neon branch's Postgres connection string");
    };
    for slot in [&mut pg.url, &mut pg.migration_url] {
        if let Some(url) = slot.as_ref().and_then(ConfigValue::value) {
            let url = crate::with_database(&url, crate::UNITYCATALOG_DATABASE)?;
            *slot = Some(ConfigValue::Value(url));
        }
    }
    unitycatalog_server::embed::migrate(config).await?;
    tracing::info!("migrations applied");
    Ok(())
}

/// The work graph's olai-store schema, in the `workgraph` database (or
/// `WORKGRAPH_NEON_DATABASE`, as the function reads it), over `DATABASE_URL`,
/// which the release's step sets to the direct URL. First, the `authz` groups
/// the function's reference grants name (`WORKGRAPH_GROUPS`), in
/// `DATABASE_URL`'s own database.
async fn workgraph() -> anyhow::Result<()> {
    let url = std::env::var("DATABASE_URL")
        .context("set DATABASE_URL to the branch's direct connection string")?;
    // The groups its reference grants name, in the branch's own `authz`
    // (DATABASE_URL's database; the `authz` step runs first).
    let main = crate::connect(&url).await?;
    let ensured = crate::ensure_workgraph_groups(&main).await;
    main.close().await;
    ensured.context("creating the workgraph groups in authz (migrate authz first)")?;
    let database = std::env::var("WORKGRAPH_NEON_DATABASE")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| crate::WORKGRAPH_DATABASE.into());
    let url = crate::with_database(&url, &database)?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .with_context(|| format!("connecting to the {database} database"))?;
    factory_core::olai::postgres_migrator().run(&pool).await?;
    factory_core::olai::postgres_check(&pool).await?;
    tracing::info!(database, "migrations applied");
    Ok(())
}

/// factory-server's Postgres store, at `FACTORY_DB` in the server's forms (a
/// `postgres://` URL, or `postgres` for the PG* variables), or `DATABASE_URL`.
/// It waits `FACTORY_DB_MIGRATE_TIMEOUT` seconds (factory-server's
/// `--db-migrate-timeout`; 120 by default) for the connection.
async fn factory() -> anyhow::Result<()> {
    let db = std::env::var("FACTORY_DB")
        .ok()
        .filter(|d| !d.is_empty())
        .or_else(|| std::env::var("DATABASE_URL").ok())
        .context("set FACTORY_DB (a postgres:// URL, or `postgres` for the PG* variables)")?;
    let mut config = factory_core::pg::PoolConfig::default();
    if let Some(secs) = std::env::var("FACTORY_DB_MIGRATE_TIMEOUT")
        .ok()
        .filter(|s| !s.is_empty())
    {
        let secs: u64 = secs
            .parse()
            .with_context(|| format!("FACTORY_DB_MIGRATE_TIMEOUT is seconds, not {secs:?}"))?;
        config.migrate_acquire_timeout = std::time::Duration::from_secs(secs.max(1));
    }
    crate::migrate_factory_with(&db, &config).await
}
