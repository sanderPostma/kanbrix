use super::support::{
    add_session, cleanup, fixture, test_pool, test_router, test_router_with_backup_admin,
    ScratchStorage,
};
use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use serde_json::json;
use tower::ServiceExt;
use uuid::Uuid;

fn bearer_request(uri: String, token: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

fn cookie_request(uri: String, token: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .header("cookie", format!("kanbrix_session={token}"))
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn instance_backups_require_explicit_instance_authorization() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let operator = fixture(&pool, "Viewer").await;
    let app = test_router_with_backup_admin(pool.clone(), Some(operator.user_id));
    for (method, path, body) in [
        (Method::GET, "/settings".to_owned(), ""),
        (
            Method::PUT,
            "/settings".to_owned(),
            r#"{"enabled":false,"interval_hours":24,"retention_count":7}"#,
        ),
        (Method::GET, String::new(), ""),
        (Method::POST, String::new(), ""),
        (Method::GET, format!("/{}/download", Uuid::nil()), ""),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(format!("/api/v1/system/backups{path}"))
                    .header(header::AUTHORIZATION, format!("Bearer {}", owner.token))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let request = || bearer_request("/api/v1/system/backups/settings".into(), &operator.token);
    assert_eq!(
        app.oneshot(request()).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        test_router(pool.clone())
            .oneshot(request())
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    cleanup(&pool, &[owner, operator]).await;
}

#[tokio::test]
async fn viewer_comment_creation_is_forbidden_at_the_endpoint() {
    let pool = test_pool().await;
    let viewer = fixture(&pool, "Viewer").await;
    let app = test_router(pool.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/issues/{}/comments", viewer.issue_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", viewer.token))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"body":"Viewer must not comment"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let comments: i64 = sqlx::query_scalar("SELECT count(*) FROM comments WHERE issue_id=$1")
        .bind(viewer.issue_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(comments, 0);
    cleanup(&pool, &[viewer]).await;
}

#[tokio::test]
async fn logout_revokes_cookie_and_case_insensitive_bearer_sessions() {
    let pool = test_pool().await;
    let account = fixture(&pool, "Member").await;
    let second_token = format!("second-endpoint-test-{}", account.user_id);
    add_session(&pool, account.user_id, &second_token).await;
    let app = test_router(pool.clone());

    for (token, is_cookie) in [
        (account.token.as_str(), true),
        (second_token.as_str(), false),
    ] {
        let auth_request = if is_cookie {
            cookie_request("/api/v1/auth/me".into(), token)
        } else {
            bearer_request("/api/v1/auth/me".into(), token)
        };
        assert_eq!(
            app.clone().oneshot(auth_request).await.unwrap().status(),
            StatusCode::OK
        );
        let logout = if is_cookie {
            cookie_request("/api/v1/auth/logout".into(), token)
        } else {
            let mut request = bearer_request("/api/v1/auth/logout".into(), token);
            request.headers_mut().insert(
                header::AUTHORIZATION,
                format!("bEaReR {token}").parse().unwrap(),
            );
            request
        };
        let mut logout = logout;
        *logout.method_mut() = Method::POST;
        assert_eq!(
            app.clone().oneshot(logout).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            app.clone()
                .oneshot(if is_cookie {
                    cookie_request("/api/v1/auth/me".into(), token)
                } else {
                    bearer_request("/api/v1/auth/me".into(), token)
                })
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    cleanup(&pool, &[account]).await;
}

#[tokio::test]
async fn logout_revokes_both_sessions_when_both_are_presented() {
    let pool = test_pool().await;
    let account = fixture(&pool, "Member").await;
    let bearer = format!("second-endpoint-test-{}", account.user_id);
    add_session(&pool, account.user_id, &bearer).await;
    let app = test_router(pool.clone());
    let logout = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/logout")
        .header("cookie", format!("kanbrix_session={}", account.token))
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(logout).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    for request in [
        cookie_request("/api/v1/auth/me".into(), &account.token),
        bearer_request("/api/v1/auth/me".into(), &bearer),
    ] {
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
    cleanup(&pool, &[account]).await;
}

#[tokio::test]
async fn attachments_allow_members_and_hide_issues_from_other_workspaces() {
    let pool = test_pool().await;
    let member = fixture(&pool, "Member").await;
    let outsider = fixture(&pool, "Member").await;
    let app = test_router(pool.clone());
    let member_response = app
        .clone()
        .oneshot(bearer_request(
            format!("/api/v1/issues/{}/attachments", member.issue_id),
            &member.token,
        ))
        .await
        .unwrap();
    assert_eq!(member_response.status(), StatusCode::OK);
    let outsider_response = app
        .oneshot(bearer_request(
            format!("/api/v1/issues/{}/attachments", member.issue_id),
            &outsider.token,
        ))
        .await
        .unwrap();
    assert_eq!(outsider_response.status(), StatusCode::NOT_FOUND);
    cleanup(&pool, &[member, outsider]).await;
}

fn attachment_upload_request(
    issue_id: Uuid,
    token: &str,
    boundary: &str,
    filename: &str,
    field_name: &str,
    data: &[u8],
) -> Request<Body> {
    attachment_upload_request_with_type(
        issue_id,
        token,
        boundary,
        filename,
        field_name,
        "text/plain",
        data,
    )
}

fn attachment_upload_request_with_type(
    issue_id: Uuid,
    token: &str,
    boundary: &str,
    filename: &str,
    field_name: &str,
    content_type: &str,
    data: &[u8],
) -> Request<Body> {
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"{field_name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/issues/{issue_id}/attachments"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn attachment_upload_download_and_validation_are_enforced() {
    let _storage = ScratchStorage::new().await;

    let pool = test_pool().await;
    let member = fixture(&pool, "Member").await;
    let viewer = fixture(&pool, "Viewer").await;
    let outsider = fixture(&pool, "Member").await;
    let app = test_router(pool.clone());
    let boundary = "attachment-test-boundary";
    let response = app
        .clone()
        .oneshot(attachment_upload_request(
            member.issue_id,
            &member.token,
            boundary,
            "release notes.txt",
            "file",
            b"release notes",
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let attachment: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let attachment_id = Uuid::parse_str(attachment["id"].as_str().unwrap()).unwrap();
    assert_eq!(attachment["filename"], "release notes.txt");
    assert_eq!(attachment["size"], 13);
    assert_eq!(attachment["content_type"], "text/plain");

    let list = app
        .clone()
        .oneshot(bearer_request(
            format!("/api/v1/issues/{}/attachments", member.issue_id),
            &member.token,
        ))
        .await
        .unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    let listed: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(list.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(listed[0]["id"], attachment["id"]);

    let downloaded = app
        .clone()
        .oneshot(bearer_request(
            format!(
                "/api/v1/issues/{}/attachments/{attachment_id}",
                member.issue_id
            ),
            &member.token,
        ))
        .await
        .unwrap();
    assert_eq!(downloaded.status(), StatusCode::OK);
    assert_eq!(downloaded.headers()[header::CONTENT_TYPE], "text/plain");
    assert_eq!(
        downloaded.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    assert_eq!(
        downloaded.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    assert!(downloaded.headers()[header::CONTENT_DISPOSITION]
        .to_str()
        .unwrap()
        .starts_with("attachment; filename*=UTF-8''"));
    let downloaded_body = axum::body::to_bytes(downloaded.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(downloaded_body.as_ref(), b"release notes");

    let outsider_download = app
        .clone()
        .oneshot(bearer_request(
            format!(
                "/api/v1/issues/{}/attachments/{attachment_id}",
                member.issue_id
            ),
            &outsider.token,
        ))
        .await
        .unwrap();
    assert_eq!(outsider_download.status(), StatusCode::NOT_FOUND);

    let viewer_upload = app
        .clone()
        .oneshot(attachment_upload_request(
            viewer.issue_id,
            &viewer.token,
            boundary,
            "viewer.txt",
            "file",
            b"cannot upload",
        ))
        .await
        .unwrap();
    assert_eq!(viewer_upload.status(), StatusCode::FORBIDDEN);

    let empty_upload = app
        .clone()
        .oneshot(attachment_upload_request(
            member.issue_id,
            &member.token,
            boundary,
            "empty.txt",
            "file",
            b"",
        ))
        .await
        .unwrap();
    assert_eq!(empty_upload.status(), StatusCode::BAD_REQUEST);

    let oversized = vec![b'x'; kanbrix_api::domain::issues::attachments::MAX_BYTES + 1];
    let oversized_upload = app
        .clone()
        .oneshot(attachment_upload_request(
            member.issue_id,
            &member.token,
            boundary,
            "large.txt",
            "file",
            &oversized,
        ))
        .await
        .unwrap();
    assert_eq!(oversized_upload.status(), StatusCode::BAD_REQUEST);

    let multiple_fields = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"first.txt\"\r\nContent-Type: text/plain\r\n\r\none\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"second.txt\"\r\nContent-Type: text/plain\r\n\r\ntwo\r\n--{boundary}--\r\n"
    );
    let multiple_upload = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/v1/issues/{}/attachments", member.issue_id))
                .header(header::AUTHORIZATION, format!("Bearer {}", member.token))
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(multiple_fields))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(multiple_upload.status(), StatusCode::BAD_REQUEST);

    cleanup(&pool, &[member, viewer, outsider]).await;
}

#[tokio::test]
async fn active_content_attachments_force_download_even_with_inline() {
    let _storage = ScratchStorage::new().await;

    let pool = test_pool().await;
    let member = fixture(&pool, "Member").await;
    let app = test_router(pool.clone());
    let boundary = "----KanbrixBoundary";

    for (filename, content_type, payload) in [
        (
            "payload.html",
            "text/html",
            b"<script>alert(1)</script>" as &[u8],
        ),
        (
            "icon.svg",
            "image/svg+xml",
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\"></svg>",
        ),
    ] {
        let uploaded = app
            .clone()
            .oneshot(attachment_upload_request_with_type(
                member.issue_id,
                &member.token,
                boundary,
                filename,
                "file",
                content_type,
                payload,
            ))
            .await
            .unwrap();
        assert_eq!(uploaded.status(), StatusCode::CREATED, "{filename}");
        let attachment: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(uploaded.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        let attachment_id = attachment["id"].as_str().unwrap();

        let downloaded = app
            .clone()
            .oneshot(bearer_request(
                format!(
                    "/api/v1/issues/{}/attachments/{attachment_id}?inline=true",
                    member.issue_id
                ),
                &member.token,
            ))
            .await
            .unwrap();
        assert_eq!(downloaded.status(), StatusCode::OK, "{filename}");
        let disposition = downloaded.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap();
        assert!(
            disposition.starts_with("attachment;"),
            "{filename}: {disposition}"
        );
        assert_eq!(
            downloaded.headers()[header::X_FRAME_OPTIONS],
            "DENY",
            "{filename}"
        );
        assert_eq!(
            downloaded.headers()["content-security-policy"],
            "sandbox",
            "{filename}"
        );
        let body = axum::body::to_bytes(downloaded.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), payload, "{filename}");
    }

    cleanup(&pool, &[member]).await;
}
