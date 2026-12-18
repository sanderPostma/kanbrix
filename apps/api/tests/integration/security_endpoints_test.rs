use super::support::{
    add_session, cleanup, fixture, test_pool, test_router, test_router_with_backup_admin,
};
use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use serde_json::json;
use tower::ServiceExt;
use uuid::Uuid;

static ATTACHMENT_STORAGE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
    let _storage_lock = ATTACHMENT_STORAGE_LOCK.lock().await;
    let storage_root = std::env::temp_dir().join(format!("kanbrix-attachments-{}", Uuid::new_v4()));
    let previous_storage_root = std::env::var_os("STORAGE_LOCAL_PATH");
    std::env::set_var("STORAGE_LOCAL_PATH", &storage_root);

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
    let _ = tokio::fs::remove_dir_all(&storage_root).await;
    if let Some(previous) = previous_storage_root {
        std::env::set_var("STORAGE_LOCAL_PATH", previous);
    } else {
        std::env::remove_var("STORAGE_LOCAL_PATH");
    }
}

#[tokio::test]
async fn active_content_attachments_force_download_even_with_inline() {
    let _storage_lock = ATTACHMENT_STORAGE_LOCK.lock().await;
    let storage_root = std::env::temp_dir().join(format!("kanbrix-attachments-{}", Uuid::new_v4()));
    let previous_storage_root = std::env::var_os("STORAGE_LOCAL_PATH");
    std::env::set_var("STORAGE_LOCAL_PATH", &storage_root);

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
    let _ = tokio::fs::remove_dir_all(&storage_root).await;
    if let Some(previous) = previous_storage_root {
        std::env::set_var("STORAGE_LOCAL_PATH", previous);
    } else {
        std::env::remove_var("STORAGE_LOCAL_PATH");
    }
}

#[tokio::test]
async fn attachment_download_supports_byte_ranges() {
    let _storage_lock = ATTACHMENT_STORAGE_LOCK.lock().await;
    let storage_root = std::env::temp_dir().join(format!("kanbrix-ranges-{}", Uuid::new_v4()));
    let previous_storage_root = std::env::var_os("STORAGE_LOCAL_PATH");
    std::env::set_var("STORAGE_LOCAL_PATH", &storage_root);

    let pool = test_pool().await;
    let member = fixture(&pool, "Member").await;
    let outsider = fixture(&pool, "Member").await;
    let app = test_router(pool.clone());
    let payload = b"0123456789abcdef";
    let uploaded = app
        .clone()
        .oneshot(attachment_upload_request_with_type(
            member.issue_id,
            &member.token,
            "range-test-boundary",
            "clip.mp4",
            "file",
            "video/mp4",
            payload,
        ))
        .await
        .unwrap();
    assert_eq!(uploaded.status(), StatusCode::CREATED);
    let attachment: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(uploaded.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let uri = format!(
        "/api/v1/issues/{}/attachments/{}?inline=true",
        member.issue_id,
        attachment["id"].as_str().unwrap()
    );
    let get = |range: Option<&str>, token: &str| {
        let mut request = bearer_request(uri.clone(), token);
        if let Some(range) = range {
            request
                .headers_mut()
                .insert(header::RANGE, range.parse().unwrap());
        }
        app.clone().oneshot(request)
    };

    /// Range header, status, Content-Range and body.
    type Case<'a> = (Option<&'a str>, StatusCode, Option<&'a str>, &'a [u8]);
    let cases: [Case; 8] = [
        (None, StatusCode::OK, None, payload),
        (
            Some("bytes=0-3"),
            StatusCode::PARTIAL_CONTENT,
            Some("bytes 0-3/16"),
            b"0123",
        ),
        (
            Some("bytes=10-"),
            StatusCode::PARTIAL_CONTENT,
            Some("bytes 10-15/16"),
            b"abcdef",
        ),
        (
            Some("bytes=-4"),
            StatusCode::PARTIAL_CONTENT,
            Some("bytes 12-15/16"),
            b"cdef",
        ),
        (
            Some("bytes=14-999"),
            StatusCode::PARTIAL_CONTENT,
            Some("bytes 14-15/16"),
            b"ef",
        ),
        (
            Some("bytes=16-"),
            StatusCode::RANGE_NOT_SATISFIABLE,
            Some("bytes */16"),
            b"",
        ),
        // Multiple ranges and other units are ignored, as RFC 9110 allows.
        (Some("bytes=0-1,4-5"), StatusCode::OK, None, payload),
        (Some("items=0-1"), StatusCode::OK, None, payload),
    ];
    for (range, status, content_range, body) in cases {
        let response = get(range, &member.token).await.unwrap();
        assert_eq!(response.status(), status, "{range:?}");
        let headers = response.headers().clone();
        assert_eq!(headers[header::ACCEPT_RANGES], "bytes", "{range:?}");
        assert_eq!(
            headers
                .get(header::CONTENT_RANGE)
                .map(|v| v.to_str().unwrap()),
            content_range,
            "{range:?}"
        );
        assert_eq!(
            headers[header::CONTENT_LENGTH],
            body.len().to_string().as_str(),
            "{range:?}"
        );
        assert_eq!(headers["content-security-policy"], "sandbox", "{range:?}");
        // An error describes no file, so it must not carry the type or name of one.
        let has_file = status != StatusCode::RANGE_NOT_SATISFIABLE;
        assert_eq!(
            headers
                .get(header::CONTENT_TYPE)
                .map(|v| v.to_str().unwrap()),
            has_file.then_some("video/mp4"),
            "{range:?}"
        );
        assert_eq!(
            headers.contains_key(header::CONTENT_DISPOSITION),
            has_file,
            "{range:?}"
        );
        let received = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(received.as_ref(), body, "{range:?}");
    }

    // No validator is sent, so If-Range can never match: serve the whole file.
    let mut request = bearer_request(uri.clone(), &member.token);
    request
        .headers_mut()
        .insert(header::RANGE, "bytes=0-3".parse().unwrap());
    request
        .headers_mut()
        .insert(header::IF_RANGE, "\"stale\"".parse().unwrap());
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let received = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(received.as_ref(), payload);

    // Ranges are only defined for GET: HEAD always describes the whole file.
    for range in ["bytes=0-3", "bytes=16-"] {
        let mut request = bearer_request(uri.clone(), &member.token);
        *request.method_mut() = Method::HEAD;
        request
            .headers_mut()
            .insert(header::RANGE, range.parse().unwrap());
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{range}");
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "16", "{range}");
        assert!(!response.headers().contains_key(header::CONTENT_RANGE));
        let received = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(received.is_empty(), "{range}");
    }

    let response = get(Some("bytes=0-3"), &outsider.token).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // Storage decides the size, also when the attachment row says otherwise.
    let stored = storage_root.join(attachment["id"].as_str().unwrap());
    for (content, range, status, content_range, body) in [
        (
            "0123456789",
            "bytes=8-",
            StatusCode::PARTIAL_CONTENT,
            "bytes 8-9/10",
            "89",
        ),
        (
            "0123456789",
            "bytes=12-",
            StatusCode::RANGE_NOT_SATISFIABLE,
            "bytes */10",
            "",
        ),
        (
            "0123456789abcdefghij",
            "bytes=-4",
            StatusCode::PARTIAL_CONTENT,
            "bytes 16-19/20",
            "ghij",
        ),
    ] {
        tokio::fs::write(&stored, content).await.unwrap();
        let response = get(Some(range), &member.token).await.unwrap();
        assert_eq!(response.status(), status, "{range}");
        assert_eq!(response.headers()[header::CONTENT_RANGE], content_range);
        let received = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(received.as_ref(), body.as_bytes(), "{range}");
    }
    tokio::fs::remove_file(&stored).await.unwrap();
    for range in ["bytes=0-3", "bytes=99-"] {
        let response = get(Some(range), &member.token).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{range}");
    }

    cleanup(&pool, &[member, outsider]).await;
    let _ = tokio::fs::remove_dir_all(&storage_root).await;
    if let Some(previous) = previous_storage_root {
        std::env::set_var("STORAGE_LOCAL_PATH", previous);
    } else {
        std::env::remove_var("STORAGE_LOCAL_PATH");
    }
}
