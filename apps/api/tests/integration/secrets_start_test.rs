use super::support::{start_api_with, REACHED_DATABASE};

const NAME: &str = "SECRETS_ENCRYPTION_KEY";
const KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

#[tokio::test]
async fn the_api_does_not_start_with_a_malformed_secrets_key() {
    let (malformed, good) = tokio::join!(
        start_api_with(&[(NAME, "hunter2-is-not-a-key")], None),
        start_api_with(&[(NAME, KEY)], None),
    );
    assert!(malformed.contains(NAME), "{malformed}");
    assert!(!malformed.contains("hunter2"), "{malformed}");
    assert!(!malformed.contains(REACHED_DATABASE), "{malformed}");
    assert!(good.contains(REACHED_DATABASE), "{good}");
}

#[tokio::test]
async fn the_api_warns_when_a_broken_env_file_may_hide_the_secrets_key() {
    // Reading stops at the first broken line, so the key below it is never seen.
    let broken = format!("SYSTEM_EMAIL_API_KEY=not for the log\n{NAME}={KEY}\n");
    // Set, so that the broken file does not stop the start.
    let registration = ("AUTH_ALLOW_REGISTRATION", "true");
    let (without, with) = ([registration], [registration, (NAME, KEY)]);
    let (hidden, set_in_environment, no_key) = tokio::join!(
        start_api_with(&without, Some(&broken)),
        start_api_with(&with, Some(&broken)),
        start_api_with(&without, Some("AUTH_ALLOW_REGISTRATION=true\n")),
    );
    assert!(hidden.contains(NAME), "{hidden}");
    assert!(hidden.contains(".env"), "{hidden}");
    assert!(!hidden.contains("not for the log"), "{hidden}");
    assert!(!hidden.contains(KEY), "{hidden}");
    for stderr in [&hidden, &set_in_environment, &no_key] {
        assert!(stderr.contains(REACHED_DATABASE), "{stderr}");
    }
    for stderr in [set_in_environment, no_key] {
        assert!(!stderr.contains(NAME), "{stderr}");
    }
}
