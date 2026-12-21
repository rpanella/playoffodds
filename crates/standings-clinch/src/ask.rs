//! One question, one answer.
//!
//! A list is built from questions of one kind: is there a counterexample inside this way? A way gives, for each game
//! of the week, the results it allows. A counterexample is a completion of the season in which the team misses what
//! a clinch list says it has, or gets what an elimination list says it cannot. The answer is "possible", with such a
//! completion, or "impossible".
//!
//! Two exact methods answer. The searches need nothing but the seeding rules. The solver loop solves the rule model
//! (`question_model.rs`) with CP-SAT, replays every candidate through the seeding code and corrects the model where a
//! candidate fails. Neither is the faster one on every list, so after a few cheap searches the two take turns, with
//! allowances that grow from round to round, until one of them answers.
//!
//! What holds for every answer:
//! - a "possible" answer is replayed through the seeding code before it is returned, whatever found it;
//! - there is no "unknown": a question ends with an answer, unless the run is stopped from outside;
//! - no answer depends on a clock: every allowance is a count of work;
//! - a method that contradicts the seeding code is a fault of the engine and is reported as one, never turned into
//!   an answer;
//! - a solver model that has no solution for a counterexample the list has on record has a wrong row, which is the
//!   same fault. Each model is held against those counterexamples when it calls a way impossible and before a second
//!   proof of its counts. Where that needs the solver and the run's stop has come, it is left undone: the check
//!   finds a wrong row where it can, and what a model says rests on its proofs as before.

use std::time::Instant;

use standings_core::{ClinchTarget, Outcome, RulesModule, SeasonIndex, SeasonState, verify_completion};

use crate::cpsat::solver_available;
use crate::question_model::{Admits, QuestionModel, ModelOptions, Turn};
use crate::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};
use crate::points_bnb::{exact_combinatorial_search, exact_combinatorial_search_game_only, points_branch_and_bound};
use crate::status_search::{status_first_search, status_first_search_counted, status_first_search_takes};
use crate::turns::{breathe, worked};

/// Which completions count.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Every completion of the season.
    Plain,
    /// Only completions in which the team wins every game it has left. This is the question behind "controls its
    /// own destiny".
    WinsOut,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Search,
    Solver,
}

#[derive(Clone, Debug)]
pub enum Answer {
    /// A counterexample inside the way: a result for every game of the season.
    Possible { results: Vec<Outcome>, by: Method },
    /// No counterexample inside `way`, which contains the way that was asked and can be wider.
    Impossible { way: Vec<u8>, by: Method },
}

/// What proved a way a second time (`Asker::second_proof`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Proof {
    /// The search: the proof shares nothing with the solver's model.
    Search,
    /// The lean model: the proof rests on no row written to make the solver faster.
    LeanSolver,
    /// A model with the list's rows, corrected with exact assignments only: the proof does not rest on the code that
    /// writes correction rows.
    ExactSolver,
    /// A copy of the list's model that has none of its corrections and learns its own. It is kept for the list's
    /// second proofs, so its proof of a way can rest on a correction it learned on an earlier one.
    Solver,
}

/// Which provers a second proof uses. `Only` makes one prover the only one, for measuring it and for checking it;
/// where `methods` leaves that prover out, a second proof is a fault.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SecondProof {
    Tiered,
    Only(Proof),
}

/// Why a question ended without an answer.
#[derive(Clone, Debug)]
pub enum Stop {
    /// The run was stopped from outside.
    Stopped,
    /// A method contradicted the seeding code, or no method could work on the question.
    Fault(String),
}

/// The methods a question may use. Anything but `Both` is for checking one method against the other.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Methods {
    Both,
    SearchOnly,
    SolverOnly,
}

/// Which of the two methods has the first turn of a round.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Balance {
    /// Always the solver.
    SolverFirst,
    /// The method that has used less work on this list so far; work counts fourfold for a method that gave none of
    /// the last eight answers of the list's turns.
    LessUsedFirst,
}

#[derive(Clone, Copy, Debug)]
pub struct AskOptions {
    pub methods: Methods,
    pub balance: Balance,
    /// Stop the run at this time. It is looked at between turns, and decides nothing but whether to go on.
    pub stop_at: Option<Instant>,
    /// A turn that is still running at this time is cut and dropped, as one whose allowance ran out, and the
    /// question is stopped. Without it a stop waits for the turn in progress, which in a late round runs for
    /// minutes. A cut is not an answer, so no answer depends on a clock. The cut is cooperative: the solver and
    /// the searches look at the time themselves, and the wait for the helper's reply has a limit of its own
    /// (`cpsat::silent_after`). It bounds the overrun and is not a hard ceiling.
    pub cut_at: Option<Instant>,
    pub second_proof: SecondProof,
    /// The lean model of a second proof is corrected with exact assignments only, by no general row.
    pub exact_second_proof: bool,
}

impl Default for AskOptions {
    fn default() -> Self {
        Self {
            methods: Methods::Both,
            balance: Balance::SolverFirst,
            stop_at: None,
            cut_at: None,
            second_proof: SecondProof::Tiered,
            exact_second_proof: false,
        }
    }
}

/// Counts of what was asked and how it was answered.
#[derive(Clone, Copy, Debug, Default)]
pub struct AskStats {
    pub questions: u64,
    pub possible_by_search: u64,
    pub possible_by_solver: u64,
    pub impossible_by_search: u64,
    pub impossible_by_solver: u64,
    /// Questions the cheap searches did not answer.
    pub came_to_turns: u64,
    /// The times a solver model was held against the counterexamples on record, and the solves that took.
    pub record_checks: u64,
    pub record_solves: u64,
    /// Rounds of turns, summed over the questions, and the most any one question took.
    pub rounds: u64,
    pub most_rounds: u32,
    /// Search nodes allowed in turns, and solver effort used.
    pub search_nodes: u64,
    pub solver_effort: f64,
    pub second_proofs_by_search: u64,
    pub second_proofs_by_solver: u64,
}

// Step limits of the cheap searches.
const BOUND_NODES: usize = 32_768;
const BOUND_WIDEN_NODES: usize = 8_192;
const STATUS_NODES: usize = 2_000;
const EXACT_NODES: usize = 2_000;
// The first round's allowances; each later round has four times the one before (`turn_allowances`).
const TURN_NODES: usize = 32_000;
const TURN_EFFORT: f64 = 0.05;
/// The part of its allowance a method has in a round while it has given none of the last eight answers of the
/// list's turns: a quarter.
const LATE_PART: usize = 4;
/// Search nodes that count as much as one unit of solver effort: for `Balance::LessUsedFirst`, and in the work of
/// the list as a task (`turns::work`), to which the nodes of each of the search's turns are reported.
const NODES_PER_EFFORT: f64 = 100_000.0;
/// Rounds after which the allowances are beyond any use, and a question that is still open is a fault.
const MOST_ROUNDS: u32 = 20;
/// The turns the search, the lean model and the model with exact corrections get in a second proof, before a copy
/// of the list's model is left to prove the way.
const SECOND_PROOF_SEARCH_TURNS: u32 = 1;
const SECOND_PROOF_LEAN_TURNS: u32 = 2;
const SECOND_PROOF_EXACT_TURNS: u32 = 2;
/// The counterexamples a list has on record at a time, to hold its solver models against: the latest to come on
/// record of all the completions that passed the replay, whether one answered a question or the list made it from
/// one it had. One that is replayed again while it is on record keeps its place, and leaves when as many others
/// have come after it. Which ones are kept decides what the check finds. With the wrong row of plan 23.5 back, on NO 2025 wk 12, top seed,
/// eliminate, the latest 16 showed the row at question 304, 109 questions before a second proof did. A sample of 64
/// of all the list had found did not show it, and neither did the latest 64 of those that answered a question: most
/// of those are the solver's own, and a model has a solution for what it proposed itself.
const COUNTEREXAMPLES_ON_RECORD: usize = 64;

/// Whether `wide` allows every result that `way` allows, game by game.
fn contains(wide: &[u8], way: &[u8]) -> bool {
    wide.len() == way.len() && wide.iter().zip(way).all(|(&w, &a)| (w & a) == a)
}

/// A cheap search that can be switched off for a list: it stays on while it answered at least `need` of its last
/// sixteen tries, and once off it is tried again every sixteenth time.
#[derive(Clone, Copy, Default)]
struct Stage {
    answered: u16,
    tries: u32,
    skipped: u32,
    /// For a solver model of second proofs: its tries in a row that settled nothing after it had sat out.
    failed_returns: u32,
}

/// How often the wait of a solver model of second proofs doubles: 8 ways, 16, 32, and 64 from there on.
const MOST_DOUBLINGS: u32 = 3;

impl Stage {
    fn on(&mut self, need: u32) -> bool {
        if self.tries < 8 || self.answered.count_ones() >= need {
            return true;
        }
        self.skipped += 1;
        self.skipped % 16 == 0
    }

    fn record(&mut self, answered: bool) {
        self.answered = (self.answered << 1) | u16::from(answered);
        self.tries += 1;
        if answered {
            self.failed_returns = 0;
        }
    }

    /// The same for a prover of second proofs, of which a list has few: it sits out once it settled none of its
    /// last two tries. The search is then tried again every eighth way, because a way it proves is one that can be
    /// shown at once. A solver model (`waits_longer`) waits longer each time it comes back and settles nothing
    /// again: 8 ways, then 16, 32, and 64 from there on, and 8 again once it has settled a way. One failed try of
    /// the lean model and of the model with exact corrections costs several proofs by the copy of the list's
    /// model: tried every eighth way they took 38% of the second proofs' time on LAC 2023 wk 14, top seed,
    /// eliminate, and neither model settled any of its 989 second proofs.
    fn on_in_second_proofs(&mut self, waits_longer: bool) -> bool {
        if self.tries < 2 || (self.answered & 0b11) != 0 {
            return true;
        }
        self.skipped += 1;
        if !waits_longer {
            return self.skipped % 8 == 0;
        }
        if self.skipped < (8 << self.failed_returns.min(MOST_DOUBLINGS)) {
            return false;
        }
        self.skipped = 0;
        self.failed_returns += 1;
        true
    }
}

const STATUS: usize = 0;
const EXACT: usize = 1;

/// A counterexample on record: its number on the list, the completion, and for each of the two sets of first rows a
/// model can have (`QuestionModel::family`) the first columns of a solution that a model had for it.
struct Recorded {
    id: u64,
    results: Vec<Outcome>,
    base: [Option<Vec<i64>>; 2],
}

/// Answers the questions of one list: one team, one target, clinch or elimination, one week.
pub struct Asker<'a> {
    idx: &'a SeasonIndex,
    rules: &'a RulesModule,
    team: usize,
    target: ClinchTarget,
    /// Whether a counterexample has the team make the target (an elimination list) or miss it (a clinch list).
    want_make: bool,
    mode: Mode,
    week_games: Vec<usize>,
    /// For each game of the week: the result with which the team wins it, if it is the team's own game.
    own_win: Vec<Option<u8>>,
    /// The season with the team's games after this week settled: won where a counterexample has the team make the
    /// target or win out, lost otherwise. No counterexample is lost by that: with any other result of one of those
    /// games the team only does worse (or better) at every step of the seeding rules.
    base: SeasonState,
    scratch: SeasonState,
    /// The latest completions that passed the replay as counterexamples on this list, and how many there were in
    /// all. Every solver model of the list must have a solution for each one on record (`held_against_record`).
    on_record: Vec<Recorded>,
    recorded: u64,
    open_games: Vec<usize>,
    col_of_game: Vec<Option<usize>>,
    model: Option<QuestionModel<'a>>,
    /// The models of second proofs that are kept for the list, each in the place of its prover: those that correct
    /// with exact assignments (the model with exact corrections; the lean one where it is asked to), and the copy
    /// of the list's model. A model is built when it is first needed and does second proofs only.
    second_models: [Option<QuestionModel<'a>>; 3],
    /// Whether the search, the lean model and the model with exact corrections deliver in second proofs on this list.
    second_stages: [Stage; 3],
    options: AskOptions,
    stages: [Stage; 2],
    /// The questions that came to turns: one bit each, set when the search answered, newest lowest.
    turn_answers: u16,
    turn_questions: u32,
    pub stats: AskStats,
}

impl<'a> Asker<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        idx: &'a SeasonIndex,
        baseline: &SeasonState,
        rules: &'a RulesModule,
        team: usize,
        target: ClinchTarget,
        want_make: bool,
        mode: Mode,
        week_games: &[usize],
        options: AskOptions,
    ) -> Self {
        let mut in_week = vec![false; idx.game_ids.len()];
        for &g in week_games {
            assert!(baseline.result[g] == Outcome::Unplayed, "a game of the week is still to play");
            in_week[g] = true;
        }
        let win_own = want_make || mode == Mode::WinsOut;
        let mut base = baseline.clone();
        for &g in &idx.team_games[team] {
            if base.result[g] == Outcome::Unplayed && !in_week[g] {
                let won = (idx.home[g] == team) == win_own;
                base.apply(idx, g, if won { Outcome::HomeWin } else { Outcome::AwayWin }, None);
            }
        }
        let mut open_games = Vec::new();
        let mut col_of_game = vec![None; idx.game_ids.len()];
        for g in 0..idx.game_ids.len() {
            if base.result[g] == Outcome::Unplayed {
                col_of_game[g] = Some(open_games.len());
                open_games.push(g);
            }
        }
        let own_win = week_games
            .iter()
            .map(|&g| {
                if idx.home[g] == team {
                    Some(MASK_HOME)
                } else if idx.away[g] == team {
                    Some(MASK_AWAY)
                } else {
                    None
                }
            })
            .collect();
        Self {
            idx,
            rules,
            team,
            target,
            want_make,
            mode,
            week_games: week_games.to_vec(),
            own_win,
            scratch: base.clone(),
            on_record: Vec::new(),
            recorded: 0,
            base,
            open_games,
            col_of_game,
            model: None,
            second_models: [None, None, None],
            second_stages: [Stage::default(); 3],
            options,
            stages: [Stage::default(); 2],
            turn_answers: 0,
            turn_questions: 0,
            stats: AskStats::default(),
        }
    }

    /// For the test of the check of this path only: the solver's model gets a row that is wrong on purpose.
    #[doc(hidden)]
    pub fn add_wrong_row_for_test(&mut self) {
        self.build_model();
        if let Some(model) = self.model.as_mut() {
            model.add_wrong_row_for_test(0);
        }
    }

    /// For the test of the check of the kept models only: every model that is kept for second proofs so far gets a
    /// row that is wrong on purpose.
    #[doc(hidden)]
    pub fn add_wrong_row_to_kept_models_for_test(&mut self) {
        for model in self.second_models.iter_mut().flatten() {
            model.add_wrong_row_for_test(0);
        }
    }

    /// For the test of what a cut leaves undone only: the time at which a turn or a solve is cut, from here on.
    #[doc(hidden)]
    pub fn set_cut_for_test(&mut self, cut_at: Option<Instant>) {
        self.options.cut_at = cut_at;
    }

    /// The time at which the run is stopped, for what a list does between its questions.
    pub fn stop_at(&self) -> Option<Instant> {
        self.options.stop_at
    }

    /// The candidates of the solver loop that the seeding code rejected on this list.
    pub fn corrections(&self) -> usize {
        self.model.as_ref().map_or(0, |model| model.total_cuts_added)
    }

    /// Whether `results` is a counterexample inside `way`: the replay every "possible" answer goes through, for a
    /// completion that comes from elsewhere.
    pub fn holds(&mut self, way: &[u8], results: &[Outcome]) -> bool {
        results.len() == self.idx.game_ids.len() && self.in_mode(way).is_ok_and(|asked| self.replay(&asked, results))
    }

    /// A completion that did not come from a question and is handed in as a counterexample inside `way`: the result
    /// of a search with the later games fixed, or a completion made from another one. It goes through the replay
    /// that every "possible" answer goes through. One that fails is the same fault: what made it says of a
    /// completion what the seeding code does not, and the list cannot go on as if nothing had been said.
    pub fn replayed(&mut self, way: &[u8], results: &[Outcome], source: &str) -> Result<(), String> {
        if self.holds(way, results) {
            Ok(())
        } else {
            Err(format!(
                "{source} returned a completion that the seeding code does not accept as a counterexample ({})",
                self.describe(way)
            ))
        }
    }

    /// Whether the solver gave at least three quarters of the latest answers of the list's turns: of the last
    /// sixteen, or of all there were while they are fewer, and never of fewer than eight.
    pub fn solver_answers_lately(&self) -> bool {
        let seen = self.turn_questions.min(16);
        let by_search = (self.turn_answers & ((1u32 << seen) - 1) as u16).count_ones();
        self.turn_questions >= 8 && by_search * 4 <= seen
    }

    /// Is there a counterexample inside `way`?
    pub fn ask(&mut self, way: &[u8]) -> Result<Answer, Stop> {
        match self.probe(way, MOST_ROUNDS)? {
            Some(answer) => Ok(answer),
            None => Err(Stop::Fault(format!("no method answered in {MOST_ROUNDS} rounds ({})", self.describe(way)))),
        }
    }

    /// The same question as an optional one: it is given up, with `None`, after `rounds` rounds of turns. Nothing
    /// may depend on the answer of a probe; a way that a probe did not settle simply stays as it is.
    pub fn probe(&mut self, way: &[u8], rounds: u32) -> Result<Option<Answer>, Stop> {
        assert_eq!(way.len(), self.week_games.len(), "a way has a result set for each game of the week");
        breathe();
        self.stopped()?;
        self.stats.questions += 1;

        let asked = match self.in_mode(way) {
            Ok(asked) => asked,
            Err(only) => return Ok(Some(self.count(Answer::Impossible { way: only, by: Method::Search }))),
        };

        let answer = if self.open_games.is_empty() {
            // Nothing is left to play.
            let state = self.base.clone();
            if self.is_counterexample(&state) {
                Answer::Possible { results: state.result, by: Method::Search }
            } else {
                Answer::Impossible { way: vec![MASK_ANY; way.len()], by: Method::Search }
            }
        } else {
            let cheap = if self.options.methods == Methods::SolverOnly { None } else { self.cheap(&asked)? };
            match cheap {
                Some(answer) => answer,
                None => match self.turns(&asked, rounds)? {
                    Some(answer) => answer,
                    None => return Ok(None),
                },
            }
        };
        // The team's own games stand in the answer as they were asked: the proof was made on their winning part.
        let answer = match answer {
            Answer::Impossible { way: mut proven, by } if self.mode == Mode::WinsOut => {
                for v in 0..proven.len() {
                    if self.own_win[v].is_some() {
                        proven[v] = way[v];
                    }
                }
                Answer::Impossible { way: proven, by }
            }
            other => other,
        };
        Ok(Some(self.count(answer)))
    }

    /// The way as the methods are asked it: in wins-out mode, the team's own games of the week keep only the result
    /// with which the team wins. A way that allows a game no result has no completion, and neither has one that
    /// contradicts the mode (the team does not win out when it loses or ties a game of this week): for those, the
    /// error is the one condition that rules the way out.
    fn in_mode(&self, way: &[u8]) -> Result<Vec<u8>, Vec<u8>> {
        let mut asked = way.to_vec();
        for v in 0..asked.len() {
            asked[v] &= MASK_ANY;
            if self.mode == Mode::WinsOut
                && let Some(win) = self.own_win[v]
            {
                asked[v] &= win;
            }
            if asked[v] == 0 {
                let mut only = vec![MASK_ANY; way.len()];
                only[v] = way[v];
                return Err(only);
            }
        }
        Ok(asked)
    }

    /// The second proof of a way that the solver called impossible (a kept way, or a status), before anything is
    /// built on it. Four provers have a go, one after the other, from the one whose proof rests on the least:
    ///
    /// 1. the search, for one turn: its proof shares nothing with the solver's model;
    /// 2. a lean model, for two turns: only the rows that count clubs by their records;
    /// 3. a model with the list's rows, for two turns, corrected with exact assignments only, so that the proof
    ///    does not rest on the code that writes correction rows;
    /// 4. a copy of the list's model, until it answers.
    ///
    /// The lean model proves what counting proves. A way whose proof needs the tiebreak rows does not finish on it:
    /// a mid-season way that the list's model proved in 0.4 s was open after 135 s of search and lean model, which
    /// is why the later provers exist and the earlier ones are kept short. One of the first three that has settled
    /// neither of its last two ways on a list sits out (on top-seed lists the search, the lean model and the third
    /// model together spent about ten seconds a way without settling one). The search is tried again every eighth
    /// way; the two models wait longer each time they come back and fail again (`Stage::on_in_second_proofs`).
    ///
    /// No model of a second proof has a correction of the list's own model. A model that corrects with exact
    /// assignments is kept for the list's later second proofs: all it carries from one way to the next is that
    /// certain completions, which the seeding code has replayed, are no counterexamples. The lean model learns
    /// general correction rows in its two turns and is made afresh for every way, unless it is asked to correct
    /// with exact assignments (`exact_second_proof`).
    ///
    /// The copy of the list's model learns general correction rows and is kept for the list as well. Made afresh
    /// for every way it repeated work from one way to the next, and on some long lists that was most of their
    /// time: the 34 second proofs of one clinch list took 118 of its 143 minutes, and 23 of 46 with the copy kept,
    /// for the same ways. What that gives up: a wrong row the copy learned on one way can help it to prove another,
    /// where a fresh copy would have had to come to a wrong row from a candidate inside that way. What stands
    /// against it is a check and no proof. A model that has proven a way is held against the counterexamples on
    /// record before its proof counts (`held_against_record`), and the kept models once more at the end of the
    /// list: a row that is found to exclude one of them is a fault. The check sees a wrong row on those
    /// counterexamples only, and where it needs the solver past the cut of a run it is left undone. Outside the
    /// engine, the site does not show a way that only a solver model has proven before a search has proven it;
    /// the engine has by then written the way, built on it, and may have lent it to another list.
    ///
    /// The last solve of a proof runs without presolve. The answer says which prover proved the way. A
    /// counterexample found here means the list's model was wrong about the way, which is a fault.
    pub fn second_proof(&mut self, way: &[u8]) -> Result<Proof, Stop> {
        match self.second_proof_or_counterexample(way)? {
            Ok(proof) => Ok(proof),
            Err(_) => Err(Stop::Fault(format!("a way that rests on the solver has a counterexample ({})", self.describe(way)))),
        }
    }

    /// Whether a second proof of `way` is settled before any prover runs: the way contradicts the mode, or the season
    /// has no game left open. Its answer then names the search, whichever prover was asked for.
    pub fn second_proof_needs_no_prover(&self, way: &[u8]) -> bool {
        self.open_games.is_empty() || self.in_mode(way).is_err()
    }

    /// The second proof, with the counterexample where the way has one: a completion inside the way that has been
    /// replayed through the seeding code.
    pub fn second_proof_or_counterexample(&mut self, way: &[u8]) -> Result<Result<Proof, Vec<Outcome>>, Stop> {
        assert_eq!(way.len(), self.week_games.len(), "a way has a result set for each game of the week");
        breathe();
        self.stopped()?;
        let Ok(asked) = self.in_mode(way) else {
            return Ok(Ok(Proof::Search));
        };
        if self.open_games.is_empty() {
            let state = self.base.clone();
            return Ok(if self.is_counterexample(&state) { Err(state.result) } else { Ok(Proof::Search) });
        }
        // A method can be left out, and one prover can be made the only one, to check the others.
        let only = match self.options.second_proof {
            SecondProof::Tiered => None,
            SecondProof::Only(proof) => Some(proof),
        };
        let search_on = self.options.methods != Methods::SolverOnly && only.is_none_or(|proof| proof == Proof::Search);
        let solver_on = self.options.methods != Methods::SearchOnly && only != Some(Proof::Search) && solver_available();
        if !search_on && !solver_on {
            return Err(Stop::Fault(format!("no prover is available for a second proof ({})", self.describe(&asked))));
        }

        // Where the search is the only prover it does not sit out, and it goes on until it answers.
        if search_on && (!solver_on || self.second_stages[0].on_in_second_proofs(false)) {
            let turns = if solver_on { SECOND_PROOF_SEARCH_TURNS } else { MOST_ROUNDS };
            let mut status_first =
                status_first_search_takes(self.idx, &self.base, self.team, self.target, &self.week_games, &asked);
            let mut found = None;
            for round in 0..turns {
                breathe();
                self.stopped()?;
                let nodes = TURN_NODES.saturating_mul(4usize.saturating_pow(round));
                found = self.search_turn(&asked, nodes, &mut status_first)?;
                if found.is_some() {
                    break;
                }
                self.stopped()?;
            }
            self.second_stages[0].record(found.is_some());
            match found {
                Some(Answer::Impossible { .. }) => {
                    self.stats.second_proofs_by_search += 1;
                    return Ok(Ok(Proof::Search));
                }
                Some(Answer::Possible { results, .. }) => return Ok(Err(results)),
                None => {}
            }
        }
        if !solver_on {
            return Err(Stop::Fault(format!("no second proof in {MOST_ROUNDS} rounds ({})", self.describe(&asked))));
        }

        let lean = ModelOptions { lean: true, exact_corrections: self.options.exact_second_proof };
        let exact = ModelOptions { lean: false, exact_corrections: true };
        let provers = [
            (lean, SECOND_PROOF_LEAN_TURNS, Proof::LeanSolver),
            (exact, SECOND_PROOF_EXACT_TURNS, Proof::ExactSolver),
            (ModelOptions::of_list(), MOST_ROUNDS, Proof::Solver),
        ];
        for (slot, (options, turns, proof)) in provers.into_iter().enumerate() {
            let (turns, sits_out) = match only {
                // The copy of the list's model is the prover of last resort and never sits out.
                None => (turns, proof != Proof::Solver && !self.second_stages[slot + 1].on_in_second_proofs(true)),
                Some(only) => (MOST_ROUNDS, only != proof),
            };
            if sits_out {
                continue;
            }
            // A kept model is taken out of its place while it works, and put back whatever comes of it.
            let kept = options.exact_corrections || proof == Proof::Solver;
            let model = match self.second_models[slot].take() {
                Some(model) if kept => Some(model),
                _ => {
                    let week_col: Vec<Option<usize>> = self.week_games.iter().map(|&g| self.col_of_game[g]).collect();
                    QuestionModel::new(
                        self.idx,
                        &self.base,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        self.open_games.clone(),
                        self.col_of_game.clone(),
                        self.week_games.clone(),
                        week_col,
                        options,
                    )
                }
            };
            let Some(mut model) = model else {
                return Err(Stop::Fault(format!("a model of the second proof could not be built ({})", self.describe(&asked))));
            };
            let outcome = self.second_proof_on(&mut model, &asked, turns);
            // A model that has proven the way is held against the counterexamples on record before the proof counts.
            let wrong_row = match outcome {
                Ok(Some(Ok(()))) => Self::held_against_record(&mut self.on_record, &mut model, self.options.cut_at, &mut self.stats),
                _ => None,
            };
            if kept {
                self.second_models[slot] = Some(model);
            }
            let outcome = outcome?;
            if only.is_none() && proof != Proof::Solver {
                self.second_stages[slot + 1].record(outcome.is_some());
            }
            if let Some(why) = wrong_row {
                return Err(Stop::Fault(format!("a model of the second proof ({proof:?}) {why} ({})", self.describe(&asked))));
            }
            match outcome {
                Some(Ok(())) => {
                    self.stats.second_proofs_by_solver += 1;
                    return Ok(Ok(proof));
                }
                Some(Err(results)) => return Ok(Err(results)),
                None => {}
            }
        }
        Err(Stop::Fault(format!("no second proof in {MOST_ROUNDS} rounds ({})", self.describe(&asked))))
    }

    /// Up to `turns` turns of one model of the second proof on `asked`: proven, a replayed counterexample, or neither.
    /// A proof is two answers of "impossible", with and then without presolve, each for a way that contains `asked`.
    fn second_proof_on(
        &mut self,
        model: &mut QuestionModel<'a>,
        asked: &[u8],
        turns: u32,
    ) -> Result<Option<Result<(), Vec<Outcome>>>, Stop> {
        for round in 0..turns {
            breathe();
            self.stopped()?;
            let effort = TURN_EFFORT * 4usize.saturating_pow(round) as f64;
            // The effort of each turn is counted as soon as the turn is over: it is part of the list's work.
            let mut one_turn = |asker: &mut Self, presolve: bool| {
                let before = model.effort();
                let turn = model.turn(asked, effort, presolve, asker.options.cut_at);
                asker.stats.solver_effort += model.effort() - before;
                turn
            };
            let mut turn = one_turn(self, true);
            let mut proven_with_presolve = false;
            if let Turn::Impossible(proven) = &turn {
                if !contains(proven, asked) {
                    return Err(self.proved_another_way(asked));
                }
                proven_with_presolve = true;
                turn = one_turn(self, false);
            }
            match turn {
                Turn::Impossible(proven) => {
                    return if proven_with_presolve && contains(&proven, asked) {
                        Ok(Some(Ok(())))
                    } else {
                        Err(self.proved_another_way(asked))
                    };
                }
                // The loop replays its candidates itself; this one is replayed once more here.
                Turn::Possible(results) => {
                    return if self.replay(asked, &results) {
                        Ok(Some(Err(results)))
                    } else {
                        Err(Stop::Fault(format!(
                            "the solver loop of a second proof returned a completion that is no counterexample ({})",
                            self.describe(asked)
                        )))
                    };
                }
                Turn::Failed(why) => return Err(Stop::Fault(format!("{why} ({})", self.describe(asked)))),
                Turn::Unfinished => {}
            }
            self.stopped()?;
        }
        Ok(None)
    }

    fn proved_another_way(&self, asked: &[u8]) -> Stop {
        Stop::Fault(format!(
            "the solver loop of a second proof proved a way that does not contain the one asked ({})",
            self.describe(asked)
        ))
    }

    fn count(&mut self, answer: Answer) -> Answer {
        match &answer {
            Answer::Possible { by: Method::Search, .. } => self.stats.possible_by_search += 1,
            Answer::Possible { by: Method::Solver, .. } => self.stats.possible_by_solver += 1,
            Answer::Impossible { by: Method::Search, .. } => self.stats.impossible_by_search += 1,
            Answer::Impossible { by: Method::Solver, .. } => self.stats.impossible_by_solver += 1,
        }
        answer
    }

    fn stopped(&self) -> Result<(), Stop> {
        let now = Instant::now();
        if self.options.stop_at.is_some_and(|at| now >= at) || self.options.cut_at.is_some_and(|at| now >= at) {
            Err(Stop::Stopped)
        } else {
            Ok(())
        }
    }

    fn is_counterexample(&self, state: &SeasonState) -> bool {
        verify_completion(self.idx, state, self.rules, self.team, self.target, self.want_make, false, None)
    }

    /// The replay of a "possible" answer: the completion lies inside the way, agrees with every result already
    /// settled, and the seeding code calls it a counterexample. One that passes goes on record.
    fn replay(&mut self, way: &[u8], results: &[Outcome]) -> bool {
        for (v, &g) in self.week_games.iter().enumerate() {
            let bit = match results[g] {
                Outcome::HomeWin => MASK_HOME,
                Outcome::AwayWin => MASK_AWAY,
                Outcome::Tie => MASK_TIE,
                Outcome::Unplayed => return false,
            };
            if (way[v] & bit) == 0 {
                return false;
            }
        }
        self.scratch.copy_from(&self.base);
        for &g in &self.open_games {
            if results[g] == Outcome::Unplayed {
                return false;
            }
            self.scratch.apply(self.idx, g, results[g], None);
        }
        let holds = self.scratch.result == results && self.is_counterexample(&self.scratch);
        if holds && !self.on_record.iter().any(|known| known.results == results) {
            if self.on_record.len() == COUNTEREXAMPLES_ON_RECORD {
                self.on_record.remove(0);
            }
            self.recorded += 1;
            self.on_record.push(Recorded { id: self.recorded, results: results.to_vec(), base: [None, None] });
        }
        holds
    }

    /// Holds a solver model against every counterexample on record: with every open game as in the counterexample
    /// the model must have a solution (`QuestionModel::admits`). What is wrong where it has none: one of its rows
    /// excludes a completion that the seeding code accepts as a counterexample, so nothing the model calls
    /// impossible can be believed. The text names that completion, by the result of each game of the season in the
    /// order of the games. A solver that could not be asked is the fault it is in a turn. A counterexample for
    /// which the solver was needed and did not get to an answer says nothing.
    fn held_against_record(
        on_record: &mut [Recorded],
        model: &mut QuestionModel<'a>,
        cut_at: Option<Instant>,
        stats: &mut AskStats,
    ) -> Option<String> {
        stats.record_checks += 1;
        model.forget_held(|id| on_record.iter().any(|known| known.id == id));
        let (family, solves_before) = (model.family(), model.pinned_solves);
        let mut wrong = None;
        // The latest first: they are the likeliest to show a row that was learned just now.
        for known in on_record.iter_mut().rev() {
            let what = match model.admits(known.id, &known.results, known.base[family].as_deref(), cut_at) {
                Admits::Yes => {
                    if known.base[family].is_none() {
                        known.base[family] = model.base_of(known.id).map(<[i64]>::to_vec);
                    }
                    continue;
                }
                Admits::Unknown => continue,
                Admits::Failed(why) => {
                    wrong = Some(format!("could not be held against a counterexample on record: {why}"));
                    break;
                }
                Admits::No => "has no solution for",
                Admits::Broken => "got a solution from the solver that is none of the model as the engine has it, for",
            };
            let games: String = known
                .results
                .iter()
                .map(|result| match result {
                    Outcome::HomeWin => 'h',
                    Outcome::AwayWin => 'a',
                    Outcome::Tie => 't',
                    Outcome::Unplayed => '-',
                })
                .collect();
            wrong = Some(format!("{what} a completion that the seeding code accepts as a counterexample, the games in order {games}"));
            break;
        }
        stats.record_solves += model.pinned_solves - solves_before;
        wrong
    }

    /// The list's own model and the models kept for its second proofs, held against the counterexamples on record
    /// once more, for the end of a list: a counterexample that turned up after a model last answered has not been
    /// put to that model yet.
    pub fn models_hold(&mut self) -> Result<(), Stop> {
        let mut wrong = None;
        for (which, model) in std::iter::once(&mut self.model).chain(self.second_models.iter_mut()).enumerate() {
            if let Some(model) = model.as_mut()
                && let Some(why) = Self::held_against_record(&mut self.on_record, model, self.options.cut_at, &mut self.stats)
            {
                wrong = Some((if which == 0 { "the list's model" } else { "a model kept for second proofs" }, why));
                break;
            }
        }
        match wrong {
            None => Ok(()),
            Some((name, why)) => Err(Stop::Fault(format!("{name} {why} ({})", self.describe(&vec![MASK_ANY; self.week_games.len()])))),
        }
    }

    /// A completion a method returned as a counterexample, replayed. One that fails is a fault of that method.
    fn possible(&mut self, way: &[u8], results: Vec<Outcome>, by: Method, source: &str) -> Result<Answer, Stop> {
        if self.replay(way, &results) {
            Ok(Answer::Possible { results, by })
        } else {
            Err(Stop::Fault(format!(
                "{source} returned a completion that the seeding code does not accept as a counterexample ({})",
                self.describe(way)
            )))
        }
    }

    /// The list and the way, for the report of a fault.
    pub fn describe(&self, way: &[u8]) -> String {
        let conditions: Vec<String> = way
            .iter()
            .enumerate()
            .filter(|&(_, &m)| m != MASK_ANY)
            .map(|(v, &m)| {
                let mut results = String::new();
                for (bit, letter) in [(MASK_HOME, 'h'), (MASK_AWAY, 'a'), (MASK_TIE, 't')] {
                    if (m & bit) != 0 {
                        results.push(letter);
                    }
                }
                format!("{}={results}", self.idx.game_ids[self.week_games[v]])
            })
            .collect();
        format!(
            "{} {:?} {}{}, way {}",
            self.idx.team_ids[self.team],
            self.target,
            if self.want_make { "eliminate" } else { "clinch" },
            if self.mode == Mode::WinsOut { " wins-out" } else { "" },
            if conditions.is_empty() { "of every result".to_string() } else { conditions.join(",") }
        )
    }

    /// The cheap searches, each under a small fixed step limit.
    fn cheap(&mut self, way: &[u8]) -> Result<Option<Answer>, Stop> {
        let (idx, rules, team, target, want_make) = (self.idx, self.rules, self.team, self.target, self.want_make);
        // The run's stop cuts these searches too. One that is cut has no answer; an answer that is there is used,
        // however late it comes.
        let cut_at = self.options.cut_at;

        // The bound on points alone. Where it rules the way out, each condition it does not need is dropped, and
        // the wider way is proven by the same bound.
        let bound = |base: &SeasonState, weeks: &[usize], way: &[u8], level_counts: bool, nodes: usize| {
            points_branch_and_bound(idx, base, rules, team, target, want_make, level_counts, weeks, way, nodes, cut_at)
        };
        if let Some((false, _)) = bound(&self.base, &self.week_games, way, true, BOUND_NODES) {
            let mut wide = way.to_vec();
            for v in (0..wide.len()).rev() {
                if wide[v] == MASK_ANY {
                    continue;
                }
                let kept = wide[v];
                wide[v] = MASK_ANY;
                if !matches!(bound(&self.base, &self.week_games, &wide, true, BOUND_WIDEN_NODES), Some((false, _))) {
                    wide[v] = kept;
                }
            }
            return Ok(Some(Answer::Impossible { way: wide, by: Method::Search }));
        }
        if let Some((true, Some(results))) = bound(&self.base, &self.week_games, way, false, BOUND_NODES) {
            return self.possible(way, results, Method::Search, "the points bound").map(Some);
        }

        // The two exact searches.
        if self.stages[STATUS].on(2) {
            let found = status_first_search(
                idx, &self.base, rules, team, target, want_make, false, true, &self.week_games, way, STATUS_NODES, cut_at,
            );
            self.stages[STATUS].record(matches!(found, Some((false, _)) | Some((true, Some(_)))));
            match found {
                Some((false, _)) => return Ok(Some(Answer::Impossible { way: way.to_vec(), by: Method::Search })),
                Some((true, Some(results))) => {
                    return self.possible(way, results, Method::Search, "the status-first search").map(Some);
                }
                _ => {}
            }
        }
        if self.stages[EXACT].on(5) {
            let found = exact_combinatorial_search(
                idx, &self.base, rules, team, target, want_make, false, &self.week_games, way, EXACT_NODES, cut_at,
            );
            self.stages[EXACT].record(matches!(found, Some((false, _)) | Some((true, Some(_)))));
            match found {
                Some((false, _)) => return Ok(Some(Answer::Impossible { way: way.to_vec(), by: Method::Search })),
                Some((true, Some(results))) => {
                    return self.possible(way, results, Method::Search, "the exact search").map(Some);
                }
                _ => {}
            }
        }
        Ok(None)
    }

    /// The search and the solver loop in turns, until one of them answers or `rounds` rounds have passed.
    ///
    /// A method that gave none of the last eight answers of the list's turns has a quarter of its allowance in each
    /// round (`turn_allowances`). With the solver first, it otherwise has the use of up to its whole allowance on
    /// every question that comes to turns before the search may answer, also on a list whose questions the search
    /// answers; and a way the solver proves needs a second proof before the list keeps it, unless a proof the list
    /// has covers it. On one clinch list with 47,243 ways the solver gave 16,473 answers in turns, was called
    /// 63,528 times in all, and the list made 3,058 second proofs, in 150 minutes. With the quarter the search gave
    /// every answer of the turns, the solver was called 647 times, and the same ways took 66 minutes; the list
    /// asked other questions as well by then, so the gain is not the solver's time alone. The method is not
    /// switched off: the first answer it gives in a turn gives it the whole allowance back. A question that uses
    /// up its rounds is what it was, a probe without an answer and for `ask` a fault after 20 rounds; a method
    /// still at a quarter has then had a quarter of its last allowance.
    fn turns(&mut self, way: &[u8], rounds: u32) -> Result<Option<Answer>, Stop> {
        self.stats.came_to_turns += 1;
        let search_on = self.options.methods != Methods::SolverOnly;
        let solver_on = self.options.methods != Methods::SearchOnly && solver_available();
        if !search_on && !solver_on {
            return Err(Stop::Fault(format!("the solver is not available ({})", self.describe(way))));
        }
        // The status-first search declines some ways at no cost; the game-by-game search then has its turns.
        let mut status_first = status_first_search_takes(self.idx, &self.base, self.team, self.target, &self.week_games, way);

        for round in 0..rounds.min(MOST_ROUNDS) {
            breathe();
            self.stopped()?;
            self.stats.rounds += 1;
            self.stats.most_rounds = self.stats.most_rounds.max(round + 1);
            // The record of the turns changes only with an answer, which ends the question.
            let (nodes, effort) = turn_allowances(round, self.turn_answers, self.turn_questions);
            let solver_first = match self.options.balance {
                Balance::SolverFirst => true,
                Balance::LessUsedFirst => self.weighted_use(Method::Solver) <= self.weighted_use(Method::Search),
            };
            for (turn, method) in (if solver_first { [Method::Solver, Method::Search] } else { [Method::Search, Method::Solver] }).into_iter().enumerate() {
                // Between the two turns of a round the worker can go to another task as well.
                if turn > 0 {
                    breathe();
                    self.stopped()?;
                }
                let answer = match method {
                    Method::Solver if solver_on => self.solver_turn(way, effort)?,
                    Method::Search if search_on => self.search_turn(way, nodes, &mut status_first)?,
                    _ => None,
                };
                if let Some(answer) = answer {
                    let by_search = matches!(answer, Answer::Possible { by: Method::Search, .. } | Answer::Impossible { by: Method::Search, .. });
                    self.turn_answers = (self.turn_answers << 1) | u16::from(by_search);
                    self.turn_questions += 1;
                    return Ok(Some(answer));
                }
            }
            self.stopped()?;
        }
        Ok(None)
    }

    /// The work a method has done on this list, on one scale, for `Balance::LessUsedFirst`.
    fn weighted_use(&self, method: Method) -> f64 {
        let used = match method {
            Method::Search => self.stats.search_nodes as f64 / NODES_PER_EFFORT,
            Method::Solver => self.stats.solver_effort,
        };
        if answered_none_lately(self.turn_answers, self.turn_questions, method) { used * 4.0 } else { used }
    }

    /// The search's turn: the status-first search, or the game-by-game search once the status-first search has
    /// declined the way or given up at its refinement depth, where more nodes would not get it further.
    fn search_turn(&mut self, way: &[u8], nodes: usize, status_first: &mut bool) -> Result<Option<Answer>, Stop> {
        let (idx, rules, team, target, want_make) = (self.idx, self.rules, self.team, self.target, self.want_make);
        let mut answered = None;
        if *status_first {
            let (found, work) = status_first_search_counted(
                idx, &self.base, rules, team, target, want_make, true, &self.week_games, way, nodes, self.options.cut_at,
            );
            self.stats.search_nodes = self.stats.search_nodes.saturating_add(work.nodes as u64);
            worked(work.nodes as f64 / NODES_PER_EFFORT);
            if found.is_none() {
                // A search that was cut says nothing about the way, and nothing about itself either.
                self.stopped()?;
            }
            match found {
                Some(_) => answered = Some((found, "the status-first search")),
                None if work.gave_up => *status_first = false,
                None => return Ok(None),
            }
        }
        let (found, source) = match answered {
            Some(answer) => answer,
            None => {
                // This search does not say how many nodes it used; its turn counts as the whole allowance.
                self.stats.search_nodes = self.stats.search_nodes.saturating_add(nodes as u64);
                worked(nodes as f64 / NODES_PER_EFFORT);
                let found = exact_combinatorial_search_game_only(
                    idx, &self.base, rules, team, target, want_make, false, &self.week_games, way, nodes, self.options.cut_at,
                );
                (found, "the game-by-game search")
            }
        };
        match found {
            Some((false, _)) => Ok(Some(Answer::Impossible { way: way.to_vec(), by: Method::Search })),
            Some((true, Some(results))) => self.possible(way, results, Method::Search, source).map(Some),
            _ => Ok(None),
        }
    }

    /// The list's model, built when the solver is first needed.
    fn build_model(&mut self) {
        if self.model.is_none() && !self.open_games.is_empty() {
            let week_col: Vec<Option<usize>> = self.week_games.iter().map(|&g| self.col_of_game[g]).collect();
            self.model = QuestionModel::new(
                self.idx,
                &self.base,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                self.open_games.clone(),
                self.col_of_game.clone(),
                self.week_games.clone(),
                week_col,
                ModelOptions::of_list(),
            );
        }
    }

    fn solver_turn(&mut self, way: &[u8], effort: f64) -> Result<Option<Answer>, Stop> {
        self.build_model();
        let Some(model) = self.model.as_mut() else {
            return Err(Stop::Fault(format!("the solver's model could not be built ({})", self.describe(way))));
        };
        let before = model.effort();
        let turn = model.turn(way, effort, true, self.options.cut_at);
        self.stats.solver_effort += model.effort() - before;
        match turn {
            Turn::Unfinished => Ok(None),
            Turn::Failed(why) => Err(Stop::Fault(format!("{why} ({})", self.describe(way)))),
            Turn::Possible(results) => self.possible(way, results, Method::Solver, "the solver loop").map(Some),
            Turn::Impossible(proven) => {
                // The model's word counts only while it has a solution for every counterexample on record.
                if let Some(model) = self.model.as_mut()
                    && let Some(why) = Self::held_against_record(&mut self.on_record, model, self.options.cut_at, &mut self.stats)
                {
                    return Err(Stop::Fault(format!("the list's model {why} ({})", self.describe(way))));
                }
                // The solver may prove a wider way than was asked: one that leaves out games its model does not use.
                if contains(&proven, way) {
                    Ok(Some(Answer::Impossible { way: proven, by: Method::Solver }))
                } else {
                    Err(Stop::Fault(format!("the solver loop proved a way that does not contain the one asked ({})", self.describe(way))))
                }
            }
        }
    }
}

/// The search's nodes and the solver's effort for their turns in a round of a question, the first round being 0:
/// four times the round before, and a quarter of that for a method that has answered none lately, which from the
/// second round on has what its own round before would have been.
fn turn_allowances(round: u32, answers: u16, questions: u32) -> (usize, f64) {
    let grown = 4usize.saturating_pow(round);
    let part = |method| if answered_none_lately(answers, questions, method) { LATE_PART } else { 1 };
    (TURN_NODES.saturating_mul(grown) / part(Method::Search), TURN_EFFORT * grown as f64 / part(Method::Solver) as f64)
}

/// Whether a method gave none of the last eight answers of a list's turns. `answers` has a bit for each question
/// that was answered in a turn, set when the search answered it, the newest lowest; `questions` is how many there
/// were. A question that came to turns and was left open is not among them. With fewer than eight neither method
/// has answered none. A list that asks one method only has every answer from that method, so the rule never falls
/// on a method that is alone.
fn answered_none_lately(answers: u16, questions: u32, method: Method) -> bool {
    let last_eight = answers & 0xFF;
    questions >= 8
        && match method {
            Method::Search => last_eight == 0,
            Method::Solver => last_eight == 0xFF,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The record of a list's turns after these answers, the oldest first: `true` for one the search gave.
    fn record_of(answers: &[bool]) -> (u16, u32) {
        answers.iter().fold((0, 0), |(bits, questions), &by_search| ((bits << 1) | u16::from(by_search), questions + 1))
    }

    /// A method has answered none lately once the other one gave each of the last eight answers of the turns, and
    /// no longer as soon as it gives one itself. Before the list has eight such answers that holds for neither.
    #[test]
    fn a_method_has_answered_none_lately_when_the_other_gave_the_last_eight_answers_of_the_turns() {
        let lately = |answers: &[bool], method| {
            let (bits, questions) = record_of(answers);
            answered_none_lately(bits, questions, method)
        };
        for by_search in [false, true] {
            let (other, it) =
                if by_search { (Method::Search, Method::Solver) } else { (Method::Solver, Method::Search) };
            let mut answers = vec![by_search; 7];
            assert!(!lately(&answers, it) && !lately(&answers, other), "seven answers are too few");
            answers.push(by_search);
            assert!(lately(&answers, it) && !lately(&answers, other));
            // Its own answer counts while it is one of the last eight.
            answers.push(!by_search);
            for _ in 0..7 {
                assert!(!lately(&answers, it) && !lately(&answers, other));
                answers.push(by_search);
            }
            assert!(!lately(&answers, it));
            answers.push(by_search);
            assert!(lately(&answers, it) && !lately(&answers, other));
        }
        // Older answers than the last eight do not count, however many the method gave.
        let mut answers = vec![true; 30];
        answers.extend([false; 8]);
        assert!(lately(&answers, Method::Search) && !lately(&answers, Method::Solver));
    }

    /// What the two turns of a round are given: the first round's allowances and four times as much in the second,
    /// and for the method that gave none of the last eight answers a quarter of that, the other one's unchanged.
    #[test]
    fn a_method_that_answered_none_lately_has_a_quarter_of_its_allowance_in_a_round() {
        let allowances = |answers: &[bool], round| {
            let (bits, questions) = record_of(answers);
            turn_allowances(round, bits, questions)
        };
        // Nine answers, of which the search gave the eighth from the end.
        let mixed = [false, true, false, false, false, false, false, false, false];
        for full in [&[][..], &[true; 7][..], &[false; 7][..], &mixed[..]] {
            assert_eq!(allowances(full, 0), (TURN_NODES, TURN_EFFORT));
            assert_eq!(allowances(full, 1), (TURN_NODES * 4, TURN_EFFORT * 4.0));
        }
        let (by_search, by_solver) = ([true; 8], [false; 8]);
        assert_eq!(allowances(&by_search, 0), (TURN_NODES, TURN_EFFORT / 4.0));
        assert_eq!(allowances(&by_solver, 0), (TURN_NODES / 4, TURN_EFFORT));
        assert_eq!(allowances(&by_search, 1), (TURN_NODES * 4, TURN_EFFORT));
        assert_eq!(allowances(&by_solver, 1), (TURN_NODES, TURN_EFFORT * 4.0));
        // The last round's allowances are those of the first, grown as often: nothing has saturated by then.
        let last = MOST_ROUNDS - 1;
        let grown = 4usize.checked_pow(last).and_then(|grown| grown.checked_mul(TURN_NODES).map(|_| grown)).unwrap();
        assert_eq!(allowances(&by_solver, last), (TURN_NODES * grown / 4, TURN_EFFORT * grown as f64));
        assert_eq!(allowances(&by_search, last), (TURN_NODES * grown, TURN_EFFORT * grown as f64 / 4.0));
    }

    /// How many ways a prover of second proofs sits out before it is tried again, having just failed a try. No
    /// prover sits out more than 63 ways in a row.
    fn ways_sat_out(stage: &mut Stage, waits_longer: bool) -> u32 {
        (0..64).find(|_| stage.on_in_second_proofs(waits_longer)).expect("a prover that sat out 64 ways is tried again")
    }

    /// A solver model of second proofs that keeps failing is tried after 8 ways, then 16, 32 and 64, and no more
    /// rarely than every 64th way; once it settles a way it is on again, and its next wait is the short one.
    #[test]
    fn a_solver_model_of_second_proofs_waits_longer_each_time_it_fails_again() {
        let mut stage = Stage::default();
        // Its first two tries are free, and both fail.
        for _ in 0..2 {
            assert!(stage.on_in_second_proofs(true));
            stage.record(false);
        }
        for expected in [7, 15, 31, 63, 63, 63] {
            assert_eq!(ways_sat_out(&mut stage, true), expected);
            stage.record(false);
        }

        assert_eq!(ways_sat_out(&mut stage, true), 63);
        stage.record(true);
        // It settled one of its last two tries, so it has the next two whatever comes of the first.
        assert!(stage.on_in_second_proofs(true));
        stage.record(false);
        assert!(stage.on_in_second_proofs(true));
        stage.record(false);
        assert_eq!(ways_sat_out(&mut stage, true), 7);
    }

    /// The search among the provers is tried again every eighth way however often it has failed: what it proves
    /// can be shown without waiting for the re-proof.
    #[test]
    fn the_search_of_second_proofs_is_tried_again_every_eighth_way() {
        let mut stage = Stage::default();
        for _ in 0..2 {
            assert!(stage.on_in_second_proofs(false));
            stage.record(false);
        }
        for _ in 0..6 {
            assert_eq!(ways_sat_out(&mut stage, false), 7);
            stage.record(false);
        }
    }
}
