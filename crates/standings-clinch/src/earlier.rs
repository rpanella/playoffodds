//! Carry validated ways from earlier scenario runs of the same week (`D86`).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use standings_core::{
    ClinchTarget, Outcome, STANDINGS_VERSION, SeasonIndex, SeasonState, StandingsInput,
    prepare_season,
};

use crate::cpsat::solver_available;
use crate::digest::input_digest;
use crate::fullset::check_proof_records;
use crate::implicants::{Cube, MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};
use crate::scenarios::{GameResult, ScenarioOutcome, ScenariosOutput, select_this_week, ways_of_conditions};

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
    /// The carried ways that do not rest on the solver (`carried_from`).
    pub by_search: HashMap<(String, ClinchTarget, ScenarioOutcome), Vec<Cube>>,
    pub reports: Vec<EarlierReport>,
}

type ListKey = (String, ClinchTarget, ScenarioOutcome);

/// The ways that one earlier output hands to this run: for each of its lists the ways it held that still hold, as
/// ways of this week's open games, and whether a search proved each of them.
///
/// The output is read as strictly as the engine writes: a way names games of the output's week, each once and with
/// a result, in wording that says what the results say, and what a list says of how its ways were proven fits
/// together (`fullset::check_proof_records`). An output that fails any of this is not used at all: the run acts on
/// these records, and a way that is wrongly taken as proven by a search is shown without the proof it waits for.
///
/// A list that does not rest on the solver hands on its written ways, all proven by a search. A list that does
/// hands on what it held, which it wrote for this: the ways a search proved and the kept ways that are to be
/// proven again. They cover what the written ways cover, and the run that starts from them says of every way
/// what the earlier run said, with the same ways left to prove again. It also hands on its written ways that
/// do not rest on the solver, as ways the next run holds: the ways a search proved cover each of them, but
/// several narrower ones may do so together, each inside a way that rests on the solver, and a run that is
/// stopped writes its ways unmerged, so without them it would write only the ways that rest on the solver and
/// a way that was showing would be gone. A way holds where no game played since went against it, and it is then
/// the way without those games; how it was proven stays with it, so a kept way that such a game has taken away
/// takes its need of a proof with it. A list that rests on the solver and wrote neither flags nor kept ways was
/// written before there were any: all its ways rest on it.
fn carried_from(
    output: &ScenariosOutput,
    idx: &SeasonIndex,
    baseline: &SeasonState,
    position: &HashMap<usize, usize>,
    width: usize,
) -> Result<Vec<(ListKey, Cube, bool)>, String> {
    let mut earlier_week: Vec<usize> = Vec::with_capacity(output.games.len());
    for id in &output.games {
        earlier_week.push(*idx.game_index.get(id).ok_or_else(|| format!("its week has game {id}, which the schedule does not have"))?);
    }
    // What is left of a way now: nothing where a game played since went against it.
    let left_of = |way: &Cube| -> Result<Option<Cube>, String> {
        let mut now: Cube = vec![MASK_ANY; width];
        for (v, &results) in way.iter().enumerate().filter(|&(_, &results)| results != MASK_ANY) {
            let g = earlier_week[v];
            if baseline.result[g] != Outcome::Unplayed {
                if (results & outcome_to_mask(baseline.result[g])) == 0 {
                    return Ok(None);
                }
                continue;
            }
            let at = position.get(&g).ok_or_else(|| format!("game {} of its week is neither played nor one of this week's", idx.game_ids[g]))?;
            now[*at] = results;
        }
        Ok(Some(now))
    };
    let mut carried: Vec<(ListKey, Cube, bool)> = Vec::new();
    for sc in &output.scenarios {
        let key: ListKey = (sc.team.clone(), sc.target, sc.outcome);
        let of_list = |why: String| format!("{} {:?} {:?}: {why}", sc.team, sc.target, sc.outcome);
        let written = ways_of_conditions(idx, &earlier_week, &sc.alternatives).map_err(of_list)?;
        let to_prove_again = ways_of_conditions(idx, &earlier_week, &sc.solver_kept).map_err(of_list)?;
        let proven = ways_of_conditions(idx, &earlier_week, &sc.search_kept).map_err(of_list)?;
        let no_records = sc.by_solver && sc.ways_by_solver.is_empty() && sc.solver_kept.is_empty() && sc.search_kept.is_empty();
        if !no_records {
            check_proof_records(&written, sc.complete, sc.by_solver, &sc.ways_by_solver, &to_prove_again, &proven).map_err(of_list)?;
        }
        // What the list held, and whether a search proved it.
        let held: Vec<(&Cube, bool)> = if no_records {
            written.iter().map(|way| (way, false)).collect()
        } else if !sc.by_solver {
            written.iter().map(|way| (way, true)).collect()
        } else {
            // The written ways without a flag are held as ways only: what proves them is the ways a search proved.
            let without_a_flag = written.iter().zip(&sc.ways_by_solver).filter(|&(_, &flag)| !flag).map(|(way, _)| (way, false));
            without_a_flag.chain(proven.iter().map(|way| (way, true))).chain(to_prove_again.iter().map(|way| (way, false))).collect()
        };
        for (way, by_search) in held {
            if let Some(now) = left_of(way).map_err(of_list)? {
                carried.push((key.clone(), now, by_search));
            }
        }
    }
    Ok(carried)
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
    let mut by_search: HashMap<(String, ClinchTarget, ScenarioOutcome), Vec<Cube>> = HashMap::new();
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

        // Nothing of an output is used unless all of it reads as the engine writes it.
        let carried = match carried_from(&entry.output, idx, baseline, &position, week_games.len()) {
            Ok(carried) => carried,
            Err(reason) => {
                reports.push(EarlierReport { id: entry.id.clone(), as_of, used: false, reason: Some(format!("it cannot be read as written ({reason})")), ways: 0 });
                continue;
            }
        };
        let carried_count = carried.len();
        for (key, way, proven_by_search) in carried {
            if proven_by_search {
                by_search.entry(key.clone()).or_default().push(way.clone());
            }
            ways.entry(key).or_default().push(way);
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
        by_search,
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
    // A run with a solver and a run without one are two engines to the carry, as a run of another method is.
    // Otherwise what an output says of itself would not hold of the output that takes its ways in: a run that
    // says it had no solver, with ways in its lists that rest on one.
    if output.solver != solver_available() {
        let (made, has) = if output.solver { ("with", "none") } else { ("without", "one") };
        return Some(format!("made {made} the solver, and this run has {has}"));
    }
    // And an output that says it had no solver has no way that rests on one. (An engine before this check took
    // such ways from a run with the solver and wrote them under its own "no solver".)
    if !output.solver && output.scenarios.iter().any(|list| list.by_solver || !list.solver_kept.is_empty() || list.ways_by_solver.contains(&true)) {
        return Some("it says it was made without the solver, and has ways that rest on one".to_string());
    }
    if before.league != input.league
        || before.season != input.season
        || output.league != input.league
        || output.season != input.season
    {
        return Some("another league or season".to_string());
    }
    // The output was made from the input it comes with. Its ways were proven on the results of that input, and
    // what follows only holds that input against the current one: an output made from other results would pass
    // it with ways that are false here.
    if output.input_digest.is_empty() {
        return Some("it does not say which input it was made from".to_string());
    }
    if output.input_digest != input_digest(before) {
        return Some("it was not made from the input it comes with".to_string());
    }
    let (a_idx, a_base) = match prepare_season(before, None) {
        Ok(pair) => pair,
        Err(e) => return Some(format!("its input is invalid: {e}")),
    };
    // The output is about the week of the input it comes with, game for game. Its ways and what it says of
    // their proofs are read over those games, and a game that was played before that week is none of them.
    match select_this_week(&a_idx, &a_base) {
        Ok((week, games, _)) => {
            if output.week != week || !output.games.iter().eq(games.iter().map(|&g| &a_idx.game_ids[g])) {
                return Some("its week or its games are not those of its input".to_string());
            }
        }
        Err(e) => return Some(format!("its input has no week: {e}")),
    }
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
