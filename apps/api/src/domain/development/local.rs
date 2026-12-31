//! What Kanbrix's own repositories hold about an issue, worked out while reading. Nothing
//! here writes.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::{stream, StreamExt};
use sqlx::{PgConnection, PgExecutor, PgPool};
use tokio::process::Command;
use tokio::time::{timeout, timeout_at, Instant};
use uuid::Uuid;

use super::{
    keys::{find_keys, links_of, IssueKey},
    owner::Keys,
    read::Access,
    shown_state, Branch, Commit, Found, Origin, Place, PullRequest, Reviewer, Source,
};
use crate::common::{
    error::AppError,
    state::{AppState, BRANCH_LISTINGS},
};
use crate::domain::git::engine::{self, GitBranch};

const PER_REPOSITORY: Duration = Duration::from_secs(2);
const ALL_REPOSITORIES: Duration = Duration::from_secs(3);
const ONE_BRANCH: Duration = Duration::from_secs(30);
/// How long after it was logged a repository whose branches cannot be read is not logged
/// again.
const LOGGED_AGAIN_AFTER: Duration = Duration::from_secs(3600);

#[derive(sqlx::FromRow)]
pub struct Repository {
    pub(super) id: Uuid,
    name: String,
    project_id: Uuid,
    pub(super) default_branch: String,
}

impl Repository {
    pub fn is(&self, repository_ref: &str) -> bool {
        self.id.to_string() == repository_ref
    }

    fn origin(&self) -> Origin {
        Origin {
            source: Source::Kanbrix,
            repository: self.name.clone(),
            repository_ref: self.id.to_string(),
            project_id: Some(self.project_id),
        }
    }
}

/// The repositories of the workspace that the reader may open: those of the projects the
/// reader may see.
pub(super) async fn repositories(
    conn: &mut PgConnection,
    access: &Access,
) -> Result<Vec<Repository>, AppError> {
    Ok(sqlx::query_as(
        "SELECT r.id, r.name, r.project_id, r.default_branch
         FROM repositories r
         JOIN projects p ON p.id = r.project_id
         WHERE r.workspace_id = $1 AND p.workspace_id = $1
           AND (
               NOT p.is_private
               OR $3 IN ('Owner', 'Admin')
               OR EXISTS (
                   SELECT 1 FROM project_members pm
                   WHERE pm.project_id = p.id AND pm.user_id = $2
               )
           )
         ORDER BY r.name, r.id",
    )
    .bind(access.workspace)
    .bind(access.user)
    .bind(&access.role)
    .fetch_all(conn)
    .await?)
}

/// What git says about the branches of repositories: by repository, `None` when they could
/// not be read.
pub(super) type Listed = HashMap<Uuid, Option<Vec<GitBranch>>>;

/// What Kanbrix's own repositories hold about an issue.
pub(super) struct Local {
    pub found: Found,
    /// The names of the repositories whose branches could not be read.
    pub unread: Vec<String>,
}

pub(super) async fn find(
    conn: &mut PgConnection,
    access: &Access,
    keys: &Keys,
    repositories: &[Repository],
    mut listed: Listed,
) -> Result<Local, AppError> {
    let mut found = Found {
        branches: Vec::new(),
        pull_requests: pull_requests(conn, access, keys, repositories, None).await?,
    };
    let project_keys = keys.project_keys();
    let mut unread = Vec::new();
    // `repositories` are those the reader may see now, which decides.
    for repository in repositories {
        match listed.remove(&repository.id) {
            Some(Some(branches)) => found.branches.extend(
                branches
                    .into_iter()
                    .filter_map(|branch| listed_branch(repository, branch, keys, &project_keys)),
            ),
            Some(None) => unread.push(repository.name.clone()),
            None => {}
        }
    }
    number_pull_requests(conn, &mut found.branches).await?;
    Ok(Local { found, unread })
}

/// The branch as the issue lists it, or `None` when it does not belong to the issue or is
/// the default branch.
fn listed_branch(
    repository: &Repository,
    branch: GitBranch,
    keys: &Keys,
    project_keys: &[String],
) -> Option<Branch> {
    if branch.name == repository.default_branch {
        return None;
    }
    let at = DateTime::parse_from_rfc3339(&branch.committed_at)
        .ok()
        .map(|at| at.with_timezone(&Utc));
    if !find_keys(&branch.name, project_keys)
        .iter()
        .any(|key| keys.means(key, at))
    {
        return None;
    }
    Some(Branch {
        origin: repository.origin(),
        name: branch.name,
        url: None,
        place: Place::Branch,
        last_commit: at.map(|at| Commit {
            title: branch.subject,
            at,
            author: None,
        }),
        pull_request: None,
        build_state: None,
        commit: Some(branch.oid),
    })
}

/// Whether the issue lists the pull request or the branch `item` of the repository, which
/// is all that is read. Nothing of a repository that the reader may not open is listed.
pub(super) async fn lists(
    pool: &PgPool,
    access: &Access,
    keys: &Keys,
    repository_ref: &str,
    kind: &str,
    item: &str,
) -> Result<bool, AppError> {
    let repositories = repositories(&mut *pool.acquire().await?, access).await?;
    let Some(repository) = repositories
        .iter()
        .find(|repository| repository.is(repository_ref))
    else {
        return Ok(false);
    };
    if kind == "branch" {
        let path = engine::repo_disk_path(access.workspace, repository.id);
        // No connection is held while git runs.
        let Some(branch) = read_branch(&path, &repository.default_branch, item).await? else {
            return Ok(false);
        };
        return Ok(listed_branch(repository, branch, keys, &keys.project_keys()).is_some());
    }
    let Some(number) = item
        .parse::<i32>()
        .ok()
        .filter(|number| number.to_string() == item)
    else {
        return Ok(false);
    };
    let one = std::slice::from_ref(repository);
    let mut conn = pool.acquire().await?;
    Ok(!pull_requests(&mut conn, access, keys, one, Some(number))
        .await?
        .is_empty())
}

/// One branch, read with one call of git, which may take far longer than a repository has
/// in a list: a slow repository must not make a branch look missing.
async fn read_branch(
    path: &Path,
    default_branch: &str,
    name: &str,
) -> Result<Option<GitBranch>, AppError> {
    // No branch name holds these. Git would read them as a pattern, which can keep it busy
    // for very long.
    if name.contains(['*', '?', '[', '\\']) || !tokio::fs::try_exists(path).await.unwrap_or(false) {
        return Ok(None);
    }
    let mut command = for_each_ref(path);
    command
        .arg(BRANCH_FORMAT)
        .arg(format!("refs/heads/{name}"))
        .stderr(Stdio::null());
    let output = timeout(ONE_BRANCH, command.output())
        .await
        .map_err(|_| AppError::Internal("git took too long".into()))?
        .map_err(|error| AppError::Internal(format!("git for-each-ref failed: {error}")))?;
    if !output.status.success() {
        return Err(AppError::Internal("git for-each-ref failed".into()));
    }
    // A pattern also matches the branches below it.
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| branch_of(line, default_branch))
        .find(|branch| branch.name == name))
}

/// What `for-each-ref` is asked about each branch. Its short name would be `heads/<name>` when
/// a tag has the same name.
const BRANCH_FORMAT: &str =
    "--format=%(refname:strip=2)%00%(objectname)%00%(committerdate:iso-strict)%00%(subject)";

/// The branch of one line of that answer.
fn branch_of(line: &str, default_branch: &str) -> GitBranch {
    let mut parts = line.splitn(4, '\0').map(String::from);
    let mut next = || parts.next().unwrap_or_default();
    let name = next();
    GitBranch {
        is_default: name == default_branch,
        name,
        oid: next(),
        committed_at: next(),
        subject: next(),
    }
}

/// `git for-each-ref` in a bare repository, ended when nobody waits for it any more.
fn for_each_ref(path: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("--git-dir")
        .arg(path)
        .arg("for-each-ref")
        .kill_on_drop(true);
    command
}

/// The branches of each repository that answers in time. The others are logged, each at most
/// once an hour.
pub(super) async fn read_branches(
    state: &AppState,
    workspace: Uuid,
    repositories: &[Repository],
) -> Listed {
    let deadline = Instant::now() + ALL_REPOSITORIES;
    let reads: Vec<_> = repositories
        .iter()
        .map(|repository| read_repository(state, workspace, repository, deadline))
        .collect();
    stream::iter(reads)
        .buffer_unordered(BRANCH_LISTINGS)
        .collect()
        .await
}

async fn read_repository(
    state: &AppState,
    workspace: Uuid,
    repository: &Repository,
    deadline: Instant,
) -> (Uuid, Option<Vec<GitBranch>>) {
    let path = engine::repo_disk_path(workspace, repository.id);
    // A place among the listings of the whole server, held until git has answered.
    let place = timeout_at(deadline, state.branch_listings.acquire()).await;
    let result = match place {
        Ok(Ok(_place)) if Instant::now() < deadline => {
            let until = deadline.min(Instant::now() + PER_REPOSITORY);
            timeout_at(until, list_branches(&path, &repository.default_branch))
                .await
                .unwrap_or(Err("it took too long"))
        }
        _ => Err("no time was left"),
    };
    match result {
        Ok(branches) => (repository.id, Some(branches)),
        Err(reason) => {
            let logged = format!("development_unread:{}", repository.id);
            if state.rate_limiter.check(&logged, 1, LOGGED_AGAIN_AFTER) {
                tracing::warn!(
                    repository_id = %repository.id,
                    %reason,
                    "branches of a repository left out"
                );
            }
            (repository.id, None)
        }
    }
}

/// Every branch of the repository, as `engine::list_branches` gives them. Unlike it, this ends
/// git when the caller stops waiting, tells a repository that cannot be read from one without
/// a branch, and keeps the name of a branch that shares it with a tag.
async fn list_branches(path: &Path, default_branch: &str) -> Result<Vec<GitBranch>, &'static str> {
    if !tokio::fs::try_exists(path).await.unwrap_or(false) {
        return Err("its folder is missing");
    }
    let output = for_each_ref(path)
        .args([BRANCH_FORMAT, "refs/heads"])
        .stderr(Stdio::null())
        .output()
        .await
        .map_err(|_| "git failed")?;
    if !output.status.success() {
        return Err("git failed");
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| branch_of(line, default_branch))
        .collect())
}

#[derive(sqlx::FromRow)]
pub struct Candidate {
    id: Uuid,
    repository_id: Uuid,
    pub number: i32,
    title: String,
    pub body: String,
    state: String,
    is_draft: bool,
    source_branch: String,
    target_branch: String,
    author: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    head_sha: String,
    merge_commit_sha: Option<String>,
    merged_at: Option<DateTime<Utc>>,
    closes: bool,
}

/// The pull requests of the repositories that may belong to the issue: those that close
/// it and those with a text that holds one of the keys. A body is loaded only when it holds
/// one. `links_of` decides.
pub async fn candidates(
    executor: impl PgExecutor<'_>,
    repositories: &[Uuid],
    issue: Uuid,
    keys: &[IssueKey],
) -> Result<Vec<Candidate>, AppError> {
    select(executor, repositories, issue, keys, None).await
}

/// `candidates`, or only the one with that number.
async fn select(
    executor: impl PgExecutor<'_>,
    repositories: &[Uuid],
    issue: Uuid,
    keys: &[IssueKey],
    number: Option<i32>,
) -> Result<Vec<Candidate>, AppError> {
    let patterns: Vec<String> = keys.iter().map(pattern).collect();
    Ok(sqlx::query_as(
        "SELECT pr.id, pr.repository_id, pr.number, pr.title,
                CASE WHEN pr.body ~* ANY($3) THEN pr.body ELSE '' END AS body,
                pr.state, pr.is_draft, pr.source_branch, pr.target_branch, u.name AS author,
                pr.created_at, pr.updated_at, pr.head_sha, pr.merge_commit_sha,
                pr.merged_at,
                l.issue_id IS NOT NULL AS closes
         FROM pull_requests pr
         LEFT JOIN users u ON u.id = pr.author_id
         LEFT JOIN pull_request_issues l ON l.pull_request_id = pr.id AND l.issue_id = $2
         WHERE pr.repository_id = ANY($1) AND ($4::int IS NULL OR pr.number = $4)
           AND (l.issue_id IS NOT NULL OR pr.source_branch ~* ANY($3)
                OR pr.title ~* ANY($3) OR pr.body ~* ANY($3))",
    )
    .bind(repositories)
    .bind(issue)
    .bind(patterns)
    .bind(number)
    .fetch_all(executor)
    .await?)
}

/// A regular expression of PostgreSQL for the key as `find_keys` reads it: no letter or
/// digit before it, and the whole number, which may have leading zeros.
fn pattern(key: &IssueKey) -> String {
    let mut project_key = String::new();
    for character in key.project_key.chars() {
        if !character.is_alphanumeric() {
            project_key.push('\\');
        }
        project_key.push(character);
    }
    format!("(^|[^[:alnum:]]){project_key}-0*{}([^0-9]|$)", key.number)
}

/// The keys that each pull request's `pull_request_issues` rows give to other issues than
/// this one: those that such an issue has, or gave up after the pull request was created.
async fn keys_of_others(
    conn: &mut PgConnection,
    pull_requests: &[Uuid],
    issue: Uuid,
) -> Result<HashSet<(Uuid, String)>, AppError> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT l.pull_request_id, p.project_key || '-' || i.issue_number
         FROM pull_request_issues l
         JOIN issues i ON i.id = l.issue_id
         JOIN projects p ON p.id = i.project_id
         WHERE l.pull_request_id = ANY($1) AND l.issue_id <> $2
         UNION
         SELECT l.pull_request_id, r.old_key
         FROM pull_request_issues l
         JOIN pull_requests pr ON pr.id = l.pull_request_id
         JOIN issue_key_redirects r
           ON r.issue_id = l.issue_id AND r.created_at >= pr.created_at
         WHERE l.pull_request_id = ANY($1) AND l.issue_id <> $2",
    )
    .bind(pull_requests)
    .bind(issue)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Pull requests that name a key which means the issue, and those that close it.
async fn pull_requests(
    conn: &mut PgConnection,
    access: &Access,
    keys: &Keys,
    repositories: &[Repository],
    number: Option<i32>,
) -> Result<Vec<PullRequest>, AppError> {
    let by_id: HashMap<Uuid, &Repository> = repositories
        .iter()
        .map(|repository| (repository.id, repository))
        .collect();
    let named: Vec<IssueKey> = keys.all().cloned().collect();
    let ids: Vec<Uuid> = by_id.keys().copied().collect();
    let rows = select(&mut *conn, &ids, access.issue, &named, number).await?;
    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let others = keys_of_others(conn, &ids, access.issue).await?;

    let project_keys = keys.project_keys();
    let mut pulls = Vec::new();
    for row in rows {
        let Some(repository) = by_id.get(&row.repository_id) else {
            continue;
        };
        // Kanbrix stores no time of an edit, so every key is dated with the creation, also
        // one that was added later. Where a `closes` link says that another issue has or
        // had the key, the link decides: the key does not mean this issue, unless this
        // one is linked too or the key is its Jira key.
        let means = |key: &IssueKey| {
            let taken = !row.closes
                && !keys.is_jira_key(key)
                && others.contains(&(row.id, format!("{}-{}", key.project_key, key.number)));
            !taken && keys.means(key, Some(row.created_at))
        };
        let named = links_of(
            &row.source_branch,
            &row.title,
            Some(&row.body),
            &project_keys,
        )
        .into_iter()
        .filter(|(key, _)| means(key))
        .map(|(_, place)| Place::from(place))
        .min();
        let names_key = named.is_some();
        let closes = row.closes.then_some(Place::Closes);
        let Some(place) = named.into_iter().chain(closes).min() else {
            continue;
        };
        pulls.push(PullRequest {
            origin: repository.origin(),
            id: Some(row.id),
            number: row.number.into(),
            title: row.title,
            state: shown_state(&row.state, row.is_draft),
            source_branch: row.source_branch,
            target_branch: row.target_branch,
            url: None,
            author: row.author,
            reviewers: Vec::new(),
            place,
            updated_at: row.updated_at,
            names_key,
            build_state: None,
            head_commit: Some(row.head_sha).filter(|commit| !commit.is_empty()),
            merge_commit: row.merge_commit_sha,
            merged_at: row.merged_at,
            head_repository: None,
        });
    }
    add_reviewers(conn, &mut pulls).await?;
    Ok(pulls)
}

/// One verdict for each reviewer: the newest approval or request for changes, and
/// "commented" when there is neither.
async fn add_reviewers(conn: &mut PgConnection, pulls: &mut [PullRequest]) -> Result<(), AppError> {
    let ids: Vec<Uuid> = pulls.iter().filter_map(|pull| pull.id).collect();
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT r.pull_request_id, COALESCE(u.name, r.reviewer_label), r.state
         FROM pull_request_reviews r
         LEFT JOIN users u ON u.id = r.reviewer_id
         WHERE r.pull_request_id = ANY($1) AND COALESCE(u.name, r.reviewer_label) IS NOT NULL
         ORDER BY r.created_at, r.id",
    )
    .bind(ids)
    .fetch_all(conn)
    .await?;
    for (id, name, verdict) in rows {
        let Some(pull) = pulls.iter_mut().find(|pull| pull.id == Some(id)) else {
            continue;
        };
        match pull.reviewers.iter_mut().find(|known| known.name == name) {
            Some(known) if verdict != "commented" => known.verdict = verdict,
            Some(_) => {}
            None => pull.reviewers.push(Reviewer { name, verdict }),
        }
    }
    Ok(())
}

/// Names the pull request from each branch, linked to the issue or not: an open one, else the
/// newest. No pull request covers a last commit that was made after the merge; one minute
/// allows for the clock of who made it.
async fn number_pull_requests(
    conn: &mut PgConnection,
    branches: &mut [Branch],
) -> Result<(), AppError> {
    for branch in branches {
        let Ok(repository) = branch.origin.repository_ref.parse::<Uuid>() else {
            continue;
        };
        let number: Option<Option<i32>> = sqlx::query_scalar(
            "SELECT CASE WHEN state = 'merged' AND merged_at < $3 - INTERVAL '1 minute'
                         THEN NULL ELSE number END
             FROM pull_requests WHERE repository_id = $1 AND source_branch = $2
             ORDER BY (state = 'open') DESC, created_at DESC, number DESC LIMIT 1",
        )
        .bind(repository)
        .bind(&branch.name)
        .bind(branch.last_commit.as_ref().map(|commit| commit.at))
        .fetch_optional(&mut *conn)
        .await?;
        branch.pull_request = number.flatten().map(i64::from);
    }
    Ok(())
}

/// The name of the repository, or `None` when it is not among those the reader may open.
pub(super) fn name_of(repositories: &[Repository], repository_ref: &str) -> Option<String> {
    repositories
        .iter()
        .find(|repository| repository.is(repository_ref))
        .map(|repository| repository.name.clone())
}
