//! Which branches and pull requests an issue shows, and the corrections people make.

use super::support::*;
use axum::{
    http::{Method, StatusCode},
    Router,
};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use kanbrix_api::{
    common::{live, state::AppState},
    domain::{
        development::{keys::IssueKey, local},
        git::engine::{repo_disk_path, repos_root},
    },
    routes::create_router,
};
use serde_json::{json, Value};
use sqlx::{
    postgres::{PgConnectOptions, PgListener, PgPoolOptions},
    PgPool,
};
use std::{path::PathBuf, time::Instant};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use uuid::Uuid;

/// A time `days` days before now.
fn ago(days: i64) -> DateTime<Utc> {
    Utc::now() - Duration::days(days)
}

fn commit_date(age: i64) -> String {
    ago(age).to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// Named pipes that make git wait. Dropping this lets the waiting processes finish.
#[derive(Default)]
struct Hanging(Vec<PathBuf>);

impl Drop for Hanging {
    fn drop(&mut self) {
        for path in &self.0 {
            // Git opens the file more than once: it is moved away, so that no later open
            // waits, and then opened once for writing, which wakes a git that waits now.
            let released = path.with_extension("released");
            if std::fs::rename(path, &released).is_ok() {
                let _ = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(released);
            }
        }
    }
}

fn id(value: &Value) -> Uuid {
    value["id"].as_str().unwrap().parse().unwrap()
}

struct Project {
    id: Uuid,
    todo: Uuid,
}

/// A workspace with an owner and a project `KEY`.
struct World {
    pool: PgPool,
    app: Router,
    owner: Fixture,
    key: Project,
    others: Vec<Uuid>,
    hanging: Hanging,
}

impl World {
    async fn new() -> Self {
        let pool = test_pool().await;
        let app = test_router(pool.clone());
        Self::with_app(pool, app).await
    }

    async fn with_app(pool: PgPool, app: Router) -> Self {
        let owner = fixture(&pool, "Owner").await;
        let mut world = Self {
            pool,
            app,
            owner,
            key: Project {
                id: Uuid::nil(),
                todo: Uuid::nil(),
            },
            others: Vec::new(),
            hanging: Hanging::default(),
        };
        world.key = world.project("KEY", false).await;
        world
    }

    async fn project(&self, key: &str, private: bool) -> Project {
        let project = json_request(
            &self.app,
            &self.owner.token,
            Method::POST,
            &format!("/api/v1/workspaces/{}/projects", self.owner.workspace_id),
            json!({"name": key, "project_key": key, "is_private": private}),
            StatusCode::CREATED,
        )
        .await;
        let project = id(&project);
        let todo = sqlx::query_scalar(
            "SELECT id FROM issue_statuses WHERE project_id = $1 AND category = 'Todo'",
        )
        .bind(project)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        Project { id: project, todo }
    }

    /// The next issue of the project.
    async fn issue(&self, project: &Project) -> Uuid {
        let issue = json_request(
            &self.app,
            &self.owner.token,
            Method::POST,
            &format!("/api/v1/projects/{}/issues", project.id),
            json!({"title": "An issue", "status_id": project.todo}),
            StatusCode::CREATED,
        )
        .await;
        id(&issue)
    }

    /// A new member of the workspace with the role, and its token.
    async fn member(&mut self, role: &str) -> (Uuid, String) {
        let user = Uuid::new_v4();
        let token = format!("development-test-{user}");
        sqlx::query("INSERT INTO users(id,name,email,password_hash) VALUES($1,'Jane Doe',$2,'x')")
            .bind(user)
            .bind(format!("{user}@example.test"))
            .execute(&self.pool)
            .await
            .unwrap();
        add_session(&self.pool, user, &token).await;
        sqlx::query("INSERT INTO workspace_members(workspace_id,user_id,role) VALUES($1,$2,$3)")
            .bind(self.owner.workspace_id)
            .bind(user)
            .bind(role)
            .execute(&self.pool)
            .await
            .unwrap();
        self.others.push(user);
        (user, token)
    }

    async fn move_to(&self, issue: Uuid, project: &Project) {
        json_request(
            &self.app,
            &self.owner.token,
            Method::POST,
            &format!("/api/v1/issues/{issue}/move"),
            json!({"target_project_id": project.id, "target_status_id": project.todo}),
            StatusCode::OK,
        )
        .await;
    }

    async fn join(&self, project: &Project, user: Uuid) {
        sqlx::query("INSERT INTO project_members(project_id,user_id,role) VALUES($1,$2,'Member')")
            .bind(project.id)
            .bind(user)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    /// Everything that reading and correcting must leave alone.
    async fn untouched(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT 'link ' || l.pull_request_id || ' ' || l.issue_id || ' ' || l.auto_close
             FROM pull_request_issues l JOIN issues i ON i.id = l.issue_id
             JOIN projects p ON p.id = i.project_id WHERE p.workspace_id = $1
             UNION ALL
             SELECT 'issue ' || i.id || ' ' || i.status_id || ' ' || i.updated_at
             FROM issues i JOIN projects p ON p.id = i.project_id WHERE p.workspace_id = $1
             UNION ALL
             SELECT 'pull ' || r.id || ' ' || r.state || ' ' || r.updated_at
             FROM pull_requests r JOIN repositories g ON g.id = r.repository_id
             WHERE g.workspace_id = $1
             UNION ALL
             SELECT 'repository ' || id || ' ' || updated_at FROM repositories
             WHERE workspace_id = $1
             ORDER BY 1",
        )
        .bind(self.owner.workspace_id)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    /// A request about an issue's development, which changes nothing outside it.
    async fn call(
        &self,
        token: &str,
        method: Method,
        path: &str,
        payload: Value,
        expected: StatusCode,
    ) -> Value {
        let before = self.untouched().await;
        let answer = json_request(&self.app, token, method, path, payload, expected).await;
        assert_eq!(self.untouched().await, before);
        answer
    }

    async fn read_as(&self, token: &str, issue: Uuid, expected: StatusCode) -> Value {
        self.call(
            token,
            Method::GET,
            &format!("/api/v1/issues/{issue}/development"),
            Value::Null,
            expected,
        )
        .await
    }

    async fn read(&self, issue: Uuid) -> Value {
        self.read_as(&self.owner.token, issue, StatusCode::OK).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn correct(
        &self,
        token: &str,
        method: Method,
        issue: Uuid,
        source: &str,
        repository: impl ToString,
        kind: &str,
        item: &str,
        expected: StatusCode,
    ) -> Value {
        self.call(
            token,
            method,
            &format!("/api/v1/issues/{issue}/development/corrections"),
            json!({"source": source, "repository_ref": repository.to_string(),
                   "kind": kind, "item": item}),
            expected,
        )
        .await
    }

    /// "Not this issue", by the owner.
    async fn remove(
        &self,
        issue: Uuid,
        source: &str,
        repository: impl ToString,
        kind: &str,
        item: &str,
    ) {
        self.correct(
            &self.owner.token,
            Method::PUT,
            issue,
            source,
            repository,
            kind,
            item,
            StatusCode::NO_CONTENT,
        )
        .await;
    }

    // GitHub data, as the worker stores it.

    async fn connection(&self, last_event_at: Option<DateTime<Utc>>) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO github_connections (workspace_id, name, webhook_secret, last_event_at)
             VALUES ($1, 'Example', 'sealed', $2) RETURNING id",
        )
        .bind(self.owner.workspace_id)
        .bind(last_event_at)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn github(&self, connection: Uuid, github_id: i64, name: &str) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO github_repositories
                 (connection_id, workspace_id, github_id, full_name, url, default_branch, enabled)
             VALUES ($1, $2, $3, $4, $5, 'main', TRUE) RETURNING id",
        )
        .bind(connection)
        .bind(self.owner.workspace_id)
        .bind(github_id)
        .bind(name)
        .bind(format!("https://github.com/{name}"))
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// A repository `example/web` with GitHub id 100, on a connection that was never heard.
    async fn web(&self) -> Uuid {
        let connection = self.connection(None).await;
        self.github(connection, 100, "example/web").await
    }

    async fn pull(&self, repository: Uuid, number: i64, title: &str, branch: &str, age: i64) {
        sqlx::query(
            "INSERT INTO github_pull_requests
                 (repository_id, number, title, state, source_branch, target_branch,
                  created_at, updated_at)
             VALUES ($1, $2, $3, 'open', $4, 'main', $5, $5)",
        )
        .bind(repository)
        .bind(number)
        .bind(title)
        .bind(branch)
        .bind(ago(age))
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn branch(&self, repository: Uuid, name: &str, age: Option<i64>) {
        sqlx::query(
            "INSERT INTO github_branches
                 (repository_id, name, commit_id, commit_title, commit_at, commit_author)
             VALUES ($1, $2,
                     CASE WHEN $3::timestamptz IS NULL THEN NULL ELSE 'abc' END,
                     CASE WHEN $3::timestamptz IS NULL THEN NULL ELSE 'Work on ' || $2 END,
                     $3,
                     CASE WHEN $3::timestamptz IS NULL THEN NULL ELSE 'Jane Doe' END)",
        )
        .bind(repository)
        .bind(name)
        .bind(age.map(ago))
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn named(
        &self,
        repository: Uuid,
        key: &str,
        kind: &str,
        item: impl ToString,
        place: &str,
        age: i64,
    ) {
        let (project, number) = key.split_once('-').unwrap();
        sqlx::query(
            "INSERT INTO github_named_keys
                 (workspace_id, project_key, number, repository_id, kind, item, place, written_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(self.owner.workspace_id)
        .bind(project)
        .bind(number.parse::<i32>().unwrap())
        .bind(repository)
        .bind(kind)
        .bind(item.to_string())
        .bind(place)
        .bind(ago(age))
        .execute(&self.pool)
        .await
        .unwrap();
    }

    /// A pull request with the key in its title, written `age` days ago.
    async fn titled(&self, repository: Uuid, number: i64, key: &str, age: i64) {
        self.pull(repository, number, &format!("{key} Work"), "work", age)
            .await;
        self.named(repository, key, "pull_request", number, "title", age)
            .await;
    }

    // Kanbrix's own repositories.

    async fn repository(&self, project: &Project, name: &str, default_branch: &str) -> Uuid {
        let repository = json_request(
            &self.app,
            &self.owner.token,
            Method::POST,
            &format!("/api/v1/projects/{}/repositories", project.id),
            json!({"name": name, "default_branch": default_branch, "init_readme": true}),
            StatusCode::CREATED,
        )
        .await;
        id(&repository)
    }

    fn push(&self, repository: Uuid, branch: &str, age: i64) {
        push_branch(
            self.owner.workspace_id,
            repository,
            branch,
            Some(&commit_date(age)),
        );
    }

    fn folder(&self, repository: Uuid) -> PathBuf {
        repo_disk_path(self.owner.workspace_id, repository)
    }

    /// Makes git wait forever when it lists the repository's branches.
    fn hang(&mut self, repository: Uuid) {
        let path = self.folder(repository).join("packed-refs");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        self.hanging.0.push(path);
    }

    async fn local_pull(
        &self,
        repository: Uuid,
        number: i32,
        title: &str,
        body: &str,
        branch: &str,
        age: i64,
    ) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO pull_requests
                 (repository_id, number, title, body, source_branch, target_branch, author_id,
                  created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, 'main', $6, $7, $7) RETURNING id",
        )
        .bind(repository)
        .bind(number)
        .bind(title)
        .bind(body)
        .bind(branch)
        .bind(self.owner.user_id)
        .bind(ago(age))
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// Merges a Kanbrix pull request `age` minutes ago.
    async fn local_merged(&self, pull: Uuid, head: &str, merge: &str, age: i64) {
        sqlx::query(
            "UPDATE pull_requests
             SET state = 'merged', head_sha = $2, merge_commit_sha = $3, merged_at = $4
             WHERE id = $1",
        )
        .bind(pull)
        .bind(head)
        .bind(merge)
        .bind(Utc::now() - Duration::minutes(age))
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn closes(&self, pull_request: Uuid, issue: Uuid) {
        sqlx::query("INSERT INTO pull_request_issues (pull_request_id, issue_id) VALUES ($1, $2)")
            .bind(pull_request)
            .bind(issue)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    // The history of keys.

    async fn history(&self, key: &str, issue: Option<Uuid>, reason: &str, age: i64) {
        sqlx::query(
            "INSERT INTO issue_key_redirects (workspace_id, old_key, issue_id, reason, created_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(self.owner.workspace_id)
        .bind(key)
        .bind(issue)
        .bind(reason)
        .bind(ago(age))
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn number(&self, issue: Uuid, number: i32) {
        sqlx::query("UPDATE issues SET issue_number = $2 WHERE id = $1")
            .bind(issue)
            .bind(number)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn external(&self, issue: Uuid, key: &str) {
        sqlx::query("UPDATE issues SET external_id = $2, external_source = 'jira:x' WHERE id = $1")
            .bind(issue)
            .bind(key)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn finish(self) {
        drop(self.hanging);
        let _ = std::fs::remove_dir_all(repos_root().join(self.owner.workspace_id.to_string()));
        cleanup(&self.pool, &[self.owner]).await;
        for user in self.others {
            sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(user)
                .execute(&self.pool)
                .await
                .unwrap();
        }
    }
}

/// The pull request numbers of one list.
fn numbers(answer: &Value, list: &str) -> Vec<i64> {
    answer[list]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["number"].as_i64().unwrap())
        .collect()
}

fn names(answer: &Value) -> Vec<&str> {
    answer["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect()
}

/// `item` and `title` of every removed entry.
fn removed(answer: &Value) -> Vec<(&str, Option<&str>)> {
    answer["removed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| (entry["item"].as_str().unwrap(), entry["title"].as_str()))
        .collect()
}

fn time(value: &Value) -> DateTime<Utc> {
    value.as_str().unwrap().parse().unwrap()
}

/// Takes the time out of the object, having checked that it is about `age` days old.
fn take_time(object: &mut Value, field: &str, age: i64) {
    let found = object.as_object_mut().unwrap().remove(field).unwrap();
    assert!(
        (time(&found) - ago(age)).num_seconds().abs() < 60,
        "{field}: {found}"
    );
}

#[tokio::test]
async fn both_sources_are_in_one_answer() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let connection = world.connection(Some(ago(1))).await;
    world.connection(Some(ago(3))).await;
    let web = world.github(connection, 100, "example/web").await;
    world.branch(web, "feature/KEY-1-#login", Some(2)).await;
    world
        .named(web, "KEY-1", "branch", "feature/KEY-1-#login", "branch", 2)
        .await;
    world.pull(web, 7, "Login", "feature/KEY-1-#login", 4).await;
    world
        .named(web, "KEY-1", "pull_request", 7, "branch", 4)
        .await;
    sqlx::query(
        "UPDATE github_pull_requests SET reviews = $2, author = 'jane' WHERE repository_id = $1",
    )
    .bind(web)
    .bind(json!([
        {"name": "ab", "verdict": "approved", "requested": false, "at": "2026-12-01T00:00:00Z"},
        {"name": "cd", "verdict": "commented", "requested": true, "at": null},
        {"name": "ef", "verdict": null, "requested": true, "at": null},
        {"name": "gh", "verdict": "changes_requested", "requested": false, "at": null},
        {"name": "ij", "verdict": "dismissed", "requested": false, "at": null},
        {"name": "kl", "verdict": null, "requested": false, "at": null},
    ]))
    .execute(&world.pool)
    .await
    .unwrap();
    world.pull(web, 8, "Notes", "notes", 1).await;
    world
        .named(web, "KEY-1", "pull_request", 8, "description", 1)
        .await;

    let code = world.repository(&world.key, "Code", "main").await;
    world.push(code, "key-1-api", 3);
    let local = world
        .local_pull(code, 1, "KEY-1 Add login", "", "key-1-api", 3)
        .await;
    sqlx::query("UPDATE pull_requests SET is_draft = TRUE WHERE id = $1")
        .bind(local)
        .execute(&world.pool)
        .await
        .unwrap();
    for (state, age) in [("changes_requested", 3), ("approved", 2), ("commented", 1)] {
        sqlx::query(
            "INSERT INTO pull_request_reviews (pull_request_id, reviewer_id, state, created_at)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(local)
        .bind(world.owner.user_id)
        .bind(state)
        .bind(ago(age))
        .execute(&world.pool)
        .await
        .unwrap();
    }

    let mut answer = world.read(issue).await;

    take_time(&mut answer, "last_heard_at", 1);
    take_time(&mut answer["branches"][0]["last_commit"], "at", 2);
    take_time(&mut answer["branches"][1]["last_commit"], "at", 3);
    take_time(&mut answer["pull_requests"][0], "updated_at", 3);
    take_time(&mut answer["pull_requests"][1], "updated_at", 4);
    take_time(&mut answer["mentioned"][0], "updated_at", 1);
    let github = json!({"source": "github", "repository": "example/web",
                        "repository_ref": "100", "project_id": null});
    let kanbrix = json!({"source": "kanbrix", "repository": "Code",
                         "repository_ref": code, "project_id": world.key.id});
    let with = |base: &Value, more: Value| {
        let mut all = base.as_object().unwrap().clone();
        all.extend(more.as_object().unwrap().clone());
        Value::Object(all)
    };
    assert_eq!(
        answer,
        json!({
            "branches": [
                with(&github, json!({"name": "feature/KEY-1-#login",
                    "url": "https://github.com/example/web/tree/feature/KEY-1-%23login",
                    "place": "branch",
                    "last_commit": {"title": "Work on feature/KEY-1-#login", "author": "Jane Doe"},
                    "pull_request": 7})),
                with(&kanbrix, json!({"name": "key-1-api", "url": null, "place": "branch",
                    "last_commit": {"title": "Work", "author": null},
                    "pull_request": 1})),
            ],
            "pull_requests": [
                with(&kanbrix, json!({"id": local, "number": 1, "title": "KEY-1 Add login",
                    "state": "draft", "source_branch": "key-1-api", "target_branch": "main",
                    "url": null, "author": "Endpoint Test User",
                    "reviewers": [{"name": "Endpoint Test User", "verdict": "approved"}],
                    "place": "branch"})),
                with(&github, json!({"id": null, "number": 7, "title": "Login", "state": "open",
                    "source_branch": "feature/KEY-1-#login", "target_branch": "main",
                    "url": "https://github.com/example/web/pull/7", "author": "jane",
                    "reviewers": [
                        {"name": "ab", "verdict": "approved"},
                        {"name": "cd", "verdict": "requested"},
                        {"name": "ef", "verdict": "requested"},
                        {"name": "gh", "verdict": "changes_requested"},
                        {"name": "ij", "verdict": "dismissed"},
                    ],
                    "place": "branch"})),
            ],
            "mentioned": [
                with(&github, json!({"id": null, "number": 8, "title": "Notes", "state": "open",
                    "source_branch": "notes", "target_branch": "main",
                    "url": "https://github.com/example/web/pull/8", "author": null,
                    "reviewers": [],
                    "place": "description"})),
            ],
            "removed": [],
            "unread": [],
        })
    );
    world.finish().await;
}

#[tokio::test]
async fn an_issue_without_github_or_a_secrets_key_works() {
    let pool = test_pool().await;
    let mut config = test_config();
    config.secrets_key = None;
    let app = test_router_with_config(pool.clone(), config);
    let world = World::with_app(pool, app).await;
    let issue = world.issue(&world.key).await;
    let empty = json!({"last_heard_at": null, "branches": [], "pull_requests": [],
                       "mentioned": [], "removed": [], "unread": []});

    assert_eq!(world.read(issue).await, empty);

    let code = world.repository(&world.key, "Code", "main").await;
    world.push(code, "other", 1);
    assert_eq!(world.read(issue).await, empty);
    world
        .local_pull(code, 1, "KEY-1 Work", "", "other", 1)
        .await;
    let answer = world.read(issue).await;
    assert_eq!(numbers(&answer, "pull_requests"), [1]);
    assert_eq!(answer["last_heard_at"], Value::Null);
    world.finish().await;
}

#[tokio::test]
async fn what_is_not_known_is_null() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let web = world.web().await;
    sqlx::query("UPDATE github_repositories SET url = '' WHERE id = $1")
        .bind(web)
        .execute(&world.pool)
        .await
        .unwrap();
    world.branch(web, "KEY-1", None).await;
    world
        .named(web, "KEY-1", "branch", "KEY-1", "branch", 1)
        .await;
    world.titled(web, 1, "KEY-1", 1).await;
    let code = world.repository(&world.key, "Code", "main").await;
    let local = world.local_pull(code, 1, "KEY-1", "", "gone", 2).await;
    sqlx::query("UPDATE pull_requests SET author_id = NULL WHERE id = $1")
        .bind(local)
        .execute(&world.pool)
        .await
        .unwrap();

    let answer = world.read(issue).await;

    assert_eq!(answer["last_heard_at"], Value::Null);
    let branch = &answer["branches"][0];
    assert_eq!(branch["last_commit"], Value::Null);
    assert_eq!(branch["pull_request"], Value::Null);
    assert_eq!(branch["url"], Value::Null);
    assert_eq!(answer["pull_requests"][0]["url"], Value::Null);
    assert_eq!(answer["pull_requests"][0]["author"], Value::Null);
    assert_eq!(answer["pull_requests"][1]["author"], Value::Null);
    assert_eq!(answer["pull_requests"][1]["reviewers"], json!([]));
    world.finish().await;
}

#[tokio::test]
async fn states_of_both_sources() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let web = world.web().await;
    let code = world.repository(&world.key, "Code", "main").await;
    for (number, state, draft) in [
        (1, "open", false),
        (2, "open", true),
        (3, "merged", true),
        (4, "closed", true),
    ] {
        world
            .titled(web, i64::from(number), "KEY-1", i64::from(number))
            .await;
        sqlx::query("UPDATE github_pull_requests SET state = $3, draft = $4 WHERE repository_id = $1 AND number = $2")
            .bind(web)
            .bind(i64::from(number))
            .bind(state)
            .bind(draft)
            .execute(&world.pool)
            .await
            .unwrap();
        let local = world
            .local_pull(code, number, "KEY-1", "", "work", i64::from(number) + 10)
            .await;
        sqlx::query("UPDATE pull_requests SET state = $2, is_draft = $3 WHERE id = $1")
            .bind(local)
            .bind(state)
            .bind(draft)
            .execute(&world.pool)
            .await
            .unwrap();
    }

    let answer = world.read(issue).await;

    let states: Vec<&str> = answer["pull_requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pull| pull["state"].as_str().unwrap())
        .collect();
    assert_eq!(
        states,
        ["open", "draft", "merged", "closed", "open", "draft", "merged", "closed"]
    );
    world.finish().await;
}

#[tokio::test]
async fn only_present_data_of_ticked_repositories_of_this_workspace_shows() {
    let world = World::new().await;
    let other = World::new().await;
    let issue = world.issue(&world.key).await;
    let their_issue = other.issue(&other.key).await;
    let web = world.web().await;
    let connection = world.connection(None).await;
    let off = world.github(connection, 200, "example/off").await;
    world.titled(off, 1, "KEY-1", 1).await;
    sqlx::query("UPDATE github_repositories SET enabled = FALSE WHERE id = $1")
        .bind(off)
        .execute(&world.pool)
        .await
        .unwrap();
    world.branch(web, "KEY-1-deleted", Some(1)).await;
    world
        .named(web, "KEY-1", "branch", "KEY-1-deleted", "branch", 1)
        .await;
    sqlx::query("UPDATE github_branches SET deleted_at = NOW() WHERE repository_id = $1")
        .bind(web)
        .execute(&world.pool)
        .await
        .unwrap();
    world.titled(web, 2, "KEY-2", 1).await;
    world.titled(web, 3, "KEY-1", 1).await;
    let theirs = other.web().await;
    other.titled(theirs, 4, "KEY-1", 1).await;
    let their_code = other.repository(&other.key, "Theirs", "main").await;
    other.push(their_code, "KEY-1-theirs", 1);
    other
        .local_pull(their_code, 5, "KEY-1", "", "work", 2)
        .await;

    let answer = world.read(issue).await;
    assert_eq!(numbers(&answer, "pull_requests"), [3]);
    assert_eq!(names(&answer), Vec::<&str>::new());
    let answer = other.read(their_issue).await;
    assert_eq!(numbers(&answer, "pull_requests"), [4, 5]);
    assert_eq!(names(&answer), ["KEY-1-theirs"]);
    world
        .read_as(&other.owner.token, issue, StatusCode::NOT_FOUND)
        .await;
    world.finish().await;
    other.finish().await;
}

#[tokio::test]
async fn a_key_is_found_as_the_link_rule_says() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let code = world.repository(&world.key, "Code", "main").await;
    let long = format!("{} KEY-1", "é".repeat(240));
    world.local_pull(code, 1, "XKEY-1", "", "work", 1).await;
    world
        .local_pull(code, 2, "KEY-12", "KEY-10", "KEY-11", 2)
        .await;
    world.local_pull(code, 3, "Work", "", "key-1", 3).await;
    world
        .local_pull(code, 4, "KEY-012 and key-001", "", "work", 4)
        .await;
    world.local_pull(code, 5, &long, "", "work", 5).await;
    world
        .local_pull(code, 6, "Work", "see Key-1.", "work", 6)
        .await;
    world.push(code, "xkey-1", 1);
    world.push(code, "KEY-12", 2);
    world.push(code, "key-1", 3);

    let answer = world.read(issue).await;

    assert_eq!(numbers(&answer, "pull_requests"), [3, 4, 5]);
    assert_eq!(numbers(&answer, "mentioned"), [6]);
    assert_eq!(names(&answer), ["key-1"]);
    world.finish().await;
}

#[tokio::test]
async fn the_best_place_of_the_issues_keys_counts() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    world.number(issue, 5).await;
    world.history("KEY-1", Some(issue), "renumbered", 10).await;
    let web = world.web().await;
    world.pull(web, 1, "KEY-5", "work", 20).await;
    world
        .named(web, "KEY-1", "pull_request", 1, "description", 20)
        .await;
    world
        .named(web, "KEY-5", "pull_request", 1, "title", 2)
        .await;
    world.pull(web, 2, "Work", "KEY-1", 21).await;
    world
        .named(web, "KEY-1", "pull_request", 2, "branch", 21)
        .await;
    world
        .named(web, "KEY-5", "pull_request", 2, "title", 2)
        .await;
    let code = world.repository(&world.key, "Code", "main").await;
    world
        .local_pull(code, 3, "KEY-5", "KEY-1", "work", 22)
        .await;

    let answer = world.read(issue).await;

    let places: Vec<(i64, &str)> = answer["pull_requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pull| {
            (
                pull["number"].as_i64().unwrap(),
                pull["place"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(places, [(1, "title"), (2, "branch"), (3, "title")]);
    assert_eq!(numbers(&answer, "mentioned"), Vec::<i64>::new());
    world.finish().await;
}

#[tokio::test]
async fn an_issue_made_after_the_pull_request_shows_it() {
    let world = World::new().await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-1", 100).await;
    let code = world.repository(&world.key, "Code", "main").await;
    world.local_pull(code, 2, "KEY-1", "", "work", 200).await;

    let issue = world.issue(&world.key).await;

    assert_eq!(numbers(&world.read(issue).await, "pull_requests"), [1, 2]);
    world.finish().await;
}

#[tokio::test]
async fn a_key_that_changed_hands_means_who_had_it_when_it_was_written() {
    let world = World::new().await;
    let first = world.issue(&world.key).await;
    let second = world.issue(&world.key).await;
    // 30 days ago the first issue gave KEY-1 up and became KEY-5; 10 days ago the second
    // issue got KEY-1.
    world.number(first, 5).await;
    world.number(second, 1).await;
    world.history("KEY-1", Some(first), "renumbered", 30).await;
    world.history("KEY-1", None, "assigned", 10).await;
    let web = world.web().await;
    let code = world.repository(&world.key, "Code", "main").await;
    for (number, age) in [(1, 40), (2, 20), (3, 5)] {
        world.titled(web, number, "KEY-1", age).await;
        let number = number as i32 + 10;
        world
            .local_pull(code, number, "KEY-1", "", "work", age + 1)
            .await;
        let branch = format!("KEY-1-github-{age}");
        world.branch(web, &branch, Some(age)).await;
        world
            .named(web, "KEY-1", "branch", &branch, "branch", age)
            .await;
        world.push(code, &format!("KEY-1-kanbrix-{age}"), age + 1);
    }
    world.titled(web, 4, "KEY-5", 1).await;

    // While nobody had KEY-1, it still meant the first issue, which gave it up last.
    let answer = world.read(first).await;
    assert_eq!(numbers(&answer, "pull_requests"), [4, 2, 12, 1, 11]);
    assert_eq!(
        names(&answer),
        [
            "KEY-1-github-20",
            "KEY-1-kanbrix-20",
            "KEY-1-github-40",
            "KEY-1-kanbrix-40"
        ]
    );
    let answer = world.read(second).await;
    assert_eq!(numbers(&answer, "pull_requests"), [3, 13]);
    assert_eq!(names(&answer), ["KEY-1-github-5", "KEY-1-kanbrix-5"]);
    world.finish().await;
}

#[tokio::test]
async fn a_moved_issue_keeps_its_links_and_the_issue_with_its_old_key_gets_none_of_them() {
    let world = World::new().await;
    let moved = world.issue(&world.key).await;
    let next = world.issue(&world.key).await;
    let target = world.project("OPS", false).await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-1", 5).await;
    json_request(
        &world.app,
        &world.owner.token,
        Method::POST,
        &format!("/api/v1/issues/{moved}/move"),
        json!({"target_project_id": target.id, "target_status_id": target.todo}),
        StatusCode::OK,
    )
    .await;
    world.titled(web, 2, "OPS-1", 0).await;
    assert_eq!(numbers(&world.read(moved).await, "pull_requests"), [2, 1]);

    // The other issue is renumbered to the old key.
    world.number(next, 1).await;
    world.history("KEY-2", Some(next), "renumbered", 0).await;
    world.history("KEY-1", None, "assigned", 0).await;
    world.titled(web, 3, "KEY-1", -1).await;

    assert_eq!(numbers(&world.read(moved).await, "pull_requests"), [2, 1]);
    assert_eq!(numbers(&world.read(next).await, "pull_requests"), [3]);
    world.finish().await;
}

#[tokio::test]
async fn a_key_that_an_unknown_issue_had_means_nobody() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let web = world.web().await;
    // The issue that gave KEY-1 up 10 days ago has been deleted since.
    world.history("KEY-1", None, "moved", 10).await;
    world.titled(web, 1, "KEY-1", 20).await;
    world.titled(web, 2, "KEY-1", 5).await;

    assert_eq!(numbers(&world.read(issue).await, "pull_requests"), [2]);
    world.finish().await;
}

#[tokio::test]
async fn a_jira_key_always_means_its_issue() {
    let world = World::new().await;
    // KEY-1 is imported under the Jira key KEY-2, and KEY-2 is another, native issue.
    let imported = world.issue(&world.key).await;
    let native = world.issue(&world.key).await;
    world.external(imported, "KEY-2").await;
    // An imported issue of another project with the Jira key KEY-3, beside the native KEY-3,
    // and one with the Jira key KEY-9, which project KEY knows nothing about.
    let ops = world.project("OPS", false).await;
    let abroad = world.issue(&ops).await;
    world.external(abroad, "KEY-3").await;
    let elsewhere = world.issue(&ops).await;
    world.external(elsewhere, "KEY-9").await;
    let third = world.issue(&world.key).await;
    world.history("KEY-2", Some(third), "moved", 1).await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-2", 100).await;
    world.titled(web, 2, "KEY-1", 2).await;
    world.titled(web, 3, "KEY-3", 3).await;
    world.titled(web, 4, "KEY-9", 3).await;
    let code = world.repository(&world.key, "Code", "main").await;
    world.push(code, "KEY-2-jira", 100);

    let answer = world.read(imported).await;
    assert_eq!(numbers(&answer, "pull_requests"), [2, 1]);
    assert_eq!(names(&answer), ["KEY-2-jira"]);
    let answer = world.read(native).await;
    assert_eq!(numbers(&answer, "pull_requests"), Vec::<i64>::new());
    assert_eq!(names(&answer), Vec::<&str>::new());
    assert_eq!(
        numbers(&world.read(abroad).await, "pull_requests"),
        Vec::<i64>::new()
    );
    assert_eq!(numbers(&world.read(third).await, "pull_requests"), [3]);
    assert_eq!(numbers(&world.read(elsewhere).await, "pull_requests"), [4]);
    world.finish().await;
}

#[tokio::test]
async fn a_moved_issue_keeps_its_jira_key_from_the_issue_with_that_number() {
    let mut world = World::new().await;
    // KEY-1 is imported under the Jira key KEY-2, and KEY-2 is another, native issue.
    let imported = world.issue(&world.key).await;
    let native = world.issue(&world.key).await;
    world.external(imported, "KEY-2").await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-2", 5).await;
    let ops = world.project("OPS", true).await;
    world.move_to(imported, &ops).await;
    world.titled(web, 2, "KEY-2", -1).await;
    let (_, outsider) = world.member("Member").await;

    world
        .read_as(&outsider, imported, StatusCode::NOT_FOUND)
        .await;
    let answer = world.read_as(&outsider, native, StatusCode::OK).await;
    assert_eq!(numbers(&answer, "pull_requests"), Vec::<i64>::new());
    assert_eq!(
        numbers(&world.read(native).await, "pull_requests"),
        Vec::<i64>::new()
    );
    assert_eq!(
        numbers(&world.read(imported).await, "pull_requests"),
        [2, 1]
    );
    world.finish().await;
}

#[tokio::test]
async fn an_imported_issue_moved_there_and_back_keeps_its_jira_key_all_along() {
    let world = World::new().await;
    let imported = world.issue(&world.key).await;
    let native = world.issue(&world.key).await;
    world.external(imported, "KEY-2").await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-2", 5).await;
    let ops = world.project("OPS", false).await;
    let code = world.repository(&world.key, "Code", "main").await;
    world.push(code, "KEY-2-jira", 5);

    for project in [&ops, &world.key] {
        world.move_to(imported, project).await;

        let answer = world.read(imported).await;
        assert_eq!(numbers(&answer, "pull_requests"), [1]);
        assert_eq!(names(&answer), ["KEY-2-jira"]);
        let answer = world.read(native).await;
        assert_eq!(numbers(&answer, "pull_requests"), Vec::<i64>::new());
        assert_eq!(names(&answer), Vec::<&str>::new());
    }
    world.finish().await;
}

#[tokio::test]
async fn a_copy_in_another_project_never_gets_the_jira_key_of_a_moved_issue() {
    let world = World::new().await;
    // Nobody has the number 7, so only the Jira key of the moved issue speaks for KEY.
    let imported = world.issue(&world.key).await;
    world.external(imported, "KEY-7").await;
    let other = world.project("OTH", false).await;
    let copy = world.issue(&other).await;
    world.external(copy, "KEY-7").await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-7", 5).await;
    let ops = world.project("OPS", true).await;
    world.move_to(imported, &ops).await;

    assert_eq!(numbers(&world.read(imported).await, "pull_requests"), [1]);
    assert_eq!(
        numbers(&world.read(copy).await, "pull_requests"),
        Vec::<i64>::new()
    );
    world.finish().await;
}

#[tokio::test]
async fn a_moved_issue_and_a_new_import_of_it_both_have_the_jira_key() {
    let world = World::new().await;
    let moved = world.issue(&world.key).await;
    world.external(moved, "KEY-7").await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-7", 5).await;
    let ops = world.project("OPS", false).await;
    world.move_to(moved, &ops).await;
    let again = world.issue(&world.key).await;
    world.external(again, "KEY-7").await;

    for issue in [moved, again] {
        assert_eq!(numbers(&world.read(issue).await, "pull_requests"), [1]);
    }
    world.finish().await;
}

#[tokio::test]
async fn a_renumbering_after_the_move_leaves_the_jira_key_with_the_moved_issue() {
    let world = World::new().await;
    // KEY-1 and KEY-2 are imported as KEY-2 and KEY-9, and KEY-1 is moved away.
    let imported = world.issue(&world.key).await;
    let next = world.issue(&world.key).await;
    world.external(imported, "KEY-2").await;
    world.external(next, "KEY-9").await;
    let third = world.issue(&world.key).await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-2", 5).await;
    let ops = world.project("OPS", false).await;
    world.move_to(imported, &ops).await;
    // The second issue leaves the number 2 for its Jira number, and the third one gets it.
    let path = format!(
        "/api/v1/workspaces/{}/projects/{}/renumber",
        world.owner.workspace_id, world.key.id
    );
    let preview = json_request(
        &world.app,
        &world.owner.token,
        Method::GET,
        &path,
        Value::Null,
        StatusCode::OK,
    )
    .await;
    json_request(
        &world.app,
        &world.owner.token,
        Method::POST,
        &path,
        json!({"plan_id": preview["plan_id"]}),
        StatusCode::OK,
    )
    .await;
    world.number(third, 2).await;
    world.titled(web, 2, "KEY-2", -1).await;

    assert_eq!(
        numbers(&world.read(imported).await, "pull_requests"),
        [2, 1]
    );
    for issue in [next, third] {
        assert_eq!(
            numbers(&world.read(issue).await, "pull_requests"),
            Vec::<i64>::new()
        );
    }
    world.finish().await;
}

#[tokio::test]
async fn only_an_old_key_of_exactly_the_named_project_makes_an_issue_belong_to_it() {
    let world = World::new().await;
    // Each project key is a pattern or a beginning that would take in the other's.
    let underscore = world.project("A_C", false).await;
    let holder = world.issue(&underscore).await;
    let ops = world.project("OPS", false).await;
    let imported = world.issue(&ops).await;
    world.external(imported, "A_C-1").await;
    world.history("ABC-4", Some(imported), "moved", 10).await;
    world.history("A_CD-4", Some(imported), "moved", 10).await;
    let web = world.web().await;
    world.titled(web, 1, "A_C-1", 5).await;

    assert_eq!(numbers(&world.read(holder).await, "pull_requests"), [1]);
    assert_eq!(
        numbers(&world.read(imported).await, "pull_requests"),
        Vec::<i64>::new()
    );
    world.finish().await;
}

#[tokio::test]
async fn a_jira_key_of_another_project_counts_only_when_no_issue_of_the_keys_project_has_it() {
    let mut world = World::new().await;
    let secret = world.project("SEC", true).await;
    let ops = world.project("OPS", false).await;
    let mut imported = Vec::new();
    for key in ["SEC-1", "SEC-2", "SEC-3", "SEC-4", "SEC-5"] {
        let issue = world.issue(&ops).await;
        world.external(issue, key).await;
        imported.push(issue);
    }
    // SEC-1 is held now, SEC-2 is the Jira key of an issue of SEC, SEC-3 was given up by an
    // issue that still exists, nothing of SEC has SEC-4, and SEC-5 was given up by an issue
    // that is gone.
    let holder = world.issue(&secret).await;
    let claimer = world.issue(&secret).await;
    world.external(claimer, "SEC-2").await;
    world.history("SEC-3", Some(holder), "moved", 10).await;
    world.history("SEC-5", None, "moved", 10).await;
    let web = world.web().await;
    for number in 1..=5 {
        world
            .titled(web, number, &format!("SEC-{number}"), 20)
            .await;
    }
    let (_, outsider) = world.member("Member").await;

    let mut shown = Vec::new();
    for issue in imported {
        let answer = world.read_as(&outsider, issue, StatusCode::OK).await;
        shown.push(numbers(&answer, "pull_requests"));
    }

    assert_eq!(shown, [vec![], vec![], vec![], vec![4], vec![]]);
    world.finish().await;
}

#[tokio::test]
async fn a_moved_issue_keeps_a_branch_that_is_pushed_to_afterwards() {
    let world = World::new().await;
    let moved = world.issue(&world.key).await;
    let target = world.project("OPS", false).await;
    let web = world.web().await;
    let code = world.repository(&world.key, "Code", "main").await;
    world.number(moved, 7).await;
    world.history("KEY-1", Some(moved), "moved", 10).await;
    sqlx::query("UPDATE issues SET project_id = $2, status_id = $3 WHERE id = $1")
        .bind(moved)
        .bind(target.id)
        .bind(target.todo)
        .execute(&world.pool)
        .await
        .unwrap();
    // Both branches were last pushed to after the move. A branch of Kanbrix is dated with its
    // last commit, and one of GitHub can be seen first then.
    world.push(code, "feature/KEY-1-kanbrix", 1);
    world.branch(web, "feature/KEY-1-github", Some(2)).await;
    world
        .named(web, "KEY-1", "branch", "feature/KEY-1-github", "branch", 2)
        .await;

    let answer = world.read(moved).await;

    assert_eq!(
        names(&answer),
        ["feature/KEY-1-kanbrix", "feature/KEY-1-github"]
    );
    world.finish().await;
}

#[tokio::test]
async fn closes_counts_as_linked() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let ops = world.project("OPS", false).await;
    let elsewhere = world.issue(&ops).await;
    let code = world.repository(&world.key, "Code", "main").await;
    let silent = world.local_pull(code, 1, "Work", "", "work", 1).await;
    let described = world
        .local_pull(code, 2, "Work", "closes KEY-1", "work", 2)
        .await;
    let titled = world.local_pull(code, 3, "KEY-1", "", "work", 3).await;
    for pull in [silent, described, titled] {
        world.closes(pull, issue).await;
    }
    world.closes(silent, elsewhere).await;

    let answer = world.read(issue).await;

    let places: Vec<&str> = answer["pull_requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pull| pull["place"].as_str().unwrap())
        .collect();
    assert_eq!(places, ["closes", "closes", "title"]);
    assert_eq!(numbers(&answer, "mentioned"), Vec::<i64>::new());
    assert_eq!(numbers(&world.read(elsewhere).await, "pull_requests"), [1]);
    world.finish().await;
}

#[tokio::test]
async fn branches_leave_out_the_default_and_name_their_newest_pull_request() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let code = world.repository(&world.key, "Code", "KEY-1-main").await;
    for (branch, age) in [("KEY-1-old", 9), ("KEY-1-new", 1)] {
        push_branch_from(&world, code, "KEY-1-main", branch, age);
    }
    world.local_pull(code, 1, "Work", "", "KEY-1-new", 8).await;
    world.local_pull(code, 2, "Work", "", "KEY-1-new", 7).await;
    let web = world.web().await;
    world.branch(web, "KEY-1-web", Some(5)).await;
    world
        .named(web, "KEY-1", "branch", "KEY-1-web", "branch", 5)
        .await;
    // Neither pull request is linked to the issue; the newer one is named.
    world.pull(web, 6, "Work", "KEY-1-web", 8).await;
    world.pull(web, 5, "Work", "KEY-1-web", 4).await;
    let connection = world.connection(None).await;
    let api = world.github(connection, 200, "example/api").await;
    world.pull(api, 9, "Work", "KEY-1-web", 1).await;

    let answer = world.read(issue).await;

    assert_eq!(names(&answer), ["KEY-1-new", "KEY-1-web", "KEY-1-old"]);
    let pulls: Vec<Value> = answer["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|branch| branch["pull_request"].clone())
        .collect();
    assert_eq!(pulls, [json!(2), json!(5), Value::Null]);
    world.finish().await;
}

/// `push_branch` for a repository whose default branch is not `main`.
fn push_branch_from(world: &World, repository: Uuid, from: &str, branch: &str, age: i64) {
    let folder = world.folder(repository);
    let run = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(&folder)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Jane Doe")
            .env("GIT_AUTHOR_EMAIL", "jane@example.test")
            .env("GIT_COMMITTER_NAME", "Jane Doe")
            .env("GIT_COMMITTER_EMAIL", "jane@example.test")
            .env("GIT_COMMITTER_DATE", commit_date(age))
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let tree = run(&["rev-parse", &format!("{from}^{{tree}}")]);
    let commit = run(&["commit-tree", &tree, "-p", from, "-m", "Work"]);
    run(&["update-ref", &format!("refs/heads/{branch}"), &commit]);
}

#[tokio::test]
async fn reading_needs_the_access_of_the_issue() {
    let mut world = World::new().await;
    let secret = world.project("SEC", true).await;
    let issue = world.issue(&secret).await;
    let (member, token) = world.member("Member").await;
    let (_, outsider) = world.member("Member").await;
    world.join(&secret, member).await;
    let web = world.web().await;
    world.titled(web, 1, "SEC-1", 1).await;

    world.read_as(&outsider, issue, StatusCode::NOT_FOUND).await;
    world
        .correct(
            &outsider,
            Method::PUT,
            issue,
            "github",
            100,
            "pull_request",
            "1",
            StatusCode::NOT_FOUND,
        )
        .await;
    world
        .correct(
            &outsider,
            Method::DELETE,
            issue,
            "github",
            100,
            "pull_request",
            "1",
            StatusCode::NOT_FOUND,
        )
        .await;
    let answer = world.read_as(&token, issue, StatusCode::OK).await;
    assert_eq!(numbers(&answer, "pull_requests"), [1]);

    let open = world.issue(&world.key).await;
    let (_, viewer) = world.member("Viewer").await;
    sqlx::query("UPDATE issues SET security_level = 'members' WHERE id = $1")
        .bind(open)
        .execute(&world.pool)
        .await
        .unwrap();
    world.read_as(&viewer, open, StatusCode::NOT_FOUND).await;
    world.read_as(&token, open, StatusCode::OK).await;
    sqlx::query("UPDATE issues SET security_level = 'admins' WHERE id = $1")
        .bind(open)
        .execute(&world.pool)
        .await
        .unwrap();
    world.read_as(&token, open, StatusCode::NOT_FOUND).await;
    world.read(open).await;

    sqlx::query("UPDATE issues SET archived_at = NOW() WHERE id = $1")
        .bind(issue)
        .execute(&world.pool)
        .await
        .unwrap();
    world.read_as(&token, issue, StatusCode::NOT_FOUND).await;
    world
        .correct(
            &token,
            Method::PUT,
            issue,
            "github",
            100,
            "pull_request",
            "1",
            StatusCode::NOT_FOUND,
        )
        .await;
    world.finish().await;
}

#[tokio::test]
async fn nothing_of_a_private_projects_repository_shows_to_an_outsider() {
    let mut world = World::new().await;
    let issue = world.issue(&world.key).await;
    let secret = world.project("SEC", true).await;
    let hidden = world.repository(&secret, "Hidden", "main").await;
    world.push(hidden, "KEY-1-secret", 1);
    world.push(hidden, "KEY-1-other", 1);
    world
        .local_pull(hidden, 1, "KEY-1 secret", "", "KEY-1-secret", 1)
        .await;
    world
        .local_pull(hidden, 2, "Secret", "about KEY-1", "work", 2)
        .await;
    let closing = world.local_pull(hidden, 3, "Secret", "", "work", 3).await;
    world.closes(closing, issue).await;
    world
        .local_pull(hidden, 4, "KEY-1 removed", "", "work", 4)
        .await;
    world
        .remove(issue, "kanbrix", hidden, "pull_request", "4")
        .await;
    world
        .remove(issue, "kanbrix", hidden, "branch", "KEY-1-other")
        .await;
    let (member, token) = world.member("Member").await;
    world.join(&secret, member).await;
    let (_, admin) = world.member("Admin").await;
    let (_, outsider) = world.member("Member").await;

    let answer = world.read_as(&outsider, issue, StatusCode::OK).await;
    assert_eq!(
        answer,
        json!({"last_heard_at": null, "branches": [], "pull_requests": [],
               "mentioned": [], "removed": [], "unread": []})
    );
    world
        .correct(
            &outsider,
            Method::PUT,
            issue,
            "kanbrix",
            hidden,
            "pull_request",
            "1",
            StatusCode::NOT_FOUND,
        )
        .await;
    world
        .correct(
            &outsider,
            Method::PUT,
            issue,
            "kanbrix",
            hidden,
            "pull_request",
            "4",
            StatusCode::NOT_FOUND,
        )
        .await;
    world
        .correct(
            &outsider,
            Method::DELETE,
            issue,
            "kanbrix",
            hidden,
            "pull_request",
            "4",
            StatusCode::NO_CONTENT,
        )
        .await;

    for token in [&token, &admin, &world.owner.token] {
        let answer = world.read_as(token, issue, StatusCode::OK).await;
        assert_eq!(numbers(&answer, "pull_requests"), [1, 3]);
        assert_eq!(numbers(&answer, "mentioned"), [2]);
        assert_eq!(names(&answer), ["KEY-1-secret"]);
        assert_eq!(
            removed(&answer),
            [("KEY-1-other", Some("Work")), ("4", Some("KEY-1 removed"))]
        );
    }
    world.finish().await;
}

#[tokio::test]
async fn a_repository_that_cannot_be_read_is_left_out() {
    let mut world = World::new().await;
    let issue = world.issue(&world.key).await;
    let missing = world.repository(&world.key, "Missing", "main").await;
    let hanging = world.repository(&world.key, "Hanging", "main").await;
    let code = world.repository(&world.key, "Code", "main").await;
    for repository in [missing, hanging, code] {
        world.push(repository, "KEY-1", 1);
    }
    world.local_pull(missing, 1, "KEY-1", "", "KEY-1", 1).await;
    std::fs::remove_dir_all(world.folder(missing)).unwrap();
    world.hang(hanging);

    let started = Instant::now();
    let answer = world.read(issue).await;

    assert!(
        started.elapsed().as_secs_f64() < 10.0,
        "{:?}",
        started.elapsed()
    );
    assert_eq!(names(&answer), ["KEY-1"]);
    assert_eq!(answer["branches"][0]["repository"], "Code");
    assert_eq!(answer["unread"], json!(["Hanging", "Missing"]));
    // What the database knows of those repositories still shows.
    assert_eq!(numbers(&answer, "pull_requests"), [1]);
    world.finish().await;
}

#[tokio::test]
async fn many_repositories_that_hang_cost_three_seconds_in_total() {
    let mut world = World::new().await;
    let issue = world.issue(&world.key).await;
    for number in 0..25 {
        let repository = world
            .repository(&world.key, &format!("Hanging {number}"), "main")
            .await;
        world.hang(repository);
    }

    let started = Instant::now();
    let answer = world.read(issue).await;

    // Four rounds of eight at two seconds each would take eight seconds.
    assert!(
        started.elapsed().as_secs_f64() < 6.5,
        "{:?}",
        started.elapsed()
    );
    assert_eq!(names(&answer), Vec::<&str>::new());
    world.finish().await;
}

#[tokio::test]
async fn a_key_without_a_date_counts_when_it_never_changed_hands() {
    let world = World::new().await;
    let first = world.issue(&world.key).await;
    let second = world.issue(&world.key).await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-1", 1).await;
    world.titled(web, 2, "KEY-2", 1).await;
    sqlx::query("UPDATE github_named_keys SET written_at = NULL WHERE repository_id = $1")
        .bind(web)
        .execute(&world.pool)
        .await
        .unwrap();
    world.history("KEY-2", None, "assigned", 5).await;

    assert_eq!(numbers(&world.read(first).await, "pull_requests"), [1]);
    assert_eq!(
        numbers(&world.read(second).await, "pull_requests"),
        Vec::<i64>::new()
    );
    world.finish().await;
}

#[tokio::test]
async fn an_edit_between_two_reads_does_not_show_at_the_old_issue() {
    let pool = test_pool().await;
    // The reader's own connections, so that its waiting one can be told from others.
    let name = format!("snapshot-{}", Uuid::new_v4().simple());
    let options: PgConnectOptions = std::env::var("DATABASE_URL").unwrap().parse().unwrap();
    let reading = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options.application_name(&name))
        .await
        .unwrap();
    let world = World::with_app(pool.clone(), test_router(reading)).await;
    let issue = world.issue(&world.key).await;
    world.project("SEC", true).await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-1", 1).await;

    // The reader finds the key and then waits for the pull requests.
    let mut editing = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE github_pull_requests IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *editing)
        .await
        .unwrap();
    let (app, token) = (world.app.clone(), world.owner.token.clone());
    let read = tokio::spawn(async move {
        json_request(
            &app,
            &token,
            Method::GET,
            &format!("/api/v1/issues/{issue}/development"),
            Value::Null,
            StatusCode::OK,
        )
        .await
    });
    let mut waits = false;
    for _ in 0..1000 {
        waits = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
                           WHERE application_name = $1 AND wait_event_type = 'Lock')",
        )
        .bind(&name)
        .fetch_one(&pool)
        .await
        .unwrap();
        if waits {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(waits, "the reader never waited");
    for statement in [
        "UPDATE github_pull_requests SET title = 'SEC-1 secret' WHERE repository_id = $1",
        "UPDATE github_named_keys SET project_key = 'SEC' WHERE repository_id = $1",
    ] {
        sqlx::query(statement)
            .bind(web)
            .execute(&mut *editing)
            .await
            .unwrap();
    }
    editing.commit().await.unwrap();

    let answer = read.await.unwrap();
    assert_eq!(answer["pull_requests"][0]["title"], "KEY-1 Work");
    world.finish().await;
}

/// The git processes that list branches of the workspace's repositories.
fn listings(world: &World) -> usize {
    let folder = repos_root().join(world.owner.workspace_id.to_string());
    let folder = folder.to_string_lossy().into_owned();
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|process| std::fs::read(process.path().join("cmdline")).ok())
        .map(|line| String::from_utf8_lossy(&line).into_owned())
        .filter(|line| line.contains(&folder) && line.contains("for-each-ref"))
        .count()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn no_git_is_left_after_a_time_limit_and_at_most_8_run_at_a_time() {
    let mut world = World::new().await;
    let issue = world.issue(&world.key).await;
    for number in 0..12 {
        let repository = world
            .repository(&world.key, &format!("Hanging {number}"), "main")
            .await;
        world.hang(repository);
    }
    let path = format!("/api/v1/issues/{issue}/development");
    let read = || {
        json_request(
            &world.app,
            &world.owner.token,
            Method::GET,
            &path,
            Value::Null,
            StatusCode::OK,
        )
    };

    // Two requests at once, while the processes are counted.
    let mut most = 0;
    {
        let both = async { tokio::join!(read(), read()) };
        tokio::pin!(both);
        loop {
            tokio::select! {
                _ = &mut both => break,
                _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {
                    most = most.max(listings(&world));
                }
            }
        }
    }

    assert!((1..=8).contains(&most), "{most} at a time");
    // The pipes that make git wait are still there: the processes were ended.
    for _ in 0..1000 {
        if listings(&world) == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(listings(&world), 0);
    world.finish().await;
}

#[tokio::test]
async fn unread_names_only_repositories_the_reader_may_open() {
    let mut world = World::new().await;
    let issue = world.issue(&world.key).await;
    let secret = world.project("SEC", true).await;
    let hidden = world.repository(&secret, "Hidden", "main").await;
    std::fs::remove_dir_all(world.folder(hidden)).unwrap();
    let (_, outsider) = world.member("Member").await;

    let answer = world.read_as(&outsider, issue, StatusCode::OK).await;
    assert_eq!(answer["unread"], json!([]));
    assert_eq!(world.read(issue).await["unread"], json!(["Hidden"]));
    world.finish().await;
}

#[tokio::test]
async fn the_address_of_a_pull_request_follows_a_renamed_repository() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let web = world.web().await;
    world.titled(web, 7, "KEY-1", 1).await;
    sqlx::query(
        "UPDATE github_repositories
         SET full_name = 'example/site', url = 'https://github.com/example/site' WHERE id = $1",
    )
    .bind(web)
    .execute(&world.pool)
    .await
    .unwrap();

    let answer = world.read(issue).await;

    assert_eq!(
        answer["pull_requests"][0]["url"],
        "https://github.com/example/site/pull/7"
    );
    world.finish().await;
}

#[tokio::test]
async fn a_branch_counts_only_a_pull_request_that_covers_it() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let web = world.web().await;
    // The branches have the commit `abc` and are first seen now. Of each pull request:
    // number, branch, state, head repository, head commit and days since it was merged.
    type Case<'a> = (
        i64,
        &'a str,
        &'a str,
        Option<i64>,
        Option<&'a str>,
        Option<i64>,
    );
    let cases: [Case; 9] = [
        (1, "KEY-1-fork", "open", Some(999), Some("abc"), None),
        (
            2,
            "KEY-1-earlier",
            "merged",
            Some(100),
            Some("old"),
            Some(2),
        ),
        (3, "KEY-1-more", "merged", Some(100), Some("old"), Some(-1)),
        (4, "KEY-1-done", "merged", Some(100), Some("abc"), Some(-1)),
        (5, "KEY-1-unknown", "merged", None, None, Some(-1)),
        (6, "KEY-1-open", "open", Some(100), Some("abc"), None),
        (7, "KEY-1-open", "merged", Some(100), Some("old"), Some(-1)),
        // Of a fork that is gone, which can have had a branch of the same name.
        (8, "KEY-1-gone", "closed", None, Some("old"), None),
        (9, "KEY-1-same", "closed", None, Some("abc"), None),
    ];
    for (number, branch, state, repository, head, merged) in cases {
        if number != 7 {
            world.branch(web, branch, Some(number)).await;
            world
                .named(web, "KEY-1", "branch", branch, "branch", 1)
                .await;
        }
        world.pull(web, number, "Work", branch, 10 - number).await;
        sqlx::query(
            "UPDATE github_pull_requests
             SET state = $3, head_repository_id = $4, head_id = $5, merged_at = $6
             WHERE repository_id = $1 AND number = $2",
        )
        .bind(web)
        .bind(number)
        .bind(state)
        .bind(repository)
        .bind(head)
        .bind(merged.map(ago))
        .execute(&world.pool)
        .await
        .unwrap();
    }

    let answer = world.read(issue).await;

    let shown: Vec<(&str, Option<i64>)> = answer["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|branch| {
            (
                branch["name"].as_str().unwrap(),
                branch["pull_request"].as_i64(),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("KEY-1-fork", None),
            ("KEY-1-earlier", None),
            ("KEY-1-more", None),
            ("KEY-1-done", Some(4)),
            ("KEY-1-unknown", Some(5)),
            ("KEY-1-open", Some(6)),
            ("KEY-1-gone", None),
            ("KEY-1-same", Some(9)),
        ]
    );
    world.finish().await;
}

#[tokio::test]
async fn a_kanbrix_branch_with_commits_after_its_merge_has_no_pull_request() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let code = world.repository(&world.key, "Code", "main").await;
    // Both were merged an hour ago; the last commit of one is of now, of the other older.
    for (number, branch, age) in [(3, "KEY-1-more", 0), (4, "KEY-1-done", 1)] {
        world.push(code, branch, age);
        let pull = world.local_pull(code, number, "Work", "", branch, 2).await;
        world.local_merged(pull, "head", "merge", 60).await;
    }
    // An open one covers them, also when a newer one was merged.
    world.push(code, "KEY-1-open", 2);
    world.local_pull(code, 5, "Work", "", "KEY-1-open", 2).await;
    let newer = world.local_pull(code, 6, "Work", "", "KEY-1-open", 1).await;
    world.local_merged(newer, "head", "merge", 60).await;

    let answer = world.read(issue).await;

    let shown = |index: usize| {
        let branch = &answer["branches"][index];
        (branch["name"].clone(), branch["pull_request"].clone())
    };
    assert_eq!(shown(0), (json!("KEY-1-more"), Value::Null));
    assert_eq!(shown(1), (json!("KEY-1-done"), json!(4)));
    assert_eq!(shown(2), (json!("KEY-1-open"), json!(5)));
    world.finish().await;
}

#[tokio::test]
async fn a_tag_does_not_change_the_name_of_a_kanbrix_branch() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let code = world.repository(&world.key, "Code", "main").await;
    for branch in ["KEY-1-code", "heads/KEY-1-code"] {
        world.push(code, branch, 1);
    }
    world.local_pull(code, 3, "Work", "", "KEY-1-code", 2).await;
    for tag in ["KEY-1-code", "main"] {
        let status = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(world.folder(code))
            .args(["update-ref", &format!("refs/tags/{tag}"), "refs/heads/main"])
            .status()
            .unwrap();
        assert!(status.success());
    }

    let answer = world.read(issue).await;

    let mut shown: Vec<_> = answer["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|branch| {
            (
                branch["name"].as_str().unwrap(),
                branch["pull_request"].as_i64(),
            )
        })
        .collect();
    shown.sort_unstable();
    assert_eq!(shown, [("KEY-1-code", Some(3)), ("heads/KEY-1-code", None)]);
    // The one that is removed is the one of that name.
    world
        .remove(issue, "kanbrix", code, "branch", "KEY-1-code")
        .await;
    let answer = world.read(issue).await;
    assert_eq!(removed(&answer), [("KEY-1-code", Some("Work"))]);
    assert_eq!(answer["branches"][0]["name"], "heads/KEY-1-code");
    world.finish().await;
}

#[tokio::test]
async fn a_removed_link_does_not_tell_the_name_of_an_unticked_repository() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-1", 1).await;
    world
        .remove(issue, "github", 100, "pull_request", "1")
        .await;
    assert_eq!(
        world.read(issue).await["removed"][0]["repository"],
        "example/web"
    );

    sqlx::query("UPDATE github_repositories SET enabled = FALSE, full_name = 'example/secret' WHERE id = $1")
        .bind(web)
        .execute(&world.pool)
        .await
        .unwrap();

    assert_eq!(world.read(issue).await["removed"][0]["repository"], "100");
    world.finish().await;
}

#[tokio::test]
async fn the_commits_of_a_merged_pull_request_count_before_the_dates() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let web = world.web().await;
    // The branches have the commit `abc`. Of each merged pull request: number, branch, head
    // commit and the minutes it was merged before the branch was first seen.
    let cases = [
        (1, "KEY-1-same", Some("abc"), 2880),
        (2, "KEY-1-other", Some("old"), -60),
        (3, "KEY-1-clock", None, 5),
        (4, "KEY-1-earlier", None, 15),
    ];
    for (number, branch, head, minutes) in cases {
        world.branch(web, branch, Some(number)).await;
        world
            .named(web, "KEY-1", "branch", branch, "branch", 1)
            .await;
        world.pull(web, number, "Work", branch, 5).await;
        sqlx::query(
            "UPDATE github_pull_requests p
             SET state = 'merged', head_id = $3,
                 merged_at = b.first_seen_at - make_interval(mins => $4)
             FROM github_branches b
             WHERE p.repository_id = $1 AND p.number = $2
               AND b.repository_id = p.repository_id AND b.name = p.source_branch",
        )
        .bind(web)
        .bind(number)
        .bind(head)
        .bind(minutes)
        .execute(&world.pool)
        .await
        .unwrap();
    }

    let answer = world.read(issue).await;

    let shown: Vec<(&str, Option<i64>)> = answer["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|branch| {
            (
                branch["name"].as_str().unwrap(),
                branch["pull_request"].as_i64(),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("KEY-1-same", Some(1)),
            ("KEY-1-other", None),
            ("KEY-1-clock", Some(3)),
            ("KEY-1-earlier", None),
        ]
    );
    world.finish().await;
}

#[tokio::test]
async fn last_heard_is_the_oldest_of_the_connections_that_are_shown() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let other = world.issue(&world.key).await;
    let silent = world.connection(Some(ago(9))).await;
    let old = world.connection(Some(ago(5))).await;
    let new = world.connection(Some(ago(1))).await;
    world.github(silent, 1, "example/silent").await;
    let api = world.github(old, 2, "example/api").await;
    let web = world.github(new, 3, "example/web").await;
    world.titled(web, 1, "KEY-1", 1).await;
    let heard = |answer: &Value| (Utc::now() - time(&answer["last_heard_at"])).num_days();

    assert_eq!(heard(&world.read(issue).await), 1);
    world.pull(api, 2, "Notes", "notes", 1).await;
    world
        .named(api, "KEY-1", "pull_request", 2, "description", 1)
        .await;
    assert_eq!(heard(&world.read(issue).await), 5);
    // Without data of GitHub, the newest of the workspace.
    assert_eq!(heard(&world.read(other).await), 1);
    world.finish().await;
}

#[tokio::test]
async fn a_removed_link_shows_only_as_removed_until_it_is_taken_back() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-1", 1).await;
    world.pull(web, 2, "Notes", "notes", 2).await;
    world
        .named(web, "KEY-1", "pull_request", 2, "description", 2)
        .await;
    world.branch(web, "KEY-1-web", Some(1)).await;
    world
        .named(web, "KEY-1", "branch", "KEY-1-web", "branch", 1)
        .await;
    let code = world.repository(&world.key, "Code", "main").await;
    world.push(code, "KEY-1-code", 1);
    let local = world.local_pull(code, 3, "KEY-1", "", "work", 3).await;
    world.closes(local, issue).await;
    let before = world.read(issue).await;

    let corrections = [
        ("github", "100".to_string(), "pull_request", "1"),
        ("github", "100".to_string(), "pull_request", "2"),
        ("github", "100".to_string(), "branch", "KEY-1-web"),
        ("kanbrix", code.to_string(), "pull_request", "3"),
        ("kanbrix", code.to_string(), "branch", "KEY-1-code"),
    ];
    for (source, repository, kind, item) in &corrections {
        world.remove(issue, source, repository, kind, item).await;
        world.remove(issue, source, repository, kind, item).await;
    }

    let mut answer = world.read(issue).await;
    for list in ["branches", "pull_requests", "mentioned"] {
        assert_eq!(answer[list], json!([]), "{list}");
    }
    assert_eq!(
        removed(&answer),
        [
            ("KEY-1-code", Some("Work")),
            ("3", Some("KEY-1")),
            ("KEY-1-web", Some("Work on KEY-1-web")),
            ("2", Some("Notes")),
            ("1", Some("KEY-1 Work")),
        ]
    );
    assert_eq!(
        answer["removed"][0].take(),
        json!({"source": "kanbrix", "repository": "Code", "repository_ref": code,
               "kind": "branch", "item": "KEY-1-code", "title": "Work"})
    );

    for (source, repository, kind, item) in &corrections {
        for _ in 0..2 {
            world
                .correct(
                    &world.owner.token,
                    Method::DELETE,
                    issue,
                    source,
                    repository,
                    kind,
                    item,
                    StatusCode::NO_CONTENT,
                )
                .await;
        }
    }
    assert_eq!(world.read(issue).await, before);
    world.finish().await;
}

#[tokio::test]
async fn a_removed_link_survives_new_messages_and_connecting_again() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let other = world.issue(&world.key).await;
    let connection = world.connection(None).await;
    let web = world.github(connection, 100, "example/web").await;
    world.titled(web, 1, "KEY-1", 1).await;
    world
        .named(web, "KEY-2", "pull_request", 1, "title", 1)
        .await;
    world
        .remove(issue, "github", 100, "pull_request", "1")
        .await;

    // A new message renews the pull request and its keys.
    sqlx::query("DELETE FROM github_named_keys WHERE repository_id = $1")
        .bind(web)
        .execute(&world.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE github_pull_requests SET title = 'KEY-1 again', updated_at = NOW() WHERE repository_id = $1")
        .bind(web)
        .execute(&world.pool)
        .await
        .unwrap();
    world
        .named(web, "KEY-1", "pull_request", 1, "title", 0)
        .await;
    world
        .named(web, "KEY-2", "pull_request", 1, "title", 1)
        .await;
    let answer = world.read(issue).await;
    assert_eq!(answer["pull_requests"], json!([]));
    assert_eq!(removed(&answer), [("1", Some("KEY-1 again"))]);
    // It is removed from that issue only.
    assert_eq!(numbers(&world.read(other).await, "pull_requests"), [1]);

    sqlx::query("DELETE FROM github_connections WHERE id = $1")
        .bind(connection)
        .execute(&world.pool)
        .await
        .unwrap();
    let answer = world.read(issue).await;
    assert_eq!(
        answer["removed"],
        json!([{"source": "github", "repository": "100", "repository_ref": "100",
                "kind": "pull_request", "item": "1", "title": null}])
    );
    world
        .correct(
            &world.owner.token,
            Method::PUT,
            issue,
            "github",
            100,
            "pull_request",
            "1",
            StatusCode::NO_CONTENT,
        )
        .await;

    world
        .correct(
            &world.owner.token,
            Method::PUT,
            issue,
            "github",
            100,
            "pull_request",
            "2",
            StatusCode::NOT_FOUND,
        )
        .await;

    let web = world.web().await;
    world.titled(web, 1, "KEY-1", 1).await;
    let answer = world.read(issue).await;
    assert_eq!(answer["pull_requests"], json!([]));
    assert_eq!(removed(&answer), [("1", Some("KEY-1 Work"))]);
    world
        .correct(
            &world.owner.token,
            Method::DELETE,
            issue,
            "github",
            100,
            "pull_request",
            "1",
            StatusCode::NO_CONTENT,
        )
        .await;
    assert_eq!(numbers(&world.read(issue).await, "pull_requests"), [1]);
    world.finish().await;
}

#[tokio::test]
async fn corrections_need_the_right_to_edit_issues() {
    let mut world = World::new().await;
    let issue = world.issue(&world.key).await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-1", 1).await;
    let (_, viewer) = world.member("Viewer").await;
    let (_, member) = world.member("Member").await;

    for method in [Method::PUT, Method::DELETE] {
        world
            .correct(
                &viewer,
                method,
                issue,
                "github",
                100,
                "pull_request",
                "1",
                StatusCode::FORBIDDEN,
            )
            .await;
    }
    world
        .correct(
            &member,
            Method::PUT,
            issue,
            "github",
            100,
            "pull_request",
            "1",
            StatusCode::NO_CONTENT,
        )
        .await;
    sqlx::query(
        "INSERT INTO configuration_revisions(workspace_id, revision, configuration)
         VALUES ($1, 1, $2)",
    )
    .bind(world.owner.workspace_id)
    .bind(json!({"restrictions": {"Member": ["edit_issues"]}}))
    .execute(&world.pool)
    .await
    .unwrap();
    for method in [Method::PUT, Method::DELETE] {
        world
            .correct(
                &member,
                method,
                issue,
                "github",
                100,
                "pull_request",
                "1",
                StatusCode::FORBIDDEN,
            )
            .await;
    }
    // Reading stays open, and the correction stays.
    let answer = world.read_as(&viewer, issue, StatusCode::OK).await;
    assert_eq!(removed(&answer), [("1", Some("KEY-1 Work"))]);
    world.finish().await;
}

#[tokio::test]
async fn a_correction_that_makes_no_sense_is_refused() {
    let world = World::new().await;
    let other = World::new().await;
    let issue = world.issue(&world.key).await;
    let code = world.repository(&world.key, "Code", "main").await;
    world.web().await;
    let theirs = other.repository(&other.key, "Theirs", "main").await;
    let connection = other.connection(None).await;
    other.github(connection, 777, "example/theirs").await;
    let token = world.owner.token.clone();
    let long = "x".repeat(256);

    let cases: [(&str, String, &str, &str, StatusCode); 11] = [
        (
            "gitlab",
            "100".into(),
            "branch",
            "a",
            StatusCode::BAD_REQUEST,
        ),
        (
            "github",
            "100".into(),
            "commit",
            "a",
            StatusCode::BAD_REQUEST,
        ),
        (
            "github",
            "100".into(),
            "branch",
            "",
            StatusCode::BAD_REQUEST,
        ),
        (
            "github",
            "100".into(),
            "branch",
            &long,
            StatusCode::BAD_REQUEST,
        ),
        (
            "github",
            "100".into(),
            "branch",
            "a\0b",
            StatusCode::BAD_REQUEST,
        ),
        (
            "github",
            "web".into(),
            "branch",
            "a",
            StatusCode::BAD_REQUEST,
        ),
        (
            "kanbrix",
            "100".into(),
            "branch",
            "a",
            StatusCode::BAD_REQUEST,
        ),
        ("github", "101".into(), "branch", "a", StatusCode::NOT_FOUND),
        ("github", "777".into(), "branch", "a", StatusCode::NOT_FOUND),
        (
            "kanbrix",
            Uuid::new_v4().to_string(),
            "branch",
            "a",
            StatusCode::NOT_FOUND,
        ),
        (
            "kanbrix",
            theirs.to_string(),
            "branch",
            "a",
            StatusCode::NOT_FOUND,
        ),
    ];
    for (source, repository, kind, item, expected) in cases {
        world
            .correct(
                &token,
                Method::PUT,
                issue,
                source,
                repository,
                kind,
                item,
                expected,
            )
            .await;
    }
    let path = format!("/api/v1/issues/{issue}/development/corrections");
    for payload in [
        json!({}),
        json!({"source": "github", "repository_ref": 100, "kind": "branch", "item": "a"}),
    ] {
        world
            .call(&token, Method::PUT, &path, payload, StatusCode::BAD_REQUEST)
            .await;
    }
    let longest = "é".repeat(255);
    let web: Uuid = sqlx::query_scalar(
        "SELECT id FROM github_repositories WHERE workspace_id = $1 AND github_id = 100",
    )
    .bind(world.owner.workspace_id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    world.branch(web, &longest, Some(1)).await;
    world
        .named(web, "KEY-1", "branch", &longest, "branch", 1)
        .await;
    world
        .correct(
            &token,
            Method::PUT,
            issue,
            "github",
            100,
            "branch",
            &longest,
            StatusCode::NO_CONTENT,
        )
        .await;
    world
        .correct(
            &token,
            Method::DELETE,
            issue,
            "kanbrix",
            code,
            "branch",
            "never",
            StatusCode::NO_CONTENT,
        )
        .await;
    assert_eq!(
        world.read(issue).await["removed"].as_array().unwrap().len(),
        1
    );
    world.finish().await;
    other.finish().await;
}

#[tokio::test]
async fn only_what_belongs_to_the_issue_can_be_removed_from_it() {
    let mut world = World::new().await;
    let issue = world.issue(&world.key).await;
    let other = world.issue(&world.key).await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-2", 1).await;
    world.branch(web, "KEY-2-web", Some(1)).await;
    world
        .named(web, "KEY-2", "branch", "KEY-2-web", "branch", 1)
        .await;
    let code = world.repository(&world.key, "Code", "main").await;
    world.push(code, "KEY-2-code", 1);
    world
        .local_pull(code, 3, "KEY-2 secret", "", "work", 1)
        .await;
    let (_, member) = world.member("Member").await;
    let unknown = world
        .correct(
            &member,
            Method::PUT,
            issue,
            "github",
            999,
            "pull_request",
            "1",
            StatusCode::NOT_FOUND,
        )
        .await;

    for (source, repository, kind, item) in [
        ("github", "100".to_string(), "pull_request", "1"),
        ("github", "100".to_string(), "pull_request", "2"),
        ("github", "100".to_string(), "branch", "KEY-2-web"),
        ("kanbrix", code.to_string(), "pull_request", "3"),
        ("kanbrix", code.to_string(), "branch", "KEY-2-code"),
        ("kanbrix", code.to_string(), "branch", "main"),
    ] {
        let answer = world
            .correct(
                &member,
                Method::PUT,
                issue,
                source,
                &repository,
                kind,
                item,
                StatusCode::NOT_FOUND,
            )
            .await;
        assert_eq!(answer, unknown, "{source} {kind} {item}");
    }

    assert_eq!(world.read(issue).await["removed"], json!([]));
    // They can be removed from the issue they belong to.
    world
        .remove(other, "github", 100, "pull_request", "1")
        .await;
    world
        .remove(other, "kanbrix", code, "branch", "KEY-2-code")
        .await;
    world.finish().await;
}

#[tokio::test]
async fn a_removed_item_that_names_the_issue_no_more_has_no_title() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-1", 1).await;
    world.branch(web, "KEY-1-web", Some(1)).await;
    world
        .named(web, "KEY-1", "branch", "KEY-1-web", "branch", 1)
        .await;
    let code = world.repository(&world.key, "Code", "main").await;
    let local = world.local_pull(code, 3, "KEY-1", "", "work", 1).await;
    // Linked by `closes` alone, so no text names the issue.
    let closing = world.local_pull(code, 4, "Secret", "", "work", 2).await;
    world.closes(closing, issue).await;
    world
        .remove(issue, "github", 100, "pull_request", "1")
        .await;
    world
        .remove(issue, "github", 100, "branch", "KEY-1-web")
        .await;
    world
        .remove(issue, "kanbrix", code, "pull_request", "3")
        .await;
    world
        .remove(issue, "kanbrix", code, "pull_request", "4")
        .await;

    // The pull requests are renamed to something else, and the branch is deleted.
    sqlx::query("DELETE FROM github_named_keys WHERE repository_id = $1 AND kind = 'pull_request'")
        .bind(web)
        .execute(&world.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE github_pull_requests SET title = 'Secret' WHERE repository_id = $1")
        .bind(web)
        .execute(&world.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE github_branches SET deleted_at = NOW() WHERE repository_id = $1")
        .bind(web)
        .execute(&world.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE pull_requests SET title = 'Secret' WHERE id = $1")
        .bind(local)
        .execute(&world.pool)
        .await
        .unwrap();

    let answer = world.read(issue).await;
    assert_eq!(
        removed(&answer),
        [("4", None), ("3", None), ("KEY-1-web", None), ("1", None)]
    );
    // Removing again what is already removed stays possible.
    world
        .remove(issue, "github", 100, "pull_request", "1")
        .await;
    world
        .remove(issue, "kanbrix", code, "pull_request", "3")
        .await;
    world.finish().await;
}

/// The log of this thread, for as long as the guard lives.
#[derive(Clone, Default)]
struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl Log {
    fn capture(&self) -> tracing::subscriber::DefaultGuard {
        let log = self.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || log.clone())
            .finish();
        tracing::subscriber::set_default(subscriber)
    }

    fn lines_with(&self, text: &str) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .filter(|line| line.contains(text))
            .map(String::from)
            .collect()
    }
}

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_repository_on_which_git_fails_is_logged_once() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let damaged = world.repository(&world.key, "Damaged", "main").await;
    let code = world.repository(&world.key, "Code", "main").await;
    let empty = json_request(
        &world.app,
        &world.owner.token,
        Method::POST,
        &format!("/api/v1/projects/{}/repositories", world.key.id),
        json!({"name": "Empty", "default_branch": "main"}),
        StatusCode::CREATED,
    )
    .await;
    let empty = id(&empty);
    for repository in [damaged, code] {
        world.push(repository, "KEY-1", 1);
    }
    std::fs::write(world.folder(damaged).join("packed-refs"), "nonsense\n").unwrap();
    let log = Log::default();

    let guard = log.capture();
    let answer = world.read(issue).await;
    // Read again within the hour: still unread, and not logged again.
    let again = world.read(issue).await;
    drop(guard);
    assert_eq!(answer["unread"], json!(["Damaged"]));
    assert_eq!(again["unread"], json!(["Damaged"]));

    assert_eq!(names(&answer), ["KEY-1"]);
    assert_eq!(answer["branches"][0]["repository"], "Code");
    let lines = log.lines_with(&damaged.to_string());
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("git failed"), "{lines:?}");
    // A repository without a branch is nothing to report.
    assert_eq!(log.lines_with(&empty.to_string()), Vec::<String>::new());
    world.finish().await;
}

#[tokio::test]
async fn a_closes_link_decides_who_a_key_added_later_means() {
    let world = World::new().await;
    let first = world.issue(&world.key).await;
    let second = world.issue(&world.key).await;
    let imported = world.issue(&world.key).await;
    world.external(imported, "KEY-5").await;
    let code = world.repository(&world.key, "Code", "main").await;
    world.push(code, "work", 10);
    let pull = world.local_pull(code, 1, "Work", "", "work", 10).await;
    // KEY-5 passes from the first issue to the second, and the title gets it afterwards.
    world.number(second, 5).await;
    world.history("KEY-5", Some(first), "renumbered", 5).await;
    world.history("KEY-5", None, "assigned", 4).await;
    json_request(
        &world.app,
        &world.owner.token,
        Method::PATCH,
        &format!("/api/v1/repositories/{code}/pulls/{pull}"),
        json!({"title": "closes KEY-5"}),
        StatusCode::OK,
    )
    .await;

    assert_eq!(numbers(&world.read(second).await, "pull_requests"), [1]);
    let answer = world.read(first).await;
    assert_eq!(answer["pull_requests"], json!([]));
    assert_eq!(answer["mentioned"], json!([]));
    // A Jira key means its issue whatever the date.
    assert_eq!(numbers(&world.read(imported).await, "pull_requests"), [1]);
    world.finish().await;
}

#[tokio::test]
async fn a_key_that_another_linked_issue_gave_up_before_does_not_count_as_taken() {
    let world = World::new().await;
    let first = world.issue(&world.key).await;
    let second = world.issue(&world.key).await;
    let code = world.repository(&world.key, "Code", "main").await;
    // The first issue gave up KEY-5 and, later, KEY-6. Both passed to the second one.
    world.history("KEY-5", Some(first), "renumbered", 30).await;
    world.history("KEY-6", Some(first), "renumbered", 2).await;
    world.history("KEY-5", None, "assigned", 25).await;
    world.number(second, 5).await;
    // Both pull requests close the first issue and are older than the second change only.
    for (number, title) in [(1, "KEY-5 Work"), (2, "KEY-6 Work")] {
        let pull = world.local_pull(code, number, title, "", "work", 10).await;
        world.closes(pull, first).await;
    }

    // KEY-5 was given up before the pull request: it means who has it now.
    assert_eq!(numbers(&world.read(second).await, "pull_requests"), [1]);
    // KEY-6 was given up afterwards: the link decides.
    let mut listed = numbers(&world.read(first).await, "pull_requests");
    listed.sort();
    assert_eq!(listed, [1, 2]);
    world.finish().await;
}

#[tokio::test]
async fn a_branch_name_that_is_a_pattern_is_not_looked_for() {
    let mut world = World::new().await;
    let issue = world.issue(&world.key).await;
    let code = world.repository(&world.key, "Code", "main").await;
    world.hang(code);
    // As long as git waits, asking it for a branch would not be answered.
    for name in ["KEY-1*", "KEY-1?", "KEY-1[a]", "KEY-1\\a"] {
        let answered = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            world.correct(
                &world.owner.token,
                Method::PUT,
                issue,
                "kanbrix",
                code,
                "branch",
                name,
                StatusCode::NOT_FOUND,
            ),
        )
        .await;
        assert!(answered.is_ok(), "{name}: git was asked");
    }
    world.finish().await;
}

#[tokio::test]
async fn the_default_branch_of_a_github_repository_is_never_listed() {
    let world = World::new().await;
    let issue = world.issue(&world.key).await;
    let web = world.web().await;
    sqlx::query("UPDATE github_repositories SET default_branch = 'KEY-1-main' WHERE id = $1")
        .bind(web)
        .execute(&world.pool)
        .await
        .unwrap();
    world.branch(web, "KEY-1-main", Some(1)).await;
    world
        .named(web, "KEY-1", "branch", "KEY-1-main", "branch", 1)
        .await;

    assert_eq!(world.read(issue).await["branches"], json!([]));
    world
        .correct(
            &world.owner.token,
            Method::PUT,
            issue,
            "github",
            100,
            "branch",
            "KEY-1-main",
            StatusCode::NOT_FOUND,
        )
        .await;
    world.finish().await;
}

#[tokio::test]
async fn a_correction_reads_only_the_repository_it_names() {
    let mut world = World::new().await;
    let issue = world.issue(&world.key).await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-1", 1).await;
    let code = world.repository(&world.key, "Code", "main").await;
    world.push(code, "KEY-1-code", 1);
    world.local_pull(code, 2, "KEY-1", "", "work", 1).await;
    let other = world.repository(&world.key, "Other", "main").await;
    world.hang(other);
    let log = Log::default();

    let guard = log.capture();
    world
        .remove(issue, "github", 100, "pull_request", "1")
        .await;
    world
        .remove(issue, "kanbrix", code, "pull_request", "2")
        .await;
    world
        .remove(issue, "kanbrix", code, "branch", "KEY-1-code")
        .await;
    drop(guard);

    assert_eq!(log.lines_with(&other.to_string()), Vec::<String>::new());
    world.finish().await;
}

#[tokio::test]
async fn a_branch_of_a_slow_repository_can_be_removed() {
    let mut world = World::new().await;
    let issue = world.issue(&world.key).await;
    let code = world.repository(&world.key, "Code", "main").await;
    world.push(code, "KEY-1-code", 1);
    world.hang(code);
    // The repository answers, but only after the time that reading gives it.
    let slow = std::mem::take(&mut world.hanging);
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(2500));
        drop(slow);
    });

    world
        .remove(issue, "kanbrix", code, "branch", "KEY-1-code")
        .await;

    release.join().unwrap();
    world.finish().await;
}

/// The numbers of the pull requests that are loaded for the key, with their bodies.
async fn loaded(world: &World, repository: Uuid, project_key: &str) -> Vec<(i32, String)> {
    let key = IssueKey {
        project_key: project_key.to_string(),
        number: 1,
    };
    let mut loaded: Vec<(i32, String)> =
        local::candidates(&world.pool, &[repository], Uuid::nil(), &[key])
            .await
            .unwrap()
            .into_iter()
            .map(|candidate| (candidate.number, candidate.body))
            .collect();
    loaded.sort();
    loaded
}

#[tokio::test]
async fn only_pull_requests_that_hold_the_key_are_loaded() {
    let world = World::new().await;
    let code = world.repository(&world.key, "Code", "main").await;
    for (number, title, body, branch) in [
        (1, "KEY-10", "KEY-12 and KEY-21", "work"),
        (2, "KEY-7 of 2026-12-01", "", "work"),
        (3, "key-001", "", "work"),
        (4, "Work", "See KEY-1.", "work"),
        (5, "KEY-1", "Long text about KEY-10", "work"),
        (6, "XKEY-1", "", "work"),
        (7, "Work", "", "feature/key-1"),
        (8, "K.Y-1", "", "work"),
        (9, "KaY-1", "", "work"),
        (10, "äb-1", "", "work"),
    ] {
        world.local_pull(code, number, title, body, branch, 1).await;
    }

    let text = |body: &str| body.to_string();
    assert_eq!(
        loaded(&world, code, "KEY").await,
        [
            (3, text("")),
            (4, text("See KEY-1.")),
            (5, text("")),
            (7, text(""))
        ]
    );
    assert_eq!(loaded(&world, code, "K.Y").await, [(8, text(""))]);
    assert_eq!(loaded(&world, code, "ÄB").await, [(10, text(""))]);
    world.finish().await;
}

/// Opens the live socket of an issue and returns the connection and the answer's head.
async fn upgrade(
    address: std::net::SocketAddr,
    issue: Uuid,
    token: &str,
    origin: &str,
) -> (TcpStream, String) {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "GET /api/v1/issues/{issue}/development/live HTTP/1.1\r\nHost: {address}\r\n\
         Authorization: Bearer {token}\r\nOrigin: {origin}\r\nConnection: Upgrade\r\n\
         Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.unwrap());
    }
    (stream, String::from_utf8(head).unwrap())
}

async fn expect_refresh(stream: &mut TcpStream) {
    let mut frame = [0; 9];
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        stream.read_exact(&mut frame),
    )
    .await
    .expect("no refresh arrived")
    .unwrap();
    assert_eq!(&frame, b"\x81\x07refresh");
}

#[tokio::test]
async fn a_correction_refreshes_every_issue_the_keys_can_mean() {
    let pool = test_pool().await;
    let state = AppState::new(pool.clone(), test_config());
    let mut events = state.events.subscribe();
    let listening = tokio::spawn(live::listen(pool.clone(), state.events.clone()));
    // The listener says so when it has started to listen.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !matches!(events.recv().await, Ok(live::LiveEvent::RefreshAll)) {}
    })
    .await
    .expect("the listener did not start");
    let mut world = World::with_app(pool.clone(), create_router(state.clone())).await;
    let issue = world.issue(&world.key).await;
    // Another issue was imported under the same key.
    let ops = world.project("OPS", false).await;
    let twin = world.issue(&ops).await;
    world.external(twin, "KEY-1").await;
    let unrelated = world.issue(&world.key).await;
    let web = world.web().await;
    world.titled(web, 1, "KEY-1", 1).await;
    let secret = world.project("SEC", true).await;
    let private = world.issue(&secret).await;
    let (_, outsider) = world.member("Member").await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = world.app.clone();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
    });
    let token = world.owner.token.clone();
    let (_, head) = upgrade(address, issue, &token, "http://elsewhere.example").await;
    assert!(head.starts_with("HTTP/1.1 403"), "{head}");
    let (_, head) = upgrade(address, private, &outsider, "http://localhost").await;
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    let (mut stream, head) = upgrade(address, issue, &token, "http://localhost").await;
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    expect_refresh(&mut stream).await;

    let mut notifications = PgListener::connect_with(&pool).await.unwrap();
    notifications.listen("kanbrix_development").await.unwrap();
    world
        .remove(issue, "github", 100, "pull_request", "1")
        .await;

    let mut told = std::collections::HashSet::new();
    while !(told.contains(&issue) && told.contains(&twin)) {
        let message = tokio::time::timeout(std::time::Duration::from_secs(5), notifications.recv())
            .await
            .expect("no notification arrived")
            .unwrap();
        let id: Uuid = message.payload().parse().unwrap();
        assert_ne!(id, unrelated);
        told.insert(id);
    }
    expect_refresh(&mut stream).await;

    server.abort();
    listening.abort();
    world.finish().await;
}
