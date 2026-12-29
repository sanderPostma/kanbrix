//! HTML view renderer compiled to WebAssembly inside `kanbrix-web-wasm`.
//! Every user-supplied value is escaped via `escape_html`.

use crate::html::{escape_html, format_bytes, format_uptime, priority_class};
use crate::state::{AppState, View};

pub fn render_app(state: &AppState) -> String {
    match state.view {
        View::Loading => String::from(
            "<main class=\"auth-shell\"><section class=\"auth-card\"><h1>Kanbrix</h1><p class=\"muted\">Initializing WebAssembly workspace...</p></section></main>",
        ),
        View::Login => render_auth(state, false),
        View::Register => render_auth(state, true),
        _ => render_workspace_shell(state),
    }
}

fn render_flash(state: &AppState) -> String {
    let mut out = String::new();
    if let Some(err) = &state.error {
        out.push_str(&format!(
            "<div class=\"banner banner-error\" role=\"alert\">{}</div>",
            escape_html(err)
        ));
    }
    if let Some(note) = &state.notice {
        out.push_str(&format!(
            "<div class=\"banner banner-ok\" role=\"status\">{}</div>",
            escape_html(note)
        ));
    }
    out
}

fn render_auth(state: &AppState, is_register: bool) -> String {
    let title = if is_register {
        "Create Kanbrix Account"
    } else {
        "Sign in to Kanbrix"
    };
    let action = if is_register { "register" } else { "login" };
    let button = if is_register {
        "Create account"
    } else {
        "Sign in"
    };
    let toggle_action = if is_register {
        "goto_login"
    } else {
        "goto_register"
    };
    let toggle_label = if is_register {
        "Already have an account? Sign in"
    } else {
        "Need an account? Register"
    };

    let name_field = if is_register {
        format!(
            "<label class=\"field\"><span>Full name</span><input type=\"text\" name=\"auth_name\" value=\"{}\" required autocomplete=\"name\" placeholder=\"Ada Lovelace\"/></label>",
            escape_html(state.input("auth_name"))
        )
    } else {
        String::new()
    };

    format!(
        "<main class=\"auth-shell\">\
            <section class=\"auth-card\">\
                <div class=\"brand-row\">\
                    <span class=\"brand-badge\">WASM</span>\
                    <h1>{title}</h1>\
                </div>\
                <p class=\"muted\">Zero-npm Rust WebAssembly frontend for Kanbrix.</p>\
                {flash}\
                <form class=\"stack\" data-action=\"{action}\">\
                    {name_field}\
                    <label class=\"field\"><span>Email</span><input type=\"email\" name=\"auth_email\" value=\"{email}\" required autocomplete=\"email\" placeholder=\"you@example.com\"/></label>\
                    <label class=\"field\"><span>Password</span><input type=\"password\" name=\"auth_password\" value=\"{pass}\" required autocomplete=\"current-password\" placeholder=\"••••••••\"/></label>\
                    <button type=\"submit\" class=\"btn btn-primary\">{button}</button>\
                </form>\
                <button type=\"button\" class=\"btn btn-ghost full-width\" data-action=\"{toggle_action}\">{toggle_label}</button>\
            </section>\
        </main>",
        flash = render_flash(state),
        email = escape_html(state.input("auth_email")),
        pass = escape_html(state.input("auth_password")),
    )
}

fn render_workspace_shell(state: &AppState) -> String {
    let mut ws_options = String::new();
    for ws in &state.workspaces {
        let selected = if state.active_workspace_id.as_deref() == Some(ws.id.as_str()) {
            " selected"
        } else {
            ""
        };
        ws_options.push_str(&format!(
            "<option value=\"{}\"{selected}>{}</option>",
            escape_html(&ws.id),
            escape_html(&ws.name)
        ));
    }

    let mut proj_links = String::new();
    let active_proj_id = state.active_project.as_ref().map(|p| p.id.as_str());
    for proj in &state.projects {
        let active_cls = if active_proj_id == Some(proj.id.as_str()) {
            " nav-item active"
        } else {
            " nav-item"
        };
        proj_links.push_str(&format!(
            "<button type=\"button\" class=\"{active_cls}\" data-action=\"select_project\" data-id=\"{}\">\
                <span class=\"proj-key\">{}</span> {}\
            </button>",
            escape_html(&proj.id),
            escape_html(&proj.project_key),
            escape_html(&proj.name)
        ));
    }
    if proj_links.is_empty() {
        proj_links.push_str("<p class=\"muted small\">No projects yet.</p>");
    }

    let user_name = state
        .user
        .as_ref()
        .map(|u| escape_html(&u.name))
        .unwrap_or_else(|| "User".to_string());

    let nav_cls = |v: &View| {
        if &state.view == v {
            "nav-item active"
        } else {
            "nav-item"
        }
    };

    let content = match state.view {
        View::Board => render_board(state),
        View::IssueDetail => render_issue_detail(state),
        View::Backlog => render_backlog(state),
        View::Docs => render_docs(state),
        View::SystemStatus => render_system_status(state),
        _ => render_projects(state),
    };

    format!(
        "<div class=\"app-layout\">\
            <aside class=\"sidebar\">\
                <div class=\"brand-row\">\
                    <strong>Kanbrix</strong>\
                    <span class=\"brand-badge\">WASM</span>\
                </div>\
                <label class=\"field\">\
                    <span class=\"small muted\">Workspace</span>\
                    <select data-change-action=\"select_workspace\">{ws_options}</select>\
                </label>\
                <nav class=\"nav-group\" aria-label=\"Main navigation\">\
                    <button type=\"button\" class=\"{board_cls}\" data-action=\"nav_board\">Kanban Board</button>\
                    <button type=\"button\" class=\"{backlog_cls}\" data-action=\"nav_backlog\">Backlog &amp; Sprints</button>\
                    <button type=\"button\" class=\"{docs_cls}\" data-action=\"nav_docs\">Project Docs</button>\
                    <button type=\"button\" class=\"{projects_cls}\" data-action=\"nav_projects\">Projects</button>\
                    <button type=\"button\" class=\"{sys_cls}\" data-action=\"nav_system\">System &amp; Cache</button>\
                </nav>\
                <div class=\"sidebar-section\">\
                    <div class=\"small muted section-title\">Projects</div>\
                    <div class=\"nav-group\">{proj_links}</div>\
                </div>\
                <div class=\"sidebar-footer\">\
                    <div class=\"small muted\">{user_name}</div>\
                    <div class=\"row gap-sm\">\
                        <button type=\"button\" class=\"btn btn-ghost btn-sm\" data-action=\"toggle_theme\">Theme</button>\
                        <button type=\"button\" class=\"btn btn-ghost btn-sm\" data-action=\"logout\">Sign out</button>\
                    </div>\
                </div>\
            </aside>\
            <main class=\"main-content\">\
                {flash}\
                {content}\
            </main>\
        </div>",
        board_cls = nav_cls(&View::Board),
        backlog_cls = nav_cls(&View::Backlog),
        docs_cls = nav_cls(&View::Docs),
        projects_cls = nav_cls(&View::Projects),
        sys_cls = nav_cls(&View::SystemStatus),
        flash = render_flash(state),
    )
}

fn render_projects(state: &AppState) -> String {
    let mut cards = String::new();
    for p in &state.projects {
        cards.push_str(&format!(
            "<article class=\"card project-card\">\
                <div class=\"row between\">\
                    <span class=\"proj-key\">{}</span>\
                    <button type=\"button\" class=\"btn btn-sm btn-primary\" data-action=\"select_project\" data-id=\"{}\">Open board</button>\
                </div>\
                <h3>{}</h3>\
                <p class=\"muted small\">{}</p>\
            </article>",
            escape_html(&p.project_key),
            escape_html(&p.id),
            escape_html(&p.name),
            escape_html(&p.description),
        ));
    }
    if cards.is_empty() {
        cards.push_str(
            "<p class=\"muted\">Create your first project below to start tracking issues.</p>",
        );
    }

    format!(
        "<header class=\"page-header\">\
            <div><h1>Projects</h1><p class=\"muted\">Pure Rust WebAssembly client — zero npm dependencies.</p></div>\
        </header>\
        <section class=\"card\">\
            <h2>Create project</h2>\
            <form class=\"form-inline\" data-action=\"create_project\">\
                <input type=\"text\" name=\"new_project_name\" value=\"{name}\" placeholder=\"Project name (e.g. Core API)\" required/>\
                <input type=\"text\" name=\"new_project_key\" value=\"{key}\" placeholder=\"KEY\" maxlength=\"10\" required class=\"input-key\"/>\
                <input type=\"text\" name=\"new_project_desc\" value=\"{desc}\" placeholder=\"Short description\"/>\
                <button type=\"submit\" class=\"btn btn-primary\">Create project</button>\
            </form>\
        </section>\
        <section class=\"grid-cards\">{cards}</section>",
        name = escape_html(state.input("new_project_name")),
        key = escape_html(state.input("new_project_key")),
        desc = escape_html(state.input("new_project_desc")),
    )
}

fn render_board(state: &AppState) -> String {
    let Some(project) = &state.active_project else {
        return render_projects(state);
    };

    let mut status_options = String::new();
    for st in &project.statuses {
        status_options.push_str(&format!(
            "<option value=\"{}\">{}</option>",
            escape_html(&st.id),
            escape_html(&st.name)
        ));
    }

    let query = state.search_query.to_ascii_lowercase();
    let prio_filter = state.priority_filter.as_str();

    let mut columns = String::new();
    for st in &project.statuses {
        let mut cards = String::new();
        let mut count = 0usize;
        for issue in &state.issues {
            if issue.status_id != st.id {
                continue;
            }
            if !query.is_empty()
                && !issue.title.to_ascii_lowercase().contains(&query)
                && !issue.identifier.to_ascii_lowercase().contains(&query)
            {
                continue;
            }
            if !prio_filter.is_empty() && issue.priority != prio_filter {
                continue;
            }
            count += 1;

            let mut move_opts = String::new();
            for target in &project.statuses {
                let sel = if target.id == issue.status_id {
                    " selected"
                } else {
                    ""
                };
                move_opts.push_str(&format!(
                    "<option value=\"{}\"{sel}>{}</option>",
                    escape_html(&target.id),
                    escape_html(&target.name)
                ));
            }

            cards.push_str(&format!(
                "<article class=\"issue-card\" draggable=\"true\" data-drag-issue=\"{id}\">\
                    <div class=\"row between\">\
                        <button type=\"button\" class=\"issue-key-btn\" data-action=\"open_issue\" data-id=\"{id}\">{ident}</button>\
                        <span class=\"badge {pcls}\">{prio}</span>\
                    </div>\
                    <button type=\"button\" class=\"issue-title-btn\" data-action=\"open_issue\" data-id=\"{id}\">{title}</button>\
                    <div class=\"row between issue-meta\">\
                        <span class=\"small muted\">{itype}</span>\
                        <select class=\"move-select\" aria-label=\"Move issue {ident}\" data-change-action=\"move_issue\" data-id=\"{id}\">{move_opts}</select>\
                    </div>\
                </article>",
                id = escape_html(&issue.id),
                ident = escape_html(&issue.identifier),
                pcls = priority_class(&issue.priority),
                prio = escape_html(&issue.priority),
                title = escape_html(&issue.title),
                itype = escape_html(&issue.issue_type),
            ));
        }

        let wip = st
            .wip_limit
            .map(|limit| format!(" / {limit}"))
            .unwrap_or_default();
        let over_wip = st
            .wip_limit
            .is_some_and(|limit| (count as i64) > limit);
        let wip_cls = if over_wip { "col-count over-wip" } else { "col-count" };

        columns.push_str(&format!(
            "<div class=\"board-col\" data-drop-status=\"{sid}\">\
                <header class=\"col-header\">\
                    <h3>{sname}</h3>\
                    <span class=\"{wip_cls}\">{count}{wip}</span>\
                </header>\
                <div class=\"col-cards\">{cards}</div>\
            </div>",
            sid = escape_html(&st.id),
            sname = escape_html(&st.name),
        ));
    }

    format!(
        "<header class=\"page-header\">\
            <div>\
                <h1><span class=\"proj-key\">{}</span> {}</h1>\
                <p class=\"muted\">{}</p>\
            </div>\
            <div class=\"row gap-sm\">\
                <input type=\"search\" name=\"search_query\" value=\"{search}\" placeholder=\"Filter issues...\" data-input-action=\"set_search\"/>\
                <select name=\"priority_filter\" data-change-action=\"set_priority_filter\">\
                    <option value=\"\">All priorities</option>\
                    <option value=\"Urgent\"{s_urg}>Urgent</option>\
                    <option value=\"High\"{s_hi}>High</option>\
                    <option value=\"Medium\"{s_med}>Medium</option>\
                    <option value=\"Low\"{s_low}>Low</option>\
                </select>\
            </div>\
        </header>\
        <section class=\"card\">\
            <form class=\"form-inline\" data-action=\"create_issue\">\
                <input type=\"text\" name=\"new_issue_title\" value=\"{new_title}\" placeholder=\"Quick-create issue title...\" required/>\
                <select name=\"new_issue_status\">{status_options}</select>\
                <select name=\"new_issue_priority\">\
                    <option value=\"Medium\">Medium</option>\
                    <option value=\"High\">High</option>\
                    <option value=\"Urgent\">Urgent</option>\
                    <option value=\"Low\">Low</option>\
                </select>\
                <button type=\"submit\" class=\"btn btn-primary\">Add issue</button>\
            </form>\
        </section>\
        <section class=\"board-grid\">{columns}</section>",
        escape_html(&project.project_key),
        escape_html(&project.name),
        escape_html(&project.description),
        search = escape_html(&state.search_query),
        s_urg = if prio_filter == "Urgent" { " selected" } else { "" },
        s_hi = if prio_filter == "High" { " selected" } else { "" },
        s_med = if prio_filter == "Medium" { " selected" } else { "" },
        s_low = if prio_filter == "Low" { " selected" } else { "" },
        new_title = escape_html(state.input("new_issue_title")),
    )
}

fn render_issue_detail(state: &AppState) -> String {
    let Some(issue_id) = state.selected_issue_id.as_deref() else {
        return render_board(state);
    };
    let Some(issue) = state.issues.iter().find(|i| i.id == issue_id) else {
        return render_board(state);
    };

    let mut status_opts = String::new();
    if let Some(proj) = &state.active_project {
        for st in &proj.statuses {
            let sel = if st.id == issue.status_id { " selected" } else { "" };
            status_opts.push_str(&format!(
                "<option value=\"{}\"{sel}>{}</option>",
                escape_html(&st.id),
                escape_html(&st.name)
            ));
        }
    }

    let mut comments_html = String::new();
    for c in &state.comments {
        comments_html.push_str(&format!(
            "<div class=\"comment-item\">\
                <div class=\"row between small muted\"><strong>{}</strong><span>{}</span></div>\
                <p>{}</p>\
            </div>",
            escape_html(&c.author_name),
            escape_html(&c.created_at),
            escape_html(&c.body),
        ));
    }
    if comments_html.is_empty() {
        comments_html.push_str("<p class=\"muted small\">No comments yet.</p>");
    }

    let edit_title = if state.input("edit_issue_title").is_empty() {
        issue.title.as_str()
    } else {
        state.input("edit_issue_title")
    };
    let edit_desc = if state.input("edit_issue_desc").is_empty() {
        issue.description.as_str()
    } else {
        state.input("edit_issue_desc")
    };

    format!(
        "<header class=\"page-header\">\
            <div class=\"row gap-sm\">\
                <button type=\"button\" class=\"btn btn-ghost\" data-action=\"nav_board\">&larr; Back to board</button>\
                <h1>{}</h1>\
            </div>\
            <button type=\"button\" class=\"btn btn-danger btn-sm\" data-action=\"delete_issue\" data-id=\"{id}\">Delete issue</button>\
        </header>\
        <section class=\"card stack\">\
            <form class=\"stack\" data-action=\"update_issue\" data-id=\"{id}\">\
                <label class=\"field\"><span>Title</span><input type=\"text\" name=\"edit_issue_title\" value=\"{title}\" required/></label>\
                <label class=\"field\"><span>Description</span><textarea name=\"edit_issue_desc\" rows=\"5\">{desc}</textarea></label>\
                <div class=\"row gap-sm\">\
                    <label class=\"field\"><span>Status</span><select name=\"edit_issue_status\">{status_opts}</select></label>\
                    <label class=\"field\"><span>Priority</span>\
                        <select name=\"edit_issue_priority\">\
                            <option value=\"Urgent\"{p_u}>Urgent</option>\
                            <option value=\"High\"{p_h}>High</option>\
                            <option value=\"Medium\"{p_m}>Medium</option>\
                            <option value=\"Low\"{p_l}>Low</option>\
                        </select>\
                    </label>\
                </div>\
                <div><button type=\"submit\" class=\"btn btn-primary\">Save changes</button></div>\
            </form>\
        </section>\
        <section class=\"card stack\">\
            <h2>Comments</h2>\
            <div class=\"stack\">{comments_html}</div>\
            <form class=\"stack\" data-action=\"add_comment\" data-id=\"{id}\">\
                <textarea name=\"new_comment_body\" rows=\"3\" placeholder=\"Write a comment...\" required>{comment_val}</textarea>\
                <div><button type=\"submit\" class=\"btn btn-primary\">Post comment</button></div>\
            </form>\
        </section>",
        escape_html(&issue.identifier),
        id = escape_html(&issue.id),
        title = escape_html(edit_title),
        desc = escape_html(edit_desc),
        p_u = if issue.priority == "Urgent" { " selected" } else { "" },
        p_h = if issue.priority == "High" { " selected" } else { "" },
        p_m = if issue.priority == "Medium" { " selected" } else { "" },
        p_l = if issue.priority == "Low" { " selected" } else { "" },
        comment_val = escape_html(state.input("new_comment_body")),
    )
}

fn render_backlog(state: &AppState) -> String {
    let Some(project) = &state.active_project else {
        return render_projects(state);
    };

    let mut sprint_cards = String::new();
    for sp in &state.sprints {
        let mut items = String::new();
        for issue in state
            .issues
            .iter()
            .filter(|i| i.sprint_id.as_deref() == Some(sp.id.as_str()))
        {
            items.push_str(&format!(
                "<li><button type=\"button\" class=\"link-btn\" data-action=\"open_issue\" data-id=\"{}\">{} — {}</button></li>",
                escape_html(&issue.id),
                escape_html(&issue.identifier),
                escape_html(&issue.title),
            ));
        }
        let action_btn = match sp.status.as_str() {
            "planned" => format!(
                "<button type=\"button\" class=\"btn btn-sm btn-primary\" data-action=\"start_sprint\" data-id=\"{}\">Start sprint</button>",
                escape_html(&sp.id)
            ),
            "active" => format!(
                "<button type=\"button\" class=\"btn btn-sm\" data-action=\"complete_sprint\" data-id=\"{}\">Complete sprint</button>",
                escape_html(&sp.id)
            ),
            _ => String::new(),
        };
        sprint_cards.push_str(&format!(
            "<article class=\"card stack\">\
                <div class=\"row between\">\
                    <div><h3>{}</h3><p class=\"small muted\">{}</p></div>\
                    <div class=\"row gap-sm\"><span class=\"badge\">{}</span>{action_btn}</div>\
                </div>\
                <ul class=\"clean-list\">{items}</ul>\
            </article>",
            escape_html(&sp.name),
            escape_html(&sp.goal),
            escape_html(&sp.status),
        ));
    }

    let mut backlog_items = String::new();
    for issue in state.issues.iter().filter(|i| i.sprint_id.is_none()) {
        backlog_items.push_str(&format!(
            "<li><button type=\"button\" class=\"link-btn\" data-action=\"open_issue\" data-id=\"{}\">{} — {}</button> <span class=\"badge {}\">{}</span></li>",
            escape_html(&issue.id),
            escape_html(&issue.identifier),
            escape_html(&issue.title),
            priority_class(&issue.priority),
            escape_html(&issue.priority),
        ));
    }

    format!(
        "<header class=\"page-header\"><h1>{} — Backlog &amp; Sprints</h1></header>\
        <section class=\"card\">\
            <form class=\"form-inline\" data-action=\"create_sprint\">\
                <input type=\"text\" name=\"new_sprint_name\" value=\"{sname}\" placeholder=\"Sprint name (e.g. Sprint 1)\" required/>\
                <input type=\"text\" name=\"new_sprint_goal\" value=\"{sgoal}\" placeholder=\"Sprint goal\"/>\
                <button type=\"submit\" class=\"btn btn-primary\">Create sprint</button>\
            </form>\
        </section>\
        <section class=\"stack\">{sprint_cards}</section>\
        <section class=\"card stack\">\
            <h2>Unassigned Backlog</h2>\
            <ul class=\"clean-list\">{backlog_items}</ul>\
        </section>",
        escape_html(&project.name),
        sname = escape_html(state.input("new_sprint_name")),
        sgoal = escape_html(state.input("new_sprint_goal")),
    )
}

fn render_docs(state: &AppState) -> String {
    let Some(project) = &state.active_project else {
        return render_projects(state);
    };

    let mut doc_list = String::new();
    for doc in &state.docs {
        let active = if state.selected_doc_id.as_deref() == Some(doc.id.as_str()) {
            "nav-item active"
        } else {
            "nav-item"
        };
        doc_list.push_str(&format!(
            "<button type=\"button\" class=\"{active}\" data-action=\"select_doc\" data-id=\"{}\">{}</button>",
            escape_html(&doc.id),
            escape_html(&doc.title),
        ));
    }

    let doc_body = if let Some(doc) = state
        .selected_doc_id
        .as_deref()
        .and_then(|id| state.docs.iter().find(|d| d.id == id))
        .or_else(|| state.docs.first())
    {
        format!(
            "<article class=\"card stack\">\
                <h2>{}</h2>\
                <p class=\"small muted\">Updated {}</p>\
                <pre class=\"doc-content\">{}</pre>\
            </article>",
            escape_html(&doc.title),
            escape_html(&doc.updated_at),
            escape_html(&doc.content),
        )
    } else {
        String::from(
            "<article class=\"card\"><p class=\"muted\">No docs in this project yet.</p></article>",
        )
    };

    format!(
        "<header class=\"page-header\"><h1>{} — Project Docs</h1></header>\
        <section class=\"card\">\
            <form class=\"stack\" data-action=\"create_doc\">\
                <div class=\"form-inline\">\
                    <input type=\"text\" name=\"new_doc_title\" value=\"{dt}\" placeholder=\"Document title\" required/>\
                    <button type=\"submit\" class=\"btn btn-primary\">Create page</button>\
                </div>\
                <textarea name=\"new_doc_content\" rows=\"3\" placeholder=\"Markdown or plain text content...\">{dc}</textarea>\
            </form>\
        </section>\
        <div class=\"docs-grid\">\
            <div class=\"card nav-group\">{doc_list}</div>\
            {doc_body}\
        </div>",
        escape_html(&project.name),
        dt = escape_html(state.input("new_doc_title")),
        dc = escape_html(state.input("new_doc_content")),
    )
}

fn render_system_status(state: &AppState) -> String {
    let body = if let Some(s) = &state.system_status {
        let db_label = if s.db_backend == "mariadb-bridge" {
            "MariaDB (Compatibility Bridge)"
        } else {
            "PostgreSQL"
        };
        format!(
            "<div class=\"grid-cards\">\
                <article class=\"card\">\
                    <h3>API Server</h3>\
                    <p class=\"stat-value\">{status}</p>\
                    <p class=\"small muted\">v{ver} · {env} · up {up}</p>\
                </article>\
                <article class=\"card\">\
                    <h3>{db_label}</h3>\
                    <p class=\"stat-value\">{dbs}</p>\
                    <p class=\"small muted\">{lat} ms · {pool} conns ({idle} idle)</p>\
                </article>\
                <article class=\"card\">\
                    <h3>Cache ({cback})</h3>\
                    <p class=\"stat-value\">{cstat}</p>\
                    <p class=\"small muted\">{ent} entries · {files} files · {hits} hits / {misses} misses · {mem}</p>\
                </article>\
                <article class=\"card\">\
                    <h3>Storage &amp; Realtime</h3>\
                    <p class=\"stat-value\">{store}</p>\
                    <p class=\"small muted\">{subs} active live subscribers</p>\
                </article>\
            </div>",
            status = escape_html(&s.status),
            ver = escape_html(&s.api_version),
            env = escape_html(&s.environment),
            up = format_uptime(s.uptime_seconds),
            dbs = escape_html(&s.db_status),
            lat = s.db_latency_ms,
            pool = s.db_pool_size,
            idle = s.db_idle,
            cback = escape_html(&s.cache_backend),
            cstat = escape_html(&s.cache_status),
            ent = s.cache_entries,
            files = s.cache_file_entries,
            hits = s.cache_hits,
            misses = s.cache_misses,
            mem = format_bytes(s.cache_memory_bytes),
            store = escape_html(&s.storage_backend),
            subs = s.realtime_subscribers,
        )
    } else {
        String::from(
            "<section class=\"card\"><p class=\"muted\">Loading system telemetry...</p></section>",
        )
    };

    format!(
        "<header class=\"page-header\">\
            <div><h1>System &amp; Cache Status</h1><p class=\"muted\">Live diagnostics from /api/v1/system/status</p></div>\
            <button type=\"button\" class=\"btn btn-primary\" data-action=\"refresh_system\">Refresh</button>\
        </header>\
        {body}"
    )
}
