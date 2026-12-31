//! Takes over the list of repositories that the token of a connection reads.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use sqlx::{types::Json, PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;

use super::client::Listed;

/// How many repositories one statement writes, far below the limit of bound values.
const BATCH: usize = 1000;

/// Stores what the token of `connection` reads. New repositories are added unticked, and a
/// ticked one that the token did not read before is due at once. One that another connection of
/// the workspace has is left there and noted on this one. One that the token no longer reads
/// loses its node id, and without a webhook an unticked one is removed. A repository about
/// which a message arrived after `asked_at`, the moment the list was asked for by the
/// database's clock, keeps its name, visibility, default branch and address.
///
/// A ticked repository that was gone and is listed is due at once. So is, on a list that a
/// person asked for (`by_person`), one that the token might not read.
///
/// An older list never takes the place of a newer one: when a list that was asked for later
/// than this one is stored, nothing is done and the answer is false. A refusal is no list: one
/// that was asked for before it and is answered shows that the token works.
///
/// The caller's transaction holds the lock on the connections of the workspace, so that two
/// lists are not stored at once.
pub(super) async fn store(
    transaction: &mut PgConnection,
    workspace: Uuid,
    connection: Uuid,
    webhook: bool,
    listed: &[Listed],
    asked_at: DateTime<Utc>,
    by_person: bool,
) -> Result<bool, sqlx::Error> {
    let newer: bool = sqlx::query_scalar(
        "SELECT COALESCE(listed_at > $2 AND token_error IS NULL, FALSE)
         FROM github_connections WHERE id = $1",
    )
    .bind(connection)
    .bind(asked_at)
    .fetch_one(&mut *transaction)
    .await?;
    if newer {
        return Ok(false);
    }
    let again = if by_person {
        "stored.node_id IS NULL
             OR stored.sync_error IN ('gone', 'pull_requests', 'contents')"
    } else {
        "stored.node_id IS NULL OR stored.sync_error = 'gone'"
    };
    let mut by_id: Vec<&Listed> = listed.iter().collect();
    by_id.sort_unstable_by_key(|repository| repository.id);
    for batch in by_id.chunks(BATCH) {
        let mut query = QueryBuilder::<Postgres>::new(
            "INSERT INTO github_repositories AS stored
                 (connection_id, workspace_id, github_id, node_id, full_name, private,
                  default_branch, url) ",
        );
        query.push_values(batch, |mut row, repository| {
            row.push_bind(connection)
                .push_bind(workspace)
                .push_bind(repository.id)
                .push_bind(&repository.node_id)
                .push_bind(&repository.full_name)
                .push_bind(repository.private)
                .push_bind(&repository.default_branch)
                .push_bind(&repository.url);
        });
        // The node id is set last: MariaDB gives the later expressions the new values.
        query.push(" ON CONFLICT (workspace_id, github_id) DO UPDATE SET ");
        for column in ["full_name", "private", "default_branch", "url"] {
            query
                .push(column)
                .push(" = CASE WHEN stored.last_event_at > ")
                .push_bind(asked_at)
                .push(format_args!(
                    " THEN stored.{column} ELSE EXCLUDED.{column} END, "
                ));
        }
        // What a later expression reads is set after it: MariaDB gives it the new value.
        query.push(format_args!(
            "next_sync_at = CASE WHEN stored.enabled AND ({again})
                     THEN NOW() ELSE stored.next_sync_at END,
                 branches_at = CASE WHEN {again} THEN NULL ELSE stored.branches_at END,
                 sync_attempts = CASE WHEN {again} THEN 0 ELSE stored.sync_attempts END,
                 history_restarts = CASE WHEN {again} THEN 0 ELSE stored.history_restarts END,
                 sync_error = CASE WHEN {again} THEN NULL ELSE stored.sync_error END,
                 node_id = EXCLUDED.node_id
             WHERE stored.connection_id = EXCLUDED.connection_id"
        ));
        query.build().execute(&mut *transaction).await?;
    }

    let stored: Vec<(Uuid, Uuid, i64)> = sqlx::query_as(
        "SELECT id, connection_id, github_id FROM github_repositories WHERE workspace_id = $1",
    )
    .bind(workspace)
    .fetch_all(&mut *transaction)
    .await?;
    let read: HashSet<i64> = listed.iter().map(|repository| repository.id).collect();
    let mut others = HashSet::new();
    let mut lost = Vec::new();
    for (id, owner, github_id) in stored {
        if owner != connection {
            others.insert(github_id);
        } else if !read.contains(&github_id) {
            lost.push(id);
        }
    }

    for batch in lost.chunks(BATCH) {
        if !webhook {
            // Only the unticked ones. A tick waits for the connection's lock, so none comes
            // in between.
            let mut query = QueryBuilder::<Postgres>::new(
                "DELETE FROM github_repositories WHERE NOT enabled AND id IN (",
            );
            push_list(&mut query, batch);
            query.build().execute(&mut *transaction).await?;
        }
        let mut query = QueryBuilder::<Postgres>::new(
            "UPDATE github_repositories
             SET node_id = NULL, next_sync_at = NULL, sync_error = NULL, sync_attempts = 0,
                 history_restarts = 0, runs_error = NULL
             WHERE id IN (",
        );
        push_list(&mut query, batch);
        query.build().execute(&mut *transaction).await?;
    }

    let mut elsewhere: Vec<&str> = listed
        .iter()
        .filter(|repository| others.contains(&repository.id))
        .map(|repository| repository.full_name.as_str())
        .collect();
    elsewhere.sort_unstable();
    sqlx::query("UPDATE github_connections SET listed_at = $3, elsewhere = $2 WHERE id = $1")
        .bind(connection)
        .bind(Json(elsewhere))
        .bind(asked_at)
        .execute(&mut *transaction)
        .await?;
    Ok(true)
}

/// The values of an `IN` list and the bracket that closes it.
fn push_list(query: &mut QueryBuilder<Postgres>, ids: &[Uuid]) {
    let mut list = query.separated(", ");
    for id in ids {
        list.push_bind(*id);
    }
    list.push_unseparated(")");
}
