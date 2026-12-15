//! [`DatabricksGitCredential`]: the sink for hosted Omnigent's managed
//! sandboxes.

use std::sync::Arc;

use factory_core::codehost::github::InstallationToken;
use factory_core::token::TokenSource;
use factory_core::{Error, Result};
use serde_json::{Value, json};

use super::Sink;

/// The credentials API's path under the workspace.
pub(super) const PATH: &str = "/api/2.0/git-credentials";

/// One Databricks Git credential: the default `gitHub` credential of the
/// principal whose token [`databricks`](Self::new) gives, named
/// `factory-github-app:<owner>`, holding the token (user `x-access-token`).
///
/// - It updates the credential it wrote last. Otherwise it lists the
///   principal's credentials and updates the one with its name, or else the
///   principal's default `gitHub` credential (one set up by hand), and creates
///   one only when there's neither.
/// - An update answered 404 (the credential was deleted) lists and creates
///   again. Any other refusal (4xx but 429) is taken as a refused token.
pub struct DatabricksGitCredential {
    workspace: String,
    databricks: Arc<dyn TokenSource>,
    http: reqwest::Client,
    /// The credential written last.
    credential_id: Option<u64>,
}

impl std::fmt::Debug for DatabricksGitCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DatabricksGitCredential")
            .field("workspace", &self.workspace)
            .field("credential_id", &self.credential_id)
            .finish_non_exhaustive()
    }
}

/// How a write went.
enum Write {
    Done(u64),
    /// 404: the credential is gone.
    Missing,
    /// Refused (4xx but 404 and 429), with Databricks' message.
    Refused(String),
}

impl DatabricksGitCredential {
    /// The credential of the principal `databricks` is a token of, on the
    /// workspace `workspace` (its base URL).
    pub fn new(workspace: impl Into<String>, databricks: Arc<dyn TokenSource>) -> Self {
        Self {
            workspace: workspace.into().trim_end_matches('/').to_owned(),
            databricks,
            http: reqwest::Client::new(),
            credential_id: None,
        }
    }

    /// The credential's name for `owner`.
    pub fn name(owner: &str) -> String {
        format!("factory-github-app:{owner}")
    }

    /// The credential to update: ours by name, else the principal's default
    /// `gitHub` one.
    async fn find(&self, owner: &str) -> Result<Option<u64>> {
        let url = format!("{}{PATH}", self.workspace);
        let response = self
            .http
            .get(&url)
            .bearer_auth(self.databricks.token().await?)
            .send()
            .await
            .map_err(|e| Error::internal(format!("listing git credentials: {e}")))?;
        let status = response.status();
        let body = response.json::<Value>().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(Error::internal(format!(
                "listing git credentials: {status}: {}",
                message(&body)
            )));
        }
        let all = body
            .get("credentials")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let github = |c: &&Value| {
            c.get("git_provider")
                .and_then(Value::as_str)
                .is_some_and(|p| p.eq_ignore_ascii_case("github"))
        };
        let name = Self::name(owner);
        let ours = all
            .iter()
            .filter(github)
            .find(|c| c.get("name").and_then(Value::as_str) == Some(name.as_str()));
        let default = || {
            all.iter().filter(github).find(|c| {
                c.get("is_default_for_provider")
                    .and_then(Value::as_bool)
                    // Without multiple credentials there's no flag: the one is it.
                    .unwrap_or(true)
            })
        };
        Ok(ours
            .or_else(default)
            .and_then(|c| c.get("credential_id"))
            .and_then(Value::as_u64))
    }

    fn body(token: &InstallationToken) -> Value {
        json!({
            "git_provider": "gitHub",
            "git_username": "x-access-token",
            "personal_access_token": token.token,
            "name": Self::name(&token.owner),
            "is_default_for_provider": true,
        })
    }

    async fn update(&self, id: u64, token: &InstallationToken) -> Result<Write> {
        let url = format!("{}{PATH}/{id}", self.workspace);
        self.send(self.http.patch(&url), &Self::body(token), Some(id))
            .await
    }

    async fn create(&self, token: &InstallationToken) -> Result<Write> {
        let url = format!("{}{PATH}", self.workspace);
        self.send(self.http.post(&url), &Self::body(token), None)
            .await
    }

    /// Send `body`; the credential's id (`id`, or the created one's).
    async fn send(
        &self,
        request: reqwest::RequestBuilder,
        body: &Value,
        id: Option<u64>,
    ) -> Result<Write> {
        let response = request
            .bearer_auth(self.databricks.token().await?)
            .json(body)
            .send()
            .await
            .map_err(|e| Error::internal(format!("writing the git credential: {e}")))?;
        let status = response.status();
        let answer = response.json::<Value>().await.unwrap_or(Value::Null);
        if status.is_success() {
            return id
                .or_else(|| answer.get("credential_id").and_then(Value::as_u64))
                .map(Write::Done)
                .ok_or_else(|| Error::internal("a created git credential without an id"));
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(Write::Missing);
        }
        if status.is_client_error() && status != reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Ok(Write::Refused(format!("{status}: {}", message(&answer))));
        }
        Err(Error::internal(format!(
            "writing the git credential: {status}: {}",
            message(&answer)
        )))
    }

    /// Write `token` into the credential, finding or creating it first.
    async fn put(&mut self, token: &InstallationToken) -> Result<std::result::Result<u64, String>> {
        if let Some(id) = self.credential_id {
            match self.update(id, token).await? {
                Write::Done(id) => return Ok(Ok(id)),
                Write::Refused(why) => return Ok(Err(why)),
                Write::Missing => {
                    tracing::info!(id, "the git credential is gone: finding or creating it");
                    self.credential_id = None;
                }
            }
        }
        match self.find(&token.owner).await? {
            Some(id) => match self.update(id, token).await? {
                Write::Done(id) => Ok(Ok(id)),
                Write::Refused(why) => Ok(Err(why)),
                Write::Missing => Err(Error::internal(format!(
                    "git credential {id} was listed, then not found"
                ))),
            },
            None => match self.create(token).await? {
                Write::Done(id) => {
                    tracing::info!(id, owner = %token.owner, "created the git credential");
                    Ok(Ok(id))
                }
                Write::Refused(why) => Ok(Err(why)),
                Write::Missing => Err(Error::internal(format!("{PATH} answered 404"))),
            },
        }
    }
}

#[async_trait::async_trait]
impl Sink for DatabricksGitCredential {
    fn name(&self) -> String {
        match self.credential_id {
            Some(id) => format!("databricks git credential {id}"),
            None => "databricks git credential".to_owned(),
        }
    }

    async fn write(
        &mut self,
        token: &InstallationToken,
    ) -> Result<std::result::Result<(), String>> {
        Ok(self.put(token).await?.map(|id| {
            self.credential_id = Some(id);
        }))
    }
}

fn message(body: &Value) -> String {
    body.get("message")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| body.to_string())
}
