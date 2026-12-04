//! A release's `manifest.json`, as `scripts/manifest.ts` writes it
//! (docs/deployment.md, "Release assets"): what each function needs to be
//! deployed, and the release's own deploy `steps`. The schema is trestle's
//! distribution manifest ([`olai_stack_topology::distribution`], schema 1),
//! published as `distribution.v1.schema.json`, which `just tooling-test`
//! validates the manifest against. Fields added to it don't bump the schema,
//! so unknown fields are ignored; any other schema is refused.

pub use olai_stack_topology::deploy_check::{is_plain_name, is_sha256};
pub use olai_stack_topology::distribution::{
    Asset, DISTRIBUTION_FILE as MANIFEST, DISTRIBUTION_SCHEMA as MANIFEST_SCHEMA,
    DistributionFunction as ManifestFunction, DistributionManifest as Manifest, Step, StepEnv,
    StepPhase, Upstream,
};

/// The checksum file's asset name.
pub const SUMS: &str = "SHA256SUMS";

/// Parse a `manifest.json`, refusing any schema but [`MANIFEST_SCHEMA`].
pub fn parse(bytes: &[u8]) -> anyhow::Result<Manifest> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| anyhow::anyhow!("manifest.json is not UTF-8"))?;
    Ok(Manifest::from_json(text)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const V006: &[u8] = include_bytes!("../tests/fixtures/manifest-v0.0.6.json");

    #[test]
    fn parses_a_real_release() {
        let m = parse(V006).unwrap();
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
        assert!(parse(&serde_json::to_vec(&v).unwrap()).is_ok());
        v["schema"] = 2.into();
        let e = parse(&serde_json::to_vec(&v).unwrap()).unwrap_err();
        assert!(e.to_string().contains("schema = 2"), "{e}");
    }

    #[test]
    fn reads_requires_and_refuses_one_the_release_doesnt_ship() {
        // v0.0.6 predates `requires`: none.
        let m = parse(V006).unwrap();
        assert!(m.functions.values().all(|f| f.requires.is_empty()));

        let mut v: serde_json::Value = serde_json::from_slice(V006).unwrap();
        v["functions"]["unitycatalog"]["requires"] = serde_json::json!(["authz"]);
        let m = parse(&serde_json::to_vec(&v).unwrap()).unwrap();
        assert_eq!(m.functions["unitycatalog"].requires, ["authz"]);

        for bad in ["opensharing", "unitycatalog"] {
            v["functions"]["unitycatalog"]["requires"] = serde_json::json!([bad]);
            let e = parse(&serde_json::to_vec(&v).unwrap()).unwrap_err();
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
        assert!(parse(&serde_json::to_vec(&v).unwrap()).is_err());
    }
}
