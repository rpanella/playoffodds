//! Carry validated ways from earlier scenario runs of the same week (`D86`).

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use standings_core::{
    ClinchTarget, Outcome, STANDINGS_VERSION, SeasonIndex, SeasonState, StandingsInput,
    prepare_season,
};

use crate::implicants::{Cube, MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};
use crate::scenarios::{GameResult, ScenarioOutcome, ScenariosOutput};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EarlierScenarios {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub input: StandingsInput,
    pub output: ScenariosOutput,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EarlierReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub as_of: Option<String>,
    pub used: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub ways: usize,
}

pub struct EarlierWaysResult {
    pub ways: HashMap<(String, ClinchTarget, ScenarioOutcome), Vec<Cube>>,
    pub by_solver: HashSet<(String, ClinchTarget, ScenarioOutcome)>,
    pub reports: Vec<EarlierReport>,
}

pub fn earlier_ways(
    earlier: &[EarlierScenarios],
    input: &StandingsInput,
    idx: &SeasonIndex,
    baseline: &SeasonState,
    rules_id: &str,
    method: &str,
    week_games: &[usize],
) -> EarlierWaysResult {
    let mut ways: HashMap<(String, ClinchTarget, ScenarioOutcome), Vec<Cube>> = HashMap::new();
    let mut by_solver: HashSet<(String, ClinchTarget, ScenarioOutcome)> = HashSet::new();
    let mut reports: Vec<EarlierReport> = Vec::with_capacity(earlier.len());

    let mut position: HashMap<usize, usize> = HashMap::with_capacity(week_games.len());
    for (v, &g) in week_games.iter().enumerate() {
        position.insert(g, v);
    }

    for entry in earlier {
        let as_of = entry.output.as_of.clone();
        if let Some(reason) = unusable(
            &entry.input,
            &entry.output,
            input,
            idx,
            baseline,
            rules_id,
            method,
        ) {
            reports.push(EarlierReport {
                id: entry.id.clone(),
                as_of,
                used: false,
                reason: Some(reason),
                ways: 0,
            });
            continue;
        }

        let mut carried_count = 0usize;
        for sc in &entry.output.scenarios {
            let key = (sc.team.clone(), sc.target, sc.outcome);
            for alternative in &sc.alternatives {
                let mut cube: Cube = vec![MASK_ANY; week_games.len()];
                let mut holds = true;

                for gc in alternative {
                    let Some(&g) = idx.game_index.get(&gc.game) else {
                        holds = false;
                        break;
                    };
                    let bits = results_to_mask(&gc.results);
                    if baseline.result[g] != Outcome::Unplayed {
                        let actual_bit = outcome_to_mask(baseline.result[g]);
                        if (bits & actual_bit) == 0 {
                            holds = false;
                            break;
                        }
                        continue;
                    }
                    let Some(&v) = position.get(&g) else {
                        holds = false;
                        break;
                    };
                    cube[v] &= bits;
                    if cube[v] == 0 {
                        holds = false;
                        break;
                    }
                }

                if !holds {
                    continue;
                }
                ways.entry(key.clone()).or_default().push(cube);
                if sc.by_solver {
                    by_solver.insert(key.clone());
                }
                carried_count += 1;
            }
        }

        reports.push(EarlierReport {
            id: entry.id.clone(),
            as_of,
            used: true,
            reason: None,
            ways: carried_count,
        });
    }

    EarlierWaysResult {
        ways,
        by_solver,
        reports,
    }
}

fn unusable(
    before: &StandingsInput,
    output: &ScenariosOutput,
    input: &StandingsInput,
    idx: &SeasonIndex,
    baseline: &SeasonState,
    rules_id: &str,
    method: &str,
) -> Option<String> {
    if output.schema != "scenarios-output/1" {
        return Some("not a scenarios output".to_string());
    }
    if output.method != method
        || output.engine_version != STANDINGS_VERSION
        || output.rules_id != rules_id
    {
        return Some(format!(
            "made by another engine ({} {} {})",
            output.method, output.engine_version, output.rules_id
        ));
    }
    if before.league != input.league
        || before.season != input.season
        || output.league != input.league
        || output.season != input.season
    {
        return Some("another league or season".to_string());
    }
    let (a_idx, a_base) = match prepare_season(before, None) {
        Ok(pair) => pair,
        Err(e) => return Some(format!("its input is invalid: {e}")),
    };
    if a_idx.team_ids.len() != idx.team_ids.len() {
        return Some("other clubs".to_string());
    }
    for i in 0..a_idx.team_ids.len() {
        let Some(&j) = idx.team_index.get(&a_idx.team_ids[i]) else {
            return Some("other clubs".to_string());
        };
        if a_idx.conference_names[a_idx.conf_of[i]] != idx.conference_names[idx.conf_of[j]]
            || a_idx.division_names[a_idx.div_of[i]] != idx.division_names[idx.div_of[j]]
        {
            return Some("other clubs".to_string());
        }
    }
    if a_idx.game_ids.len() != idx.game_ids.len() {
        return Some("another schedule".to_string());
    }
    for g in 0..a_idx.game_ids.len() {
        let Some(&h) = idx.game_index.get(&a_idx.game_ids[g]) else {
            return Some("another schedule".to_string());
        };
        if a_idx.team_ids[a_idx.home[g]] != idx.team_ids[idx.home[h]]
            || a_idx.team_ids[a_idx.away[g]] != idx.team_ids[idx.away[h]]
        {
            return Some("another schedule".to_string());
        }
        if a_base.result[g] == Outcome::Unplayed {
            continue;
        }
        if a_base.result[g] != baseline.result[h]
            || a_base.home_score[g] != baseline.home_score[h]
            || a_base.away_score[g] != baseline.away_score[h]
        {
            return Some(format!(
                "game {}'s result or score changed",
                a_idx.game_ids[g]
            ));
        }
    }
    None
}

#[inline]
pub fn results_to_mask(results: &[GameResult]) -> u8 {
    let mut m = 0u8;
    for r in results {
        m |= match r {
            GameResult::Home => MASK_HOME,
            GameResult::Away => MASK_AWAY,
            GameResult::Tie => MASK_TIE,
        };
    }
    m
}

#[inline]
pub fn outcome_to_mask(out: Outcome) -> u8 {
    match out {
        Outcome::HomeWin => MASK_HOME,
        Outcome::AwayWin => MASK_AWAY,
        Outcome::Tie => MASK_TIE,
        Outcome::Unplayed => 0,
    }
}
