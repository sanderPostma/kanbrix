//! Reads from GitHub's API with an access token: `GET /user`, `GET /user/repos`, the runs of
//! Actions of a repository and queries of GraphQL, never anything that changes something.
//!
//! No `Failure` holds text of an answer, so that it can be stored, logged and shown.

use std::{
    collections::HashSet,
    fmt,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, PoisonError,
    },
    time::Duration,
};

use chrono::{DateTime, NaiveDateTime, SecondsFormat, TimeDelta, Utc};
use reqwest::{
    header::{HeaderMap, HeaderValue},
    Method, RequestBuilder, StatusCode,
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};

const CONNECT_TIME: Duration = Duration::from_secs(10);
const REQUEST_TIME: Duration = Duration::from_secs(30);

/// A longer answer is not read to its end.
const MAX_ANSWER_BYTES: usize = 20 * 1024 * 1024;

const MAX_REPOSITORIES: usize = 10_000;
const REPOSITORIES_PER_PAGE: usize = 100;
/// The most pages of the list of repositories.
pub const MAX_REPOSITORY_PAGES: usize = MAX_REPOSITORIES / REPOSITORIES_PER_PAGE;
const BRANCHES_PER_PAGE: u8 = 100;
/// The length of the columns for the id of a commit.
const MAX_COMMIT_CHARS: usize = 64;

/// How long to wait after a limit when GitHub names no time, and the longest wait it can ask
/// for.
const DEFAULT_WAIT: TimeDelta = TimeDelta::minutes(1);
const MAX_WAIT_SECONDS: i64 = 24 * 60 * 60;

/// What the overview can do without: the fields that need the permission for contents, so
/// that the pull requests of a repository can be read without it.
const OPTIONAL_OF_OVERVIEW: &[&str] = &["refs", "defaultBranchRef"];

/// The fields of a pull request or a branch that GitHub can leave empty. An error below one of
/// them, such as for a team that the token may not see, is not one of the list.
const OPTIONAL_OF_ITEMS: &[&str] = &[
    "mergeCommit",
    "author",
    "user",
    "latestReviews",
    "latestOpinionatedReviews",
    "reviewRequests",
    "requestedReviewer",
    "headRepository",
];

/// Errors of GraphQL that a smaller page may avoid. One without a type is such an error too.
const TOO_HEAVY: [&str; 2] = ["RESOURCE_LIMITS_EXCEEDED", "MAX_NODE_LIMIT_EXCEEDED"];

const OVERVIEW_QUERY: &str = r#"query($id: ID!) {
  node(id: $id) { ... on Repository {
    nameWithOwner url isPrivate pushedAt
    defaultBranchRef { name }
    refs(refPrefix: "refs/heads/", first: 1) { totalCount }
  } }
}"#;

const PULL_REQUESTS_QUERY: &str = r#"query($id: ID!, $first: Int!, $after: String) {
  node(id: $id) { ... on Repository {
    pullRequests(first: $first, after: $after, orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number title body state isDraft headRefName baseRefName headRefOid
        headRepository { databaseId }
        mergeCommit { oid }
        author { __typename login }
        createdAt updatedAt mergedAt
        latestReviews(first: 50) { nodes { author { __typename login } state submittedAt } }
        latestOpinionatedReviews(first: 50) { nodes { author { __typename login } state submittedAt } }
        reviewRequests(first: 50) {
          nodes { requestedReviewer { __typename ... on User { login } ... on Bot { login } } }
        }
      }
    }
  } }
}"#;

const BRANCHES_QUERY: &str = r#"query($id: ID!, $first: Int!, $after: String) {
  node(id: $id) { ... on Repository {
    refs(refPrefix: "refs/heads/", first: $first, after: $after) {
      totalCount
      pageInfo { hasNextPage endCursor }
      nodes {
        name
        target { oid ... on Commit { message committedDate author { name user { login } } } }
      }
    }
  } }
}"#;

/// The HTTP client to give to `Client::new`. It follows no redirect, so that the token and
/// the requests stay with the address they are sent to.
pub fn http_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIME)
        .timeout(REQUEST_TIME)
        .build()
}

/// One connection's way to GitHub.
pub struct Client {
    http: reqwest::Client,
    base: String,
    token: String,
    limits: Mutex<Limits>,
    /// The last answer was one of REST, which has a limit apart from GraphQL's.
    of_rest: AtomicBool,
    /// The last answer was one of REST that said that nothing is left, without a time to
    /// retry after: the hourly limit, not a secondary one.
    rest_used_up: AtomicBool,
}

impl fmt::Debug for Client {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Client")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

/// What GitHub says about the requests that are left in its current window.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Limits {
    pub remaining: Option<i64>,
    pub limit: Option<i64>,
    pub resets_at: Option<DateTime<Utc>>,
}

/// Whose token it is.
#[derive(Debug)]
pub struct Account {
    pub login: String,
    /// `None` when GitHub does not tell it.
    pub token_expires_at: Option<DateTime<Utc>>,
}

/// A repository that the token reads.
#[derive(Debug)]
pub struct Listed {
    pub id: i64,
    pub node_id: String,
    pub full_name: String,
    pub private: bool,
    pub default_branch: String,
    /// Empty when it is not at github.com.
    pub url: String,
}

/// A repository as it is now.
#[derive(Debug)]
pub struct Overview {
    pub full_name: String,
    /// Empty when it is not at github.com.
    pub url: String,
    pub private: bool,
    /// `None` without a branch, or without the permission to read it.
    pub default_branch: Option<String>,
    pub pushed_at: Option<DateTime<Utc>>,
    /// `None` without the permission to read them.
    pub branches: Option<i64>,
}

/// An answer to a question that may name the ETag of an earlier one.
#[derive(Debug)]
pub enum Answer<T> {
    /// Nothing has changed since the answer with that ETag.
    Unchanged,
    Changed {
        value: T,
        /// How many items of the answer could not be read.
        skipped: usize,
        etag: Option<String>,
        /// Whether there is a next page.
        more: bool,
    },
}

/// A run of GitHub Actions.
#[derive(Debug, Clone, PartialEq)]
pub struct RunAnswer {
    pub id: i64,
    pub workflow_id: i64,
    /// The name of the workflow.
    pub workflow: String,
    pub title: Option<String>,
    pub number: i64,
    pub attempt: i32,
    pub event: String,
    pub branch: Option<String>,
    /// GitHub's id of the repository that has the branch.
    pub head_repository: Option<i64>,
    /// GitHub's id of the repository that the run is of.
    pub repository: Option<i64>,
    pub commit: String,
    /// `queued`, `running`, `success`, `failure`, `cancelled`, `skipped`, `neutral` or
    /// `action_required`.
    pub state: &'static str,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

/// Which runs to ask for.
#[derive(Debug, Clone, Copy)]
pub struct RunFilter {
    /// Counted from 1.
    pub page: usize,
    /// The earliest and the latest time at which they were made.
    pub from: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
}

impl Default for RunFilter {
    fn default() -> Self {
        Self {
            page: 1,
            from: None,
            until: None,
        }
    }
}

#[derive(Debug)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// The cursor of the next page, if there is one.
    pub next: Option<String>,
    /// How long the whole list is now, for branches. Their cursor is a position, so a change
    /// of the list between two pages can leave some out. A different total on a later page
    /// proves that; an equal one does not prove that nothing was left out.
    pub total: Option<i64>,
    /// How many items of the page could not be read.
    pub skipped: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum PullRequestStatus {
    Open,
    Closed,
    Merged,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

#[derive(Debug, PartialEq)]
pub struct Review {
    pub author: String,
    pub state: ReviewState,
    pub submitted_at: DateTime<Utc>,
}

#[derive(Debug)]
pub struct PullRequestAnswer {
    pub number: i64,
    pub title: String,
    pub body: String,
    pub status: PullRequestStatus,
    pub draft: bool,
    pub head_branch: String,
    pub base_branch: String,
    pub head_commit: String,
    /// `None` when the repository of the source branch is gone.
    pub head_repository: Option<i64>,
    pub merge_commit: Option<String>,
    /// `None` when the user is gone.
    pub author: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub merged_at: Option<DateTime<Utc>>,
    /// The latest review and the latest decision of each person, the older first.
    pub reviews: Vec<Review>,
    /// The users and bots who are asked for a review; teams are left out. `None` when GitHub
    /// does not tell them.
    pub requested: Option<Vec<String>>,
}

#[derive(Debug)]
pub struct BranchAnswer {
    pub name: String,
    pub commit: String,
    /// The first line of the commit's message; empty when GitHub does not tell it.
    pub headline: String,
    /// `None` when GitHub does not tell it in a form that can be read.
    pub committed_at: Option<DateTime<Utc>>,
    /// The login, else the name in the commit.
    pub author: Option<String>,
}

/// One of the permissions of a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    PullRequests,
    Contents,
    Actions,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Failure {
    #[error("GitHub refused the token")]
    Refused,
    #[error("GitHub asks to wait")]
    Limited { until: DateTime<Utc> },
    #[error("the token lacks a permission")]
    Denied(Part),
    #[error("GitHub does not show the repository")]
    Gone,
    /// Told for the runs of Actions: GitHub redirects, as for a repository that was renamed.
    #[error("GitHub has moved the repository")]
    Moved,
    #[error("GitHub does not answer")]
    Unavailable,
    #[error("GitHub's answer cannot be read")]
    Invalid,
}

impl Client {
    pub fn new(http: reqwest::Client, base: &str, token: String) -> Client {
        Client {
            http,
            base: base.trim_end_matches('/').into(),
            token,
            limits: Mutex::default(),
            of_rest: AtomicBool::new(false),
            rest_used_up: AtomicBool::new(false),
        }
    }

    /// The limits that the last answer named.
    pub fn limits(&self) -> Limits {
        *self.limits.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether those are the limits of REST, which GitHub counts apart from GraphQL's.
    pub fn limits_are_of_rest(&self) -> bool {
        self.of_rest.load(Ordering::Relaxed)
    }

    /// Whether the last answer says that the hourly limit of REST is used up.
    pub fn rest_used_up(&self) -> bool {
        self.rest_used_up.load(Ordering::Relaxed)
    }

    pub async fn account(&self) -> Result<Account, Failure> {
        #[derive(Deserialize)]
        struct User {
            login: String,
        }

        let answer = self.send(self.rest("/user")?).await?;
        let token_expires_at = answer
            .headers
            .get("github-authentication-token-expiration")
            .and_then(|value| value.to_str().ok())
            .and_then(expiry);
        let user: User = read(&answer.body)?;
        Ok(Account {
            login: user.login,
            token_expires_at,
        })
    }

    /// All repositories that the token reads, at most 10 000 of them.
    pub async fn repositories(&self) -> Result<Vec<Listed>, Failure> {
        let mut listed = Vec::new();
        // A repository can move to the next page while the pages are read.
        let mut seen = HashSet::new();
        for page in 1..=MAX_REPOSITORY_PAGES {
            let (repositories, more) = self.repository_page(page).await?;
            listed.extend(
                repositories
                    .into_iter()
                    .filter(|repository| seen.insert(repository.id)),
            );
            if !more {
                break;
            }
        }
        listed.truncate(MAX_REPOSITORIES);
        Ok(listed)
    }

    /// One page of the repositories that the token reads, counted from 1, and whether there is
    /// another one.
    pub async fn repository_page(&self, page: usize) -> Result<(Vec<Listed>, bool), Failure> {
        #[derive(Deserialize)]
        struct Repository {
            id: i64,
            node_id: String,
            full_name: String,
            private: bool,
            default_branch: String,
            html_url: String,
        }

        let path = format!("/user/repos?per_page={REPOSITORIES_PER_PAGE}&page={page}");
        let answer = self.send(self.rest(&path)?).await?;
        let repositories: Vec<Repository> = read(&answer.body)?;
        // The header only says whether there is more; its address is not asked.
        let more = match answer.headers.get(reqwest::header::LINK) {
            Some(link) => link
                .to_str()
                .is_ok_and(|link| link.contains("rel=\"next\"")),
            None => repositories.len() >= REPOSITORIES_PER_PAGE,
        };
        let listed = repositories.into_iter().map(|repository| Listed {
            id: repository.id,
            node_id: repository.node_id,
            full_name: repository.full_name,
            private: repository.private,
            default_branch: repository.default_branch,
            url: github_address(&repository.html_url).into(),
        });
        Ok((listed.collect(), more))
    }

    /// The repository with this node id, under whatever name it has now.
    pub async fn overview(&self, node: &str) -> Result<Overview, Failure> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Repository {
            name_with_owner: String,
            url: String,
            is_private: bool,
            pushed_at: Option<DateTime<Utc>>,
            default_branch_ref: Option<Name>,
            refs: Option<Count>,
        }
        #[derive(Deserialize)]
        struct Name {
            name: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Count {
            total_count: i64,
        }

        let repository: Repository = self
            .query(
                OVERVIEW_QUERY,
                json!({ "id": node }),
                OPTIONAL_OF_OVERVIEW,
                Part::Contents,
            )
            .await?;
        Ok(Overview {
            full_name: repository.name_with_owner,
            url: github_address(&repository.url).into(),
            private: repository.is_private,
            default_branch: repository.default_branch_ref.map(|branch| branch.name),
            pushed_at: repository.pushed_at,
            branches: repository.refs.map(|refs| refs.total_count),
        })
    }

    /// Pull requests, the ones changed last first. `size` is 1 to 100.
    pub async fn pull_requests(
        &self,
        node: &str,
        after: Option<&str>,
        size: u8,
    ) -> Result<Page<PullRequestAnswer>, Failure> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Repository {
            pull_requests: Connection,
        }

        let repository: Repository = self
            .query(
                PULL_REQUESTS_QUERY,
                json!({ "id": node, "first": size.clamp(1, 100), "after": after }),
                OPTIONAL_OF_ITEMS,
                Part::PullRequests,
            )
            .await?;
        let (nodes, next, _) = repository.pull_requests.split(after)?;
        let nodes = nodes.unwrap_or_default();
        let count = nodes.len();
        let items: Vec<_> = nodes
            .into_iter()
            .filter_map(|node| match serde_json::from_value::<PullRequest>(node) {
                Ok(pull) => Some(pull.answer()),
                // Without the error, which quotes the answer.
                Err(_) => {
                    tracing::warn!("A pull request in GitHub's answer cannot be read");
                    None
                }
            })
            .collect();
        Ok(Page {
            skipped: count - items.len(),
            items,
            next,
            total: None,
        })
    }

    /// Branches by name, 100 at a time. A branch that cannot be read makes the page invalid, as
    /// one that is missing counts as deleted.
    pub async fn branches(
        &self,
        node: &str,
        after: Option<&str>,
    ) -> Result<Page<BranchAnswer>, Failure> {
        #[derive(Deserialize)]
        struct Repository {
            refs: Connection,
        }

        let repository: Repository = self
            .query(
                BRANCHES_QUERY,
                json!({ "id": node, "first": BRANCHES_PER_PAGE, "after": after }),
                OPTIONAL_OF_ITEMS,
                Part::Contents,
            )
            .await?;
        let (nodes, next, total) = repository.refs.split(after)?;
        // A list that is not given although it has branches would read as all of them deleted.
        let total = total.ok_or(Failure::Invalid)?;
        if nodes.is_none() && total > 0 {
            return Err(Failure::Invalid);
        }
        let items = nodes
            .unwrap_or_default()
            .into_iter()
            .map(|node| read_value::<Ref>(node).map(Ref::answer))
            .filter_map(Result::transpose)
            .collect::<Result<_, _>>()?;
        Ok(Page {
            items,
            next,
            total: Some(total),
            skipped: 0,
        })
    }

    /// Runs of Actions, newest first, `page_size` of them, 1 to 100. A run that cannot be
    /// read is left out. `Failure::Gone` when GitHub does not show the list, which also
    /// happens to a token that may not see it.
    pub async fn runs(
        &self,
        full_name: &str,
        page_size: u8,
        filter: &RunFilter,
        etag: Option<&str>,
    ) -> Result<Answer<Vec<RunAnswer>>, Failure> {
        #[derive(Deserialize)]
        struct Runs {
            workflow_runs: Vec<Value>,
        }

        let mut path = format!(
            "{}?per_page={}&page={}&exclude_pull_requests=true",
            runs_path(full_name)?,
            page_size.clamp(1, 100),
            filter.page
        );
        let time = |time: DateTime<Utc>| {
            time.to_rfc3339_opts(SecondsFormat::Secs, true)
                .replace(':', "%3A")
        };
        let created = match (filter.from, filter.until) {
            (Some(from), Some(until)) => Some(format!("{}..{}", time(from), time(until))),
            (Some(from), None) => Some(format!("%3E%3D{}", time(from))),
            (None, Some(until)) => Some(format!("%3C%3D{}", time(until))),
            (None, None) => None,
        };
        if let Some(created) = created {
            path = format!("{path}&created={created}");
        }
        let mut request = self.rest(&path)?;
        if let Some(etag) = etag {
            request = request.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        let answer = self.exchange(request, Some(Part::Actions)).await?;
        if answer.status == StatusCode::NOT_MODIFIED {
            // Without an ETag nothing is unchanged.
            return match etag {
                Some(_) => Ok(Answer::Unchanged),
                None => Err(Failure::Invalid),
            };
        }
        let runs: Runs = read(&answer.body)?;
        let count = runs.workflow_runs.len();
        let value: Vec<RunAnswer> = runs.workflow_runs.into_iter().filter_map(run_of).collect();
        // As for the list of repositories: the header only says whether there is more.
        let more = match answer.headers.get(reqwest::header::LINK) {
            Some(link) => link
                .to_str()
                .is_ok_and(|link| link.contains("rel=\"next\"")),
            None => count >= usize::from(page_size),
        };
        Ok(Answer::Changed {
            more,
            skipped: count - value.len(),
            value,
            etag: answer
                .headers
                .get(reqwest::header::ETAG)
                .and_then(|etag| etag.to_str().ok())
                .map(String::from),
        })
    }

    /// One run of Actions. `Failure::Gone` when GitHub does not show it.
    pub async fn run(&self, full_name: &str, id: i64) -> Result<RunAnswer, Failure> {
        let path = format!("{}/{id}?exclude_pull_requests=true", runs_path(full_name)?);
        let answer = self
            .exchange(self.rest(&path)?, Some(Part::Actions))
            .await?;
        run_of(read(&answer.body)?).ok_or(Failure::Invalid)
    }

    fn request(&self, method: Method, path: &str) -> Result<RequestBuilder, Failure> {
        let mut bearer = HeaderValue::from_str(&format!("Bearer {}", self.token))
            .map_err(|_| Failure::Refused)?;
        bearer.set_sensitive(true);
        Ok(self
            .http
            .request(method, format!("{}{path}", self.base))
            .header(reqwest::header::AUTHORIZATION, bearer)
            .header(reqwest::header::USER_AGENT, "Kanbrix"))
    }

    fn rest(&self, path: &str) -> Result<RequestBuilder, Failure> {
        Ok(self
            .request(Method::GET, path)?
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28"))
    }

    /// Sends a request and reads an answer of status 200; any other is a failure.
    async fn send(&self, request: RequestBuilder) -> Result<Received, Failure> {
        self.exchange(request, None).await
    }

    /// As `send`. With `part`, a 403 that is no limit says that the token may not read that
    /// part, a 404 that what was asked for is not shown, and a 304 is passed on.
    async fn exchange(
        &self,
        request: RequestBuilder,
        part: Option<Part>,
    ) -> Result<Received, Failure> {
        let (http, request) = request.build_split();
        let request = request.map_err(|_| Failure::Unavailable)?;
        // By what is asked: not every answer names the limit that it counted against.
        let of_rest = !request.url().path().ends_with("/graphql");
        let response = http
            .execute(request)
            .await
            .map_err(|_| Failure::Unavailable)?;
        let status = response.status();
        let headers = response.headers().clone();
        let limits = Limits {
            remaining: number(&headers, "x-ratelimit-remaining"),
            limit: number(&headers, "x-ratelimit-limit"),
            resets_at: number(&headers, "x-ratelimit-reset")
                .and_then(|seconds| DateTime::from_timestamp(seconds, 0)),
        };
        *self.limits.lock().unwrap_or_else(PoisonError::into_inner) = limits;
        self.of_rest.store(of_rest, Ordering::Relaxed);
        let used_up = of_rest
            && limits.remaining == Some(0)
            && !headers.contains_key(reqwest::header::RETRY_AFTER);
        self.rest_used_up.store(used_up, Ordering::Relaxed);
        let limited = || Failure::Limited {
            until: wait_until(&headers, limits),
        };

        match status {
            StatusCode::OK => Ok(Received {
                status,
                body: body_of(response).await?,
                headers,
                limits,
            }),
            StatusCode::NOT_MODIFIED if part.is_some() => Ok(Received {
                status,
                body: Vec::new(),
                headers,
                limits,
            }),
            StatusCode::UNAUTHORIZED => Err(Failure::Refused),
            StatusCode::TOO_MANY_REQUESTS => Err(limited()),
            StatusCode::FORBIDDEN => {
                // A secondary limit may be told by the text of the answer only.
                let told = headers.contains_key(reqwest::header::RETRY_AFTER)
                    || limits.remaining == Some(0)
                    || body_of(response).await.is_ok_and(|body| {
                        String::from_utf8_lossy(&body)
                            .to_ascii_lowercase()
                            .contains("rate limit")
                    });
                Err(if told {
                    limited()
                } else {
                    part.map_or(Failure::Refused, Failure::Denied)
                })
            }
            StatusCode::NOT_FOUND if part.is_some() => Err(Failure::Gone),
            // A 304 is taken above.
            status if part.is_some() && status.is_redirection() => Err(Failure::Moved),
            StatusCode::REQUEST_TIMEOUT => Err(Failure::Unavailable),
            status if status.is_server_error() => Err(Failure::Unavailable),
            _ => Err(Failure::Invalid),
        }
    }

    /// Asks GraphQL about one repository. An error that only says that a field in `optional`
    /// cannot be seen or found is passed over: GitHub leaves that field empty. `about` is the
    /// permission that the query as a whole needs.
    async fn query<T: DeserializeOwned>(
        &self,
        query: &str,
        variables: Value,
        optional: &[&str],
        about: Part,
    ) -> Result<T, Failure> {
        let request = self
            .request(Method::POST, "/graphql")?
            .json(&json!({ "query": query, "variables": variables }));
        let answer = self.send(request).await?;
        let mut body: GraphAnswer = read(&answer.body)?;

        // A limit comes first: the other errors may only follow from it.
        let limited = !body.errors.is_empty()
            && (answer.headers.contains_key(reqwest::header::RETRY_AFTER)
                || answer.limits.remaining == Some(0)
                || body.errors.iter().any(GraphError::is_limit));
        if limited {
            return Err(Failure::Limited {
                until: wait_until(&answer.headers, answer.limits),
            });
        }
        body.errors.retain(|error| !error.is_about(optional));
        if let Some(part) = body.errors.iter().find_map(|error| error.denied(about)) {
            return Err(Failure::Denied(part));
        }
        if body.errors.iter().any(GraphError::is_gone) {
            return Err(Failure::Gone);
        }
        if body.errors.iter().any(GraphError::is_too_heavy) {
            return Err(Failure::Unavailable);
        }
        if !body.errors.is_empty() {
            return Err(Failure::Invalid);
        }
        let node = body
            .data
            .as_mut()
            .and_then(|data| data.get_mut("node"))
            .map(Value::take)
            .ok_or(Failure::Invalid)?;
        // An id of something that is not a repository gives an object without fields.
        if node.is_null() || node.as_object().is_some_and(|fields| fields.is_empty()) {
            return Err(Failure::Gone);
        }
        read_value(node)
    }
}

struct Received {
    status: StatusCode,
    headers: HeaderMap,
    limits: Limits,
    body: Vec<u8>,
}

/// The path of the runs of a repository. A name that is not of the form `owner/name` could
/// lead elsewhere, and is not asked for.
fn runs_path(full_name: &str) -> Result<String, Failure> {
    let fits = |part: &str| {
        !matches!(part, "" | "." | "..")
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    };
    match full_name.split_once('/') {
        Some((owner, name)) if fits(owner) && fits(name) => {
            Ok(format!("/repos/{owner}/{name}/actions/runs"))
        }
        _ => Err(Failure::Invalid),
    }
}

/// A run as GitHub's REST gives it, in an answer or a message. `None` when it cannot be read.
pub(super) fn run_of(value: Value) -> Option<RunAnswer> {
    #[derive(Deserialize)]
    struct Run {
        id: i64,
        workflow_id: i64,
        name: Option<String>,
        display_title: Option<String>,
        run_number: i64,
        run_attempt: Option<i32>,
        event: String,
        head_branch: Option<String>,
        head_repository: Option<Head>,
        repository: Option<Head>,
        head_sha: String,
        status: String,
        conclusion: Option<String>,
        created_at: DateTime<Utc>,
        run_started_at: Option<DateTime<Utc>>,
        updated_at: DateTime<Utc>,
    }
    #[derive(Deserialize)]
    struct Head {
        id: Option<i64>,
    }

    // Without the error, which quotes the answer.
    let run: Run = serde_json::from_value(value).ok()?;
    if run.head_sha.is_empty() || run.head_sha.len() > MAX_COMMIT_CHARS {
        return None;
    }
    let told = match run.status.as_str() {
        "completed" => run.conclusion.as_deref().unwrap_or_default(),
        status => status,
    };
    let state = match told {
        "queued" | "requested" | "waiting" | "pending" => "queued",
        "in_progress" => "running",
        "success" => "success",
        "failure" | "timed_out" | "startup_failure" => "failure",
        "cancelled" => "cancelled",
        "skipped" => "skipped",
        "action_required" => "action_required",
        _ => "neutral",
    };
    Some(RunAnswer {
        id: run.id,
        workflow_id: run.workflow_id,
        workflow: run.name.unwrap_or_default(),
        title: run.display_title,
        number: run.run_number,
        attempt: run.run_attempt.unwrap_or(1),
        event: run.event,
        branch: run.head_branch,
        head_repository: run.head_repository.and_then(|head| head.id),
        repository: run.repository.and_then(|repository| repository.id),
        commit: run.head_sha,
        state,
        created_at: run.created_at,
        started_at: run.run_started_at,
        updated_at: run.updated_at,
    })
}

async fn body_of(mut response: reqwest::Response) -> Result<Vec<u8>, Failure> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_ANSWER_BYTES as u64)
    {
        return Err(Failure::Invalid);
    }
    let mut body = Vec::new();
    while let Some(part) = response.chunk().await.map_err(|_| Failure::Unavailable)? {
        if body.len() + part.len() > MAX_ANSWER_BYTES {
            return Err(Failure::Invalid);
        }
        body.extend_from_slice(&part);
    }
    Ok(body)
}

fn read<T: DeserializeOwned>(body: &[u8]) -> Result<T, Failure> {
    // The error of the parser quotes the answer, so it goes no further.
    serde_json::from_slice(body).map_err(|_| Failure::Invalid)
}

fn read_value<T: DeserializeOwned>(value: Value) -> Result<T, Failure> {
    serde_json::from_value(value).map_err(|_| Failure::Invalid)
}

fn number(headers: &HeaderMap, name: &str) -> Option<i64> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

/// After a limit: as long as `retry-after` says, or until the window ends if nothing is left in
/// it, whichever is later; without either a minute.
fn wait_until(headers: &HeaderMap, limits: Limits) -> DateTime<Utc> {
    let now = Utc::now();
    let asked = number(headers, "retry-after")
        .map(|seconds| now + TimeDelta::seconds(seconds.clamp(0, MAX_WAIT_SECONDS)));
    let reset = limits
        .resets_at
        .filter(|_| limits.remaining.is_none_or(|remaining| remaining <= 0))
        .filter(|&reset| reset > now && reset <= now + TimeDelta::seconds(MAX_WAIT_SECONDS));
    match asked {
        // Beside `retry-after`, the window counts only when GitHub says that it is used up.
        Some(asked) => reset
            .filter(|_| limits.remaining.is_some())
            .map_or(asked, |reset| asked.max(reset)),
        None => reset.unwrap_or(now + DEFAULT_WAIT),
    }
}

/// The header of a token's end, such as `2026-12-30 12:00:00 UTC` or with an offset.
fn expiry(value: &str) -> Option<DateTime<Utc>> {
    if let Some(utc) = value.strip_suffix(" UTC") {
        return NaiveDateTime::parse_from_str(utc, "%Y-%m-%d %H:%M:%S")
            .ok()
            .map(|time| time.and_utc());
    }
    DateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S %z")
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// The address to keep for a repository: only one at GitHub, as people follow it from Kanbrix.
pub(crate) fn github_address(url: &str) -> &str {
    if url.starts_with("https://github.com/") {
        url
    } else {
        ""
    }
}

#[derive(Deserialize)]
struct GraphAnswer {
    data: Option<Value>,
    #[serde(default)]
    errors: Vec<GraphError>,
}

#[derive(Deserialize)]
struct GraphError {
    #[serde(rename = "type")]
    kind: Option<String>,
    /// Names of fields and indexes into lists.
    #[serde(default)]
    path: Vec<Value>,
    /// Only looked at, never passed on.
    #[serde(default)]
    message: String,
}

impl GraphError {
    fn is(&self, kind: &str) -> bool {
        self.kind.as_deref() == Some(kind)
    }

    fn passes(&self, field: &str) -> bool {
        self.path.iter().any(|step| step == field)
    }

    /// The token may not see something; a classic one that lacks a scope is told so in its
    /// own way.
    fn is_forbidden(&self) -> bool {
        self.is("FORBIDDEN") || self.is("INSUFFICIENT_SCOPES")
    }

    fn is_about(&self, fields: &[&str]) -> bool {
        (self.is_forbidden() || self.is("NOT_FOUND"))
            && fields.iter().any(|field| self.passes(field))
    }

    fn is_limit(&self) -> bool {
        self.is("RATE_LIMITED")
            || self.is("RATE_LIMIT")
            || self.message.to_ascii_lowercase().contains("rate limit")
    }

    fn is_too_heavy(&self) -> bool {
        self.kind
            .as_deref()
            .is_none_or(|kind| TOO_HEAVY.contains(&kind))
    }

    /// The permission that is missing. A missing scope can come without a path, and is then
    /// the one that the query is `about`.
    fn denied(&self, about: Part) -> Option<Part> {
        if !self.is_forbidden() {
            None
        } else if self.passes("pullRequests") {
            Some(Part::PullRequests)
        } else if self.passes("refs") {
            Some(Part::Contents)
        } else {
            (self.is("INSUFFICIENT_SCOPES") && self.path.is_empty()).then_some(about)
        }
    }

    /// The repository itself is not there, or not for this token.
    fn is_gone(&self) -> bool {
        (self.is("NOT_FOUND") || self.is_forbidden()) && self.path.len() == 1 && self.passes("node")
    }
}

/// A list of GraphQL, one page of it. Its nodes are read one by one.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connection {
    page_info: PageInfo,
    nodes: Option<Vec<Value>>,
    total_count: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

/// The nodes, the cursor of the next page and the length of the whole list.
type Split = (Option<Vec<Value>>, Option<String>, Option<i64>);

impl Connection {
    /// `after` is the cursor that the page was asked with.
    fn split(self, after: Option<&str>) -> Result<Split, Failure> {
        let next = match (self.page_info.has_next_page, self.page_info.end_cursor) {
            (false, _) => None,
            // The same page over and over would never end.
            (true, Some(cursor)) if after == Some(cursor.as_str()) => return Err(Failure::Invalid),
            (true, Some(cursor)) => Some(cursor),
            (true, None) => return Err(Failure::Invalid),
        };
        Ok((self.nodes, next, self.total_count))
    }
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Option<Vec<Option<T>>>,
}

impl<T> Nodes<T> {
    fn present(list: Option<Self>) -> impl Iterator<Item = T> {
        list.and_then(|list| list.nodes)
            .into_iter()
            .flatten()
            .flatten()
    }
}

#[derive(Deserialize)]
struct Login {
    /// Asked for where bots can be.
    #[serde(rename = "__typename")]
    kind: Option<String>,
    login: String,
}

impl Login {
    fn name(self) -> String {
        named(self.kind.as_deref(), self.login)
    }
}

/// GraphQL leaves out the `[bot]` that REST and the webhook messages give the login of a bot.
fn named(kind: Option<&str>, login: String) -> String {
    if kind == Some("Bot") && !login.ends_with("[bot]") {
        format!("{login}[bot]")
    } else {
        login
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequest {
    number: i64,
    title: String,
    body: String,
    state: PullRequestStatus,
    is_draft: bool,
    head_ref_name: String,
    base_ref_name: String,
    head_ref_oid: String,
    head_repository: Option<HeadRepository>,
    merge_commit: Option<Commit>,
    author: Option<Login>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    merged_at: Option<DateTime<Utc>>,
    latest_reviews: Option<Nodes<ReviewNode>>,
    latest_opinionated_reviews: Option<Nodes<ReviewNode>>,
    review_requests: Option<Nodes<ReviewRequest>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadRepository {
    database_id: Option<i64>,
}

#[derive(Deserialize)]
struct Commit {
    oid: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewNode {
    author: Option<Login>,
    state: ReviewNodeState,
    submitted_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ReviewNodeState {
    Pending,
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewRequest {
    requested_reviewer: Option<Requested>,
}

#[derive(Deserialize)]
struct Requested {
    #[serde(rename = "__typename")]
    kind: String,
    login: Option<String>,
}

impl ReviewNode {
    /// None for a review that counts for nothing: a pending one and one of a deleted user.
    fn review(self) -> Option<Review> {
        let state = match self.state {
            ReviewNodeState::Pending => return None,
            ReviewNodeState::Approved => ReviewState::Approved,
            ReviewNodeState::ChangesRequested => ReviewState::ChangesRequested,
            ReviewNodeState::Commented => ReviewState::Commented,
            ReviewNodeState::Dismissed => ReviewState::Dismissed,
        };
        Some(Review {
            author: self.author?.name(),
            state,
            submitted_at: self.submitted_at?,
        })
    }
}

impl PullRequest {
    fn answer(self) -> PullRequestAnswer {
        let mut reviews: Vec<Review> = Vec::new();
        for list in [self.latest_reviews, self.latest_opinionated_reviews] {
            for review in Nodes::present(list).filter_map(ReviewNode::review) {
                if !reviews.contains(&review) {
                    reviews.push(review);
                }
            }
        }
        reviews.sort_by_key(|review| review.submitted_at);
        let requested = self.review_requests.map(|list| {
            Nodes::present(Some(list))
                .filter_map(|request| request.requested_reviewer)
                .filter(|reviewer| matches!(reviewer.kind.as_str(), "User" | "Bot"))
                .filter_map(|reviewer| Some(named(Some(&reviewer.kind), reviewer.login?)))
                .collect()
        });
        PullRequestAnswer {
            number: self.number,
            title: self.title,
            body: self.body,
            status: self.state,
            draft: self.is_draft,
            head_branch: self.head_ref_name,
            base_branch: self.base_ref_name,
            head_commit: self.head_ref_oid,
            head_repository: self.head_repository.and_then(|head| head.database_id),
            merge_commit: self.merge_commit.map(|commit| commit.oid),
            author: self.author.map(Login::name),
            created_at: self.created_at,
            updated_at: self.updated_at,
            merged_at: self.merged_at,
            reviews,
            requested,
        }
    }
}

#[derive(Deserialize)]
struct Ref {
    name: String,
    /// Null for a deleted branch, but never left out.
    #[serde(deserialize_with = "Option::deserialize")]
    target: Option<Target>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    oid: String,
    /// Any value: a branch is not left out for its commit's title or date.
    #[serde(default)]
    message: Value,
    #[serde(default)]
    committed_date: Value,
    author: Option<GitAuthor>,
}

#[derive(Deserialize)]
struct GitAuthor {
    name: Option<String>,
    user: Option<Login>,
}

impl Ref {
    /// None for a branch without a commit: one that was deleted while the list was read.
    fn answer(self) -> Option<BranchAnswer> {
        let target = self.target?;
        Some(BranchAnswer {
            name: self.name,
            commit: target.oid,
            // As the webhook messages are read; GitHub's own headline is cut short.
            headline: target
                .message
                .as_str()
                .and_then(|message| message.lines().next())
                .unwrap_or_default()
                .into(),
            committed_at: serde_json::from_value(target.committed_date).ok(),
            author: target
                .author
                .and_then(|author| author.user.map(|user| user.login).or(author.name)),
        })
    }
}
