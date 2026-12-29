//! How pull requests of Kanbrix's own repositories link to issues and close them.

use super::support::{cleanup, fixture, json_request, test_pool, test_router, Fixture};
use axum::{
    http::{Method, StatusCode},
    Router,
};
use kanbrix_api::domain::git::engine::{repo_disk_path, repos_root};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{path::Path, process::Command};
use uuid::Uuid;

/// A project `KEY` with a repository and `Todo` issues `KEY-1` onwards.
struct Forge {
    pool: PgPool,
    app: Router,
    owner: Fixture,
    repository: Uuid,
    issues: Vec<Uuid>,
}

impl Forge {
    async fn new(issues: usize) -> Self {
        let pool = test_pool().await;
        let owner = fixture(&pool, "Owner").await;
        let app = test_router(pool.clone());
        let (project, todo) = create_project(&app, &pool, &owner, "KEY").await;
        let mut created = Vec::new();
        for _ in 0..issues {
            created.push(create_issue(&app, &owner, project, todo).await);
        }
        let repository = json_request(
            &app,
            &owner.token,
            Method::POST,
            &format!("/api/v1/projects/{project}/repositories"),
            json!({"name": "Code", "default_branch": "main", "init_readme": true}),
            StatusCode::CREATED,
        )
        .await;
        let repository = repository["id"].as_str().unwrap().parse().unwrap();
        Self {
            pool,
            app,
            owner,
            repository,
            issues: created,
        }
    }

    /// Makes `branch` from `main`, one commit ahead with a file of its own.
    fn push_branch(&self, branch: &str) {
        let repo = repo_disk_path(self.owner.workspace_id, self.repository);
        let blob = git(&repo, &["hash-object", "-w", "--stdin"], branch);
        let tree = git(
            &repo,
            &["mktree"],
            &format!("100644 blob {blob}\t{}.txt\n", Uuid::new_v4()),
        );
        let commit = git(&repo, &["commit-tree", &tree, "-p", "main"], "Work\n");
        git(
            &repo,
            &["update-ref", &format!("refs/heads/{branch}"), &commit],
            "",
        );
    }

    /// Pushes `branch` and opens a pull request from it into `main`.
    async fn open(&self, branch: &str, title: &str, body: &str) -> Uuid {
        self.push_branch(branch);
        let created = self
            .request(
                Method::POST,
                "",
                json!({"title": title, "body": body,
                       "source_branch": branch, "target_branch": "main"}),
                StatusCode::CREATED,
            )
            .await;
        created["id"].as_str().unwrap().parse().unwrap()
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        payload: Value,
        expected: StatusCode,
    ) -> Value {
        json_request(
            &self.app,
            &self.owner.token,
            method,
            &format!("/api/v1/repositories/{}/pulls{path}", self.repository),
            payload,
            expected,
        )
        .await
    }

    async fn merge(&self, pull_request: Uuid) {
        let merged = self
            .request(
                Method::POST,
                &format!("/{pull_request}/merge"),
                json!({}),
                StatusCode::OK,
            )
            .await;
        assert_eq!(merged["state"], json!("merged"));
    }

    /// The issue numbers the pull request is linked to, each with `auto_close`.
    async fn links(&self, pull_request: Uuid) -> Vec<(i32, bool)> {
        sqlx::query_as(
            "SELECT i.issue_number, pri.auto_close
             FROM pull_request_issues pri JOIN issues i ON i.id = pri.issue_id
             WHERE pri.pull_request_id = $1
             ORDER BY i.issue_number",
        )
        .bind(pull_request)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    /// The status category of every issue, in the order of `issues`.
    async fn categories(&self) -> Vec<String> {
        let mut categories = Vec::new();
        for issue in &self.issues {
            categories.push(
                sqlx::query_scalar(
                    "SELECT s.category FROM issues i
                     JOIN issue_statuses s ON s.id = i.status_id
                     WHERE i.id = $1",
                )
                .bind(issue)
                .fetch_one(&self.pool)
                .await
                .unwrap(),
            );
        }
        categories
    }

    async fn finish(self) {
        let _ = std::fs::remove_dir_all(repos_root().join(self.owner.workspace_id.to_string()));
        cleanup(&self.pool, &[self.owner]).await;
    }
}

/// A project of the fixture's workspace and its `Todo` status.
async fn create_project(app: &Router, pool: &PgPool, owner: &Fixture, key: &str) -> (Uuid, Uuid) {
    let project = json_request(
        app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/projects", owner.workspace_id),
        json!({"name": key, "project_key": key}),
        StatusCode::CREATED,
    )
    .await;
    let project: Uuid = project["id"].as_str().unwrap().parse().unwrap();
    let todo = sqlx::query_scalar(
        "SELECT id FROM issue_statuses WHERE project_id = $1 AND category = 'Todo'",
    )
    .bind(project)
    .fetch_one(pool)
    .await
    .unwrap();
    (project, todo)
}

async fn create_issue(app: &Router, owner: &Fixture, project: Uuid, status: Uuid) -> Uuid {
    let issue = json_request(
        app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/projects/{project}/issues"),
        json!({"title": "Work", "status_id": status}),
        StatusCode::CREATED,
    )
    .await;
    issue["id"].as_str().unwrap().parse().unwrap()
}

/// Runs git on the bare repository and returns its trimmed output.
fn git(repo: &Path, args: &[&str], input: &str) -> String {
    use std::io::Write;

    let mut child = Command::new("git")
        .arg("--git-dir")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Jane Doe")
        .env("GIT_AUTHOR_EMAIL", "jane@example.test")
        .env("GIT_COMMITTER_NAME", "Jane Doe")
        .env("GIT_COMMITTER_EMAIL", "jane@example.test")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

#[tokio::test]
async fn closes_in_title_or_description_links_with_auto_close() {
    let forge = Forge::new(4).await;

    let pull_request = forge
        .open("work", "Closes KEY-1", "Fixes KEY-2, resolves key-3.")
        .await;

    assert_eq!(
        forge.links(pull_request).await,
        [(1, true), (2, true), (3, true)]
    );
    assert_eq!(forge.categories().await, ["Todo"; 4]);
    forge.finish().await;
}

#[tokio::test]
async fn a_plain_key_in_title_or_branch_links_nothing() {
    let forge = Forge::new(2).await;

    let pull_request = forge
        .open("feature/KEY-2-login", "KEY-1 Add login", "Part of KEY-2")
        .await;

    assert_eq!(forge.links(pull_request).await, []);
    forge.finish().await;
}

#[tokio::test]
async fn merging_moves_the_closed_issue_to_done_and_no_other() {
    let forge = Forge::new(4).await;
    let pull_request = forge
        .open(
            "feature/KEY-3-login",
            "KEY-2 Add login",
            "Closes KEY-1, part of KEY-4",
        )
        .await;
    assert_eq!(forge.links(pull_request).await, [(1, true)]);
    // A link that does not close its issue.
    sqlx::query(
        "INSERT INTO pull_request_issues (pull_request_id, issue_id, auto_close)
         VALUES ($1, $2, FALSE)",
    )
    .bind(pull_request)
    .bind(forge.issues[3])
    .execute(&forge.pool)
    .await
    .unwrap();

    forge.merge(pull_request).await;

    assert_eq!(forge.categories().await, ["Done", "Todo", "Todo", "Todo"]);
    forge.finish().await;
}

#[tokio::test]
async fn merging_a_pull_request_without_closes_moves_nothing() {
    let forge = Forge::new(2).await;
    let pull_request = forge
        .open("feature/KEY-2-login", "KEY-1 Add login", "Part of KEY-2")
        .await;

    forge.merge(pull_request).await;

    assert_eq!(forge.categories().await, ["Todo", "Todo"]);
    forge.finish().await;
}

#[tokio::test]
async fn adding_closes_in_an_edit_links_and_merging_then_closes() {
    let forge = Forge::new(2).await;
    let pull_request = forge.open("work", "Add login", "").await;
    assert_eq!(forge.links(pull_request).await, []);

    forge
        .request(
            Method::PATCH,
            &format!("/{pull_request}"),
            json!({"body": "Closes KEY-1, part of KEY-2"}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(forge.links(pull_request).await, [(1, true)]);
    forge.merge(pull_request).await;

    assert_eq!(forge.categories().await, ["Done", "Todo"]);
    forge.finish().await;
}

#[tokio::test]
async fn removing_closes_in_an_edit_keeps_the_link_and_merging_still_closes() {
    let forge = Forge::new(1).await;
    let pull_request = forge.open("work", "Add login", "Closes KEY-1").await;

    let edited = forge
        .request(
            Method::PATCH,
            &format!("/{pull_request}"),
            json!({"body": "Add login"}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(edited["body"], json!("Add login"));
    assert_eq!(forge.links(pull_request).await, [(1, true)]);
    forge.merge(pull_request).await;

    assert_eq!(forge.categories().await, ["Done"]);
    forge.finish().await;
}

#[tokio::test]
async fn closes_with_the_key_of_another_project_links_nothing() {
    let mut forge = Forge::new(1).await;
    let (other, todo) = create_project(&forge.app, &forge.pool, &forge.owner, "OTHER").await;
    let issue = create_issue(&forge.app, &forge.owner, other, todo).await;
    forge.issues.push(issue);

    let pull_request = forge.open("work", "Closes OTHER-1", "").await;
    assert_eq!(forge.links(pull_request).await, []);
    forge.merge(pull_request).await;

    assert_eq!(forge.categories().await, ["Todo", "Todo"]);
    forge.finish().await;
}

#[tokio::test]
async fn closing_without_merging_moves_nothing() {
    let forge = Forge::new(1).await;
    let pull_request = forge.open("work", "Closes KEY-1", "").await;

    let closed = forge
        .request(
            Method::PATCH,
            &format!("/{pull_request}"),
            json!({"state": "closed"}),
            StatusCode::OK,
        )
        .await;

    assert_eq!(closed["state"], json!("closed"));
    assert_eq!(forge.links(pull_request).await, [(1, true)]);
    assert_eq!(forge.categories().await, ["Todo"]);
    forge.finish().await;
}
