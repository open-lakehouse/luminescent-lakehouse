//! `deploy.toml`: what a deploy repository pins and configures. The schema is
//! trestle's ([`olai_stack_topology::deploy_config`], schema 1, strict: unknown
//! keys are errors), which trestle's Neon renderer writes too and publishes as
//! `deploy-config.v1.schema.json`. This module adds what is luminescent's: the
//! default release repository and CLI client, and the Neon project lookup.
//! docs/deployment.md ("Deploying from your own repository") is its reference.
//!
//! ```toml
//! schema = 1
//! functions = ["headwaters", "authz", "unitycatalog", "workgraph"]
//!
//! [release]
//! version = "0.0.6"
//!
//! [neon]
//! project_id = "cool-poetry-28343550"
//!
//! [web]
//! origin = "https://luminescent-lakehouse.vercel.app"
//!
//! [function.unitycatalog]
//! optional_secrets = ["NEON_API_KEY"]
//!
//! [[branches]]
//! match = "@default"
//! protected = true
//!
//! [[branches]]
//! match = "preview/*"
//! parent = "staging"
//! ttl = "7d"
//! compute = { min_cu = 0.25, max_cu = 1, suspend_timeout = "5m" }
//! ```

use std::path::Path;

use anyhow::Context;

pub use olai_stack_topology::deploy_check::{check_origin, check_slug, parse_duration};
pub use olai_stack_topology::deploy_config::{
    Auth, BranchRule, CliClient, Compute, DEFAULT_BRANCH_MATCH, DEPLOY_CONFIG_FILE as CONFIG_FILE,
    DEPLOY_CONFIG_SCHEMA as CONFIG_SCHEMA, DeployConfig as Config, FunctionSettings, Neon, Release,
    Web,
};

/// The repository whose GitHub releases carry the assets.
pub const DEFAULT_REPOSITORY: &str = "open-lakehouse/luminescent-lakehouse";

/// The CLI's OAuth client on each branch's Neon Auth (neon.ts's
/// `TENANT.cliClient`).
pub const DEFAULT_CLI_CLIENT: &str = "luminescent CLI";
/// Its redirect URI, the CLI's loopback listener.
pub const DEFAULT_CLI_REDIRECT: &str = "http://127.0.0.1:8765/callback";

/// Refuse a `dir` whose config is still the `luminescent.toml` that
/// `deploy.toml` replaced, naming the rename.
pub fn check_renamed(dir: &Path) -> anyhow::Result<()> {
    if !dir.join(CONFIG_FILE).exists() && dir.join("luminescent.toml").exists() {
        anyhow::bail!(
            "{} has a luminescent.toml but no {CONFIG_FILE}: rename it, and drop any \
             `[[branches]]` `authz_reset` (docs/deployment.md)",
            dir.display()
        );
    }
    Ok(())
}

/// Read and validate the `deploy.toml` in `dir`.
pub fn load(dir: &Path) -> anyhow::Result<Config> {
    check_renamed(dir)?;
    let path = dir.join(CONFIG_FILE);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("reading {} (`luminescent init` writes one)", path.display()))?;
    parse(&text).with_context(|| format!("in {}", path.display()))
}

/// Parse and validate a `deploy.toml`.
pub fn parse(text: &str) -> anyhow::Result<Config> {
    Ok(Config::parse(text)?)
}

/// `release.repository`, or [`DEFAULT_REPOSITORY`].
pub fn repository(release: &Release) -> &str {
    release.repository.as_deref().unwrap_or(DEFAULT_REPOSITORY)
}

/// `auth.cli_client`, or the default one ([`DEFAULT_CLI_CLIENT`]).
pub fn cli_client(auth: &Auth) -> CliClient {
    auth.cli_client.clone().unwrap_or_else(|| CliClient {
        name: DEFAULT_CLI_CLIENT.into(),
        redirect_uris: vec![DEFAULT_CLI_REDIRECT.into()],
    })
}

/// The Neon project: `explicit` (`--project-id`), the config's, or
/// `NEON_PROJECT_ID`.
pub fn project_id(config: &Config, explicit: Option<&str>) -> anyhow::Result<String> {
    explicit
        .map(str::to_owned)
        .or_else(|| config.neon.project_id.clone())
        .or_else(|| {
            std::env::var("NEON_PROJECT_ID")
                .ok()
                .filter(|p| !p.is_empty())
        })
        .context(
            "no Neon project: set `neon.project_id` in deploy.toml, NEON_PROJECT_ID or \
             --project-id",
        )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::manifest::Manifest;

    const FULL: &str = r#"
schema = 1
functions = ["headwaters", "authz", "unitycatalog", "workgraph"]

[release]
version = "v0.0.6"
repository = "open-lakehouse/luminescent-lakehouse"

[neon]
project_id = "cool-poetry-28343550"

[web]
origin = "https://luminescent-lakehouse.vercel.app"

[function.unitycatalog]
oauth_resource = "https://uc.example.com"
env = { EXTRA = "1" }
optional_secrets = ["NEON_API_KEY"]

[auth]
trusted_domains = ["http://localhost:4322"]
cli_client = { name = "my CLI", redirect_uris = ["http://127.0.0.1:9000/cb"] }

[[branches]]
match = "@default"
protected = true

[[branches]]
match = "preview/*"
parent = "staging"
ttl = "7d"
compute = { min_cu = 0.25, max_cu = 1, suspend_timeout = "5m" }
"#;

    const MINIMAL: &str = r#"
schema = 1
[release]
version = "0.0.6"
[web]
origin = "https://luminescent-lakehouse.vercel.app"
"#;

    fn err(text: &str) -> String {
        format!("{:#}", parse(text).unwrap_err())
    }

    #[test]
    fn parses_the_full_example() {
        let c = parse(FULL).unwrap();
        assert_eq!(c.release.version(), "0.0.6");
        assert_eq!(project_id(&c, None).unwrap(), "cool-poetry-28343550");
        assert_eq!(project_id(&c, Some("other")).unwrap(), "other");
        assert_eq!(
            c.settings("unitycatalog").optional_secrets,
            ["NEON_API_KEY"]
        );
        assert_eq!(cli_client(&c.auth).name, "my CLI");
        assert_eq!(c.branches[1].compute.as_ref().unwrap().min_cu, Some(0.25));
        // It survives a round trip, as `init` writes it.
        assert_eq!(parse(&c.to_toml()).unwrap(), c);
    }

    #[test]
    fn a_luminescent_toml_is_named_not_read() {
        let dir = std::env::temp_dir().join(format!("deploy-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("luminescent.toml"), MINIMAL).unwrap();
        let e = format!("{:#}", load(&dir).unwrap_err());
        assert!(e.contains("rename it"), "{e}");
        std::fs::write(dir.join(CONFIG_FILE), MINIMAL).unwrap();
        assert_eq!(load(&dir).unwrap(), parse(MINIMAL).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn authz_reset_is_gone() {
        // luminescent.toml's legacy reset: a fresh branch's `authz` is migrated as it is.
        let e = err(&FULL.replace("ttl = \"7d\"", "ttl = \"7d\"\nauthz_reset = \"legacy\""));
        assert!(e.contains("unknown field `authz_reset`"), "{e}");
    }

    #[test]
    fn parses_the_minimal_one_with_defaults() {
        let c = parse(MINIMAL).unwrap();
        assert_eq!(repository(&c.release), DEFAULT_REPOSITORY);
        assert_eq!(c.functions, None);
        assert!(c.branches.is_empty());
        let client = cli_client(&c.auth);
        assert_eq!(client.name, DEFAULT_CLI_CLIENT);
        assert_eq!(client.redirect_uris, [DEFAULT_CLI_REDIRECT]);
    }

    #[test]
    fn rejects_other_schemas_before_anything_else() {
        let newer = MINIMAL.replace("schema = 1", "schema = 2\nfuture_key = true");
        assert!(
            err(&newer).contains("`schema = 2` is not supported"),
            "{}",
            err(&newer)
        );
        assert!(err(&MINIMAL.replace("schema = 1", "")).contains("`schema` is missing"));
        assert!(err(&MINIMAL.replace("schema = 1", "schema = \"1\"")).contains("not an integer"));
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(
            err(&format!("{MINIMAL}\n[neon]\nproject = \"x\"\n"))
                .contains("unknown field `project`")
        );
        assert!(err(&format!("{MINIMAL}\nextra = 1\n")).contains("unknown field `extra`"));
    }

    #[test]
    fn rejects_bad_values() {
        let with = |from: &str, to: &str| err(&FULL.replace(from, to));
        assert!(with("v0.0.6", "latest").contains("not a version"));
        assert!(with("open-lakehouse/luminescent-lakehouse", "nope").contains("not `owner/name`"));
        for origin in [
            "http://luminescent-lakehouse.vercel.app",
            "https://luminescent-lakehouse.vercel.app:8443",
            "https://luminescent-lakehouse.vercel.app/pages",
        ] {
            let e = with("https://luminescent-lakehouse.vercel.app", origin);
            assert!(e.contains("`web.origin`"), "{origin}: {e}");
        }
        assert!(
            with("\"authz\", \"unitycatalog\"", "\"Authz\", \"unitycatalog\"")
                .contains("not a function slug")
        );
        assert!(with("\"authz\", \"unitycatalog\"", "\"authz\", \"authz\"").contains("twice"));
        assert!(with("ttl = \"7d\"", "ttl = \"a week\"").contains("not a duration"));
        assert!(
            with("suspend_timeout = \"5m\"", "suspend_timeout = \"5y\"").contains("not a duration")
        );
        assert!(with("min_cu = 0.25", "min_cu = 2").contains("above"));
        assert!(with("match = \"preview/*\"", "match = \"@default\"").contains("twice"));
        assert!(with("match = \"preview/*\"", "match = \"@preview\"").contains("only `@` match"));
        let e = with("EXTRA = \"1\"", "EXTRA = \"${AUTHZ_URL}\"");
        assert!(e.contains("`function.unitycatalog.env.EXTRA`"), "{e}");
        parse(&FULL.replace("EXTRA = \"1\"", "AUTHZ_URL = \"${AUTHZ_FUNCTION_URL}\"")).unwrap();
    }

    /// v0.0.6's manifest, with unitycatalog requiring authz as later
    /// releases say.
    fn manifest_requiring_authz() -> Manifest {
        let mut v: serde_json::Value =
            serde_json::from_slice(include_bytes!("../tests/fixtures/manifest-v0.0.6.json"))
                .unwrap();
        v["functions"]["unitycatalog"]["requires"] = serde_json::json!(["authz"]);
        crate::manifest::parse(&serde_json::to_vec(&v).unwrap()).unwrap()
    }

    #[test]
    fn deployed_checks_the_list_against_the_release() {
        let manifest = manifest_requiring_authz();
        let with = |list: &str| {
            parse(&MINIMAL.replace("schema = 1", &format!("schema = 1\nfunctions = {list}")))
                .unwrap()
        };
        // All of the release's when absent; a list as given otherwise.
        assert_eq!(
            parse(MINIMAL).unwrap().deployed(&manifest).unwrap(),
            ["authz", "headwaters", "unitycatalog", "workgraph"]
        );
        assert_eq!(
            with(r#"["unitycatalog", "authz"]"#)
                .deployed(&manifest)
                .unwrap(),
            ["unitycatalog", "authz"]
        );
        assert_eq!(
            with(r#"["headwaters"]"#).deployed(&manifest).unwrap(),
            ["headwaters"]
        );

        // A function without one it requires (#304).
        let e = with(r#"["headwaters", "unitycatalog"]"#)
            .deployed(&manifest)
            .unwrap_err()
            .to_string();
        assert!(
            e.ends_with(
                "`functions`: unitycatalog requires authz, which the list leaves out (add \"authz\")"
            ),
            "{e}"
        );

        // A slug the release doesn't have, in the list or as a table.
        let e = with(r#"["opensharing"]"#)
            .deployed(&manifest)
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("release 0.0.6 has no function 'opensharing' (it has authz, headwaters"),
            "{e}"
        );
        let e = parse(&format!("{MINIMAL}\n[function.opensharing]\n"))
            .unwrap()
            .deployed(&manifest)
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("`[function.opensharing]`: release 0.0.6 has no function"),
            "{e}"
        );
    }

    #[test]
    fn release_overrides_the_pin() {
        let c = parse(MINIMAL).unwrap();
        assert_eq!(
            c.clone()
                .with_release(Some("v0.0.7"))
                .unwrap()
                .release
                .version(),
            "0.0.7"
        );
        assert_eq!(c.clone().with_release(None).unwrap(), c);
        let e = c.with_release(Some("latest")).unwrap_err();
        assert!(format!("{e:#}").contains("not a version"), "{e:#}");
    }

    #[test]
    fn durations() {
        assert_eq!(
            parse_duration("7d").unwrap(),
            Duration::from_secs(7 * 86_400)
        );
        assert_eq!(parse_duration("5m").unwrap(), Duration::from_secs(300));
        assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
        for bad in ["", "d", "0d", "7", "7 d", "-1h"] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }
}
