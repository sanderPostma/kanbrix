//! A Jira site on 127.0.0.1 for tests. It never contacts a real Jira.
//!
//! `MockJira::new(80_000).await` serves a project `KEY` (id `10000`) of 80,000
//! issues. Nothing is stored: every issue is computed from its number `n`
//! (1 to the count), so the size of the project costs no memory.
//!
//! Rules the tests rely on (all computed from `n`):
//! - Issue `n` has id `100000 + n` and key `KEY-n` (`OTHER-n` when moved, and
//!   then its `project` has id `10001`).
//!   Listing is `key DESC`, so the highest number comes first.
//! - Comments: `n % 100 == 19` has 19, `== 20` has 20, `== 21` has 21;
//!   `n % 1000 == 500` has 1,200; every other issue has `n % 5`. Search and bulk
//!   fetch embed at most the first 20; `GET /issue/{key}/comment` pages all of
//!   them (at most 100 a page). Comment `c` (1-based) has id `n * 10000 + c`.
//! - A comment is restricted (`visibility` present) when `n % 13 == 0` and `c`
//!   is even, or when `n % 1000 == 500` and `c % 100 == 0`. Bulk fetch leaves
//!   `visibility` out when `Settings::bulk_visibility` is false.
//! - People are `acc-0` to `acc-4`. Odd ones hide their email. The reporter of
//!   issue `n` is `acc-(n % 5)`; the assignee is `acc-((n + 1) % 5)`, or `null`
//!   when `n % 4 == 0`. The author of comment `c` is `acc-((n + c) % 5)`.
//! - Files (Cloud only): `n % 6 == 0` has two files both named `image.png`
//!   (ids `n * 100 + 1` and `+ 2`); `n % 6 == 1` has one called `spec.pdf`. `Settings::files`
//!   gives an issue other files, with their own bytes and types. Their content is served at
//!   `GET /rest/api/3/attachment/content/{id}`, and `GET /rest/api/3/issue/{key}?fields=attachment`
//!   lists them, as the request that copies the files of one issue asks.
//! - Status, type and priority cycle with `n % 3`, `n % 3`, `n % 4`; labels
//!   `backend` and `urgent` when `n % 5 == 0`.
//! - Sprints: the site has a sprint field (`SPRINT_FIELD`) only when
//!   `Settings::sprint_field` is set. Then issue `n` is in no sprint when
//!   `n % 7 == 0`, and otherwise in sprint `n % 300 + 1`, which is closed when its id
//!   is divisible by 3, active when it leaves remainder 1 and planned otherwise
//!   (`Settings::sprints` replaces the rule). `Settings::field_status` makes the
//!   `/field` answer fail.
//!
//! Real limits are enforced: 5,000 ids per search page (100 when other fields
//! are asked), 100 ids per bulk fetch (1,000 without `comment` or `attachment`),
//! 20 embedded comments, 100 comments per comment page, and a page cap on the
//! Server search. Requests are counted per route, the largest response is
//! recorded, and faults can be switched on through `MockJira::set`.
//!
//! Comments of one issue are read by key (`KEY-n`) or by Jira's numeric id; `GET /issue/{key}/comment`
//! can fail for chosen issues (`comment_failures`) or once at a chosen page (`comment_page_faults`),
//! and `comment_totals` gives an issue a thread of another length.
//!
//! Order-dependent tests do not sleep: `MockJira::hold(route)` stops the next
//! request on that route when it arrives, `Held::arrived` waits for it and
//! `Held::release` lets it go on. Its answer is computed after the release.

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::{MatchedPath, Path, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use kanbrix_api::domain::workspaces::jira_source::{JiraApi, JiraSource};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{
    atomic::{AtomicU64, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::sync::Semaphore;

pub const PROJECT_ID: &str = "10000";
/// The id of the sprint field of a site that has one.
pub const SPRINT_FIELD: &str = "customfield_10104";
pub const PROJECT_KEY: &str = "KEY";
pub const TOKEN: &str = "tok-SECRET-123";
pub const EMAIL: &str = "jane@example.test";
/// Text that appears in every error body the mock sends; it must never reach
/// the client's errors.
pub const LEAK: &str = "LEAK-from-jira";
const ID_OFFSET: u64 = 100_000;

/// The value of the sprint field of issue `n` (second argument: Cloud). `None` leaves the field
/// out of the issue, as Jira does when it cannot show it.
pub type SprintRule = Arc<dyn Fn(u64, bool) -> Option<Value> + Send + Sync>;

/// The labels of issue `n`.
pub type LabelRule = Arc<dyn Fn(u64) -> Vec<String> + Send + Sync>;

/// Faults and switches. Change them while the server runs with `MockJira::set`.
#[derive(Clone)]
pub struct Settings {
    /// Jira Cloud (API v3 routes exist). False behaves like Server/Data Center.
    pub cloud: bool,
    /// Most issues one Cloud search page returns, below the real 5,000.
    pub cloud_page_cap: u64,
    /// Most issues one Server search answer returns (Jira's default is 1,000).
    pub server_page_cap: u64,
    /// Issue numbers that no longer exist: fetch leaves them out, listing still
    /// shows them (as a listing taken before the deletion would).
    pub deleted: HashSet<u64>,
    /// Issue numbers that moved to another project: their key is `OTHER-n`.
    pub moved: HashSet<u64>,
    /// Issue numbers that appear in `issueErrors` of a bulk fetch.
    pub retriable: HashSet<u64>,
    /// Issue numbers that appear in `issueErrors` only when a bulk fetch asks
    /// for more than one issue.
    pub retriable_in_batches: HashSet<u64>,
    /// Issue numbers whose fetch answers 503.
    pub fail_ids: HashSet<u64>,
    /// Every request answers 503, the project lookup included.
    pub outage: bool,
    /// Every bulk fetch answers 503 while the project lookup keeps working.
    pub fetch_outage: bool,
    /// A bulk fetch that asks for descriptions answers 503; one without them works.
    pub description_outage: bool,
    /// The Jira account id of the reporter of an issue, instead of the rule's.
    pub reporters: HashMap<u64, String>,
    /// The project lookup answers this status (a 429 carries `Retry-After: 3`).
    pub project_status: Option<u16>,
    /// The project lookup waits this long before it answers.
    pub project_delay_ms: u64,
    /// Server answers 400 for `id in (...)` when one id does not exist.
    pub server_400_on_missing: bool,
    /// Every page token is refused with 400.
    pub expire_page_tokens: bool,
    /// The page at this offset is empty once, with a token for the rest.
    pub empty_page_at: Option<u64>,
    /// Every search answers 400.
    pub search_400: bool,
    /// Only a search for issues by id (`id in (...)`) answers 400: listing keeps working.
    pub id_search_400: bool,
    /// Answer 429 with this `Retry-After` on every Nth request.
    pub rate_limit_every: Option<(u64, u64)>,
    /// Answer 401 once this many requests were made.
    pub unauthorized_after: Option<u64>,
    /// Wait this long before every answer.
    pub delay_ms: u64,
    /// Bulk fetch and search answer with a body of this many bytes, streamed.
    pub oversize_bytes: Option<u64>,
    /// Also declare that size in `Content-Length`.
    pub oversize_declared: bool,
    /// Embedded `comment.total` reported instead of the real total.
    pub comment_total_override: Option<u64>,
    /// Leave `comment.total` out of the embedded comments.
    pub omit_comment_total: bool,
    /// Bulk fetch includes `visibility` on embedded comments.
    pub bulk_visibility: bool,
    /// Comments `(issue number, comment number)` that are internal notes of a
    /// service desk: `jsdPublic: false`, no `visibility`.
    pub internal_notes: HashSet<(u64, u64)>,
    /// Leave the `project` field out of every issue.
    pub omit_project: bool,
    /// The login email of an account that has no role: it does not see the comments that are
    /// restricted, nor can it download `role_files`.
    pub outsider: Option<String>,
    /// The ids of the files only somebody with the role may download.
    pub role_files: HashSet<u64>,
    /// The request that is answered comes from the `outsider`. Set for each request.
    pub as_outsider: bool,
    /// A request for one issue by id (`GET /issue/{id}?fields=project`) answers 503.
    pub issue_outage: bool,
    /// Issue numbers that bulk fetch adds to every answer, asked for or not.
    pub bulk_extra: HashSet<u64>,
    /// Bulk fetch answers every issue twice.
    pub bulk_duplicates: bool,
    /// The last Cloud search page also carries a `nextPageToken`.
    pub token_on_last_page: bool,
    /// The id of the site's sprint field; `None`: the site has no such field.
    pub sprint_field: Option<String>,
    /// What the sprint field of an issue holds; `None`: the rule in the module documentation.
    pub sprints: Option<SprintRule>,
    /// The `/field` answer fails with this status.
    pub field_status: Option<u16>,
    /// The labels of an issue; `None`: the rule in the module documentation.
    pub labels: Option<LabelRule>,
    /// Issue numbers whose key changed inside the project: `RENAMED-n`, same project.
    pub renamed: HashSet<u64>,
    /// The name of the status of an issue, instead of the cycle.
    pub status_names: HashMap<u64, String>,
    /// The text of comment `(n, c)`, instead of "Comment c of KEY-n".
    pub comment_texts: HashMap<(u64, u64), String>,
    /// Comments `(n, c)` that have no content and an author whom the workspace knows by name
    /// ("Endpoint Test User", the name of the test users): they are not stored.
    pub empty_comments: HashSet<(u64, u64)>,
    /// The files comment `(n, c)` embeds, by name.
    pub comment_media: HashMap<(u64, u64), Vec<String>>,
    /// The number of comments of issue `n`, instead of the rule in the module documentation.
    pub comment_totals: HashMap<u64, u64>,
    /// Issue numbers whose comment list answers 503, every time.
    pub comment_failures: HashSet<u64>,
    /// The next request for the comments of issue `n` at page `startAt` answers this status
    /// (with a `Retry-After` for a 429); the fault is used up by that request.
    pub comment_page_faults: HashMap<(u64, u64), (u16, Option<u64>)>,
    /// The id of comment `(n, c)`, instead of `n * 10000 + c`.
    pub comment_ids: HashMap<(u64, u64), String>,
    /// The files of issue `n`, instead of the rule in the module documentation.
    pub files: HashMap<u64, Vec<MockFile>>,
    /// The names of the files the description of issue `n` embeds.
    pub description_media: HashMap<u64, Vec<String>>,
    /// The content of file `id` is answered with this status instead (a 429 carries `Retry-After`
    /// of the second number, or 3).
    pub file_status: HashMap<u64, (u16, Option<u64>)>,
    /// The request for the list of an issue's files (`GET /issue/{key}?fields=attachment`)
    /// answers this status (a 429 carries `Retry-After: 3`).
    pub list_status: Option<u16>,
    /// Bulk fetch and the list route leave the `attachment` field out of every issue.
    pub omit_attachments: bool,
}

/// A file of an issue, as the list of its attachments and its content show it.
#[derive(Clone, Debug)]
pub struct MockFile {
    pub id: String,
    pub name: String,
    pub bytes: Vec<u8>,
    /// The type of the list.
    pub listed_type: Option<String>,
    /// The type of the answer with the content.
    pub served_type: Option<String>,
    /// The size of the list; the length of the bytes when `None`.
    pub listed_size: Option<i64>,
}

impl MockFile {
    pub fn new(id: impl ToString, name: &str) -> Self {
        let id = id.to_string();
        Self {
            bytes: format!("content of file {id}").into_bytes(),
            id,
            name: name.to_string(),
            listed_type: Some("application/octet-stream".into()),
            served_type: None,
            listed_size: None,
        }
    }

    pub fn typed(mut self, listed: &str, served: &str) -> Self {
        self.listed_type = Some(listed.to_string());
        self.served_type = Some(served.to_string());
        self
    }

    pub fn listed_as(mut self, size: i64) -> Self {
        self.listed_size = Some(size);
        self
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            cloud: true,
            cloud_page_cap: 5_000,
            server_page_cap: 1_000,
            deleted: HashSet::new(),
            moved: HashSet::new(),
            retriable: HashSet::new(),
            retriable_in_batches: HashSet::new(),
            fail_ids: HashSet::new(),
            outage: false,
            fetch_outage: false,
            description_outage: false,
            reporters: HashMap::new(),
            project_status: None,
            project_delay_ms: 0,
            server_400_on_missing: true,
            expire_page_tokens: false,
            empty_page_at: None,
            search_400: false,
            id_search_400: false,
            rate_limit_every: None,
            unauthorized_after: None,
            delay_ms: 0,
            oversize_bytes: None,
            oversize_declared: false,
            comment_total_override: None,
            omit_comment_total: false,
            bulk_visibility: true,
            internal_notes: HashSet::new(),
            omit_project: false,
            issue_outage: false,
            outsider: None,
            role_files: HashSet::new(),
            as_outsider: false,
            bulk_extra: HashSet::new(),
            bulk_duplicates: false,
            token_on_last_page: false,
            sprint_field: None,
            sprints: None,
            field_status: None,
            labels: None,
            renamed: HashSet::new(),
            status_names: HashMap::new(),
            comment_texts: HashMap::new(),
            empty_comments: HashSet::new(),
            comment_media: HashMap::new(),
            comment_totals: HashMap::new(),
            comment_failures: HashSet::new(),
            comment_page_faults: HashMap::new(),
            comment_ids: HashMap::new(),
            files: HashMap::new(),
            description_media: HashMap::new(),
            file_status: HashMap::new(),
            list_status: None,
            omit_attachments: false,
        }
    }
}

/// One request the mock received.
#[derive(Clone, Debug)]
pub struct Seen {
    /// `POST /rest/api/3/issue/bulkfetch`, with the route's pattern.
    pub route: String,
    /// The path as requested (`/rest/api/3/issue/100021/comment`).
    pub path: String,
    pub query: String,
    pub body: String,
    pub authorization: Option<String>,
}

/// Tells whether a request is the one a hold waits for. It gets the body and the path with the
/// query.
type Matcher = Box<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// One request that the mock stops until the test lets it go on.
struct Hold {
    route: String,
    matches: Matcher,
    taken: bool,
    arrived: Arc<Semaphore>,
    release: Arc<Semaphore>,
}

/// The test's end of a `MockJira::hold`.
pub struct Held {
    arrived: Arc<Semaphore>,
    release: Arc<Semaphore>,
}

impl Held {
    /// Waits until the held request has reached the mock. Fails the test after 120 seconds, so
    /// that a machine whose disk is busy for a while does not fail it.
    pub async fn arrived(&self) {
        let permit = tokio::time::timeout(Duration::from_secs(120), self.arrived.acquire())
            .await
            .expect("the request this hold waits for never arrived")
            .unwrap();
        permit.forget();
    }

    /// Lets the held request go on.
    pub fn release(&self) {
        self.release.add_permits(1);
    }

    /// Whether the held request has reached the mock, without waiting for it.
    pub fn has_arrived(&self) -> bool {
        self.arrived.available_permits() > 0
    }
}

struct Shared {
    count: u64,
    holds: Mutex<Vec<Hold>>,
    settings: Mutex<Settings>,
    seen: Mutex<Vec<Seen>>,
    requests: AtomicU64,
    largest_response: AtomicUsize,
    streamed: AtomicU64,
}

type Sh = State<Arc<Shared>>;

pub struct MockJira {
    base: String,
    shared: Arc<Shared>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for MockJira {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl MockJira {
    pub async fn new(count: u64) -> Self {
        let shared = Arc::new(Shared {
            count,
            holds: Mutex::new(Vec::new()),
            settings: Mutex::new(Settings::default()),
            seen: Mutex::new(Vec::new()),
            requests: AtomicU64::new(0),
            largest_response: AtomicUsize::new(0),
            streamed: AtomicU64::new(0),
        });
        let app = Router::new()
            .route("/rest/api/3/project/{key}", get(project))
            .route("/rest/api/2/project/{key}", get(project))
            .route("/rest/api/3/field", get(fields))
            .route("/rest/api/2/field", get(fields))
            .route(
                "/rest/api/3/search/approximate-count",
                post(approximate_count),
            )
            .route(
                "/rest/api/3/search/jql",
                get(cloud_search_get).post(cloud_search_post),
            )
            .route("/rest/api/3/issue/bulkfetch", post(bulk_fetch))
            .route("/rest/api/3/issue/{key}/comment", get(comments))
            .route("/rest/api/3/issue/{key}", get(cloud_issue))
            .route("/rest/api/2/issue/{id}", get(server_issue))
            .route("/rest/api/3/attachment/content/{id}", get(attachment))
            .route(
                "/rest/api/2/search",
                get(server_search_get).post(server_search_post),
            )
            .layer(middleware::from_fn_with_state(shared.clone(), gate))
            .with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base,
            shared,
            server,
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// A client for this mock with the usual test login.
    pub fn source(&self, api: JiraApi) -> JiraSource {
        JiraSource::new(
            reqwest::Client::new(),
            &self.base,
            api,
            Some(EMAIL.to_string()),
            TOKEN.to_string(),
        )
    }

    /// Stops the next request on `route` (`"POST /rest/api/3/issue/bulkfetch"`)
    /// that no other hold has taken, until `release`.
    pub fn hold(&self, route: &str) -> Held {
        self.hold_when(route, |_| true)
    }

    /// Like `hold`, for the next request whose body satisfies `matches`.
    pub fn hold_when(
        &self,
        route: &str,
        matches: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Held {
        self.hold_uri(route, move |body, _| matches(body))
    }

    /// Like `hold`, for the next request that satisfies `matches`, which gets the body and the
    /// path with the query (`/rest/api/3/issue/100020/comment?startAt=0&maxResults=100`).
    pub fn hold_uri(
        &self,
        route: &str,
        matches: impl Fn(&str, &str) -> bool + Send + Sync + 'static,
    ) -> Held {
        let (arrived, release) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        self.shared.holds.lock().unwrap().push(Hold {
            route: route.to_string(),
            matches: Box::new(matches),
            taken: false,
            arrived: arrived.clone(),
            release: release.clone(),
        });
        Held { arrived, release }
    }

    /// Changes the settings; takes effect for the next request.
    pub fn set(&self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.shared.settings.lock().unwrap());
    }

    /// Every request so far, oldest first.
    pub fn requests(&self) -> Vec<Seen> {
        self.shared.seen.lock().unwrap().clone()
    }

    /// The routes of every request so far, oldest first.
    pub fn routes(&self) -> Vec<String> {
        self.requests().into_iter().map(|seen| seen.route).collect()
    }

    /// How many requests used this route (`"POST /rest/api/3/issue/bulkfetch"`).
    pub fn route_count(&self, route: &str) -> usize {
        self.requests()
            .iter()
            .filter(|seen| seen.route == route)
            .count()
    }

    pub fn total_requests(&self) -> u64 {
        self.shared.requests.load(Ordering::SeqCst)
    }

    /// Size in bytes of the largest response body sent so far.
    pub fn largest_response(&self) -> usize {
        self.shared.largest_response.load(Ordering::SeqCst)
    }

    /// Bytes sent by the `oversize_bytes` fault, to show a client stopped reading.
    pub fn streamed_bytes(&self) -> u64 {
        self.shared.streamed.load(Ordering::SeqCst)
    }

    /// Forgets the recorded requests and sizes.
    pub fn reset_log(&self) {
        self.shared.seen.lock().unwrap().clear();
        self.shared.requests.store(0, Ordering::SeqCst);
        self.shared.largest_response.store(0, Ordering::SeqCst);
    }
}

// ---- the computed project ---------------------------------------------------

pub fn issue_id(n: u64) -> String {
    (ID_OFFSET + n).to_string()
}

pub fn issue_number_of_id(id: &str) -> Option<u64> {
    id.parse::<u64>().ok()?.checked_sub(ID_OFFSET)
}

/// Number of comments issue `n` has.
pub fn comment_total(n: u64) -> u64 {
    match n % 100 {
        19 => 19,
        20 => 20,
        21 => 21,
        _ if n % 1000 == 500 => 1_200,
        _ => n % 5,
    }
}

pub fn comment_is_restricted(n: u64, c: u64) -> bool {
    (n.is_multiple_of(13) && c.is_multiple_of(2)) || (n % 1000 == 500 && c.is_multiple_of(100))
}

/// Id of comment `c` of issue `n`.
pub fn comment_id(n: u64, c: u64) -> String {
    (n * 10_000 + c).to_string()
}

/// The settings for the account that sent the request.
fn settings_for(shared: &Shared, headers: &HeaderMap) -> Settings {
    use base64::Engine;
    let mut s = settings_of(shared);
    let login = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Basic "))
        .and_then(|value| base64::engine::general_purpose::STANDARD.decode(value).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok());
    s.as_outsider = s.outsider.as_ref().is_some_and(|outsider| {
        login.is_some_and(|login| login.starts_with(&format!("{outsider}:")))
    });
    s
}

/// The numbers of the comments of issue `n` that the account sees.
fn visible_comments(s: &Settings, n: u64) -> Vec<u64> {
    (1..=total_of(s, n))
        .filter(|c| !s.as_outsider || !comment_is_restricted(n, *c))
        .collect()
}

/// The number of comments issue `n` has under these settings.
fn total_of(s: &Settings, n: u64) -> u64 {
    s.comment_totals
        .get(&n)
        .copied()
        .unwrap_or_else(|| comment_total(n))
}

fn person(p: u64) -> Value {
    let names = ["Jane Doe", "John Roe", "Ann Poe", "Bob Lee", "Cy Fox"];
    let mut value = json!({
        "accountId": format!("acc-{p}"),
        "displayName": names[p as usize],
    });
    if p.is_multiple_of(2) {
        value["emailAddress"] = json!(format!("user{p}@example.test"));
    }
    value
}

fn adf(text: &str) -> Value {
    json!({"type": "doc", "version": 1, "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": text}]}
    ]})
}

/// A sprint as Jira sends it: an object on Cloud, a text on Server. `state` is `active`,
/// `closed` or `future`. A closed sprint has a completion date.
pub fn sprint_json(cloud: bool, id: u64, state: &str, name: &str) -> Value {
    let goal = format!("Goal of {name}");
    if cloud {
        let mut sprint = json!({
            "id": id, "name": name, "state": state, "boardId": 1, "goal": goal,
            "startDate": "2026-01-05T09:00:00.000Z", "endDate": "2026-01-19T09:00:00.000Z",
        });
        if state == "closed" {
            sprint["completeDate"] = json!("2026-01-18T16:30:00.000Z");
        }
        sprint
    } else {
        let complete = if state == "closed" {
            "2026-01-18T16:30:00.000+0000"
        } else {
            "<null>"
        };
        json!(format!(
            "com.atlassian.greenhopper.service.sprint.Sprint@1f[id={id},rapidViewId=1,\
             state={},name={name},goal={goal},startDate=2026-01-05T09:00:00.000+0000,\
             endDate=2026-01-19T09:00:00.000+0000,completeDate={complete},sequence={id}]",
            state.to_uppercase()
        ))
    }
}

/// The sprint of the module documentation: issue `n` is in sprint `n % 300 + 1`, or in none.
fn default_sprints(n: u64, cloud: bool) -> Option<Value> {
    if n.is_multiple_of(7) {
        return Some(Value::Null);
    }
    let id = n % 300 + 1;
    let state = match id % 3 {
        0 => "closed",
        1 => "active",
        _ => "future",
    };
    Some(json!([sprint_json(
        cloud,
        id,
        state,
        &format!("Sprint {id}")
    )]))
}

fn timestamp(seconds: u64) -> String {
    let base = chrono::DateTime::parse_from_rfc3339("2024-03-05T10:00:00Z").unwrap();
    (base + chrono::Duration::seconds(seconds as i64))
        .format("%Y-%m-%dT%H:%M:%S%.3f%z")
        .to_string()
}

fn comment_json(s: &Settings, n: u64, c: u64, with_visibility: bool) -> Value {
    let text = s
        .comment_texts
        .get(&(n, c))
        .cloned()
        .unwrap_or_else(|| format!("Comment {c} of KEY-{n}"));
    let mut body = adf(&text);
    for name in s.comment_media.get(&(n, c)).into_iter().flatten() {
        body["content"].as_array_mut().unwrap().push(json!({
            "type": "mediaSingle",
            "content": [{"type": "media", "attrs": {"type": "file", "id": "m", "alt": name}}]
        }));
    }
    let mut value = json!({
        "id": s.comment_ids.get(&(n, c)).cloned().unwrap_or_else(|| comment_id(n, c)),
        "author": person((n + c) % 5),
        "body": body,
        "created": timestamp(c),
        "updated": timestamp(c + 1),
    });
    if s.empty_comments.contains(&(n, c)) {
        value["body"] = Value::Null;
        value["author"] = json!({"accountId": "acc-x", "displayName": "Endpoint Test User"});
    }
    if with_visibility && comment_is_restricted(n, c) {
        value["visibility"] = json!({"type": "role", "value": "Member"});
    }
    if s.internal_notes.contains(&(n, c)) {
        value["jsdPublic"] = json!(false);
    }
    value
}

/// The files of issue `n`: the settings', or the rule of the module documentation.
fn files_of(s: &Settings, n: u64) -> Vec<MockFile> {
    if let Some(files) = s.files.get(&n) {
        return files.clone();
    }
    let rule: Vec<(u64, &str)> = match n % 6 {
        0 => vec![(n * 100 + 1, "image.png"), (n * 100 + 2, "image.png")],
        1 => vec![(n * 100 + 1, "spec.pdf")],
        _ => Vec::new(),
    };
    rule.into_iter()
        .map(|(id, name)| {
            let content = format!("content of attachment {id}").into_bytes();
            MockFile {
                id: id.to_string(),
                name: name.to_string(),
                listed_type: Some("application/octet-stream".into()),
                served_type: Some("text/plain; charset=utf-8".into()),
                listed_size: Some((id % 50 + 1) as i64),
                bytes: content,
            }
        })
        .collect()
}

/// The file with this id, wherever the settings or the rule put it.
fn file_by_id(s: &Settings, count: u64, id: u64) -> Option<MockFile> {
    let id = id.to_string();
    s.files
        .values()
        .flatten()
        .find(|file| file.id == id)
        .cloned()
        .or_else(|| {
            let n = id.parse::<u64>().ok()? / 100;
            (n >= 1 && n <= count && !s.files.contains_key(&n))
                .then(|| files_of(s, n))
                .and_then(|files| files.into_iter().find(|file| file.id == id))
        })
}

fn file_json(file: &MockFile) -> Value {
    let mut value = json!({
        "id": file.id, "filename": file.name,
        "size": file.listed_size.unwrap_or(file.bytes.len() as i64),
    });
    if let Some(kind) = &file.listed_type {
        value["mimeType"] = json!(kind);
    }
    value
}

/// Which fields a request asked for.
struct Wanted(Option<BTreeSet<String>>);

impl Wanted {
    fn from_list(list: Option<Vec<String>>) -> Self {
        match list {
            Some(list) if !list.iter().any(|f| f == "*all" || f == "*navigable") => {
                Self(Some(list.into_iter().collect()))
            }
            _ => Self(None),
        }
    }
    fn has(&self, name: &str) -> bool {
        self.0.as_ref().is_none_or(|set| set.contains(name))
    }
    fn only_ids(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|set| set.iter().all(|f| f == "id" || f == "key"))
    }
    fn multi_value(&self) -> bool {
        self.0.as_ref().is_none_or(|set| {
            set.iter()
                .any(|f| matches!(f.as_str(), "comment" | "attachment" | "worklog"))
        })
    }
}

fn pick<'a>(names: &[&'a str], n: u64) -> &'a str {
    names[(n % names.len() as u64) as usize]
}

fn issue_json(s: &Settings, n: u64, wanted: &Wanted, bulk: bool) -> Value {
    let key = if s.moved.contains(&n) {
        format!("OTHER-{n}")
    } else if s.renamed.contains(&n) {
        format!("RENAMED-{n}")
    } else {
        format!("{PROJECT_KEY}-{n}")
    };
    if wanted
        .0
        .as_ref()
        .is_some_and(|set| set.is_empty() || wanted.only_ids())
    {
        return json!({"id": issue_id(n), "key": key});
    }
    let mut fields = serde_json::Map::new();
    let mut put = |name: &str, value: Value| {
        if wanted.has(name) {
            fields.insert(name.to_string(), value);
        }
    };
    if !s.omit_project {
        // A moved issue belongs to another project, with another id.
        let project = if s.moved.contains(&n) {
            "10001"
        } else {
            PROJECT_ID
        };
        put(
            "project",
            json!({"id": project, "key": &key[..key.find('-').unwrap_or(key.len())]}),
        );
    }
    put("summary", json!(format!("Issue {n}")));
    let mut description = adf(&format!("Description of KEY-{n}"));
    for name in s.description_media.get(&n).into_iter().flatten() {
        description["content"].as_array_mut().unwrap().push(json!({
            "type": "mediaSingle",
            "content": [{"type": "media", "attrs": {"type": "file", "id": "m", "alt": name}}]
        }));
    }
    put("description", description);
    put(
        "issuetype",
        json!({"name": pick(&["Task", "Bug", "Story"], n)}),
    );
    put(
        "priority",
        json!({"name": pick(&["Low", "Medium", "High", "Highest"], n)}),
    );
    put(
        "status",
        json!({"name": s.status_names.get(&n).map(String::as_str)
            .unwrap_or_else(|| pick(&["To Do", "In Progress", "Done"], n))}),
    );
    put(
        "labels",
        match &s.labels {
            Some(rule) => json!(rule(n)),
            None if n.is_multiple_of(5) => json!(["backend", "urgent"]),
            None => json!([]),
        },
    );
    if let Some(field) = &s.sprint_field {
        let value = match &s.sprints {
            Some(rule) => rule(n, s.cloud),
            None => default_sprints(n, s.cloud),
        };
        if let Some(value) = value {
            put(field, value);
        }
    }
    let mut reporter = person(n % 5);
    if let Some(account) = s.reporters.get(&n) {
        reporter["accountId"] = json!(account);
    }
    put("reporter", reporter);
    put(
        "assignee",
        if n.is_multiple_of(4) {
            Value::Null
        } else {
            person((n + 1) % 5)
        },
    );
    if s.cloud {
        if !s.omit_attachments {
            put(
                "attachment",
                Value::Array(files_of(s, n).iter().map(file_json).collect()),
            );
        }
        let comments = visible_comments(s, n);
        let total = comments.len() as u64;
        let visibility = !bulk || s.bulk_visibility;
        let mut comment = json!({
            "comments": comments.iter().take(20).map(|c| comment_json(s, n, *c, visibility)).collect::<Vec<_>>(),
            "maxResults": 20,
            "startAt": 0,
        });
        if !s.omit_comment_total {
            comment["total"] = json!(s.comment_total_override.unwrap_or(total));
        }
        put("comment", comment);
    }
    json!({"id": issue_id(n), "key": key, "fields": Value::Object(fields)})
}

fn exists(s: &Settings, count: u64, n: u64) -> bool {
    n >= 1 && n <= count && !s.deleted.contains(&n)
}

// ---- middleware: counting, faults, sizes --------------------------------------

fn text_error(status: StatusCode) -> Response {
    (
        status,
        Json(json!({"errorMessages": [format!("{LEAK} {}", status.as_u16())]})),
    )
        .into_response()
}

async fn gate(State(shared): Sh, request: Request, next: Next) -> Response {
    let nth = shared.requests.fetch_add(1, Ordering::SeqCst) + 1;
    let settings = shared.settings.lock().unwrap().clone();
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, 64 * 1024 * 1024).await.unwrap_or_default();
    let route = format!(
        "{} {}",
        parts.method,
        parts
            .extensions
            .get::<MatchedPath>()
            .map(MatchedPath::as_str)
            .unwrap_or_else(|| parts.uri.path())
    );
    let body_text = String::from_utf8_lossy(&bytes).into_owned();
    let uri = parts
        .uri
        .path_and_query()
        .map(|uri| uri.as_str().to_string())
        .unwrap_or_default();
    let held = {
        let mut holds = shared.holds.lock().unwrap();
        holds
            .iter_mut()
            .find(|hold| !hold.taken && hold.route == route && (hold.matches)(&body_text, &uri))
            .map(|hold| {
                hold.taken = true;
                (hold.arrived.clone(), hold.release.clone())
            })
    };
    shared.seen.lock().unwrap().push(Seen {
        route,
        path: parts.uri.path().to_string(),
        query: parts.uri.query().unwrap_or_default().to_string(),
        body: body_text,
        authorization: parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
    });
    let settings = if let Some((arrived, release)) = held {
        arrived.add_permits(1);
        release.acquire().await.unwrap().forget();
        // What the test changed while the request waited applies to its answer.
        shared.settings.lock().unwrap().clone()
    } else {
        settings
    };
    if settings.delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(settings.delay_ms)).await;
    }
    if settings.outage {
        return text_error(StatusCode::SERVICE_UNAVAILABLE);
    }
    if settings.fetch_outage && parts.uri.path().ends_with("/issue/bulkfetch") {
        return text_error(StatusCode::SERVICE_UNAVAILABLE);
    }
    if parts.uri.path().contains("/project/") {
        if settings.project_delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(settings.project_delay_ms)).await;
        }
        if let Some(status) = settings.project_status {
            let mut response = text_error(StatusCode::from_u16(status).unwrap());
            if status == 429 {
                response
                    .headers_mut()
                    .insert("Retry-After", HeaderValue::from(3));
            }
            return response;
        }
    }
    if settings.unauthorized_after.is_some_and(|after| nth > after) {
        return text_error(StatusCode::UNAUTHORIZED);
    }
    if let Some((every, retry_after)) = settings.rate_limit_every {
        if nth % every == 0 {
            let mut response = text_error(StatusCode::TOO_MANY_REQUESTS);
            response
                .headers_mut()
                .insert("Retry-After", HeaderValue::from(retry_after));
            return response;
        }
    }
    if !settings.cloud && parts.uri.path().starts_with("/rest/api/3/") {
        return text_error(StatusCode::NOT_FOUND);
    }
    let request = Request::from_parts(parts, Body::from(bytes));
    let response = next.run(request).await;
    let (mut parts, body) = response.into_parts();
    if parts.headers.contains_key("x-mock-stream") {
        return Response::from_parts(parts, body);
    }
    let bytes = to_bytes(body, usize::MAX).await.unwrap_or_default();
    shared
        .largest_response
        .fetch_max(bytes.len(), Ordering::SeqCst);
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(bytes))
}

/// A streamed body of `size` bytes in 64 KiB chunks that counts what was sent.
fn oversize_response(shared: &Arc<Shared>, size: u64, declared: bool) -> Response {
    let shared = shared.clone();
    let stream = futures_util::stream::unfold(0u64, move |sent| {
        let shared = shared.clone();
        async move {
            if sent >= size {
                return None;
            }
            let chunk = (size - sent).min(64 * 1024);
            shared.streamed.fetch_add(chunk, Ordering::SeqCst);
            shared
                .largest_response
                .fetch_max((sent + chunk) as usize, Ordering::SeqCst);
            Some((
                Ok::<_, std::io::Error>(Bytes::from(vec![b' '; chunk as usize])),
                sent + chunk,
            ))
        }
    });
    let mut response = Response::new(Body::from_stream(stream));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
        .headers_mut()
        .insert("x-mock-stream", HeaderValue::from_static("1"));
    if declared {
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    }
    response
}

fn settings_of(shared: &Shared) -> Settings {
    shared.settings.lock().unwrap().clone()
}

fn bad_request(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"errorMessages": [format!("{LEAK}: {message}")]})),
    )
        .into_response()
}

// ---- routes -------------------------------------------------------------------

async fn project(Path(key): Path<String>) -> Response {
    if key.eq_ignore_ascii_case(PROJECT_KEY) || key == PROJECT_ID {
        Json(json!({"id": PROJECT_ID, "key": PROJECT_KEY, "name": "Example project"}))
            .into_response()
    } else {
        text_error(StatusCode::NOT_FOUND)
    }
}

async fn fields(State(shared): Sh) -> Response {
    let s = settings_of(&shared);
    if let Some(status) = s.field_status {
        return text_error(StatusCode::from_u16(status).unwrap());
    }
    let mut list = vec![json!({"id": "summary", "name": "Summary", "schema": {"type": "string"}})];
    if let Some(id) = &s.sprint_field {
        list.push(
            json!({"id": id, "name": "Sprint", "custom": true, "schema": {
            "type": "array", "items": "json",
            "custom": "com.pyxis.greenhopper.jira:gh-sprint", "customId": 10104}}),
        );
    }
    Json(Value::Array(list)).into_response()
}

async fn approximate_count(State(shared): Sh, body: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return bad_request("body");
    };
    if body["jql"] != format!("project = {PROJECT_ID}") {
        return bad_request("jql");
    }
    Json(json!({"count": shared.count})).into_response()
}

/// `project = <id> ORDER BY key DESC` as the client writes it.
fn parse_project_jql(jql: &str) -> Option<(String, bool)> {
    let rest = jql.trim().strip_prefix("project = ")?;
    let (id, order) = match rest.split_once(" ORDER BY key ") {
        Some((id, order)) => (id, Some(order.trim())),
        None => (rest, None),
    };
    // The preview writes the key in quotes; a run always uses the id.
    if id != PROJECT_ID && id != format!("\"{PROJECT_KEY}\"") {
        return None;
    }
    match order {
        None | Some("ASC") => Some((id.to_string(), false)),
        Some("DESC") => Some((id.to_string(), true)),
        _ => None,
    }
}

struct SearchParams {
    jql: String,
    fields: Option<Vec<String>>,
    max_results: Option<u64>,
    token: Option<String>,
    start_at: Option<u64>,
}

fn params_from_json(body: &[u8]) -> Option<SearchParams> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let fields = body.get("fields").and_then(|f| match f {
        Value::Array(list) => Some(
            list.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
        ),
        Value::String(text) => Some(text.split(',').map(|s| s.trim().to_string()).collect()),
        _ => None,
    });
    Some(SearchParams {
        jql: body.get("jql")?.as_str()?.to_string(),
        fields,
        max_results: body.get("maxResults").and_then(Value::as_u64),
        token: body
            .get("nextPageToken")
            .and_then(Value::as_str)
            .map(str::to_string),
        start_at: body.get("startAt").and_then(Value::as_u64),
    })
}

fn params_from_query(query: &HashMap<String, String>) -> Option<SearchParams> {
    Some(SearchParams {
        jql: query.get("jql")?.clone(),
        fields: query
            .get("fields")
            .map(|f| f.split(',').map(|s| s.trim().to_string()).collect()),
        max_results: query.get("maxResults").and_then(|v| v.parse().ok()),
        token: query.get("nextPageToken").cloned(),
        start_at: query.get("startAt").and_then(|v| v.parse().ok()),
    })
}

async fn cloud_search_post(State(shared): Sh, body: Bytes) -> Response {
    match params_from_json(&body) {
        Some(params) => cloud_search(&shared, params),
        None => bad_request("body"),
    }
}

async fn cloud_search_get(
    State(shared): Sh,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    match params_from_query(&query) {
        Some(params) => cloud_search(&shared, params),
        None => bad_request("query"),
    }
}

fn cloud_search(shared: &Arc<Shared>, params: SearchParams) -> Response {
    let s = settings_of(shared);
    if s.search_400 {
        return bad_request("search");
    }
    if let Some(size) = s.oversize_bytes {
        return oversize_response(shared, size, s.oversize_declared);
    }
    let Some((_, descending)) = parse_project_jql(&params.jql) else {
        return bad_request("jql");
    };
    // Without `fields` a search returns ids only.
    let wanted = Wanted::from_list(params.fields.or_else(|| Some(vec!["id".to_string()])));
    let real_cap = if wanted.only_ids() { 5_000 } else { 100 };
    let size = params
        .max_results
        .unwrap_or(50)
        .clamp(1, real_cap)
        .min(s.cloud_page_cap);
    let offset = match params.token.as_deref() {
        None => 0,
        Some(_) if s.expire_page_tokens => return bad_request("page token expired"),
        Some(token) => match token
            .strip_prefix("tok:")
            .or_else(|| token.strip_prefix("after-empty:"))
            .and_then(|v| v.parse::<u64>().ok())
        {
            Some(offset) => offset,
            None => return bad_request("page token"),
        },
    };
    let after_empty = params
        .token
        .as_deref()
        .is_some_and(|token| token.starts_with("after-empty:"));
    if s.empty_page_at == Some(offset) && !after_empty {
        return Json(json!({
            "issues": [], "isLast": false, "nextPageToken": format!("after-empty:{offset}"),
        }))
        .into_response();
    }
    let end = (offset + size).min(shared.count);
    let issues: Vec<Value> = (offset..end)
        .map(|i| if descending { shared.count - i } else { i + 1 })
        .map(|n| issue_json(&s, n, &wanted, false))
        .collect();
    let mut body = json!({"issues": issues, "isLast": end >= shared.count});
    if end < shared.count || s.token_on_last_page {
        body["nextPageToken"] = json!(format!("tok:{end}"));
    }
    Json(body).into_response()
}

async fn bulk_fetch(State(shared): Sh, headers: HeaderMap, body: Bytes) -> Response {
    let s = settings_for(&shared, &headers);
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return bad_request("body");
    };
    if let Some(size) = s.oversize_bytes {
        return oversize_response(&shared, size, s.oversize_declared);
    }
    let Some(ids) = body["issueIdsOrKeys"].as_array() else {
        return bad_request("issueIdsOrKeys");
    };
    let fields = body.get("fields").and_then(Value::as_array).map(|list| {
        list.iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect::<Vec<_>>()
    });
    let wanted = Wanted::from_list(fields);
    let limit = if wanted.multi_value() { 100 } else { 1_000 };
    if ids.is_empty() || ids.len() > limit {
        return bad_request("number of issues");
    }
    let mut numbers = BTreeSet::new();
    for id in ids {
        let Some(n) = id.as_str().and_then(issue_number_of_id) else {
            return bad_request("issue id");
        };
        numbers.insert(n);
    }
    if numbers.iter().any(|n| s.fail_ids.contains(n))
        || (s.description_outage && wanted.has("description"))
    {
        return text_error(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut issues = Vec::new();
    let mut errors = Vec::new();
    numbers.extend(s.bulk_extra.iter().copied());
    for n in numbers {
        if !exists(&s, shared.count, n) {
            continue;
        }
        if s.retriable.contains(&n) || (ids.len() > 1 && s.retriable_in_batches.contains(&n)) {
            errors.push(json!({"id": issue_id(n), "errorMessage": format!("{LEAK} try later")}));
        } else {
            issues.push(issue_json(&s, n, &wanted, true));
            if s.bulk_duplicates {
                issues.push(issue_json(&s, n, &wanted, true));
            }
        }
    }
    Json(json!({"issues": issues, "issueErrors": errors})).into_response()
}

async fn comments(
    State(shared): Sh,
    Path(key): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let s = settings_for(&shared, &headers);
    // By key, or by Jira's numeric id.
    let n = key
        .strip_prefix("KEY-")
        .or_else(|| key.strip_prefix("OTHER-"))
        .and_then(|n| n.parse::<u64>().ok())
        .or_else(|| issue_number_of_id(&key));
    let Some(n) = n.filter(|n| exists(&s, shared.count, *n)) else {
        return text_error(StatusCode::NOT_FOUND);
    };
    let start = query
        .get("startAt")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if s.comment_failures.contains(&n) {
        return text_error(StatusCode::SERVICE_UNAVAILABLE);
    }
    let fault = shared
        .settings
        .lock()
        .unwrap()
        .comment_page_faults
        .remove(&(n, start));
    if let Some((status, retry_after)) = fault {
        let mut response = text_error(StatusCode::from_u16(status).unwrap());
        if let Some(seconds) = retry_after {
            response
                .headers_mut()
                .insert("Retry-After", HeaderValue::from(seconds));
        }
        return response;
    }
    let size = query
        .get("maxResults")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(50)
        .min(100);
    let comments = visible_comments(&s, n);
    let total = comments.len() as u64;
    let list: Vec<Value> = comments
        .iter()
        .skip(start as usize)
        .take(size as usize)
        .map(|c| comment_json(&s, n, *c, true))
        .collect();
    Json(json!({"startAt": start, "maxResults": size, "total": total, "comments": list}))
        .into_response()
}

/// `GET /rest/api/2/issue/{id}`: 200 for an issue that exists, 404 otherwise.
async fn server_issue(State(shared): Sh, Path(id): Path<String>) -> Response {
    let s = settings_of(&shared);
    match issue_number_of_id(&id).filter(|n| exists(&s, shared.count, *n)) {
        Some(n) => {
            Json(json!({"id": issue_id(n), "key": format!("{PROJECT_KEY}-{n}")})).into_response()
        }
        None => text_error(StatusCode::NOT_FOUND),
    }
}

/// `GET /rest/api/3/issue/{key}`: the key and the attachments of an issue that exists. 404
/// otherwise, and for a key that is not the issue's own. The key of the answer is the one the
/// issue has now. By Jira's numeric id: the project the issue is in now, or the same list when
/// `fields=attachment` asks for it.
async fn cloud_issue(
    State(shared): Sh,
    Path(key): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let s = settings_of(&shared);
    let by_id = issue_number_of_id(&key);
    if let Some(n) = by_id {
        if query.get("fields").map(String::as_str) != Some("attachment") {
            if s.issue_outage {
                return text_error(StatusCode::SERVICE_UNAVAILABLE);
            }
            if !exists(&s, shared.count, n) {
                return text_error(StatusCode::NOT_FOUND);
            }
            let wanted = Wanted::from_list(Some(vec!["project".into()]));
            return Json(issue_json(&s, n, &wanted, false)).into_response();
        }
    }
    if let Some(status) = s.list_status {
        let mut response = text_error(StatusCode::from_u16(status).unwrap());
        if status == 429 {
            response
                .headers_mut()
                .insert("Retry-After", HeaderValue::from(3));
        }
        return response;
    }
    let n = by_id
        .or_else(|| key.strip_prefix("KEY-").and_then(|n| n.parse::<u64>().ok()))
        .filter(|n| exists(&s, shared.count, *n));
    match n {
        Some(n) => {
            let wanted = Wanted::from_list(Some(vec!["id".into()]));
            let mut fields = serde_json::Map::new();
            if !s.omit_attachments {
                let files: Vec<Value> = files_of(&s, n).iter().map(file_json).collect();
                fields.insert("attachment".into(), Value::Array(files));
            }
            Json(json!({
                "id": issue_id(n), "key": issue_json(&s, n, &wanted, false)["key"],
                "fields": fields,
            }))
            .into_response()
        }
        None => text_error(StatusCode::NOT_FOUND),
    }
}

async fn attachment(State(shared): Sh, Path(id): Path<String>, headers: HeaderMap) -> Response {
    let s = settings_for(&shared, &headers);
    let Ok(id) = id.parse::<u64>() else {
        return text_error(StatusCode::NOT_FOUND);
    };
    if s.as_outsider && s.role_files.contains(&id) {
        return text_error(StatusCode::FORBIDDEN);
    }
    if let Some((status, retry_after)) = s.file_status.get(&id).copied() {
        let mut response = text_error(StatusCode::from_u16(status).unwrap());
        if status == 429 {
            response
                .headers_mut()
                .insert("Retry-After", HeaderValue::from(retry_after.unwrap_or(3)));
        }
        return response;
    }
    match file_by_id(&s, shared.count, id) {
        Some(file) => {
            let mut response = (StatusCode::OK, file.bytes.clone()).into_response();
            if let Some(kind) = file
                .served_type
                .as_deref()
                .and_then(|kind| HeaderValue::from_str(kind).ok())
            {
                response.headers_mut().insert(header::CONTENT_TYPE, kind);
            }
            response
        }
        None => text_error(StatusCode::NOT_FOUND),
    }
}

async fn server_search_post(State(shared): Sh, body: Bytes) -> Response {
    match params_from_json(&body) {
        Some(params) => server_search(&shared, params),
        None => bad_request("body"),
    }
}

async fn server_search_get(
    State(shared): Sh,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    match params_from_query(&query) {
        Some(params) => server_search(&shared, params),
        None => bad_request("query"),
    }
}

fn server_search(shared: &Arc<Shared>, params: SearchParams) -> Response {
    let s = settings_of(shared);
    if s.search_400 {
        return bad_request("search");
    }
    if let Some(size) = s.oversize_bytes {
        return oversize_response(shared, size, s.oversize_declared);
    }
    let wanted = Wanted::from_list(params.fields);
    let page = params.max_results.unwrap_or(50).clamp(1, s.server_page_cap);
    let start = params.start_at.unwrap_or(0);
    let jql = params.jql.trim();
    if s.id_search_400 && jql.starts_with("id in (") {
        return bad_request("search");
    }
    let numbers: Vec<u64> = if let Some(list) = jql
        .strip_prefix("id in (")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let mut numbers = Vec::new();
        for id in list.split(',') {
            let Some(n) = issue_number_of_id(id.trim()) else {
                return bad_request("id");
            };
            numbers.push(n);
        }
        if numbers.iter().any(|n| s.fail_ids.contains(n)) {
            return text_error(StatusCode::SERVICE_UNAVAILABLE);
        }
        if s.server_400_on_missing && numbers.iter().any(|n| !exists(&s, shared.count, *n)) {
            return bad_request("an issue does not exist");
        }
        numbers.sort_unstable();
        numbers.retain(|n| exists(&s, shared.count, *n));
        numbers
    } else if let Some((_, descending)) = parse_project_jql(jql) {
        let all: Vec<u64> = (1..=shared.count).collect();
        if descending {
            all.into_iter().rev().collect()
        } else {
            all
        }
    } else {
        return bad_request("jql");
    };
    let total = numbers.len() as u64;
    let end = (start + page).min(total);
    let issues: Vec<Value> = numbers
        .get(start.min(total) as usize..end as usize)
        .unwrap_or_default()
        .iter()
        .map(|n| issue_json(&s, *n, &wanted, false))
        .collect();
    Json(json!({"startAt": start, "maxResults": page, "total": total, "issues": issues}))
        .into_response()
}
