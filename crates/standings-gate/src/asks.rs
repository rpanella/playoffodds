//! The check of the question path (`standings_clinch::ask`).
//!
//! A question is a way and a mode; the answer is "possible", with a completion, or "impossible". On a small season
//! every completion can be tried, so the right answer to any question is known, and every answer is compared with
//! it: the answer of the two methods together, of the searches alone and of the solver alone. That also checks the
//! wider way an "impossible" answer may come back with, and the step that settles the team's later games before
//! anything is asked, because the completions tried here leave those games open.
//!
//! A real week has too many completions for that. There the searches and the solver are put to the same questions
//! as optional ones, and where both answer they must agree. A "possible" answer proves itself, so a disagreement
//! names the method that is wrong. Where the solver proves a wider way than it was asked, that way goes to the
//! search as well.

use std::panic::{AssertUnwindSafe, catch_unwind};

use standings_clinch::ask::{Answer, AskOptions, Asker, Balance, Method, Methods, Mode, Proof, SecondProof, Stop};
use standings_clinch::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};
use standings_core::{ClinchTarget, Outcome, SeasonState, verify_completion};

use crate::{Rng, Season, letter_of, mask_of};

pub struct AskCheckOptions {
    /// Ways asked for each list.
    pub samples: usize,
    pub seed: u64,
    /// Only this team's lists.
    pub team: Option<String>,
    /// Rounds of turns a method gets on a real week before a question is left undecided.
    pub rounds: u32,
    pub balance: Balance,
    /// For the test of this check: the solver's model gets a row that is wrong on purpose, which must be reported.
    pub wrong_row: bool,
}

#[derive(Default)]
pub struct AskReport {
    pub lists: usize,
    pub questions: usize,
    pub possible: usize,
    pub impossible: usize,
    /// Answers compared with every completion of a small season.
    pub compared: usize,
    /// Questions of a real week that both methods answered.
    pub both_answered: usize,
    /// Questions of a real week that a method gave up on.
    pub undecided: usize,
    /// Wider ways the solver proved on a real week, each put to the search.
    pub wider_ways: usize,
    /// Second proofs asked on a small season: of ways with no counterexample, which must be proven, and of ways
    /// with one, which must end in a fault.
    pub second_proofs: usize,
    /// Of those, the proofs that one prover alone was asked for, each checked to name that prover.
    pub by_forced_prover: usize,
    /// Of those, the ones settled before any prover ran: the way contradicts the mode, or no game is open.
    pub without_prover: usize,
    pub wrong: usize,
    pub faults: usize,
    pub fails: Vec<String>,
}

impl AskReport {
    pub fn failed(&self) -> bool {
        self.wrong + self.faults > 0
    }

    fn fail(&mut self, line: String) {
        if self.fails.len() < 200 {
            self.fails.push(line);
        }
    }
}

/// Seasons with at most this many open games are checked against every completion.
const MOST_OPEN_FOR_ALL: usize = 7;

pub fn ask_check(season: &Season, opts: &AskCheckOptions) -> AskReport {
    let mut report = AskReport::default();
    let mut targets = vec![ClinchTarget::Playoffs, ClinchTarget::Division];
    if season.rules.byes > 0 {
        targets.push(ClinchTarget::TopSeed);
    }
    for team in 0..season.idx.n {
        if opts.team.as_ref().is_some_and(|only| season.idx.team_ids[team] != *only) {
            continue;
        }
        for (t, &target) in targets.iter().enumerate() {
            // A clinch list, an elimination list, and the question behind "controls its own destiny".
            for (m, (want_make, mode)) in [(false, Mode::Plain), (true, Mode::Plain), (false, Mode::WinsOut)].into_iter().enumerate() {
                let mut rng = Rng::new(opts.seed ^ ((team as u64) << 16) ^ ((t as u64) << 8) ^ m as u64 ^ 0xA5C);
                let list = List { season, team, target, want_make, mode };
                report.lists += 1;
                // A panic in the engine is a fault of the engine, reported like the others.
                let caught = catch_unwind(AssertUnwindSafe(|| {
                    if season.open_games().len() <= MOST_OPEN_FOR_ALL {
                        list.against_every_completion(opts, &mut rng, &mut report);
                    } else {
                        list.method_against_method(opts, &mut rng, &mut report);
                    }
                }));
                if let Err(panic) = caught {
                    let message = panic
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| panic.downcast_ref::<&str>().copied())
                        .unwrap_or("no message");
                    report.faults += 1;
                    report.fail(format!("FAULT {} panic: {message}", list.label()));
                }
            }
        }
    }
    report
}

struct List<'a> {
    season: &'a Season,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    mode: Mode,
}

fn way_text(season: &Season, way: &[u8]) -> String {
    let parts: Vec<String> = way
        .iter()
        .enumerate()
        .filter(|&(_, &m)| m != MASK_ANY)
        .map(|(v, &m)| {
            let results: String =
                [Outcome::HomeWin, Outcome::AwayWin, Outcome::Tie].into_iter().filter(|&r| (m & mask_of(r)) != 0).map(letter_of).collect();
            format!("{}={results}", season.idx.game_ids[season.week[v]])
        })
        .collect();
    if parts.is_empty() { "-".to_string() } else { parts.join(",") }
}

impl<'a> List<'a> {
    fn label(&self) -> String {
        let target = match self.target {
            ClinchTarget::Playoffs => "playoffs",
            ClinchTarget::Division => "division",
            ClinchTarget::TopSeed => "top_seed",
        };
        let outcome = if self.want_make { "eliminate" } else { "clinch" };
        let mode = if self.mode == Mode::WinsOut { " wins-out" } else { "" };
        format!("{} {} {target} {outcome}{mode}", self.season.name, self.season.idx.team_ids[self.team])
    }

    fn asker(&self, methods: Methods, balance: Balance) -> Asker<'a> {
        let s = self.season;
        let options = AskOptions { methods, balance, ..AskOptions::default() };
        Asker::new(&s.idx, &s.baseline, s.rules, self.team, self.target, self.want_make, self.mode, &s.week, options)
    }

    /// Whether the finished season `state` is a counterexample in this list's mode.
    fn counts(&self, state: &SeasonState) -> bool {
        let idx = &self.season.idx;
        let wins_out = || {
            idx.team_games[self.team].iter().all(|&g| {
                self.season.baseline.result[g] != Outcome::Unplayed
                    || state.result[g] == if idx.home[g] == self.team { Outcome::HomeWin } else { Outcome::AwayWin }
            })
        };
        verify_completion(idx, state, self.season.rules, self.team, self.target, self.want_make, false, None)
            && (self.mode == Mode::Plain || wins_out())
    }

    /// A completion a method returned: a result for every open game, inside the way, and a counterexample.
    fn holds(&self, way: &[u8], results: &[Outcome]) -> bool {
        let s = self.season;
        let mut state = s.baseline.clone();
        for g in s.open_games() {
            if results[g] == Outcome::Unplayed {
                return false;
            }
            state.apply(&s.idx, g, results[g], None);
        }
        state.result == results
            && s.week.iter().zip(way).all(|(&g, &m)| (m & mask_of(results[g])) != 0)
            && self.counts(&state)
    }

    fn against_every_completion(&self, opts: &AskCheckOptions, rng: &mut Rng, report: &mut AskReport) {
        let s = self.season;
        let open = s.open_games();
        let results = [Outcome::HomeWin, Outcome::AwayWin, Outcome::Tie];
        // Every completion of the season as it stands: the week's results of each one that is a counterexample.
        let week_pos: Vec<usize> = s.week.iter().map(|g| open.iter().position(|o| o == g).expect("a week game is open")).collect();
        let mut counterexamples: Vec<Vec<u8>> = Vec::new();
        for code in 0..3usize.pow(open.len() as u32) {
            let mut state = s.baseline.clone();
            let mut c = code;
            let mut drawn = Vec::with_capacity(open.len());
            for &g in &open {
                state.apply(&s.idx, g, results[c % 3], None);
                drawn.push(results[c % 3]);
                c /= 3;
            }
            if self.counts(&state) {
                counterexamples.push(week_pos.iter().map(|&p| mask_of(drawn[p])).collect());
            }
        }
        counterexamples.sort();
        counterexamples.dedup();
        let possible = |way: &[u8]| counterexamples.iter().any(|c| c.iter().zip(way).all(|(&r, &m)| (r & m) != 0));

        let kinds = [(Methods::Both, "both"), (Methods::SearchOnly, "search"), (Methods::SolverOnly, "solver")];
        let mut askers: Vec<Asker<'_>> = kinds.iter().map(|&(methods, _)| self.asker(methods, opts.balance)).collect();
        if opts.wrong_row {
            askers.iter_mut().for_each(Asker::add_wrong_row_for_test);
        }
        let mut one_prover = [Proof::Search, Proof::LeanSolver, Proof::ExactSolver, Proof::Solver].map(|proof| {
            let options = AskOptions { second_proof: SecondProof::Only(proof), ..AskOptions::default() };
            Asker::new(&s.idx, &s.baseline, s.rules, self.team, self.target, self.want_make, self.mode, &s.week, options)
        });
        for sample in 0..opts.samples {
            // A random way; the first is the way of every result.
            let way: Vec<u8> = (0..s.week.len())
                .map(|_| if sample == 0 || rng.below(2) == 0 { MASK_ANY } else { 1 + rng.below(6) as u8 })
                .collect();
            let truth = possible(&way);
            report.questions += 1;
            if truth {
                report.possible += 1;
            } else {
                report.impossible += 1;
            }
            for (asker, &(_, name)) in askers.iter_mut().zip(&kinds) {
                report.compared += 1;
                let wrong = match asker.ask(&way) {
                    Ok(Answer::Possible { results, .. }) => (!truth || !self.holds(&way, &results)).then_some("possible"),
                    Ok(Answer::Impossible { way: proven, .. }) => {
                        let contains = proven.iter().zip(&way).all(|(&p, &a)| (p & a) == a);
                        (truth || !contains || possible(&proven)).then_some("impossible")
                    }
                    Err(Stop::Fault(fault)) => {
                        report.faults += 1;
                        report.fail(format!("FAULT {} {name} {}: {fault}", self.label(), way_text(s, &way)));
                        None
                    }
                    Err(Stop::Stopped) => None,
                };
                if let Some(answer) = wrong {
                    report.wrong += 1;
                    let right = if truth { "possible" } else { "impossible" };
                    report.fail(format!("WRONG {} {name} {}: answered {answer}, is {right}", self.label(), way_text(s, &way)));
                }
            }
            // The second proof, as if the solver had called this way impossible: it proves the way when that is
            // right, and comes back with a counterexample when it is not. Six times: as the engine runs it, by
            // its models without the search, and by each of the four provers alone (on a small season the search
            // would otherwise leave the models next to nothing, and the lean model the two after it). The model
            // with exact corrections and the copy of the list's model are kept from one way of the list to the
            // next, which this checks too.
            if sample % 4 == 0 {
                for which in 0..6 {
                    let (asker, name) = match which {
                        0 => (&mut askers[0], "second proof"),
                        1 => (&mut askers[2], "second proof by the solver"),
                        2 => (&mut one_prover[0], "second proof by the search alone"),
                        3 => (&mut one_prover[1], "second proof by the lean model alone"),
                        4 => (&mut one_prover[2], "second proof by the model with exact corrections alone"),
                        _ => (&mut one_prover[3], "second proof by a copy of the list's model alone"),
                    };
                    report.second_proofs += 1;
                    // A forced prover is the one that proves, unless the way never reaches a prover.
                    let forced = (which >= 2).then(|| [Proof::Search, Proof::LeanSolver, Proof::ExactSolver, Proof::Solver][which - 2]);
                    let no_prover = asker.second_proof_needs_no_prover(&way);
                    if no_prover {
                        report.without_prover += 1;
                    }
                    let wrong = match asker.second_proof_or_counterexample(&way) {
                        Ok(Ok(_)) if truth => Some("proven".to_string()),
                        Ok(Ok(proof)) => match forced {
                            Some(_) if no_prover => (proof != Proof::Search).then(|| format!("proven by {proof:?} where no prover runs")),
                            Some(prover) => {
                                report.by_forced_prover += 1;
                                (proof != prover).then(|| format!("proven by {proof:?}, not by the prover asked for"))
                            }
                            None => None,
                        },
                        Ok(Err(results)) => (!truth || !self.holds(&way, &results)).then(|| "a completion that is no counterexample".to_string()),
                        Err(Stop::Stopped) => None,
                        Err(Stop::Fault(fault)) => Some(format!("fault: {fault}")),
                    };
                    if let Some(outcome) = wrong {
                        report.wrong += 1;
                        let right = if truth { "possible" } else { "impossible" };
                        report.fail(format!("WRONG {} {name} {}: {outcome}; the way is {right}", self.label(), way_text(s, &way)));
                    }
                }
            }
        }
    }

    fn method_against_method(&self, opts: &AskCheckOptions, rng: &mut Rng, report: &mut AskReport) {
        let s = self.season;
        let w = s.week.len();
        let idx = &s.idx;
        let own: Vec<usize> = (0..w).filter(|&v| idx.home[s.week[v]] == self.team || idx.away[s.week[v]] == self.team).collect();
        let mut search = self.asker(Methods::SearchOnly, opts.balance);
        let mut solver = self.asker(Methods::SolverOnly, opts.balance);
        for sample in 0..opts.samples {
            // The first way is the way of every result. The others: a result for every game of the week, some of
            // the games then left free, and every third way with two to four of its conditions widened to two
            // results, which is the kind of way the two methods find hardest.
            let mut way: Vec<u8> = vec![MASK_ANY; w];
            if sample > 0 {
                for mask in way.iter_mut() {
                    *mask = mask_of([Outcome::HomeWin, Outcome::AwayWin, Outcome::Tie][if rng.below(12) == 0 { 2 } else { rng.below(2) as usize }]);
                }
                for _ in 0..rng.below(w as u64 + 1) {
                    way[rng.below(w as u64) as usize] = MASK_ANY;
                }
                // A way against winning out is answered before either method runs; one way in eight keeps such a
                // condition, the others let the team win its own game.
                if self.mode == Mode::WinsOut && rng.below(8) != 0 {
                    for &v in &own {
                        way[v] = MASK_ANY;
                    }
                }
                if sample % 3 == 1 {
                    // Two to four different games, each with one result more than it had (or with two, if it was
                    // free). Under winning out the team's own game keeps what the lines above gave it.
                    let mut games: Vec<usize> = (0..w).filter(|v| self.mode != Mode::WinsOut || !own.contains(v)).collect();
                    for _ in 0..(2 + rng.below(3) as usize).min(games.len()) {
                        let v = games.swap_remove(rng.below(games.len() as u64) as usize);
                        let single = [MASK_HOME, MASK_AWAY, MASK_TIE];
                        if way[v] == MASK_ANY {
                            way[v] = MASK_ANY & !single[rng.below(3) as usize];
                        } else if way[v].count_ones() == 1 {
                            let others: Vec<u8> = single.into_iter().filter(|&m| m != way[v]).collect();
                            way[v] |= others[rng.below(2) as usize];
                        }
                    }
                }
            }
            report.questions += 1;
            let mut answers: Vec<Option<bool>> = Vec::new();
            let mut wider: Option<Vec<u8>> = None;
            for (asker, name) in [(&mut search, "search"), (&mut solver, "solver")] {
                let answer = match asker.probe(&way, opts.rounds) {
                    Ok(Some(Answer::Possible { results, by })) => {
                        if !self.holds(&way, &results) || (by == Method::Search) != (name == "search") {
                            report.wrong += 1;
                            report.fail(format!("WRONG {} {name} {}: its completion is no counterexample inside the way", self.label(), way_text(s, &way)));
                        }
                        Some(true)
                    }
                    Ok(Some(Answer::Impossible { way: proven, .. })) => {
                        if !proven.iter().zip(&way).all(|(&p, &a)| (p & a) == a) {
                            report.wrong += 1;
                            report.fail(format!("WRONG {} {name} {}: the way it proved does not contain the way asked", self.label(), way_text(s, &way)));
                        } else if name == "solver" && proven != way {
                            wider = Some(proven);
                        }
                        Some(false)
                    }
                    Ok(None) | Err(Stop::Stopped) => None,
                    Err(Stop::Fault(fault)) => {
                        report.faults += 1;
                        report.fail(format!("FAULT {} {name} {}: {fault}", self.label(), way_text(s, &way)));
                        None
                    }
                };
                answers.push(answer);
            }
            match (answers[0], answers[1]) {
                (Some(by_search), Some(by_solver)) => {
                    report.both_answered += 1;
                    if by_search {
                        report.possible += 1;
                    } else {
                        report.impossible += 1;
                    }
                    if by_search != by_solver {
                        // The method that says "possible" has shown a counterexample.
                        report.wrong += 1;
                        let wrong = if by_search { "solver" } else { "search" };
                        report.fail(format!("WRONG {} {wrong} {}: answered impossible, the other method has a counterexample", self.label(), way_text(s, &way)));
                    }
                }
                _ => report.undecided += 1,
            }
            // The solver proved a wider way than was asked: the search must not find a counterexample inside it.
            if let Some(proven) = wider {
                report.wider_ways += 1;
                match search.probe(&proven, opts.rounds) {
                    Ok(Some(Answer::Possible { results, .. })) => {
                        report.wrong += 1;
                        let whose = if self.holds(&proven, &results) {
                            "solver: the wider way it proved has a counterexample"
                        } else {
                            "search: its completion is no counterexample inside the wider way the solver proved"
                        };
                        report.fail(format!("WRONG {} {whose} ({} widened to {})", self.label(), way_text(s, &way), way_text(s, &proven)));
                    }
                    Err(Stop::Fault(fault)) => {
                        report.faults += 1;
                        report.fail(format!("FAULT {} search {}: {fault}", self.label(), way_text(s, &proven)));
                    }
                    _ => {}
                }
            }
        }
    }
}
