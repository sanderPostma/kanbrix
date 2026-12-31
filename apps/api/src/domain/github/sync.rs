//! Loads the history of the ticked repositories with the access token of their connection, and
//! asks GitHub for what changed.
//!
//! A server claims a connection (`claimed_until`) and asks for its due repositories one after
//! the other, so GitHub gets one request of a connection at a time. A claim that is not given
//! back runs out. No transaction and no connection to the database is held while GitHub is
//! asked. Each answer is stored in a transaction of its own, which first takes the locks in the
//! order workspace, connection, repository and checks that the claim, the token and what the
//! turn started from are unchanged; else the answer is dropped.
//!
//! A round first gives every repository that is due its turn, and then asks for the builds
//! that are due, which `runs` does on a schedule of their own.
//!
//! A connection whose token GitHub refused is tried once a day, by reading its list of
//! repositories. It is not paused, so that a person can have the list read at any time.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use chrono::{DateTime, Months, TimeDelta, Utc};
use serde_json::Value;
use sqlx::{FromRow, PgConnection, PgPool, Postgres, QueryBuilder, Transaction};
use tokio::task::{JoinError, JoinSet};
use uuid::Uuid;

use super::{
    client::{
        self, BranchAnswer, Client, Failure, Listed, Overview, Page, Part, PullRequestAnswer,
        PullRequestStatus, ReviewState, MAX_REPOSITORY_PAGES,
    },
    connections::{token_context, SHORTEST_PAUSE},
    listing,
    runs::builds_due,
    store::{
        once, page_facts, snapshot_of, store_branches, store_pull_request, BranchState,
        PullRequestState, PullState, Review, Snapshot, Verdict,
    },
    worker::{describe, tell},
};
use crate::{
    common::{error::AppError, secrets::SecretsKey},
    config::AppConfig,
};

const ROUND_EVERY: Duration = Duration::from_secs(5);
/// The most connections that are asked for at the same time.
const AT_ONCE: usize = 4;
/// How long a round goes on starting repositories, so that others get their turn.
const ROUND_LASTS: Duration = Duration::from_secs(60);
/// How long a claim holds without being renewed.
const CLAIM: TimeDelta = TimeDelta::minutes(5);

const PAGE: u8 = 50;
/// The size of a page that GitHub did not answer with `PAGE`.
const SMALL_PAGE: u8 = 10;
/// The most pages of history in one turn.
pub(super) const HISTORY_PAGES: usize = 10;
/// How often a list of branches that changed while it was read is asked for again.
const BRANCH_LIST_REPEATS: usize = 2;

/// How much older than `newest_at` a change is still read, as GitHub's clock and the
/// database's differ.
pub(super) const OVERLAP: TimeDelta = TimeDelta::minutes(2);
/// How old a change is at least when a message should have told of it.
const TOLD_WITHIN: TimeDelta = TimeDelta::minutes(2);

/// The next turn while history is left, after a turn, and after one of a repository whose
/// messages arrive.
const WHILE_LOADING: TimeDelta = TimeDelta::seconds(5);
const USUAL: TimeDelta = TimeDelta::minutes(5);
const WITH_MESSAGES: TimeDelta = TimeDelta::hours(1);
pub(super) const AFTER_DENIED: TimeDelta = TimeDelta::hours(1);
const AFTER_GONE: TimeDelta = TimeDelta::days(1);
/// The pauses after the first failure, the second and so on; the last one stays.
pub(super) const PAUSES: [TimeDelta; 4] = [
    TimeDelta::minutes(1),
    TimeDelta::minutes(5),
    TimeDelta::minutes(30),
    TimeDelta::hours(1),
];
/// From this many failures on, the repository is shown as failing.
pub(super) const FAILED_AFTER: i32 = 3;

pub async fn run(pool: PgPool, config: AppConfig) {
    let mut rounds = Rounds::new(&pool, &config);
    let mut tick = tokio::time::interval(ROUND_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(error) = rounds.start().await {
            tracing::warn!("Asking GitHub failed: {}", describe(&error));
        }
    }
}

/// The rounds of the connections that are under way, at most `AT_ONCE` of them.
pub struct Rounds {
    pool: PgPool,
    config: AppConfig,
    only: Option<Vec<Uuid>>,
    lasting: Duration,
    under_way: JoinSet<Result<usize, AppError>>,
    /// Made with the first round and used by all.
    http: Option<reqwest::Client>,
    unreadable: Unreadable,
}

/// The stored tokens that the key of this server cannot open. The key changes only with a
/// restart, so they are not tried again before one.
type Unreadable = Arc<Mutex<HashSet<String>>>;

impl Rounds {
    pub fn new(pool: &PgPool, config: &AppConfig) -> Self {
        Self {
            pool: pool.clone(),
            config: config.clone(),
            only: None,
            lasting: ROUND_LASTS,
            under_way: JoinSet::new(),
            http: None,
            unreadable: Unreadable::default(),
        }
    }

    /// Limits the rounds to these connections.
    pub fn only(mut self, connections: &[Uuid]) -> Self {
        self.only = Some(connections.to_vec());
        self
    }

    /// How long a round goes on starting repositories.
    pub fn lasting(mut self, round: Duration) -> Self {
        self.lasting = round;
        self
    }

    /// Starts rounds for the connections that wait, as far as there is room, without waiting
    /// for any. Returns how many were started.
    pub async fn start(&mut self) -> Result<usize, AppError> {
        while let Some(ended) = self.under_way.try_join_next() {
            if let Err(error) = turns_of(ended) {
                tracing::warn!("Asking GitHub failed: {}", describe(&error));
            }
        }
        // Without the key no token can be read.
        let Some(key) = self.config.secrets_key.clone() else {
            return Ok(0);
        };
        let room = AT_ONCE.saturating_sub(self.under_way.len());
        if room == 0 {
            return Ok(0);
        }
        let unreadable: Vec<String> = self
            .unreadable
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned()
            .collect();
        let waiting =
            waiting_connections(&self.pool, self.only.as_deref(), &unreadable, room).await?;
        if waiting.is_empty() {
            return Ok(0);
        }
        let http = match &self.http {
            Some(http) => http.clone(),
            None => {
                let http = client::http_client()
                    .map_err(|_| AppError::Internal("The HTTP client cannot be made".into()))?;
                self.http.insert(http).clone()
            }
        };
        let started = waiting.len();
        for id in waiting {
            let (pool, key, http) = (self.pool.clone(), key.clone(), http.clone());
            let (github, lasting) = (self.config.github_api.clone(), self.lasting);
            let unreadable = self.unreadable.clone();
            self.under_way.spawn(async move {
                round(&pool, &key, &http, &github, &unreadable, id, lasting).await
            });
        }
        Ok(started)
    }

    /// Waits for the rounds under way. Returns how many repositories had a turn.
    pub async fn finish(&mut self) -> Result<usize, AppError> {
        let mut turns = Ok(0);
        while let Some(ended) = self.under_way.join_next().await {
            turns = match (turns, turns_of(ended)) {
                (Ok(sum), Ok(more)) => Ok(sum + more),
                (Err(error), _) | (_, Err(error)) => Err(error),
            };
        }
        turns
    }
}

/// What a round that ended says. A panic is told without its message, which may quote an
/// answer of GitHub.
fn turns_of(ended: Result<Result<usize, AppError>, JoinError>) -> Result<usize, AppError> {
    ended.map_err(|_| AppError::Internal("A round of asking GitHub broke off".into()))?
}

/// Asks GitHub for the repositories that are due, and for the lists of repositories that are a
/// day old, and waits until that is done. `connection` limits this to one connection. Returns
/// how many repositories had a turn.
pub async fn sync_due(
    pool: &PgPool,
    config: &AppConfig,
    connection: Option<Uuid>,
) -> Result<usize, AppError> {
    let mut rounds = Rounds::new(pool, config);
    if let Some(connection) = connection {
        rounds = rounds.only(&[connection]);
    }
    rounds.start().await?;
    rounds.finish().await
}

/// The connections that have something to ask for, the longest waiting first.
async fn waiting_connections(
    pool: &PgPool,
    only: Option<&[Uuid]>,
    unreadable: &[String],
    most: usize,
) -> Result<Vec<Uuid>, AppError> {
    // For the pull requests, or the list of repositories, something is due.
    let first = "c.listed_at IS NULL OR c.listed_at <= NOW() - INTERVAL '1 day'
         OR (c.token_error IS NULL
             AND EXISTS (SELECT 1 FROM github_repositories r
                         WHERE r.connection_id = c.id AND r.enabled
                           AND r.node_id IS NOT NULL AND r.next_sync_at <= NOW()))";
    let mut query = QueryBuilder::new(concat!(
        "SELECT c.id FROM github_connections c
         WHERE c.access_token IS NOT NULL
           AND (c.paused_until IS NULL OR c.paused_until <= NOW())
           AND (c.claimed_until IS NULL OR c.claimed_until <= NOW())
           AND (c.token_error IS NULL
                AND EXISTS (SELECT 1 FROM github_repositories r
                            WHERE r.connection_id = c.id AND ",
        builds_due!(),
        ") OR "
    ));
    query.push(first).push(")");
    // Left out here, so that they take no place of the others.
    if !unreadable.is_empty() {
        query.push(" AND c.access_token NOT IN (");
        let mut list = query.separated(", ");
        for token in unreadable {
            list.push_bind(token);
        }
        list.push_unseparated(")");
    }
    if let Some(only) = only {
        query.push(" AND c.id IN (");
        let mut list = query.separated(", ");
        for connection in only {
            list.push_bind(*connection);
        }
        list.push_unseparated(")");
    }
    query.push(" ORDER BY CASE WHEN ").push(first);
    query.push(
        " THEN 0 ELSE 1 END, COALESCE((SELECT MIN(r.next_sync_at) FROM github_repositories r
                             WHERE r.connection_id = c.id AND r.enabled
                               AND r.node_id IS NOT NULL), c.listed_at), c.id
          LIMIT ",
    );
    query.push_bind(i64::try_from(most).unwrap_or_default());
    Ok(query.build_query_scalar().fetch_all(pool).await?)
}

/// Why a turn ends early.
pub(super) enum Stop {
    /// What it started from has changed: its answer is dropped.
    Dropped,
    /// Nothing more is asked of the connection: its claim is lost, or GitHub is to be left
    /// alone.
    Connection,
    /// The builds wait for a later round.
    Later,
    /// GitHub has another repository under the name of the one whose builds were asked for.
    Elsewhere,
    Failed(Failure),
    Error(AppError),
}

impl From<AppError> for Stop {
    fn from(error: AppError) -> Self {
        Self::Error(error)
    }
}

impl From<sqlx::Error> for Stop {
    fn from(error: sqlx::Error) -> Self {
        Self::Error(error.into())
    }
}

#[derive(FromRow)]
struct Claimed {
    workspace_id: Uuid,
    access_token: String,
    list_due: bool,
    refused: bool,
}

/// A connection that this server has claimed.
pub(super) struct Claim<'a> {
    pub(super) pool: &'a PgPool,
    pub(super) id: Uuid,
    pub(super) workspace: Uuid,
    /// The stored token, as it was when the connection was claimed.
    sealed: String,
    /// The value of `claimed_until` that this server wrote.
    until: DateTime<Utc>,
    pub(super) client: Client,
    /// The size of a page of pull requests in the turn that goes on.
    page: u8,
    /// When the round starts nothing more.
    pub(super) ends: Instant,
    /// The limit of REST is near: no builds are asked for until it starts anew.
    pub(super) rest_spent: bool,
}

/// What a turn started from and has written since. Another value means that a person or
/// another server has changed the repository meanwhile.
#[derive(FromRow, PartialEq)]
pub(super) struct Marks {
    connection_id: Uuid,
    enabled: bool,
    node_id: Option<String>,
    history_cursor: Option<String>,
    history_done_at: Option<DateTime<Utc>>,
    history_from: Option<DateTime<Utc>>,
    newest_at: Option<DateTime<Utc>>,
    next_sync_at: Option<DateTime<Utc>>,
}

impl Marks {
    pub(super) fn history_from(&self) -> Option<DateTime<Utc>> {
        self.history_from
    }
}

macro_rules! mark_columns {
    () => {
        "connection_id, enabled, node_id, history_cursor, history_done_at, history_from,
         newest_at, next_sync_at"
    };
}
pub(super) use mark_columns;

#[derive(FromRow)]
struct Repository {
    #[sqlx(flatten)]
    marks: Marks,
    branches_pushed_at: Option<DateTime<Utc>>,
    branches_count: Option<i32>,
    /// The branches were read an hour ago or earlier, or never.
    branches_old: bool,
    sync_attempts: i32,
    sync_error: Option<String>,
}

/// What is stored of a pull request and a message would tell when it changed.
type Told = (String, String, bool, String, String, Option<String>, Value);

pub(super) async fn database_time(
    connection: &mut PgConnection,
) -> Result<DateTime<Utc>, sqlx::Error> {
    sqlx::query_scalar("SELECT NOW()")
        .fetch_one(connection)
        .await
}

/// Claims the connection, asks for what is due and gives the claim back.
async fn round(
    pool: &PgPool,
    key: &SecretsKey,
    http: &reqwest::Client,
    github: &str,
    unreadable: &Unreadable,
    id: Uuid,
    lasting: Duration,
) -> Result<usize, AppError> {
    let begun = Instant::now();
    let now = database_time(&mut *pool.acquire().await?).await?;
    let until = now + CLAIM;
    let claimed: Option<Claimed> = sqlx::query_as(
        "UPDATE github_connections SET claimed_until = $2
         WHERE id = $1 AND access_token IS NOT NULL
           AND (claimed_until IS NULL OR claimed_until <= NOW())
           AND (paused_until IS NULL OR paused_until <= NOW())
           AND (token_error IS NULL OR listed_at IS NULL
                OR listed_at <= NOW() - INTERVAL '1 day')
         RETURNING workspace_id, access_token,
             (listed_at IS NULL OR listed_at <= NOW() - INTERVAL '1 day') AS list_due,
             token_error IS NOT NULL AS refused",
    )
    .bind(id)
    .bind(until)
    .fetch_optional(pool)
    .await?;
    let Some(claimed) = claimed else {
        return Ok(0);
    };
    let Ok(token) = key.open(&claimed.access_token, &token_context(id)) else {
        let new = unreadable
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(claimed.access_token);
        if new {
            tracing::warn!(connection = %id, "The stored access token of GitHub cannot be read");
        }
        sqlx::query(
            "UPDATE github_connections SET claimed_until = NULL
             WHERE id = $1 AND claimed_until = $2",
        )
        .bind(id)
        .bind(until)
        .execute(pool)
        .await?;
        return Ok(0);
    };
    let mut claim = Claim {
        pool,
        id,
        workspace: claimed.workspace_id,
        sealed: claimed.access_token.clone(),
        until,
        client: Client::new(http.clone(), github, token),
        page: PAGE,
        ends: begun + lasting,
        rest_spent: false,
    };
    let mut turns = 0;
    let mut result = claim
        .ask_for_due(&claimed, begun, lasting, &mut turns)
        .await;
    if result.is_ok() {
        result = claim.builds_of_due().await;
    }
    sqlx::query(
        "UPDATE github_connections SET claimed_until = NULL
         WHERE id = $1 AND claimed_until = $2",
    )
    .bind(id)
    .bind(claim.until)
    .execute(pool)
    .await?;
    match result {
        Ok(()) | Err(Stop::Dropped | Stop::Connection | Stop::Later | Stop::Elsewhere) => Ok(turns),
        Err(Stop::Error(error)) => Err(error),
        // Each place that asks handles its own.
        Err(Stop::Failed(_)) => Ok(turns),
    }
}

impl Claim<'_> {
    async fn ask_for_due(
        &mut self,
        claimed: &Claimed,
        begun: Instant,
        lasting: Duration,
        turns: &mut usize,
    ) -> Result<(), Stop> {
        if claimed.list_due {
            let read = match self.list().await {
                Ok(read) => read,
                Err(Stop::Dropped) => false,
                Err(stop) => return Err(stop),
            };
            // A refused token is used for its repositories only once it has read the list.
            if claimed.refused && !read {
                return Ok(());
            }
            self.spare().await?;
        }
        let due: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM github_repositories
             WHERE connection_id = $1 AND enabled AND node_id IS NOT NULL
               AND next_sync_at <= NOW()
             ORDER BY next_sync_at, id",
        )
        .bind(self.id)
        .fetch_all(self.pool)
        .await?;
        for repository in due {
            // The others stay due.
            if begun.elapsed() >= lasting {
                break;
            }
            match self.turn(repository, turns).await {
                Ok(()) | Err(Stop::Dropped) => {}
                Err(stop) => return Err(stop),
            }
            self.spare().await?;
        }
        Ok(())
    }

    /// Keeps the claim for another while, as long as the token is the same.
    pub(super) async fn renew(&mut self) -> Result<(), Stop> {
        let until = database_time(&mut *self.pool.acquire().await?).await? + CLAIM;
        let renewed = sqlx::query(
            "UPDATE github_connections SET claimed_until = $2
             WHERE id = $1 AND claimed_until = $3 AND access_token = $4",
        )
        .bind(self.id)
        .bind(until)
        .bind(self.until)
        .bind(&self.sealed)
        .execute(self.pool)
        .await?;
        if renewed.rows_affected() == 0 {
            return Err(Stop::Connection);
        }
        self.until = until;
        Ok(())
    }

    /// Renews the claim and acts on what concerns the whole connection, after each answer.
    pub(super) async fn answered<T>(
        &mut self,
        answer: Result<T, Failure>,
    ) -> Result<Result<T, Failure>, Stop> {
        self.renew().await?;
        match answer {
            Err(Failure::Limited { until }) => {
                self.pause(until).await?;
                Err(Stop::Connection)
            }
            Err(Failure::Refused) => {
                tracing::warn!(connection = %self.id, "GitHub refused the access token");
                // The next try is a day after `listed_at`. A token that a person has stored
                // meanwhile is not the refused one.
                sqlx::query(
                    "UPDATE github_connections
                     SET token_error = 'refused', listed_at = NOW()
                     WHERE id = $1 AND access_token = $2",
                )
                .bind(self.id)
                .bind(&self.sealed)
                .execute(self.pool)
                .await?;
                Err(Stop::Connection)
            }
            answer => Ok(answer),
        }
    }

    async fn pause(&self, until: DateTime<Utc>) -> Result<(), sqlx::Error> {
        // The time may come from a clock that is behind the database's.
        let shortest = database_time(&mut *self.pool.acquire().await?).await? + SHORTEST_PAUSE;
        let until = until.max(shortest);
        sqlx::query(
            "UPDATE github_connections SET paused_until = $3
             WHERE id = $1 AND access_token = $2
               AND (paused_until IS NULL OR paused_until < $3)",
        )
        .bind(self.id)
        .bind(&self.sealed)
        .bind(until)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Stops when less than a fifth of GraphQL's limit would be left free. That of REST is
    /// for `runs` and the list of repositories to mind.
    async fn spare(&self) -> Result<(), Stop> {
        match self.spent_until() {
            Some(resets_at) if !self.client.limits_are_of_rest() => {
                self.pause(resets_at).await?;
                Err(Stop::Connection)
            }
            _ => Ok(()),
        }
    }

    /// When the limit of the last answer starts anew, if less than a fifth of it is left.
    pub(super) fn spent_until(&self) -> Option<DateTime<Utc>> {
        let limits = self.client.limits();
        let (Some(remaining), Some(limit), Some(resets_at)) =
            (limits.remaining, limits.limit, limits.resets_at)
        else {
            return None;
        };
        (remaining.saturating_mul(5) <= limit).then_some(resets_at)
    }

    /// Reads the token's list of repositories again, page by page. False when GitHub did not
    /// give all of it: a part is never stored.
    async fn list(&mut self) -> Result<bool, Stop> {
        let asked_at = database_time(&mut *self.pool.acquire().await?).await?;
        let mut listed = Vec::new();
        // A repository can move to the next page while the pages are read.
        let mut seen = HashSet::new();
        for page in 1..=MAX_REPOSITORY_PAGES {
            let answer = self.client.repository_page(page).await;
            let (repositories, more) = match self.answered(answer).await? {
                Ok(page) => page,
                Err(failure) => {
                    tracing::warn!(
                        connection = %self.id,
                        "Reading the list of repositories failed: {failure}"
                    );
                    self.list_later().await?;
                    return Ok(false);
                }
            };
            listed.extend(
                repositories
                    .into_iter()
                    .filter(|repository| seen.insert(repository.id)),
            );
            if !more {
                break;
            }
            // The list is read with REST: what it may not spend is no reason to stop the
            // pull requests.
            if self.spent_until().is_some() {
                self.list_later().await?;
                return Ok(false);
            }
        }
        match self.store_list(&listed, asked_at).await {
            Ok(()) => Ok(true),
            // The repositories have their turn all the same.
            Err(Stop::Error(error)) if is_about_the_data(&error) => {
                tracing::warn!(
                    connection = %self.id,
                    "Storing the list of repositories failed: {}",
                    describe(&error)
                );
                self.list_later().await?;
                Ok(false)
            }
            Err(stop) => Err(stop),
        }
    }

    /// Makes the list due again in an hour.
    async fn list_later(&self) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE github_connections SET listed_at = NOW() - INTERVAL '23 hours'
             WHERE id = $1 AND access_token = $2",
        )
        .bind(self.id)
        .bind(&self.sealed)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    async fn store_list(&self, listed: &[Listed], asked_at: DateTime<Utc>) -> Result<(), Stop> {
        let mut transaction = self.pool.begin().await?;
        sqlx::query("SELECT 1 FROM workspaces WHERE id = $1 FOR KEY SHARE")
            .bind(self.workspace)
            .execute(&mut *transaction)
            .await?;
        // As a person's change of the list: all connections of the workspace are locked.
        sqlx::query(
            "SELECT 1 FROM github_connections WHERE workspace_id = $1 ORDER BY id FOR UPDATE",
        )
        .bind(self.workspace)
        .execute(&mut *transaction)
        .await?;
        let webhook: Option<bool> = sqlx::query_scalar(
            "SELECT webhook_secret IS NOT NULL FROM github_connections
             WHERE id = $1 AND access_token = $2 AND claimed_until = $3",
        )
        .bind(self.id)
        .bind(&self.sealed)
        .bind(self.until)
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(webhook) = webhook else {
            return Err(Stop::Dropped);
        };
        let stored = listing::store(
            &mut transaction,
            self.workspace,
            self.id,
            webhook,
            listed,
            asked_at,
            false,
        )
        .await?;
        // The token works. With a newer list stored, that one has said what there is to say.
        if stored {
            sqlx::query("UPDATE github_connections SET token_error = NULL WHERE id = $1")
                .bind(self.id)
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// A transaction that holds the locks of the workspace and the connection, when the claim
    /// and the token are still those of this server.
    pub(super) async fn held(&self) -> Result<Transaction<'static, Postgres>, Stop> {
        let mut transaction = self.pool.begin().await?;
        sqlx::query("SELECT 1 FROM workspaces WHERE id = $1 FOR KEY SHARE")
            .bind(self.workspace)
            .execute(&mut *transaction)
            .await?;
        // A new token, a new choice of history and a disconnection lock the connection for
        // themselves. Messages share it.
        let held: Option<bool> = sqlx::query_scalar(
            "SELECT access_token IS NOT DISTINCT FROM $2 AND claimed_until IS NOT DISTINCT FROM $3
             FROM github_connections WHERE id = $1 FOR KEY SHARE",
        )
        .bind(self.id)
        .bind(&self.sealed)
        .bind(self.until)
        .fetch_optional(&mut *transaction)
        .await?;
        if held != Some(true) {
            return Err(Stop::Dropped);
        }
        Ok(transaction)
    }

    /// A transaction that holds the locks of the repository, when what the answer was asked
    /// with is still so.
    pub(super) async fn locked(
        &self,
        repository: Uuid,
        marks: &Marks,
    ) -> Result<Transaction<'static, Postgres>, Stop> {
        let mut transaction = self.held().await?;
        let now: Option<Marks> = sqlx::query_as(concat!(
            "SELECT ",
            mark_columns!(),
            " FROM github_repositories WHERE id = $1 FOR UPDATE"
        ))
        .bind(repository)
        .fetch_optional(&mut *transaction)
        .await?;
        if now.as_ref() != Some(marks) {
            return Err(Stop::Dropped);
        }
        Ok(transaction)
    }

    /// One turn of a repository that is due.
    async fn turn(&mut self, id: Uuid, turns: &mut usize) -> Result<(), Stop> {
        let repository: Option<Repository> = sqlx::query_as(concat!(
            "SELECT ",
            mark_columns!(),
            ", branches_pushed_at, branches_count,
               (branches_at IS NULL OR branches_at <= NOW() - INTERVAL '1 hour') AS branches_old,
               sync_attempts, sync_error
             FROM github_repositories
             WHERE id = $1 AND enabled AND node_id IS NOT NULL AND next_sync_at <= NOW()"
        ))
        .bind(id)
        .fetch_optional(self.pool)
        .await?;
        let Some(mut repository) = repository else {
            return Ok(());
        };
        *turns += 1;
        self.page = PAGE;
        let result = match self.parts(id, &mut repository).await {
            Ok(denied) => self.finish(id, &mut repository.marks, denied).await,
            Err(stop) => Err(stop),
        };
        match result {
            Err(Stop::Failed(failure)) => self.failed(id, &repository.marks, failure).await,
            // The database answered, so the failure belongs to what GitHub told about this
            // repository. It must not be asked for every few seconds.
            Err(Stop::Error(error)) if is_about_the_data(&error) => {
                tracing::warn!(
                    repository = %id,
                    "Storing an answer of GitHub failed: {}",
                    describe(&error)
                );
                self.failed(id, &repository.marks, Failure::Invalid).await
            }
            result => result,
        }
    }

    /// Asks for all that the turn asks for. Returns the part that the token may not read.
    async fn parts(&mut self, id: Uuid, repository: &mut Repository) -> Result<Option<Part>, Stop> {
        let node = repository.marks.node_id.clone().unwrap_or_default();
        let asked_at = database_time(&mut *self.pool.acquire().await?).await?;
        let answer = self.client.overview(&node).await;
        let overview = match self.answered(answer).await? {
            Ok(overview) => overview,
            // Whatever it names: without the overview nothing of the repository is read.
            Err(Failure::Denied(_)) => return Ok(Some(Part::PullRequests)),
            Err(failure) => return Err(Stop::Failed(failure)),
        };
        // A load starts where no change is known yet.
        let starting = repository.marks.newest_at.is_none();
        self.store_overview(id, &mut repository.marks, &overview, asked_at, starting)
            .await?;
        self.spare().await?;

        let first_load = repository.marks.history_done_at.is_none();
        let mut denied = None;
        if !starting {
            denied = part(
                self.changes(id, &node, &mut repository.marks, first_load)
                    .await,
            )?;
        }
        // A history that fails does not keep the branches from being read.
        let mut failed = None;
        if denied.is_none() && repository.marks.history_done_at.is_none() {
            let again = repository.sync_attempts > 0;
            match part(self.history(id, &node, &mut repository.marks, again).await) {
                Ok(part) => denied = part,
                Err(stop @ Stop::Failed(Failure::Unavailable | Failure::Invalid)) => {
                    failed = Some(stop);
                }
                Err(Stop::Error(error)) if is_about_the_data(&error) => {
                    failed = Some(Stop::Error(error));
                }
                Err(stop) => return Err(stop),
            }
        }
        // `branches_count` is only there for a complete list. While the history loads, one
        // that was not, or that the token may not read, is asked for again after an hour, not
        // in every turn.
        let read_lately = repository.marks.history_done_at.is_none()
            && repository.branches_count.is_none()
            && !repository.branches_old;
        if !read_lately
            && (repository.branches_old
                || overview.pushed_at != repository.branches_pushed_at
                || overview.branches != repository.branches_count.map(i64::from))
        {
            let missable = !first_load && repository.branches_count.is_some();
            let seen = (overview.pushed_at, overview.branches);
            let contents = part(
                self.branches(id, &node, &repository.marks, seen, missable)
                    .await,
            );
            if matches!(contents, Ok(Some(Part::Contents)))
                && repository.marks.history_done_at.is_none()
            {
                self.branches_read_incompletely(id, &repository.marks)
                    .await?;
            }
            // The history's failure is the one that is noted.
            match contents {
                Ok(contents) => denied = denied.or(contents),
                Err(stop) if failed.is_none() || matches!(stop, Stop::Connection) => {
                    return Err(stop)
                }
                Err(_) => {}
            }
        } else if read_lately && repository.sync_error.as_deref() == Some("contents") {
            // Not asked for now: it is still so.
            denied = denied.or(Some(Part::Contents));
        }
        match failed {
            Some(stop) => Err(stop),
            None => Ok(denied),
        }
    }

    /// Takes over what the overview says about the repository. A message that arrived after
    /// `asked_at` is newer than the answer, as for the list of repositories.
    async fn store_overview(
        &self,
        id: Uuid,
        marks: &mut Marks,
        overview: &Overview,
        asked_at: DateTime<Utc>,
        starting: bool,
    ) -> Result<(), Stop> {
        let mut transaction = self.locked(id, marks).await?;
        sqlx::query(
            "UPDATE github_repositories SET
                 full_name = CASE WHEN last_event_at > $6 THEN full_name ELSE $2 END,
                 url = CASE WHEN last_event_at > $6 THEN url ELSE $3 END,
                 private = CASE WHEN last_event_at > $6 THEN private ELSE $4 END,
                 default_branch = CASE WHEN last_event_at > $6 THEN default_branch
                     ELSE COALESCE($5, default_branch) END
             WHERE id = $1",
        )
        .bind(id)
        .bind(&overview.full_name)
        .bind(&overview.url)
        .bind(overview.private)
        .bind(&overview.default_branch)
        .bind(asked_at)
        .execute(&mut *transaction)
        .await?;
        if starting {
            let months: Option<i16> =
                sqlx::query_scalar("SELECT history_months FROM github_connections WHERE id = $1")
                    .bind(self.id)
                    .fetch_one(&mut *transaction)
                    .await?;
            let now = database_time(&mut transaction).await?;
            let from = months
                .and_then(|months| u32::try_from(months).ok())
                .and_then(|months| now.checked_sub_months(Months::new(months)));
            // A day back, which the history covers too: GitHub's clock is another one.
            *marks = sqlx::query_as(concat!(
                "UPDATE github_repositories
                 SET newest_at = $2, history_from = $3, history_cursor = NULL,
                     history_done_at = NULL, history_loaded = 0, history_restarts = 0
                 WHERE id = $1 RETURNING ",
                mark_columns!()
            ))
            .bind(id)
            .bind(now - TimeDelta::days(1))
            .bind(from)
            .fetch_one(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// One page of pull requests with the moment it was asked at. A page that GitHub does not
    /// answer is asked for again, smaller.
    async fn pull_page(
        &mut self,
        id: Uuid,
        node: &str,
        after: Option<&str>,
    ) -> Result<(Page<PullRequestAnswer>, Snapshot), Stop> {
        loop {
            let size = self.page;
            let snapshot = self.snapshot(id, None).await?;
            let answer = self.client.pull_requests(node, after, size).await;
            match self.answered(answer).await? {
                Ok(page) => {
                    if page.skipped > 0 {
                        tracing::warn!(
                            repository = %id,
                            "{} pull requests in GitHub's answer are left out",
                            page.skipped
                        );
                    }
                    return Ok((page, snapshot));
                }
                Err(Failure::Unavailable) if size == PAGE => {
                    self.spare().await?;
                    self.page = SMALL_PAGE;
                }
                Err(failure) => return Err(Stop::Failed(failure)),
            }
        }
    }

    async fn snapshot(
        &self,
        repository: Uuid,
        pushed_at: Option<DateTime<Utc>>,
    ) -> Result<Snapshot, Stop> {
        let mut connection = self.pool.acquire().await?;
        Ok(snapshot_of(&mut connection, self.workspace, repository, pushed_at).await?)
    }

    /// Reads the pull requests from the one changed last until those that are known.
    /// `newest_at` moves only when all of them are stored.
    async fn changes(
        &mut self,
        id: Uuid,
        node: &str,
        marks: &mut Marks,
        first_load: bool,
    ) -> Result<(), Stop> {
        let Some(known) = marks.newest_at else {
            return Ok(());
        };
        let cutoff = known - OVERLAP;
        let mut after: Option<String> = None;
        // When the pass was begun, and the newest change on its first page.
        let mut front = None;
        loop {
            let (page, snapshot) = self.pull_page(id, node, after.as_deref()).await?;
            let (started, newest) = *front.get_or_insert_with(|| {
                let newest = page.items.iter().map(|pull| pull.updated_at).max();
                (snapshot.asked_at, newest)
            });
            let read = page.items.len();
            let changed: Vec<PullRequestState> = page
                .items
                .into_iter()
                .filter(|pull| pull.updated_at >= cutoff)
                .map(pull_state)
                .collect();
            let done = changed.len() < read || page.next.is_none();

            let mut transaction = self.locked(id, marks).await?;
            let facts = page_facts(&mut transaction, &snapshot).await?;
            let mut keys = Vec::new();
            let mut missed = false;
            for pull in &changed {
                let before = told(&mut transaction, id, pull.number).await?;
                let stored = store_pull_request(&mut transaction, &snapshot, &facts, pull).await?;
                if stored.changed
                    && !first_load
                    && snapshot.asked_at - pull.updated_at > TOLD_WITHIN
                {
                    // A comment moves only the time, and no message tells of one. A pull
                    // request that was not stored counts when it is new.
                    missed |= match &before {
                        Some(before) => {
                            told(&mut transaction, id, pull.number).await?.as_ref() != Some(before)
                        }
                        None => pull.created_at > cutoff,
                    };
                }
                keys.extend(stored.keys);
            }
            if missed {
                note_missed(&mut transaction, id).await?;
            }
            // A time of GitHub, which the next changes are compared with. Never later than
            // the pass, so that a clock that is ahead loses nothing.
            if let Some(newest) = newest.filter(|_| done) {
                *marks = sqlx::query_as(concat!(
                    "UPDATE github_repositories SET newest_at = $2 WHERE id = $1 RETURNING ",
                    mark_columns!()
                ))
                .bind(id)
                // A quiet repository's newest one can be older than what is known.
                .bind(newest.min(started).max(known))
                .fetch_one(&mut *transaction)
                .await?;
            }
            tell(&mut transaction, self.workspace, &once(keys)).await?;
            transaction.commit().await?;
            if done {
                return Ok(());
            }
            self.spare().await?;
            after = page.next;
        }
    }

    /// Goes on with the history from where it is, back to `history_from`.
    async fn history(
        &mut self,
        id: Uuid,
        node: &str,
        marks: &mut Marks,
        // The former turn failed.
        again: bool,
    ) -> Result<(), Stop> {
        for turn_page in 0..HISTORY_PAGES {
            let page = self
                .pull_page(id, node, marks.history_cursor.as_deref())
                .await;
            // GitHub does not take the stored cursor, the second time in a row: the next turn
            // starts the history at the front.
            if matches!(page, Err(Stop::Failed(Failure::Invalid)))
                && turn_page == 0
                && again
                && marks.history_cursor.is_some()
            {
                self.start_history_over(id, marks).await?;
            }
            let (page, snapshot) = page?;
            let read = page.items.len();
            let kept: Vec<PullRequestState> = page
                .items
                .into_iter()
                .filter(|pull| {
                    marks
                        .history_from
                        .is_none_or(|from| pull.updated_at >= from)
                })
                .map(pull_state)
                .collect();
            let done = kept.len() < read || page.next.is_none();

            let mut transaction = self.locked(id, marks).await?;
            let facts = page_facts(&mut transaction, &snapshot).await?;
            let mut keys = Vec::new();
            for pull in &kept {
                keys.extend(
                    store_pull_request(&mut transaction, &snapshot, &facts, pull)
                        .await?
                        .keys,
                );
            }
            *marks = sqlx::query_as(concat!(
                "UPDATE github_repositories
                 SET history_cursor = $2, history_loaded = history_loaded + $3,
                     history_done_at = CASE WHEN $4 THEN NOW() END
                 WHERE id = $1 RETURNING ",
                mark_columns!()
            ))
            .bind(id)
            .bind(page.next.filter(|_| !done))
            .bind(i32::try_from(kept.len()).unwrap_or_default())
            .bind(done)
            .fetch_one(&mut *transaction)
            .await?;
            tell(&mut transaction, self.workspace, &once(keys)).await?;
            transaction.commit().await?;
            if done {
                break;
            }
            self.spare().await?;
        }
        Ok(())
    }

    /// Forgets how far the history is read. What is stored of it stays.
    async fn start_history_over(&self, id: Uuid, marks: &mut Marks) -> Result<(), Stop> {
        let mut transaction = self.locked(id, marks).await?;
        *marks = sqlx::query_as(concat!(
            "UPDATE github_repositories
             SET history_cursor = NULL, history_loaded = 0,
                 history_restarts = history_restarts + 1
             WHERE id = $1 RETURNING ",
            mark_columns!()
        ))
        .bind(id)
        .fetch_one(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Reads all branches. GitHub's cursor is a position, so a list that changes between two
    /// pages may leave branches out: after several pages the overview is asked for again. A list
    /// with another total, push time or number is asked for again, and in the end stored
    /// without deleting what it lacks.
    async fn branches(
        &mut self,
        id: Uuid,
        node: &str,
        marks: &Marks,
        // The push time and number of branches of the last overview.
        mut seen: (Option<DateTime<Utc>>, Option<i64>),
        missable: bool,
    ) -> Result<(), Stop> {
        let mut repeats = 0;
        let (branches, snapshot, complete, (pushed_at, count)) = loop {
            // The push time was read before the list, never after it.
            let snapshot = self.snapshot(id, seen.0).await?;
            let mut branches: Vec<BranchState> = Vec::new();
            let mut after: Option<String> = None;
            let mut total = None;
            let mut complete = true;
            let mut pages = 0;
            loop {
                pages += 1;
                let answer = self.client.branches(node, after.as_deref()).await;
                let page: Page<BranchAnswer> =
                    self.answered(answer).await?.map_err(Stop::Failed)?;
                complete &= *total.get_or_insert(page.total) == page.total;
                branches.extend(page.items.into_iter().map(branch_state));
                after = page.next;
                if after.is_none() || (!complete && repeats < BRANCH_LIST_REPEATS) {
                    break;
                }
                self.spare().await?;
            }
            // The list was read after what was seen before it.
            let pushed_at = seen.0;
            if pages > 1 {
                self.spare().await?;
                let answer = self.client.overview(node).await;
                let now = self.answered(answer).await?.map_err(Stop::Failed)?;
                let now = (now.pushed_at, now.branches);
                complete &= now == seen;
                seen = now;
            }
            if complete || repeats == BRANCH_LIST_REPEATS {
                break (branches, snapshot, complete, (pushed_at, seen.1));
            }
            repeats += 1;
            self.spare().await?;
        };

        let mut transaction = self.locked(id, marks).await?;
        let missable = missable
            && pushed_at.is_some_and(|pushed_at| snapshot.asked_at - pushed_at > TOLD_WITHIN);
        let before = if missable {
            Some(live_branches(&mut transaction, id).await?)
        } else {
            None
        };
        let stored = store_branches(&mut transaction, &snapshot, &branches, complete).await?;
        if let Some(before) = before {
            if stored.changed && live_branches(&mut transaction, id).await? != before {
                note_missed(&mut transaction, id).await?;
            }
        }
        if complete {
            sqlx::query(
                "UPDATE github_repositories
                 SET branches_at = NOW(), branches_pushed_at = $2, branches_count = $3
                 WHERE id = $1",
            )
            .bind(id)
            .bind(pushed_at)
            .bind(count.and_then(|count| i32::try_from(count).ok()))
            .execute(&mut *transaction)
            .await?;
        } else if marks.history_done_at.is_none() {
            note_incomplete(&mut transaction, id).await?;
        }
        tell(&mut transaction, self.workspace, &stored.keys).await?;
        transaction.commit().await?;
        Ok(())
    }

    async fn branches_read_incompletely(&self, id: Uuid, marks: &Marks) -> Result<(), Stop> {
        let mut transaction = self.locked(id, marks).await?;
        note_incomplete(&mut transaction, id).await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Ends a turn that GitHub answered, and says when the next one is. The failures in a row
    /// are forgotten; that the history was started over only once it is read, so that a cursor
    /// that is refused after each new start is not forgotten between.
    async fn finish(&self, id: Uuid, marks: &mut Marks, denied: Option<Part>) -> Result<(), Stop> {
        let mut transaction = self.locked(id, marks).await?;
        let loading = marks.history_done_at.is_none() && denied != Some(Part::PullRequests);
        let pause = if loading {
            WHILE_LOADING
        } else if denied.is_some() {
            AFTER_DENIED
        } else {
            // Messages arrive, and none was missed lately.
            let told: bool = sqlx::query_scalar(
                "SELECT c.webhook_secret IS NOT NULL
                     AND COALESCE(r.pull_event_at > NOW() - INTERVAL '1 day', FALSE)
                     AND COALESCE(r.missed_at <= NOW() - INTERVAL '1 day', TRUE)
                 FROM github_repositories r JOIN github_connections c ON c.id = r.connection_id
                 WHERE r.id = $1",
            )
            .bind(id)
            .fetch_one(&mut *transaction)
            .await?;
            if told {
                WITH_MESSAGES
            } else {
                USUAL
            }
        };
        let next = database_time(&mut transaction).await? + pause;
        sqlx::query(
            "UPDATE github_repositories
             SET synced_at = NOW(), sync_error = $2, next_sync_at = $3,
                 sync_attempts = 0,
                 history_restarts = CASE WHEN history_done_at IS NULL
                     THEN history_restarts ELSE 0 END
             WHERE id = $1",
        )
        .bind(id)
        .bind(denied.map(|part| match part {
            Part::PullRequests => "pull_requests",
            Part::Contents => "contents",
            // Never a part of the pull requests and branches; `runs` notes it on its own.
            Part::Actions => "actions",
        }))
        .bind(next)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Notes a turn that failed and when the repository is tried again.
    async fn failed(&self, id: Uuid, marks: &Marks, failure: Failure) -> Result<(), Stop> {
        tracing::warn!(repository = %id, "Asking GitHub about a repository failed: {failure}");
        let mut transaction = self.locked(id, marks).await?;
        let (attempts, restarts, error): (i32, i32, Option<String>) = sqlx::query_as(
            "SELECT sync_attempts, history_restarts, sync_error
             FROM github_repositories WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&mut *transaction)
        .await?;
        let (attempts, restarts, error, pause) = if failure == Failure::Gone {
            (0, 0, Some("gone".into()), AFTER_GONE)
        } else {
            let attempts = attempts.saturating_add(1);
            // Starting over once is free: only a cursor that is refused again adds up.
            let failures = attempts.saturating_add((restarts - 1).max(0));
            let step = usize::try_from(failures - 1).unwrap_or_default();
            let pause = PAUSES[step.min(PAUSES.len() - 1)];
            let error = if failures >= FAILED_AFTER {
                Some("failed".into())
            } else {
                error
            };
            (attempts, restarts, error, pause)
        };
        let next = database_time(&mut transaction).await? + pause;
        sqlx::query(
            "UPDATE github_repositories
             SET sync_attempts = $2, history_restarts = $3, sync_error = $4, next_sync_at = $5
             WHERE id = $1",
        )
        .bind(id)
        .bind(attempts)
        .bind(restarts)
        .bind(error)
        .bind(next)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }
}

/// Whether the database refused what was to be stored, rather than not answering.
pub(super) fn is_about_the_data(error: &AppError) -> bool {
    matches!(
        error,
        AppError::DatabaseError(
            sqlx::Error::Database(_) | sqlx::Error::ColumnDecode { .. } | sqlx::Error::Decode(_)
        )
    )
}

/// The part that the token may not read, when that is why it was not read.
fn part(result: Result<(), Stop>) -> Result<Option<Part>, Stop> {
    match result {
        Ok(()) => Ok(None),
        Err(Stop::Failed(Failure::Denied(part))) => Ok(Some(part)),
        Err(stop) => Err(stop),
    }
}

async fn told(
    connection: &mut PgConnection,
    repository: Uuid,
    number: i64,
) -> Result<Option<Told>, sqlx::Error> {
    sqlx::query_as(
        "SELECT title, state, draft, source_branch, target_branch, head_id, reviews
         FROM github_pull_requests WHERE repository_id = $1 AND number = $2",
    )
    .bind(repository)
    .bind(number)
    .fetch_optional(connection)
    .await
}

/// The branches that exist, each with its commit.
async fn live_branches(
    connection: &mut PgConnection,
    repository: Uuid,
) -> Result<HashSet<(String, Option<String>)>, sqlx::Error> {
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT name, commit_id FROM github_branches
         WHERE repository_id = $1 AND deleted_at IS NULL",
    )
    .bind(repository)
    .fetch_all(connection)
    .await?;
    Ok(rows.into_iter().collect())
}

/// When the branches were asked for, without saying what of: the list is not complete.
async fn note_incomplete(
    connection: &mut PgConnection,
    repository: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE github_repositories
         SET branches_at = NOW(), branches_pushed_at = NULL, branches_count = NULL
         WHERE id = $1",
    )
    .bind(repository)
    .execute(connection)
    .await?;
    Ok(())
}

/// A change that no message had told.
async fn note_missed(connection: &mut PgConnection, repository: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE github_repositories SET missed_at = NOW() WHERE id = $1")
        .bind(repository)
        .execute(connection)
        .await?;
    Ok(())
}

fn pull_state(answer: PullRequestAnswer) -> PullRequestState {
    PullRequestState {
        number: answer.number,
        title: answer.title,
        body: answer.body,
        state: match answer.status {
            PullRequestStatus::Open => PullState::Open,
            PullRequestStatus::Merged => PullState::Merged,
            PullRequestStatus::Closed => PullState::Closed,
        },
        draft: answer.draft,
        source_branch: answer.head_branch,
        target_branch: answer.base_branch,
        author: answer.author.unwrap_or_default(),
        created_at: answer.created_at,
        updated_at: answer.updated_at,
        merged_at: answer.merged_at,
        head_id: Some(answer.head_commit),
        head_repository_id: answer.head_repository,
        merge_commit_id: answer.merge_commit,
        reviews: answer
            .reviews
            .into_iter()
            .map(|review| Review {
                reviewer: review.author,
                verdict: match review.state {
                    ReviewState::Approved => Verdict::Approved,
                    ReviewState::ChangesRequested => Verdict::ChangesRequested,
                    ReviewState::Commented => Verdict::Commented,
                    ReviewState::Dismissed => Verdict::Dismissed,
                },
                at: review.submitted_at,
            })
            .collect(),
        requested: answer.requested,
    }
}

fn branch_state(answer: BranchAnswer) -> BranchState {
    BranchState {
        name: answer.name,
        commit_id: answer.commit,
        commit_title: answer.headline,
        commit_at: answer.committed_at,
        commit_author: answer.author,
    }
}
