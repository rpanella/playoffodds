//! Independent first-principles combinatorial reproof of solver-settled claims (`D73`, `D78`).
//! Never calls `HiGHS` OR `pumpkin-core`, verifying claims strictly via
//! `exact_combinatorial_search` (`points_branch_and_bound` + `verify_completion`).

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use standings_core::{
    ClinchTarget, InputError, Outcome, StandingsInput, prepare_season, select_rules,
};

use crate::earlier::results_to_mask;
use crate::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};
use crate::points_bnb::exact_combinatorial_search;
use crate::scenarios::{AtLeastKind, GameResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClinchQuestion {
    Eliminated,
    Clinched,
    ControlsDestiny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReproveGameCondition {
    pub game: String,
    pub results: Vec<GameResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ReproveCondition {
    AtLeast {
        kind: AtLeastKind,
        min_half_wins: u32,
        games: Vec<ReproveGameCondition>,
    },
    Game(ReproveGameCondition),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReproveClaim {
    pub team: String,
    pub target: ClinchTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<ClinchQuestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions: Option<Vec<ReproveCondition>>,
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
    pub conditions: Option<Vec<ReproveCondition>>,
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

        let mut direct_masks: Vec<(usize, u8)> = Vec::new();
        let mut sov_groups: Vec<(Vec<(usize, bool)>, u32)> = Vec::new();

        if let Some(ref conds) = claim.conditions {
            for cond in conds {
                match cond {
                    ReproveCondition::Game(gc) => {
                        let p = ref_pos(&gc.game)?;
                        direct_masks.push((p, results_to_mask(&gc.results)));
                    }
                    ReproveCondition::AtLeast {
                        min_half_wins,
                        games,
                        ..
                    } => {
                        let mut vars = Vec::with_capacity(games.len());
                        for gc in games {
                            let p = ref_pos(&gc.game)?;
                            let fav_home = gc.results.contains(&GameResult::Home)
                                && !gc.results.contains(&GameResult::Away);
                            vars.push((p, fav_home));
                        }
                        sov_groups.push((vars, *min_half_wins));
                    }
                }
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
        let mut empty_intersection = false;
        for (p, m) in direct_masks {
            base_cube[p] &= m;
            if base_cube[p] == 0 {
                empty_intersection = true;
            }
        }
        if empty_intersection {
            results.push(ReproveResult {
                team: claim.team.clone(),
                target: claim.target,
                question: claim.question,
                conditions: claim.conditions.clone(),
                answer: ReproveAnswer::Confirmed,
                results: None,
            });
            continue;
        }

        // Expand cells: for standard conditions `base_cube` is checked directly (or per combination
        // if an `at_least` SOV group is present, enumerating minimal threshold masks bounded by `deadline`).
        let mut cells: Vec<Vec<u8>> = vec![base_cube];
        let mut expand_timed_out = false;
        for (vars, min_hw) in &sov_groups {
            let mut next_cells = Vec::new();
            let mut ticks = 0usize;
            for cur in &cells {
                if !expand_sov_cells(
                    cur,
                    vars,
                    0,
                    *min_hw as i32,
                    &mut next_cells,
                    deadline,
                    &mut ticks,
                ) {
                    expand_timed_out = true;
                    break;
                }
            }
            if expand_timed_out {
                break;
            }
            cells = next_cells;
        }
        if expand_timed_out {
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

        let q = claim.question.unwrap_or(ClinchQuestion::Eliminated);
        let (want_make, wins_out) = match q {
            ClinchQuestion::Eliminated => (true, false),
            ClinchQuestion::Clinched => (false, false),
            ClinchQuestion::ControlsDestiny => (false, true),
        };

        let mut undecided = false;
        let mut contradiction: Option<Vec<ReproveGameOutcome>> = None;

        for cell in &cells {
            let cell_now = Instant::now();
            if cell_now >= deadline {
                undecided = true;
                break;
            }
            let cell_dl = deadline.min(cell_now + search_limit);
            match exact_combinatorial_search(
                &idx,
                &baseline,
                rules,
                team,
                claim.target,
                want_make,
                wins_out,
                &ref_games,
                cell,
                usize::MAX,
                Some(cell_dl),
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
                    break;
                }
                _ => {
                    undecided = true;
                }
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

const MAX_REPROVE_CELLS: usize = 65_536;

fn expand_sov_cells(
    cur: &[u8],
    vars: &[(usize, bool)],
    pos: usize,
    rem_hw: i32,
    out: &mut Vec<Vec<u8>>,
    deadline: Instant,
    ticks: &mut usize,
) -> bool {
    *ticks += 1;
    if (*ticks & 255) == 0 && Instant::now() >= deadline {
        return false;
    }
    if out.len() >= MAX_REPROVE_CELLS {
        return false;
    }
    if rem_hw <= 0 {
        out.push(cur.to_vec());
        return true;
    }
    let max_left = ((vars.len() - pos) as i32) * 2;
    if max_left < rem_hw || pos >= vars.len() {
        return true;
    }
    let (p, fav_home) = vars[pos];
    let win_m = if fav_home { MASK_HOME } else { MASK_AWAY };
    let lose_m = if fav_home { MASK_AWAY } else { MASK_HOME };

    for (m, gain) in [(win_m, 2), (MASK_TIE, 1), (lose_m, 0)] {
        if (cur[p] & m) == 0 {
            continue;
        }
        let mut next = cur.to_vec();
        next[p] &= m;
        if !expand_sov_cells(&next, vars, pos + 1, rem_hw - gain, out, deadline, ticks) {
            return false;
        }
    }
    true
}
