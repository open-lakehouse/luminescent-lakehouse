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
