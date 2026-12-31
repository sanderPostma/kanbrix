//! The builds (runs of Actions) of the repositories: how they are stored, from a message or an
//! answer, and how they are asked for.
//!
//! Builds have a schedule of their own, `runs_next_at`, and a round asks for them only after
//! the pull requests of all repositories. It stops as soon as a repository is due for pull
//! requests or its time is up, and near the limit of REST only the builds wait. A turn of
//! builds asks for the newest ones and for those that have not ended, every five minutes, or
//! hourly while messages tell of builds; once an hour for those of the last week, as one can
//! be run again; and for older ones back to the chosen date, in turns that follow each other
//! closely. The older ones have failures and pauses of their own, and are read also when the
//! rest of a turn failed. The repository whose last turn of builds is longest ago comes first,
//! and an interrupted reading of the week or the history goes on where it was.
//!
//! An answer about a run that is older, by its attempt and then its change, than what is stored
//! is not taken. Nor does a run that has ended wait or run again within the same second.

use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

use chrono::{DateTime, TimeDelta, Utc};
use sqlx::{FromRow, PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;

use super::{
    client::{Answer, Failure, RunAnswer, RunFilter},
    connections::SHORTEST_PAUSE,
    store::{clean, once, MAX_BRANCH_CHARS},
    sync::{
        database_time, is_about_the_data, mark_columns, Claim, Marks, Stop, AFTER_DENIED,
        FAILED_AFTER, HISTORY_PAGES, OVERLAP, PAUSES,
    },
    worker::{describe, tell},
};
use crate::{common::error::AppError, domain::development::keys::IssueKey};

const PAGE: u8 = 50;
/// GitHub gives no more than 1,000 results of one search.
const SEARCH_PAGES: usize = 1000 / PAGE as usize;
/// The most runs that have not ended that are asked for one by one in a turn.
const ASKED_ALONE: usize = 20;
/// The most pages of the runs of the last week in one turn; the next one goes on.
const WEEK_PAGES: usize = 2 * SEARCH_PAGES;
/// How far back runs are asked for again, as one can be run again.
const WEEK: TimeDelta = TimeDelta::days(7);

/// The pause between the newest runs and those that have not ended, and the same while
/// messages tell of builds.
const EVERY: TimeDelta = TimeDelta::minutes(5);
const EVERY_WITH_MESSAGES: TimeDelta = TimeDelta::hours(1);
/// How long ago the last week was asked for, at least, when it is asked for again: a little
/// less than the hour, so that an hourly turn that comes early does not wait for the next.
const WEEK_EVERY: TimeDelta = TimeDelta::minutes(55);
/// The next turn while history is left.
const WHILE_LOADING: TimeDelta = TimeDelta::seconds(5);
/// The most runs in a row that GitHub does not answer about before no more are asked for.
const UNANSWERED: usize = 3;

/// The condition on `github_repositories r` for builds that are due.
macro_rules! builds_due {
    () => {
        "r.enabled AND r.node_id IS NOT NULL AND r.history_done_at IS NOT NULL
         AND (r.sync_error IS NULL OR r.sync_error <> 'gone')
         AND (r.runs_next_at IS NULL OR r.runs_next_at <= NOW())"
    };
}
pub(super) use builds_due;

/// Whether messages tell of the builds of `github_repositories r`: one did lately, the webhook
/// is still there, and none was missed lately.
macro_rules! builds_told {
    () => {
        "COALESCE(r.runs_event_at > NOW() - INTERVAL '1 day', FALSE)
         AND COALESCE(r.missed_at <= NOW() - INTERVAL '1 day', TRUE)
         AND EXISTS (SELECT 1 FROM github_connections w
                     WHERE w.id = r.connection_id AND w.webhook_secret IS NOT NULL)"
    };
}

/// The lengths of the columns for the name of a workflow and of an event.
const MAX_WORKFLOW_CHARS: usize = 255;
const MAX_EVENT_CHARS: usize = 64;

/// A repository whose builds are due, and how far they are read.
#[derive(FromRow)]
struct Reading {
    #[sqlx(flatten)]
    marks: Marks,
    github_id: i64,
    full_name: String,
    sync_error: Option<String>,
    synced_at: Option<DateTime<Utc>>,
    next_sync_at: Option<DateTime<Utc>>,
    runs_etag: Option<String>,
    runs_newest_at: Option<DateTime<Utc>>,
    runs_oldest_at: Option<DateTime<Utc>>,
    runs_history_page: i32,
    runs_done_at: Option<DateTime<Utc>>,
    runs_checked_at: Option<DateTime<Utc>>,
    runs_week_until: Option<DateTime<Utc>>,
    runs_week_page: i32,
    runs_listed_at: Option<DateTime<Utc>>,
    runs_turn_at: Option<DateTime<Utc>>,
    told: bool,
    runs_attempts: i32,
    runs_history_attempts: i32,
    runs_history_next_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
}

impl Reading {
    /// The pause between two readings of the newest runs.
    fn every(&self) -> TimeDelta {
        if self.told {
            EVERY_WITH_MESSAGES
        } else {
            EVERY
        }
    }

    /// Whether GitHub not showing the list can only mean that the token may not see it: the
    /// repository was there for the pull requests since the last turn of the builds, also when
    /// another permission is missing.
    fn shown_since(&self) -> bool {
        !matches!(self.sync_error.as_deref(), Some("gone" | "failed"))
            && self
                .synced_at
                .is_some_and(|synced| self.runs_turn_at.is_none_or(|turn| synced > turn))
    }
}

/// What decides which items a run can belong to.
struct Touched {
    commit: String,
    branch: Option<String>,
    head_repository: Option<i64>,
}

#[derive(FromRow)]
struct Stored {
    run_id: i64,
    attempt: i32,
    updated_at: DateTime<Utc>,
    state: String,
    title: Option<String>,
}

/// Stores the runs, and returns the issue keys of the linked items that a new or changed one
/// can belong to. The caller holds the lock on the repository.
pub(super) async fn store(
    connection: &mut PgConnection,
    repository: Uuid,
    runs: &[RunAnswer],
) -> Result<Vec<IssueKey>, AppError> {
    if runs.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = QueryBuilder::<Postgres>::new(
        "SELECT run_id, attempt, updated_at, state, title FROM github_runs
         WHERE repository_id = ",
    );
    query.push_bind(repository).push(" AND run_id IN (");
    let mut list = query.separated(", ");
    for run in runs {
        list.push_bind(run.id);
    }
    list.push_unseparated(")");
    let stored: HashMap<i64, Stored> = query
        .build_query_as::<Stored>()
        .fetch_all(&mut *connection)
        .await?
        .into_iter()
        .map(|run| (run.run_id, run))
        .collect();

    let mut changed = Vec::new();
    // Runs that are only noted as told of.
    let mut same = Vec::new();
    for run in runs {
        let title = run.title.as_deref().map(clean);
        if stored.get(&run.id).is_some_and(|before| {
            let was = (before.attempt, before.updated_at);
            let is = (run.attempt, run.updated_at);
            // Times have whole seconds, so a run can be made and end within one.
            let waits_again = ended(&before.state) && !ended(run.state);
            was > is
                || (was == is
                    && (waits_again || (before.state == run.state && before.title == title)))
        }) {
            same.push(run.id);
            continue;
        }
        let branch = run
            .branch
            .as_deref()
            .map(clean)
            .filter(|branch| branch.chars().count() <= MAX_BRANCH_CHARS);
        sqlx::query(
            "INSERT INTO github_runs
                 (repository_id, run_id, workflow_id, workflow, title, number, attempt, event,
                  branch, head_repository_id, commit_id, state, created_at, started_at,
                  updated_at, asked_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, NOW())
             ON CONFLICT (repository_id, run_id) DO UPDATE SET
                 workflow_id = EXCLUDED.workflow_id, workflow = EXCLUDED.workflow,
                 title = EXCLUDED.title, number = EXCLUDED.number, attempt = EXCLUDED.attempt,
                 event = EXCLUDED.event, branch = EXCLUDED.branch,
                 head_repository_id = EXCLUDED.head_repository_id,
                 commit_id = EXCLUDED.commit_id, state = EXCLUDED.state,
                 created_at = EXCLUDED.created_at, started_at = EXCLUDED.started_at,
                 updated_at = EXCLUDED.updated_at, asked_at = EXCLUDED.asked_at",
        )
        .bind(repository)
        .bind(run.id)
        .bind(run.workflow_id)
        .bind(cut(&run.workflow, MAX_WORKFLOW_CHARS))
        .bind(&title)
        .bind(run.number)
        .bind(run.attempt)
        .bind(cut(&run.event, MAX_EVENT_CHARS))
        .bind(&branch)
        .bind(run.head_repository)
        .bind(&run.commit)
        .bind(run.state)
        .bind(run.created_at)
        .bind(run.started_at)
        .bind(run.updated_at)
        .execute(&mut *connection)
        .await?;
        changed.push(Touched {
            commit: run.commit.clone(),
            branch,
            head_repository: run.head_repository,
        });
    }
    mark_asked(connection, repository, &same).await?;
    keys_of(connection, repository, &changed).await
}

fn cut(text: &str, most: usize) -> String {
    clean(text).chars().take(most).collect()
}

fn ended(state: &str) -> bool {
    !matches!(state, "queued" | "running")
}

async fn mark_asked(
    connection: &mut PgConnection,
    repository: Uuid,
    runs: &[i64],
) -> Result<(), sqlx::Error> {
    if runs.is_empty() {
        return Ok(());
    }
    let mut query = QueryBuilder::<Postgres>::new(
        "UPDATE github_runs SET asked_at = NOW() WHERE repository_id = ",
    );
    query.push_bind(repository).push(" AND run_id IN (");
    let mut list = query.separated(", ");
    for run in runs {
        list.push_bind(*run);
    }
    list.push_unseparated(")");
    query.build().execute(connection).await?;
    Ok(())
}

/// Removes a run that GitHub no longer has, and returns the keys as `store` does. One that has
/// ended since it was asked for stays: a message told of it later than the answer.
async fn delete(
    connection: &mut PgConnection,
    repository: Uuid,
    run: i64,
) -> Result<Vec<IssueKey>, AppError> {
    let found: Option<(String, Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT commit_id, branch, head_repository_id FROM github_runs
         WHERE repository_id = $1 AND run_id = $2 AND state IN ('queued', 'running')",
    )
    .bind(repository)
    .bind(run)
    .fetch_optional(&mut *connection)
    .await?;
    let Some((commit, branch, head_repository)) = found else {
        return Ok(Vec::new());
    };
    sqlx::query("DELETE FROM github_runs WHERE repository_id = $1 AND run_id = $2")
        .bind(repository)
        .bind(run)
        .execute(&mut *connection)
        .await?;
    let touched = Touched {
        commit,
        branch,
        head_repository,
    };
    keys_of(connection, repository, &[touched]).await
}

#[derive(FromRow)]
struct Pull {
    number: i64,
    source_branch: String,
    head_id: Option<String>,
    head_repository_id: Option<i64>,
    merge_commit_id: Option<String>,
}

/// The keys that link the pull requests and branches that one of the runs can belong to: by
/// its commit, or by its branch in the same head repository, unless that is the default branch
/// or one that pull requests go into.
async fn keys_of(
    connection: &mut PgConnection,
    repository: Uuid,
    runs: &[Touched],
) -> Result<Vec<IssueKey>, AppError> {
    if runs.is_empty() {
        return Ok(Vec::new());
    }
    let (own, default_branch): (i64, String) =
        sqlx::query_as("SELECT github_id, default_branch FROM github_repositories WHERE id = $1")
            .bind(repository)
            .fetch_one(&mut *connection)
            .await?;
    let commits: HashSet<&str> = runs.iter().map(|run| run.commit.as_str()).collect();
    let mut branches: HashSet<(&str, i64)> = runs
        .iter()
        .filter_map(|run| Some((run.branch.as_deref()?, run.head_repository?)))
        .filter(|(branch, _)| *branch != default_branch)
        .collect();
    if !branches.is_empty() {
        let mut query = QueryBuilder::<Postgres>::new(
            "SELECT DISTINCT target_branch FROM github_pull_requests WHERE repository_id = ",
        );
        query.push_bind(repository).push(" AND target_branch IN (");
        push_list(&mut query, branches.iter().map(|(branch, _)| *branch));
        let targets: HashSet<String> = query
            .build_query_scalar()
            .fetch_all(&mut *connection)
            .await?
            .into_iter()
            .collect();
        branches.retain(|(branch, _)| !targets.contains(*branch));
    }
    let names: HashSet<&str> = branches.iter().map(|(branch, _)| *branch).collect();

    let mut query = QueryBuilder::<Postgres>::new(
        "SELECT number, source_branch, head_id, head_repository_id, merge_commit_id
         FROM github_pull_requests WHERE repository_id = ",
    );
    query.push_bind(repository).push(" AND (head_id IN (");
    push_list(&mut query, commits.iter().copied());
    query.push(" OR merge_commit_id IN (");
    push_list(&mut query, commits.iter().copied());
    if !names.is_empty() {
        query.push(" OR source_branch IN (");
        push_list(&mut query, names.iter().copied());
    }
    query.push(")");
    let pulls: Vec<Pull> = query.build_query_as().fetch_all(&mut *connection).await?;
    let of_a_run = |commit: &Option<String>| commit.as_deref().is_some_and(|c| commits.contains(c));
    let pulls: Vec<String> = pulls
        .into_iter()
        .filter(|pull| {
            of_a_run(&pull.head_id)
                || of_a_run(&pull.merge_commit_id)
                || pull
                    .head_repository_id
                    .is_some_and(|head| branches.contains(&(pull.source_branch.as_str(), head)))
        })
        .map(|pull| pull.number.to_string())
        .collect();

    let mut query = QueryBuilder::<Postgres>::new(
        "SELECT name, commit_id FROM github_branches WHERE repository_id = ",
    );
    query.push_bind(repository).push(" AND (commit_id IN (");
    push_list(&mut query, commits.iter().copied());
    if !names.is_empty() {
        query.push(" OR name IN (");
        push_list(&mut query, names.iter().copied());
    }
    query.push(")");
    let found: Vec<(String, Option<String>)> =
        query.build_query_as().fetch_all(&mut *connection).await?;
    let found: Vec<String> = found
        .into_iter()
        .filter(|(name, commit)| of_a_run(commit) || branches.contains(&(name.as_str(), own)))
        .map(|(name, _)| name)
        .collect();

    let mut keys = Vec::new();
    for (kind, items) in [("pull_request", pulls), ("branch", found)] {
        if items.is_empty() {
            continue;
        }
        // A key in the description only mentions an issue.
        let mut query = QueryBuilder::<Postgres>::new(
            "SELECT project_key, number FROM github_named_keys
             WHERE place <> 'description' AND repository_id = ",
        );
        query.push_bind(repository).push(" AND kind = ");
        query.push_bind(kind).push(" AND item IN (");
        push_list(&mut query, items.iter().map(String::as_str));
        let named: Vec<(String, i32)> = query.build_query_as().fetch_all(&mut *connection).await?;
        keys.extend(named.into_iter().map(|(project_key, number)| IssueKey {
            project_key,
            number,
        }));
    }
    Ok(once(keys))
}

/// The values of an `IN` list and the bracket that closes it.
fn push_list<'a>(query: &mut QueryBuilder<Postgres>, values: impl Iterator<Item = &'a str>) {
    let mut list = query.separated(", ");
    for value in values {
        list.push_bind(value.to_owned());
    }
    list.push_unseparated(")");
}

/// One page of an answer: what is read of it, and whether the list may go on.
struct Runs {
    items: Vec<RunAnswer>,
    more: bool,
}

impl Runs {
    /// The page with this number of an answer about the repository with GitHub's id
    /// `github_id`. Another one under its name gives no page.
    fn new(
        answer: (Vec<RunAnswer>, usize, bool),
        number: usize,
        repository: Uuid,
        github_id: i64,
    ) -> Result<Self, Stop> {
        let (items, skipped, more) = answer;
        if items.iter().any(|run| run.repository != Some(github_id)) {
            return Err(Stop::Elsewhere);
        }
        if skipped > 0 {
            tracing::warn!(
                repository = %repository,
                "{skipped} builds in GitHub's answer are left out"
            );
        }
        // GitHub names no page after the last one that it gives, although there is more.
        let last = number >= SEARCH_PAGES && items.len() + skipped >= usize::from(PAGE);
        Ok(Self {
            items,
            more: more || last,
        })
    }

    fn oldest(&self) -> Option<DateTime<Utc>> {
        self.items.iter().map(|run| run.created_at).min()
    }

    /// Those that the chosen history holds.
    fn since(&self, from: Option<DateTime<Utc>>) -> Vec<RunAnswer> {
        let kept = |run: &&RunAnswer| from.is_none_or(|from| run.created_at >= from);
        self.items.iter().filter(kept).cloned().collect()
    }
}

/// Where a search from the newest down goes on after a full page: before the oldest run of the
/// page, or on the next page when all of them are of one second. After the last page that
/// GitHub gives, before that second. `None` when there is no saying where.
fn next_search(
    repository: Uuid,
    until: Option<DateTime<Utc>>,
    page: usize,
    oldest: Option<DateTime<Utc>>,
) -> Option<(Option<DateTime<Utc>>, usize)> {
    match oldest {
        Some(oldest) if until.is_none_or(|until| oldest < until) => Some((Some(oldest), 1)),
        _ if page < SEARCH_PAGES => Some((until, page + 1)),
        _ => until.map(|until| {
            tracing::warn!(
                repository = %repository,
                "The builds of one second are more than GitHub gives: they cannot all be read"
            );
            (Some(until - TimeDelta::seconds(1)), 1)
        }),
    }
}

impl Claim<'_> {
    /// Asks for the builds of the repositories of the connection that are due, after all pull
    /// requests: first those that never had a turn, then by how long ago it was.
    pub(super) async fn builds_of_due(&mut self) -> Result<(), Stop> {
        let due: Vec<Uuid> = sqlx::query_scalar(concat!(
            "SELECT r.id FROM github_repositories r
             JOIN github_connections c ON c.id = r.connection_id
             WHERE r.connection_id = $1 AND c.token_error IS NULL AND ",
            builds_due!(),
            " ORDER BY r.runs_turn_at IS NOT NULL, r.runs_turn_at, r.id"
        ))
        .bind(self.id)
        .fetch_all(self.pool)
        .await?;
        for repository in due {
            match self.builds(repository).await {
                Ok(()) | Err(Stop::Dropped) => {}
                Err(stop) => return Err(stop),
            }
        }
        Ok(())
    }

    /// Before each request for builds: they give way to the pull requests and to the limit.
    async fn may_ask(&self) -> Result<(), Stop> {
        if self.rest_spent || Instant::now() >= self.ends {
            return Err(Stop::Later);
        }
        let pull_requests_due: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM github_repositories
             WHERE connection_id = $1 AND enabled AND node_id IS NOT NULL
               AND next_sync_at <= NOW()
             LIMIT 1",
        )
        .bind(self.id)
        .fetch_optional(self.pool)
        .await?;
        match pull_requests_due {
            Some(_) => Err(Stop::Later),
            None => Ok(()),
        }
    }

    /// As `answered`, and near the limit of REST the builds of all repositories of the
    /// connection wait until it starts anew. The answer is still taken. A used-up limit of
    /// REST makes only the builds wait too: GitHub counts that of GraphQL apart.
    async fn builds_answered<T>(
        &mut self,
        answer: Result<T, Failure>,
    ) -> Result<Result<T, Failure>, Stop> {
        if let Err(Failure::Limited { until }) = answer {
            if self.client.rest_used_up() {
                self.renew().await?;
                self.builds_wait_until(until).await?;
                return Err(Stop::Later);
            }
        }
        let answer = self.answered(answer).await?;
        let spent = self
            .spent_until()
            .filter(|_| self.client.limits_are_of_rest());
        if let Some(resets_at) = spent {
            self.builds_wait_until(resets_at).await?;
        }
        Ok(answer)
    }

    /// Lets the builds of all repositories of the connection wait until the limit of REST
    /// starts anew.
    async fn builds_wait_until(&mut self, resets_at: DateTime<Utc>) -> Result<(), Stop> {
        self.rest_spent = true;
        // The time may come from a clock that is behind the database's.
        let shortest = database_time(&mut *self.pool.acquire().await?).await? + SHORTEST_PAUSE;
        let mut transaction = self.held().await?;
        sqlx::query(
            "UPDATE github_repositories SET runs_next_at = $2
             WHERE connection_id = $1 AND enabled
               AND (runs_next_at IS NULL OR runs_next_at < $2)",
        )
        .bind(self.id)
        .bind(resets_at.max(shortest))
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    /// One turn of the builds of a repository.
    async fn builds(&mut self, id: Uuid) -> Result<(), Stop> {
        let reading: Option<Reading> = sqlx::query_as(concat!(
            "SELECT ",
            mark_columns!(),
            ", github_id, full_name, sync_error, synced_at, next_sync_at, runs_etag,
               runs_newest_at, runs_oldest_at, runs_history_page, runs_done_at,
               runs_checked_at, runs_week_until, runs_week_page, runs_listed_at,
               runs_turn_at, runs_attempts, runs_history_attempts, runs_history_next_at,
               NOW() AS now, ",
            builds_told!(),
            " AS told
             FROM github_repositories r WHERE r.id = $1 AND ",
            builds_due!()
        ))
        .bind(id)
        .fetch_optional(self.pool)
        .await?;
        let Some(mut reading) = reading else {
            return Ok(());
        };
        self.may_ask().await?;
        let mut transaction = self.locked(id, &reading.marks).await?;
        sqlx::query("UPDATE github_repositories SET runs_turn_at = $2 WHERE id = $1")
            .bind(id)
            .bind(reading.now)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;

        let list_due = reading
            .runs_listed_at
            .is_none_or(|listed| listed + reading.every() <= reading.now);
        // The first reading of the newest is that of the last week too.
        let week_due = reading.runs_newest_at.is_some()
            && reading
                .runs_checked_at
                .is_none_or(|checked| checked <= reading.now - WEEK_EVERY);
        // A failure that is only noted: its pause stands, and the older runs are read all
        // the same.
        let mut failed = false;
        if list_due || week_due {
            let read = self
                .recent_builds(id, &mut reading, list_due, week_due)
                .await;
            if let Err(stop) = read {
                self.builds_stopped(id, &reading, stop, false, false)
                    .await?;
                failed = true;
            }
        }
        // The history goes on from what the first reading of the newest found.
        let history_due = reading.runs_done_at.is_none()
            && reading.runs_newest_at.is_some()
            && reading
                .runs_history_next_at
                .is_none_or(|next| next <= reading.now);
        if history_due {
            if let Err(stop) = self.older_builds(id, &mut reading).await {
                self.builds_stopped(id, &reading, stop, true, failed)
                    .await?;
                failed = true;
            }
        }
        if failed {
            return Ok(());
        }
        self.schedule_builds(id, &mut reading).await
    }

    /// The newest runs and those that have not ended when `list_due`, and those of the last
    /// week when `week_due`. The newest count as read once they are stored: what is left of
    /// those that have not ended when the turn stops waits for the next reading of them.
    async fn recent_builds(
        &mut self,
        id: Uuid,
        reading: &mut Reading,
        list_due: bool,
        week_due: bool,
    ) -> Result<(), Stop> {
        if list_due {
            let listed = self.newest_builds(id, reading).await?;
            self.unended_builds(id, reading, &listed).await?;
        }
        if week_due {
            self.last_week(id, reading).await?;
        }
        let mut transaction = self.locked(id, &reading.marks).await?;
        sqlx::query(
            "UPDATE github_repositories
             SET runs_attempts = 0,
                 runs_error = CASE WHEN runs_history_attempts >= $2 THEN 'failed' END
             WHERE id = $1",
        )
        .bind(id)
        .bind(FAILED_AFTER)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        reading.runs_attempts = 0;
        Ok(())
    }

    async fn build_page(
        &mut self,
        id: Uuid,
        reading: &Reading,
        filter: RunFilter,
    ) -> Result<Runs, Stop> {
        self.may_ask().await?;
        let answer = self
            .client
            .runs(&reading.full_name, PAGE, &filter, None)
            .await;
        match self.builds_answered(answer).await?.map_err(Stop::Failed)? {
            Answer::Changed {
                value,
                skipped,
                more,
                ..
            } => Runs::new((value, skipped, more), filter.page, id, reading.github_id),
            // Without an ETag nothing is unchanged.
            Answer::Unchanged => Err(Stop::Failed(Failure::Invalid)),
        }
    }

    /// Reads the newest runs, page by page until one has nothing newer than what is known, or
    /// nothing that was not on the pages before. The first time only one page, from which the
    /// history goes on. So it does after `HISTORY_PAGES`: what is new since a long time may
    /// take longer than a round, and the history keeps its place between rounds. Notes when
    /// they were read, in the same transaction as the ETag or after all that it stands for.
    /// Returns the runs of these pages, none when the first one is unchanged: which runs it
    /// has is not stored.
    async fn newest_builds(
        &mut self,
        id: Uuid,
        reading: &mut Reading,
    ) -> Result<HashSet<i64>, Stop> {
        let asked_at = reading.now;
        let known = reading.runs_newest_at;
        let from = reading.marks.history_from();
        let mut filter = RunFilter::default();
        let mut etag = None;
        let mut newest = None;
        let mut listed = HashSet::new();
        loop {
            self.may_ask().await?;
            let former = reading.runs_etag.as_deref().filter(|_| filter.page == 1);
            let answer = self
                .client
                .runs(&reading.full_name, PAGE, &filter, former)
                .await;
            let page = match self.builds_answered(answer).await?.map_err(Stop::Failed)? {
                // The first page is as it was.
                Answer::Unchanged => {
                    let mut transaction = self.locked(id, &reading.marks).await?;
                    set_listed(&mut transaction, id, asked_at).await?;
                    transaction.commit().await?;
                    reading.runs_listed_at = Some(asked_at);
                    return Ok(listed);
                }
                Answer::Changed {
                    value,
                    skipped,
                    etag: new,
                    more,
                } => {
                    if filter.page == 1 {
                        etag = new;
                        newest = value.iter().map(|run| run.created_at).max();
                    }
                    Runs::new((value, skipped, more), filter.page, id, reading.github_id)?
                }
            };
            let mut new = false;
            for run in &page.items {
                new |= listed.insert(run.id);
            }
            let reached = known.is_some_and(|known| {
                !page.more
                    || !new
                    || page
                        .items
                        .iter()
                        .all(|run| run.created_at < known - OVERLAP)
            });
            let to_history = !reached && (known.is_none() || filter.page == HISTORY_PAGES);
            let done = reached || to_history;

            let mut transaction = self.locked(id, &reading.marks).await?;
            let keys = store(&mut transaction, id, &page.since(from)).await?;
            if done {
                // Never later than the question, so that a clock that is ahead loses nothing.
                let newest = newest.map(|newest: DateTime<Utc>| newest.min(asked_at));
                let newest = newest
                    .max(known)
                    .unwrap_or_else(|| asked_at - TimeDelta::days(1));
                sqlx::query(
                    "UPDATE github_repositories SET runs_etag = $2, runs_newest_at = $3
                     WHERE id = $1",
                )
                .bind(id)
                .bind(etag.as_deref())
                .bind(newest)
                .execute(&mut *transaction)
                .await?;
                set_listed(&mut transaction, id, asked_at).await?;
                reading.runs_newest_at = Some(newest);
                reading.runs_listed_at = Some(asked_at);
                if to_history {
                    let oldest = page.oldest().unwrap_or(asked_at);
                    let read = !page.more || from.is_some_and(|from| oldest < from);
                    reading.runs_oldest_at = Some(oldest);
                    reading.runs_history_page = 1;
                    sqlx::query(
                        "UPDATE github_repositories
                         SET runs_oldest_at = $2, runs_history_page = 1,
                             runs_done_at = CASE WHEN $3 THEN NOW() END, runs_checked_at = NOW()
                         WHERE id = $1",
                    )
                    .bind(id)
                    .bind(oldest)
                    .bind(read)
                    .execute(&mut *transaction)
                    .await?;
                    reading.runs_done_at = read.then_some(asked_at);
                }
            }
            tell(&mut transaction, self.workspace, &keys).await?;
            transaction.commit().await?;
            if done {
                return Ok(listed);
            }
            filter.page += 1;
        }
    }

    /// Asks one by one for stored runs that have not ended and were not just read, the longest
    /// unasked first. One that GitHub does not answer about waits for its turn again, and
    /// after several in a row no more are asked for.
    async fn unended_builds(
        &mut self,
        id: Uuid,
        reading: &Reading,
        listed: &HashSet<i64>,
    ) -> Result<(), Stop> {
        let waiting: Vec<i64> = sqlx::query_scalar(
            "SELECT run_id FROM github_runs
             WHERE repository_id = $1 AND state IN ('queued', 'running')
             ORDER BY asked_at, run_id LIMIT $2",
        )
        .bind(id)
        .bind(i64::try_from(ASKED_ALONE + listed.len()).unwrap_or(i64::MAX))
        .fetch_all(self.pool)
        .await?;
        let mut unanswered = 0;
        for run in waiting
            .into_iter()
            .filter(|run| !listed.contains(run))
            .take(ASKED_ALONE)
        {
            self.may_ask().await?;
            let answer = self.client.run(&reading.full_name, run).await;
            let answer = self.builds_answered(answer).await?;
            let mut transaction = self.locked(id, &reading.marks).await?;
            let mut failed = None;
            let keys = match answer {
                Ok(found) if found.repository != Some(reading.github_id) => {
                    return Err(Stop::Elsewhere)
                }
                Ok(found) => store(&mut transaction, id, &[found]).await?,
                Err(Failure::Gone) => delete(&mut transaction, id, run).await?,
                Err(failure) => {
                    mark_asked(&mut transaction, id, &[run]).await?;
                    failed = Some(failure);
                    Vec::new()
                }
            };
            tell(&mut transaction, self.workspace, &keys).await?;
            transaction.commit().await?;
            match failed {
                Some(Failure::Unavailable) => {
                    unanswered += 1;
                    if unanswered == UNANSWERED {
                        tracing::warn!(
                            repository = %id,
                            "GitHub does not answer about single builds"
                        );
                        break;
                    }
                }
                // One that cannot be read, or that alone is forbidden, is no reason to stop.
                None | Some(Failure::Invalid | Failure::Denied(_)) => unanswered = 0,
                Some(Failure::Moved) => return Err(Stop::Elsewhere),
                Some(failure) => return Err(Stop::Failed(failure)),
            }
        }
        Ok(())
    }

    /// Reads the runs of the last week again, from where an interrupted reading of them was.
    async fn last_week(&mut self, id: Uuid, reading: &Reading) -> Result<(), Stop> {
        let history_from = reading.marks.history_from();
        let from = Some(reading.now - WEEK).max(history_from);
        // A place that has left the week since is none.
        let (mut until, mut number) = match reading.runs_week_until {
            Some(until) if from.is_some_and(|from| until < from) => (None, 1),
            until => {
                let number = usize::try_from(reading.runs_week_page).unwrap_or(1);
                (until, number.max(1))
            }
        };
        for _ in 0..WEEK_PAGES {
            let filter = RunFilter {
                page: number,
                from,
                until,
            };
            let page = self.build_page(id, reading, filter).await?;
            let next = page
                .more
                .then(|| next_search(id, until, number, page.oldest()))
                .flatten()
                .filter(|&(until, _)| {
                    from.is_none_or(|from| until.is_none_or(|until| until >= from))
                });
            let done = next.is_none();
            (until, number) = next.unwrap_or((None, 1));

            let mut transaction = self.locked(id, &reading.marks).await?;
            let keys = store(&mut transaction, id, &page.since(history_from)).await?;
            sqlx::query(
                "UPDATE github_repositories
                 SET runs_week_until = $2, runs_week_page = $3,
                     runs_checked_at = CASE WHEN $4 THEN NOW() ELSE runs_checked_at END
                 WHERE id = $1",
            )
            .bind(id)
            .bind(until)
            .bind(i32::try_from(number).unwrap_or(1))
            .bind(done)
            .execute(&mut *transaction)
            .await?;
            tell(&mut transaction, self.workspace, &keys).await?;
            transaction.commit().await?;
            if done {
                break;
            }
        }
        Ok(())
    }

    /// Goes on with the history of the runs from the oldest one that is reached.
    async fn older_builds(&mut self, id: Uuid, reading: &mut Reading) -> Result<(), Stop> {
        let from = reading.marks.history_from();
        let mut until = reading.runs_oldest_at;
        let mut number = usize::try_from(reading.runs_history_page)
            .unwrap_or(1)
            .max(1);
        for _ in 0..HISTORY_PAGES {
            let filter = RunFilter {
                page: number,
                from,
                until,
            };
            let page = self.build_page(id, reading, filter).await?;
            let next = page
                .more
                .then(|| next_search(id, until, number, page.oldest()))
                .flatten()
                .filter(|&(until, _)| {
                    from.is_none_or(|from| until.is_none_or(|until| until >= from))
                });
            let done = next.is_none();
            if let Some(next) = next {
                (until, number) = next;
            }

            let mut transaction = self.locked(id, &reading.marks).await?;
            let keys = store(&mut transaction, id, &page.since(from)).await?;
            sqlx::query(
                "UPDATE github_repositories
                 SET runs_oldest_at = $2, runs_history_page = $3,
                     runs_done_at = CASE WHEN $4 THEN NOW() END,
                     runs_history_attempts = 0, runs_history_next_at = NULL,
                     runs_error = CASE WHEN runs_attempts >= $5 THEN 'failed' END
                 WHERE id = $1",
            )
            .bind(id)
            .bind(until)
            .bind(i32::try_from(number).unwrap_or(1))
            .bind(done)
            .bind(FAILED_AFTER)
            .execute(&mut *transaction)
            .await?;
            tell(&mut transaction, self.workspace, &keys).await?;
            transaction.commit().await?;
            reading.runs_history_attempts = 0;
            reading.runs_history_next_at = None;
            if done {
                reading.runs_done_at = Some(reading.now);
                break;
            }
        }
        Ok(())
    }

    /// Sets when the builds of a repository are due next, after a turn.
    async fn schedule_builds(&self, id: Uuid, reading: &mut Reading) -> Result<(), Stop> {
        // Near the limit, the time is set already.
        if self.rest_spent {
            return Ok(());
        }
        let mut transaction = self.locked(id, &reading.marks).await?;
        // The webhook may have been removed during the turn.
        reading.told = sqlx::query_scalar(concat!(
            "SELECT ",
            builds_told!(),
            " FROM github_repositories r WHERE r.id = $1"
        ))
        .bind(id)
        .fetch_one(&mut *transaction)
        .await?;
        let listed = reading
            .runs_listed_at
            .map_or(reading.now, |listed| listed + reading.every());
        let now = database_time(&mut transaction).await?;
        let next = match (reading.runs_done_at, reading.runs_history_next_at) {
            (Some(_), _) => listed,
            (None, None) => now + WHILE_LOADING,
            (None, Some(history)) => listed.min(history),
        };
        set_next(&mut transaction, id, next).await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Notes why the builds of a repository were not read, and when they are asked for again.
    /// `history` says that it was the older ones, whose failures are counted apart, and
    /// `paused` that a failure before has set the pause already. `Ok` when the turn may go
    /// on, `Stop::Dropped` when nothing more is to be asked about the repository.
    async fn builds_stopped(
        &self,
        id: Uuid,
        reading: &Reading,
        stop: Stop,
        history: bool,
        paused: bool,
    ) -> Result<(), Stop> {
        let failure = match stop {
            Stop::Failed(Failure::Denied(_)) => return self.builds_denied(id, reading).await,
            Stop::Failed(Failure::Gone) if reading.shown_since() => {
                return self.builds_denied(id, reading).await
            }
            // The next turn of the pull requests finds the repository, or its new name.
            Stop::Failed(Failure::Gone | Failure::Moved) | Stop::Elsewhere => {
                return self.builds_wait_for_pull_requests(id, reading).await
            }
            Stop::Failed(failure) => failure,
            Stop::Error(error) if is_about_the_data(&error) => {
                tracing::warn!(
                    repository = %id,
                    "Storing builds of GitHub failed: {}",
                    describe(&error)
                );
                Failure::Invalid
            }
            stop => return Err(stop),
        };
        tracing::warn!(repository = %id, "Asking GitHub about builds failed: {failure}");
        let attempts = if history {
            reading.runs_history_attempts
        } else {
            reading.runs_attempts
        }
        .saturating_add(1);
        let step = usize::try_from(attempts - 1).unwrap_or_default();
        let mut transaction = self.locked(id, &reading.marks).await?;
        let next = database_time(&mut transaction).await? + PAUSES[step.min(PAUSES.len() - 1)];
        let sql = if history {
            "UPDATE github_repositories
             SET runs_history_attempts = $2, runs_history_next_at = $3,
                 runs_error = CASE WHEN $4 THEN 'failed' ELSE runs_error END
             WHERE id = $1"
        } else {
            "UPDATE github_repositories
             SET runs_attempts = $2,
                 runs_next_at = CASE WHEN $5 THEN runs_next_at ELSE $3 END,
                 runs_error = CASE WHEN $4 THEN 'failed' ELSE runs_error END
             WHERE id = $1"
        };
        let mut query = sqlx::query(sql)
            .bind(id)
            .bind(attempts)
            .bind(next)
            .bind(attempts >= FAILED_AFTER);
        // Near the limit, the builds wait until it starts anew.
        if !history {
            query = query.bind(self.rest_spent);
        }
        query.execute(&mut *transaction).await?;
        // The newest are still due at their time.
        if history && !paused && !self.rest_spent {
            let listed = reading
                .runs_listed_at
                .map_or(next, |listed| listed + reading.every());
            set_next(&mut transaction, id, listed.min(next)).await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Without the permission for Actions, the builds are asked for again in an hour.
    async fn builds_denied(&self, id: Uuid, reading: &Reading) -> Result<(), Stop> {
        let mut transaction = self.locked(id, &reading.marks).await?;
        let next = database_time(&mut transaction).await? + AFTER_DENIED;
        sqlx::query(
            "UPDATE github_repositories
             SET runs_error = 'actions', runs_attempts = 0, runs_history_attempts = 0,
                 runs_history_next_at = NULL,
                 runs_next_at = CASE WHEN $3 THEN runs_next_at ELSE $2 END
             WHERE id = $1",
        )
        .bind(id)
        .bind(next)
        .bind(self.rest_spent)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Err(Stop::Dropped)
    }

    async fn builds_wait_for_pull_requests(&self, id: Uuid, reading: &Reading) -> Result<(), Stop> {
        let mut transaction = self.locked(id, &reading.marks).await?;
        let next = match reading.next_sync_at {
            Some(next) => next,
            None => database_time(&mut transaction).await? + EVERY,
        };
        if !self.rest_spent {
            set_next(&mut transaction, id, next).await?;
        }
        transaction.commit().await?;
        Err(Stop::Dropped)
    }
}

async fn set_listed(
    connection: &mut PgConnection,
    repository: Uuid,
    asked_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE github_repositories SET runs_listed_at = $2 WHERE id = $1")
        .bind(repository)
        .bind(asked_at)
        .execute(connection)
        .await?;
    Ok(())
}

async fn set_next(
    connection: &mut PgConnection,
    repository: Uuid,
    next: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE github_repositories SET runs_next_at = $2 WHERE id = $1")
        .bind(repository)
        .bind(next)
        .execute(connection)
        .await?;
    Ok(())
}
