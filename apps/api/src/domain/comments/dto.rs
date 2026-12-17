use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::Validate;

/// Maximum comment length in characters, matching the previous `length(max = 10000)` rule.
pub const MAX_COMMENT_BODY_CHARS: usize = 10_000;

/// Reports an over-long comment as too long. A single `length(min, max)` rule shares one
/// message, which told users that an over-long comment "cannot be empty".
fn validate_comment_length(body: &str) -> Result<(), validator::ValidationError> {
    if body.chars().count() > MAX_COMMENT_BODY_CHARS {
        return Err(validator::ValidationError::new("too_long").with_message(
            format!("Comment is too long (maximum {MAX_COMMENT_BODY_CHARS} characters)").into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize, Validate, ToSchema)]
pub struct CreateCommentRequest {
    #[validate(
        length(min = 1, message = "Comment body cannot be empty"),
        custom(function = "validate_comment_length")
    )]
    pub body: String,
}

#[derive(Debug, Deserialize, Validate, ToSchema)]
pub struct UpdateCommentRequest {
    #[validate(
        length(min = 1, message = "Comment body cannot be empty"),
        custom(function = "validate_comment_length")
    )]
    pub body: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CommentResponse {
    pub id: Uuid,
    pub issue_id: Uuid,
    pub author_id: Uuid,
    pub author_name: String,
    pub author_avatar_url: Option<String>,
    pub body: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::{CreateCommentRequest, UpdateCommentRequest};
    use validator::Validate;

    /// A rich-text comment just over the limit, like one carrying an inline image.
    fn oversized_body() -> String {
        format!(
            "<p><img src=\"data:image/png;base64,{}\"></p>",
            "A".repeat(super::MAX_COMMENT_BODY_CHARS)
        )
    }

    #[test]
    fn empty_comment_is_rejected_as_empty() {
        let err = CreateCommentRequest {
            body: String::new(),
        }
        .validate()
        .unwrap_err();
        assert!(err.to_string().contains("cannot be empty"), "{err}");
    }

    #[test]
    fn oversized_comment_is_rejected_as_too_long_not_empty() {
        let body = oversized_body();
        let err = CreateCommentRequest { body: body.clone() }
            .validate()
            .unwrap_err();
        assert!(err.to_string().contains("too long"), "{err}");
        assert!(!err.to_string().contains("empty"), "{err}");
        let err = UpdateCommentRequest { body }.validate().unwrap_err();
        assert!(err.to_string().contains("too long"), "{err}");
    }
}
