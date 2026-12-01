//! `luminescent init`: a deploy repository's files. They are `luminescent.toml`
//! (the release pin, the Neon project, the web origin, a starter branch policy),
//! a starter `neon.ts` that spreads `.luminescent/lakehouse.ts`, `package.json`
//! (the Neon CLI and `@neon/config`, pinned as the release's repository pins
//! them), `.gitignore`, and `.github/workflows/deploy.yml`.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

use crate::config::{
    BranchRule, CONFIG_FILE, CONFIG_SCHEMA, Config, DEFAULT_BRANCH_MATCH, DEFAULT_REPOSITORY, Neon,
    Release, Web,
};

/// The shared deployment of the Neon Auth pages.
pub const SHARED_WEB_ORIGIN: &str = "https://luminescent-lakehouse.vercel.app";

/// The Neon CLI the release's repository pins (its package.json).
pub const NEON_CLI_VERSION: &str = env!("LUMINESCENT_NEON_CLI_VERSION");
/// The `@neon/config` it pins.
pub const NEON_CONFIG_VERSION: &str = env!("LUMINESCENT_NEON_CONFIG_VERSION");

const NEON_TS: &str = include_str!("../templates/neon.ts");
const PACKAGE_JSON: &str = include_str!("../templates/package.json");
const GITIGNORE: &str = include_str!("../templates/gitignore");
const WORKFLOW: &str = include_str!("../templates/deploy.yml");

/// `init`'s options.
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub project_id: Option<String>,
    pub web_origin: Option<String>,
    /// The release to pin; this CLI's own when absent.
    pub release: Option<String>,
    /// Overwrite files that exist.
    pub force: bool,
}

/// The `luminescent.toml` `init` writes.
pub fn starter_config(options: &Options) -> anyhow::Result<Config> {
    let config = Config {
        schema: CONFIG_SCHEMA,
        functions: None,
        release: Release {
            version: options
                .release
                .clone()
                .unwrap_or_else(|| crate::RELEASE.to_owned()),
            repository: None,
        },
        neon: Neon {
            project_id: options.project_id.clone(),
        },
        web: Web {
            origin: options
                .web_origin
                .clone()
                .unwrap_or_else(|| SHARED_WEB_ORIGIN.to_owned()),
        },
        function: Default::default(),
        auth: Default::default(),
        branches: vec![
            BranchRule {
                pattern: DEFAULT_BRANCH_MATCH.into(),
                protected: Some(true),
                parent: None,
                ttl: None,
                compute: None,
                authz_reset: None,
            },
            BranchRule {
                pattern: "preview/*".into(),
                protected: None,
                parent: None,
                ttl: Some("7d".into()),
                compute: None,
                authz_reset: Some(crate::config::AuthzReset::Legacy),
            },
        ],
    };
    // What it writes, it reads.
    Config::parse(&config.to_toml()?).context("the starter luminescent.toml")
}

/// Write the files into `root`; the paths written, relative to it.
pub fn init(root: &Path, options: &Options) -> anyhow::Result<Vec<PathBuf>> {
    let config = starter_config(options)?;
    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .map(package_name)
        .unwrap_or_else(|| "lakehouse".into());
    let toml = format!(
        "# The luminescent lakehouse this repository deploys (docs: \
         https://github.com/{DEFAULT_REPOSITORY}/blob/main/docs/deployment.md).\n\
         # `luminescent deploy <branch>` deploys it; bump `release.version` to upgrade.\n\n{}",
        config.to_toml()?
    );
    let files: [(&str, String); 5] = [
        (CONFIG_FILE, toml),
        ("neon.ts", NEON_TS.to_owned()),
        (
            "package.json",
            PACKAGE_JSON
                .replace("{{name}}", &name)
                .replace("{{neon_config}}", NEON_CONFIG_VERSION)
                .replace("{{neon}}", NEON_CLI_VERSION),
        ),
        (".gitignore", GITIGNORE.to_owned()),
        (
            ".github/workflows/deploy.yml",
            workflow(config.release.version()),
        ),
    ];
    if !options.force {
        let existing: Vec<_> = files
            .iter()
            .map(|(p, _)| *p)
            .filter(|p| root.join(p).exists())
            .collect();
        if !existing.is_empty() {
            bail!(
                "{} already exist(s) in {}; pass --force to overwrite",
                existing.join(", "),
                root.display()
            );
        }
    }
    let mut written = Vec::new();
    for (path, content) in files {
        let full = root.join(path);
        if let Some(dir) = full.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&full, content).with_context(|| format!("writing {}", full.display()))?;
        written.push(PathBuf::from(path));
    }
    Ok(written)
}

/// The deploy workflow, on the deploy action of `release`.
fn workflow(release: &str) -> String {
    WORKFLOW
        .replace("{{repository}}", DEFAULT_REPOSITORY)
        .replace("{{action_ref}}", &action_ref(release, crate::COMMIT))
        .replace("{{release}}", &format!("v{release}"))
}

/// The ref of `<repository>/deploy` for `release`: the commit this CLI was
/// built from when it is that release's (a release's CLI is built from its
/// tagged commit), pinned by hash as zizmor asks; else the tag.
fn action_ref(release: &str, commit: &str) -> String {
    if release == crate::RELEASE
        && commit.len() == 40
        && commit.chars().all(|c| c.is_ascii_hexdigit())
    {
        format!("{commit} # v{release}")
    } else {
        format!("v{release}")
    }
}

/// An npm package name from a directory name.
fn package_name(dir: &str) -> String {
    let name: String = dir
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name = name.trim_matches('-');
    if name.is_empty() {
        "lakehouse".into()
    } else {
        name.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_repository_and_refuses_to_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("My Lakehouse");
        std::fs::create_dir(&root).unwrap();
        let options = Options {
            project_id: Some("cool-poetry-28343550".into()),
            ..Default::default()
        };
        let written = init(&root, &options).unwrap();
        assert_eq!(written.len(), 5);

        let config = Config::load(&root).unwrap();
        assert_eq!(config.release.version(), crate::RELEASE);
        assert_eq!(
            config.neon.project_id.as_deref(),
            Some("cool-poetry-28343550")
        );
        assert_eq!(config.web.origin, SHARED_WEB_ORIGIN);
        assert!(crate::branch::treatment(&config, "main", true).protected);

        let package: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(root.join("package.json")).unwrap())
                .unwrap();
        assert_eq!(package["name"], "my-lakehouse");
        assert_eq!(package["devDependencies"]["neon"], NEON_CLI_VERSION);
        let neon_ts = std::fs::read_to_string(root.join("neon.ts")).unwrap();
        assert!(neon_ts.contains("./.luminescent/lakehouse.ts"));
        let gitignore = std::fs::read_to_string(root.join(".gitignore")).unwrap();
        assert!(gitignore.lines().any(|l| l == ".luminescent/"));
        let workflow = std::fs::read_to_string(root.join(".github/workflows/deploy.yml")).unwrap();
        for placeholder in ["{{repository}}", "{{action_ref}}", "{{release}}"] {
            assert!(!workflow.contains(placeholder), "{workflow}");
        }
        assert!(workflow.contains(&format!("uses: {DEFAULT_REPOSITORY}/deploy@")));
        assert!(workflow.contains("NEON_PROJECT_ID: ${{ vars.NEON_PROJECT_ID }}"));
        // The job needs no git token after the checkout (trestle#494's template too).
        assert!(
            workflow.contains("persist-credentials: false"),
            "{workflow}"
        );

        let e = init(&root, &options).unwrap_err();
        assert!(e.to_string().contains("--force"), "{e}");
        init(
            &root,
            &Options {
                force: true,
                release: Some("0.0.6".into()),
                ..options
            },
        )
        .unwrap();
        assert_eq!(Config::load(&root).unwrap().release.version(), "0.0.6");
    }

    #[test]
    fn pins_the_action_by_the_release_commit() {
        let sha = "37d3ecccceda0968a1e2a1b2ad78324c33e9707a";
        assert_eq!(
            action_ref(crate::RELEASE, sha),
            format!("{sha} # v{}", crate::RELEASE)
        );
        // Another release than this CLI's, or a build without git: the tag.
        assert_eq!(action_ref("0.0.1", sha), "v0.0.1");
        assert_eq!(
            action_ref(crate::RELEASE, ""),
            format!("v{}", crate::RELEASE)
        );
    }

    #[test]
    fn rejects_a_bad_origin() {
        let e = starter_config(&Options {
            web_origin: Some("http://example.com".into()),
            ..Default::default()
        })
        .unwrap_err();
        assert!(format!("{e:#}").contains("not https"), "{e:#}");
    }
}
