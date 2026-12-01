//! The env release (`v*`) this binary is built for: the root Cargo.toml's
//! `luminescent-lakehouse` placeholder version, which release-plz bumps. Its
//! `--version` reports that, not this crate's (unreleased) version. And the
//! Neon CLI and `@neon/config` the root package.json pins, which `luminescent
//! init` pins in a deploy repository's.

fn main() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml");
    println!("cargo:rerun-if-changed={root}");
    let text = std::fs::read_to_string(root).expect("the workspace Cargo.toml");
    let doc: toml::Table = toml::from_str(&text).expect("a valid workspace Cargo.toml");
    let package = doc
        .get("package")
        .and_then(|p| p.as_table())
        .expect("the luminescent-lakehouse placeholder [package]");
    assert_eq!(
        package.get("name").and_then(|n| n.as_str()),
        Some("luminescent-lakehouse"),
        "the root [package] is the env release placeholder"
    );
    let version = package
        .get("version")
        .and_then(|v| v.as_str())
        .expect("its version");
    println!("cargo:rustc-env=LUMINESCENT_RELEASE={version}");

    // The commit it is built from: the release's (`manifest.json`'s `commit`)
    // for a release's CLI. `migrate` refuses a release built from another
    // commit, whose migrations its functions may not know.
    println!("cargo:rustc-env=LUMINESCENT_COMMIT={}", commit());

    let package = concat!(env!("CARGO_MANIFEST_DIR"), "/../../package.json");
    println!("cargo:rerun-if-changed={package}");
    let text = std::fs::read_to_string(package).expect("the root package.json");
    let json: serde_json::Value = serde_json::from_str(&text).expect("a valid package.json");
    for (name, var) in [
        ("neon", "NEON_CLI_VERSION"),
        ("@neon/config", "NEON_CONFIG_VERSION"),
    ] {
        let v = json["devDependencies"][name]
            .as_str()
            .unwrap_or_else(|| panic!("package.json pins {name}"));
        println!("cargo:rustc-env=LUMINESCENT_{var}={v}");
    }
}

/// `git rev-parse HEAD`, else `GITHUB_SHA` (a CI build without a checkout),
/// else empty (unknown). The checked-out commit first, as scripts/manifest.ts
/// takes it: a run that checks out another commit than the one it was
/// triggered by (production.yml promoting a staged commit) builds that commit.
/// Reruns when HEAD moves.
fn commit() -> String {
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
        println!("cargo:rerun-if-changed={dir}/HEAD");
        if let (Some(common), Some(head)) = (
            git(&["rev-parse", "--git-common-dir"]),
            git(&["symbolic-ref", "-q", "HEAD"]),
        ) {
            let common = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(common);
            println!("cargo:rerun-if-changed={}", common.join(head).display());
        }
    }
    git(&["rev-parse", "HEAD"])
        .filter(|sha| !sha.is_empty())
        .or_else(|| std::env::var("GITHUB_SHA").ok().filter(|s| !s.is_empty()))
        .unwrap_or_default()
}
