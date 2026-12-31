//! A stand-in for GitHub's API on this machine. It records what it is asked, answers from the
//! repositories that it holds, and can be told to give one other answer.

use std::{
    collections::{hash_map::DefaultHasher, VecDeque},
    hash::{Hash, Hasher},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    Json, Router,
};
use serde_json::{json, Value};

/// The token that the fake accepts.
pub const TOKEN: &str = "github_pat_test_0123456789";

/// A repository of the fake. Pull requests and branches are nodes as GraphQL gives them; the
/// fake sorts them as GitHub does. Their times are in UTC and end in `Z`.
#[derive(Clone)]
pub struct Repository {
    pub id: i64,
    pub full_name: String,
    pub url: String,
    pub private: bool,
    pub default_branch: String,
    pub pushed_at: Option<String>,
    pub pull_requests: Vec<Value>,
    pub branches: Vec<Value>,
    /// Runs of Actions as GitHub's REST gives them.
    pub runs: Vec<Value>,
    /// Whether the token may read Actions.
    pub actions: bool,
}

impl Repository {
    pub fn new(id: i64, full_name: &str) -> Self {
        Self {
            id,
            full_name: full_name.into(),
            url: format!("https://github.com/{full_name}"),
            private: true,
            default_branch: "main".into(),
            pushed_at: Some("2026-12-01T10:00:00Z".into()),
            pull_requests: Vec::new(),
            branches: Vec::new(),
            runs: Vec::new(),
            actions: true,
        }
    }

    pub fn node_id(&self) -> String {
        format!("R_{}", self.id)
    }
}

/// One request that the fake got.
#[derive(Clone)]
pub struct Asked {
    pub method: Method,
    pub path: String,
    pub query: String,
    pub headers: HeaderMap,
    pub body: Value,
}

/// The queries of the client.
#[derive(Clone, Copy, PartialEq)]
pub enum Query {
    Overview,
    PullRequests,
    Branches,
}

impl Query {
    fn of(body: &Value) -> Option<Self> {
        let query = body["query"].as_str()?;
        Some(if query.contains("pullRequests(") {
            Self::PullRequests
        } else if query.contains("committedDate") {
            Self::Branches
        } else {
            Self::Overview
        })
    }
}

/// An answer in place of the usual one, to the next request or to the next one that fits.
#[derive(Clone)]
pub struct Answer {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: AnswerBody,
    delay: Duration,
    node: Option<String>,
    path: Option<&'static str>,
    query: Option<Query>,
}

#[derive(Clone)]
enum AnswerBody {
    /// What the fake answers anyway.
    Usual,
    Text(String),
    /// This many bytes, sent in parts without a content length.
    Stream(usize),
}

impl Answer {
    pub fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: AnswerBody::Text(String::new()),
            delay: Duration::ZERO,
            node: None,
            path: None,
            query: None,
        }
    }

    /// The answer that the fake gives anyway, for one that is to be late.
    pub fn usual() -> Self {
        let mut answer = Self::status(200);
        answer.body = AnswerBody::Usual;
        answer
    }

    /// Only for a query about this node.
    pub fn for_node(mut self, node: &str) -> Self {
        self.node = Some(node.into());
        self
    }

    /// Only for a request of this path.
    pub fn for_path(mut self, path: &'static str) -> Self {
        self.path = Some(path);
        self
    }

    pub fn for_query(mut self, query: Query) -> Self {
        self.query = Some(query);
        self
    }

    fn fits(&self, asked: &Asked) -> bool {
        self.node
            .as_deref()
            .is_none_or(|node| asked.body["variables"]["id"] == node)
            && self.path.is_none_or(|path| asked.path == path)
            && self
                .query
                .is_none_or(|query| Query::of(&asked.body) == Some(query))
    }

    pub fn json(body: Value) -> Self {
        Self::status(200).body(body.to_string())
    }

    /// GraphQL's way to report an error: status 200, with what it could still read.
    pub fn graphql_error(kind: &str, path: &[&str], data: Value) -> Self {
        Self::json(json!({
            "data": data,
            "errors": [{"type": kind, "path": path, "message": "an error of GitHub"}],
        }))
    }

    pub fn header(mut self, name: &'static str, value: impl ToString) -> Self {
        self.headers.push((name, value.to_string()));
        self
    }

    pub fn body(mut self, body: impl Into<String>) -> Self {
        self.body = AnswerBody::Text(body.into());
        self
    }

    pub fn stream(mut self, bytes: usize) -> Self {
        self.body = AnswerBody::Stream(bytes);
        self
    }

    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

struct Held {
    repositories: Vec<Repository>,
    /// Tokens that are accepted besides `TOKEN`.
    tokens: Vec<String>,
    /// Limit, remaining and reset, as the headers of the usual answers say.
    limits: (i64, i64, i64),
    /// Those of REST, when they are not the same.
    core_limits: Option<(i64, i64, i64)>,
    asked: Vec<Asked>,
    next: VecDeque<Answer>,
}

#[derive(Clone)]
pub struct FakeGitHub {
    pub url: String,
    held: Arc<Mutex<Held>>,
}

impl FakeGitHub {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let reset = chrono::Utc::now().timestamp() + 3600;
        let held = Arc::new(Mutex::new(Held {
            repositories: Vec::new(),
            tokens: Vec::new(),
            limits: (5000, 4999, reset),
            core_limits: None,
            asked: Vec::new(),
            next: VecDeque::new(),
        }));
        let app = Router::new().fallback(answer).with_state(held.clone());
        // Ends with the runtime of the test.
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, held }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap()
    }

    /// Accepts another token as well.
    pub fn accept(&self, token: &str) {
        self.held().tokens.push(token.into());
    }

    pub fn add(&self, repository: Repository) {
        self.held().repositories.push(repository);
    }

    pub fn change(&self, id: i64, change: impl FnOnce(&mut Repository)) {
        let mut held = self.held();
        let repository = held.repositories.iter_mut().find(|held| held.id == id);
        change(repository.expect("the fake holds the repository"));
    }

    pub fn remove(&self, id: i64) {
        self.held().repositories.retain(|held| held.id != id);
    }

    /// The limits of REST alone, which GitHub counts apart from those of GraphQL.
    pub fn set_core_limits(&self, limit: i64, remaining: i64, reset: i64) {
        self.held().core_limits = Some((limit, remaining, reset));
    }

    pub fn set_limits(&self, limit: i64, remaining: i64, reset: i64) {
        self.held().limits = (limit, remaining, reset);
    }

    /// The answer to the next request that it fits and that has none yet.
    pub fn answer_next(&self, answer: Answer) {
        self.held().next.push_back(answer);
    }

    pub fn asked(&self) -> Vec<Asked> {
        self.held().asked.clone()
    }
}

async fn answer(State(held): State<Arc<Mutex<Held>>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 1024 * 1024).await.unwrap();
    let asked = Asked {
        method: parts.method,
        path: parts.uri.path().into(),
        query: parts.uri.query().unwrap_or_default().into(),
        headers: parts.headers,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    };
    let next = {
        let mut held = held.lock().unwrap();
        held.asked.push(asked.clone());
        let fitting = held.next.iter().position(|answer| answer.fits(&asked));
        fitting.and_then(|index| held.next.remove(index))
    };
    if let Some(next) = next {
        tokio::time::sleep(next.delay).await;
        if !matches!(next.body, AnswerBody::Usual) {
            return scripted(next);
        }
    }
    let held = held.lock().unwrap();
    let mut response = usual(&held, &asked);
    let graphql = asked.path == "/graphql";
    let (limit, remaining, reset) = held.core_limits.filter(|_| !graphql).unwrap_or(held.limits);
    response.headers_mut().insert(
        "x-ratelimit-resource",
        if graphql { "graphql" } else { "core" }.parse().unwrap(),
    );
    for (name, value) in [
        ("x-ratelimit-limit", limit),
        ("x-ratelimit-remaining", remaining),
        ("x-ratelimit-reset", reset),
    ] {
        response.headers_mut().insert(name, value.into());
    }
    response
}

fn usual(held: &Held, asked: &Asked) -> Response {
    let accepted = asked
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|token| token == TOKEN || held.tokens.iter().any(|held| held == token));
    if !accepted {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match (asked.method.as_str(), asked.path.as_str()) {
        ("GET", "/user") => Json(json!({"login": "jane-doe"})).into_response(),
        ("GET", "/user/repos") => repositories(held, &asked.query),
        ("POST", "/graphql") => Json(graphql(held, &asked.body)).into_response(),
        ("GET", path) => actions(held, path, asked),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// `GET /repos/{full_name}/actions/runs`, newest first, and `.../runs/{id}`. As at GitHub, a
/// search with `created` gives no more than 1,000 results.
fn actions(held: &Held, path: &str, asked: &Asked) -> Response {
    let found = path.strip_prefix("/repos/").and_then(|rest| {
        let (name, rest) = rest.split_once("/actions/runs")?;
        let repository = held
            .repositories
            .iter()
            .find(|held| held.full_name == name)?;
        Some((repository, rest.strip_prefix('/')))
    });
    let Some((repository, id)) = found else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !repository.actions {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(id) = id {
        let run = repository
            .runs
            .iter()
            .find(|run| run["id"] == id.parse::<i64>().unwrap_or_default());
        return run.map_or_else(
            || StatusCode::NOT_FOUND.into_response(),
            |run| Json(run.clone()).into_response(),
        );
    }
    let size = parameter(&asked.query, "per_page").map_or(30, |size| size.parse().unwrap());
    let page: usize = parameter(&asked.query, "page").map_or(1, |page| page.parse().unwrap());
    let mut runs: Vec<&Value> = repository.runs.iter().collect();
    let created = |run: &Value| run["created_at"].as_str().unwrap_or_default().to_owned();
    runs.sort_by_key(|run| std::cmp::Reverse((created(run), run["id"].as_i64())));
    if let Some(range) = parameter(&asked.query, "created") {
        let (from, until) = if let Some(until) = range.strip_prefix("<=") {
            (None, Some(until))
        } else if let Some(from) = range.strip_prefix(">=") {
            (Some(from), None)
        } else {
            let (from, until) = range.split_once("..").unwrap();
            (Some(from), Some(until))
        };
        runs.retain(|run| {
            let at = created(run);
            from.is_none_or(|from| at.as_str() >= from)
                && until.is_none_or(|until| at.as_str() <= until)
        });
        runs.truncate(1000);
    }
    let total = runs.len();
    let more = page * size < total;
    let runs: Vec<&Value> = runs
        .into_iter()
        .skip((page - 1) * size)
        .take(size)
        .collect();
    let body = json!({"total_count": total, "workflow_runs": runs}).to_string();
    let mut hasher = DefaultHasher::new();
    body.hash(&mut hasher);
    let etag = format!("W/\"{:x}\"", hasher.finish());
    let known = asked
        .headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|known| known == etag.as_str());
    let mut response = if known {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(header::CONTENT_TYPE, "application/json")], body).into_response()
    };
    response
        .headers_mut()
        .insert(header::ETAG, etag.parse().unwrap());
    if more {
        let next = format!(
            "<https://api.github.com{path}?page={}>; rel=\"next\"",
            page + 1
        );
        response
            .headers_mut()
            .insert(header::LINK, next.parse().unwrap());
    }
    response
}

/// The value of a parameter of the query string, with its escapes resolved.
pub fn parameter(query: &str, name: &str) -> Option<String> {
    let value = query
        .split('&')
        .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))?;
    Some(
        value
            .replace("%3C", "<")
            .replace("%3D", "=")
            .replace("%3E", ">")
            .replace("%3A", ":"),
    )
}

fn scripted(answer: Answer) -> Response {
    let body = match answer.body {
        AnswerBody::Usual => unreachable!("answered like any other request"),
        AnswerBody::Text(text) => Body::from(text),
        AnswerBody::Stream(bytes) => {
            let part = Bytes::from(vec![b' '; 64 * 1024]);
            let parts =
                (0..bytes.div_ceil(part.len())).map(move |_| Ok::<_, std::io::Error>(part.clone()));
            Body::from_stream(futures_util::stream::iter(parts))
        }
    };
    let mut response = Response::builder().status(answer.status);
    for (name, value) in answer.headers {
        response = response.header(name, value);
    }
    response.body(body).unwrap()
}

fn repositories(held: &Held, query: &str) -> Response {
    let number = |name: &str| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
            .and_then(|value| value.parse::<usize>().ok())
    };
    let size = number("per_page").unwrap_or(30);
    let page = number("page").unwrap_or(1);
    let listed: Vec<Value> = held
        .repositories
        .iter()
        .skip((page - 1) * size)
        .take(size)
        .map(|repository| {
            json!({
                "id": repository.id,
                "node_id": repository.node_id(),
                "full_name": repository.full_name,
                "private": repository.private,
                "default_branch": repository.default_branch,
                "html_url": repository.url,
            })
        })
        .collect();
    let mut response = Json(listed).into_response();
    if page * size < held.repositories.len() {
        let next = format!(
            "<https://api.github.com/user/repos?page={}>; rel=\"next\"",
            page + 1
        );
        response
            .headers_mut()
            .insert(header::LINK, next.parse().unwrap());
    }
    response
}

fn connection(nodes: &[Value], total: usize, more: bool, cursor: Option<String>) -> Value {
    json!({
        "totalCount": total,
        "pageInfo": {"hasNextPage": more, "endCursor": cursor},
        "nodes": nodes,
    })
}

/// Newest change first. As at GitHub, the cursor names the last pull request of its page by
/// time and number, so that a change of the list shifts nothing.
fn pull_request_page(repository: &Repository, variables: &Value) -> Value {
    let key = |node: &Value| {
        let updated = node["updatedAt"].as_str().unwrap_or_default().to_owned();
        (updated, node["number"].as_i64().unwrap_or_default())
    };
    let mut nodes = repository.pull_requests.clone();
    nodes.sort_by_key(|node| std::cmp::Reverse(key(node)));
    let total = nodes.len();
    if let Some(after) = variables["after"].as_str() {
        let (updated, number) = after.split_once('|').unwrap();
        let after = (updated.to_owned(), number.parse().unwrap());
        nodes.retain(|node| key(node) < after);
    }
    let size = variables["first"].as_u64().unwrap() as usize;
    let more = nodes.len() > size;
    nodes.truncate(size);
    let cursor = nodes
        .last()
        .map(key)
        .map(|(at, number)| format!("{at}|{number}"));
    connection(&nodes, total, more, cursor)
}

/// By name. As at GitHub, the cursor is a position, so that a branch that is deleted between
/// two pages shifts the later ones.
fn branch_page(repository: &Repository, variables: &Value) -> Value {
    let mut nodes = repository.branches.clone();
    nodes.sort_by_key(|node| node["name"].as_str().unwrap_or_default().to_owned());
    let start: usize = variables["after"]
        .as_str()
        .map_or(0, |after| after.parse().unwrap());
    let size = variables["first"].as_u64().unwrap() as usize;
    let end = nodes.len().min(start + size);
    let page = nodes.get(start..end).unwrap_or_default();
    connection(page, nodes.len(), end < nodes.len(), Some(end.to_string()))
}

fn graphql(held: &Held, body: &Value) -> Value {
    let query = body["query"].as_str().unwrap();
    assert!(query.trim_start().starts_with("query"), "only queries");
    let variables = &body["variables"];
    let Some(repository) = held
        .repositories
        .iter()
        .find(|repository| variables["id"] == repository.node_id().as_str())
    else {
        return json!({
            "data": {"node": null},
            "errors": [{"type": "NOT_FOUND", "path": ["node"], "message": "no such node"}],
        });
    };
    let node = match Query::of(body).unwrap() {
        Query::PullRequests => json!({"pullRequests": pull_request_page(repository, variables)}),
        Query::Branches => json!({"refs": branch_page(repository, variables)}),
        Query::Overview => {
            let default_branch = (!repository.branches.is_empty())
                .then(|| json!({"name": repository.default_branch}));
            json!({
                "nameWithOwner": repository.full_name,
                "url": repository.url,
                "isPrivate": repository.private,
                "pushedAt": repository.pushed_at,
                "defaultBranchRef": default_branch,
                "refs": {"totalCount": repository.branches.len()},
            })
        }
    };
    json!({"data": {"node": node}})
}
