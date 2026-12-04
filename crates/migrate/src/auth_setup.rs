//! `luminescent auth-setup <branch>`: reconcile a branch's Neon Auth with
//! deploy.toml and the release's manifest (it replaced
//! `scripts/auth-setup.ts`). neon.ts can only switch Neon Auth on (`auth:
//! true`), so this runs after every `neon deploy`. It sets:
//!
//! - the OAuth server's protected resources: one per deployed function with an
//!   OAuth resource;
//! - the trusted domains: adds missing ones, reports others;
//! - the OAuth server, with this branch's login and consent pages under the
//!   web origin (`/a/` + the branch's Auth URL), and the CLI's public client.
//!
//! Neon Auth's settings live in the branch, so a new branch starts with its
//! parent's; this brings an existing branch in line. Idempotent: a second run
//! changes nothing. On the default branch it also warns about the production
//! checklist items it can't set.

use anyhow::{Context, bail, ensure};

use olai_stack_runtime::neon::{
    NeonControl, NewOAuthClient, OAuthClient, OAuthClientUpdate, OAuthServerUpdate,
};

use crate::config::Config;
use crate::manifest::Manifest;

/// What a branch's Neon Auth should be.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthSetup {
    /// The OAuth resources, in deploy order.
    pub resources: Vec<String>,
    pub trusted_domains: Vec<String>,
    pub login_page: String,
    pub consent_page: String,
    pub cli_name: String,
    pub cli_redirect_uris: Vec<String>,
}

/// The branch's auth pages in the web app: `<origin>/a/<auth-host>/<id>/auth`
/// (neon.ts's `authPages`). `auth_url` is `neon-auth status`'s `base_url`.
pub fn auth_pages(web_origin: &str, auth_url: &str) -> anyhow::Result<String> {
    let url =
        url::Url::parse(auth_url).with_context(|| format!("not a Neon Auth URL: {auth_url}"))?;
    let path = url.path().trim_end_matches('/');
    let valid_path = path
        .strip_prefix('/')
        .and_then(|p| p.strip_suffix("/auth"))
        .is_some_and(|id| {
            !id.is_empty()
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        });
    ensure!(
        url.scheme() == "https" && url.port().is_none() && valid_path,
        "not a Neon Auth URL: {auth_url}"
    );
    let host = url.host_str().context("not a Neon Auth URL")?;
    Ok(format!(
        "{}/a/{host}{path}",
        web_origin.trim_end_matches('/')
    ))
}

/// The Neon Auth `config` wants for a branch whose Auth URL is `auth_url`.
pub fn desired(config: &Config, manifest: &Manifest, auth_url: &str) -> anyhow::Result<AuthSetup> {
    let mut resources = Vec::new();
    for slug in config.deployed(manifest)? {
        let resource = config
            .settings(slug)
            .oauth_resource
            .or_else(|| manifest.functions[slug].oauth_resource.clone());
        if let Some(r) = resource {
            resources.push(r);
        }
    }
    let origin = config.web.origin.trim_end_matches('/').to_owned();
    let pages = auth_pages(&origin, auth_url)?;
    let mut trusted_domains = vec![origin];
    for d in &config.auth.trusted_domains {
        if !trusted_domains.contains(d) {
            trusted_domains.push(d.clone());
        }
    }
    let cli = crate::config::cli_client(&config.auth);
    Ok(AuthSetup {
        resources,
        trusted_domains,
        login_page: format!("{pages}/sign-in"),
        consent_page: format!("{pages}/consent"),
        cli_name: cli.name,
        cli_redirect_uris: cli.redirect_uris,
    })
}

fn same_set(a: &[String], b: &[String]) -> bool {
    let mut a = a.to_vec();
    let mut b = b.to_vec();
    a.sort();
    b.sort();
    a == b
}

/// What the CLI's public client needs.
#[derive(Debug, PartialEq)]
enum ClientChange {
    Create,
    /// Its redirect URIs and resources, by client id.
    Update(String),
    None,
}

/// The change the branch's OAuth `clients` need for `want`'s CLI client: one
/// public client by its name, which this creates or updates but never
/// replaces.
fn client_change(clients: &[OAuthClient], want: &AuthSetup) -> anyhow::Result<ClientChange> {
    let named: Vec<_> = clients.iter().filter(|c| c.name == want.cli_name).collect();
    Ok(match named.as_slice() {
        [] => ClientChange::Create,
        [client] if client.kind != "public" => bail!(
            "OAuth client '{}' is {}, not public; delete it to recreate it",
            want.cli_name,
            client.kind
        ),
        [client] => {
            if same_set(&client.redirect_uris, &want.cli_redirect_uris)
                && same_set(&client.resources, &want.resources)
            {
                ClientChange::None
            } else {
                ClientChange::Update(client.client_id.clone())
            }
        }
        _ => bail!(
            "more than one OAuth client is named '{}'; delete the extras",
            want.cli_name
        ),
    })
}

/// Reconcile the branch; returns the number of changes made, and prints each
/// (and the notes) as it goes.
pub async fn auth_setup(
    neon: &dyn NeonControl,
    project: &str,
    branch: &str,
    is_default: bool,
    config: &Config,
    manifest: &Manifest,
) -> anyhow::Result<usize> {
    let auth = neon
        .neon_auth(project, branch)
        .await?
        .with_context(|| format!("Neon Auth isn't enabled on {branch}"))?;
    let want = desired(config, manifest, &auth.base_url)?;
    let mut changed = 0;
    let mut change = |what: String| {
        println!("→ {what}");
        changed += 1;
    };

    // Protected resources: exactly the deployed functions'.
    let mut server = neon.oauth_server(project, branch).await?;
    let have: Vec<String> = server
        .resources
        .iter()
        .map(|r| r.identifier.clone())
        .collect();
    if !same_set(&want.resources, &have) {
        neon.update_oauth_server(
            project,
            branch,
            &OAuthServerUpdate::Resources(want.resources.clone()),
        )
        .await?;
        change(format!("OAuth resources: {}", want.resources.join(", ")));
    }

    // Trusted domains: added, never removed. Previews and local tools may add
    // their own.
    let domains = neon.auth_domains(project, branch).await?;
    for domain in want.trusted_domains.iter().filter(|d| !domains.contains(d)) {
        neon.add_auth_domain(project, branch, domain).await?;
        change(format!("trusted domain {domain}"));
    }
    for domain in domains.iter().filter(|d| !want.trusted_domains.contains(d)) {
        println!("  note: trusted domain {domain} is not in deploy.toml; left alone");
    }

    // The OAuth server and the CLI client. The server can't be enabled without
    // its login and consent pages, and clients can't exist without the server.
    if !server.enabled
        || server.login_page.as_deref() != Some(&want.login_page)
        || server.consent_page.as_deref() != Some(&want.consent_page)
    {
        neon.update_oauth_server(
            project,
            branch,
            &OAuthServerUpdate::Enable {
                login_page: want.login_page.clone(),
                consent_page: want.consent_page.clone(),
                mcp_resource: None,
            },
        )
        .await?;
        change("OAuth server: enabled".into());
        server = neon.oauth_server(project, branch).await?;
    }
    ensure!(server.enabled, "the OAuth server on {branch} didn't enable");

    let clients = neon.oauth_clients(project, branch).await?;
    match client_change(&clients, &want)? {
        ClientChange::Create => {
            neon.create_oauth_client(
                project,
                branch,
                &NewOAuthClient {
                    name: want.cli_name.clone(),
                    redirect_uris: want.cli_redirect_uris.clone(),
                    resources: want.resources.clone(),
                },
            )
            .await?;
            change(format!("OAuth client '{}'", want.cli_name));
        }
        ClientChange::Update(client_id) => {
            neon.update_oauth_client(
                project,
                branch,
                &client_id,
                &OAuthClientUpdate {
                    redirect_uris: Some(want.cli_redirect_uris.clone()),
                    resources: Some(want.resources.clone()),
                },
            )
            .await?;
            change(format!(
                "OAuth client '{}': redirect URIs and resources",
                want.cli_name
            ));
        }
        ClientChange::None => {}
    }

    // Production checklist items that need credentials or a decision, so only
    // reported (https://neon.com/docs/auth/production-checklist.md).
    if is_default {
        let providers = neon.oauth_providers(project, branch).await?;
        if !providers
            .iter()
            .any(|p| p.id == "github" && p.kind != "shared")
        {
            println!(
                "  warning: the default branch has no GitHub sign-in with your own OAuth app (neon neon-auth oauth-provider add --provider-id github …)"
            );
        }
        for p in providers.iter().filter(|p| p.kind == "shared") {
            println!(
                "  warning: the default branch uses Neon's shared {} OAuth app; it is meant for development",
                p.id
            );
        }
    }

    if changed == 0 {
        println!("→ Neon Auth on {branch}: up to date");
    } else {
        println!("→ Neon Auth on {branch}: {changed} change(s)");
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use olai_stack_runtime::neon::{CreateBranch, FakeNeon, NeonCall};

    use super::*;

    const V006: &[u8] = include_bytes!("../tests/fixtures/manifest-v0.0.6.json");

    fn config() -> Config {
        Config::parse(
            "schema = 1\n[release]\nversion = \"0.0.6\"\n[web]\norigin = \"https://pages.example.com\"\n",
        )
        .unwrap()
    }

    #[test]
    fn pages_follow_the_auth_url() {
        assert_eq!(
            auth_pages(
                "https://pages.example.com/",
                "https://ep-x.neonauth.eu-central-1.aws.neon.tech/neondb/auth/"
            )
            .unwrap(),
            "https://pages.example.com/a/ep-x.neonauth.eu-central-1.aws.neon.tech/neondb/auth"
        );
        for bad in [
            "http://ep-x.neon.tech/neondb/auth",
            "https://ep-x.neon.tech:8443/neondb/auth",
            "https://ep-x.neon.tech/neondb",
            "https://ep-x.neon.tech/a/b/auth",
        ] {
            assert!(auth_pages("https://p.example.com", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn resources_skip_internal_functions_and_take_overrides() {
        let manifest = crate::manifest::parse(V006).unwrap();
        let mut c = config();
        c.function.insert(
            "headwaters".into(),
            crate::config::FunctionSettings {
                oauth_resource: Some("https://lineage.example.com".into()),
                ..Default::default()
            },
        );
        let want = desired(&c, &manifest, "https://ep-x.neon.tech/neondb/auth").unwrap();
        assert_eq!(
            want.resources,
            [
                "https://lineage.example.com",
                "https://unitycatalog.luminescent-lakehouse.dev",
                "https://workgraph.luminescent-lakehouse.dev",
            ]
        );
        assert_eq!(want.trusted_domains, ["https://pages.example.com"]);
    }

    /// A project with a `dev` branch that has Neon Auth, trusting `localhost`.
    async fn dev_with_auth() -> FakeNeon {
        let neon = FakeNeon::new("p");
        neon.create_branch(
            "p",
            &CreateBranch {
                name: "dev".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        neon.enable_neon_auth("p", "dev", "neondb").await.unwrap();
        neon.add_auth_domain("p", "dev", "http://localhost:4322")
            .await
            .unwrap();
        neon
    }

    /// The changes since the setup's.
    fn changes(neon: &FakeNeon, since: usize) -> Vec<NeonCall> {
        neon.calls()[since..].to_vec()
    }

    #[tokio::test]
    async fn a_second_run_changes_nothing() {
        let manifest = crate::manifest::parse(V006).unwrap();
        let neon = dev_with_auth().await;
        let setup = neon.calls().len();
        let first = auth_setup(&neon, "p", "dev", false, &config(), &manifest)
            .await
            .unwrap();
        // Resources, the domain, the server, the client.
        assert_eq!(first, 4, "{:?}", changes(&neon, setup));
        let id = |c: &NeonCall| match c {
            NeonCall::CreateBranch(_) => unreachable!(),
            c => format!("{c:?}"),
        };
        let calls: Vec<String> = changes(&neon, setup).iter().map(id).collect();
        assert!(calls[0].starts_with("UpdateOAuthServer"), "{calls:?}");
        assert!(
            calls[1].contains("AddAuthDomain") && calls[1].contains("https://pages.example.com"),
            "{calls:?}"
        );
        assert!(calls[2].starts_with("UpdateOAuthServer"), "{calls:?}");
        assert!(
            calls[3].contains("CreateOAuthClient") && calls[3].contains("luminescent CLI"),
            "{calls:?}"
        );
        // The two server updates: the resources, then the pages.
        let server = neon.oauth_server("p", "dev").await.unwrap();
        let resources: Vec<_> = server
            .resources
            .iter()
            .map(|r| r.identifier.as_str())
            .collect();
        assert_eq!(
            resources,
            [
                "https://headwaters.luminescent-lakehouse.dev",
                "https://unitycatalog.luminescent-lakehouse.dev",
                "https://workgraph.luminescent-lakehouse.dev",
            ]
        );
        assert!(server.enabled);
        assert!(
            server.login_page.as_deref().is_some_and(|p| p
                .starts_with("https://pages.example.com/a/ep-")
                && p.ends_with("/sign-in")),
            "{server:?}"
        );

        let second = auth_setup(&neon, "p", "dev", false, &config(), &manifest)
            .await
            .unwrap();
        assert_eq!(second, 0);
        assert_eq!(changes(&neon, setup).len(), 4);

        // Fewer functions: the resources and the client follow.
        let mut fewer = config();
        fewer.functions = Some(vec!["authz".into(), "headwaters".into()]);
        let third = auth_setup(&neon, "p", "dev", false, &fewer, &manifest)
            .await
            .unwrap();
        assert_eq!(third, 2, "{:?}", changes(&neon, setup));
        assert!(matches!(
            changes(&neon, setup)[5],
            NeonCall::UpdateOAuthClient(..)
        ));
        let client = &neon.oauth_clients("p", "dev").await.unwrap()[0];
        assert_eq!(
            client.resources,
            ["https://headwaters.luminescent-lakehouse.dev"]
        );
    }

    #[tokio::test]
    async fn refuses_ambiguous_clients() {
        let manifest = crate::manifest::parse(V006).unwrap();
        let neon = dev_with_auth().await;
        for _ in 0..2 {
            neon.create_oauth_client(
                "p",
                "dev",
                &NewOAuthClient {
                    name: "luminescent CLI".into(),
                    redirect_uris: vec!["http://127.0.0.1/callback".into()],
                    resources: vec!["https://x.example.com".into()],
                },
            )
            .await
            .unwrap();
        }
        let e = auth_setup(&neon, "p", "dev", false, &config(), &manifest)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("more than one"), "{e}");
    }

    #[test]
    fn refuses_a_confidential_client_and_updates_a_stale_one() {
        // FakeNeon only makes public clients; a confidential one is the
        // CLI's listing.
        let manifest = crate::manifest::parse(V006).unwrap();
        let want = desired(&config(), &manifest, "https://ep-x.neon.tech/neondb/auth").unwrap();
        let client = |kind: &str, resources: &[String]| OAuthClient {
            client_id: "a".into(),
            name: want.cli_name.clone(),
            kind: kind.into(),
            redirect_uris: want.cli_redirect_uris.clone(),
            resources: resources.to_vec(),
        };
        let e = client_change(&[client("confidential", &want.resources)], &want).unwrap_err();
        assert!(e.to_string().contains("not public"), "{e}");
        assert_eq!(
            client_change(&[client("public", &want.resources)], &want).unwrap(),
            ClientChange::None
        );
        assert_eq!(
            client_change(&[client("public", &[])], &want).unwrap(),
            ClientChange::Update("a".into())
        );
        assert_eq!(client_change(&[], &want).unwrap(), ClientChange::Create);
    }
}
