//! Application state and typed Kanbrix API models for `kanbrix-web-wasm`.

use crate::json::JsonValue;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    Loading,
    Login,
    Register,
    Projects,
    Board,
    IssueDetail,
    Backlog,
    Docs,
    SystemStatus,
}

#[derive(Debug, Clone)]
pub struct User {
    pub id: String,
    pub name: String,
    pub email: String,
}

#[derive(Debug, Clone)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub slug: String,
}

#[derive(Debug, Clone)]
pub struct IssueStatus {
    pub id: String,
    pub name: String,
    pub category: String,
    pub position: i64,
    pub wip_limit: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct Project {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub project_key: String,
    pub description: String,
    pub statuses: Vec<IssueStatus>,
}

#[derive(Debug, Clone)]
pub struct Issue {
    pub id: String,
    pub project_id: String,
    pub identifier: String,
    pub title: String,
    pub description: String,
    pub issue_type: String,
    pub priority: String,
    pub status_id: String,
    pub sprint_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Sprint {
    pub id: String,
    pub name: String,
    pub goal: String,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct Comment {
    pub id: String,
    pub author_name: String,
    pub body: String,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct DocPage {
    pub id: String,
    pub title: String,
    pub content: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct SystemStatus {
    pub status: String,
    pub api_version: String,
    pub environment: String,
    pub uptime_seconds: u64,
    pub storage_backend: String,
    pub realtime_subscribers: u64,
    pub db_status: String,
    pub db_backend: String,
    pub db_latency_ms: u64,
    pub db_pool_size: u64,
    pub db_idle: u64,
    pub cache_status: String,
    pub cache_backend: String,
    pub cache_entries: u64,
    pub cache_file_entries: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_memory_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct PendingRequest {
    pub id: String,
    pub method: String,
    pub url: String,
    pub body: Option<String>,
}

pub struct AppState {
    pub view: View,
    pub theme: String,
    pub user: Option<User>,
    pub workspaces: Vec<Workspace>,
    pub active_workspace_id: Option<String>,
    pub projects: Vec<Project>,
    pub active_project: Option<Project>,
    pub issues: Vec<Issue>,
    pub selected_issue_id: Option<String>,
    pub comments: Vec<Comment>,
    pub sprints: Vec<Sprint>,
    pub docs: Vec<DocPage>,
    pub selected_doc_id: Option<String>,
    pub system_status: Option<SystemStatus>,
    pub inputs: BTreeMap<String, String>,
    pub search_query: String,
    pub priority_filter: String,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub requests: Vec<PendingRequest>,
    pub request_seq: u64,
    pub latest_request_seq: BTreeMap<String, u64>,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        Self {
            view: View::Loading,
            theme: "dark".to_string(),
            user: None,
            workspaces: Vec::new(),
            active_workspace_id: None,
            projects: Vec::new(),
            active_project: None,
            issues: Vec::new(),
            selected_issue_id: None,
            comments: Vec::new(),
            sprints: Vec::new(),
            docs: Vec::new(),
            selected_doc_id: None,
            system_status: None,
            inputs: BTreeMap::new(),
            search_query: String::new(),
            priority_filter: String::new(),
            error: None,
            notice: None,
            requests: Vec::new(),
            request_seq: 0,
            latest_request_seq: BTreeMap::new(),
        }
    }

    pub fn input(&self, key: &str) -> &str {
        self.inputs.get(key).map(String::as_str).unwrap_or("")
    }

    pub fn queue_request(&mut self, id: &str, method: &str, url: String, body: Option<String>) {
        self.request_seq = self.request_seq.wrapping_add(1);
        let seq = self.request_seq;
        self.latest_request_seq.insert(id.to_string(), seq);
        self.requests.push(PendingRequest {
            id: format!("{id}#{seq}"),
            method: method.to_string(),
            url,
            body,
        });
    }

    pub fn is_stale_response(&self, req_id: &str) -> bool {
        let Some((kind, seq_str)) = req_id.split_once('#') else {
            return false;
        };
        let Ok(seq) = seq_str.parse::<u64>() else {
            return false;
        };
        self.latest_request_seq
            .get(kind)
            .copied()
            .is_some_and(|latest| seq < latest)
    }

    pub fn parse_user(val: &JsonValue) -> Option<User> {
        let obj = val.get("user").unwrap_or(val);
        Some(User {
            id: obj.get_str("id")?.to_string(),
            name: obj.get_str("name").unwrap_or("User").to_string(),
            email: obj.get_str("email").unwrap_or("").to_string(),
        })
    }

    pub fn parse_workspaces(val: &JsonValue) -> Vec<Workspace> {
        val.as_array()
            .unwrap_or(&[])
            .iter()
            .filter_map(|item| {
                Some(Workspace {
                    id: item.get_str("id")?.to_string(),
                    name: item.get_str("name")?.to_string(),
                    slug: item.get_str("slug").unwrap_or("").to_string(),
                })
            })
            .collect()
    }

    pub fn parse_statuses(val: &JsonValue) -> Vec<IssueStatus> {
        let mut list: Vec<IssueStatus> = val
            .as_array()
            .unwrap_or(&[])
            .iter()
            .filter_map(|s| {
                Some(IssueStatus {
                    id: s.get_str("id")?.to_string(),
                    name: s.get_str("name")?.to_string(),
                    category: s.get_str("category").unwrap_or("Todo").to_string(),
                    position: s.get_i64("position").unwrap_or(0),
                    wip_limit: s.get_i64("wip_limit"),
                })
            })
            .collect();
        list.sort_by_key(|s| s.position);
        list
    }

    pub fn parse_project(item: &JsonValue) -> Option<Project> {
        Some(Project {
            id: item.get_str("id")?.to_string(),
            workspace_id: item.get_str("workspace_id").unwrap_or("").to_string(),
            name: item.get_str("name")?.to_string(),
            project_key: item.get_str("project_key").unwrap_or("PRJ").to_string(),
            description: item.get_str("description").unwrap_or("").to_string(),
            statuses: item
                .get("statuses")
                .map(Self::parse_statuses)
                .unwrap_or_default(),
        })
    }

    pub fn parse_issues(val: &JsonValue) -> Vec<Issue> {
        let items = val
            .as_array()
            .or_else(|| val.get_array("items"))
            .unwrap_or(&[]);
        items
            .iter()
            .filter_map(|item| {
                let id = item.get_str("id")?.to_string();
                let key = item
                    .get_str("identifier")
                    .map(String::from)
                    .unwrap_or_else(|| format!("#{}", item.get_i64("issue_number").unwrap_or(0)));
                Some(Issue {
                    id,
                    project_id: item.get_str("project_id").unwrap_or("").to_string(),
                    identifier: key,
                    title: item.get_str("title")?.to_string(),
                    description: item.get_str("description").unwrap_or("").to_string(),
                    issue_type: item
                        .get_str("issue_type")
                        .or_else(|| item.get_str("type"))
                        .unwrap_or("Task")
                        .to_string(),
                    priority: item.get_str("priority").unwrap_or("Medium").to_string(),
                    status_id: item.get_str("status_id").unwrap_or("").to_string(),
                    sprint_id: item.get_str("sprint_id").map(String::from),
                })
            })
            .collect()
    }

    pub fn parse_sprints(val: &JsonValue) -> Vec<Sprint> {
        val.as_array()
            .unwrap_or(&[])
            .iter()
            .filter_map(|s| {
                Some(Sprint {
                    id: s.get_str("id")?.to_string(),
                    name: s.get_str("name")?.to_string(),
                    goal: s.get_str("goal").unwrap_or("").to_string(),
                    status: s.get_str("status").unwrap_or("planned").to_string(),
                })
            })
            .collect()
    }

    pub fn parse_comments(val: &JsonValue) -> Vec<Comment> {
        val.as_array()
            .unwrap_or(&[])
            .iter()
            .filter_map(|c| {
                Some(Comment {
                    id: c.get_str("id")?.to_string(),
                    author_name: c
                        .get_str("author_name")
                        .or_else(|| c.get("author").and_then(|a| a.get_str("name")))
                        .unwrap_or("Member")
                        .to_string(),
                    body: c.get_str("body")?.to_string(),
                    created_at: c.get_str("created_at").unwrap_or("").to_string(),
                })
            })
            .collect()
    }

    pub fn parse_docs(val: &JsonValue) -> Vec<DocPage> {
        val.as_array()
            .unwrap_or(&[])
            .iter()
            .filter_map(|d| {
                Some(DocPage {
                    id: d.get_str("id")?.to_string(),
                    title: d.get_str("title")?.to_string(),
                    content: d.get_str("content").unwrap_or("").to_string(),
                    updated_at: d.get_str("updated_at").unwrap_or("").to_string(),
                })
            })
            .collect()
    }

    pub fn parse_system_status(val: &JsonValue) -> Option<SystemStatus> {
        let db = val.get("database")?;
        let cache = val.get("cache")?;
        Some(SystemStatus {
            status: val.get_str("status").unwrap_or("unknown").to_string(),
            api_version: val.get_str("api_version").unwrap_or("1.4.0").to_string(),
            environment: val.get_str("environment").unwrap_or("production").to_string(),
            uptime_seconds: val.get_u64("uptime_seconds").unwrap_or(0),
            storage_backend: val.get_str("storage_backend").unwrap_or("local").to_string(),
            realtime_subscribers: val.get_u64("realtime_subscribers").unwrap_or(0),
            db_status: db.get_str("status").unwrap_or("unknown").to_string(),
            db_backend: db.get_str("backend").unwrap_or("postgresql").to_string(),
            db_latency_ms: db.get_u64("latency_ms").unwrap_or(0),
            db_pool_size: db.get_u64("pool_size").unwrap_or(0),
            db_idle: db.get_u64("idle_connections").unwrap_or(0),
            cache_status: cache.get_str("status").unwrap_or("unknown").to_string(),
            cache_backend: cache.get_str("backend").unwrap_or("memory").to_string(),
            cache_entries: cache.get_u64("memory_entries").unwrap_or(0),
            cache_file_entries: cache.get_u64("file_entries").unwrap_or(0),
            cache_hits: cache.get_u64("hits").unwrap_or(0),
            cache_misses: cache.get_u64("misses").unwrap_or(0),
            cache_memory_bytes: cache.get_u64("estimated_memory_bytes").unwrap_or(0),
        })
    }
}
