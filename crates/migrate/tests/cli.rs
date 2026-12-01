//! The binaries: `luminescent-migrate` and `luminescent-admin`.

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
fn binaries_keep_their_usage() {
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
}
