//! 0-day clinch/elimination statuses and MARCO-driven weekly scenario enumeration,
//! with pure-Rust post-week witness repair, first-class *k-of-n* SOV (`at_least`) compression,
//! `earlier_scenarios` carry (`D86`), and `rayon` multi-worker team parallelism.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use pumpkin_conflict_resolvers::resolvers::ResolutionResolver;
use pumpkin_constraints::less_than_or_equals;
use pumpkin_core::constraints::Constraint;
use pumpkin_core::predicates::Predicate;
use pumpkin_core::results::{
    ProblemSolution, SatisfactionResult, SatisfactionResultUnderAssumptions,
};
use pumpkin_core::termination::Indefinite;
use pumpkin_core::variables::{DomainId, Literal, TransformableVariable};
use pumpkin_core::{Solver, predicate};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use standings_core::{
    ClinchTarget, ClubSet, DecisionKind, InputError, MAX_TEAMS, Outcome, RulesModule,
    STANDINGS_VERSION, SeasonIndex, SeasonState, StandingsInput, StepDecision, StepId,
    prepare_season, select_rules, verify_completion,
};

use crate::cegar::{CegarAnswer, SeasonCegarSolver, mask_to_predicate};
use crate::earlier::{CarriedWay, EarlierReport, EarlierScenarios, earlier_ways};
use crate::cpsat::solver_available;
use crate::model::HardDeadlineGuard;
use crate::implicants::{
    Cube, MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE, allowed_count, covers, games_set,
    irredundant_bounded, prime_implicants_bounded,
};
use crate::points_bnb::{
    cube_out_of_reach_on_points, exact_combinatorial_search_with_ties,
    try_widen_out_of_reach_point,
};

pub const CLINCH_METHOD: &str = "exact-tiebreaks@1";
pub const SCENARIO_METHOD: &str = "exact-scenarios@2";
const CARRY_GAMES: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClinchState {
    Clinched,
    Eliminated,
    Alive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClinchStatus {
    pub team: String,
    pub target: ClinchTarget,
    pub status: ClinchState,
    pub controls_destiny: Option<bool>,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default)]
    pub by_solver: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClinchOutput {
    pub schema: String,
    pub engine_version: String,
    pub rules_id: String,
    pub method: String,
    pub league: String,
    pub season: i32,
    pub as_of: Option<String>,
    pub targets: Vec<ClinchTarget>,
    pub statuses: Vec<ClinchStatus>,
    pub solver: bool,
    pub runtime_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioOutcome {
    Clinch,
    Eliminate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameResult {
    Home,
    Away,
    Tie,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamResult {
    Win,
    Loss,
    Tie,
    WinOrTie,
    LossOrTie,
    WinOrLoss,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AtLeastKind {
    AtLeast,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameCondition {
    pub game: String,
    pub results: Vec<GameResult>,
    pub team: String,
    pub result: TeamResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ScenarioCondition {
    AtLeast {
        kind: AtLeastKind,
        min_half_wins: u32,
        games: Vec<GameCondition>,
    },
    Game(GameCondition),
}

#[derive(Debug, Clone)]
pub struct SovThresholdWay {
    pub direct_cube: Cube,
    pub sov_vars: Vec<(usize, bool)>,
    pub min_half_wins: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scenario {
    pub team: String,
    pub target: ClinchTarget,
    pub outcome: ScenarioOutcome,
    pub complete: bool,
    pub alternatives: Vec<Vec<ScenarioCondition>>,
    #[serde(default)]
    pub cubes: usize,
    #[serde(default)]
    pub cegar_cuts: usize,
    #[serde(default)]
    pub runtime_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earlier_ways: Option<usize>,
    #[serde(default)]
    pub by_solver: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenariosOutput {
    pub schema: String,
    pub engine_version: String,
    pub rules_id: String,
    pub method: String,
    pub league: String,
    pub season: i32,
    pub as_of: Option<String>,
    pub week: Option<i32>,
    pub games: Vec<String>,
    #[serde(default)]
    pub carried: Vec<String>,
    pub scenarios: Vec<Scenario>,
    #[serde(default)]
    pub solver: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earlier: Option<Vec<EarlierReport>>,
    #[serde(default)]
    pub runtime_ms: u64,
}

#[derive(Debug, Clone)]
pub struct ClinchOptions {
    pub first_pass_limit: Option<Duration>,
    pub per_search_limit: Option<Duration>,
    pub destiny_limit: Option<Duration>,
    pub total_time_limit: Option<Duration>,
    pub destiny: bool,
    pub workers: usize,
}

impl Default for ClinchOptions {
    fn default() -> Self {
        Self {
            first_pass_limit: Some(Duration::from_millis(1_000)),
            per_search_limit: Some(Duration::from_secs(60)),
            destiny_limit: Some(Duration::from_millis(50)),
            total_time_limit: Some(Duration::from_secs(180)),
            destiny: false,
            workers: 1,
        }
    }
}

pub fn compute_clinch(
    input: &StandingsInput,
    opts: &ClinchOptions,
) -> Result<ClinchOutput, InputError> {
    let started = Instant::now();
    let rules = select_rules(&input.league, input.season).map_err(InputError)?;
    let (idx, baseline) = prepare_season(input, Some(rules.conferences))?;

    let mut targets = vec![ClinchTarget::Playoffs, ClinchTarget::Division];
    if rules.byes > 0 {
        targets.push(ClinchTarget::TopSeed);
    }

    let run_end = opts.total_time_limit.map(|d| started + d);
    let long_limit = opts.per_search_limit;
    let first_limit = match (opts.first_pass_limit, long_limit) {
        (Some(f), Some(l)) => Some(f.min(l)),
        (Some(f), None) => Some(f),
        (None, l) => l,
    };
    let dest_limit = opts.destiny_limit;

    #[derive(Clone, Copy, Default)]
    struct CachedAns {
        tried_ms: Option<u128>,
        done: bool,
        found: Option<bool>,
        by_solver: bool,
    }

    struct TeamClinchState {
        cache: [CachedAns; 9],
        statuses: Vec<ClinchStatus>,
        open: bool,
    }

    let slot_of = |t: ClinchTarget, want_make: bool, wins_out: bool| -> usize {
        let base = match t {
            ClinchTarget::Division => 0,
            ClinchTarget::Playoffs => 1,
            ClinchTarget::TopSeed => 2,
        };
        if wins_out {
            6 + base
        } else if want_make {
            3 + base
        } else {
            base
        }
    };

    let eval_team = |team: usize,
                     st: &mut TeamClinchState,
                     pass_kind: u8| {
        let _hard_guard = HardDeadlineGuard::set(run_end);
        let mut ask = |target: ClinchTarget,
                       want_make: bool,
                       wins_out: bool,
                       cap: Option<Duration>|
         -> (Option<bool>, bool) {
            let sl = slot_of(target, want_make, wins_out);
            let req_ms = cap.map(|d| d.as_millis()).unwrap_or(u128::MAX);
            let prev = st.cache[sl];
            if prev.done && (prev.found.is_some() || prev.tried_ms.unwrap_or(0) >= req_ms) {
                return (prev.found, prev.by_solver);
            }
            if let Some(end) = run_end
                && Instant::now() >= end
            {
                return (None, false);
            }
            if let Some(ans) =
                quick_points_bound(&idx, &baseline, rules, team, target, want_make, wins_out)
            {
                st.cache[sl] = CachedAns {
                    tried_ms: Some(u128::MAX),
                    done: true,
                    found: Some(ans),
                    by_solver: false,
                };
                return (Some(ans), false);
            }
            let eff_cap = match (cap, run_end) {
                (Some(c), Some(end)) => Some(c.min(end.saturating_duration_since(Instant::now()))),
                (Some(c), None) => Some(c),
                (None, Some(end)) => Some(end.saturating_duration_since(Instant::now())),
                (None, None) => None,
            };
            if eff_cap.is_some_and(|d| d.is_zero()) {
                return (None, false);
            }
            let search_started = Instant::now();
            let mut solver = SeasonCegarSolver::new(
                &idx, &baseline, rules, team, target, want_make, wins_out, false, &[],
            );
            let (res, by_sol) = match solver.solve_cube(&[], eff_cap) {
                CegarAnswer::Sat { .. } => (Some(true), false),
                CegarAnswer::Unknown => (None, false),
                CegarAnswer::Unsat { .. } => {
                    if solver.last_unsat_confirmed {
                        (Some(false), solver.last_unsat_by_solver)
                    } else if solver.used_highs {
                        let rem_conf =
                            eff_cap.map(|c| c.saturating_sub(search_started.elapsed()));
                        match solver.confirm_unsat_cube(&[], None, rem_conf) {
                            (CegarAnswer::Unsat { .. }, confirmed_by_sol) => {
                                (Some(false), confirmed_by_sol)
                            }
                            (CegarAnswer::Sat { .. }, _) => (Some(true), false),
                            (CegarAnswer::Unknown, _) => (None, false),
                        }
                    } else {
                        (Some(false), false)
                    }
                }
            };
            st.cache[sl] = CachedAns {
                tried_ms: Some(req_ms),
                done: true,
                found: res,
                by_solver: by_sol,
            };
            (res, by_sol)
        };

        let lim_for = |target: ClinchTarget, want_make: bool| -> Option<Duration> {
            match pass_kind {
                0 => first_limit,
                1 => {
                    if target == ClinchTarget::TopSeed && want_make {
                        first_limit
                    } else {
                        long_limit
                    }
                }
                _ => long_limit,
            }
        };

        // Nested target exploitation (TopSeed -> Division -> Playoffs)
        let (mut miss_div, mut miss_div_sol) =
            ask(ClinchTarget::Division, false, false, lim_for(ClinchTarget::Division, false));
        let (mut miss_po, mut miss_po_sol) = if miss_div == Some(false) {
            (Some(false), miss_div_sol)
        } else {
            ask(ClinchTarget::Playoffs, false, false, lim_for(ClinchTarget::Playoffs, false))
        };
        let (mut miss_top, miss_top_sol) = if rules.byes == 0 {
            (Some(true), false)
        } else if miss_div == Some(true) || miss_po == Some(true) {
            (Some(true), false)
        } else {
            ask(ClinchTarget::TopSeed, false, false, lim_for(ClinchTarget::TopSeed, false))
        };
        if miss_top == Some(false) {
            if miss_div != Some(false) {
                miss_div = Some(false);
                miss_div_sol = miss_top_sol;
            }
            if miss_po != Some(false) {
                miss_po = Some(false);
                miss_po_sol = miss_top_sol;
            }
        }

        let (mut make_div, mut make_div_sol) = if miss_div == Some(false) {
            (Some(true), false)
        } else {
            ask(ClinchTarget::Division, true, false, lim_for(ClinchTarget::Division, true))
        };
        let (mut make_po, make_po_sol) = if miss_po == Some(false) || make_div == Some(true) {
            (Some(true), false)
        } else {
            ask(ClinchTarget::Playoffs, true, false, lim_for(ClinchTarget::Playoffs, true))
        };
        if make_po == Some(false) {
            make_div_sol = if make_div == Some(false) {
                make_div_sol && make_po_sol
            } else {
                make_po_sol
            };
            make_div = Some(false);
        }
        let (make_top, make_top_sol) = if rules.byes == 0 {
            (Some(false), false)
        } else if miss_top == Some(false) {
            (Some(true), false)
        } else if make_div == Some(false) {
            (Some(false), make_div_sol)
        } else {
            ask(ClinchTarget::TopSeed, true, false, lim_for(ClinchTarget::TopSeed, true))
        };
        if make_top == Some(true) {
            make_div = Some(true);
            make_po = Some(true);
        }
        if rules.byes == 0 {
            miss_top = Some(true);
        }

        let get_miss = |t: ClinchTarget| match t {
            ClinchTarget::Division => (miss_div, miss_div_sol),
            ClinchTarget::Playoffs => (miss_po, miss_po_sol),
            ClinchTarget::TopSeed => (miss_top, miss_top_sol),
        };
        let get_make = |t: ClinchTarget| match t {
            ClinchTarget::Division => (make_div, make_div_sol),
            ClinchTarget::Playoffs => (make_po, make_po_sol),
            ClinchTarget::TopSeed => (make_top, make_top_sol),
        };
        let status_of = |t: ClinchTarget| -> ClinchState {
            if get_miss(t).0 == Some(false) {
                ClinchState::Clinched
            } else if get_make(t).0 == Some(false) {
                ClinchState::Eliminated
            } else {
                ClinchState::Alive
            }
        };

        let mut dest_div: Option<bool> = None;
        let mut dest_po: Option<bool> = None;
        let mut dest_top: Option<bool> = None;

        if opts.destiny {
            let st_div = status_of(ClinchTarget::Division);
            if st_div == ClinchState::Alive {
                dest_div = ask(ClinchTarget::Division, false, true, dest_limit)
                    .0
                    .map(|w| !w);
            }
            let wins_out_div = st_div == ClinchState::Clinched || dest_div == Some(true);
            let cant_win_out_div = st_div == ClinchState::Eliminated || dest_div == Some(false);

            let st_po = status_of(ClinchTarget::Playoffs);
            if st_po == ClinchState::Alive {
                dest_po = if wins_out_div {
                    Some(true)
                } else {
                    ask(ClinchTarget::Playoffs, false, true, dest_limit)
                        .0
                        .map(|w| !w)
                };
            }

            if rules.byes > 0 {
                let st_top = status_of(ClinchTarget::TopSeed);
                if st_top == ClinchState::Alive {
                    dest_top = if cant_win_out_div || dest_po == Some(false) {
                        Some(false)
                    } else {
                        ask(ClinchTarget::TopSeed, false, true, dest_limit)
                            .0
                            .map(|w| !w)
                    };
                    if dest_top == Some(true) {
                        if st_div == ClinchState::Alive && dest_div.is_none() {
                            dest_div = Some(true);
                        }
                        if st_po == ClinchState::Alive && dest_po.is_none() {
                            dest_po = Some(true);
                        }
                    }
                }
            }
        }

        let mut team_out = Vec::with_capacity(targets.len());
        let mut any_open = false;
        for &t in &targets {
            let (miss, miss_sol) = get_miss(t);
            let (make, make_sol) = get_make(t);
            let status = status_of(t);
            let undecided = status == ClinchState::Alive && (miss.is_none() || make.is_none());
            if undecided {
                any_open = true;
            }
            let controls_destiny = if status == ClinchState::Alive && opts.destiny {
                match t {
                    ClinchTarget::Division => dest_div,
                    ClinchTarget::Playoffs => dest_po,
                    ClinchTarget::TopSeed => dest_top,
                }
            } else {
                None
            };
            let timed_out = undecided
                || (status == ClinchState::Alive && opts.destiny && controls_destiny.is_none());
            let by_solver = match status {
                ClinchState::Clinched => miss_sol,
                ClinchState::Eliminated => make_sol,
                ClinchState::Alive => false,
            };

            team_out.push(ClinchStatus {
                team: idx.team_ids[team].clone(),
                target: t,
                status,
                controls_destiny,
                timed_out,
                by_solver,
            });
        }
        st.statuses = team_out;
        st.open = any_open;
    };

    let mut states: Vec<TeamClinchState> = (0..idx.n)
        .map(|_| TeamClinchState {
            cache: [CachedAns::default(); 9],
            statuses: Vec::new(),
            open: true,
        })
        .collect();

    let need_multi_pass = match (first_limit, long_limit) {
        (Some(f), Some(l)) => l > f,
        (Some(_), None) => true,
        _ => false,
    };
    let passes: &[u8] = if need_multi_pass { &[0, 1, 2] } else { &[2] };

    let pool = if opts.workers > 1 && idx.n > 1 {
        rayon::ThreadPoolBuilder::new()
            .num_threads(opts.workers)
            .build()
            .ok()
    } else {
        None
    };

    for &pk in passes {
        if run_end.is_some_and(|end| Instant::now() >= end) {
            break;
        }
        if let Some(ref p) = pool {
            p.install(|| {
                states
                    .par_iter_mut()
                    .with_max_len(1)
                    .enumerate()
                    .for_each(|(team, st)| {
                        if st.open {
                            eval_team(team, st, pk);
                        }
                    });
            });
        } else {
            for (team, st) in states.iter_mut().enumerate() {
                if st.open {
                    eval_team(team, st, pk);
                }
            }
        }
    }

    let statuses: Vec<ClinchStatus> = states.into_iter().flat_map(|s| s.statuses).collect();

    Ok(ClinchOutput {
        schema: "clinch-output/1".to_string(),
        engine_version: STANDINGS_VERSION.to_string(),
        rules_id: rules.id.to_string(),
        method: CLINCH_METHOD.to_string(),
        league: input.league.clone(),
        season: input.season,
        as_of: input.as_of.clone(),
        targets,
        statuses,
        solver: solver_available(),
        runtime_ms: started.elapsed().as_millis() as u64,
    })
}

fn quick_points_bound(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    wins_out: bool,
) -> Option<bool> {
    let g_t = i64::from(idx.scheduled_games_count[team]);
    if g_t == 0 {
        return None;
    }
    let mut open_t = 0i64;
    for &g in &idx.team_games[team] {
        if s.result[g] == Outcome::Unplayed {
            open_t += 1;
        }
    }
    let win_own = want_make || wins_out;
    let t_pts = s.pct_num(team) + if win_own { 2 * open_t } else { 0 };

    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];

    if want_make {
        let mut strictly_above = 0usize;
        let mut own_above = 0usize;
        let mut div_has_above = [false; 16];
        for i in idx.conf_teams[conf].iter() {
            if i == team {
                continue;
            }
            let g_i = i64::from(idx.scheduled_games_count[i]);
            let min_i = s.pct_num(i)
                + if !win_own {
                    idx.team_games[team]
                        .iter()
                        .filter(|&&g| {
                            s.result[g] == Outcome::Unplayed && idx.opponent(g, team) == i
                        })
                        .count() as i64
                        * 2
                } else {
                    0
                };
            if min_i * g_t > t_pts * g_i {
                strictly_above += 1;
                div_has_above[idx.div_of[i]] = true;
                if idx.div_of[i] == own_div {
                    own_above += 1;
                }
            }
        }
        let wc_above = strictly_above - div_has_above.iter().filter(|&&b| b).count();
        let impossible = match target {
            ClinchTarget::Division => own_above > 0,
            ClinchTarget::TopSeed => strictly_above > 0,
            ClinchTarget::Playoffs => own_above > 0 && wc_above >= rules.wild_cards,
        };
        if impossible {
            return Some(false);
        }
    } else {
        let mut can_tie_or_pass = 0usize;
        let mut own_can = 0usize;
        let mut div_has_can = [false; 16];
        for i in idx.conf_teams[conf].iter() {
            if i == team {
                continue;
            }
            let g_i = i64::from(idx.scheduled_games_count[i]);
            let mut open_i_non_win_t = 0i64;
            for &g in &idx.team_games[i] {
                if s.result[g] == Outcome::Unplayed {
                    if idx.opponent(g, i) == team && win_own {
                        continue;
                    }
                    open_i_non_win_t += 1;
                }
            }
            let max_i = s.pct_num(i) + 2 * open_i_non_win_t;
            if max_i * g_t >= t_pts * g_i {
                can_tie_or_pass += 1;
                div_has_can[idx.div_of[i]] = true;
                if idx.div_of[i] == own_div {
                    own_can += 1;
                }
            }
        }
        let wc_can = can_tie_or_pass - div_has_can.iter().filter(|&&b| b).count();
        let can_miss = match target {
            ClinchTarget::Division => own_can > 0,
            ClinchTarget::TopSeed => can_tie_or_pass > 0,
            ClinchTarget::Playoffs => own_can > 0 && wc_can >= rules.wild_cards,
        };
        if !can_miss {
            return Some(false);
        }
    }

    None
}

#[derive(Debug, Clone, Default)]
pub struct ScenarioOptions {
    pub statuses: Option<Vec<ClinchStatus>>,
    pub teams: Option<Vec<String>>,
    pub earlier: Option<Vec<EarlierScenarios>>,
    pub question_time_limit: Option<Duration>,
    pub total_time_limit: Option<Duration>,
    pub started_at: Option<Instant>,
    pub workers: usize,
    pub uncapped: bool,
}

/// The week the lists are about: its number, its games in order, and the games of the week before that are still
/// to play and were taken along.
pub fn select_this_week(
    idx: &SeasonIndex,
    baseline: &SeasonState,
) -> Result<(Option<i32>, Vec<usize>, Vec<usize>), InputError> {
    let mut open: Vec<usize> = (0..idx.game_ids.len())
        .filter(|&g| baseline.result[g] == Outcome::Unplayed)
        .collect();
    if open.is_empty() {
        return Ok((None, Vec::new(), Vec::new()));
    }
    for &g in &open {
        if idx.game_weeks[g].is_none() {
            return Err(InputError(format!(
                "game {} has no week; scenarios need the week of every game still to play",
                idx.game_ids[g]
            )));
        }
    }
    let mut weeks: Vec<i32> = open.iter().map(|&g| idx.game_weeks[g].unwrap()).collect();
    weeks.sort_unstable();
    weeks.dedup();
    let first = weeks[0];
    let first_count = open
        .iter()
        .filter(|&&g| idx.game_weeks[g] == Some(first))
        .count();
    let next = if weeks.len() > 1 && first_count <= CARRY_GAMES {
        Some(weeks[1])
    } else {
        None
    };

    open.retain(|&g| {
        let w = idx.game_weeks[g].unwrap();
        w == first || Some(w) == next
    });
    open.sort_by(|&a, &b| {
        let sa = idx.game_starts[a].as_deref().unwrap_or("");
        let sb = idx.game_starts[b].as_deref().unwrap_or("");
        sa.cmp(sb).then_with(|| idx.game_ids[a].cmp(&idx.game_ids[b]))
    });

    let carried = if next.is_some() {
        open.iter()
            .copied()
            .filter(|&g| idx.game_weeks[g] == Some(first))
            .collect()
    } else {
        Vec::new()
    };

    Ok((Some(next.unwrap_or(first)), open, carried))
}

pub fn compute_scenarios(
    input: &StandingsInput,
    opts: &ScenarioOptions,
) -> Result<ScenariosOutput, InputError> {
    let started = opts.started_at.unwrap_or_else(Instant::now);
    let rules = select_rules(&input.league, input.season).map_err(InputError)?;
    let (idx, baseline) = prepare_season(input, Some(rules.conferences))?;
    let (week, week_games, carried) = select_this_week(&idx, &baseline)?;

    let mut targets = vec![ClinchTarget::Playoffs, ClinchTarget::Division];
    if rules.byes > 0 {
        targets.push(ClinchTarget::TopSeed);
    }

    let statuses = match &opts.statuses {
        Some(st) => st.clone(),
        None => compute_clinch(input, &ClinchOptions::default())?.statuses,
    };

    let earlier_res = opts.earlier.as_ref().map(|ear| {
        earlier_ways(
            ear,
            input,
            &idx,
            &baseline,
            rules.id,
            SCENARIO_METHOD,
            &week_games,
        )
    });

    let is_open = |team_id: &str, target: ClinchTarget| -> bool {
        statuses
            .iter()
            .find(|s| s.team == team_id && s.target == target)
            .map(|s| s.status == ClinchState::Alive)
            .unwrap_or(true)
    };

    let only_teams: Option<HashSet<&str>> = opts
        .teams
        .as_ref()
        .map(|ts| ts.iter().map(|s| s.as_str()).collect());

    let deadline = opts.total_time_limit.map(|d| {
        if !opts.uncapped && d >= Duration::from_secs(10) {
            started + d - Duration::from_millis(1_000)
        } else {
            started + d
        }
    });

    let active_teams: Vec<usize> = if week_games.is_empty() {
        Vec::new()
    } else {
        (0..idx.n)
            .filter(|&team| {
                let team_id = idx.team_ids[team].as_str();
                only_teams.as_ref().is_none_or(|f| f.contains(team_id))
            })
            .collect()
    };

    struct TeamWork {
        team: usize,
        clinch_targets: Vec<ClinchTarget>,
        clinch_scenarios: Vec<Scenario>,
        top_clinch_kept: Vec<Cube>,
        top_clinch_sov: Vec<SovThresholdWay>,
        top_clinch_by_solver: bool,
        div_clinch_kept: Vec<Cube>,
        div_clinch_sov: Vec<SovThresholdWay>,
        div_clinch_by_solver: bool,
        elim_non_top: Vec<ClinchTarget>,
        elim_non_top_scenarios: Vec<Scenario>,
        playoffs_elim_kept: Vec<Cube>,
        playoffs_elim_sov: Vec<SovThresholdWay>,
        playoffs_elim_by_solver: bool,
        div_elim_kept: Vec<Cube>,
        div_elim_sov: Vec<SovThresholdWay>,
        div_elim_by_solver: bool,
        open_top_elim: bool,
        top_elim_scenario: Option<Scenario>,
    }

    let mut team_works: Vec<TeamWork> = active_teams
        .iter()
        .map(|&team| {
            let tid = &idx.team_ids[team];
            let clinch_targets: Vec<ClinchTarget> = [
                ClinchTarget::TopSeed,
                ClinchTarget::Division,
                ClinchTarget::Playoffs,
            ]
            .into_iter()
            .filter(|t| targets.contains(t) && is_open(tid, *t))
            .collect();
            let elim_non_top: Vec<ClinchTarget> =
                [ClinchTarget::Playoffs, ClinchTarget::Division]
                    .into_iter()
                    .filter(|t| targets.contains(t) && is_open(tid, *t))
                    .collect();
            let open_top_elim =
                targets.contains(&ClinchTarget::TopSeed) && is_open(tid, ClinchTarget::TopSeed);
            TeamWork {
                team,
                clinch_targets,
                clinch_scenarios: Vec::new(),
                top_clinch_kept: Vec::new(),
                top_clinch_sov: Vec::new(),
                top_clinch_by_solver: false,
                div_clinch_kept: Vec::new(),
                div_clinch_sov: Vec::new(),
                div_clinch_by_solver: false,
                elim_non_top,
                elim_non_top_scenarios: Vec::new(),
                playoffs_elim_kept: Vec::new(),
                playoffs_elim_sov: Vec::new(),
                playoffs_elim_by_solver: false,
                div_elim_kept: Vec::new(),
                div_elim_sov: Vec::new(),
                div_elim_by_solver: false,
                open_top_elim,
                top_elim_scenario: None,
            }
        })
        .collect();

    let empty_ways: Vec<CarriedWay> = Vec::new();
    let pool = if opts.workers > 1 && team_works.len() > 1 {
        rayon::ThreadPoolBuilder::new()
            .num_threads(opts.workers)
            .build()
            .ok()
    } else {
        None
    };

    let run_par = |works: &mut [TeamWork], f: &(dyn Fn(&mut TeamWork) + Sync)| {
        if let Some(ref p) = pool {
            p.install(|| {
                works.par_iter_mut().with_max_len(1).for_each(f);
            });
        } else {
            works.iter_mut().for_each(f);
        }
    };

    let fast_cap = Duration::from_millis(1_500);
    let use_two_pass = !opts.uncapped
        && team_works.len() > 1
        && opts.question_time_limit.is_none_or(|d| d > fast_cap);
    let first_q_limit = if use_two_pass {
        Some(fast_cap)
    } else {
        opts.question_time_limit
    };

    let merge_inherited = |a: &[Cube], b: &[Cube]| -> Vec<Cube> {
        let mut out: Vec<Cube> = a.to_vec();
        for c in b {
            if !out.iter().any(|x| covers(x, c)) {
                out.push(c.clone());
            }
        }
        out
    };

    let merge_inherited_sov =
        |a: &[SovThresholdWay], b: &[SovThresholdWay]| -> Vec<SovThresholdWay> {
            let mut out: Vec<SovThresholdWay> = a.to_vec();
            for s in b {
                if !out.iter().any(|x| {
                    covers(&x.direct_cube, &s.direct_cube)
                        && x.sov_vars == s.sov_vars
                        && x.min_half_wins <= s.min_half_wins
                }) {
                    out.push(s.clone());
                }
            }
            out
        };

    // Phase 1: Clinch lists across all teams (`TopSeed => Division => Playoffs`).
    let run_clinch_team = |tw: &mut TeamWork, q_lim: Option<Duration>, retry_only: bool| {
        let team = tw.team;
        let team_id = &idx.team_ids[team];
        for (pos, &target) in tw.clinch_targets.iter().enumerate() {
            if retry_only && tw.clinch_scenarios[pos].complete {
                continue;
            }
            let (inh_kept, inh_sov, inh_by_sol): (Vec<Cube>, Vec<SovThresholdWay>, bool) =
                match target {
                    ClinchTarget::TopSeed => (Vec::new(), Vec::new(), false),
                    ClinchTarget::Division => (
                        tw.top_clinch_kept.clone(),
                        tw.top_clinch_sov.clone(),
                        tw.top_clinch_by_solver,
                    ),
                    ClinchTarget::Playoffs => (
                        merge_inherited(&tw.top_clinch_kept, &tw.div_clinch_kept),
                        merge_inherited_sov(&tw.top_clinch_sov, &tw.div_clinch_sov),
                        tw.top_clinch_by_solver || tw.div_clinch_by_solver,
                    ),
                };
            let key = (team_id.clone(), target, ScenarioOutcome::Clinch);
            let ear_ways = earlier_res
                .as_ref()
                .and_then(|er| er.ways.get(&key))
                .unwrap_or(&empty_ways);
            let ear_by_solver = earlier_res
                .as_ref()
                .is_some_and(|er| er.by_solver.contains(&key));
            let sc = solve_scenario_list(
                &idx,
                &baseline,
                rules,
                team,
                target,
                ScenarioOutcome::Clinch,
                &week_games,
                &inh_kept,
                &inh_sov,
                inh_by_sol,
                ear_ways,
                ear_by_solver,
                q_lim,
                deadline,
            );
            match target {
                ClinchTarget::TopSeed => {
                    tw.top_clinch_by_solver =
                        sc.used_solver && (!sc.raw_kept.is_empty() || !sc.raw_sov.is_empty());
                    tw.top_clinch_kept = sc.raw_kept;
                    tw.top_clinch_sov = sc.raw_sov;
                }
                ClinchTarget::Division => {
                    tw.div_clinch_by_solver =
                        sc.used_solver && (!sc.raw_kept.is_empty() || !sc.raw_sov.is_empty());
                    tw.div_clinch_kept = sc.raw_kept;
                    tw.div_clinch_sov = sc.raw_sov;
                }
                ClinchTarget::Playoffs => {}
            }
            if retry_only {
                tw.clinch_scenarios[pos] = sc.scenario;
            } else {
                tw.clinch_scenarios.push(sc.scenario);
            }
        }
    };

    // Phase 2: Eliminate (`Playoffs => Division => TopSeed` ONLY — never reverse!).
    let run_elim_non_top = |tw: &mut TeamWork, q_lim: Option<Duration>, retry_only: bool| {
        let team = tw.team;
        let team_id = &idx.team_ids[team];
        for (pos, &target) in tw.elim_non_top.iter().enumerate() {
            if retry_only && tw.elim_non_top_scenarios[pos].complete {
                continue;
            }
            let (inh_kept_slice, inh_sov_slice, inh_by_sol): (
                &[Cube],
                &[SovThresholdWay],
                bool,
            ) = match target {
                ClinchTarget::Playoffs => (&[], &[], false),
                ClinchTarget::Division => (
                    &tw.playoffs_elim_kept,
                    &tw.playoffs_elim_sov,
                    tw.playoffs_elim_by_solver,
                ),
                ClinchTarget::TopSeed => unreachable!(),
            };
            let key = (team_id.clone(), target, ScenarioOutcome::Eliminate);
            let ear_ways = earlier_res
                .as_ref()
                .and_then(|er| er.ways.get(&key))
                .unwrap_or(&empty_ways);
            let ear_by_solver = earlier_res
                .as_ref()
                .is_some_and(|er| er.by_solver.contains(&key));
            let sc = solve_scenario_list(
                &idx,
                &baseline,
                rules,
                team,
                target,
                ScenarioOutcome::Eliminate,
                &week_games,
                inh_kept_slice,
                inh_sov_slice,
                inh_by_sol,
                ear_ways,
                ear_by_solver,
                q_lim,
                deadline,
            );
            match target {
                ClinchTarget::Playoffs => {
                    tw.playoffs_elim_by_solver =
                        sc.used_solver && (!sc.raw_kept.is_empty() || !sc.raw_sov.is_empty());
                    tw.playoffs_elim_kept = sc.raw_kept;
                    tw.playoffs_elim_sov = sc.raw_sov;
                }
                ClinchTarget::Division => {
                    tw.div_elim_by_solver =
                        sc.used_solver && (!sc.raw_kept.is_empty() || !sc.raw_sov.is_empty());
                    tw.div_elim_kept = sc.raw_kept;
                    tw.div_elim_sov = sc.raw_sov;
                }
                ClinchTarget::TopSeed => unreachable!(),
            }
            if retry_only {
                tw.elim_non_top_scenarios[pos] = sc.scenario;
            } else {
                tw.elim_non_top_scenarios.push(sc.scenario);
            }
        }
    };

    let run_top_elim = |tw: &mut TeamWork, q_lim: Option<Duration>| {
        if !tw.open_top_elim {
            return;
        }
        if tw.top_elim_scenario.as_ref().is_some_and(|s| s.complete) {
            return;
        }
        let team = tw.team;
        let team_id = &idx.team_ids[team];
        let inh_top = merge_inherited(&tw.playoffs_elim_kept, &tw.div_elim_kept);
        let inh_top_sov = merge_inherited_sov(&tw.playoffs_elim_sov, &tw.div_elim_sov);
        let inh_top_sol = tw.playoffs_elim_by_solver || tw.div_elim_by_solver;
        let key = (team_id.clone(), ClinchTarget::TopSeed, ScenarioOutcome::Eliminate);
        let ear_ways = earlier_res
            .as_ref()
            .and_then(|er| er.ways.get(&key))
            .unwrap_or(&empty_ways);
        let ear_by_solver = earlier_res
            .as_ref()
            .is_some_and(|er| er.by_solver.contains(&key));
        let sc = solve_scenario_list(
            &idx,
            &baseline,
            rules,
            team,
            ClinchTarget::TopSeed,
            ScenarioOutcome::Eliminate,
            &week_games,
            &inh_top,
            &inh_top_sov,
            inh_top_sol,
            ear_ways,
            ear_by_solver,
            q_lim,
            deadline,
        );
        tw.top_elim_scenario = Some(sc.scenario);
    };

    // Pass 1 (`3s` fast pass across all 3 phases upfront so quick `Eliminate` / `TopSeed` lists never starve!).
    run_par(&mut team_works, &|tw| run_clinch_team(tw, first_q_limit, false));
    if deadline.is_none_or(|dl| Instant::now() < dl) {
        run_par(&mut team_works, &|tw| run_elim_non_top(tw, first_q_limit, false));
    } else {
        for tw in &mut team_works {
            run_elim_non_top(tw, Some(Duration::ZERO), false);
        }
    }
    if deadline.is_none_or(|dl| Instant::now() < dl) {
        run_par(&mut team_works, &|tw| run_top_elim(tw, first_q_limit));
    } else {
        for tw in &mut team_works {
            run_top_elim(tw, Some(Duration::ZERO));
        }
    }

    // Pass 2 (deep pass on remaining incomplete lists, `Clinch -> Playoffs/Div Eliminate -> TopSeed Eliminate`).
    if use_two_pass {
        if deadline.is_none_or(|dl| Instant::now() < dl) {
            run_par(&mut team_works, &|tw| {
                if tw.clinch_scenarios.iter().any(|s| !s.complete) {
                    run_clinch_team(tw, opts.question_time_limit, true);
                }
            });
        }
        if deadline.is_none_or(|dl| Instant::now() < dl) {
            run_par(&mut team_works, &|tw| {
                if tw.elim_non_top_scenarios.iter().any(|s| !s.complete) {
                    run_elim_non_top(tw, opts.question_time_limit, true);
                }
            });
        }
        if deadline.is_none_or(|dl| Instant::now() < dl) {
            run_par(&mut team_works, &|tw| {
                if tw.open_top_elim && tw.top_elim_scenario.as_ref().is_some_and(|s| !s.complete) {
                    run_top_elim(tw, opts.question_time_limit);
                }
            });
        }
    }

    let mut scenarios_out = Vec::new();
    for tw in team_works {
        scenarios_out.extend(tw.clinch_scenarios);
        scenarios_out.extend(tw.elim_non_top_scenarios);
        if let Some(top_s) = tw.top_elim_scenario {
            scenarios_out.push(top_s);
        }
    }

    Ok(ScenariosOutput {
        schema: "scenarios-output/1".to_string(),
        engine_version: STANDINGS_VERSION.to_string(),
        rules_id: rules.id.to_string(),
        method: SCENARIO_METHOD.to_string(),
        league: input.league.clone(),
        season: input.season,
        as_of: input.as_of.clone(),
        week,
        games: week_games.iter().map(|&g| idx.game_ids[g].clone()).collect(),
        carried: carried.iter().map(|&g| idx.game_ids[g].clone()).collect(),
        scenarios: scenarios_out,
        solver: solver_available(),
        earlier: earlier_res.map(|er| er.reports),
        runtime_ms: started.elapsed().as_millis() as u64,
    })
}

struct ListSolveResult {
    scenario: Scenario,
    raw_kept: Vec<Cube>,
    raw_sov: Vec<SovThresholdWay>,
    used_solver: bool,
}

#[derive(Clone)]
struct SavedWitness {
    results: Vec<Outcome>,
    pts: [i64; MAX_TEAMS],
    cpts: [i64; MAX_TEAMS],
}

impl SavedWitness {
    fn from_results(idx: &SeasonIndex, baseline: &SeasonState, results: Vec<Outcome>) -> Self {
        let mut s = baseline.clone();
        for (g, &out) in results.iter().enumerate() {
            if s.result[g] == Outcome::Unplayed && out != Outcome::Unplayed {
                s.apply(idx, g, out, None);
            }
        }
        let mut pts = [0i64; MAX_TEAMS];
        let mut cpts = [0i64; MAX_TEAMS];
        for c in 0..idx.n {
            pts[c] = s.pct_num(c);
            cpts[c] = 2 * i64::from(s.cw[c]) + i64::from(s.ct[c]);
        }
        Self { results, pts, cpts }
    }
}

fn record_saved_witness(
    saved: &mut Vec<SavedWitness>,
    idx: &SeasonIndex,
    baseline: &SeasonState,
    results: &[Outcome],
) {
    if saved.len() >= 128 {
        saved.remove(0);
    }
    saved.push(SavedWitness::from_results(idx, baseline, results.to_vec()));
}

#[allow(clippy::too_many_arguments)]
fn solve_scenario_list(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    outcome: ScenarioOutcome,
    week_games: &[usize],
    inherited_kept: &[Cube],
    inherited_sov: &[SovThresholdWay],
    inherited_by_solver: bool,
    earlier_carried: &[CarriedWay],
    earlier_by_solver: bool,
    question_limit: Option<Duration>,
    run_deadline: Option<Instant>,
) -> ListSolveResult {
    let started = Instant::now();
    let _hard_guard = HardDeadlineGuard::set(run_deadline);
    let w = week_games.len();
    let want_make = outcome == ScenarioOutcome::Eliminate;
    let own_game_pos = week_games
        .iter()
        .position(|&g| idx.home[g] == team || idx.away[g] == team);

    // Reserve a confirmation + prime-implicant window before `run_deadline` so verification
    // never starves at `total_ms` and `total_ms` stays a strict hard ceiling!
    let explore_run_cap = run_deadline.map(|rd| {
        let rem = rd.saturating_duration_since(started);
        if rem >= Duration::from_secs(25) {
            rd - Duration::from_secs(10)
        } else if rem >= Duration::from_secs(6) {
            rd - (rem / 5)
        } else {
            rd
        }
    });
    let list_deadline = match (question_limit.map(|d| started + d), explore_run_cap) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    let earlier_ways_opt = if earlier_carried.is_empty() {
        None
    } else {
        Some(earlier_carried.len())
    };

    // If deadline already expired before starting this list, preserve carried ways and mark incomplete.
    if let Some(dl) = list_deadline
        && Instant::now() >= dl
    {
        let mut ear_cubes = Vec::new();
        let mut ear_sovs = Vec::new();
        for cw in earlier_carried {
            match cw {
                CarriedWay::Cube(c) => ear_cubes.push(c.clone()),
                CarriedWay::Sov(s) => ear_sovs.push(s.clone()),
            }
        }
        let (final_cubes, final_sovs, alternatives, _) = finalize_alternatives(
            idx,
            baseline,
            week_games,
            team,
            target,
            own_game_pos,
            ear_cubes,
            ear_sovs,
            false,
            run_deadline,
        );
        return ListSolveResult {
            scenario: Scenario {
                team: idx.team_ids[team].clone(),
                target,
                outcome,
                complete: false,
                alternatives,
                cubes: 0,
                cegar_cuts: 0,
                runtime_ms: started.elapsed().as_millis() as u64,
                earlier_ways: earlier_ways_opt,
                by_solver: earlier_by_solver,
            },
            raw_kept: final_cubes,
            raw_sov: final_sovs,
            used_solver: earlier_by_solver,
        };
    }

    // 0. Instant mid-season points-only out-of-reach filter (`scenarios.ts:outOfReach`)
    if earlier_carried.is_empty()
        && inherited_kept.is_empty()
        && inherited_sov.is_empty()
        && (is_week_out_of_reach_on_points(idx, baseline, rules, team, target, outcome, week_games)
            || cube_out_of_reach_on_points(
                idx,
                baseline,
                rules,
                team,
                target,
                want_make,
                week_games,
                &vec![MASK_ANY; w],
                list_deadline,
            ))
    {
        return ListSolveResult {
            scenario: Scenario {
                team: idx.team_ids[team].clone(),
                target,
                outcome,
                complete: true,
                alternatives: Vec::new(),
                cubes: 1,
                cegar_cuts: 0,
                runtime_ms: started.elapsed().as_millis() as u64,
                earlier_ways: None,
                by_solver: false,
            },
            raw_kept: Vec::new(),
            raw_sov: Vec::new(),
            used_solver: false,
        };
    }

    let weights = compute_week_weights(idx, baseline, team, target, want_make, week_games);
    let fav_pts = compute_favorable_points(idx, baseline, team, target, outcome, week_games);
    let (direct_contenders, pure_sov_pool) =
        compute_pure_sov_pool(idx, baseline, team, target, want_make, week_games);

    let mut in_week = vec![false; idx.game_ids.len()];
    for &wg in week_games {
        in_week[wg] = true;
    }
    let post_non_team_open: Vec<usize> = (0..idx.game_ids.len())
        .filter(|&g| {
            baseline.result[g] == Outcome::Unplayed
                && !in_week[g]
                && idx.home[g] != team
                && idx.away[g] != team
        })
        .collect();

    let mut cegar = SeasonCegarSolver::new(
        idx, baseline, rules, team, target, want_make, false, false, week_games,
    );

    let mut map_solver = Solver::default();
    let m_vars: Vec<DomainId> = (0..w)
        .map(|_| map_solver.new_bounded_integer(0, 2))
        .collect();
    let mut map_resolver = ResolutionResolver::default();
    let mut map_exhausted = false;

    let mut dev_lits: Vec<Literal> = Vec::new();
    for v in 0..w {
        if weights[v] > 0 {
            let fav = fav_pts[v];
            let mv = m_vars[v];
            let tag = map_solver.new_constraint_tag();
            let dev = map_solver.new_literal_for_predicate(predicate![mv != fav], tag);
            dev_lits.push(dev);
        }
    }

    let mut kept_cubes: Vec<Cube> = Vec::new();
    let mut kept_sov_ways: Vec<SovThresholdWay> = Vec::new();
    let mut any_kept_by_solver = false;
    let mut known_unsat_cubes: Vec<Cube> = Vec::new();
    let mut seen_sat_points: Vec<Cube> = Vec::new();
    let mut learned_regions: Vec<Cube> = Vec::new();
    let mut saved_witnesses: Vec<SavedWitness> = Vec::new();
    let mut cubes_examined = 0usize;
    let mut complete = true;

    // Seed carried ways from `earlier_scenarios` (`D86`) without re-searching them!
    for cw in earlier_carried {
        match cw {
            CarriedWay::Cube(c) => {
                block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, c);
                known_unsat_cubes.push(c.clone());
                kept_cubes.push(c.clone());
            }
            CarriedWay::Sov(s) => {
                block_sov_threshold_in_map(&mut map_solver, &m_vars, &mut map_exhausted, s);
                kept_sov_ways.push(s.clone());
            }
        }
    }

    // Seed with inherited stronger-target SOV threshold ways & standard cubes!
    for inh_sw in inherited_sov {
        block_sov_threshold_in_map(&mut map_solver, &m_vars, &mut map_exhausted, inh_sw);
        kept_sov_ways.push(inh_sw.clone());
    }
    for inh in inherited_kept {
        if map_exhausted {
            break;
        }
        known_unsat_cubes.push(inh.clone());
        let widened = minimize_unsat_cube(
            inh,
            &direct_contenders,
            &weights,
            &post_non_team_open,
            &kept_cubes,
            &mut known_unsat_cubes,
            &mut cegar,
            &mut seen_sat_points,
            &mut learned_regions,
            &mut saved_witnesses,
            &mut map_solver,
            &m_vars,
            &mut map_exhausted,
            idx,
            baseline,
            rules,
            team,
            target,
            want_make,
            week_games,
            post_non_team_open.len() <= 32,
            list_deadline,
        );
        block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &widened);
        known_unsat_cubes.push(widened.clone());
        kept_cubes.push(widened);
    }

    let max_dev = dev_lits.len();
    let mut cur_dev_bound: usize = 0;
    let mut bound_lit_cache: Vec<Option<Literal>> = vec![None; max_dev + 1];
    let mut scratch_generalize = SeasonState::new(idx);
    let mut scratch_adapt = SeasonState::new(idx);
    let mut fallback_to_marco = false;

    if post_non_team_open.len() > 32 {
        // Top-down depth-first cube explorer (`scenarios.ts:Explorer`, D65/D70/D76) for mid-season weeks
        // (`> 2` full weeks remaining), where scenarios depend on 1-5 games and leaving the remaining
        // 11-15 games open (`MASK_ANY`) avoids enumerating or widening `3^16` bottom-up point cubes!
        enum NarrowState {
            Inside,
            Meet(usize),
            Clear,
        }
        let learn_region = |regions: &mut Vec<Cube>, reg: Cube| {
            if regions.iter().any(|m| covers(m, &reg)) {
                return;
            }
            regions.retain(|m| !covers(&reg, m));
            regions.push(reg);
        };
        let narrow_by_regions = |cube: &mut Cube, regions: &[Cube]| -> NarrowState {
            loop {
                let mut best_idx: Option<usize> = None;
                let mut best_open = usize::MAX;
                let mut narrowed = false;
                for (r_idx, m) in regions.iter().enumerate() {
                    if !(0..w).all(|v| (m[v] & cube[v]) != 0) {
                        continue;
                    }
                    let mut open_cnt = 0usize;
                    let mut last_v = 0usize;
                    for v in 0..w {
                        if (cube[v] & !m[v]) != 0 {
                            open_cnt += 1;
                            last_v = v;
                        }
                    }
                    if open_cnt == 0 {
                        return NarrowState::Inside;
                    }
                    let outside = cube[last_v] & !m[last_v];
                    if open_cnt == 1 && allowed_count(outside) == 1 {
                        cube[last_v] = outside;
                        narrowed = true;
                        break;
                    }
                    if open_cnt < best_open {
                        best_open = open_cnt;
                        best_idx = Some(r_idx);
                    }
                }
                if !narrowed {
                    return match best_idx {
                        Some(i) => NarrowState::Meet(i),
                        None => NarrowState::Clear,
                    };
                }
            }
        };

        let conf = idx.conf_of[team];
        let own_div = idx.div_of[team];
        let is_rival_club = |c: usize| -> bool {
            c != team
                && idx.conf_of[c] == conf
                && (target != ClinchTarget::Division || idx.div_of[c] == own_div)
        };
        let split_order = |wg: usize| -> [u8; 3] {
            let h = idx.home[wg];
            let a = idx.away[wg];
            let good = outcome == ScenarioOutcome::Clinch;
            if h == team || a == team {
                let first = if (h == team) == good {
                    MASK_HOME
                } else {
                    MASK_AWAY
                };
                let last = (MASK_HOME | MASK_AWAY) ^ first;
                return [first, MASK_TIE, last];
            }
            let rh = is_rival_club(h) && !is_rival_club(a);
            let ra = is_rival_club(a) && !is_rival_club(h);
            if rh || ra {
                let rival_loses = if rh { MASK_AWAY } else { MASK_HOME };
                let rival_wins = (MASK_HOME | MASK_AWAY) ^ rival_loses;
                if good {
                    [rival_loses, MASK_TIE, rival_wins]
                } else {
                    [rival_wins, MASK_TIE, rival_loses]
                }
            } else {
                [MASK_HOME, MASK_AWAY, MASK_TIE]
            }
        };

        let mut dyn_state = SeasonState::new(idx);
        let pick_split_var = |cube: &[u8],
                              region_filter: Option<&[u8]>,
                              ds: &mut SeasonState|
         -> Option<usize> {
            ds.copy_from(baseline);
            for &g in &idx.team_games[team] {
                if ds.result[g] == Outcome::Unplayed && !in_week[g] {
                    let out = if (idx.home[g] == team) == want_make {
                        Outcome::HomeWin
                    } else {
                        Outcome::AwayWin
                    };
                    ds.apply(idx, g, out, None);
                }
            }
            for (u, &m) in cube.iter().enumerate() {
                if allowed_count(m) == 1 && ds.result[week_games[u]] == Outcome::Unplayed {
                    let out = if m == MASK_HOME {
                        Outcome::HomeWin
                    } else if m == MASK_AWAY {
                        Outcome::AwayWin
                    } else {
                        Outcome::Tie
                    };
                    ds.apply(idx, week_games[u], out, None);
                }
            }
            let mut left = [0i64; MAX_TEAMS];
            for g in 0..idx.game_ids.len() {
                if ds.result[g] == Outcome::Unplayed {
                    left[idx.home[g]] += 1;
                    left[idx.away[g]] += 1;
                }
            }
            let t_lo = ds.pct_num(team);
            let t_hi = t_lo + 2 * left[team];
            let t_g = i64::from(idx.scheduled_games_count[team]).max(1);
            let can_lvl = |c: usize| -> bool {
                if !is_rival_club(c) {
                    return false;
                }
                let lo = ds.pct_num(c);
                let g_c = i64::from(idx.scheduled_games_count[c]);
                (lo + 2 * left[c]) * t_g >= t_lo * g_c && lo * t_g <= t_hi * g_c
            };
            let mut best_v: Option<usize> = None;
            let mut best_sc = i32::MIN;
            for v in 0..w {
                if allowed_count(cube[v]) <= 1 {
                    continue;
                }
                if let Some(rf) = region_filter
                    && (cube[v] & !rf[v]) == 0
                {
                    continue;
                }
                let wg = week_games[v];
                let h = idx.home[wg];
                let a = idx.away[wg];
                let rh = if can_lvl(h) {
                    20 + ds.pct_num(h) as i32
                } else {
                    0
                };
                let ra = if can_lvl(a) {
                    20 + ds.pct_num(a) as i32
                } else {
                    0
                };
                let rival_sc = if target == ClinchTarget::TopSeed && want_make {
                    rh.max(ra) * 8 + rh.min(ra)
                } else {
                    rh + ra
                };
                let sc = (if h == team || a == team { 10_000 } else { 0 })
                    + rival_sc
                    + (if idx.conf_of[h] == conf || idx.conf_of[a] == conf {
                        1
                    } else {
                        0
                    });
                if sc > best_sc {
                    best_sc = sc;
                    best_v = Some(v);
                }
            }
            best_v
        };

        let push_split_children = |stack: &mut Vec<Cube>,
                                   cube: &[u8],
                                   v: usize,
                                   reg_mask_opt: Option<u8>| {
            let ord = split_order(week_games[v]);
            let mut seq: Vec<u8> = Vec::with_capacity(3);
            if let Some(rm) = reg_mask_opt {
                for &b in &ord {
                    if (cube[v] & b) != 0 && (rm & b) == 0 {
                        seq.push(b);
                    }
                }
                for &b in &ord {
                    if (cube[v] & b) != 0 && (rm & b) != 0 {
                        seq.push(b);
                    }
                }
            } else {
                for &b in &ord {
                    if (cube[v] & b) != 0 {
                        seq.push(b);
                    }
                }
            }
            for &b in seq.iter().rev() {
                let mut child = cube.to_vec();
                child[v] = b;
                stack.push(child);
            }
        };

        let mut stack: Vec<Cube> = vec![vec![MASK_ANY; w]];
        let mut deferred_leaves: Vec<(Cube, Duration)> = Vec::new();
        let mut later_scratch = SeasonState::new(idx);

        let build_later_from = |ls: &mut SeasonState, w_res: &[Outcome]| {
            ls.copy_from(baseline);
            for g in 0..idx.game_ids.len() {
                if ls.result[g] == Outcome::Unplayed && !in_week[g] {
                    ls.apply(idx, g, w_res[g], None);
                }
            }
        };

        let widen_ruled_out = |cube: &[u8], later_st: &SeasonState, dl_opt: Option<Instant>| -> Cube {
            let mut wide = cube.to_vec();
            let mut ord: Vec<usize> = (0..w).filter(|&v| wide[v] != MASK_ANY).collect();
            ord.sort_by(|&a, &b| weights[a].cmp(&weights[b]).then_with(|| b.cmp(&a)));
            let cap_end = Instant::now() + Duration::from_millis(60);
            let end_dl = Some(dl_opt.map_or(cap_end, |d| d.min(cap_end)));
            for v in ord {
                if end_dl.is_some_and(|d| Instant::now() >= d) {
                    break;
                }
                let prev = wide[v];
                wide[v] = MASK_ANY;
                let step_dl = Some(
                    (Instant::now() + Duration::from_millis(12)).min(end_dl.unwrap()),
                );
                if !later_state_holds_for_region(
                    idx,
                    later_st,
                    rules,
                    team,
                    target,
                    want_make,
                    week_games,
                    &wide,
                    8_192,
                    step_dl,
                ) {
                    wide[v] = prev;
                }
            }
            wide
        };

        'topdown: loop {
            let (mut cube, leaf_budget_opt): (Cube, Option<Duration>) =
                if let Some(c) = stack.pop() {
                    (c, None)
                } else if !deferred_leaves.is_empty() {
                    let min_idx = deferred_leaves
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, (_, ms))| *ms)
                        .map(|(i, _)| i)
                        .unwrap();
                    let (c, prev_dur) = deferred_leaves.swap_remove(min_idx);
                    let next_dur = prev_dur.saturating_mul(2);
                    if let Some(dl) = list_deadline
                        && dl.saturating_duration_since(Instant::now()) < prev_dur
                    {
                        complete = false;
                        break 'topdown;
                    }
                    (c, Some(next_dur))
                } else {
                    break 'topdown;
                };

            if let Some(dl) = list_deadline
                && Instant::now() >= dl
            {
                complete = false;
                break 'topdown;
            }
            if stack.len() > 50_000 {
                complete = false;
                break 'topdown;
            }
            cubes_examined += 1;

            'examine: loop {
                if kept_cubes.iter().any(|kc| covers(kc, &cube))
                    || kept_sov_ways.iter().any(|sw| sov_way_covers_cube(sw, &cube))
                {
                    break 'examine;
                }
                let narrow_st = narrow_by_regions(&mut cube, &learned_regions);
                if matches!(narrow_st, NarrowState::Inside) {
                    break 'examine;
                }
                if kept_cubes.iter().any(|kc| covers(kc, &cube))
                    || kept_sov_ways.iter().any(|sw| sov_way_covers_cube(sw, &cube))
                {
                    break 'examine;
                }

                let mut probe_pt_opt: Option<Cube> = None;
                if leaf_budget_opt.is_none() {
                    if map_exhausted {
                        break 'examine;
                    }
                    let mut cube_assumps: Vec<Predicate> = Vec::with_capacity(w);
                    for (v, &mask) in cube.iter().enumerate() {
                        if mask != MASK_ANY {
                            cube_assumps.push(mask_to_predicate(m_vars[v], mask));
                        }
                    }
                    let mut map_brancher = map_solver.default_brancher();
                    match map_solver.satisfy_under_assumptions(
                        &mut map_brancher,
                        &mut Indefinite,
                        &mut map_resolver,
                        &cube_assumps,
                    ) {
                        SatisfactionResultUnderAssumptions::Satisfiable(sat) => {
                            let sol = sat.solution();
                            probe_pt_opt = Some(
                                m_vars
                                    .iter()
                                    .map(|&mv| pts_to_mask(sol.get_integer_value(mv)))
                                    .collect(),
                            );
                        }
                        SatisfactionResultUnderAssumptions::UnsatisfiableUnderAssumptions(_) => {
                            break 'examine;
                        }
                        SatisfactionResultUnderAssumptions::Unsatisfiable(_) => {
                            map_exhausted = true;
                            break 'examine;
                        }
                        SatisfactionResultUnderAssumptions::Unknown(_) => {}
                    }
                }

                if let Some(oor_reg) = try_widen_out_of_reach_point(
                    idx,
                    baseline,
                    rules,
                    team,
                    target,
                    want_make,
                    week_games,
                    &weights,
                    &cube,
                    list_deadline,
                ) {
                    block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &oor_reg);
                    learn_region(&mut learned_regions, oor_reg);
                    break 'examine;
                }

                if let NarrowState::Meet(r_idx) = narrow_st {
                    let reg_ref = &learned_regions[r_idx];
                    if let Some(sv) = pick_split_var(&cube, Some(reg_ref), &mut dyn_state) {
                        let rm = reg_ref[sv];
                        push_split_children(&mut stack, &cube, sv, Some(rm));
                    }
                    break 'examine;
                }

                // `ruledOut` + `widenRuledOut` (`scenarios.ts:385-389`):
                // Check if any of the 4 most recent saved witnesses' later games already beat EVERY
                // combination of `cube`'s open Week-W games! If so, widen & drop the whole subtree in < 5ms!
                let mut ruled_out_hit = false;
                for sw_idx in (0..saved_witnesses.len()).rev().take(4) {
                    build_later_from(&mut later_scratch, &saved_witnesses[sw_idx].results);
                    let ro_cap = Instant::now() + Duration::from_millis(25);
                    let ro_dl = Some(list_deadline.map_or(ro_cap, |d| d.min(ro_cap)));
                    if later_state_holds_for_region(
                        idx,
                        &later_scratch,
                        rules,
                        team,
                        target,
                        want_make,
                        week_games,
                        &cube,
                        8_192,
                        ro_dl,
                    ) {
                        if sw_idx + 1 < saved_witnesses.len() {
                            let hit_sw = saved_witnesses.remove(sw_idx);
                            saved_witnesses.push(hit_sw);
                        }
                        let wide_reg = widen_ruled_out(&cube, &later_scratch, list_deadline);
                        block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &wide_reg);
                        learn_region(&mut learned_regions, wide_reg);
                        ruled_out_hit = true;
                        break;
                    }
                }
                if ruled_out_hit {
                    break 'examine;
                }

                let open_in_cube = cube.iter().filter(|&&m| allowed_count(m) > 1).count();
                let inside_known_sat = seen_sat_points.iter().any(|pt| covers(&cube, pt));

                let mut found_witness: Option<Vec<Outcome>> = None;
                if !inside_known_sat {
                    // `transfer` (`scenarios.ts:824-835`): fix post-week games to saved witness and search ONLY `week_games`!
                    for sw_idx in (0..saved_witnesses.len()).rev().take(4) {
                        build_later_from(&mut later_scratch, &saved_witnesses[sw_idx].results);
                        let tr_cap = Instant::now() + Duration::from_millis(20);
                        let tr_dl = Some(list_deadline.map_or(tr_cap, |d| d.min(tr_cap)));
                        if let Some((true, Some(w_res))) = exact_combinatorial_search_with_ties(
                            idx,
                            &later_scratch,
                            rules,
                            team,
                            target,
                            want_make,
                            false,
                            false,
                            week_games,
                            &cube,
                            4_096,
                            tr_dl,
                        ) {
                            found_witness = Some(w_res);
                            break;
                        }
                    }
                    if found_witness.is_none() {
                        if open_in_cube == 0 {
                            found_witness = try_adapt_saved_witnesses(
                                idx,
                                baseline,
                                rules,
                                team,
                                target,
                                want_make,
                                week_games,
                                &post_non_team_open,
                                &cube,
                                &saved_witnesses,
                                4,
                                8,
                                &mut scratch_adapt,
                            );
                        } else if let Some(ref probe_pt) = probe_pt_opt {
                            found_witness = try_adapt_saved_witnesses(
                                idx,
                                baseline,
                                rules,
                                team,
                                target,
                                want_make,
                                week_games,
                                &post_non_team_open,
                                probe_pt,
                                &saved_witnesses,
                                6,
                                12,
                                &mut scratch_adapt,
                            );
                        }
                    }
                }

                if !inside_known_sat && found_witness.is_none() {
                    let rem_all =
                        list_deadline.map(|dl| dl.saturating_duration_since(Instant::now()));
                    let leaf_cap = leaf_budget_opt.unwrap_or(Duration::from_millis(8_000));
                    let is_retry_pass = question_limit.is_none_or(|d| d > Duration::from_millis(2_000));
                    let cube_cap = if open_in_cube >= 3
                        && want_make
                        && target == ClinchTarget::TopSeed
                        && cegar.ever_used_sov_mip
                    {
                        Some(rem_all.map_or(Duration::from_millis(240), |r| {
                            r.min(Duration::from_millis(240))
                        }))
                    } else if open_in_cube >= 2 && want_make {
                        let base_cap_ms = if is_retry_pass { 3_600 } else { 1_200 };
                        Some(rem_all.map_or(Duration::from_millis(base_cap_ms), |r| {
                            r.min(Duration::from_millis(base_cap_ms))
                        }))
                    } else if open_in_cube >= 2 {
                        Some(rem_all.map_or(Duration::from_millis(650), |r| {
                            r.min(Duration::from_millis(650))
                        }))
                    } else if open_in_cube >= 1 && want_make {
                        Some(rem_all.map_or(Duration::from_millis(1_500), |r| {
                            r.min(Duration::from_millis(1_500))
                        }))
                    } else if open_in_cube >= 1 {
                        Some(rem_all.map_or(Duration::from_millis(1_800), |r| {
                            r.min(Duration::from_millis(1_800))
                        }))
                    } else {
                        Some(rem_all.map_or(leaf_cap, |r| r.min(leaf_cap)))
                    };
                    let ans = cegar.solve_cube(&cube, cube_cap);
                    match ans {
                        CegarAnswer::Unsat { core_cube, .. } => {
                            let mut start_core = cube.clone();
                            for u in 0..w {
                                if core_cube[u] == MASK_ANY {
                                    start_core[u] = MASK_ANY;
                                }
                            }
                            record_known_unsat(&mut known_unsat_cubes, &start_core);
                            let prev_saved = saved_witnesses.len();
                            let prime = minimize_unsat_cube(
                                &start_core,
                                &direct_contenders,
                                &weights,
                                &post_non_team_open,
                                &kept_cubes,
                                &mut known_unsat_cubes,
                                &mut cegar,
                                &mut seen_sat_points,
                                &mut learned_regions,
                                &mut saved_witnesses,
                                &mut map_solver,
                                &m_vars,
                                &mut map_exhausted,
                                idx,
                                baseline,
                                rules,
                                team,
                                target,
                                want_make,
                                week_games,
                                false,
                                list_deadline,
                            );
                            if saved_witnesses.len() > prev_saved {
                                for sw in saved_witnesses[prev_saved..].iter().take(2) {
                                    let w_pt: Cube = week_games
                                        .iter()
                                        .map(|&g| match sw.results[g] {
                                            Outcome::HomeWin => MASK_HOME,
                                            Outcome::AwayWin => MASK_AWAY,
                                            Outcome::Tie => MASK_TIE,
                                            Outcome::Unplayed => MASK_HOME,
                                        })
                                        .collect();
                                    let reg = generalize_witness_region(
                                        idx,
                                        baseline,
                                        rules,
                                        team,
                                        target,
                                        want_make,
                                        week_games,
                                        &weights,
                                        &w_pt,
                                        &sw.results,
                                        None,
                                        243,
                                        &mut scratch_generalize,
                                    );
                                    block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &reg);
                                    learn_region(&mut learned_regions, reg);
                                }
                            }
                            record_known_unsat(&mut known_unsat_cubes, &prime);
                            block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &prime);
                            kept_cubes.push(prime);
                            break 'examine;
                        }
                        CegarAnswer::Sat {
                            witness_results, ..
                        } => {
                            found_witness = Some(witness_results);
                        }
                        CegarAnswer::Unknown => {
                            if let Some(unv_w) = cegar.last_unverified_witness.take() {
                                saved_witnesses.retain(|sw| {
                                    (0..idx.game_ids.len()).any(|g| {
                                        baseline.result[g] == Outcome::Unplayed
                                            && !in_week[g]
                                            && sw.results[g] != unv_w[g]
                                    })
                                });
                                record_saved_witness(&mut saved_witnesses, idx, baseline, &unv_w);
                                build_later_from(&mut later_scratch, &unv_w);
                                let ro_cap = Instant::now() + Duration::from_millis(25);
                                let ro_dl = Some(list_deadline.map_or(ro_cap, |d| d.min(ro_cap)));
                                if later_state_holds_for_region(
                                    idx,
                                    &later_scratch,
                                    rules,
                                    team,
                                    target,
                                    want_make,
                                    week_games,
                                    &cube,
                                    8_192,
                                    ro_dl,
                                ) {
                                    let wide_reg =
                                        widen_ruled_out(&cube, &later_scratch, list_deadline);
                                    block_cube_in_map(
                                        &mut map_solver,
                                        &m_vars,
                                        &mut map_exhausted,
                                        &wide_reg,
                                    );
                                    learn_region(&mut learned_regions, wide_reg);
                                    break 'examine;
                                }
                            }

                            let mut handled_by_probe = false;
                            if open_in_cube > 0
                                && (saved_witnesses.len() < 3 || open_in_cube <= 2)
                                && let Some(probe_pt) = probe_pt_opt
                            {
                                if let Some(adapted_pt) = try_adapt_saved_witnesses(
                                    idx,
                                    baseline,
                                    rules,
                                    team,
                                    target,
                                    want_make,
                                    week_games,
                                    &post_non_team_open,
                                    &probe_pt,
                                    &saved_witnesses,
                                    4,
                                    8,
                                    &mut scratch_adapt,
                                ) {
                                    found_witness = Some(adapted_pt);
                                    handled_by_probe = true;
                                } else {
                                    let rem_pt = list_deadline
                                        .map(|dl| dl.saturating_duration_since(Instant::now()));
                                    let probe_ms = if want_make { 900 } else { 600 };
                                    let pt_cap = Some(rem_pt.map_or(Duration::from_millis(probe_ms), |r| {
                                        r.min(Duration::from_millis(probe_ms))
                                    }));
                                    match cegar.solve_cube(&probe_pt, pt_cap) {
                                        CegarAnswer::Sat {
                                            witness_results, ..
                                        } => {
                                            found_witness = Some(witness_results);
                                            handled_by_probe = true;
                                        }
                                        CegarAnswer::Unsat {
                                            core_cube: pt_core, ..
                                        } => {
                                            record_known_unsat(&mut known_unsat_cubes, &pt_core);
                                            let prev_saved = saved_witnesses.len();
                                            let prime = minimize_unsat_cube(
                                                &pt_core,
                                                &direct_contenders,
                                                &weights,
                                                &post_non_team_open,
                                                &kept_cubes,
                                                &mut known_unsat_cubes,
                                                &mut cegar,
                                                &mut seen_sat_points,
                                                &mut learned_regions,
                                                &mut saved_witnesses,
                                                &mut map_solver,
                                                &m_vars,
                                                &mut map_exhausted,
                                                idx,
                                                baseline,
                                                rules,
                                                team,
                                                target,
                                                want_make,
                                                week_games,
                                                false,
                                                list_deadline,
                                            );
                                            if saved_witnesses.len() > prev_saved {
                                                for sw in saved_witnesses[prev_saved..].iter().take(2)
                                                {
                                                    let w_pt: Cube = week_games
                                                        .iter()
                                                        .map(|&g| match sw.results[g] {
                                                            Outcome::HomeWin => MASK_HOME,
                                                            Outcome::AwayWin => MASK_AWAY,
                                                            Outcome::Tie => MASK_TIE,
                                                            Outcome::Unplayed => MASK_HOME,
                                                        })
                                                        .collect();
                                                    let reg = generalize_witness_region(
                                                        idx,
                                                        baseline,
                                                        rules,
                                                        team,
                                                        target,
                                                        want_make,
                                                        week_games,
                                                        &weights,
                                                        &w_pt,
                                                        &sw.results,
                                                        None,
                                                        243,
                                                        &mut scratch_generalize,
                                                    );
                                                    block_cube_in_map(
                                                        &mut map_solver,
                                                        &m_vars,
                                                        &mut map_exhausted,
                                                        &reg,
                                                    );
                                                    learn_region(&mut learned_regions, reg);
                                                }
                                            }
                                            record_known_unsat(&mut known_unsat_cubes, &prime);
                                            block_cube_in_map(
                                                &mut map_solver,
                                                &m_vars,
                                                &mut map_exhausted,
                                                &prime,
                                            );
                                            let covered_all = covers(&prime, &cube);
                                            if !covered_all
                                                && let Some(sv) =
                                                    pick_split_var(&cube, Some(&prime), &mut dyn_state)
                                            {
                                                push_split_children(
                                                    &mut stack,
                                                    &cube,
                                                    sv,
                                                    Some(prime[sv]),
                                                );
                                            }
                                            kept_cubes.push(prime);
                                            break 'examine;
                                        }
                                        CegarAnswer::Unknown => {}
                                    }
                                }
                            }

                            if !handled_by_probe {
                                if open_in_cube > 0
                                    && let Some(sv) = pick_split_var(&cube, None, &mut dyn_state)
                                {
                                    push_split_children(&mut stack, &cube, sv, None);
                                } else if open_in_cube == 0
                                    && rem_all.is_none_or(|r| r > leaf_cap.saturating_mul(2))
                                {
                                    deferred_leaves.push((cube, leaf_cap));
                                } else {
                                    complete = false;
                                }
                                break 'examine;
                            }
                        }
                    }
                }

                if let Some(witness_results) = found_witness {
                    let w_pt: Cube = week_games
                        .iter()
                        .map(|&g| match witness_results[g] {
                            Outcome::HomeWin => MASK_HOME,
                            Outcome::AwayWin => MASK_AWAY,
                            Outcome::Tie => MASK_TIE,
                            Outcome::Unplayed => MASK_HOME,
                        })
                        .collect();
                    record_sat_point(&mut seen_sat_points, &w_pt);
                    record_saved_witness(&mut saved_witnesses, idx, baseline, &witness_results);
                    let mut relaxed_w = witness_results.clone();
                    relax_post_week_witness(
                        idx,
                        baseline,
                        rules,
                        team,
                        target,
                        want_make,
                        &post_non_team_open,
                        &mut relaxed_w,
                        &mut scratch_adapt,
                    );
                    record_saved_witness(&mut saved_witnesses, idx, baseline, &relaxed_w);
                    let alive_region = generalize_witness_region(
                        idx,
                        baseline,
                        rules,
                        team,
                        target,
                        want_make,
                        week_games,
                        &weights,
                        &w_pt,
                        &witness_results,
                        Some(&relaxed_w),
                        2_187,
                        &mut scratch_generalize,
                    );
                    let is_new_region =
                        !learned_regions.iter().any(|m| covers(m, &alive_region));
                    block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &alive_region);
                    learn_region(&mut learned_regions, alive_region);
                    if open_in_cube > 0 && is_new_region {
                        continue 'examine;
                    }
                    if open_in_cube > 0 {
                        build_later_from(&mut later_scratch, &relaxed_w);
                        let ro_cap = Instant::now() + Duration::from_millis(25);
                        let ro_dl = Some(list_deadline.map_or(ro_cap, |d| d.min(ro_cap)));
                        if later_state_holds_for_region(
                            idx,
                            &later_scratch,
                            rules,
                            team,
                            target,
                            want_make,
                            week_games,
                            &cube,
                            8_192,
                            ro_dl,
                        ) {
                            let wide_reg = widen_ruled_out(&cube, &later_scratch, list_deadline);
                            block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &wide_reg);
                            learn_region(&mut learned_regions, wide_reg);
                            break 'examine;
                        }
                    }
                }

                if open_in_cube > 0
                    && let Some(sv) = pick_split_var(&cube, None, &mut dyn_state)
                {
                    push_split_children(&mut stack, &cube, sv, None);
                }
                break 'examine;
            }
            let is_fast_pass = question_limit.is_some_and(|d| d <= Duration::from_millis(1_500));
            if !is_fast_pass
                && target == ClinchTarget::TopSeed
                && want_make
                && (cegar.has_mccormick_highs() || cegar.ever_used_sov_mip)
                && kept_cubes.len() < 4
                && (!stack.is_empty() || !deferred_leaves.is_empty())
                && started.elapsed() >= Duration::from_millis(3_500)
            {
                fallback_to_marco = true;
                break 'topdown;
            }
        }
    }
    if post_non_team_open.len() <= 32 || fallback_to_marco {
        cegar.in_marco = true;
    }
    if fallback_to_marco && !kept_cubes.is_empty() {
        let prev_kept = std::mem::take(&mut kept_cubes);
        for kc in prev_kept {
            if kept_cubes.iter().any(|p| covers(p, &kc)) {
                continue;
            }
            if map_exhausted {
                kept_cubes.push(kc);
                continue;
            }
            cegar.last_unsat_by_solver = true;
            cegar.last_unsat_used_sov = cegar.ever_used_sov_mip;
            let prime = minimize_unsat_cube(
                &kc,
                &direct_contenders,
                &weights,
                &post_non_team_open,
                &kept_cubes,
                &mut known_unsat_cubes,
                &mut cegar,
                &mut seen_sat_points,
                &mut learned_regions,
                &mut saved_witnesses,
                &mut map_solver,
                &m_vars,
                &mut map_exhausted,
                idx,
                baseline,
                rules,
                team,
                target,
                want_make,
                week_games,
                true,
                list_deadline,
            );
            block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &prime);
            record_known_unsat(&mut known_unsat_cubes, &prime);
            kept_cubes.push(prime);
        }
    }
    if post_non_team_open.len() <= 32 || fallback_to_marco {
    'marco: loop {
        if map_exhausted {
            break 'marco;
        }
        if let Some(dl) = list_deadline
            && Instant::now() >= dl
        {
            complete = false;
            break 'marco;
        }

        let point_pts: Option<Vec<i32>> = loop {
            if map_exhausted {
                break None;
            }
            if cur_dev_bound < max_dev && bound_lit_cache[cur_dev_bound].is_none() {
                let b_lit = map_solver.new_literal();
                let tag = map_solver.new_constraint_tag();
                let views: Vec<_> = dev_lits
                    .iter()
                    .map(|l| l.get_integer_variable().scaled(1))
                    .collect();
                less_than_or_equals(views, cur_dev_bound as i32, tag)
                    .implied_by(&mut map_solver, b_lit);
                if map_solver.is_inconsistent() {
                    map_exhausted = true;
                    break None;
                }
                bound_lit_cache[cur_dev_bound] = Some(b_lit);
            }

            let mut map_brancher = map_solver.default_brancher();
            if cur_dev_bound < max_dev {
                let b_pred = bound_lit_cache[cur_dev_bound].unwrap().get_true_predicate();
                match map_solver.satisfy_under_assumptions(
                    &mut map_brancher,
                    &mut Indefinite,
                    &mut map_resolver,
                    &[b_pred],
                ) {
                    SatisfactionResultUnderAssumptions::Satisfiable(sat) => {
                        let sol = sat.solution();
                        let pts: Vec<i32> =
                            m_vars.iter().map(|&mv| sol.get_integer_value(mv)).collect();
                        break Some(pts);
                    }
                    SatisfactionResultUnderAssumptions::UnsatisfiableUnderAssumptions(_) => {
                        cur_dev_bound += 1;
                    }
                    SatisfactionResultUnderAssumptions::Unsatisfiable(_) => {
                        map_exhausted = true;
                        break None;
                    }
                    SatisfactionResultUnderAssumptions::Unknown(_) => {
                        complete = false;
                        break None;
                    }
                }
            } else {
                match map_solver.satisfy(&mut map_brancher, &mut Indefinite, &mut map_resolver) {
                    SatisfactionResult::Satisfiable(sat) => {
                        let sol = sat.solution();
                        let pts: Vec<i32> =
                            m_vars.iter().map(|&mv| sol.get_integer_value(mv)).collect();
                        break Some(pts);
                    }
                    SatisfactionResult::Unsatisfiable(_, _, _) => {
                        map_exhausted = true;
                        break None;
                    }
                    SatisfactionResult::Unknown(_, _, _) => {
                        complete = false;
                        break None;
                    }
                }
            }
        };

        let Some(pts) = point_pts else {
            break 'marco;
        };

        cubes_examined += 1;
        let point_cube: Cube = pts.iter().map(|&p| pts_to_mask(p)).collect();

        // Fast multi-witness points-only out-of-reach region (`scenarios.ts:widenOutOfReach`):
        // proves in microseconds that EVERY Week-W outcome in `oor_region` admits SOME post-week witness!
        if let Some(oor_region) = try_widen_out_of_reach_point(
            idx,
            baseline,
            rules,
            team,
            target,
            want_make,
            week_games,
            &weights,
            &point_cube,
            list_deadline,
        ) {
            record_sat_point(&mut seen_sat_points, &point_cube);
            block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &oor_region);
            record_sat_region(&mut learned_regions, oor_region);
            continue 'marco;
        }

        // Fast microsecond pure-Rust post-week witness repair before invoking solver!
        if let Some(adapted_witness) = try_adapt_saved_witnesses(
            idx,
            baseline,
            rules,
            team,
            target,
            want_make,
            week_games,
            &post_non_team_open,
            &point_cube,
            &saved_witnesses,
            6,
            12,
            &mut scratch_adapt,
        ) {
            record_sat_point(&mut seen_sat_points, &point_cube);
            let alive_region = generalize_witness_region(
                idx,
                baseline,
                rules,
                team,
                target,
                want_make,
                week_games,
                &weights,
                &point_cube,
                &adapted_witness,
                None,
                2_187,
                &mut scratch_generalize,
            );
            block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &alive_region);
            record_sat_region(&mut learned_regions, alive_region);
            continue 'marco;
        }

        let rem_timeout = list_deadline.map(|dl| dl.saturating_duration_since(Instant::now()));

        let point_ans = cegar.solve_cube(&point_cube, rem_timeout);
        match point_ans {
            CegarAnswer::Unknown => {
                complete = false;
                break 'marco;
            }
            CegarAnswer::Unsat {
                mut core_cube,
                cegar_cuts: _,
            } => {
                record_known_unsat(&mut known_unsat_cubes, &core_cube);
                // Check if this UNSAT cube is a genuine multi-game SOV *k-of-n* threshold
                // (also batch-strips `pure_sov_pool` games in one shot when `c_d` remains UNSAT!).
                let sov_opt = if cegar.last_unsat_used_sov {
                    try_extract_sov_at_least(
                        &mut core_cube,
                        &point_cube,
                        &pure_sov_pool,
                        &direct_contenders,
                        &weights,
                        &post_non_team_open,
                        &mut known_unsat_cubes,
                        &mut cegar,
                        &mut seen_sat_points,
                        &mut saved_witnesses,
                        &mut map_solver,
                        &m_vars,
                        &mut map_exhausted,
                        idx,
                        baseline,
                        rules,
                        team,
                        target,
                        outcome,
                        want_make,
                        week_games,
                        list_deadline,
                    )
                } else {
                    None
                };
                if let Some(sov_way) = sov_opt {
                    block_sov_threshold_in_map(
                        &mut map_solver,
                        &m_vars,
                        &mut map_exhausted,
                        &sov_way,
                    );
                    kept_sov_ways.push(sov_way);
                } else {
                    record_known_unsat(&mut known_unsat_cubes, &core_cube);
                    let prime = minimize_unsat_cube(
                        &core_cube,
                        &direct_contenders,
                        &weights,
                        &post_non_team_open,
                        &kept_cubes,
                        &mut known_unsat_cubes,
                        &mut cegar,
                        &mut seen_sat_points,
                        &mut learned_regions,
                        &mut saved_witnesses,
                        &mut map_solver,
                        &m_vars,
                        &mut map_exhausted,
                        idx,
                        baseline,
                        rules,
                        team,
                        target,
                        want_make,
                        week_games,
                        true,
                        list_deadline,
                    );
                    block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &prime);
                    record_known_unsat(&mut known_unsat_cubes, &prime);
                    kept_cubes.push(prime);
                }
            }
            CegarAnswer::Sat {
                witness_results,
                cegar_cuts: _,
            } => {
                // Keep raw witness for `generalize_witness_region` (retains interior two-sided NFC slack!),
                // and save both raw and relaxed witnesses into `saved_witnesses`!
                record_sat_point(&mut seen_sat_points, &point_cube);
                record_saved_witness(&mut saved_witnesses, idx, baseline, &witness_results);
                let mut relaxed_w = witness_results.clone();
                relax_post_week_witness(
                    idx,
                    baseline,
                    rules,
                    team,
                    target,
                    want_make,
                    &post_non_team_open,
                    &mut relaxed_w,
                    &mut scratch_adapt,
                );
                record_saved_witness(&mut saved_witnesses, idx, baseline, &relaxed_w);
                let alive_region = generalize_witness_region(
                    idx,
                    baseline,
                    rules,
                    team,
                    target,
                    want_make,
                    week_games,
                    &weights,
                    &point_cube,
                    &witness_results,
                    Some(&relaxed_w),
                    2_187,
                    &mut scratch_generalize,
                );
                block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &alive_region);
                record_sat_region(&mut learned_regions, alive_region);
            }
        }
    }
    }

    // Merge into prime implicants FIRST, then run `confirm_unsat_cube` (`presolve = on & off`, D73/D83)
    // across ALL solver-backed ways (`cegar.used_highs || !kept_sov_ways.is_empty()`), bounded by `verify_deadline`!
    let verify_deadline = match (
        list_deadline.map(|dl| dl + Duration::from_secs(60)),
        run_deadline,
    ) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    let mut pre_merged_cubes = if kept_cubes.is_empty() {
        Vec::new()
    } else {
        let (primes, pi_ok) = prime_implicants_bounded(&kept_cubes, verify_deadline);
        if !pi_ok {
            complete = false;
        }
        irredundant_bounded(primes, 200_000, verify_deadline)
    };

    let mut dropped_unconfirmed = false;
    if cegar.used_highs || !kept_sov_ways.is_empty() {
        let mut shared_clean_verifier = Vec::new();
        let mut verified_cubes = Vec::with_capacity(pre_merged_cubes.len());
        for c in pre_merged_cubes {
            let already_given = inherited_kept.iter().any(|inh| covers(inh, &c))
                || earlier_carried
                    .iter()
                    .any(|cw| matches!(cw, CarriedWay::Cube(ec) if covers(ec, &c)));
            if already_given {
                verified_cubes.push(c);
                continue;
            }
            if verify_deadline.is_some_and(|dl| Instant::now() >= dl) {
                complete = false;
                dropped_unconfirmed = true;
                continue;
            }
            let conf_rem =
                verify_deadline.map(|dl| dl.saturating_duration_since(Instant::now()));
            let (conf_ans, by_sol) = cegar.confirm_unsat_cube_shared(
                &c,
                None,
                conf_rem,
                &mut shared_clean_verifier,
            );
            if matches!(conf_ans, CegarAnswer::Unsat { .. }) {
                any_kept_by_solver |= by_sol;
                verified_cubes.push(c);
            } else {
                complete = false;
                dropped_unconfirmed = true;
            }
        }
        pre_merged_cubes = verified_cubes;

        let mut verified_sov = Vec::with_capacity(kept_sov_ways.len());
        for sw in kept_sov_ways {
            let already_given = inherited_sov.iter().any(|is_s| {
                covers(&is_s.direct_cube, &sw.direct_cube)
                    && is_s.sov_vars == sw.sov_vars
                    && is_s.min_half_wins <= sw.min_half_wins
            }) || earlier_carried.iter().any(|cw| {
                matches!(
                    cw,
                    CarriedWay::Sov(es)
                        if covers(&es.direct_cube, &sw.direct_cube)
                            && es.sov_vars == sw.sov_vars
                            && es.min_half_wins <= sw.min_half_wins
                )
            });
            if already_given {
                verified_sov.push(sw);
                continue;
            }
            if verify_deadline.is_some_and(|dl| Instant::now() >= dl) {
                complete = false;
                continue;
            }
            let conf_rem =
                verify_deadline.map(|dl| dl.saturating_duration_since(Instant::now()));
            let (conf_ans, by_sol) = cegar.confirm_unsat_cube(
                &sw.direct_cube,
                Some((&sw.sov_vars, i64::from(sw.min_half_wins))),
                conf_rem,
            );
            if matches!(conf_ans, CegarAnswer::Unsat { .. }) {
                any_kept_by_solver |= by_sol;
                verified_sov.push(sw);
            } else {
                complete = false;
            }
        }
        kept_sov_ways = verified_sov;
    }

    let (final_cubes, final_sovs, alternatives, fin_ok) = finalize_alternatives(
        idx,
        baseline,
        week_games,
        team,
        target,
        own_game_pos,
        pre_merged_cubes,
        kept_sov_ways,
        !dropped_unconfirmed,
        verify_deadline,
    );
    if !fin_ok {
        complete = false;
    }

    let used_solver = any_kept_by_solver
        || (inherited_by_solver && (!inherited_kept.is_empty() || !inherited_sov.is_empty()))
        || (earlier_by_solver && !earlier_carried.is_empty());

    ListSolveResult {
        scenario: Scenario {
            team: idx.team_ids[team].clone(),
            target,
            outcome,
            complete,
            cegar_cuts: cegar.total_cuts_added,
            cubes: cubes_examined,
            runtime_ms: started.elapsed().as_millis() as u64,
            earlier_ways: earlier_ways_opt,
            by_solver: used_solver && !alternatives.is_empty(),
            alternatives,
        },
        raw_kept: final_cubes,
        raw_sov: final_sovs,
        used_solver,
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_alternatives(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    week_games: &[usize],
    team: usize,
    target: ClinchTarget,
    own_game_pos: Option<usize>,
    kept_cubes: Vec<Cube>,
    kept_sov_ways: Vec<SovThresholdWay>,
    already_reduced: bool,
    deadline: Option<Instant>,
) -> (
    Vec<Cube>,
    Vec<SovThresholdWay>,
    Vec<Vec<ScenarioCondition>>,
    bool,
) {
    let mut all_ok = true;
    let mut final_cubes = if kept_cubes.is_empty() || already_reduced {
        kept_cubes
    } else {
        let (primes, pi_ok) = prime_implicants_bounded(&kept_cubes, deadline);
        if !pi_ok {
            all_ok = false;
        }
        irredundant_bounded(primes, 200_000, deadline)
    };

    // Deduplicate SOV ways and drop any standard cube covered by an SOV way (or vice versa).
    let mut dedup_sov: Vec<SovThresholdWay> = Vec::new();
    for sw in kept_sov_ways {
        // Covered by a pure direct cube?
        if final_cubes.iter().any(|c| {
            covers(c, &sw.direct_cube) && sw.sov_vars.iter().all(|&(wv, _)| c[wv] == MASK_ANY)
        }) {
            continue;
        }
        // Covered by an already-kept SOV way?
        if dedup_sov.iter().any(|prev| {
            covers(&prev.direct_cube, &sw.direct_cube)
                && prev.sov_vars == sw.sov_vars
                && prev.min_half_wins <= sw.min_half_wins
        }) {
            continue;
        }
        dedup_sov.retain(|prev| {
            !(covers(&sw.direct_cube, &prev.direct_cube)
                && sw.sov_vars == prev.sov_vars
                && sw.min_half_wins <= prev.min_half_wins)
        });
        dedup_sov.push(sw);
    }

    if !dedup_sov.is_empty() {
        final_cubes.retain(|c| ! dedup_sov.iter().any(|sw| sov_way_covers_cube(sw, c)));
    }

    // Sort standard cubes: fewest conditions first, team's own game first
    final_cubes.sort_by(|a, b| {
        games_set(a)
            .cmp(&games_set(b))
            .then_with(|| {
                if let Some(og) = own_game_pos {
                    let a_has = if a[og] == MASK_ANY { 1 } else { 0 };
                    let b_has = if b[og] == MASK_ANY { 1 } else { 0 };
                    a_has.cmp(&b_has)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| a.cmp(b))
    });

    // Render both standard cubes and SOV threshold ways, sorted by total condition count
    let mut rendered_items: Vec<(usize, usize, Vec<ScenarioCondition>)> =
        Vec::with_capacity(final_cubes.len() + dedup_sov.len());

    for (ord, c) in final_cubes.iter().enumerate() {
        let conds =
            render_cube_conditions(idx, baseline, week_games, c, team, target, own_game_pos);
        rendered_items.push((conds.len(), ord, conds));
    }

    let base_ord = final_cubes.len();
    for (ord, sw) in dedup_sov.iter().enumerate() {
        let conds = render_sov_way_conditions(
            idx,
            baseline,
            week_games,
            sw,
            team,
            target,
            own_game_pos,
        );
        // Place SOV ways after equal-length standard ways (or by total condition items = direct + 1)
        rendered_items.push((conds.len(), base_ord + ord, conds));
    }

    rendered_items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let alternatives = rendered_items.into_iter().map(|(_, _, c)| c).collect();

    (final_cubes, dedup_sov, alternatives, all_ok)
}

fn sov_way_covers_cube(sw: &SovThresholdWay, c: &[u8]) -> bool {
    let mut in_sov = vec![false; c.len()];
    for &(wv, _) in &sw.sov_vars {
        in_sov[wv] = true;
    }
    for v in 0..c.len() {
        if !in_sov[v] && (c[v] & !sw.direct_cube[v]) != 0 {
            return false;
        }
    }
    let mut min_sum = 0u32;
    for &(wv, fav_h) in &sw.sov_vars {
        let m = c[wv];
        let loss_bit = if fav_h { MASK_AWAY } else { MASK_HOME };
        let win_bit = if fav_h { MASK_HOME } else { MASK_AWAY };
        let min_hw = if (m & loss_bit) != 0 {
            0
        } else if (m & MASK_TIE) != 0 {
            1
        } else if (m & win_bit) != 0 {
            2
        } else {
            0
        };
        min_sum += min_hw;
    }
    min_sum >= sw.min_half_wins
}

#[inline]
fn pts_to_mask(pts: i32) -> u8 {
    match pts {
        2 => MASK_HOME,
        0 => MASK_AWAY,
        1 => MASK_TIE,
        _ => unreachable!(),
    }
}

fn block_cube_in_map(
    map_solver: &mut Solver,
    m_vars: &[DomainId],
    map_exhausted: &mut bool,
    cube: &[u8],
) {
    if *map_exhausted {
        return;
    }
    let mut clause_preds: Vec<Predicate> = Vec::new();
    for (v, &mask) in cube.iter().enumerate() {
        if mask == MASK_ANY {
            continue;
        }
        let pred = mask_to_predicate(m_vars[v], mask);
        clause_preds.push(!pred);
    }
    if clause_preds.is_empty() {
        *map_exhausted = true;
        return;
    }
    let tag = map_solver.new_constraint_tag();
    map_solver.add_clause(clause_preds, tag);
    if map_solver.is_inconsistent() {
        *map_exhausted = true;
    }
}

/// Blocks `!(direct_cube ∧ sum_{g in sov_vars} x_g >= min_half_wins)` in `map_solver`
/// using a single reified linear inequality — pruning all C(n, k) combinations in 1 step!
fn block_sov_threshold_in_map(
    map_solver: &mut Solver,
    m_vars: &[DomainId],
    map_exhausted: &mut bool,
    sw: &SovThresholdWay,
) {
    if *map_exhausted {
        return;
    }
    // sum_{g in K} x_g <= min_half_wins - 1
    // where x_g = m_vars[wv] if fav_h else (2 - m_vars[wv])
    let mut views = Vec::with_capacity(sw.sov_vars.len());
    let mut const_shift = 0i32;
    for &(wv, fav_h) in &sw.sov_vars {
        if fav_h {
            views.push(m_vars[wv].scaled(1));
        } else {
            const_shift += 2;
            views.push(m_vars[wv].scaled(-1));
        }
    }
    let rhs = (sw.min_half_wins as i32) - 1 - const_shift;
    let below_lit = map_solver.new_literal();
    let tag_lin = map_solver.new_constraint_tag();
    less_than_or_equals(views, rhs, tag_lin).implied_by(map_solver, below_lit);
    if map_solver.is_inconsistent() {
        *map_exhausted = true;
        return;
    }

    let mut clause_preds: Vec<Predicate> = Vec::with_capacity(sw.direct_cube.len() + 1);
    for (v, &mask) in sw.direct_cube.iter().enumerate() {
        if mask == MASK_ANY {
            continue;
        }
        clause_preds.push(!mask_to_predicate(m_vars[v], mask));
    }
    clause_preds.push(below_lit.get_true_predicate());
    let tag_cl = map_solver.new_constraint_tag();
    map_solver.add_clause(clause_preds, tag_cl);
    if map_solver.is_inconsistent() {
        *map_exhausted = true;
    }
}

fn record_sat_point(seen: &mut Vec<Cube>, pt: &Cube) {
    if seen.len() >= 256 {
        seen.remove(0);
    }
    seen.push(pt.clone());
}

fn record_sat_region(regions: &mut Vec<Cube>, reg: Cube) {
    if regions.iter().any(|m| covers(m, &reg)) {
        return;
    }
    regions.retain(|m| !covers(&reg, m));
    if regions.len() >= 256 {
        regions.remove(0);
    }
    regions.push(reg);
}

fn record_known_unsat(known: &mut Vec<Cube>, cube: &Cube) {
    if known.iter().any(|uc| covers(uc, cube)) {
        return;
    }
    known.retain(|uc| !covers(cube, uc));
    if known.len() >= 256 {
        known.remove(0);
    }
    known.push(cube.clone());
}

fn is_subsumed_by_unsat(cand: &[u8], unsat_cubes: &[Cube], depth: u8) -> bool {
    if unsat_cubes.iter().any(|uc| covers(uc, cand)) {
        return true;
    }
    if depth >= 2 {
        return false;
    }
    for v in 0..cand.len() {
        let m = cand[v];
        if m == MASK_ANY || allowed_count(m) <= 1 {
            continue;
        }
        let has_partial = unsat_cubes.iter().any(|uc| {
            (uc[v] & m) != 0
                && (m & !uc[v]) != 0
                && (0..cand.len()).all(|u| u == v || (cand[u] & !uc[u]) == 0)
        });
        if !has_partial {
            continue;
        }
        let mut sub = cand.to_vec();
        let mut all_covered = true;
        for bit in [MASK_HOME, MASK_AWAY, MASK_TIE] {
            if (m & bit) == 0 {
                continue;
            }
            sub[v] = bit;
            if !is_subsumed_by_unsat(&sub, unsat_cubes, depth + 1) {
                all_covered = false;
                break;
            }
        }
        if all_covered {
            return true;
        }
    }
    false
}

/// Microsecond pure-Rust post-week witness repair!
/// Adapts previously found season completions to `point_cube` by flipping 1-12 post-week
/// open games via weighted coordinate descent, certifying every hit with `verify_completion`.
#[allow(clippy::too_many_arguments)]
fn try_adapt_saved_witnesses(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    post_non_team_open: &[usize],
    point_cube: &[u8],
    saved_witnesses: &[SavedWitness],
    max_full_trials: usize,
    max_total_trials: usize,
    cand: &mut SeasonState,
) -> Option<Vec<Outcome>> {
    if saved_witnesses.is_empty() || max_total_trials == 0 {
        return None;
    }
    let g_t = i64::from(idx.scheduled_games_count[team]);
    if g_t == 0 {
        return None;
    }
    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];

    let mut in_week = vec![false; idx.game_ids.len()];
    for &wg in week_games {
        in_week[wg] = true;
    }

    let discrepancy = |s: &SeasonState, sw: &SavedWitness| -> i64 {
        let t_now = s.pct_num(team);
        let mut err = 0i64;
        for c in 0..idx.n {
            if c == team {
                continue;
            }
            let now_pts = s.pct_num(c);
            let dp = (now_pts - sw.pts[c]).abs();
            if idx.conf_of[c] != conf
                || (target == ClinchTarget::Division && idx.div_of[c] != own_div)
            {
                // Include NFC / out-of-division point discrepancy (`2 * dp`) so SOV/SOS perturbations
                // (e.g. `CAR at TB` or `SF at NYG`) are repaired back to `sw.pts` in 1 post-week flip!
                err += 2 * dp;
                continue;
            }
            let g_c = i64::from(idx.scheduled_games_count[c]);
            let was_rel = (sw.pts[c] * g_t).cmp(&(sw.pts[team] * g_c));
            let now_cpts = 2 * i64::from(s.cw[c]) + i64::from(s.ct[c]);
            let dc = (now_cpts - sw.cpts[c]).abs();
            if dp == 0 && dc == 0 {
                continue;
            }
            if was_rel == std::cmp::Ordering::Equal {
                err += 120 * dp + 30 * dc;
            } else if (now_pts * g_t).cmp(&(t_now * g_c)) != was_rel {
                err += 90 * dp + 15 * dc;
            } else {
                err += 4 * dp + dc;
            }
        }
        err
    };

    let mut order: Vec<(usize, std::cmp::Reverse<usize>, usize)> = saved_witnesses
        .iter()
        .enumerate()
        .map(|(sw_idx, sw)| {
            let mismatches = week_games
                .iter()
                .enumerate()
                .filter(|&(v, &wg)| {
                    let bit = match sw.results[wg] {
                        Outcome::HomeWin => MASK_HOME,
                        Outcome::AwayWin => MASK_AWAY,
                        Outcome::Tie => MASK_TIE,
                        Outcome::Unplayed => MASK_HOME,
                    };
                    (point_cube[v] & bit) == 0
                })
                .count();
            (mismatches, std::cmp::Reverse(sw_idx), sw_idx)
        })
        .collect();
    order.sort_unstable();

    let mut tried_sigs: Vec<([i64; MAX_TEAMS], [i64; MAX_TEAMS])> =
        Vec::with_capacity(max_total_trials);
    let mut trials = 0usize;

    for (_, _, sw_idx) in order {
        if trials >= max_total_trials {
            break;
        }
        let sw = &saved_witnesses[sw_idx];
        if tried_sigs
            .iter()
            .any(|(p, cp)| *p == sw.pts && *cp == sw.cpts)
        {
            continue;
        }
        tried_sigs.push((sw.pts, sw.cpts));
        let full_trial = trials < max_full_trials;
        trials += 1;

        cand.copy_from(baseline);
        for (v, &wg) in week_games.iter().enumerate() {
            cand.apply(idx, wg, representative_outcome(point_cube[v], sw.results[wg]), None);
        }
        for g in 0..idx.game_ids.len() {
            if cand.result[g] == Outcome::Unplayed && !in_week[g] {
                cand.apply(idx, g, sw.results[g], None);
            }
        }

        if verify_completion(idx, cand, rules, team, target, want_make, false, None) {
            return Some(cand.result.clone());
        }
        if post_non_team_open.is_empty() {
            continue;
        }

        if augment_match_target_pts(
            idx,
            cand,
            post_non_team_open,
            team,
            g_t,
            conf,
            own_div,
            target,
            want_make,
            &sw.pts,
            Some(&sw.cpts),
        ) {
            if verify_completion(idx, cand, rules, team, target, want_make, false, None) {
                return Some(cand.result.clone());
            }
            if full_trial
                && polish_post_week_sov_in_place(
                    idx,
                    cand,
                    post_non_team_open,
                    rules,
                    team,
                    g_t,
                    conf,
                    own_div,
                    target,
                    want_make,
                )
            {
                return Some(cand.result.clone());
            }
        }

        if !full_trial {
            continue;
        }

        let mut cur_err = discrepancy(cand, sw);
        for _step in 0..16 {
            if cur_err == 0 {
                break;
            }
            let mut best_flip: Option<(usize, Outcome, i64)> = None;
            for &g in post_non_team_open {
                let h = idx.home[g];
                let a = idx.away[g];
                let h_pert = cand.pct_num(h) != sw.pts[h]
                    || (idx.conf_of[h] == conf
                        && 2 * i64::from(cand.cw[h]) + i64::from(cand.ct[h]) != sw.cpts[h]);
                let a_pert = cand.pct_num(a) != sw.pts[a]
                    || (idx.conf_of[a] == conf
                        && 2 * i64::from(cand.cw[a]) + i64::from(cand.ct[a]) != sw.cpts[a]);
                if !h_pert && !a_pert {
                    continue;
                }

                let prev_out = cand.result[g];
                cand.unapply(idx, g);
                for try_out in [Outcome::HomeWin, Outcome::AwayWin, Outcome::Tie] {
                    if try_out == prev_out {
                        continue;
                    }
                    cand.apply(idx, g, try_out, None);
                    let new_err = discrepancy(cand, sw);
                    cand.unapply(idx, g);
                    if new_err < cur_err
                        && best_flip.is_none_or(|(_, _, b_err)| new_err < b_err)
                    {
                        best_flip = Some((g, try_out, new_err));
                    }
                }
                cand.apply(idx, g, prev_out, None);
            }

            let Some((best_g, best_out, new_err)) = best_flip else {
                break;
            };
            cand.unapply(idx, best_g);
            cand.apply(idx, best_g, best_out, None);
            cur_err = new_err;

            if verify_completion(idx, cand, rules, team, target, want_make, false, None) {
                return Some(cand.result.clone());
            }
        }

        // When AFC point/conf discrepancies are resolved (e.g. only an NFC SOV game like `SF @ NYG` changed!),
        // polish free post-week SOV games while keeping all `< t_pts` / `== t_pts` / `> t_pts` relations fixed!
        if polish_post_week_sov_in_place(
            idx,
            cand,
            post_non_team_open,
            rules,
            team,
            g_t,
            conf,
            own_div,
            target,
            want_make,
        ) {
            return Some(cand.result.clone());
        }
    }

    None
}

#[allow(clippy::too_many_arguments)]
fn polish_post_week_sov_in_place(
    idx: &SeasonIndex,
    cand: &mut SeasonState,
    post_non_team_open: &[usize],
    rules: &RulesModule,
    team: usize,
    g_t: i64,
    conf: usize,
    own_div: usize,
    target: ClinchTarget,
    want_make: bool,
) -> bool {
    let t_pts = cand.pct_num(team);
    let mut trace_buf = Vec::new();
    let _ = verify_completion(
        idx,
        cand,
        rules,
        team,
        target,
        want_make,
        false,
        Some(&mut trace_buf),
    );
    let mut active_rivals: Vec<usize> = Vec::new();
    for dec in &trace_buf {
        if matches!(
            dec.step,
            DecisionKind::Step(StepId::StrengthOfVictory | StepId::StrengthOfSchedule)
        ) && dec.clubs.contains(team)
        {
            for c in dec.clubs.iter() {
                if c != team && !active_rivals.contains(&c) {
                    active_rivals.push(c);
                }
            }
        }
    }
    if active_rivals.is_empty() {
        for r in idx.conf_teams[conf].iter() {
            if r != team && (target != ClinchTarget::Division || idx.div_of[r] == own_div) {
                let g_r = i64::from(idx.scheduled_games_count[r]);
                if cand.pct_num(r) * g_t == t_pts * g_r {
                    active_rivals.push(r);
                }
            }
        }
    }
    if active_rivals.is_empty() {
        return false;
    }

    let sov_score = |st: &SeasonState| -> i64 {
        let sov_ratio = |c: usize| -> (i64, i64) {
            let mut a = 0i64;
            let mut b = 0i64;
            for o in ClubSet(st.beaten_mask[c]).iter() {
                let w = i64::from(st.h2h_w[c * MAX_TEAMS + o]);
                a += w * st.pct_num(o);
                b += w * st.pct_den(o);
            }
            (a, b.max(1))
        };
        let sos_ratio = |c: usize| -> (i64, i64) {
            let mut a = 0i64;
            let mut b = 0i64;
            for o in ClubSet(st.played_opp_mask[c]).iter() {
                let w = i64::from(st.played_opp_count[c * MAX_TEAMS + o]);
                a += w * st.pct_num(o);
                b += w * st.pct_den(o);
            }
            (a, b.max(1))
        };
        let (tn, td) = sov_ratio(team);
        let (tsn, tsd) = sos_ratio(team);
        if want_make {
            let mut worst = i64::MAX;
            let mut sum = 0i64;
            let mut sos_worst = i64::MAX;
            let mut sos_sum = 0i64;
            let mut swept_tied_at_zero = false;
            let mut closest_rescuer_abs = i64::MAX;
            for &r in &active_rivals {
                let (rn, rd) = sov_ratio(r);
                let diff = (tn * rd - rn * td) / g_t;
                worst = worst.min(diff);
                sum += diff;
                let r_beat_t = st.h2h_w[r * MAX_TEAMS + team] > 0 && st.h2h_w[team * MAX_TEAMS + r] == 0;
                if r_beat_t && diff <= 0 {
                    swept_tied_at_zero = true;
                } else if !r_beat_t {
                    closest_rescuer_abs = closest_rescuer_abs.min(diff.abs());
                }
                let (rsn, rsd) = sos_ratio(r);
                let sdiff = (tsn * rsd - rsn * tsd) / g_t;
                sos_worst = sos_worst.min(sdiff);
                sos_sum += sdiff;
            }
            let rescuer_pen = if swept_tied_at_zero && closest_rescuer_abs < i64::MAX {
                -200 * closest_rescuer_abs
            } else {
                0
            };
            120 * worst + 6 * sum + 12 * sos_worst + sos_sum + rescuer_pen
        } else {
            let mut best = i64::MIN;
            let mut sum = 0i64;
            let mut sos_best = i64::MIN;
            let mut sos_sum = 0i64;
            for &r in &active_rivals {
                let (rn, rd) = sov_ratio(r);
                let diff = (rn * td - tn * rd) / g_t;
                best = best.max(diff);
                sum += diff;
                let (rsn, rsd) = sos_ratio(r);
                let sdiff = (rsn * tsd - tsn * rsd) / g_t;
                sos_best = sos_best.max(sdiff);
                sos_sum += sdiff;
            }
            120 * best + 6 * sum + 12 * sos_best + sos_sum
        }
    };

    let mut rel_mask = cand.beaten_mask[team] | cand.played_opp_mask[team];
    for &r in &active_rivals {
        rel_mask |= cand.beaten_mask[r] | cand.played_opp_mask[r];
    }

    let same_rel = |c: usize, old_p: i64, new_p: i64| -> bool {
        if c == team {
            return false;
        }
        if idx.conf_of[c] != conf || (target == ClinchTarget::Division && idx.div_of[c] != own_div)
        {
            return true;
        }
        let g_c = i64::from(idx.scheduled_games_count[c]);
        let old_ord = (old_p * g_t).cmp(&(t_pts * g_c));
        if old_ord == std::cmp::Ordering::Equal {
            return false;
        }
        (new_p * g_t).cmp(&(t_pts * g_c)) == old_ord
    };

    if want_make {
        let mut in_post_flag = vec![false; idx.game_ids.len()];
        for &g in post_non_team_open {
            in_post_flag[g] = true;
        }
        for &r in &active_rivals {
            let r_div = idx.div_of[r];
            let r_games: Vec<usize> = idx.team_games[r]
                .iter()
                .copied()
                .filter(|&g| in_post_flag[g] && idx.div_of[idx.opponent(g, r)] != r_div)
                .collect();
            for _swp in 0..4 {
                let mut did_swap = false;
                'r_pair: for &g_win in &r_games {
                    let r_won = (idx.home[g_win] == r && cand.result[g_win] == Outcome::HomeWin)
                        || (idx.away[g_win] == r && cand.result[g_win] == Outcome::AwayWin);
                    if !r_won {
                        continue;
                    }
                    let opp_hi = idx.opponent(g_win, r);
                    if !same_rel(opp_hi, cand.pct_num(opp_hi), cand.pct_num(opp_hi) + 2) {
                        continue;
                    }
                    for &g_loss in &r_games {
                        if g_loss == g_win
                            || idx.conference_game[g_loss] != idx.conference_game[g_win]
                        {
                            continue;
                        }
                        let r_lost = (idx.home[g_loss] == r
                            && cand.result[g_loss] == Outcome::AwayWin)
                            || (idx.away[g_loss] == r && cand.result[g_loss] == Outcome::HomeWin);
                        if !r_lost {
                            continue;
                        }
                        let opp_lo = idx.opponent(g_loss, r);
                        if !same_rel(opp_lo, cand.pct_num(opp_lo), cand.pct_num(opp_lo) - 2)
                            || cand.pct_num(opp_hi) <= cand.pct_num(opp_lo) + 2
                        {
                            continue;
                        }
                        let prev_w = cand.result[g_win];
                        let prev_l = cand.result[g_loss];
                        let flip_w = if idx.home[g_win] == r {
                            Outcome::AwayWin
                        } else {
                            Outcome::HomeWin
                        };
                        let flip_l = if idx.home[g_loss] == r {
                            Outcome::HomeWin
                        } else {
                            Outcome::AwayWin
                        };
                        let before = sov_score(cand);
                        cand.unapply(idx, g_win);
                        cand.unapply(idx, g_loss);
                        cand.apply(idx, g_win, flip_w, None);
                        cand.apply(idx, g_loss, flip_l, None);
                        if verify_completion(idx, cand, rules, team, target, want_make, false, None)
                        {
                            return true;
                        }
                        if sov_score(cand) > before {
                            did_swap = true;
                            break 'r_pair;
                        }
                        cand.unapply(idx, g_win);
                        cand.unapply(idx, g_loss);
                        cand.apply(idx, g_win, prev_w, None);
                        cand.apply(idx, g_loss, prev_l, None);
                    }
                }
                if !did_swap {
                    break;
                }
            }
        }
        rel_mask = cand.beaten_mask[team] | cand.played_opp_mask[team];
        for &r in &active_rivals {
            rel_mask |= cand.beaten_mask[r] | cand.played_opp_mask[r];
        }
    }

    let mut cur_sc = sov_score(cand);
    for _pass in 0..6 {
        let mut improved = false;
        for &g in post_non_team_open {
            let h = idx.home[g];
            let a = idx.away[g];
            if (rel_mask & ((1u64 << h) | (1u64 << a))) == 0 {
                continue;
            }
            let old_out = cand.result[g];
            let old_h = cand.pct_num(h);
            let old_a = cand.pct_num(a);
            cand.unapply(idx, g);
            let base_h = cand.pct_num(h);
            let base_a = cand.pct_num(a);

            let mut best_out = old_out;
            let mut best_sc = cur_sc;
            for (try_out, add_h, add_a) in [
                (Outcome::HomeWin, 2i64, 0i64),
                (Outcome::AwayWin, 0i64, 2i64),
                (Outcome::Tie, 1i64, 1i64),
            ] {
                if try_out == old_out
                    || !same_rel(h, old_h, base_h + add_h)
                    || !same_rel(a, old_a, base_a + add_a)
                {
                    continue;
                }
                cand.apply(idx, g, try_out, None);
                if verify_completion(idx, cand, rules, team, target, want_make, false, None) {
                    return true;
                }
                let sc = sov_score(cand);
                cand.unapply(idx, g);
                if sc > best_sc {
                    best_sc = sc;
                    best_out = try_out;
                }
            }
            cand.apply(idx, g, best_out, None);
            if best_out != old_out {
                cur_sc = best_sc;
                improved = true;
                if verify_completion(idx, cand, rules, team, target, want_make, false, None) {
                    return true;
                }
            }
        }
        if !improved {
            break;
        }
    }
    verify_completion(idx, cand, rules, team, target, want_make, false, None)
}

fn compute_pure_sov_pool(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
) -> (Vec<bool>, Vec<bool>) {
    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];
    let mut in_week = vec![false; idx.game_ids.len()];
    for &wg in week_games {
        in_week[wg] = true;
    }
    let club_bounds = |c: usize| -> (i64, i64) {
        let mut lo = baseline.pct_num(c);
        let mut hi = lo;
        for &g in &idx.team_games[c] {
            if baseline.result[g] != Outcome::Unplayed {
                continue;
            }
            if in_week[g] {
                hi += 2;
            } else if c == team {
                if want_make {
                    lo += 2;
                    hi += 2;
                }
            } else if idx.opponent(g, c) == team {
                if !want_make {
                    lo += 2;
                    hi += 2;
                }
            } else {
                hi += 2;
            }
        }
        (lo, hi)
    };
    let (t_lo, t_hi) = club_bounds(team);
    let g_t = i64::from(idx.scheduled_games_count[team]).max(1);
    let mut eff_t_lo = t_lo;
    if target == ClinchTarget::Division || target == ClinchTarget::TopSeed {
        for c in 0..idx.n {
            if c == team || idx.conf_of[c] != conf {
                continue;
            }
            if target == ClinchTarget::Division && idx.div_of[c] != own_div {
                continue;
            }
            let (c_lo, _) = club_bounds(c);
            let g_c = i64::from(idx.scheduled_games_count[c]).max(1);
            eff_t_lo = eff_t_lo.max((c_lo * g_t) / g_c);
        }
    }

    let mut direct_contenders = vec![false; idx.n];
    direct_contenders[team] = true;
    for c in 0..idx.n {
        if c == team || idx.conf_of[c] != conf {
            continue;
        }
        if target == ClinchTarget::Division && idx.div_of[c] != own_div {
            continue;
        }
        let (lo, hi) = club_bounds(c);
        let g_c = i64::from(idx.scheduled_games_count[c]).max(1);
        let relevant = if want_make {
            hi * g_t >= eff_t_lo * g_c
        } else {
            hi * g_t >= eff_t_lo * g_c && lo * g_t <= t_hi * g_c
        };
        if relevant {
            direct_contenders[c] = true;
        }
    }

    let pure_sov_pool: Vec<bool> = week_games
        .iter()
        .map(|&g| !direct_contenders[idx.home[g]] && !direct_contenders[idx.away[g]])
        .collect();

    (direct_contenders, pure_sov_pool)
}

#[allow(clippy::too_many_arguments)]
fn try_extract_sov_at_least(
    core_cube: &mut Cube,
    point_cube: &[u8],
    pure_sov_pool: &[bool],
    direct_contenders: &[bool],
    weights: &[i32],
    post_non_team_open: &[usize],
    known_unsat_cubes: &mut Vec<Cube>,
    cegar: &mut SeasonCegarSolver<'_>,
    seen_sat_points: &mut Vec<Cube>,
    saved_witnesses: &mut Vec<SavedWitness>,
    map_solver: &mut Solver,
    m_vars: &[DomainId],
    map_exhausted: &mut bool,
    idx: &SeasonIndex,
    baseline: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    outcome: ScenarioOutcome,
    want_make: bool,
    week_games: &[usize],
    deadline: Option<Instant>,
) -> Option<SovThresholdWay> {
    let active_sov_count = (0..core_cube.len())
        .filter(|&v| pure_sov_pool[v] && core_cube[v] != MASK_ANY)
        .count();
    if active_sov_count < 2 {
        return None;
    }

    let mut scratch_gen = SeasonState::new(idx);
    let mut record_witness = |witness_results: &[Outcome],
                              seen: &mut Vec<Cube>,
                              saved: &mut Vec<SavedWitness>,
                              ms: &mut Solver,
                              ex: &mut bool| {
        let w_pt: Cube = week_games
            .iter()
            .map(|&g| match witness_results[g] {
                Outcome::HomeWin => MASK_HOME,
                Outcome::AwayWin => MASK_AWAY,
                Outcome::Tie => MASK_TIE,
                Outcome::Unplayed => MASK_HOME,
            })
            .collect();
        record_sat_point(seen, &w_pt);
        record_saved_witness(saved, idx, baseline, witness_results);
        let reg = generalize_witness_region(
            idx,
            baseline,
            rules,
            team,
            target,
            want_make,
            week_games,
            weights,
            &w_pt,
            witness_results,
            None,
            2_187,
            &mut scratch_gen,
        );
        block_cube_in_map(ms, m_vars, ex, &reg);
    };

    // Fast gate: strip `pure_sov_pool` into `c_d`.
    // 1) If `c_d` is STILL Unsat, update `*core_cube` so `minimize_unsat_cube` keeps that reduction for free!
    // 2) If `c_d` is Sat, inspect its `verify_completion` trace: unless SOV/SOS actually decided the trace,
    //    return `None` immediately (zero extra MIP solves on non-SOV mid-season cubes!).
    let mut c_d = core_cube.clone();
    for v in 0..c_d.len() {
        if pure_sov_pool[v] {
            c_d[v] = MASK_ANY;
        }
    }

    let outcome_bit = |out: Outcome| -> u8 {
        match out {
            Outcome::HomeWin => MASK_HOME,
            Outcome::AwayWin => MASK_AWAY,
            Outcome::Tie => MASK_TIE,
            Outcome::Unplayed => 0,
        }
    };

    let cached_cd_witness: Option<Vec<Outcome>> = saved_witnesses
        .iter()
        .rev()
        .find(|sw| {
            week_games
                .iter()
                .enumerate()
                .all(|(v, &wg)| (c_d[v] & outcome_bit(sw.results[wg])) != 0)
        })
        .map(|sw| sw.results.clone());

    let mut scratch_cd_adapt = SeasonState::new(idx);
    let cd_witness = if let Some(w_res) = cached_cd_witness {
        w_res
    } else if is_subsumed_by_unsat(&c_d, known_unsat_cubes, 0) {
        for u in 0..core_cube.len() {
            if c_d[u] == MASK_ANY {
                core_cube[u] = MASK_ANY;
            }
        }
        return None;
    } else if let Some(adapted_cd) = try_adapt_saved_witnesses(
        idx,
        baseline,
        rules,
        team,
        target,
        want_make,
        week_games,
        post_non_team_open,
        &c_d,
        saved_witnesses,
        1,
        2,
        &mut scratch_cd_adapt,
    ) {
        record_witness(
            &adapted_cd,
            seen_sat_points,
            saved_witnesses,
            map_solver,
            map_exhausted,
        );
        adapted_cd
    } else {
        let cd_cap_ms = if post_non_team_open.len() > 36 {
            350
        } else {
            1_500
        };
        let rem = deadline
            .map(|dl| dl.saturating_duration_since(Instant::now()))
            .map(|r| r.min(Duration::from_millis(cd_cap_ms)))
            .or(Some(Duration::from_millis(cd_cap_ms)));
        match cegar.solve_cube(&c_d, rem) {
            CegarAnswer::Unsat {
                core_cube: narrowed_cd,
                ..
            } => {
                for u in 0..core_cube.len() {
                    if c_d[u] == MASK_ANY || narrowed_cd[u] == MASK_ANY {
                        core_cube[u] = MASK_ANY;
                    }
                }
                record_known_unsat(known_unsat_cubes, core_cube);
                return None;
            }
            CegarAnswer::Sat {
                witness_results, ..
            } => {
                record_witness(
                    &witness_results,
                    seen_sat_points,
                    saved_witnesses,
                    map_solver,
                    map_exhausted,
                );
                witness_results
            }
            CegarAnswer::Unknown => return None,
        }
    };
    if post_non_team_open.len() > 36 {
        return None;
    }

    let mut cd_state = baseline.clone();
    for (g, &out) in cd_witness.iter().enumerate() {
        if cd_state.result[g] == Outcome::Unplayed && out != Outcome::Unplayed {
            cd_state.apply(idx, g, out, None);
        }
    }
    let mut trace_buf = Vec::new();
    let _ = verify_completion(
        idx,
        &cd_state,
        rules,
        team,
        target,
        want_make,
        false,
        Some(&mut trace_buf),
    );
    let has_sov_or_sos = trace_buf.iter().any(|d| {
        matches!(
            d.step,
            DecisionKind::Step(StepId::StrengthOfVictory | StepId::StrengthOfSchedule)
        )
    });
    if !has_sov_or_sos {
        return None;
    }

    // Compute exact SOV/SOS differential per `pure_sov_pool` game directly from `trace_buf`!
    let trace_game_coef = |wg: usize| -> i64 {
        let h = idx.home[wg];
        let a = idx.away[wg];
        let mut total_coef = 0i64;
        for dec in &trace_buf {
            let is_sov = match dec.step {
                DecisionKind::Step(StepId::StrengthOfVictory) => true,
                DecisionKind::Step(StepId::StrengthOfSchedule) => false,
                _ => continue,
            };
            if !dec.clubs.contains(team) {
                continue;
            }
            let w_opp = |c: usize, o: usize| -> i64 {
                if is_sov {
                    if (cd_state.beaten_mask[c] & (1u64 << o)) != 0 {
                        i64::from(cd_state.h2h_w[c * MAX_TEAMS + o])
                    } else {
                        0
                    }
                } else if (cd_state.played_opp_mask[c] & (1u64 << o)) != 0 {
                    i64::from(cd_state.played_opp_count[c * MAX_TEAMS + o])
                } else {
                    0
                }
            };
            let den_of = |c: usize| -> i64 {
                let mask = if is_sov {
                    cd_state.beaten_mask[c]
                } else {
                    cd_state.played_opp_mask[c]
                };
                let mut b = 0i64;
                for o in ClubSet(mask).iter() {
                    b += w_opp(c, o) * cd_state.pct_den(o);
                }
                b.max(1)
            };
            let den_t = den_of(team);
            for r in dec.clubs.iter() {
                if r == team {
                    continue;
                }
                let den_r = den_of(r);
                // Positive when HomeWin helps `team` beat `r`!
                let t_vs_r = (w_opp(team, h) - w_opp(team, a)) * den_r
                    - (w_opp(r, h) - w_opp(r, a)) * den_t;
                if outcome == ScenarioOutcome::Clinch {
                    if dec.survivors.contains(r) {
                        total_coef += t_vs_r;
                    }
                } else if !dec.survivors.contains(r) {
                    total_coef -= t_vs_r;
                }
            }
        }
        total_coef
    };

    // Also compute `live_contenders` under `c_d` (filtering out rivals like ARI eliminated by `c_d`)
    let bounds_under_cd = |c: usize| -> (i64, i64) {
        let mut lo = baseline.pct_num(c);
        let mut hi = lo;
        for &g in &idx.team_games[c] {
            if baseline.result[g] != Outcome::Unplayed {
                continue;
            }
            if let Some(wv) = week_games.iter().position(|&wg| wg == g) {
                let m = c_d[wv];
                let win_b = if idx.home[g] == c { MASK_HOME } else { MASK_AWAY };
                let loss_b = if idx.home[g] == c { MASK_AWAY } else { MASK_HOME };
                let mn = if (m & loss_b) != 0 {
                    0
                } else if (m & MASK_TIE) != 0 {
                    1
                } else {
                    2
                };
                let mx = if (m & win_b) != 0 {
                    2
                } else if (m & MASK_TIE) != 0 {
                    1
                } else {
                    0
                };
                lo += mn;
                hi += mx;
            } else if c == team {
                if want_make {
                    lo += 2;
                    hi += 2;
                }
            } else if idx.opponent(g, c) == team {
                if !want_make {
                    lo += 2;
                    hi += 2;
                }
            } else {
                hi += 2;
            }
        }
        (lo, hi)
    };

    let (t_cd_lo, t_cd_hi) = bounds_under_cd(team);
    let g_t = i64::from(idx.scheduled_games_count[team]).max(1);
    let mut live_contenders = vec![false; idx.n];
    for c in 0..idx.n {
        if c != team && direct_contenders[c] {
            let (c_lo, c_hi) = bounds_under_cd(c);
            let g_c = i64::from(idx.scheduled_games_count[c]).max(1);
            if c_hi * g_t >= t_cd_lo * g_c && c_lo * g_t <= t_cd_hi * g_c {
                live_contenders[c] = true;
            }
        }
    }

    let max_wins_over = |club: usize, opp: usize| -> i32 {
        let mut wins = i32::from(baseline.h2h_w[club * MAX_TEAMS + opp]);
        for &g in &idx.team_games[club] {
            if baseline.result[g] == Outcome::Unplayed && idx.opponent(g, club) == opp {
                if let Some(wv) = week_games.iter().position(|&wg| wg == g) {
                    let m = c_d[wv];
                    let win_bit = if idx.home[g] == club {
                        MASK_HOME
                    } else {
                        MASK_AWAY
                    };
                    if (m & win_bit) != 0 {
                        wins += 1;
                    }
                } else {
                    wins += 1;
                }
            }
        }
        wins
    };

    let sign = if outcome == ScenarioOutcome::Clinch {
        1
    } else {
        -1
    };
    let score_club = |x: usize| -> i32 {
        let wt = max_wins_over(team, x);
        let mut max_wr = 0i32;
        let mut sum_wr = 0i32;
        for r in 0..idx.n {
            if live_contenders[r] {
                let wr = max_wins_over(r, x);
                max_wr = max_wr.max(wr);
                sum_wr += wr;
            }
        }
        sign * (100 * (wt - max_wr) - 5 * sum_wr)
    };

    let mut sov_cands: Vec<(usize, bool)> = Vec::new();
    for (v, &wg) in week_games.iter().enumerate() {
        if !pure_sov_pool[v] {
            continue;
        }
        let tc = trace_game_coef(wg);
        if tc != 0 {
            sov_cands.push((v, tc > 0));
        }
    }
    if sov_cands.len() < 2 {
        sov_cands.clear();
        for (v, &wg) in week_games.iter().enumerate() {
            if !pure_sov_pool[v] {
                continue;
            }
            let tc = trace_game_coef(wg);
            if tc != 0 {
                sov_cands.push((v, tc > 0));
                continue;
            }
            let h = idx.home[wg];
            let a = idx.away[wg];
            let sh = score_club(h);
            let sa = score_club(a);
            if sh != sa {
                sov_cands.push((v, sh > sa));
            }
        }
    }

    let point_half_wins = |cands: &[(usize, bool)]| -> i64 {
        cands
            .iter()
            .map(|&(v, fav_h)| {
                let win_b = if fav_h { MASK_HOME } else { MASK_AWAY };
                if (point_cube[v] & win_b) != 0 {
                    2
                } else if (point_cube[v] & MASK_TIE) != 0 {
                    1
                } else {
                    0
                }
            })
            .sum()
    };

    if sov_cands.len() < 2 || point_half_wins(&sov_cands) < 3 {
        return None;
    }

    let cube_half_wins = |pt: &[u8], cands: &[(usize, bool)]| -> i64 {
        cands
            .iter()
            .map(|&(v, fav_h)| {
                let win_b = if fav_h { MASK_HOME } else { MASK_AWAY };
                if (pt[v] & win_b) != 0 {
                    2
                } else if (point_cube[v] & MASK_TIE) != 0 && (pt[v] & MASK_TIE) != 0 {
                    1
                } else if (pt[v] & MASK_TIE) != 0 {
                    1
                } else {
                    0
                }
            })
            .sum()
    };

    // 1) Fast 1-call algebraic `2 * m - 1` gate BEFORE running `|sov_cands|` per-game probes:
    //    If ANY valid `at_least` way `(K, h)` (`|K| >= 2, h <= 2|K| - 1`) exists in `sov_cands`,
    //    `c_d && (sum_{g in sov_cands} x_g >= 2 * m - 1)` MUST be UNSAT!
    //    99.9% of non-`at_least` cubes (e.g. Week 13-15) are SAT here and exit in 1 solve!
    let init_gate_lb = 2 * (sov_cands.len() as i64) - 1;
    if seen_sat_points
        .iter()
        .any(|pt| covers(&c_d, pt) && cube_half_wins(pt, &sov_cands) >= init_gate_lb)
    {
        return None;
    }
    let probe_rem = || {
        Some(deadline.map_or(Duration::from_millis(350), |dl| {
            dl.saturating_duration_since(Instant::now())
                .min(Duration::from_millis(350))
        }))
    };
    let rem_init = probe_rem();
    match cegar.solve_cube_with_sov_bounds(&c_d, &sov_cands, Some(init_gate_lb), None, rem_init) {
        CegarAnswer::Unsat { .. } => {}
        CegarAnswer::Sat {
            witness_results, ..
        } => {
            record_witness(
                &witness_results,
                seen_sat_points,
                saved_witnesses,
                map_solver,
                map_exhausted,
            );
            return None;
        }
        CegarAnswer::Unknown => return None,
    }

    // 2) 1-game win gate: in any genuine symmetric `h >= 3` *k-of-n* threshold way `(K, h)`,
    //    every `v_one` in `K` MUST satisfy `c_d + [v_one = win_mask]` is SAT (`2 < 3 <= h` half-wins).
    let mut check_cands = sov_cands.clone();
    check_cands.sort_by_key(|&(v, fav_h)| {
        let win_b = if fav_h { MASK_HOME } else { MASK_AWAY };
        let not_exact_win = (core_cube[v] & !win_b) != 0;
        (
            not_exact_win,
            std::cmp::Reverse(trace_game_coef(week_games[v]).abs()),
        )
    });
    let mut blocked_win_vars: Vec<usize> = Vec::new();
    for (v_one, fav_h) in check_cands {
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            return None;
        }
        let win_b = if fav_h { MASK_HOME } else { MASK_AWAY };
        let mut c_one = c_d.clone();
        c_one[v_one] = win_b;
        if is_subsumed_by_unsat(&c_one, known_unsat_cubes, 0) {
            if (core_cube[v_one] & !win_b) == 0 && covers(&c_one, point_cube) {
                for u in 0..core_cube.len() {
                    if c_one[u] == MASK_ANY {
                        core_cube[u] = MASK_ANY;
                    }
                }
                return None;
            }
            blocked_win_vars.push(v_one);
            continue;
        }
        if seen_sat_points.iter().any(|pt| covers(&c_one, pt)) {
            continue;
        }
        if let Some(adapted_one) = try_adapt_saved_witnesses(
            idx,
            baseline,
            rules,
            team,
            target,
            want_make,
            week_games,
            post_non_team_open,
            &c_one,
            saved_witnesses,
            1,
            2,
            &mut scratch_cd_adapt,
        ) {
            record_witness(
                &adapted_one,
                seen_sat_points,
                saved_witnesses,
                map_solver,
                map_exhausted,
            );
            continue;
        }
        let rem_one = probe_rem();
        match cegar.solve_cube(&c_one, rem_one) {
            CegarAnswer::Unsat {
                core_cube: narrowed_one,
                ..
            } => {
                let mut u_one = c_one.clone();
                for u in 0..u_one.len() {
                    if narrowed_one[u] == MASK_ANY {
                        u_one[u] = MASK_ANY;
                    }
                }
                record_known_unsat(known_unsat_cubes, &u_one);
                if (core_cube[v_one] & !win_b) == 0 && covers(&c_one, point_cube) {
                    for u in 0..core_cube.len() {
                        if c_one[u] == MASK_ANY || narrowed_one[u] == MASK_ANY {
                            core_cube[u] = MASK_ANY;
                        }
                    }
                    return None;
                }
                blocked_win_vars.push(v_one);
            }
            CegarAnswer::Sat {
                witness_results, ..
            } => {
                record_witness(
                    &witness_results,
                    seen_sat_points,
                    saved_witnesses,
                    map_solver,
                    map_exhausted,
                );
            }
            CegarAnswer::Unknown => return None,
        }
    }
    let gate_lb = if !blocked_win_vars.is_empty() {
        sov_cands.retain(|&(v, _)| !blocked_win_vars.contains(&v));
        if sov_cands.len() < 2 || point_half_wins(&sov_cands) < 3 {
            return None;
        }
        let glb = 2 * (sov_cands.len() as i64) - 1;
        if seen_sat_points
            .iter()
            .any(|pt| covers(&c_d, pt) && cube_half_wins(pt, &sov_cands) >= glb)
        {
            return None;
        }
        let rem = deadline.map(|dl| dl.saturating_duration_since(Instant::now()));
        match cegar.solve_cube_with_sov_bounds(&c_d, &sov_cands, Some(glb), None, rem) {
            CegarAnswer::Unsat { .. } => glb,
            CegarAnswer::Sat {
                witness_results, ..
            } => {
                record_witness(
                    &witness_results,
                    seen_sat_points,
                    saved_witnesses,
                    map_solver,
                    map_exhausted,
                );
                return None;
            }
            CegarAnswer::Unknown => return None,
        }
    } else {
        init_gate_lb
    };

    // Drop unnecessary direct games (`!pure_sov_pool[v]`) while holding `sov_cands` at `gate_lb`
    let mut direct_vars: Vec<usize> = (0..c_d.len())
        .filter(|&v| !pure_sov_pool[v] && c_d[v] != MASK_ANY)
        .collect();
    direct_vars.sort_by(|&a, &b| weights[a].cmp(&weights[b]).then_with(|| b.cmp(&a)));
    for v in direct_vars {
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            return None;
        }
        let prev = c_d[v];
        c_d[v] = MASK_ANY;
        let rem = deadline.map(|dl| dl.saturating_duration_since(Instant::now()));
        match cegar.solve_cube_with_sov_bounds(&c_d, &sov_cands, Some(gate_lb), None, rem) {
            CegarAnswer::Unsat { .. } => {}
            CegarAnswer::Sat {
                witness_results, ..
            } => {
                c_d[v] = prev;
                record_witness(
                    &witness_results,
                    seen_sat_points,
                    saved_witnesses,
                    map_solver,
                    map_exhausted,
                );
            }
            CegarAnswer::Unknown => return None,
        }
    }

    // Binary search minimal `h` in `1..=gate_lb`
    let mut lo = 1i64;
    let mut hi = gate_lb;
    while lo < hi {
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            return None;
        }
        let mid = (lo + hi) / 2;
        let rem = deadline.map(|dl| dl.saturating_duration_since(Instant::now()));
        match cegar.solve_cube_with_sov_bounds(&c_d, &sov_cands, Some(mid), None, rem) {
            CegarAnswer::Unsat { .. } => hi = mid,
            CegarAnswer::Sat {
                witness_results, ..
            } => {
                lo = mid + 1;
                record_witness(
                    &witness_results,
                    seen_sat_points,
                    saved_witnesses,
                    map_solver,
                    map_exhausted,
                );
            }
            CegarAnswer::Unknown => return None,
        }
    }
    let mut h = lo;
    let mut k_vars = sov_cands;

    // Drop irrelevant games from `k_vars` in one pass (`sum_{j != i} x_j >= h - 2` still Unsat!)
    let mut idx_k = k_vars.len();
    while idx_k > 0 {
        idx_k -= 1;
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            return None;
        }
        let mut k_without = k_vars.clone();
        k_without.remove(idx_k);
        let h_without = (h - 2).max(0);
        let rem = deadline.map(|dl| dl.saturating_duration_since(Instant::now()));
        let ans = if h_without == 0 || k_without.is_empty() {
            cegar.solve_cube(&c_d, rem)
        } else {
            cegar.solve_cube_with_sov_bounds(&c_d, &k_without, Some(h_without), None, rem)
        };
        match ans {
            CegarAnswer::Unsat { .. } => {
                k_vars = k_without;
                h = h_without;
            }
            CegarAnswer::Sat {
                witness_results, ..
            } => {
                record_witness(
                    &witness_results,
                    seen_sat_points,
                    saved_witnesses,
                    map_solver,
                    map_exhausted,
                );
            }
            CegarAnswer::Unknown => return None,
        }
    }

    // Only emit structured `at_least` when `|K| >= 2` and `3 <= h < 2 * |K|`.
    // When `h == 2 * |K|` (all `|K|` games must win) or `(|K| == 1 && h == 1)` (win_or_tie),
    // preserve the already-proven-UNSAT narrowed cube into `*core_cube` so `minimize_unsat_cube`
    // doesn't have to re-drop 10+ irrelevant games from scratch!
    if k_vars.len() < 2 || h < 3 || (h as usize) >= 2 * k_vars.len() {
        if !k_vars.is_empty() && h > 0 {
            if (h as usize) == 2 * k_vars.len() {
                let mut narrowed = c_d;
                for &(wv, fav_h) in &k_vars {
                    narrowed[wv] = if fav_h { MASK_HOME } else { MASK_AWAY };
                }
                if covers(&narrowed, point_cube) {
                    *core_cube = narrowed;
                }
            } else if k_vars.len() == 1 && h == 1 {
                let mut narrowed = c_d;
                let (wv, fav_h) = k_vars[0];
                narrowed[wv] = if fav_h {
                    MASK_HOME | MASK_TIE
                } else {
                    MASK_AWAY | MASK_TIE
                };
                if covers(&narrowed, point_cube) {
                    *core_cube = narrowed;
                }
            }
        }
        return None;
    }

    if point_half_wins(&k_vars) < h {
        return None;
    }

    // Try widening single-outcome direct conditions in `c_d` at the exact threshold `h`
    let single_direct: Vec<usize> = (0..c_d.len())
        .filter(|&v| !pure_sov_pool[v] && c_d[v] != MASK_ANY && allowed_count(c_d[v]) == 1)
        .collect();
    for v in single_direct {
        for bit in [MASK_TIE, MASK_HOME, MASK_AWAY] {
            if (c_d[v] & bit) != 0 {
                continue;
            }
            let cand_m = c_d[v] | bit;
            if cand_m == MASK_ANY {
                continue;
            }
            let prev = c_d[v];
            c_d[v] = cand_m;
            let rem = deadline.map(|dl| dl.saturating_duration_since(Instant::now()));
            match cegar.solve_cube_with_sov_bounds(&c_d, &k_vars, Some(h), None, rem) {
                CegarAnswer::Unsat { .. } => break,
                CegarAnswer::Sat {
                    witness_results, ..
                } => {
                    c_d[v] = prev;
                    record_witness(
                        &witness_results,
                        seen_sat_points,
                        saved_witnesses,
                        map_solver,
                        map_exhausted,
                    );
                }
                CegarAnswer::Unknown => {
                    c_d[v] = prev;
                    return None;
                }
            }
        }
    }

    // Exact boundary symmetry & primality verification across every `i` in `k_vars`!
    for i in 0..k_vars.len() {
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            return None;
        }
        let (wv, fav_h) = k_vars[i];
        let mut k_rest = k_vars.clone();
        k_rest.remove(i);
        let win_mask = if fav_h { MASK_HOME } else { MASK_AWAY };
        let loss_mask = if fav_h { MASK_AWAY } else { MASK_HOME };

        for (fixed_mask, target_rest) in [
            (loss_mask, h - 1),
            (MASK_TIE, h - 2),
            (win_mask, h - 3),
        ] {
            let mut c_test = c_d.clone();
            c_test[wv] = fixed_mask;
            let rem = deadline.map(|dl| dl.saturating_duration_since(Instant::now()));
            match cegar.solve_cube_with_sov_bounds(
                &c_test,
                &k_rest,
                Some(target_rest),
                Some(target_rest),
                rem,
            ) {
                CegarAnswer::Sat {
                    witness_results, ..
                } => {
                    record_witness(
                        &witness_results,
                        seen_sat_points,
                        saved_witnesses,
                        map_solver,
                        map_exhausted,
                    );
                }
                CegarAnswer::Unsat { .. } if target_rest <= 0 => {
                    if covers(&c_test, point_cube) {
                        *core_cube = c_test;
                    }
                    return None;
                }
                _ => return None,
            }
        }
    }

    Some(SovThresholdWay {
        direct_cube: c_d,
        sov_vars: k_vars,
        min_half_wins: h as u32,
    })
}

#[allow(clippy::too_many_arguments)]
fn minimize_unsat_cube(
    core: &[u8],
    direct_contenders: &[bool],
    weights: &[i32],
    post_non_team_open: &[usize],
    kept_cubes: &[Cube],
    known_unsat_cubes: &mut Vec<Cube>,
    cegar: &mut SeasonCegarSolver<'_>,
    seen_sat_points: &mut Vec<Cube>,
    sat_regions: &mut Vec<Cube>,
    saved_witnesses: &mut Vec<SavedWitness>,
    map_solver: &mut Solver,
    m_vars: &[DomainId],
    map_exhausted: &mut bool,
    idx: &SeasonIndex,
    baseline: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    in_marco: bool,
    deadline: Option<Instant>,
) -> Cube {
    let mut wide = core.to_vec();
    let full_widen = in_marco || cegar.last_unsat_by_solver;
    cegar.widen_allow_solver = cegar.last_unsat_by_solver || in_marco;
    cegar.widen_used_sov = cegar.last_unsat_used_sov;
    let min_gen_nodes = if cegar.ever_used_sov_mip && target == ClinchTarget::TopSeed {
        729
    } else {
        2_187
    };
    let mut scratch_gen = SeasonState::new(idx);
    let mut scratch_adapt = SeasonState::new(idx);

    let record_min_witness = |witness_results: &[Outcome],
                                  seen: &mut Vec<Cube>,
                                  sregs: &mut Vec<Cube>,
                                  saved: &mut Vec<SavedWitness>,
                                  ms: &mut Solver,
                                  ex: &mut bool,
                                  sg: &mut SeasonState,
                                  sa: &mut SeasonState| {
        let w_pt: Cube = week_games
            .iter()
            .map(|&g| match witness_results[g] {
                Outcome::HomeWin => MASK_HOME,
                Outcome::AwayWin => MASK_AWAY,
                Outcome::Tie => MASK_TIE,
                Outcome::Unplayed => MASK_HOME,
            })
            .collect();
        record_sat_point(seen, &w_pt);
        record_saved_witness(saved, idx, baseline, witness_results);
        if !full_widen {
            return;
        }
        let mut relaxed_w = witness_results.to_vec();
        relax_post_week_witness(
            idx,
            baseline,
            rules,
            team,
            target,
            want_make,
            post_non_team_open,
            &mut relaxed_w,
            sa,
        );
        record_saved_witness(saved, idx, baseline, &relaxed_w);
        let reg = generalize_witness_region(
            idx,
            baseline,
            rules,
            team,
            target,
            want_make,
            week_games,
            weights,
            &w_pt,
            &relaxed_w,
            None,
            min_gen_nodes,
            sg,
        );
        let reg_raw = generalize_witness_region(
            idx,
            baseline,
            rules,
            team,
            target,
            want_make,
            week_games,
            weights,
            &w_pt,
            witness_results,
            Some(&relaxed_w),
            min_gen_nodes,
            sg,
        );
        block_cube_in_map(ms, m_vars, ex, &reg);
        if reg_raw != reg {
            block_cube_in_map(ms, m_vars, ex, &reg_raw);
            record_sat_region(sregs, reg_raw);
        }
        record_sat_region(sregs, reg);
    };

    let try_fast_sat_probe = |prev_cube: &[u8],
                              cand_cube: &[u8],
                              saved: &[SavedWitness],
                              sa: &mut SeasonState|
     -> Option<Vec<Outcome>> {
        if saved.is_empty() {
            return None;
        }
        let pref = &saved
            .iter()
            .rev()
            .take(16)
            .min_by_key(|sw| {
                cand_cube
                    .iter()
                    .enumerate()
                    .filter(|&(u, &cm)| {
                        let bit = match sw.results[week_games[u]] {
                            Outcome::HomeWin => MASK_HOME,
                            Outcome::AwayWin => MASK_AWAY,
                            Outcome::Tie => MASK_TIE,
                            Outcome::Unplayed => MASK_HOME,
                        };
                        (cm & bit) == 0
                    })
                    .count()
            })
            .unwrap()
            .results;
        let mut pt = vec![MASK_HOME; cand_cube.len()];
        for (u, &cm) in cand_cube.iter().enumerate() {
            let pm = prev_cube[u];
            let diff_bits = cm & !pm;
            let pick_mask = if diff_bits != 0 { diff_bits } else { cm };
            let pref_bit = match pref[week_games[u]] {
                Outcome::HomeWin => MASK_HOME,
                Outcome::AwayWin => MASK_AWAY,
                Outcome::Tie => MASK_TIE,
                Outcome::Unplayed => MASK_HOME,
            };
            pt[u] = if (pick_mask & pref_bit) != 0 {
                pref_bit
            } else if (pick_mask & MASK_HOME) != 0 {
                MASK_HOME
            } else if (pick_mask & MASK_AWAY) != 0 {
                MASK_AWAY
            } else {
                MASK_TIE
            };
        }
        try_adapt_saved_witnesses(
            idx,
            baseline,
            rules,
            team,
            target,
            want_make,
            week_games,
            post_non_team_open,
            &pt,
            saved,
            4,
            8,
            sa,
        )
    };

    let mut kept_freq = vec![0usize; wide.len()];
    for kc in kept_cubes {
        for (u, &m) in kc.iter().enumerate() {
            if m != MASK_ANY {
                kept_freq[u] += 1;
            }
        }
    }

    let cube_meets = |a: &[u8], b: &[u8]| -> bool { (0..a.len()).all(|u| (a[u] & b[u]) != 0) };
    let blocked_by_sat = |cand: &[u8], pts: &[Cube], regs: &[Cube]| -> bool {
        pts.iter().any(|pt| covers(cand, pt)) || regs.iter().any(|m| cube_meets(cand, m))
    };

    // 0. Batch drop all low-relevance (`weight <= 1`) AND historically inactive (`kept_freq[u] == 0`) games first!
    let low_vars: Vec<usize> = (0..wide.len())
        .filter(|&u| {
            wide[u] != MASK_ANY
                && (weights[u] <= 1 || (kept_cubes.len() >= 3 && kept_freq[u] == 0))
        })
        .collect();
    if low_vars.len() >= 2 {
        let mut cand = wide.clone();
        for &u in &low_vars {
            cand[u] = MASK_ANY;
        }
        if is_subsumed_by_unsat(&cand, known_unsat_cubes, 0) {
            wide = cand;
        } else if !blocked_by_sat(&cand, seen_sat_points, sat_regions) {
            if let Some(adapted_w) =
                try_fast_sat_probe(&wide, &cand, saved_witnesses, &mut scratch_adapt)
            {
                record_min_witness(
                    &adapted_w,
                    seen_sat_points,
                    sat_regions,
                    saved_witnesses,
                    map_solver,
                    map_exhausted,
                    &mut scratch_gen,
                    &mut scratch_adapt,
                );
            } else {
                let chunk_widen_ms = if !full_widen || post_non_team_open.len() <= 32 {
                    160
                } else if cegar.ever_used_sov_mip && target == ClinchTarget::TopSeed {
                    320
                } else {
                    950
                };
                let rem = deadline
                    .map(|dl| dl.saturating_duration_since(Instant::now()))
                    .map(|r| r.min(Duration::from_millis(chunk_widen_ms)))
                    .or(Some(Duration::from_millis(chunk_widen_ms)));
                match cegar.solve_cube_widen(&cand, rem) {
                    CegarAnswer::Unsat { core_cube, .. } => {
                        wide = cand;
                        for u in 0..wide.len() {
                            if core_cube[u] == MASK_ANY {
                                wide[u] = MASK_ANY;
                            }
                        }
                        record_known_unsat(known_unsat_cubes, &wide);
                    }
                    CegarAnswer::Sat {
                        witness_results, ..
                    } => {
                        record_min_witness(
                            &witness_results,
                            seen_sat_points,
                            sat_regions,
                            saved_witnesses,
                            map_solver,
                            map_exhausted,
                            &mut scratch_gen,
                            &mut scratch_adapt,
                        );
                    }
                    CegarAnswer::Unknown => {}
                }
            }
        }
    }

    // 1. Drop unnecessary games via witness-guided hitting-set batching (`MARCO/CLIME` model rotation):
    //    test dropping all remaining non-refuted games at once, and whenever a SAT witness `W` refutes
    //    the batch, remove the highest-weight (`most likely essential`) variable violated by `W`!
    let mut set_vars: Vec<usize> = (0..wide.len()).filter(|&v| wide[v] != MASK_ANY).collect();
    let use_freq = kept_cubes.len() >= 3;
    set_vars.sort_by(|&a, &b| {
        let fa = if use_freq { kept_freq[a] } else { 0 };
        let fb = if use_freq { kept_freq[b] } else { 0 };
        fa.cmp(&fb)
            .then_with(|| weights[a].cmp(&weights[b]))
            .then_with(|| b.cmp(&a))
    });

    if in_marco && (post_non_team_open.len() > 32 || cegar.has_active_sov()) {
        let mut drop_batch = set_vars.clone();
        let mut shrunk_on_unknown = false;
        while drop_batch.len() >= 2 {
            if let Some(dl) = deadline
                && Instant::now() >= dl
            {
                break;
            }
            let mut cand = wide.clone();
            for &u in &drop_batch {
                cand[u] = MASK_ANY;
            }
            loop {
                if drop_batch.len() < 2 {
                    break;
                }
                let mut hit_pos = None;
                for pt in seen_sat_points.iter() {
                    if covers(&cand, pt) {
                        hit_pos = drop_batch.iter().rposition(|&u| (wide[u] & pt[u]) == 0);
                        if hit_pos.is_some() {
                            break;
                        }
                    }
                }
                if hit_pos.is_none() {
                    for reg in sat_regions.iter() {
                        if cube_meets(&cand, reg) {
                            hit_pos = drop_batch.iter().rposition(|&u| (wide[u] & reg[u]) == 0);
                            if hit_pos.is_some() {
                                break;
                            }
                        }
                    }
                }
                if let Some(pos) = hit_pos {
                    let u = drop_batch.remove(pos);
                    cand[u] = wide[u];
                } else {
                    break;
                }
            }
            if drop_batch.len() < 2 {
                break;
            }
            if is_subsumed_by_unsat(&cand, known_unsat_cubes, 0) {
                wide = cand;
                break;
            }
            if let Some(adapted_w) =
                try_fast_sat_probe(&wide, &cand, saved_witnesses, &mut scratch_adapt)
            {
                let pos_opt = drop_batch.iter().rposition(|&u| {
                    let bit = match adapted_w[week_games[u]] {
                        Outcome::HomeWin => MASK_HOME,
                        Outcome::AwayWin => MASK_AWAY,
                        Outcome::Tie => MASK_TIE,
                        Outcome::Unplayed => 0,
                    };
                    (wide[u] & bit) == 0
                });
                record_min_witness(
                    &adapted_w,
                    seen_sat_points,
                    sat_regions,
                    saved_witnesses,
                    map_solver,
                    map_exhausted,
                    &mut scratch_gen,
                    &mut scratch_adapt,
                );
                if let Some(pos) = pos_opt {
                    drop_batch.remove(pos);
                    continue;
                }
                break;
            }
            let chunk_widen_ms = if !full_widen {
                160
            } else if cegar.ever_used_sov_mip && target == ClinchTarget::TopSeed {
                320
            } else {
                950
            };
            let rem = deadline
                .map(|dl| dl.saturating_duration_since(Instant::now()))
                .map(|r| r.min(Duration::from_millis(chunk_widen_ms)))
                .or(Some(Duration::from_millis(chunk_widen_ms)));
            match cegar.solve_cube_widen(&cand, rem) {
                CegarAnswer::Unsat { core_cube, .. } => {
                    wide = cand;
                    for u in 0..wide.len() {
                        if core_cube[u] == MASK_ANY {
                            wide[u] = MASK_ANY;
                        }
                    }
                    record_known_unsat(known_unsat_cubes, &wide);
                    break;
                }
                CegarAnswer::Sat {
                    witness_results, ..
                } => {
                    let pos_opt = drop_batch.iter().rposition(|&u| {
                        let bit = match witness_results[week_games[u]] {
                            Outcome::HomeWin => MASK_HOME,
                            Outcome::AwayWin => MASK_AWAY,
                            Outcome::Tie => MASK_TIE,
                            Outcome::Unplayed => 0,
                        };
                        (wide[u] & bit) == 0
                    });
                    record_min_witness(
                        &witness_results,
                        seen_sat_points,
                        sat_regions,
                        saved_witnesses,
                        map_solver,
                        map_exhausted,
                        &mut scratch_gen,
                        &mut scratch_adapt,
                    );
                    if let Some(pos) = pos_opt {
                        drop_batch.remove(pos);
                    } else {
                        break;
                    }
                }
                CegarAnswer::Unknown => {
                    if !shrunk_on_unknown && drop_batch.len() >= 4 {
                        shrunk_on_unknown = true;
                        drop_batch.truncate(drop_batch.len() / 2);
                    } else {
                        break;
                    }
                }
            }
        }
    } else if set_vars.len() >= 6 {
        let half = set_vars.len() / 2;
        let mut cand = wide.clone();
        for &u in &set_vars[..half] {
            cand[u] = MASK_ANY;
        }
        if is_subsumed_by_unsat(&cand, known_unsat_cubes, 0) {
            wide = cand;
        } else if !blocked_by_sat(&cand, seen_sat_points, sat_regions) {
            if let Some(adapted_w) =
                try_fast_sat_probe(&wide, &cand, saved_witnesses, &mut scratch_adapt)
            {
                record_min_witness(
                    &adapted_w,
                    seen_sat_points,
                    sat_regions,
                    saved_witnesses,
                    map_solver,
                    map_exhausted,
                    &mut scratch_gen,
                    &mut scratch_adapt,
                );
            } else {
                let half_ms = if cegar.has_active_sov() { 250 } else { 160 };
                let rem = deadline
                    .map(|dl| dl.saturating_duration_since(Instant::now()))
                    .map(|r| r.min(Duration::from_millis(half_ms)))
                    .or(Some(Duration::from_millis(half_ms)));
                match cegar.solve_cube_widen(&cand, rem) {
                    CegarAnswer::Unsat { core_cube, .. } => {
                        wide = cand;
                        for u in 0..wide.len() {
                            if core_cube[u] == MASK_ANY {
                                wide[u] = MASK_ANY;
                            }
                        }
                        record_known_unsat(known_unsat_cubes, &wide);
                    }
                    CegarAnswer::Sat {
                        witness_results, ..
                    } => {
                        record_min_witness(
                            &witness_results,
                            seen_sat_points,
                            sat_regions,
                            saved_witnesses,
                            map_solver,
                            map_exhausted,
                            &mut scratch_gen,
                            &mut scratch_adapt,
                        );
                    }
                    CegarAnswer::Unknown => {}
                }
            }
        }
    }

    let max_unknown_streak = if !in_marco {
        4
    } else if cegar.ever_used_sov_mip
        && target == ClinchTarget::TopSeed
        && post_non_team_open.len() > 32
    {
        2
    } else {
        usize::MAX
    };
    let per_var_widen_ms = if !full_widen {
        50
    } else if !in_marco {
        160
    } else if post_non_team_open.len() > 32 {
        if cegar.ever_used_sov_mip && target == ClinchTarget::TopSeed {
            240
        } else {
            950
        }
    } else if cegar.has_active_sov() {
        250
    } else {
        160
    };
    let mut unknown_streak = 0usize;
    for v in set_vars {
        if wide[v] == MASK_ANY {
            continue;
        }
        if unknown_streak >= max_unknown_streak {
            break;
        }
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            break;
        }
        let prev = wide[v];
        let mut prev_cube = wide.clone();
        wide[v] = MASK_ANY;
        if is_subsumed_by_unsat(&wide, known_unsat_cubes, 0) {
            continue;
        }
        if blocked_by_sat(&wide, seen_sat_points, sat_regions) {
            wide[v] = prev;
            continue;
        }
        if let Some(adapted_w) =
            try_fast_sat_probe(&prev_cube, &wide, saved_witnesses, &mut scratch_adapt)
        {
            wide[v] = prev;
            record_min_witness(
                &adapted_w,
                seen_sat_points,
                sat_regions,
                saved_witnesses,
                map_solver,
                map_exhausted,
                &mut scratch_gen,
                &mut scratch_adapt,
            );
            continue;
        }
        prev_cube[v] = prev;
        // Since `wide[prev]` is already proved UNSAT, `wide[MASK_ANY]` is UNSAT iff `wide[MASK_ANY & !prev]` is UNSAT!
        let comp_mask = MASK_ANY & !prev;
        wide[v] = comp_mask;
        if is_subsumed_by_unsat(&wide, known_unsat_cubes, 0) {
            wide[v] = MASK_ANY;
            continue;
        }
        let rem = deadline
            .map(|dl| dl.saturating_duration_since(Instant::now()))
            .map(|r| r.min(Duration::from_millis(per_var_widen_ms)))
            .or(Some(Duration::from_millis(per_var_widen_ms)));
        match cegar.solve_cube_widen(&wide, rem) {
            CegarAnswer::Unsat { .. } => {
                unknown_streak = 0;
                wide[v] = MASK_ANY;
                record_known_unsat(known_unsat_cubes, &wide);
            }
            CegarAnswer::Sat {
                witness_results, ..
            } => {
                unknown_streak = 0;
                wide[v] = prev;
                record_min_witness(
                    &witness_results,
                    seen_sat_points,
                    sat_regions,
                    saved_witnesses,
                    map_solver,
                    map_exhausted,
                    &mut scratch_gen,
                    &mut scratch_adapt,
                );
            }
            CegarAnswer::Unknown => {
                unknown_streak += 1;
                wide[v] = prev;
            }
        }
    }

    // 2. Widen single-outcome conditions (try adding Tie first, then opposite side).
    // In mid-season top-down exploration (`!in_marco`), `prime_implicants`
    // merges sibling cubes algebraically at the end (`scenarios.ts:717`), avoiding per-cube bit probes!
    if !full_widen || !in_marco {
        return wide;
    }
    let bit_widen_ms = if post_non_team_open.len() <= 32 {
        90
    } else if cegar.ever_used_sov_mip && target == ClinchTarget::TopSeed {
        220
    } else {
        600
    };
    // 2a. Batch-widen `MASK_TIE` across remaining single-outcome games via hitting-set filtering!
    let mut tie_batch: Vec<usize> = (0..wide.len())
        .filter(|&v| wide[v] != MASK_ANY && allowed_count(wide[v]) == 1 && (wide[v] & MASK_TIE) == 0)
        .collect();
    tie_batch.sort_by(|&a, &b| {
        weights[a]
            .cmp(&weights[b])
            .then_with(|| kept_freq[a].cmp(&kept_freq[b]))
            .then_with(|| b.cmp(&a))
    });
    while post_non_team_open.len() > 32 && !cegar.ever_used_sov_mip && tie_batch.len() >= 2 {
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            break;
        }
        let mut cand = wide.clone();
        for &u in &tie_batch {
            cand[u] = wide[u] | MASK_TIE;
        }
        loop {
            if tie_batch.len() < 2 {
                break;
            }
            let mut hit_pos = None;
            for pt in seen_sat_points.iter() {
                if covers(&cand, pt) {
                    hit_pos = tie_batch.iter().rposition(|&u| pt[u] == MASK_TIE);
                    if hit_pos.is_some() {
                        break;
                    }
                }
            }
            if hit_pos.is_none() {
                for reg in sat_regions.iter() {
                    if cube_meets(&cand, reg) {
                        hit_pos = tie_batch
                            .iter()
                            .rposition(|&u| (wide[u] & reg[u]) == 0 && (reg[u] & MASK_TIE) != 0);
                        if hit_pos.is_some() {
                            break;
                        }
                    }
                }
            }
            if let Some(pos) = hit_pos {
                let u = tie_batch.remove(pos);
                cand[u] = wide[u];
            } else {
                break;
            }
        }
        if tie_batch.len() < 2 {
            break;
        }
        if is_subsumed_by_unsat(&cand, known_unsat_cubes, 0) {
            wide = cand;
            break;
        }
        if let Some(adapted_w) =
            try_fast_sat_probe(&wide, &cand, saved_witnesses, &mut scratch_adapt)
        {
            let pos_opt = tie_batch
                .iter()
                .rposition(|&u| adapted_w[week_games[u]] == Outcome::Tie);
            record_min_witness(
                &adapted_w,
                seen_sat_points,
                sat_regions,
                saved_witnesses,
                map_solver,
                map_exhausted,
                &mut scratch_gen,
                &mut scratch_adapt,
            );
            if let Some(pos) = pos_opt {
                tie_batch.remove(pos);
                continue;
            }
            break;
        }
        let rem = deadline
            .map(|dl| dl.saturating_duration_since(Instant::now()))
            .map(|r| r.min(Duration::from_millis(bit_widen_ms)))
            .or(Some(Duration::from_millis(bit_widen_ms)));
        match cegar.solve_cube_widen(&cand, rem) {
            CegarAnswer::Unsat { .. } => {
                wide = cand;
                record_known_unsat(known_unsat_cubes, &wide);
                break;
            }
            CegarAnswer::Sat {
                witness_results, ..
            } => {
                let pos_opt = tie_batch
                    .iter()
                    .rposition(|&u| witness_results[week_games[u]] == Outcome::Tie);
                record_min_witness(
                    &witness_results,
                    seen_sat_points,
                    sat_regions,
                    saved_witnesses,
                    map_solver,
                    map_exhausted,
                    &mut scratch_gen,
                    &mut scratch_adapt,
                );
                if let Some(pos) = pos_opt {
                    tie_batch.remove(pos);
                } else {
                    break;
                }
            }
            CegarAnswer::Unknown => break,
        }
    }

    // Since `wide[prev]` is already proved UNSAT, `wide[prev | extra_bit]` is UNSAT iff `wide[extra_bit]` is UNSAT!
    // Test `team`'s own game LAST so `team`'s final record stays 1-bit (`span_t == 0` in McCormick) on all other probes!
    let mut active_vars: Vec<usize> = (0..wide.len())
        .filter(|&v| wide[v] != MASK_ANY && allowed_count(wide[v]) == 1)
        .collect();
    active_vars.sort_by_key(|&v| {
        let wg = week_games[v];
        u8::from(idx.home[wg] == team || idx.away[wg] == team)
    });
    let max_bit_unknown = if cegar.ever_used_sov_mip
        && target == ClinchTarget::TopSeed
        && post_non_team_open.len() > 32
    {
        2
    } else {
        4
    };
    unknown_streak = 0;

    for v in active_vars {
        if unknown_streak >= max_bit_unknown {
            break;
        }
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            break;
        }
        let wg = week_games[v];
        let can_be_no_tie = idx.home[wg] != team
            && idx.away[wg] != team
            && direct_contenders[idx.home[wg]]
            && direct_contenders[idx.away[wg]];
        for extra_bit in [MASK_TIE, MASK_HOME, MASK_AWAY] {
            if (wide[v] & extra_bit) != 0 {
                continue;
            }
            if wide[v] != MASK_TIE && extra_bit != MASK_TIE && !can_be_no_tie {
                continue;
            }
            let cand_mask = wide[v] | extra_bit;
            if cand_mask == MASK_ANY {
                continue;
            }
            let prev = wide[v];
            let prev_cube = wide.clone();
            wide[v] = extra_bit;
            if is_subsumed_by_unsat(&wide, known_unsat_cubes, 0) {
                wide[v] = cand_mask;
                record_known_unsat(known_unsat_cubes, &wide);
                break;
            }
            if blocked_by_sat(&wide, seen_sat_points, sat_regions) {
                wide[v] = prev;
                continue;
            }
            if let Some(adapted_w) =
                try_fast_sat_probe(&prev_cube, &wide, saved_witnesses, &mut scratch_adapt)
            {
                wide[v] = prev;
                record_min_witness(
                    &adapted_w,
                    seen_sat_points,
                    sat_regions,
                    saved_witnesses,
                    map_solver,
                    map_exhausted,
                    &mut scratch_gen,
                    &mut scratch_adapt,
                );
                continue;
            }
            let rem = deadline
                .map(|dl| dl.saturating_duration_since(Instant::now()))
                .map(|r| r.min(Duration::from_millis(bit_widen_ms)))
                .or(Some(Duration::from_millis(bit_widen_ms)));
            match cegar.solve_cube_widen(&wide, rem) {
                CegarAnswer::Unsat { .. } => {
                    unknown_streak = 0;
                    wide[v] = cand_mask;
                    record_known_unsat(known_unsat_cubes, &wide);
                    break;
                }
                CegarAnswer::Sat {
                    witness_results, ..
                } => {
                    unknown_streak = 0;
                    wide[v] = prev;
                    record_min_witness(
                        &witness_results,
                        seen_sat_points,
                        sat_regions,
                        saved_witnesses,
                        map_solver,
                        map_exhausted,
                        &mut scratch_gen,
                        &mut scratch_adapt,
                    );
                }
                CegarAnswer::Unknown => {
                    unknown_streak += 1;
                    wide[v] = prev;
                }
            }
        }
    }

    wide
}

/// Pushes non-tied conference rivals in `witness_results` away from `team`'s record threshold
/// by flipping post-week open games while preserving `verify_completion == true`.
/// This gives `later_state` maximum point slack so `generalize_witness_region` drops all
/// non-essential Week-W games in a single pass!
#[allow(clippy::too_many_arguments)]
fn relax_post_week_witness(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    post_non_team_open: &[usize],
    witness_results: &mut [Outcome],
    s: &mut SeasonState,
) {
    if post_non_team_open.is_empty() {
        return;
    }
    let g_t = i64::from(idx.scheduled_games_count[team]);
    if g_t == 0 {
        return;
    }

    s.copy_from(baseline);
    for (g, &out) in witness_results.iter().enumerate() {
        if s.result[g] == Outcome::Unplayed && out != Outcome::Unplayed {
            s.apply(idx, g, out, None);
        }
    }
    if !verify_completion(idx, s, rules, team, target, want_make, false, None) {
        return;
    }

    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];
    let t_pts = s.pct_num(team);

    let mut in_post = vec![false; idx.game_ids.len()];
    for &g in post_non_team_open {
        in_post[g] = true;
    }

    // 1. Drain non-essential `== t_pts` and `t_pts - 2` rivals FIRST so pruned division runners-up
    //    never pollute `slack_score`'s SOV objective (`sov_worst`)!
    if want_make {
        drain_non_essential_ties(
            idx,
            s,
            post_non_team_open,
            &in_post,
            rules,
            team,
            g_t,
            t_pts,
            conf,
            own_div,
            target,
            want_make,
            witness_results,
        );
    }

    // Identify rivals that actually enter `StrengthOfVictory` / `StrengthOfSchedule` against `team`.
    let mut trace_init = Vec::new();
    let _ = verify_completion(
        idx,
        s,
        rules,
        team,
        target,
        want_make,
        false,
        Some(&mut trace_init),
    );
    let mut active_sov_mask = 0u64;
    for dec in &trace_init {
        if dec.clubs.contains(team)
            && matches!(
                dec.step,
                DecisionKind::Step(StepId::StrengthOfVictory | StepId::StrengthOfSchedule)
            )
        {
            active_sov_mask |= dec.clubs.0 & !(1u64 << team);
        }
    }

    // 2. Degree-preserving 2-game post-week win/loss SOV swap on active SOV rivals (`KC`, `BUF`, ...)
    //    so rivals beat weak opponents instead of strong opponents before single-game SOV polishing!
    if want_make && active_sov_mask != 0 {
        let quick_sov_diff = |st: &SeasonState| -> i64 {
            let ratio = |c: usize| -> (i64, i64) {
                let mut a = 0i64;
                let mut b = 0i64;
                for o in ClubSet(st.beaten_mask[c]).iter() {
                    let w = i64::from(st.h2h_w[c * MAX_TEAMS + o]);
                    a += w * st.pct_num(o);
                    b += w * st.pct_den(o);
                }
                (a, b.max(1))
            };
            let (tn, td) = ratio(team);
            let mut worst = i64::MAX;
            let mut sum = 0i64;
            for r in ClubSet(active_sov_mask).iter() {
                let (rn, rd) = ratio(r);
                let df = (tn * rd - rn * td) / g_t;
                worst = worst.min(df);
                sum += df;
            }
            120 * worst + 6 * sum
        };
        if let Some(min_pw) = post_non_team_open
            .iter()
            .filter_map(|&g| idx.game_weeks[g])
            .min()
        {
            let t_post_games: Vec<usize> = idx.team_games[team]
                .iter()
                .copied()
                .filter(|&g| {
                    baseline.result[g] == Outcome::Unplayed
                        && idx.game_weeks[g].is_some_and(|w| w >= min_pw)
                })
                .collect();
            for _swp in 0..4 {
                let mut did_swap = false;
                't_swp: for &g_win in &t_post_games {
                    let t_won = (idx.home[g_win] == team && s.result[g_win] == Outcome::HomeWin)
                        || (idx.away[g_win] == team && s.result[g_win] == Outcome::AwayWin);
                    if !t_won {
                        continue;
                    }
                    let opp_lo = idx.opponent(g_win, team);
                    let g_opp_lo = i64::from(idx.scheduled_games_count[opp_lo]);
                    if idx.conf_of[opp_lo] == conf
                        && (s.pct_num(opp_lo) + 2) * g_t >= t_pts * g_opp_lo
                    {
                        continue;
                    }
                    for &g_loss in &t_post_games {
                        if g_loss == g_win
                            || idx.conference_game[g_loss] != idx.conference_game[g_win]
                            || idx.division_game[g_loss] != idx.division_game[g_win]
                        {
                            continue;
                        }
                        let t_lost = (idx.home[g_loss] == team
                            && s.result[g_loss] == Outcome::AwayWin)
                            || (idx.away[g_loss] == team && s.result[g_loss] == Outcome::HomeWin);
                        if !t_lost {
                            continue;
                        }
                        let opp_hi = idx.opponent(g_loss, team);
                        if s.pct_num(opp_hi) <= s.pct_num(opp_lo) + 2 {
                            continue;
                        }
                        let prev_w = s.result[g_win];
                        let prev_l = s.result[g_loss];
                        let flip_w = if idx.home[g_win] == team {
                            Outcome::AwayWin
                        } else {
                            Outcome::HomeWin
                        };
                        let flip_l = if idx.home[g_loss] == team {
                            Outcome::HomeWin
                        } else {
                            Outcome::AwayWin
                        };
                        let before = quick_sov_diff(s);
                        s.unapply(idx, g_win);
                        s.unapply(idx, g_loss);
                        s.apply(idx, g_win, flip_w, None);
                        s.apply(idx, g_loss, flip_l, None);
                        if quick_sov_diff(s) > before
                            && verify_completion(idx, s, rules, team, target, want_make, false, None)
                        {
                            witness_results[g_win] = flip_w;
                            witness_results[g_loss] = flip_l;
                            did_swap = true;
                            break 't_swp;
                        }
                        s.unapply(idx, g_win);
                        s.unapply(idx, g_loss);
                        s.apply(idx, g_win, prev_w, None);
                        s.apply(idx, g_loss, prev_l, None);
                    }
                }
                if !did_swap {
                    break;
                }
            }
        }
        for r in ClubSet(active_sov_mask).iter() {
            let r_div = idx.div_of[r];
            let r_games: Vec<usize> = idx.team_games[r]
                .iter()
                .copied()
                .filter(|&g| in_post[g] && idx.div_of[idx.opponent(g, r)] != r_div)
                .collect();
            for _swp in 0..4 {
                let mut did_swap = false;
                'r_swp: for &g_win in &r_games {
                    let r_won = (idx.home[g_win] == r && s.result[g_win] == Outcome::HomeWin)
                        || (idx.away[g_win] == r && s.result[g_win] == Outcome::AwayWin);
                    if !r_won {
                        continue;
                    }
                    let opp_hi = idx.opponent(g_win, r);
                    let g_opp_hi = i64::from(idx.scheduled_games_count[opp_hi]);
                    if idx.conf_of[opp_hi] == conf
                        && (s.pct_num(opp_hi) + 2) * g_t >= t_pts * g_opp_hi
                    {
                        continue;
                    }
                    for &g_loss in &r_games {
                        if g_loss == g_win
                            || idx.conference_game[g_loss] != idx.conference_game[g_win]
                        {
                            continue;
                        }
                        let r_lost = (idx.home[g_loss] == r
                            && s.result[g_loss] == Outcome::AwayWin)
                            || (idx.away[g_loss] == r && s.result[g_loss] == Outcome::HomeWin);
                        if !r_lost {
                            continue;
                        }
                        let opp_lo = idx.opponent(g_loss, r);
                        if s.pct_num(opp_hi) <= s.pct_num(opp_lo) + 2 {
                            continue;
                        }
                        let prev_w = s.result[g_win];
                        let prev_l = s.result[g_loss];
                        let flip_w = if idx.home[g_win] == r {
                            Outcome::AwayWin
                        } else {
                            Outcome::HomeWin
                        };
                        let flip_l = if idx.home[g_loss] == r {
                            Outcome::HomeWin
                        } else {
                            Outcome::AwayWin
                        };
                        let before = quick_sov_diff(s);
                        s.unapply(idx, g_win);
                        s.unapply(idx, g_loss);
                        s.apply(idx, g_win, flip_w, None);
                        s.apply(idx, g_loss, flip_l, None);
                        if quick_sov_diff(s) > before
                            && verify_completion(idx, s, rules, team, target, want_make, false, None)
                        {
                            witness_results[g_win] = flip_w;
                            witness_results[g_loss] = flip_l;
                            did_swap = true;
                            break 'r_swp;
                        }
                        s.unapply(idx, g_win);
                        s.unapply(idx, g_loss);
                        s.apply(idx, g_win, prev_w, None);
                        s.apply(idx, g_loss, prev_l, None);
                    }
                }
                if !did_swap {
                    break;
                }
            }
        }
    }

    let sov_ratio = |st: &SeasonState, c: usize| -> (i64, i64) {
        let mut a = 0i64;
        let mut b = 0i64;
        for o in ClubSet(st.beaten_mask[c]).iter() {
            let w = i64::from(st.h2h_w[c * MAX_TEAMS + o]);
            a += w * st.pct_num(o);
            b += w * st.pct_den(o);
        }
        (a, b.max(1))
    };

    let sos_ratio = |st: &SeasonState, c: usize| -> (i64, i64) {
        let mut a = 0i64;
        let mut b = 0i64;
        for o in ClubSet(st.played_opp_mask[c]).iter() {
            let w = i64::from(st.played_opp_count[c * MAX_TEAMS + o]);
            a += w * st.pct_num(o);
            b += w * st.pct_den(o);
        }
        (a, b.max(1))
    };

    let slack_score = |st: &SeasonState| -> i64 {
        let mut sc = 0i64;
        let mut t_sov_cached: Option<(i64, i64)> = None;
        let mut t_sos_cached: Option<(i64, i64)> = None;
        let mut sov_worst = i64::MAX;
        let mut sov_best = i64::MIN;
        let mut sov_sum = 0i64;
        let mut sos_worst = i64::MAX;
        let mut sos_best = i64::MIN;
        let mut sos_sum = 0i64;
        let mut sov_tied_cnt = 0usize;
        for r in idx.conf_teams[conf].iter() {
            if r == team || (target == ClinchTarget::Division && idx.div_of[r] != own_div) {
                continue;
            }
            let g_r = i64::from(idx.scheduled_games_count[r]);
            let d = st.pct_num(r) * g_t - t_pts * g_r;
            if want_make {
                // Strictly prefer `d < 0` (`>= +100_000`) over `d == 0` (`<= +45_000`), while keeping
                // the step between `d = -2 * g_t` and `d < -2 * g_t` small (`+500`) so `team`'s beaten
                // opponents (`18` pts) never sacrifice SOV wins just to drop to `16` pts!
                if d < 0 {
                    sc += 100_000;
                    if d <= -4 * g_t && (st.beaten_mask[team] & (1u64 << r)) == 0 {
                        sc += 1_500;
                    } else if d < -2 * g_t {
                        sc += 500;
                    } else if d < -g_t {
                        sc += 200;
                    }
                    sc += ((-d) / g_t).min(16);
                } else if d > 0 {
                    sc += 80_000;
                    if d > 2 * g_t {
                        sc += 500;
                    }
                    sc += (d / g_t).min(12);
                } else if active_sov_mask == 0 || (active_sov_mask & (1u64 << r)) != 0 {
                    let (tn, td) = *t_sov_cached.get_or_insert_with(|| sov_ratio(st, team));
                    let (rn, rd) = sov_ratio(st, r);
                    let diff = (tn * rd - rn * td) / g_t;
                    sov_worst = sov_worst.min(diff);
                    sov_sum += diff;
                    let (tsn, tsd) = *t_sos_cached.get_or_insert_with(|| sos_ratio(st, team));
                    let (rsn, rsd) = sos_ratio(st, r);
                    let sdiff = (tsn * rsd - rsn * tsd) / g_t;
                    sos_worst = sos_worst.min(sdiff);
                    sos_sum += sdiff;
                    sov_tied_cnt += 1;
                }
            } else {
                // `want_make = false`: strictly prefer `d > 0` (`>= +100_000`) over `d == 0` (`<= +45_000`),
                // while maximizing SOV + SOS margin for any rival forced to remain tied (`d == 0`).
                if d > 0 {
                    sc += 100_000;
                    if d > 2 * g_t {
                        sc += 500;
                    } else if d > g_t {
                        sc += 200;
                    }
                    sc += (d / g_t).min(16);
                } else if d < 0 {
                    sc += 40_000;
                    if d < -2 * g_t {
                        sc += 300;
                    }
                } else {
                    let (tn, td) = *t_sov_cached.get_or_insert_with(|| sov_ratio(st, team));
                    let (rn, rd) = sov_ratio(st, r);
                    let diff = (rn * td - tn * rd) / g_t;
                    sov_best = sov_best.max(diff);
                    sov_sum += diff;
                    let (tsn, tsd) = *t_sos_cached.get_or_insert_with(|| sos_ratio(st, team));
                    let (rsn, rsd) = sos_ratio(st, r);
                    let sdiff = (rsn * tsd - tsn * rsd) / g_t;
                    sos_best = sos_best.max(sdiff);
                    sos_sum += sdiff;
                    sov_tied_cnt += 1;
                }
            }
        }
        if sov_tied_cnt > 0 {
            let raw_sov = if want_make {
                120 * sov_worst + 6 * sov_sum + 12 * sos_worst + sos_sum
            } else {
                120 * sov_best + 6 * sov_sum + 12 * sos_best + sos_sum
            };
            sc += raw_sov.clamp(-45_000, 45_000);
        }
        sc
    };

    let mut ooc_w = [0i32; MAX_TEAMS];
    let mut ooc_l = [0i32; MAX_TEAMS];
    for &g in post_non_team_open {
        let h = idx.home[g];
        let a = idx.away[g];
        if idx.conf_of[h] != conf && idx.conf_of[a] != conf {
            match s.result[g] {
                Outcome::HomeWin => {
                    ooc_w[h] += 1;
                    ooc_l[a] += 1;
                }
                Outcome::AwayWin => {
                    ooc_w[a] += 1;
                    ooc_l[h] += 1;
                }
                _ => {}
            }
        }
    }

    let mut cur_sc = slack_score(s);
    for _pass in 0..3 {
        let mut improved = false;
        let mut sov_rel_mask = s.beaten_mask[team] | s.played_opp_mask[team];
        for r in idx.conf_teams[conf].iter() {
            if r != team {
                let g_r = i64::from(idx.scheduled_games_count[r]);
                if s.pct_num(r) * g_t == t_pts * g_r {
                    sov_rel_mask |= s.beaten_mask[r] | s.played_opp_mask[r];
                }
            }
        }
        for &g in post_non_team_open {
            let h = idx.home[g];
            let a = idx.away[g];
            let is_ooc = idx.conf_of[h] != conf && idx.conf_of[a] != conf;
            let touches_sov = (sov_rel_mask & ((1u64 << h) | (1u64 << a))) != 0;
            if is_ooc && !touches_sov {
                continue;
            }
            let prev = s.result[g];
            let mut best_out = prev;
            let mut best_sc = cur_sc;

            s.unapply(idx, g);
            for cand_out in [Outcome::HomeWin, Outcome::AwayWin] {
                if cand_out == prev {
                    continue;
                }
                // Preserve >= 1 intra-other-conference win and loss per club so out-of-conference
                // post-week flow paths remain strongly connected for region generalization & witness repair!
                if is_ooc {
                    if prev == Outcome::HomeWin && cand_out == Outcome::AwayWin
                        && (ooc_w[h] <= 1 || ooc_l[a] <= 1)
                    {
                        continue;
                    }
                    if prev == Outcome::AwayWin && cand_out == Outcome::HomeWin
                        && (ooc_w[a] <= 1 || ooc_l[h] <= 1)
                    {
                        continue;
                    }
                }
                s.apply(idx, g, cand_out, None);
                let cand_sc = slack_score(s);
                if cand_sc > best_sc
                    && verify_completion(idx, s, rules, team, target, want_make, false, None)
                {
                    best_sc = cand_sc;
                    best_out = cand_out;
                }
                s.unapply(idx, g);
            }
            s.apply(idx, g, best_out, None);
            if best_out != prev {
                if is_ooc {
                    match prev {
                        Outcome::HomeWin => {
                            ooc_w[h] -= 1;
                            ooc_l[a] -= 1;
                        }
                        Outcome::AwayWin => {
                            ooc_w[a] -= 1;
                            ooc_l[h] -= 1;
                        }
                        _ => {}
                    }
                    match best_out {
                        Outcome::HomeWin => {
                            ooc_w[h] += 1;
                            ooc_l[a] += 1;
                        }
                        Outcome::AwayWin => {
                            ooc_w[a] += 1;
                            ooc_l[h] += 1;
                        }
                        _ => {}
                    }
                }
                witness_results[g] = best_out;
                cur_sc = best_sc;
                improved = true;
            }
        }
        if !improved {
            break;
        }
    }

    if want_make {
        drain_non_essential_ties(
            idx,
            s,
            post_non_team_open,
            &in_post,
            rules,
            team,
            g_t,
            t_pts,
            conf,
            own_div,
            target,
            want_make,
            witness_results,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn drain_club_set_below_team(
    idx: &SeasonIndex,
    trial: &mut SeasonState,
    in_post: &[bool],
    club_mask: u64,
    team: usize,
    g_t: i64,
    t_pts: i64,
    conf: usize,
    own_div: usize,
    target: ClinchTarget,
) -> bool {
    for _iter in 0..16 {
        let mut need_r0: Option<usize> = None;
        for c in ClubSet(club_mask).iter() {
            let g_c = i64::from(idx.scheduled_games_count[c]);
            if trial.pct_num(c) * g_t >= t_pts * g_c {
                need_r0 = Some(c);
                break;
            }
        }
        let Some(r0) = need_r0 else {
            return true;
        };

        let mut visited: u64 = (1u64 << r0) | (1u64 << team);
        let mut queue = [0usize; MAX_TEAMS];
        let (mut q_head, mut q_tail) = (0usize, 1usize);
        queue[0] = r0;
        let mut parent_u = [0usize; MAX_TEAMS];
        let mut parent_g = [0usize; MAX_TEAMS];
        let mut parent_out = [Outcome::HomeWin; MAX_TEAMS];
        let mut found_sink: Option<usize> = None;

        'dbfs: while q_head < q_tail {
            let u = queue[q_head];
            q_head += 1;
            for &g in &idx.team_games[u] {
                if !in_post[g] {
                    continue;
                }
                let v = idx.opponent(g, u);
                if (visited & (1u64 << v)) != 0 {
                    continue;
                }
                let u_home = idx.home[g] == u;
                let hp = trial.result[g].home_points();
                let u_pts = if u_home { hp } else { 2 - hp };
                if u_pts == 0 || (u != r0 && u_pts < 2) {
                    continue;
                }
                let new_out = if u_home {
                    Outcome::AwayWin
                } else {
                    Outcome::HomeWin
                };
                let v_sink = idx.conf_of[v] != conf
                    || (target == ClinchTarget::Division && idx.div_of[v] != own_div)
                    || (trial.pct_num(v) + i64::from(u_pts)) * g_t
                        < t_pts * i64::from(idx.scheduled_games_count[v]);
                parent_u[v] = u;
                parent_g[v] = g;
                parent_out[v] = new_out;
                visited |= 1u64 << v;
                if v_sink {
                    found_sink = Some(v);
                    break 'dbfs;
                }
                if u_pts == 2 {
                    queue[q_tail] = v;
                    q_tail += 1;
                }
            }
        }
        let Some(mut cur) = found_sink else {
            return false;
        };
        while cur != r0 {
            let g = parent_g[cur];
            trial.unapply(idx, g);
            trial.apply(idx, g, parent_out[cur], None);
            cur = parent_u[cur];
        }
    }
    ClubSet(club_mask).iter().all(|c| {
        let g_c = i64::from(idx.scheduled_games_count[c]);
        trial.pct_num(c) * g_t < t_pts * g_c
    })
}

#[allow(clippy::too_many_arguments)]
fn drain_non_essential_ties(
    idx: &SeasonIndex,
    s: &mut SeasonState,
    post_non_team_open: &[usize],
    in_post: &[bool],
    rules: &RulesModule,
    team: usize,
    g_t: i64,
    t_pts: i64,
    conf: usize,
    own_div: usize,
    target: ClinchTarget,
    want_make: bool,
    witness_results: &mut [Outcome],
) {
    let try_mask = |mask: u64, st: &mut SeasonState, wr: &mut [Outcome]| -> bool {
        if mask == 0 {
            return false;
        }
        let mut trial = st.clone();
        if !drain_club_set_below_team(
            idx, &mut trial, in_post, mask, team, g_t, t_pts, conf, own_div, target,
        ) {
            return false;
        }
        let ok = verify_completion(idx, &trial, rules, team, target, want_make, false, None);
        if ok {
            *st = trial;
            for &g in post_non_team_open {
                wr[g] = st.result[g];
            }
        }
        ok
    };

    if target != ClinchTarget::Division {
        for &d in &idx.divs_of_conf[conf] {
            if d == own_div {
                continue;
            }
            let mut div_mask = 0u64;
            for c in idx.div_teams[d].iter() {
                let g_c = i64::from(idx.scheduled_games_count[c]);
                if s.pct_num(c) * g_t >= t_pts * g_c {
                    div_mask |= 1u64 << c;
                }
            }
            if div_mask.count_ones() >= 2 && !try_mask(div_mask, s, witness_results) {
                for keep in ClubSet(div_mask).iter() {
                    if try_mask(div_mask & !(1u64 << keep), s, witness_results) {
                        break;
                    }
                }
            }
        }
    }

    for r0 in idx.conf_teams[conf].iter() {
        if r0 == team || (target == ClinchTarget::Division && idx.div_of[r0] != own_div) {
            continue;
        }
        let g_r0 = i64::from(idx.scheduled_games_count[r0]);
        if s.pct_num(r0) * g_t >= t_pts * g_r0 {
            let _ = try_mask(1u64 << r0, s, witness_results);
        }
    }

    // Second pass: push non-`beaten_by_team` rivals sitting at `t_pts - 2 .. t_pts - 1` (e.g. `18` pts when `t_pts = 20`)
    // down to `<= t_pts - 4` (`16` pts) via multi-hop paths into deep `< t_pts - 2` sinks or OOC clubs,
    // so relaxing their Week-W game (`+2` pts) keeps `16 + 2 = 18 < 20` completely out of `crossing`!
    for r0 in idx.conf_teams[conf].iter() {
        if r0 == team
            || (target == ClinchTarget::Division && idx.div_of[r0] != own_div)
            || (s.beaten_mask[team] & (1u64 << r0)) != 0
        {
            continue;
        }
        let g_r0 = i64::from(idx.scheduled_games_count[r0]);
        let d0 = s.pct_num(r0) * g_t - t_pts * g_r0;
        if d0 >= 0 || d0 < -2 * g_t {
            continue;
        }
        let mut trial = s.clone();
        let mut visited: u64 = (1u64 << r0) | (1u64 << team) | s.beaten_mask[team];
        let mut queue = [0usize; MAX_TEAMS];
        let (mut qh, mut qt) = (0usize, 1usize);
        queue[0] = r0;
        let mut pu = [0usize; MAX_TEAMS];
        let mut pg = [0usize; MAX_TEAMS];
        let mut po = [Outcome::HomeWin; MAX_TEAMS];
        let mut found_sink: Option<usize> = None;

        'sbfs: while qh < qt {
            let u = queue[qh];
            qh += 1;
            for &g in &idx.team_games[u] {
                if !in_post[g] {
                    continue;
                }
                let v = idx.opponent(g, u);
                if (visited & (1u64 << v)) != 0 {
                    continue;
                }
                let u_home = idx.home[g] == u;
                let hp = trial.result[g].home_points();
                let u_pts = if u_home { hp } else { 2 - hp };
                if u_pts < 2 {
                    continue;
                }
                let g_v = i64::from(idx.scheduled_games_count[v]);
                // Never push an existing `== t_pts` rescuer over `t_pts` even transiently without an outgoing edge;
                // intermediate `v` must be strictly `< t_pts`.
                if idx.conf_of[v] == conf && trial.pct_num(v) * g_t >= t_pts * g_v {
                    continue;
                }
                let new_out = if u_home {
                    Outcome::AwayWin
                } else {
                    Outcome::HomeWin
                };
                let v_sink = idx.conf_of[v] != conf
                    || (target == ClinchTarget::Division && idx.div_of[v] != own_div)
                    || (idx.conf_of[v] == conf
                        && (trial.pct_num(v) + 2) * g_t < t_pts * g_v - 2 * g_t);
                pu[v] = u;
                pg[v] = g;
                po[v] = new_out;
                visited |= 1u64 << v;
                if v_sink {
                    found_sink = Some(v);
                    break 'sbfs;
                }
                if idx.conf_of[v] == conf {
                    queue[qt] = v;
                    qt += 1;
                }
            }
        }
        if let Some(mut cur) = found_sink {
            while cur != r0 {
                let g = pg[cur];
                trial.unapply(idx, g);
                trial.apply(idx, g, po[cur], None);
                cur = pu[cur];
            }
            if verify_completion(idx, &trial, rules, team, target, want_make, false, None) {
                *s = trial;
                for &g in post_non_team_open {
                    witness_results[g] = s.result[g];
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn generalize_witness_region(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    weights: &[i32],
    point_cube: &[u8],
    raw_witness_results: &[Outcome],
    pre_relaxed_witness: Option<&[Outcome]>,
    max_portfolio_combos: usize,
    scratch: &mut SeasonState,
) -> Cube {
    let w = week_games.len();
    let mut in_week = vec![false; idx.game_ids.len()];
    for &wg in week_games {
        in_week[wg] = true;
    }

    let post_non_team_open: Vec<usize> = (0..idx.game_ids.len())
        .filter(|&g| {
            baseline.result[g] == Outcome::Unplayed
                && !in_week[g]
                && idx.home[g] != team
                && idx.away[g] != team
        })
        .collect();
    let mut raw_later = baseline.clone();
    for g in 0..idx.game_ids.len() {
        if raw_later.result[g] == Outcome::Unplayed && !in_week[g] {
            raw_later.apply(idx, g, raw_witness_results[g], None);
        }
    }

    let owned_relaxed: Vec<Outcome>;
    let witness_results: &[Outcome] = if let Some(rel) = pre_relaxed_witness {
        rel
    } else {
        let mut tmp = raw_witness_results.to_vec();
        relax_post_week_witness(
            idx,
            baseline,
            rules,
            team,
            target,
            want_make,
            &post_non_team_open,
            &mut tmp,
            scratch,
        );
        owned_relaxed = tmp;
        owned_relaxed.as_slice()
    };

    scratch.copy_from(baseline);
    for g in 0..idx.game_ids.len() {
        if scratch.result[g] == Outcome::Unplayed && !in_week[g] {
            scratch.apply(idx, g, witness_results[g], None);
        }
    }

    let all_any = vec![MASK_ANY; w];
    if later_state_holds_for_region(
        idx,
        scratch,
        rules,
        team,
        target,
        want_make,
        week_games,
        &all_any,
        4_096,
        Some(Instant::now() + Duration::from_millis(12)),
    ) || later_state_holds_for_region(
        idx,
        &raw_later,
        rules,
        team,
        target,
        want_make,
        week_games,
        &all_any,
        4_096,
        Some(Instant::now() + Duration::from_millis(12)),
    ) {
        return all_any;
    }

    let mut full_witness = scratch.clone();
    for &wg in week_games {
        full_witness.apply(idx, wg, witness_results[wg], None);
    }
    if !verify_completion(
        idx,
        &full_witness,
        rules,
        team,
        target,
        want_make,
        false,
        None,
    ) {
        return point_cube.to_vec();
    }

    let mut portfolio: Vec<SeasonState> = vec![scratch.clone()];
    let mut region = point_cube.to_vec();

    // Bulk-drop out-of-conference (`weights == 0`) and non-level conference (`weights <= 1`) games first (`scenarios.ts:556-562`)!
    for max_w in [0i32, 1i32] {
        let mut fewer = region.clone();
        let mut changed = false;
        for v in 0..w {
            if weights[v] <= max_w && fewer[v] != MASK_ANY {
                fewer[v] = MASK_ANY;
                changed = true;
            }
        }
        if changed
            && (later_state_holds_for_region(
                idx,
                &portfolio[0],
                rules,
                team,
                target,
                want_make,
                week_games,
                &fewer,
                8_192,
                Some(Instant::now() + Duration::from_millis(15)),
            ) || later_state_holds_for_region(
                idx,
                &raw_later,
                rules,
                team,
                target,
                want_make,
                week_games,
                &fewer,
                8_192,
                Some(Instant::now() + Duration::from_millis(15)),
            ))
        {
            region = fewer;
        }
    }

    let mut order: Vec<usize> = (0..w).filter(|&v| region[v] != MASK_ANY).collect();
    order.sort_by(|&a, &b| weights[a].cmp(&weights[b]).then_with(|| b.cmp(&a)));

    for v in order {
        let prev = region[v];
        region[v] = MASK_ANY;
        let w_ok = region_holds_in_witness(
            idx,
            &portfolio[0],
            &post_non_team_open,
            rules,
            team,
            target,
            want_make,
            week_games,
            witness_results,
            &region,
        ) || later_state_holds_for_region(
            idx,
            &raw_later,
            rules,
            team,
            target,
            want_make,
            week_games,
            &region,
            4_096,
            Some(Instant::now() + Duration::from_millis(10)),
        );
        let p_ok = !w_ok
            && !post_non_team_open.is_empty()
            && region_holds_in_portfolio(
                idx,
                baseline,
                &mut portfolio,
                &raw_later,
                &post_non_team_open,
                rules,
                team,
                target,
                want_make,
                week_games,
                witness_results,
                &region,
                max_portfolio_combos,
            );
        if w_ok || p_ok {
            continue;
        }
        region[v] = prev;

        for bit in [MASK_TIE, MASK_HOME, MASK_AWAY] {
            if (region[v] & bit) != 0 {
                continue;
            }
            region[v] = prev | bit;
            if region_holds_in_witness(
                idx,
                &portfolio[0],
                &post_non_team_open,
                rules,
                team,
                target,
                want_make,
                week_games,
                witness_results,
                &region,
            ) || (!post_non_team_open.is_empty()
                && region_holds_in_portfolio(
                    idx,
                    baseline,
                    &mut portfolio,
                    &raw_later,
                    &post_non_team_open,
                    rules,
                    team,
                    target,
                    want_make,
                    week_games,
                    witness_results,
                    &region,
                    max_portfolio_combos,
                ))
            {
                break;
            }
            region[v] = prev;
        }
    }

    region
}

const MAX_PORTFOLIO_STATES: usize = 32;

#[allow(clippy::too_many_arguments)]
fn region_holds_in_portfolio(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    portfolio: &mut Vec<SeasonState>,
    alt_later: &SeasonState,
    post_non_team_open: &[usize],
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    witness_results: &[Outcome],
    region: &[u8],
    max_direct_combos: usize,
) -> bool {
    let g_t = i64::from(idx.scheduled_games_count[team]);
    if g_t == 0 || portfolio.is_empty() {
        return false;
    }

    let mut min_add = [0i64; MAX_TEAMS];
    let mut max_add = [0i64; MAX_TEAMS];
    for (v, &wg) in week_games.iter().enumerate() {
        let m = region[v];
        let h = idx.home[wg];
        let a = idx.away[wg];
        let mut h_lo = 2i64;
        let mut h_hi = 0i64;
        let mut a_lo = 2i64;
        let mut a_hi = 0i64;
        if (m & MASK_HOME) != 0 {
            h_lo = h_lo.min(2);
            h_hi = h_hi.max(2);
            a_lo = a_lo.min(0);
            a_hi = a_hi.max(0);
        }
        if (m & MASK_AWAY) != 0 {
            h_lo = h_lo.min(0);
            h_hi = h_hi.max(0);
            a_lo = a_lo.min(2);
            a_hi = a_hi.max(2);
        }
        if (m & MASK_TIE) != 0 {
            h_lo = h_lo.min(1);
            h_hi = h_hi.max(1);
            a_lo = a_lo.min(1);
            a_hi = a_hi.max(1);
        }
        min_add[h] += h_lo;
        max_add[h] += h_hi;
        min_add[a] += a_lo;
        max_add[a] += a_hi;
    }

    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];
    let t_lo = portfolio[0].pct_num(team) + min_add[team];
    let t_hi = portfolio[0].pct_num(team) + max_add[team];
    let w = week_games.len();
    let mut in_week = vec![false; idx.game_ids.len()];
    for &wg in week_games {
        in_week[wg] = true;
    }
    let mut ref_full = portfolio[0].clone();
    for &wg in week_games {
        ref_full.apply(idx, wg, witness_results[wg], None);
    }
    let mut target_pts = [0i64; MAX_TEAMS];
    let mut target_cpts = [0i64; MAX_TEAMS];
    for c in 0..idx.n {
        target_pts[c] = ref_full.pct_num(c);
        target_cpts[c] = 2 * i64::from(ref_full.cw[c]) + i64::from(ref_full.ct[c]);
    }
    let mut alt_pts = [0i64; MAX_TEAMS];
    let mut alt_cpts = [0i64; MAX_TEAMS];
    {
        let mut alt_full = alt_later.clone();
        for &wg in week_games {
            alt_full.apply(idx, wg, witness_results[wg], None);
        }
        for c in 0..idx.n {
            alt_pts[c] = alt_full.pct_num(c);
            alt_cpts[c] = 2 * i64::from(alt_full.cw[c]) + i64::from(alt_full.ct[c]);
        }
    }
    let mut forced_vary = vec![false; w];

    'restart: loop {
        let mut crossing = ClubSet::singleton(team);
        for st in portfolio.iter() {
            for i in idx.conf_teams[conf].iter() {
                if i == team || (target == ClinchTarget::Division && idx.div_of[i] != own_div) {
                    continue;
                }
                let g_i = i64::from(idx.scheduled_games_count[i]);
                let i_lo = st.pct_num(i) + min_add[i];
                let i_hi = st.pct_num(i) + max_add[i];
                if i_lo * g_t <= t_hi * g_i && i_hi * g_t >= t_lo * g_i {
                    crossing.insert(i);
                }
            }
        }

        let mut vary_direct = vec![false; w];
        let mut sweep_masks = region.to_vec();
        let mut full_sov_vary = vec![false; w];
        let mut direct_combos = 1usize;
        for (v, &wg) in week_games.iter().enumerate() {
            let sm = if forced_vary[v] {
                region[v]
            } else {
                collapse_below_tie_mask(
                    idx,
                    portfolio,
                    team,
                    g_t,
                    conf,
                    own_div,
                    target,
                    t_lo,
                    &max_add,
                    wg,
                    region[v],
                )
            };
            sweep_masks[v] = sm;
            let cnt = allowed_count(sm) as usize;
            if cnt > 1
                && (forced_vary[v]
                    || crossing.contains(idx.home[wg])
                    || crossing.contains(idx.away[wg]))
            {
                vary_direct[v] = true;
                full_sov_vary[v] = sm == region[v];
                direct_combos = direct_combos.saturating_mul(cnt);
            } else if allowed_count(region[v]) > 1
                && (crossing.contains(idx.home[wg]) || crossing.contains(idx.away[wg]))
            {
                // Collapsed down to 1 outcome (e.g. `{AwayWin, Tie}` -> `AwayWin`); check SOV over full `region[v]`!
                full_sov_vary[v] = false;
            }
        }
        if direct_combos > max_direct_combos
            || direct_combos.saturating_mul(portfolio.len().max(1)) > max_direct_combos * 4
        {
            return false;
        }

        let mut cur_week: Vec<Outcome> = (0..w)
            .map(|v| representative_outcome(sweep_masks[v], witness_results[week_games[v]]))
            .collect();
        let mut work_states: Vec<SeasonState> = portfolio
            .iter()
            .map(|st| {
                let mut ws = st.clone();
                for (v, &wg) in week_games.iter().enumerate() {
                    if !vary_direct[v] {
                        ws.apply(idx, wg, cur_week[v], None);
                    }
                }
                ws
            })
            .collect();
        let mut ws_absorbed: Vec<Vec<bool>> = work_states
            .iter()
            .map(|ws| {
                compute_edge_disjoint_out_of_conf_absorbers(
                    idx,
                    ws,
                    post_non_team_open,
                    conf,
                    week_games,
                    region,
                    &full_sov_vary,
                )
            })
            .collect();

        enum SweepOutcome {
            Ok,
            Fail,
            RestartCrossing,
            PromoteSovVar(usize),
        }

        struct PortCtx<'a> {
            idx: &'a SeasonIndex,
            baseline: &'a SeasonState,
            in_week: &'a [bool],
            post_non_team_open: &'a [usize],
            rules: &'a RulesModule,
            team: usize,
            g_t: i64,
            conf: usize,
            own_div: usize,
            t_lo: i64,
            t_hi: i64,
            min_add: &'a [i64; MAX_TEAMS],
            max_add: &'a [i64; MAX_TEAMS],
            target_pts: &'a [i64; MAX_TEAMS],
            target_cpts: &'a [i64; MAX_TEAMS],
            alt_later: &'a SeasonState,
            alt_pts: &'a [i64; MAX_TEAMS],
            alt_cpts: &'a [i64; MAX_TEAMS],
            crossing: ClubSet,
            target: ClinchTarget,
            want_make: bool,
            week_games: &'a [usize],
            region: &'a [u8],
            sweep_masks: &'a [u8],
            vary_direct: &'a [bool],
            full_sov_vary: &'a [bool],
            direct_combos: usize,
            trace_buf: Vec<StepDecision>,
            relax_scratch: SeasonState,
        }

        fn sweep_rec(
            ctx: &mut PortCtx<'_>,
            portfolio: &mut Vec<SeasonState>,
            work_states: &mut Vec<SeasonState>,
            ws_absorbed: &mut Vec<Vec<bool>>,
            cur_week: &mut [Outcome],
            pos: usize,
        ) -> SweepOutcome {
            if pos == ctx.week_games.len() {
                let mut verified_sov_split: Option<usize> = None;
                let mut worst_non_varied: Option<SeasonState> = None;
                for (ws_idx, ws) in work_states.iter().enumerate() {
                    ctx.trace_buf.clear();
                    if verify_completion(
                        ctx.idx,
                        ws,
                        ctx.rules,
                        ctx.team,
                        ctx.target,
                        ctx.want_make,
                        false,
                        Some(&mut ctx.trace_buf),
                    ) {
                        if sov_sos_invariant_across_non_varied(
                            ctx.idx,
                            ws,
                            ctx.week_games,
                            ctx.region,
                            ctx.full_sov_vary,
                            &ws_absorbed[ws_idx],
                            &ctx.trace_buf,
                        ) {
                            return SweepOutcome::Ok;
                        }
                        if worst_non_varied.is_none() {
                            worst_non_varied = build_worst_non_varied_state(
                                ctx.idx,
                                ws,
                                ctx.post_non_team_open,
                                ctx.conf,
                                ctx.week_games,
                                ctx.region,
                                ctx.vary_direct,
                                &ctx.trace_buf,
                            );
                        }
                        if verified_sov_split.is_none() {
                            verified_sov_split = pick_critical_non_varied_sov_game(
                                ctx.idx,
                                ws,
                                ctx.post_non_team_open,
                                ctx.conf,
                                ctx.week_games,
                                ctx.region,
                                ctx.vary_direct,
                                &ctx.trace_buf,
                            );
                        }
                    }
                }

                if let Some(v_sov) = verified_sov_split {
                    let mult = allowed_count(ctx.region[v_sov]) as usize;
                    if ctx.direct_combos.saturating_mul(mult) <= 243 {
                        return SweepOutcome::PromoteSovVar(v_sov);
                    }
                }

                let promote_fallback = |v_opt: Option<usize>, dc: usize, reg: &[u8]| -> SweepOutcome {
                    if let Some(v_sov) = v_opt {
                        let mult = allowed_count(reg[v_sov]) as usize;
                        if dc.saturating_mul(mult) <= 2_187 {
                            return SweepOutcome::PromoteSovVar(v_sov);
                        }
                    }
                    SweepOutcome::Fail
                };

                if ctx.post_non_team_open.is_empty() {
                    return promote_fallback(verified_sov_split, ctx.direct_combos, ctx.region);
                }

                let repair_seed = worst_non_varied.as_ref().unwrap_or(&work_states[0]);
                let mut repaired = repair_later_state_for_leaf(
                    ctx.idx,
                    repair_seed,
                    ctx.post_non_team_open,
                    ctx.rules,
                    ctx.team,
                    ctx.g_t,
                    ctx.conf,
                    ctx.own_div,
                    ctx.target,
                    ctx.want_make,
                    ctx.target_pts,
                    Some(ctx.target_cpts),
                );
                if repaired.is_none() {
                    let mut alt_seed = ctx.alt_later.clone();
                    if let Some(ref wnv) = worst_non_varied {
                        for &wg in ctx.week_games {
                            alt_seed.apply(ctx.idx, wg, wnv.result[wg], None);
                        }
                    } else {
                        for (v, &wg) in ctx.week_games.iter().enumerate() {
                            alt_seed.apply(ctx.idx, wg, cur_week[v], None);
                        }
                    }
                    repaired = repair_later_state_for_leaf(
                        ctx.idx,
                        &alt_seed,
                        ctx.post_non_team_open,
                        ctx.rules,
                        ctx.team,
                        ctx.g_t,
                        ctx.conf,
                        ctx.own_div,
                        ctx.target,
                        ctx.want_make,
                        ctx.alt_pts,
                        Some(ctx.alt_cpts),
                    );
                }
                let Some(mut full_res) = repaired else {
                    return promote_fallback(verified_sov_split, ctx.direct_combos, ctx.region);
                };
                if portfolio.len() < 4 {
                    relax_post_week_witness(
                        ctx.idx,
                        ctx.baseline,
                        ctx.rules,
                        ctx.team,
                        ctx.target,
                        ctx.want_make,
                        ctx.post_non_team_open,
                        &mut full_res,
                        &mut ctx.relax_scratch,
                    );
                }

                let mut new_later = ctx.baseline.clone();
                for g in 0..ctx.idx.game_ids.len() {
                    if new_later.result[g] == Outcome::Unplayed && !ctx.in_week[g] {
                        new_later.apply(ctx.idx, g, full_res[g], None);
                    }
                }
                let mut new_ws = new_later.clone();
                for (v, &wg) in ctx.week_games.iter().enumerate() {
                    new_ws.apply(ctx.idx, wg, cur_week[v], None);
                }
                ctx.trace_buf.clear();
                if !verify_completion(
                    ctx.idx,
                    &new_ws,
                    ctx.rules,
                    ctx.team,
                    ctx.target,
                    ctx.want_make,
                    false,
                    Some(&mut ctx.trace_buf),
                ) {
                    return promote_fallback(verified_sov_split, ctx.direct_combos, ctx.region);
                }

                // Did `new_later` introduce any new club into `crossing` or invalidate a collapsed Tie?
                let mut expanded = false;
                for i in ctx.idx.conf_teams[ctx.conf].iter() {
                    if i == ctx.team
                        || ctx.crossing.contains(i)
                        || (ctx.target == ClinchTarget::Division
                            && ctx.idx.div_of[i] != ctx.own_div)
                    {
                        continue;
                    }
                    let g_i = i64::from(ctx.idx.scheduled_games_count[i]);
                    let i_lo = new_later.pct_num(i) + ctx.min_add[i];
                    let i_hi = new_later.pct_num(i) + ctx.max_add[i];
                    if i_lo * ctx.g_t <= ctx.t_hi * g_i && i_hi * ctx.g_t >= ctx.t_lo * g_i {
                        expanded = true;
                        break;
                    }
                }
                if !expanded {
                    let single_slice = std::slice::from_ref(&new_later);
                    for (v, &wg) in ctx.week_games.iter().enumerate() {
                        if ctx.sweep_masks[v] != ctx.region[v] {
                            let sm_new = collapse_below_tie_mask(
                                ctx.idx,
                                single_slice,
                                ctx.team,
                                ctx.g_t,
                                ctx.conf,
                                ctx.own_div,
                                ctx.target,
                                ctx.t_lo,
                                ctx.max_add,
                                wg,
                                ctx.region[v],
                            );
                            if (ctx.sweep_masks[v] & sm_new) != sm_new {
                                expanded = true;
                                break;
                            }
                        }
                    }
                }
                if expanded {
                    if portfolio.len() >= MAX_PORTFOLIO_STATES {
                        return promote_fallback(verified_sov_split, ctx.direct_combos, ctx.region);
                    }
                    portfolio.push(new_later);
                    return SweepOutcome::RestartCrossing;
                }
                let new_abs = compute_edge_disjoint_out_of_conf_absorbers(
                    ctx.idx,
                    &new_ws,
                    ctx.post_non_team_open,
                    ctx.conf,
                    ctx.week_games,
                    ctx.region,
                    ctx.full_sov_vary,
                );
                if !sov_sos_invariant_across_non_varied(
                    ctx.idx,
                    &new_ws,
                    ctx.week_games,
                    ctx.region,
                    ctx.full_sov_vary,
                    &new_abs,
                    &ctx.trace_buf,
                ) {
                    if let Some(v_sov) = pick_critical_non_varied_sov_game(
                        ctx.idx,
                        &new_ws,
                        ctx.post_non_team_open,
                        ctx.conf,
                        ctx.week_games,
                        ctx.region,
                        ctx.vary_direct,
                        &ctx.trace_buf,
                    ) {
                        let mult = allowed_count(ctx.region[v_sov]) as usize;
                        if ctx.direct_combos.saturating_mul(mult) <= 2_187 {
                            if portfolio.len() < MAX_PORTFOLIO_STATES {
                                portfolio.push(new_later);
                            }
                            return SweepOutcome::PromoteSovVar(v_sov);
                        }
                    }
                    return SweepOutcome::Fail;
                }
                if portfolio.len() < MAX_PORTFOLIO_STATES {
                    portfolio.push(new_later);
                    work_states.push(new_ws);
                    ws_absorbed.push(new_abs);
                } else {
                    let last = MAX_PORTFOLIO_STATES - 1;
                    portfolio[last] = new_later;
                    work_states[last] = new_ws;
                    ws_absorbed[last] = new_abs;
                }
                return SweepOutcome::Ok;
            }

            if !ctx.vary_direct[pos] {
                return sweep_rec(ctx, portfolio, work_states, ws_absorbed, cur_week, pos + 1);
            }
            let wg = ctx.week_games[pos];
            let mask = ctx.sweep_masks[pos];
            let prev_cw = cur_week[pos];
            for (bit, out) in [
                (MASK_HOME, Outcome::HomeWin),
                (MASK_AWAY, Outcome::AwayWin),
                (MASK_TIE, Outcome::Tie),
            ] {
                if (mask & bit) == 0 {
                    continue;
                }
                cur_week[pos] = out;
                for ws in work_states.iter_mut() {
                    ws.apply(ctx.idx, wg, out, None);
                }
                let res = sweep_rec(ctx, portfolio, work_states, ws_absorbed, cur_week, pos + 1);
                for ws in work_states.iter_mut() {
                    ws.unapply(ctx.idx, wg);
                }
                match res {
                    SweepOutcome::Ok => {}
                    other => {
                        cur_week[pos] = prev_cw;
                        return other;
                    }
                }
            }
            cur_week[pos] = prev_cw;
            SweepOutcome::Ok
        }

        let prev_len = portfolio.len();
        let mut ctx = PortCtx {
            idx,
            baseline,
            in_week: &in_week,
            post_non_team_open,
            rules,
            team,
            g_t,
            conf,
            own_div,
            t_lo,
            t_hi,
            min_add: &min_add,
            max_add: &max_add,
            target_pts: &target_pts,
            target_cpts: &target_cpts,
            alt_later,
            alt_pts: &alt_pts,
            alt_cpts: &alt_cpts,
            crossing,
            target,
            want_make,
            week_games,
            region,
            sweep_masks: &sweep_masks,
            vary_direct: &vary_direct,
            full_sov_vary: &full_sov_vary,
            direct_combos,
            trace_buf: Vec::new(),
            relax_scratch: SeasonState::new(idx),
        };

        match sweep_rec(&mut ctx, portfolio, &mut work_states, &mut ws_absorbed, &mut cur_week, 0) {
            SweepOutcome::Ok => return true,
            SweepOutcome::RestartCrossing => continue 'restart,
            SweepOutcome::PromoteSovVar(v_sov) => {
                forced_vary[v_sov] = true;
                continue 'restart;
            }
            SweepOutcome::Fail => {
                portfolio.truncate(prev_len);
                return false;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_edge_disjoint_out_of_conf_absorbers(
    idx: &SeasonIndex,
    state: &SeasonState,
    post_non_team_open: &[usize],
    conf: usize,
    week_games: &[usize],
    region: &[u8],
    vary: &[bool],
) -> Vec<bool> {
    let w = week_games.len();
    let mut absorbed = vec![false; w];
    if post_non_team_open.is_empty() {
        return absorbed;
    }
    let num_games = idx.game_ids.len();
    let mut in_post_other = vec![false; num_games];
    let mut cap_h_to_a = vec![0u8; num_games];
    let mut cap_a_to_h = vec![0u8; num_games];
    let mut is_tie_edge = vec![false; num_games];
    for &g in post_non_team_open {
        if idx.conf_of[idx.home[g]] != conf && idx.conf_of[idx.away[g]] != conf {
            in_post_other[g] = true;
            match state.result[g] {
                Outcome::HomeWin => cap_h_to_a[g] = 2,
                Outcome::AwayWin => cap_a_to_h[g] = 2,
                Outcome::Tie => {
                    cap_h_to_a[g] = 1;
                    cap_a_to_h[g] = 1;
                    is_tie_edge[g] = true;
                }
                Outcome::Unplayed => {}
            }
        }
    }

    let reserve_unit_path =
        |src: usize, dst: usize, cap_ha: &mut [u8], cap_ah: &mut [u8]| -> bool {
            let mut visited: u64 = 1u64 << src;
            let mut queue = [0usize; MAX_TEAMS];
            let (mut qh, mut qt) = (0usize, 1usize);
            queue[0] = src;
            let mut parent_u = [0usize; MAX_TEAMS];
            let mut parent_g = [0usize; MAX_TEAMS];
            let mut reached = false;
            'bfs: while qh < qt {
                let u = queue[qh];
                qh += 1;
                for &g in &idx.team_games[u] {
                    if !in_post_other[g] {
                        continue;
                    }
                    let u_cap = if idx.home[g] == u {
                        cap_ha[g]
                    } else {
                        cap_ah[g]
                    };
                    if u_cap == 0 {
                        continue;
                    }
                    let v = idx.opponent(g, u);
                    if (visited & (1u64 << v)) != 0 {
                        continue;
                    }
                    visited |= 1u64 << v;
                    parent_u[v] = u;
                    parent_g[v] = g;
                    if v == dst {
                        reached = true;
                        break 'bfs;
                    }
                    queue[qt] = v;
                    qt += 1;
                }
            }
            if !reached {
                return false;
            }
            let mut cur = dst;
            while cur != src {
                let g = parent_g[cur];
                let u = parent_u[cur];
                if is_tie_edge[g] {
                    cap_ha[g] = 0;
                    cap_ah[g] = 0;
                } else if idx.home[g] == u {
                    cap_ha[g] -= 1;
                } else {
                    cap_ah[g] -= 1;
                }
                cur = u;
            }
            true
        };

    // Process week games needing fewer total 1-point paths first, breaking ties in favor of
    // `Outcome::Tie` (which splits 1 unit in `h -> a` and 1 unit in `a -> h` across opposite directions).
    let mut candidates: Vec<(u8, u8, usize)> = Vec::with_capacity(w);
    for (v, &wg) in week_games.iter().enumerate() {
        if vary[v] || allowed_count(region[v]) <= 1 {
            continue;
        }
        let h = idx.home[wg];
        let a = idx.away[wg];
        if idx.conf_of[h] == conf || idx.conf_of[a] == conf {
            continue;
        }
        let (units, tie_prio) = match state.result[wg] {
            Outcome::HomeWin => (if (region[v] & MASK_AWAY) != 0 { 2 } else { 1 }, 1),
            Outcome::AwayWin => (if (region[v] & MASK_HOME) != 0 { 2 } else { 1 }, 1),
            Outcome::Tie => {
                let u_h = u8::from((region[v] & MASK_HOME) != 0);
                let u_a = u8::from((region[v] & MASK_AWAY) != 0);
                (u_h + u_a, 0)
            }
            Outcome::Unplayed => continue,
        };
        candidates.push((units, tie_prio, v));
    }
    candidates.sort_unstable();

    for &(units, _, v) in &candidates {
        let wg = week_games[v];
        let h = idx.home[wg];
        let a = idx.away[wg];
        let snap_ha = cap_h_to_a.clone();
        let snap_ah = cap_a_to_h.clone();
        let ok = match state.result[wg] {
            Outcome::HomeWin => (0..units)
                .all(|_| reserve_unit_path(a, h, &mut cap_h_to_a, &mut cap_a_to_h)),
            Outcome::AwayWin => (0..units)
                .all(|_| reserve_unit_path(h, a, &mut cap_h_to_a, &mut cap_a_to_h)),
            Outcome::Tie => {
                let ok_h = (region[v] & MASK_HOME) == 0
                    || reserve_unit_path(h, a, &mut cap_h_to_a, &mut cap_a_to_h);
                ok_h && ((region[v] & MASK_AWAY) == 0
                    || reserve_unit_path(a, h, &mut cap_h_to_a, &mut cap_a_to_h))
            }
            Outcome::Unplayed => false,
        };
        if ok {
            absorbed[v] = true;
        } else {
            cap_h_to_a = snap_ha;
            cap_a_to_h = snap_ah;
        }
    }
    absorbed
}

#[allow(clippy::too_many_arguments)]
fn build_worst_non_varied_state(
    idx: &SeasonIndex,
    state: &SeasonState,
    post_non_team_open: &[usize],
    conf: usize,
    week_games: &[usize],
    region: &[u8],
    vary_direct: &[bool],
    trace_buf: &[StepDecision],
) -> Option<SeasonState> {
    let absorbed = compute_edge_disjoint_out_of_conf_absorbers(
        idx,
        state,
        post_non_team_open,
        conf,
        week_games,
        region,
        vary_direct,
    );
    for dec in trace_buf {
        let is_sov = match dec.step {
            DecisionKind::Step(StepId::StrengthOfVictory) => true,
            DecisionKind::Step(StepId::StrengthOfSchedule) => false,
            _ => continue,
        };
        let Some(rep) = dec.survivors.first() else {
            continue;
        };
        let weight_opp = |c: usize, o: usize| -> i64 {
            if is_sov {
                if (state.beaten_mask[c] & (1u64 << o)) != 0 {
                    i64::from(state.h2h_w[c * MAX_TEAMS + o])
                } else {
                    0
                }
            } else if (state.played_opp_mask[c] & (1u64 << o)) != 0 {
                i64::from(state.played_opp_count[c * MAX_TEAMS + o])
            } else {
                0
            }
        };
        let ratio_of = |c: usize| -> (i64, i64) {
            let mask = if is_sov {
                state.beaten_mask[c]
            } else {
                state.played_opp_mask[c]
            };
            let mut a = 0i64;
            let mut b = 0i64;
            for o in ClubSet(mask).iter() {
                let w = weight_opp(c, o);
                a += w * state.pct_num(o);
                b += w * state.pct_den(o);
            }
            if is_sov && b == 0 {
                b = 1;
            }
            (a, b)
        };
        let (num_r, den_r) = ratio_of(rep);
        if den_r == 0 {
            continue;
        }
        for c in dec.clubs.iter() {
            if c == rep {
                continue;
            }
            let (num_c, den_c) = ratio_of(c);
            if den_c == 0 {
                continue;
            }
            let cur_d = num_r * den_c - num_c * den_r;
            let mut min_shift = 0i64;
            let mut worst_outs: Vec<(usize, Outcome)> = Vec::new();
            for (v, &wg) in week_games.iter().enumerate() {
                if vary_direct[v] || absorbed[v] || allowed_count(region[v]) <= 1 {
                    continue;
                }
                let h = idx.home[wg];
                let a = idx.away[wg];
                let coef = (weight_opp(rep, h) - weight_opp(rep, a)) * den_c
                    - (weight_opp(c, h) - weight_opp(c, a)) * den_r;
                if coef == 0 {
                    continue;
                }
                let p0 = i64::from(state.result[wg].home_points());
                let mut best_val = i64::MAX;
                let mut best_out = state.result[wg];
                for (bit, p, out) in [
                    (MASK_HOME, 2i64, Outcome::HomeWin),
                    (MASK_AWAY, 0i64, Outcome::AwayWin),
                    (MASK_TIE, 1i64, Outcome::Tie),
                ] {
                    if (region[v] & bit) != 0 {
                        let val = if dec.survivors.contains(c) {
                            -(coef * (p - p0)).abs()
                        } else {
                            coef * (p - p0)
                        };
                        if val < best_val {
                            best_val = val;
                            best_out = out;
                        }
                    }
                }
                min_shift += best_val;
                if best_out != state.result[wg] {
                    worst_outs.push((wg, best_out));
                }
            }
            let violated = if dec.survivors.contains(c) {
                cur_d != 0 || min_shift < 0
            } else {
                cur_d + min_shift < 1
            };
            if violated && !worst_outs.is_empty() {
                let mut worst_st = state.clone();
                for (wg, out) in worst_outs {
                    worst_st.unapply(idx, wg);
                    worst_st.apply(idx, wg, out, None);
                }
                return Some(worst_st);
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn pick_critical_non_varied_sov_game(
    idx: &SeasonIndex,
    state: &SeasonState,
    post_non_team_open: &[usize],
    conf: usize,
    week_games: &[usize],
    region: &[u8],
    vary_direct: &[bool],
    trace_buf: &[StepDecision],
) -> Option<usize> {
    let absorbed = compute_edge_disjoint_out_of_conf_absorbers(
        idx,
        state,
        post_non_team_open,
        conf,
        week_games,
        region,
        vary_direct,
    );
    let mut best_v: Option<usize> = None;
    let mut best_impact = 0i64;
    for dec in trace_buf {
        let is_sov = match dec.step {
            DecisionKind::Step(StepId::StrengthOfVictory) => true,
            DecisionKind::Step(StepId::StrengthOfSchedule) => false,
            _ => continue,
        };
        let Some(rep) = dec.survivors.first() else {
            continue;
        };
        let w_opp = |c: usize, o: usize| -> i64 {
            if is_sov {
                if (state.beaten_mask[c] & (1u64 << o)) != 0 {
                    i64::from(state.h2h_w[c * MAX_TEAMS + o])
                } else {
                    0
                }
            } else if (state.played_opp_mask[c] & (1u64 << o)) != 0 {
                i64::from(state.played_opp_count[c * MAX_TEAMS + o])
            } else {
                0
            }
        };
        for (v, &wg) in week_games.iter().enumerate() {
            if vary_direct[v] || absorbed[v] || allowed_count(region[v]) <= 1 {
                continue;
            }
            let h = idx.home[wg];
            let a = idx.away[wg];
            let mut imp = (w_opp(rep, h) - w_opp(rep, a)).abs();
            for c in dec.clubs.iter() {
                if c != rep {
                    imp += (w_opp(c, h) - w_opp(c, a)).abs();
                }
            }
            if imp > best_impact {
                best_impact = imp;
                best_v = Some(v);
            }
        }
    }
    best_v
}

#[allow(clippy::too_many_arguments)]
fn augment_match_target_pts(
    idx: &SeasonIndex,
    cand: &mut SeasonState,
    post_non_team_open: &[usize],
    team: usize,
    g_t: i64,
    conf: usize,
    own_div: usize,
    target: ClinchTarget,
    want_make: bool,
    target_pts: &[i64; MAX_TEAMS],
    target_cpts: Option<&[i64; MAX_TEAMS]>,
) -> bool {
    let mut in_post = vec![false; idx.game_ids.len()];
    for &g in post_non_team_open {
        in_post[g] = true;
    }
    let t_pts = cand.pct_num(team);
    let beaten_t = cand.beaten_mask[team];
    let mut rival_beaten = 0u64;
    for r in idx.conf_teams[conf].iter() {
        if r != team {
            let g_r = i64::from(idx.scheduled_games_count[r]);
            if target_pts[r] * g_t >= t_pts * g_r {
                rival_beaten |= cand.beaten_mask[r];
            }
        }
    }
    let mut changed = false;

    // 1. Drain ALL over-target clubs `0..idx.n` (`cand.pct_num(r0) > target_pts[r0]`, including NFC SOV/SOS clubs!):
    //    First (`exact_only = true`), run a full multi-hop BFS strictly to deficit clubs (`v_new_pts <= target_pts[v]`)
    //    so point conservation (`NYG -> ... -> SF`) restores exact `target_pts` across all 32 clubs without perturbing
    //    any bystander club's SOV/SOS! Only if no multi-hop deficit sink is reachable (`exact_only = false`), fall back
    //    to safe SOV-neutral slack sinks (`< t_pts`).
    for mode in 0u8..=2u8 {
        for unit in [2i32, 1i32] {
            for _iter in 0..24 {
                let mut pushed_any = false;
                for r0 in 0..idx.n {
                    if r0 == team {
                        continue;
                    }
                    let is_conf_rel = idx.conf_of[r0] == conf
                        && (target != ClinchTarget::Division || idx.div_of[r0] == own_div);
                    let g_r0 = i64::from(idx.scheduled_games_count[r0]);
                    let excess = cand.pct_num(r0) - target_pts[r0];
                    let over_target = if mode == 2 {
                        want_make && is_conf_rel && cand.pct_num(r0) * g_t > t_pts * g_r0
                    } else {
                        excess >= i64::from(unit)
                            || (mode == 1
                                && unit == 2
                                && want_make
                                && is_conf_rel
                                && cand.pct_num(r0) * g_t > t_pts * g_r0)
                    };
                    if !over_target {
                        continue;
                    }

                    let mut visited: u64 = (1u64 << r0) | (1u64 << team);
                    let mut queue = [0usize; MAX_TEAMS];
                    let (mut q_head, mut q_tail) = (0usize, 1usize);
                    queue[0] = r0;

                    let mut parent_u = [0usize; MAX_TEAMS];
                    let mut parent_g = [0usize; MAX_TEAMS];
                    let mut parent_out = [Outcome::HomeWin; MAX_TEAMS];
                    let mut found_sink: Option<usize> = None;

                    'bfs: while q_head < q_tail {
                        let u = queue[q_head];
                        q_head += 1;

                        for &g in &idx.team_games[u] {
                            if !in_post[g] {
                                continue;
                            }
                            let v = idx.opponent(g, u);
                            if (visited & (1u64 << v)) != 0
                                || (idx.conf_of[r0] != conf && idx.conf_of[v] == conf)
                            {
                                continue;
                            }
                            let u_home = idx.home[g] == u;
                            let hp = cand.result[g].home_points();
                            let u_pts = if u_home { hp } else { 2 - hp };
                            if u_pts < unit {
                                continue;
                            }
                            let v_new_pts = cand.pct_num(v) + i64::from(unit);
                            let is_deficit_sink = v_new_pts <= target_pts[v];
                            let new_out = if unit == 1 && u_pts == 2 {
                                Outcome::Tie
                            } else if u_home {
                                Outcome::AwayWin
                            } else {
                                Outcome::HomeWin
                            };
                            let g_v = i64::from(idx.scheduled_games_count[v]);
                            let v_is_rescuer = want_make
                                && idx.conf_of[v] == conf
                                && target_pts[v] * g_t == t_pts * g_v;
                            let v_not_rival_sov = (rival_beaten & (1u64 << v)) == 0;
                            let v_not_any_sov =
                                v_not_rival_sov && (beaten_t & (1u64 << v)) == 0;
                            let v_is_sink = match mode {
                                0 => is_deficit_sink,
                                1 => {
                                    is_deficit_sink
                                        || (!is_conf_rel && idx.conf_of[v] != conf && v_not_any_sov)
                                        || (is_conf_rel && idx.conf_of[v] != conf && v_not_rival_sov)
                                        || (target == ClinchTarget::Division
                                            && idx.div_of[v] != own_div
                                            && v_not_rival_sov)
                                        || (want_make
                                            && v_not_rival_sov
                                            && v_new_pts * g_t < t_pts * g_v)
                                }
                                _ => {
                                    is_deficit_sink
                                        || idx.conf_of[v] != conf
                                        || (target == ClinchTarget::Division
                                            && idx.div_of[v] != own_div)
                                        || v_new_pts * g_t < t_pts * g_v
                                }
                            };

                            parent_u[v] = u;
                            parent_g[v] = g;
                            parent_out[v] = new_out;
                            visited |= 1u64 << v;

                            if v_is_sink {
                                found_sink = Some(v);
                                break 'bfs;
                            }
                            if mode == 2 || !v_is_rescuer || idx.conf_of[r0] != conf {
                                queue[q_tail] = v;
                                q_tail += 1;
                            }
                        }
                    }

                    if let Some(mut cur) = found_sink {
                        while cur != r0 {
                            let g = parent_g[cur];
                            cand.unapply(idx, g);
                            cand.apply(idx, g, parent_out[cur], None);
                            cur = parent_u[cur];
                        }
                        changed = true;
                        pushed_any = true;
                    }
                }
                if !pushed_any {
                    break;
                }
            }
        }
    }

    // 2. Refill ALL deficit clubs `0..idx.n` (`cand.pct_num(r0) < target_pts[r0]`):
    //    First (`exact_only = true`) pull multi-hop strictly from over-target donors; only if none is reachable,
    //    pull from SOV-neutral slack donors (`(beaten_t | rival_beaten) & (1 << v) == 0`) so exact SOV ties survive!
    for mode in 0u8..=2u8 {
        for unit in [2i64, 1i64] {
            for _iter in 0..24 {
                let mut refilled_any = false;
                for r0 in 0..idx.n {
                    if r0 == team || target_pts[r0] - cand.pct_num(r0) < unit {
                        continue;
                    }
                    let g_r0 = i64::from(idx.scheduled_games_count[r0]);
                    if mode == 2
                        && !(want_make
                            && idx.conf_of[r0] == conf
                            && target_pts[r0] * g_t == t_pts * g_r0)
                    {
                        continue;
                    }
                    let r0_needs_conf = idx.conf_of[r0] == conf
                        && target_cpts.is_some_and(|tc| {
                            2 * i64::from(cand.cw[r0]) + i64::from(cand.ct[r0]) < tc[r0]
                        });

                    let mut visited: u64 = (1u64 << r0) | (1u64 << team);
                    let mut queue = [0usize; MAX_TEAMS];
                    let (mut q_head, mut q_tail) = (0usize, 1usize);
                    queue[0] = r0;

                    let mut parent_u = [0usize; MAX_TEAMS];
                    let mut parent_g = [0usize; MAX_TEAMS];
                    let mut parent_out = [Outcome::HomeWin; MAX_TEAMS];
                    let mut found_sink: Option<usize> = None;

                    'rbfs: while q_head < q_tail {
                        let u = queue[q_head];
                        q_head += 1;

                        // Scan conference games first when `u == r0 && r0_needs_conf` so `DEN`/`KC` regains conference pts too!
                        for pass_conf in [true, false] {
                            for &g in &idx.team_games[u] {
                                if !in_post[g] {
                                    continue;
                                }
                                let want_conf_first = if u == r0 { r0_needs_conf } else { true };
                                if (idx.conference_game[g] == want_conf_first) != pass_conf {
                                    continue;
                                }
                                let v = idx.opponent(g, u);
                                if (visited & (1u64 << v)) != 0
                                    || (idx.conf_of[r0] != conf && idx.conf_of[v] == conf)
                                {
                                    continue;
                                }
                                let u_home = idx.home[g] == u;
                                let hp = cand.result[g].home_points();
                                let u_pts = if u_home { hp } else { 2 - hp };
                                if unit == 2 {
                                    if u_pts != 0 {
                                        continue;
                                    }
                                } else if u_pts >= 2 {
                                    continue;
                                }
                                let new_out = if unit == 1 && u_pts == 0 {
                                    Outcome::Tie
                                } else if u_home {
                                    Outcome::HomeWin
                                } else {
                                    Outcome::AwayWin
                                };
                                let g_v = i64::from(idx.scheduled_games_count[v]);
                                let v_is_rescuer = want_make
                                    && idx.conf_of[v] == conf
                                    && target_pts[v] * g_t == t_pts * g_v;
                                let v_not_any_sov = ((beaten_t | rival_beaten) & (1u64 << v)) == 0;
                                let v_can_spare = match mode {
                                    0 => cand.pct_num(v) - unit >= target_pts[v],
                                    1 => {
                                        cand.pct_num(v) - unit >= target_pts[v]
                                            || (idx.conf_of[v] != conf && v_not_any_sov)
                                            || (want_make
                                                && !v_is_rescuer
                                                && cand.pct_num(v) * g_t < t_pts * g_v
                                                && v_not_any_sov)
                                    }
                                    _ => {
                                        cand.pct_num(v) - unit >= target_pts[v]
                                            || idx.conf_of[v] != conf
                                            || (want_make
                                                && !v_is_rescuer
                                                && cand.pct_num(v) * g_t < t_pts * g_v)
                                    }
                                };

                                parent_u[v] = u;
                                parent_g[v] = g;
                                parent_out[v] = new_out;
                                visited |= 1u64 << v;

                                if v_can_spare {
                                    found_sink = Some(v);
                                    break 'rbfs;
                                }
                                if mode == 2 || !v_is_rescuer || idx.conf_of[r0] != conf {
                                    queue[q_tail] = v;
                                    q_tail += 1;
                                }
                            }
                        }
                    }

                    if let Some(mut cur) = found_sink {
                        while cur != r0 {
                            let g = parent_g[cur];
                            cand.unapply(idx, g);
                            cand.apply(idx, g, parent_out[cur], None);
                            cur = parent_u[cur];
                        }
                        changed = true;
                        refilled_any = true;
                    }
                }
                if !refilled_any {
                    break;
                }
            }
        }
    }

    changed
}

#[allow(clippy::too_many_arguments)]
fn repair_later_state_for_leaf(
    idx: &SeasonIndex,
    leaf_state: &SeasonState,
    post_non_team_open: &[usize],
    rules: &RulesModule,
    team: usize,
    g_t: i64,
    conf: usize,
    own_div: usize,
    target: ClinchTarget,
    want_make: bool,
    target_pts: &[i64; MAX_TEAMS],
    target_cpts: Option<&[i64; MAX_TEAMS]>,
) -> Option<Vec<Outcome>> {
    let mut cand = leaf_state.clone();
    if augment_match_target_pts(
        idx,
        &mut cand,
        post_non_team_open,
        team,
        g_t,
        conf,
        own_div,
        target,
        want_make,
        target_pts,
        target_cpts,
    ) {
        if verify_completion(idx, &cand, rules, team, target, want_make, false, None) {
            return Some(cand.result.clone());
        }
        if polish_post_week_sov_in_place(
            idx,
            &mut cand,
            post_non_team_open,
            rules,
            team,
            g_t,
            conf,
            own_div,
            target,
            want_make,
        ) {
            return Some(cand.result.clone());
        }
    }
    let t_pts = cand.pct_num(team);

    let violation = |st: &SeasonState| -> i64 {
        let mut pen = 0i64;
        for r in idx.conf_teams[conf].iter() {
            if r == team || (target == ClinchTarget::Division && idx.div_of[r] != own_div) {
                continue;
            }
            let g_r = i64::from(idx.scheduled_games_count[r]);
            let d = st.pct_num(r) * g_t - t_pts * g_r;
            if want_make {
                if d > 0 {
                    pen += 10_000 + 500 * d;
                } else if d == 0 {
                    pen += 2_000;
                }
            } else if d <= 0 {
                pen += 2_000 + 200 * (-d);
            }
        }
        pen
    };

    let mut cur_pen = violation(&cand);
    for _step in 0..12 {
        let mut active_rivals = 0u64;
        for r in idx.conf_teams[conf].iter() {
            if r == team || (target == ClinchTarget::Division && idx.div_of[r] != own_div) {
                continue;
            }
            let g_r = i64::from(idx.scheduled_games_count[r]);
            let d = cand.pct_num(r) * g_t - t_pts * g_r;
            if (want_make && d >= 0) || (!want_make && d <= 0) {
                active_rivals |= 1u64 << r;
            }
        }
        let mut best_flip: Option<(usize, Outcome, i64)> = None;
        for &g in post_non_team_open {
            let h = idx.home[g];
            let a = idx.away[g];
            if (active_rivals & ((1u64 << h) | (1u64 << a))) == 0 {
                continue;
            }
            let prev = cand.result[g];
            cand.unapply(idx, g);
            for try_out in [Outcome::HomeWin, Outcome::AwayWin, Outcome::Tie] {
                if try_out == prev {
                    continue;
                }
                cand.apply(idx, g, try_out, None);
                if verify_completion(idx, &cand, rules, team, target, want_make, false, None) {
                    return Some(cand.result.clone());
                }
                let p = violation(&cand);
                cand.unapply(idx, g);
                if p < cur_pen && best_flip.is_none_or(|(_, _, bp)| p < bp) {
                    best_flip = Some((g, try_out, p));
                }
            }
            cand.apply(idx, g, prev, None);
        }
        let Some((bg, bout, bpen)) = best_flip else {
            break;
        };
        cand.unapply(idx, bg);
        cand.apply(idx, bg, bout, None);
        cur_pen = bpen;
    }
    if polish_post_week_sov_in_place(
        idx,
        &mut cand,
        post_non_team_open,
        rules,
        team,
        g_t,
        conf,
        own_div,
        target,
        want_make,
    ) {
        return Some(cand.result.clone());
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn later_state_holds_for_region(
    idx: &SeasonIndex,
    later_state: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    region: &[u8],
    node_limit: usize,
    deadline: Option<Instant>,
) -> bool {
    if region_holds_by_strict_points(
        idx,
        later_state,
        rules,
        team,
        target,
        want_make,
        week_games,
        region,
    ) {
        return true;
    }
    matches!(
        exact_combinatorial_search_with_ties(
            idx,
            later_state,
            rules,
            team,
            target,
            !want_make,
            false,
            true,
            week_games,
            region,
            node_limit,
            deadline,
        ),
        Some((false, _))
    )
}

#[allow(clippy::too_many_arguments)]
fn region_holds_in_witness(
    idx: &SeasonIndex,
    later_state: &SeasonState,
    post_non_team_open: &[usize],
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    witness_results: &[Outcome],
    region: &[u8],
) -> bool {
    if region_holds_by_strict_points(
        idx,
        later_state,
        rules,
        team,
        target,
        want_make,
        week_games,
        region,
    ) {
        return true;
    }

    let g_t = i64::from(idx.scheduled_games_count[team]);
    if g_t == 0 {
        return false;
    }

    let mut min_add = [0i64; MAX_TEAMS];
    let mut max_add = [0i64; MAX_TEAMS];
    for (v, &wg) in week_games.iter().enumerate() {
        let m = region[v];
        let h = idx.home[wg];
        let a = idx.away[wg];
        let mut h_lo = 2i64;
        let mut h_hi = 0i64;
        let mut a_lo = 2i64;
        let mut a_hi = 0i64;
        if (m & MASK_HOME) != 0 {
            h_lo = h_lo.min(2);
            h_hi = h_hi.max(2);
            a_lo = a_lo.min(0);
            a_hi = a_hi.max(0);
        }
        if (m & MASK_AWAY) != 0 {
            h_lo = h_lo.min(0);
            h_hi = h_hi.max(0);
            a_lo = a_lo.min(2);
            a_hi = a_hi.max(2);
        }
        if (m & MASK_TIE) != 0 {
            h_lo = h_lo.min(1);
            h_hi = h_hi.max(1);
            a_lo = a_lo.min(1);
            a_hi = a_hi.max(1);
        }
        min_add[h] += h_lo;
        max_add[h] += h_hi;
        min_add[a] += a_lo;
        max_add[a] += a_hi;
    }

    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];
    let t_lo = later_state.pct_num(team) + min_add[team];
    let t_hi = later_state.pct_num(team) + max_add[team];

    let mut crossing = ClubSet::singleton(team);
    for i in idx.conf_teams[conf].iter() {
        if i == team || (target == ClinchTarget::Division && idx.div_of[i] != own_div) {
            continue;
        }
        let g_i = i64::from(idx.scheduled_games_count[i]);
        let i_lo = later_state.pct_num(i) + min_add[i];
        let i_hi = later_state.pct_num(i) + max_add[i];
        if i_lo * g_t <= t_hi * g_i && i_hi * g_t >= t_lo * g_i {
            crossing.insert(i);
        }
    }

    let w = week_games.len();
    let single_state = std::slice::from_ref(later_state);
    let mut vary_direct = vec![false; w];
    let mut sweep_masks = region.to_vec();
    let mut full_sov_vary = vec![false; w];
    let mut direct_combos = 1usize;
    for (v, &wg) in week_games.iter().enumerate() {
        let sm = collapse_below_tie_mask(
            idx,
            single_state,
            team,
            g_t,
            conf,
            own_div,
            target,
            t_lo,
            &max_add,
            wg,
            region[v],
        );
        sweep_masks[v] = sm;
        let cnt = allowed_count(sm) as usize;
        if cnt > 1 && (crossing.contains(idx.home[wg]) || crossing.contains(idx.away[wg])) {
            vary_direct[v] = true;
            full_sov_vary[v] = sm == region[v];
            direct_combos = direct_combos.saturating_mul(cnt);
        }
    }

    const MAX_SWEEP_COMBOS: usize = 6_561;
    if direct_combos > MAX_SWEEP_COMBOS {
        return later_state_holds_for_region(
            idx,
            later_state,
            rules,
            team,
            target,
            want_make,
            week_games,
            region,
            8_192,
            Some(Instant::now() + Duration::from_millis(15)),
        );
    }

    let mut base_direct = later_state.clone();
    for (v, &wg) in week_games.iter().enumerate() {
        if !vary_direct[v] {
            base_direct.apply(
                idx,
                wg,
                representative_outcome(sweep_masks[v], witness_results[wg]),
                None,
            );
        }
    }

    let absorbed = compute_edge_disjoint_out_of_conf_absorbers(
        idx,
        &base_direct,
        post_non_team_open,
        conf,
        week_games,
        region,
        &full_sov_vary,
    );

    let mut saw_sov_or_sos = false;
    let mut sov_active_clubs = 0u64;
    let mut trace_buf = Vec::new();
    let direct_ok = sweep_varied_games(
        idx,
        &mut base_direct,
        rules,
        team,
        target,
        want_make,
        week_games,
        region,
        &sweep_masks,
        &vary_direct,
        &full_sov_vary,
        &absorbed,
        0,
        &mut saw_sov_or_sos,
        &mut sov_active_clubs,
        &mut trace_buf,
    );
    if !direct_ok {
        return false;
    }
    if !saw_sov_or_sos {
        return true;
    }

    let sov_clubs_set = if sov_active_clubs != 0 {
        ClubSet(sov_active_clubs)
    } else {
        crossing
    };
    let direct_touches_sov_clubs = (0..w).any(|v| {
        vary_direct[v]
            && (sov_clubs_set.0 & ((1u64 << idx.home[week_games[v]]) | (1u64 << idx.away[week_games[v]])))
                != 0
    });
    let mut sov_opp_mask = 0u64;
    for c in sov_clubs_set.iter() {
        sov_opp_mask |= idx.scheduled_opp_mask[c];
    }
    let mut sov_den = [0i64; MAX_TEAMS];
    let mut sos_den = [0i64; MAX_TEAMS];
    if !direct_touches_sov_clubs {
        for c in sov_clubs_set.iter() {
            let mut bd = 0i64;
            for o in ClubSet(base_direct.beaten_mask[c]).iter() {
                bd += i64::from(base_direct.h2h_w[c * MAX_TEAMS + o]) * base_direct.pct_den(o);
            }
            sov_den[c] = if bd == 0 { 1 } else { bd };
            let mut sd = 0i64;
            for o in ClubSet(base_direct.played_opp_mask[c]).iter() {
                sd += i64::from(base_direct.played_opp_count[c * MAX_TEAMS + o])
                    * base_direct.pct_den(o);
            }
            sos_den[c] = if sd == 0 { 1 } else { sd };
        }
    }
    let has_diff_impact = |h: usize, a: usize| -> bool {
        if (sov_clubs_set.0 & ((1u64 << h) | (1u64 << a))) != 0 {
            return true;
        }
        if direct_touches_sov_clubs {
            return (sov_opp_mask & ((1u64 << h) | (1u64 << a))) != 0;
        }
        let Some(c0) = sov_clubs_set.first() else {
            return false;
        };
        let sov_d0 = i64::from(base_direct.h2h_w[c0 * MAX_TEAMS + h])
            - i64::from(base_direct.h2h_w[c0 * MAX_TEAMS + a]);
        let sos_d0 = i64::from(base_direct.played_opp_count[c0 * MAX_TEAMS + h])
            - i64::from(base_direct.played_opp_count[c0 * MAX_TEAMS + a]);
        for c in sov_clubs_set.iter() {
            if c == c0 {
                continue;
            }
            let sov_dc = i64::from(base_direct.h2h_w[c * MAX_TEAMS + h])
                - i64::from(base_direct.h2h_w[c * MAX_TEAMS + a]);
            if sov_d0 * sov_den[c] != sov_dc * sov_den[c0] {
                return true;
            }
            let sos_dc = i64::from(base_direct.played_opp_count[c * MAX_TEAMS + h])
                - i64::from(base_direct.played_opp_count[c * MAX_TEAMS + a]);
            if sos_d0 * sos_den[c] != sos_dc * sos_den[c0] {
                return true;
            }
        }
        false
    };
    let mut vary_sov = vec![false; w];
    let mut full_all_vary = vec![false; w];
    let mut sov_combos = 1usize;
    for (v, &wg) in week_games.iter().enumerate() {
        let cnt = allowed_count(region[v]) as usize;
        let touches_opp = has_diff_impact(idx.home[wg], idx.away[wg]);
        if cnt > 1 && (vary_direct[v] || (!absorbed[v] && touches_opp) || sweep_masks[v] != region[v]) {
            vary_sov[v] = true;
            full_all_vary[v] = true;
            sov_combos = sov_combos.saturating_mul(cnt);
        } else if absorbed[v] {
            // Absorbed NFC game does not need to vary in `sweep_varied_games` nor in `sov_sos_invariant_across_non_varied`!
            full_all_vary[v] = true;
        }
    }
    if sov_combos > MAX_SWEEP_COMBOS {
        return later_state_holds_for_region(
            idx,
            later_state,
            rules,
            team,
            target,
            want_make,
            week_games,
            region,
            8_192,
            Some(Instant::now() + Duration::from_millis(15)),
        );
    }

    let mut base_sov = later_state.clone();
    for (v, &wg) in week_games.iter().enumerate() {
        if !vary_sov[v] {
            base_sov.apply(
                idx,
                wg,
                representative_outcome(region[v], witness_results[wg]),
                None,
            );
        }
    }
    let absorbed_sov = compute_edge_disjoint_out_of_conf_absorbers(
        idx,
        &base_sov,
        post_non_team_open,
        conf,
        week_games,
        region,
        &full_all_vary,
    );
    let mut second_saw_sov = false;
    let mut dummy_clubs = 0u64;
    let sov_ok = sweep_varied_games(
        idx,
        &mut base_sov,
        rules,
        team,
        target,
        want_make,
        week_games,
        region,
        region,
        &vary_sov,
        &full_all_vary,
        &absorbed_sov,
        0,
        &mut second_saw_sov,
        &mut dummy_clubs,
        &mut trace_buf,
    );
    sov_ok && !second_saw_sov
}

#[allow(clippy::too_many_arguments)]
fn collapse_below_tie_mask(
    idx: &SeasonIndex,
    states: &[SeasonState],
    team: usize,
    g_t: i64,
    conf: usize,
    own_div: usize,
    target: ClinchTarget,
    t_lo: i64,
    max_add: &[i64; MAX_TEAMS],
    wg: usize,
    m: u8,
) -> u8 {
    if (m & MASK_TIE) == 0 || allowed_count(m) <= 1 {
        return m;
    }
    let h = idx.home[wg];
    let a = idx.away[wg];
    if h == team || a == team {
        return m;
    }
    let h_wg_hi = if (m & MASK_HOME) != 0 { 2 } else { 1 };
    let a_wg_hi = if (m & MASK_AWAY) != 0 { 2 } else { 1 };
    let other_max_h = max_add[h] - h_wg_hi;
    let other_max_a = max_add[a] - a_wg_hi;

    let strictly_below = |c: usize, other_max: i64, pts_add: i64| -> bool {
        if idx.conf_of[c] != conf
            || (target == ClinchTarget::Division && idx.div_of[c] != own_div)
        {
            return true;
        }
        let g_c = i64::from(idx.scheduled_games_count[c]);
        states
            .iter()
            .all(|st| (st.pct_num(c) + other_max + pts_add) * g_t < t_lo * g_c)
    };

    if !strictly_below(h, other_max_h, 1) || !strictly_below(a, other_max_a, 1) {
        return m;
    }
    if (m & MASK_HOME) != 0 && strictly_below(h, other_max_h, 2) && strictly_below(a, other_max_a, 0)
    {
        return m & !MASK_TIE;
    }
    if (m & MASK_AWAY) != 0 && strictly_below(h, other_max_h, 0) && strictly_below(a, other_max_a, 2)
    {
        return m & !MASK_TIE;
    }
    m
}

#[inline]
fn representative_outcome(mask: u8, preferred: Outcome) -> Outcome {
    let pref_bit = match preferred {
        Outcome::HomeWin => MASK_HOME,
        Outcome::AwayWin => MASK_AWAY,
        Outcome::Tie => MASK_TIE,
        Outcome::Unplayed => 0,
    };
    if (mask & pref_bit) != 0 {
        preferred
    } else if (mask & MASK_HOME) != 0 {
        Outcome::HomeWin
    } else if (mask & MASK_AWAY) != 0 {
        Outcome::AwayWin
    } else {
        Outcome::Tie
    }
}

#[allow(clippy::too_many_arguments)]
fn sweep_varied_games(
    idx: &SeasonIndex,
    state: &mut SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    region: &[u8],
    sweep_masks: &[u8],
    vary: &[bool],
    full_sov_vary: &[bool],
    absorbed: &[bool],
    pos: usize,
    saw_sov_or_sos: &mut bool,
    sov_active_clubs: &mut u64,
    trace_buf: &mut Vec<StepDecision>,
) -> bool {
    if pos == week_games.len() {
        trace_buf.clear();
        let ok = verify_completion(
            idx,
            state,
            rules,
            team,
            target,
            want_make,
            false,
            Some(trace_buf),
        );
        if ok && !*saw_sov_or_sos {
            for d in trace_buf.iter() {
                if matches!(
                    d.step,
                    DecisionKind::Step(StepId::StrengthOfVictory | StepId::StrengthOfSchedule)
                ) {
                    *sov_active_clubs |= d.clubs.0;
                }
            }
            if !sov_sos_invariant_across_non_varied(
                idx,
                state,
                week_games,
                region,
                full_sov_vary,
                absorbed,
                trace_buf,
            ) {
                *saw_sov_or_sos = true;
            }
        }
        return ok;
    }
    if !vary[pos] {
        return sweep_varied_games(
            idx,
            state,
            rules,
            team,
            target,
            want_make,
            week_games,
            region,
            sweep_masks,
            vary,
            full_sov_vary,
            absorbed,
            pos + 1,
            saw_sov_or_sos,
            sov_active_clubs,
            trace_buf,
        );
    }
    let wg = week_games[pos];
    let mask = sweep_masks[pos];
    for (bit, out) in [
        (MASK_HOME, Outcome::HomeWin),
        (MASK_AWAY, Outcome::AwayWin),
        (MASK_TIE, Outcome::Tie),
    ] {
        if (mask & bit) == 0 {
            continue;
        }
        state.apply(idx, wg, out, None);
        let ok = sweep_varied_games(
            idx,
            state,
            rules,
            team,
            target,
            want_make,
            week_games,
            region,
            sweep_masks,
            vary,
            full_sov_vary,
            absorbed,
            pos + 1,
            saw_sov_or_sos,
            sov_active_clubs,
            trace_buf,
        );
        state.unapply(idx, wg);
        if !ok {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn sov_sos_invariant_across_non_varied(
    idx: &SeasonIndex,
    state: &SeasonState,
    week_games: &[usize],
    region: &[u8],
    vary: &[bool],
    absorbed: &[bool],
    trace_buf: &[StepDecision],
) -> bool {
    let has_sov_or_sos = trace_buf.iter().any(|d| {
        matches!(
            d.step,
            DecisionKind::Step(StepId::StrengthOfVictory | StepId::StrengthOfSchedule)
        )
    });
    if !has_sov_or_sos {
        return true;
    }
    if state.scores_complete()
        && trace_buf
            .iter()
            .any(|d| matches!(d.step, DecisionKind::Unknowable(..)))
    {
        return false;
    }

    for dec in trace_buf {
        if matches!(dec.step, DecisionKind::Unknowable(..)) {
            for (v, &wg) in week_games.iter().enumerate() {
                if vary[v] || absorbed[v] || allowed_count(region[v]) <= 1 {
                    continue;
                }
                if (dec.clubs.0 & ((1u64 << idx.home[wg]) | (1u64 << idx.away[wg]))) != 0 {
                    return false;
                }
            }
            continue;
        }
        let is_sov = match dec.step {
            DecisionKind::Step(StepId::StrengthOfVictory) => true,
            DecisionKind::Step(StepId::StrengthOfSchedule) => false,
            _ => continue,
        };

        let weight_opp = |c: usize, o: usize| -> i64 {
            if is_sov {
                if (state.beaten_mask[c] & (1u64 << o)) != 0 {
                    i64::from(state.h2h_w[c * MAX_TEAMS + o])
                } else {
                    0
                }
            } else if (state.played_opp_mask[c] & (1u64 << o)) != 0 {
                i64::from(state.played_opp_count[c * MAX_TEAMS + o])
            } else {
                0
            }
        };

        let ratio_of = |c: usize| -> (i64, i64) {
            let mask = if is_sov {
                state.beaten_mask[c]
            } else {
                state.played_opp_mask[c]
            };
            let mut a = 0i64;
            let mut b = 0i64;
            for o in ClubSet(mask).iter() {
                let w = weight_opp(c, o);
                a += w * state.pct_num(o);
                b += w * state.pct_den(o);
            }
            if is_sov && b == 0 {
                b = 1;
            }
            (a, b)
        };

        let mut num = [0i64; MAX_TEAMS];
        let mut den = [0i64; MAX_TEAMS];
        let mut any_zero_den = false;
        for c in dec.clubs.iter() {
            let (a, b) = ratio_of(c);
            num[c] = a;
            den[c] = b;
            if b == 0 {
                any_zero_den = true;
            }
        }
        if any_zero_den {
            continue;
        }

        let rep = dec.survivors.first().unwrap();
        for c in dec.clubs.iter() {
            if c == rep {
                continue;
            }
            let cur_d = num[rep] * den[c] - num[c] * den[rep];
            let mut min_shift = 0i64;
            let mut max_shift = 0i64;

            for (v, &wg) in week_games.iter().enumerate() {
                if vary[v] || absorbed[v] {
                    continue;
                }
                let m = region[v];
                if allowed_count(m) <= 1 {
                    continue;
                }
                let h = idx.home[wg];
                let a = idx.away[wg];
                if (dec.clubs.0 & ((1u64 << h) | (1u64 << a))) != 0 {
                    return false;
                }
                let coef = (weight_opp(rep, h) - weight_opp(rep, a)) * den[c]
                    - (weight_opp(c, h) - weight_opp(c, a)) * den[rep];
                if coef == 0 {
                    continue;
                }
                let p0 = i64::from(state.result[wg].home_points());
                let mut lo = i64::MAX;
                let mut hi = i64::MIN;
                for (bit, p) in [(MASK_HOME, 2i64), (MASK_AWAY, 0i64), (MASK_TIE, 1i64)] {
                    if (m & bit) != 0 {
                        let val = coef * (p - p0);
                        lo = lo.min(val);
                        hi = hi.max(val);
                    }
                }
                min_shift += lo;
                max_shift += hi;
            }

            if dec.survivors.contains(c) {
                if cur_d + min_shift != 0 || cur_d + max_shift != 0 {
                    return false;
                }
            } else if cur_d + min_shift < 1 {
                return false;
            }
        }
    }

    true
}

#[allow(clippy::too_many_arguments)]
fn region_holds_by_strict_points(
    idx: &SeasonIndex,
    later_state: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    region: &[u8],
) -> bool {
    let g_t = i64::from(idx.scheduled_games_count[team]);
    if g_t == 0 {
        return false;
    }
    let mut min_add = [0i64; MAX_TEAMS];
    let mut max_add = [0i64; MAX_TEAMS];
    for (v, &wg) in week_games.iter().enumerate() {
        let m = region[v];
        let h = idx.home[wg];
        let a = idx.away[wg];
        let mut h_lo = 2i64;
        let mut h_hi = 0i64;
        let mut a_lo = 2i64;
        let mut a_hi = 0i64;
        if (m & MASK_HOME) != 0 {
            h_lo = h_lo.min(2);
            h_hi = h_hi.max(2);
            a_lo = a_lo.min(0);
            a_hi = a_hi.max(0);
        }
        if (m & MASK_AWAY) != 0 {
            h_lo = h_lo.min(0);
            h_hi = h_hi.max(0);
            a_lo = a_lo.min(2);
            a_hi = a_hi.max(2);
        }
        if (m & MASK_TIE) != 0 {
            h_lo = h_lo.min(1);
            h_hi = h_hi.max(1);
            a_lo = a_lo.min(1);
            a_hi = a_hi.max(1);
        }
        min_add[h] += h_lo;
        max_add[h] += h_hi;
        min_add[a] += a_lo;
        max_add[a] += a_hi;
    }

    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];

    if want_make {
        let t_lo = later_state.pct_num(team) + min_add[team];
        let mut can_tie_or_pass = 0usize;
        let mut own_can = 0usize;
        let mut div_has = [false; 16];
        for i in idx.conf_teams[conf].iter() {
            if i == team {
                continue;
            }
            let g_i = i64::from(idx.scheduled_games_count[i]);
            let i_hi = later_state.pct_num(i) + max_add[i];
            if i_hi * g_t >= t_lo * g_i {
                can_tie_or_pass += 1;
                div_has[idx.div_of[i]] = true;
                if idx.div_of[i] == own_div {
                    own_can += 1;
                }
            }
        }
        let wc = can_tie_or_pass - div_has.iter().filter(|&&b| b).count();
        match target {
            ClinchTarget::Division => own_can == 0,
            ClinchTarget::TopSeed => can_tie_or_pass == 0,
            ClinchTarget::Playoffs => own_can == 0 || wc + 1 <= rules.wild_cards,
        }
    } else {
        let t_hi = later_state.pct_num(team) + max_add[team];
        let mut strictly_above = 0usize;
        let mut own_above = 0usize;
        let mut div_has = [false; 16];
        for i in idx.conf_teams[conf].iter() {
            if i == team {
                continue;
            }
            let g_i = i64::from(idx.scheduled_games_count[i]);
            let i_lo = later_state.pct_num(i) + min_add[i];
            if i_lo * g_t > t_hi * g_i {
                strictly_above += 1;
                div_has[idx.div_of[i]] = true;
                if idx.div_of[i] == own_div {
                    own_above += 1;
                }
            }
        }
        let wc = strictly_above - div_has.iter().filter(|&&b| b).count();
        match target {
            ClinchTarget::Division => own_above > 0,
            ClinchTarget::TopSeed => strictly_above > 0,
            ClinchTarget::Playoffs => own_above > 0 && wc >= rules.wild_cards,
        }
    }
}

fn is_week_out_of_reach_on_points(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    outcome: ScenarioOutcome,
    week_games: &[usize],
) -> bool {
    let g_t = i64::from(idx.scheduled_games_count[team]);
    if g_t == 0 {
        return false;
    }
    let mut in_week = vec![false; idx.game_ids.len()];
    for &wg in week_games {
        in_week[wg] = true;
    }

    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];

    if outcome == ScenarioOutcome::Clinch {
        let week_wins_t = week_games
            .iter()
            .filter(|&&g| idx.home[g] == team || idx.away[g] == team)
            .count() as i64;
        let t_final_if_loses_later = baseline.pct_num(team) + 2 * week_wins_t;
        let mut strictly_above = 0usize;
        let mut own_above = 0usize;
        let mut div_has_above = [false; 16];
        for i in idx.conf_teams[conf].iter() {
            if i == team {
                continue;
            }
            let g_i = i64::from(idx.scheduled_games_count[i]);
            let post_from_team = idx.team_games[team]
                .iter()
                .filter(|&&g| {
                    baseline.result[g] == Outcome::Unplayed
                        && !in_week[g]
                        && idx.opponent(g, team) == i
                })
                .count() as i64;
            if (baseline.pct_num(i) + 2 * post_from_team) * g_t > t_final_if_loses_later * g_i {
                strictly_above += 1;
                div_has_above[idx.div_of[i]] = true;
                if idx.div_of[i] == own_div {
                    own_above += 1;
                }
            }
        }
        let wc_above = strictly_above - div_has_above.iter().filter(|&&b| b).count();
        match target {
            ClinchTarget::Division => own_above > 0,
            ClinchTarget::TopSeed => strictly_above > 0,
            ClinchTarget::Playoffs => own_above > 0 && wc_above >= rules.wild_cards,
        }
    } else {
        let post_wins_t = idx.team_games[team]
            .iter()
            .filter(|&&g| baseline.result[g] == Outcome::Unplayed && !in_week[g])
            .count() as i64;
        let t_final_if_wins_later = baseline.pct_num(team) + 2 * post_wins_t;
        let mut can_tie_or_pass = 0usize;
        let mut own_can = 0usize;
        let mut div_has_can = [false; 16];
        for i in idx.conf_teams[conf].iter() {
            if i == team {
                continue;
            }
            let g_i = i64::from(idx.scheduled_games_count[i]);
            let open_i_non_win_t = idx.team_games[i]
                .iter()
                .filter(|&&g| {
                    baseline.result[g] == Outcome::Unplayed
                        && !(!in_week[g] && idx.opponent(g, i) == team)
                })
                .count() as i64;
            let max_i = baseline.pct_num(i) + 2 * open_i_non_win_t;
            if max_i * g_t >= t_final_if_wins_later * g_i {
                can_tie_or_pass += 1;
                div_has_can[idx.div_of[i]] = true;
                if idx.div_of[i] == own_div {
                    own_can += 1;
                }
            }
        }
        let wc_can = can_tie_or_pass - div_has_can.iter().filter(|&&b| b).count();
        let can_miss = match target {
            ClinchTarget::Division => own_can > 0,
            ClinchTarget::TopSeed => can_tie_or_pass > 0,
            ClinchTarget::Playoffs => own_can > 0 && wc_can >= rules.wild_cards,
        };
        !can_miss
    }
}

fn compute_week_weights(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
) -> Vec<i32> {
    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];
    let (direct_contenders, _) =
        compute_pure_sov_pool(idx, baseline, team, target, want_make, week_games);
    let mut in_week = vec![false; idx.game_ids.len()];
    for &wg in week_games {
        in_week[wg] = true;
    }
    let post_wins_t = idx.team_games[team]
        .iter()
        .filter(|&&g| baseline.result[g] == Outcome::Unplayed && !in_week[g])
        .count() as i64;
    let t_post_floor = baseline.pct_num(team) + 2 * post_wins_t;
    let g_t = i64::from(idx.scheduled_games_count[team]).max(1);
    let mut top_contenders = [false; MAX_TEAMS];
    for c in 0..idx.n {
        if c == team || idx.conf_of[c] != conf {
            continue;
        }
        if target == ClinchTarget::Division && idx.div_of[c] != own_div {
            continue;
        }
        let open_c = idx.team_games[c]
            .iter()
            .filter(|&&g| baseline.result[g] == Outcome::Unplayed)
            .count() as i64;
        let g_c = i64::from(idx.scheduled_games_count[c]).max(1);
        if (baseline.pct_num(c) + 2 * open_c) * g_t >= t_post_floor * g_c {
            top_contenders[c] = true;
        }
    }
    let mut sov_mask = idx.scheduled_opp_mask[team];
    for (c, &is_dc) in direct_contenders.iter().enumerate() {
        if is_dc {
            sov_mask |= baseline.beaten_mask[c];
        }
    }

    week_games
        .iter()
        .map(|&g| {
            let h = idx.home[g];
            let a = idx.away[g];
            let mut w = 0i32;
            if h == team || a == team {
                w += 1000;
            }
            if h != team && direct_contenders[h] {
                w += if top_contenders[h] { 30 } else { 5 };
            }
            if a != team && direct_contenders[a] {
                w += if top_contenders[a] { 30 } else { 5 };
            }
            if idx.conf_of[h] == conf
                || idx.conf_of[a] == conf
                || (sov_mask & ((1u64 << h) | (1u64 << a))) != 0
            {
                w += 1;
            }
            w
        })
        .collect()
}

fn compute_favorable_points(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    team: usize,
    target: ClinchTarget,
    outcome: ScenarioOutcome,
    week_games: &[usize],
) -> Vec<i32> {
    let want_make = outcome == ScenarioOutcome::Eliminate;
    let (direct_contenders, _) =
        compute_pure_sov_pool(idx, baseline, team, target, want_make, week_games);
    let pct = |c: usize| -> i64 {
        let d = baseline.pct_den(c).max(1);
        (baseline.pct_num(c) * 1000) / d
    };
    let good = outcome == ScenarioOutcome::Clinch;

    let mut team_open_opp_mask = 0u64;
    for &g in &idx.team_games[team] {
        if baseline.result[g] == Outcome::Unplayed {
            team_open_opp_mask |= 1u64 << idx.opponent(g, team);
        }
    }

    let sov_pref = |o: usize| -> i32 {
        let mut s = 4 * i32::from(baseline.h2h_w[team * MAX_TEAMS + o]);
        if !good && (team_open_opp_mask & (1u64 << o)) != 0 {
            s += 3;
        }
        for (r, &is_dc) in direct_contenders.iter().enumerate() {
            if is_dc && r != team {
                s -= i32::from(baseline.h2h_w[r * MAX_TEAMS + o]);
            }
        }
        s
    };

    week_games
        .iter()
        .map(|&g| {
            let h = idx.home[g];
            let a = idx.away[g];
            if h == team || a == team {
                let home_win = (h == team) == good;
                return if home_win { 2 } else { 0 };
            }
            let rh = direct_contenders[h];
            let ra = direct_contenders[a];
            if rh && !ra {
                return if good { 0 } else { 2 };
            }
            if ra && !rh {
                return if good { 2 } else { 0 };
            }
            if rh && ra {
                let h_stronger = pct(h) >= pct(a);
                return if good {
                    if h_stronger { 0 } else { 2 }
                } else if h_stronger {
                    2
                } else {
                    0
                };
            }
            let hs = sov_pref(h);
            let as_ = sov_pref(a);
            if hs != as_ {
                let pick_home = (hs > as_) == good;
                return if pick_home { 2 } else { 0 };
            }
            2
        })
        .collect()
}

fn render_single_game_condition(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    g: usize,
    mask: u8,
    team: usize,
    target: ClinchTarget,
) -> GameCondition {
    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];
    let open_left = |c: usize| -> i64 {
        idx.team_games[c]
            .iter()
            .filter(|&&gm| baseline.result[gm] == Outcome::Unplayed)
            .count() as i64
    };
    let t_lo = baseline.pct_num(team);
    let t_hi = t_lo + 2 * open_left(team);
    let g_t = i64::from(idx.scheduled_games_count[team]);

    let racing = |i: usize| -> bool {
        if i == team || idx.conf_of[i] != conf {
            return false;
        }
        if target == ClinchTarget::Division && idx.div_of[i] != own_div {
            return false;
        }
        let g_i = i64::from(idx.scheduled_games_count[i]);
        let lo = baseline.pct_num(i);
        let hi = lo + 2 * open_left(i);
        hi * g_t >= t_lo * g_i && lo * g_t <= t_hi * g_i
    };

    let pct = |i: usize| -> f64 {
        let d = baseline.pct_den(i);
        if d == 0 {
            0.5
        } else {
            baseline.pct_num(i) as f64 / d as f64
        }
    };
    let distance = |i: usize| -> f64 { pct(i) - pct(team) };

    let h = idx.home[g];
    let a = idx.away[g];

    let side = if h == team || a == team {
        team
    } else if racing(h) != racing(a) {
        if racing(h) { h } else { a }
    } else if racing(h) {
        let dh = distance(h);
        let da = distance(a);
        if dh.abs() < da.abs() || ((dh.abs() - da.abs()).abs() < 1e-12 && dh < da) {
            h
        } else {
            a
        }
    } else if (mask & MASK_HOME) != 0 && (mask & MASK_AWAY) == 0 {
        a
    } else {
        h
    };

    let win = (mask & if side == h { MASK_HOME } else { MASK_AWAY }) != 0;
    let loss = (mask & if side == h { MASK_AWAY } else { MASK_HOME }) != 0;
    let tie = (mask & MASK_TIE) != 0;
    let result = if win && tie {
        TeamResult::WinOrTie
    } else if loss && tie {
        TeamResult::LossOrTie
    } else if win && loss {
        TeamResult::WinOrLoss
    } else if win {
        TeamResult::Win
    } else if loss {
        TeamResult::Loss
    } else {
        TeamResult::Tie
    };

    let mut results = Vec::new();
    if (mask & MASK_HOME) != 0 {
        results.push(GameResult::Home);
    }
    if (mask & MASK_AWAY) != 0 {
        results.push(GameResult::Away);
    }
    if (mask & MASK_TIE) != 0 {
        results.push(GameResult::Tie);
    }

    GameCondition {
        game: idx.game_ids[g].clone(),
        results,
        team: idx.team_ids[side].clone(),
        result,
    }
}

fn render_cube_conditions(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    week_games: &[usize],
    cube: &[u8],
    team: usize,
    target: ClinchTarget,
    own_game_pos: Option<usize>,
) -> Vec<ScenarioCondition> {
    let mut vars: Vec<usize> = (0..cube.len()).filter(|&v| cube[v] != MASK_ANY).collect();
    if let Some(og) = own_game_pos
        && vars.contains(&og)
    {
        vars.sort_by(|&a, &b| {
            if a == og {
                std::cmp::Ordering::Less
            } else if b == og {
                std::cmp::Ordering::Greater
            } else {
                a.cmp(&b)
            }
        });
    }

    vars.into_iter()
        .map(|v| {
            ScenarioCondition::Game(render_single_game_condition(
                idx,
                baseline,
                week_games[v],
                cube[v],
                team,
                target,
            ))
        })
        .collect()
}

fn render_sov_way_conditions(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    week_games: &[usize],
    sw: &SovThresholdWay,
    team: usize,
    target: ClinchTarget,
    own_game_pos: Option<usize>,
) -> Vec<ScenarioCondition> {
    let mut out = render_cube_conditions(
        idx,
        baseline,
        week_games,
        &sw.direct_cube,
        team,
        target,
        own_game_pos,
    );

    let mut sov_games: Vec<GameCondition> = sw
        .sov_vars
        .iter()
        .map(|&(wv, fav_h)| {
            let g = week_games[wv];
            let fav_team = if fav_h { idx.home[g] } else { idx.away[g] };
            GameCondition {
                game: idx.game_ids[g].clone(),
                results: vec![if fav_h {
                    GameResult::Home
                } else {
                    GameResult::Away
                }],
                team: idx.team_ids[fav_team].clone(),
                result: TeamResult::Win,
            }
        })
        .collect();

    sov_games.sort_by(|a, b| a.team.cmp(&b.team).then_with(|| a.game.cmp(&b.game)));

    out.push(ScenarioCondition::AtLeast {
        kind: AtLeastKind::AtLeast,
        min_half_wins: sw.min_half_wins,
        games: sov_games,
    });
    out
}
