use super::databricks::PATH;
use super::*;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, patch, post};
use factory_core::codehost::github::testing::test_key;
use factory_core::token::StaticToken;
use serde_json::{Value, json};

/// A write the fake saw: method, credential id, bearer, body.
type Written = (&'static str, Option<u64>, String, Value);

/// A fake GitHub (the App's installations and tokens) and Databricks
/// (git credentials), on one server.
#[derive(Default)]
struct Fake {
    /// Milliseconds each minted token lasts.
    lasts: AtomicI64,
    mints: AtomicUsize,
    listings: AtomicUsize,
    /// The credentials there are: (id, body).
    credentials: Mutex<Vec<(u64, Value)>>,
    /// Statuses the next writes answer, in order; then 200.
    write_replies: Mutex<Vec<StatusCode>>,
    /// Every write: (method, id, bearer, body).
    writes: Mutex<Vec<Written>>,
}

impl Fake {
    fn tokens(&self) -> Vec<String> {
        self.writes
            .lock()
            .unwrap()
            .iter()
            .map(|w| w.3["personal_access_token"].as_str().unwrap().to_owned())
            .collect()
    }

    fn methods(&self) -> Vec<(&'static str, Option<u64>)> {
        self.writes
            .lock()
            .unwrap()
            .iter()
            .map(|w| (w.0, w.1))
            .collect()
    }

    fn next_reply(&self) -> StatusCode {
        let mut replies = self.write_replies.lock().unwrap();
        if replies.is_empty() {
            StatusCode::OK
        } else {
            replies.remove(0)
        }
    }
}

fn bearer(h: &HeaderMap) -> String {
    h.get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default()
        .to_owned()
}

async fn serve(fake: Arc<Fake>) -> String {
    let app = axum::Router::new()
        .route(
            "/app/installations",
            get(|State(f): State<Arc<Fake>>| async move {
                f.listings.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!([{"id": 7, "account": {"login": "Lakehouse"}}]))
            }),
        )
        .route(
            "/app/installations/{id}/access_tokens",
            post(|State(f): State<Arc<Fake>>, Path(id): Path<u64>| async move {
                let n = f.mints.fetch_add(1, Ordering::SeqCst) + 1;
                let at = Utc::now() + chrono::Duration::milliseconds(f.lasts.load(Ordering::SeqCst));
                axum::Json(json!({"token": format!("ghs_{id}_{n}"), "expires_at": at.to_rfc3339()}))
            }),
        )
        .route(
            PATH,
            get(|State(f): State<Arc<Fake>>| async move {
                let list: Vec<Value> = f
                    .credentials
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(id, c)| {
                        let mut c = c.clone();
                        c["credential_id"] = json!(id);
                        c.as_object_mut().unwrap().remove("personal_access_token");
                        c
                    })
                    .collect();
                axum::Json(json!({ "credentials": list }))
            })
            .post(
                |State(f): State<Arc<Fake>>, h: HeaderMap, axum::Json(body): axum::Json<Value>| async move {
                    f.writes.lock().unwrap().push(("POST", None, bearer(&h), body.clone()));
                    let status = f.next_reply();
                    if status != StatusCode::OK {
                        return (status, axum::Json(json!({"message": "no"})));
                    }
                    let mut credentials = f.credentials.lock().unwrap();
                    let id = 100 + credentials.len() as u64;
                    credentials.push((id, body));
                    (StatusCode::OK, axum::Json(json!({"credential_id": id})))
                },
            ),
        )
        .route(
            &format!("{PATH}/{{id}}"),
            patch(
                |State(f): State<Arc<Fake>>,
                 Path(id): Path<u64>,
                 h: HeaderMap,
                 axum::Json(body): axum::Json<Value>| async move {
                    f.writes.lock().unwrap().push(("PATCH", Some(id), bearer(&h), body.clone()));
                    let status = f.next_reply();
                    let mut credentials = f.credentials.lock().unwrap();
                    let Some(c) = credentials.iter_mut().find(|(i, _)| *i == id) else {
                        return (StatusCode::NOT_FOUND, axum::Json(json!({"message": "gone"})));
                    };
                    if status != StatusCode::OK {
                        return (status, axum::Json(json!({"message": "bad token"})));
                    }
                    c.1 = body;
                    (StatusCode::OK, axum::Json(json!({})))
                },
            ),
        )
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// A refresher over the fake without sinks, its tokens lasting `lasts_ms`;
/// and the fake's URL.
async fn refresher(lasts_ms: i64) -> (Arc<Fake>, String, GitCredentialRefresher) {
    let fake = Arc::new(Fake::default());
    fake.lasts.store(lasts_ms, Ordering::SeqCst);
    let url = serve(fake.clone()).await;
    let app = GitHubApp::new("12345", test_key()).unwrap().with_api(&url);
    let refresher = GitCredentialRefresher::new(Arc::new(app), None)
        .with_margin(Duration::from_secs(60))
        .with_backoff(Duration::from_millis(20), Duration::from_millis(50));
    (fake, url, refresher)
}

fn databricks(url: &str) -> DatabricksGitCredential {
    DatabricksGitCredential::new(url, Arc::new(StaticToken::new("dbx-token")))
}

/// A refresher writing the fake's Databricks credential.
async fn setup(lasts_ms: i64) -> (Arc<Fake>, GitCredentialRefresher) {
    let (fake, url, refresher) = refresher(lasts_ms).await;
    (fake, refresher.with_sink(databricks(&url)))
}

/// An empty directory of its own, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "factory-token-file-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

const HOUR: i64 = 3_600_000;

/// Wait (in real time) until `ok`, or fail after five seconds.
async fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !ok() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn creates_the_credential_when_theres_none() {
    let (fake, mut refresher) = setup(HOUR).await;
    let expires_at = refresher.refresh().await.unwrap();
    assert!(expires_at - Utc::now() > chrono::Duration::minutes(59));
    let writes = fake.writes.lock().unwrap().clone();
    assert_eq!(writes.len(), 1);
    let (method, _, bearer, body) = &writes[0];
    assert_eq!(*method, "POST");
    assert_eq!(bearer, "dbx-token", "written as the Databricks principal");
    assert_eq!(
        *body,
        json!({
            "git_provider": "gitHub",
            "git_username": "x-access-token",
            "personal_access_token": "ghs_7_1",
            "name": "factory-github-app:Lakehouse",
            "is_default_for_provider": true,
        })
    );
    // The next round updates the one it created.
    refresher.refresh().await.unwrap();
    assert_eq!(fake.methods(), [("POST", None), ("PATCH", Some(100))]);
    assert_eq!(fake.tokens(), ["ghs_7_1", "ghs_7_2"]);
    assert_eq!(
        fake.listings.load(Ordering::SeqCst),
        1,
        "the installation is remembered"
    );
    let debug = format!("{refresher:?}");
    assert!(
        !debug.contains("dbx-token") && !debug.contains("ghs_"),
        "{debug}"
    );
    assert!(debug.contains("databricks git credential 100"), "{debug}");
}

#[tokio::test]
async fn adopts_a_credential_by_name_or_the_default() {
    let (fake, mut refresher) = setup(HOUR).await;
    *fake.credentials.lock().unwrap() = vec![
        (
            1,
            json!({"git_provider": "gitLab", "is_default_for_provider": true}),
        ),
        (
            2,
            json!({"git_provider": "gitHub", "is_default_for_provider": true}),
        ),
        (
            3,
            json!({"git_provider": "gitHub", "name": "factory-github-app:Lakehouse"}),
        ),
    ];
    refresher.refresh().await.unwrap();
    assert_eq!(fake.methods(), [("PATCH", Some(3))], "ours, by name");

    let (fake, mut refresher) = setup(HOUR).await;
    *fake.credentials.lock().unwrap() = vec![(
        5,
        json!({"git_provider": "gitHub", "git_username": "someone"}),
    )];
    refresher.refresh().await.unwrap();
    assert_eq!(
        fake.methods(),
        [("PATCH", Some(5))],
        "the hand-made one, not a second"
    );
}

#[tokio::test]
async fn writes_a_new_token_before_the_current_one_expires() {
    // Each token lasts the margin plus 300 ms: the next round is due then.
    let (fake, refresher) = setup(60_000 + 300).await;
    let task = refresher.spawn();
    eventually("two writes", || fake.writes.lock().unwrap().len() >= 2).await;
    task.abort();
    assert_eq!(fake.methods()[..2], [("POST", None), ("PATCH", Some(100))]);
    assert_eq!(fake.tokens()[..2], ["ghs_7_1", "ghs_7_2"]);
}

/// #449: the next round is due by the wall clock. A laptop that slept past
/// it (the wall clock jumps, the monotonic timer barely moves) writes the
/// next token within a slice of waking, not as late as it slept.
#[tokio::test]
async fn a_round_due_while_the_laptop_slept_runs_on_waking() {
    let (fake, refresher) = setup(HOUR).await;
    let slept = Arc::new(AtomicI64::new(0));
    let clock = {
        let slept = slept.clone();
        Arc::new(move || Utc::now() + chrono::Duration::milliseconds(slept.load(Ordering::SeqCst)))
    };
    let task = refresher
        .with_clock(clock)
        .with_slice(Duration::from_millis(20))
        .spawn();
    eventually("the first write", || fake.writes.lock().unwrap().len() == 1).await;
    // Awake, the next round is an hour less the margin away.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fake.writes.lock().unwrap().len(), 1);
    // The laptop slept for an hour.
    slept.store(HOUR, Ordering::SeqCst);
    eventually("a write on waking", || {
        fake.writes.lock().unwrap().len() >= 2
    })
    .await;
    task.abort();
    assert_eq!(fake.tokens()[..2], ["ghs_7_1", "ghs_7_2"]);
}

#[tokio::test]
async fn a_failed_write_is_retried() {
    let (fake, refresher) = setup(HOUR).await;
    *fake.write_replies.lock().unwrap() = vec![
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::TOO_MANY_REQUESTS,
    ];
    let task = refresher.spawn();
    eventually("a created credential", || {
        !fake.credentials.lock().unwrap().is_empty()
    })
    .await;
    task.abort();
    assert_eq!(fake.methods(), [("POST", None); 3]);
    assert_eq!(fake.tokens(), ["ghs_7_1", "ghs_7_2", "ghs_7_3"]);
    // Nothing more is due for the hour.
    assert_eq!(fake.writes.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_refused_token_is_minted_again() {
    let (fake, mut refresher) = setup(HOUR).await;
    *fake.credentials.lock().unwrap() = vec![(9, json!({"git_provider": "gitHub"}))];
    *fake.write_replies.lock().unwrap() = vec![StatusCode::BAD_REQUEST];
    refresher.refresh().await.unwrap();
    assert_eq!(fake.methods(), [("PATCH", Some(9)), ("PATCH", Some(9))]);
    assert_eq!(fake.tokens(), ["ghs_7_1", "ghs_7_2"]);
    assert_eq!(
        fake.listings.load(Ordering::SeqCst),
        2,
        "the installation is looked up again"
    );

    // Refused twice is the round's failure.
    *fake.write_replies.lock().unwrap() = vec![StatusCode::BAD_REQUEST, StatusCode::FORBIDDEN];
    let err = refresher.refresh().await.unwrap_err().to_string();
    assert!(err.contains("refused too"), "{err}");
    assert!(err.contains("databricks git credential 9"), "{err}");
}

#[tokio::test]
async fn a_deleted_credential_is_created_again() {
    let (fake, mut refresher) = setup(HOUR).await;
    refresher.refresh().await.unwrap();
    fake.credentials.lock().unwrap().clear();
    refresher.refresh().await.unwrap();
    refresher.refresh().await.unwrap();
    assert_eq!(
        fake.methods(),
        [
            ("POST", None),
            ("PATCH", Some(100)),
            ("POST", None),
            ("PATCH", Some(100))
        ],
        "the new one is written from then on"
    );
}

#[tokio::test]
async fn writes_the_token_file_for_its_owner_only() {
    let dir = TempDir::new();
    // The directory is created when it's missing.
    let path = dir.0.join("state").join("github-token");
    let (fake, _, refresher) = refresher(HOUR).await;
    let mut refresher = refresher.with_sink(TokenFile::new(&path));
    let expires_at = refresher.refresh().await.unwrap();
    assert!(expires_at - Utc::now() > chrono::Duration::minutes(59));
    assert_eq!(read(&path), "ghs_7_1\n");
    #[cfg(unix)]
    assert_eq!(mode(&path), 0o600);
    assert_eq!(fake.mints.load(Ordering::SeqCst), 1);
    assert!(fake.writes.lock().unwrap().is_empty(), "no Databricks");

    // A file someone loosened is replaced by a 0600 one, and nothing is left
    // beside it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    refresher.refresh().await.unwrap();
    assert_eq!(read(&path), "ghs_7_2\n");
    #[cfg(unix)]
    assert_eq!(mode(&path), 0o600);
    let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["github-token"]);
    assert!(format!("{refresher:?}").contains("token file"));
}

#[tokio::test]
async fn rewrites_the_token_file_before_the_token_expires() {
    let dir = TempDir::new();
    let path = dir.0.join("github-token");
    let (_fake, _, refresher) = refresher(60_000 + 300).await;
    let task = refresher.with_sink(TokenFile::new(&path)).spawn();
    eventually("the second token", || read(&path) == "ghs_7_2\n").await;
    task.abort();
}

#[tokio::test]
async fn a_failed_file_write_is_retried() {
    let dir = TempDir::new();
    // Its directory is a file: no write can succeed until it's removed.
    let blocker = dir.0.join("state");
    std::fs::write(&blocker, "not a directory").unwrap();
    let path = blocker.join("github-token");
    let (fake, _, refresher) = refresher(HOUR).await;
    let mut refresher = refresher.with_sink(TokenFile::new(&path));
    let err = refresher.refresh().await.unwrap_err().to_string();
    assert!(err.contains("writing the token file"), "{err}");

    let task = refresher.spawn();
    eventually("a retry", || fake.mints.load(Ordering::SeqCst) >= 3).await;
    std::fs::remove_file(&blocker).unwrap();
    eventually("the token file", || read(&path).starts_with("ghs_7_")).await;
    task.abort();
}

#[tokio::test]
async fn both_sinks_get_one_token() {
    let dir = TempDir::new();
    let path = dir.0.join("github-token");
    let (fake, url, refresher) = refresher(HOUR).await;
    let mut refresher = refresher
        .with_sink(TokenFile::new(&path))
        .with_sink(databricks(&url));
    refresher.refresh().await.unwrap();
    assert_eq!(fake.mints.load(Ordering::SeqCst), 1, "one mint");
    assert_eq!(read(&path), "ghs_7_1\n");
    assert_eq!(fake.tokens(), ["ghs_7_1"]);

    // Databricks refusing the token re-mints, and the file gets the new one.
    *fake.write_replies.lock().unwrap() = vec![StatusCode::BAD_REQUEST];
    refresher.refresh().await.unwrap();
    assert_eq!(fake.tokens(), ["ghs_7_1", "ghs_7_2", "ghs_7_3"]);
    assert_eq!(read(&path), "ghs_7_3\n");
}
