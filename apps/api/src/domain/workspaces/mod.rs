pub mod ai_bot;
pub mod automations;
pub mod avatar;
pub mod configuration;
pub mod dto;
pub mod email;
pub mod handlers;
pub mod import_numbers;
pub mod import_people;
pub mod import_runs;
pub mod import_write;
pub mod integrations;
pub mod jira_adf;
pub mod jira_attachments;
pub mod jira_content;
pub mod jira_source;
pub mod jira_sprints;
pub mod my_work;
pub mod portfolio;
pub mod renumber;
pub mod renumber_plan;
pub mod search;
pub mod sync;
pub mod teams;
pub mod webhooks;

use crate::{common::state::AppState, domain::github::connections};
use axum::{
    routing::{get, post, put},
    Router,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/",
            get(handlers::list_workspaces).post(handlers::create_workspace),
        )
        .route(
            "/{workspace_id}",
            get(handlers::get_workspace)
                .patch(handlers::update_workspace)
                .delete(handlers::delete_workspace),
        )
        .route(
            "/{workspace_id}/avatar",
            post(avatar::upload).delete(avatar::remove).layer(
                axum::extract::DefaultBodyLimit::max(avatar::MAX_BYTES + 65536),
            ),
        )
        .route("/{workspace_id}/avatar/file", get(avatar::download))
        .route(
            "/{workspace_id}/configuration",
            get(configuration::read).put(configuration::publish),
        )
        .route(
            "/{workspace_id}/configuration/history",
            get(configuration::history),
        )
        .route(
            "/{workspace_id}/configuration/validate",
            post(configuration::validate),
        )
        .route(
            "/{workspace_id}/integrations",
            get(integrations::read).put(integrations::save),
        )
        .route(
            "/{workspace_id}/integrations/credential",
            post(integrations::token),
        )
        .route(
            "/{workspace_id}/integrations/events",
            get(integrations::feed),
        )
        .route(
            "/{workspace_id}/integrations/events/{id}/retry",
            post(integrations::retry),
        )
        .route(
            "/{workspace_id}/integrations/github",
            get(connections::list).post(connections::create),
        )
        .route(
            "/{workspace_id}/integrations/github/{id}",
            axum::routing::delete(connections::delete),
        )
        .route(
            "/{workspace_id}/integrations/github/{id}/secret",
            post(connections::renew_secret),
        )
        .route(
            "/{workspace_id}/integrations/github/{id}/token",
            put(connections::put_token).delete(connections::delete_token),
        )
        .route(
            "/{workspace_id}/integrations/github/{id}/webhook",
            axum::routing::delete(connections::delete_webhook),
        )
        .route(
            "/{workspace_id}/integrations/github/{id}/repositories",
            post(connections::refresh),
        )
        .route(
            "/{workspace_id}/integrations/github/{id}/load",
            post(connections::load),
        )
        .route(
            "/{workspace_id}/integrations/github/{id}/repositories/{repository_id}",
            put(connections::choose_repository),
        )
        .route(
            "/{workspace_id}/webhooks",
            get(webhooks::list).post(webhooks::create),
        )
        .route(
            "/{workspace_id}/webhooks/{id}",
            axum::routing::patch(webhooks::update).delete(webhooks::delete),
        )
        .route(
            "/{workspace_id}/automations",
            get(automations::list).post(automations::create),
        )
        .route(
            "/{workspace_id}/automations/executions",
            get(automations::list_executions),
        )
        .route(
            "/{workspace_id}/automations/{id}",
            axum::routing::patch(automations::update).delete(automations::delete),
        )
        .route(
            "/{workspace_id}/integrations/git-webhook",
            post(sync::git_webhook),
        )
        .route(
            "/{workspace_id}/projects/{project}/git-transitions",
            get(sync::git_settings).put(sync::save_git_settings),
        )
        .route("/{workspace_id}/sync/preview", post(sync::preview))
        .route(
            "/{workspace_id}/sync/import",
            post(sync::import_project)
                .layer(axum::extract::DefaultBodyLimit::max(sync::MAX_IMPORT_BYTES)),
        )
        .route(
            "/{workspace_id}/sync/jira/comments",
            post(jira_content::import_comments),
        )
        .route(
            "/{workspace_id}/sync/jira/attachments",
            post(jira_attachments::import_attachments),
        )
        .route(
            "/{workspace_id}/sync/runs",
            get(import_runs::list).post(import_runs::create),
        )
        .route("/{workspace_id}/sync/runs/{run_id}", get(import_runs::get))
        .route(
            "/{workspace_id}/sync/runs/{run_id}/cancel",
            post(import_runs::cancel),
        )
        .route(
            "/{workspace_id}/sync/runs/{run_id}/step",
            post(import_runs::step),
        )
        .route(
            "/{workspace_id}/sync/runs/{run_id}/people",
            get(import_runs::people),
        )
        .route(
            "/{workspace_id}/sync/runs/{run_id}/start",
            post(import_runs::start),
        )
        .route(
            "/{workspace_id}/sync/runs/{run_id}/mapping",
            axum::routing::patch(import_runs::change_mapping),
        )
        .route(
            "/{workspace_id}/sync/runs/{run_id}/report",
            get(import_runs::report),
        )
        .route(
            "/{workspace_id}/sync/runs/{run_id}/retry",
            post(import_runs::retry),
        )
        .route("/{workspace_id}/sync/seed-demo", post(sync::seed_demo))
        .route(
            "/{workspace_id}/projects/{project}/renumber",
            get(renumber::preview).post(renumber::apply),
        )
        .route(
            "/{workspace_id}/teams",
            get(teams::list_teams).post(teams::create_team),
        )
        .route(
            "/{workspace_id}/teams/{team_id}",
            axum::routing::patch(teams::update_team).delete(teams::delete_team),
        )
        .route(
            "/{workspace_id}/teams/{team_id}/members",
            get(teams::list_team_members).post(teams::add_team_member),
        )
        .route(
            "/{workspace_id}/teams/{team_id}/members/{member_id}",
            axum::routing::delete(teams::remove_team_member),
        )
        .route("/{workspace_id}/email", get(email::read).put(email::save))
        .route("/{workspace_id}/email/test", post(email::send_test))
        .route(
            "/{workspace_id}/ai-bot",
            get(ai_bot::read).put(ai_bot::save),
        )
        .route("/{workspace_id}/ai-bot/status", get(ai_bot::status))
        .route("/{workspace_id}/ai-bot/test", post(ai_bot::test_connection))
        .route(
            "/{workspace_id}/ai-bot/issues/{issue_id}/assist",
            post(ai_bot::assist_issue),
        )
        .route(
            "/{workspace_id}/ai-bot/draft-release-notes",
            post(ai_bot::draft_release_notes),
        )
        .route("/{workspace_id}/portfolio", get(portfolio::get_portfolio))
        .route(
            "/{workspace_id}/configuration/preview",
            post(configuration::preview),
        )
        .route(
            "/{workspace_id}/configuration/export",
            get(configuration::export),
        )
        .route("/{workspace_id}/search", get(search::search))
        .route("/{workspace_id}/my-work", get(my_work::list))
        .route("/{workspace_id}/members", get(handlers::list_members))
        .route(
            "/{workspace_id}/members/{user_id}",
            axum::routing::delete(handlers::remove_member).patch(handlers::update_member_role),
        )
        .route(
            "/{workspace_id}/transfer-ownership",
            post(handlers::transfer_ownership),
        )
        .route("/{workspace_id}/invitations", post(handlers::invite_member))
}

pub fn invitation_routes() -> Router<AppState> {
    Router::new()
        .route("/{invitation_id}/accept", post(handlers::accept_invitation))
        .route(
            "/{invitation_id}/decline",
            post(handlers::decline_invitation),
        )
}
