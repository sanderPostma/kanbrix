//! The public address where GitHub delivers its webhook messages. A message is checked and,
//! when its repository is ticked, stored for later handling.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use axum::{
    body::Bytes,
    extract::{FromRequest, Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit};
use uuid::Uuid;

use super::{client::github_address, connections::secret_context, signature};
use crate::common::{
    error::{AppError, ErrorDetails, ErrorResponse},
    security::client_ip,
    state::AppState,
};

/// GitHub sends no larger messages.
pub const MAX_BODY_BYTES: usize = 25 * 1024 * 1024;

/// A body is read and hashed before its sender is known. So reading one has a time limit,
/// GitHub's own, and only a few large ones are worked on at once, of which one address gets no
/// more than a share. A body without a length counts as large.
const READ_TIME: Duration = Duration::from_secs(10);
const LARGE_BODY_BYTES: usize = 1024 * 1024;
static LARGE_BODIES: LargeBodies = LargeBodies::new(8, 2);
const PLACE_WAIT: Duration = Duration::from_secs(5);

/// How many refused signatures one address gets a 401 for in a minute, before 429. Bodies of
/// the address that could not be read count towards it too.
const REFUSALS_PER_MINUTE: u32 = 30;

/// A longer body is hashed and parsed off the threads that serve requests.
const LONG_BODY_BYTES: usize = 64 * 1024;

/// The length of the columns for the event and the delivery id.
const MAX_HEADER_CHARS: usize = 64;

/// The events whose messages are stored when their repository is ticked.
const STORED_EVENTS: [&str; 6] = [
    "pull_request",
    "pull_request_review",
    "push",
    "create",
    "delete",
    BUILD_EVENT,
];

/// The event about a run of Actions. It says nothing about whether the messages about pull
/// requests arrive.
const BUILD_EVENT: &str = "workflow_run";

/// The events of which only what they say about their repository is taken over.
const REPOSITORY_EVENTS: [&str; 2] = ["ping", "repository"];

/// Stands in for the secret of a connection that does not exist, so that the answer takes as
/// long as for one that does.
const NO_SECRET: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// The `repository` object of a message. What a message leaves out stays as it is stored.
#[derive(Deserialize)]
struct Repository {
    id: i64,
    full_name: String,
    private: Option<bool>,
    default_branch: Option<String>,
    html_url: Option<String>,
}

/// The places for large bodies.
struct LargeBodies {
    places: Semaphore,
    per_address: usize,
    /// For each address that holds or waits for a place: its share and how many requests of it
    /// do so.
    addresses: Mutex<BTreeMap<String, (Arc<Semaphore>, usize)>>,
}

/// One place, free again when it is dropped.
struct Place<'a> {
    _one_of_all: SemaphorePermit<'a>,
    _one_of_the_address: OwnedSemaphorePermit,
    _counted: Counted<'a>,
}

/// One request in the count of its address.
struct Counted<'a> {
    large: &'a LargeBodies,
    address: String,
    share: Arc<Semaphore>,
}

impl LargeBodies {
    const fn new(places: usize, per_address: usize) -> Self {
        Self {
            places: Semaphore::const_new(places),
            per_address,
            addresses: Mutex::new(BTreeMap::new()),
        }
    }

    /// Waits up to `wait` for a place for `address`.
    async fn place(&self, address: &str, wait: Duration) -> Option<Place<'_>> {
        let counted = self.count(address);
        tokio::time::timeout(wait, async move {
            // The address comes first, so that its waiting requests hold none of all places.
            let one_of_the_address = counted.share.clone().acquire_owned().await.ok()?;
            let one_of_all = self.places.acquire().await.ok()?;
            Some(Place {
                _one_of_all: one_of_all,
                _one_of_the_address: one_of_the_address,
                _counted: counted,
            })
        })
        .await
        .ok()
        .flatten()
    }

    fn count(&self, address: &str) -> Counted<'_> {
        let mut addresses = self.addresses();
        let (share, requests) = addresses
            .entry(address.to_owned())
            .or_insert_with(|| (Arc::new(Semaphore::new(self.per_address)), 0));
        *requests += 1;
        Counted {
            large: self,
            address: address.to_owned(),
            share: share.clone(),
        }
    }

    fn addresses(&self) -> MutexGuard<'_, BTreeMap<String, (Arc<Semaphore>, usize)>> {
        self.addresses.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        let mut addresses = self.large.addresses();
        if let Some((_, requests)) = addresses.get_mut(&self.address) {
            *requests -= 1;
            if *requests == 0 {
                addresses.remove(&self.address);
            }
        }
    }
}

pub async fn receive(
    State(state): State<AppState>,
    Path(connection): Path<Uuid>,
    request: Request,
) -> Result<Response, AppError> {
    let ip = client_ip(&request, state.config.trust_proxy);
    let headers = request.headers().clone();
    // Without a signature of GitHub's form nothing can fit, so no body is read for it.
    if signature::digest(text(&headers, "x-hub-signature-256")).is_none() {
        return Err(refused_signature(&state, &ip));
    }
    let (body, place) = match read_body(request, &LARGE_BODIES, &ip, PLACE_WAIT, READ_TIME).await {
        Ok(read) => read,
        Err(refused) => {
            if matches!(
                refused.status(),
                StatusCode::REQUEST_TIMEOUT | StatusCode::SERVICE_UNAVAILABLE
            ) {
                count_refusal(&state, &ip);
            }
            return Ok(refused);
        }
    };

    // A connection without a webhook has no secret and is answered like an unknown one.
    let found: Option<(Uuid, Option<String>)> =
        sqlx::query_as("SELECT workspace_id, webhook_secret FROM github_connections WHERE id = $1")
            .bind(connection)
            .fetch_optional(&state.pool)
            .await?;
    let found = found.and_then(|(workspace, secret)| Some((workspace, secret?)));
    let context = secret_context(connection);
    let key = state.config.secrets_key.as_ref();
    let open = |sealed: &str| key.and_then(|key| key.open(sealed, &context).ok());
    let secret = match &found {
        Some((_, sealed)) => match open(sealed) {
            Some(secret) => secret,
            None => {
                tracing::error!(
                    %connection,
                    "The webhook secret cannot be opened; check SECRETS_ENCRYPTION_KEY"
                );
                return Ok(refusal(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "SERVICE_UNAVAILABLE",
                    "Kanbrix cannot check signatures of this webhook. See the server's log.",
                ));
            }
        },
        None => key
            .and_then(|key| open(&key.seal(NO_SECRET, &context)))
            .unwrap_or_else(|| NO_SECRET.into()),
    };
    let long = body.len() > LONG_BODY_BYTES;
    let signed = {
        let body = body.clone();
        let header = text(&headers, "x-hub-signature-256").map(str::to_owned);
        // The place goes along, so that it stays taken while the body is hashed, also when the
        // sender has gone.
        off_the_workers(long, move || {
            let _place = place;
            signature::verify(secret.as_bytes(), &body, header.as_deref())
        })
        .await?
    };
    let Some((workspace, _)) = found.filter(|_| signed) else {
        return Err(refused_signature(&state, &ip));
    };

    let arrived = sqlx::query(
        "UPDATE github_connections SET last_event_at = NOW()
         WHERE id = $1 AND webhook_secret IS NOT NULL",
    )
    .bind(connection)
    .execute(&state.pool)
    .await?;
    if arrived.rows_affected() == 0 {
        return Err(invalid_signature());
    }

    let event = required(&headers, "X-GitHub-Event")?;
    let delivery = required(&headers, "X-GitHub-Delivery")?;
    if !is_json(&headers) {
        return Ok(refusal(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "UNSUPPORTED_MEDIA_TYPE",
            "Choose the content type application/json in the webhook's settings on GitHub",
        ));
    }
    let payload = off_the_workers(long, move || serde_json::from_slice::<Value>(&body).ok())
        .await?
        .filter(Value::is_object)
        .ok_or_else(|| AppError::BadRequest("The body must be a JSON object".into()))?;
    if STORED_EVENTS.contains(&event) || REPOSITORY_EVENTS.contains(&event) {
        if let Some(repository) = payload
            .get("repository")
            .and_then(|value| Repository::deserialize(value).ok())
        {
            let kept = store(
                &state,
                workspace,
                connection,
                delivery,
                event,
                &repository,
                &payload,
            )
            .await
            .map_err(storing_failed)?;
            if !kept {
                return Err(invalid_signature());
            }
        }
    }
    Ok((StatusCode::ACCEPTED, Json(json!({}))).into_response())
}

/// Reads the body within `read_time`. A large one first waits up to `place_wait` for a place
/// in `large`, which the caller keeps until it has checked the sender.
async fn read_body<'a>(
    request: Request,
    large: &'a LargeBodies,
    address: &str,
    place_wait: Duration,
    read_time: Duration,
) -> Result<(Bytes, Option<Place<'a>>), Response> {
    let small = text(request.headers(), "content-length")
        .and_then(|length| length.parse::<usize>().ok())
        .is_some_and(|length| length <= LARGE_BODY_BYTES);
    let place = if small {
        None
    } else {
        let Some(place) = large.place(address, place_wait).await else {
            return Err(refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "SERVICE_UNAVAILABLE",
                "Too many large messages at once",
            ));
        };
        Some(place)
    };
    match tokio::time::timeout(read_time, Bytes::from_request(request, &())).await {
        Ok(Ok(body)) => Ok((body, place)),
        Ok(Err(rejection)) => Err(rejection.into_response()),
        Err(_) => Err(refusal(
            StatusCode::REQUEST_TIMEOUT,
            "REQUEST_TIMEOUT",
            "The message did not arrive in time",
        )),
    }
}

/// Does the work on a long body on a thread for blocking work, not on one that serves requests.
async fn off_the_workers<T: Send + 'static>(
    long: bool,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, AppError> {
    if !long {
        return Ok(work());
    }
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| AppError::Internal("Work on a GitHub message failed".into()))
}

/// The answer to a signature that does not fit, which counts towards the limit of its address.
fn refused_signature(state: &AppState, ip: &str) -> AppError {
    if count_refusal(state, ip) {
        invalid_signature()
    } else {
        AppError::AuthBusy
    }
}

/// Counts a refusal towards the limit of its address. False when the address is over it.
fn count_refusal(state: &AppState, ip: &str) -> bool {
    let bucket = format!("github_signature:{ip}");
    state
        .rate_limiter
        .check(&bucket, REFUSALS_PER_MINUTE, Duration::from_secs(60))
}

fn invalid_signature() -> AppError {
    AppError::Unauthorized("Invalid signature".into())
}

/// Takes over what the message says about its repository and, when the repository is ticked,
/// stores the message. A repository of another connection of the workspace goes to this one
/// while it is not ticked and the other's token does not read it, and is left alone else. A
/// delivery that is already stored changes nothing. False when the workspace or the connection
/// no longer exists.
async fn store(
    state: &AppState,
    workspace: Uuid,
    connection: Uuid,
    delivery: &str,
    event: &str,
    repository: &Repository,
    payload: &Value,
) -> Result<bool, sqlx::Error> {
    let mut transaction = state.pool.begin().await?;
    // The workspace and then the connection are locked first, in the order in which deleting
    // them takes its locks: new rows refer to them, and locking them only then could deadlock.
    let kept: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM workspaces WHERE id = $1 FOR KEY SHARE")
            .bind(workspace)
            .fetch_optional(&mut *transaction)
            .await?;
    if kept.is_none() {
        return Ok(false);
    }
    let connected: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM github_connections WHERE id = $1 FOR KEY SHARE")
            .bind(connection)
            .fetch_optional(&mut *transaction)
            .await?;
    if connected.is_none() {
        return Ok(false);
    }
    // This locks the row until the message is stored, so an untick cannot come between.
    // Messages carry no order to compare: one that is redelivered by hand and is not stored
    // can bring back an older name until the next message.
    let enabled: Option<bool> = sqlx::query_scalar(
        "INSERT INTO github_repositories AS stored
             (connection_id, workspace_id, github_id, full_name, private, default_branch, url,
              last_event_at, runs_event_at, pull_event_at)
         VALUES ($1, $2, $3, $4, COALESCE($5, TRUE), COALESCE($6, ''), COALESCE($7, ''), NOW(),
             CASE WHEN $8 THEN NOW() END, CASE WHEN $8 THEN NULL ELSE NOW() END)
         ON CONFLICT (workspace_id, github_id) DO UPDATE SET
             last_event_at = NOW(),
             connection_id = EXCLUDED.connection_id,
             full_name = EXCLUDED.full_name,
             private = COALESCE($5, stored.private),
             default_branch = COALESCE($6, stored.default_branch),
             url = COALESCE($7, stored.url),
             runs_event_at = CASE WHEN $8 THEN NOW() ELSE stored.runs_event_at END,
             pull_event_at = CASE WHEN $8 THEN stored.pull_event_at ELSE NOW() END
         WHERE stored.connection_id = EXCLUDED.connection_id
             OR (NOT stored.enabled AND stored.node_id IS NULL)
         RETURNING enabled",
    )
    .bind(connection)
    .bind(workspace)
    .bind(repository.id)
    .bind(&repository.full_name)
    .bind(repository.private)
    .bind(&repository.default_branch)
    .bind(repository.html_url.as_deref().map(github_address))
    .bind(event == BUILD_EVENT)
    .fetch_optional(&mut *transaction)
    .await?;
    // Asked after the row is locked, so that of two deliveries of one message at once the
    // second one finds the first. Leaving here takes the change of the repository back.
    let stored: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM github_deliveries WHERE connection_id = $1 AND delivery_id = $2",
    )
    .bind(connection)
    .bind(delivery)
    .fetch_optional(&mut *transaction)
    .await?;
    if stored.is_some() {
        return Ok(true);
    }
    if enabled == Some(true) && STORED_EVENTS.contains(&event) && !is_about_a_tag(event, payload) {
        sqlx::query(
            "INSERT INTO github_deliveries
                 (connection_id, delivery_id, event, github_repository_id, payload)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (connection_id, delivery_id) DO NOTHING",
        )
        .bind(connection)
        .bind(delivery)
        .bind(event)
        .bind(repository.id)
        .bind(payload)
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;
    Ok(true)
}

/// A database error of `store` can quote the message, so only its code is passed on to be
/// logged. Class 22 is a value that the database cannot hold, such as a NUL character.
fn storing_failed(error: sqlx::Error) -> AppError {
    let sqlx::Error::Database(database) = error else {
        return error.into();
    };
    let code = database.code().unwrap_or_default();
    if code.starts_with("22") {
        AppError::BadRequest("The message holds a value that cannot be stored".into())
    } else {
        AppError::Internal(format!("Storing a GitHub message failed with code {code}"))
    }
}

fn is_about_a_tag(event: &str, payload: &Value) -> bool {
    match event {
        "push" => payload["ref"]
            .as_str()
            .is_some_and(|name| name.starts_with("refs/tags/")),
        "create" | "delete" => payload["ref_type"] == "tag",
        _ => false,
    }
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn required<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str, AppError> {
    text(headers, name)
        .filter(|value| !value.is_empty() && value.len() <= MAX_HEADER_CHARS)
        .ok_or_else(|| {
            AppError::BadRequest(format!("{name} must be 1-{MAX_HEADER_CHARS} characters"))
        })
}

fn is_json(headers: &HeaderMap) -> bool {
    text(headers, "content-type")
        .and_then(|value| value.split(';').next())
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
}

/// An error answer for a status that `AppError` does not have.
fn refusal(status: StatusCode, code: &str, message: &str) -> Response {
    let body = ErrorResponse {
        error: ErrorDetails {
            code: code.into(),
            message: message.into(),
            details: None,
        },
    };
    (status, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::{
        body::{Body, Bytes},
        extract::Request,
        http::{header, StatusCode},
    };

    use super::{read_body, LargeBodies, LARGE_BODY_BYTES};

    const SHORT: Duration = Duration::from_millis(50);
    const LONG: Duration = Duration::from_secs(60);
    const ADDRESS: &str = "198.51.100.1";
    const OTHER: &str = "198.51.100.2";

    fn request(length: Option<usize>, body: Body) -> Request {
        let mut request = Request::builder().method("POST");
        if let Some(length) = length {
            request = request.header(header::CONTENT_LENGTH, length);
        }
        request.body(body).unwrap()
    }

    /// A body of which nothing ever arrives.
    fn silent() -> Body {
        Body::from_stream(futures_util::stream::pending::<Result<Bytes, std::io::Error>>())
    }

    async fn status(request: Request, large: &LargeBodies, place_wait: Duration) -> StatusCode {
        match read_body(request, large, ADDRESS, place_wait, SHORT).await {
            Ok(_) => StatusCode::OK,
            Err(refused) => refused.status(),
        }
    }

    fn held(large: &LargeBodies) -> (usize, usize) {
        (large.places.available_permits(), large.addresses().len())
    }

    #[tokio::test]
    async fn a_body_that_does_not_arrive_in_time_is_408_and_frees_its_place() {
        let large = LargeBodies::new(1, 1);
        for length in [Some(2), None] {
            assert_eq!(
                status(request(length, silent()), &large, LONG).await,
                StatusCode::REQUEST_TIMEOUT
            );
        }
        assert_eq!(held(&large), (1, 0));
    }

    #[tokio::test]
    async fn a_large_body_without_a_free_place_is_503() {
        let large = LargeBodies::new(0, 2);
        for length in [Some(LARGE_BODY_BYTES + 1), None] {
            assert_eq!(
                status(request(length, Body::from("{}")), &large, SHORT).await,
                StatusCode::SERVICE_UNAVAILABLE
            );
        }
        assert_eq!(held(&large), (0, 0));
    }

    #[tokio::test]
    async fn a_small_body_does_not_wait_for_a_large_one() {
        let large = LargeBodies::new(0, 0);
        for length in [2, LARGE_BODY_BYTES] {
            assert_eq!(
                status(request(Some(length), Body::from("{}")), &large, LONG).await,
                StatusCode::OK
            );
        }
    }

    #[tokio::test]
    async fn the_place_is_held_as_long_as_the_caller_keeps_it() {
        let large = LargeBodies::new(8, 2);

        let read = read_body(
            request(None, Body::from("{}")),
            &large,
            ADDRESS,
            LONG,
            SHORT,
        )
        .await;
        let (body, place) = read.ok().unwrap();

        assert_eq!(&body[..], b"{}");
        assert_eq!(held(&large), (7, 1));
        drop(place);
        assert_eq!(held(&large), (8, 0));
    }

    #[tokio::test]
    async fn one_address_holds_at_most_its_share_of_the_places() {
        let large = LargeBodies::new(8, 2);
        let first = large.place(ADDRESS, LONG).await.unwrap();
        let _second = large.place(ADDRESS, LONG).await.unwrap();

        assert!(large.place(ADDRESS, SHORT).await.is_none());
        assert!(large.place(OTHER, SHORT).await.is_some());
        // The third takes the place that the first one gives back.
        let freed = async {
            tokio::time::sleep(SHORT).await;
            drop(first);
        };
        let (third, ()) = tokio::join!(large.place(ADDRESS, LONG), freed);
        assert!(third.is_some());
        assert_eq!(held(&large), (6, 1));
    }

    #[tokio::test]
    async fn addresses_that_hold_nothing_are_not_counted() {
        let large = LargeBodies::new(1, 2);
        let taken = large.place(OTHER, LONG).await.unwrap();
        // Refused while it waits for one of all places, and given up while it waits.
        assert!(large.place(ADDRESS, SHORT).await.is_none());
        let given_up = tokio::time::timeout(SHORT, large.place(ADDRESS, LONG)).await;
        assert!(given_up.is_err());

        assert_eq!(held(&large), (0, 1));
        drop(taken);
        assert_eq!(held(&large), (1, 0));
    }
}
