use crate::common::error::AppError;
use sqlx::PgConnection;
use std::collections::HashSet;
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

/// The number an issue gets, and the number of its source key when that one was already in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// The numbers an import must not give out in the project: those of its issues, and those of the
/// old keys of issues that were moved to another project. Call it after the project row is locked:
/// a move into or out of the project waits for that lock, so the numbers in use and the history do
/// not change between the two reads.
pub(crate) async fn numbers_in_use(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    project_id: Uuid,
    project_key: &str,
) -> Result<HashSet<i32>, AppError> {
    let mut taken: HashSet<i32> =
        sqlx::query_scalar::<_, i32>("SELECT issue_number FROM issues WHERE project_id = $1")
            .bind(project_id)
            .fetch_all(&mut *conn)
            .await
            .map_err(AppError::DatabaseError)?
            .into_iter()
            .collect();
    // Links and commits may still name the old key of an issue that was moved to another project,
    // so its number is not given out again. Only `moved` rows reserve one: a renumbered key's
    // number is meant for the Jira issue that has it, and an `assigned` row marks a number that
    // was given to an issue.
    let old_keys: Vec<String> = sqlx::query_scalar(
        "SELECT old_key FROM issue_key_redirects
         WHERE workspace_id = $1 AND starts_with(old_key, $2) AND reason = 'moved'",
    )
    .bind(workspace_id)
    .bind(format!("{project_key}-"))
    .fetch_all(&mut *conn)
    .await
    .map_err(AppError::DatabaseError)?;
    taken.extend(
        old_keys
            .iter()
            .filter_map(|key| key_issue_number(project_key, key)),
    );
    Ok(taken)
}

/// One row of an import request as the number plan sees it.
pub(crate) struct PlanItem<'a> {
    /// Trimmed external ID of the row, `None` when it has none.
    pub external_id: Option<&'a str>,
    /// Whether the row creates an issue. Rows that create nothing (empty title, match of an
    /// existing issue, unknown-source match, repeated external ID) still reserve their key number.
    pub creates: bool,
}

/// The numbers of an import, decided before the first insert.
pub(crate) struct NumberPlan {
    /// Per item, the number of the issue it creates; `None` for a row that creates nothing.
    pub assigned: Vec<Option<Assigned>>,
    /// Value of the project's issue counter after the import.
    pub counter: i32,
}

/// Decides every issue number of an import before the first insert. No existing issue moves.
///
/// `taken` holds the numbers the project has in use, `items` has one entry per source row, in row
/// order. With `keep_source_ids` a new issue gets the number of its source key when that one is
/// free (see `IssueNumbers`); without it numbers continue from the counter.
pub(crate) fn plan_import(
    project_key: &str,
    keep_source_ids: bool,
    taken: HashSet<i32>,
    counter: i32,
    items: &[PlanItem<'_>],
) -> NumberPlan {
    if !keep_source_ids {
        // Sequential numbering continues from the counter, never below a number already in use.
        let mut sequential = taken.iter().copied().fold(counter, i32::max);
        let assigned = items
            .iter()
            .map(|item| {
                item.creates.then(|| {
                    sequential += 1;
                    Assigned {
                        number: sequential,
                        taken: None,
                    }
                })
            })
            .collect();
        return NumberPlan {
            assigned,
            counter: sequential,
        };
    }

    // Rows that create nothing still reserve their key number.
    let mut numbers = IssueNumbers::new(
        project_key,
        taken,
        counter,
        items.iter().filter_map(|item| item.external_id),
    );
    let assigned = items
        .iter()
        .map(|item| item.creates.then(|| numbers.assign(item.external_id)))
        .collect();
    NumberPlan {
        assigned,
        counter: numbers.counter(),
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

#[cfg(test)]
mod plan_import_tests {
    use super::{plan_import, Assigned, PlanItem};
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    fn item(external_id: Option<&str>, creates: bool) -> PlanItem<'_> {
        PlanItem {
            external_id,
            creates,
        }
    }

    fn assigned(number: i32) -> Option<Assigned> {
        Some(Assigned {
            number,
            taken: None,
        })
    }

    fn collided(number: i32, requested: i32) -> Option<Assigned> {
        Some(Assigned {
            number,
            taken: Some(requested),
        })
    }

    #[test]
    fn plan_without_source_ids_is_sequential() {
        let items = [
            item(Some("KEY-1"), true),
            item(None, true),
            item(Some("KEY-1"), false),
            item(Some("KEY-40"), true),
        ];
        // The counter is behind issue 7: numbering continues after the highest number in use.
        // Numbering in order is no collision, whatever the keys say.
        let plan = plan_import("KEY", false, [2, 7].into(), 3, &items);
        assert_eq!(
            plan.assigned,
            vec![assigned(8), assigned(9), None, assigned(10)]
        );
        assert_eq!(plan.counter, 10);

        let empty = plan_import("KEY", false, HashSet::new(), 0, &[]);
        assert!(empty.assigned.is_empty());
        assert_eq!(empty.counter, 0);
    }

    #[test]
    fn plan_ignores_rows_that_create_nothing() {
        // Rows that create nothing still reserve their key number, so a created row without a
        // free key number is numbered after them, but they get no number themselves.
        let items = [
            item(Some("KEY-50"), false),
            item(Some("KEY-2"), true),
            item(Some("ENG-1"), true),
            item(Some("KEY-2"), false),
        ];
        let plan = plan_import("KEY", true, HashSet::new(), 0, &items);
        assert_eq!(plan.assigned, vec![None, assigned(2), assigned(51), None]);
        assert_eq!(plan.counter, 51);

        let plan = plan_import("KEY", true, [5].into(), 5, &[item(Some("KEY-5"), false)]);
        assert_eq!(plan.assigned, vec![None]);
        assert_eq!(plan.counter, 5);
    }

    #[test]
    fn a_new_issue_whose_number_is_in_use_gets_another_one_and_says_which_it_wanted() {
        let plan = plan_import("KEY", true, [2].into(), 2, &[item(Some("KEY-2"), true)]);
        assert_eq!(plan.assigned, vec![collided(3, 2)]);
        assert_eq!(plan.counter, 3);
    }

    #[test]
    fn plan_import_handles_eighty_thousand_items_without_quadratic_work() {
        let taken: HashSet<i32> = (1..=50_000).collect();
        // Every key once, in an order that is not the order of the numbers.
        let ids: Vec<String> = (0..80_000)
            .map(|n| format!("KEY-{}", n * 7 % 80_000 + 20_001))
            .collect();
        let items: Vec<PlanItem<'_>> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| item(Some(id), i % 10 != 0))
            .collect();

        let started = Instant::now();
        let plan = plan_import("KEY", true, taken.clone(), 50_000, &items);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "planning took {elapsed:?}"
        );

        assert_eq!(plan.assigned.len(), 80_000);
        assert_eq!(
            plan.assigned.iter().flatten().count(),
            items.iter().filter(|i| i.creates).count()
        );
        assert!(plan.assigned.iter().flatten().any(|a| a.taken.is_some()));
        // Every number is used once.
        let mut used = taken;
        for assigned in plan.assigned.iter().flatten() {
            assert!(used.insert(assigned.number));
        }
        assert_eq!(plan.counter, *used.iter().max().unwrap());
    }
}
