//! The Postgres store on a network that drops connections: behind a TCP
//! proxy that can cut every connection (a path that dropped them, a reset
//! on next use), cut one in the middle of a call, or stall them (a black
//! hole: bytes go in, nothing comes back), the store's calls go on after a
//! cut, are retried after one in their middle, and fail in bounded time
//! during a stall, then recover.
//!
//! On a database of its own on `FACTORY_TEST_DATABASE_URL`'s server (`just
//! factory-test` starts one). Skipped without it, except in CI.
#![cfg(feature = "postgres")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use factory_core::pg::{self, Credentials, PgConnectOptions, PgSource, PoolConfig};
use factory_core::{Extensions, Factory, Result, Schema, olai};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::AbortHandle;

/// A TCP proxy to Postgres that can [`cut`](Self::cut) its connections and
/// [`stall`](Self::stall) them.
struct Proxy {
    port: u16,
    links: Arc<Mutex<Vec<AbortHandle>>>,
    stalled: watch::Sender<bool>,
    /// Cut the connection the next query goes out on.
    armed: Arc<AtomicBool>,
}

impl Proxy {
    async fn start(upstream: (String, u16)) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let links: Arc<Mutex<Vec<AbortHandle>>> = Arc::default();
        let (stalled, gate) = watch::channel(false);
        let held = links.clone();
        let armed = Arc::new(AtomicBool::new(false));
        let trap = armed.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let upstream = upstream.clone();
                let gate = gate.clone();
                let trap = trap.clone();
                let link = tokio::spawn(async move {
                    let Ok(server) = TcpStream::connect(upstream).await else {
                        return;
                    };
                    let (cr, cw) = client.into_split();
                    let (sr, sw) = server.into_split();
                    tokio::select! {
                        () = pump(cr, sw, gate.clone(), Some(trap)) => {}
                        () = pump(sr, cw, gate, None) => {}
                    }
                });
                held.lock().unwrap().push(link.abort_handle());
            }
        });
        Self {
            port,
            links,
            stalled,
            armed,
        }
    }

    /// Cut the connection the next query goes out on, as it goes out: after
    /// the pool's ping found it alive.
    fn cut_next_query(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    /// Close every connection through the proxy, as a path that dropped
    /// them does on their next use.
    fn cut(&self) {
        for link in self.links.lock().unwrap().drain(..) {
            link.abort();
        }
    }

    /// Stop forwarding, on every connection, new ones too.
    fn stall(&self) {
        self.stalled.send_replace(true);
    }

    /// Forward again, on new connections: the stalled ones are cut.
    fn resume(&self) {
        self.cut();
        self.stalled.send_replace(false);
    }
}

/// Copy `from` to `to`, holding what it reads while the gate is shut. With
/// a `trap` (the client's side), a query (a `Parse`, a `Bind` for a cached
/// statement, or a `Query` message; the pool's ping is a bare `Sync`) while
/// it's armed ends the connection instead, unsent.
async fn pump(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    mut stalled: watch::Receiver<bool>,
    trap: Option<Arc<AtomicBool>>,
) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if let Some(trap) = &trap
            && matches!(buf[0], b'P' | b'B' | b'Q')
            && trap.swap(false, Ordering::SeqCst)
        {
            return;
        }
        if stalled.wait_for(|s| !*s).await.is_err() {
            return;
        }
        if to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

/// Connects through the proxy: the URL's host and port swapped for the
/// proxy's.
struct ViaProxy(u16);

#[async_trait]
impl Credentials for ViaProxy {
    async fn apply(&self, base: PgConnectOptions) -> Result<PgConnectOptions> {
        Ok(base.host("127.0.0.1").port(self.0))
    }
}

/// A fresh database on the test server, and its URL.
async fn fresh_db() -> Option<String> {
    let Ok(base) = std::env::var("FACTORY_TEST_DATABASE_URL") else {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI must run the Postgres tests: set FACTORY_TEST_DATABASE_URL"
        );
        eprintln!("skipped: set FACTORY_TEST_DATABASE_URL to run on Postgres");
        return None;
    };
    let name = format!("factory_flaky_{}", uuid::Uuid::now_v7().simple());
    let server = sqlx::PgPool::connect(&base).await.unwrap();
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&server)
        .await
        .unwrap();
    server.close().await;
    let (prefix, _) = base.rsplit_once('/').unwrap();
    Some(format!("{prefix}/{name}"))
}

#[tokio::test]
async fn the_store_survives_cut_connections_and_bounds_a_stalled_one() {
    let Some(url) = fresh_db().await else { return };
    let source = PgSource::parse(&url).unwrap();
    let config = PoolConfig {
        acquire_timeout: Duration::from_secs(1),
        call_timeout: Duration::from_secs(2),
        ..PoolConfig::default()
    };
    pg::migrate(&source, &factory_core::pg::StaticCredentials, None, &config)
        .await
        .unwrap();
    let options = source.options().unwrap();
    let proxy = Proxy::start((options.get_host().to_owned(), options.get_port())).await;
    let pool = pg::connect(&source, &ViaProxy(proxy.port), &config)
        .await
        .unwrap();
    let schema = Schema::builtin();
    let f = Factory::new(
        Arc::new(olai::postgres_with(pool, &schema, config.call_timeout)),
        Extensions::builtin(),
    );
    let first = factory_core::demo::seed(&f).await.unwrap();

    // Every pooled connection dies at once: reads and writes go on, on new
    // ones.
    for _ in 0..3 {
        proxy.cut();
        let graphs = f.list_graphs().await.unwrap();
        assert!(graphs.iter().any(|g| g.root.r#ref == first));
        f.graph(&first).await.unwrap();
    }
    proxy.cut();
    let second = factory_core::demo::seed(&f).await.unwrap();
    assert_eq!(f.list_graphs().await.unwrap().len(), 2);

    // A connection that dies under a call, after the pool's ping: the call
    // is retried on another, reads and writes alike.
    for _ in 0..3 {
        proxy.cut_next_query();
        assert_eq!(f.list_graphs().await.unwrap().len(), 2);
        assert!(!proxy.armed.load(Ordering::SeqCst), "the trap went off");
    }
    proxy.cut_next_query();
    let third = factory_core::demo::seed(&f).await.unwrap();
    assert!(!proxy.armed.load(Ordering::SeqCst), "the trap went off");
    assert_eq!(f.list_graphs().await.unwrap().len(), 3);

    // A black hole: the call fails instead of waiting forever. It's tried
    // twice, each bounded by the call timeout (an acquire, by less).
    proxy.stall();
    let started = Instant::now();
    let err = f.list_graphs().await.unwrap_err();
    let took = started.elapsed();
    assert!(
        took < config.call_timeout * 2 + Duration::from_secs(2),
        "{took:?}: {err}"
    );
    assert!(
        err.to_string().contains("timed out"),
        "a connection error: {err}"
    );

    // And once the network is back, so is the store.
    proxy.resume();
    let graphs = f.list_graphs().await.unwrap();
    assert!(graphs.iter().any(|g| g.root.r#ref == second));
    assert!(graphs.iter().any(|g| g.root.r#ref == third));
}
