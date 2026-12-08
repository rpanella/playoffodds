//! The row test of the solver's rule model.
//!
//! The model is only allowed to be loose: every completion of the season that really is a counterexample (the team
//! misses what a clinch list says it has, or gets what an elimination list says it cannot) must be a solution of the
//! model. A row that excludes one makes the solver call a way impossible that is not.
//!
//! So: build the model as the engine builds it for a week question (the team's later games settled first), give
//! every other open game a random result, and ask the seeding code whether that completion is a counterexample. If
//! it is, pin the model to it: the model must be feasible. With `learned`, completions that are not counterexamples
//! are put to a second copy of the model, alone or as ways with a few games left free, so that it learns correction
//! rows; what it answers there is compared with every completion of those free games, and every counterexample seen
//! before must still be feasible afterwards.

use std::panic::{AssertUnwindSafe, catch_unwind};

use standings_clinch::highs_cegar::{HighsCegarBackend, ModelOptions, Turn};
use standings_clinch::implicants::MASK_ANY;
use standings_core::{ClinchTarget, Outcome, SeasonState, verify_completion};

use crate::{Rng, Season, letter_of, mask_of};

pub struct RowOptions {
    /// Completions drawn for each list.
    pub samples: usize,
    pub seed: u64,
    pub learned: bool,
    /// Only this team's lists.
    pub team: Option<String>,
    /// Counterexamples of each list to hand back in `RowReport::counterexample_lines`, for a test of another model.
    pub keep_per_list: usize,
    /// For the test of this test: every model gets a row that is wrong on purpose, which must be reported.
    pub wrong_row: bool,
}

#[derive(Default)]
pub struct RowReport {
    pub lists: usize,
    pub samples: usize,
    pub counterexamples: usize,
    /// Real counterexamples a model called infeasible.
    pub excluded: usize,
    /// Questions a model did not answer.
    pub undecided: usize,
    /// One line for each of the first failures, with the completion, so it can be replayed.
    pub fails: Vec<String>,
    /// `CX <list> <completion>`: real counterexamples, each with a result for every game open in the season.
    pub counterexample_lines: Vec<String>,
}

impl RowReport {
    pub fn failed(&self) -> bool {
        self.excluded + self.undecided > 0
    }

    fn fail(&mut self, line: String) {
        if self.fails.len() < 200 {
            self.fails.push(line);
        }
    }
}

/// The models the engine asks a list's questions of (without and with exact strength-of-victory rows), and the lean
/// and the reduced model of a second proof.
const MODELS: [(ModelOptions, &str); 4] = [
    (ModelOptions { exact_sov: false, lean: false, reduced: false, exact_corrections: false }, "linear"),
    (ModelOptions { exact_sov: true, lean: false, reduced: false, exact_corrections: false }, "full"),
    (ModelOptions { exact_sov: false, lean: true, reduced: false, exact_corrections: false }, "lean"),
    (ModelOptions { exact_sov: false, lean: false, reduced: true, exact_corrections: true }, "reduced"),
];
/// An allowance no question of the test comes near: a turn then ends with an answer.
const NO_LIMIT: f64 = 1.0e12;

pub fn row_test(season: &Season, opts: &RowOptions) -> RowReport {
    let mut report = RowReport::default();
    let mut targets = vec![ClinchTarget::Playoffs, ClinchTarget::Division];
    if season.rules.byes > 0 {
        targets.push(ClinchTarget::TopSeed);
    }
    for team in 0..season.idx.n {
        if opts.team.as_ref().is_some_and(|only| season.idx.team_ids[team] != *only) {
            continue;
        }
        for (t, &target) in targets.iter().enumerate() {
            // A clinch list, an elimination list, and the wins-out question behind "controls its own destiny".
            for (m, (want_make, wins_out)) in [(false, false), (true, false), (false, true)].into_iter().enumerate() {
                let mut rng = Rng::new(opts.seed ^ ((team as u64) << 16) ^ ((t as u64) << 8) ^ m as u64);
                let list = List { team, target, want_make, wins_out };
                // A panic while a model is built or corrected is a fault of the engine, reported like the others.
                let caught = catch_unwind(AssertUnwindSafe(|| one_list(season, &list, opts, &mut rng, &mut report)));
                if let Err(panic) = caught {
                    let message = panic
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| panic.downcast_ref::<&str>().copied())
                        .unwrap_or("no message");
                    report.undecided += 1;
                    report.fail(format!("FAIL {} panic: {message}", list.label(season)));
                }
            }
        }
    }
    report
}

struct List {
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    wins_out: bool,
}

impl List {
    fn label(&self, season: &Season) -> String {
        let target = match self.target {
            ClinchTarget::Playoffs => "playoffs",
            ClinchTarget::Division => "division",
            ClinchTarget::TopSeed => "top_seed",
        };
        let outcome = if self.want_make { "eliminate" } else { "clinch" };
        let mode = if self.wins_out { " wins-out" } else { "" };
        format!("{} {} {target} {outcome}{mode}", season.name, season.idx.team_ids[self.team])
    }
}

fn draw(rng: &mut Rng, tie_one_in: u64) -> Outcome {
    if rng.below(tie_one_in) == 0 {
        Outcome::Tie
    } else if rng.below(2) == 0 {
        Outcome::HomeWin
    } else {
        Outcome::AwayWin
    }
}

/// A week question as the engine prepares it: the team's games after this week settled, every other game open.
struct Question<'a> {
    season: &'a Season,
    list: &'a List,
    base: SeasonState,
    /// The games still open: the columns of the model.
    open: Vec<usize>,
    col_of_game: Vec<Option<usize>>,
}

impl<'a> Question<'a> {
    fn new(season: &'a Season, list: &'a List) -> Self {
        let idx = &season.idx;
        // As `SeasonCegarSolver::new` prepares a week question: the team's games after this week are won when a
        // completion that makes the target is looked for (or the team wins out), and lost otherwise.
        let mut in_week = vec![false; idx.game_ids.len()];
        for &g in &season.week {
            in_week[g] = true;
        }
        let win_own = list.want_make || list.wins_out;
        let mut base = season.baseline.clone();
        for &g in &idx.team_games[list.team] {
            if base.result[g] == Outcome::Unplayed && !in_week[g] {
                let won = if (idx.home[g] == list.team) == win_own { Outcome::HomeWin } else { Outcome::AwayWin };
                base.apply(idx, g, won, None);
            }
        }
        let open: Vec<usize> = (0..idx.game_ids.len()).filter(|&g| base.result[g] == Outcome::Unplayed).collect();
        let mut col_of_game = vec![None; idx.game_ids.len()];
        for (k, &g) in open.iter().enumerate() {
            col_of_game[g] = Some(k);
        }
        Self { season, list, base, open, col_of_game }
    }

    /// The model. Every open game is handed over as a game of the way, so a way pins the whole model; the rows do
    /// not depend on which games those are.
    fn build(&self, options: ModelOptions, wrong_row: bool) -> HighsCegarBackend<'a> {
        let cols: Vec<Option<usize>> = (0..self.open.len()).map(Some).collect();
        let List { team, target, want_make, .. } = *self.list;
        let mut model = HighsCegarBackend::new(
            &self.season.idx,
            &self.base,
            self.season.rules,
            team,
            target,
            want_make,
            self.open.clone(),
            self.col_of_game.clone(),
            self.open.clone(),
            cols,
            options,
        )
        .expect("the model of a list with open games");
        if wrong_row {
            model.add_wrong_row_for_test(0);
        }
        model
    }

    fn models(&self, wrong_row: bool) -> Vec<HighsCegarBackend<'a>> {
        MODELS.iter().map(|&(options, _)| self.build(options, wrong_row)).collect()
    }

    /// The finished season when the open games end as `results` (one for each of `open`).
    fn state_of(&self, results: &[Outcome]) -> SeasonState {
        let mut state = self.base.clone();
        for (k, &g) in self.open.iter().enumerate() {
            state.apply(&self.season.idx, g, results[k], None);
        }
        state
    }

    fn is_counterexample(&self, results: &[Outcome]) -> bool {
        let List { team, target, want_make, .. } = *self.list;
        verify_completion(&self.season.idx, &self.state_of(results), self.season.rules, team, target, want_make, false, None)
    }

    fn line(&self, model: &str, stage: &str, results: &[Outcome]) -> String {
        let games: Vec<String> = self
            .open
            .iter()
            .zip(results)
            .map(|(&g, &r)| format!("{}={}", self.season.idx.game_ids[g], letter_of(r)))
            .collect();
        format!("FAIL {} {model} {stage} {}", self.list.label(self.season), games.join(","))
    }
}

/// Completions that are known counterexamples a model once excluded, put to the models again. One per line:
/// `<team> <target> <clinch|eliminate> <game=result,...>`. The team's games after this week first get the result the
/// engine settles them with; a completion that is no counterexample after that is counted as a sample only.
pub fn replay(season: &Season, lines: &str) -> Result<RowReport, String> {
    let idx = &season.idx;
    let mut report = RowReport::default();
    for text in lines.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let fields: Vec<&str> = text.split(' ').collect();
        let [team, target, outcome, completion] = fields.as_slice() else {
            return Err(format!("{}: a replay line is <team> <target> <outcome> <completion>", season.name));
        };
        let list = List {
            team: *idx.team_index.get(*team).ok_or_else(|| format!("unknown team {team}"))?,
            target: match *target {
                "playoffs" => ClinchTarget::Playoffs,
                "division" => ClinchTarget::Division,
                "top_seed" => ClinchTarget::TopSeed,
                other => return Err(format!("unknown target {other}")),
            },
            want_make: *outcome == "eliminate",
            wins_out: false,
        };
        let q = Question::new(season, &list);
        let all = crate::parse_results(idx, completion)?;
        let results: Vec<Outcome> = q.open.iter().map(|&g| all[g]).collect();
        if results.contains(&Outcome::Unplayed) {
            return Err(format!("{}: a replay line leaves a game open", season.name));
        }
        report.samples += 1;
        if !q.is_counterexample(&results) {
            continue;
        }
        report.counterexamples += 1;
        let cube: Vec<u8> = results.iter().map(|&r| mask_of(r)).collect();
        for (model, &(_, name)) in q.models(false).iter_mut().zip(&MODELS) {
            match model.turn(&cube, NO_LIMIT, true, None) {
                Turn::Possible(_) => {}
                Turn::Impossible(_) => {
                    report.excluded += 1;
                    report.fail(q.line(name, "replay", &results));
                }
                Turn::Unfinished | Turn::Failed(_) => {
                    report.undecided += 1;
                    report.fail(q.line(name, "replay-undecided", &results));
                }
            }
        }
    }
    Ok(report)
}

fn one_list(season: &Season, list: &List, opts: &RowOptions, rng: &mut Rng, report: &mut RowReport) {
    let idx = &season.idx;
    let List { team, wins_out, .. } = *list;
    let q = Question::new(season, list);
    if q.open.is_empty() {
        return;
    }
    let open = &q.open;
    let own: Vec<usize> = (0..open.len()).filter(|&k| idx.home[open[k]] == team || idx.away[open[k]] == team).collect();
    let state_of = |results: &[Outcome]| q.state_of(results);
    let is_counterexample = |results: &[Outcome]| q.is_counterexample(results);
    let line = |model: &str, stage: &str, results: &[Outcome]| q.line(model, stage, results);

    report.lists += 1;
    let mut kept = 0;
    let mut plain: Option<Vec<HighsCegarBackend<'_>>> = None;
    let mut taught: Option<Vec<HighsCegarBackend<'_>>> = None;
    let mut seen: Vec<Vec<Outcome>> = Vec::new();

    for s in 0..opts.samples {
        let mut results: Vec<Outcome> = open.iter().map(|_| draw(rng, 16)).collect();
        for &k in &own {
            if wins_out {
                results[k] = if idx.home[open[k]] == team { Outcome::HomeWin } else { Outcome::AwayWin };
            } else if s % 3 == 0 {
                // Ties in the team's own games are where a "does not win" and a "loses" row differ.
                results[k] = draw(rng, 3);
            }
        }
        report.samples += 1;

        if is_counterexample(&results) {
            report.counterexamples += 1;
            if kept < opts.keep_per_list {
                kept += 1;
                let state = state_of(&results);
                let games: Vec<String> = (0..idx.game_ids.len())
                    .filter(|&g| season.baseline.result[g] == Outcome::Unplayed)
                    .map(|g| format!("{}={}", idx.game_ids[g], letter_of(state.result[g])))
                    .collect();
                report.counterexample_lines.push(format!("CX {} {}", list.label(season), games.join(",")));
            }
            let cube: Vec<u8> = results.iter().map(|&r| mask_of(r)).collect();
            let models = plain.get_or_insert_with(|| q.models(opts.wrong_row));
            for (model, &(_, name)) in models.iter_mut().zip(&MODELS) {
                match model.turn(&cube, NO_LIMIT, true, None) {
                    Turn::Possible(_) => {}
                    Turn::Impossible(_) => {
                        report.excluded += 1;
                        report.fail(line(name, "base", &results));
                    }
                    Turn::Unfinished | Turn::Failed(_) => {
                        report.undecided += 1;
                        report.fail(line(name, "base-undecided", &results));
                    }
                }
            }
            if opts.learned && seen.len() < 400 {
                seen.push(results);
            }
        } else if opts.learned {
            // A way around this completion with two to four games left free, or the completion alone, so that the
            // model learns from exactly this rejected assignment.
            let mut free: Vec<usize> = Vec::new();
            let wanted = if rng.below(3) == 0 { 0 } else { 2 + rng.below(3) as usize };
            for _ in 0..16 {
                let k = rng.below(open.len() as u64) as usize;
                if free.len() < wanted && !free.contains(&k) && !(wins_out && own.contains(&k)) {
                    free.push(k);
                }
            }
            let mut cube: Vec<u8> = results.iter().map(|&r| mask_of(r)).collect();
            for &k in &free {
                cube[k] = MASK_ANY;
            }
            // What the seeding code says about every completion inside that way.
            let mut inside = results.clone();
            let mut any_counterexample = false;
            for code in 0..3usize.pow(free.len() as u32) {
                let mut c = code;
                for &k in &free {
                    inside[k] = [Outcome::HomeWin, Outcome::AwayWin, Outcome::Tie][c % 3];
                    c /= 3;
                }
                if is_counterexample(&inside) {
                    any_counterexample = true;
                    break;
                }
            }
            let models = taught.get_or_insert_with(|| q.models(opts.wrong_row));
            for (model, &(_, name)) in models.iter_mut().zip(&MODELS) {
                match model.turn(&cube, NO_LIMIT, true, None) {
                    Turn::Possible(witness_results) => {
                        let found: Vec<Outcome> = open.iter().map(|&g| witness_results[g]).collect();
                        let in_way = found.iter().zip(&cube).all(|(&r, &m)| (mask_of(r) & m) != 0);
                        if !any_counterexample || !in_way || !is_counterexample(&found) {
                            report.undecided += 1;
                            report.fail(line(name, "way-wrong-completion", &results));
                        }
                    }
                    Turn::Impossible(_) => {
                        if any_counterexample {
                            report.excluded += 1;
                            report.fail(line(name, "way", &inside));
                        }
                    }
                    Turn::Unfinished | Turn::Failed(_) => {
                        report.undecided += 1;
                        report.fail(line(name, "way-undecided", &results));
                    }
                }
            }
        }
    }

    // Every counterexample seen must still be feasible after the corrections learned on the ways. These solves run
    // without presolve, as the last solve of a second proof does.
    if let Some(models) = taught.as_mut() {
        for results in &seen {
            let cube: Vec<u8> = results.iter().map(|&r| mask_of(r)).collect();
            for (model, &(_, name)) in models.iter_mut().zip(&MODELS) {
                match model.turn(&cube, NO_LIMIT, false, None) {
                    Turn::Possible(_) => {}
                    Turn::Impossible(_) => {
                        report.excluded += 1;
                        report.fail(line(name, "after-corrections", results));
                    }
                    Turn::Unfinished | Turn::Failed(_) => {
                        report.undecided += 1;
                        report.fail(line(name, "after-corrections-undecided", results));
                    }
                }
            }
        }
    }
}
