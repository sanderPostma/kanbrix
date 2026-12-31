//! The builds of what an issue links: the runs of GitHub Actions and of Kanbrix's own Actions.
//!
//! A run belongs to a pull request by its head or merge commit, or as a run of its source
//! branch in the same head repository that was created before the merge. It belongs to a branch
//! as a run of that name in the branch's own repository. The default branch and those that pull
//! requests go into have the builds of other work: they bring none to a pull request, and as a
//! linked branch only those at their last commit. A run that belongs to several items is listed
//! once, with a pull request. At the merge commit on GitHub only runs that a push, another
//! workflow or a person started belong to the pull request: the others are there by chance.
//! Of each workflow, event, item and side of the merge only the newest run is listed, and a
//! skipped one only when all are.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;

use super::{local, read::repository_page, Branch, Origin, PullRequest, Source};
use crate::common::error::AppError;

#[derive(Debug, Serialize)]
pub(super) struct Build {
    #[serde(flatten)]
    origin: Origin,
    /// GitHub's id of the run, or the id of the Kanbrix run.
    id: String,
    workflow: String,
    title: Option<String>,
    number: i64,
    event: String,
    branch: Option<String>,
    commit: String,
    state: String,
    after_merge: bool,
    pull_request: Option<i64>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    url: Option<String>,
}

/// Why builds of a GitHub repository may be missing.
#[derive(Debug, Serialize)]
pub(super) struct Missing {
    repository: String,
    reason: &'static str,
}

#[derive(Default)]
pub(super) struct Builds {
    pub builds: Vec<Build>,
    pub missing: Vec<Missing>,
}

/// The branches that show no pull request, by source, repository and name.
pub(super) type WithoutPull = HashSet<(&'static str, String, String)>;

/// The events whose runs at a merge commit on GitHub are about the merge.
const OF_A_MERGE: [&str; 3] = ["push", "workflow_run", "workflow_dispatch"];

pub(super) fn without_pull(branches: &[Branch]) -> WithoutPull {
    branches
        .iter()
        .filter(|branch| branch.pull_request.is_none())
        .map(|branch| {
            (
                branch.origin.source.as_str(),
                branch.origin.repository_ref.clone(),
                branch.name.clone(),
            )
        })
        .collect()
}

/// A linked pull request or branch, as runs are matched with it.
struct Item {
    repository: Uuid,
    origin: Origin,
    is_pull: bool,
    /// Its place in the list of pull requests or of branches.
    of: usize,
    /// Its number, or the one that the branch shows.
    pull_request: Option<i64>,
    /// The head commit of the pull request, or the last commit of the branch.
    commit: Option<String>,
    merge_commit: Option<String>,
    merged_at: Option<DateTime<Utc>>,
    /// The branch whose runs belong to it, and GitHub's id of the repository that has it.
    source: Option<(String, Option<i64>)>,
    /// The branch that a pull request goes into, and GitHub's id of its repository.
    target: Option<(String, Option<i64>)>,
    /// A branch that pull requests go into: only the runs at its last commit are its own.
    shared: bool,
    /// The newest commit before the merge, when it is known.
    newest: Option<String>,
}

/// A stored run of either source.
struct Run {
    repository: Uuid,
    id: String,
    /// The workflow and the event that started the run.
    workflow_key: String,
    workflow: String,
    title: Option<String>,
    number: i64,
    event: String,
    branch: Option<String>,
    head_repository: Option<i64>,
    commit: String,
    state: String,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
}

impl Item {
    /// How strongly the run belongs to the item, the strongest lowest.
    fn rank(&self, run: &Run) -> Option<u8> {
        if run.repository != self.repository {
            return None;
        }
        let is = |commit: &Option<String>| commit.as_deref() == Some(run.commit.as_str());
        let of_source = self.source.as_ref().is_some_and(|(branch, head)| {
            run.branch.as_deref() == Some(branch.as_str()) && run.head_repository == *head
        });
        if !self.is_pull {
            let own = of_source && (!self.shared || is(&self.commit));
            return own.then_some(if is(&self.commit) { 3 } else { 4 });
        }
        let of_merge =
            self.origin.source == Source::Kanbrix || OF_A_MERGE.contains(&run.event.as_str());
        if is(&self.commit) {
            Some(0)
        } else if is(&self.merge_commit) && of_merge {
            Some(1)
        } else {
            let before = self.merged_at.is_none_or(|merged| run.created_at < merged);
            (of_source && before).then_some(2)
        }
    }

    /// A run at the merge commit. That can be the head too: on GitHub when somebody pushed the
    /// source branch to the target as it is, whose runs name the target; in Kanbrix after a
    /// rebase, where only the time tells the sides of the merge apart.
    fn after_merge(&self, run: &Run) -> bool {
        let is = |commit: &Option<String>| commit.as_deref() == Some(run.commit.as_str());
        self.is_pull
            && is(&self.merge_commit)
            && match self.origin.source {
                Source::Github => {
                    !is(&self.commit)
                        || self.target.as_ref().is_some_and(|(branch, repository)| {
                            run.branch.as_deref() == Some(branch.as_str())
                                && run.head_repository == *repository
                        })
                }
                Source::Kanbrix => self.merged_at.is_none_or(|merged| run.created_at >= merged),
            }
    }

    /// The state of the newest run of each workflow and event at the newest commit before the
    /// merge. Without knowing that commit, it is the one of the newest run that is listed with
    /// the item, which is at `index`, or is at its commit.
    fn state(&self, index: usize, runs: &[Run], listed: &[Listed]) -> Option<&'static str> {
        let before = |run: &&Run| self.rank(run).is_some() && !self.after_merge(run);
        let newest = self.newest.as_deref().or_else(|| {
            let listed = listed
                .iter()
                .filter(|listed| {
                    listed.item == index || self.commit.as_ref() == Some(&listed.run.commit)
                })
                .map(|listed| listed.run)
                .filter(before);
            Some(listed.max_by_key(|run| run.created_at)?.commit.as_str())
        })?;
        let mut workflows: HashMap<&str, &Run> = HashMap::new();
        for run in runs
            .iter()
            .filter(before)
            .filter(|run| run.commit == newest)
        {
            let entry = workflows.entry(&run.workflow_key).or_insert(run);
            if run.precedence() > entry.precedence() {
                *entry = run;
            }
        }
        let any = |states: &[&str]| {
            workflows
                .values()
                .any(|run| states.contains(&run.state.as_str()))
        };
        if any(&["failure"]) {
            Some("failure")
        } else if any(&["running", "queued", "action_required"]) {
            Some("running")
        } else {
            any(&["success"]).then_some("success")
        }
    }
}

impl Run {
    /// Which of two runs of a workflow stands for it: one that was not skipped, then the newer.
    fn precedence(&self) -> (bool, DateTime<Utc>, i64, &str) {
        (
            self.state != "skipped",
            self.created_at,
            self.number,
            &self.id,
        )
    }
}

/// A run that is listed, with its item.
struct Listed<'a> {
    item: usize,
    after_merge: bool,
    run: &'a Run,
}

/// A GitHub repository of a linked item.
#[derive(FromRow)]
struct Repository {
    id: Uuid,
    github_id: i64,
    full_name: String,
    url: String,
    default_branch: String,
    /// A token reads it.
    token: bool,
    /// Nothing is asked for: GitHub refuses that token, no longer shows it the repository, or
    /// does not let it read the pull requests, which come first.
    unread: bool,
    done: bool,
    runs_error: Option<String>,
    has_runs: bool,
}

impl Repository {
    fn missing(&self) -> Option<Missing> {
        let reason = match self.runs_error.as_deref() {
            Some("actions") => "permission",
            Some(_) => "failed",
            None if self.token && !self.done && self.unread => "failed",
            None if self.token && !self.done => "loading",
            None if !self.token && !self.has_runs => "not_asked",
            None => return None,
        };
        Some(Missing {
            repository: self.full_name.clone(),
            reason,
        })
    }
}

/// The builds of the linked branches and pull requests, and sets the build state of each.
/// `repositories` are the Kanbrix repositories that the reader may open.
pub(super) async fn add(
    conn: &mut PgConnection,
    workspace: Uuid,
    repositories: &[local::Repository],
    branches: &mut [Branch],
    pull_requests: &mut [PullRequest],
    without_pull: &WithoutPull,
) -> Result<Builds, AppError> {
    let github = github_repositories(conn, workspace, branches, pull_requests).await?;
    let mut items = items(&github, repositories, branches, pull_requests, without_pull);
    mark_targets(conn, &mut items).await?;
    let mut runs = github_runs(conn, &items).await?;
    runs.extend(kanbrix_runs(conn, &items).await?);

    let listed = choose(&items, &runs);
    for (index, item) in items.iter().enumerate() {
        let state = item.state(index, &runs, &listed);
        if item.is_pull {
            pull_requests[item.of].build_state = state;
        } else {
            branches[item.of].build_state = state;
        }
    }

    let builds = listed
        .iter()
        .map(|listed| build(&items[listed.item], listed, &github))
        .collect();
    let mut missing: Vec<Missing> = github.iter().filter_map(Repository::missing).collect();
    missing.sort_by(|a, b| a.repository.cmp(&b.repository));
    Ok(Builds { builds, missing })
}

/// The linked pull requests, in their order, and then the linked branches.
fn items(
    github: &[Repository],
    repositories: &[local::Repository],
    branches: &[Branch],
    pull_requests: &[PullRequest],
    without_pull: &WithoutPull,
) -> Vec<Item> {
    // Of each repository that has linked items: its id, default branch and head repository.
    let mut known: HashMap<(&'static str, String), (Uuid, &str, Option<i64>)> = HashMap::new();
    for repository in github {
        known.insert(
            (Source::Github.as_str(), repository.github_id.to_string()),
            (
                repository.id,
                &repository.default_branch,
                Some(repository.github_id),
            ),
        );
    }
    for repository in repositories {
        known.insert(
            (Source::Kanbrix.as_str(), repository.id.to_string()),
            (repository.id, &repository.default_branch, None),
        );
    }
    let find = |origin: &Origin| {
        known
            .get(&(origin.source.as_str(), origin.repository_ref.clone()))
            .copied()
    };

    let mut items = Vec::new();
    for (of, pull) in pull_requests.iter().enumerate() {
        let Some((repository, default_branch, own)) = find(&pull.origin) else {
            continue;
        };
        // Kanbrix's runs tell no head repository: all are of the repository itself.
        let (head, kanbrix) = match pull.origin.source {
            Source::Github => (pull.head_repository, false),
            Source::Kanbrix => (None, true),
        };
        let branch_has_them = head == own
            && without_pull.contains(&(
                pull.origin.source.as_str(),
                pull.origin.repository_ref.clone(),
                pull.source_branch.clone(),
            ));
        // Of Kanbrix's, the time of the merge tells which runs are the branch's.
        let by_name = (kanbrix || (head.is_some() && !branch_has_them))
            && pull.source_branch != default_branch;
        items.push(Item {
            repository,
            origin: pull.origin.clone(),
            is_pull: true,
            of,
            pull_request: Some(pull.number),
            commit: pull.head_commit.clone(),
            merge_commit: pull.merge_commit.clone(),
            merged_at: pull.merged_at,
            source: by_name.then(|| (pull.source_branch.clone(), head)),
            target: Some((pull.target_branch.clone(), own)),
            shared: false,
            // Kanbrix keeps the head of when the pull request was opened.
            newest: pull.head_commit.clone().filter(|_| !kanbrix),
        });
    }
    for (of, branch) in branches.iter().enumerate() {
        let Some((repository, default_branch, own)) = find(&branch.origin) else {
            continue;
        };
        items.push(Item {
            repository,
            origin: branch.origin.clone(),
            is_pull: false,
            of,
            pull_request: branch.pull_request,
            commit: branch.commit.clone(),
            merge_commit: None,
            merged_at: None,
            source: Some((branch.name.clone(), own)),
            target: None,
            shared: branch.name == default_branch,
            newest: branch.commit.clone(),
        });
    }
    items
}

/// The runs to list, newest first: each run with the item that it belongs to most strongly,
/// and of each item, side of the merge and workflow only one.
fn choose<'a>(items: &[Item], runs: &'a [Run]) -> Vec<Listed<'a>> {
    let shown: HashSet<(Uuid, i64)> = items
        .iter()
        .filter(|item| !item.is_pull)
        .filter_map(|item| Some((item.repository, item.pull_request?)))
        .collect();
    let mut chosen: HashMap<(usize, bool, &str), &Run> = HashMap::new();
    for run in runs {
        let owner = items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                let rank = item.rank(run)?;
                // A run by name that fits several pull requests goes to the one that was
                // merged first after it, and to one that is not merged only without such.
                let merged = item.merged_at.filter(|_| rank == 2);
                // Otherwise, of pull requests from one branch, the one that the branch shows.
                let other = item
                    .pull_request
                    .is_none_or(|number| !shown.contains(&(item.repository, number)));
                Some((rank, merged.is_none(), merged, other, index))
            })
            .min();
        let Some((.., index)) = owner else {
            continue;
        };
        let after = items[index].after_merge(run);
        let entry = chosen
            .entry((index, after, run.workflow_key.as_str()))
            .or_insert(run);
        if run.precedence() > entry.precedence() {
            *entry = run;
        }
    }

    let mut listed: Vec<Listed> = chosen
        .into_iter()
        .map(|((item, after_merge, _), run)| Listed {
            item,
            after_merge,
            run,
        })
        .collect();
    listed.sort_by(|a, b| {
        let repository = |listed: &Listed| &items[listed.item].origin.repository;
        b.run
            .created_at
            .cmp(&a.run.created_at)
            .then_with(|| repository(a).cmp(repository(b)))
            .then_with(|| b.run.number.cmp(&a.run.number))
            .then_with(|| a.run.id.cmp(&b.run.id))
    });
    listed
}

/// A listed run as the answer has it.
fn build(item: &Item, listed: &Listed, github: &[Repository]) -> Build {
    let run = listed.run;
    let url = github
        .iter()
        .find(|repository| item.origin.source == Source::Github && repository.id == item.repository)
        .and_then(|repository| {
            repository_page(&repository.url, "actions", ["runs", run.id.as_str()])
        });
    Build {
        origin: item.origin.clone(),
        id: run.id.clone(),
        workflow: run.workflow.clone(),
        title: run.title.clone(),
        number: run.number,
        event: run.event.clone(),
        branch: run.branch.clone(),
        commit: run.commit.clone(),
        state: run.state.clone(),
        after_merge: listed.after_merge,
        pull_request: item.pull_request,
        started_at: run.started_at,
        finished_at: run.finished_at,
        url,
    }
}

/// Where the branch of an item is one that pull requests go into, takes it from a pull
/// request and marks a branch as shared.
async fn mark_targets(conn: &mut PgConnection, items: &mut [Item]) -> Result<(), AppError> {
    for (source, table) in [
        (Source::Github, "github_pull_requests"),
        (Source::Kanbrix, "pull_requests"),
    ] {
        let sources: Vec<(Uuid, String)> = items
            .iter()
            .filter(|item| item.origin.source == source)
            .filter_map(|item| Some((item.repository, item.source.as_ref()?.0.clone())))
            .collect();
        if sources.is_empty() {
            continue;
        }
        let mut query = QueryBuilder::<Postgres>::new(format!(
            "SELECT DISTINCT repository_id, target_branch FROM {table} WHERE "
        ));
        push_in(
            &mut query,
            "repository_id",
            sources.iter().map(|(repository, _)| *repository),
        );
        query.push(" AND ");
        push_in(
            &mut query,
            "target_branch",
            sources.iter().map(|(_, branch)| branch.clone()),
        );
        let targets: HashSet<(Uuid, String)> = query
            .build_query_as()
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .collect();
        for item in items.iter_mut() {
            if item
                .source
                .as_ref()
                .is_some_and(|(branch, _)| targets.contains(&(item.repository, branch.clone())))
            {
                if item.is_pull {
                    item.source = None;
                } else {
                    item.shared = true;
                }
            }
        }
    }
    Ok(())
}

/// The GitHub repositories of the linked items.
async fn github_repositories(
    conn: &mut PgConnection,
    workspace: Uuid,
    branches: &[Branch],
    pull_requests: &[PullRequest],
) -> Result<Vec<Repository>, AppError> {
    let ids: HashSet<i64> = branches
        .iter()
        .map(|branch| &branch.origin)
        .chain(pull_requests.iter().map(|pull| &pull.origin))
        .filter(|origin| origin.source == Source::Github)
        .filter_map(|origin| origin.repository_ref.parse().ok())
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Postgres>::new(
        "SELECT r.id, r.github_id, r.full_name, r.url, r.default_branch,
                r.node_id IS NOT NULL AS token,
                (c.token_error IS NOT NULL
                 OR COALESCE(r.sync_error = 'gone', FALSE)
                 OR COALESCE(r.sync_error = 'pull_requests', FALSE)
                    AND r.history_done_at IS NULL) AS unread,
                r.runs_done_at IS NOT NULL AS done,
                r.runs_error,
                EXISTS(SELECT 1 FROM github_runs g WHERE g.repository_id = r.id) AS has_runs
         FROM github_repositories r JOIN github_connections c ON c.id = r.connection_id
         WHERE r.workspace_id = ",
    );
    query.push_bind(workspace).push(" AND ");
    push_in(&mut query, "r.github_id", ids.into_iter());
    Ok(query.build_query_as().fetch_all(conn).await?)
}

/// What is asked of the runs of one repository.
#[derive(Default)]
struct Wanted {
    commits: HashSet<String>,
    branches: HashSet<String>,
    heads: HashSet<i64>,
    merges: HashSet<DateTime<Utc>>,
}

/// By repository, what the items of one source ask for.
fn wanted(items: &[Item], source: Source) -> HashMap<Uuid, Wanted> {
    let mut wanted: HashMap<Uuid, Wanted> = HashMap::new();
    for item in items.iter().filter(|item| item.origin.source == source) {
        let entry = wanted.entry(item.repository).or_default();
        entry
            .commits
            .extend(item.commit.iter().chain(&item.merge_commit).cloned());
        entry.merges.extend(item.merged_at);
        if let Some((branch, head)) = &item.source {
            entry.branches.insert(branch.clone());
            entry.heads.extend(*head);
        }
    }
    wanted
}

#[derive(FromRow)]
struct GithubRun {
    repository_id: Uuid,
    run_id: i64,
    workflow_id: i64,
    workflow: String,
    title: Option<String>,
    number: i64,
    event: String,
    branch: Option<String>,
    head_repository_id: Option<i64>,
    commit_id: String,
    state: String,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
}

/// The runs that can be listed: the newest of each workflow and event among those that the
/// items cannot tell apart, so that no more are read however many are stored.
async fn github_runs(conn: &mut PgConnection, items: &[Item]) -> Result<Vec<Run>, AppError> {
    let wanted = wanted(items, Source::Github);
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let commits: HashSet<&String> = wanted.values().flat_map(|w| &w.commits).collect();
    let branches: HashSet<&String> = wanted.values().flat_map(|w| &w.branches).collect();
    let mut query = QueryBuilder::<Postgres>::new(
        "SELECT repository_id, run_id, workflow_id, workflow, title, number, event, branch,
                head_repository_id, commit_id, state, created_at, started_at, updated_at
         FROM github_runs
         JOIN (SELECT repository_id, run_id, ROW_NUMBER() OVER (
                   PARTITION BY repository_id, workflow_id, event, head_repository_id,
                       state = 'skipped', ",
    );
    push_position(&mut query, "commit_id", commits.into_iter().cloned());
    query.push(", ");
    push_position(&mut query, "branch", branches.into_iter().cloned());
    query.push(", ");
    push_merges_passed(&mut query, &wanted);
    query.push(
        " ORDER BY created_at DESC, number DESC, run_id DESC) AS place
               FROM github_runs WHERE ",
    );
    for (index, (repository, wanted)) in wanted.iter().enumerate() {
        query.push(if index == 0 { "" } else { " OR " });
        query.push("(repository_id = ").push_bind(*repository);
        query.push(" AND (");
        push_in(&mut query, "commit_id", wanted.commits.iter().cloned());
        query.push(" OR (");
        push_in(&mut query, "branch", wanted.branches.iter().cloned());
        query.push(" AND ");
        push_in(
            &mut query,
            "head_repository_id",
            wanted.heads.iter().copied(),
        );
        query.push(")))");
    }
    query.push(") AS newest USING (repository_id, run_id) WHERE place = 1");
    let rows: Vec<GithubRun> = query.build_query_as().fetch_all(conn).await?;
    Ok(rows
        .into_iter()
        .map(|run| Run {
            repository: run.repository_id,
            id: run.run_id.to_string(),
            workflow_key: format!("{}\n{}", run.workflow_id, run.event),
            workflow: run.workflow,
            title: run.title,
            number: run.number,
            event: run.event,
            branch: run.branch,
            head_repository: run.head_repository_id,
            commit: run.commit_id,
            finished_at: (!["queued", "running", "action_required"].contains(&run.state.as_str()))
                .then_some(run.updated_at),
            state: run.state,
            created_at: run.created_at,
            started_at: run.started_at,
        })
        .collect())
}

#[derive(FromRow)]
struct KanbrixRun {
    repository_id: Uuid,
    id: Uuid,
    run_number: i32,
    workflow_name: String,
    workflow_path: String,
    event: String,
    git_ref: String,
    commit_sha: String,
    status: String,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
}

/// As `github_runs`, of Kanbrix's own Actions. A ref is a branch with or without
/// `refs/heads/`.
async fn kanbrix_runs(conn: &mut PgConnection, items: &[Item]) -> Result<Vec<Run>, AppError> {
    let wanted = wanted(items, Source::Kanbrix);
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let refs = |branches: &mut dyn Iterator<Item = &String>| -> Vec<String> {
        branches
            .flat_map(|branch| [branch.clone(), format!("refs/heads/{branch}")])
            .collect()
    };
    let commits: HashSet<&String> = wanted.values().flat_map(|w| &w.commits).collect();
    let mut query = QueryBuilder::<Postgres>::new(
        "SELECT repository_id, id, run_number, workflow_name, workflow_path, event, git_ref,
                commit_sha, status, created_at, started_at, completed_at
         FROM ci_workflow_runs
         JOIN (SELECT id, ROW_NUMBER() OVER (
                   PARTITION BY repository_id, workflow_path, workflow_name, event, ",
    );
    push_position(&mut query, "commit_sha", commits.into_iter().cloned());
    query.push(", ");
    push_position(
        &mut query,
        "git_ref",
        refs(&mut wanted.values().flat_map(|w| &w.branches)).into_iter(),
    );
    query.push(", ");
    push_merges_passed(&mut query, &wanted);
    query.push(
        " ORDER BY created_at DESC, run_number DESC) AS place
               FROM ci_workflow_runs WHERE ",
    );
    for (index, (repository, wanted)) in wanted.iter().enumerate() {
        query.push(if index == 0 { "" } else { " OR " });
        query.push("(repository_id = ").push_bind(*repository);
        query.push(" AND (");
        push_in(&mut query, "commit_sha", wanted.commits.iter().cloned());
        query.push(" OR ");
        push_in(
            &mut query,
            "git_ref",
            refs(&mut wanted.branches.iter()).into_iter(),
        );
        query.push("))");
    }
    query.push(") AS newest USING (id) WHERE place = 1");
    let rows: Vec<KanbrixRun> = query.build_query_as().fetch_all(conn).await?;
    Ok(rows
        .into_iter()
        .map(|run| {
            // A run that was started for a commit has no branch.
            let branch = match run.git_ref.strip_prefix("refs/heads/") {
                Some(branch) => Some(branch.to_string()),
                None => Some(run.git_ref)
                    .filter(|name| !name.starts_with("refs/") && *name != run.commit_sha),
            };
            Run {
                repository: run.repository_id,
                id: run.id.to_string(),
                workflow_key: format!(
                    "{}\n{}\n{}",
                    run.workflow_path, run.workflow_name, run.event
                ),
                workflow: run.workflow_name,
                title: None,
                number: run.run_number.into(),
                event: run.event,
                branch,
                head_repository: None,
                commit: run.commit_sha,
                state: match run.status.as_str() {
                    "in_progress" => "running".to_string(),
                    _ => run.status,
                },
                created_at: run.created_at,
                started_at: run.started_at,
                finished_at: run.completed_at,
            }
        })
        .collect())
}

/// How many of the items' merges a run was created after, as whether it was created before
/// a merge decides which items it can belong to.
fn push_merges_passed(query: &mut QueryBuilder<Postgres>, wanted: &HashMap<Uuid, Wanted>) {
    let merges: HashSet<DateTime<Utc>> = wanted.values().flat_map(|w| &w.merges).copied().collect();
    query.push("0");
    for merged in merges {
        query.push(" + CASE WHEN created_at >= ").push_bind(merged);
        query.push(" THEN 1 ELSE 0 END");
    }
}

/// The place of the column's value among `values`, or 0. Telling runs apart by a number
/// costs far less than by the text when thousands are sorted.
fn push_position(
    query: &mut QueryBuilder<Postgres>,
    column: &str,
    values: impl Iterator<Item = String>,
) {
    let mut values = values.peekable();
    if values.peek().is_none() {
        query.push("0");
        return;
    }
    query.push("CASE ").push(column);
    for (place, value) in values.enumerate() {
        query.push(" WHEN ").push_bind(value);
        query.push(format!(" THEN {}", place + 1));
    }
    query.push(" ELSE 0 END");
}

/// `column IN (...)`, or `FALSE` without a value.
fn push_in<T>(query: &mut QueryBuilder<Postgres>, column: &str, values: impl Iterator<Item = T>)
where
    T: for<'q> sqlx::Encode<'q, Postgres> + sqlx::Type<Postgres> + Send + 'static,
{
    let mut values = values.peekable();
    if values.peek().is_none() {
        query.push("FALSE");
        return;
    }
    query.push(column).push(" IN (");
    let mut list = query.separated(", ");
    for value in values {
        list.push_bind(value);
    }
    list.push_unseparated(")");
}
