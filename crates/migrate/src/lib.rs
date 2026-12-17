//! The programs a luminescent lakehouse release's deploy runs on a Neon branch
//! (`luminescent-migrate <fn|authz>`, the manifest's migrate steps, which
//! `trestle deploy` runs from the release's CLI tarball), and the `authz`
//! schema: the permission data the functions on a branch share, its
//! migrations, and the operations of `luminescent-admin`.
//!
//! The schema lives in the branch's main database next to Neon Auth's
//! `neon_auth`, which it refers to. Its tables are olai-auth's
//! ([`olai_auth::MIGRATOR`]: service accounts, API keys, groups, memberships,
//! grants and the `authz_reader` role), plus the lakehouse's own
//! ([`MIGRATOR`]: GitHub OIDC trust, and `authz_reader`'s access to Neon Auth's
//! users).
//!
//! headwaters and the sharing server keep their migration ledger in an
//! unqualified `_sqlx_migrations` and refuse to start when it holds migrations
//! they don't know, so each migrator here keeps its own: olai-auth's in
//! `authz._sqlx_migrations`, the lakehouse's in `luminescent._sqlx_migrations`.

// The operations, in a crate of their own so the desktop links them too.
pub use luminescent_authz_admin::{admin, api_key};

pub mod cli;

/// The env release (`v*`) this binary was built for: the root Cargo.toml's
/// `luminescent-lakehouse` version, without the `v`. Every binary's
/// `--version` reports it.
pub const RELEASE: &str = env!("LUMINESCENT_RELEASE");

/// [`RELEASE`] as the tag names it (`v0.0.6`), for `--version`.
pub const RELEASE_VERSION: &str = concat!("v", env!("LUMINESCENT_RELEASE"));

use anyhow::Context;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

/// The schema of the permission data.
pub const AUTHZ_SCHEMA: &str = "authz";

/// The schema of [`MIGRATOR`]'s ledger. Its tables live in [`AUTHZ_SCHEMA`].
pub const LEDGER_SCHEMA: &str = "luminescent";

/// The lakehouse's additions to the `authz` schema, applied after olai-auth's.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("migrations/luminescent");

async fn connect_direct(options: &PgConnectOptions) -> anyhow::Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
        .context("failed to connect to Postgres")
}

/// Apply the pending `authz` migrations to the database at `url` (a direct
/// connection: the migrators hold a session advisory lock): olai-auth's, then
/// the lakehouse's.
///
/// A schema from before olai-auth owned the migrations (its ledger holds
/// `0001_init`) is refused; [`reset`] it first.
pub async fn migrate(url: &str) -> anyhow::Result<()> {
    let options: PgConnectOptions = url.parse().context("invalid database url")?;
    let pool = connect_direct(&options).await?;
    olai_auth::migrate(&pool, AUTHZ_SCHEMA)
        .await
        .map_err(|e| anyhow::anyhow!(e))
        .context(
            "failed to run olai-auth's authz migrations (an authz schema from before \
             them needs `luminescent-migrate authz --reset` first)",
        )?;
    pool.close().await;

    let setup = connect_direct(&options).await?;
    sqlx::query(&format!("CREATE SCHEMA IF NOT EXISTS {LEDGER_SCHEMA}"))
        .execute(&setup)
        .await?;
    setup.close().await;
    // Unqualified names, the ledger's, resolve in the ledger schema; the
    // migrations qualify `authz.`.
    let pool = connect_direct(&options.options([("search_path", LEDGER_SCHEMA)])).await?;
    MIGRATOR
        .run(&pool)
        .await
        .context("failed to run the lakehouse's authz migrations")?;
    grant_neon_auth(&pool).await?;
    pool.close().await;
    tracing::info!("authz migrations applied");
    Ok(())
}

/// `authz_reader`'s access to Neon Auth's users, when the branch has Neon
/// Auth: the role and ban status the services enforce, and the linked GitHub
/// account id; never emails, sessions, tokens or password hashes. The
/// migration that introduced it (`20261114000001`) grants it once, so a branch
/// that got Neon Auth only after it ran (a fresh project's first deploy) would
/// never have it; every `migrate` grants it again. Idempotent.
const NEON_AUTH_GRANTS: &str = r#"
DO $$
BEGIN
    IF to_regclass('neon_auth."user"') IS NOT NULL THEN
        GRANT USAGE ON SCHEMA neon_auth TO authz_reader;
        GRANT SELECT (id, role, banned, "banExpires", "emailVerified") ON neon_auth."user" TO authz_reader;
        GRANT SELECT ("userId", "providerId", "accountId") ON neon_auth.account TO authz_reader;
    END IF;
END
$$;
"#;

async fn grant_neon_auth(pool: &PgPool) -> anyhow::Result<()> {
    sqlx::raw_sql(NEON_AUTH_GRANTS)
        .execute(pool)
        .await
        .context("failed to grant authz_reader access to Neon Auth's users")?;
    Ok(())
}

/// Drop the `authz` schema and the lakehouse's ledger, with every service
/// account, API key, GitHub trust rule, group and grant in them
/// (`luminescent migrate-service authz --reset`); [`migrate`] it afterwards.
pub async fn reset(url: &str) -> anyhow::Result<()> {
    let pool = connect(url).await?;
    sqlx::raw_sql(&format!(
        "DROP SCHEMA IF EXISTS {AUTHZ_SCHEMA} CASCADE; DROP SCHEMA IF EXISTS {LEDGER_SCHEMA} CASCADE"
    ))
    .execute(&pool)
    .await
    .context("failed to drop the authz schema")?;
    pool.close().await;
    tracing::warn!("authz schema dropped");
    Ok(())
}

/// The database on a branch that Unity Catalog lives in. Not `neondb`: UC keeps
/// its migration ledger in the unqualified `_sqlx_migrations` too, and would
/// refuse headwaters' entries there (and headwaters UC's).
pub const UNITYCATALOG_DATABASE: &str = "unitycatalog";

/// The database on a branch that the work graph (`workgraph`) lives in: its
/// olai-store tables (`objects`, `associations`) and ledger are unqualified,
/// so they get a database of their own too.
pub const WORKGRAPH_DATABASE: &str = "workgraph";

/// The `authz` groups the `workgraph` function's reference grants name
/// (`workgraph_mcp::auth::REFERENCE`), with what each grants: granting a
/// principal a role is adding it to the group (`luminescent-admin group
/// add`). `luminescent-migrate workgraph` creates them on every branch it
/// deploys to; a child branch inherits them, and their members.
pub const WORKGRAPH_GROUPS: &[(&str, &str)] = &[
    (
        "factory-operators",
        "workgraph: the operator role, every tool a model sees",
    ),
    (
        "factory-planners",
        "workgraph: the planner role (agents: the desktop adds them)",
    ),
    (
        "factory-executors",
        "workgraph: the executor role (agents: the desktop adds them)",
    ),
    (
        "factory-reviewers",
        "workgraph: the reviewer role (agents: the desktop adds them)",
    ),
    (
        "factory-approvers",
        "workgraph: MCP Apps and approve, for the people holding a role",
    ),
];

/// Create the [`WORKGRAPH_GROUPS`] that are missing, through `pool` on the
/// branch's main database (where `authz` is, migrated first). Idempotent:
/// an existing group, and its members, are left alone.
pub async fn ensure_workgraph_groups(pool: &PgPool) -> anyhow::Result<()> {
    for (name, description) in WORKGRAPH_GROUPS {
        admin::ensure_group(pool, name, Some(description)).await?;
    }
    Ok(())
}

/// Apply the factory store's olai-store schema (the work graph's, as
/// [`WORKGRAPH_DATABASE`] holds it on a Neon branch) to the Postgres `db`
/// names, in factory-server's `FACTORY_DB` forms: a `postgres://` URL, or
/// `postgres` for libpq's `PG*` variables. Over a direct connection (the
/// migrator holds a session advisory lock); checked afterwards. With
/// [`PoolConfig`](factory_core::pg::PoolConfig)'s default timeouts: see
/// [`migrate_factory_with`].
pub async fn migrate_factory(db: &str) -> anyhow::Result<()> {
    migrate_factory_with(db, &factory_core::pg::PoolConfig::default()).await
}

/// [`migrate_factory`], waiting `config.migrate_acquire_timeout` for the
/// connection (a deploy step may be the first to wake a suspended compute).
pub async fn migrate_factory_with(
    db: &str,
    config: &factory_core::pg::PoolConfig,
) -> anyhow::Result<()> {
    use factory_core::pg::{self, PgSource, StaticCredentials};

    let source = PgSource::parse(db).with_context(|| {
        "FACTORY_DB is a `postgres://` URL, or `postgres` for the PG* variables".to_owned()
    })?;
    pg::migrate(&source, &StaticCredentials, None, config).await?;
    let pool = pg::connect(&source, &StaticCredentials, &config.for_migration()).await?;
    let checked = factory_core::olai::postgres_check(&pool).await;
    pool.close().await;
    checked?;
    tracing::info!(db = %source.redacted(), "factory migrations applied");
    Ok(())
}

/// `url` with its database (the path) replaced by `database`, the query (e.g.
/// `sslmode`) kept. `crates/unitycatalog-neon` and `crates/workgraph-neon` have copies, since an addon can't
/// run Rust tests.
pub fn with_database(url: &str, database: &str) -> anyhow::Result<String> {
    let mut url = url::Url::parse(url).context("invalid database url")?;
    anyhow::ensure!(!url.cannot_be_a_base(), "invalid database url: no host");
    url.set_path(database);
    Ok(url.into())
}

/// Connect for admin operations. All queries qualify `authz.`.
pub async fn connect(url: &str) -> anyhow::Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(1)
        .connect(url)
        .await
        .context("failed to connect to Postgres")
}

#[cfg(test)]
mod tests {
    use super::with_database;

    #[test]
    fn with_database_swaps_only_the_path() {
        // Without credentials: the pre-commit secret scan flags any inline
        // `user:password@` URL, and the userinfo is left alone anyway.
        assert_eq!(
            with_database(
                "postgresql://ep-x-pooler.eu-central-1.aws.neon.tech/neondb?sslmode=require&channel_binding=require",
                "unitycatalog",
            )
            .unwrap(),
            "postgresql://ep-x-pooler.eu-central-1.aws.neon.tech/unitycatalog?sslmode=require&channel_binding=require",
        );
        assert_eq!(
            with_database("postgres://localhost:5432", "unitycatalog").unwrap(),
            "postgres://localhost:5432/unitycatalog",
        );
        assert!(with_database("not a url", "unitycatalog").is_err());
    }
}
