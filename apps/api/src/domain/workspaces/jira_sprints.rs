//! Sprints of a Jira import: reading them from Jira issues and writing them to a project.

use crate::common::error::AppError;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SprintStatus {
    Planned,
    Active,
    Completed,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SyncSprint {
    pub external_id: String,
    pub name: String,
    #[serde(default)]
    pub goal: Option<String>,
    pub status: SprintStatus,
    #[serde(default)]
    pub start_date: Option<DateTime<Utc>>,
    #[serde(default)]
    pub end_date: Option<DateTime<Utc>>,
}

/// The type Jira gives its sprint field. The field's ID and name differ per site.
const SPRINT_FIELD_TYPE: &str = "com.pyxis.greenhopper.jira:gh-sprint";
/// Longest name and ID the `sprints` table holds.
const MAX_NAME_CHARS: usize = 255;
const MAX_ID_CHARS: usize = 128;

/// Finds the sprint field in the answer of Jira's `/field` endpoint.
pub fn sprint_field_id(fields: &Value) -> Option<String> {
    fields
        .as_array()?
        .iter()
        .find(|field| {
            field.pointer("/schema/custom").and_then(Value::as_str) == Some(SPRINT_FIELD_TYPE)
        })?
        .get("id")?
        .as_str()
        .map(str::to_string)
}

/// Reads the sprint field of an issue. Jira Cloud returns objects, Jira Server text.
/// `None` when any part cannot be read: placing the issue on half the facts could move it wrongly.
pub fn parse_sprints(value: &Value) -> Option<Vec<SyncSprint>> {
    if value.is_null() {
        return Some(Vec::new());
    }
    value
        .as_array()?
        .iter()
        .map(|entry| match entry {
            Value::Object(_) => read_sprint(|key| match entry.get(key)? {
                Value::String(text) => Some(text.clone()),
                Value::Number(number) => Some(number.to_string()),
                _ => None,
            }),
            Value::String(text) => {
                let values = server_values(text)?;
                read_sprint(|key| values.get(key).map(|value| value.to_string()))
            }
            _ => None,
        })
        .collect()
}

fn read_sprint(get: impl Fn(&str) -> Option<String>) -> Option<SyncSprint> {
    let text = |key| {
        get(key)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let date = |key| text(key).and_then(|value| parse_date(&value));
    let external_id = text("id")?;
    let status = match text("state")?.to_ascii_lowercase().as_str() {
        "active" => SprintStatus::Active,
        "closed" => SprintStatus::Completed,
        _ => SprintStatus::Planned,
    };
    let name = text("name").unwrap_or_else(|| format!("Sprint {external_id}"));
    Some(SyncSprint {
        name: name.chars().take(MAX_NAME_CHARS).collect(),
        goal: text("goal"),
        status,
        start_date: date("startDate"),
        // A completed sprint ends when it was completed, as it does in Kanbrix.
        end_date: date("completeDate")
            .filter(|_| status == SprintStatus::Completed)
            .or_else(|| date("endDate")),
        external_id,
    })
}

fn parse_date(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .or_else(|_| DateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .ok()
        .map(|date| date.with_timezone(&Utc))
}

/// Splits `...Sprint@1f[id=1,state=ACTIVE,name=A, b,...]`. Names and goals can contain commas
/// and equals signs, so only the keys Jira writes start a new value, and only the first time.
fn server_values(text: &str) -> Option<HashMap<&str, &str>> {
    const KEYS: [&str; 15] = [
        "id",
        "rapidViewId",
        "state",
        "name",
        "startDate",
        "endDate",
        "completeDate",
        "activatedDate",
        "sequence",
        "goal",
        "synced",
        "autoStartStop",
        "incompleteIssuesDestinationId",
        "originBoardId",
        "createdDate",
    ];
    let body = text.split_once('[')?.1.strip_suffix(']')?;
    let key_at = |start: usize| {
        let (key, _) = body[start..].split_once('=')?;
        KEYS.contains(&key).then_some((start, key))
    };
    let mut seen = HashSet::new();
    let starts: Vec<(usize, &str)> = std::iter::once(0)
        .chain(body.match_indices(',').map(|(comma, _)| comma + 1))
        .filter_map(key_at)
        .filter(|(_, key)| seen.insert(*key))
        .collect();
    let values = starts.iter().enumerate().map(|(index, (start, key))| {
        let end = starts.get(index + 1).map_or(body.len(), |next| next.0 - 1);
        (*key, &body[start + key.len() + 1..end])
    });
    Some(values.filter(|(_, value)| *value != "<null>").collect())
}

/// Orders sprints by when they run; Jira numbers its sprints, so the ID breaks ties.
fn by_end(sprint: &SyncSprint) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>, u64) {
    (
        sprint.end_date,
        sprint.start_date,
        sprint.external_id.parse().unwrap_or(0),
    )
}

/// The one sprint an issue belongs to now, out of every sprint it was ever in: its running or
/// planned sprint, else the last closed sprint if it was finished, else none (the backlog).
fn current_sprint<'a>(
    ids: &[String],
    sprints: &HashMap<&str, &'a SyncSprint>,
    finished: bool,
) -> Option<&'a SyncSprint> {
    ids.iter()
        .filter_map(|id| sprints.get(id.as_str()).copied())
        .filter(|sprint| finished || sprint.status != SprintStatus::Completed)
        .max_by_key(|sprint| {
            let rank = match sprint.status {
                SprintStatus::Active => 2,
                SprintStatus::Planned => 1,
                SprintStatus::Completed => 0,
            };
            (rank, by_end(sprint))
        })
}

/// Refuses sprints the database cannot store, before an import starts.
pub fn validate(source_id: Option<&str>, sprints: &[SyncSprint]) -> Result<(), AppError> {
    if source_id.is_none() && !sprints.is_empty() {
        return Err(AppError::BadRequest(
            "Importing sprints needs an import source ID".into(),
        ));
    }
    let fits = |text: &str, max: usize| {
        !text.trim().is_empty() && text.chars().count() <= max && !text.contains('\0')
    };
    let valid = |sprint: &SyncSprint| {
        fits(&sprint.external_id, MAX_ID_CHARS)
            && fits(&sprint.name, MAX_NAME_CHARS)
            && !sprint
                .goal
                .as_deref()
                .is_some_and(|goal| goal.contains('\0'))
    };
    if sprints.iter().all(valid) {
        Ok(())
    } else {
        Err(AppError::BadRequest("Invalid sprint in the import".into()))
    }
}

/// Why an import left out the sprints it was given.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SprintsSkipped {
    /// The project has sprints turned off.
    Disabled,
    /// The user may import issues but not manage sprints.
    Forbidden,
}

impl SprintsSkipped {
    /// The sentence that tells a person why the sprints were left out.
    pub fn reason(self) -> &'static str {
        match self {
            SprintsSkipped::Disabled => {
                "Sprints are turned off for this project, so none were imported."
            }
            SprintsSkipped::Forbidden => {
                "You may not manage sprints in this workspace, so none were imported."
            }
        }
    }
}

/// What an import did with the sprints it was given.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct SprintImport {
    pub imported: usize,
    pub skipped: Option<SprintsSkipped>,
}

/// Creates or updates the sprints of one source in a project and puts the issues in them.
/// `issues` holds Kanbrix issue IDs with the Jira IDs of every sprint the issue was in.
///
/// Call it inside the import's transaction, with the project row locked and after the issues got
/// their status: whether an issue is finished decides if it stays in a closed sprint.
pub async fn apply(
    conn: &mut sqlx::PgConnection,
    project_id: Uuid,
    source_id: &str,
    sprints: &[SyncSprint],
    issues: &[(Uuid, &[String])],
) -> Result<SprintImport, AppError> {
    if sprints.is_empty() && issues.is_empty() {
        return Ok(SprintImport::default());
    }
    let (enabled, imported_before): (bool, bool) = sqlx::query_as(
        "SELECT sprint_enabled, EXISTS (
             SELECT 1 FROM sprints s WHERE s.project_id = p.id AND s.external_id IS NOT NULL
         ) FROM projects p WHERE p.id = $1",
    )
    .bind(project_id)
    .fetch_one(&mut *conn)
    .await?;
    if !enabled {
        return Ok(SprintImport {
            imported: 0,
            skipped: (!sprints.is_empty()).then_some(SprintsSkipped::Disabled),
        });
    }

    let by_id: HashMap<&str, &SyncSprint> = sprints
        .iter()
        .map(|sprint| (sprint.external_id.as_str(), sprint))
        .collect();
    let completed_before: HashSet<Uuid> =
        sqlx::query_scalar("SELECT id FROM sprints WHERE project_id = $1 AND status = 'completed'")
            .bind(project_id)
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .collect();
    let sprint_ids = upsert_open(conn, project_id, source_id, &by_id).await?;
    assign_issues(conn, project_id, &by_id, &sprint_ids, issues).await?;
    for (external_id, id) in &sprint_ids {
        let status = match by_id[external_id].status {
            SprintStatus::Planned => continue,
            SprintStatus::Active => "active",
            SprintStatus::Completed => "completed",
        };
        if status == "completed" && !completed_before.contains(id) {
            // As when completing a sprint here: what is left unfinished returns to the backlog.
            sqlx::query(
                "UPDATE issues i SET sprint_id = NULL, updated_at = NOW()
                 FROM issue_statuses s WHERE i.status_id = s.id AND i.sprint_id = $1
                 AND workflow_category_bucket(i.project_id, s.category) <> 'Done'
                 AND i.archived_at IS NULL",
            )
            .bind(id)
            .execute(&mut *conn)
            .await?;
        }
        sqlx::query("UPDATE sprints SET status = $2 WHERE id = $1")
            .bind(id)
            .bind(status)
            .execute(&mut *conn)
            .await?;
    }

    // Only the first time: whoever clears the filter afterwards wants it gone.
    let running = by_id.values().any(|s| s.status == SprintStatus::Active);
    if running && !imported_before {
        sqlx::query(
            r#"UPDATE project_boards SET filter_params = '{"sprint":"active"}', updated_at = NOW()
               WHERE project_id = $1 AND is_default AND filter_params = '{}'"#,
        )
        .bind(project_id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(SprintImport {
        imported: by_id.len(),
        skipped: None,
    })
}

/// Puts issues in the sprints they belong to, and leaves every sprint that exists alone. This is
/// for an import that has done its sprints before and only has a few more issues: a sprint of the
/// project that carries the same source and Jira ID keeps its name, goal, dates and status, also
/// when people changed them or completed it since, and gets the issues; a sprint that is missing is
/// made from its definition, as `apply` makes it. `sprints` holds the definitions Jira gave, and
/// `issues` the Kanbrix IDs of the issues with the Jira IDs of every sprint they were in. The
/// result counts the sprints that were made.
///
/// Call it inside the import's transaction, with the project and then the issues locked and after
/// the issues got their status, as `apply`.
pub async fn place(
    conn: &mut sqlx::PgConnection,
    project_id: Uuid,
    source_id: &str,
    sprints: &[SyncSprint],
    issues: &[(Uuid, &[String])],
) -> Result<SprintImport, AppError> {
    if issues.is_empty() {
        return Ok(SprintImport::default());
    }
    let enabled: bool = sqlx::query_scalar("SELECT sprint_enabled FROM projects WHERE id = $1")
        .bind(project_id)
        .fetch_one(&mut *conn)
        .await?;
    if !enabled {
        return Ok(SprintImport {
            imported: 0,
            skipped: (!sprints.is_empty()).then_some(SprintsSkipped::Disabled),
        });
    }
    // Only the sprints the issues name are looked at.
    let named: HashSet<&str> = issues
        .iter()
        .flat_map(|(_, ids)| ids.iter().map(String::as_str))
        .collect();
    let wanted: HashMap<&str, &SyncSprint> = sprints
        .iter()
        .filter(|sprint| named.contains(sprint.external_id.as_str()))
        .map(|sprint| (sprint.external_id.as_str(), sprint))
        .collect();
    let wanted_ids: Vec<&str> = wanted.keys().copied().collect();
    let known: Vec<(String, Uuid, String)> = sqlx::query_as(
        "SELECT external_id, id, status FROM sprints
         WHERE project_id = $1 AND external_source = $2 AND external_id = ANY($3)",
    )
    .bind(project_id)
    .bind(source_id)
    .bind(&wanted_ids)
    .fetch_all(&mut *conn)
    .await?;
    // What decides where an issue goes is the sprint as it is in Kanbrix, when it is there.
    let mut effective: HashMap<&str, SyncSprint> = HashMap::new();
    let mut ids: HashMap<&str, Uuid> = HashMap::new();
    for (external_id, id, status) in &known {
        let Some(&definition) = wanted.get(external_id.as_str()) else {
            continue;
        };
        let status = match status.as_str() {
            "active" => SprintStatus::Active,
            "completed" => SprintStatus::Completed,
            _ => SprintStatus::Planned,
        };
        effective.insert(
            definition.external_id.as_str(),
            SyncSprint {
                status,
                ..definition.clone()
            },
        );
        ids.insert(definition.external_id.as_str(), *id);
    }
    let missing: HashMap<&str, &SyncSprint> = wanted
        .iter()
        .filter(|(id, _)| !ids.contains_key(*id))
        .map(|(id, sprint)| (*id, *sprint))
        .collect();
    let made = upsert_open(conn, project_id, source_id, &missing).await?;
    for (external_id, id) in &made {
        ids.insert(external_id, *id);
        effective.insert(external_id, missing[external_id].clone());
    }
    let by_id: HashMap<&str, &SyncSprint> = effective.iter().map(|(id, s)| (*id, s)).collect();
    assign_issues(conn, project_id, &by_id, &ids, issues).await?;
    // A sprint that was just made is opened or closed as Jira has it, as `apply` does.
    for (external_id, id) in &made {
        let status = match missing[external_id].status {
            SprintStatus::Planned => continue,
            SprintStatus::Active => "active",
            SprintStatus::Completed => "completed",
        };
        if status == "completed" {
            sqlx::query(
                "UPDATE issues i SET sprint_id = NULL, updated_at = NOW()
                 FROM issue_statuses s WHERE i.status_id = s.id AND i.sprint_id = $1
                 AND workflow_category_bucket(i.project_id, s.category) <> 'Done'
                 AND i.archived_at IS NULL",
            )
            .bind(id)
            .execute(&mut *conn)
            .await?;
        }
        sqlx::query("UPDATE sprints SET status = $2 WHERE id = $1")
            .bind(id)
            .bind(status)
            .execute(&mut *conn)
            .await?;
    }
    Ok(SprintImport {
        imported: made.len(),
        skipped: None,
    })
}

/// Writes every sprint as a planned one, because issues cannot be put in a completed sprint.
async fn upsert_open<'a>(
    conn: &mut sqlx::PgConnection,
    project_id: Uuid,
    source_id: &str,
    sprints: &HashMap<&'a str, &SyncSprint>,
) -> Result<HashMap<&'a str, Uuid>, AppError> {
    let mut ordered: Vec<(&'a str, &SyncSprint)> =
        sprints.iter().map(|(id, sprint)| (*id, *sprint)).collect();
    // Sprints are listed by creation time, so create them in the order they run.
    ordered.sort_by_key(|(_, sprint)| {
        (
            sprint.start_date.is_none(),
            sprint.start_date,
            by_end(sprint),
        )
    });
    let mut ids = HashMap::with_capacity(ordered.len());
    for (external_id, sprint) in ordered {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO sprints (project_id, external_source, external_id, name, goal,
                                  start_date, end_date, status, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'planned', clock_timestamp())
             ON CONFLICT (project_id, external_source, external_id) WHERE external_id IS NOT NULL
             DO UPDATE SET name = EXCLUDED.name, goal = EXCLUDED.goal, status = EXCLUDED.status,
                           start_date = EXCLUDED.start_date, end_date = EXCLUDED.end_date
             RETURNING id",
        )
        .bind(project_id)
        .bind(source_id)
        .bind(external_id)
        .bind(&sprint.name)
        .bind(&sprint.goal)
        .bind(sprint.start_date)
        .bind(sprint.end_date)
        .fetch_one(&mut *conn)
        .await?;
        ids.insert(external_id, id);
    }
    Ok(ids)
}

async fn assign_issues(
    conn: &mut sqlx::PgConnection,
    project_id: Uuid,
    sprints: &HashMap<&str, &SyncSprint>,
    sprint_ids: &HashMap<&str, Uuid>,
    issues: &[(Uuid, &[String])],
) -> Result<(), AppError> {
    // An issue can be listed twice; the last one counts, as for its other fields.
    let issues: HashMap<Uuid, &[String]> = issues.iter().copied().collect();
    let issue_ids: Vec<Uuid> = issues.keys().copied().collect();
    let finished: HashSet<Uuid> = sqlx::query_scalar(
        "SELECT i.id FROM issues i JOIN issue_statuses s ON s.id = i.status_id
         WHERE i.project_id = $1 AND i.id = ANY($2)
           AND workflow_category_bucket(i.project_id, s.category) = 'Done'",
    )
    .bind(project_id)
    .bind(&issue_ids)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    let targets: Vec<Option<Uuid>> = issue_ids
        .iter()
        .map(|id| {
            current_sprint(issues[id], sprints, finished.contains(id))
                .map(|sprint| sprint_ids[sprint.external_id.as_str()])
        })
        .collect();
    // The database refuses to put an issue in a completed sprint (trigger
    // `check_new_sprint_assignment`). A finished issue that belongs in one (an import that places
    // issues in sprints that exist) opens that sprint for the assignment and closes it again after
    // it: `sprints` has no other trigger, constraint or column that a change of its status touches,
    // so the row ends as it was. A sprint that receives nothing is not touched; `apply` writes
    // every sprint as planned first and so never finds one here.
    let receiving: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT target.sprint_id
         FROM unnest($2::uuid[], $3::uuid[]) AS target(issue_id, sprint_id)
         JOIN issues i ON i.id = target.issue_id AND i.project_id = $1
         JOIN sprints s ON s.id = target.sprint_id AND s.project_id = $1
         WHERE s.status = 'completed' AND i.sprint_id IS DISTINCT FROM target.sprint_id",
    )
    .bind(project_id)
    .bind(&issue_ids)
    .bind(&targets)
    .fetch_all(&mut *conn)
    .await?;
    if !receiving.is_empty() {
        sqlx::query("UPDATE sprints SET status = 'planned' WHERE id = ANY($1)")
            .bind(&receiving)
            .execute(&mut *conn)
            .await?;
    }
    // An issue without a Jira sprint leaves an imported sprint, but not one made in Kanbrix.
    sqlx::query(
        "UPDATE issues i SET sprint_id = target.sprint_id
         FROM unnest($2::uuid[], $3::uuid[]) AS target(issue_id, sprint_id)
         WHERE i.id = target.issue_id AND i.project_id = $1
           AND i.sprint_id IS DISTINCT FROM target.sprint_id
           AND (target.sprint_id IS NOT NULL OR EXISTS (
               SELECT 1 FROM sprints s WHERE s.id = i.sprint_id AND s.external_id IS NOT NULL
           ))",
    )
    .bind(project_id)
    .bind(&issue_ids)
    .bind(&targets)
    .execute(&mut *conn)
    .await?;
    if !receiving.is_empty() {
        sqlx::query("UPDATE sprints SET status = 'completed' WHERE id = ANY($1)")
            .bind(&receiving)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(value: &str) -> Option<DateTime<Utc>> {
        Some(value.parse().unwrap())
    }

    fn sprint(id: &str, status: SprintStatus, end: &str) -> SyncSprint {
        SyncSprint {
            external_id: id.into(),
            name: format!("Sprint {id}"),
            goal: None,
            status,
            start_date: None,
            end_date: at(end),
        }
    }

    fn pick(ids: &[&str], sprints: &[SyncSprint], finished: bool) -> Option<String> {
        let by_id = sprints
            .iter()
            .map(|s| (s.external_id.as_str(), s))
            .collect();
        let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        current_sprint(&ids, &by_id, finished).map(|s| s.external_id.clone())
    }

    #[test]
    fn finds_the_sprint_field_by_its_type_because_its_id_differs_per_site() {
        let fields = json!([
            {"id": "summary", "name": "Summary", "schema": {"type": "string"}},
            {"id": "customfield_10007", "name": "Sprint", "schema": {"type": "string",
                "custom": "com.atlassian.jira.plugin.system.customfieldtypes:textfield"}},
            {"id": "customfield_10104", "name": "Iteration", "schema": {"type": "array",
                "custom": "com.pyxis.greenhopper.jira:gh-sprint"}},
        ]);
        assert_eq!(
            sprint_field_id(&fields).as_deref(),
            Some("customfield_10104")
        );
        assert_eq!(sprint_field_id(&json!([{"id": "summary"}])), None);
    }

    #[test]
    fn reads_cloud_sprints_and_ends_a_closed_one_when_it_was_completed() {
        let sprints = parse_sprints(&json!([
            {"id": 11, "name": "Sprint 1", "state": "closed", "goal": "Ship it", "boardId": 7,
             "startDate": "2026-01-05T09:00:00.000Z", "endDate": "2026-01-19T09:00:00.000Z",
             "completeDate": "2026-01-20T15:30:00.000Z"},
            {"id": 12, "name": "Sprint 2", "state": "active", "goal": "",
             "startDate": "2026-01-20T10:00:00.000+01:00", "endDate": "2026-02-03T09:00:00.000Z"},
            {"id": 13, "name": "Sprint 3", "state": "future"},
        ]))
        .unwrap();
        assert_eq!(
            sprints,
            vec![
                SyncSprint {
                    external_id: "11".into(),
                    name: "Sprint 1".into(),
                    goal: Some("Ship it".into()),
                    status: SprintStatus::Completed,
                    start_date: at("2026-01-05T09:00:00Z"),
                    end_date: at("2026-01-20T15:30:00Z"),
                },
                SyncSprint {
                    external_id: "12".into(),
                    name: "Sprint 2".into(),
                    goal: None,
                    status: SprintStatus::Active,
                    start_date: at("2026-01-20T09:00:00Z"),
                    end_date: at("2026-02-03T09:00:00Z"),
                },
                SyncSprint {
                    external_id: "13".into(),
                    name: "Sprint 3".into(),
                    goal: None,
                    status: SprintStatus::Planned,
                    start_date: None,
                    end_date: None,
                },
            ]
        );
    }

    #[test]
    fn reads_the_text_form_jira_server_returns_even_with_commas_in_the_name() {
        let sprints = parse_sprints(&json!([
            "com.atlassian.greenhopper.service.sprint.Sprint@1f2[completeDate=2026-01-20T15:30:00.000+01:00,\
             endDate=2026-01-19T09:00:00.000+01:00,goal=Fast, stable=good,id=37,name=Search, part 2,\
             rapidViewId=3,sequence=37,startDate=2026-01-05T09:00:00.000+01:00,state=CLOSED]",
            "com.atlassian.greenhopper.service.sprint.Sprint@1f3[id=38,rapidViewId=3,state=FUTURE,\
             name=Next,startDate=<null>,endDate=<null>,completeDate=<null>,sequence=38,goal=<null>]",
        ]))
        .unwrap();
        assert_eq!(
            sprints,
            vec![
                SyncSprint {
                    external_id: "37".into(),
                    name: "Search, part 2".into(),
                    goal: Some("Fast, stable=good".into()),
                    status: SprintStatus::Completed,
                    start_date: at("2026-01-05T08:00:00Z"),
                    end_date: at("2026-01-20T14:30:00Z"),
                },
                SyncSprint {
                    external_id: "38".into(),
                    name: "Next".into(),
                    goal: None,
                    status: SprintStatus::Planned,
                    start_date: None,
                    end_date: None,
                },
            ]
        );
    }

    #[test]
    fn an_issue_without_sprints_differs_from_one_whose_sprints_cannot_be_read() {
        assert_eq!(parse_sprints(&Value::Null), Some(vec![]));
        assert_eq!(parse_sprints(&json!([])), Some(vec![]));
        let readable = json!({"id": 1, "name": "Sprint 1", "state": "closed"});
        for broken in [json!("nonsense"), json!({"name": "No id"}), json!(4)] {
            assert_eq!(parse_sprints(&json!([readable, broken])), None);
        }
        assert_eq!(parse_sprints(&json!("Sprint 1")), None);
    }

    #[test]
    fn fields_newer_jira_versions_add_do_not_end_up_in_other_fields() {
        let sprints = parse_sprints(&json!([
            "Sprint@1[goal=<null>,incompleteIssuesDestinationId=<null>,id=37,originBoardId=3,\
             name=Next,createdDate=2026-01-05T09:00:00.000Z,state=FUTURE]",
        ]))
        .unwrap();
        assert_eq!(sprints[0].external_id, "37");
        assert_eq!(sprints[0].name, "Next");
        assert_eq!(sprints[0].goal, None);
    }

    #[test]
    fn text_in_a_goal_that_looks_like_a_field_does_not_change_the_sprint() {
        let sprints = parse_sprints(&json!([
            "Sprint@1f3[id=38,rapidViewId=3,state=ACTIVE,name=Next,startDate=<null>,\
             goal=check,id=37,state=CLOSED]",
        ]))
        .unwrap();
        assert_eq!(sprints[0].external_id, "38");
        assert_eq!(sprints[0].status, SprintStatus::Active);
        assert_eq!(sprints[0].goal.as_deref(), Some("check,id=37,state=CLOSED"));
    }

    #[test]
    fn an_overlong_sprint_name_is_shortened_to_what_a_sprint_can_hold() {
        let sprints =
            parse_sprints(&json!([{"id": 1, "name": "é".repeat(300), "state": "active"}])).unwrap();
        assert_eq!(sprints[0].name.chars().count(), 255);
    }

    #[test]
    fn issues_go_to_their_open_sprint_before_any_closed_one() {
        let sprints = [
            sprint("1", SprintStatus::Completed, "2026-01-19T09:00:00Z"),
            sprint("2", SprintStatus::Active, "2026-02-02T09:00:00Z"),
            sprint("3", SprintStatus::Planned, "2026-02-16T09:00:00Z"),
        ];
        for finished in [false, true] {
            assert_eq!(pick(&["1", "2"], &sprints, finished).as_deref(), Some("2"));
            assert_eq!(pick(&["3", "1"], &sprints, finished).as_deref(), Some("3"));
            assert_eq!(pick(&["3", "2"], &sprints, finished).as_deref(), Some("2"));
        }
    }

    #[test]
    fn finished_issues_stay_in_their_last_closed_sprint_and_unfinished_ones_return_to_the_backlog()
    {
        let sprints = [
            sprint("9", SprintStatus::Completed, "2026-01-19T09:00:00Z"),
            sprint("10", SprintStatus::Completed, "2026-01-05T09:00:00Z"),
        ];
        assert_eq!(pick(&["9", "10"], &sprints, true).as_deref(), Some("9"));
        assert_eq!(pick(&["9", "10"], &sprints, false), None);
        assert_eq!(pick(&[], &sprints, true), None);
        assert_eq!(pick(&["404"], &sprints, true), None);
    }
}
