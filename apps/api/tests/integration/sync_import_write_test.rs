use super::support::{test_pool, wait_until_blocked_by};
use kanbrix_api::domain::workspaces::import_people::MemberIndex;
use kanbrix_api::domain::workspaces::import_write::{
    create_import_project, import_item, LabelCache, WriteContext, WriteItem, Written,
};
use kanbrix_api::domain::workspaces::sync::SyncIssueItem;
use sqlx::{Connection, PgPool};
use uuid::Uuid;

/// A user that owns a new workspace.
async fn workspace(pool: &PgPool) -> (Uuid, Uuid) {
    let user = Uuid::new_v4();
    let ws = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name,email,password_hash) VALUES($1,'Jane Doe',$2,'x')")
        .bind(user)
        .bind(format!("{user}@example.test"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO workspaces(id,name,slug,owner_id) VALUES($1,'Writer',$2,$3)")
        .bind(ws)
        .bind(format!("writer-{ws}"))
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
    (user, ws)
}

async fn remove(pool: &PgPool, user: Uuid, ws: Uuid) {
    sqlx::query("DELETE FROM workspaces WHERE id = $1")
        .bind(ws)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
}

fn item(external_id: &str, title: &str) -> SyncIssueItem {
    serde_json::from_value(serde_json::json!({
        "external_id": external_id, "title": title, "status": "Todo",
        "issue_type": "task", "priority": "medium",
    }))
    .unwrap()
}

async fn label_ids(pool: &PgPool, ws: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM labels WHERE workspace_id = $1")
        .bind(ws)
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn labels_differing_only_in_case_are_created_once() {
    let pool = test_pool().await;
    let (user, ws) = workspace(&pool).await;

    // The first transaction holds the label it created uncommitted; the second must wait for
    // its lock and then find the label, instead of inserting its own copy.
    let mut first = pool.begin().await.unwrap();
    let first_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *first)
        .await
        .unwrap();
    let mut first_cache = LabelCache::load(&mut first, ws).await.unwrap();
    let first_ids = first_cache.ensure(&mut first, &["Backend"]).await.unwrap();
    let second = tokio::spawn({
        let pool = pool.clone();
        async move {
            let mut tx = pool.begin().await.unwrap();
            let mut cache = LabelCache::load(&mut tx, ws).await.unwrap();
            let ids = cache.ensure(&mut tx, &["backend"]).await.unwrap();
            tx.commit().await.unwrap();
            ids
        }
    });
    wait_until_blocked_by(&pool, first_pid, 1).await;
    first.commit().await.unwrap();
    let second_ids = second.await.unwrap();

    let stored = label_ids(&pool, ws).await;
    assert_eq!(stored.len(), 1, "one label expected, found {stored:?}");
    assert_eq!(first_ids, stored);
    assert_eq!(second_ids, stored);
    remove(&pool, user, ws).await;
}

#[tokio::test]
async fn ensure_trims_matches_existing_and_keeps_the_colour() {
    let pool = test_pool().await;
    let (user, ws) = workspace(&pool).await;
    let existing: Uuid = sqlx::query_scalar(
        "INSERT INTO labels(workspace_id,name,color) VALUES($1,'Existing','#123456') RETURNING id",
    )
    .bind(ws)
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let mut cache = LabelCache::load(&mut tx, ws).await.unwrap();
    let ids = cache
        .ensure(&mut tx, &[" EXISTING ", "  New  ", "", "   ", "new"])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // One ID per non-blank name, in order; both spellings of "new" are one label.
    assert_eq!(ids.len(), 3);
    assert_eq!(ids[0], existing);
    assert_eq!(ids[1], ids[2]);
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT name, color FROM labels WHERE workspace_id = $1 ORDER BY name")
            .bind(ws)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        rows,
        [
            ("Existing".to_string(), "#123456".to_string()),
            ("New".to_string(), "#64748b".to_string())
        ]
    );
    remove(&pool, user, ws).await;
}

#[tokio::test]
async fn a_label_another_connection_created_after_the_load_is_found() {
    let pool = test_pool().await;
    let (user, ws) = workspace(&pool).await;
    let mut tx = pool.begin().await.unwrap();
    let mut cache = LabelCache::load(&mut tx, ws).await.unwrap();
    // The normal label route does not take the import's lock, so it can win this race.
    let late: Uuid = sqlx::query_scalar(
        "INSERT INTO labels(workspace_id,name,color) VALUES($1,'Late','#abcdef') RETURNING id",
    )
    .bind(ws)
    .fetch_one(&pool)
    .await
    .unwrap();
    let ids = cache.ensure(&mut tx, &["Late"]).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(ids, [late]);
    assert_eq!(label_ids(&pool, ws).await, [late]);
    remove(&pool, user, ws).await;
}

#[tokio::test]
async fn a_failed_insert_leaves_nothing_in_the_cache() {
    let pool = test_pool().await;
    let (user, ws) = workspace(&pool).await;
    let mut tx = pool.begin().await.unwrap();
    let mut cache = LabelCache::load(&mut tx, ws).await.unwrap();

    // "Good" is inserted before the 65-character name fails; the caller rolls its savepoint back.
    let too_long = "l".repeat(65);
    let mut savepoint = tx.begin().await.unwrap();
    let refused = cache.ensure(&mut savepoint, &["Good", &too_long]).await;
    assert!(refused.is_err());
    savepoint.rollback().await.unwrap();

    // Neither name may be remembered: "Good" must be created again, not taken from the cache.
    let ids = cache.ensure(&mut tx, &["Good"]).await.unwrap();
    // The refused name fails again instead of being served from the cache.
    let mut savepoint = tx.begin().await.unwrap();
    assert!(cache.ensure(&mut savepoint, &[&too_long]).await.is_err());
    savepoint.rollback().await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(label_ids(&pool, ws).await, ids);
    remove(&pool, user, ws).await;
}

#[tokio::test]
async fn a_cache_that_was_never_loaded_serves_only_blank_names() {
    let pool = test_pool().await;
    let mut conn = pool.acquire().await.unwrap();
    let mut cache = LabelCache::none();
    assert!(cache
        .ensure(&mut conn, &["", "  "])
        .await
        .unwrap()
        .is_empty());
    assert!(cache.ensure(&mut conn, &["Backend"]).await.is_err());
}

#[tokio::test]
async fn a_refused_row_rolled_back_to_its_savepoint_leaves_the_others() {
    let pool = test_pool().await;
    let (user, ws) = workspace(&pool).await;
    let mut tx = pool.begin().await.unwrap();
    let (project_id, key, counter) =
        create_import_project(&mut tx, ws, user, "Savepoints", "SVP", None)
            .await
            .unwrap();
    assert_eq!((key.as_str(), counter), ("SVP", 0));
    let status_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM issue_statuses WHERE project_id = $1 ORDER BY position LIMIT 1",
    )
    .bind(project_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let mut labels = LabelCache::none();
    let ctx = WriteContext {
        project_id,
        source_id: Some("jira:example"),
        importer: user,
        members: &MemberIndex::new(&[]),
    };

    let good = [item("SVP-1", "First"), item("SVP-3", "Third")];
    // The title is longer than the column allows, so the database refuses this row.
    let bad = item("SVP-2", &"x".repeat(300));
    let rows = [(&good[0], 1), (&bad, 2), (&good[1], 3)];
    let mut results = Vec::new();
    for (item, number) in rows {
        let mut savepoint = tx.begin().await.unwrap();
        let write = WriteItem {
            item,
            status_id,
            number: Some(number),
            position: f64::from(number) * 1000.0,
            known: None,
        };
        match import_item(&mut savepoint, &ctx, &mut labels, &write).await {
            Ok(Written::Created(_)) => {
                savepoint.commit().await.unwrap();
                results.push("created");
            }
            Ok(_) => results.push("other"),
            Err(_) => {
                savepoint.rollback().await.unwrap();
                results.push("refused");
            }
        }
    }
    assert_eq!(results, ["created", "refused", "created"]);
    tx.commit().await.unwrap();

    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT external_id FROM issues WHERE project_id = $1 ORDER BY issue_number",
    )
    .bind(project_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(stored, ["SVP-1", "SVP-3"]);
    remove(&pool, user, ws).await;
}

#[tokio::test]
async fn labels_are_created_when_the_issue_is_written_and_not_for_a_skipped_row() {
    let pool = test_pool().await;
    let (user, ws) = workspace(&pool).await;
    let mut tx = pool.begin().await.unwrap();
    let (project_id, _, _) = create_import_project(&mut tx, ws, user, "Lazy", "LZY", None)
        .await
        .unwrap();
    let status_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM issue_statuses WHERE project_id = $1 ORDER BY position LIMIT 1",
    )
    .bind(project_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let mut labels = LabelCache::load(&mut tx, ws).await.unwrap();
    let ctx = WriteContext {
        project_id,
        source_id: Some("jira:example"),
        importer: user,
        members: &MemberIndex::new(&[]),
    };

    let mut skipped = item("LZY-1", "   ");
    skipped.labels = vec!["Skipped".into()];
    let mut written = item("LZY-2", "Written");
    written.labels = vec![" Backend ".into(), "backend".into(), "".into()];
    for (item, number) in [(&skipped, 1), (&written, 2)] {
        let write = WriteItem {
            item,
            status_id,
            number: Some(number),
            position: 1000.0,
            known: None,
        };
        import_item(&mut tx, &ctx, &mut labels, &write)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();

    let names: Vec<String> =
        sqlx::query_scalar("SELECT l.name FROM labels l WHERE l.workspace_id = $1 ORDER BY l.name")
            .bind(ws)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(names, ["Backend"]);
    let attached: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM issue_labels il JOIN issues i ON i.id = il.issue_id WHERE i.project_id = $1",
    )
    .bind(project_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attached, 1);
    remove(&pool, user, ws).await;
}
