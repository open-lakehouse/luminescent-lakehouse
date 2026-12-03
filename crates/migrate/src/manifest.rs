//! A release's `manifest.json`, as `scripts/manifest.ts` writes it
//! (docs/deployment.md, "Release assets"): what each function needs to be
//! deployed. Schema 1. Fields added to it don't bump the schema, so unknown
//! fields are ignored here; any other schema is refused.

use std::collections::BTreeMap;

use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};

/// The `schema` this CLI reads (`MANIFEST_SCHEMA` in scripts/manifest.ts).
pub const MANIFEST_SCHEMA: u64 = 1;

/// The manifest's asset name.
pub const MANIFEST: &str = "manifest.json";
/// The checksum file's asset name.
pub const SUMS: &str = "SHA256SUMS";

/// A file attached to the release.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub sha256: String,
    pub size: u64,
}

/// A function the release ships.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ManifestFunction {
    /// Its display name in release.ts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The zipped `dist/` that `neon deploy` ships, unbundled.
    pub asset: Asset,
    /// Non-secret env, as the release's release.ts deploys it.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Env vars set once per branch, never in release.ts.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// The database it lives in on the branch; created when missing.
    pub database: String,
    /// Whether `luminescent migrate-service <slug>` runs before every deploy.
    pub migrate: bool,
    /// The `aud` of the tokens it accepts; absent for a function with no
    /// OAuth resource (`authz`, which only the other functions call).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_resource: Option<String>,
    /// release.ts's triggers that call it, by name.
    #[serde(default)]
    pub triggers: BTreeMap<String, serde_json::Value>,
    /// The functions it doesn't work without, by slug: a deployment of it
    /// ships them too ([`Config::deployed`](crate::config::Config::deployed)
    /// checks). Added within schema 1 after v0.0.7, whose manifest has none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
}

/// A release's `manifest.json`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Manifest {
    pub schema: u64,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The service crates the addons and migrations are built from.
    #[serde(default)]
    pub upstreams: BTreeMap<String, serde_json::Value>,
    pub functions: BTreeMap<String, ManifestFunction>,
    /// The buckets the functions need on every branch, by name, as
    /// `@neon/config` declares them (Unity Catalog's managed storage). Absent
    /// before v0.0.7.
    #[serde(default)]
    pub buckets: BTreeMap<String, serde_json::Value>,
    /// The CLI tarballs, by target.
    #[serde(default)]
    pub cli: BTreeMap<String, Asset>,
    /// The self-hostable auth pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<Asset>,
}

impl Manifest {
    /// Parse a `manifest.json`, refusing any schema but
    /// [`MANIFEST_SCHEMA`].
    pub fn parse(bytes: &[u8]) -> anyhow::Result<Manifest> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).context("manifest.json is not JSON")?;
        match value.get("schema").and_then(serde_json::Value::as_u64) {
            Some(MANIFEST_SCHEMA) => {}
            Some(other) => bail!(
                "manifest.json has schema {other}; this CLI reads schema {MANIFEST_SCHEMA} (upgrade the CLI)"
            ),
            None => bail!("manifest.json has no schema"),
        }
        let manifest: Manifest =
            serde_json::from_value(value).context("manifest.json doesn't match schema 1")?;
        for (slug, function) in &manifest.functions {
            crate::config::check_slug(slug).context("manifest.json")?;
            ensure!(
                is_sha256(&function.asset.sha256),
                "manifest.json: function '{slug}' has no sha256"
            );
            ensure!(
                is_plain_name(&function.asset.name),
                "manifest.json: function '{slug}' names asset '{}'",
                function.asset.name
            );
            for required in &function.requires {
                ensure!(
                    required != slug && manifest.functions.contains_key(required),
                    "manifest.json: function '{slug}' requires '{required}', which the release doesn't ship"
                );
            }
        }
        Ok(manifest)
    }
}

/// 64 lowercase hex digits.
pub fn is_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A file name with no directory part, safe to join to a directory.
pub fn is_plain_name(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".." && !s.contains(['/', '\\'])
}

#[cfg(test)]
mod tests {
    use super::*;

    const V006: &[u8] = include_bytes!("../tests/fixtures/manifest-v0.0.6.json");

    #[test]
    fn parses_a_real_release() {
        let m = Manifest::parse(V006).unwrap();
        assert_eq!(m.version, "0.0.6");
        assert_eq!(
            m.functions.keys().map(String::as_str).collect::<Vec<_>>(),
            ["authz", "headwaters", "unitycatalog", "workgraph"]
        );
        let uc = &m.functions["unitycatalog"];
        assert_eq!(uc.database, "unitycatalog");
        assert!(uc.secrets.iter().any(|s| s == "UC_SERVER_KEK"));
        assert!(uc.env.contains_key("UC_SERVER_CONFIG_YAML"));
        assert_eq!(m.functions["authz"].oauth_resource, None);
        assert!(
            m.functions["headwaters"]
                .triggers
                .contains_key("headwaters-projection")
        );
        assert!(m.cli.contains_key("aarch64-apple-darwin"));
    }

    #[test]
    fn refuses_other_schemas_and_ignores_additions() {
        let mut v: serde_json::Value = serde_json::from_slice(V006).unwrap();
        v["future"] = serde_json::json!({ "anything": true });
        assert!(Manifest::parse(&serde_json::to_vec(&v).unwrap()).is_ok());
        v["schema"] = 2.into();
        let e = Manifest::parse(&serde_json::to_vec(&v).unwrap()).unwrap_err();
        assert!(e.to_string().contains("schema 2"), "{e}");
    }

    #[test]
    fn reads_requires_and_refuses_one_the_release_doesnt_ship() {
        // v0.0.6 predates `requires`: none.
        let m = Manifest::parse(V006).unwrap();
        assert!(m.functions.values().all(|f| f.requires.is_empty()));

        let mut v: serde_json::Value = serde_json::from_slice(V006).unwrap();
        v["functions"]["unitycatalog"]["requires"] = serde_json::json!(["authz"]);
        let m = Manifest::parse(&serde_json::to_vec(&v).unwrap()).unwrap();
        assert_eq!(m.functions["unitycatalog"].requires, ["authz"]);

        for bad in ["opensharing", "unitycatalog"] {
            v["functions"]["unitycatalog"]["requires"] = serde_json::json!([bad]);
            let e = Manifest::parse(&serde_json::to_vec(&v).unwrap()).unwrap_err();
            assert!(
                e.to_string()
                    .contains(&format!("'unitycatalog' requires '{bad}'")),
                "{e}"
            );
        }
    }

    #[test]
    fn refuses_asset_paths() {
        let mut v: serde_json::Value = serde_json::from_slice(V006).unwrap();
        v["functions"]["authz"]["asset"]["name"] = "../escape.zip".into();
        assert!(Manifest::parse(&serde_json::to_vec(&v).unwrap()).is_err());
    }
}
