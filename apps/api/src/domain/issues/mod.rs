pub mod attachments;
mod automation;
pub mod bulk;
pub mod deadlines;
pub mod dto;
pub mod handlers;
pub mod interactions;
pub mod key_history;
pub mod live;
pub mod relations;
pub mod report;
mod tracking;

use crate::common::state::AppState;
use crate::domain::development::{corrections, read};
use axum::{
    routing::{delete, get, post},
    Router,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/{issue_id}",
            get(handlers::get_issue)
                .patch(handlers::update_issue)
                .delete(handlers::delete_issue),
        )
        .route(
            "/{issue_id}/attachments",
            get(attachments::list).post(attachments::upload).layer(
                axum::extract::DefaultBodyLimit::max(attachments::MAX_BYTES + 65536),
            ),
        )
        .route(
            "/{issue_id}/attachments/{id}",
            get(attachments::download).delete(attachments::remove),
        )
        .route("/{issue_id}/reorder", post(handlers::reorder_issue))
        .route("/{issue_id}/relations", get(relations::get_relations))
        .route("/{issue_id}/automation", get(automation::list_executions))
        .route("/{issue_id}/time", get(tracking::read))
        .route(
            "/{issue_id}/time/estimate",
            axum::routing::put(tracking::set_estimate),
        )
        .route("/{issue_id}/time/start", post(tracking::start))
        .route("/{issue_id}/time/stop", post(tracking::stop))
        .route("/{issue_id}/links", post(relations::add_link))
        .route(
            "/{issue_id}/links/{link_id}",
            delete(relations::remove_link),
        )
        .route(
            "/{issue_id}/subtasks/{subtask_id}",
            delete(relations::remove_subtask),
        )
        .route(
            "/{issue_id}/interactions",
            get(interactions::get_interactions),
        )
        .route(
            "/{issue_id}/watch",
            post(interactions::watch).delete(interactions::unwatch),
        )
        .route(
            "/{issue_id}/vote",
            post(interactions::vote).delete(interactions::unvote),
        )
        .route("/{issue_id}/clone", post(interactions::clone_issue))
        .route("/{issue_id}/move", post(interactions::move_issue))
        .route("/{issue_id}/development", get(read::get))
        .route(
            "/{issue_id}/development/corrections",
            axum::routing::put(corrections::put).delete(corrections::delete),
        )
        .route("/{issue_id}/development/live", get(read::live))
}

pub fn project_routes() -> Router<AppState> {
    Router::new()
        .route("/{project_id}/deadlines", get(deadlines::list))
        .route("/{project_id}/report", get(report::report))
        .route("/{project_id}/reports/velocity", get(report::velocity))
        .route(
            "/{project_id}/reports/created-vs-resolved",
            get(report::created_vs_resolved),
        )
        .route("/{project_id}/live", get(live::board))
        .route("/{project_id}/issue-counts", get(handlers::issue_counts))
        .route(
            "/{project_id}/issues/bulk",
            axum::routing::patch(bulk::bulk_update_issues),
        )
        .route(
            "/{project_id}/issues",
            get(handlers::list_project_issues).post(handlers::create_issue),
        )
}
