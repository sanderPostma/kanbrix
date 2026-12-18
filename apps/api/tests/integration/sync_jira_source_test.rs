//! `JiraSource` against the mock Jira on 127.0.0.1 (no database, no real Jira).

use super::support::mock_jira::{
    comment_id, issue_id, MockJira, EMAIL, LEAK, PROJECT_ID, SPRINT_FIELD, TOKEN,
};
use kanbrix_api::domain::workspaces::jira_content::JiraFetchError;
use kanbrix_api::domain::workspaces::jira_source::{Detail, EmbeddedComments, JiraApi};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::Duration;

const BULK: &str = "POST /rest/api/3/issue/bulkfetch";
const CLOUD_SEARCH: &str = "POST /rest/api/3/search/jql";
const SERVER_SEARCH: &str = "POST /rest/api/2/search";

fn ids(numbers: impl IntoIterator<Item = u64>) -> Vec<String> {
    numbers.into_iter().map(issue_id).collect()
}

fn last_body(mock: &MockJira, route: &str) -> Value {
    let seen = mock
        .requests()
        .into_iter()
        .rfind(|seen| seen.route == route)
        .unwrap_or_else(|| panic!("no {route} request"));
    serde_json::from_str(&seen.body).unwrap()
}

fn field_names(body: &Value) -> HashSet<String> {
    body["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap().to_string())
        .collect()
}

// ---- project and count ------------------------------------------------------

#[tokio::test]
async fn project_is_read_and_falls_back_to_api_v2() {
    let mock = MockJira::new(5).await;
    let project = mock.source(JiraApi::Cloud).project("KEY").await.unwrap();
    assert_eq!(project.api_version, 3);
    assert_eq!(project.project_id.as_deref(), Some(PROJECT_ID));
    assert_eq!(project.project_key, "KEY");
    assert_eq!(project.project_name, "Example project");
    assert_eq!(
        project.source_id,
        format!("jira:{}:{PROJECT_ID}", mock.base())
    );

    mock.set(|s| s.cloud = false);
    let project = mock.source(JiraApi::Cloud).project("KEY").await.unwrap();
    assert_eq!(project.api_version, 2);

    let missing = mock.source(JiraApi::Cloud).project("NOPE").await;
    assert!(
        matches!(missing, Err(JiraFetchError::Http(404, _))),
        "{missing:?}"
    );
}

#[tokio::test]
async fn count_is_the_approximate_count_on_cloud_and_the_total_on_server() {
    let mock = MockJira::new(1_234).await;
    assert_eq!(
        mock.source(JiraApi::Cloud).count(PROJECT_ID).await.unwrap(),
        1_234
    );
    mock.set(|s| s.cloud = false);
    assert_eq!(
        mock.source(JiraApi::Server)
            .count(PROJECT_ID)
            .await
            .unwrap(),
        1_234
    );
}

// ---- list_ids -----------------------------------------------------------------

#[tokio::test]
async fn list_ids_reads_every_page() {
    let mock = MockJira::new(12_000).await;
    let source = mock.source(JiraApi::Cloud);
    let mut all = Vec::new();
    let mut pages = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = source
            .list_ids(PROJECT_ID, cursor.as_deref())
            .await
            .unwrap();
        pages.push(page.ids.len());
        all.extend(page.ids);
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(pages, [5_000, 5_000, 2_000]);
    assert_eq!(all.len(), 12_000);
    assert_eq!(
        all.iter().collect::<HashSet<_>>().len(),
        12_000,
        "no repeats"
    );
    // Newest first: `ORDER BY key DESC`.
    assert_eq!(all[0], issue_id(12_000));
    assert_eq!(all[11_999], issue_id(1));
    assert_eq!(mock.route_count(CLOUD_SEARCH), 3);

    let first = mock.requests().remove(0);
    let body: Value = serde_json::from_str(&first.body).unwrap();
    assert_eq!(
        body["jql"],
        format!("project = {PROJECT_ID} ORDER BY key DESC")
    );
    assert_eq!(body["fields"], json!(["id"]));
    assert_eq!(body["maxResults"], 5_000);
    assert!(body.get("nextPageToken").is_none());
    let second: Value = serde_json::from_str(&mock.requests()[1].body).unwrap();
    assert!(second["nextPageToken"].is_string());
    // Basic authentication with the login email.
    assert!(first.authorization.unwrap().starts_with("Basic "));
}

#[tokio::test]
async fn list_ids_follows_a_smaller_page_cap_without_loss() {
    let mock = MockJira::new(3_500).await;
    mock.set(|s| s.cloud_page_cap = 1_000);
    let source = mock.source(JiraApi::Cloud);
    let mut all = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = source
            .list_ids(PROJECT_ID, cursor.as_deref())
            .await
            .unwrap();
        all.extend(page.ids);
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(all.len(), 3_500);
    assert_eq!(mock.route_count(CLOUD_SEARCH), 4);
}

#[tokio::test]
async fn an_empty_page_with_a_token_is_not_the_end() {
    let mock = MockJira::new(30).await;
    mock.set(|s| {
        s.cloud_page_cap = 10;
        s.empty_page_at = Some(10);
    });
    let source = mock.source(JiraApi::Cloud);
    let mut seen = HashSet::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let page = source
            .list_ids(PROJECT_ID, cursor.as_deref())
            .await
            .unwrap();
        seen.extend(page.ids);
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), 30);
}

#[tokio::test]
async fn is_last_ends_a_cloud_listing_even_when_a_token_comes_with_it() {
    let mock = MockJira::new(30).await;
    mock.set(|s| {
        s.cloud_page_cap = 10;
        s.token_on_last_page = true;
    });
    let source = mock.source(JiraApi::Cloud);
    let mut seen = HashSet::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let page = source
            .list_ids(PROJECT_ID, cursor.as_deref())
            .await
            .unwrap();
        pages += 1;
        seen.extend(page.ids);
        cursor = page.next;
        if cursor.is_none() || pages > 10 {
            break;
        }
    }
    assert_eq!((seen.len(), pages), (30, 3));
    assert_eq!(cursor, None);
    assert_eq!(mock.route_count(CLOUD_SEARCH), 3);
}

#[tokio::test]
async fn expired_page_token_is_reported_only_when_a_cursor_was_sent() {
    let mock = MockJira::new(50).await;
    let source = mock.source(JiraApi::Cloud);
    // A real first page gives a token; Jira then refuses it.
    mock.set(|s| s.cloud_page_cap = 20);
    let cursor = source
        .list_ids(PROJECT_ID, None)
        .await
        .unwrap()
        .next
        .expect("a second page");
    mock.set(|s| s.expire_page_tokens = true);
    let expired = source.list_ids(PROJECT_ID, Some(&cursor)).await;
    assert!(
        matches!(expired, Err(JiraFetchError::ExpiredCursor)),
        "{expired:?}"
    );

    // The same 400 without a cursor is an ordinary error, not an expired cursor.
    mock.set(|s| s.search_400 = true);
    let plain = source.list_ids(PROJECT_ID, None).await;
    assert!(
        matches!(plain, Err(JiraFetchError::Http(400, _))),
        "{plain:?}"
    );
}

#[tokio::test]
async fn server_listing_uses_start_at_and_the_page_size_it_got() {
    let mock = MockJira::new(230).await;
    mock.set(|s| {
        s.cloud = false;
        s.server_page_cap = 50;
    });
    let source = mock.source(JiraApi::Server);
    let mut all = Vec::new();
    let mut cursors = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = source
            .list_ids(PROJECT_ID, cursor.as_deref())
            .await
            .unwrap();
        assert_eq!(page.total, Some(230));
        all.extend(page.ids);
        match page.next {
            Some(next) => {
                cursors.push(next.clone());
                cursor = Some(next);
            }
            None => break,
        }
    }
    assert_eq!(all.len(), 230);
    assert_eq!(all.iter().collect::<HashSet<_>>().len(), 230);
    assert_eq!(all[0], issue_id(230));
    // The cursor is the next startAt as text, advanced by what Jira returned.
    assert_eq!(cursors, ["50", "100", "150", "200"]);
    assert_eq!(mock.route_count(SERVER_SEARCH), 5);
    let body: Value = serde_json::from_str(&mock.requests()[1].body).unwrap();
    assert_eq!(body["startAt"], 50);
    assert_eq!(
        body["jql"],
        format!("project = {PROJECT_ID} ORDER BY key DESC")
    );
}

// ---- fetch --------------------------------------------------------------------

#[tokio::test]
async fn cloud_fetch_returns_items_shaped_like_the_preview() {
    let mock = MockJira::new(100).await;
    let batch = mock
        .source(JiraApi::Cloud)
        .fetch(&ids([5, 6]), Detail::Full, None)
        .await
        .unwrap();
    assert!(batch.retriable.is_empty());
    assert_eq!(batch.issues.len(), 2);
    let five = batch
        .issues
        .iter()
        .find(|i| i.source_id == issue_id(5))
        .unwrap();
    assert_eq!(five.item.external_id, "KEY-5");
    assert_eq!(five.item.title, "Issue 5");
    assert_eq!(
        five.item.description.as_deref(),
        Some("<p>Description of KEY-5</p>")
    );
    assert_eq!(five.item.issue_type, "feature");
    assert_eq!(five.item.priority, "medium");
    assert_eq!(five.item.status, "Done");
    assert_eq!(five.item.labels, ["backend", "urgent"]);
    assert_eq!(five.item.reporter.as_ref().unwrap().account_id, "acc-0");
    assert_eq!(
        five.item.reporter.as_ref().unwrap().email.as_deref(),
        Some("user0@example.test")
    );
    assert_eq!(
        five.item
            .assignee
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .account_id,
        "acc-1"
    );
    assert!(five.item.attachments.is_empty());
    // Issue 6 has two files with one name.
    let six = batch
        .issues
        .iter()
        .find(|i| i.source_id == issue_id(6))
        .unwrap();
    let files: Vec<_> = six
        .item
        .attachments
        .iter()
        .map(|a| a.filename.as_str())
        .collect();
    assert_eq!(files, ["image.png", "image.png"]);
    assert_ne!(six.item.attachments[0].id, six.item.attachments[1].id);
    // A hidden email stays hidden; an unassigned issue stays unassigned.
    let four = mock
        .source(JiraApi::Cloud)
        .fetch(&ids([4]), Detail::Full, None)
        .await
        .unwrap();
    assert!(four.issues[0].item.assignee.as_ref().unwrap().is_none());
    let hidden = mock
        .source(JiraApi::Cloud)
        .fetch(&ids([1]), Detail::Full, None)
        .await
        .unwrap();
    assert_eq!(hidden.issues[0].item.reporter.as_ref().unwrap().email, None);
}

#[tokio::test]
async fn scan_asks_for_less_than_full() {
    let mock = MockJira::new(100).await;
    let source = mock.source(JiraApi::Cloud);
    let scan = source.fetch(&ids([5]), Detail::Scan, None).await.unwrap();
    let fields = field_names(&last_body(&mock, BULK));
    let expected: HashSet<String> = [
        "summary",
        "issuetype",
        "status",
        "reporter",
        "assignee",
        "attachment",
        "comment",
        "project",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(fields, expected);
    assert_eq!(scan.issues[0].item.description, None);
    assert!(matches!(
        scan.issues[0].comments,
        EmbeddedComments::NotRequested
    ));

    source.fetch(&ids([5]), Detail::Full, None).await.unwrap();
    let full = field_names(&last_body(&mock, BULK));
    assert!(full.is_superset(&expected));
    assert_eq!(
        full.difference(&expected).cloned().collect::<HashSet<_>>(),
        ["description", "priority", "labels"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    );
    let body = last_body(&mock, BULK);
    assert_eq!(body["issueIdsOrKeys"], json!([issue_id(5)]));
}

#[tokio::test]
async fn scan_reports_the_people_in_embedded_comments() {
    let mock = MockJira::new(100).await;
    // Issue 13 has three comments, written by acc-4, acc-0 and acc-1; the one
    // by acc-0 is restricted, so acc-0 is not listed.
    let batch = mock
        .source(JiraApi::Cloud)
        .fetch(&ids([13]), Detail::Scan, None)
        .await
        .unwrap();
    let authors: Vec<&str> = batch.issues[0]
        .comment_authors
        .iter()
        .map(|p| p.account_id.as_str())
        .collect();
    assert_eq!(authors, ["acc-4", "acc-1"]);
}

#[tokio::test]
async fn scan_leaves_out_authors_of_restricted_comments_and_internal_notes() {
    let mock = MockJira::new(100).await;
    mock.set(|s| {
        // Issue 7: comment 1 by acc-3, comment 2 by acc-4.
        s.internal_notes.insert((7, 2));
    });
    let source = mock.source(JiraApi::Cloud);
    // Issue 13: comment 2 is restricted and written by acc-0 alone.
    let batch = source
        .fetch(&ids([13, 7]), Detail::Scan, None)
        .await
        .unwrap();
    let authors = |n: u64| -> Vec<&str> {
        batch
            .issues
            .iter()
            .find(|issue| issue.source_id == issue_id(n))
            .unwrap()
            .comment_authors
            .iter()
            .map(|p| p.account_id.as_str())
            .collect()
    };
    assert_eq!(authors(13), ["acc-4", "acc-1"]);
    assert_eq!(authors(7), ["acc-3"]);
}

#[tokio::test]
async fn an_internal_note_in_the_embedded_list_comes_back_as_a_restricted_comment() {
    let mock = MockJira::new(100).await;
    mock.set(|s| {
        s.internal_notes.insert((7, 2));
    });
    let batch = mock
        .source(JiraApi::Cloud)
        .fetch(&ids([7, 8]), Detail::Full, None)
        .await
        .unwrap();
    let EmbeddedComments::Complete(thread) = &batch.issues[0].comments else {
        panic!("the embedded list of issue 7 is complete");
    };
    let restricted: Vec<bool> = thread.iter().map(|comment| comment.restricted).collect();
    assert_eq!(restricted, [false, true]);
    assert!(thread[1].author.is_none() && thread[1].body_html.is_none());
    assert!(matches!(
        batch.issues[1].comments,
        EmbeddedComments::Complete(_)
    ));
}

#[tokio::test]
async fn fetched_issues_carry_their_project_id() {
    let mock = MockJira::new(100).await;
    mock.set(|s| {
        s.moved.insert(6);
    });
    for api in [JiraApi::Cloud, JiraApi::Server] {
        mock.set(|s| s.cloud = api == JiraApi::Cloud);
        let batch = mock
            .source(api)
            .fetch(&ids([5, 6]), Detail::Scan, None)
            .await
            .unwrap();
        let projects: Vec<Option<&str>> = batch
            .issues
            .iter()
            .map(|issue| issue.project_id.as_deref())
            .collect();
        assert_eq!(projects, [Some(PROJECT_ID), Some("10001")], "{api:?}");
    }
    mock.set(|s| {
        s.cloud = true;
        s.omit_project = true;
    });
    let batch = mock
        .source(JiraApi::Cloud)
        .fetch(&ids([5]), Detail::Scan, None)
        .await
        .unwrap();
    assert_eq!(batch.issues[0].project_id, None);
}

#[tokio::test]
async fn embedded_comments_are_complete_only_below_20() {
    let mock = MockJira::new(2_000).await;
    let source = mock.source(JiraApi::Cloud);
    // 19 comments, 20, 21, 1,200 and none.
    let batch = source
        .fetch(&ids([19, 20, 21, 500, 5]), Detail::Full, None)
        .await
        .unwrap();
    let kind = |n: u64| {
        let issue = batch
            .issues
            .iter()
            .find(|i| i.source_id == issue_id(n))
            .unwrap();
        match &issue.comments {
            EmbeddedComments::Complete(list) => format!("complete {}", list.len()),
            EmbeddedComments::NeedsFetch => "needs fetch".to_string(),
            EmbeddedComments::NotRequested => "not requested".to_string(),
        }
    };
    assert_eq!(kind(19), "complete 19");
    assert_eq!(kind(20), "needs fetch", "exactly 20 may be cut short");
    assert_eq!(kind(21), "needs fetch");
    assert_eq!(kind(500), "needs fetch");
    assert_eq!(kind(5), "complete 0");

    // A reported total above the list, or no total at all, is not complete either.
    mock.set(|s| s.comment_total_override = Some(50));
    let lying = source.fetch(&ids([8]), Detail::Full, None).await.unwrap();
    assert!(matches!(
        lying.issues[0].comments,
        EmbeddedComments::NeedsFetch
    ));
    mock.set(|s| {
        s.comment_total_override = None;
        s.omit_comment_total = true;
    });
    let silent = source
        .fetch(&ids([8, 20]), Detail::Full, None)
        .await
        .unwrap();
    let by = |n: u64| {
        silent
            .issues
            .iter()
            .find(|i| i.source_id == issue_id(n))
            .unwrap()
    };
    assert!(matches!(by(8).comments, EmbeddedComments::NeedsFetch));
    assert!(matches!(by(20).comments, EmbeddedComments::NeedsFetch));
}

#[tokio::test]
async fn restricted_flag_survives_bulk_fetch() {
    let mock = MockJira::new(100).await;
    // Issue 13: its second comment is restricted.
    let batch = mock
        .source(JiraApi::Cloud)
        .fetch(&ids([13]), Detail::Full, None)
        .await
        .unwrap();
    let EmbeddedComments::Complete(comments) = &batch.issues[0].comments else {
        panic!("expected complete comments");
    };
    let flags: Vec<(String, bool)> = comments
        .iter()
        .map(|c| (c.id.clone(), c.restricted))
        .collect();
    assert_eq!(
        flags,
        [
            (comment_id(13, 1), false),
            (comment_id(13, 2), true),
            (comment_id(13, 3), false)
        ]
    );
    assert_eq!(
        comments[0].body_html.as_deref(),
        Some("<p>Comment 1 of KEY-13</p>")
    );
}

#[tokio::test]
async fn retriable_issue_errors_are_reported() {
    let mock = MockJira::new(100).await;
    mock.set(|s| {
        s.retriable.insert(5);
    });
    let batch = mock
        .source(JiraApi::Cloud)
        .fetch(&ids([4, 5, 6]), Detail::Full, None)
        .await
        .unwrap();
    let got: Vec<&str> = batch.issues.iter().map(|i| i.source_id.as_str()).collect();
    assert_eq!(got, [issue_id(4), issue_id(6)]);
    assert_eq!(batch.retriable, [issue_id(5)]);
}

#[tokio::test]
async fn ids_jira_does_not_return_are_absent() {
    let mock = MockJira::new(100).await;
    mock.set(|s| {
        s.deleted.insert(5);
        s.moved.insert(6);
    });
    let batch = mock
        .source(JiraApi::Cloud)
        .fetch(&ids([4, 5, 6, 999]), Detail::Full, None)
        .await
        .unwrap();
    assert!(batch.retriable.is_empty());
    let keys: Vec<(&str, &str)> = batch
        .issues
        .iter()
        .map(|i| (i.source_id.as_str(), i.item.external_id.as_str()))
        .collect();
    // The deleted and the unknown id are absent; the moved one has a new key.
    assert_eq!(
        keys,
        [
            (issue_id(4).as_str(), "KEY-4"),
            (issue_id(6).as_str(), "OTHER-6")
        ]
    );
}

#[tokio::test]
async fn cloud_fetch_drops_issues_nobody_asked_for_and_duplicates() {
    let mock = MockJira::new(100).await;
    mock.set(|s| {
        s.bulk_extra.insert(9);
        s.bulk_duplicates = true;
    });
    let batch = mock
        .source(JiraApi::Cloud)
        .fetch(&ids([4, 5]), Detail::Scan, None)
        .await
        .unwrap();
    let got: Vec<&str> = batch.issues.iter().map(|i| i.source_id.as_str()).collect();
    assert_eq!(got, [issue_id(4), issue_id(5)]);
}

#[tokio::test]
async fn fetch_takes_at_most_100_ids() {
    let mock = MockJira::new(500).await;
    let source = mock.source(JiraApi::Cloud);
    let ok = source
        .fetch(&ids(1..=100), Detail::Scan, None)
        .await
        .unwrap();
    assert_eq!(ok.issues.len(), 100);
    let before = mock.total_requests();
    let too_many = source.fetch(&ids(1..=101), Detail::Scan, None).await;
    assert!(
        matches!(too_many, Err(JiraFetchError::Http(400, _))),
        "{too_many:?}"
    );
    assert_eq!(mock.total_requests(), before, "refused before any request");
}

#[tokio::test]
async fn non_numeric_ids_are_refused_before_any_request() {
    let mock = MockJira::new(100).await;
    for api in [JiraApi::Cloud, JiraApi::Server] {
        let source = mock.source(api);
        for bad in ["1 OR 1=1", "KEY-1", "", "12a", "-5", "1,2", "١٢٣", " 10001"] {
            let fetched = source
                .fetch(&[issue_id(1), bad.to_string()], Detail::Full, None)
                .await;
            assert!(
                matches!(fetched, Err(JiraFetchError::Http(400, _))),
                "fetch {bad:?}: {fetched:?}"
            );
            let listed = source.list_ids(bad, None).await;
            assert!(
                matches!(listed, Err(JiraFetchError::Http(400, _))),
                "list {bad:?}: {listed:?}"
            );
            let counted = source.count(bad).await;
            assert!(
                matches!(counted, Err(JiraFetchError::Http(400, _))),
                "count {bad:?}: {counted:?}"
            );
        }
    }
    // A cursor that is not a number is refused too, on Server.
    let listed = mock
        .source(JiraApi::Server)
        .list_ids(PROJECT_ID, Some("1; DROP"))
        .await;
    assert!(
        matches!(listed, Err(JiraFetchError::Http(400, _))),
        "{listed:?}"
    );
    assert_eq!(mock.total_requests(), 0, "nothing reached Jira");
}

// ---- Server fetch ---------------------------------------------------------------

#[tokio::test]
async fn server_fetch_never_asks_for_comments_or_files() {
    let mock = MockJira::new(100).await;
    mock.set(|s| s.cloud = false);
    let source = mock.source(JiraApi::Server);
    let batch = source
        .fetch(&ids([5, 6]), Detail::Scan, None)
        .await
        .unwrap();
    assert_eq!(batch.issues.len(), 2);
    let body = last_body(&mock, SERVER_SEARCH);
    let fields = field_names(&body);
    assert!(
        !fields.contains("comment") && !fields.contains("attachment"),
        "{fields:?}"
    );
    assert!(!fields.contains("description"));
    assert_eq!(
        body["jql"],
        format!("id in ({}, {})", issue_id(5), issue_id(6)).replace(", ", ",")
    );
    assert_eq!(body["maxResults"], 2);
    for issue in &batch.issues {
        assert!(matches!(issue.comments, EmbeddedComments::NotRequested));
        assert!(issue.item.attachments.is_empty());
        assert!(issue.comment_authors.is_empty());
    }
    source.fetch(&ids([5]), Detail::Full, None).await.unwrap();
    let fields = field_names(&last_body(&mock, SERVER_SEARCH));
    assert!(
        fields.contains("description") && fields.contains("priority") && fields.contains("labels")
    );
    assert!(!fields.contains("comment") && !fields.contains("attachment"));
}

#[tokio::test]
async fn fetch_splits_a_server_batch_on_400() {
    let mock = MockJira::new(200).await;
    mock.set(|s| {
        s.cloud = false;
        s.deleted.insert(37);
    });
    let batch = mock
        .source(JiraApi::Server)
        .fetch(&ids(1..=100), Detail::Scan, None)
        .await
        .unwrap();
    assert_eq!(batch.issues.len(), 99);
    assert!(batch.issues.iter().all(|i| i.source_id != issue_id(37)));
    assert!(batch.retriable.is_empty());
    // The whole batch, then halves down to the one id: at most 2 * 7 + 1.
    let calls = mock.route_count(SERVER_SEARCH);
    assert!((8..=15).contains(&calls), "{calls} search requests");
    // No id is asked for in a request that is not needed: the last request is
    // never larger than the first half.
    let sizes: Vec<usize> = mock
        .requests()
        .iter()
        .filter(|seen| seen.route == SERVER_SEARCH)
        .map(|seen| {
            let body: Value = serde_json::from_str(&seen.body).unwrap();
            body["jql"].as_str().unwrap().matches(',').count() + 1
        })
        .collect();
    assert_eq!(sizes[0], 100);
    assert_eq!(sizes[1], 50);
}

const SERVER_ISSUE: &str = "GET /rest/api/2/issue/{id}";

#[tokio::test]
async fn a_server_400_for_one_id_is_checked_with_a_lookup() {
    let mock = MockJira::new(200).await;
    mock.set(|s| {
        s.cloud = false;
        s.deleted.insert(37);
    });
    let batch = mock
        .source(JiraApi::Server)
        .fetch(&ids(1..=100), Detail::Scan, None)
        .await
        .unwrap();
    assert_eq!(batch.issues.len(), 99, "the other 99 are read");
    assert!(batch.issues.iter().all(|i| i.source_id != issue_id(37)));
    // Only the id that failed alone was looked up, and it is gone.
    let lookups: Vec<_> = mock
        .requests()
        .into_iter()
        .filter(|seen| seen.route == SERVER_ISSUE)
        .collect();
    assert_eq!(lookups.len(), 1);
    assert_eq!(lookups[0].query, "fields=id");
}

#[tokio::test]
async fn a_server_that_refuses_every_search_is_an_error_and_skips_nothing() {
    let mock = MockJira::new(200).await;
    mock.set(|s| {
        s.cloud = false;
        s.search_400 = true;
    });
    let result = mock
        .source(JiraApi::Server)
        .fetch(&ids(1..=100), Detail::Scan, None)
        .await;
    assert!(
        matches!(result, Err(JiraFetchError::Http(400, _))),
        "{result:?}"
    );
    // 2 * log2(100) + 2 = 15.3 requests at the most.
    assert!(
        mock.total_requests() <= 15,
        "{} requests",
        mock.total_requests()
    );
}

#[tokio::test]
async fn another_answer_to_the_lookup_is_returned_as_that_error() {
    let mock = MockJira::new(200).await;
    mock.set(|s| {
        s.cloud = false;
        s.search_400 = true;
        // Seven searches go from 100 ids down to one; the eighth request is the lookup.
        s.unauthorized_after = Some(7);
    });
    let result = mock
        .source(JiraApi::Server)
        .fetch(&ids(1..=100), Detail::Scan, None)
        .await;
    assert!(
        matches!(result, Err(JiraFetchError::Http(401, _))),
        "{result:?}"
    );
    assert_eq!(mock.route_count(SERVER_ISSUE), 1);
}

#[tokio::test]
async fn server_deleted_issue_is_skipped() {
    let mock = MockJira::new(50).await;
    mock.set(|s| {
        s.cloud = false;
        s.deleted.insert(7);
    });
    let batch = mock
        .source(JiraApi::Server)
        .fetch(&ids([7]), Detail::Full, None)
        .await
        .unwrap();
    assert!(batch.issues.is_empty() && batch.retriable.is_empty());
    assert_eq!(mock.route_count(SERVER_SEARCH), 1);
    // A lone id that fails for another reason is not hidden.
    mock.set(|s| {
        s.fail_ids.insert(8);
    });
    let failed = mock
        .source(JiraApi::Server)
        .fetch(&ids([8]), Detail::Full, None)
        .await;
    assert!(
        matches!(failed, Err(JiraFetchError::Http(503, _))),
        "{failed:?}"
    );
}

#[tokio::test]
async fn server_page_size_below_100_loses_no_issue() {
    let mock = MockJira::new(300).await;
    mock.set(|s| {
        s.cloud = false;
        s.server_page_cap = 40;
    });
    let source = mock.source(JiraApi::Server);
    let wanted = ids(101..=200);
    let batch = source.fetch(&wanted, Detail::Full, None).await.unwrap();
    let got: HashSet<&str> = batch.issues.iter().map(|i| i.source_id.as_str()).collect();
    assert_eq!(batch.issues.len(), 100);
    assert_eq!(got, wanted.iter().map(String::as_str).collect());
    // 40 + 40 + 20: the missing ids were asked for again.
    assert_eq!(mock.route_count(SERVER_SEARCH), 3);

    // Ids that really are gone are asked for once more only while progress is
    // made, then they count as gone.
    mock.set(|s| {
        s.server_400_on_missing = false;
        s.deleted.insert(150);
    });
    mock.reset_log();
    let batch = source.fetch(&wanted, Detail::Full, None).await.unwrap();
    assert_eq!(batch.issues.len(), 99);
    assert!(mock.route_count(SERVER_SEARCH) <= 4);
}

// ---- limits, faults and errors ----------------------------------------------------

#[tokio::test]
async fn oversized_response_is_refused() {
    let mock = MockJira::new(10).await;
    let source = mock.source(JiraApi::Cloud);
    // No Content-Length: the limit applies while the body streams, so the
    // client stops reading near 64 MiB although 512 MiB are on offer.
    mock.set(|s| s.oversize_bytes = Some(512 * 1024 * 1024));
    let streamed = source.fetch(&ids([1]), Detail::Scan, None).await;
    assert!(
        matches!(streamed, Err(JiraFetchError::TooLarge)),
        "{streamed:?}"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        mock.streamed_bytes() < 200 * 1024 * 1024,
        "sent {} bytes",
        mock.streamed_bytes()
    );
    // A declared size above the limit is refused before reading.
    mock.set(|s| s.oversize_declared = true);
    let declared = source.list_ids(PROJECT_ID, None).await;
    assert!(
        matches!(declared, Err(JiraFetchError::TooLarge)),
        "{declared:?}"
    );
}

#[tokio::test]
async fn rate_limit_unauthorized_and_server_errors_stay_distinguishable() {
    let mock = MockJira::new(10).await;
    let source = mock.source(JiraApi::Cloud);

    mock.set(|s| s.rate_limit_every = Some((1, 7)));
    let limited = source.fetch(&ids([1]), Detail::Scan, None).await;
    assert!(
        matches!(
            limited,
            Err(JiraFetchError::RateLimited {
                retry_after_secs: Some(7)
            })
        ),
        "{limited:?}"
    );

    mock.set(|s| {
        s.rate_limit_every = None;
        s.unauthorized_after = Some(0);
    });
    for result in [
        source
            .fetch(&ids([1]), Detail::Scan, None)
            .await
            .map(|_| ()),
        source.list_ids(PROJECT_ID, None).await.map(|_| ()),
        source.count(PROJECT_ID).await.map(|_| ()),
    ] {
        assert!(
            matches!(result, Err(JiraFetchError::Http(401, _))),
            "{result:?}"
        );
    }

    mock.set(|s| {
        s.unauthorized_after = None;
        s.fail_ids.insert(3);
    });
    let failed = source.fetch(&ids([3]), Detail::Scan, None).await;
    assert!(
        matches!(failed, Err(JiraFetchError::Http(503, _))),
        "{failed:?}"
    );
}

#[tokio::test]
async fn jira_text_never_reaches_an_error() {
    let mock = MockJira::new(10).await;
    let source = mock.source(JiraApi::Cloud);
    mock.set(|s| {
        s.fail_ids.insert(3);
    });
    let mut errors = vec![source
        .fetch(&ids([3]), Detail::Scan, None)
        .await
        .unwrap_err()];
    mock.set(|s| s.search_400 = true);
    errors.push(source.list_ids(PROJECT_ID, None).await.unwrap_err());
    mock.set(|s| s.unauthorized_after = Some(0));
    errors.push(source.count(PROJECT_ID).await.unwrap_err());
    errors.push(source.project("KEY").await.unwrap_err());
    mock.set(|s| {
        s.unauthorized_after = None;
        s.rate_limit_every = Some((1, 1));
    });
    errors.push(source.project("KEY").await.unwrap_err());
    // A closed port.
    let closed = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let nowhere = kanbrix_api::domain::workspaces::jira_source::JiraSource::new(
        reqwest::Client::new(),
        &closed,
        JiraApi::Cloud,
        Some(EMAIL.into()),
        TOKEN.into(),
    );
    errors.push(nowhere.count(PROJECT_ID).await.unwrap_err());
    assert!(
        matches!(errors[5], JiraFetchError::Network(_)),
        "{:?}",
        errors[5]
    );
    for error in errors {
        let shown = format!("{error:?}");
        assert!(!shown.contains(LEAK), "{shown}");
        assert!(!shown.contains(TOKEN) && !shown.contains(EMAIL), "{shown}");
        let app = format!("{:?}", kanbrix_api::common::error::AppError::from(error));
        assert!(!app.contains(LEAK) && !app.contains(TOKEN), "{app}");
    }
}

#[tokio::test]
async fn a_slow_answer_times_out_within_the_request_limit() {
    let mock = MockJira::new(10).await;
    mock.set(|s| s.delay_ms = 3_000);
    let mut source = mock.source(JiraApi::Cloud);
    source.request_limit = Duration::from_millis(200);
    let started = std::time::Instant::now();
    let result = source.count(PROJECT_ID).await;
    assert!(matches!(result, Err(JiraFetchError::Timeout)), "{result:?}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn debug_output_hides_the_token() {
    let mock = MockJira::new(10).await;
    let source = mock.source(JiraApi::Cloud);
    let shown = format!("{source:?} {source:#?}");
    assert!(!shown.contains(TOKEN), "{shown}");
    assert!(!shown.contains("SECRET"), "{shown}");
    assert!(!shown.contains(EMAIL), "{shown}");
    assert!(
        shown.contains(mock.base()),
        "the site stays visible: {shown}"
    );
}

#[tokio::test]
async fn the_mock_counts_routes_and_records_the_largest_response() {
    let mock = MockJira::new(1_000).await;
    let source = mock.source(JiraApi::Cloud);
    source.list_ids(PROJECT_ID, None).await.unwrap();
    let small = mock.largest_response();
    source
        .fetch(&ids(1..=100), Detail::Full, None)
        .await
        .unwrap();
    assert!(mock.largest_response() > small);
    assert_eq!(mock.route_count(BULK), 1);
    assert_eq!(mock.route_count(CLOUD_SEARCH), 1);
    assert_eq!(mock.total_requests(), 2);
}

// ---- sprints -------------------------------------------------------------------

#[tokio::test]
async fn the_sprint_field_is_found_through_the_field_list_of_each_api() {
    let mock = MockJira::new(5).await;
    // A site without the field answers, and says there is none.
    let source = mock.source(JiraApi::Cloud);
    assert_eq!(source.sprint_field().await.unwrap(), None);
    mock.set(|s| s.sprint_field = Some(SPRINT_FIELD.into()));
    assert_eq!(
        source.sprint_field().await.unwrap().as_deref(),
        Some(SPRINT_FIELD)
    );
    assert_eq!(mock.route_count("GET /rest/api/3/field"), 2);

    mock.set(|s| s.cloud = false);
    let server = mock.source(JiraApi::Server);
    assert_eq!(
        server.sprint_field().await.unwrap().as_deref(),
        Some(SPRINT_FIELD)
    );
    assert_eq!(mock.route_count("GET /rest/api/2/field"), 1);

    // A refusal is an error, not "no field": the caller must be able to tell.
    mock.set(|s| s.field_status = Some(403));
    assert!(matches!(
        server.sprint_field().await,
        Err(JiraFetchError::Http(403, _))
    ));
    mock.set(|s| s.field_status = Some(503));
    assert!(server.sprint_field().await.is_err());
}

#[tokio::test]
async fn fetch_asks_for_the_sprint_field_only_when_given_one_and_parses_the_sprints() {
    for cloud in [true, false] {
        let mock = MockJira::new(100).await;
        mock.set(|s| {
            s.cloud = cloud;
            s.sprint_field = Some(SPRINT_FIELD.into());
        });
        let api = if cloud {
            JiraApi::Cloud
        } else {
            JiraApi::Server
        };
        let source = mock.source(api);
        let route = if cloud { BULK } else { SERVER_SEARCH };

        // Without a field nothing about sprints is asked for or read.
        let plain = source.fetch(&ids([5]), Detail::Scan, None).await.unwrap();
        assert!(!field_names(&last_body(&mock, route)).contains(SPRINT_FIELD));
        assert_eq!(plain.issues[0].item.sprint_ids, None);
        assert!(plain.issues[0].sprints.is_empty());

        // Issue 5 is in sprint 6, issue 7 in none, issue 8 in sprint 9 (closed).
        let batch = source
            .fetch(&ids([5, 7, 8]), Detail::Scan, Some(SPRINT_FIELD))
            .await
            .unwrap();
        assert!(field_names(&last_body(&mock, route)).contains(SPRINT_FIELD));
        let by_number = |n: u64| {
            batch
                .issues
                .iter()
                .find(|issue| issue.source_id == issue_id(n))
                .unwrap()
        };
        assert_eq!(by_number(5).item.sprint_ids, Some(vec!["6".to_string()]));
        assert_eq!(by_number(7).item.sprint_ids, Some(vec![]));
        assert!(by_number(7).sprints.is_empty());
        assert_eq!(by_number(8).item.sprint_ids, Some(vec!["9".to_string()]));
        let closed = &by_number(8).sprints[0];
        assert_eq!(closed.external_id, "9");
        assert_eq!(closed.name, "Sprint 9");
        assert_eq!(closed.goal.as_deref(), Some("Goal of Sprint 9"));
        assert_eq!(
            serde_json::to_value(closed.status).unwrap(),
            json!("completed"),
            "cloud: {cloud}"
        );
        assert!(closed.start_date.is_some() && closed.end_date.is_some());
    }
}

#[tokio::test]
async fn a_sprint_field_that_cannot_be_read_says_nothing_about_the_issue() {
    let mock = MockJira::new(10).await;
    mock.set(|s| {
        s.sprint_field = Some(SPRINT_FIELD.into());
        s.sprints = Some(std::sync::Arc::new(|n, _| match n {
            1 => None,
            2 => Some(json!(["not a sprint"])),
            _ => Some(json!(null)),
        }));
    });
    let batch = mock
        .source(JiraApi::Cloud)
        .fetch(&ids([1, 2, 3]), Detail::Scan, Some(SPRINT_FIELD))
        .await
        .unwrap();
    let sprint_ids: Vec<_> = batch
        .issues
        .iter()
        .map(|issue| issue.item.sprint_ids.clone())
        .collect();
    assert_eq!(sprint_ids, [None, None, Some(vec![])]);
}
