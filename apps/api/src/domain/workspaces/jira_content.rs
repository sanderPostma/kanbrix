//! Shared helpers for reading issue content (comments, ...) from Jira Cloud.

/// Credentials for a Jira request: basic auth when an email is set, else bearer.
pub struct JiraAuth<'a> {
    pub email: Option<&'a str>,
    pub token: &'a str,
}

/// Starts a GET request to Jira with authentication and `Accept: application/json`.
/// Callers can override the `Accept` header on the returned builder.
pub(crate) fn jira_get(
    client: &reqwest::Client,
    url: &str,
    auth: &JiraAuth,
) -> reqwest::RequestBuilder {
    let builder = client.get(url).header("Accept", "application/json");
    match auth.email.map(str::trim).filter(|s| !s.is_empty()) {
        Some(mail) => builder.basic_auth(mail, Some(auth.token)),
        None => builder.bearer_auth(auth.token),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn jira_get_uses_basic_auth_with_email_else_bearer() {
        let client = reqwest::Client::new();
        let basic = jira_get(
            &client,
            "https://example.atlassian.net/x",
            &JiraAuth {
                email: Some(" jane@example.test "),
                token: "tok",
            },
        )
        .build()
        .unwrap();
        let value = basic.headers()["authorization"].to_str().unwrap();
        assert!(value.starts_with("Basic "));
        assert_eq!(basic.headers()["accept"], "application/json");
        let bearer = jira_get(
            &client,
            "https://example.atlassian.net/x",
            &JiraAuth {
                email: Some("  "),
                token: "tok",
            },
        )
        .build()
        .unwrap();
        assert_eq!(bearer.headers()["authorization"], "Bearer tok");
    }
}
