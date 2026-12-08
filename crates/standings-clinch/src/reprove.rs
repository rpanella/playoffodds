//! Independent first-principles combinatorial reproof of solver-settled claims (`D73`, `D78`).
//! Never calls `HiGHS` OR `pumpkin-core`, verifying claims strictly via
//! `exact_combinatorial_search` (`points_branch_and_bound` + `verify_completion`).

use std::time::{Duration, Instant};

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use standings_core::{
    ClinchTarget, InputError, Outcome, StandingsInput, prepare_season, select_rules,
};

use crate::earlier::results_to_mask;
use crate::implicants::MASK_ANY;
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub results: Option<Vec<ReproveGameOutcome>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReproveOutput {
    pub schema: String,
    pub results: Vec<ReproveResult>,
    pub runtime_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct ReproveOptions {
    pub search_time_limit: Option<Duration>,
    pub total_time_limit: Option<Duration>,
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
            });
            continue;
        }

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

        let mut undecided = false;
        let mut contradiction: Option<Vec<ReproveGameOutcome>> = None;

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
            Some((true, Some(witness_results))) => {
                let witness_week: Vec<ReproveGameOutcome> = ref_games
                    .iter()
                    .map(|&g| ReproveGameOutcome {
                        game: idx.game_ids[g].clone(),
                        result: match witness_results[g] {
                            Outcome::HomeWin => GameResult::Home,
                            Outcome::AwayWin => GameResult::Away,
                            Outcome::Tie => GameResult::Tie,
                            Outcome::Unplayed => GameResult::Home,
                        },
                    })
                    .collect();
                contradiction = Some(witness_week);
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
            });
        }
    }

    Ok(ReproveOutput {
        schema: "reprove-output/1".to_string(),
        results,
        runtime_ms: started.elapsed().as_millis() as u64,
    })
}
