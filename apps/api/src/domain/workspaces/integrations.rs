use crate::common::{
    auth::{generate_session_token, hash_token, verify_workspace_membership, AuthenticatedUser},
    error::AppError,
    state::AppState,
};
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashMap, time::Duration};
use uuid::Uuid;

#[derive(Deserialize, Clone)]
pub(super) struct Destination {
    pub(super) url: String,
    pub(super) bearer: Option<String>,
}
pub(super) type Destinations = HashMap<Uuid, HashMap<String, Destination>>;
pub(super) fn destinations() -> Result<Destinations, AppError> {
    serde_json::from_str(
        &std::env::var("KANBRIX_WEBHOOK_DESTINATIONS")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "{}".into()),
    )
    .map_err(|_| AppError::Internal("Invalid webhook destination configuration".into()))
}
async fn db_destination_names(pool: &sqlx::PgPool, ws: Uuid) -> Result<Vec<String>, AppError> {
    Ok(sqlx::query_scalar(
        "SELECT name FROM workspace_webhook_destinations WHERE workspace_id=$1 AND enabled ORDER BY name",
    )
    .bind(ws)
    .fetch_all(pool)
    .await?)
}
pub(crate) async fn admin(s: &AppState, ws: Uuid, user: Uuid) -> Result<(), AppError> {
    let role = verify_workspace_membership(&s.pool, ws, user).await?;
    super::configuration::permit(&s.pool, ws, role.to_str(), "manage_integrations").await?;
    if role.can_manage_workspace() {
        Ok(())
    } else {
        Err(AppError::Forbidden("Administrator access required".into()))
    }
}
pub async fn read(
    u: AuthenticatedUser,
    State(s): State<AppState>,
    Path(ws): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    admin(&s, ws, u.id).await?;
    let settings:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('events',events,'destination',destination,'notify_assignee',notify_assignee,'credential',token_hash IS NOT NULL,'jira_allowed_origins',jira_allowed_origins) FROM integration_settings WHERE workspace_id=$1").bind(ws).fetch_optional(&s.pool).await?;
    let history:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'event',event,'attempts',attempts,'delivered',delivered,'destination',destination,'created_at',created_at) FROM integration_events WHERE workspace_id=$1 ORDER BY id DESC LIMIT 30").bind(ws).fetch_all(&s.pool).await?;
    let mut known: Vec<String> = destinations()?
        .remove(&ws)
        .unwrap_or_default()
        .into_keys()
        .collect();
    known.extend(db_destination_names(&s.pool, ws).await?);
    known.sort();
    known.dedup();
    Ok(Json(
        json!({"settings":settings.unwrap_or(json!({"events":[],"destination":"","notify_assignee":false,"credential":false,"jira_allowed_origins":[]})), "destinations":known,"history":history}),
    ))
}
#[derive(Deserialize)]
pub struct Rules {
    events: Vec<String>,
    destination: String,
    notify_assignee: bool,
    #[serde(default)]
    jira_allowed_origins: Option<Vec<String>>,
}
pub async fn save(
    u: AuthenticatedUser,
    State(s): State<AppState>,
    Path(ws): Path<Uuid>,
    Json(r): Json<Rules>,
) -> Result<Json<bool>, AppError> {
    admin(&s, ws, u.id).await?;
    let jira_origins = r
        .jira_allowed_origins
        .as_deref()
        .map(validate_jira_origins)
        .transpose()?;
    if r.events.len() > 3
        || r.events.iter().any(|e| {
            !matches!(
                e.as_str(),
                "issue.created" | "issue.status_changed" | "issue.due"
            )
        })
        || (!r.destination.is_empty()
            && destinations()?
                .get(&ws)
                .and_then(|m| m.get(&r.destination))
                .is_none()
            && !db_destination_names(&s.pool, ws)
                .await?
                .contains(&r.destination))
    {
        return Err(AppError::BadRequest("Unknown event or destination".into()));
    }
    sqlx::query("INSERT INTO integration_settings(workspace_id,events,destination,notify_assignee,jira_allowed_origins) VALUES($1,$2,$3,$4,COALESCE($5,'{}'::text[])) ON CONFLICT(workspace_id) DO UPDATE SET events=excluded.events,destination=excluded.destination,notify_assignee=excluded.notify_assignee,jira_allowed_origins=COALESCE($5,integration_settings.jira_allowed_origins)").bind(ws).bind(r.events).bind(r.destination).bind(r.notify_assignee).bind(jira_origins).execute(&s.pool).await?;
    Ok(Json(true))
}

fn validate_jira_origins(origins: &[String]) -> Result<Vec<String>, AppError> {
    if origins.len() > 50 {
        return Err(AppError::BadRequest(
            "At most 50 Jira origins may be allowed".into(),
        ));
    }
    let mut normalized = Vec::with_capacity(origins.len());
    for origin in origins {
        let canonical = super::sync::normalize_jira_origin(origin).ok_or_else(|| {
            AppError::BadRequest("Jira destinations must be HTTPS origins without paths".into())
        })?;
        if !normalized.contains(&canonical) {
            normalized.push(canonical);
        }
    }
    Ok(normalized)
}

#[cfg(test)]
mod jira_origin_settings_tests {
    use super::validate_jira_origins;

    #[test]
    fn validates_and_normalizes_https_origins() {
        let origins = vec![
            "https://Jira.Local:443/".to_owned(),
            "https://jira.local".to_owned(),
        ];
        assert_eq!(
            validate_jira_origins(&origins).unwrap(),
            vec!["https://jira.local"]
        );
    }

    #[test]
    fn rejects_http_and_non_origin_entries() {
        for invalid in [
            "http://jira.local",
            "https://jira.local/context",
            "https://user:pass@jira.local",
            "https://jira.local?x=1",
        ] {
            assert!(
                validate_jira_origins(&[invalid.to_owned()]).is_err(),
                "{invalid}"
            );
        }
    }
}
pub async fn token(
    u: AuthenticatedUser,
    State(s): State<AppState>,
    Path(ws): Path<Uuid>,
    Json(enable): Json<bool>,
) -> Result<Json<Value>, AppError> {
    admin(&s, ws, u.id).await?;
    let (raw, hash) = generate_session_token();
    sqlx::query("INSERT INTO integration_settings(workspace_id,token_hash) VALUES($1,$2) ON CONFLICT(workspace_id) DO UPDATE SET token_hash=excluded.token_hash").bind(ws).bind(enable.then_some(hash)).execute(&s.pool).await?;
    Ok(Json(json!({"token":enable.then_some(raw)})))
}
#[derive(Deserialize)]
pub struct Cursor {
    after: Option<i64>,
}
pub async fn feed(
    State(s): State<AppState>,
    Path(ws): Path<Uuid>,
    Query(q): Query<Cursor>,
    headers: HeaderMap,
) -> Result<Json<Vec<Value>>, AppError> {
    let raw = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| AppError::Unauthorized("Integration token required".into()))?;
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM integration_settings WHERE workspace_id=$1 AND token_hash=$2)",
    )
    .bind(ws)
    .bind(hash_token(raw))
    .fetch_one(&s.pool)
    .await?;
    if !ok {
        return Err(AppError::Unauthorized("Invalid integration token".into()));
    }
    Ok(Json(sqlx::query_scalar("SELECT jsonb_build_object('id',id,'payload',payload,'created_at',created_at) FROM integration_events WHERE workspace_id=$1 AND id>$2 ORDER BY id LIMIT 100").bind(ws).bind(q.after.unwrap_or(0)).fetch_all(&s.pool).await?))
}
pub async fn retry(
    u: AuthenticatedUser,
    State(s): State<AppState>,
    Path((ws, id)): Path<(Uuid, i64)>,
) -> Result<Json<bool>, AppError> {
    admin(&s, ws, u.id).await?;
    let n=sqlx::query("UPDATE integration_events SET attempts=0,next_attempt=now() WHERE workspace_id=$1 AND id=$2 AND NOT delivered AND attempts>=5").bind(ws).bind(id).execute(&s.pool).await?;
    Ok(Json(n.rows_affected() == 1))
}
pub async fn run(pool: sqlx::PgPool) {
    let client = match reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("Webhook client initialization failed: {e}");
            return;
        }
    };
    let mut due = tokio::time::interval(Duration::from_secs(300));
    let mut notify = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            _=due.tick()=>{
                if let Err(e)=sqlx::query("SELECT queue_issue_event(i,'issue.due',(i.due_date AT TIME ZONE 'UTC')::date) FROM integration_settings r JOIN projects p USING(workspace_id) JOIN issues i ON i.project_id=p.id JOIN issue_statuses s ON s.id=i.status_id WHERE 'issue.due'=ANY(r.events) AND i.due_date>=now() AND i.due_date<now()+interval '1 day' AND i.archived_at IS NULL AND workflow_category_bucket(i.project_id, s.category)<>'Done'").execute(&pool).await{tracing::warn!("Deadline notification failed: {e}")}
            },
            _=notify.tick()=>{if let Err(e)=deliver(&pool,&client).await{tracing::warn!("Webhook delivery worker failed: {e}")}}
        }
    }
}
async fn deliver(pool: &sqlx::PgPool, client: &reqwest::Client) -> Result<(), AppError> {
    use super::webhooks::{send, Resolved};
    type Db = (
        String,
        String,
        Option<String>,
        chrono::DateTime<chrono::Utc>,
    );
    type EventRow = (
        i64,
        Uuid,
        String,
        Value,
        Vec<String>,
        chrono::DateTime<chrono::Utc>,
    );
    // Lease the event inside a short transaction and release the DB connection before HTTP I/O.
    let mut tx = pool.begin().await?;
    let row: Option<EventRow> = sqlx::query_as("SELECT e.id,e.workspace_id,e.destination,e.payload,e.delivered_to,e.created_at FROM integration_events e WHERE NOT e.delivered AND e.attempts<5 AND e.next_attempt<=now() AND (e.destination<>'' OR EXISTS(SELECT 1 FROM workspace_webhook_destinations d WHERE d.workspace_id=e.workspace_id AND d.enabled AND d.created_at<=e.created_at)) ORDER BY e.id LIMIT 1 FOR UPDATE OF e SKIP LOCKED").fetch_optional(&mut *tx).await?;
    let Some((id, ws, primary, payload, delivered_to, created_at)) = row else {
        tx.commit().await?;
        return Ok(());
    };
    sqlx::query(
        "UPDATE integration_events SET next_attempt=now()+interval '2 minutes' WHERE id=$1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let db: Vec<Db> = sqlx::query_as("SELECT name,url,bearer_token,created_at FROM workspace_webhook_destinations WHERE workspace_id=$1 AND enabled ORDER BY created_at,name").bind(ws).fetch_all(&mut *tx).await?;
    tx.commit().await?;

    let from_db = |d: &Db| Resolved {
        url: d.1.clone(),
        bearer: d.2.clone(),
        trusted: false,
    };
    let mut targets: Vec<(String, Option<Resolved>)> = Vec::new();
    if !primary.is_empty() {
        let resolved = db.iter().find(|d| d.0 == primary).map(from_db).or_else(|| {
            destinations()
                .ok()?
                .remove(&ws)?
                .remove(&primary)
                .map(|d| Resolved {
                    url: d.url,
                    bearer: d.bearer,
                    trusted: true,
                })
        });
        targets.push((primary.clone(), resolved));
    }
    for d in db.iter().filter(|d| d.3 <= created_at && d.0 != primary) {
        targets.push((d.0.clone(), Some(from_db(d))));
    }
    let headers = [("X-Kanbrix-Event-Id", id.to_string())];
    let mut done = delivered_to;
    let mut success = true;
    for (name, dest) in targets {
        if done.contains(&name) {
            continue;
        }
        let ok = match dest {
            Some(d) => send(client, &d, &headers, &payload).await,
            None => false,
        };
        if ok {
            done.push(name);
        } else {
            success = false;
        }
    }
    sqlx::query("UPDATE integration_events SET delivered=$2,delivered_to=$3,attempts=attempts+1,next_attempt=now()+interval '30 seconds'*(attempts+1) WHERE id=$1").bind(id).bind(success).bind(done).execute(pool).await?;
    Ok(())
}
