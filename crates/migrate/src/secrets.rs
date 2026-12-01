//! `luminescent secrets check <branch>`: the deployed functions' secrets
//! (the manifest's per-function `secrets`) a branch is missing, each with the
//! command that sets it. Secrets are set once per branch, never in neon.ts:
//! `neon deploy` only writes the env neon.ts declares, and child branches
//! inherit their parent's.

use std::path::Path;

use crate::config::Config;
use crate::manifest::Manifest;
use crate::neon_ops::NeonOps;

/// A secret a function on the branch lacks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub function: String,
    pub secret: String,
    /// luminescent.toml lists it in `optional_secrets`.
    pub optional: bool,
    /// The function isn't deployed on the branch at all.
    pub undeployed: bool,
}

/// What the branch lacks, in deploy order.
pub async fn check(
    ops: &dyn NeonOps,
    project: &str,
    branch: &str,
    config: &Config,
    manifest: &Manifest,
) -> anyhow::Result<Vec<Missing>> {
    let mut missing = Vec::new();
    for slug in config.deployed(manifest)? {
        let secrets = &manifest.functions[slug].secrets;
        if secrets.is_empty() {
            continue;
        }
        let optional = config.settings(slug).optional_secrets;
        let have = ops.function_env(project, branch, slug).await?;
        for secret in secrets {
            if have.as_ref().is_some_and(|h| h.contains(secret)) {
                continue;
            }
            missing.push(Missing {
                function: slug.to_owned(),
                secret: secret.clone(),
                optional: optional.contains(secret),
                undeployed: have.is_none(),
            });
        }
    }
    Ok(missing)
}

/// The command that sets `m` on the branch: a redeploy of the function's
/// source with the value (`neon deploy` keeps env it doesn't declare).
pub fn set_command(m: &Missing, project: &str, branch: &str, source: &Path) -> String {
    format!(
        "neon functions deploy {} --project-id {project} --branch {} --src {} --no-bundle --env {}=<value>",
        m.function,
        shell_quote(branch),
        shell_quote(&source.display().to_string()),
        m.secret
    )
}

fn shell_quote(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_./:@".contains(c))
    {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// Print the report; whether any required secret is missing.
pub fn report(
    missing: &[Missing],
    project: &str,
    branch: &str,
    source: impl Fn(&str) -> std::path::PathBuf,
) -> bool {
    let required = missing.iter().filter(|m| !m.optional).count();
    for m in missing {
        let what = if m.optional { "optional" } else { "missing" };
        let note = if m.undeployed {
            " (the function isn't deployed yet)"
        } else {
            ""
        };
        println!("  {what}: {} needs {}{note}", m.function, m.secret);
        if !m.optional {
            println!(
                "    {}",
                set_command(m, project, branch, &source(&m.function))
            );
        }
    }
    if required == 0 {
        println!("→ secrets on {branch}: none missing");
    } else {
        println!("→ secrets on {branch}: {required} missing");
    }
    required > 0
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use olai_stack_runtime::neon::FakeNeon;

    use super::*;
    use crate::neon_ops::fake::FakeOps;

    const V006: &[u8] = include_bytes!("../tests/fixtures/manifest-v0.0.6.json");

    #[tokio::test]
    async fn catches_a_missing_kek() {
        let manifest = Manifest::parse(V006).unwrap();
        let config = Config::parse(
            r#"
schema = 1
functions = ["headwaters", "unitycatalog"]
[release]
version = "0.0.6"
[web]
origin = "https://pages.example.com"
[function.unitycatalog]
optional_secrets = ["NEON_API_KEY"]
"#,
        )
        .unwrap();
        let ops = FakeOps::new(Arc::new(FakeNeon::new("p")), &[]);

        // Not deployed: everything it needs is missing.
        let missing = check(&ops, "p", "dev", &config, &manifest).await.unwrap();
        assert_eq!(missing.len(), 3);
        assert!(
            missing
                .iter()
                .all(|m| m.undeployed && m.function == "unitycatalog")
        );

        ops.env.lock().unwrap().insert(
            ("dev".into(), "unitycatalog".into()),
            vec!["AUTHZ_TOKEN_UNITYCATALOG".into(), "OTHER".into()],
        );
        let missing = check(&ops, "p", "dev", &config, &manifest).await.unwrap();
        assert_eq!(
            missing,
            [
                Missing {
                    function: "unitycatalog".into(),
                    secret: "UC_SERVER_KEK".into(),
                    optional: false,
                    undeployed: false,
                },
                Missing {
                    function: "unitycatalog".into(),
                    secret: "NEON_API_KEY".into(),
                    optional: true,
                    undeployed: false,
                },
            ]
        );
        assert_eq!(
            set_command(
                &missing[0],
                "p",
                "preview/pr-1",
                Path::new(".luminescent/v0.0.6/dist/unitycatalog")
            ),
            "neon functions deploy unitycatalog --project-id p --branch preview/pr-1 --src .luminescent/v0.0.6/dist/unitycatalog --no-bundle --env UC_SERVER_KEK=<value>"
        );
        assert!(report(&missing, "p", "dev", |s| s.into()));
        assert!(!report(&missing[1..], "p", "dev", |s| s.into()));
    }
}
