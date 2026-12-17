//! A store that outlives a dropped connection: [`Resilient`] bounds every
//! call to an olai-store with a timeout, and retries one that failed on its
//! connection once.
//!
//! A path that drops idle TCP (a NAT or a VPN between a laptop and Neon)
//! kills a pooled connection without telling either end. sqlx can't turn on
//! TCP keepalive, so the pool finds out only when it uses the connection:
//! the ping before an acquire, or a query, fails (`Connection reset by peer`,
//! `Broken pipe`), or waits for a reply that never comes. The first case
//! fails one call, which the retry absorbs, on a fresh connection. The
//! second would hang the caller forever, which the timeout turns into an
//! error, retried once too.
//!
//! Retrying a write is safe: an update carries its
//! [`Precondition`] (a run's is the version it read), so one whose commit
//! landed but whose reply was lost comes back as `Conflict`, and a create
//! carries its name (and its id), so it comes back as `AlreadyExists`. Inside
//! a [`transaction`](Transactional::transaction), only the `BEGIN` (where
//! the pool acquires the connection) is retried; the transaction as a whole
//! is bounded by the timeout, and rolled back when it runs out.

use std::future::Future;
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use olai_store::{
    Association, AssociationStore, AssociationStoreReader, EdgeEndpoint, EdgeQuery, Error, Filter,
    Label, Object, ObjectStore, ObjectStoreReader, Precondition, ResourceName, Result, StoreExec,
    StoreTx, Transactional,
};
use uuid::Uuid;

/// The message of a call [`Resilient`] gave up waiting for.
const TIMED_OUT: &str = "store call timed out after";

/// The errors that come from the connection rather than the call, so the
/// same call on another connection may work.
///
/// olai-store's SQL backends turn every sqlx error but a missing row and a
/// unique violation into [`Error::Generic`] with sqlx's message, so this
/// reads the message: sqlx's I/O errors (a reset, a broken pipe, an OS
/// timeout), a TLS handshake that failed, an acquire that timed out, a
/// crashed connection worker, the server ending the session (`57P01`, as a
/// suspending Neon compute does), and [`Resilient`]'s own timeout. A closed
/// pool isn't one: it's closed for good.
const CONNECTION_ERRORS: &[&str] = &[
    "error communicating with database",
    "error occurred while attempting to establish a tls connection",
    "pool timed out while waiting for an open connection",
    "attempted to communicate with a crashed background worker",
    "terminating connection due to administrator command",
    TIMED_OUT,
];

/// Whether `e` came from the store's connection rather than from the call:
/// see [`CONNECTION_ERRORS`].
pub fn is_connection_error(e: &Error) -> bool {
    let Error::Generic(message) = e else {
        return false;
    };
    let message = message.to_ascii_lowercase();
    CONNECTION_ERRORS.iter().any(|m| message.contains(m))
}

/// An olai-store whose every call is bounded by a timeout and retried once
/// on a connection error. See the [module docs](self).
#[derive(Debug, Clone)]
pub struct Resilient<S> {
    inner: S,
    call_timeout: Duration,
}

impl<S> Resilient<S> {
    /// `inner`, with each call bounded by `call_timeout` (a retried call by
    /// twice that, at most).
    pub fn new(inner: S, call_timeout: Duration) -> Self {
        Self {
            inner,
            call_timeout,
        }
    }

    /// The store this wraps.
    pub fn inner(&self) -> &S {
        &self.inner
    }

    /// `call`, or an error once it's taken longer than the call timeout.
    async fn bounded<T>(
        &self,
        op: &'static str,
        call: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        tokio::time::timeout(self.call_timeout, call)
            .await
            .unwrap_or_else(|_| {
                Err(Error::generic(format!(
                    "{TIMED_OUT} {:?} ({op})",
                    self.call_timeout
                )))
            })
    }

    /// `call()`, bounded, and once more when it failed on its connection.
    async fn call<T, F>(&self, op: &'static str, mut call: impl FnMut() -> F) -> Result<T>
    where
        F: Future<Output = Result<T>>,
    {
        match self.bounded(op, call()).await {
            Err(e) if is_connection_error(&e) => {
                tracing::warn!(op, error = %e, "store call failed on its connection; retrying once");
                self.bounded(op, call()).await
            }
            other => other,
        }
    }
}

/// `query` again, for a retry: [`EdgeQuery`] isn't `Clone`.
fn same<'a, L: Label>(query: &EdgeQuery<'a, L>) -> EdgeQuery<'a, L> {
    EdgeQuery {
        endpoint: query.endpoint,
        label: query.label,
        target_label: query.target_label,
        target_id: query.target_id,
        filter: query.filter,
        since: query.since,
        until: query.until,
        max_results: query.max_results,
        page_token: query.page_token.clone(),
    }
}

#[async_trait::async_trait]
impl<L: Label, S: ObjectStoreReader<L>> ObjectStoreReader<L> for Resilient<S> {
    async fn get(&self, id: &Uuid) -> Result<Object<L>> {
        self.call("get", || self.inner.get(id)).await
    }

    async fn get_by_name(&self, label: L, name: &ResourceName) -> Result<Object<L>> {
        self.call("get_by_name", || self.inner.get_by_name(label, name))
            .await
    }

    async fn list(
        &self,
        label: L,
        namespace: Option<&ResourceName>,
        max_results: Option<usize>,
        page_token: Option<String>,
    ) -> Result<(Vec<Object<L>>, Option<String>)> {
        self.call("list", || {
            self.inner
                .list(label, namespace, max_results, page_token.clone())
        })
        .await
    }

    async fn search(
        &self,
        label: L,
        namespace: Option<&ResourceName>,
        filter: &Filter,
        max_results: Option<usize>,
        page_token: Option<String>,
    ) -> Result<(Vec<Object<L>>, Option<String>)> {
        self.call("search", || {
            self.inner
                .search(label, namespace, filter, max_results, page_token.clone())
        })
        .await
    }

    async fn get_sensitive(&self, id: &Uuid) -> Result<Option<Bytes>> {
        self.call("get_sensitive", || self.inner.get_sensitive(id))
            .await
    }
}

#[async_trait::async_trait]
impl<L: Label, S: ObjectStore<L>> ObjectStore<L> for Resilient<S> {
    async fn create(
        &self,
        label: L,
        name: &ResourceName,
        properties: Option<serde_json::Value>,
        id: Option<Uuid>,
        sensitive: Option<Bytes>,
    ) -> Result<Object<L>> {
        self.call("create", || {
            self.inner
                .create(label, name, properties.clone(), id, sensitive.clone())
        })
        .await
    }

    async fn update(
        &self,
        id: &Uuid,
        properties: Option<serde_json::Value>,
        precondition: Precondition,
        sensitive: Option<Bytes>,
    ) -> Result<Object<L>> {
        self.call("update", || {
            self.inner
                .update(id, properties.clone(), precondition, sensitive.clone())
        })
        .await
    }

    async fn rename(
        &self,
        id: &Uuid,
        new_name: &ResourceName,
        precondition: Precondition,
    ) -> Result<Object<L>> {
        self.call("rename", || self.inner.rename(id, new_name, precondition))
            .await
    }

    async fn delete(&self, id: &Uuid) -> Result<()> {
        self.call("delete", || self.inner.delete(id)).await
    }

    async fn set_sensitive(&self, id: &Uuid, sensitive: Bytes) -> Result<()> {
        self.call("set_sensitive", || {
            self.inner.set_sensitive(id, sensitive.clone())
        })
        .await
    }
}

#[async_trait::async_trait]
impl<L: Label, S: AssociationStoreReader<L>> AssociationStoreReader<L> for Resilient<S> {
    async fn query_edges(
        &self,
        query: EdgeQuery<'_, L>,
    ) -> Result<(Vec<Association<L>>, Option<String>)> {
        self.call("query_edges", || self.inner.query_edges(same(&query)))
            .await
    }

    async fn count_edges(
        &self,
        endpoint: EdgeEndpoint,
        label: &str,
        target_label: Option<L>,
    ) -> Result<u64> {
        self.call("count_edges", || {
            self.inner.count_edges(endpoint, label, target_label)
        })
        .await
    }
}

#[async_trait::async_trait]
impl<L: Label, S: AssociationStore<L>> AssociationStore<L> for Resilient<S> {
    async fn add(
        &self,
        from_id: Uuid,
        to_id: Uuid,
        label: &str,
        properties: Option<serde_json::Value>,
    ) -> Result<()> {
        self.call("add", || {
            self.inner.add(from_id, to_id, label, properties.clone())
        })
        .await
    }

    async fn remove(&self, from_id: Uuid, to_id: Uuid, label: &str) -> Result<()> {
        self.call("remove", || self.inner.remove(from_id, to_id, label))
            .await
    }
}

#[async_trait::async_trait]
impl<L: Label, S: Transactional<L>> Transactional<L> for Resilient<S> {
    /// `f` in a transaction begun with [`begin`](Self::begin) (retried once
    /// on a connection error), committed on `Ok` and rolled back on `Err`,
    /// as olai-store's own backends do. `f` and the commit are bounded by the
    /// call timeout, and not retried: a transaction that runs out is rolled
    /// back when it's dropped.
    async fn transaction<'a, T>(
        &'a self,
        f: Box<dyn for<'t> FnOnce(&'t dyn StoreExec<L>) -> BoxFuture<'t, Result<T>> + Send + 'a>,
    ) -> Result<T>
    where
        T: Send + 'a,
    {
        let tx = self.begin().await?;
        let ran = {
            let exec: &dyn StoreExec<L> = &*tx;
            self.bounded("transaction", f(exec)).await
        };
        match ran {
            Ok(value) => {
                self.bounded("commit", tx.commit()).await?;
                Ok(value)
            }
            Err(e) => {
                if let Err(rollback) = self.bounded("rollback", tx.rollback()).await {
                    tracing::warn!(error = %rollback, "rolling back after a failed transaction");
                }
                Err(e)
            }
        }
    }

    async fn begin(&self) -> Result<Box<dyn StoreTx<L>>> {
        self.call("begin", || self.inner.begin()).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn reset() -> Error {
        Error::generic("error communicating with database: Connection reset by peer (os error 54)")
    }

    #[test]
    fn connection_errors_are_told_from_the_calls_own() {
        for e in [
            reset(),
            Error::generic("error communicating with database: Broken pipe (os error 32)"),
            Error::generic("pool timed out while waiting for an open connection"),
            Error::generic("terminating connection due to administrator command"),
            Error::generic(format!("{TIMED_OUT} 30s (get)")),
        ] {
            assert!(is_connection_error(&e), "{e}");
        }
        for e in [
            Error::Conflict,
            Error::NotFound,
            Error::AlreadyExists,
            Error::generic("attempted to acquire a connection on a closed pool"),
            Error::generic("unknown label in row"),
        ] {
            assert!(!is_connection_error(&e), "{e}");
        }
    }

    /// A call that fails with `fail` its first `times` attempts, then
    /// succeeds; and how many attempts it saw.
    fn flaky(
        times: usize,
        fail: fn() -> Error,
    ) -> (AtomicUsize, impl Fn(&AtomicUsize) -> Result<u32>) {
        (AtomicUsize::new(0), move |n: &AtomicUsize| {
            if n.fetch_add(1, Ordering::SeqCst) < times {
                Err(fail())
            } else {
                Ok(7)
            }
        })
    }

    #[tokio::test]
    async fn a_connection_error_is_retried_once() {
        let store = Resilient::new((), Duration::from_secs(5));
        let (n, call) = flaky(1, reset);
        assert_eq!(store.call("get", || async { call(&n) }).await.unwrap(), 7);
        assert_eq!(n.load(Ordering::SeqCst), 2);

        let (n, call) = flaky(2, reset);
        assert!(is_connection_error(
            &store.call("get", || async { call(&n) }).await.unwrap_err()
        ));
        assert_eq!(n.load(Ordering::SeqCst), 2, "only once");
    }

    #[tokio::test]
    async fn the_calls_own_errors_are_not_retried() {
        let store = Resilient::new((), Duration::from_secs(5));
        let (n, call) = flaky(1, || Error::Conflict);
        assert!(matches!(
            store.call("update", || async { call(&n) }).await,
            Err(Error::Conflict)
        ));
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_that_never_returns_times_out_and_is_retried_once() {
        let store = Resilient::new((), Duration::from_secs(30));
        let n = AtomicUsize::new(0);
        let started = tokio::time::Instant::now();
        let err = store
            .call("get", || {
                n.fetch_add(1, Ordering::SeqCst);
                std::future::pending::<Result<()>>()
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains(TIMED_OUT), "{err}");
        assert_eq!(n.load(Ordering::SeqCst), 2);
        assert_eq!(started.elapsed(), Duration::from_secs(60));
    }
}
