//! What the CLI asks of Neon beyond trestle's [`NeonControl`]: `neon deploy`, a
//! function's env names, and Neon Auth. Shelled out to the same `neon` CLI,
//! behind [`NeonOps`], so a trestle release can take them over (each method
//! notes the `NeonControl` method it would become).
//!
//! [`NeonControl`]: olai_stack_runtime::neon::NeonControl

use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, bail};
use async_trait::async_trait;
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// A branch's Neon Auth OAuth server.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct OAuthServer {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub login_page: Option<String>,
    #[serde(default)]
    pub consent_page: Option<String>,
    #[serde(default)]
    pub mcp: Option<McpResource>,
    #[serde(default)]
    pub resources: Vec<Resource>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct McpResource {
    #[serde(default)]
    pub resource: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Resource {
    pub identifier: String,
}

/// An OAuth client of a branch's Neon Auth.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct OAuthClient {
    pub client_id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    #[serde(default)]
    pub resources: Vec<String>,
}

/// A sign-in provider of a branch's Neon Auth.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct OAuthProvider {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
}

/// `oauth-server update`'s changes.
#[derive(Clone, Debug, PartialEq)]
pub enum OAuthServerUpdate {
    /// `--resources …`.
    Resources(Vec<String>),
    /// `--enabled --login-page … --consent-page … [--mcp-resource …]`.
    Enable {
        login_page: String,
        consent_page: String,
        mcp_resource: Option<String>,
    },
}

/// The Neon operations `NeonControl` lacks. Every branch argument is a name
/// or id.
#[async_trait]
pub trait NeonOps: Send + Sync {
    /// `neon deploy` of the deploy repository at `dir` (its neon.ts) to the
    /// branch, updating existing functions. (trestle: `deploy`.)
    async fn deploy(
        &self,
        project: &str,
        branch: &str,
        dir: &Path,
        allow_protected: bool,
    ) -> anyhow::Result<()>;

    /// The env var names of the function's active deployment; `None` when it
    /// isn't deployed. (trestle: `function_env`.)
    async fn function_env(
        &self,
        project: &str,
        branch: &str,
        slug: &str,
    ) -> anyhow::Result<Option<Vec<String>>>;

    /// Whether Neon Auth is on for the branch (`neon-auth status`). (trestle:
    /// the `neon-auth` verbs below, as an `auth` sub-trait.)
    async fn auth_enabled(&self, project: &str, branch: &str) -> anyhow::Result<bool>;
    /// `neon-auth enable`, its data in `database`. neon.ts's `auth: true` does
    /// it too, but only at `neon deploy`, after the migrations that grant the
    /// PDP access to Neon Auth's users.
    async fn enable_auth(&self, project: &str, branch: &str, database: &str) -> anyhow::Result<()>;
    /// `neon-auth status`'s `base_url`.
    async fn auth_url(&self, project: &str, branch: &str) -> anyhow::Result<String>;
    async fn oauth_server(&self, project: &str, branch: &str) -> anyhow::Result<OAuthServer>;
    async fn update_oauth_server(
        &self,
        project: &str,
        branch: &str,
        update: &OAuthServerUpdate,
    ) -> anyhow::Result<()>;
    async fn domains(&self, project: &str, branch: &str) -> anyhow::Result<Vec<String>>;
    async fn add_domain(&self, project: &str, branch: &str, domain: &str) -> anyhow::Result<()>;
    async fn oauth_clients(&self, project: &str, branch: &str) -> anyhow::Result<Vec<OAuthClient>>;
    async fn create_public_client(
        &self,
        project: &str,
        branch: &str,
        name: &str,
        redirect_uris: &[String],
        resources: &[String],
    ) -> anyhow::Result<()>;
    async fn update_client(
        &self,
        project: &str,
        branch: &str,
        client_id: &str,
        redirect_uris: &[String],
        resources: &[String],
    ) -> anyhow::Result<()>;
    async fn oauth_providers(
        &self,
        project: &str,
        branch: &str,
    ) -> anyhow::Result<Vec<OAuthProvider>>;
}

/// [`NeonOps`] over the `neon` CLI.
#[derive(Clone, Debug)]
pub struct NeonOpsCli {
    program: PathBuf,
}

impl NeonOpsCli {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        NeonOpsCli {
            program: program.into(),
        }
    }

    /// The program, for the commands `secrets check` prints.
    pub fn program(&self) -> &Path {
        &self.program
    }

    async fn output(&self, args: &[&str]) -> anyhow::Result<String> {
        let out = tokio::process::Command::new(&self.program)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .output()
            .await
            .with_context(|| format!("running {}", self.program.display()))?;
        if !out.status.success() {
            bail!(
                "`neon {}` failed: {}",
                redact(args),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// `neon-auth <args> --project-id <p> --branch <b> -o json`.
    async fn auth_json<T: DeserializeOwned>(
        &self,
        project: &str,
        branch: &str,
        args: &[&str],
    ) -> anyhow::Result<T> {
        let mut all = vec!["neon-auth"];
        all.extend_from_slice(args);
        all.extend(["--project-id", project, "--branch", branch, "-o", "json"]);
        let out = self.output(&all).await?;
        first_json(&out).with_context(|| format!("`neon {}`'s output", all.join(" ")))
    }

    async fn auth_change(&self, project: &str, branch: &str, args: &[&str]) -> anyhow::Result<()> {
        let mut all = vec!["neon-auth"];
        all.extend_from_slice(args);
        all.extend(["--project-id", project, "--branch", branch]);
        self.output(&all).await.map(drop)
    }
}

/// The first JSON value in `out`: some verbs print text around it (trestle
/// docs/neon.md).
fn first_json<T: DeserializeOwned>(out: &str) -> anyhow::Result<T> {
    let start = out.find(['{', '[']).context("no JSON in it")?;
    let mut stream = serde_json::Deserializer::from_str(&out[start..]).into_iter::<T>();
    stream.next().context("no JSON in it")?.map_err(Into::into)
}

/// Whether `neon-auth status -o json`'s output says Neon Auth is on: its
/// status as JSON, or (exit 0, no JSON) "Neon Auth is not configured for this
/// branch".
fn auth_status_enabled(out: &str) -> anyhow::Result<bool> {
    if out.contains("not configured") {
        return Ok(false);
    }
    let status: serde_json::Value = first_json(out).context("`neon neon-auth status`'s output")?;
    Ok(status.get("base_url").is_some())
}

/// The env names of the active deployment in `neon functions get <slug>
/// --list-env-variables -o json`: in JSON mode the CLI prints the function
/// itself, `{"slug": …, "active_deployment": {"environment": ["NAME", …]},
/// …}` (neon 8.16.0); the current deployment's when none is active yet.
fn env_names(out: &str) -> anyhow::Result<Vec<String>> {
    let function: serde_json::Value = first_json(out)?;
    let deployment = ["active_deployment", "current_deployment"]
        .iter()
        .find_map(|k| function.get(k).filter(|d| !d.is_null()))
        .context("no deployment in it")?;
    let names = deployment
        .get("environment")
        .cloned()
        .unwrap_or(serde_json::Value::Array(vec![]));
    serde_json::from_value(names).context("its `environment` is not a list of names")
}

/// `args` with `--env K=V` values hidden.
fn redact(args: &[&str]) -> String {
    let mut out = Vec::with_capacity(args.len());
    let mut hide = false;
    for a in args {
        out.push(if hide {
            a.split_once('=')
                .map_or("…".into(), |(k, _)| format!("{k}=…"))
        } else {
            (*a).to_owned()
        });
        hide = *a == "--env";
    }
    out.join(" ")
}

#[async_trait]
impl NeonOps for NeonOpsCli {
    async fn deploy(
        &self,
        project: &str,
        branch: &str,
        dir: &Path,
        allow_protected: bool,
    ) -> anyhow::Result<()> {
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.current_dir(dir)
            .args([
                "deploy",
                "--project-id",
                project,
                "--branch",
                branch,
                "--no-env-pull",
                "--update-existing",
            ])
            // neon.ts may read it (as the lakehouse's own does, for per-branch
            // settings).
            .env("LUMINESCENT_NEON_BRANCH", branch)
            .stdin(Stdio::null());
        if allow_protected {
            cmd.arg("--allow-protected");
        }
        let status = cmd
            .status()
            .await
            .with_context(|| format!("running {}", self.program.display()))?;
        if !status.success() {
            bail!("`neon deploy` to {branch} failed ({status})");
        }
        Ok(())
    }

    async fn function_env(
        &self,
        project: &str,
        branch: &str,
        slug: &str,
    ) -> anyhow::Result<Option<Vec<String>>> {
        // Whether it exists first: `get` of a missing function is an error
        // like any other.
        #[derive(Deserialize)]
        struct Listed {
            slug: String,
        }
        let listed: Vec<Listed> = first_json(
            &self
                .output(&[
                    "functions",
                    "list",
                    "--project-id",
                    project,
                    "--branch",
                    branch,
                    "-o",
                    "json",
                ])
                .await?,
        )
        .context("`neon functions list`'s output")?;
        if !listed.iter().any(|f| f.slug == slug) {
            return Ok(None);
        }
        let out = self
            .output(&[
                "functions",
                "get",
                slug,
                "--list-env-variables",
                "--project-id",
                project,
                "--branch",
                branch,
                "-o",
                "json",
            ])
            .await?;
        Ok(Some(
            env_names(&out).context("`neon functions get`'s output")?,
        ))
    }

    async fn auth_enabled(&self, project: &str, branch: &str) -> anyhow::Result<bool> {
        let out = self
            .output(&[
                "neon-auth",
                "status",
                "--project-id",
                project,
                "--branch",
                branch,
                "-o",
                "json",
            ])
            .await?;
        auth_status_enabled(&out)
    }

    async fn enable_auth(&self, project: &str, branch: &str, database: &str) -> anyhow::Result<()> {
        self.auth_change(project, branch, &["enable", "--database-name", database])
            .await
    }

    async fn auth_url(&self, project: &str, branch: &str) -> anyhow::Result<String> {
        #[derive(Deserialize)]
        struct Status {
            base_url: String,
        }
        let s: Status = self.auth_json(project, branch, &["status"]).await?;
        Ok(s.base_url)
    }

    async fn oauth_server(&self, project: &str, branch: &str) -> anyhow::Result<OAuthServer> {
        self.auth_json(project, branch, &["config", "oauth-server", "get"])
            .await
    }

    async fn update_oauth_server(
        &self,
        project: &str,
        branch: &str,
        update: &OAuthServerUpdate,
    ) -> anyhow::Result<()> {
        let mut args = vec!["config", "oauth-server", "update"];
        match update {
            OAuthServerUpdate::Resources(resources) => {
                args.push("--resources");
                args.extend(resources.iter().map(String::as_str));
            }
            OAuthServerUpdate::Enable {
                login_page,
                consent_page,
                mcp_resource,
            } => {
                args.extend([
                    "--enabled",
                    "--login-page",
                    login_page,
                    "--consent-page",
                    consent_page,
                ]);
                if let Some(r) = mcp_resource {
                    args.extend(["--mcp-resource", r]);
                }
            }
        }
        self.auth_change(project, branch, &args).await
    }

    async fn domains(&self, project: &str, branch: &str) -> anyhow::Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Domain {
            domain: String,
        }
        let d: Vec<Domain> = self.auth_json(project, branch, &["domain", "list"]).await?;
        Ok(d.into_iter().map(|d| d.domain).collect())
    }

    async fn add_domain(&self, project: &str, branch: &str, domain: &str) -> anyhow::Result<()> {
        self.auth_change(project, branch, &["domain", "add", domain])
            .await
    }

    async fn oauth_clients(&self, project: &str, branch: &str) -> anyhow::Result<Vec<OAuthClient>> {
        self.auth_json(project, branch, &["oauth-client", "list"])
            .await
    }

    async fn create_public_client(
        &self,
        project: &str,
        branch: &str,
        name: &str,
        redirect_uris: &[String],
        resources: &[String],
    ) -> anyhow::Result<()> {
        let mut args = vec!["oauth-client", "create", "--name", name, "--type", "public"];
        args.push("--redirect-uris");
        args.extend(redirect_uris.iter().map(String::as_str));
        args.push("--resources");
        args.extend(resources.iter().map(String::as_str));
        self.auth_change(project, branch, &args).await
    }

    async fn update_client(
        &self,
        project: &str,
        branch: &str,
        client_id: &str,
        redirect_uris: &[String],
        resources: &[String],
    ) -> anyhow::Result<()> {
        let mut args = vec!["oauth-client", "update", client_id, "--redirect-uris"];
        args.extend(redirect_uris.iter().map(String::as_str));
        args.push("--resources");
        args.extend(resources.iter().map(String::as_str));
        self.auth_change(project, branch, &args).await
    }

    async fn oauth_providers(
        &self,
        project: &str,
        branch: &str,
    ) -> anyhow::Result<Vec<OAuthProvider>> {
        self.auth_json(project, branch, &["oauth-provider", "list"])
            .await
    }
}

/// The `neon` the deploy repository pins (`node_modules/.bin/neon`, which
/// `neon deploy` needs anyway to load neon.ts's `@neon/config`), else one
/// trestle's `locate_neon` finds.
pub fn locate(root: &Path) -> anyhow::Result<PathBuf> {
    let pinned = root.join("node_modules/.bin/neon");
    olai_stack_runtime::neon::locate_neon(pinned.is_file().then_some(pinned.as_path())).context(
        "the Neon CLI isn't installed: run `npm install` (or `bun install`) in the deploy repository, or set NEON_CLI",
    )
}

#[cfg(test)]
pub(crate) mod fake {
    //! A stateful [`NeonOps`]: Neon Auth as a branch keeps it, and a log of
    //! the changes and deploys.

    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use olai_stack_runtime::neon::FakeNeon;

    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    pub enum OpsCall {
        Deploy {
            branch: String,
            allow_protected: bool,
        },
        EnableAuth(String),
        UpdateOAuthServer(OAuthServerUpdate),
        AddDomain(String),
        CreateClient(String),
        UpdateClient(String),
    }

    #[derive(Default)]
    pub struct AuthState {
        pub enabled: bool,
        pub server: OAuthServer,
        pub domains: Vec<String>,
        pub clients: Vec<OAuthClient>,
        pub providers: Vec<OAuthProvider>,
    }

    /// Fake ops; `deploy` deploys the functions to `neon`'s branch, so
    /// `functions()` lists them, as the real one does.
    pub struct FakeOps {
        pub neon: Arc<FakeNeon>,
        pub slugs: Vec<String>,
        pub auth: Mutex<BTreeMap<String, AuthState>>,
        pub env: Mutex<BTreeMap<(String, String), Vec<String>>>,
        pub calls: Mutex<Vec<OpsCall>>,
    }

    impl FakeOps {
        pub fn new(neon: Arc<FakeNeon>, slugs: &[&str]) -> Self {
            FakeOps {
                neon,
                slugs: slugs.iter().map(|s| s.to_string()).collect(),
                auth: Mutex::default(),
                env: Mutex::default(),
                calls: Mutex::default(),
            }
        }

        pub fn calls(&self) -> Vec<OpsCall> {
            self.calls.lock().unwrap().clone()
        }

        fn log(&self, call: OpsCall) {
            self.calls.lock().unwrap().push(call);
        }

        fn with_auth<T>(&self, branch: &str, f: impl FnOnce(&mut AuthState) -> T) -> T {
            f(self
                .auth
                .lock()
                .unwrap()
                .entry(branch.to_owned())
                .or_default())
        }
    }

    #[async_trait]
    impl NeonOps for FakeOps {
        async fn deploy(
            &self,
            _project: &str,
            branch: &str,
            _dir: &Path,
            allow_protected: bool,
        ) -> anyhow::Result<()> {
            for slug in &self.slugs {
                self.neon.deploy_function(branch, slug);
                self.env
                    .lock()
                    .unwrap()
                    .entry((branch.to_owned(), slug.clone()))
                    .or_default();
            }
            self.log(OpsCall::Deploy {
                branch: branch.to_owned(),
                allow_protected,
            });
            Ok(())
        }

        async fn function_env(
            &self,
            _project: &str,
            branch: &str,
            slug: &str,
        ) -> anyhow::Result<Option<Vec<String>>> {
            Ok(self
                .env
                .lock()
                .unwrap()
                .get(&(branch.to_owned(), slug.to_owned()))
                .cloned())
        }

        async fn auth_enabled(&self, _project: &str, branch: &str) -> anyhow::Result<bool> {
            Ok(self.with_auth(branch, |a| a.enabled))
        }

        async fn enable_auth(
            &self,
            _project: &str,
            branch: &str,
            _database: &str,
        ) -> anyhow::Result<()> {
            self.with_auth(branch, |a| a.enabled = true);
            self.log(OpsCall::EnableAuth(branch.to_owned()));
            Ok(())
        }

        async fn auth_url(&self, _project: &str, _branch: &str) -> anyhow::Result<String> {
            Ok("https://ep-fake-123.neonauth.eu-central-1.aws.neon.tech/neondb/auth".into())
        }

        async fn oauth_server(&self, _project: &str, branch: &str) -> anyhow::Result<OAuthServer> {
            Ok(self.with_auth(branch, |a| a.server.clone()))
        }

        async fn update_oauth_server(
            &self,
            _project: &str,
            branch: &str,
            update: &OAuthServerUpdate,
        ) -> anyhow::Result<()> {
            self.with_auth(branch, |a| match update {
                OAuthServerUpdate::Resources(r) => {
                    a.server.resources = r
                        .iter()
                        .map(|i| Resource {
                            identifier: i.clone(),
                        })
                        .collect();
                }
                OAuthServerUpdate::Enable {
                    login_page,
                    consent_page,
                    mcp_resource,
                } => {
                    a.server.enabled = true;
                    a.server.login_page = Some(login_page.clone());
                    a.server.consent_page = Some(consent_page.clone());
                    if let Some(r) = mcp_resource {
                        a.server.mcp = Some(McpResource {
                            resource: Some(r.clone()),
                        });
                    }
                }
            });
            self.log(OpsCall::UpdateOAuthServer(update.clone()));
            Ok(())
        }

        async fn domains(&self, _project: &str, branch: &str) -> anyhow::Result<Vec<String>> {
            Ok(self.with_auth(branch, |a| a.domains.clone()))
        }

        async fn add_domain(
            &self,
            _project: &str,
            branch: &str,
            domain: &str,
        ) -> anyhow::Result<()> {
            self.with_auth(branch, |a| a.domains.push(domain.to_owned()));
            self.log(OpsCall::AddDomain(domain.to_owned()));
            Ok(())
        }

        async fn oauth_clients(
            &self,
            _project: &str,
            branch: &str,
        ) -> anyhow::Result<Vec<OAuthClient>> {
            Ok(self.with_auth(branch, |a| a.clients.clone()))
        }

        async fn create_public_client(
            &self,
            _project: &str,
            branch: &str,
            name: &str,
            redirect_uris: &[String],
            resources: &[String],
        ) -> anyhow::Result<()> {
            self.with_auth(branch, |a| {
                if !a.server.enabled {
                    anyhow::bail!("the OAuth server is disabled");
                }
                a.clients.push(OAuthClient {
                    client_id: format!("client-{}", a.clients.len()),
                    name: name.to_owned(),
                    kind: "public".into(),
                    redirect_uris: redirect_uris.to_vec(),
                    resources: resources.to_vec(),
                });
                Ok(())
            })?;
            self.log(OpsCall::CreateClient(name.to_owned()));
            Ok(())
        }

        async fn update_client(
            &self,
            _project: &str,
            branch: &str,
            client_id: &str,
            redirect_uris: &[String],
            resources: &[String],
        ) -> anyhow::Result<()> {
            self.with_auth(branch, |a| {
                let c = a
                    .clients
                    .iter_mut()
                    .find(|c| c.client_id == client_id)
                    .context("no such client")?;
                c.redirect_uris = redirect_uris.to_vec();
                c.resources = resources.to_vec();
                anyhow::Ok(())
            })?;
            self.log(OpsCall::UpdateClient(client_id.to_owned()));
            Ok(())
        }

        async fn oauth_providers(
            &self,
            _project: &str,
            branch: &str,
        ) -> anyhow::Result<Vec<OAuthProvider>> {
            Ok(self.with_auth(branch, |a| a.providers.clone()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_json_among_text() {
        let v: Vec<u32> = first_json("Deploying…\n[1, 2]\nWARNING: x\n").unwrap();
        assert_eq!(v, [1, 2]);
        assert!(first_json::<Vec<u32>>("nothing here").is_err());
    }

    #[test]
    fn reads_env_names() {
        // The shape neon 8.16.0's `functions get -E -o json` printed on a live
        // branch (values elided).
        let out = r#"{
  "id": "f1", "slug": "unitycatalog", "name": "Unity Catalog", "invocation_url": "https://x",
  "current_deployment": { "id": 2, "status": "building", "environment": ["UC_SERVER_CONFIG_YAML", "UC_SERVER_KEK", "NEW"] },
  "active_deployment": { "id": 1, "status": "ready", "environment": ["UC_SERVER_CONFIG_YAML", "UC_SERVER_KEK"] },
  "created_at": "2026-12-01T12:30:00Z"
}
"#;
        assert_eq!(
            env_names(out).unwrap(),
            ["UC_SERVER_CONFIG_YAML", "UC_SERVER_KEK"]
        );
        let building = r#"{"slug": "a", "current_deployment": {"environment": ["A"]}, "active_deployment": null}"#;
        assert_eq!(env_names(building).unwrap(), ["A"]);
        assert!(env_names(r#"{"slug": "a"}"#).is_err());
    }

    #[test]
    fn reads_auth_status() {
        // neon 8.16.0 on a branch without Neon Auth: exit 0, no JSON.
        assert!(!auth_status_enabled("\nNeon Auth is not configured for this branch\n").unwrap());
        assert!(
            auth_status_enabled(r#"{"base_url": "https://ep-x.neonauth.c-2.eu-central-1.aws.neon.tech/neondb/auth"}"#)
                .unwrap()
        );
        assert!(auth_status_enabled("something else").is_err());
    }

    #[test]
    fn redacts_env_values() {
        assert_eq!(
            redact(&["functions", "deploy", "uc", "--env", "UC_SERVER_KEK=secret"]),
            "functions deploy uc --env UC_SERVER_KEK=…"
        );
    }
}
