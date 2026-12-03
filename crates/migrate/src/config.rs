//! `luminescent.toml`: what a deploy repository pins and configures. It is the
//! contract trestle's Neon renderer (open-lakehouse/trestle#364) will emit from
//! a plan, so it is typed, versioned (`schema = 1`) and strict: unknown keys
//! are errors. docs/deployment.md ("Deploying from your own repository") is its
//! reference.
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
//! authz_reset = "legacy"
//! compute = { min_cu = 0.25, max_cu = 1, suspend_timeout = "5m" }
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::manifest::Manifest;

/// The file, at the deploy repository's root.
pub const CONFIG_FILE: &str = "luminescent.toml";

/// The `schema` this CLI reads. Bumped on any change an older CLI would
/// misread; a newer CLI keeps reading older schemas.
pub const CONFIG_SCHEMA: u32 = 1;

/// The repository whose GitHub releases carry the assets.
pub const DEFAULT_REPOSITORY: &str = "open-lakehouse/luminescent-lakehouse";

/// The CLI's OAuth client on each branch's Neon Auth (neon.ts's
/// `TENANT.cliClient`).
pub const DEFAULT_CLI_CLIENT: &str = "luminescent CLI";
/// Its redirect URI, the CLI's loopback listener.
pub const DEFAULT_CLI_REDIRECT: &str = "http://127.0.0.1:8765/callback";

/// The branch rule matching the project's default branch.
pub const DEFAULT_BRANCH_MATCH: &str = "@default";

/// A parsed and validated `luminescent.toml`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// [`CONFIG_SCHEMA`].
    pub schema: u32,
    /// The functions to deploy, by slug; every function of the release when
    /// absent. `authz` is the others' policy decision point, so a release's
    /// services generally need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub functions: Option<Vec<String>>,
    pub release: Release,
    #[serde(default, skip_serializing_if = "Neon::is_empty")]
    pub neon: Neon,
    pub web: Web,
    /// Per-function settings, by slug.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub function: BTreeMap<String, FunctionSettings>,
    #[serde(default, skip_serializing_if = "Auth::is_default")]
    pub auth: Auth,
    /// The branch policy, first match wins: what neon.ts's `branch` hook
    /// returns for a branch, and how `deploy` creates and migrates it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<BranchRule>,
}

/// `[release]`: the env release (`v*`) deployed.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Release {
    /// Its version (`0.0.6`; a leading `v` is allowed).
    pub version: String,
    /// `owner/name` of the GitHub repository its assets are attached to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
}

impl Release {
    /// The version without a leading `v`.
    pub fn version(&self) -> &str {
        self.version.strip_prefix('v').unwrap_or(&self.version)
    }

    /// [`Release::repository`], or [`DEFAULT_REPOSITORY`].
    pub fn repository(&self) -> &str {
        self.repository.as_deref().unwrap_or(DEFAULT_REPOSITORY)
    }
}

/// `[neon]`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Neon {
    /// The Neon project; `--project-id` or `NEON_PROJECT_ID` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

impl Neon {
    fn is_empty(&self) -> bool {
        self.project_id.is_none()
    }
}

/// `[web]`: where the Neon Auth pages (`apps/web`) are served.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Web {
    /// An `https://` origin, without a path or port: the shared deployment
    /// (`https://luminescent-lakehouse.vercel.app`) or a self-hosted one.
    pub origin: String,
}

/// `[function.<slug>]`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FunctionSettings {
    /// The `aud` its tokens carry, in place of the release's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_resource: Option<String>,
    /// Non-secret env, over the release's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Release secrets this deployment can do without (`secrets check` notes
    /// them instead of failing), e.g. unitycatalog's `NEON_API_KEY` where it
    /// vends no storage keys.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_secrets: Vec<String>,
}

/// `[auth]`: Neon Auth on each branch, beyond what `[web]` implies.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    /// Trusted domains besides the web origin.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_domains: Vec<String>,
    /// The CLI's public OAuth client; [`DEFAULT_CLI_CLIENT`] when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_client: Option<CliClient>,
}

impl Auth {
    fn is_default(&self) -> bool {
        *self == Auth::default()
    }

    /// [`Auth::cli_client`], or the default one.
    pub fn cli_client(&self) -> CliClient {
        self.cli_client.clone().unwrap_or_else(|| CliClient {
            name: DEFAULT_CLI_CLIENT.into(),
            redirect_uris: vec![DEFAULT_CLI_REDIRECT.into()],
        })
    }
}

/// A public OAuth client.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CliClient {
    pub name: String,
    pub redirect_uris: Vec<String>,
}

/// `[[branches]]`: the policy for the branches it matches.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BranchRule {
    /// A glob over the branch name (`*` matches anything, `/` included), or
    /// `@default` for the project's default branch.
    #[serde(rename = "match")]
    pub pattern: String,
    /// Neon's branch protection; `deploy` passes `--allow-protected` to such a
    /// branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected: Option<bool>,
    /// The branch `deploy` creates it from when it is missing; the project's
    /// default branch when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// How long it lives (`7d`, `12h`, `30m`): its expiry when `deploy` creates
    /// it, and neon.ts's `ttl`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
    /// Its compute's autoscaling and suspend settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute: Option<Compute>,
    /// Whether `migrate` resets an `authz` schema from before olai-auth's
    /// migrations; for throwaway branches that inherit one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authz_reset: Option<AuthzReset>,
}

/// `compute = { … }` of a [`BranchRule`].
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Compute {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_cu: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cu: Option<f64>,
    /// `5m`, `1h`, … ([`parse_duration`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspend_timeout: Option<String>,
}

/// When `migrate` drops an `authz` schema before migrating it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AuthzReset {
    /// Never (staging, production: reset by hand).
    #[default]
    Never,
    /// Only one from before olai-auth's migrations (`--reset-legacy`).
    Legacy,
}

impl Config {
    /// Read and validate `luminescent.toml` in `dir`.
    pub fn load(dir: &Path) -> anyhow::Result<Config> {
        let path = dir.join(CONFIG_FILE);
        let text = std::fs::read_to_string(&path).with_context(|| {
            format!("reading {} (`luminescent init` writes one)", path.display())
        })?;
        Config::parse(&text).with_context(|| format!("in {}", path.display()))
    }

    /// Parse and validate a `luminescent.toml`.
    pub fn parse(text: &str) -> anyhow::Result<Config> {
        // The schema first, so a newer file fails on its schema, not on a key
        // this CLI doesn't know.
        let table: toml::Table = toml::from_str(text).context("not valid TOML")?;
        match table.get("schema") {
            None => bail!("`schema` is missing (this CLI reads schema {CONFIG_SCHEMA})"),
            Some(toml::Value::Integer(n)) if *n == i64::from(CONFIG_SCHEMA) => {}
            Some(toml::Value::Integer(n)) => bail!(
                "`schema = {n}` is not supported: this CLI reads schema {CONFIG_SCHEMA} (a newer CLI may read it)"
            ),
            Some(other) => bail!("`schema` is {other}, not an integer"),
        }
        let config: Config = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    /// The TOML, as `init` writes it.
    pub fn to_toml(&self) -> anyhow::Result<String> {
        Ok(toml::to_string(self)?)
    }

    fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            is_version(self.release.version()),
            "`release.version` '{}' is not a version like 0.0.6",
            self.release.version
        );
        let repository = self.release.repository();
        ensure!(
            repository.split('/').count() == 2 && repository.split('/').all(is_github_name),
            "`release.repository` '{repository}' is not `owner/name`"
        );
        if let Some(project) = &self.neon.project_id {
            ensure!(
                !project.is_empty()
                    && project
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-'),
                "`neon.project_id` '{project}' is not a Neon project id"
            );
        }
        check_origin(&self.web.origin).context("`web.origin`")?;
        if let Some(functions) = &self.functions {
            let mut seen = BTreeSet::new();
            for slug in functions {
                check_slug(slug).context("`functions`")?;
                ensure!(seen.insert(slug), "`functions` lists '{slug}' twice");
            }
        }
        for (slug, settings) in &self.function {
            check_slug(slug).with_context(|| format!("`[function.{slug}]`"))?;
            if let Some(resource) = &settings.oauth_resource {
                url::Url::parse(resource)
                    .with_context(|| format!("`function.{slug}.oauth_resource` is not a URL"))?;
            }
            for (name, value) in &settings.env {
                crate::render::function_refs(value)
                    .with_context(|| format!("`function.{slug}.env.{name}`"))?;
            }
        }
        for domain in &self.auth.trusted_domains {
            url::Url::parse(domain)
                .with_context(|| format!("`auth.trusted_domains`: '{domain}' is not a URL"))?;
        }
        let client = self.auth.cli_client();
        ensure!(!client.name.is_empty(), "`auth.cli_client.name` is empty");
        ensure!(
            !client.redirect_uris.is_empty(),
            "`auth.cli_client.redirect_uris` is empty"
        );
        let mut patterns = BTreeSet::new();
        for rule in &self.branches {
            let at = format!("`[[branches]]` '{}'", rule.pattern);
            ensure!(
                !rule.pattern.is_empty(),
                "a `[[branches]]` rule has an empty `match`"
            );
            ensure!(patterns.insert(&rule.pattern), "{at} appears twice");
            ensure!(
                !rule.pattern.starts_with('@') || rule.pattern == DEFAULT_BRANCH_MATCH,
                "{at}: the only `@` match is `{DEFAULT_BRANCH_MATCH}`"
            );
            if let Some(ttl) = &rule.ttl {
                parse_duration(ttl).with_context(|| format!("{at}: `ttl`"))?;
            }
            if let Some(compute) = &rule.compute {
                if let Some(timeout) = &compute.suspend_timeout {
                    parse_duration(timeout)
                        .with_context(|| format!("{at}: `compute.suspend_timeout`"))?;
                }
                for cu in [compute.min_cu, compute.max_cu].into_iter().flatten() {
                    ensure!(cu > 0.0, "{at}: compute units must be positive");
                }
                if let (Some(min), Some(max)) = (compute.min_cu, compute.max_cu) {
                    ensure!(min <= max, "{at}: `compute.min_cu` is above `max_cu`");
                }
            }
        }
        Ok(())
    }

    /// This config with `version` (`--release`) in place of the pinned
    /// release: e.g. a candidate built from the deploy's own commit, as this
    /// repository's CI deploys it.
    pub fn with_release(mut self, version: Option<&str>) -> anyhow::Result<Config> {
        if let Some(version) = version {
            self.release.version = version.to_owned();
            self.validate().context("`--release`")?;
        }
        Ok(self)
    }

    /// The Neon project: `explicit` (`--project-id`), this file's, or
    /// `NEON_PROJECT_ID`.
    pub fn project_id(&self, explicit: Option<&str>) -> anyhow::Result<String> {
        explicit
            .map(str::to_owned)
            .or_else(|| self.neon.project_id.clone())
            .or_else(|| std::env::var("NEON_PROJECT_ID").ok().filter(|p| !p.is_empty()))
            .context("no Neon project: set `neon.project_id` in luminescent.toml, NEON_PROJECT_ID or --project-id")
    }

    /// The release's functions this deployment ships, checked against its
    /// manifest: each one in it, and with every function it `requires`.
    pub fn deployed<'m>(&self, manifest: &'m Manifest) -> anyhow::Result<Vec<&'m str>> {
        let known = || {
            manifest
                .functions
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        };
        for slug in self.function.keys() {
            ensure!(
                manifest.functions.contains_key(slug),
                "`[function.{slug}]`: release {} has no function '{slug}' (it has {})",
                manifest.version,
                known()
            );
        }
        let deployed: Vec<&str> = match &self.functions {
            None => manifest.functions.keys().map(String::as_str).collect(),
            Some(list) => list
                .iter()
                .map(|slug| {
                    manifest
                        .functions
                        .get_key_value(slug)
                        .map(|(k, _)| k.as_str())
                        .with_context(|| {
                            format!(
                                "`functions`: release {} has no function '{slug}' (it has {})",
                                manifest.version,
                                known()
                            )
                        })
                })
                .collect::<anyhow::Result<_>>()?,
        };
        // A function without one it requires deploys, then fails (unitycatalog
        // without authz answers 503): refuse the list before anything runs.
        let missing: Vec<String> = deployed
            .iter()
            .filter_map(|slug| {
                let left_out: Vec<&str> = manifest.functions[*slug]
                    .requires
                    .iter()
                    .map(String::as_str)
                    .filter(|r| !deployed.contains(r))
                    .collect();
                (!left_out.is_empty()).then(|| format!("{slug} requires {}", left_out.join(", ")))
            })
            .collect();
        if !missing.is_empty() {
            let mut add: Vec<&str> = deployed
                .iter()
                .flat_map(|slug| {
                    manifest.functions[*slug]
                        .requires
                        .iter()
                        .map(String::as_str)
                })
                .filter(|r| !deployed.contains(r))
                .collect();
            add.sort_unstable();
            add.dedup();
            bail!(
                "`functions`: {}, which the list leaves out (add {})",
                missing.join("; "),
                add.iter()
                    .map(|r| format!("\"{r}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        Ok(deployed)
    }

    /// The settings of `slug` (defaults when it has no table).
    pub fn settings(&self, slug: &str) -> FunctionSettings {
        self.function.get(slug).cloned().unwrap_or_default()
    }
}

/// `1.2.3`, optionally with a `-pre` or `+build` suffix.
fn is_version(v: &str) -> bool {
    let core = v.split(['-', '+']).next().unwrap_or_default();
    let parts: Vec<_> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

fn is_github_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// A Neon Function slug: 1 to 20 lowercase letters and digits.
pub fn check_slug(slug: &str) -> anyhow::Result<()> {
    ensure!(
        (1..=20).contains(&slug.len())
            && slug
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
        "'{slug}' is not a function slug (1 to 20 lowercase letters and digits)"
    );
    Ok(())
}

/// An `https://` origin with no path, port, query or credentials, as
/// neon.ts's `authPages` requires of the web origin.
pub fn check_origin(origin: &str) -> anyhow::Result<()> {
    let url = url::Url::parse(origin).with_context(|| format!("'{origin}' is not a URL"))?;
    ensure!(url.scheme() == "https", "'{origin}' is not https");
    ensure!(url.port().is_none(), "'{origin}' has a port");
    ensure!(
        url.path() == "/" && url.query().is_none() && url.fragment().is_none(),
        "'{origin}' has a path; give the origin only"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "'{origin}' has credentials"
    );
    Ok(())
}

/// `30s`, `5m`, `12h`, `7d`, `2w`.
pub fn parse_duration(s: &str) -> anyhow::Result<Duration> {
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: u64 = n
        .parse()
        .ok()
        .filter(|n| *n > 0)
        .with_context(|| format!("'{s}' is not a duration like 7d, 12h or 5m"))?;
    let secs = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        "w" => 604_800,
        _ => bail!("'{s}' is not a duration like 7d, 12h or 5m"),
    };
    Ok(Duration::from_secs(n * secs))
}

#[cfg(test)]
mod tests {
    use super::*;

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
authz_reset = "legacy"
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
        format!("{:#}", Config::parse(text).unwrap_err())
    }

    #[test]
    fn parses_the_full_example() {
        let c = Config::parse(FULL).unwrap();
        assert_eq!(c.release.version(), "0.0.6");
        assert_eq!(c.project_id(None).unwrap(), "cool-poetry-28343550");
        assert_eq!(c.project_id(Some("other")).unwrap(), "other");
        assert_eq!(
            c.settings("unitycatalog").optional_secrets,
            ["NEON_API_KEY"]
        );
        assert_eq!(c.auth.cli_client().name, "my CLI");
        assert_eq!(c.branches[1].authz_reset, Some(AuthzReset::Legacy));
        assert_eq!(c.branches[1].compute.as_ref().unwrap().min_cu, Some(0.25));
        // It survives a round trip, as `init` writes it.
        assert_eq!(Config::parse(&c.to_toml().unwrap()).unwrap(), c);
    }

    #[test]
    fn parses_the_minimal_one_with_defaults() {
        let c = Config::parse(MINIMAL).unwrap();
        assert_eq!(c.release.repository(), DEFAULT_REPOSITORY);
        assert_eq!(c.functions, None);
        assert!(c.branches.is_empty());
        let client = c.auth.cli_client();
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
        Config::parse(&FULL.replace("EXTRA = \"1\"", "AUTHZ_URL = \"${AUTHZ_FUNCTION_URL}\""))
            .unwrap();
    }

    /// v0.0.6's manifest, with unitycatalog requiring authz as later
    /// releases say.
    fn manifest_requiring_authz() -> Manifest {
        let mut v: serde_json::Value =
            serde_json::from_slice(include_bytes!("../tests/fixtures/manifest-v0.0.6.json"))
                .unwrap();
        v["functions"]["unitycatalog"]["requires"] = serde_json::json!(["authz"]);
        Manifest::parse(&serde_json::to_vec(&v).unwrap()).unwrap()
    }

    #[test]
    fn deployed_checks_the_list_against_the_release() {
        let manifest = manifest_requiring_authz();
        let with = |list: &str| {
            Config::parse(
                &MINIMAL.replace("schema = 1", &format!("schema = 1\nfunctions = {list}")),
            )
            .unwrap()
        };
        // All of the release's when absent; a list as given otherwise.
        assert_eq!(
            Config::parse(MINIMAL).unwrap().deployed(&manifest).unwrap(),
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
        assert_eq!(
            e,
            "`functions`: unitycatalog requires authz, which the list leaves out (add \"authz\")"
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
        let e = Config::parse(&format!("{MINIMAL}\n[function.opensharing]\n"))
            .unwrap()
            .deployed(&manifest)
            .unwrap_err()
            .to_string();
        assert!(
            e.starts_with("`[function.opensharing]`: release 0.0.6 has no function"),
            "{e}"
        );
    }

    #[test]
    fn release_overrides_the_pin() {
        let c = Config::parse(MINIMAL).unwrap();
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
