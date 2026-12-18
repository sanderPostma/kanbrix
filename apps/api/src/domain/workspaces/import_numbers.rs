use crate::common::error::AppError;
use serde::Serialize;
use sqlx::{Postgres, Transaction};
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

/// One row of an import request as the number plan sees it.
pub(crate) struct PlanItem<'a> {
    /// Trimmed external ID of the row, `None` when it has none.
    pub external_id: Option<&'a str>,
    /// Whether the row creates an issue. Rows that create nothing (empty title, match of an
    /// existing issue, unknown-source match, repeated external ID) still reserve their key number.
    pub creates: bool,
}

/// Final numbers of an import, decided before the first insert.
pub(crate) struct NumberPlan {
    /// Final number per item; `Some` for the rows that create an issue.
    pub numbers: Vec<Option<i32>>,
    /// Moves of issues that existed before the import, ordered by current number.
    pub moves: Vec<Renumbered>,
    /// Value of the project's issue counter after the import.
    pub counter: i32,
}

/// Decides every issue number of an import before the first insert: the final number of each new
/// issue, the moves of issues that already exist, and the counter afterwards. It reproduces the
/// two steps the import used to run (`IssueNumbers` numbering the new issues, then
/// `plan_renumbering` over existing and new issues together) on the full list of rows, so the
/// result is the same, but new issues can be inserted on their final number straight away.
///
/// `existing` holds every issue of the project. `items` has one entry per source row, in row order.
/// With `keep_source_ids` false, numbers continue from the counter. Only Jira sources
/// (`jira:` prefix) move existing issues.
pub(crate) fn plan_import(
    project_key: &str,
    source_id: Option<&str>,
    keep_source_ids: bool,
    existing: &[ExistingIssue],
    counter: i32,
    items: &[PlanItem<'_>],
) -> NumberPlan {
    let taken: HashSet<i32> = existing.iter().map(|issue| issue.number).collect();

    if !keep_source_ids {
        // Sequential numbering continues from the counter, never below a number already in use.
        let mut sequential = taken.iter().copied().fold(counter, i32::max);
        let numbers = items
            .iter()
            .map(|item| {
                item.creates.then(|| {
                    sequential += 1;
                    sequential
                })
            })
            .collect();
        return NumberPlan {
            numbers,
            moves: Vec::new(),
            counter: sequential,
        };
    }

    // Rows that create nothing still reserve their key number.
    let mut issue_numbers = IssueNumbers::new(
        project_key,
        taken,
        counter,
        items.iter().filter_map(|item| item.external_id),
    );
    let temporary: Vec<Option<i32>> = items
        .iter()
        .map(|item| item.creates.then(|| issue_numbers.assign(item.external_id)))
        .collect();

    // Existing issues are only renumbered for Jira imports; other sources keep their numbers.
    let Some(renumber_source) = source_id.filter(|id| id.starts_with("jira:")) else {
        return NumberPlan {
            numbers: temporary,
            moves: Vec::new(),
            counter: issue_numbers.counter(),
        };
    };

    // The new issues stand on their temporary numbers next to the existing ones; the renumbering
    // plan over all of them gives the final number of each. Their ids only need to differ from
    // every existing id.
    let existing_ids: HashSet<Uuid> = existing.iter().map(|issue| issue.id).collect();
    let mut next_id = 0u128;
    let mut new_ids: Vec<Option<Uuid>> = Vec::with_capacity(items.len());
    let mut all: Vec<ExistingIssue> = Vec::with_capacity(existing.len() + items.len());
    all.extend(existing.iter().cloned());
    for (item, number) in items.iter().zip(&temporary) {
        let Some(number) = *number else {
            new_ids.push(None);
            continue;
        };
        let id = loop {
            next_id += 1;
            let candidate = Uuid::from_u128(next_id);
            if !existing_ids.contains(&candidate) {
                break candidate;
            }
        };
        new_ids.push(Some(id));
        all.push(ExistingIssue {
            id,
            number,
            external_id: item.external_id.map(str::to_owned),
            external_source: item.external_id.map(|_| renumber_source.to_owned()),
        });
    }
    all.sort_by_key(|issue| issue.number);

    let plan = plan_renumbering(project_key, renumber_source, &all);
    let moved_to: HashMap<Uuid, i32> = plan.iter().map(|m| (m.issue_id, m.to)).collect();
    let numbers = temporary
        .iter()
        .zip(&new_ids)
        .map(|(number, id)| {
            let (number, id) = ((*number)?, (*id)?);
            Some(moved_to.get(&id).copied().unwrap_or(number))
        })
        .collect();
    // The counter is the highest number in use afterwards and never drops below its old value.
    let counter = all
        .iter()
        .map(|issue| moved_to.get(&issue.id).copied().unwrap_or(issue.number))
        .fold(counter, i32::max);
    let new_id_set: HashSet<Uuid> = new_ids.iter().flatten().copied().collect();
    let moves = plan
        .into_iter()
        .filter(|m| !new_id_set.contains(&m.issue_id))
        .collect();
    NumberPlan {
        numbers,
        moves,
        counter,
    }
}

/// Moves existing issues to their planned numbers. Every moved issue is parked on a negative
/// number first so targets never collide with each other or with a number still held by a moved
/// issue. An empty list does nothing.
pub(crate) async fn apply_moves(
    tx: &mut Transaction<'_, Postgres>,
    project_id: Uuid,
    moves: &[Renumbered],
) -> Result<(), AppError> {
    if moves.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = moves.iter().map(|m| m.issue_id).collect();
    let targets: Vec<i32> = moves.iter().map(|m| m.to).collect();
    let parked = sqlx::query(
        "UPDATE issues SET issue_number = -issue_number WHERE id = ANY($1) AND project_id = $2",
    )
    .bind(&ids)
    .bind(project_id)
    .execute(&mut **tx)
    .await
    .map_err(AppError::DatabaseError)?
    .rows_affected();
    let placed = sqlx::query(
        "UPDATE issues SET issue_number = moved.target
         FROM unnest($1::uuid[], $2::int[]) AS moved(id, target)
         WHERE issues.id = moved.id AND issues.project_id = $3",
    )
    .bind(&ids)
    .bind(&targets)
    .bind(project_id)
    .execute(&mut **tx)
    .await
    .map_err(AppError::DatabaseError)?
    .rows_affected();
    if parked != ids.len() as u64 || placed != ids.len() as u64 {
        return Err(AppError::Conflict(
            "Issues changed while renumbering; retry the import".into(),
        ));
    }
    Ok(())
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

#[cfg(test)]
mod plan_import_tests {
    use super::{
        plan_import, plan_renumbering, ExistingIssue, IssueNumbers, PlanItem, Renumbered,
        MAX_KEY_ISSUE_NUMBER,
    };
    use std::collections::{HashMap, HashSet};
    use std::time::{Duration, Instant};
    use uuid::Uuid;

    /// Small deterministic generator (xorshift64*), so the tests need no extra dependency.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn below(&mut self, bound: u64) -> u64 {
            self.next() % bound
        }

        fn chance(&mut self, percent: u64) -> bool {
            self.below(100) < percent
        }
    }

    fn existing(number: i32, external_id: Option<&str>, source: Option<&str>) -> ExistingIssue {
        ExistingIssue {
            id: Uuid::new_v4(),
            number,
            external_id: external_id.map(str::to_owned),
            external_source: source.map(str::to_owned),
        }
    }

    /// The two steps the import ran before the plan existed: `IssueNumbers` numbers the new issues
    /// temporarily, then `plan_renumbering` runs over existing and new issues together.
    fn two_step(
        project_key: &str,
        source_id: Option<&str>,
        keep_source_ids: bool,
        existing_issues: &[ExistingIssue],
        counter: i32,
        items: &[PlanItem<'_>],
    ) -> (Vec<Option<i32>>, Vec<Renumbered>, i32) {
        let taken: HashSet<i32> = existing_issues.iter().map(|issue| issue.number).collect();
        if !keep_source_ids {
            let mut sequential = taken.iter().copied().fold(counter, i32::max);
            let numbers = items
                .iter()
                .map(|item| {
                    item.creates.then(|| {
                        sequential += 1;
                        sequential
                    })
                })
                .collect();
            return (numbers, Vec::new(), sequential);
        }
        let mut numbers = IssueNumbers::new(
            project_key,
            taken,
            counter,
            items.iter().filter_map(|item| item.external_id),
        );
        let temporary: Vec<Option<i32>> = items
            .iter()
            .map(|item| item.creates.then(|| numbers.assign(item.external_id)))
            .collect();
        let Some(source) = source_id.filter(|id| id.starts_with("jira:")) else {
            return (temporary, Vec::new(), numbers.counter());
        };

        let mut all: Vec<ExistingIssue> = existing_issues.to_vec();
        let mut new_ids: HashMap<usize, Uuid> = HashMap::new();
        for (idx, item) in items.iter().enumerate() {
            if let Some(number) = temporary[idx] {
                let issue = ExistingIssue {
                    id: Uuid::new_v4(),
                    number,
                    external_id: item.external_id.map(str::to_owned),
                    external_source: item.external_id.map(|_| source.to_owned()),
                };
                new_ids.insert(idx, issue.id);
                all.push(issue);
            }
        }
        all.sort_by_key(|issue| issue.number);
        let plan = plan_renumbering(project_key, source, &all);
        let moved_to: HashMap<Uuid, i32> = plan.iter().map(|m| (m.issue_id, m.to)).collect();
        let finals = temporary
            .iter()
            .enumerate()
            .map(|(idx, number)| number.map(|n| moved_to.get(&new_ids[&idx]).copied().unwrap_or(n)))
            .collect();
        let final_counter = all
            .iter()
            .map(|issue| moved_to.get(&issue.id).copied().unwrap_or(issue.number))
            .fold(counter, i32::max);
        let created: HashSet<Uuid> = new_ids.values().copied().collect();
        let moves = plan
            .into_iter()
            .filter(|m| !created.contains(&m.issue_id))
            .collect();
        (finals, moves, final_counter)
    }

    const SOURCES: [Option<&str>; 5] = [
        Some("jira:example"),
        Some("jira:example"),
        Some("linear:team"),
        Some("jira:other"),
        None,
    ];

    #[test]
    fn plan_import_matches_the_two_step_algorithm() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut with_moves = 0;
        let mut with_displaced = 0;
        for case in 0..4000 {
            let project_key = if rng.chance(10) { "ab" } else { "KEY" };
            let upper = if rng.chance(30) { 8 } else { 40 };

            // Existing issues on unique numbers, some with gaps; any source, key or none.
            let mut taken_numbers: Vec<i32> = Vec::new();
            for number in 1..=upper {
                if rng.chance(55) {
                    taken_numbers.push(number as i32);
                }
            }
            if rng.chance(5) {
                taken_numbers.push(2_000_000_000);
            }
            let existing_issues: Vec<ExistingIssue> = taken_numbers
                .iter()
                .map(|&number| {
                    let external_id = match rng.below(6) {
                        0 => None,
                        1 => Some(format!("ENG-{}", rng.below(upper) + 1)),
                        2 => Some("KEY-bad".to_owned()),
                        3 => Some(format!("{}-{}", project_key, number)),
                        _ => Some(format!("{}-{}", project_key, rng.below(upper + 5) + 1)),
                    };
                    let source = SOURCES[rng.below(SOURCES.len() as u64) as usize];
                    existing(number, external_id.as_deref(), source)
                })
                .collect();

            // Counter is usually consistent, sometimes behind the existing numbers.
            let highest = taken_numbers.iter().copied().max().unwrap_or(0);
            let counter = match rng.below(4) {
                0 => 0,
                1 => highest.min(upper as i32 + 3),
                _ => (rng.below(upper + 6) as i32).max(highest.min(upper as i32)),
            };

            let mut ids: Vec<Option<String>> = Vec::new();
            for _ in 0..rng.below(30) {
                let id = match rng.below(10) {
                    0 => None,
                    1 => Some(format!("ENG-{}", rng.below(upper) + 1)),
                    2 => Some("KEY-2147483647".to_owned()),
                    3 => Some(format!(
                        "{}-{}",
                        project_key,
                        MAX_KEY_ISSUE_NUMBER as u64 + rng.below(3)
                    )),
                    4 if !ids.is_empty() => ids[rng.below(ids.len() as u64) as usize].clone(),
                    _ => Some(format!("{}-{}", project_key, rng.below(upper + 8) + 1)),
                };
                ids.push(id);
            }
            let mut seen: HashSet<String> = HashSet::new();
            let items: Vec<PlanItem<'_>> = ids
                .iter()
                .map(|id| {
                    let first = id.as_ref().is_none_or(|id| seen.insert(id.clone()));
                    // Duplicates create nothing (as in the import); other rows sometimes match
                    // an existing issue or have an empty title, which also creates nothing.
                    PlanItem {
                        external_id: id.as_deref(),
                        creates: first && rng.chance(80),
                    }
                })
                .collect();

            let source_id = SOURCES[rng.below(SOURCES.len() as u64) as usize];
            let keep = rng.chance(75);

            let (want_numbers, want_moves, want_counter) = two_step(
                project_key,
                source_id,
                keep,
                &existing_issues,
                counter,
                &items,
            );
            let got = plan_import(
                project_key,
                source_id,
                keep,
                &existing_issues,
                counter,
                &items,
            );
            let context = format!(
                "case {case}: key={project_key} source={source_id:?} keep={keep} counter={counter}"
            );
            assert_eq!(got.numbers, want_numbers, "numbers, {context}");
            assert_eq!(got.moves, want_moves, "moves, {context}");
            assert_eq!(got.counter, want_counter, "counter, {context}");

            if !want_moves.is_empty() {
                with_moves += 1;
            }
            if want_moves.iter().any(|m| m.reason == "moved_for_jira_id") {
                with_displaced += 1;
            }
        }
        // The generator must actually reach the interesting cases.
        assert!(with_moves > 300, "only {with_moves} cases moved issues");
        assert!(
            with_displaced > 100,
            "only {with_displaced} displaced issues"
        );
    }

    #[test]
    fn plan_without_source_ids_is_sequential() {
        let existing_issues = [
            existing(2, Some("KEY-9"), Some("jira:example")),
            existing(7, None, None),
        ];
        let items = [
            PlanItem {
                external_id: Some("KEY-1"),
                creates: true,
            },
            PlanItem {
                external_id: None,
                creates: true,
            },
            PlanItem {
                external_id: Some("KEY-1"),
                creates: false,
            },
            PlanItem {
                external_id: Some("KEY-40"),
                creates: true,
            },
        ];
        // The counter is behind issue 7: numbering continues after the highest number in use.
        let plan = plan_import(
            "KEY",
            Some("jira:example"),
            false,
            &existing_issues,
            3,
            &items,
        );
        assert_eq!(plan.numbers, vec![Some(8), Some(9), None, Some(10)]);
        assert!(plan.moves.is_empty());
        assert_eq!(plan.counter, 10);

        let empty = plan_import("KEY", None, false, &[], 0, &[]);
        assert!(empty.numbers.is_empty() && empty.moves.is_empty());
        assert_eq!(empty.counter, 0);
    }

    #[test]
    fn plan_ignores_rows_that_create_nothing() {
        // Rows that create nothing still reserve their key number, so a created row without a
        // free key number is numbered after them, but they get no number themselves.
        let items = [
            PlanItem {
                external_id: Some("KEY-50"),
                creates: false,
            },
            PlanItem {
                external_id: Some("KEY-2"),
                creates: true,
            },
            PlanItem {
                external_id: Some("ENG-1"),
                creates: true,
            },
            PlanItem {
                external_id: Some("KEY-2"),
                creates: false,
            },
        ];
        let plan = plan_import("KEY", Some("jira:example"), true, &[], 0, &items);
        assert_eq!(plan.numbers, vec![None, Some(2), Some(51), None]);
        assert!(plan.moves.is_empty());
        assert_eq!(plan.counter, 51);

        // Rows that create nothing never claim a number from an issue that sits on it.
        let manual = existing(5, None, None);
        let items = [PlanItem {
            external_id: Some("KEY-5"),
            creates: false,
        }];
        let plan = plan_import(
            "KEY",
            Some("jira:example"),
            true,
            std::slice::from_ref(&manual),
            5,
            &items,
        );
        assert_eq!(plan.numbers, vec![None]);
        assert!(plan.moves.is_empty());
        assert_eq!(plan.counter, 5);
    }

    #[test]
    fn plan_moves_manual_issues_out_of_the_way_of_created_ones() {
        let manual = existing(2, None, None);
        let items = [PlanItem {
            external_id: Some("KEY-2"),
            creates: true,
        }];
        let plan = plan_import(
            "KEY",
            Some("jira:example"),
            true,
            std::slice::from_ref(&manual),
            2,
            &items,
        );
        assert_eq!(plan.numbers, vec![Some(2)]);
        assert_eq!(
            plan.moves,
            vec![Renumbered {
                issue_id: manual.id,
                from: 2,
                to: 3,
                reason: "moved_for_jira_id",
            }]
        );
        assert_eq!(plan.counter, 3);
    }

    #[test]
    fn plan_import_handles_eighty_thousand_items_without_quadratic_work() {
        let mut rng = Rng(42);
        // 50,000 existing issues, a third of them imported earlier under shifted numbers, so many
        // claim a number that another existing issue holds.
        let existing_issues: Vec<ExistingIssue> = (1..=50_000)
            .map(|number| {
                if number % 3 == 0 {
                    existing(
                        number,
                        Some(&format!("KEY-{}", 50_000 - number + 1)),
                        Some("jira:example"),
                    )
                } else {
                    existing(number, None, None)
                }
            })
            .collect();
        let mut ids: Vec<String> = (1..=80_000)
            .map(|n| format!("KEY-{}", n + 20_000))
            .collect();
        for i in (1..ids.len()).rev() {
            ids.swap(i, rng.below(i as u64 + 1) as usize);
        }
        let items: Vec<PlanItem<'_>> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| PlanItem {
                external_id: Some(id),
                creates: i % 10 != 0,
            })
            .collect();

        let started = Instant::now();
        let plan = plan_import(
            "KEY",
            Some("jira:example"),
            true,
            &existing_issues,
            50_000,
            &items,
        );
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "planning took {elapsed:?}"
        );

        assert_eq!(plan.numbers.len(), 80_000);
        assert_eq!(
            plan.numbers.iter().flatten().count(),
            items.iter().filter(|i| i.creates).count()
        );
        assert!(!plan.moves.is_empty());
        // Every final number is used once.
        let moved: HashMap<Uuid, i32> = plan.moves.iter().map(|m| (m.issue_id, m.to)).collect();
        let mut used: HashSet<i32> = HashSet::new();
        for issue in &existing_issues {
            assert!(used.insert(moved.get(&issue.id).copied().unwrap_or(issue.number)));
        }
        for number in plan.numbers.iter().flatten() {
            assert!(used.insert(*number));
        }
        assert_eq!(plan.counter, *used.iter().max().unwrap());
    }
}
