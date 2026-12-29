use std::collections::HashMap;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use uuid::Uuid;
use validator::Validate;

use crate::{
    common::{auth::AuthenticatedUser, error::AppError, state::AppState},
    domain::issues::dto::{
        CreateIssueRequest, IssueAssignee, IssueFilterQuery, IssueResponse, ReorderIssueRequest,
        UpdateIssueRequest,
    },
    domain::labels::dto::Label,
    domain::notifications::mentions::{notify_new_mentions, MentionTarget},
    domain::workspaces::configuration::Configuration,
};

async fn fetch_issue_labels<'e>(
    issue_id: Uuid,
    executor: impl sqlx::PgExecutor<'e>,
) -> Result<Vec<Label>, AppError> {
    sqlx::query_as::<_, Label>(
        r#"
        SELECT l.id, l.workspace_id, l.name, l.color
        FROM labels l
        JOIN issue_labels il ON l.id = il.label_id
        WHERE il.issue_id = $1
        ORDER BY l.name
        "#,
    )
    .bind(issue_id)
    .fetch_all(executor)
    .await
    .map_err(AppError::DatabaseError)
}

fn dedupe_uuids(ids: &[Uuid]) -> Vec<Uuid> {
    let mut out = Vec::with_capacity(ids.len());
    for &id in ids {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

async fn fetch_issue_assignees<'e>(
    issue_id: Uuid,
    executor: impl sqlx::PgExecutor<'e>,
) -> Result<Vec<IssueAssignee>, AppError> {
    sqlx::query_as::<_, IssueAssignee>(
        r#"
        SELECT u.id AS user_id, u.name, u.avatar_url
        FROM issue_assignees ia
        JOIN users u ON u.id = ia.user_id
        WHERE ia.issue_id = $1
        ORDER BY ia.position ASC, ia.assigned_at ASC
        "#,
    )
    .bind(issue_id)
    .fetch_all(executor)
    .await
    .map_err(AppError::DatabaseError)
}

async fn replace_issue_assignees(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    issue_id: Uuid,
    workspace_id: Uuid,
    user_ids: &[Uuid],
) -> Result<Vec<Uuid>, AppError> {
    let deduped = dedupe_uuids(user_ids);
    if !deduped.is_empty() {
        let member_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM workspace_members WHERE workspace_id = $1 AND user_id = ANY($2)",
        )
        .bind(workspace_id)
        .bind(&deduped)
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::DatabaseError)?;
        if member_count as usize != deduped.len() {
            return Err(AppError::BadRequest(
                "One or more assignees are not members of this workspace".into(),
            ));
        }
    }

    sqlx::query("DELETE FROM issue_assignees WHERE issue_id = $1")
        .bind(issue_id)
        .execute(&mut **tx)
        .await
        .map_err(AppError::DatabaseError)?;

    if !deduped.is_empty() {
        sqlx::query(
            "INSERT INTO issue_assignees (issue_id, user_id, position)
             SELECT $1, u.user_id, (u.ord - 1)::int
             FROM unnest($2::uuid[]) WITH ORDINALITY AS u(user_id, ord)
             ON CONFLICT DO NOTHING",
        )
        .bind(issue_id)
        .bind(&deduped)
        .execute(&mut **tx)
        .await
        .map_err(AppError::DatabaseError)?;
    }

    Ok(deduped)
}

/// Issues returned when a request names no limit. The web client pages by the same number.
const DEFAULT_ISSUE_PAGE: i64 = 500;

#[utoipa::path(get,path="/api/v1/projects/{project_id}/issues",params(("project_id"=Uuid,Path,description="project id"),("field_id"=Option<String>,Query,description="field id"),("field_value"=Option<String>,Query,description="field value"),("status_id"=Option<Uuid>,Query,description="status id"),("board_id"=Option<Uuid>,Query,description="filter by board id"),("assignee_id"=Option<Uuid>,Query,description="assignee id"),("type"=Option<String>,Query,description="type"),("priority"=Option<String>,Query,description="priority"),("sprint_id"=Option<Uuid>,Query,description="sprint id"),("active_sprint"=Option<bool>,Query,description="Only issues in a running sprint"),("exclude_completed_sprints"=Option<bool>,Query,description="Leave out issues in a completed sprint"),("label_id"=Option<Uuid>,Query,description="filter by label id"),("label_ids"=Option<String>,Query,description="comma-separated label ids (issues having ALL specified labels)"),("search"=Option<String>,Query,description="search"),("limit"=Option<i64>,Query,description="limit"),("offset"=Option<i64>,Query,description="offset"),("unassigned"=Option<bool>,Query,description="unassigned"),("open_only"=Option<bool>,Query,description="Exclude completed issues"),("flagged"=Option<bool>,Query,description="Filter by flagged status"),("recently_updated"=Option<bool>,Query,description="Updated within the last 24 hours"),("due_before"=Option<String>,Query,description="due before")),responses((status=200,body=[IssueResponse])))]
pub async fn list_project_issues(
    auth_user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    Query(filters): Query<IssueFilterQuery>,
    State(state): State<AppState>,
) -> Result<Json<Vec<IssueResponse>>, AppError> {
    // Tenant check
    let has_access = sqlx::query_scalar::<_, i32>(
        r#"
        SELECT 1
        FROM projects p
        JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
        WHERE p.id = $1
          AND wm.user_id = $2
          AND (
              NOT p.is_private
              OR wm.role IN ('Owner', 'Admin')
              OR EXISTS (
                  SELECT 1 FROM project_members pm
                  WHERE pm.project_id = p.id AND pm.user_id = $2
              )
          )
        "#,
    )
    .bind(project_id)
    .bind(auth_user.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .is_some();

    if !has_access {
        return Err(AppError::NotFound(
            "Project not found or access denied".into(),
        ));
    }

    let search_term = filters.search.as_ref().map(|s| s.trim().to_lowercase());

    #[derive(sqlx::FromRow)]
    struct ProjectIssueRow {
        id: Uuid,
        project_id: Uuid,
        project_key: String,
        issue_number: i32,
        title: String,
        description: Option<String>,
        r#type: String,
        priority: String,
        status_id: Uuid,
        status_name: String,
        status_category: String,
        board_id: Option<Uuid>,
        assignee_id: Option<Uuid>,
        assignee_name: Option<String>,
        assignee_avatar_url: Option<String>,
        reporter_id: Uuid,
        reporter_name: String,
        reporter_avatar_url: Option<String>,
        custom_values: serde_json::Value,
        parent_issue_id: Option<Uuid>,
        sprint_id: Option<Uuid>,
        release_id: Option<Uuid>,
        component_id: Option<Uuid>,
        resolution: Option<String>,
        security_level: String,
        flagged: bool,
        flag_reason: Option<String>,
        story_points: Option<i32>,
        position: f64,
        start_date: Option<chrono::DateTime<chrono::Utc>>,
        due_date: Option<chrono::DateTime<chrono::Utc>>,
        created_at: chrono::DateTime<chrono::Utc>,
        updated_at: chrono::DateTime<chrono::Utc>,
    }

    let limit = filters
        .limit
        .map(|limit| limit.clamp(1, 101))
        .unwrap_or(DEFAULT_ISSUE_PAGE);
    let rows = sqlx::query_as::<_, ProjectIssueRow>(
        r#"
        SELECT i.id, i.project_id, p.project_key, i.issue_number, i.title, i.description,
               i.type, i.priority, i.status_id, s.name AS status_name, s.category AS status_category,
               i.board_id, i.assignee_id, u_assignee.name AS assignee_name,
               u_assignee.avatar_url AS assignee_avatar_url,
               i.reporter_id, u_reporter.name AS reporter_name,
               u_reporter.avatar_url AS reporter_avatar_url,
               i.custom_values, i.parent_issue_id, i.sprint_id, i.release_id, i.component_id,
               i.resolution, i.security_level, i.flagged, i.flag_reason, i.story_points, i.position, i.start_date, i.due_date,
               i.created_at, i.updated_at
        FROM issues i
        JOIN projects p ON i.project_id = p.id
        JOIN issue_statuses s ON i.status_id = s.id
        LEFT JOIN users u_assignee ON i.assignee_id = u_assignee.id
        JOIN users u_reporter ON i.reporter_id = u_reporter.id
        WHERE i.project_id = $1
          AND i.archived_at IS NULL
          AND ($2::uuid IS NULL OR i.status_id = $2)
          AND ($3::uuid IS NULL OR i.assignee_id = $3 OR EXISTS (
              SELECT 1 FROM issue_assignees ia WHERE ia.issue_id = i.id AND ia.user_id = $3
          ))
          AND ($4::varchar IS NULL OR i.type = $4)
          AND ($5::varchar IS NULL OR i.priority = $5)
          AND ($6::uuid IS NULL OR i.sprint_id = $6)
          AND ($7::varchar IS NULL OR (
                strpos(LOWER(i.title), $7) > 0 OR
                strpos(LOWER(COALESCE(i.description, '')), $7) > 0 OR
                strpos(LOWER(CONCAT(p.project_key, '-', i.issue_number)), $7) > 0
          ))
          AND (NOT $8::boolean OR (
              i.assignee_id IS NULL AND NOT EXISTS (
                  SELECT 1 FROM issue_assignees ia WHERE ia.issue_id = i.id
              )
          ))
          AND ($9::timestamptz IS NULL OR (workflow_category_bucket(i.project_id, s.category) <> 'Done' AND i.due_date < $9))
          AND (($10::text IS NULL OR $11::text IS NULL) OR (i.custom_values->>$10)=$11 OR (jsonb_typeof(i.custom_values->$10)='array' AND (i.custom_values->$10) ? $11))
          AND ($12::boolean IS NOT TRUE OR i.updated_at >= CURRENT_TIMESTAMP - INTERVAL '24 hours')
          AND ($15::uuid IS NULL OR EXISTS (
              SELECT 1 FROM issue_labels il WHERE il.issue_id = i.id AND il.label_id = $15
          ))
          AND ($16::uuid[] IS NULL OR $16 <@ ARRAY(
              SELECT il.label_id FROM issue_labels il WHERE il.issue_id = i.id
          ))
          AND (NOT $17::boolean OR workflow_category_bucket(i.project_id, s.category) <> 'Done')
          AND ($18::uuid IS NULL OR i.board_id = $18 OR (
              i.board_id IS NULL AND EXISTS (
                  SELECT 1 FROM project_boards pb
                  WHERE pb.id = $18 AND pb.project_id = i.project_id AND pb.is_default = TRUE
              )
          ))
          AND ($19::boolean IS NULL OR i.flagged = $19)
          AND (NOT $20::boolean OR EXISTS (
              SELECT 1 FROM sprints sp WHERE sp.id = i.sprint_id AND sp.status = 'active'
          ))
          AND (NOT $21::boolean OR NOT EXISTS (
              SELECT 1 FROM sprints sp WHERE sp.id = i.sprint_id AND sp.status = 'completed'
          ))
        ORDER BY i.position, i.created_at, i.id
        LIMIT $13 OFFSET $14
        "#,
    )
    .bind(project_id)
    .bind(filters.status_id)
    .bind(filters.assignee_id)
    .bind(&filters.r#type)
    .bind(&filters.priority)
    .bind(filters.sprint_id)
    .bind(&search_term)
    .bind(filters.unassigned.unwrap_or(false))
    .bind(filters.due_before)
    .bind(&filters.field_id)
    .bind(&filters.field_value)
    .bind(filters.recently_updated.unwrap_or(false))
    .bind(limit)
    .bind(filters.offset.unwrap_or(0).max(0))
    .bind(filters.label_id)
    .bind(filters.label_ids.as_deref())
    .bind(filters.open_only.unwrap_or(false))
    .bind(filters.board_id)
    .bind(filters.flagged)
    .bind(filters.active_sprint.unwrap_or(false))
    .bind(filters.exclude_completed_sprints.unwrap_or(false))
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let issue_ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let mut labels_map: HashMap<Uuid, Vec<Label>> = HashMap::new();
    let mut assignees_map: HashMap<Uuid, Vec<IssueAssignee>> = HashMap::new();
    let mut subtask_counts: HashMap<Uuid, (i64, i64)> = HashMap::new();
    if !issue_ids.is_empty() {
        let labels_fut = sqlx::query_as::<_, (Uuid, Uuid, Uuid, String, String)>(
            r#"
            SELECT il.issue_id, l.id, l.workspace_id, l.name, l.color
            FROM issue_labels il
            JOIN labels l ON l.id = il.label_id
            WHERE il.issue_id = ANY($1)
            ORDER BY l.name
            "#,
        )
        .bind(&issue_ids)
        .fetch_all(&state.pool);

        let assignees_fut = sqlx::query_as::<_, (Uuid, Uuid, String, Option<String>)>(
            r#"
            SELECT ia.issue_id, u.id AS user_id, u.name, u.avatar_url
            FROM issue_assignees ia
            JOIN users u ON u.id = ia.user_id
            WHERE ia.issue_id = ANY($1)
            ORDER BY ia.position ASC, ia.assigned_at ASC
            "#,
        )
        .bind(&issue_ids)
        .fetch_all(&state.pool);

        let subtasks_fut = sqlx::query_as::<_, (Uuid, i64, i64)>(
            r#"
            SELECT c.parent_issue_id,
                   COUNT(*)::bigint AS total,
                   COUNT(*) FILTER (
                       WHERE workflow_category_bucket(c.project_id, st.category) = 'Done'
                   )::bigint AS done
            FROM issues c
            JOIN issue_statuses st ON st.id = c.status_id
            WHERE c.parent_issue_id = ANY($1) AND c.archived_at IS NULL
            GROUP BY c.parent_issue_id
            "#,
        )
        .bind(&issue_ids)
        .fetch_all(&state.pool);

        let (all_labels, all_assignees, counts) =
            tokio::try_join!(labels_fut, assignees_fut, subtasks_fut)
                .map_err(AppError::DatabaseError)?;

        for (issue_id, id, workspace_id, name, color) in all_labels {
            labels_map.entry(issue_id).or_default().push(Label {
                id,
                workspace_id,
                name,
                color,
            });
        }
        for (issue_id, user_id, name, avatar_url) in all_assignees {
            assignees_map
                .entry(issue_id)
                .or_default()
                .push(IssueAssignee {
                    user_id,
                    name,
                    avatar_url,
                });
        }
        for (parent_id, total, done) in counts {
            subtask_counts.insert(parent_id, (total, done));
        }
    }

    let issues = rows
        .into_iter()
        .map(|r| {
            let labels = labels_map.remove(&r.id).unwrap_or_default();
            let mut assignees = assignees_map.remove(&r.id).unwrap_or_default();
            if assignees.is_empty() {
                if let (Some(user_id), Some(name)) = (r.assignee_id, r.assignee_name.clone()) {
                    assignees.push(IssueAssignee {
                        user_id,
                        name,
                        avatar_url: r.assignee_avatar_url.clone(),
                    });
                }
            }
            let (subtask_count, subtask_done_count) =
                subtask_counts.get(&r.id).copied().unwrap_or((0, 0));
            let identifier = format!("{}-{}", r.project_key, r.issue_number);
            IssueResponse {
                id: r.id,
                project_id: r.project_id,
                project_key: r.project_key,
                issue_number: r.issue_number,
                identifier,
                title: r.title,
                description: r.description,
                r#type: r.r#type,
                priority: r.priority,
                status_id: r.status_id,
                status_name: r.status_name,
                status_category: r.status_category,
                board_id: r.board_id,
                assignee_id: r.assignee_id,
                assignee_name: r.assignee_name,
                assignee_avatar_url: r.assignee_avatar_url,
                assignees,
                reporter_id: r.reporter_id,
                reporter_name: r.reporter_name,
                reporter_avatar_url: r.reporter_avatar_url,
                parent_issue_id: r.parent_issue_id,
                sprint_id: r.sprint_id,
                release_id: r.release_id,
                component_id: r.component_id,
                resolution: r.resolution,
                security_level: r.security_level,
                flagged: r.flagged,
                flag_reason: r.flag_reason,
                story_points: r.story_points,
                position: r.position,
                custom_values: r.custom_values,
                start_date: r.start_date,
                due_date: r.due_date,
                created_at: r.created_at,
                updated_at: r.updated_at,
                labels,
                subtask_count,
                subtask_done_count,
            }
        })
        .collect();

    Ok(Json(issues))
}

async fn issue_position_before(
    tx: &mut sqlx::PgConnection,
    project_id: Uuid,
    status_id: Uuid,
    before_issue_id: Uuid,
) -> Result<f64, AppError> {
    let (position, previous) = sqlx::query_as::<_, (f64, Option<f64>)>(
        "SELECT position, previous_position FROM (
            SELECT id, position, LAG(position) OVER (ORDER BY position, created_at, id) AS previous_position
            FROM issues WHERE project_id = $1 AND status_id = $2
        ) ordered WHERE id = $3",
    )
    .bind(project_id)
    .bind(status_id)
    .bind(before_issue_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::BadRequest("The issue you selected is no longer in this column".into()))?;

    let insertion = previous.map_or(position - 1000.0, |previous| {
        previous / 2.0 + position / 2.0
    });
    if insertion.is_finite()
        && insertion < position
        && previous.is_none_or(|previous| insertion > previous)
    {
        return Ok(insertion);
    }

    // Keep the existing order when two positions are equal or too close for a midpoint.
    let (position,) = sqlx::query_as::<_, (f64,)>(
        "WITH ordered AS (
            SELECT id, ROW_NUMBER() OVER (ORDER BY position, created_at, id) * 1000.0 AS position
            FROM issues WHERE project_id = $1 AND status_id = $2
        ), renumbered AS (
            UPDATE issues SET position = ordered.position FROM ordered WHERE issues.id = ordered.id
            RETURNING issues.id, issues.position
        ) SELECT position FROM renumbered WHERE id = $3",
    )
    .bind(project_id)
    .bind(status_id)
    .bind(before_issue_id)
    .fetch_one(tx)
    .await?;
    Ok(position - 500.0)
}

#[utoipa::path(post,path="/api/v1/projects/{project_id}/issues",params(("project_id"=Uuid,Path,description="project id")),request_body=CreateIssueRequest,responses((status=201,body=IssueResponse)))]
pub async fn create_issue(
    auth_user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(mut payload): Json<CreateIssueRequest>,
) -> Result<(StatusCode, Json<IssueResponse>), AppError> {
    payload
        .validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;

    // Check project and workspace membership
    let (workspace_id, project_key, role): (Uuid, String, String) = sqlx::query_as(
        r#"
        SELECT p.workspace_id, p.project_key, wm.role
        FROM projects p
        JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
        WHERE p.id = $1
          AND wm.user_id = $2
          AND (
              NOT p.is_private
              OR wm.role IN ('Owner', 'Admin')
              OR EXISTS (
                  SELECT 1 FROM project_members pm
                  WHERE pm.project_id = p.id AND pm.user_id = $2
              )
          )
        "#,
    )
    .bind(project_id)
    .bind(auth_user.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Project not found or access denied".into()))?;

    crate::domain::workspaces::configuration::permit(
        &state.pool,
        workspace_id,
        &role,
        "edit_issues",
    )
    .await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden("Viewers cannot create issues".into()));
    }

    let mut tx = state.pool.begin().await?;
    let cfg =
        crate::domain::workspaces::configuration::effective(&mut tx, workspace_id, project_id)
            .await?;
    let subtasks = std::mem::take(&mut payload.subtasks);
    let links = std::mem::take(&mut payload.links);
    let parent = create_issue_in_transaction(
        &mut tx,
        &auth_user,
        project_id,
        workspace_id,
        &project_key,
        &cfg,
        payload,
    )
    .await?;

    for link in links {
        super::relations::insert_link(&mut tx, workspace_id, parent.id, link).await?;
    }

    let default_subtask_type = cfg
        .types
        .iter()
        .find(|kind| kind.eq_ignore_ascii_case("subtask"))
        .or_else(|| cfg.types.iter().find(|kind| kind.as_str() == "Task"));
    let default_subtask_priority = cfg
        .priorities
        .iter()
        .find(|priority| priority.as_str() == "Medium");
    for subtask in subtasks {
        create_issue_in_transaction(
            &mut tx,
            &auth_user,
            project_id,
            proj.workspace_id,
            &proj.project_key,
            &cfg,
            CreateIssueRequest {
                title: subtask.title,
                r#type: subtask.r#type.or_else(|| default_subtask_type.cloned()),
                priority: subtask
                    .priority
                    .or_else(|| default_subtask_priority.cloned()),
                custom_values: subtask.custom_values,
                status_id: parent.status_id,
                board_id: parent.board_id,
                parent_issue_id: Some(parent.id),
                ..Default::default()
            },
        )
        .await?;
    }
    tx.commit().await.map_err(AppError::DatabaseError)?;
    Ok((StatusCode::CREATED, Json(parent)))
}

async fn create_issue_in_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    auth_user: &AuthenticatedUser,
    project_id: Uuid,
    workspace_id: Uuid,
    project_key: &str,
    cfg: &Configuration,
    payload: CreateIssueRequest,
) -> Result<IssueResponse, AppError> {
    let issue_type = payload.r#type.unwrap_or_else(|| cfg.types[0].clone());
    let issue_priority = payload
        .priority
        .unwrap_or_else(|| cfg.priorities[0].clone());
    if !cfg.types.contains(&issue_type) || !cfg.priorities.contains(&issue_priority) {
        return Err(AppError::BadRequest("Unknown type or priority".into()));
    }
    let values = payload
        .custom_values
        .unwrap_or_else(|| serde_json::json!({}));
    crate::domain::workspaces::configuration::validate_values(
        cfg,
        &issue_type,
        &values,
        &serde_json::Value::Null,
    )?;
    // Atomically increment project issue counter
    let updated_proj = sqlx::query!(
        r#"
        UPDATE projects
        SET issue_counter = issue_counter + 1
        WHERE id = $1
        RETURNING issue_counter
        "#,
        project_id
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::DatabaseError)?;

    let issue_number = updated_proj.issue_counter;

    let new_pos = if let Some(before_issue_id) = payload.before_issue_id {
        issue_position_before(tx, project_id, payload.status_id, before_issue_id).await?
    } else {
        let max_pos_row = sqlx::query!(
            r#"
        SELECT COALESCE(MAX(position), 0.0) as max_pos
        FROM issues
        WHERE status_id = $1
        "#,
            payload.status_id
        )
        .fetch_one(&mut **tx)
        .await?;
        max_pos_row.max_pos.unwrap_or(0.0) + 1000.0
    };

    let resolved_board_id: Option<Uuid> = if let Some(bid) = payload.board_id {
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM project_boards WHERE id = $1 AND project_id = $2)",
        )
        .bind(bid)
        .bind(project_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::DatabaseError)?;
        if !valid {
            return Err(AppError::BadRequest(
                "Invalid board for this project".into(),
            ));
        }
        Some(bid)
    } else {
        sqlx::query_scalar(
            "SELECT id FROM project_boards WHERE project_id = $1 ORDER BY is_default DESC, position ASC, created_at ASC LIMIT 1",
        )
        .bind(project_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::DatabaseError)?
    };

    let resolved_assignee_ids = match payload.assignee_ids {
        Some(ref ids) => dedupe_uuids(ids),
        None => payload.assignee_id.into_iter().collect(),
    };
    let primary_assignee_id = resolved_assignee_ids.first().copied();

    let issue = sqlx::query!(
        r#"
        INSERT INTO issues (
            project_id, issue_number, title, description, type, priority,
            status_id, assignee_id, reporter_id, parent_issue_id, sprint_id,
            story_points, position, due_date, custom_values
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
        RETURNING id, project_id, issue_number, title, description, type, priority,
                  status_id, assignee_id, reporter_id, parent_issue_id, sprint_id,
                  story_points, position, due_date, custom_values, created_at, updated_at
        "#,
        project_id,
        issue_number,
        payload.title,
        payload.description,
        issue_type,
        issue_priority,
        payload.status_id,
        primary_assignee_id,
        auth_user.id,
        payload.parent_issue_id,
        payload.sprint_id,
        payload.story_points,
        new_pos,
        payload.due_date,
        values
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::DatabaseError)?;

    let flagged = payload.flagged.unwrap_or(false);
    let flag_reason = if flagged {
        payload
            .flag_reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    } else {
        None
    };

    if let Some(bid) = resolved_board_id {
        sqlx::query("UPDATE issues SET board_id = $2 WHERE id = $1")
            .bind(issue.id)
            .bind(bid)
            .execute(&mut **tx)
            .await
            .map_err(AppError::DatabaseError)?;
    }

    if flagged {
        sqlx::query("UPDATE issues SET flagged = TRUE, flag_reason = $2 WHERE id = $1")
            .bind(issue.id)
            .bind(&flag_reason)
            .execute(&mut **tx)
            .await
            .map_err(AppError::DatabaseError)?;
    }

    if !resolved_assignee_ids.is_empty() {
        replace_issue_assignees(tx, issue.id, workspace_id, &resolved_assignee_ids).await?;
    }

    // Log activity
    let log_metadata = serde_json::json!({
        "issue_number": issue.issue_number,
        "title": issue.title,
        "type": issue.r#type
    });

    sqlx::query!(
        r#"
        INSERT INTO activity_logs (workspace_id, actor_id, entity_type, entity_id, action, metadata)
        VALUES ($1, $2, 'issue', $3, 'created', $4)
        "#,
        workspace_id,
        auth_user.id,
        issue.id,
        log_metadata
    )
    .execute(&mut **tx)
    .await
    .map_err(AppError::DatabaseError)?;

    // Handle labels if provided
    if let Some(label_ids) = payload.labels {
        crate::domain::labels::handlers::replace_issue_labels(
            tx,
            issue.id,
            workspace_id,
            &label_ids,
            false,
        )
        .await?;
    }

    notify_new_mentions(
        tx,
        auth_user.id,
        project_id,
        MentionTarget::Issue {
            id: issue.id,
            title: &issue.title,
        },
        "",
        issue.description.as_deref().unwrap_or_default(),
    )
    .await?;

    // Fetch status name and details
    let status_info = sqlx::query!(
        "SELECT name, category FROM issue_statuses WHERE id = $1",
        issue.status_id
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::DatabaseError)?;

    let (assignee_name, assignee_avatar_url) = if let Some(aid) = issue.assignee_id {
        match sqlx::query!("SELECT name, avatar_url FROM users WHERE id = $1", aid)
            .fetch_optional(&mut **tx)
            .await
            .map_err(AppError::DatabaseError)?
        {
            Some(u) => (Some(u.name), u.avatar_url),
            None => (None, None),
        }
    } else {
        (None, None)
    };

    // Fetch labels and assignees for the issue
    let labels = fetch_issue_labels(issue.id, &mut **tx).await?;
    let assignees = fetch_issue_assignees(issue.id, &mut **tx).await?;

    Ok(IssueResponse {
        id: issue.id,
        project_id: issue.project_id,
        project_key: project_key.to_owned(),
        issue_number: issue.issue_number,
        identifier: format!("{project_key}-{}", issue.issue_number),
        title: issue.title,
        description: issue.description,
        r#type: issue.r#type,
        priority: issue.priority,
        status_id: issue.status_id,
        status_name: status_info.name,
        status_category: status_info.category,
        board_id: resolved_board_id,
        assignee_id: issue.assignee_id,
        assignee_name,
        assignee_avatar_url,
        assignees,
        reporter_id: issue.reporter_id,
        reporter_name: auth_user.name.clone(),
        reporter_avatar_url: auth_user.avatar_url.clone(),
        parent_issue_id: issue.parent_issue_id,
        sprint_id: issue.sprint_id,
        release_id: payload.release_id,
        component_id: payload.component_id,
        resolution: payload.resolution,
        security_level: payload.security_level.unwrap_or_else(|| "workspace".into()),
        flagged,
        flag_reason,
        story_points: issue.story_points,
        position: issue.position,
        custom_values: issue.custom_values,
        start_date: payload.start_date,
        due_date: issue.due_date,
        created_at: issue.created_at,
        updated_at: issue.updated_at,
        labels,
        subtask_count: payload.subtasks.len() as i64,
        subtask_done_count: 0,
    })
}

#[utoipa::path(get,path="/api/v1/issues/{issue_id}",params(("issue_id"=Uuid,Path,description="issue id")),responses((status=200,body=IssueResponse)))]
pub async fn get_issue(
    auth_user: AuthenticatedUser,
    Path(issue_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<Json<IssueResponse>, AppError> {
    #[derive(sqlx::FromRow)]
    struct IssueDetailRow {
        id: Uuid,
        project_id: Uuid,
        project_key: String,
        issue_number: i32,
        title: String,
        description: Option<String>,
        r#type: String,
        priority: String,
        status_id: Uuid,
        status_name: String,
        status_category: String,
        board_id: Option<Uuid>,
        assignee_id: Option<Uuid>,
        assignee_name: Option<String>,
        assignee_avatar_url: Option<String>,
        reporter_id: Uuid,
        reporter_name: String,
        reporter_avatar_url: Option<String>,
        custom_values: serde_json::Value,
        parent_issue_id: Option<Uuid>,
        sprint_id: Option<Uuid>,
        release_id: Option<Uuid>,
        component_id: Option<Uuid>,
        resolution: Option<String>,
        security_level: String,
        flagged: bool,
        flag_reason: Option<String>,
        story_points: Option<i32>,
        position: f64,
        start_date: Option<chrono::DateTime<chrono::Utc>>,
        due_date: Option<chrono::DateTime<chrono::Utc>>,
        created_at: chrono::DateTime<chrono::Utc>,
        updated_at: chrono::DateTime<chrono::Utc>,
        viewer_role: String,
    }

    let r = sqlx::query_as::<_, IssueDetailRow>(
        r#"
        SELECT i.id, i.project_id, p.project_key, i.issue_number, i.title, i.description,
               i.type, i.priority, i.status_id, s.name AS status_name,
               s.category AS status_category, i.board_id,
               i.assignee_id, u_assignee.name AS assignee_name,
               u_assignee.avatar_url AS assignee_avatar_url,
               i.reporter_id, u_reporter.name AS reporter_name,
               u_reporter.avatar_url AS reporter_avatar_url,
               i.custom_values, i.parent_issue_id, i.sprint_id,
               i.release_id, i.component_id, i.resolution, i.security_level,
               i.flagged, i.flag_reason, i.story_points, i.position,
               i.start_date, i.due_date, i.created_at, i.updated_at,
               wm.role AS viewer_role
        FROM issues i
        JOIN projects p ON i.project_id = p.id
        JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
        JOIN issue_statuses s ON i.status_id = s.id
        LEFT JOIN users u_assignee ON i.assignee_id = u_assignee.id
        JOIN users u_reporter ON i.reporter_id = u_reporter.id
        WHERE i.id = $1
          AND wm.user_id = $2
          AND i.archived_at IS NULL
          AND (
              NOT p.is_private
              OR wm.role IN ('Owner', 'Admin')
              OR EXISTS (
                  SELECT 1 FROM project_members pm
                  WHERE pm.project_id = p.id AND pm.user_id = $2
              )
          )
        "#,
    )
    .bind(issue_id)
    .bind(auth_user.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Issue not found or access denied".into()))?;

    if (r.security_level == "admins" && !matches!(r.viewer_role.as_str(), "Owner" | "Admin"))
        || (r.security_level == "members" && r.viewer_role == "Viewer")
    {
        return Err(AppError::NotFound(
            "Issue not found or access denied".into(),
        ));
    }

    let subtasks_fut = async {
        sqlx::query_as::<_, (i64, i64)>(
            r#"
            SELECT COUNT(*)::bigint,
                   COUNT(*) FILTER (
                       WHERE workflow_category_bucket(c.project_id, st.category) = 'Done'
                   )::bigint
            FROM issues c
            JOIN issue_statuses st ON st.id = c.status_id
            WHERE c.parent_issue_id = $1 AND c.archived_at IS NULL
            "#,
        )
        .bind(r.id)
        .fetch_one(&state.pool)
        .await
        .map_err(AppError::DatabaseError)
    };

    let (labels, mut assignees, (subtask_count, subtask_done_count)) = tokio::try_join!(
        fetch_issue_labels(r.id, &state.pool),
        fetch_issue_assignees(r.id, &state.pool),
        subtasks_fut
    )?;

    if assignees.is_empty() {
        if let (Some(user_id), Some(name)) = (r.assignee_id, r.assignee_name.clone()) {
            assignees.push(IssueAssignee {
                user_id,
                name,
                avatar_url: r.assignee_avatar_url.clone(),
            });
        }
    }

    Ok(Json(IssueResponse {
        id: r.id,
        project_id: r.project_id,
        project_key: r.project_key.clone(),
        issue_number: r.issue_number,
        identifier: format!("{}-{}", r.project_key, r.issue_number),
        title: r.title,
        description: r.description,
        r#type: r.r#type,
        priority: r.priority,
        status_id: r.status_id,
        status_name: r.status_name,
        status_category: r.status_category,
        board_id: r.board_id,
        assignee_id: r.assignee_id,
        assignee_name: r.assignee_name,
        assignee_avatar_url: r.assignee_avatar_url,
        assignees,
        reporter_id: r.reporter_id,
        reporter_name: r.reporter_name,
        reporter_avatar_url: r.reporter_avatar_url,
        parent_issue_id: r.parent_issue_id,
        sprint_id: r.sprint_id,
        release_id: r.release_id,
        component_id: r.component_id,
        resolution: r.resolution,
        security_level: r.security_level,
        flagged: r.flagged,
        flag_reason: r.flag_reason,
        story_points: r.story_points,
        position: r.position,
        custom_values: r.custom_values,
        start_date: r.start_date,
        due_date: r.due_date,
        created_at: r.created_at,
        updated_at: r.updated_at,
        labels,
        subtask_count,
        subtask_done_count,
    }))
}

#[utoipa::path(patch,path="/api/v1/issues/{issue_id}",params(("issue_id"=Uuid,Path,description="issue id")),request_body=UpdateIssueRequest,responses((status=200,body=IssueResponse)))]
pub async fn update_issue(
    auth_user: AuthenticatedUser,
    Path(issue_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(payload): Json<UpdateIssueRequest>,
) -> Result<Json<IssueResponse>, AppError> {
    payload
        .validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;

    // Check workspace membership
    let (workspace_id, role): (Uuid, String) = sqlx::query_as(
        r#"
        SELECT p.workspace_id, wm.role
        FROM issues i
        JOIN projects p ON i.project_id = p.id
        JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
        WHERE i.id = $1
          AND wm.user_id = $2
          AND i.archived_at IS NULL
          AND (
              NOT p.is_private
              OR wm.role IN ('Owner', 'Admin')
              OR EXISTS (
                  SELECT 1 FROM project_members pm
                  WHERE pm.project_id = p.id AND pm.user_id = $2
              )
          )
        "#,
    )
    .bind(issue_id)
    .bind(auth_user.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Issue not found or access denied".into()))?;

    crate::domain::workspaces::configuration::permit(
        &state.pool,
        workspace_id,
        &role,
        "edit_issues",
    )
    .await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden("Viewers cannot edit issues".into()));
    }

    let mut tx = state.pool.begin().await.map_err(AppError::DatabaseError)?;

    #[derive(sqlx::FromRow)]
    struct IssueBeforeUpdate {
        workspace_id: Uuid,
        project_id: Uuid,
        kind: String,
        priority: String,
        custom_values: serde_json::Value,
        title: String,
        description: Option<String>,
    }

    let IssueBeforeUpdate {
        workspace_id: ws,
        project_id,
        kind: old_kind,
        priority: old_priority,
        custom_values: old_values,
        title: old_title,
        description: old_description,
    } = sqlx::query_as(
        "SELECT p.workspace_id, p.id AS project_id, i.type AS kind, i.priority, i.custom_values, i.title,
                CASE WHEN $2 THEN i.description END AS description
         FROM issues i JOIN projects p ON p.id = i.project_id WHERE i.id = $1 FOR UPDATE OF i",
    )
    .bind(issue_id)
    .bind(payload.description.is_some())
    .fetch_one(&mut *tx)
    .await?;
    let cfg = crate::domain::workspaces::configuration::effective(&mut tx, ws, project_id).await?;
    if payload
        .r#type
        .as_ref()
        .is_some_and(|k| k != &old_kind && !cfg.types.contains(k))
        || payload
            .priority
            .as_ref()
            .is_some_and(|v| v != &old_priority && !cfg.priorities.contains(v))
    {
        return Err(AppError::BadRequest("Unknown type or priority".into()));
    }
    let values = payload.custom_values.as_ref().unwrap_or(&old_values);
    crate::domain::workspaces::configuration::validate_values(
        &cfg,
        payload.r#type.as_deref().unwrap_or(&old_kind),
        values,
        &old_values,
    )?;
    let effective_assignee_id: Option<Option<Uuid>> = match payload.assignee_ids {
        Some(ref ids) => Some(dedupe_uuids(ids).first().copied()),
        None => payload.assignee_id,
    };

    sqlx::query!(
        r#"
        UPDATE issues
        SET custom_values=$13, title = COALESCE($1, title),
            description = COALESCE($2, description),
            type = COALESCE($3, type),
            priority = COALESCE($4, priority),
            status_id = COALESCE($5, status_id),
            assignee_id = CASE WHEN $6::boolean THEN $7 ELSE assignee_id END,
            sprint_id = CASE WHEN $8::boolean THEN $9 ELSE sprint_id END,
            position = COALESCE($10, position),
            due_date = CASE WHEN $14::boolean THEN $11 ELSE due_date END,
            story_points = CASE WHEN $15::boolean THEN $16 ELSE story_points END,
            updated_at = NOW()
        WHERE id = $12
        "#,
        payload.title,
        payload.description,
        payload.r#type,
        payload.priority,
        payload.status_id,
        effective_assignee_id.is_some(),
        effective_assignee_id.flatten(),
        payload.sprint_id.is_some(),
        payload.sprint_id.flatten(),
        payload.position,
        payload.due_date.flatten(),
        issue_id,
        values,
        payload.due_date.is_some(),
        payload.story_points.is_some(),
        payload.story_points.flatten()
    )
    .execute(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    if let Some(ref ids) = payload.assignee_ids {
        replace_issue_assignees(&mut tx, issue_id, workspace_id, ids).await?;
    } else if let Some(opt_id) = payload.assignee_id {
        let list: Vec<Uuid> = opt_id.into_iter().collect();
        replace_issue_assignees(&mut tx, issue_id, workspace_id, &list).await?;
    }

    if payload.board_id.is_some()
        || payload.release_id.is_some()
        || payload.component_id.is_some()
        || payload.resolution.is_some()
        || payload.start_date.is_some()
        || payload.security_level.is_some()
        || payload.flagged.is_some()
        || payload.flag_reason.is_some()
    {
        if let Some(Some(bid)) = payload.board_id {
            let valid: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM project_boards WHERE id = $1 AND project_id = $2)",
            )
            .bind(bid)
            .bind(project_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;
            if !valid {
                return Err(AppError::BadRequest(
                    "Invalid board for this project".into(),
                ));
            }
        }
        if let Some(ref level) = payload.security_level {
            if !matches!(level.as_str(), "workspace" | "members" | "admins") {
                return Err(AppError::ValidationError(
                    "Security level must be workspace, members, or admins".into(),
                ));
            }
        }
        let update_flag_reason = payload.flag_reason.is_some() || payload.flagged == Some(false);
        let normalized_flag_reason = if payload.flagged == Some(false) {
            None
        } else {
            payload
                .flag_reason
                .as_ref()
                .and_then(|inner| inner.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        sqlx::query(
            r#"
            UPDATE issues
            SET release_id = CASE WHEN $2 THEN $3 ELSE release_id END,
                component_id = CASE WHEN $4 THEN $5 ELSE component_id END,
                resolution = CASE WHEN $6 THEN $7 ELSE resolution END,
                start_date = CASE WHEN $8 THEN $9 ELSE start_date END,
                security_level = COALESCE($10, security_level),
                board_id = CASE WHEN $11 THEN $12 ELSE board_id END,
                flagged = COALESCE($13, flagged),
                flag_reason = CASE WHEN $14 THEN $15 ELSE flag_reason END,
                updated_at = NOW()
            WHERE id = $1
            "#,
        )
        .bind(issue_id)
        .bind(payload.release_id.is_some())
        .bind(payload.release_id.flatten())
        .bind(payload.component_id.is_some())
        .bind(payload.component_id.flatten())
        .bind(payload.resolution.is_some())
        .bind(payload.resolution.flatten())
        .bind(payload.start_date.is_some())
        .bind(payload.start_date.flatten())
        .bind(payload.security_level.as_deref())
        .bind(payload.board_id.is_some())
        .bind(payload.board_id.flatten())
        .bind(payload.flagged)
        .bind(update_flag_reason)
        .bind(&normalized_flag_reason)
        .execute(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;
    }

    // Record audit log
    let audit_meta = serde_json::json!({
        "updated_by": auth_user.name,
        "payload": {
            "title": payload.title,
            "status_id": payload.status_id,
            "priority": payload.priority
        }
    });

    sqlx::query!(
        r#"
        INSERT INTO activity_logs (workspace_id, actor_id, entity_type, entity_id, action, metadata)
        VALUES ($1, $2, 'issue', $3, 'updated', $4)
        "#,
        workspace_id,
        auth_user.id,
        issue_id,
        audit_meta
    )
    .execute(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    // Handle labels update if provided (inside transaction)
    if let Some(label_ids) = payload.labels {
        crate::domain::labels::handlers::replace_issue_labels(
            &mut tx,
            issue_id,
            workspace_id,
            &label_ids,
            true,
        )
        .await?;
    }

    if let Some(description) = payload.description.as_deref() {
        notify_new_mentions(
            &mut tx,
            auth_user.id,
            project_id,
            MentionTarget::Issue {
                id: issue_id,
                title: payload.title.as_deref().unwrap_or(&old_title),
            },
            old_description.as_deref().unwrap_or_default(),
            description,
        )
        .await?;
    }
    tx.commit().await.map_err(AppError::DatabaseError)?;

    get_issue(auth_user, Path(issue_id), State(state)).await
}

#[utoipa::path(post,path="/api/v1/issues/{issue_id}/reorder",params(("issue_id"=Uuid,Path,description="issue id")),request_body=ReorderIssueRequest,responses((status=200)))]
pub async fn reorder_issue(
    auth_user: AuthenticatedUser,
    Path(issue_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(payload): Json<ReorderIssueRequest>,
) -> Result<StatusCode, AppError> {
    let (workspace_id, role): (Uuid, String) = sqlx::query_as(
        r#"
        SELECT p.workspace_id, wm.role
        FROM issues i
        JOIN projects p ON i.project_id = p.id
        JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
        WHERE i.id = $1
          AND wm.user_id = $2
          AND i.archived_at IS NULL
          AND (
              NOT p.is_private
              OR wm.role IN ('Owner', 'Admin')
              OR EXISTS (
                  SELECT 1 FROM project_members pm
                  WHERE pm.project_id = p.id AND pm.user_id = $2
              )
          )
        "#,
    )
    .bind(issue_id)
    .bind(auth_user.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Issue not found".into()))?;

    crate::domain::workspaces::configuration::permit(
        &state.pool,
        workspace_id,
        &role,
        "edit_issues",
    )
    .await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden("Viewers cannot move issues".into()));
    }

    sqlx::query!(
        r#"
        UPDATE issues
        SET status_id = $1,
            position = $2,
            updated_at = NOW()
        WHERE id = $3
        "#,
        payload.status_id,
        payload.position,
        issue_id
    )
    .execute(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok(StatusCode::OK)
}

#[utoipa::path(delete,path="/api/v1/issues/{issue_id}",params(("issue_id"=Uuid,Path,description="issue id")),responses((status=204)))]
pub async fn delete_issue(
    auth_user: AuthenticatedUser,
    Path(issue_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let role = sqlx::query_scalar::<_, String>(
        r#"
        SELECT wm.role
        FROM issues i
        JOIN projects p ON i.project_id = p.id
        JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
        WHERE i.id = $1
          AND wm.user_id = $2
          AND (
              NOT p.is_private
              OR wm.role IN ('Owner', 'Admin')
              OR EXISTS (
                  SELECT 1 FROM project_members pm
                  WHERE pm.project_id = p.id AND pm.user_id = $2
              )
          )
        "#,
    )
    .bind(issue_id)
    .bind(auth_user.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Issue not found".into()))?;

    if role != "Owner" {
        return Err(AppError::Forbidden(
            "Only workspace owners can delete issues".into(),
        ));
    }

    sqlx::query!(
        "UPDATE issues SET archived_at = NOW() WHERE id = $1",
        issue_id
    )
    .execute(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok(StatusCode::NO_CONTENT)
}

#[derive(serde::Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct IssueCounts {
    total: i64,
    assigned: i64,
    in_progress: i64,
    completed: i64,
    workload: serde_json::Value,
}

#[utoipa::path(get,path="/api/v1/projects/{project_id}/issue-counts",params(("project_id"=Uuid,Path,description="project id"),("sprint_id"=Option<Uuid>,Query,description="Limit workload breakdown to this sprint")),responses((status=200,body=IssueCounts)))]
pub async fn issue_counts(
    Query(filters): Query<IssueFilterQuery>,
    auth_user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<Json<IssueCounts>, AppError> {
    let counts = sqlx::query_as::<_, IssueCounts>(
        "SELECT count(i.id) AS total,
                count(*) FILTER (WHERE i.assignee_id = $2) AS assigned,
                count(*) FILTER (WHERE workflow_category_bucket(p.id, s.category) = 'InProgress') AS in_progress,
                count(*) FILTER (WHERE workflow_category_bucket(p.id, s.category) = 'Done') AS completed,
                (SELECT coalesce(jsonb_agg(bucket ORDER BY bucket.count DESC, bucket.name, bucket.id), '[]'::jsonb)
                 FROM (
                     SELECT work.assignee_id AS id, coalesce(u.name, 'Unassigned') AS name, count(*) AS count, coalesce(sum(work.story_points), 0) AS points,
                            count(*) FILTER (WHERE work.story_points IS NULL) AS unestimated
                     FROM issues work
                     JOIN issue_statuses stage ON stage.id = work.status_id
                     LEFT JOIN users u ON u.id = work.assignee_id
                     WHERE work.project_id = p.id AND work.archived_at IS NULL AND workflow_category_bucket(p.id, stage.category) <> 'Done'
                       AND ($3::uuid IS NULL OR work.sprint_id = $3)
                     GROUP BY work.assignee_id, u.name
                 ) bucket) AS workload
         FROM projects p JOIN workspace_members m ON m.workspace_id = p.workspace_id AND m.user_id = $2
         LEFT JOIN issues i ON i.project_id = p.id AND i.archived_at IS NULL
         LEFT JOIN issue_statuses s ON s.id = i.status_id
         WHERE p.id = $1
           AND (
               NOT p.is_private
               OR m.role IN ('Owner', 'Admin')
               OR EXISTS (
                   SELECT 1 FROM project_members pm
                   WHERE pm.project_id = p.id AND pm.user_id = $2
               )
           )
         GROUP BY p.id"
    ).bind(project_id).bind(auth_user.id).bind(filters.sprint_id).fetch_optional(&state.pool).await?
     .ok_or_else(|| AppError::NotFound("Project not found".into()))?;
    Ok(Json(counts))
}
