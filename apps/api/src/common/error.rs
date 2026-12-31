use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub error: ErrorDetails,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ErrorDetails {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

/// The code of the conflict when a column of the mapping of an import run is gone from the
/// destination.
pub const IMPORT_COLUMN_MISSING: &str = "IMPORT_COLUMN_MISSING";

/// The code of the conflict when an import run is started again with other choices for the numbers
/// or the sprints than its first start made.
pub const IMPORT_OPTIONS_FIXED: &str = "IMPORT_OPTIONS_FIXED";

/// The code of the conflict when the destination of an import run was archived.
pub const IMPORT_PROJECT_ARCHIVED: &str = "IMPORT_PROJECT_ARCHIVED";

#[derive(Error, Debug)]
pub enum AppError {
    #[error("Authentication service is busy")]
    AuthBusy,

    #[error("Authentication required")]
    Unauthorized(String),

    #[error("Forbidden: insufficient permissions")]
    Forbidden(String),

    #[error("Resource not found")]
    NotFound(String),

    #[error("Bad request: {0}")]
    BadRequest(String),

    #[error("Conflict: {0}")]
    Conflict(String),

    /// A conflict with a code of its own, for a client that tells it from other conflicts.
    #[error("Conflict: {1}")]
    CodedConflict(&'static str, String),

    /// The import run was stopped, or the unit that writes lost its claim: nothing is written.
    #[error("The import was stopped")]
    ImportStopped,

    #[error("Validation failed")]
    ValidationError(String),

    #[error("Internal database error")]
    DatabaseError(#[from] sqlx::Error),

    #[error("Internal server error")]
    Internal(String),

    /// The import source refused the credentials (HTTP 401 or 403). Its own text is never passed on.
    #[error("The source rejected the credentials")]
    SourceCredentials,

    /// The import source timed out, could not be reached or failed (5xx).
    #[error("The source is unavailable")]
    SourceUnavailable,

    #[error("Password hashing error")]
    PasswordHashError(String),

    /// Something that Kanbrix asks does not answer now.
    #[error("Unavailable: {0}")]
    Unavailable(String),

    #[error("Rate limited")]
    /// `retry_after_secs` is `None` when the upstream sent no `Retry-After`; the
    /// response then carries no header so the client picks its own backoff.
    RateLimited { retry_after_secs: Option<u64> },
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, code, message) = match &self {
            AppError::AuthBusy => (
                StatusCode::TOO_MANY_REQUESTS,
                "AUTH_BUSY",
                "Please retry shortly".into(),
            ),
            AppError::DatabaseError(sqlx::Error::Database(e))
                if e.constraint() == Some("issue_transition") =>
            {
                (
                    StatusCode::BAD_REQUEST,
                    "INVALID_TRANSITION",
                    "This workflow does not allow that transition".into(),
                )
            }
            AppError::DatabaseError(sqlx::Error::Database(e))
                if matches!(
                    e.constraint(),
                    Some(
                        "issue_status_scope"
                            | "issue_parent_scope"
                            | "issue_sprint_scope"
                            | "issue_assignee_scope"
                            | "issues_status_id_fkey"
                            | "issues_sprint_id_fkey"
                            | "issues_parent_issue_id_fkey"
                            | "issues_assignee_id_fkey"
                    )
                ) =>
            {
                (
                    StatusCode::BAD_REQUEST,
                    "INVALID_ISSUE_REFERENCE",
                    "Invalid issue assignment or project reference".into(),
                )
            }
            // Both are 400, like other Jira failures, so that the web client does not take
            // them for a Kanbrix sign-out.
            AppError::SourceCredentials => (
                StatusCode::BAD_REQUEST,
                "SOURCE_CREDENTIALS",
                "The source did not accept the credentials. Check the email, the API token and that the account may browse the project.".into(),
            ),
            AppError::SourceUnavailable => (
                StatusCode::BAD_REQUEST,
                "SOURCE_UNAVAILABLE",
                "The source could not be reached or did not answer in time. Try again in a moment.".into(),
            ),
            AppError::Unauthorized(msg) => (StatusCode::UNAUTHORIZED, "UNAUTHORIZED", msg.clone()),
            AppError::Forbidden(msg) => (StatusCode::FORBIDDEN, "FORBIDDEN", msg.clone()),
            AppError::NotFound(msg) => (StatusCode::NOT_FOUND, "NOT_FOUND", msg.clone()),
            AppError::BadRequest(msg) => (StatusCode::BAD_REQUEST, "BAD_REQUEST", msg.clone()),
            AppError::Conflict(msg) => (StatusCode::CONFLICT, "CONFLICT", msg.clone()),
            AppError::CodedConflict(code, msg) => (StatusCode::CONFLICT, *code, msg.clone()),
            AppError::ImportStopped => (
                StatusCode::CONFLICT,
                "IMPORT_STOPPED",
                "The import was stopped".into(),
            ),
            AppError::Unavailable(msg) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "SERVICE_UNAVAILABLE",
                msg.clone(),
            ),
            AppError::ValidationError(msg) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "VALIDATION_ERROR",
                msg.clone(),
            ),
            AppError::DatabaseError(err) => {
                tracing::error!("Database query failed: {:?}", err);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "DATABASE_ERROR",
                    "A database error occurred".to_string(),
                )
            }
            AppError::PasswordHashError(err) => {
                tracing::error!("Argon2 hashing error: {}", err);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "CRYPTO_ERROR",
                    "Internal cryptography error".to_string(),
                )
            }
            AppError::Internal(msg) => {
                tracing::error!("Internal error: {}", msg);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "INTERNAL_ERROR",
                    "An unexpected error occurred".to_string(),
                )
            }
            AppError::RateLimited { retry_after_secs } => {
                let body = Json(ErrorResponse {
                    error: ErrorDetails {
                        code: "RATE_LIMITED".to_string(),
                        message: "The upstream service is rate limiting requests".to_string(),
                        details: None,
                    },
                });
                let mut response = (StatusCode::TOO_MANY_REQUESTS, body).into_response();
                if let Some(secs) = retry_after_secs {
                    response
                        .headers_mut()
                        .insert(axum::http::header::RETRY_AFTER, (*secs).into());
                }
                return response;
            }
        };

        let body = Json(ErrorResponse {
            error: ErrorDetails {
                code: code.to_string(),
                message,
                details: None,
            },
        });

        (status, body).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    async fn answer(error: AppError) -> (StatusCode, serde_json::Value) {
        let response = error.into_response();
        let status = response.status();
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn a_conflict_with_a_code_of_its_own_keeps_its_message_and_is_a_409() {
        for code in [
            IMPORT_COLUMN_MISSING,
            IMPORT_OPTIONS_FIXED,
            IMPORT_PROJECT_ARCHIVED,
        ] {
            let (status, body) = answer(AppError::CodedConflict(code, "Say it.".into())).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(body["error"]["code"], code);
            assert_eq!(body["error"]["message"], "Say it.");
        }
        let (status, body) = answer(AppError::Conflict("Say it.".into())).await;
        assert_eq!(
            (status, body["error"]["code"].as_str()),
            (StatusCode::CONFLICT, Some("CONFLICT"))
        );
    }

    #[tokio::test]
    async fn a_stopped_import_is_a_409_with_its_own_code() {
        let (status, body) = answer(AppError::ImportStopped).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "IMPORT_STOPPED");
    }
}
