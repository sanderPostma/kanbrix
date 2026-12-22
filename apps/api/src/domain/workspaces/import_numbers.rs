use std::collections::HashSet;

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

/// The number an issue gets, and the number of its source key when that one was already in use.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Assigned {
    pub(crate) number: i32,
    pub(crate) taken: Option<i32>,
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

    pub(crate) fn assign(&mut self, external_id: Option<&str>) -> Assigned {
        let requested = external_id.and_then(|id| key_issue_number(&self.project_key, id));
        let preferred = requested.filter(|n| !self.taken.contains(n));
        let number = preferred.unwrap_or_else(|| {
            while self.taken.contains(&self.next_free) {
                self.next_free += 1;
            }
            self.next_free
        });
        self.taken.insert(number);
        self.counter = self.counter.max(number);
        Assigned {
            number,
            taken: requested.filter(|n| *n != number),
        }
    }

    pub(crate) fn counter(&self) -> i32 {
        self.counter
    }
}

#[cfg(test)]
mod issue_number_tests {
    use super::{key_issue_number, Assigned, IssueNumbers, MAX_KEY_ISSUE_NUMBER};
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
        let got: Vec<i32> = ext.iter().map(|e| numbers.assign(Some(e)).number).collect();
        assert_eq!(got, vec![5, 4]);
    }

    #[test]
    fn imported_issues_keep_their_source_numbers_in_any_order() {
        // Jira returns newest first and keys have gaps; numbers must not follow row order.
        let ext = ["KEY-499", "KEY-340", "KEY-160", "KEY-1"];
        let mut numbers = IssueNumbers::new("KEY", HashSet::new(), 0, ext.iter().copied());
        let got: Vec<i32> = ext.iter().map(|e| numbers.assign(Some(e)).number).collect();
        assert_eq!(got, vec![499, 340, 160, 1]);
        assert_eq!(numbers.counter(), 499);
    }

    #[test]
    fn unkeyed_and_conflicting_issues_get_numbers_after_every_reserved_one() {
        let taken: HashSet<i32> = [3].into_iter().collect();
        let ext = ["KEY-5", "ENG-1", "KEY-3", "KEY-2"];
        let mut numbers = IssueNumbers::new("KEY", taken, 3, ext.iter().copied());
        // ENG-1 has no usable number, KEY-3 is already taken: both go after the highest reserved (5).
        let got: Vec<i32> = ext.iter().map(|e| numbers.assign(Some(e)).number).collect();
        assert_eq!(got, vec![5, 6, 7, 2]);
        assert_eq!(numbers.assign(None).number, 8);
        assert_eq!(numbers.counter(), 8);
    }

    fn assigned(number: i32) -> Assigned {
        Assigned {
            number,
            taken: None,
        }
    }

    #[test]
    fn a_free_source_number_is_not_reported_as_taken() {
        let mut numbers = IssueNumbers::new("KEY", HashSet::new(), 0, ["KEY-7"].into_iter());
        assert_eq!(numbers.assign(Some("KEY-7")), assigned(7));
    }

    #[test]
    fn a_number_in_use_before_the_import_is_reported_as_taken() {
        let taken: HashSet<i32> = [340].into_iter().collect();
        let mut numbers = IssueNumbers::new("KEY", taken, 340, ["KEY-340"].into_iter());
        assert_eq!(
            numbers.assign(Some("KEY-340")),
            Assigned {
                number: 341,
                taken: Some(340),
            }
        );
    }

    #[test]
    fn a_number_taken_within_the_import_is_reported_as_taken() {
        let ext = ["KEY-7", "KEY-07"];
        let mut numbers = IssueNumbers::new("KEY", HashSet::new(), 0, ext.into_iter());
        assert_eq!(numbers.assign(Some("KEY-7")), assigned(7));
        assert_eq!(
            numbers.assign(Some("KEY-07")),
            Assigned {
                number: 8,
                taken: Some(7),
            }
        );
    }

    #[test]
    fn a_foreign_or_missing_key_is_not_reported_as_taken() {
        let taken: HashSet<i32> = [3].into_iter().collect();
        let mut numbers = IssueNumbers::new("KEY", taken, 3, ["ENG-3"].into_iter());
        assert_eq!(numbers.assign(Some("ENG-3")), assigned(4));
        assert_eq!(numbers.assign(None), assigned(5));
    }

    #[test]
    fn a_key_above_the_limit_is_not_reported_as_taken() {
        let taken: HashSet<i32> = [1_000_000_001].into_iter().collect();
        let mut numbers = IssueNumbers::new("KEY", taken, 3, ["KEY-1000000001"].into_iter());
        assert_eq!(
            numbers.assign(Some("KEY-1000000001")),
            assigned(1_000_000_002)
        );
    }
}
