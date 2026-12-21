//! Omnigent and the code host with a deadline on every call: [`BoundedDriver`]
//! and [`BoundedCodeHost`].
//!
//! Their HTTP clients have no timeout of their own, so a request whose reply
//! the network lost (a laptop that slept, a dropped connection with nothing
//! in flight) would hang the reconciler's pass. A call that runs out fails
//! like Omnigent being unreachable: the pass records it on the run
//! (`Run.last_error`) and tries again on the next one.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use factory_core::codehost::{CodeHost, PrStatus};
use factory_core::driver::{
    AgentRef, AskAction, ChildSession, Created, DetectedPrs, DriverEvent, HostInfo, OmnigentDriver,
    SessionRequest, SessionSnapshot, WorktreeState,
};
use factory_core::{Error, Result};
use futures::stream::BoxStream;
use serde_json::{Map, Value};

/// `call`, or an `Internal` error naming `what` once it's taken `timeout`.
async fn within<T>(
    timeout: Duration,
    what: &str,
    call: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(timeout, call)
        .await
        .unwrap_or_else(|_| {
            Err(Error::internal(format!(
                "{what} timed out after {timeout:?}"
            )))
        })
}

/// An [`OmnigentDriver`] whose every call fails after a timeout. Opening a
/// session's [`events`](OmnigentDriver::events) is bounded; the stream it
/// returns isn't, since the reconciler only takes what's already arrived.
pub struct BoundedDriver {
    inner: Arc<dyn OmnigentDriver>,
    timeout: Duration,
}

impl BoundedDriver {
    pub fn new(inner: Arc<dyn OmnigentDriver>, timeout: Duration) -> Self {
        Self { inner, timeout }
    }
}

#[async_trait]
impl OmnigentDriver for BoundedDriver {
    fn supports_session_env(&self) -> bool {
        self.inner.supports_session_env()
    }

    async fn resolve_agent(&self, name: &str) -> Result<AgentRef> {
        within(
            self.timeout,
            "omnigent: resolving the agent",
            self.inner.resolve_agent(name),
        )
        .await
    }

    async fn hosts(&self) -> Result<Vec<HostInfo>> {
        within(self.timeout, "omnigent: listing hosts", self.inner.hosts()).await
    }

    async fn create_or_find(&self, request: &SessionRequest) -> Result<Created> {
        within(
            self.timeout,
            "omnigent: creating the session",
            self.inner.create_or_find(request),
        )
        .await
    }

    async fn snapshot(&self, session: &str) -> Result<SessionSnapshot> {
        within(
            self.timeout,
            "omnigent: reading the session",
            self.inner.snapshot(session),
        )
        .await
    }

    async fn pull_requests(&self, session: &str) -> Result<DetectedPrs> {
        within(
            self.timeout,
            "omnigent: reading the session's PRs",
            self.inner.pull_requests(session),
        )
        .await
    }

    async fn send(&self, session: &str, text: &str) -> Result<()> {
        within(
            self.timeout,
            "omnigent: sending a message",
            self.inner.send(session, text),
        )
        .await
    }

    async fn interrupt(&self, session: &str) -> Result<()> {
        within(
            self.timeout,
            "omnigent: interrupting the session",
            self.inner.interrupt(session),
        )
        .await
    }

    async fn worktree_state(&self, session: &str, base: &str) -> Result<Option<WorktreeState>> {
        within(
            self.timeout,
            "omnigent: reading the session's worktree",
            self.inner.worktree_state(session, base),
        )
        .await
    }

    async fn stop(&self, session: &str) -> Result<()> {
        within(
            self.timeout,
            "omnigent: stopping the session",
            self.inner.stop(session),
        )
        .await
    }

    async fn archive(&self, session: &str) -> Result<()> {
        within(
            self.timeout,
            "omnigent: archiving the session",
            self.inner.archive(session),
        )
        .await
    }

    async fn delete(&self, session: &str, delete_branch: bool) -> Result<()> {
        within(
            self.timeout,
            "omnigent: deleting the session",
            self.inner.delete(session, delete_branch),
        )
        .await
    }

    async fn children(&self, session: &str) -> Result<Vec<ChildSession>> {
        within(
            self.timeout,
            "omnigent: listing sub-agents",
            self.inner.children(session),
        )
        .await
    }

    async fn resolve_ask(
        &self,
        session: &str,
        elicitation_id: &str,
        action: AskAction,
        content: Option<Map<String, Value>>,
    ) -> Result<()> {
        within(
            self.timeout,
            "omnigent: answering the ask",
            self.inner
                .resolve_ask(session, elicitation_id, action, content),
        )
        .await
    }

    async fn events(&self, session: &str) -> Result<BoxStream<'static, DriverEvent>> {
        within(
            self.timeout,
            "omnigent: opening the session's events",
            self.inner.events(session),
        )
        .await
    }
}

/// A [`CodeHost`] whose every call fails after a timeout.
pub struct BoundedCodeHost {
    inner: Arc<dyn CodeHost>,
    timeout: Duration,
}

impl BoundedCodeHost {
    pub fn new(inner: Arc<dyn CodeHost>, timeout: Duration) -> Self {
        Self { inner, timeout }
    }
}

#[async_trait]
impl CodeHost for BoundedCodeHost {
    fn handles(&self, url: &str) -> bool {
        self.inner.handles(url)
    }

    async fn pull_request(&self, url: &str) -> Result<PrStatus> {
        within(
            self.timeout,
            "the code host: reading the PR",
            self.inner.pull_request(url),
        )
        .await
    }

    async fn branch_head(&self, repo: &str, branch: &str) -> Result<Option<String>> {
        within(
            self.timeout,
            "the code host: reading the branch",
            self.inner.branch_head(repo, branch),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_call_that_never_returns_fails_after_the_timeout() {
        let started = tokio::time::Instant::now();
        let err = within(
            Duration::from_secs(30),
            "omnigent: reading the session",
            std::future::pending::<Result<()>>(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Internal(_)), "transient: {err}");
        assert!(err.to_string().contains("timed out after 30s"), "{err}");
        assert_eq!(started.elapsed(), Duration::from_secs(30));
        assert_eq!(
            within(Duration::from_secs(1), "x", async { Ok(3) })
                .await
                .unwrap(),
            3
        );
    }
}
