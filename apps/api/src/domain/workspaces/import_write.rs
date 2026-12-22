//! Writes one imported issue, its assignee rows and labels, creates the destination project and
//! maps source statuses onto workflow statuses. `import_project` calls these for a whole request in
//! one transaction; later callers call them for 100 issues per transaction. Every function takes a
//! plain connection so a caller can wrap `import_item` in a savepoint; only `LabelCache::load`
//! takes the transaction itself, because it takes a transaction lock.

use crate::common::error::AppError;
use crate::domain::workspaces::import_people::{self, MemberIndex};
use crate::domain::workspaces::sync::{normalize_priority, normalize_type, SyncIssueItem};
use sqlx::{PgConnection, Postgres, Transaction};
use std::collections::HashMap;
use uuid::Uuid;

pub(crate) const EMPTY_TITLE: &str = "Empty title";
pub(crate) const UNKNOWN_SOURCE: &str =
    "An existing issue has this external ID and an unknown source";

/// An issue that already carries a row's external ID: its ID, and whether its source is unknown.
pub(crate) type ExistingMatch = Option<(Uuid, bool)>;

#[doc(hidden)]
pub struct WriteContext<'a> {
    pub project_id: Uuid,
    pub source_id: Option<&'a str>,
    pub importer: Uuid,
    /// Built once by the caller: `import_item` resolves two people for every issue.
    pub members: &'a MemberIndex<'a>,
}

#[doc(hidden)]
pub struct WriteItem<'a> {
    pub item: &'a SyncIssueItem,
    pub status_id: Uuid,
    pub number: Option<i32>,
    pub position: f64,
    /// A match the caller already looked up (or knows from its own earlier rows). `None` makes
    /// `import_item` look the issue up itself.
    pub known: Option<ExistingMatch>,
}

#[doc(hidden)]
pub enum Written {
    Created(Uuid),
    Updated(Uuid),
    Skipped {
        reason: &'static str,
        unknown_source: bool,
    },
}

/// The issue of the project that carries this external ID, from this source or from an unknown
/// one (a legacy row), a known source first.
pub(crate) async fn find_existing(
    conn: &mut PgConnection,
    project_id: Uuid,
    source_id: Option<&str>,
    external_id: &str,
) -> Result<ExistingMatch, AppError> {
    sqlx::query_as(
        "SELECT id, external_source IS NULL
         FROM issues
         WHERE project_id = $1 AND external_id = $2
           AND (COALESCE(external_source, '') = COALESCE($3, '') OR external_source IS NULL)
         ORDER BY external_source NULLS LAST LIMIT 1",
    )
    .bind(project_id)
    .bind(external_id)
    .bind(source_id)
    .fetch_optional(conn)
    .await
    .map_err(AppError::DatabaseError)
}

/// Locks the issues of the project that a row with one of these external IDs may update, in one
/// statement and in ID order, so a caller can match rows to issues and write them later without
/// another transaction moving a matched issue to another project in between. A move that was
/// open when this started is waited for, and the issue it moved is no longer matched.
///
/// An issue can be updated when it carries the import's own source (`source_id`), or, for an
/// import without a source, no source at all, as `find_existing` matches. Nothing else is
/// locked or waited for: an issue of unknown source that a source's import skips and an issue of
/// another source are never written. IDs the database cannot store are left out.
///
/// The locks last until the transaction ends. The caller must hold the project's row lock, which
/// every project-wide import already does, and must not keep them across a call to the source.
pub(crate) async fn lock_matching_issues(
    conn: &mut PgConnection,
    project_id: Uuid,
    source_id: Option<&str>,
    external_ids: &[&str],
) -> Result<(), AppError> {
    let external_ids: Vec<&str> = external_ids
        .iter()
        .copied()
        .filter(|id| !id.contains('\0'))
        .collect();
    if external_ids.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "SELECT id FROM issues
         WHERE project_id = $1 AND external_id = ANY($2) AND COALESCE(external_source, '') = COALESCE($3, '')
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(project_id)
    .bind(&external_ids)
    .bind(source_id)
    .fetch_all(conn)
    .await
    .map_err(AppError::DatabaseError)?;
    Ok(())
}

/// Creates or updates one issue with its assignee rows and labels, or says why it was skipped.
/// The labels are found or created through `labels` once the issue and its assignees are written,
/// so a row that fails earlier, or is skipped, creates none.
#[doc(hidden)]
pub async fn import_item(
    conn: &mut PgConnection,
    ctx: &WriteContext<'_>,
    labels: &mut LabelCache,
    write: &WriteItem<'_>,
) -> Result<Written, AppError> {
    let item = write.item;
    let title = item.title.trim();
    if title.is_empty() {
        return Ok(Written::Skipped {
            reason: EMPTY_TITLE,
            unknown_source: false,
        });
    }
    let ext_id = item.external_id.trim();
    let ext_opt = if ext_id.is_empty() {
        None
    } else {
        Some(ext_id)
    };

    let existing = match write.known {
        Some(known) => known,
        None => match ext_opt {
            Some(eid) => find_existing(&mut *conn, ctx.project_id, ctx.source_id, eid).await?,
            None => None,
        },
    };
    if ctx.source_id.is_some() && existing.is_some_and(|(_, source_unknown)| source_unknown) {
        return Ok(Written::Skipped {
            reason: UNKNOWN_SOURCE,
            unknown_source: true,
        });
    }
    let existing_id = existing.map(|(id, _)| id);

    let norm_type = normalize_type(&item.issue_type);
    let norm_prio = normalize_priority(&item.priority);

    // People are resolved here, never taken from the client. A reporter
    // that is absent or null leaves the reporter alone; the assignee is
    // only rewritten when the item says something about it (a person, or
    // an explicit null for unassigned).
    let reporter = item
        .reporter
        .as_ref()
        .map(|person| ctx.members.resolve(person));
    let assignee_known = item.assignee.is_some();
    let assignee = item
        .assignee
        .as_ref()
        .and_then(Option::as_ref)
        .map(|person| ctx.members.resolve(person));
    let reporter_id = reporter.as_ref().and_then(|m| m.user_id);
    let assignee_id = assignee.as_ref().and_then(|m| m.user_id);
    let description = match reporter
        .as_ref()
        .filter(|m| m.user_id.is_none() && !m.person.display_name.trim().is_empty())
    {
        Some(unmatched) => Some(import_people::with_reporter_note(
            "Originally reported by",
            unmatched.person.display_name.trim(),
            item.description.as_deref(),
        )),
        None => item.description.clone(),
    };

    let issue_id = if let Some(eid) = existing_id {
        sqlx::query(
            r#"
            UPDATE issues
            SET title = $1, description = $2, type = $3, priority = $4, status_id = $5,
                reporter_id = CASE WHEN $7 THEN COALESCE($8, $10) ELSE reporter_id END,
                assignee_id = CASE WHEN $9 THEN $11 ELSE assignee_id END,
                updated_at = NOW()
            WHERE id = $6
            "#,
        )
        .bind(title)
        .bind(&description)
        .bind(&norm_type)
        .bind(&norm_prio)
        .bind(write.status_id)
        .bind(eid)
        .bind(item.reporter.is_some())
        .bind(reporter_id)
        .bind(assignee_known)
        .bind(ctx.importer)
        .bind(assignee_id)
        .execute(&mut *conn)
        .await
        .map_err(AppError::DatabaseError)?;
        eid
    } else {
        let issue_number = write.number.ok_or_else(|| {
            AppError::Internal("Import number plan has no number for a new issue".into())
        })?;
        sqlx::query_scalar::<_, Uuid>(
            r#"
            INSERT INTO issues (project_id, issue_number, title, description, type, priority, status_id, position, reporter_id, external_id, external_source, assignee_id)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
            RETURNING id
            "#,
        )
        .bind(ctx.project_id)
        .bind(issue_number)
        .bind(title)
        .bind(&description)
        .bind(&norm_type)
        .bind(&norm_prio)
        .bind(write.status_id)
        .bind(write.position)
        .bind(reporter_id.unwrap_or(ctx.importer))
        .bind(ext_opt)
        .bind(ctx.source_id.filter(|_| ext_opt.is_some()))
        .bind(assignee_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(AppError::DatabaseError)?
    };

    if assignee_known {
        // issue_assignees is the primary source; assignee_id mirrors it.
        sqlx::query("DELETE FROM issue_assignees WHERE issue_id = $1")
            .bind(issue_id)
            .execute(&mut *conn)
            .await
            .map_err(AppError::DatabaseError)?;
        if let Some(assignee) = assignee_id {
            sqlx::query(
                "INSERT INTO issue_assignees (issue_id, user_id, position) VALUES ($1, $2, 0)",
            )
            .bind(issue_id)
            .bind(assignee)
            .execute(&mut *conn)
            .await
            .map_err(AppError::DatabaseError)?;
        }
    }

    let label_names: Vec<&str> = item.labels.iter().map(String::as_str).collect();
    let attached_ids = labels.ensure(&mut *conn, &label_names).await?;
    if !attached_ids.is_empty() {
        sqlx::query(
            "INSERT INTO issue_labels (issue_id, label_id) SELECT $1, unnest($2::uuid[]) ON CONFLICT DO NOTHING",
        )
        .bind(issue_id)
        .bind(&attached_ids)
        .execute(&mut *conn)
        .await
        .map_err(AppError::DatabaseError)?;
    }

    Ok(if existing_id.is_some() {
        Written::Updated(issue_id)
    } else {
        Written::Created(issue_id)
    })
}

/// The labels of one workspace, by lower-cased name, for the length of one transaction.
///
/// `load` takes the workspace's advisory lock, which lasts until the transaction ends, so two
/// imports cannot both create `Backend` and `backend`. The normal label route does not take that
/// lock, so `ensure` also copes with a label that appears after the load.
///
/// A call to `ensure` that fails remembers nothing, not even the names it did insert before it
/// failed: the caller rolls its savepoint back, and those rows go with it. A call that succeeds
/// does remember its new labels, so a caller must not roll back to before such a call and keep
/// using the cache; it should `ensure` the names of a batch first, outside the savepoints.
#[doc(hidden)]
#[derive(Clone)]
pub struct LabelCache {
    workspace_id: Uuid,
    /// `None` for a cache that was never loaded: it can serve no names.
    known: Option<HashMap<String, Uuid>>,
}

impl LabelCache {
    /// Takes the workspace's label lock, then reads its labels.
    pub async fn load(
        tx: &mut Transaction<'_, Postgres>,
        workspace_id: Uuid,
    ) -> Result<Self, AppError> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("import-labels:{workspace_id}"))
            .execute(&mut **tx)
            .await
            .map_err(AppError::DatabaseError)?;
        let known = sqlx::query_as::<_, (Uuid, String)>(
            "SELECT id, name FROM labels WHERE workspace_id = $1",
        )
        .bind(workspace_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::DatabaseError)?
        .into_iter()
        .map(|(id, name)| (name.to_ascii_lowercase(), id))
        .collect();
        Ok(Self {
            workspace_id,
            known: Some(known),
        })
    }

    /// A cache that holds exactly these labels (lower-cased name, id) and takes no lock, for a
    /// transaction whose labels were made before it began (see `create_labels`).
    pub(crate) fn preloaded(workspace_id: Uuid, known: HashMap<String, Uuid>) -> Self {
        Self {
            workspace_id,
            known: Some(known),
        }
    }

    /// A cache for an import in which no row has a label: it takes no lock and reads nothing.
    pub fn none() -> Self {
        Self {
            workspace_id: Uuid::nil(),
            known: None,
        }
    }

    /// The IDs of the labels with these names, in order, creating the missing ones (trimmed,
    /// matched without regard to ASCII case, with the default colour). Blank names are left out.
    pub async fn ensure(
        &mut self,
        conn: &mut PgConnection,
        names: &[&str],
    ) -> Result<Vec<Uuid>, AppError> {
        let wanted: Vec<(String, &str)> = names
            .iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
            .map(|name| (name.to_ascii_lowercase(), name))
            .collect();
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        let known = self
            .known
            .as_mut()
            .ok_or_else(|| AppError::Internal("The label cache was not loaded".into()))?;
        let mut created: HashMap<String, Uuid> = HashMap::new();
        let mut ids = Vec::with_capacity(wanted.len());
        for (key, name) in wanted {
            let id = match known.get(&key).or_else(|| created.get(&key)) {
                Some(&id) => id,
                None => {
                    let id = insert_or_find_label(conn, self.workspace_id, name).await?;
                    created.insert(key, id);
                    id
                }
            };
            ids.push(id);
        }
        known.extend(created);
        Ok(ids)
    }
}

/// The longest label name the `labels` table holds, in characters.
pub(crate) const LABEL_MAX_CHARS: usize = 64;

/// Whether a label name can be stored: not blank, at most 64 characters, no NUL character.
/// `LabelCache::ensure` trims names, so the length is that of the trimmed name.
pub(crate) fn label_fits(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && name.chars().count() <= LABEL_MAX_CHARS && !name.contains('\0')
}

/// Makes the labels of a batch inside the transaction the caller gives, which should be short: it
/// holds the workspace's label lock until it ends. The caller begins it with whatever guard its
/// writes need (a run's lane checks that the run is still importing and the rows still its own),
/// and commits it before the batch is written, so the lock is not held for the whole write.
/// Names that cannot be stored are left out; an issue that carries one fails by itself when it is
/// written. The cache that is returned holds the labels of the batch and takes no lock.
pub(crate) async fn create_labels(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    names: &[&str],
) -> Result<LabelCache, AppError> {
    let fitting: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| label_fits(name))
        .collect();
    if fitting.is_empty() {
        return Ok(LabelCache::preloaded(workspace_id, HashMap::new()));
    }
    let mut cache = LabelCache::load(tx, workspace_id).await?;
    let ids = cache.ensure(tx, &fitting).await?;
    // `ensure` answers the ids in the order of the names it was given.
    let known = fitting
        .iter()
        .map(|name| name.trim().to_ascii_lowercase())
        .zip(ids)
        .collect();
    Ok(LabelCache::preloaded(workspace_id, known))
}

/// Inserts the label, or returns the one that already has this name.
async fn insert_or_find_label(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    name: &str,
) -> Result<Uuid, AppError> {
    // A label that a concurrent insert committed, or that vanished again before it is read,
    // takes another round; three rounds are far more than a real race needs.
    for _ in 0..3 {
        let inserted = sqlx::query_scalar::<_, Uuid>(
            "INSERT INTO labels (workspace_id, name, color) VALUES ($1, $2, '#64748b')
             ON CONFLICT (workspace_id, name) DO NOTHING RETURNING id",
        )
        .bind(workspace_id)
        .bind(name)
        .fetch_optional(&mut *conn)
        .await
        .map_err(AppError::DatabaseError)?;
        if let Some(id) = inserted {
            return Ok(id);
        }
        let existing = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM labels WHERE workspace_id = $1 AND name = $2",
        )
        .bind(workspace_id)
        .bind(name)
        .fetch_optional(&mut *conn)
        .await
        .map_err(AppError::DatabaseError)?;
        if let Some(id) = existing {
            return Ok(id);
        }
    }
    Err(AppError::Conflict(
        "A label changed while it was imported; try again".into(),
    ))
}

/// Creates the destination project with the default workflow and board. Returns its ID, its key
/// and its issue counter. A key the workspace already uses is refused by the database as before.
#[doc(hidden)]
pub async fn create_import_project(
    conn: &mut PgConnection,
    ws: Uuid,
    user: Uuid,
    name: &str,
    key: &str,
    description: Option<&str>,
) -> Result<(Uuid, String, i32), AppError> {
    let created = sqlx::query_as::<_, (Uuid, String, i32)>(
        "INSERT INTO projects (workspace_id, name, project_key, description) VALUES ($1, $2, $3, $4) RETURNING id, project_key, issue_counter",
    )
    .bind(ws)
    .bind(name)
    .bind(key)
    .bind(description)
    .fetch_one(&mut *conn)
    .await
    .map_err(AppError::DatabaseError)?;

    let default_cols = [
        ("Todo", "Todo", 0),
        ("In Progress", "InProgress", 1),
        ("In Review", "InReview", 2),
        ("Done", "Done", 3),
    ];
    for (name, category, pos) in default_cols {
        sqlx::query(
            "INSERT INTO issue_statuses (project_id, name, category, position) VALUES ($1, $2, $3, $4)",
        )
        .bind(created.0)
        .bind(name)
        .bind(category)
        .bind(pos)
        .execute(&mut *conn)
        .await
        .map_err(AppError::DatabaseError)?;
    }
    crate::domain::projects::boards::insert_default_board(&mut *conn, created.0, user).await?;
    Ok(created)
}

/// Maps a source status onto a workflow status: the explicit map first, then a status of that
/// name, then the category the words suggest, then the first status. `None` only when the
/// workflow has no statuses. `statuses` is (id, name, category) in position order.
pub(crate) fn resolve_status(
    name: &str,
    map: &HashMap<String, String>,
    statuses: &[(Uuid, String, String)],
) -> Option<Uuid> {
    let mapped_name = map.get(name).map(String::as_str).unwrap_or(name);
    let lower = mapped_name.trim().to_ascii_lowercase();
    if let Some(exact) = statuses
        .iter()
        .find(|(_, n, _)| n.to_ascii_lowercase() == lower)
    {
        return Some(exact.0);
    }
    let target_cat =
        if lower.contains("done") || lower.contains("closed") || lower.contains("resolved") {
            "Done"
        } else if lower.contains("review") {
            "InReview"
        } else if lower.contains("progress") || lower.contains("doing") || lower.contains("active")
        {
            "InProgress"
        } else {
            "Todo"
        };
    statuses
        .iter()
        .find(|(_, _, cat)| cat == target_cat)
        .or_else(|| statuses.first())
        .map(|r| r.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statuses() -> Vec<(Uuid, String, String)> {
        [
            "Backlog:Todo",
            "Doing:InProgress",
            "QA:InReview",
            "Shipped:Done",
        ]
        .iter()
        .map(|entry| {
            let (name, category) = entry.split_once(':').unwrap();
            (Uuid::new_v4(), name.to_string(), category.to_string())
        })
        .collect()
    }

    #[test]
    fn resolve_status_keeps_its_fallback_order() {
        let statuses = statuses();
        let id = |name: &str| statuses.iter().find(|s| s.1 == name).unwrap().0;
        let map: HashMap<String, String> = [("Open".to_string(), "Doing".to_string())]
            .into_iter()
            .collect();
        // An explicit mapping wins, matched case-insensitively and trimmed.
        assert_eq!(resolve_status("Open", &map, &statuses), Some(id("Doing")));
        assert_eq!(resolve_status(" qa ", &map, &statuses), Some(id("QA")));
        // Otherwise the words decide the category: done/closed/resolved, review, progress/doing/active.
        assert_eq!(
            resolve_status("Resolved", &map, &statuses),
            Some(id("Shipped"))
        );
        assert_eq!(
            resolve_status("Code review", &map, &statuses),
            Some(id("QA"))
        );
        assert_eq!(resolve_status("Active", &map, &statuses), Some(id("Doing")));
        assert_eq!(
            resolve_status("Whatever", &map, &statuses),
            Some(id("Backlog"))
        );
        // No status of the wanted category: the first status. No statuses: nothing.
        let todo_only = vec![statuses[0].clone()];
        assert_eq!(
            resolve_status("Closed", &map, &todo_only),
            Some(todo_only[0].0)
        );
        assert_eq!(resolve_status("Closed", &map, &[]), None);
    }
}
