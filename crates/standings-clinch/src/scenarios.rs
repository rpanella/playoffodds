//! 0-day clinch/elimination statuses and MARCO-driven weekly scenario enumeration,
//! with pure-Rust post-week witness repair,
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
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use standings_core::{
    ClinchTarget, ClubSet, DecisionKind, InputError, MAX_TEAMS, Outcome, RulesModule,
    STANDINGS_VERSION, SeasonIndex, SeasonState, StandingsInput, StepDecision, StepId,
    prepare_season, select_rules, verify_completion,
};

use crate::ask::{Answer, AskOptions, Asker, Method, Mode, Proof, Stop};
use crate::earlier::{EarlierReport, EarlierScenarios, earlier_ways, results_to_mask};
use crate::fullset::{PAIRS_IN_A_RUN, check_proof_records, check_written, inside_union};
use crate::cpsat::solver_available;
use crate::implicants::{
    Cube, MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE, absorb, allowed_count, covers, games_set, meets, prime_implicants,
};
use crate::points_bnb::{
    cube_out_of_reach_on_points, exact_combinatorial_search_with_ties,
    try_widen_out_of_reach_point,
};

pub const CLINCH_METHOD: &str = "exact-tiebreaks@1";
/// The method of the lists. An output of another method is not carried into a run: its ways were not proven under
/// this engine's rules (`@2` is the engine before every kept way had its second proof, and the TypeScript engine).
pub const SCENARIO_METHOD: &str = "exact-scenarios@3";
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
    /// The status rests on the solver: no search has proven it.
    #[serde(default)]
    pub by_solver: bool,
    /// The same for `controls_destiny`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub destiny_by_solver: bool,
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
    /// Questions on which the engine contradicted itself. Their statuses are left open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub faults: Vec<String>,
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

/// One condition of a way: a game of the week and the results the way allows it, told from one club's side.
///
/// A condition is read only if it is a plain one. An object that also names a kind, or counts wins over several
/// games as the engine before the rebuild wrote them, means something else than its plain fields say, so it is
/// refused, and with it the list and the output it stands in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "GameConditionAsRead")]
pub struct GameCondition {
    pub game: String,
    pub results: Vec<GameResult>,
    pub team: String,
    pub result: TeamResult,
}

#[derive(Deserialize)]
struct GameConditionAsRead {
    game: String,
    results: Vec<GameResult>,
    team: String,
    result: TeamResult,
    #[serde(default)]
    kind: Option<IgnoredAny>,
    #[serde(default)]
    min_half_wins: Option<IgnoredAny>,
    #[serde(default)]
    games: Option<IgnoredAny>,
}

impl TryFrom<GameConditionAsRead> for GameCondition {
    type Error = String;

    fn try_from(read: GameConditionAsRead) -> Result<Self, String> {
        plain_only(read.kind.is_some() || read.min_half_wins.is_some() || read.games.is_some())?;
        Ok(Self { game: read.game, results: read.results, team: read.team, result: read.result })
    }
}

/// Refuses a condition that has a field of the conditions that are not plain ones.
pub(crate) fn plain_only(has_another_kind: bool) -> Result<(), String> {
    if has_another_kind {
        Err("a condition with `kind`, `min_half_wins` or `games` is not a plain one, and only plain ones are read".to_string())
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scenario {
    pub team: String,
    pub target: ClinchTarget,
    pub outcome: ScenarioOutcome,
    pub complete: bool,
    pub alternatives: Vec<Vec<GameCondition>>,
    #[serde(default)]
    pub cubes: usize,
    #[serde(default)]
    pub cegar_cuts: usize,
    #[serde(default)]
    pub runtime_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earlier_ways: Option<usize>,
    /// Whether any written way rests on the solver.
    #[serde(default)]
    pub by_solver: bool,
    /// For each written way, in the order of `alternatives`, whether it rests on the solver: whether the ways of the
    /// list that a search proved do not cover it on their own. Left out when no way does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ways_by_solver: Vec<bool>,
    /// The kept ways that rest on the solver and that the ways a search proved do not cover. They are what a search
    /// has to prove again before a way that rests on the solver is shown; the written ways follow from the kept
    /// ways by the merge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub solver_kept: Vec<Vec<GameCondition>>,
    /// The ways that a search proved, on a list that rests on the solver. With `solver_kept` they are what the
    /// list holds: the next run starts from them, and what the list says of each written way can be worked out
    /// from them again. A list that does not rest on the solver has no need of them: a search proved all of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub search_kept: Vec<Vec<GameCondition>>,
    /// Regions of results that the list found possible: for every combination of results inside one, some
    /// completion of the season leaves the question open. A sample, written only by a run that is asked for it
    /// (`ScenarioOptions::regions`), and then for every list, also one that found none: the gate's region test
    /// looks at them, and has to tell a list without regions from a run that was not asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regions: Option<Vec<Vec<GameCondition>>>,
    /// Why the list was stopped, if the engine contradicted itself on it. Such a list is not written: it is named
    /// under `faults` of the output.
    #[serde(skip)]
    pub fault: Option<String>,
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
    /// Lists on which the engine contradicted itself. They are not among `scenarios`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub faults: Vec<String>,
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
        faults: Vec<String>,
        /// The targets (division, playoffs, top seed) with a fault in one of their questions.
        faulted: [bool; 3],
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
            // The question has no clock of its own: it is stopped when its pass, or the run, is over.
            let stop_at = match (cap.map(|c| Instant::now() + c), run_end) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let mode = if wins_out { Mode::WinsOut } else { Mode::Plain };
            let options = AskOptions { stop_at, cut_at: run_end, ..AskOptions::default() };
            let mut asker = Asker::new(&idx, &baseline, rules, team, target, want_make, mode, &[], options);
            let answer = match asker.ask(&[]) {
                Ok(Answer::Possible { .. }) => Ok((true, false)),
                Ok(Answer::Impossible { by: Method::Search, .. }) => Ok((false, false)),
                // An "impossible" of the solver settles a status only with its second proof, as for a kept way.
                Ok(Answer::Impossible { by: Method::Solver, .. }) => {
                    asker.second_proof(&[]).map(|proof| (false, proof != Proof::Search))
                }
                Err(stop) => Err(stop),
            };
            let (res, by_sol, tried_ms) = match answer {
                Ok((found, by_solver)) => (Some(found), by_solver, req_ms),
                Err(Stop::Stopped) => (None, false, req_ms),
                // The engine contradicted itself: the status stays open and the question is not asked again.
                Err(Stop::Fault(why)) => {
                    st.faults.push(format!("{} {target:?}: {why}", idx.team_ids[team]));
                    st.faulted[slot_of(target, false, false)] = true;
                    (None, false, u128::MAX)
                }
            };
            st.cache[sl] = CachedAns {
                tried_ms: Some(tried_ms),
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

        // "Controls its own destiny": no completion in which the team wins out misses the target. Each answer comes
        // with the mark of resting on the solver; a "yes" taken from another target's answer takes that mark along.
        let mut dest_div: (Option<bool>, bool) = (None, false);
        let mut dest_po: (Option<bool>, bool) = (None, false);
        let mut dest_top: (Option<bool>, bool) = (None, false);

        if opts.destiny {
            let mut controls = |target: ClinchTarget| -> (Option<bool>, bool) {
                let (can_miss, by_solver) = ask(target, false, true, dest_limit);
                (can_miss.map(|miss| !miss), by_solver)
            };
            let st_div = status_of(ClinchTarget::Division);
            if st_div == ClinchState::Alive {
                dest_div = controls(ClinchTarget::Division);
            }
            let wins_out_div = st_div == ClinchState::Clinched || dest_div.0 == Some(true);
            let wins_out_div_by_solver = if st_div == ClinchState::Clinched { miss_div_sol } else { dest_div.1 };
            let cant_win_out_div = st_div == ClinchState::Eliminated || dest_div.0 == Some(false);

            let st_po = status_of(ClinchTarget::Playoffs);
            if st_po == ClinchState::Alive {
                dest_po = if wins_out_div {
                    (Some(true), wins_out_div_by_solver)
                } else {
                    controls(ClinchTarget::Playoffs)
                };
            }

            if rules.byes > 0 {
                let st_top = status_of(ClinchTarget::TopSeed);
                if st_top == ClinchState::Alive {
                    dest_top = if cant_win_out_div || dest_po.0 == Some(false) {
                        (Some(false), false)
                    } else {
                        controls(ClinchTarget::TopSeed)
                    };
                    if dest_top.0 == Some(true) {
                        if st_div == ClinchState::Alive && dest_div.0.is_none() {
                            dest_div = dest_top;
                        }
                        if st_po == ClinchState::Alive && dest_po.0.is_none() {
                            dest_po = dest_top;
                        }
                    }
                }
            }
        }

        let mut team_out = Vec::with_capacity(targets.len());
        let mut any_open = false;
        for &t in &targets {
            // A target with a fault in one of its questions stays open, whatever the other targets imply for it.
            if st.faulted[slot_of(t, false, false)] {
                team_out.push(ClinchStatus {
                    team: idx.team_ids[team].clone(),
                    target: t,
                    status: ClinchState::Alive,
                    controls_destiny: None,
                    timed_out: true,
                    by_solver: false,
                    destiny_by_solver: false,
                });
                continue;
            }
            let (miss, miss_sol) = get_miss(t);
            let (make, make_sol) = get_make(t);
            let status = status_of(t);
            let undecided = status == ClinchState::Alive && (miss.is_none() || make.is_none());
            if undecided {
                any_open = true;
            }
            let (controls_destiny, destiny_by_solver) = if status == ClinchState::Alive && opts.destiny {
                match t {
                    ClinchTarget::Division => dest_div,
                    ClinchTarget::Playoffs => dest_po,
                    ClinchTarget::TopSeed => dest_top,
                }
            } else {
                (None, false)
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
                destiny_by_solver: destiny_by_solver && controls_destiny == Some(true),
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
            faults: Vec::new(),
            faulted: [false; 3],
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

    let faults: Vec<String> = states.iter().flat_map(|s| s.faults.iter().cloned()).collect();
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
        faults,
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
    /// How many of the regions that a list found possible go into the output, spread over the run of the list.
    /// None unless a test run asks for them.
    pub regions: usize,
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

    // Statuses that are not handed in are part of this run: they use its time, and a fault in them is its fault.
    let mut status_faults: Vec<String> = Vec::new();
    let statuses = match &opts.statuses {
        Some(st) => st.clone(),
        None => {
            let mut clinch_opts = ClinchOptions::default();
            if let Some(limit) = opts.total_time_limit {
                let left = limit.saturating_sub(started.elapsed());
                clinch_opts.total_time_limit = Some(clinch_opts.total_time_limit.map_or(left, |own| own.min(left)));
            }
            let clinch = compute_clinch(input, &clinch_opts)?;
            status_faults = clinch.faults;
            clinch.statuses
        }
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
        top_clinch: Proven,
        div_clinch: Proven,
        elim_non_top: Vec<ClinchTarget>,
        elim_non_top_scenarios: Vec<Scenario>,
        playoffs_elim: Proven,
        div_elim: Proven,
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
                top_clinch: Proven::default(),
                div_clinch: Proven::default(),
                elim_non_top,
                elim_non_top_scenarios: Vec::new(),
                playoffs_elim: Proven::default(),
                div_elim: Proven::default(),
                open_top_elim,
                top_elim_scenario: None,
            }
        })
        .collect();

    // The ways a list starts from out of an earlier run, with those of them that do not rest on the solver.
    let carried_for = |key: &(String, ClinchTarget, ScenarioOutcome)| -> Proven {
        let of = |map: &std::collections::HashMap<(String, ClinchTarget, ScenarioOutcome), Vec<Cube>>| map.get(key).cloned().unwrap_or_default();
        earlier_res.as_ref().map_or_else(Proven::default, |er| Proven { ways: of(&er.ways), by_search: of(&er.by_search) })
    };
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

    let merge_inherited = |a: &Proven, b: &Proven| -> Proven {
        let merge = |a: &[Cube], b: &[Cube]| -> Vec<Cube> {
            let mut out: Vec<Cube> = a.to_vec();
            for c in b {
                if !out.iter().any(|x| covers(x, c)) {
                    out.push(c.clone());
                }
            }
            out
        };
        Proven { ways: merge(&a.ways, &b.ways), by_search: merge(&a.by_search, &b.by_search) }
    };

    // Phase 1: Clinch lists across all teams (`TopSeed => Division => Playoffs`).
    let run_clinch_team = |tw: &mut TeamWork, q_lim: Option<Duration>, retry_only: bool| {
        let last_pass = retry_only || !use_two_pass;
        let team = tw.team;
        let team_id = &idx.team_ids[team];
        for (pos, &target) in tw.clinch_targets.iter().enumerate() {
            if retry_only && (tw.clinch_scenarios[pos].complete || tw.clinch_scenarios[pos].fault.is_some()) {
                continue;
            }
            let borrowed = match target {
                ClinchTarget::TopSeed => Proven::default(),
                ClinchTarget::Division => tw.top_clinch.clone(),
                ClinchTarget::Playoffs => merge_inherited(&tw.top_clinch, &tw.div_clinch),
            };
            let carried = carried_for(&(team_id.clone(), target, ScenarioOutcome::Clinch));
            let sc = solve_scenario_list(
                &idx,
                &baseline,
                rules,
                team,
                target,
                ScenarioOutcome::Clinch,
                &week_games,
                &borrowed,
                &carried,
                q_lim,
                deadline,
                opts.regions,
            );
            // A list lends its ways only once it is final: complete, or not to be tried again. A list that is tried
            // again can end in a fault, and what it lent before would stay in the lists that finished with it.
            let lends = sc.scenario.fault.is_none() && (sc.scenario.complete || last_pass);
            let lent = if lends { sc.kept } else { Proven::default() };
            match target {
                ClinchTarget::TopSeed => tw.top_clinch = lent,
                ClinchTarget::Division => tw.div_clinch = lent,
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
        let last_pass = retry_only || !use_two_pass;
        let team = tw.team;
        let team_id = &idx.team_ids[team];
        for (pos, &target) in tw.elim_non_top.iter().enumerate() {
            if retry_only && (tw.elim_non_top_scenarios[pos].complete || tw.elim_non_top_scenarios[pos].fault.is_some()) {
                continue;
            }
            let borrowed = match target {
                ClinchTarget::Playoffs => Proven::default(),
                ClinchTarget::Division => tw.playoffs_elim.clone(),
                ClinchTarget::TopSeed => unreachable!(),
            };
            let carried = carried_for(&(team_id.clone(), target, ScenarioOutcome::Eliminate));
            let sc = solve_scenario_list(
                &idx,
                &baseline,
                rules,
                team,
                target,
                ScenarioOutcome::Eliminate,
                &week_games,
                &borrowed,
                &carried,
                q_lim,
                deadline,
                opts.regions,
            );
            // A list lends its ways only once it is final: complete, or not to be tried again. A list that is tried
            // again can end in a fault, and what it lent before would stay in the lists that finished with it.
            let lends = sc.scenario.fault.is_none() && (sc.scenario.complete || last_pass);
            let lent = if lends { sc.kept } else { Proven::default() };
            match target {
                ClinchTarget::Playoffs => tw.playoffs_elim = lent,
                ClinchTarget::Division => tw.div_elim = lent,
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
        if tw.top_elim_scenario.as_ref().is_some_and(|s| s.complete || s.fault.is_some()) {
            return;
        }
        let team = tw.team;
        let team_id = &idx.team_ids[team];
        let borrowed = merge_inherited(&tw.playoffs_elim, &tw.div_elim);
        let carried = carried_for(&(team_id.clone(), ClinchTarget::TopSeed, ScenarioOutcome::Eliminate));
        let sc = solve_scenario_list(
            &idx,
            &baseline,
            rules,
            team,
            ClinchTarget::TopSeed,
            ScenarioOutcome::Eliminate,
            &week_games,
            &borrowed,
            &carried,
            q_lim,
            deadline,
            opts.regions,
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
    let mut faults: Vec<String> = status_faults.into_iter().map(|fault| format!("status of {fault}")).collect();
    for tw in team_works {
        for list in tw.clinch_scenarios.into_iter().chain(tw.elim_non_top_scenarios).chain(tw.top_elim_scenario) {
            match &list.fault {
                Some(why) => faults.push(format!("{} {:?} {:?}: {why}", list.team, list.target, list.outcome)),
                None => scenarios_out.push(list),
            }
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
        faults,
        runtime_ms: started.elapsed().as_millis() as u64,
    })
}

struct ListSolveResult {
    scenario: Scenario,
    /// What the list holds as proven, which is what it lends.
    kept: Proven,
}

/// Ways that a list holds as proven, and the ways that a search proved: ways of the list, as they stand or because
/// they lie inside a way a search proved, and ways that the list was handed as proven by a search, which its own
/// ways cover. A way of the list that those do not cover together rests on the solver. How a way was proven goes
/// with it where the way goes: to the list that borrows it, into the output, and from there into the next run.
#[derive(Clone, Default)]
struct Proven {
    ways: Vec<Cube>,
    by_search: Vec<Cube>,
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
    borrowed: &Proven,
    carried: &Proven,
    question_limit: Option<Duration>,
    run_deadline: Option<Instant>,
    regions_wanted: usize,
) -> ListSolveResult {
    let (inherited_kept, earlier_carried) = (borrowed.ways.as_slice(), carried.ways.as_slice());
    let started = Instant::now();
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
    let own_limit = question_limit.map(|d| started + d);
    let mut list_deadline = earliest(own_limit, explore_run_cap);
    let mut clock = ListClock {
        own_limit,
        questions_cap: explore_run_cap,
        proofs_stop: earliest(list_deadline.map(|dl| dl + SECOND_PROOF_TIME), run_deadline),
        in_proofs: Duration::ZERO,
    };

    let earlier_ways_opt = if earlier_carried.is_empty() {
        None
    } else {
        Some(earlier_carried.len())
    };

    // A list that is stopped before it starts keeps what it was given, and is incomplete: the ways carried from an
    // earlier run and the ways borrowed from the stronger target. Both were proven where they were kept.
    if let Some(dl) = list_deadline
        && Instant::now() >= dl
    {
        let given = Proven {
            ways: [inherited_kept, earlier_carried].concat(),
            by_search: [borrowed.by_search.as_slice(), carried.by_search.as_slice()].concat(),
        };
        let (written, fault) = match write_list(idx, baseline, week_games, team, target, own_game_pos, &given, false) {
            Ok(written) => (written, None),
            Err(why) => (Written::default(), Some(why)),
        };
        return ListSolveResult {
            scenario: Scenario {
                team: idx.team_ids[team].clone(),
                target,
                outcome,
                complete: false,
                cubes: 0,
                cegar_cuts: 0,
                runtime_ms: started.elapsed().as_millis() as u64,
                earlier_ways: earlier_ways_opt,
                by_solver: written.ways_by_solver.contains(&true),
                alternatives: written.alternatives,
                ways_by_solver: written.ways_by_solver,
                solver_kept: written.solver_kept,
                search_kept: written.search_kept,
                regions: (regions_wanted > 0).then(Vec::new),
                fault,
            },
            kept: written.kept,
        };
    }

    // 0. Instant mid-season points-only out-of-reach filter (`scenarios.ts:outOfReach`)
    if earlier_carried.is_empty()
        && inherited_kept.is_empty()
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
                ways_by_solver: Vec::new(),
                solver_kept: Vec::new(),
                search_kept: Vec::new(),
                // Every result of the week is one region: a way without conditions.
                regions: (regions_wanted > 0).then(|| vec![Vec::new()]),
                fault: None,
            },
            kept: Proven::default(),
        };
    }

    let weights = compute_week_weights(idx, baseline, team, target, want_make, week_games);
    let fav_pts = compute_favorable_points(idx, baseline, team, target, outcome, week_games);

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

    let mut asker = Asker::new(
        idx,
        baseline,
        rules,
        team,
        target,
        want_make,
        Mode::Plain,
        week_games,
        AskOptions { stop_at: list_deadline, cut_at: list_deadline, ..AskOptions::default() },
    );
    // The ways a search answered impossible as they stand. A way inside one of them is proven; any other gets its
    // second proof before the list keeps it (`prove_to_keep`).
    let mut search_proven: Vec<Cube> = Vec::new();
    // What stopped this list, if the engine contradicted itself on it. Such a list is not written.
    let mut fault: Option<String> = None;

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
    // The ways that a search proved: those the list was handed as such, from an earlier run and from the stronger
    // target, and the ways it keeps that a search proved. The lender's are the list's from the start: a borrowed
    // way can end inside a kept way without being looked at, and what a search proved of it still holds.
    let mut kept_by_search: Vec<Cube> = [carried.by_search.as_slice(), borrowed.by_search.as_slice()].concat();
    let mut known_unsat_cubes: Vec<Cube> = Vec::new();
    let mut seen_sat_points: Vec<Cube> = Vec::new();
    let mut learned_regions: Vec<Cube> = Vec::new();
    // Every region of results the list found possible, as it was found (`note_region`). The map leaves them out
    // of the questions; here they are held against the ways.
    let mut possible_regions: Vec<Cube> = Vec::new();
    let mut saved_witnesses: Vec<SavedWitness> = Vec::new();
    let mut cubes_examined = 0usize;
    let mut complete = true;

    // Seed carried ways from `earlier_scenarios` (`D86`) without re-searching them!
    for c in earlier_carried {
        block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, c);
        known_unsat_cubes.push(c.clone());
        kept_cubes.push(c.clone());
    }

    // The ways borrowed from the stronger target.
    // Once the list is stopped, the borrowed ways that are left stay as they were borrowed.
    let mut stopped_in_borrowed = false;
    for inh in inherited_kept {
        if map_exhausted {
            break;
        }
        // A borrowed way is looked at before anything is done with it, whether it is then widened or kept as it is:
        // the widening of the ways before it may have found results possible that it holds.
        if seen_sat_points.iter().any(|point| covers(inh, point)) {
            fault = Some(contradiction(&asker, inh));
            complete = false;
            break;
        }
        known_unsat_cubes.push(inh.clone());
        // The widening can go through many ways without a question, so the stop is looked at here as well.
        if !stopped_in_borrowed && list_deadline.is_some_and(|dl| Instant::now() >= dl) {
            stopped_in_borrowed = true;
            complete = false;
        }
        // A way borrowed from the stronger target, widened for this one. The wider way is a new claim and is proven
        // as it stands before it is kept. Where the list is stopped first, the way stays as it was borrowed.
        let as_borrowed = |way: &Cube| (way.clone(), borrowed.by_search.iter().any(|proven| covers(proven, way)));
        let (widened, by_search) = if stopped_in_borrowed {
            as_borrowed(inh)
        } else {
            let widened = widen(
                inh,
                &weights,
                &kept_cubes,
                &mut known_unsat_cubes,
                &mut search_proven,
                &mut asker,
                &mut seen_sat_points,
                &possible_regions,
                &mut saved_witnesses,
                idx,
                baseline,
                rules,
                team,
                target,
                want_make,
                week_games,
            )
            .and_then(|way| {
                let by_solver = prove_to_keep(
                    &mut asker,
                    &mut clock,
                    &way,
                    &mut search_proven,
                    &kept_by_search,
                    [&kept_cubes, inherited_kept],
                    &seen_sat_points,
                    &possible_regions,
                )?;
                Ok((way, by_solver))
            });
            list_deadline = clock.questions_stop();
            match widened {
                Ok((way, by_solver)) => (way, !by_solver),
                Err(Stop::Stopped) => {
                    complete = false;
                    stopped_in_borrowed = true;
                    as_borrowed(inh)
                }
                Err(Stop::Fault(why)) => {
                    fault = Some(why);
                    complete = false;
                    break;
                }
            }
        };
        block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &widened);
        known_unsat_cubes.push(widened.clone());
        if by_search && !kept_by_search.iter().any(|proven| covers(proven, &widened)) {
            kept_by_search.push(widened.clone());
        }
        kept_cubes.push(widened);
    }

    let max_dev = dev_lits.len();
    let mut cur_dev_bound: usize = 0;
    let mut bound_lit_cache: Vec<Option<Literal>> = vec![None; max_dev + 1];
    let mut scratch_generalize = SeasonState::new(idx);
    let mut scratch_adapt = SeasonState::new(idx);

    if post_non_team_open.len() > 32 && fault.is_none() {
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
            let Some(mut cube) = stack.pop() else {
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
                if kept_cubes.iter().any(|kc| covers(kc, &cube)) {
                    break 'examine;
                }
                let narrow_st = narrow_by_regions(&mut cube, &learned_regions);
                if matches!(narrow_st, NarrowState::Inside) {
                    break 'examine;
                }
                if kept_cubes.iter().any(|kc| covers(kc, &cube)) {
                    break 'examine;
                }

                let mut probe_pt_opt: Option<Cube> = None;
                {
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
                    if let Err(why) = note_region(&mut possible_regions, &oor_reg, &known_unsat_cubes, &kept_cubes, &asker) {
                        fault = Some(why);
                        complete = false;
                        break 'topdown;
                    }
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
                        if let Err(why) = note_region(&mut possible_regions, &wide_reg, &known_unsat_cubes, &kept_cubes, &asker) {
                            fault = Some(why);
                            complete = false;
                            break 'topdown;
                        }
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
                    match asker.ask(&cube) {
                        Ok(Answer::Impossible { way: core_cube, by }) => {
                            if let Err(why) = note_impossible(&mut known_unsat_cubes, &mut search_proven, &core_cube, by, &possible_regions, &asker) {
                                fault = Some(why);
                                complete = false;
                                break 'topdown;
                            }
                            let mut start_core = cube.clone();
                            for u in 0..w {
                                if core_cube[u] == MASK_ANY {
                                    start_core[u] = MASK_ANY;
                                }
                            }
                            let prev_saved = saved_witnesses.len();
                            let prime = match widen(
                                &start_core,
                                &weights,
                                &kept_cubes,
                                &mut known_unsat_cubes,
                                &mut search_proven,
                                &mut asker,
                                &mut seen_sat_points,
                                &possible_regions,
                                &mut saved_witnesses,
                                idx,
                                baseline,
                                rules,
                                team,
                                target,
                                want_make,
                                week_games,
                            ) {
                                Ok(way) => way,
                                // Stopped while widening: the way stays as it was proven.
                                Err(Stop::Stopped) => {
                                    complete = false;
                                    start_core.clone()
                                }
                                Err(Stop::Fault(why)) => {
                                    fault = Some(why);
                                    complete = false;
                                    break 'topdown;
                                }
                            };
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
                                    if let Err(why) = note_region(&mut possible_regions, &reg, &known_unsat_cubes, &kept_cubes, &asker) {
                                        fault = Some(why);
                                        complete = false;
                                        break 'topdown;
                                    }
                                    block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &reg);
                                    learn_region(&mut learned_regions, reg);
                                }
                            }
                            let proven = prove_to_keep(
                                &mut asker,
                                &mut clock,
                                &prime,
                                &mut search_proven,
                                &kept_by_search,
                                [&kept_cubes, inherited_kept],
                                &seen_sat_points,
                                &possible_regions,
                            );
                            list_deadline = clock.questions_stop();
                            match proven {
                                Ok(true) => {}
                                Ok(false) => kept_by_search.push(prime.clone()),
                                // Stopped before the proof: the way is not kept.
                                Err(Stop::Stopped) => {
                                    complete = false;
                                    break 'topdown;
                                }
                                Err(Stop::Fault(why)) => {
                                    fault = Some(why);
                                    complete = false;
                                    break 'topdown;
                                }
                            }
                            record_known_unsat(&mut known_unsat_cubes, &prime);
                            block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &prime);
                            kept_cubes.push(prime);
                            break 'examine;
                        }
                        Ok(Answer::Possible { results, .. }) => {
                            found_witness = Some(results);
                        }
                        Err(Stop::Stopped) => {
                            complete = false;
                            break 'topdown;
                        }
                        Err(Stop::Fault(why)) => {
                            fault = Some(why);
                            complete = false;
                            break 'topdown;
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
                    if let Err(why) = note_possible(&mut seen_sat_points, &w_pt, &known_unsat_cubes, &kept_cubes, &asker) {
                        fault = Some(why);
                        complete = false;
                        break 'topdown;
                    }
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
                    if let Err(why) = note_region(&mut possible_regions, &alive_region, &known_unsat_cubes, &kept_cubes, &asker) {
                        fault = Some(why);
                        complete = false;
                        break 'topdown;
                    }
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
                            if let Err(why) = note_region(&mut possible_regions, &wide_reg, &known_unsat_cubes, &kept_cubes, &asker) {
                                fault = Some(why);
                                complete = false;
                                break 'topdown;
                            }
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
        }
    }
    if post_non_team_open.len() <= 32 && fault.is_none() {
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
            if let Err(why) = note_possible(&mut seen_sat_points, &point_cube, &known_unsat_cubes, &kept_cubes, &asker) {
                fault = Some(why);
                complete = false;
                break 'marco;
            }
            if let Err(why) = note_region(&mut possible_regions, &oor_region, &known_unsat_cubes, &kept_cubes, &asker) {
                fault = Some(why);
                complete = false;
                break 'marco;
            }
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
            if let Err(why) = note_possible(&mut seen_sat_points, &point_cube, &known_unsat_cubes, &kept_cubes, &asker) {
                fault = Some(why);
                complete = false;
                break 'marco;
            }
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
            if let Err(why) = note_region(&mut possible_regions, &alive_region, &known_unsat_cubes, &kept_cubes, &asker) {
                fault = Some(why);
                complete = false;
                break 'marco;
            }
            block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &alive_region);
            record_sat_region(&mut learned_regions, alive_region);
            continue 'marco;
        }

        match asker.ask(&point_cube) {
            Err(Stop::Stopped) => {
                complete = false;
                break 'marco;
            }
            Err(Stop::Fault(why)) => {
                fault = Some(why);
                complete = false;
                break 'marco;
            }
            Ok(Answer::Impossible { way: core_cube, by }) => {
                if let Err(why) = note_impossible(&mut known_unsat_cubes, &mut search_proven, &core_cube, by, &possible_regions, &asker) {
                    fault = Some(why);
                    complete = false;
                    break 'marco;
                }
                let prime = match widen(
                    &core_cube,
                    &weights,
                    &kept_cubes,
                    &mut known_unsat_cubes,
                    &mut search_proven,
                    &mut asker,
                    &mut seen_sat_points,
                    &possible_regions,
                    &mut saved_witnesses,
                    idx,
                    baseline,
                    rules,
                    team,
                    target,
                    want_make,
                    week_games,
                ) {
                    Ok(way) => way,
                    // Stopped while widening: the way stays as it was proven.
                    Err(Stop::Stopped) => {
                        complete = false;
                        core_cube.clone()
                    }
                    Err(Stop::Fault(why)) => {
                        fault = Some(why);
                        complete = false;
                        break 'marco;
                    }
                };
                let proven = prove_to_keep(
                    &mut asker,
                    &mut clock,
                    &prime,
                    &mut search_proven,
                    &kept_by_search,
                    [&kept_cubes, inherited_kept],
                    &seen_sat_points,
                    &possible_regions,
                );
                list_deadline = clock.questions_stop();
                match proven {
                    Ok(true) => {}
                    Ok(false) => kept_by_search.push(prime.clone()),
                    // Stopped before the proof: the way is not kept.
                    Err(Stop::Stopped) => {
                        complete = false;
                        break 'marco;
                    }
                    Err(Stop::Fault(why)) => {
                        fault = Some(why);
                        complete = false;
                        break 'marco;
                    }
                }
                block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &prime);
                record_known_unsat(&mut known_unsat_cubes, &prime);
                kept_cubes.push(prime);
            }
            Ok(Answer::Possible { results: witness_results, .. }) => {
                // Keep raw witness for `generalize_witness_region` (retains interior two-sided NFC slack!),
                // and save both raw and relaxed witnesses into `saved_witnesses`!
                if let Err(why) = note_possible(&mut seen_sat_points, &point_cube, &known_unsat_cubes, &kept_cubes, &asker) {
                    fault = Some(why);
                    complete = false;
                    break 'marco;
                }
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
                if let Err(why) = note_region(&mut possible_regions, &alive_region, &known_unsat_cubes, &kept_cubes, &asker) {
                    fault = Some(why);
                    complete = false;
                    break 'marco;
                }
                block_cube_in_map(&mut map_solver, &m_vars, &mut map_exhausted, &alive_region);
                record_sat_region(&mut learned_regions, alive_region);
            }
        }
    }
    }

    // Every kept way was proven as it stands when it was kept, so only proven ways are written, merged or not.
    let written = if fault.is_some() {
        Written::default()
    } else {
        let held = Proven { ways: kept_cubes, by_search: kept_by_search };
        match write_list(idx, baseline, week_games, team, target, own_game_pos, &held, complete) {
            Ok(written) => written,
            Err(why) => {
                fault = Some(why);
                complete = false;
                Written::default()
            }
        }
    };

    // A sample of the regions, spread over the run of the list.
    let regions: Vec<Vec<GameCondition>> = (0..regions_wanted.min(possible_regions.len()))
        .map(|i| &possible_regions[i * possible_regions.len() / regions_wanted.min(possible_regions.len())])
        .map(|region| render_cube_conditions(idx, baseline, week_games, region, team, target, own_game_pos))
        .collect();

    ListSolveResult {
        scenario: Scenario {
            team: idx.team_ids[team].clone(),
            target,
            outcome,
            complete,
            cegar_cuts: asker.corrections(),
            cubes: cubes_examined,
            runtime_ms: started.elapsed().as_millis() as u64,
            earlier_ways: earlier_ways_opt,
            by_solver: written.ways_by_solver.contains(&true),
            alternatives: written.alternatives,
            ways_by_solver: written.ways_by_solver,
            solver_kept: written.solver_kept,
            search_kept: written.search_kept,
            regions: (regions_wanted > 0).then_some(regions),
            fault,
        },
        kept: written.kept,
    }
}

/// What `write_list` gives: the ways the list holds, which are what it lends, and what goes into the output.
#[derive(Default)]
struct Written {
    kept: Proven,
    alternatives: Vec<Vec<GameCondition>>,
    ways_by_solver: Vec<bool>,
    solver_kept: Vec<Vec<GameCondition>>,
    search_kept: Vec<Vec<GameCondition>>,
}

/// What a list writes. A complete list is merged into every way that is impossible and cannot be widened, without a
/// limit of steps or time. A list that was stopped is written as the ways it holds, unmerged: each of them is
/// proven, and a merge has no place on the way out of a stopped run. In both cases a way that lies inside another
/// kept way is left out, the ways are written in a fixed order, and the conditions as they were written are read
/// back and checked against the kept ways (`fullset::check_written`). A list that fails the check is a fault.
///
/// A written way rests on the solver unless the ways that a search proved cover it on their own. That is said
/// beside each written way, of the way as it was read back. Where any way does, the list also writes what it
/// holds: the kept ways that rest on the solver, which are what a search has to prove again before such a way is
/// shown, and the ways that a search proved. The next run starts from the two together. Both are read back and
/// have to be the ways the list holds, and what is written of the proofs has to fit together
/// (`fullset::check_proof_records`): a reader acts on it.
#[allow(clippy::too_many_arguments)]
fn write_list(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    week_games: &[usize],
    team: usize,
    target: ClinchTarget,
    own_game_pos: Option<usize>,
    held: &Proven,
    complete: bool,
) -> Result<Written, String> {
    let kept = absorb(&held.ways);
    let by_search = absorb(&held.by_search);
    let mut written = if complete { prime_implicants(&kept) } else { kept.clone() };

    // The fewest conditions first, and among those the ways that name the team's own game.
    written.sort_by(|a, b| {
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
    let alternatives: Vec<Vec<GameCondition>> =
        written.iter().map(|c| render_cube_conditions(idx, baseline, week_games, c, team, target, own_game_pos)).collect();

    // The check is against the ways as the list holds them, before any is left out.
    let read_back = ways_of_conditions(idx, week_games, &alternatives)?;
    check_written(&read_back, &held.ways, complete, PAIRS_IN_A_RUN)
        .map_err(|why| format!("the ways as they were written are not the ways the list holds: {why}"))?;

    let proven_by_search: Vec<&[u8]> = by_search.iter().map(Vec::as_slice).collect();
    let rests_on_solver = |way: &Cube| !inside_union(way, &proven_by_search);
    let mut ways_by_solver: Vec<bool> = read_back.iter().map(rests_on_solver).collect();
    let by_solver = ways_by_solver.contains(&true);
    if !by_solver {
        ways_by_solver.clear();
    }
    let to_prove_again: Vec<Cube> = kept.iter().filter(|way| rests_on_solver(way)).cloned().collect();
    let solver_kept: Vec<Vec<GameCondition>> =
        to_prove_again.iter().map(|c| render_cube_conditions(idx, baseline, week_games, c, team, target, own_game_pos)).collect();
    let kept_read_back = ways_of_conditions(idx, week_games, &solver_kept)?;
    if kept_read_back != to_prove_again {
        return Err("the kept ways that a search has to prove again are not written as the list holds them".to_string());
    }
    let proven: &[Cube] = if by_solver { &by_search } else { &[] };
    let search_kept: Vec<Vec<GameCondition>> =
        proven.iter().map(|c| render_cube_conditions(idx, baseline, week_games, c, team, target, own_game_pos)).collect();
    let proven_read_back = ways_of_conditions(idx, week_games, &search_kept)?;
    if proven_read_back != proven {
        return Err("the ways that a search proved are not written as the list holds them".to_string());
    }
    check_proof_records(&read_back, complete, by_solver, &ways_by_solver, &kept_read_back, &proven_read_back)
        .map_err(|why| format!("what the list writes of how its ways were proven does not fit together: {why}"))?;
    Ok(Written { kept: Proven { ways: kept, by_search }, alternatives, ways_by_solver, solver_kept, search_kept })
}

/// The ways that written conditions stand for: for each game of the week the results a way allows. A condition
/// says its results twice, as results of the game and as a result of one of its clubs, and the two have to agree.
/// A way names a game once, and a condition leaves its game a result: a way that does otherwise is not one the
/// engine writes, and it can stand for no results at all, which nothing could contradict.
pub(crate) fn ways_of_conditions(idx: &SeasonIndex, week_games: &[usize], alternatives: &[Vec<GameCondition>]) -> Result<Vec<Cube>, String> {
    alternatives
        .iter()
        .map(|conditions| {
            let mut way: Cube = vec![MASK_ANY; week_games.len()];
            let mut named = vec![false; week_games.len()];
            for condition in conditions {
                let v = idx
                    .game_index
                    .get(&condition.game)
                    .and_then(|g| week_games.iter().position(|wg| wg == g))
                    .ok_or_else(|| format!("a condition names {}, which is no game of the week", condition.game))?;
                if !wording_fits(idx, condition) {
                    return Err(format!(
                        "a condition gives {} the results {:?} and says {} {:?}",
                        condition.game, condition.results, condition.team, condition.result
                    ));
                }
                if std::mem::replace(&mut named[v], true) {
                    return Err(format!("a way names {} twice", condition.game));
                }
                way[v] = results_to_mask(&condition.results);
                if way[v] == 0 {
                    return Err(format!("a condition leaves {} no result", condition.game));
                }
            }
            Ok(way)
        })
        .collect()
}

/// Whether the wording of a condition (a club and its result) says what the condition's results of the game say.
pub fn wording_fits(idx: &SeasonIndex, condition: &GameCondition) -> bool {
    let Some(&g) = idx.game_index.get(&condition.game) else {
        return false;
    };
    let (win, loss) = if idx.team_ids[idx.home[g]] == condition.team {
        (MASK_HOME, MASK_AWAY)
    } else if idx.team_ids[idx.away[g]] == condition.team {
        (MASK_AWAY, MASK_HOME)
    } else {
        return false;
    };
    let said = match condition.result {
        TeamResult::Win => win,
        TeamResult::Loss => loss,
        TeamResult::Tie => MASK_TIE,
        TeamResult::WinOrTie => win | MASK_TIE,
        TeamResult::LossOrTie => loss | MASK_TIE,
        TeamResult::WinOrLoss => win | loss,
    };
    said == results_to_mask(&condition.results)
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

/// Notes a combination of results that the list found possible. Where a way that counts as impossible holds it, the
/// engine has contradicted itself, and the error is that fault (`contradiction`): a combination that turns up after
/// its way is caught here, a way that comes after its combination in `prove_to_keep`.
fn note_possible(seen: &mut Vec<Cube>, point: &Cube, known: &[Cube], kept: &[Cube], asker: &Asker<'_>) -> Result<(), String> {
    if let Some(way) = known.iter().chain(kept).find(|way| covers(way, point)) {
        return Err(contradiction(asker, way));
    }
    if seen.len() >= 256 {
        seen.remove(0);
    }
    seen.push(point.clone());
    Ok(())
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

/// The clubs whose record can meet the team's for this target, the team included.
fn direct_contenders(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
) -> Vec<bool> {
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

    direct_contenders
}

/// The map's condition for a game that a way leaves with one or two of its three results (the map counts the home
/// side's points: 2, 1 or 0).
fn mask_to_predicate(p_var: DomainId, mask: u8) -> Predicate {
    match mask & MASK_ANY {
        1 => predicate![p_var >= 2],
        2 => predicate![p_var <= 0],
        4 => predicate![p_var == 1],
        5 => predicate![p_var >= 1],
        6 => predicate![p_var <= 1],
        3 => predicate![p_var != 1],
        m => panic!("a way's condition allows every result or none: {m}"),
    }
}

/// Notes a way that was answered impossible: it is known from now on, and when a search answered it, it is proven as
/// it stands (and so is every way inside it).
///
/// Every impossible answer comes through here before anything is done with it, also the answers to the probes of
/// the widening, of which a stop can leave only the first way to be kept. An answer that shares a combination of
/// results with a region the list found possible is not noted: the engine has contradicted itself
/// (`region_contradiction`).
fn note_impossible(
    known: &mut Vec<Cube>,
    search_proven: &mut Vec<Cube>,
    way: &Cube,
    by: Method,
    possible_regions: &[Cube],
    asker: &Asker<'_>,
) -> Result<(), String> {
    if let Some(region) = possible_regions.iter().find(|region| meets(region, way)) {
        return Err(region_contradiction(asker, region, way));
    }
    record_known_unsat(known, way);
    if by == Method::Search {
        record_known_unsat(search_proven, way);
    }
    Ok(())
}

/// The time the second proofs of one list may take in all beyond the list's own limit.
const SECOND_PROOF_TIME: Duration = Duration::from_secs(60);

/// The stop times of one list, for as long as a list has clock limits. A second proof may run until a minute past the
/// list's own limit, as it could when the second proofs came after the questions. The questions stop at the list's
/// limit plus the time the second proofs have taken, of which at most a minute counts: what the proofs take beyond
/// a minute comes out of the time for questions. So the list ends where it ended before, and the questions and the
/// proofs share the time before that.
struct ListClock {
    /// Where the questions stop while no second proof has taken any time.
    own_limit: Option<Instant>,
    /// Where the questions stop at the latest: the run's stop, less the time kept for the merge.
    questions_cap: Option<Instant>,
    /// Where a second proof stops.
    proofs_stop: Option<Instant>,
    /// The time the second proofs have taken so far.
    in_proofs: Duration,
}

impl ListClock {
    fn questions_stop(&self) -> Option<Instant> {
        earliest(self.own_limit.map(|at| at + self.in_proofs.min(SECOND_PROOF_TIME)), self.questions_cap)
    }
}

fn earliest(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, None) => a,
        (None, b) => b,
    }
}

/// Proves a way as it stands, which a list does before it keeps the way. The way can be wider than any question that
/// was answered: the solver may prove more than it was asked, and the widening takes a step without a question where
/// ways already known cover the wider way. A way inside one that a search proved is proven by search: one that a
/// search answered impossible (`search_proven`), or a kept or handed-in way that a search proved (`by_search`). A
/// way inside any other kept or handed-in way (`proven`) is proven as that way is, and rests on the solver. Any
/// other way gets its second proof here (`Asker::second_proof`). The answer says whether the way rests on the
/// solver.
///
/// A way that holds a combination of results which the list has itself found possible is a fault, whatever would
/// prove it: the engine has contradicted itself (`contradiction`). So is a way that shares a combination with a
/// region the list found possible (`region_contradiction`).
///
/// A list's kept ways are therefore proven at every moment, and a stop, a list that borrows and the next run see no
/// others.
fn prove_to_keep(
    asker: &mut Asker<'_>,
    clock: &mut ListClock,
    way: &Cube,
    search_proven: &mut Vec<Cube>,
    by_search: &[Cube],
    proven: [&[Cube]; 2],
    found_possible: &[Cube],
    possible_regions: &[Cube],
) -> Result<bool, Stop> {
    if found_possible.iter().any(|point| covers(way, point)) {
        return Err(Stop::Fault(contradiction(asker, way)));
    }
    if let Some(region) = possible_regions.iter().find(|region| meets(region, way)) {
        return Err(Stop::Fault(region_contradiction(asker, region, way)));
    }
    if search_proven.iter().chain(by_search).any(|proven| covers(proven, way)) {
        return Ok(false);
    }
    if proven[0].iter().chain(proven[1]).any(|proven| covers(proven, way)) {
        return Ok(true);
    }
    asker.set_stop_at(clock.proofs_stop);
    let began = Instant::now();
    let proof = asker.second_proof(way);
    clock.in_proofs += began.elapsed();
    asker.set_stop_at(clock.questions_stop());
    match proof? {
        Proof::Search => {
            record_known_unsat(search_proven, way);
            Ok(false)
        }
        Proof::LeanSolver | Proof::ReducedSolver | Proof::Solver => Ok(true),
    }
}

/// The fault of a list on which a way counts as impossible and holds a combination of results that the list found
/// possible. One of the two answers is wrong, and the list cannot tell which.
fn contradiction(asker: &Asker<'_>, way: &[u8]) -> String {
    format!("a way that counts as impossible holds results the list found possible ({})", asker.describe(way))
}

/// The fault of a list on which a region of results counts as possible and a way that shares a combination of
/// results with it counts as impossible. One of the two is wrong, and the list cannot tell which.
fn region_contradiction(asker: &Asker<'_>, region: &[u8], way: &[u8]) -> String {
    format!(
        "a region the list found possible ({}) shares results with a way that counts as impossible ({})",
        asker.describe(region),
        asker.describe(way)
    )
}

/// Notes a region of results that the list found possible: for every combination inside it some completion of the
/// season leaves the question open. The map then leaves the region out of the questions, so a region that is wrong
/// costs the list the ways inside it, and nothing asks there again. What can be seen is a way that counts as
/// impossible and shares a combination with the region: that is a fault (`region_contradiction`), here where the way
/// came first and in `prove_to_keep` where the region did.
fn note_region(regions: &mut Vec<Cube>, region: &[u8], known: &[Cube], kept: &[Cube], asker: &Asker<'_>) -> Result<(), String> {
    if let Some(way) = known.iter().chain(kept).find(|way| meets(way, region)) {
        return Err(region_contradiction(asker, region, way));
    }
    regions.push(region.to_vec());
    Ok(())
}

/// Widens a way that was answered impossible, one condition at a time, the least relevant game first. A condition
/// is dropped or, while the solver answers this list (a question with two results then costs no more than one with
/// one), widened to two of the three results. The wider way is kept only when that exact way is impossible too:
/// because ways already known cover it, or because it is asked and answered so. An answer that shares results with
/// a region the list found possible is a fault where it is given, whatever becomes of the widening after it.
#[allow(clippy::too_many_arguments)]
fn widen(
    core: &[u8],
    weights: &[i32],
    kept_cubes: &[Cube],
    known_unsat_cubes: &mut Vec<Cube>,
    search_proven: &mut Vec<Cube>,
    asker: &mut Asker<'_>,
    seen_sat_points: &mut Vec<Cube>,
    possible_regions: &[Cube],
    saved_witnesses: &mut Vec<SavedWitness>,
    idx: &SeasonIndex,
    baseline: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
) -> Result<Cube, Stop> {
    let mut in_week = vec![false; idx.game_ids.len()];
    for &wg in week_games {
        in_week[wg] = true;
    }
    let mut later = SeasonState::new(idx);
    let to_point = |results: &[Outcome]| -> Cube {
        week_games
            .iter()
            .map(|&g| match results[g] {
                Outcome::HomeWin => MASK_HOME,
                Outcome::AwayWin => MASK_AWAY,
                Outcome::Tie => MASK_TIE,
                Outcome::Unplayed => MASK_HOME,
            })
            .collect()
    };

    let mut wide: Cube = core.to_vec();
    let mut order: Vec<usize> = (0..wide.len()).filter(|&v| wide[v] != MASK_ANY).collect();
    order.sort_by(|&a, &b| weights[a].cmp(&weights[b]).then_with(|| b.cmp(&a)));
    for v in order {
        if wide[v] == MASK_ANY {
            continue;
        }
        let kept = wide[v];
        let mut masks: Vec<u8> = vec![MASK_ANY];
        if allowed_count(kept) == 1 && asker.solver_answers_lately() {
            masks.extend([MASK_HOME, MASK_AWAY, MASK_TIE].into_iter().filter(|&b| b != kept).map(|b| kept | b));
        }
        'masks: for mask in masks {
            let mut cand = wide.clone();
            cand[v] = mask;
            let known = known_unsat_cubes.iter().any(|k| covers(k, &cand)) || kept_cubes.iter().any(|k| covers(k, &cand));
            if seen_sat_points.iter().any(|pt| covers(&cand, pt)) {
                // The wider way holds results the list found possible, so it is not taken. Where a way that counts
                // as impossible covers it as well, the engine has contradicted itself.
                if known {
                    return Err(Stop::Fault(contradiction(asker, &cand)));
                }
                continue;
            }
            if known {
                wide = cand;
                break;
            }
            // A counterexample that keeps the later games of one found before settles the wider way cheaply.
            for sw_idx in (0..saved_witnesses.len()).rev().take(6) {
                later.copy_from(baseline);
                for g in 0..idx.game_ids.len() {
                    if later.result[g] == Outcome::Unplayed && !in_week[g] {
                        later.apply(idx, g, saved_witnesses[sw_idx].results[g], None);
                    }
                }
                if let Some((true, Some(results))) = exact_combinatorial_search_with_ties(
                    idx, &later, rules, team, target, want_make, false, false, week_games, &cand, 4_096, None,
                ) && asker.holds(&cand, &results)
                {
                    note_possible(seen_sat_points, &to_point(&results), known_unsat_cubes, kept_cubes, asker).map_err(Stop::Fault)?;
                    continue 'masks;
                }
            }
            match asker.ask(&cand)? {
                Answer::Impossible { way: proven, by } => {
                    note_impossible(known_unsat_cubes, search_proven, &proven, by, possible_regions, asker).map_err(Stop::Fault)?;
                    wide = proven;
                    break;
                }
                Answer::Possible { results, .. } => {
                    note_possible(seen_sat_points, &to_point(&results), known_unsat_cubes, kept_cubes, asker).map_err(Stop::Fault)?;
                    record_saved_witness(saved_witnesses, idx, baseline, &results);
                }
            }
        }
    }
    Ok(wide)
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
    let direct_contenders = direct_contenders(idx, baseline, team, target, want_make, week_games);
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
    let direct_contenders = direct_contenders(idx, baseline, team, target, want_make, week_games);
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
) -> Vec<GameCondition> {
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
        .map(|v| render_single_game_condition(idx, baseline, week_games[v], cube[v], team, target))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A complete list is written as every way that cannot be widened, a list that was stopped as the ways it
    /// holds. Three kept ways over two games: "home", "away", and "a tie with a home win in the second game" merge
    /// into "home or away" and "a home win in the second game".
    #[test]
    fn a_complete_list_is_merged_and_a_stopped_one_is_not() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../standings-gate/data/seasons/wildcard-three-clubs-sweep.input.json");
        let input: StandingsInput = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let rules = select_rules(&input.league, input.season).unwrap();
        let (idx, baseline) = prepare_season(&input, Some(rules.conferences)).unwrap();
        let (_, week_games, _) = select_this_week(&idx, &baseline).unwrap();
        let w = week_games.len();
        assert!(w >= 2, "the season has two games in its week");
        let way = |first: u8, second: u8| -> Cube {
            let mut way = vec![MASK_ANY; w];
            way[0] = first;
            way[1] = second;
            way
        };
        // The third way is given twice over: as it is, and as a part of itself, which is left out.
        let kept = vec![
            way(MASK_HOME, MASK_ANY),
            way(MASK_AWAY, MASK_ANY),
            way(MASK_TIE, MASK_HOME),
            way(MASK_TIE, MASK_HOME),
        ];
        let read = |conditions: &[Vec<GameCondition>]| ways_of_conditions(&idx, &week_games, conditions).unwrap();
        let write = |by_search: &[Cube], complete: bool| {
            let held = Proven { ways: kept.clone(), by_search: by_search.to_vec() };
            write_list(&idx, &baseline, &week_games, 0, ClinchTarget::Playoffs, None, &held, complete).unwrap()
        };
        let written = |complete: bool| -> (Vec<Cube>, Vec<Cube>) {
            let out = write(&[], complete);
            let mut ways = read(&out.alternatives);
            ways.sort();
            (out.kept.ways, ways)
        };
        let sorted = |mut ways: Vec<Cube>| {
            ways.sort();
            ways
        };

        let (held, ways) = written(true);
        assert_eq!(ways, sorted(vec![way(MASK_HOME | MASK_AWAY, MASK_ANY), way(MASK_ANY, MASK_HOME)]));
        assert_eq!(sorted(held), sorted(kept[..3].to_vec()), "what the list lends is what it holds");

        let (held, ways) = written(false);
        assert_eq!(ways, sorted(kept[..3].to_vec()));
        assert_eq!(sorted(held), ways);

        // A condition says its results twice, and what is read back is refused where the two disagree: another
        // result of the club, or a club that does not play in the game.
        let alternatives = write(&[], false).alternatives;
        assert!(alternatives.iter().flatten().all(|condition| wording_fits(&idx, condition)));
        let mut misworded = alternatives.clone();
        misworded[0][0].result = if misworded[0][0].result == TeamResult::Tie { TeamResult::Win } else { TeamResult::Tie };
        assert!(ways_of_conditions(&idx, &week_games, &misworded).unwrap_err().contains("and says"));
        let mut another_club = alternatives.clone();
        let game = week_games.iter().copied().find(|&g| idx.game_ids[g] == another_club[0][0].game).unwrap();
        another_club[0][0].team = (0..idx.n).map(|c| idx.team_ids[c].clone()).find(|id| *id != idx.team_ids[idx.home[game]] && *id != idx.team_ids[idx.away[game]]).unwrap();
        assert!(ways_of_conditions(&idx, &week_games, &another_club).is_err());
        // A way names a game once: named twice, it could be left with no result, and nothing contradicts that.
        let mut twice = alternatives.clone();
        let again = twice[0][0].clone();
        twice[0].push(again);
        assert!(ways_of_conditions(&idx, &week_games, &twice).unwrap_err().contains("twice"));

        // How the ways were proven. With no way proven by search, every written way rests on the solver, and every
        // kept way has to be proven again.
        let out = write(&[], true);
        assert_eq!(out.ways_by_solver, [true, true]);
        assert_eq!(sorted(read(&out.solver_kept)), sorted(kept[..3].to_vec()));
        assert!(out.search_kept.is_empty());
        // With every way proven by search, none does, and nothing is said.
        let out = write(&kept, true);
        assert!(out.ways_by_solver.is_empty() && out.solver_kept.is_empty() && out.search_kept.is_empty());
        // With "home" and "away" proven by search: "home or away" follows from those two, and "a home win in the
        // second game" needs the third way, which rests on the solver.
        let out = write(&kept[..2], true);
        let flagged: Vec<(Cube, bool)> = read(&out.alternatives).into_iter().zip(out.ways_by_solver.iter().copied()).collect();
        assert!(flagged.contains(&(way(MASK_HOME | MASK_AWAY, MASK_ANY), false)), "{flagged:?}");
        assert!(flagged.contains(&(way(MASK_ANY, MASK_HOME), true)), "{flagged:?}");
        assert_eq!(read(&out.solver_kept), [way(MASK_TIE, MASK_HOME)]);
        assert_eq!(sorted(read(&out.search_kept)), sorted(kept[..2].to_vec()), "the list writes all it holds");
        assert_eq!(sorted(out.kept.by_search), sorted(kept[..2].to_vec()), "how a way was proven is lent with it");
    }

    /// What a search proved for the stronger target holds for the list that borrows, also where the list never
    /// looks at the borrowed way: here a way from an earlier run, which rests on the solver, already covers
    /// everything. The lender's search proof of the same way stays with the list, and nothing rests on the solver.
    #[test]
    fn a_search_proof_of_the_lender_stays_with_the_list() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../standings-gate/data/seasons/wildcard-three-clubs-sweep.input.json");
        let input: StandingsInput = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let rules = select_rules(&input.league, input.season).unwrap();
        let (idx, baseline) = prepare_season(&input, Some(rules.conferences)).unwrap();
        let (_, week_games, _) = select_this_week(&idx, &baseline).unwrap();
        let every_result: Cube = vec![MASK_ANY; week_games.len()];
        let by_solver = Proven { ways: vec![every_result.clone()], by_search: Vec::new() };
        let by_search = Proven { ways: vec![every_result.clone()], by_search: vec![every_result.clone()] };
        let list = |borrowed: &Proven| {
            let target = ClinchTarget::Division;
            solve_scenario_list(&idx, &baseline, rules, 0, target, ScenarioOutcome::Eliminate, &week_games, borrowed, &by_solver, None, None, 0)
        };

        let alone = list(&Proven::default());
        assert!(alone.scenario.fault.is_none() && alone.scenario.complete);
        assert_eq!((alone.scenario.by_solver, alone.scenario.ways_by_solver.as_slice(), alone.scenario.solver_kept.len()), (true, &[true][..], 1));

        let with_the_loan = list(&by_search);
        assert!(with_the_loan.scenario.fault.is_none() && with_the_loan.scenario.complete);
        assert_eq!(with_the_loan.scenario.alternatives.len(), 1);
        assert!(!with_the_loan.scenario.by_solver && with_the_loan.scenario.ways_by_solver.is_empty() && with_the_loan.scenario.solver_kept.is_empty());
        assert_eq!(with_the_loan.kept.by_search, vec![every_result], "and it lends the way as proven by a search");
    }

    /// A way that counts as impossible and holds results the list found possible is a fault of the engine: where a
    /// list is about to keep the way, and where the widening is about to take a step on a way already known.
    #[test]
    fn a_way_that_holds_results_found_possible_is_a_fault() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../standings-gate/data/seasons/wildcard-three-clubs-sweep.input.json");
        let input: StandingsInput = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let rules = select_rules(&input.league, input.season).unwrap();
        let (idx, baseline) = prepare_season(&input, Some(rules.conferences)).unwrap();
        let (_, week_games, _) = select_this_week(&idx, &baseline).unwrap();
        let w = week_games.len();
        assert!(w > 0);
        let (team, target) = (0, ClinchTarget::Playoffs);
        let mut asker = Asker::new(&idx, &baseline, rules, team, target, true, Mode::Plain, &week_games, AskOptions::default());
        let mut clock = ListClock { own_limit: None, questions_cap: None, proofs_stop: None, in_proofs: Duration::ZERO };

        // One condition, a way that covers it, and one combination of results inside both.
        let every_result: Cube = vec![MASK_ANY; w];
        let mut way = every_result.clone();
        way[0] = MASK_HOME;
        let found_possible: Vec<Cube> = vec![vec![MASK_HOME; w]];
        let mut search_proven: Vec<Cube> = Vec::new();

        // A way inside a kept way is proven as that way is: by search, or resting on the solver. Not when the list
        // found a combination inside it possible.
        let kept = vec![every_result.clone()];
        let proven = prove_to_keep(&mut asker, &mut clock, &way, &mut search_proven, &kept, [&kept, &[]], &[], &[]);
        assert!(matches!(proven, Ok(false)), "{proven:?}");
        let proven = prove_to_keep(&mut asker, &mut clock, &way, &mut search_proven, &[], [&kept, &[]], &[], &[]);
        assert!(matches!(proven, Ok(true)), "{proven:?}");
        let proven = prove_to_keep(&mut asker, &mut clock, &way, &mut search_proven, &[], [&[], &kept], &[], &[]);
        assert!(matches!(proven, Ok(true)), "{proven:?}");
        let proven = prove_to_keep(&mut asker, &mut clock, &way, &mut search_proven, &kept, [&kept, &[]], &found_possible, &[]);
        assert!(matches!(proven, Err(Stop::Fault(_))), "{proven:?}");

        // The widening takes a step on a way already known; not when that way holds such a combination.
        let weights = vec![1; w];
        let mut widen_with = |found_possible: &[Cube]| {
            widen(
                &way,
                &weights,
                &[],
                &mut vec![every_result.clone()],
                &mut search_proven,
                &mut asker,
                &mut found_possible.to_vec(),
                &[],
                &mut Vec::new(),
                &idx,
                &baseline,
                rules,
                team,
                target,
                true,
                &week_games,
            )
        };
        let widened = widen_with(&[]);
        assert!(matches!(&widened, Ok(wide) if *wide == every_result), "{widened:?}");
        let widened = widen_with(&found_possible);
        assert!(matches!(widened, Err(Stop::Fault(_))), "{widened:?}");

        // A combination that turns up inside a way already kept is the same fault; outside it, it is noted.
        let mut seen: Vec<Cube> = Vec::new();
        let inside: Cube = vec![MASK_HOME; w];
        let mut outside = inside.clone();
        outside[0] = MASK_AWAY;
        assert!(note_possible(&mut seen, &inside, &[], std::slice::from_ref(&way), &asker).is_err());
        assert!(note_possible(&mut seen, &inside, std::slice::from_ref(&way), &[], &asker).is_err());
        assert!(note_possible(&mut seen, &outside, &[], std::slice::from_ref(&way), &asker).is_ok());
        assert_eq!(seen, vec![outside]);

        // A region the list found possible and a way that counts as impossible share no combination of results.
        // "A home win in the first game" (the way) and "a home win in the second" (the region) share those with
        // both: the way is not kept after the region, and the region is not noted after the way. "An away win in
        // the second game" has nothing in common with the region.
        assert!(w >= 2, "the season has two games in its week");
        let mut region = every_result.clone();
        region[1] = MASK_HOME;
        let mut apart = every_result.clone();
        apart[1] = MASK_AWAY;
        let mut regions: Vec<Cube> = Vec::new();
        assert!(note_region(&mut regions, &region, &[], &[], &asker).is_ok());
        let proven = prove_to_keep(&mut asker, &mut clock, &way, &mut search_proven, &kept, [&kept, &[]], &[], &regions);
        assert!(matches!(proven, Err(Stop::Fault(_))), "{proven:?}");
        let proven = prove_to_keep(&mut asker, &mut clock, &apart, &mut search_proven, &kept, [&kept, &[]], &[], &regions);
        assert!(matches!(proven, Ok(false)), "{proven:?}");
        assert!(note_region(&mut regions, &region, std::slice::from_ref(&way), &[], &asker).is_err());
        assert!(note_region(&mut regions, &region, &[], std::slice::from_ref(&way), &asker).is_err());
        assert!(note_region(&mut regions, &region, &[], std::slice::from_ref(&apart), &asker).is_ok());
        assert_eq!(regions.len(), 2, "a region is noted only where nothing stands against it");
        // An impossible answer is held against the regions before it is noted, whatever is done with it later.
        let (mut known, mut by_search): (Vec<Cube>, Vec<Cube>) = (Vec::new(), Vec::new());
        assert!(note_impossible(&mut known, &mut by_search, &way, Method::Solver, &regions, &asker).is_err());
        assert!(known.is_empty() && by_search.is_empty());
        assert!(note_impossible(&mut known, &mut by_search, &apart, Method::Search, &regions, &asker).is_ok());
        assert_eq!((&known, &by_search), (&vec![apart.clone()], &vec![apart.clone()]));
        assert_eq!(asker.stats.questions, 0, "no question was needed for any of this");
    }
}
