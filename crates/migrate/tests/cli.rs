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

/// As CI's `cli` job checks the archive: without arguments, the aliases print
/// their usage.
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

/// `init` then `fetch` from a local assets directory: no network.
#[test]
fn init_then_fetch_from_assets() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let bin = env!("CARGO_BIN_EXE_luminescent");
    let repo_s = repo.to_str().unwrap();
    let (ok, out, err) = run(bin, &["-C", repo_s, "init", "--release", "0.0.6"]);
    assert!(ok, "{out}{err}");
    // An assets dir with only the manifest and sums: fetch gets as far as the
    // first zip, past the sums and manifest checks.
    let assets = dir.path().join("assets");
    std::fs::create_dir(&assets).unwrap();
    std::fs::copy(
        "tests/fixtures/manifest-v0.0.6.json",
        assets.join("manifest.json"),
    )
    .unwrap();
    std::fs::copy(
        "tests/fixtures/SHA256SUMS-v0.0.6",
        assets.join("SHA256SUMS"),
    )
    .unwrap();
    let (ok, _, err) = run(
        bin,
        &["-C", repo_s, "fetch", "--assets", assets.to_str().unwrap()],
    );
    assert!(!ok);
    assert!(err.contains("authz-0.0.6-linux-arm64.zip"), "{err}");
    assert!(repo.join(".luminescent/v0.0.6/manifest.json").is_file());
}

/// A `functions` list that leaves out a function another requires fails
/// before any zip is fetched, naming it (#304).
#[test]
fn fetch_refuses_a_list_missing_a_required_function() {
    use sha2::{Digest, Sha256};

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let bin = env!("CARGO_BIN_EXE_luminescent");
    let repo_s = repo.to_str().unwrap();
    let (ok, out, err) = run(bin, &["-C", repo_s, "init", "--release", "0.0.6"]);
    assert!(ok, "{out}{err}");
    let config = repo.join("luminescent.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        text.replacen(
            "schema = 1\n",
            "schema = 1\nfunctions = [\"unitycatalog\"]\n",
            1,
        ),
    )
    .unwrap();

    // v0.0.6's manifest as a release with `requires` writes it, and the
    // sums to match.
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read("tests/fixtures/manifest-v0.0.6.json").unwrap())
            .unwrap();
    manifest["functions"]["unitycatalog"]["requires"] = serde_json::json!(["authz"]);
    let manifest = serde_json::to_vec_pretty(&manifest).unwrap();
    let sha = format!("{:x}", Sha256::digest(&manifest));
    let sums: String = std::fs::read_to_string("tests/fixtures/SHA256SUMS-v0.0.6")
        .unwrap()
        .lines()
        .map(|line| match line.split_once("  ") {
            Some((_, "manifest.json")) => format!("{sha}  manifest.json\n"),
            _ => format!("{line}\n"),
        })
        .collect();
    let assets = dir.path().join("assets");
    std::fs::create_dir(&assets).unwrap();
    std::fs::write(assets.join("manifest.json"), &manifest).unwrap();
    std::fs::write(assets.join("SHA256SUMS"), sums).unwrap();

    let (ok, _, err) = run(
        bin,
        &["-C", repo_s, "fetch", "--assets", assets.to_str().unwrap()],
    );
    assert!(!ok);
    assert!(
        err.contains("unitycatalog requires authz, which the list leaves out (add \"authz\")"),
        "{err}"
    );
    assert!(!err.contains("linux-arm64.zip"), "{err}");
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
        &["migrate-service", "authz", "--reset-legacy"],
    );
    assert_eq!(count().await, applied);
    pool.close().await;
}
