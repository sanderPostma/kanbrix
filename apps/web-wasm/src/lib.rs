//! Pure Rust WebAssembly frontend for Kanbrix — zero npm, zero external crates.
//!
//! Exports a compact linear-memory FFI (`kbx_*`) consumed by `static/wasm-host.js`.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub mod html;
pub mod json;
pub mod state;
pub mod views;

use crate::json::{parse_json, JsonValue};
use crate::state::{AppState, View};
use std::cell::RefCell;

thread_local! {
    static APP: RefCell<AppState> = RefCell::new(AppState::new());
    static LAST_RESULT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn serialize_frame(state: &mut AppState) -> String {
    let html_markup = views::render_app(state);
    let requests: Vec<JsonValue> = state
        .requests
        .drain(..)
        .map(|req| {
            JsonValue::Object(vec![
                ("id".into(), JsonValue::Str(req.id)),
                ("method".into(), JsonValue::Str(req.method)),
                ("url".into(), JsonValue::Str(req.url)),
                (
                    "body".into(),
                    req.body.map(JsonValue::Str).unwrap_or(JsonValue::Null),
                ),
            ])
        })
        .collect();

    JsonValue::Object(vec![
        ("html".into(), JsonValue::Str(html_markup)),
        ("theme".into(), JsonValue::Str(state.theme.clone())),
        ("requests".into(), JsonValue::Array(requests)),
    ])
    .to_json_string()
}

pub fn init_app(state: &mut AppState) -> String {
    state.view = View::Loading;
    state.queue_request("auth_me", "GET", "/api/v1/auth/me".into(), None);
    serialize_frame(state)
}

pub fn set_input(state: &mut AppState, name: &str, value: &str) {
    state.inputs.insert(name.to_string(), value.to_string());
    if name == "search_query" {
        state.search_query = value.to_string();
    }
}

pub fn handle_action(state: &mut AppState, action: &str, target_id: &str, value: &str) -> String {
    state.error = None;
    state.notice = None;

    match action {
        "goto_register" => state.view = View::Register,
        "goto_login" => state.view = View::Login,
        "toggle_theme" => {
            state.theme = if state.theme == "dark" {
                "light".into()
            } else {
                "dark".into()
            };
        }
        "set_search" => {
            state.search_query = value.to_string();
        }
        "set_priority_filter" => {
            state.priority_filter = value.to_string();
        }
        "login" => {
            let body = JsonValue::Object(vec![
                ("email".into(), JsonValue::Str(state.input("auth_email").into())),
                (
                    "password".into(),
                    JsonValue::Str(state.input("auth_password").into()),
                ),
            ])
            .to_json_string();
            state.queue_request("login", "POST", "/api/v1/auth/login".into(), Some(body));
        }
        "register" => {
            let body = JsonValue::Object(vec![
                ("name".into(), JsonValue::Str(state.input("auth_name").into())),
                ("email".into(), JsonValue::Str(state.input("auth_email").into())),
                (
                    "password".into(),
                    JsonValue::Str(state.input("auth_password").into()),
                ),
            ])
            .to_json_string();
            state.queue_request(
                "register",
                "POST",
                "/api/v1/auth/register".into(),
                Some(body),
            );
        }
        "logout" => {
            state.queue_request("logout", "POST", "/api/v1/auth/logout".into(), None);
        }
        "nav_projects" => {
            state.view = View::Projects;
            if let Some(ws) = state.active_workspace_id.clone() {
                state.queue_request(
                    "list_projects",
                    "GET",
                    format!("/api/v1/workspaces/{ws}/projects"),
                    None,
                );
            }
        }
        "nav_board" => {
            state.view = View::Board;
            if let Some(proj) = state.active_project.as_ref().map(|p| p.id.clone()) {
                state.queue_request(
                    "list_issues",
                    "GET",
                    format!("/api/v1/projects/{proj}/issues"),
                    None,
                );
            }
        }
        "nav_backlog" => {
            state.view = View::Backlog;
            if let Some(proj) = state.active_project.as_ref().map(|p| p.id.clone()) {
                state.queue_request(
                    "list_sprints",
                    "GET",
                    format!("/api/v1/projects/{proj}/sprints"),
                    None,
                );
                state.queue_request(
                    "list_issues",
                    "GET",
                    format!("/api/v1/projects/{proj}/issues"),
                    None,
                );
            }
        }
        "nav_docs" => {
            state.view = View::Docs;
            if let Some(proj) = state.active_project.as_ref().map(|p| p.id.clone()) {
                state.queue_request(
                    "list_docs",
                    "GET",
                    format!("/api/v1/projects/{proj}/docs"),
                    None,
                );
            }
        }
        "nav_system" | "refresh_system" => {
            state.view = View::SystemStatus;
            state.queue_request("system_status", "GET", "/api/v1/system/status".into(), None);
        }
        "select_workspace" => {
            let ws_id = if !value.is_empty() { value } else { target_id };
            state.active_workspace_id = Some(ws_id.to_string());
            state.active_project = None;
            state.issues.clear();
            state.view = View::Projects;
            state.queue_request(
                "list_projects",
                "GET",
                format!("/api/v1/workspaces/{ws_id}/projects"),
                None,
            );
        }
        "select_project" => {
            let proj_id = if !target_id.is_empty() { target_id } else { value };
            state.view = View::Board;
            state.queue_request(
                "get_project",
                "GET",
                format!("/api/v1/projects/{proj_id}"),
                None,
            );
            state.queue_request(
                "list_issues",
                "GET",
                format!("/api/v1/projects/{proj_id}/issues"),
                None,
            );
        }
        "create_project" => {
            if let Some(ws) = state.active_workspace_id.clone() {
                let body = JsonValue::Object(vec![
                    (
                        "name".into(),
                        JsonValue::Str(state.input("new_project_name").trim().into()),
                    ),
                    (
                        "project_key".into(),
                        JsonValue::Str(
                            state
                                .input("new_project_key")
                                .trim()
                                .to_ascii_uppercase(),
                        ),
                    ),
                    (
                        "description".into(),
                        JsonValue::Str(state.input("new_project_desc").trim().into()),
                    ),
                ])
                .to_json_string();
                state.queue_request(
                    "create_project",
                    "POST",
                    format!("/api/v1/workspaces/{ws}/projects"),
                    Some(body),
                );
            }
        }
        "create_issue" => {
            if let Some(proj) = state.active_project.clone() {
                let status_id = {
                    let chosen = state.input("new_issue_status");
                    if chosen.is_empty() {
                        proj.statuses
                            .first()
                            .map(|s| s.id.clone())
                            .unwrap_or_default()
                    } else {
                        chosen.to_string()
                    }
                };
                let priority = {
                    let p = state.input("new_issue_priority");
                    if p.is_empty() { "Medium" } else { p }
                };
                let body = JsonValue::Object(vec![
                    (
                        "title".into(),
                        JsonValue::Str(state.input("new_issue_title").trim().into()),
                    ),
                    ("status_id".into(), JsonValue::Str(status_id)),
                    ("priority".into(), JsonValue::Str(priority.into())),
                    ("issue_type".into(), JsonValue::Str("Task".into())),
                ])
                .to_json_string();
                state.queue_request(
                    "create_issue",
                    "POST",
                    format!("/api/v1/projects/{}/issues", proj.id),
                    Some(body),
                );
            }
        }
        "move_issue" => {
            if !target_id.is_empty() && !value.is_empty() {
                let body = JsonValue::Object(vec![(
                    "status_id".into(),
                    JsonValue::Str(value.to_string()),
                )])
                .to_json_string();
                state.queue_request(
                    "move_issue",
                    "PATCH",
                    format!("/api/v1/issues/{target_id}"),
                    Some(body),
                );
            }
        }
        "open_issue" => {
            state.selected_issue_id = Some(target_id.to_string());
            if let Some(issue) = state.issues.iter().find(|i| i.id == target_id).cloned() {
                state.inputs.insert("edit_issue_title".into(), issue.title);
                state
                    .inputs
                    .insert("edit_issue_desc".into(), issue.description);
                state
                    .inputs
                    .insert("edit_issue_status".into(), issue.status_id);
                state
                    .inputs
                    .insert("edit_issue_priority".into(), issue.priority);
            }
            state.comments.clear();
            state.view = View::IssueDetail;
            state.queue_request(
                "list_comments",
                "GET",
                format!("/api/v1/issues/{target_id}/comments"),
                None,
            );
        }
        "update_issue" => {
            let body = JsonValue::Object(vec![
                (
                    "title".into(),
                    JsonValue::Str(state.input("edit_issue_title").trim().into()),
                ),
                (
                    "description".into(),
                    JsonValue::Str(state.input("edit_issue_desc").into()),
                ),
                (
                    "status_id".into(),
                    JsonValue::Str(state.input("edit_issue_status").into()),
                ),
                (
                    "priority".into(),
                    JsonValue::Str(state.input("edit_issue_priority").into()),
                ),
            ])
            .to_json_string();
            state.queue_request(
                "update_issue",
                "PATCH",
                format!("/api/v1/issues/{target_id}"),
                Some(body),
            );
        }
        "delete_issue" => {
            state.queue_request(
                "delete_issue",
                "DELETE",
                format!("/api/v1/issues/{target_id}"),
                None,
            );
        }
        "add_comment" => {
            let body_text = state.input("new_comment_body").trim().to_string();
            if !body_text.is_empty() {
                let body = JsonValue::Object(vec![("body".into(), JsonValue::Str(body_text))])
                    .to_json_string();
                state.queue_request(
                    "add_comment",
                    "POST",
                    format!("/api/v1/issues/{target_id}/comments"),
                    Some(body),
                );
            }
        }
        "create_sprint" => {
            if let Some(proj) = state.active_project.as_ref().map(|p| p.id.clone()) {
                let body = JsonValue::Object(vec![
                    (
                        "name".into(),
                        JsonValue::Str(state.input("new_sprint_name").trim().into()),
                    ),
                    (
                        "goal".into(),
                        JsonValue::Str(state.input("new_sprint_goal").trim().into()),
                    ),
                ])
                .to_json_string();
                state.queue_request(
                    "create_sprint",
                    "POST",
                    format!("/api/v1/projects/{proj}/sprints"),
                    Some(body),
                );
            }
        }
        "start_sprint" => {
            state.queue_request(
                "start_sprint",
                "POST",
                format!("/api/v1/sprints/{target_id}/start"),
                None,
            );
        }
        "complete_sprint" => {
            state.queue_request(
                "complete_sprint",
                "POST",
                format!("/api/v1/sprints/{target_id}/complete"),
                Some("{}".into()),
            );
        }
        "select_doc" => {
            state.selected_doc_id = Some(target_id.to_string());
        }
        "create_doc" => {
            if let Some(proj) = state.active_project.as_ref().map(|p| p.id.clone()) {
                let body = JsonValue::Object(vec![
                    (
                        "title".into(),
                        JsonValue::Str(state.input("new_doc_title").trim().into()),
                    ),
                    (
                        "content".into(),
                        JsonValue::Str(state.input("new_doc_content").into()),
                    ),
                ])
                .to_json_string();
                state.queue_request(
                    "create_doc",
                    "POST",
                    format!("/api/v1/projects/{proj}/docs"),
                    Some(body),
                );
            }
        }
        _ => {}
    }

    serialize_frame(state)
}

pub fn handle_http_response(
    state: &mut AppState,
    req_id: &str,
    status: u16,
    body: &str,
) -> String {
    if state.is_stale_response(req_id) {
        return serialize_frame(state);
    }
    let req_kind = req_id.split_once('#').map_or(req_id, |(kind, _)| kind);
    let parsed = if body.trim().is_empty() {
        Ok(JsonValue::Null)
    } else {
        parse_json(body)
    };

    if status == 401 {
        state.user = None;
        state.view = View::Login;
        if req_kind != "auth_me" {
            state.error = Some("Please sign in to continue.".into());
        }
        return serialize_frame(state);
    }

    if status >= 400 {
        let msg = parsed
            .as_ref()
            .ok()
            .and_then(|v| v.get_str("error").or_else(|| v.get_str("message")))
            .map(String::from)
            .unwrap_or_else(|| format!("Request failed with HTTP {status}"));
        state.error = Some(msg);
        return serialize_frame(state);
    }

    let val = parsed.unwrap_or(JsonValue::Null);

    match req_kind {
        "auth_me" | "login" | "register" => {
            state.user = AppState::parse_user(&val);
            state.inputs.remove("auth_password");
            state.error = None;
            state.view = View::Projects;
            state.queue_request("list_workspaces", "GET", "/api/v1/workspaces".into(), None);
        }
        "logout" => {
            state.user = None;
            state.workspaces.clear();
            state.projects.clear();
            state.active_project = None;
            state.issues.clear();
            state.view = View::Login;
            state.notice = Some("Signed out.".into());
        }
        "list_workspaces" => {
            state.workspaces = AppState::parse_workspaces(&val);
            if state.active_workspace_id.is_none() {
                state.active_workspace_id = state.workspaces.first().map(|w| w.id.clone());
            }
            if let Some(ws) = state.active_workspace_id.clone() {
                state.queue_request(
                    "list_projects",
                    "GET",
                    format!("/api/v1/workspaces/{ws}/projects"),
                    None,
                );
            }
        }
        "list_projects" => {
            state.projects = val
                .as_array()
                .unwrap_or(&[])
                .iter()
                .filter_map(AppState::parse_project)
                .collect();
            if state.active_project.is_none() {
                if let Some(first) = state.projects.first() {
                    let pid = first.id.clone();
                    state.view = View::Board;
                    state.queue_request(
                        "get_project",
                        "GET",
                        format!("/api/v1/projects/{pid}"),
                        None,
                    );
                    state.queue_request(
                        "list_issues",
                        "GET",
                        format!("/api/v1/projects/{pid}/issues"),
                        None,
                    );
                }
            }
        }
        "create_project" => {
            state.inputs.remove("new_project_name");
            state.inputs.remove("new_project_key");
            state.inputs.remove("new_project_desc");
            if let Some(proj) = AppState::parse_project(&val) {
                let pid = proj.id.clone();
                state.projects.push(proj);
                state.notice = Some("Project created.".into());
                state.view = View::Board;
                state.queue_request("get_project", "GET", format!("/api/v1/projects/{pid}"), None);
                state.queue_request(
                    "list_issues",
                    "GET",
                    format!("/api/v1/projects/{pid}/issues"),
                    None,
                );
            }
        }
        "get_project" => {
            if let Some(proj) = AppState::parse_project(&val) {
                state.active_project = Some(proj);
            }
        }
        "list_issues" => {
            state.issues = AppState::parse_issues(&val);
        }
        "create_issue" | "move_issue" | "update_issue" => {
            if req_kind == "create_issue" {
                state.inputs.remove("new_issue_title");
                state.notice = Some("Issue created.".into());
            } else if req_kind == "update_issue" {
                state.notice = Some("Issue updated.".into());
            }
            if let Some(proj) = state.active_project.as_ref().map(|p| p.id.clone()) {
                state.queue_request(
                    "list_issues",
                    "GET",
                    format!("/api/v1/projects/{proj}/issues"),
                    None,
                );
            }
        }
        "delete_issue" => {
            state.selected_issue_id = None;
            state.view = View::Board;
            state.notice = Some("Issue deleted.".into());
            if let Some(proj) = state.active_project.as_ref().map(|p| p.id.clone()) {
                state.queue_request(
                    "list_issues",
                    "GET",
                    format!("/api/v1/projects/{proj}/issues"),
                    None,
                );
            }
        }
        "list_comments" => {
            state.comments = AppState::parse_comments(&val);
        }
        "add_comment" => {
            state.inputs.remove("new_comment_body");
            if let Some(iid) = state.selected_issue_id.clone() {
                state.queue_request(
                    "list_comments",
                    "GET",
                    format!("/api/v1/issues/{iid}/comments"),
                    None,
                );
            }
        }
        "list_sprints" => {
            state.sprints = AppState::parse_sprints(&val);
        }
        "create_sprint" | "start_sprint" | "complete_sprint" => {
            state.inputs.remove("new_sprint_name");
            state.inputs.remove("new_sprint_goal");
            if let Some(proj) = state.active_project.as_ref().map(|p| p.id.clone()) {
                state.queue_request(
                    "list_sprints",
                    "GET",
                    format!("/api/v1/projects/{proj}/sprints"),
                    None,
                );
                state.queue_request(
                    "list_issues",
                    "GET",
                    format!("/api/v1/projects/{proj}/issues"),
                    None,
                );
            }
        }
        "list_docs" => {
            state.docs = AppState::parse_docs(&val);
            if state.selected_doc_id.is_none() {
                state.selected_doc_id = state.docs.first().map(|d| d.id.clone());
            }
        }
        "create_doc" => {
            state.inputs.remove("new_doc_title");
            state.inputs.remove("new_doc_content");
            state.notice = Some("Document created.".into());
            if let Some(proj) = state.active_project.as_ref().map(|p| p.id.clone()) {
                state.queue_request(
                    "list_docs",
                    "GET",
                    format!("/api/v1/projects/{proj}/docs"),
                    None,
                );
            }
        }
        "system_status" => {
            state.system_status = AppState::parse_system_status(&val);
        }
        _ => {}
    }

    serialize_frame(state)
}

fn store_result(json: String) {
    LAST_RESULT.with(|slot| {
        *slot.borrow_mut() = json.into_bytes();
    });
}

fn read_str(ptr: *const u8, len: usize) -> String {
    if ptr.is_null() || len == 0 {
        return String::new();
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    String::from_utf8_lossy(slice).into_owned()
}

#[no_mangle]
pub extern "C" fn kbx_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

#[no_mangle]
pub extern "C" fn kbx_dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        unsafe {
            let _ = Vec::from_raw_parts(ptr, 0, len);
        }
    }
}

#[no_mangle]
pub extern "C" fn kbx_result_ptr() -> *const u8 {
    LAST_RESULT.with(|slot| slot.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn kbx_result_len() -> usize {
    LAST_RESULT.with(|slot| slot.borrow().len())
}

#[no_mangle]
pub extern "C" fn kbx_init() {
    let out = APP.with(|cell| init_app(&mut cell.borrow_mut()));
    store_result(out);
}

#[no_mangle]
pub extern "C" fn kbx_set_input(
    name_ptr: *const u8,
    name_len: usize,
    val_ptr: *const u8,
    val_len: usize,
) {
    let name = read_str(name_ptr, name_len);
    let val = read_str(val_ptr, val_len);
    APP.with(|cell| set_input(&mut cell.borrow_mut(), &name, &val));
}

#[no_mangle]
pub extern "C" fn kbx_handle_action(
    action_ptr: *const u8,
    action_len: usize,
    id_ptr: *const u8,
    id_len: usize,
    val_ptr: *const u8,
    val_len: usize,
) {
    let action = read_str(action_ptr, action_len);
    let id = read_str(id_ptr, id_len);
    let val = read_str(val_ptr, val_len);
    let out = APP.with(|cell| handle_action(&mut cell.borrow_mut(), &action, &id, &val));
    store_result(out);
}

#[no_mangle]
pub extern "C" fn kbx_handle_http_response(
    req_ptr: *const u8,
    req_len: usize,
    status: u16,
    body_ptr: *const u8,
    body_len: usize,
) {
    let req_id = read_str(req_ptr, req_len);
    let body = read_str(body_ptr, body_len);
    let out = APP.with(|cell| handle_http_response(&mut cell.borrow_mut(), &req_id, status, &body));
    store_result(out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_kanban_workflow_runs_in_pure_rust() {
        let mut state = AppState::new();
        let boot = parse_json(&init_app(&mut state)).unwrap();
        assert_eq!(boot.get_array("requests").unwrap().len(), 1);

        // Unauthorized -> Login view
        let login_frame =
            parse_json(&handle_http_response(&mut state, "auth_me", 401, "")).unwrap();
        assert!(login_frame
            .get_str("html")
            .unwrap()
            .contains("Sign in to Kanbrix"));

        // Authenticate -> loads workspaces -> projects -> board
        let authed = handle_http_response(
            &mut state,
            "login",
            200,
            r#"{"user":{"id":"u1","name":"Ada","email":"ada@example.com"}}"#,
        );
        assert_eq!(
            parse_json(&authed)
                .unwrap()
                .get_array("requests")
                .unwrap()
                .len(),
            1
        );

        let _ = handle_http_response(
            &mut state,
            "list_workspaces",
            200,
            r#"[{"id":"w1","name":"Core","slug":"core"}]"#,
        );
        let _ = handle_http_response(
            &mut state,
            "list_projects",
            200,
            r#"[{"id":"p1","workspace_id":"w1","name":"Kanbrix","project_key":"KBX","description":"Zero npm"}]"#,
        );
        let _ = handle_http_response(
            &mut state,
            "get_project",
            200,
            r#"{"id":"p1","workspace_id":"w1","name":"Kanbrix","project_key":"KBX","description":"Zero npm","statuses":[{"id":"s1","name":"Todo","category":"Todo","position":1},{"id":"s2","name":"Done","category":"Done","position":2}]}"#,
        );
        let board_frame = parse_json(&handle_http_response(
            &mut state,
            "list_issues",
            200,
            r#"[{"id":"i1","project_id":"p1","identifier":"KBX-1","title":"Build <WASM> UI","priority":"High","issue_type":"Task","status_id":"s1"}]"#,
        ))
        .unwrap();
        let html = board_frame.get_str("html").unwrap();
        assert!(html.contains("KBX-1"));
        assert!(html.contains("Build &lt;WASM&gt; UI"));
        assert!(!html.contains("<WASM>"));

        // Move issue to Done
        let moved = parse_json(&handle_action(&mut state, "move_issue", "i1", "s2")).unwrap();
        let req = &moved.get_array("requests").unwrap()[0];
        assert_eq!(req.get_str("method"), Some("PATCH"));
        assert_eq!(req.get_str("url"), Some("/api/v1/issues/i1"));

        // System status view
        let _ = handle_action(&mut state, "nav_system", "", "");
        let sys_frame = parse_json(&handle_http_response(
            &mut state,
            "system_status",
            200,
            r#"{"status":"operational","api_version":"1.4.0","environment":"production","uptime_seconds":3600,"storage_backend":"local","realtime_subscribers":2,"database":{"status":"connected","backend":"mariadb-bridge","latency_ms":2,"pool_size":5,"idle_connections":4},"cache":{"status":"connected","backend":"memory","memory_entries":24,"file_entries":3,"hits":99,"misses":4,"estimated_memory_bytes":4096}}"#,
        ))
        .unwrap();
        let sys_html = sys_frame.get_str("html").unwrap();
        assert!(sys_html.contains("MariaDB (Compatibility Bridge)"));
        assert!(sys_html.contains("Cache (memory)"));
        assert!(sys_html.contains("99 hits / 4 misses"));
    }

    #[test]
    fn stale_async_responses_are_ignored() {
        let mut state = AppState::new();
        let first_frame =
            parse_json(&handle_action(&mut state, "select_project", "p1", "")).unwrap();
        let first_issues_id = first_frame.get_array("requests").unwrap()[1]
            .get_str("id")
            .unwrap()
            .to_string();

        let second_frame =
            parse_json(&handle_action(&mut state, "select_project", "p2", "")).unwrap();
        let second_issues_id = second_frame.get_array("requests").unwrap()[1]
            .get_str("id")
            .unwrap()
            .to_string();

        // Newer project response arrives first.
        let _ = handle_http_response(
            &mut state,
            &second_issues_id,
            200,
            r#"[{"id":"i2","project_id":"p2","identifier":"P2-1","title":"Newer issue","priority":"High","issue_type":"Task","status_id":"s1"}]"#,
        );
        // Slower older project response arrives afterwards and must be dropped.
        let _ = handle_http_response(
            &mut state,
            &first_issues_id,
            200,
            r#"[{"id":"i1","project_id":"p1","identifier":"P1-1","title":"Stale issue","priority":"Low","issue_type":"Task","status_id":"s1"}]"#,
        );
        assert_eq!(state.issues.len(), 1);
        assert_eq!(state.issues[0].identifier, "P2-1");
    }
}
