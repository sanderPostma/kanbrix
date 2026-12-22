//! The report of an import run, in pages: what became of every issue, which did not get the
//! number of its key, and what could not be copied. The sections and their rows are the ones of
//! the report the page downloads for a single import, so that the page can put the same file
//! together from the pages.
//!
//! Each section is read by keyset: a page starts after the last row of the one before, in an
//! order that does not change while the run goes on. The pages of a run that is still working are
//! provisional, though: a row that only gets its outcome, or its failure, after the cursor has
//! passed it is not in the pages read before, so a download of the report starts again once the
//! run has finished. A row holds names, numbers and the reasons of failures. It never holds a
//! description, the text of a comment, a token or an email address.
//!
//! A row of an issue that has no key (the scan never read it) carries `source_issue_id`, the
//! numeric id Jira gave it, so that a person can still find the issue. Rows with a key do not.

use crate::common::error::AppError;
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

/// Most rows one page holds, and its default.
pub(super) const MAX_LIMIT: i64 = 1000;

/// The sections of the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Section {
    Outcomes,
    NumberCollisions,
    ContentFailures,
    RestrictedComments,
    RemovedComments,
    EmptyComments,
    RestrictedFiles,
    RemovedFiles,
}

impl Section {
    pub(super) fn parse(name: Option<&str>) -> Result<Self, AppError> {
        Ok(match name {
            Some("outcomes") => Section::Outcomes,
            Some("number_collisions") => Section::NumberCollisions,
            Some("content_failures") => Section::ContentFailures,
            Some("restricted_comments") => Section::RestrictedComments,
            Some("removed_comments") => Section::RemovedComments,
            Some("empty_comments") => Section::EmptyComments,
            Some("restricted_files") => Section::RestrictedFiles,
            Some("removed_files") => Section::RemovedFiles,
            _ => {
                return Err(AppError::BadRequest(
                    "The section must be one of outcomes, number_collisions, content_failures, \
                     restricted_comments, removed_comments, empty_comments, restricted_files \
                     or removed_files"
                        .into(),
                ))
            }
        })
    }
}

fn bad_cursor() -> AppError {
    AppError::BadRequest("The cursor is not one this report gave".into())
}

/// A cursor that is a row number.
fn parse_seq(after: Option<&str>) -> Result<i32, AppError> {
    match after {
        None => Ok(0),
        Some(text) => text
            .parse::<i32>()
            .ok()
            .filter(|seq| *seq >= 0)
            .ok_or_else(bad_cursor),
    }
}

/// One page of a section and the cursor of the next, `None` after the last. `limit` is 1 to
/// `MAX_LIMIT`.
pub(super) async fn page(
    pool: &PgPool,
    run_id: Uuid,
    section: Section,
    after: Option<&str>,
    limit: i64,
) -> Result<(Vec<Value>, Option<String>), AppError> {
    // One row more than asked for tells whether there is a next page.
    let take = limit + 1;
    let (mut rows, mut cursors) = match section {
        Section::Outcomes => outcomes(pool, run_id, parse_seq(after)?, take).await?,
        Section::NumberCollisions => {
            number_collisions(pool, run_id, parse_seq(after)?, take).await?
        }
        Section::ContentFailures => content_failures(pool, run_id, after, take).await?,
        Section::RestrictedComments => {
            counts(pool, run_id, "restricted_comments", parse_seq(after)?, take).await?
        }
        Section::RemovedComments => {
            counts(pool, run_id, "removed_comments", parse_seq(after)?, take).await?
        }
        Section::EmptyComments => {
            counts(pool, run_id, "empty_comments", parse_seq(after)?, take).await?
        }
        Section::RestrictedFiles => restricted_files(pool, run_id, parse_seq(after)?, take).await?,
        Section::RemovedFiles => removed_files(pool, run_id, parse_seq(after)?, take).await?,
    };
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let next = if rows.len() > limit {
        rows.truncate(limit);
        cursors.truncate(limit);
        cursors.pop()
    } else {
        None
    };
    Ok((rows, next))
}

type Page = (Vec<Value>, Vec<String>);

/// A row of the outcomes: row, key, Jira's id, issue, state and reason.
type OutcomeRow = (
    i32,
    Option<String>,
    Option<String>,
    Option<Uuid>,
    String,
    Option<String>,
);

/// Every listed issue, once, in the order of the listing. An issue that has not been imported
/// (the run was stopped first, or it is still to come) is `not_imported`.
async fn outcomes(pool: &PgPool, run_id: Uuid, after: i32, take: i64) -> Result<Page, AppError> {
    let rows: Vec<OutcomeRow> = sqlx::query_as(
        "SELECT seq, external_id, source_issue_id, issue_id, state, reason FROM import_run_issues
         WHERE run_id = $1 AND seq > $2 ORDER BY seq LIMIT $3",
    )
    .bind(run_id)
    .bind(after)
    .bind(take)
    .fetch_all(pool)
    .await?;
    let cursors = rows.iter().map(|row| row.0.to_string()).collect();
    let rows = rows
        .into_iter()
        .map(
            |(seq, external_id, source_issue_id, issue_id, state, reason)| {
                let result = match state.as_str() {
                    "created" | "updated" | "skipped" | "failed" => state.as_str(),
                    _ => "not_imported",
                };
                let mut row = json!({"row": seq, "external_id": external_id, "result": result});
                if external_id.is_none() {
                    row["source_issue_id"] = json!(source_issue_id);
                }
                if let Some(issue_id) = issue_id {
                    row["issue_id"] = json!(issue_id);
                }
                if let Some(reason) = reason {
                    row["reason"] = json!(reason);
                }
                row
            },
        )
        .collect();
    Ok((rows, cursors))
}

/// A row of the number collisions: row, key, issue, requested and assigned number.
type CollisionRow = (i32, Option<String>, Option<Uuid>, i32, i32);

/// The issues the run created on another number than the one of their key, which was taken.
async fn number_collisions(
    pool: &PgPool,
    run_id: Uuid,
    after: i32,
    take: i64,
) -> Result<Page, AppError> {
    let rows: Vec<CollisionRow> = sqlx::query_as(
        "SELECT seq, external_id, issue_id, requested_number, planned_number
         FROM import_run_issues
         WHERE run_id = $1 AND seq > $2 AND requested_number IS NOT NULL AND state = 'created'
         ORDER BY seq LIMIT $3",
    )
    .bind(run_id)
    .bind(after)
    .bind(take)
    .fetch_all(pool)
    .await?;
    let cursors = rows.iter().map(|row| row.0.to_string()).collect();
    let rows = rows
        .into_iter()
        .map(|(seq, external_id, issue_id, requested, assigned)| {
            json!({"row": seq, "external_id": external_id, "issue_id": issue_id,
                   "requested_number": requested, "assigned_number": assigned})
        })
        .collect();
    Ok((rows, cursors))
}

/// A row of the content failures: row, kind, position, file, key, Jira's id and error.
type ContentFailureRow = (
    i32,
    i32,
    i32,
    String,
    Option<String>,
    Option<String>,
    String,
);

/// One row for each thread that could not be copied and each file that could not be copied, by
/// issue; within an issue the thread comes first, then the files in the order of Jira.
async fn content_failures(
    pool: &PgPool,
    run_id: Uuid,
    after: Option<&str>,
    take: i64,
) -> Result<Page, AppError> {
    // `seq:kind:position:file`, where the file id is the rest of the text.
    let (seq, kind, position, file) = match after {
        None => (0, 0, 0, String::new()),
        Some(text) => {
            let mut parts = text.splitn(4, ':');
            let mut next = || parts.next().ok_or_else(bad_cursor);
            let seq = next()?.parse::<i32>().map_err(|_| bad_cursor())?;
            let kind = next()?.parse::<i32>().map_err(|_| bad_cursor())?;
            let position = next()?.parse::<i32>().map_err(|_| bad_cursor())?;
            let file = next()?.to_string();
            if seq < 0 || !(0..=1).contains(&kind) {
                return Err(bad_cursor());
            }
            (seq, kind, position, file)
        }
    };
    let rows: Vec<ContentFailureRow> = sqlx::query_as(
        r#"WITH failures AS (
               SELECT seq, 0 AS kind, 0 AS position, ''::text AS file_id, external_id,
                      source_issue_id, COALESCE(comments_error, '') AS error
               FROM import_run_issues WHERE run_id = $1 AND comments_state = 'failed'
               UNION ALL
               SELECT f.seq, 1, f.position, f.source_file_id, i.external_id,
                      i.source_issue_id, f.filename || ': ' || COALESCE(f.reason, '')
               FROM import_run_files f
               JOIN import_run_issues i ON i.run_id = f.run_id AND i.seq = f.seq
               WHERE f.run_id = $1 AND f.state = 'failed')
           SELECT seq, kind, position, file_id, external_id, source_issue_id, error FROM failures
           WHERE (seq, kind, position, file_id COLLATE "C") > ($2, $3, $4, $5::text COLLATE "C")
           ORDER BY seq, kind, position, file_id COLLATE "C" LIMIT $6"#,
    )
    .bind(run_id)
    .bind(seq)
    .bind(kind)
    .bind(position)
    .bind(&file)
    .bind(take)
    .fetch_all(pool)
    .await?;
    let cursors = rows
        .iter()
        .map(|(seq, kind, position, file, ..)| format!("{seq}:{kind}:{position}:{file}"))
        .collect();
    let rows = rows
        .into_iter()
        .map(|(_, _, _, _, issue_key, source_issue_id, error)| {
            let mut row = json!({"issue_key": issue_key, "error": error});
            if issue_key.is_none() {
                row["source_issue_id"] = json!(source_issue_id);
            }
            row
        })
        .collect();
    Ok((rows, cursors))
}

/// The issues that have a count above zero in one of the counters of the comments, by issue.
async fn counts(
    pool: &PgPool,
    run_id: Uuid,
    column: &'static str,
    after: i32,
    take: i64,
) -> Result<Page, AppError> {
    // The column is one of three names in this file, never text of a request.
    let sql = format!(
        "SELECT seq, external_id, {column} FROM import_run_issues
         WHERE run_id = $1 AND seq > $2 AND {column} > 0 ORDER BY seq LIMIT $3"
    );
    let rows: Vec<(i32, Option<String>, i32)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(run_id)
        .bind(after)
        .bind(take)
        .fetch_all(pool)
        .await?;
    let cursors = rows.iter().map(|row| row.0.to_string()).collect();
    let rows = rows
        .into_iter()
        .map(|(_, issue_key, count)| json!({"issue_key": issue_key, "count": count}))
        .collect();
    Ok((rows, cursors))
}

/// The names of the files that were left out because of restricted comments, by issue.
async fn restricted_files(
    pool: &PgPool,
    run_id: Uuid,
    after: i32,
    take: i64,
) -> Result<Page, AppError> {
    let rows: Vec<FilesRow> = sqlx::query_as(
        r#"SELECT f.seq, i.external_id,
                  array_agg(f.filename ORDER BY f.position, f.source_file_id COLLATE "C")
           FROM import_run_files f
           JOIN import_run_issues i ON i.run_id = f.run_id AND i.seq = f.seq
           WHERE f.run_id = $1 AND f.seq > $2 AND f.state = 'left_out'
           GROUP BY f.seq, i.external_id ORDER BY f.seq LIMIT $3"#,
    )
    .bind(run_id)
    .bind(after)
    .bind(take)
    .fetch_all(pool)
    .await?;
    Ok(files_page(rows))
}

/// The names of the copies that were removed because restricted comments may embed them, by issue.
async fn removed_files(
    pool: &PgPool,
    run_id: Uuid,
    after: i32,
    take: i64,
) -> Result<Page, AppError> {
    let rows: Vec<FilesRow> = sqlx::query_as(
        "SELECT seq, external_id, removed_files FROM import_run_issues
         WHERE run_id = $1 AND seq > $2 AND removed_files <> '{}' ORDER BY seq LIMIT $3",
    )
    .bind(run_id)
    .bind(after)
    .bind(take)
    .fetch_all(pool)
    .await?;
    Ok(files_page(rows))
}

/// A row of a section that names files: row, key and names.
type FilesRow = (i32, Option<String>, Vec<String>);

fn files_page(rows: Vec<FilesRow>) -> Page {
    let cursors = rows.iter().map(|row| row.0.to_string()).collect();
    let rows = rows
        .into_iter()
        .map(|(_, issue_key, files)| json!({"issue_key": issue_key, "files": files}))
        .collect();
    (rows, cursors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_section_has_a_name_and_other_names_are_refused() {
        for name in [
            "outcomes",
            "number_collisions",
            "content_failures",
            "restricted_comments",
            "removed_comments",
            "empty_comments",
            "restricted_files",
            "removed_files",
        ] {
            assert!(Section::parse(Some(name)).is_ok(), "{name}");
        }
        for name in [
            None,
            Some(""),
            Some("Outcomes"),
            Some("people"),
            Some("outcomes "),
        ] {
            assert!(
                matches!(Section::parse(name), Err(AppError::BadRequest(_))),
                "{name:?}"
            );
        }
    }

    #[test]
    fn a_row_number_cursor_is_a_number_from_zero() {
        assert_eq!(parse_seq(None).unwrap(), 0);
        assert_eq!(parse_seq(Some("0")).unwrap(), 0);
        assert_eq!(parse_seq(Some("17")).unwrap(), 17);
        for text in ["", "-1", "1.5", "x", " 1", "99999999999"] {
            assert!(
                matches!(parse_seq(Some(text)), Err(AppError::BadRequest(_))),
                "{text:?}"
            );
        }
    }
}
