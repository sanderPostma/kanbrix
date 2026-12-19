use serde::Serialize;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// Highest source key number that is kept; larger ones are numbered like unusable keys so
/// `highest + 1` can never overflow.
pub(crate) const MAX_KEY_ISSUE_NUMBER: i32 = 1_000_000_000;

/// Number of a source issue key such as `KEY-340` when its prefix is the destination project key.
/// Keys above `MAX_KEY_ISSUE_NUMBER` have no number.
pub(crate) fn key_issue_number(project_key: &str, external_id: &str) -> Option<i32> {
    let (prefix, number) = external_id.trim().rsplit_once('-')?;
    let digits_only = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
    if !prefix.eq_ignore_ascii_case(project_key) || !digits_only {
        return None;
    }
    number
        .parse::<i32>()
        .ok()
        .filter(|n| (1..=MAX_KEY_ISSUE_NUMBER).contains(n))
}

/// Assigns issue numbers for an import so imported issues keep their source keys
/// (Jira `KEY-340` stays `KEY-340`). Issues without a usable key, or whose number is
/// already in use, are numbered after every number the import reserves.
pub(crate) struct IssueNumbers {
    project_key: String,
    taken: HashSet<i32>,
    next_free: i32,
    counter: i32,
}

impl IssueNumbers {
    pub(crate) fn new<'a>(
        project_key: &str,
        taken: HashSet<i32>,
        counter: i32,
        external_ids: impl Iterator<Item = &'a str>,
    ) -> Self {
        let highest_reserved = external_ids
            .filter_map(|id| key_issue_number(project_key, id))
            .chain(taken.iter().copied())
            .fold(counter, i32::max);
        Self {
            project_key: project_key.to_owned(),
            taken,
            next_free: highest_reserved + 1,
            counter,
        }
    }

    pub(crate) fn assign(&mut self, external_id: Option<&str>) -> i32 {
        let preferred = external_id
            .and_then(|id| key_issue_number(&self.project_key, id))
            .filter(|n| !self.taken.contains(n));
        let number = preferred.unwrap_or_else(|| {
            while self.taken.contains(&self.next_free) {
                self.next_free += 1;
            }
            self.next_free
        });
        self.taken.insert(number);
        self.counter = self.counter.max(number);
        number
    }

    pub(crate) fn counter(&self) -> i32 {
        self.counter
    }
}

/// An issue of the destination project as it is stored before renumbering.
#[derive(Clone, Debug)]
pub(crate) struct ExistingIssue {
    pub id: Uuid,
    pub number: i32,
    pub external_id: Option<String>,
    pub external_source: Option<String>,
}

/// One issue number change made so imported issues carry their source key number.
#[derive(Clone, Serialize, Debug, PartialEq)]
pub struct Renumbered {
    pub issue_id: Uuid,
    pub from: i32,
    pub to: i32,
    /// `jira_id` (moved onto its own key number) or `moved_for_jira_id` (made room).
    pub reason: &'static str,
}

/// Plans the number changes that put every issue on the number of its source key
/// (`KEY-340` -> 340). Only issues of the importing source (`source_id`) claim a number;
/// every other issue, whatever its external ID, just occupies its number. When several
/// issues claim a number, the one already on it wins, otherwise the one with the lowest
/// current number. Non-claimants that sit on a claimed
/// number move above the highest claimed number or number held by an issue that stays put,
/// lowest current number first.
/// The result follows the order of `issues`.
pub(crate) fn plan_renumbering(
    project_key: &str,
    source_id: &str,
    issues: &[ExistingIssue],
) -> Vec<Renumbered> {
    let mut claimants: HashMap<i32, &ExistingIssue> = HashMap::new();
    for issue in issues {
        if issue.external_source.as_deref() != Some(source_id) {
            continue;
        }
        let Some(wanted) = issue
            .external_id
            .as_deref()
            .and_then(|id| key_issue_number(project_key, id))
        else {
            continue;
        };
        let better = match claimants.get(&wanted) {
            None => true,
            // The holder of the number keeps it; otherwise the lowest current number wins.
            Some(current) => {
                current.number != wanted
                    && (issue.number == wanted || issue.number < current.number)
            }
        };
        if better {
            claimants.insert(wanted, issue);
        }
    }

    let mut targets: HashMap<Uuid, (i32, &'static str)> = HashMap::new();
    for (wanted, issue) in &claimants {
        if issue.number != *wanted {
            targets.insert(issue.id, (*wanted, "jira_id"));
        }
    }

    let claimant_ids: HashSet<Uuid> = claimants.values().map(|issue| issue.id).collect();
    let mut displaced: Vec<&ExistingIssue> = issues
        .iter()
        .filter(|issue| !claimant_ids.contains(&issue.id) && claimants.contains_key(&issue.number))
        .collect();
    displaced.sort_by_key(|issue| issue.number);
    // Move above every claimed number and every number held by an issue that stays put.
    // Issues that are moving vacate their number, so it does not count (no gaps).
    let displaced_ids: HashSet<Uuid> = displaced.iter().map(|issue| issue.id).collect();
    let mut next = issues
        .iter()
        .filter(|issue| !targets.contains_key(&issue.id) && !displaced_ids.contains(&issue.id))
        .map(|issue| issue.number)
        .chain(claimants.keys().copied())
        .max()
        .unwrap_or(0);
    for issue in displaced {
        next += 1;
        targets.insert(issue.id, (next, "moved_for_jira_id"));
    }

    issues
        .iter()
        .filter_map(|issue| {
            targets.get(&issue.id).map(|(to, reason)| Renumbered {
                issue_id: issue.id,
                from: issue.number,
                to: *to,
                reason,
            })
        })
        .collect()
}

#[cfg(test)]
mod issue_number_tests {
    use super::{key_issue_number, IssueNumbers, MAX_KEY_ISSUE_NUMBER};
    use std::collections::HashSet;

    #[test]
    fn source_key_number_is_used_when_project_keys_match() {
        assert_eq!(key_issue_number("KEY", "KEY-340"), Some(340));
        assert_eq!(key_issue_number("KEY", "key-7"), Some(7));
        assert_eq!(key_issue_number("KEY", " KEY-12 "), Some(12));
    }

    #[test]
    fn foreign_or_malformed_keys_have_no_number() {
        assert_eq!(key_issue_number("KEY", "ENG-340"), None);
        assert_eq!(key_issue_number("KEY", "KEYX-1"), None);
        assert_eq!(key_issue_number("KEY", "KEY-0"), None);
        assert_eq!(key_issue_number("KEY", "KEY-12a"), None);
        assert_eq!(key_issue_number("KEY", "20170"), None);
        assert_eq!(key_issue_number("KEY", ""), None);
    }

    #[test]
    fn numbers_above_the_limit_are_unusable() {
        assert_eq!(
            key_issue_number("KEY", "KEY-1000000000"),
            Some(MAX_KEY_ISSUE_NUMBER)
        );
        assert_eq!(key_issue_number("KEY", "KEY-1000000001"), None);
        assert_eq!(key_issue_number("KEY", "KEY-2147483647"), None);
    }

    #[test]
    fn oversized_key_is_numbered_like_an_unkeyed_issue() {
        let ext = ["KEY-2147483647", "KEY-4"];
        let mut numbers = IssueNumbers::new("KEY", HashSet::new(), 0, ext.iter().copied());
        let got: Vec<i32> = ext.iter().map(|e| numbers.assign(Some(e))).collect();
        assert_eq!(got, vec![5, 4]);
    }

    #[test]
    fn imported_issues_keep_their_source_numbers_in_any_order() {
        // Jira returns newest first and keys have gaps; numbers must not follow row order.
        let ext = ["KEY-499", "KEY-340", "KEY-160", "KEY-1"];
        let mut numbers = IssueNumbers::new("KEY", HashSet::new(), 0, ext.iter().copied());
        let got: Vec<i32> = ext.iter().map(|e| numbers.assign(Some(e))).collect();
        assert_eq!(got, vec![499, 340, 160, 1]);
        assert_eq!(numbers.counter(), 499);
    }

    #[test]
    fn unkeyed_and_conflicting_issues_get_numbers_after_every_reserved_one() {
        let taken: HashSet<i32> = [3].into_iter().collect();
        let ext = ["KEY-5", "ENG-1", "KEY-3", "KEY-2"];
        let mut numbers = IssueNumbers::new("KEY", taken, 3, ext.iter().copied());
        // ENG-1 has no usable number, KEY-3 is already taken: both go after the highest reserved (5).
        let got: Vec<i32> = ext.iter().map(|e| numbers.assign(Some(e))).collect();
        assert_eq!(got, vec![5, 6, 7, 2]);
        assert_eq!(numbers.assign(None), 8);
        assert_eq!(numbers.counter(), 8);
    }
}

#[cfg(test)]
mod renumbering_tests {
    use super::{plan_renumbering, ExistingIssue, Renumbered};
    use uuid::Uuid;

    const SOURCE: &str = "jira:example";

    fn issue(number: i32, external_id: Option<&str>) -> ExistingIssue {
        issue_from(number, external_id, Some(SOURCE))
    }

    fn issue_from(number: i32, external_id: Option<&str>, source: Option<&str>) -> ExistingIssue {
        ExistingIssue {
            id: Uuid::new_v4(),
            number,
            external_id: external_id.map(str::to_owned),
            external_source: source.map(str::to_owned),
        }
    }

    fn mv(issue: &ExistingIssue, to: i32, reason: &'static str) -> Renumbered {
        Renumbered {
            issue_id: issue.id,
            from: issue.number,
            to,
            reason,
        }
    }

    #[test]
    fn issues_already_on_their_key_are_left_alone() {
        let a = issue(3, Some("KEY-3"));
        assert_eq!(plan_renumbering("KEY", SOURCE, &[a]), vec![]);
    }

    #[test]
    fn imported_issue_moves_to_its_key_number() {
        let a = issue(160, Some("KEY-340"));
        let b = issue(340, Some("KEY-160"));
        let plan = plan_renumbering("KEY", SOURCE, &[a.clone(), b.clone()]);
        assert_eq!(plan, vec![mv(&a, 340, "jira_id"), mv(&b, 160, "jira_id")]);
    }

    #[test]
    fn unclaimed_issue_holding_a_needed_number_moves_after_the_highest() {
        let a = issue(1, Some("KEY-2"));
        let b = issue(2, None);
        let plan = plan_renumbering("KEY", SOURCE, &[a.clone(), b.clone()]);
        assert_eq!(
            plan,
            vec![mv(&a, 2, "jira_id"), mv(&b, 3, "moved_for_jira_id")]
        );
    }

    #[test]
    fn foreign_key_counts_as_unclaimed() {
        let a = issue(5, Some("ENG-1"));
        let b = issue(1, Some("KEY-5"));
        let plan = plan_renumbering("KEY", SOURCE, &[a.clone(), b.clone()]);
        assert_eq!(
            plan,
            vec![mv(&a, 6, "moved_for_jira_id"), mv(&b, 5, "jira_id")]
        );
    }

    #[test]
    fn duplicate_claims_keep_the_issue_already_on_the_number() {
        let a = issue(7, Some("KEY-7"));
        let b = issue(9, Some("KEY-7"));
        assert_eq!(plan_renumbering("KEY", SOURCE, &[a, b]), vec![]);
    }

    #[test]
    fn moving_issues_vacate_their_number_so_room_is_made_without_gaps() {
        // A Kanbrix issue holds 2; the imported KEY-2 was created at the temporary number 3.
        let manual = issue(2, None);
        let imported = issue(3, Some("KEY-2"));
        let plan = plan_renumbering("KEY", SOURCE, &[manual.clone(), imported.clone()]);
        assert_eq!(
            plan,
            vec![
                mv(&manual, 3, "moved_for_jira_id"),
                mv(&imported, 2, "jira_id")
            ]
        );
    }

    #[test]
    fn issues_of_other_sources_do_not_claim_numbers() {
        // A Linear issue and a legacy issue (no source) both carry the external ID KEY-2.
        let jira = issue(5, Some("KEY-2"));
        let linear = issue_from(2, Some("KEY-2"), Some("linear:team"));
        let legacy = issue_from(1, Some("KEY-2"), None);
        let plan = plan_renumbering(
            "KEY",
            SOURCE,
            &[legacy.clone(), linear.clone(), jira.clone()],
        );
        assert_eq!(
            plan,
            vec![mv(&linear, 3, "moved_for_jira_id"), mv(&jira, 2, "jira_id")]
        );
    }

    #[test]
    fn issues_of_other_sources_are_left_alone_when_no_jira_issue_needs_the_number() {
        let linear = issue_from(1, Some("KEY-2"), Some("linear:team"));
        let legacy = issue_from(3, Some("KEY-3"), None);
        assert_eq!(plan_renumbering("KEY", SOURCE, &[linear, legacy]), vec![]);
    }
}
