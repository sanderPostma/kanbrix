//! A stored file whose row was committed, while the answer of the commit never arrived.
//!
//! PostgreSQL is reached through a small proxy of this test file. It forwards everything until the
//! test arms it for the next `COMMIT`; then it passes the commit on and drops the connection
//! without relaying the answer (the row is committed, the caller never hears), drops the
//! connection without passing the commit on (nothing is committed), or drops the caller's side and
//! passes the commit on later (the row is committed after the caller has looked for it). The pool
//! has one connection, so the lookup after the loss needs a new one, which the proxy can refuse as
//! well.

use super::support::{cleanup, fixture, test_router, ScratchStorage};
use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::net::SocketAddr;
use std::sync::{
    atomic::{AtomicBool, AtomicU8, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tower::ServiceExt;
use uuid::Uuid;

const PASS: u8 = 0;
const LOSE_THE_ANSWER: u8 = 1;
const LOSE_THE_COMMIT: u8 = 2;
const DELAY_THE_COMMIT: u8 = 3;

/// A TCP proxy in front of the test database.
struct PgProxy {
    addr: SocketAddr,
    mode: Arc<AtomicU8>,
    refuse_new: Arc<AtomicBool>,
    /// Lets a commit that is held back go on to the database.
    deliver: Arc<Notify>,
}

impl PgProxy {
    async fn start() -> PgProxy {
        let url = reqwest::Url::parse(&std::env::var("DATABASE_URL").unwrap()).unwrap();
        let upstream = format!("{}:{}", url.host_str().unwrap(), url.port().unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mode = Arc::new(AtomicU8::new(PASS));
        let refuse_new = Arc::new(AtomicBool::new(false));
        let deliver = Arc::new(Notify::new());
        let (mode_seen, refuse_seen) = (mode.clone(), refuse_new.clone());
        let delivery = deliver.clone();
        tokio::spawn(async move {
            loop {
                let Ok((client, _)) = listener.accept().await else {
                    return;
                };
                if refuse_seen.load(Ordering::SeqCst) {
                    drop(client);
                    continue;
                }
                let Ok(server) = TcpStream::connect(&upstream).await else {
                    continue;
                };
                tokio::spawn(relay(client, server, mode_seen.clone(), delivery.clone()));
            }
        });
        PgProxy {
            addr,
            mode,
            refuse_new,
            deliver,
        }
    }

    fn url(&self) -> String {
        let mut url = reqwest::Url::parse(&std::env::var("DATABASE_URL").unwrap()).unwrap();
        url.set_host(Some("127.0.0.1")).unwrap();
        url.set_port(Some(self.addr.port())).unwrap();
        url.to_string()
    }

    /// The next `COMMIT` is the last thing the caller hears of its connection.
    fn lose_the_answer(&self) {
        self.mode.store(LOSE_THE_ANSWER, Ordering::SeqCst);
    }

    /// The next `COMMIT` never reaches the database; the connection is dropped.
    fn lose_the_commit(&self) {
        self.mode.store(LOSE_THE_COMMIT, Ordering::SeqCst);
    }

    /// The caller loses its connection at the next `COMMIT`, which reaches the database only when
    /// `deliver_the_commit` is called: until then the transaction is open there.
    fn delay_the_commit(&self) {
        self.mode.store(DELAY_THE_COMMIT, Ordering::SeqCst);
    }

    fn deliver_the_commit(&self) {
        self.deliver.notify_one();
    }

    /// Connections opened from now on are closed at once.
    fn refuse_new_connections(&self) {
        self.refuse_new.store(true, Ordering::SeqCst);
    }
}

async fn relay(client: TcpStream, server: TcpStream, mode: Arc<AtomicU8>, deliver: Arc<Notify>) {
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    let swallow = Arc::new(AtomicBool::new(false));
    let swallowing = swallow.clone();
    let down = tokio::spawn(async move {
        let mut buffer = vec![0u8; 16 * 1024];
        loop {
            match from_server.read(&mut buffer).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    // The answer to the commit is read, so the commit is done: it is not passed on.
                    if swallowing.load(Ordering::SeqCst) {
                        return;
                    }
                    if to_client.write_all(&buffer[..n]).await.is_err() {
                        return;
                    }
                }
            }
        }
    });
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        let Ok(n) = from_client.read(&mut buffer).await else {
            break;
        };
        if n == 0 {
            break;
        }
        let commit = buffer[..n].windows(7).any(|window| window == b"COMMIT\0");
        if commit {
            match mode.load(Ordering::SeqCst) {
                LOSE_THE_COMMIT => {
                    mode.store(PASS, Ordering::SeqCst);
                    break;
                }
                LOSE_THE_ANSWER => {
                    mode.store(PASS, Ordering::SeqCst);
                    swallow.store(true, Ordering::SeqCst);
                    let _ = to_server.write_all(&buffer[..n]).await;
                    // The task that reads the database ends with the answer to the commit.
                    let _ = down.await;
                    return;
                }
                DELAY_THE_COMMIT => {
                    mode.store(PASS, Ordering::SeqCst);
                    // Both halves of the caller's connection go, the one of the database stays.
                    down.abort();
                    let _ = down.await;
                    drop(from_client);
                    deliver.notified().await;
                    let _ = to_server.write_all(&buffer[..n]).await;
                    // Open until the test is over: a closed connection would end the transaction.
                    deliver.notified().await;
                    return;
                }
                _ => {}
            }
        }
        if to_server.write_all(&buffer[..n]).await.is_err() {
            break;
        }
    }
    down.abort();
}

async fn pool_through(proxy: &PgProxy) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(2))
        .connect(&proxy.url())
        .await
        .unwrap()
}

fn upload(issue: Uuid, token: &str, data: &[u8]) -> Request<Body> {
    let boundary = "commit-test-boundary";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"kept.txt\"\r\n\
         Content-Type: text/plain\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/issues/{issue}/attachments"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap()
}

async fn rows(pool: &PgPool, issue: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM attachments WHERE issue_id = $1")
        .bind(issue)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_commit_whose_answer_is_lost_is_found_again_and_the_file_is_kept() {
    let storage = ScratchStorage::new().await;
    let direct = super::support::test_pool().await;
    let fx = fixture(&direct, "Member").await;
    let proxy = PgProxy::start().await;
    let app = test_router(pool_through(&proxy).await);

    proxy.lose_the_answer();
    let response = app
        .clone()
        .oneshot(upload(fx.issue_id, &fx.token, b"kept bytes"))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::CREATED);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let attachment: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(attachment["filename"], "kept.txt");
    assert_eq!(attachment["size"], 10);
    assert_eq!(rows(&direct, fx.issue_id).await, 1);
    assert_eq!(storage.file_count(), 1, "the bytes of a committed row stay");
    let key = attachment["id"].as_str().unwrap();
    assert_eq!(
        std::fs::read(
            std::path::Path::new(&std::env::var("STORAGE_LOCAL_PATH").unwrap()).join(key)
        )
        .unwrap(),
        b"kept bytes"
    );
    cleanup(&direct, &[fx]).await;
}

#[tokio::test]
async fn a_commit_that_never_arrived_fails_and_keeps_the_bytes() {
    let storage = ScratchStorage::new().await;
    let direct = super::support::test_pool().await;
    let fx = fixture(&direct, "Member").await;
    let proxy = PgProxy::start().await;
    let app = test_router(pool_through(&proxy).await);

    proxy.lose_the_commit();
    let response = app
        .clone()
        .oneshot(upload(fx.issue_id, &fx.token, b"never committed"))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(rows(&direct, fx.issue_id).await, 0);
    // Nobody can tell this from a commit that is still on its way, so the bytes stay.
    assert_eq!(storage.file_count(), 1);
    cleanup(&direct, &[fx]).await;
}

#[tokio::test]
async fn a_commit_that_arrives_after_the_lookup_finds_the_bytes_of_its_row() {
    let storage = ScratchStorage::new().await;
    let direct = super::support::test_pool().await;
    let fx = fixture(&direct, "Member").await;
    let proxy = PgProxy::start().await;
    let app = test_router(pool_through(&proxy).await);

    proxy.delay_the_commit();
    let response = app
        .clone()
        .oneshot(upload(fx.issue_id, &fx.token, b"committed late"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(rows(&direct, fx.issue_id).await, 0, "not committed yet");

    proxy.deliver_the_commit();
    tokio::time::timeout(Duration::from_secs(20), async {
        while rows(&direct, fx.issue_id).await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the delayed commit never took effect");
    assert_eq!(storage.file_count(), 1, "a committed row has its bytes");
    proxy.deliver_the_commit();
    cleanup(&direct, &[fx]).await;
}

#[tokio::test]
async fn when_the_lookup_is_impossible_the_bytes_are_kept_and_the_call_fails() {
    let storage = ScratchStorage::new().await;
    let direct = super::support::test_pool().await;
    let fx = fixture(&direct, "Member").await;
    let proxy = PgProxy::start().await;
    let app = test_router(pool_through(&proxy).await);

    proxy.lose_the_answer();
    proxy.refuse_new_connections();
    let response = app
        .clone()
        .oneshot(upload(fx.issue_id, &fx.token, b"maybe committed"))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    // The database did commit; nobody could find that out, so nothing was deleted.
    assert_eq!(rows(&direct, fx.issue_id).await, 1);
    assert_eq!(storage.file_count(), 1);
    cleanup(&direct, &[fx]).await;
}
