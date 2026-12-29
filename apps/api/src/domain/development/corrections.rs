//! "Not this issue": a person says that a branch or pull request does not belong to an
//! issue, or takes that back.

use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;
use uuid::Uuid;

use super::{
    local, notify,
    owner::Keys,
    read::{github, Access, Item},
    Source,
};
use crate::common::{auth::AuthenticatedUser, error::AppError, state::AppState};
use crate::domain::workspaces::configuration;

#[derive(Debug, Deserialize)]
pub struct CorrectionRequest {
    source: String,
    repository_ref: String,
    kind: String,
    item: String,
}

/// A request that makes sense, with the repository's reference in its stored form.
struct Correction {
    source: Source,
    repository: String,
    kind: String,
    item: String,
}

fn check(payload: Result<Json<CorrectionRequest>, JsonRejection>) -> Result<Correction, AppError> {
    let invalid = |what: &str| AppError::BadRequest(format!("Invalid {what}"));
    let Json(request) = payload.map_err(|_| invalid("correction"))?;
    let (source, repository) = match request.source.as_str() {
        "github" => (
            Source::Github,
            request
                .repository_ref
                .parse::<i64>()
                .map(|id| id.to_string())
                .ok(),
        ),
        "kanbrix" => (
            Source::Kanbrix,
            Uuid::parse_str(&request.repository_ref)
                .map(|id| id.to_string())
                .ok(),
        ),
        _ => return Err(invalid("source")),
    };
    let repository = repository.ok_or_else(|| invalid("repository_ref"))?;
    if !matches!(request.kind.as_str(), "pull_request" | "branch") {
        return Err(invalid("kind"));
    }
    // PostgreSQL cannot store a NUL, and no name of a branch has a control character.
    if !(1..=255).contains(&request.item.chars().count())
        || request.item.chars().any(char::is_control)
    {
        return Err(invalid("item"));
    }
    Ok(Correction {
        source,
        repository,
        kind: request.kind,
        item: request.item,
    })
}

/// The access that another change of the issue takes.
async fn may_correct(state: &AppState, issue: Uuid, user: Uuid) -> Result<Access, AppError> {
    let access = Access::to(&mut *state.pool.acquire().await?, issue, user).await?;
    configuration::permit(&state.pool, access.workspace, &access.role, "edit_issues").await?;
    if access.role == "Viewer" {
        return Err(AppError::Forbidden("Viewers cannot edit issues".into()));
    }
    Ok(access)
}

pub async fn put(
    user: AuthenticatedUser,
    Path(issue): Path<Uuid>,
    State(state): State<AppState>,
    payload: Result<Json<CorrectionRequest>, JsonRejection>,
) -> Result<StatusCode, AppError> {
    let access = may_correct(&state, issue, user.id).await?;
    let correction = check(payload)?;
    // A repository that is hidden from the reader is as unknown as ever.
    let hidden = hidden(&state, &access, &correction).await?;
    if !hidden && is_removed(&state, &access, &correction).await? {
        return Ok(StatusCode::NO_CONTENT);
    }
    // Only what the issue has can be removed: anything else would let an editor read the
    // title of any pull request through `removed`.
    if hidden || !belongs(&state, &access, &correction).await? {
        return Err(AppError::NotFound("Repository not found".into()));
    }
    sqlx::query(
        "INSERT INTO development_corrections
             (workspace_id, issue_id, source, repository, kind, item, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
    )
    .bind(access.workspace)
    .bind(issue)
    .bind(correction.source.as_str())
    .bind(&correction.repository)
    .bind(&correction.kind)
    .bind(&correction.item)
    .bind(user.id)
    .execute(&state.pool)
    .await?;
    refresh(&state, &access).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete(
    user: AuthenticatedUser,
    Path(issue): Path<Uuid>,
    State(state): State<AppState>,
    payload: Result<Json<CorrectionRequest>, JsonRejection>,
) -> Result<StatusCode, AppError> {
    let access = may_correct(&state, issue, user.id).await?;
    let correction = check(payload)?;
    // A repository that is gone can be taken back; one that is hidden from the reader
    // stays as it is.
    if hidden(&state, &access, &correction).await? {
        return Ok(StatusCode::NO_CONTENT);
    }
    sqlx::query(
        "DELETE FROM development_corrections
         WHERE issue_id = $1 AND source = $2 AND repository = $3 AND kind = $4 AND item = $5",
    )
    .bind(issue)
    .bind(correction.source.as_str())
    .bind(&correction.repository)
    .bind(&correction.kind)
    .bind(&correction.item)
    .execute(&state.pool)
    .await?;
    refresh(&state, &access).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Whether the correction names a Kanbrix repository that the reader may not open.
async fn hidden(
    state: &AppState,
    access: &Access,
    correction: &Correction,
) -> Result<bool, AppError> {
    if correction.source != Source::Kanbrix {
        return Ok(false);
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM repositories WHERE workspace_id = $1 AND id::text = $2)",
    )
    .bind(access.workspace)
    .bind(&correction.repository)
    .fetch_one(&state.pool)
    .await?;
    Ok(exists
        && !local::repositories(&mut *state.pool.acquire().await?, access)
            .await?
            .iter()
            .any(|repository| repository.is(&correction.repository)))
}

async fn is_removed(
    state: &AppState,
    access: &Access,
    correction: &Correction,
) -> Result<bool, AppError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM development_corrections
                       WHERE issue_id = $1 AND source = $2 AND repository = $3
                         AND kind = $4 AND item = $5)",
    )
    .bind(access.issue)
    .bind(correction.source.as_str())
    .bind(&correction.repository)
    .bind(&correction.kind)
    .bind(&correction.item)
    .fetch_one(&state.pool)
    .await?)
}

/// Whether the issue lists the item for this reader. Only that item is read.
async fn belongs(
    state: &AppState,
    access: &Access,
    correction: &Correction,
) -> Result<bool, AppError> {
    let keys = Keys::load(
        &mut *state.pool.acquire().await?,
        access.workspace,
        access.issue,
    )
    .await?;
    let (repository, kind, item) = (
        correction.repository.as_str(),
        correction.kind.as_str(),
        correction.item.as_str(),
    );
    match correction.source {
        Source::Github => {
            let only = Item {
                repository_ref: repository,
                kind,
                name: item,
            };
            let mut conn = state.pool.acquire().await?;
            Ok(github(&mut conn, access.workspace, &keys, Some(only))
                .await?
                .listed(correction.source.as_str(), repository, kind, item)
                .is_some())
        }
        Source::Kanbrix => local::lists(&state.pool, access, &keys, repository, kind, item).await,
    }
}

/// Tells the open windows of the issue, and of the others its keys can mean.
async fn refresh(state: &AppState, access: &Access) -> Result<(), AppError> {
    let mut conn = state.pool.acquire().await?;
    let keys = Keys::load(&mut conn, access.workspace, access.issue).await?;
    let keys: Vec<_> = keys.all().cloned().collect();
    notify(&mut conn, access.workspace, &keys).await
}
