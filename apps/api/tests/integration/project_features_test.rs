use super::support::{cleanup, fixture, json_request, test_pool, test_router, ScratchStorage};
use axum::http::{Method, StatusCode};
use serde_json::{json, Value};
use uuid::Uuid;

async fn project_id_for_issue(pool: &sqlx::PgPool, issue_id: Uuid) -> Uuid {
    sqlx::query_scalar::<_, Uuid>("SELECT project_id FROM issues WHERE id = $1")
        .bind(issue_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn project_detail_and_extended_endpoints_return_ok() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let project_id = project_id_for_issue(&pool, owner.issue_id).await;
    let app = test_router(pool.clone());

    // Guards against SQLx runtime column-type mismatches (e.g. workflow_revision BIGINT -> i64).
    let project = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/projects/{project_id}"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(project["id"], json!(project_id));
    assert!(project["statuses"].is_array());

    let sla_policies = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/projects/{project_id}/sla"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(sla_policies.is_array());

    let sla_summary = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/projects/{project_id}/sla/summary"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(sla_summary["items"].is_array());

    let recurring = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/projects/{project_id}/recurring"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(recurring.is_array());

    let inbound = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/projects/{project_id}/inbound-email"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(inbound["inbound_email_enabled"], json!(false));

    let members = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/projects/{project_id}/members"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(members.is_array());

    let status = json_request(
        &app,
        &owner.token,
        Method::GET,
        "/api/v1/system/status",
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(status["database"]["status"], json!("connected"));

    // Phase 1 Forge+ checks: Milestones & Organization Teams
    let milestone = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/projects/{project_id}/milestones"),
        json!({ "title": "Q1 Delivery", "description": "Core milestones" }),
        StatusCode::CREATED,
    )
    .await;
    let milestone_id = milestone["id"].as_str().unwrap();
    assert_eq!(milestone["state"], json!("open"));

    let closed_milestone = json_request(
        &app,
        &owner.token,
        Method::PATCH,
        &format!("/api/v1/projects/{project_id}/milestones/{milestone_id}"),
        json!({ "state": "closed" }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(closed_milestone["state"], json!("closed"));

    let milestones = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/projects/{project_id}/milestones"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(milestones.as_array().unwrap().len(), 1);

    let team = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/teams", owner.workspace_id),
        json!({ "name": "Platform Core", "permission": "admin" }),
        StatusCode::CREATED,
    )
    .await;
    let team_id = team["id"].as_str().unwrap();
    assert_eq!(team["slug"], json!("platform-core"));

    json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!(
            "/api/v1/workspaces/{}/teams/{team_id}/members",
            owner.workspace_id
        ),
        json!({ "user_id": owner.user_id }),
        StatusCode::CREATED,
    )
    .await;

    let team_members = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!(
            "/api/v1/workspaces/{}/teams/{team_id}/members",
            owner.workspace_id
        ),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(team_members.as_array().unwrap().len(), 1);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn git_hosting_repositories_ssh_keys_and_branch_protection() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let project_id = project_id_for_issue(&pool, owner.issue_id).await;
    let app = test_router(pool.clone());

    // Create a bare Git repository initialized with README.md.
    let repo = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/projects/{project_id}/repositories"),
        json!({
            "name": "Core Service",
            "description": "Primary backend repository",
            "default_branch": "main",
            "visibility": "workspace",
            "init_readme": true
        }),
        StatusCode::CREATED,
    )
    .await;
    let repo_id = repo["id"].as_str().unwrap();
    assert_eq!(repo["slug"], json!("core-service"));
    assert!(repo["clone_path"]
        .as_str()
        .unwrap()
        .ends_with("/core-service.git"));

    let branches = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/repositories/{repo_id}/branches"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(branches.as_array().unwrap().len(), 1);
    assert_eq!(branches[0]["name"], json!("main"));

    let tree = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/repositories/{repo_id}/tree?ref=main"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(tree[0]["name"], json!("README.md"));

    let blob = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/repositories/{repo_id}/blob?ref=main&path=README.md"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(blob["content"].as_str().unwrap().contains("# Core Service"));

    let commits = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/repositories/{repo_id}/commits?ref=main"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(commits[0]["subject"], json!("Initial commit"));

    let rule = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/repositories/{repo_id}/branch-protection"),
        json!({
            "branch_pattern": "main",
            "require_pr": true,
            "required_approvals": 2,
            "block_force_push": true,
            "block_deletion": true
        }),
        StatusCode::OK,
    )
    .await;
    let rule_id = rule["id"].as_str().unwrap();
    assert_eq!(rule["required_approvals"], json!(2));

    json_request(
        &app,
        &owner.token,
        Method::DELETE,
        &format!("/api/v1/repositories/{repo_id}/branch-protection/{rule_id}"),
        Value::Null,
        StatusCode::NO_CONTENT,
    )
    .await;

    let ssh_key = json_request(
        &app,
        &owner.token,
        Method::POST,
        "/api/v1/auth/ssh-keys",
        json!({
            "title": "CI Test ED25519",
            "public_key": "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl ci@kanbrix"
        }),
        StatusCode::CREATED,
    )
    .await;
    let key_id = ssh_key["id"].as_str().unwrap();
    assert!(ssh_key["fingerprint"]
        .as_str()
        .unwrap()
        .starts_with("SHA256:"));

    json_request(
        &app,
        &owner.token,
        Method::DELETE,
        &format!("/api/v1/auth/ssh-keys/{key_id}"),
        Value::Null,
        StatusCode::NO_CONTENT,
    )
    .await;

    json_request(
        &app,
        &owner.token,
        Method::DELETE,
        &format!("/api/v1/repositories/{repo_id}"),
        Value::Null,
        StatusCode::NO_CONTENT,
    )
    .await;

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn forge_plus_phases_3_to_6_prs_actions_packages_and_federation() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let project_id = project_id_for_issue(&pool, owner.issue_id).await;
    let app = test_router(pool.clone());

    let repo = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/projects/{project_id}/repositories"),
        json!({
            "name": "Forge Suite",
            "default_branch": "main",
            "visibility": "public",
            "init_readme": true
        }),
        StatusCode::CREATED,
    )
    .await;
    let repo_id = repo["id"].as_str().unwrap();
    let workspace_slug = repo["workspace_slug"].as_str().unwrap();
    let repo_slug = repo["slug"].as_str().unwrap();

    // Phase 3: Pull Requests, Reviews, Line Comments & AI Bot Review
    let pr = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/repositories/{repo_id}/pulls"),
        json!({
            "title": "Add release automation",
            "body": "Automated pipeline setup",
            "source_branch": "feature/ci",
            "target_branch": "main"
        }),
        StatusCode::CREATED,
    )
    .await;
    let pr_id = pr["id"].as_str().unwrap();
    assert_eq!(pr["number"], json!(1));

    let review = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/repositories/{repo_id}/pulls/{pr_id}/reviews"),
        json!({ "state": "approved", "body": "LGTM" }),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(review["state"], json!("approved"));

    let comment = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/repositories/{repo_id}/pulls/{pr_id}/comments"),
        json!({ "path": "README.md", "line": 1, "body": "Looks clear" }),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(comment["line"], json!(1));

    let ai_review = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/repositories/{repo_id}/pulls/{pr_id}/ai-review"),
        Value::Null,
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(ai_review["reviewer_label"], json!("Kanbrix AI Bot"));

    // Phase 4: Kanbrix Actions (Runners, Dispatch, AI Triage, Secrets)
    let runner_res = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/runners", owner.workspace_id),
        json!({ "name": "ci-runner-1", "labels": ["linux", "docker"] }),
        StatusCode::CREATED,
    )
    .await;
    assert!(runner_res["token"]
        .as_str()
        .unwrap()
        .starts_with("kbx_run_"));

    let run_res = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/repositories/{repo_id}/runs"),
        json!({ "workflow_name": "Build & Test", "git_ref": "main" }),
        StatusCode::CREATED,
    )
    .await;
    let run_id = run_res["run"]["id"].as_str().unwrap();
    assert_eq!(run_res["jobs"].as_array().unwrap().len(), 1);

    let triage = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/repositories/{repo_id}/runs/{run_id}/ai-triage"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(triage["suggestions"].is_array());

    let secret = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/repositories/{repo_id}/secrets"),
        json!({ "name": "DEPLOY_KEY", "value": "super-secret" }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(secret["name"], json!("DEPLOY_KEY"));

    // Phase 5: Package & OCI Container Registry
    let oci_ping = json_request(
        &app,
        &owner.token,
        Method::GET,
        "/v2/",
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(oci_ping.is_object());

    let packages = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/workspaces/{}/packages", owner.workspace_id),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(packages.is_array());

    // Phase 6: ForgeFed / ActivityPub & SCIM 2.0
    let actor = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/ap/repos/{workspace_slug}/{repo_slug}"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(actor["type"], json!("Repository"));

    let scim = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/scim-tokens", owner.workspace_id),
        json!({ "name": "Okta SCIM" }),
        StatusCode::CREATED,
    )
    .await;
    assert!(scim["token"].as_str().unwrap().starts_with("kbx_scim_"));

    json_request(
        &app,
        &owner.token,
        Method::DELETE,
        &format!("/api/v1/repositories/{repo_id}"),
        Value::Null,
        StatusCode::NO_CONTENT,
    )
    .await;

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn seed_demo_populates_full_kanbrix_and_forge_plus_showcase() {
    // The demo stores files. The place of the storage is one setting of the whole process, so
    // without a scratch directory of its own this test wrote them into the directory of whatever
    // test held it at that moment, and a test that counts the files in its own saw them.
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());

    let seeded = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/sync/seed-demo", owner.workspace_id),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    let project_id = seeded["project_id"].as_str().unwrap();
    assert_eq!(seeded["imported_count"], json!(10));

    let docs = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/projects/{project_id}/docs"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(docs.as_array().unwrap().len() >= 3);

    let milestones = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/projects/{project_id}/milestones"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(milestones.as_array().unwrap().len(), 2);

    let repos = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/projects/{project_id}/repositories"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(repos.as_array().unwrap().len(), 1);
    let repo_id = repos[0]["id"].as_str().unwrap();

    let branches = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/repositories/{repo_id}/branches"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(branches.as_array().unwrap().len(), 2);

    let pulls = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/repositories/{repo_id}/pulls"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(pulls.as_array().unwrap().len(), 1);

    let runs = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/repositories/{repo_id}/runs"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(runs.as_array().unwrap().len(), 2);

    let packages = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/workspaces/{}/packages", owner.workspace_id),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(packages.as_array().unwrap().len() >= 3);

    json_request(
        &app,
        &owner.token,
        Method::DELETE,
        &format!("/api/v1/repositories/{repo_id}"),
        Value::Null,
        StatusCode::NO_CONTENT,
    )
    .await;

    cleanup(&pool, &[owner]).await;
}
