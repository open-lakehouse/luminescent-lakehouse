//! [`GitCredentialRefresher`]: keeps the factory's GitHub App's installation
//! token where the sessions' git and `gh` read it.
//!
//! The token lasts an hour, so the refresher mints a new one
//! ([`GitHubApp::mint_for_owner`]) and writes it to each [`Sink`] before the
//! old one expires. There are two sinks:
//!
//! - [`DatabricksGitCredential`]: a managed sandbox on hosted Omnigent gets
//!   GitHub from its creator's Databricks Git credential (the sandbox's git
//!   helper reads it from `/api/2.0/git-credentials`, and `gh` is logged in
//!   with it). The factory's sessions are its service principal's, so that
//!   principal holds a `gitHub` credential with the token.
//! - [`TokenFile`]: a host on the operator's machine (the local factory, owner
//!   mode) reads the token from a file only the operator can read, through a
//!   git credential helper and `GH_TOKEN`.
//!
//! docs/factory/hosts.md has the design.

mod databricks;
mod file;

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use factory_core::codehost::github::{GitHubApp, InstallationToken};
use factory_core::{Error, Result};

pub use databricks::DatabricksGitCredential;
pub use file::TokenFile;

/// Where a minted token is written.
#[async_trait::async_trait]
pub trait Sink: Send + Sync {
    /// What it is, for logs.
    fn name(&self) -> String;

    /// Write `token`. `Ok(Err(why))` when the sink refused the token itself
    /// (not a failure to reach it), so another one is minted.
    async fn write(&mut self, token: &InstallationToken)
    -> Result<std::result::Result<(), String>>;
}

/// Keeps the installation token of the App on `owner` written to every
/// [`Sink`] (see [`with_sink`](Self::with_sink)). The sinks get the same token,
/// so they all reach the same owner's repos.
///
/// Each round ([`refresh`](Self::refresh)) mints a new token and writes it to
/// the sinks in the order they were added. When a sink refuses it, the
/// installation is looked up again, a new token minted, and written to all of
/// them once more. Any other failure fails the round.
///
/// [`spawn`](Self::spawn) runs the rounds: the next one
/// [`margin`](Self::with_margin) before the written token expires, and after a
/// failure, again after a backoff that doubles up to a minute.
pub struct GitCredentialRefresher {
    app: Arc<GitHubApp>,
    owner: Option<String>,
    sinks: Vec<Box<dyn Sink>>,
    margin: Duration,
    backoff: (Duration, Duration),
}

impl std::fmt::Debug for GitCredentialRefresher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitCredentialRefresher")
            .field("owner", &self.owner)
            .field("sinks", &self.sink_names())
            .finish_non_exhaustive()
    }
}

impl GitCredentialRefresher {
    /// How long before the written token expires the next one is written.
    pub const MARGIN: Duration = Duration::from_secs(10 * 60);
    /// The first retry's wait after a failed round, and the longest.
    pub const BACKOFF: (Duration, Duration) = (Duration::from_secs(5), Duration::from_secs(60));

    /// Tokens of the App's installation on `owner` (the only one when
    /// `None`), for the sinks [`with_sink`](Self::with_sink) adds.
    pub fn new(app: Arc<GitHubApp>, owner: Option<String>) -> Self {
        Self {
            app,
            owner,
            sinks: Vec::new(),
            margin: Self::MARGIN,
            backoff: Self::BACKOFF,
        }
    }

    /// Write the tokens to `sink` too, after the sinks added before it.
    #[must_use]
    pub fn with_sink(mut self, sink: impl Sink + 'static) -> Self {
        self.sinks.push(Box::new(sink));
        self
    }

    /// Write the next token `margin` before the current one expires.
    #[must_use]
    pub fn with_margin(mut self, margin: Duration) -> Self {
        self.margin = margin;
        self
    }

    /// Retry a failed round after `first`, doubling up to `max`.
    #[must_use]
    pub fn with_backoff(mut self, first: Duration, max: Duration) -> Self {
        self.backoff = (first, max.max(first));
        self
    }

    fn sink_names(&self) -> Vec<String> {
        self.sinks.iter().map(|s| s.name()).collect()
    }

    /// One round: mint a token and write it to every sink. Returns when it
    /// expires.
    pub async fn refresh(&mut self) -> Result<DateTime<Utc>> {
        let mut minted = self
            .app
            .mint_for_owner(self.owner.as_deref(), false)
            .await?;
        // The owner as GitHub spells it (the only installation, when none was
        // named), so a sink's name for it stays the same every round.
        self.owner = Some(minted.owner.clone());
        let mut reminted = false;
        loop {
            match self.write(&minted).await? {
                Ok(()) => return Ok(minted.expires_at),
                Err(why) if !reminted => {
                    tracing::warn!(owner = %minted.owner, %why, "the token was refused: minting another");
                    minted = self.app.mint_for_owner(self.owner.as_deref(), true).await?;
                    reminted = true;
                }
                Err(why) => {
                    return Err(Error::internal(format!(
                        "a newly minted token was refused too: {why}"
                    )));
                }
            }
        }
    }

    /// Write `token` to the sinks, stopping at the first that refuses it.
    async fn write(
        &mut self,
        token: &InstallationToken,
    ) -> Result<std::result::Result<(), String>> {
        for sink in &mut self.sinks {
            if let Err(why) = sink.write(token).await? {
                return Ok(Err(format!("{}: {why}", sink.name())));
            }
        }
        Ok(Ok(()))
    }

    /// Run the rounds until the task is aborted.
    pub fn spawn(mut self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let sinks = self.sink_names();
            let mut written: Option<DateTime<Utc>> = None;
            let mut wait = self.backoff.0;
            loop {
                let next = match self.refresh().await {
                    Ok(expires_at) => {
                        tracing::info!(%expires_at, ?sinks, "wrote the GitHub App's token");
                        written = Some(expires_at);
                        wait = self.backoff.0;
                        let due = expires_at
                            - chrono::Duration::from_std(self.margin).unwrap_or_default();
                        (due - Utc::now()).to_std().unwrap_or_default()
                    }
                    Err(error) => {
                        let short = written.is_none_or(|at| {
                            at - Utc::now()
                                < chrono::Duration::from_std(GitHubApp::MARGIN).unwrap_or_default()
                        });
                        if short {
                            tracing::error!(%error, ?sinks, expires_at = ?written, retry = ?wait, "refreshing the GitHub App's token: sessions may lose GitHub");
                        } else {
                            tracing::warn!(%error, ?sinks, expires_at = ?written, retry = ?wait, "refreshing the GitHub App's token");
                        }
                        let this = wait;
                        wait = (wait * 2).min(self.backoff.1);
                        this
                    }
                };
                tokio::time::sleep(next).await;
            }
        })
    }
}

#[cfg(test)]
mod tests;
