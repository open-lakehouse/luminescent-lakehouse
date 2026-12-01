//! `luminescent migrate <branch>`: the port of `scripts/migrate.sh`. It applies
//! the migrations of every deployed function that has a schema, after the
//! `authz` schema they share, over the branch's direct connection string (the
//! migrators hold a session advisory lock, which the pooler can't keep). It
//! runs before every `neon deploy`: the functions never migrate, they only
//! check the schema at startup.
//!
//! Each service migrates in its own `luminescent migrate-service <fn>`
//! process, exactly as `luminescent-migrate` runs it: each service's migrator
//! reads its configuration from the environment the way its function does.

use anyhow::Context;
use async_trait::async_trait;
use olai_stack_runtime::neon::NeonControl;

use crate::config::{AuthzReset, Config};
use crate::manifest::Manifest;

/// The main database, where `authz` lives. A branch with more than one
/// database (Unity Catalog's) has no default, so it is named.
pub const MAIN_DATABASE: &str = "neondb";

/// Runs one service's migrations over a direct URL.
#[async_trait]
pub trait ServiceMigrator: Send + Sync {
    /// `luminescent migrate-service <args…>` with `DATABASE_URL=url`.
    async fn migrate(&self, url: &str, args: &[&str]) -> anyhow::Result<()>;
}

/// [`ServiceMigrator`] by running this binary again.
pub struct SelfExec;

#[async_trait]
impl ServiceMigrator for SelfExec {
    async fn migrate(&self, url: &str, args: &[&str]) -> anyhow::Result<()> {
        let exe = std::env::current_exe().context("locating the luminescent binary")?;
        let status = tokio::process::Command::new(exe)
            .arg("migrate-service")
            .args(args)
            .env("DATABASE_URL", url)
            // A service's own migration URL would win over DATABASE_URL.
            .env_remove("DATABASE_URL_UNPOOLED")
            .status()
            .await?;
        anyhow::ensure!(
            status.success(),
            "migrating {} failed ({status})",
            args.join(" ")
        );
        Ok(())
    }
}

/// Migrate the branch `name` (`is_default`: the project's default branch).
pub async fn migrate_branch(
    neon: &dyn NeonControl,
    migrator: &dyn ServiceMigrator,
    project: &str,
    name: &str,
    is_default: bool,
    config: &Config,
    manifest: &Manifest,
) -> anyhow::Result<()> {
    let connection = neon
        .connection(project, name, Some(MAIN_DATABASE), false)
        .await
        .with_context(|| format!("the direct connection string of {name}"))?;
    let url = connection.url.expose();
    if std::env::var_os("GITHUB_ACTIONS").is_some() {
        println!("::add-mask::{url}");
    }

    // A throwaway branch may inherit an `authz` from before olai-auth's
    // migrations; it is dropped and recreated there. Others are reset by hand
    // (`luminescent migrate-service authz --reset`, docs/auth.md).
    let treatment = crate::branch::treatment(config, name, is_default);
    let authz: &[&str] = match treatment.authz_reset {
        AuthzReset::Legacy => &["authz", "--reset-legacy"],
        AuthzReset::Never => &["authz"],
    };
    println!("→ migrating {} on {name}", authz.join(" "));
    migrator.migrate(url, authz).await?;

    let mut databases: Option<Vec<String>> = None;
    for slug in config.deployed(manifest)? {
        let function = &manifest.functions[slug];
        // The PDP's schema is `authz`, migrated above.
        if !function.migrate || slug == "authz" {
            continue;
        }
        // A service in its own database (Unity Catalog's migration ledger
        // can't share neondb's with headwaters'); `migrate-service` swaps it
        // into the URL. Child branches inherit it; owned by the main
        // database's owner, the role the functions connect as.
        if function.database != MAIN_DATABASE {
            let have = match &mut databases {
                Some(d) => d,
                None => databases.insert(neon.databases(project, name).await?),
            };
            if !have.contains(&function.database) {
                println!("→ creating database {} on {name}", function.database);
                neon.create_database(project, name, &function.database)
                    .await?;
                have.push(function.database.clone());
            }
        }
        println!("→ migrating {slug} on {name}");
        migrator.migrate(url, &[slug]).await?;
    }
    Ok(())
}
