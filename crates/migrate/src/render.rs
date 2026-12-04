//! `.luminescent/lakehouse.ts`: the release's functions, triggers and buckets, and the
//! `[[branches]]` policy, as `@neon/config` takes them. The deploy repo's
//! neon.ts spreads it (`defineConfig({ auth: true, ...lakehouse })`) and keeps
//! anything of its own; upgrading is a pin bump and `luminescent fetch`.
//!
//! `@neon/config` loads neon.ts with jiti, which resolves this gitignored
//! local import like any other; it uses no type stripping or bundling of its
//! own, and nothing in the deploy path reads `.gitignore`. The file is
//! erasable TypeScript with no imports, and its values are JSON literals in a
//! fixed order (functions in deploy order, env sorted), so the same inputs
//! render the same file.
//!
//! An env value may refer to another function's URL as `${<SLUG>_FUNCTION_URL}`
//! (the slug in capitals: `${AUTHZ_FUNCTION_URL}`), as trestle renders a
//! deployment's wiring and the release's unitycatalog finds its PDP. Neon gives
//! a function its URL when it is first deployed on a branch, so the URLs come
//! from the branch (`luminescent deploy`), and a variable whose function isn't
//! there yet is left out and reported as pending until a second `neon deploy`.

use std::collections::BTreeMap;

use anyhow::{Context, bail, ensure};
use serde_json::{Map, Value, json};

use crate::branch;
use crate::config::Config;
use crate::manifest::Manifest;

/// Where `fetch` writes it, under the deploy repository.
pub const LAKEHOUSE_TS: &str = ".luminescent/lakehouse.ts";

/// The variable that refers to the function `slug`'s URL in env values
/// (trestle's `function_url_var`): `authz` → `AUTHZ_FUNCTION_URL`.
pub fn function_url_var(slug: &str) -> String {
    format!("{}_FUNCTION_URL", slug.to_ascii_uppercase())
}

/// The functions `value` refers to (`${<SLUG>_FUNCTION_URL}`), in order. Any
/// other `${…}` is an error: it is the only substitution there is.
pub fn function_refs(value: &str) -> anyhow::Result<Vec<String>> {
    let mut slugs = Vec::new();
    let mut rest = value;
    while let Some(i) = rest.find("${") {
        let after = &rest[i + 2..];
        let end = after
            .find('}')
            .with_context(|| format!("an unclosed `${{` in '{value}'"))?;
        let name = &after[..end];
        let slug = name
            .strip_suffix("_FUNCTION_URL")
            .filter(|s| {
                !s.is_empty()
                    && s.chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            })
            .with_context(|| {
                format!(
                    "`${{{name}}}`: env values only refer to `${{<SLUG>_FUNCTION_URL}}`, a deployed function's URL"
                )
            })?;
        slugs.push(slug.to_ascii_lowercase());
        rest = &after[end + 1..];
    }
    Ok(slugs)
}

/// `value` with its references replaced by the URLs in `urls` (slug → URL,
/// without a trailing `/`), or `None` while one of them is unknown.
fn resolve(value: &str, urls: &BTreeMap<String, String>) -> anyhow::Result<Option<String>> {
    let mut out = value.to_owned();
    for slug in function_refs(value)? {
        let Some(url) = urls.get(&slug) else {
            return Ok(None);
        };
        out = out.replace(
            &format!("${{{}}}", function_url_var(&slug)),
            url.trim_end_matches('/'),
        );
    }
    Ok(Some(out))
}

/// A rendered `lakehouse.ts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendered {
    pub ts: String,
    /// The env left out because a function it refers to has no URL yet, as
    /// `<slug>.<VAR>`.
    pub pending: Vec<String>,
}

/// Render `lakehouse.ts` for the functions `config` deploys from `manifest`.
/// `sources` maps each to its `source` directory, relative to the deploy
/// repository (where neon.ts is); `urls`, the branch's function URLs by slug,
/// resolves the env's `${<SLUG>_FUNCTION_URL}` references.
pub fn lakehouse_ts(
    manifest: &Manifest,
    config: &Config,
    sources: &BTreeMap<String, String>,
    urls: &BTreeMap<String, String>,
) -> anyhow::Result<Rendered> {
    let mut functions = Map::new();
    let mut triggers = Map::new();
    let mut pending = Vec::new();
    let deployed = config.deployed(manifest)?;
    for &slug in &deployed {
        let function = &manifest.functions[slug];
        let Some(source) = sources.get(slug) else {
            bail!("no source for function '{slug}'");
        };
        let mut env = function.env.clone();
        env.extend(config.settings(slug).env);
        let mut resolved = BTreeMap::new();
        for (name, value) in env {
            let at = || format!("function '{slug}', env {name}");
            for target in function_refs(&value).with_context(at)? {
                ensure!(
                    deployed.contains(&target.as_str()),
                    "{}: `${{{}}}` refers to '{target}', which this deployment doesn't ship",
                    at(),
                    function_url_var(&target)
                );
            }
            match resolve(&value, urls)? {
                Some(value) => {
                    resolved.insert(name, value);
                }
                None => pending.push(format!("{slug}.{name}")),
            }
        }
        let env = resolved;
        let mut entry = Map::new();
        if let Some(name) = &function.name {
            entry.insert("name".into(), name.clone().into());
        }
        entry.insert("source".into(), source.clone().into());
        // The zips are prebuilt dist/s (`index.mjs` + the native addon).
        entry.insert("bundler".into(), "none".into());
        entry.insert("env".into(), json!(env));
        functions.insert(slug.to_owned(), Value::Object(entry));
        for (name, trigger) in &function.triggers {
            ensure!(
                triggers.insert(name.clone(), trigger.clone()).is_none(),
                "two functions have a trigger named '{name}'"
            );
        }
    }
    let rules: Vec<Value> = config
        .branches
        .iter()
        .map(
            |rule| json!({ "pattern": branch::regex_source(rule), "policy": branch::policy(rule) }),
        )
        .collect();

    let commit = manifest
        .commit
        .as_deref()
        .map(|c| format!(" (commit {})", &c[..c.len().min(12)]))
        .unwrap_or_default();
    let pretty = |v: &Value| serde_json::to_string_pretty(v).expect("JSON values serialize");
    let ts = format!(
        r#"// Generated by `luminescent fetch` from luminescent-lakehouse v{version}{commit}.
// Don't edit it: change deploy.toml (or the release pin) and run
// `luminescent fetch` again. neon.ts spreads it:
//
//   export default defineConfig({{ auth: true, ...lakehouse }});

/** The release these functions come from. */
export const release = {release};

/** The release's functions, as `neon deploy` ships them. */
export const functions = {functions};

/** The release's triggers, for the functions above. */
export const triggers = {triggers};

/** The buckets the release's functions need. */
export const buckets = {buckets};

/** deploy.toml's `[[branches]]`, first match wins (`pattern: null`: the default branch). */
const rules = {rules};

/** neon.ts's `branch` hook: the policy of the first rule matching the branch. */
export function branch(b: {{ name: string; isDefault: boolean }}) {{
  for (const r of rules) {{
    if (r.pattern === null ? b.isDefault : new RegExp(r.pattern).test(b.name)) return r.policy;
  }}
  return {{}};
}}

export default {{ functions, triggers, buckets, branch }};
"#,
        version = manifest.version,
        release = Value::from(manifest.version.clone()),
        functions = pretty(&Value::Object(functions)),
        triggers = pretty(&Value::Object(triggers)),
        buckets = pretty(&json!(manifest.buckets)),
        rules = pretty(&Value::Array(rules)),
    );
    Ok(Rendered { ts, pending })
}

#[cfg(test)]
mod tests {
    use super::*;

    const V006: &[u8] = include_bytes!("../tests/fixtures/manifest-v0.0.6.json");
    const GOLDEN: &str = "tests/fixtures/lakehouse-v0.0.6.ts";

    fn config() -> Config {
        Config::parse(
            r#"
schema = 1
functions = ["headwaters", "authz", "unitycatalog"]
[release]
version = "0.0.6"
[web]
origin = "https://luminescent-lakehouse.vercel.app"
[function.unitycatalog]
env = { EXTRA = "from deploy.toml" }
[[branches]]
match = "@default"
protected = true
[[branches]]
match = "preview/*"
ttl = "7d"
compute = { min_cu = 0.25, max_cu = 1, suspend_timeout = "5m" }
"#,
        )
        .unwrap()
    }

    fn sources(slugs: &[&str]) -> BTreeMap<String, String> {
        slugs
            .iter()
            .map(|s| (s.to_string(), format!(".luminescent/v0.0.6/dist/{s}")))
            .collect()
    }

    /// `UPDATE_GOLDEN=1 cargo test -p luminescent-migrate render` rewrites it.
    #[test]
    fn matches_the_golden_file() {
        let manifest = crate::manifest::parse(V006).unwrap();
        let out = lakehouse_ts(
            &manifest,
            &config(),
            &sources(&["authz", "headwaters", "unitycatalog"]),
            &BTreeMap::new(),
        )
        .unwrap()
        .ts;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(GOLDEN);
        if std::env::var_os("UPDATE_GOLDEN").is_some() {
            std::fs::write(&path, &out).unwrap();
        }
        let golden = std::fs::read_to_string(&path).expect("the golden file (UPDATE_GOLDEN=1)");
        assert_eq!(
            out, golden,
            "lakehouse.ts changed; UPDATE_GOLDEN=1 to accept"
        );
        // workgraph isn't deployed: neither it nor its env appears.
        assert!(!out.contains("workgraph"));
        assert!(out.contains("from deploy.toml"));
        assert!(out.contains("headwaters-projection"));
        // v0.0.6 has no buckets.
        assert!(out.contains("export const buckets = {};"));
    }

    #[test]
    fn renders_the_buckets() {
        let mut manifest = crate::manifest::parse(V006).unwrap();
        manifest
            .buckets
            .insert("lakehouse".into(), serde_json::json!({}));
        let out = lakehouse_ts(
            &manifest,
            &config(),
            &sources(&["authz", "headwaters", "unitycatalog"]),
            &BTreeMap::new(),
        )
        .unwrap()
        .ts;
        assert!(
            out.contains("export const buckets = {\n  \"lakehouse\": {}\n};"),
            "{out}"
        );
        assert!(out.contains("export default { functions, triggers, buckets, branch };"));
    }

    #[test]
    fn needs_a_source_per_function() {
        let manifest = crate::manifest::parse(V006).unwrap();
        let e =
            lakehouse_ts(&manifest, &config(), &sources(&["authz"]), &BTreeMap::new()).unwrap_err();
        assert!(e.to_string().contains("no source"), "{e}");
    }

    #[test]
    fn reads_function_url_references() {
        assert_eq!(function_url_var("authz"), "AUTHZ_FUNCTION_URL");
        assert_eq!(
            function_refs("${AUTHZ_FUNCTION_URL}/v1 or ${UC2_FUNCTION_URL}").unwrap(),
            ["authz", "uc2"]
        );
        assert!(function_refs("no refs, $HOME, {x}").unwrap().is_empty());
        for bad in [
            "${AUTHZ_URL}",
            "${_FUNCTION_URL}",
            "${authz_FUNCTION_URL}",
            "${AUTHZ_FUNCTION_URL",
        ] {
            assert!(function_refs(bad).is_err(), "{bad}");
        }
    }

    /// unitycatalog's AUTHZ_URL as trestle renders it (and the release ships it).
    fn wired() -> Config {
        let mut c = config();
        c.function
            .get_mut("unitycatalog")
            .unwrap()
            .env
            .insert("AUTHZ_URL".into(), "${AUTHZ_FUNCTION_URL}".into());
        c
    }

    #[test]
    fn resolves_references_from_the_branch() {
        let manifest = crate::manifest::parse(V006).unwrap();
        let srcs = sources(&["authz", "headwaters", "unitycatalog"]);
        let config = wired();

        // A branch without authz yet: the variable waits.
        let first = lakehouse_ts(&manifest, &config, &srcs, &BTreeMap::new()).unwrap();
        assert_eq!(first.pending, ["unitycatalog.AUTHZ_URL"]);
        assert!(!first.ts.contains("AUTHZ_URL\""), "{}", first.ts);
        assert!(!first.ts.contains("${"), "{}", first.ts);

        let urls = BTreeMap::from([(
            "authz".to_owned(),
            "https://br-x-authz.compute.example.neon.tech/".to_owned(),
        )]);
        let second = lakehouse_ts(&manifest, &config, &srcs, &urls).unwrap();
        assert!(second.pending.is_empty());
        assert!(
            second
                .ts
                .contains(r#""AUTHZ_URL": "https://br-x-authz.compute.example.neon.tech","#),
            "{}",
            second.ts
        );
    }

    #[test]
    fn a_reference_needs_a_deployed_function() {
        let manifest = crate::manifest::parse(V006).unwrap();
        let mut config = wired();
        config.functions = Some(vec!["headwaters".into(), "unitycatalog".into()]);
        let e = lakehouse_ts(
            &manifest,
            &config,
            &sources(&["headwaters", "unitycatalog"]),
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert!(e.to_string().contains("doesn't ship"), "{e:#}");
    }
}
