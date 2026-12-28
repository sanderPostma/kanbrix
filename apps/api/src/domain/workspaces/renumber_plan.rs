//! Which issues of a project change number so imported Jira issues carry their Jira number.

use crate::domain::workspaces::import_numbers::key_issue_number;
use std::collections::HashMap;
use uuid::Uuid;

/// An issue of the project as it is stored before renumbering.
#[derive(Clone, Debug)]
pub(crate) struct ExistingIssue {
    pub id: Uuid,
    pub number: i32,
    pub external_id: Option<String>,
    pub external_source: Option<String>,
}

/// One issue number change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Move {
    pub issue_id: Uuid,
    pub from: i32,
    pub to: i32,
    /// `jira_id` (moved onto its own Jira number) or `moved_for_jira_id` (made room).
    pub reason: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Ordered by `from`.
    pub moves: Vec<Move>,
    /// Issues whose Jira number another issue claims too and gets, ordered by number.
    pub conflicts: Vec<Uuid>,
}

/// Plans the number changes that put every issue imported from Jira on the number of its
/// Jira key (`KEY-340` -> 340). Of two issues claiming one number, the one already on it
/// wins, otherwise the one with the lowest number. An issue that does not get a claim of
/// its own and sits on a claimed number makes room above `highest_used`, every current
/// number and every claimed number. Vacated numbers stay free.
///
/// `highest_used`: maximum of issue_counter and every number in the key history of this
/// project key. `None` when the numbers above these do not fit in an issue number.
pub(crate) fn plan(project_key: &str, issues: &[ExistingIssue], highest_used: i32) -> Option<Plan> {
    let claim = |issue: &ExistingIssue| {
        issue
            .external_source
            .as_deref()
            .filter(|source| source.starts_with("jira:"))?;
        key_issue_number(project_key, issue.external_id.as_deref()?)
    };
    let mut by_number: Vec<&ExistingIssue> = issues.iter().collect();
    by_number.sort_unstable_by_key(|issue| issue.number);

    let mut winners: HashMap<i32, &ExistingIssue> = HashMap::new();
    for &issue in &by_number {
        let Some(wanted) = claim(issue) else {
            continue;
        };
        let winner = winners.entry(wanted).or_insert(issue);
        if issue.number == wanted {
            *winner = issue;
        }
    }

    let mut highest = winners.keys().copied().fold(highest_used, i32::max);
    if let Some(last) = by_number.last() {
        highest = highest.max(last.number);
    }

    let mut moves = Vec::new();
    let mut conflicts = Vec::new();
    for issue in by_number {
        let wanted = claim(issue);
        let wins = wanted.filter(|n| winners[n].id == issue.id);
        if wanted.is_some() && wins.is_none() {
            conflicts.push(issue.id);
        }
        let (to, reason) = match wins {
            Some(number) if number != issue.number => (number, "jira_id"),
            None if winners.contains_key(&issue.number) => {
                highest = highest.checked_add(1)?;
                (highest, "moved_for_jira_id")
            }
            _ => continue,
        };
        moves.push(Move {
            issue_id: issue.id,
            from: issue.number,
            to,
            reason,
        });
    }
    Some(Plan { moves, conflicts })
}

#[cfg(test)]
mod tests {
    use super::{plan, ExistingIssue, Move, Plan};
    use uuid::Uuid;

    fn issue_from(number: i32, external_id: Option<&str>, source: Option<&str>) -> ExistingIssue {
        ExistingIssue {
            id: Uuid::new_v4(),
            number,
            external_id: external_id.map(str::to_owned),
            external_source: source.map(str::to_owned),
        }
    }

    fn jira(number: i32, key: &str) -> ExistingIssue {
        issue_from(number, Some(key), Some("jira:example"))
    }

    fn local(number: i32) -> ExistingIssue {
        issue_from(number, None, None)
    }

    fn jira_id(issue: &ExistingIssue, to: i32) -> Move {
        Move {
            issue_id: issue.id,
            from: issue.number,
            to,
            reason: "jira_id",
        }
    }

    fn makes_room(issue: &ExistingIssue, to: i32) -> Move {
        Move {
            issue_id: issue.id,
            from: issue.number,
            to,
            reason: "moved_for_jira_id",
        }
    }

    fn moves_only(moves: Vec<Move>) -> Option<Plan> {
        Some(Plan {
            moves,
            conflicts: vec![],
        })
    }

    #[test]
    fn a_shifted_series_moves_back() {
        let manual = local(523);
        let first = jira(524, "KEY-523");
        let second = jira(525, "KEY-524");

        let got = plan("KEY", &[second.clone(), manual.clone(), first.clone()], 525);

        assert_eq!(
            got,
            moves_only(vec![
                makes_room(&manual, 526),
                jira_id(&first, 523),
                jira_id(&second, 524),
            ])
        );
    }

    #[test]
    fn two_issues_can_swap() {
        let a = jira(160, "KEY-340");
        let b = jira(340, "KEY-160");

        let got = plan("KEY", &[b.clone(), a.clone()], 340);

        assert_eq!(got, moves_only(vec![jira_id(&a, 340), jira_id(&b, 160)]));
    }

    #[test]
    fn issues_on_their_number_stay() {
        let issues = [jira(3, "KEY-3"), local(4)];

        assert_eq!(plan("KEY", &issues, 4), moves_only(vec![]));
    }

    #[test]
    fn other_sources_and_unknown_sources_do_not_claim() {
        let linear = issue_from(1, Some("KEY-9"), Some("linear:x"));
        let unknown = issue_from(2, Some("KEY-8"), None);
        assert_eq!(
            plan("KEY", &[linear.clone(), unknown.clone()], 2),
            moves_only(vec![])
        );

        let claimant = jira(5, "KEY-1");
        let got = plan("KEY", &[linear.clone(), unknown, claimant.clone()], 5);

        assert_eq!(
            got,
            moves_only(vec![makes_room(&linear, 6), jira_id(&claimant, 1)])
        );
    }

    #[test]
    fn two_sites_claiming_one_number() {
        let on_it = jira(7, "KEY-7");
        let other = issue_from(2, Some("KEY-7"), Some("jira:other"));
        assert_eq!(
            plan("KEY", &[other.clone(), on_it], 7),
            Some(Plan {
                moves: vec![],
                conflicts: vec![other.id],
            })
        );

        let low = issue_from(9, Some("KEY-7"), Some("jira:other"));
        let high = jira(11, "KEY-007");
        assert_eq!(
            plan("KEY", &[high.clone(), low.clone()], 11),
            Some(Plan {
                moves: vec![jira_id(&low, 7)],
                conflicts: vec![high.id],
            })
        );
    }

    #[test]
    fn a_losing_claim_on_a_claimed_number_makes_room() {
        // Two claim KEY-5 and the one on 5 gets it; two claim KEY-3 and the lower one gets it.
        let loses_five = jira(3, "KEY-5");
        let wins_three = jira(4, "KEY-3");
        let wins_five = jira(5, "KEY-5");
        let loses_three = jira(6, "KEY-3");
        let claims_six = jira(8, "KEY-6");
        let claims_eight = jira(9, "KEY-8");

        let got = plan(
            "KEY",
            &[
                wins_five,
                loses_three.clone(),
                claims_six.clone(),
                loses_five.clone(),
                claims_eight.clone(),
                wins_three.clone(),
            ],
            9,
        )
        .unwrap();

        assert_eq!(got.conflicts, vec![loses_five.id, loses_three.id]);
        assert_eq!(
            got.moves,
            vec![
                makes_room(&loses_five, 10),
                jira_id(&wins_three, 3),
                makes_room(&loses_three, 11),
                jira_id(&claims_six, 6),
                jira_id(&claims_eight, 8),
            ]
        );
    }

    #[test]
    fn room_is_made_above_every_number_ever_used() {
        let manual = local(1);
        let claimant = jira(2, "KEY-1");

        let got = plan("KEY", &[manual.clone(), claimant.clone()], 900);

        assert_eq!(
            got,
            moves_only(vec![makes_room(&manual, 901), jira_id(&claimant, 1)])
        );
    }

    #[test]
    fn a_key_of_another_project_does_not_claim() {
        let issues = [jira(1, "ENG-2"), local(2)];

        assert_eq!(plan("KEY", &issues, 2), moves_only(vec![]));
    }

    #[test]
    fn keys_match_the_project_key_in_any_case() {
        let claimant = jira(1, "key-2");

        let got = plan("KEY", std::slice::from_ref(&claimant), 1);

        assert_eq!(got, moves_only(vec![jira_id(&claimant, 2)]));
    }

    #[test]
    fn there_is_no_plan_when_the_numbers_run_out() {
        let issues = [local(1), jira(2, "KEY-1")];

        assert_eq!(plan("KEY", &issues, i32::MAX), None);
    }
}
