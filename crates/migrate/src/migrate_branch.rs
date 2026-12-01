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
    /// The commit its migrations come from, when known. A migrator from another
    /// commit than the release's may apply migrations the release's functions
    /// refuse ("the database has migration N, which this build doesn't know").
    fn commit(&self) -> Option<&str>;

    /// `luminescent migrate-service <args…>` with `DATABASE_URL=url`.
    async fn migrate(&self, url: &str, args: &[&str]) -> anyhow::Result<()>;

    /// Wait until `database`, just created, accepts connections over `url`
    /// (the main database's): Neon's create returns before the branch's
    /// compute sees it.
    async fn wait_for_database(&self, url: &str, database: &str) -> anyhow::Result<()>;
}

/// [`ServiceMigrator`] by running a binary: this one (`luminescent
/// migrate-service`), or the `luminescent-migrate` at `LUMINESCENT_MIGRATE`
/// (e.g. the release's own, when this CLI is a development build).
pub struct Exec {
    program: std::path::PathBuf,
    prefix: Option<&'static str>,
    commit: Option<&'static str>,
}

impl Exec {
    /// `LUMINESCENT_MIGRATE`'s binary, else this one.
    pub fn from_env() -> anyhow::Result<Exec> {
        match std::env::var_os("LUMINESCENT_MIGRATE").filter(|p| !p.is_empty()) {
            Some(program) => Ok(Exec {
                program: program.into(),
                prefix: None,
                commit: None,
            }),
            None => Ok(Exec {
                program: std::env::current_exe().context("locating the luminescent binary")?,
                prefix: Some("migrate-service"),
                commit: Some(crate::COMMIT).filter(|c| !c.is_empty()),
            }),
        }
    }
}

#[async_trait]
impl ServiceMigrator for Exec {
    fn commit(&self) -> Option<&str> {
        self.commit
    }

    async fn migrate(&self, url: &str, args: &[&str]) -> anyhow::Result<()> {
        let status = tokio::process::Command::new(&self.program)
            .args(self.prefix)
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

    async fn wait_for_database(&self, url: &str, database: &str) -> anyhow::Result<()> {
        let url = crate::with_database(url, database)?;
        let mut last = None;
        for attempt in 0..30 {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            match crate::connect(&url).await {
                Ok(pool) => {
                    pool.close().await;
                    return Ok(());
                }
                Err(e) => last = Some(e),
            }
        }
        Err(last
            .expect("tried at least once")
            .context(format!("database {database} never accepted connections")))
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
    check_migrator(migrator, manifest)?;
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
                migrator.wait_for_database(url, &function.database).await?;
                have.push(function.database.clone());
            }
        }
        println!("→ migrating {slug} on {name}");
        migrator.migrate(url, &[slug]).await?;
    }
    Ok(())
}

/// Refuse a migrator built from another commit than the release: its
/// migrations are the ones the release's functions check at startup.
pub fn check_migrator(migrator: &dyn ServiceMigrator, manifest: &Manifest) -> anyhow::Result<()> {
    let (Some(built), Some(release)) = (migrator.commit(), manifest.commit.as_deref()) else {
        return Ok(());
    };
    anyhow::ensure!(
        built == release,
        "this luminescent was built from commit {}, but release v{} from {}: its migrations \
         may not be the ones the release's functions expect. Use the release's own CLI, or \
         set LUMINESCENT_MIGRATE to the release's luminescent-migrate",
        &built[..built.len().min(12)],
        manifest.version,
        &release[..release.len().min(12)],
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Built(Option<&'static str>);

    #[async_trait]
    impl ServiceMigrator for Built {
        fn commit(&self) -> Option<&str> {
            self.0
        }
        async fn migrate(&self, _: &str, _: &[&str]) -> anyhow::Result<()> {
            Ok(())
        }
        async fn wait_for_database(&self, _: &str, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn refuses_a_migrator_from_another_commit() {
        let manifest =
            Manifest::parse(include_bytes!("../tests/fixtures/manifest-v0.0.6.json")).unwrap();
        let release = manifest.commit.clone().unwrap();
        let release: &'static str = Box::leak(release.into_boxed_str());
        check_migrator(&Built(Some(release)), &manifest).unwrap();
        // LUMINESCENT_MIGRATE's binary, or a build without git: trusted.
        check_migrator(&Built(None), &manifest).unwrap();
        let e = check_migrator(&Built(Some("2bd5a8e0000000")), &manifest).unwrap_err();
        assert!(e.to_string().contains("LUMINESCENT_MIGRATE"), "{e}");
        assert!(e.to_string().contains("37d3ecccceda"), "{e}");
    }
}
