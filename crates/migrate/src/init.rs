//! `luminescent init`: a deploy repository's files. They are `deploy.toml`
//! (the release pin, the Neon project, the web origin, a starter branch policy),
//! a starter `neon.ts` that spreads `.luminescent/lakehouse.ts`, `package.json`
//! (the Neon CLI and `@neon/config`, pinned as the release's repository pins
//! them), `.gitignore`, and `.github/workflows/deploy.yml`.
//!
//! Without `--force` it writes only the files that are missing, and keeps an
//! existing `deploy.toml` once it parses: the workflow then follows that
//! file's release. A repository whose `deploy.toml` was written
//! elsewhere (trestle renders one from an environment's plan) gets the rest
//! from a plain `luminescent init` (#302).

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
    /// Overwrite files that exist, an invalid `deploy.toml` included.
    pub force: bool,
}

/// What [`init`] did, by path relative to the root.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Initialized {
    /// The files it wrote.
    pub written: Vec<PathBuf>,
    /// The files that existed and were left as they were.
    pub kept: Vec<PathBuf>,
}

/// The `deploy.toml` `init` writes.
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
            },
            BranchRule {
                pattern: "preview/*".into(),
                protected: None,
                parent: None,
                ttl: Some("7d".into()),
                compute: None,
            },
        ],
    };
    // What it writes, it reads.
    Config::parse(&config.to_toml()).context("the starter deploy.toml")
}

/// Write the files into `root`. Without `force`, an existing file is kept,
/// an existing `deploy.toml` must be valid, and a `luminescent.toml` without
/// one is refused (renaming it keeps its settings; a starter would drop them).
pub fn init(root: &Path, options: &Options) -> anyhow::Result<Initialized> {
    if !options.force {
        crate::config::check_renamed(root)?;
    }
    let config_path = root.join(CONFIG_FILE);
    let existing = if options.force || !config_path.exists() {
        None
    } else {
        Some(kept_config(&config_path, options)?)
    };
    let (config, toml) = match existing {
        Some(config) => (config, None),
        None => {
            let config = starter_config(options)?;
            let toml = format!(
                "# The luminescent lakehouse this repository deploys (docs: \
                 https://github.com/{DEFAULT_REPOSITORY}/blob/main/docs/deployment.md).\n\
                 # `luminescent deploy <branch>` deploys it; bump `release.version` to upgrade.\n\n{}",
                config.to_toml()
            );
            (config, Some(toml))
        }
    };
    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .map(package_name)
        .unwrap_or_else(|| "lakehouse".into());
    let files: [(&str, Option<String>); 5] = [
        (CONFIG_FILE, toml),
        ("neon.ts", Some(NEON_TS.to_owned())),
        (
            "package.json",
            Some(
                PACKAGE_JSON
                    .replace("{{name}}", &name)
                    .replace("{{neon_config}}", NEON_CONFIG_VERSION)
                    .replace("{{neon}}", NEON_CLI_VERSION),
            ),
        ),
        (".gitignore", Some(GITIGNORE.to_owned())),
        (
            ".github/workflows/deploy.yml",
            Some(workflow(
                config.release.version(),
                crate::config::repository(&config.release),
            )),
        ),
    ];
    let mut done = Initialized::default();
    for (path, content) in files {
        let full = root.join(path);
        let Some(content) = content.filter(|_| options.force || !full.exists()) else {
            done.kept.push(PathBuf::from(path));
            continue;
        };
        if let Some(dir) = full.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&full, content).with_context(|| format!("writing {}", full.display()))?;
        done.written.push(PathBuf::from(path));
    }
    Ok(done)
}

/// The `deploy.toml` at `path`, which `init` keeps: valid, and with no
/// option that only shapes a new one.
fn kept_config(path: &Path, options: &Options) -> anyhow::Result<Config> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let config = Config::parse(&text).with_context(|| {
        format!(
            "{} is not a valid deploy.toml; fix it, or pass --force to replace it",
            path.display()
        )
    })?;
    let shaping: Vec<&str> = [
        ("--project-id", options.project_id.is_some()),
        ("--web-origin", options.web_origin.is_some()),
        ("--release", options.release.is_some()),
    ]
    .into_iter()
    .filter_map(|(flag, set)| set.then_some(flag))
    .collect();
    if !shaping.is_empty() {
        bail!(
            "{} exists, and {} only shape(s) a new one: edit it, or pass --force to replace it",
            path.display(),
            shaping.join(", ")
        );
    }
    Ok(config)
}

/// The deploy workflow, on the deploy action of `release` in `repository`.
fn workflow(release: &str, repository: &str) -> String {
    WORKFLOW
        .replace("{{repository}}", repository)
        .replace(
            "{{action_ref}}",
            &action_ref(release, repository, crate::COMMIT),
        )
        .replace("{{release}}", &format!("v{release}"))
}

/// The ref of `<repository>/deploy` for `release`: the commit this CLI was
/// built from when it is that release's (a release's CLI is built from its
/// tagged commit), pinned by hash as zizmor asks; else the tag. Another
/// repository's release (a fork's) is the tag too: this CLI's commit isn't
/// its.
fn action_ref(release: &str, repository: &str, commit: &str) -> String {
    if release == crate::RELEASE
        && repository == DEFAULT_REPOSITORY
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
    fn writes_a_repository_and_keeps_what_exists() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("My Lakehouse");
        std::fs::create_dir(&root).unwrap();
        let options = Options {
            project_id: Some("cool-poetry-28343550".into()),
            ..Default::default()
        };
        let done = init(&root, &options).unwrap();
        assert_eq!(done.written.len(), 5);
        assert!(done.kept.is_empty());

        let config = crate::config::load(&root).unwrap();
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
        let workflow = std::fs::read_to_string(root.join(WORKFLOW_PATH)).unwrap();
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

        // Again: everything exists, nothing is written.
        std::fs::write(root.join("neon.ts"), "// mine\n").unwrap();
        let done = init(&root, &Options::default()).unwrap();
        assert!(done.written.is_empty(), "{done:?}");
        assert_eq!(done.kept.len(), 5);
        assert_eq!(
            std::fs::read_to_string(root.join("neon.ts")).unwrap(),
            "// mine\n"
        );

        // --force overwrites them all.
        let done = init(
            &root,
            &Options {
                force: true,
                release: Some("0.0.6".into()),
                ..options
            },
        )
        .unwrap();
        assert_eq!(done.written.len(), 5);
        assert_eq!(
            crate::config::load(&root).unwrap().release.version(),
            "0.0.6"
        );
        assert!(
            std::fs::read_to_string(root.join("neon.ts"))
                .unwrap()
                .contains("./.luminescent/lakehouse.ts")
        );
    }

    const WORKFLOW_PATH: &str = ".github/workflows/deploy.yml";

    /// A deploy.toml as trestle renders one: another release, a fork's
    /// repository, a functions list, inline comments.
    const RENDERED: &str = r#"schema = 1
functions = ["authz", "unitycatalog"]   # the plan's

[release]
version = "0.0.6"                      # the env release
repository = "someone/lakehouse"

[web]
origin = "https://luminescent-lakehouse.vercel.app"

[function.unitycatalog]
env = { EXTRA = "1" }
"#;

    #[test]
    fn keeps_a_valid_config_and_writes_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(CONFIG_FILE), RENDERED).unwrap();
        let done = init(root, &Options::default()).unwrap();
        assert_eq!(done.kept, [PathBuf::from(CONFIG_FILE)]);
        assert_eq!(
            done.written,
            ["neon.ts", "package.json", ".gitignore", WORKFLOW_PATH].map(PathBuf::from)
        );
        // Byte for byte as it was.
        assert_eq!(
            std::fs::read_to_string(root.join(CONFIG_FILE)).unwrap(),
            RENDERED
        );
        // The workflow follows its release: the fork's action, by tag.
        let workflow = std::fs::read_to_string(root.join(WORKFLOW_PATH)).unwrap();
        assert!(
            workflow.contains("uses: someone/lakehouse/deploy@v0.0.6\n"),
            "{workflow}"
        );
        assert!(workflow.contains("commit\n# of v0.0.6;"), "{workflow}");
    }

    #[test]
    fn refuses_an_invalid_config_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let invalid = RENDERED.replace("schema = 1", "schema = 1\nextra = true");
        std::fs::write(root.join(CONFIG_FILE), &invalid).unwrap();
        let e = format!("{:#}", init(root, &Options::default()).unwrap_err());
        assert!(e.contains("not a valid deploy.toml"), "{e}");
        assert!(e.contains("--force"), "{e}");
        assert!(e.contains("unknown field `extra`"), "{e}");
        assert_eq!(
            std::fs::read_dir(root).unwrap().count(),
            1,
            "nothing written"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(CONFIG_FILE)).unwrap(),
            invalid
        );

        // --force replaces it with the starter.
        init(
            root,
            &Options {
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            crate::config::load(root).unwrap().release.version(),
            crate::RELEASE
        );
    }

    #[test]
    fn refuses_a_luminescent_toml_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("luminescent.toml"), RENDERED).unwrap();
        let e = format!("{:#}", init(root, &Options::default()).unwrap_err());
        assert!(e.contains("rename it"), "{e}");
        assert_eq!(
            std::fs::read_dir(root).unwrap().count(),
            1,
            "nothing written"
        );

        // --force writes the starter beside it.
        init(
            root,
            &Options {
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(root.join(CONFIG_FILE).exists());
    }

    #[test]
    fn refuses_options_that_only_shape_a_new_config() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(CONFIG_FILE), RENDERED).unwrap();
        let e = init(
            root,
            &Options {
                release: Some("0.0.7".into()),
                project_id: Some("p".into()),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("--project-id, --release only shape(s) a new one"),
            "{e}"
        );
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
    }

    #[test]
    fn pins_the_action_by_the_release_commit() {
        let sha = "37d3ecccceda0968a1e2a1b2ad78324c33e9707a";
        assert_eq!(
            action_ref(crate::RELEASE, DEFAULT_REPOSITORY, sha),
            format!("{sha} # v{}", crate::RELEASE)
        );
        // Another release than this CLI's, a fork's, or a build without git:
        // the tag.
        assert_eq!(action_ref("0.0.1", DEFAULT_REPOSITORY, sha), "v0.0.1");
        assert_eq!(
            action_ref(crate::RELEASE, "someone/lakehouse", sha),
            format!("v{}", crate::RELEASE)
        );
        assert_eq!(
            action_ref(crate::RELEASE, DEFAULT_REPOSITORY, ""),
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
