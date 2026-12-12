//! Independent first-principles combinatorial reproof of solver-settled claims (`D73`, `D78`).
//! Never calls the solver or `pumpkin-core`, verifying claims strictly via
//! `exact_combinatorial_search` (`points_branch_and_bound` + `verify_completion`).

use std::time::{Duration, Instant};

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use standings_core::{
    ClinchTarget, InputError, Outcome, RulesModule, SeasonIndex, SeasonState, StandingsInput, prepare_season, select_rules, verify_completion,
};

use crate::digest::input_digest;
use crate::earlier::{outcome_to_mask, results_to_mask};
use crate::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME};
use crate::points_bnb::exact_combinatorial_search;
use crate::scenarios::{GameResult, plain_only};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClinchQuestion {
    Eliminated,
    Clinched,
    ControlsDestiny,
}

/// One condition of a claim. Like a condition of a way it is read only if it is a plain one (`GameCondition`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReproveGameConditionAsRead")]
pub struct ReproveGameCondition {
    pub game: String,
    pub results: Vec<GameResult>,
}

#[derive(Deserialize)]
struct ReproveGameConditionAsRead {
    game: String,
    results: Vec<GameResult>,
    #[serde(default)]
    kind: Option<IgnoredAny>,
    #[serde(default)]
    min_half_wins: Option<IgnoredAny>,
    #[serde(default)]
    games: Option<IgnoredAny>,
}

impl TryFrom<ReproveGameConditionAsRead> for ReproveGameCondition {
    type Error = String;

    fn try_from(read: ReproveGameConditionAsRead) -> Result<Self, String> {
        plain_only(read.kind.is_some() || read.min_half_wins.is_some() || read.games.is_some())?;
        Ok(Self { game: read.game, results: read.results })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReproveClaim {
    pub team: String,
    pub target: ClinchTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<ClinchQuestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions: Option<Vec<ReproveGameCondition>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReproveAnswer {
    Confirmed,
    Contradicted,
    Undecided,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReproveGameOutcome {
    pub game: String,
    pub result: GameResult,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReproveResult {
    pub team: String,
    pub target: ClinchTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<ClinchQuestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions: Option<Vec<ReproveGameCondition>>,
    pub answer: ReproveAnswer,
    /// With `contradicted`: the completion that contradicts the claim, as every game that was still to play with
    /// its result. It has gone through the seeding code (`whole_completion`), and whoever keeps it can put it
    /// through again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub results: Option<Vec<ReproveGameOutcome>>,
    /// The search found a completion against the claim that the seeding code does not accept as one. That is a
    /// fault of the search and not an answer: the claim is left undecided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault: Option<String>,
    /// False for a claim that is undecided because the run's time was up before the claim had the time for a search
    /// that each claim is to have (`search_time_limit`). Such a claim has not been tried, and asking again in a
    /// run with time is worth it; an undecided claim that had its time is one the search does not settle in it.
    #[serde(default = "yes")]
    pub searched: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReproveOutput {
    pub schema: String,
    /// The digest of the input the claims were searched on (`digest::input_digest`): an answer holds for that input
    /// and for no other.
    #[serde(default)]
    pub input_digest: String,
    pub results: Vec<ReproveResult>,
    pub runtime_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct ReproveOptions {
    pub search_time_limit: Option<Duration>,
    pub total_time_limit: Option<Duration>,
}

/// The completion a search found against a claim, as the answer has it: every game that was still to play, with
/// its result. It first goes through what every "possible" answer of the engine goes through: each open game has a
/// result, the results lie inside the claim's conditions, the team wins each of its games where the claim is that
/// it controls its destiny, the games that were played have the results they had, and the seeding code says of the
/// finished season what the search said. A completion that fails any of this is a fault of the search.
#[allow(clippy::too_many_arguments)]
fn whole_completion(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    wins_out: bool,
    named: &[usize],
    conditions: &[u8],
    found: &[Outcome],
) -> Result<Vec<ReproveGameOutcome>, String> {
    if found.len() != idx.game_ids.len() {
        return Err("the search returned results for another number of games".to_string());
    }
    let mut state = baseline.clone();
    let mut completion = Vec::new();
    for g in (0..idx.game_ids.len()).filter(|&g| baseline.result[g] == Outcome::Unplayed) {
        let (result, winner) = match found[g] {
            Outcome::HomeWin => (GameResult::Home, Some(idx.home[g])),
            Outcome::AwayWin => (GameResult::Away, Some(idx.away[g])),
            Outcome::Tie => (GameResult::Tie, None),
            Outcome::Unplayed => return Err(format!("the search left game {} without a result", idx.game_ids[g])),
        };
        if wins_out && (idx.home[g] == team || idx.away[g] == team) && winner != Some(team) {
            return Err(format!("the search has the team not winning game {}", idx.game_ids[g]));
        }
        state.apply(idx, g, found[g], None);
        completion.push(ReproveGameOutcome { game: idx.game_ids[g].clone(), result });
    }
    for (&g, &allowed) in named.iter().zip(conditions) {
        if allowed & outcome_to_mask(found[g]) == 0 {
            return Err(format!("the search has game {} outside the claim's conditions", idx.game_ids[g]));
        }
    }
    if state.result != found {
        return Err("the search has a game that was played with another result than it had".to_string());
    }
    if !verify_completion(idx, &state, rules, team, target, want_make, false, None) {
        return Err("the seeding code does not accept the completion the search found against the claim".to_string());
    }
    Ok(completion)
}

pub fn reprove_claims(
    input: &StandingsInput,
    claims: &[ReproveClaim],
    opts: &ReproveOptions,
) -> Result<ReproveOutput, InputError> {
    let started = Instant::now();
    let total_limit = opts.total_time_limit.unwrap_or(Duration::from_secs(240));
    let search_limit = opts.search_time_limit.unwrap_or(Duration::from_secs(30));
    let deadline = started + total_limit;

    let rules = select_rules(&input.league, input.season).map_err(InputError)?;
    let (idx, baseline) = prepare_season(input, Some(rules.conferences))?;

    let mut results = Vec::with_capacity(claims.len());

    for claim in claims {
        let Some(&team) = idx.team_index.get(&claim.team) else {
            return Err(InputError(format!("unknown team {}", claim.team)));
        };

        let mut ref_games: Vec<usize> = Vec::new();
        let mut ref_pos = |game_id: &str| -> Result<usize, InputError> {
            let Some(&g) = idx.game_index.get(game_id) else {
                return Err(InputError(format!("game {game_id} isn't one still to play")));
            };
            if baseline.result[g] != Outcome::Unplayed {
                return Err(InputError(format!("game {game_id} isn't one still to play")));
            }
            if let Some(p) = ref_games.iter().position(|&x| x == g) {
                Ok(p)
            } else {
                let p = ref_games.len();
                ref_games.push(g);
                Ok(p)
            }
        };

        // A claim names a game once and leaves it a result, as a way the engine writes does. One that does not
        // can stand for no results at all, and nothing contradicts that: it is refused, not confirmed.
        let mut direct_masks: Vec<(usize, u8)> = Vec::new();

        if let Some(ref conds) = claim.conditions {
            for gc in conds {
                let p = ref_pos(&gc.game)?;
                if direct_masks.iter().any(|&(named, _)| named == p) {
                    return Err(InputError(format!("a claim for {} names game {} twice", claim.team, gc.game)));
                }
                let results = results_to_mask(&gc.results);
                if results == 0 {
                    return Err(InputError(format!("a claim for {} leaves game {} no result", claim.team, gc.game)));
                }
                direct_masks.push((p, results));
            }
        }

        let now = Instant::now();
        if now >= deadline {
            results.push(ReproveResult {
                team: claim.team.clone(),
                target: claim.target,
                question: claim.question,
                conditions: claim.conditions.clone(),
                answer: ReproveAnswer::Undecided,
                results: None,
                fault: None,
                searched: false,
            });
            continue;
        }
        let had_its_time = now + search_limit <= deadline;

        let mut base_cube = vec![MASK_ANY; ref_games.len()];
        for (p, m) in direct_masks {
            base_cube[p] = m;
        }

        let q = claim.question.unwrap_or(ClinchQuestion::Eliminated);
        let (want_make, wins_out) = match q {
            ClinchQuestion::Eliminated => (true, false),
            ClinchQuestion::Clinched => (false, false),
            ClinchQuestion::ControlsDestiny => (false, true),
        };

        // Where the claim is that the team controls its destiny, only a completion in which it wins every game it
        // has left counts against it. A condition on one of its own games is taken together with that before the
        // search, as the question code takes a way (`Asker::in_mode`): the search is asked for the win alone, and
        // a condition that leaves the win out leaves no completion that could contradict the claim.
        if wins_out {
            let mut none_inside = false;
            for (p, &g) in ref_games.iter().enumerate() {
                let win = if idx.home[g] == team {
                    MASK_HOME
                } else if idx.away[g] == team {
                    MASK_AWAY
                } else {
                    continue;
                };
                base_cube[p] &= win;
                none_inside |= base_cube[p] == 0;
            }
            if none_inside {
                results.push(ReproveResult {
                    team: claim.team.clone(),
                    target: claim.target,
                    question: claim.question,
                    conditions: claim.conditions.clone(),
                    answer: ReproveAnswer::Confirmed,
                    results: None,
                    fault: None,
                    searched: true,
                });
                continue;
            }
        }

        let mut undecided = false;
        let mut contradiction: Option<Vec<ReproveGameOutcome>> = None;
        let mut fault: Option<String> = None;

        match exact_combinatorial_search(
            &idx,
            &baseline,
            rules,
            team,
            claim.target,
            want_make,
            wins_out,
            &ref_games,
            &base_cube,
            usize::MAX,
            Some(deadline.min(now + search_limit)),
        ) {
            Some((false, _)) => {}
            Some((true, Some(found))) => {
                match whole_completion(&idx, &baseline, rules, team, claim.target, want_make, wins_out, &ref_games, &base_cube, &found) {
                    Ok(completion) => contradiction = Some(completion),
                    Err(why) => {
                        fault = Some(why);
                        undecided = true;
                    }
                }
            }
            _ => {
                undecided = true;
            }
        }

        if let Some(witness_week) = contradiction {
            results.push(ReproveResult {
                team: claim.team.clone(),
                target: claim.target,
                question: claim.question,
                conditions: claim.conditions.clone(),
                answer: ReproveAnswer::Contradicted,
                results: Some(witness_week),
                fault: None,
                searched: true,
            });
        } else {
            results.push(ReproveResult {
                team: claim.team.clone(),
                target: claim.target,
                question: claim.question,
                conditions: claim.conditions.clone(),
                answer: if undecided {
                    ReproveAnswer::Undecided
                } else {
                    ReproveAnswer::Confirmed
                },
                results: None,
                fault,
                searched: !undecided || had_its_time,
            });
        }
    }

    Ok(ReproveOutput {
        schema: "reprove-output/1".to_string(),
        input_digest: input_digest(input),
        results,
        runtime_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A completion that the search hands back against a claim is taken only when it fits the season and the claim
    /// and the seeding code agrees with it. In this season one game is open: with a home win in it T is in the
    /// playoffs, with any other result T is out.
    #[test]
    fn a_completion_that_does_not_fit_is_a_fault_of_the_search() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../standings-gate/data/seasons/wildcard-three-clubs-sweep-open-decider.input.json");
        let input: StandingsInput = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let rules = select_rules(&input.league, input.season).unwrap();
        let (idx, baseline) = prepare_season(&input, Some(rules.conferences)).unwrap();
        let (team, decider) = (idx.team_index["T"], idx.game_index["decider"]);
        assert_eq!(idx.home[decider], team);
        // Against "T is out of the playoffs": a completion in which T is in.
        let whole = |found: &[Outcome], named: &[usize], conditions: &[u8], wins_out: bool| {
            whole_completion(&idx, &baseline, rules, team, ClinchTarget::Playoffs, true, wins_out, named, conditions, found)
        };
        let with = |result: Outcome| {
            let mut found = baseline.result.clone();
            found[decider] = result;
            found
        };

        let home_win = with(Outcome::HomeWin);
        assert_eq!(whole(&home_win, &[decider], &[MASK_HOME], true).unwrap(), [ReproveGameOutcome { game: "decider".to_string(), result: GameResult::Home }]);

        let refused = |found: &[Outcome], named: &[usize], conditions: &[u8], wins_out: bool, why: &str| {
            let said = whole(found, named, conditions, wins_out).unwrap_err();
            assert!(said.contains(why), "{said}");
        };
        refused(&baseline.result, &[], &[], false, "without a result");
        refused(&home_win[1..], &[], &[], false, "another number of games");
        refused(&home_win, &[decider], &[MASK_AWAY], false, "outside the claim's conditions");
        refused(&with(Outcome::Tie), &[], &[], true, "not winning");
        refused(&with(Outcome::AwayWin), &[], &[], false, "the seeding code does not accept");
        // A game that was played, with another result than it had.
        let played = (0..home_win.len()).find(|&g| baseline.result[g] == Outcome::HomeWin).unwrap();
        let mut rewritten = home_win.clone();
        rewritten[played] = Outcome::AwayWin;
        refused(&rewritten, &[], &[], false, "another result than it had");
    }
}
