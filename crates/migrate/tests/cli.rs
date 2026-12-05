//! The binaries: `luminescent` and its aliases, `luminescent-migrate` and
//! `luminescent-admin`.

use std::process::Command;

fn run(bin: &str, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(bin)
        .args(args)
        .env_remove("DATABASE_URL")
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The env release (the root Cargo.toml's placeholder version), not this
/// crate's 0.0.0.
#[test]
fn versions_report_the_env_release() {
    let release = format!("v{}", luminescent_migrate::RELEASE);
    assert_ne!(release, "v0.0.0");
    for bin in [
        env!("CARGO_BIN_EXE_luminescent"),
        env!("CARGO_BIN_EXE_luminescent-migrate"),
        env!("CARGO_BIN_EXE_luminescent-admin"),
    ] {
        let (ok, out, _) = run(bin, &["--version"]);
        assert!(ok, "{bin}");
        assert!(out.trim().ends_with(&release), "{bin}: {out}");
    }
}

/// As CI's `cli` job checks the archive: without arguments, the binaries
/// print their usage.
#[test]
fn aliases_keep_their_usage() {
    let (ok, _, err) = run(env!("CARGO_BIN_EXE_luminescent-migrate"), &[]);
    assert!(!ok);
    assert!(
        err.contains("usage: luminescent-migrate <headwaters|"),
        "{err}"
    );
    let (ok, _, err) = run(
        env!("CARGO_BIN_EXE_luminescent-migrate"),
        &["authz", "--bogus"],
    );
    assert!(!ok);
    assert!(err.contains("unknown authz option '--bogus'"), "{err}");
    let (ok, _, err) = run(env!("CARGO_BIN_EXE_luminescent-admin"), &[]);
    assert!(!ok);
    assert!(err.to_lowercase().contains("usage"), "{err}");
    let (ok, _, err) = run(env!("CARGO_BIN_EXE_luminescent"), &[]);
    assert!(!ok);
    assert!(err.to_lowercase().contains("usage"), "{err}");
}

/// Deploying is `trestle deploy`'s: `luminescent` has only the programs a
/// release's steps run, and the admin.
#[test]
fn deploy_commands_are_gone() {
    for cmd in [
        "init",
        "fetch",
        "migrate",
        "auth-setup",
        "secrets",
        "deploy",
    ] {
        let (ok, _, err) = run(env!("CARGO_BIN_EXE_luminescent"), &[cmd]);
        assert!(!ok, "{cmd}");
        assert!(err.contains("unrecognized subcommand"), "{cmd}: {err}");
    }
}

/// `luminescent migrate-service` and `luminescent admin` are the aliases'
/// commands: the same errors without a database.
#[test]
fn subcommands_are_the_aliases() {
    let (ok, _, err) = run(
        env!("CARGO_BIN_EXE_luminescent"),
        &["migrate-service", "authz"],
    );
    assert!(!ok);
    assert!(err.contains("set DATABASE_URL"), "{err}");
    let (ok, _, err) = run(
        env!("CARGO_BIN_EXE_luminescent"),
        &["admin", "group", "list"],
    );
    assert!(!ok);
    assert!(err.contains("set DATABASE_URL"), "{err}");
}

/// `luminescent migrate-service authz` applies the same migrations as
/// `luminescent-migrate authz`: one after the other on a fresh database, the
/// second finds nothing to do. Needs `LUMINESCENT_TEST_DATABASE_URL` (`just
/// test-migrate`).
#[tokio::test]
async fn migrate_service_is_luminescent_migrate() {
    let Ok(base) = std::env::var("LUMINESCENT_TEST_DATABASE_URL") else {
        eprintln!("LUMINESCENT_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let server = luminescent_migrate::connect(&base).await.unwrap();
    let name = format!("cli_test_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&server)
        .await
        .unwrap();
    server.close().await;
    let url = format!("{}/{name}", base.rsplit_once('/').unwrap().0);
    let migrate = |bin: &str, args: &[&str]| {
        let out = Command::new(bin)
            .args(args)
            .env("DATABASE_URL", &url)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{bin} {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    migrate(
        env!("CARGO_BIN_EXE_luminescent"),
        &["migrate-service", "authz"],
    );
    let pool = luminescent_migrate::connect(&url).await.unwrap();
    let count = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM authz._sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let applied = count().await;
    assert!(applied > 0);
    migrate(env!("CARGO_BIN_EXE_luminescent-migrate"), &["authz"]);
    migrate(
        env!("CARGO_BIN_EXE_luminescent"),
        &["migrate-service", "authz"],
    );
    assert_eq!(count().await, applied);
    pool.close().await;
}
