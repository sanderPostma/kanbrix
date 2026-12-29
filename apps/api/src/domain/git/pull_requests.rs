use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    common::{
        auth::{verify_workspace_membership, AuthenticatedUser, WorkspaceRole},
        error::AppError,
        state::AppState,
    },
    domain::{
        git::engine::{self, GitCommitSummary, GitDiffSummary},
        issues::key_history,
    },
};

#[derive(Debug, sqlx::FromRow)]
struct RepoMeta {
    id: Uuid,
    workspace_id: Uuid,
    project_id: Uuid,
    is_archived: bool,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct PullRequestResponse {
    pub id: Uuid,
    pub repository_id: Uuid,
    pub number: i32,
    pub title: String,
    pub body: String,
    pub state: String,
    pub is_draft: bool,
    pub source_branch: String,
    pub target_branch: String,
    pub head_sha: String,
    pub base_sha: String,
    pub merge_commit_sha: Option<String>,
    pub merge_strategy: Option<String>,
    pub author_id: Option<Uuid>,
    pub author_name: Option<String>,
    pub merged_by: Option<Uuid>,
    pub merged_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct PullRequestReviewResponse {
    pub id: Uuid,
    pub pull_request_id: Uuid,
    pub reviewer_id: Option<Uuid>,
    pub reviewer_name: Option<String>,
    pub reviewer_label: Option<String>,
    pub state: String,
    pub body: String,
    pub commit_sha: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct PullRequestLineCommentResponse {
    pub id: Uuid,
    pub pull_request_id: Uuid,
    pub review_id: Option<Uuid>,
    pub path: String,
    pub side: String,
    pub line: i32,
    pub body: String,
    pub resolved_at: Option<DateTime<Utc>>,
    pub author_id: Option<Uuid>,
    pub author_name: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct LinkedIssueSummary {
    pub issue_id: Uuid,
    pub identifier: String,
    pub title: String,
    pub auto_close: bool,
}

#[derive(Debug, Serialize)]
pub struct PullRequestDetailResponse {
    pub pull_request: PullRequestResponse,
    pub reviews: Vec<PullRequestReviewResponse>,
    pub comments: Vec<PullRequestLineCommentResponse>,
    pub linked_issues: Vec<LinkedIssueSummary>,
}

#[derive(Debug, Serialize)]
pub struct PullRequestDiffResponse {
    pub diff: GitDiffSummary,
    pub commits: Vec<GitCommitSummary>,
}

#[derive(Debug, Deserialize)]
pub struct ListPullsQuery {
    pub state: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreatePullRequest {
    pub title: String,
    pub body: Option<String>,
    pub source_branch: String,
    pub target_branch: String,
    pub is_draft: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct UpdatePullRequest {
    pub title: Option<String>,
    pub body: Option<String>,
    pub state: Option<String>,
    pub is_draft: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct MergePullRequest {
    pub strategy: Option<String>,
    pub commit_message: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateReviewRequest {
    pub state: String,
    pub body: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateLineCommentRequest {
    pub path: String,
    pub side: Option<String>,
    pub line: i32,
    pub body: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateLineCommentRequest {
    pub resolved: Option<bool>,
    pub body: Option<String>,
}

async fn load_repo_access(
    pool: &sqlx::PgPool,
    repo_id: Uuid,
    user_id: Uuid,
) -> Result<(RepoMeta, WorkspaceRole), AppError> {
    let repo = sqlx::query_as::<_, RepoMeta>(
        "SELECT id, workspace_id, project_id, is_archived FROM repositories WHERE id = $1",
    )
    .bind(repo_id)
    .fetch_optional(pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Repository not found".into()))?;

    let role = verify_workspace_membership(pool, repo.workspace_id, user_id).await?;
    Ok((repo, role))
}

async fn fetch_pr(
    pool: &sqlx::PgPool,
    repo_id: Uuid,
    pr_id: Uuid,
) -> Result<PullRequestResponse, AppError> {
    sqlx::query_as::<_, PullRequestResponse>(
        r#"
        SELECT pr.id, pr.repository_id, pr.number, pr.title, pr.body, pr.state, pr.is_draft,
               pr.source_branch, pr.target_branch, pr.head_sha, pr.base_sha,
               pr.merge_commit_sha, pr.merge_strategy, pr.author_id,
               u.name AS author_name, pr.merged_by, pr.merged_at, pr.created_at, pr.updated_at
        FROM pull_requests pr
        LEFT JOIN users u ON u.id = pr.author_id
        WHERE pr.id = $1 AND pr.repository_id = $2
        "#,
    )
    .bind(pr_id)
    .bind(repo_id)
    .fetch_optional(pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Pull request not found".into()))
}

/// The issue keys that `new_text` closes, each with the time it was written: `created_at`,
/// or `edited_at` for a key that an edit of `old_text` adds. A number has no leading zeros.
fn dated_keys(
    old_text: Option<&str>,
    new_text: &str,
    created_at: DateTime<Utc>,
    edited_at: DateTime<Utc>,
) -> Vec<(String, DateTime<Utc>)> {
    let closed_keys = |text: &str| {
        let mut keys = Vec::new();
        for identifier in engine::extract_closing_issue_identifiers(text) {
            let Some((prefix, number)) = identifier.split_once('-') else {
                continue;
            };
            let Ok(number) = number.parse::<i32>() else {
                continue;
            };
            let key = format!("{prefix}-{number}");
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        keys
    };
    let old_keys = old_text.map(closed_keys);
    closed_keys(new_text)
        .into_iter()
        .map(|key| {
            let added = old_keys.as_ref().is_some_and(|old| !old.contains(&key));
            (key, if added { edited_at } else { created_at })
        })
        .collect()
}

/// Links the pull request to the issues of its project that the dated keys name,
/// leaving out a key that changed hands since it was written.
async fn sync_linked_issues(
    pool: &sqlx::PgPool,
    project_id: Uuid,
    pr_id: Uuid,
    keys: &[(String, DateTime<Utc>)],
) -> Result<(), AppError> {
    if keys.is_empty() {
        return Ok(());
    }
    let mut conn = pool.acquire().await?;
    let project: Option<(Uuid, String)> =
        sqlx::query_as("SELECT workspace_id, project_key FROM projects WHERE id = $1")
            .bind(project_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(AppError::DatabaseError)?;
    let Some((workspace_id, project_key)) = project else {
        return Ok(());
    };

    for (ident, written_at) in keys {
        let Some((key, num_str)) = ident.split_once('-') else {
            continue;
        };
        if !key.eq_ignore_ascii_case(&project_key) {
            continue;
        }
        let Ok(issue_num) = num_str.parse::<i32>() else {
            continue;
        };
        let issue_id: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM issues WHERE project_id = $1 AND issue_number = $2")
                .bind(project_id)
                .bind(issue_num)
                .fetch_optional(&mut *conn)
                .await
                .map_err(AppError::DatabaseError)?;
        let Some(issue_id) = issue_id else {
            continue;
        };
        if !key_history::is_trusted(
            &mut conn,
            workspace_id,
            &format!("{project_key}-{issue_num}"),
            issue_id,
            Some(*written_at),
        )
        .await?
        {
            continue;
        }

        let _ = sqlx::query(
            r#"
            INSERT INTO pull_request_issues (pull_request_id, issue_id, auto_close)
            VALUES ($1, $2, TRUE)
            ON CONFLICT (pull_request_id, issue_id) DO NOTHING
            "#,
        )
        .bind(pr_id)
        .bind(issue_id)
        .execute(&mut *conn)
        .await;
    }
    Ok(())
}

pub async fn list_pull_requests(
    auth_user: AuthenticatedUser,
    Path(repo_id): Path<Uuid>,
    Query(query): Query<ListPullsQuery>,
    State(state): State<AppState>,
) -> Result<Json<Vec<PullRequestResponse>>, AppError> {
    let (_repo, _) = load_repo_access(&state.pool, repo_id, auth_user.id).await?;
    let filter_state = query.state.as_deref().unwrap_or("all");

    let rows = if matches!(filter_state, "open" | "merged" | "closed") {
        sqlx::query_as::<_, PullRequestResponse>(
            r#"
            SELECT pr.id, pr.repository_id, pr.number, pr.title, pr.body, pr.state, pr.is_draft,
                   pr.source_branch, pr.target_branch, pr.head_sha, pr.base_sha,
                   pr.merge_commit_sha, pr.merge_strategy, pr.author_id,
                   u.name AS author_name, pr.merged_by, pr.merged_at, pr.created_at, pr.updated_at
            FROM pull_requests pr
            LEFT JOIN users u ON u.id = pr.author_id
            WHERE pr.repository_id = $1 AND pr.state = $2
            ORDER BY pr.number DESC
            "#,
        )
        .bind(repo_id)
        .bind(filter_state)
        .fetch_all(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?
    } else {
        sqlx::query_as::<_, PullRequestResponse>(
            r#"
            SELECT pr.id, pr.repository_id, pr.number, pr.title, pr.body, pr.state, pr.is_draft,
                   pr.source_branch, pr.target_branch, pr.head_sha, pr.base_sha,
                   pr.merge_commit_sha, pr.merge_strategy, pr.author_id,
                   u.name AS author_name, pr.merged_by, pr.merged_at, pr.created_at, pr.updated_at
            FROM pull_requests pr
            LEFT JOIN users u ON u.id = pr.author_id
            WHERE pr.repository_id = $1
            ORDER BY pr.number DESC
            "#,
        )
        .bind(repo_id)
        .fetch_all(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?
    };

    Ok(Json(rows))
}

pub async fn create_pull_request(
    auth_user: AuthenticatedUser,
    Path(repo_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(payload): Json<CreatePullRequest>,
) -> Result<(StatusCode, Json<PullRequestResponse>), AppError> {
    let (repo, role) = load_repo_access(&state.pool, repo_id, auth_user.id).await?;
    if !role.can_edit_project() {
        return Err(AppError::Forbidden(
            "You do not have permission to open pull requests".into(),
        ));
    }
    if repo.is_archived {
        return Err(AppError::Forbidden("Repository is archived".into()));
    }

    let title = payload.title.trim();
    if title.is_empty() || title.len() > 255 {
        return Err(AppError::ValidationError(
            "Pull request title must be 1 to 255 characters".into(),
        ));
    }
    let source = payload.source_branch.trim();
    let target = payload.target_branch.trim();
    engine::validate_git_ref(source)?;
    engine::validate_git_ref(target)?;
    if source == target {
        return Err(AppError::ValidationError(
            "Source and target branches must be different".into(),
        ));
    }

    let disk_path = engine::repo_disk_path(repo.workspace_id, repo.id);
    let head_sha = engine::resolve_ref_oid(&disk_path, source)
        .await
        .unwrap_or_default();
    let base_sha = engine::resolve_ref_oid(&disk_path, target)
        .await
        .unwrap_or_default();

    let next_num: i32 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(number), 0) + 1 FROM pull_requests WHERE repository_id = $1",
    )
    .bind(repo_id)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let body = payload.body.unwrap_or_default().trim().to_string();
    let (pr_id, created_at): (Uuid, DateTime<Utc>) = sqlx::query_as(
        r#"
        INSERT INTO pull_requests (
            repository_id, number, title, body, is_draft,
            source_branch, target_branch, head_sha, base_sha, author_id
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
        RETURNING id, created_at
        "#,
    )
    .bind(repo_id)
    .bind(next_num)
    .bind(title)
    .bind(&body)
    .bind(payload.is_draft.unwrap_or(false))
    .bind(source)
    .bind(target)
    .bind(&head_sha)
    .bind(&base_sha)
    .bind(auth_user.id)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let combined = format!("{title}\n{body}");
    let keys = dated_keys(None, &combined, created_at, created_at);
    sync_linked_issues(&state.pool, repo.project_id, pr_id, &keys).await?;

    let created = fetch_pr(&state.pool, repo_id, pr_id).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn get_pull_request(
    auth_user: AuthenticatedUser,
    Path((repo_id, pr_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
) -> Result<Json<PullRequestDetailResponse>, AppError> {
    let (_repo, _) = load_repo_access(&state.pool, repo_id, auth_user.id).await?;
    let pull_request = fetch_pr(&state.pool, repo_id, pr_id).await?;

    let reviews = sqlx::query_as::<_, PullRequestReviewResponse>(
        r#"
        SELECT r.id, r.pull_request_id, r.reviewer_id, u.name AS reviewer_name,
               r.reviewer_label, r.state, r.body, r.commit_sha, r.created_at
        FROM pull_request_reviews r
        LEFT JOIN users u ON u.id = r.reviewer_id
        WHERE r.pull_request_id = $1
        ORDER BY r.created_at ASC
        "#,
    )
    .bind(pr_id)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let comments = sqlx::query_as::<_, PullRequestLineCommentResponse>(
        r#"
        SELECT c.id, c.pull_request_id, c.review_id, c.path, c.side, c.line,
               c.body, c.resolved_at, c.author_id, u.name AS author_name, c.created_at
        FROM pull_request_line_comments c
        LEFT JOIN users u ON u.id = c.author_id
        WHERE c.pull_request_id = $1
        ORDER BY c.path ASC, c.line ASC, c.created_at ASC
        "#,
    )
    .bind(pr_id)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let linked_issues = sqlx::query_as::<_, LinkedIssueSummary>(
        r#"
        SELECT pri.issue_id, (p.project_key || '-' || i.issue_number::text) AS identifier,
               i.title, pri.auto_close
        FROM pull_request_issues pri
        JOIN issues i ON i.id = pri.issue_id
        JOIN projects p ON p.id = i.project_id
        WHERE pri.pull_request_id = $1
        ORDER BY i.issue_number ASC
        "#,
    )
    .bind(pr_id)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok(Json(PullRequestDetailResponse {
        pull_request,
        reviews,
        comments,
        linked_issues,
    }))
}

pub async fn update_pull_request(
    auth_user: AuthenticatedUser,
    Path((repo_id, pr_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
    Json(payload): Json<UpdatePullRequest>,
) -> Result<Json<PullRequestResponse>, AppError> {
    let (repo, role) = load_repo_access(&state.pool, repo_id, auth_user.id).await?;
    if !role.can_edit_project() {
        return Err(AppError::Forbidden(
            "You do not have permission to update pull requests".into(),
        ));
    }
    let existing = fetch_pr(&state.pool, repo_id, pr_id).await?;
    if existing.state == "merged" {
        return Err(AppError::Conflict(
            "Merged pull requests cannot be modified".into(),
        ));
    }

    let title = payload
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&existing.title)
        .to_string();
    let body = payload
        .body
        .as_deref()
        .map(str::trim)
        .unwrap_or(&existing.body)
        .to_string();
    let next_state = match payload.state.as_deref() {
        Some("open") => "open",
        Some("closed") => "closed",
        None => existing.state.as_str(),
        _ => {
            return Err(AppError::ValidationError(
                "State must be 'open' or 'closed'".into(),
            ))
        }
    };
    let is_draft = payload.is_draft.unwrap_or(existing.is_draft);

    let edited_at: DateTime<Utc> = sqlx::query_scalar(
        r#"
        UPDATE pull_requests
        SET title = $1, body = $2, state = $3, is_draft = $4, updated_at = NOW()
        WHERE id = $5 AND repository_id = $6
        RETURNING updated_at
        "#,
    )
    .bind(&title)
    .bind(&body)
    .bind(next_state)
    .bind(is_draft)
    .bind(pr_id)
    .bind(repo_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Pull request not found".into()))?;

    let keys = dated_keys(
        Some(&format!("{}\n{}", existing.title, existing.body)),
        &format!("{title}\n{body}"),
        existing.created_at,
        edited_at,
    );
    sync_linked_issues(&state.pool, repo.project_id, pr_id, &keys).await?;

    let updated = fetch_pr(&state.pool, repo_id, pr_id).await?;
    Ok(Json(updated))
}

pub async fn get_pull_request_diff(
    auth_user: AuthenticatedUser,
    Path((repo_id, pr_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
) -> Result<Json<PullRequestDiffResponse>, AppError> {
    let (repo, _) = load_repo_access(&state.pool, repo_id, auth_user.id).await?;
    let pr = fetch_pr(&state.pool, repo_id, pr_id).await?;
    let disk_path = engine::repo_disk_path(repo.workspace_id, repo.id);

    let diff = engine::diff_refs(&disk_path, &pr.target_branch, &pr.source_branch).await?;
    let commits =
        engine::commits_between(&disk_path, &pr.target_branch, &pr.source_branch, 50).await?;

    Ok(Json(PullRequestDiffResponse { diff, commits }))
}

#[derive(Debug, sqlx::FromRow)]
struct ProtectionRuleRow {
    branch_pattern: String,
    required_approvals: i32,
    require_status_checks: bool,
}

pub async fn merge_pull_request(
    auth_user: AuthenticatedUser,
    Path((repo_id, pr_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
    Json(payload): Json<MergePullRequest>,
) -> Result<Json<PullRequestResponse>, AppError> {
    let (repo, role) = load_repo_access(&state.pool, repo_id, auth_user.id).await?;
    if !role.can_edit_project() {
        return Err(AppError::Forbidden(
            "You do not have permission to merge pull requests".into(),
        ));
    }
    if repo.is_archived {
        return Err(AppError::Forbidden("Repository is archived".into()));
    }
    let pr = fetch_pr(&state.pool, repo_id, pr_id).await?;
    if pr.state != "open" {
        return Err(AppError::Conflict(
            "Only open pull requests can be merged".into(),
        ));
    }
    if pr.is_draft {
        return Err(AppError::Conflict(
            "Mark the pull request ready for review before merging".into(),
        ));
    }

    // Enforce branch protection rules on target_branch.
    let rules = sqlx::query_as::<_, ProtectionRuleRow>(
        r#"
        SELECT branch_pattern, required_approvals, require_status_checks
        FROM branch_protection_rules
        WHERE repository_id = $1
        "#,
    )
    .bind(repo_id)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let mut cached_approvals: Option<i64> = None;
    let mut cached_failed_or_pending: Option<i64> = None;

    for rule in rules {
        if !engine::branch_matches_pattern(&pr.target_branch, &rule.branch_pattern) {
            continue;
        }
        if rule.required_approvals > 0 {
            let approvals = match cached_approvals {
                Some(count) => count,
                None => {
                    let count: i64 = sqlx::query_scalar(
                        r#"
                        SELECT COUNT(DISTINCT reviewer_id)
                        FROM pull_request_reviews
                        WHERE pull_request_id = $1 AND state = 'approved'
                        "#,
                    )
                    .bind(pr_id)
                    .fetch_one(&state.pool)
                    .await
                    .map_err(AppError::DatabaseError)?;
                    cached_approvals = Some(count);
                    count
                }
            };
            if approvals < i64::from(rule.required_approvals) {
                return Err(AppError::Conflict(format!(
                    "Branch '{}' requires {} approving review(s) (currently {})",
                    pr.target_branch, rule.required_approvals, approvals
                )));
            }
        }
        if rule.require_status_checks && !pr.head_sha.is_empty() {
            let failed_or_pending = match cached_failed_or_pending {
                Some(count) => count,
                None => {
                    let count: i64 = sqlx::query_scalar(
                        r#"
                        SELECT COUNT(*)
                        FROM ci_commit_statuses
                        WHERE repository_id = $1 AND commit_sha = $2 AND state <> 'success'
                        "#,
                    )
                    .bind(repo_id)
                    .bind(&pr.head_sha)
                    .fetch_one(&state.pool)
                    .await
                    .map_err(AppError::DatabaseError)?;
                    cached_failed_or_pending = Some(count);
                    count
                }
            };
            if failed_or_pending > 0 {
                return Err(AppError::Conflict(
                    "All required CI status checks must succeed before merging".into(),
                ));
            }
        }
    }

    let strategy = payload.strategy.as_deref().unwrap_or("merge");
    let commit_msg = payload
        .commit_message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Merge pull request #{}: {}", pr.number, pr.title));

    let author_email: String = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
        .bind(auth_user.id)
        .fetch_optional(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?
        .unwrap_or_else(|| "noreply@kanbrix.local".into());

    let disk_path = engine::repo_disk_path(repo.workspace_id, repo.id);
    let merge_sha = engine::merge_branches(
        &disk_path,
        &pr.source_branch,
        &pr.target_branch,
        strategy,
        &commit_msg,
        &auth_user.name,
        &author_email,
    )
    .await?;

    sqlx::query(
        r#"
        UPDATE pull_requests
        SET state = 'merged', merge_commit_sha = $1, merge_strategy = $2,
            merged_by = $3, merged_at = NOW(), updated_at = NOW()
        WHERE id = $4
        "#,
    )
    .bind(&merge_sha)
    .bind(strategy)
    .bind(auth_user.id)
    .bind(pr_id)
    .execute(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    // Auto-close linked Kanbrix issues by moving them to the project's Done status.
    let done_status_id: Option<Uuid> = sqlx::query_scalar(
        r#"
        SELECT id FROM issue_statuses
        WHERE project_id = $1 AND LOWER(category) = 'done'
        ORDER BY position DESC
        LIMIT 1
        "#,
    )
    .bind(repo.project_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    if let Some(done_id) = done_status_id {
        let _ = sqlx::query(
            r#"
            UPDATE issues
            SET status_id = $1, updated_at = NOW()
            WHERE id IN (
                SELECT issue_id FROM pull_request_issues
                WHERE pull_request_id = $2 AND auto_close = TRUE
            )
            "#,
        )
        .bind(done_id)
        .bind(pr_id)
        .execute(&state.pool)
        .await;
    }

    let merged = fetch_pr(&state.pool, repo_id, pr_id).await?;
    Ok(Json(merged))
}

pub async fn create_review(
    auth_user: AuthenticatedUser,
    Path((repo_id, pr_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
    Json(payload): Json<CreateReviewRequest>,
) -> Result<(StatusCode, Json<PullRequestReviewResponse>), AppError> {
    let (_repo, role) = load_repo_access(&state.pool, repo_id, auth_user.id).await?;
    if !role.can_edit_project() {
        return Err(AppError::Forbidden(
            "You do not have permission to review pull requests".into(),
        ));
    }
    let pr = fetch_pr(&state.pool, repo_id, pr_id).await?;
    if !matches!(
        payload.state.as_str(),
        "approved" | "changes_requested" | "commented"
    ) {
        return Err(AppError::ValidationError(
            "Review state must be 'approved', 'changes_requested', or 'commented'".into(),
        ));
    }

    let body = payload.body.unwrap_or_default().trim().to_string();
    let review_id: Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO pull_request_reviews (
            pull_request_id, reviewer_id, state, body, commit_sha
        )
        VALUES ($1, $2, $3, $4, $5)
        RETURNING id
        "#,
    )
    .bind(pr_id)
    .bind(auth_user.id)
    .bind(&payload.state)
    .bind(&body)
    .bind(&pr.head_sha)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let row = sqlx::query_as::<_, PullRequestReviewResponse>(
        r#"
        SELECT r.id, r.pull_request_id, r.reviewer_id, u.name AS reviewer_name,
               r.reviewer_label, r.state, r.body, r.commit_sha, r.created_at
        FROM pull_request_reviews r
        LEFT JOIN users u ON u.id = r.reviewer_id
        WHERE r.id = $1
        "#,
    )
    .bind(review_id)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok((StatusCode::CREATED, Json(row)))
}

pub async fn create_line_comment(
    auth_user: AuthenticatedUser,
    Path((repo_id, pr_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
    Json(payload): Json<CreateLineCommentRequest>,
) -> Result<(StatusCode, Json<PullRequestLineCommentResponse>), AppError> {
    let (_repo, role) = load_repo_access(&state.pool, repo_id, auth_user.id).await?;
    if !role.can_edit_project() {
        return Err(AppError::Forbidden(
            "You do not have permission to comment on pull requests".into(),
        ));
    }
    let _pr = fetch_pr(&state.pool, repo_id, pr_id).await?;
    let path = engine::validate_repo_path(&payload.path)?;
    if path.is_empty() || payload.line <= 0 {
        return Err(AppError::ValidationError(
            "Valid file path and positive line number are required".into(),
        ));
    }
    let side = payload.side.as_deref().unwrap_or("new");
    if !matches!(side, "old" | "new") {
        return Err(AppError::ValidationError(
            "Side must be 'old' or 'new'".into(),
        ));
    }
    let body = payload.body.trim();
    if body.is_empty() {
        return Err(AppError::ValidationError("Comment body is required".into()));
    }

    let comment_id: Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO pull_request_line_comments (
            pull_request_id, path, side, line, body, author_id
        )
        VALUES ($1, $2, $3, $4, $5, $6)
        RETURNING id
        "#,
    )
    .bind(pr_id)
    .bind(&path)
    .bind(side)
    .bind(payload.line)
    .bind(body)
    .bind(auth_user.id)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let row = sqlx::query_as::<_, PullRequestLineCommentResponse>(
        r#"
        SELECT c.id, c.pull_request_id, c.review_id, c.path, c.side, c.line,
               c.body, c.resolved_at, c.author_id, u.name AS author_name, c.created_at
        FROM pull_request_line_comments c
        LEFT JOIN users u ON u.id = c.author_id
        WHERE c.id = $1
        "#,
    )
    .bind(comment_id)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok((StatusCode::CREATED, Json(row)))
}

pub async fn update_line_comment(
    auth_user: AuthenticatedUser,
    Path((repo_id, pr_id, comment_id)): Path<(Uuid, Uuid, Uuid)>,
    State(state): State<AppState>,
    Json(payload): Json<UpdateLineCommentRequest>,
) -> Result<Json<PullRequestLineCommentResponse>, AppError> {
    let (_repo, role) = load_repo_access(&state.pool, repo_id, auth_user.id).await?;
    if !role.can_edit_project() {
        return Err(AppError::Forbidden(
            "You do not have permission to update PR comments".into(),
        ));
    }

    if let Some(resolved) = payload.resolved {
        let resolved_at = if resolved { Some(Utc::now()) } else { None };
        sqlx::query(
            r#"
            UPDATE pull_request_line_comments
            SET resolved_at = $1
            WHERE id = $2 AND pull_request_id = $3
            "#,
        )
        .bind(resolved_at)
        .bind(comment_id)
        .bind(pr_id)
        .execute(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?;
    }

    if let Some(body) = payload.body.as_deref().map(str::trim) {
        if !body.is_empty() {
            sqlx::query(
                r#"
                UPDATE pull_request_line_comments
                SET body = $1
                WHERE id = $2 AND pull_request_id = $3 AND author_id = $4
                "#,
            )
            .bind(body)
            .bind(comment_id)
            .bind(pr_id)
            .bind(auth_user.id)
            .execute(&state.pool)
            .await
            .map_err(AppError::DatabaseError)?;
        }
    }

    let row = sqlx::query_as::<_, PullRequestLineCommentResponse>(
        r#"
        SELECT c.id, c.pull_request_id, c.review_id, c.path, c.side, c.line,
               c.body, c.resolved_at, c.author_id, u.name AS author_name, c.created_at
        FROM pull_request_line_comments c
        LEFT JOIN users u ON u.id = c.author_id
        WHERE c.id = $1 AND c.pull_request_id = $2
        "#,
    )
    .bind(comment_id)
    .bind(pr_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Comment not found".into()))?;

    Ok(Json(row))
}

pub async fn delete_line_comment(
    auth_user: AuthenticatedUser,
    Path((repo_id, pr_id, comment_id)): Path<(Uuid, Uuid, Uuid)>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let (_repo, role) = load_repo_access(&state.pool, repo_id, auth_user.id).await?;
    let res = if role.can_manage_workspace() {
        sqlx::query("DELETE FROM pull_request_line_comments WHERE id = $1 AND pull_request_id = $2")
            .bind(comment_id)
            .bind(pr_id)
            .execute(&state.pool)
            .await
            .map_err(AppError::DatabaseError)?
    } else {
        sqlx::query(
            r#"
            DELETE FROM pull_request_line_comments
            WHERE id = $1 AND pull_request_id = $2 AND author_id = $3
            "#,
        )
        .bind(comment_id)
        .bind(pr_id)
        .bind(auth_user.id)
        .execute(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?
    };
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Comment not found".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Runs an automated Kanbrix AI Bot review over the PR diff and posts structured findings.
pub async fn ai_review_pull_request(
    auth_user: AuthenticatedUser,
    Path((repo_id, pr_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<PullRequestReviewResponse>), AppError> {
    let (repo, role) = load_repo_access(&state.pool, repo_id, auth_user.id).await?;
    if !role.can_edit_project() {
        return Err(AppError::Forbidden(
            "You do not have permission to trigger AI code review".into(),
        ));
    }
    let pr = fetch_pr(&state.pool, repo_id, pr_id).await?;
    let disk_path = engine::repo_disk_path(repo.workspace_id, repo.id);
    let diff = engine::diff_refs(&disk_path, &pr.target_branch, &pr.source_branch)
        .await
        .ok();

    let mut findings = Vec::new();
    let mut total_adds = 0u32;
    let mut total_dels = 0u32;
    let mut has_tests = false;

    if let Some(ref d) = diff {
        for f in &d.files {
            total_adds = total_adds.saturating_add(f.additions);
            total_dels = total_dels.saturating_add(f.deletions);
            let lower = f.path.to_ascii_lowercase();
            if lower.contains("test") || lower.contains("spec") {
                has_tests = true;
            }
        }
        let added_lines: Vec<&str> = d
            .diff
            .lines()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
            .collect();
        if added_lines.iter().any(|l| l.contains(".unwrap()")) {
            findings.push(
                "- **Panic safety:** Found `.unwrap()` in added code; consider propagating errors with `?` or handling `None`/`Err` explicitly.",
            );
        }
        if added_lines
            .iter()
            .any(|l| l.contains("console.log(") || l.contains("dbg!("))
        {
            findings.push(
                "- **Debug output:** Detected `console.log` / `dbg!` statements in added lines; remove before merging.",
            );
        }
        if added_lines
            .iter()
            .any(|l| l.contains("TODO") || l.contains("FIXME"))
        {
            findings.push(
                "- **Open TODOs:** Added lines contain `TODO`/`FIXME` markers; track follow-ups as Kanbrix issues.",
            );
        }
        if added_lines.iter().any(|l| {
            l.contains("dangerouslySetInnerHTML") || l.contains("eval(") || l.contains("SELECT *")
        }) {
            findings.push(
                "- **Security check:** Review added HTML injection / dynamic eval / wildcard SQL patterns carefully.",
            );
        }
        if total_adds > 400 {
            findings.push(
                "- **PR size:** Large change (+400 lines); consider splitting into smaller focused commits for faster review.",
            );
        }
        if !d.files.is_empty() && !has_tests {
            findings.push(
                "- **Test coverage:** No test files were modified in this diff; add unit or integration coverage if behavior changed.",
            );
        }
    }

    let summary = if findings.is_empty() {
        format!(
            "### Kanbrix AI Code Review\n\nChecked **{}** file(s) (`+{total_adds}` / `-{total_dels}`).\n\nNo high-risk patterns, debug leftovers, or panic hotspots detected. Looks clean to review!",
            diff.as_ref().map(|d| d.files.len()).unwrap_or(0)
        )
    } else {
        format!(
            "### Kanbrix AI Code Review\n\nChecked **{}** file(s) (`+{total_adds}` / `-{total_dels}`).\n\n**Findings:**\n{}",
            diff.as_ref().map(|d| d.files.len()).unwrap_or(0),
            findings.join("\n")
        )
    };

    let review_id: Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO pull_request_reviews (
            pull_request_id, reviewer_id, reviewer_label, state, body, commit_sha
        )
        VALUES ($1, NULL, 'Kanbrix AI Bot', 'commented', $2, $3)
        RETURNING id
        "#,
    )
    .bind(pr_id)
    .bind(&summary)
    .bind(&pr.head_sha)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let row = sqlx::query_as::<_, PullRequestReviewResponse>(
        r#"
        SELECT r.id, r.pull_request_id, r.reviewer_id, u.name AS reviewer_name,
               r.reviewer_label, r.state, r.body, r.commit_sha, r.created_at
        FROM pull_request_reviews r
        LEFT JOIN users u ON u.id = r.reviewer_id
        WHERE r.id = $1
        "#,
    )
    .bind(review_id)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok((StatusCode::CREATED, Json(row)))
}

#[cfg(test)]
mod tests {
    use super::dated_keys;
    use chrono::{Duration, Utc};

    #[test]
    fn a_key_is_as_old_as_the_text_it_first_appeared_in() {
        let created = Utc::now();
        let edited = created + Duration::days(1);
        let text = "Closes KEY-007\nFixes KEY-8, closes key-7";

        assert_eq!(
            dated_keys(None, text, created, edited),
            [("KEY-7".into(), created), ("KEY-8".into(), created)]
        );
        assert_eq!(
            dated_keys(Some("Closes key-7"), text, created, edited),
            [("KEY-7".into(), created), ("KEY-8".into(), edited)]
        );
    }
}
