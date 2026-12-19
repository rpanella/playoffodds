//! The model of a question: rows that every completion answering it meets, kept from solve to solve, and the
//! corrections learned from the candidates that the seeding code refuses. It is an exact integer model (`model.rs`),
//! solved by CP-SAT (`cpsat.rs`).

use std::collections::HashMap;
use std::time::Instant;

use standings_core::{
    ClinchTarget, ClubSet, DecisionKind, MAX_TEAMS, Outcome, RulesModule, SeasonIndex, SeasonState,
    StepDecision, StepId, TieKind, verify_completion,
};

use crate::model::{Held, IntModel, MipExpr, SolveLimits, SolveResult, gcd_i64};
use crate::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};

/// Which rows a model has, and how it is corrected.
///
/// What a model has beyond the rows that count clubs by their records: the rows that order a division, the rows
/// that name the leader of another division, the chain of steps for a tie of two clubs (its step on common games
/// included), and the rows that hold the team against the leader of another division for the top seed and for the
/// wild-card race (`post_top_seed_make_dominance`, `post_playoffs_make_dominance`). Those last rows stop at the
/// conference record. Rows went on from there once: a head-to-head sweep as a way out, common games, strength of
/// victory. Wrong ones were found among those of the wild-card race, and measured on weeks they were not written
/// for they did not shorten the lists.
///
/// Which question gets which: every model has the chain for a tie with one club of the team's own division, and a
/// question that has the team reach its target (an elimination list) also the head-to-head rows for a tie of three
/// or more clubs there. The rows against the leader of another division are those of the two elimination questions
/// for the top seed and for the playoffs. The clinch questions for the top seed and for the playoffs, and both
/// questions for the division, have nothing beyond the rows inside the team's division.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelOptions {
    /// Only the rows that count clubs by their records: none of the rows written to make the solver faster. This is
    /// the model of a second proof: a wrong row of the faster model cannot be in it.
    pub lean: bool,
    /// A rejected candidate is corrected by the row that excludes exactly its assignment, and by no general row.
    pub exact_corrections: bool,
}

impl ModelOptions {
    /// The model a list's questions are asked of.
    pub fn of_list() -> Self {
        Self { lean: false, exact_corrections: false }
    }
}

/// Whether the conference's schedule has what every NFL schedule has: a conference game for every club, and a game
/// between any two clubs of a division. The rules skip a tiebreak step for a whole tie when one of the tied clubs
/// has no game of the kind the step counts. The rows written to make the solver faster are not written for that,
/// and where it could happen the model is the lean one. (Two families of them were wrong on such seasons: Codex's
/// review of phase 1 step 3, stored as the two seasons `...-tie-with-a-club-without-a-conference-game`, and the
/// random seasons behind `division-tie-with-a-club-outside-the-head-to-head`.)
fn schedule_is_regular(idx: &SeasonIndex, conf: usize) -> bool {
    let plays = |a: usize, b: usize| (idx.scheduled_opp_mask[a] & (1u64 << b)) != 0;
    idx.conf_teams[conf].iter().all(|c| idx.scheduled_conf_games_count[c] > 0)
        && idx.divs_of_conf[conf].iter().all(|&d| {
            idx.div_teams[d].iter().all(|a| idx.div_teams[d].iter().all(|b| a == b || plays(a, b)))
        })
}

/// How a turn of the solver loop ends.
#[derive(Clone, Debug)]
pub enum Turn {
    /// A completion that the seeding code accepts as a counterexample: a result for every game of the season.
    Possible(Vec<Outcome>),
    /// The model has no solution inside the way. The way returned contains it.
    Impossible(Vec<u8>),
    /// The allowance ran out. The correction rows learned in the turn stay.
    Unfinished,
    /// The solver could not be asked: its helper failed, or refused the model.
    Failed(String),
}

/// What holding a model against a counterexample on record gives (`QuestionModel::admits`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Admits {
    /// The model has a solution with every open game as in the counterexample.
    Yes,
    /// It has none: one of its rows is wrong.
    No,
    /// The solver was needed and did not get to an answer: its allowance ran out, or the run's stop cut it. That
    /// says nothing of the model.
    Unknown,
    /// The solver's solution is none of the model as the engine has it: a game, a domain or a row does not hold.
    Broken,
    /// The solver could not be asked: its helper failed, or refused the model. With the reason.
    Failed(String),
}

/// The effort the solver may use to find a solution with every open game pinned. It needs a small part of it.
const PINNED_EFFORT: f64 = 1.0;

/// What a solve costs beyond the effort CP-SAT counts: the exchange with the helper, and the replay and
/// correction of a candidate (measured at about 3.6 ms a solve, where a unit of CP-SAT's effort is about 2.5 s).
/// It also makes sure that a turn of solves CP-SAT counts as nothing comes to an end.
const SOLVE_CHARGE: f64 = 0.0015;

pub struct QuestionModel<'a> {
    idx: &'a SeasonIndex,
    rules: &'a RulesModule,
    base: SeasonState,
    scratch: SeasonState,
    team: usize,
    target: ClinchTarget,
    want_make: bool,

    open_games: Vec<usize>,
    col_of_game: Vec<Option<usize>>,
    week_games: Vec<usize>,
    week_col: Vec<Option<usize>>,

    model: IntModel,
    /// Per open game `k`: `(wh, wt, wha)` binary columns where `wha == wh + wt` (`p_home = wh + wha = 2*wh + wt`).
    wh_cols: Vec<i32>,
    wt_cols: Vec<i32>,
    wha_cols: Vec<i32>,

    pts_exprs: Vec<MipExpr>,
    div_exprs: Vec<MipExpr>,
    conf_exprs: Vec<MipExpr>,

    rivals: Vec<usize>,
    gt_cols: [Option<i32>; MAX_TEAMS],
    ge0_cols: [Option<i32>; MAX_TEAMS],
    eq0_cols: [Option<i32>; MAX_TEAMS],
    cnt_cols: [Option<i32>; MAX_TEAMS],

    /// Canonicalized `(terms, rhs_ge) -> binary_col` cache for two-sided `b == 1 <=> sum terms >= rhs_ge`.
    reify_cache: HashMap<(Vec<(i32, i64)>, i64), i32>,
    /// Canonicalized `(terms, rhs_ge) -> binary_col` cache for one-sided `b == 1 => sum terms >= rhs_ge`.
    imply_cache: HashMap<(Vec<(i32, i64)>, i64), i32>,
    /// Per-rival division-winner-at-`eq0` binary `dw[i]` for `(ClinchTarget::TopSeed, true)`.
    top_dw_cols: [Option<i32>; MAX_TEAMS],
    /// Per-rival `(dw[i] && conf(i) >= conf(team))` binary for `(ClinchTarget::TopSeed, true)`.
    top_dw_ceq_cols: [Option<i32>; MAX_TEAMS],
    /// Whether a correction at the strength-of-victory step compares the clubs exactly (`exact_sov_diff`): in the
    /// model of an elimination list with the rows written to make the solver faster, where it corrects by general
    /// rows. Before phase 4 those lists had the comparison, and the others never had it.
    exact_sov: bool,
    /// The products of a binary column and an expression that the exact comparison has made, by the column and a
    /// number for the expression: the club whose points it is, or 20,000 and the column of a club's numerator;
    /// with -1, the column that is 1 where the away side wins the game whose column this is.
    products: HashMap<(i32, i32), MipExpr>,
    /// For each club the exact comparison has met (`exact_sov`): the column of its numerator, the part of its
    /// denominator that its settled games give, and for each of its open games the column that is 1 where the club
    /// wins it with what the win adds to the denominator.
    exact_sov_vars: [Option<(i32, i64, Vec<(i32, i64)>)>; MAX_TEAMS],
    /// What every club's two points a game have in common, taken out of the denominators.
    opp_den_gcd: i64,
    /// The rows written to make the solver faster are in the model (it is not a lean one).
    optional_rows: bool,
    exact_corrections: bool,
    /// The effort of every turn so far: CP-SAT's deterministic time and `SOLVE_CHARGE` for each solve.
    effort: f64,
    sol_buf: Vec<i64>,
    pub total_cuts_added: usize,
    /// The model's columns before its first correction. A model built with the same options has the same ones.
    base_cols: usize,
    /// The counterexamples on record the model was held against, each by its number, with the solution the model
    /// had for it.
    held: Vec<(u64, Held)>,
    /// The solves that holding the model against counterexamples took (`admits`).
    pub(crate) pinned_solves: u64,
}

impl<'a> QuestionModel<'a> {
    /// The model of one list's questions. It is a model of the plain reading of a tie the rules cannot break (a
    /// completion is a counterexample when some resolution makes it one) and of no other: its correction rows are
    /// written for that reading, which is why there is no parameter for it.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        idx: &'a SeasonIndex,
        base_state: &SeasonState,
        rules: &'a RulesModule,
        team: usize,
        target: ClinchTarget,
        want_make: bool,
        open_games: Vec<usize>,
        col_of_game: Vec<Option<usize>>,
        week_games: Vec<usize>,
        week_col: Vec<Option<usize>>,
        options: ModelOptions,
    ) -> Option<Self> {
        // A season whose schedule lacks what the faster rows assume gets the lean model, whatever was asked for.
        let optional_rows = !options.lean && rules.id == "nfl@2020" && schedule_is_regular(idx, idx.conf_of[team]);
        let mut model = IntModel::new();
        let num_open = open_games.len();
        let mut wh_cols = Vec::with_capacity(num_open);
        let mut wt_cols = Vec::with_capacity(num_open);
        let mut wha_cols = Vec::with_capacity(num_open);

        for _ in 0..num_open {
            let wh = model.add_binary_var();
            let wt = model.add_binary_var();
            let wha = model.add_binary_var();
            // wh + wt - wha == 0  (automatically enforces wh + wt <= 1 since wha in [0, 1]!)
            let mut link = MipExpr::var(wh, 1);
            link.add_term(wt, 1);
            link.add_term(wha, -1);
            model.add_eq(&link, 0);
            wh_cols.push(wh);
            wt_cols.push(wt);
            wha_cols.push(wha);
        }

        let pts_exprs: Vec<MipExpr> = (0..idx.n)
            .map(|c| build_mip_cat_expr(idx, base_state, &col_of_game, &wh_cols, &wt_cols, c, |_| true))
            .collect();
        let div_exprs: Vec<MipExpr> = (0..idx.n)
            .map(|c| {
                build_mip_cat_expr(idx, base_state, &col_of_game, &wh_cols, &wt_cols, c, |g| {
                    idx.division_game[g]
                })
            })
            .collect();
        let conf_exprs: Vec<MipExpr> = (0..idx.n)
            .map(|c| {
                build_mip_cat_expr(idx, base_state, &col_of_game, &wh_cols, &wt_cols, c, |g| {
                    idx.conference_game[g]
                })
            })
            .collect();

        let conf = idx.conf_of[team];
        let own_div = idx.div_of[team];
        let rivals: Vec<usize> = idx.conf_teams[conf]
            .iter()
            .filter(|&i| i != team && (target != ClinchTarget::Division || idx.div_of[i] == own_div))
            .collect();

        let mut opp_den_gcd = 0i64;
        for club in 0..idx.n {
            opp_den_gcd = gcd_i64(opp_den_gcd, 2 * i64::from(idx.scheduled_games_count[club]));
        }

        let mut backend = Self {
            idx,
            rules,
            base: base_state.clone(),
            scratch: base_state.clone(),
            team,
            target,
            want_make,
            open_games,
            col_of_game,
            week_games,
            week_col,
            model,
            wh_cols,
            wt_cols,
            wha_cols,
            pts_exprs,
            div_exprs,
            conf_exprs,
            rivals,
            gt_cols: [None; MAX_TEAMS],
            ge0_cols: [None; MAX_TEAMS],
            eq0_cols: [None; MAX_TEAMS],
            cnt_cols: [None; MAX_TEAMS],
            reify_cache: HashMap::new(),
            imply_cache: HashMap::new(),
            top_dw_cols: [None; MAX_TEAMS],
            top_dw_ceq_cols: [None; MAX_TEAMS],
            exact_sov: optional_rows && want_make && !options.exact_corrections,
            products: HashMap::new(),
            exact_sov_vars: std::array::from_fn(|_| None),
            opp_den_gcd: opp_den_gcd.max(1),
            optional_rows,
            exact_corrections: options.exact_corrections,
            effort: 0.0,
            sol_buf: Vec::new(),
            total_cuts_added: 0,
            base_cols: 0,
            held: Vec::new(),
            pinned_solves: 0,
        };

        if !backend.open_games.is_empty() {
            backend.build_eager_model();
        }
        backend.base_cols = backend.model.columns();
        Some(backend)
    }

    /// Cached reification `b == 1 <=> expr >= rhs`.
    fn ge_col(&mut self, expr: &MipExpr, rhs: i64) -> i32 {
        let mut terms = expr.terms.clone();
        let mut rhs_adj = rhs - expr.constant;
        if !terms.is_empty() {
            let mut g = 0i64;
            for &(_, c) in &terms {
                g = gcd_i64(g, c.abs());
            }
            if g > 1 {
                for term in &mut terms {
                    term.1 /= g;
                }
                // ceil(rhs_adj / g) for `>=`: `-((-rhs_adj).div_euclid(g))`
                rhs_adj = -((-rhs_adj).div_euclid(g));
            }
        }
        let key = (terms.clone(), rhs_adj);
        if let Some(&col) = self.reify_cache.get(&key) {
            return col;
        }
        let norm_expr = MipExpr {
            constant: 0,
            terms,
        };
        let col = self.model.reify_ge(&norm_expr, rhs_adj);
        self.reify_cache.insert(key, col);
        col
    }

    /// Cached one-sided implication `b == 1 => expr >= rhs` (`b = 0` is unconstrained!).
    /// Use ONLY when `b` appears strictly positively `(b, true)` in clauses (`sum lits >= 1`),
    /// so that the solver's presolve can fix `b = 0` and drop the rows nothing uses.
    fn imply_ge_col(&mut self, expr: &MipExpr, rhs: i64) -> i32 {
        let mut terms = expr.terms.clone();
        let mut rhs_adj = rhs - expr.constant;
        if !terms.is_empty() {
            let mut g = 0i64;
            for &(_, c) in &terms {
                g = gcd_i64(g, c.abs());
            }
            if g > 1 {
                for term in &mut terms {
                    term.1 /= g;
                }
                rhs_adj = -((-rhs_adj).div_euclid(g));
            }
        }
        let key = (terms.clone(), rhs_adj);
        if let Some(&col) = self.imply_cache.get(&key) {
            return col;
        }
        let norm_expr = MipExpr {
            constant: 0,
            terms,
        };
        let b = self.model.imply_ge(&norm_expr, rhs_adj);
        self.imply_cache.insert(key, b);
        b
    }

    fn game_pts_expr(&self, g: usize, club: usize) -> MipExpr {
        if let Some(k) = self.col_of_game[g] {
            let mut p = MipExpr::var(self.wh_cols[k], 2);
            p.add_term(self.wt_cols[k], 1);
            if self.idx.home[g] == club {
                p
            } else {
                let mut away = MipExpr::constant(2);
                away.add_scaled(&p, -1);
                away
            }
        } else {
            let hp = match self.base.result[g] {
                Outcome::HomeWin => 2,
                Outcome::AwayWin => 0,
                Outcome::Tie => 1,
                Outcome::Unplayed => 0,
            };
            MipExpr::constant(if self.idx.home[g] == club { hp } else { 2 - hp })
        }
    }

    fn h2h_expr(&self, club: usize, group: ClubSet) -> (MipExpr, i64) {
        let mut e = MipExpr::constant(0);
        let mut den = 0i64;
        for &g in &self.idx.team_games[club] {
            let opp = self.idx.opponent(g, club);
            if group.contains(opp) {
                e.add_scaled(&self.game_pts_expr(g, club), 1);
                den += 2;
            }
        }
        (e, den)
    }

    fn common_expr(&self, club: usize, common_opps: ClubSet) -> (MipExpr, i64) {
        let mut e = MipExpr::constant(0);
        let mut den = 0i64;
        for &g in &self.idx.team_games[club] {
            let opp = self.idx.opponent(g, club);
            if common_opps.contains(opp) {
                e.add_scaled(&self.game_pts_expr(g, club), 1);
                den += 2;
            }
        }
        (e, den)
    }

    fn can_ever_beat(&self, a: usize, b: usize) -> bool {
        if self.base.h2h_w[a * MAX_TEAMS + b] > 0 {
            return true;
        }
        self.idx.team_games[a]
            .iter()
            .any(|&g| self.base.result[g] == Outcome::Unplayed && self.idx.opponent(g, a) == b)
    }

    fn already_swept_by(&self, a: usize, b: usize) -> bool {
        if self.base.h2h_w[a * MAX_TEAMS + b] == 0
            || self.base.h2h_w[b * MAX_TEAMS + a] > 0
            || self.base.h2h_t[a * MAX_TEAMS + b] > 0
        {
            return false;
        }
        !self.idx.team_games[a]
            .iter()
            .any(|&g| self.base.result[g] == Outcome::Unplayed && self.idx.opponent(g, a) == b)
    }

    /// Returns `Some((opt_team_win_lit, opt_team_not_loss_sweep_lit))` when `self.team` has `0` base wins
    /// over `i` and at most `1` open game against `i`:
    /// - `opt_team_win_lit` is `None` if `0` open games, or `Some(lit)` satisfied iff `self.team` wins the single open game `g0`.
    /// - `opt_team_not_loss_sweep_lit` is `Some(lit)` (satisfied iff `self.team` wins or ties `g0`) when `self.team` losing `g0` causes `i` to sweep `self.team`!
    #[allow(clippy::type_complexity)]
    fn no_win_escape_guard(&self, i: usize) -> Option<(Option<(i32, bool)>, Option<(i32, bool)>)> {
        if self.base.h2h_w[self.team * MAX_TEAMS + i] > 0 {
            return None;
        }
        let mut open_g = None;
        for &g in &self.idx.team_games[self.team] {
            if self.col_of_game[g].is_some() && self.idx.opponent(g, self.team) == i {
                if open_g.is_some() {
                    return None;
                }
                open_g = Some(g);
            }
        }
        let Some(g0) = open_g else {
            return Some((None, None));
        };
        let gk = self.col_of_game[g0].unwrap();
        let is_home = self.idx.home[g0] == self.team;
        let win_lit = if is_home {
            (self.wh_cols[gk], true)
        } else {
            (self.wha_cols[gk], false)
        };
        let sweep_not_loss_lit = if self.base.h2h_t[self.team * MAX_TEAMS + i] == 0 {
            Some(if is_home {
                (self.wha_cols[gk], true)
            } else {
                (self.wh_cols[gk], false)
            })
        } else {
            None
        };
        Some((Some(win_lit), sweep_not_loss_lit))
    }

    fn build_eager_model(&mut self) {
        let g_t = i64::from(self.idx.scheduled_games_count[self.team]);
        if g_t == 0 {
            return;
        }
        let rivals = self.rivals.clone();
        for &i in &rivals {
            let g_i = i64::from(self.idx.scheduled_games_count[i]);
            let delta = MipExpr::cross_diff(&self.pts_exprs[i], g_t, &self.pts_exprs[self.team], g_i);
            let gt = self.ge_col(&delta, 1);
            let ge0 = self.ge_col(&delta, 0);
            let eq0 = self.model.add_binary_var();
            // eq0 == ge0 - gt
            let mut eq_rel = MipExpr::var(eq0, 1);
            eq_rel.add_term(ge0, -1);
            eq_rel.add_term(gt, 1);
            self.model.add_eq(&eq_rel, 0);

            let cnt = self.model.add_binary_var();
            // gt <= cnt <= ge0
            let mut r1 = MipExpr::var(cnt, 1);
            r1.add_term(gt, -1);
            self.model.add_ge(&r1, 0);
            let mut r2 = MipExpr::var(ge0, 1);
            r2.add_term(cnt, -1);
            self.model.add_ge(&r2, 0);

            self.gt_cols[i] = Some(gt);
            self.ge0_cols[i] = Some(ge0);
            self.eq0_cols[i] = Some(eq0);
            self.cnt_cols[i] = Some(cnt);
        }

        let own_div = self.idx.div_of[self.team];
        let own_rivals: Vec<usize> = rivals
            .iter()
            .copied()
            .filter(|&i| self.idx.div_of[i] == own_div)
            .collect();

        if self.optional_rows {
            for &i in &own_rivals {
                let mut guard_neg = vec![(self.eq0_cols[i].unwrap(), false)];
                for &j in &own_rivals {
                    if j != i {
                        guard_neg.push((self.eq0_cols[j].unwrap(), true));
                    }
                }
                let cnt = self.cnt_cols[i].unwrap();
                self.post_eager_two_club_chain(&guard_neg, i, Some(cnt), true);
            }
            if self.want_make && own_rivals.len() <= 4 {
                for mask in 1usize..(1usize << own_rivals.len()) {
                    if mask.count_ones() < 2 {
                        continue;
                    }
                    let mut set_cs = ClubSet::singleton(self.team);
                    let mut guard_neg: Vec<(i32, bool)> = Vec::with_capacity(own_rivals.len());
                    let mut members: Vec<usize> = Vec::new();
                    for (k, &r) in own_rivals.iter().enumerate() {
                        if (mask & (1 << k)) != 0 {
                            set_cs.insert(r);
                            members.push(r);
                            guard_neg.push((self.eq0_cols[r].unwrap(), false));
                        } else {
                            guard_neg.push((self.eq0_cols[r].unwrap(), true));
                        }
                    }
                    let (ht, hdt) = self.h2h_expr(self.team, set_cs);
                    // The head-to-head step is skipped unless every club of the tie has a game against another
                    // of them (`standings-core`, `best_ratio`). A member without one was left out of this test,
                    // and the rows then excluded real division winners (found by the random seasons 103, 566,
                    // 658 and 700; the first is stored as `division-tie-with-a-club-outside-the-head-to-head`).
                    if hdt <= 0 || members.iter().any(|&m| self.h2h_expr(m, set_cs).1 <= 0) {
                        continue;
                    }
                    for &r in &members {
                        let (hr, hdr) = self.h2h_expr(r, set_cs);
                        let diff_r_gt_t = MipExpr::cross_diff(&hr, hdt, &ht, hdr);
                        let r_gt_t = self.ge_col(&diff_r_gt_t, 1);
                        let mut cl_some = guard_neg.clone();
                        cl_some.push((r_gt_t, false));
                        for &w in &members {
                            cl_some.push((self.cnt_cols[w].unwrap(), true));
                        }
                        self.model.add_clause(&cl_some);

                        if members.len() == 2 {
                            let mut g3 = guard_neg.clone();
                            g3.push((r_gt_t, false));
                            for &x in &members {
                                let cnt_x = self.cnt_cols[x].unwrap();
                                self.post_eager_two_club_chain_inner(&g3, x, Some(cnt_x), true, false);
                            }
                        }
                    }
                }
            }
        }

        match (self.target, self.want_make) {
            (ClinchTarget::Division, true) => {
                for &i in &own_rivals {
                    self.model.set_col_bounds(self.cnt_cols[i].unwrap(), 0, 0);
                }
            }
            (ClinchTarget::Division, false) => {
                let lits: Vec<(i32, bool)> = own_rivals
                    .iter()
                    .map(|&i| (self.cnt_cols[i].unwrap(), true))
                    .collect();
                self.model.add_clause(&lits);
            }
            (ClinchTarget::TopSeed, true) => {
                for &i in &rivals {
                    self.model.set_col_bounds(self.gt_cols[i].unwrap(), 0, 0);
                }
                for &i in &own_rivals {
                    self.model.set_col_bounds(self.cnt_cols[i].unwrap(), 0, 0);
                }
                if self.optional_rows {
                    self.post_top_seed_make_dominance(&rivals, own_div);
                }
            }
            (ClinchTarget::TopSeed, false) => {
                let lits: Vec<(i32, bool)> = rivals
                    .iter()
                    .map(|&i| (self.cnt_cols[i].unwrap(), true))
                    .collect();
                self.model.add_clause(&lits);
            }
            (ClinchTarget::Playoffs, true) => {
                let conf = self.idx.conf_of[self.team];
                let divs = self.idx.divs_of_conf[conf].clone();
                let mut w_own_opt: Option<i32> = None;
                let mut wc_sum = MipExpr::constant(0);
                for &i in &rivals {
                    wc_sum.add_term(self.cnt_cols[i].unwrap(), 1);
                }
                for &d in &divs {
                    let in_d: Vec<usize> = rivals
                        .iter()
                        .copied()
                        .filter(|&i| self.idx.div_of[i] == d)
                        .collect();
                    if in_d.is_empty() {
                        continue;
                    }
                    let wd = self.model.add_binary_var();
                    let mut cov = vec![(wd, false)];
                    for &i in &in_d {
                        let ci = self.cnt_cols[i].unwrap();
                        self.model.add_clause(&[(ci, false), (wd, true)]);
                        cov.push((ci, true));
                    }
                    self.model.add_clause(&cov);
                    if d == own_div {
                        w_own_opt = Some(wd);
                    }
                    wc_sum.add_term(wd, -1);
                }
                if let Some(w_own) = w_own_opt {
                    self.model.add_indicator_le(
                        w_own,
                        false,
                        &wc_sum,
                        (self.rules.wild_cards as i64) - 1,
                    );
                }
                if self.optional_rows {
                    self.post_playoffs_make_dominance(&rivals, own_div, w_own_opt);
                }
            }
            (ClinchTarget::Playoffs, false) => {
                let conf = self.idx.conf_of[self.team];
                let divs = self.idx.divs_of_conf[conf].clone();
                let mut wc_sum = MipExpr::constant(0);
                for &i in &rivals {
                    wc_sum.add_term(self.cnt_cols[i].unwrap(), 1);
                }

                for &d in &divs {
                    let in_d: Vec<usize> = rivals
                        .iter()
                        .copied()
                        .filter(|&i| self.idx.div_of[i] == d)
                        .collect();
                    if in_d.is_empty() {
                        continue;
                    }
                    let wd = self.model.add_binary_var();
                    let mut cov = vec![(wd, false)];
                    for &i in &in_d {
                        let ci = self.cnt_cols[i].unwrap();
                        self.model.add_clause(&[(ci, false), (wd, true)]);
                        cov.push((ci, true));
                    }
                    self.model.add_clause(&cov);
                    if d == own_div {
                        self.model.set_col_bounds(wd, 1, 1);
                    }
                    wc_sum.add_term(wd, -1);
                }
                self.model.add_ge(&wc_sum, self.rules.wild_cards as i64);
            }
        }
    }

    fn post_top_seed_make_dominance(&mut self, rivals: &[usize], own_div: usize) {
        let conf = self.idx.conf_of[self.team];
        let t_conf_den = 2 * i64::from(self.idx.scheduled_conf_games_count[self.team]);
        let divs = self.idx.divs_of_conf[conf].clone();

        // Build per-other-division `has_eq` and `dw[i]` indicators.
        let mut div_info: Vec<(Vec<usize>, i32, Vec<i32>)> = Vec::new();
        for &d in &divs {
            if d == own_div {
                continue;
            }
            let in_d: Vec<usize> = rivals
                .iter()
                .copied()
                .filter(|&i| self.idx.div_of[i] == d)
                .collect();
            if in_d.is_empty() {
                continue;
            }
            let has_eq = self.model.add_binary_var();
            let mut cov = vec![(has_eq, false)];
            for &i in &in_d {
                let ge = self.ge0_cols[i].unwrap();
                self.model.add_clause(&[(ge, false), (has_eq, true)]);
                cov.push((ge, true));
            }
            self.model.add_clause(&cov);

            let dw_cols: Vec<i32> = in_d.iter().map(|_| self.model.add_binary_var()).collect();
            let ge_cols_d: Vec<i32> = in_d.iter().map(|&i| self.ge0_cols[i].unwrap()).collect();
            let mut sum_dw = MipExpr::constant(0);
            for (k, &ge) in ge_cols_d.iter().enumerate() {
                let dw = dw_cols[k];
                self.top_dw_cols[in_d[k]] = Some(dw);
                self.model.add_clause(&[(dw, false), (ge, true)]);
                sum_dw.add_term(dw, 1);
            }
            self.model.add_le(&sum_dw, 1);
            for &ge in &ge_cols_d {
                let mut cl = vec![(ge, false)];
                for &dw in &dw_cols {
                    cl.push((dw, true));
                }
                self.model.add_clause(&cl);
            }
            self.post_intra_div_leader_ordering(&in_d, &ge_cols_d, &dw_cols, &[]);

            div_info.push((in_d, has_eq, dw_cols));
        }

        // `dw[j] && conf(j) >= conf(team)` for each club of another division: the correction rows read it.
        for (in_d, _, dw_cols) in &div_info {
            for (k, &j) in in_d.iter().enumerate() {
                let dw = dw_cols[k];
                let j_conf_den = 2 * i64::from(self.idx.scheduled_conf_games_count[j]);
                self.top_dw_ceq_cols[j] = Some(if t_conf_den > 0 && j_conf_den > 0 {
                    let j_ge_t_expr = MipExpr::cross_diff(
                        &self.conf_exprs[j],
                        t_conf_den,
                        &self.conf_exprs[self.team],
                        j_conf_den,
                    );
                    let j_ge_t = self.ge_col(&j_ge_t_expr, 0);
                    let both = self.model.add_binary_var();
                    self.model.add_clause(&[(both, false), (dw, true)]);
                    self.model.add_clause(&[(both, false), (j_ge_t, true)]);
                    self.model
                        .add_clause(&[(dw, false), (j_ge_t, false), (both, true)]);
                    both
                } else {
                    dw
                });
            }
        }

        let mut div_all_swept_or_absent: Vec<(i32, i32)> = Vec::new();
        for idx_div in 0..div_info.len() {
            let (in_d, has_eq_d, dw_cols) = div_info[idx_div].clone();
            let other_div_eqs: Vec<(i32, bool)> = div_info
                .iter()
                .enumerate()
                .filter(|&(m, _)| m != idx_div)
                .map(|(_, &(_, he, _))| (he, true))
                .collect();
            let swept_or_absent = self.model.add_binary_var();
            self.model
                .add_clause(&[(has_eq_d, true), (swept_or_absent, true)]);

            for (k, &i) in in_d.iter().enumerate() {
                let dw = dw_cols[k];
                let swept_t = self.already_swept_by(i, self.team);
                let no_win_guard = self.no_win_escape_guard(i);
                let swept_on_loss = no_win_guard.and_then(|(_, sl)| sl);
                if swept_t {
                    self.model
                        .add_clause(&[(dw, false), (swept_or_absent, true)]);
                } else if let Some(not_loss_lit) = swept_on_loss {
                    self.model.add_clause(&[
                        (dw, false),
                        not_loss_lit,
                        (swept_or_absent, true),
                    ]);
                }

                // 2-club Seeding tiebreak chain when no other division has `has_eq`.
                let mut two_guard = vec![(dw, false)];
                two_guard.extend_from_slice(&other_div_eqs);
                self.post_eager_two_club_chain(&two_guard, i, None, false);

                let i_conf_den = 2 * i64::from(self.idx.scheduled_conf_games_count[i]);
                if t_conf_den > 0
                    && i_conf_den > 0
                    && let Some((opt_win_esc, _)) = no_win_guard
                {
                    let cdiff = MipExpr::cross_diff(
                        &self.conf_exprs[self.team],
                        i_conf_den,
                        &self.conf_exprs[i],
                        t_conf_den,
                    );
                    let c_ge0 = self.ge_col(&cdiff, 0);
                    let mut cl_cge = vec![(dw, false), (c_ge0, true)];
                    if let Some(esc) = opt_win_esc {
                        cl_cge.push(esc);
                    }
                    self.model.add_clause(&cl_cge);
                }
            }
            div_all_swept_or_absent.push((has_eq_d, swept_or_absent));
        }

        for &(has_eq_d, _) in &div_all_swept_or_absent {
            let mut cl = vec![(has_eq_d, false)];
            for &(_, sa) in &div_all_swept_or_absent {
                cl.push((sa, false));
            }
            self.model.add_clause(&cl);
        }
    }

    fn post_playoffs_make_dominance(
        &mut self,
        rivals: &[usize],
        own_div: usize,
        w_own_opt: Option<i32>,
    ) {
        let conf = self.idx.conf_of[self.team];
        let t_conf_den = 2 * i64::from(self.idx.scheduled_conf_games_count[self.team]);
        let divs = self.idx.divs_of_conf[conf].clone();
        if t_conf_den <= 0 {
            return;
        }

        // 1. Division-wide conference-record escape / win_eq (unconditional even when w_own == 0 or 1,
        //    Wait: `cnt[r]` means `r` finishes ahead of `team` in wild-card / overall seeding; in the model this
        //    one was ported from (the deleted `cegar.rs`)
        //    `cnt` is simply an indicator bounded by `gt <= cnt <= ge0` whose sum `wc_sum` is ONLY enforced
        //    when `w_own == 1`!).
        for &d in &divs {
            if d == own_div {
                continue;
            }
            let in_d: Vec<usize> = rivals
                .iter()
                .copied()
                .filter(|&i| self.idx.div_of[i] == d)
                .collect();
            if in_d.is_empty() {
                continue;
            }
            let mut escapes = Vec::with_capacity(in_d.len());
            let mut win_eqs = Vec::with_capacity(in_d.len());
            for &r in &in_d {
                let eq_r = self.eq0_cols[r].unwrap();
                let cnt_r = self.cnt_cols[r].unwrap();
                let win_eq = self.model.add_binary_var();
                self.model.add_clause(&[(win_eq, false), (eq_r, true)]);
                self.model.add_clause(&[(win_eq, false), (cnt_r, true)]);
                self.model
                    .add_clause(&[(eq_r, false), (cnt_r, false), (win_eq, true)]);
                win_eqs.push((win_eq, true));

                let esc = if self.can_ever_beat(self.team, r) {
                    eq_r
                } else {
                    let r_conf_den = 2 * i64::from(self.idx.scheduled_conf_games_count[r]);
                    if r_conf_den == 0 {
                        eq_r
                    } else {
                        let cdiff = MipExpr::cross_diff(
                            &self.conf_exprs[self.team],
                            r_conf_den,
                            &self.conf_exprs[r],
                            t_conf_den,
                        );
                        let t_ge_r = self.ge_col(&cdiff, 0);
                        let e_col = self.model.add_binary_var();
                        self.model.add_clause(&[(e_col, false), (eq_r, true)]);
                        self.model.add_clause(&[(e_col, false), (t_ge_r, true)]);
                        self.model
                            .add_clause(&[(eq_r, false), (t_ge_r, false), (e_col, true)]);
                        e_col
                    }
                };
                escapes.push((esc, true));
            }
            for &c0 in &in_d {
                let mut cl = vec![(self.eq0_cols[c0].unwrap(), false)];
                cl.extend_from_slice(&escapes);
                cl.extend_from_slice(&win_eqs);
                self.model.add_clause(&cl);
            }
        }

        // 2. The wild-card race: the leader of each other division among the clubs level with the team (`rep_i`),
        // up to the conference record.
        let Some(w_own) = w_own_opt else {
            return;
        };

        // When `w_own == 1` (`team` is a Wild Card, Seed #5+), any other division `d != own_div` with
        // at least one club `r` at `ge0[r] == 1` has its division winner in Seeds #1-#4 ahead of `team`
        // (`cnt[dw] = 1, wd[d] = 1`, net `0` wild cards), so `uncounted_eq` only marks non-division-winners!
        for &d in &divs {
            if d == own_div {
                continue;
            }
            let in_d: Vec<usize> = rivals
                .iter()
                .copied()
                .filter(|&i| self.idx.div_of[i] == d)
                .collect();
            for &r in &in_d {
                let mut cl = vec![(w_own, false), (self.ge0_cols[r].unwrap(), false)];
                for &j in &in_d {
                    cl.push((self.cnt_cols[j].unwrap(), true));
                }
                self.model.add_clause(&cl);
            }
        }

        let g_t = i64::from(self.idx.scheduled_games_count[self.team]);
        let t_open_cnt = self.idx.team_games[self.team]
            .iter()
            .filter(|&&g| self.col_of_game[g].is_some())
            .count() as i64;
        let t_lo = self.base.pct_num(self.team);
        let t_hi = t_lo + 2 * t_open_cnt;
        // The records the team can end on, where it has at most one game left open: a loss, a tie or a win of that
        // game. With more games open it is the range between the two ends that is looked at.
        let t_ends_on: Vec<i64> = if t_open_cnt <= 1 { (t_lo..=t_hi).collect() } else { Vec::new() };

        // Per other division `d`: `uncounted_eq[i] <=> (eq0[i] && !cnt[i])`, `has_uncounted_eq[d]`, and
        // `rep[i]` (unique `DivisionPruning` leader among `uncounted_eq` in `d`) — restricted to `level_capable`
        // rivals!
        let mut div_ueq: Vec<(Vec<usize>, Vec<i32>, Vec<i32>)> = Vec::new();
        for &d in &divs {
            if d == own_div {
                continue;
            }
            let in_d: Vec<usize> = rivals
                .iter()
                .copied()
                .filter(|&i| {
                    if self.idx.div_of[i] != d {
                        return false;
                    }
                    let gi = i64::from(self.idx.scheduled_games_count[i]);
                    let open_cnt = self.idx.team_games[i]
                        .iter()
                        .filter(|&&g| self.col_of_game[g].is_some())
                        .count() as i64;
                    let lo = self.base.pct_num(i);
                    let hi = lo + 2 * open_cnt;
                    if t_ends_on.is_empty() {
                        hi * g_t >= t_lo * gi && lo * g_t <= t_hi * gi
                    } else {
                        t_ends_on.iter().any(|&t_pts| {
                            (t_pts * gi) % g_t == 0 && {
                                let level = (t_pts * gi) / g_t;
                                lo <= level && hi >= level
                            }
                        })
                    }
                })
                .collect();
            if in_d.is_empty() {
                continue;
            }
            let hueq = self.model.add_binary_var();
            let mut ueq_cols = Vec::with_capacity(in_d.len());
            let mut rep_cols = Vec::with_capacity(in_d.len());
            let mut cov = vec![(hueq, false)];
            let mut rep_cov = vec![(w_own, false), (hueq, false)];
            let mut rep_sum = MipExpr::constant(0);
            for &i in &in_d {
                let eq_i = self.eq0_cols[i].unwrap();
                let cnt_i = self.cnt_cols[i].unwrap();
                let ueq = self.model.add_binary_var();
                self.model.add_clause(&[(ueq, false), (eq_i, true)]);
                self.model.add_clause(&[(ueq, false), (cnt_i, false)]);
                self.model
                    .add_clause(&[(eq_i, false), (cnt_i, true), (ueq, true)]);
                self.model.add_clause(&[(ueq, false), (hueq, true)]);
                cov.push((ueq, true));
                ueq_cols.push(ueq);

                let rep = self.model.add_binary_var();
                self.model.add_clause(&[(rep, false), (ueq, true)]);
                rep_cov.push((rep, true));
                rep_sum.add_term(rep, 1);
                rep_cols.push(rep);

            }
            self.model.add_clause(&cov);
            self.model.add_clause(&rep_cov);
            self.model.add_le(&rep_sum, 1);
            div_ueq.push((in_d, ueq_cols, rep_cols));
        }

        for (in_d, ueq_cols, rep_cols) in div_ueq {
            self.post_intra_div_leader_ordering(&in_d, &ueq_cols, &rep_cols, &[(w_own, false)]);

            for (k, &i) in in_d.iter().enumerate() {
                let rep = rep_cols[k];
                let i_conf_den = 2 * i64::from(self.idx.scheduled_conf_games_count[i]);
                if i_conf_den <= 0 {
                    continue;
                }
                let cdiff = MipExpr::cross_diff(
                    &self.conf_exprs[self.team],
                    i_conf_den,
                    &self.conf_exprs[i],
                    t_conf_den,
                );
                let Some((opt_win_esc, _)) = self.no_win_escape_guard(i) else {
                    continue;
                };
                let t_conf_ge = self.ge_col(&cdiff, 0);
                let mut cl_cge = vec![(w_own, false), (rep, false), (t_conf_ge, true)];
                if let Some(esc) = opt_win_esc {
                    cl_cge.push(esc);
                }
                self.model.add_clause(&cl_cge);
            }
        }
    }

    fn post_intra_div_leader_ordering(
        &mut self,
        in_d: &[usize],
        member_cols: &[i32],
        leader_cols: &[i32],
        extra_guard: &[(i32, bool)],
    ) {
        if in_d.len() > 4 {
            return;
        }
        for mask in 1usize..(1usize << in_d.len()) {
            if mask.count_ones() < 2 {
                continue;
            }
            let mut set_cs = ClubSet::EMPTY;
            let mut base_guard = extra_guard.to_vec();
            for (m_idx, &mc) in in_d.iter().enumerate() {
                if (mask & (1 << m_idx)) != 0 {
                    set_cs.insert(mc);
                    base_guard.push((member_cols[m_idx], false));
                } else {
                    base_guard.push((member_cols[m_idx], true));
                }
            }
            let h2h_all: Vec<(usize, MipExpr, i64)> = set_cs
                .iter()
                .map(|c| {
                    let (e, d) = self.h2h_expr(c, set_cs);
                    (c, e, d)
                })
                .collect();
            if h2h_all.iter().any(|&(_, _, d)| d <= 0) {
                continue;
            }

            for (kw, &w_club) in in_d.iter().enumerate() {
                if (mask & (1 << kw)) == 0 {
                    continue;
                }
                let rep_w = leader_cols[kw];
                let (_, ref hw, hdw) = *h2h_all.iter().find(|&&(c, _, _)| c == w_club).unwrap();
                let hw = hw.clone();

                if mask.count_ones() == 2 {
                    let &(j_club, ref hj, hdj) =
                        h2h_all.iter().find(|&&(c, _, _)| c != w_club).unwrap();
                    let mut step_guard = base_guard.clone();
                    step_guard.push((rep_w, false));

                    let hdiff = MipExpr::cross_diff(&hw, hdj, hj, hdw);
                    let h_ge = self.ge_col(&hdiff, 0);
                    let h_gt = self.ge_col(&hdiff, 1);
                    let mut c1 = step_guard.clone();
                    c1.push((h_ge, true));
                    self.model.add_clause(&c1);
                    step_guard.push((h_gt, true));

                    let ddw = 2 * i64::from(self.idx.scheduled_div_games_count[w_club]);
                    let ddj = 2 * i64::from(self.idx.scheduled_div_games_count[j_club]);
                    if ddw > 0 && ddj > 0 {
                        let ddiff = MipExpr::cross_diff(
                            &self.div_exprs[w_club],
                            ddj,
                            &self.div_exprs[j_club],
                            ddw,
                        );
                        let d_ge = self.ge_col(&ddiff, 0);
                        let d_gt = self.ge_col(&ddiff, 1);
                        let mut c2 = step_guard.clone();
                        c2.push((d_ge, true));
                        self.model.add_clause(&c2);
                        step_guard.push((d_gt, true));

                        let cm_set = ClubSet(
                            self.idx.scheduled_opp_mask[w_club]
                                & self.idx.scheduled_opp_mask[j_club],
                        );
                        let (cmw, cmdw) = self.common_expr(w_club, cm_set);
                        let (cmj, cmdj) = self.common_expr(j_club, cm_set);
                        if cmdw > 0 && cmdj > 0 {
                            let cmdiff = MipExpr::cross_diff(&cmw, cmdj, &cmj, cmdw);
                            let cm_ge = self.ge_col(&cmdiff, 0);
                            let cm_gt = self.ge_col(&cmdiff, 1);
                            let mut c3 = step_guard.clone();
                            c3.push((cm_ge, true));
                            self.model.add_clause(&c3);
                            step_guard.push((cm_gt, true));

                            let cdw = 2 * i64::from(self.idx.scheduled_conf_games_count[w_club]);
                            let cdj = 2 * i64::from(self.idx.scheduled_conf_games_count[j_club]);
                            if cdw > 0 && cdj > 0 {
                                let kdiff = MipExpr::cross_diff(
                                    &self.conf_exprs[w_club],
                                    cdj,
                                    &self.conf_exprs[j_club],
                                    cdw,
                                );
                                let k_ge = self.ge_col(&kdiff, 0);
                                let mut c4 = step_guard;
                                c4.push((k_ge, true));
                                self.model.add_clause(&c4);
                            }
                        }
                    }
                } else {
                    let mut any_h_gt = Vec::new();
                    for &(j_club, ref hj, hdj) in &h2h_all {
                        if j_club == w_club {
                            continue;
                        }
                        let hdiff = MipExpr::cross_diff(&hw, hdj, hj, hdw);
                        let h_ge = self.ge_col(&hdiff, 0);
                        let h_gt = self.ge_col(&hdiff, 1);
                        let mut c1 = base_guard.clone();
                        c1.push((rep_w, false));
                        c1.push((h_ge, true));
                        self.model.add_clause(&c1);
                        any_h_gt.push((h_gt, true));
                    }
                    let ddw = 2 * i64::from(self.idx.scheduled_div_games_count[w_club]);
                    if ddw > 0 {
                        for &(j_club, _, _) in &h2h_all {
                            if j_club == w_club {
                                continue;
                            }
                            let ddj = 2 * i64::from(self.idx.scheduled_div_games_count[j_club]);
                            if ddj > 0 {
                                let ddiff = MipExpr::cross_diff(
                                    &self.div_exprs[w_club],
                                    ddj,
                                    &self.div_exprs[j_club],
                                    ddw,
                                );
                                let d_ge = self.ge_col(&ddiff, 0);
                                let mut c2 = base_guard.clone();
                                c2.push((rep_w, false));
                                c2.extend_from_slice(&any_h_gt);
                                c2.push((d_ge, true));
                                self.model.add_clause(&c2);
                            }
                        }
                    }
                    for &(j_club, ref hj, hdj) in &h2h_all {
                        if j_club == w_club {
                            continue;
                        }
                        let mut pair2 = ClubSet::EMPTY;
                        pair2.insert(w_club);
                        pair2.insert(j_club);
                        let (r2w, d2w) = self.h2h_expr(w_club, pair2);
                        let (r2j, d2j) = self.h2h_expr(j_club, pair2);
                        if d2w <= 0 || d2j <= 0 {
                            continue;
                        }
                        let hdiff_wj = MipExpr::cross_diff(&hw, hdj, hj, hdw);
                        let w_gt_j = self.ge_col(&hdiff_wj, 1);
                        let mut rest_cl = base_guard.clone();
                        rest_cl.push((rep_w, false));
                        rest_cl.push((w_gt_j, true));
                        for &(k_club, ref hk, hdk) in &h2h_all {
                            if k_club != w_club && k_club != j_club {
                                let hdiff_wk = MipExpr::cross_diff(&hw, hdk, hk, hdw);
                                let w_gt_k = self.ge_col(&hdiff_wk, 1);
                                rest_cl.push((w_gt_k, false));
                            }
                        }
                        let diff2 = MipExpr::cross_diff(&r2w, d2j, &r2j, d2w);
                        let h2_ge = self.ge_col(&diff2, 0);
                        let h2_gt = self.ge_col(&diff2, 1);
                        let mut rest_h2 = rest_cl.clone();
                        rest_h2.push((h2_ge, true));
                        self.model.add_clause(&rest_h2);

                        let ddj = 2 * i64::from(self.idx.scheduled_div_games_count[j_club]);
                        if ddw > 0 && ddj > 0 {
                            let ddiff = MipExpr::cross_diff(
                                &self.div_exprs[w_club],
                                ddj,
                                &self.div_exprs[j_club],
                                ddw,
                            );
                            let d2_ge = self.ge_col(&ddiff, 0);
                            rest_cl.push((h2_gt, true));
                            rest_cl.push((d2_ge, true));
                            self.model.add_clause(&rest_cl);
                        }
                    }
                }
            }
        }
    }

    fn post_eager_two_club_chain(
        &mut self,
        guard_neg: &[(i32, bool)],
        i: usize,
        cnt_opt: Option<i32>,
        is_division: bool,
    ) {
        self.post_eager_two_club_chain_inner(guard_neg, i, cnt_opt, is_division, true);
    }

    fn post_eager_two_club_chain_inner(
        &mut self,
        guard_neg: &[(i32, bool)],
        i: usize,
        cnt_opt: Option<i32>,
        is_division: bool,
        emit_team_wins: bool,
    ) {
        let mut pair = ClubSet::EMPTY;
        pair.insert(self.team);
        pair.insert(i);

        let mut steps_exprs: Vec<(MipExpr, i64, MipExpr, i64)> = Vec::with_capacity(4);
        let (h_t, hd_t) = self.h2h_expr(self.team, pair);
        let (h_i, hd_i) = self.h2h_expr(i, pair);
        if hd_t > 0 && hd_i > 0 {
            steps_exprs.push((h_t, hd_t, h_i, hd_i));
        }

        if is_division {
            let dd_t = 2 * i64::from(self.idx.scheduled_div_games_count[self.team]);
            let dd_i = 2 * i64::from(self.idx.scheduled_div_games_count[i]);
            if dd_t > 0 && dd_i > 0 {
                steps_exprs.push((
                    self.div_exprs[self.team].clone(),
                    dd_t,
                    self.div_exprs[i].clone(),
                    dd_i,
                ));
            }
            let common =
                ClubSet(self.idx.scheduled_opp_mask[self.team] & self.idx.scheduled_opp_mask[i]);
            let (cm_t, cmd_t) = self.common_expr(self.team, common);
            let (cm_i, cmd_i) = self.common_expr(i, common);
            if cmd_t > 0 && cmd_i > 0 {
                steps_exprs.push((cm_t, cmd_t, cm_i, cmd_i));
            }
            let cd_t = 2 * i64::from(self.idx.scheduled_conf_games_count[self.team]);
            let cd_i = 2 * i64::from(self.idx.scheduled_conf_games_count[i]);
            if cd_t > 0 && cd_i > 0 {
                steps_exprs.push((
                    self.conf_exprs[self.team].clone(),
                    cd_t,
                    self.conf_exprs[i].clone(),
                    cd_i,
                ));
            }
        } else {
            let cd_t = 2 * i64::from(self.idx.scheduled_conf_games_count[self.team]);
            let cd_i = 2 * i64::from(self.idx.scheduled_conf_games_count[i]);
            if cd_t > 0 && cd_i > 0 {
                steps_exprs.push((
                    self.conf_exprs[self.team].clone(),
                    cd_t,
                    self.conf_exprs[i].clone(),
                    cd_i,
                ));
            }
            let common =
                ClubSet(self.idx.scheduled_opp_mask[self.team] & self.idx.scheduled_opp_mask[i]);
            let (cm_t, cmd_t) = self.common_expr(self.team, common);
            let (cm_i, cmd_i) = self.common_expr(i, common);
            if cmd_t >= 8 && cmd_i >= 8 {
                steps_exprs.push((cm_t, cmd_t, cm_i, cmd_i));
            }
        }

        let mut prior_eq_neg = guard_neg.to_vec();
        for (e_t, d_t, e_i, d_i) in steps_exprs {
            let diff = MipExpr::cross_diff(&e_i, d_t, &e_t, d_i);
            let i_gt_t = self.ge_col(&diff, 1);
            let i_ge_t = self.ge_col(&diff, 0);

            let mut cl_i_wins = prior_eq_neg.clone();
            cl_i_wins.push((i_gt_t, false));
            if let Some(cnt) = cnt_opt {
                cl_i_wins.push((cnt, true));
            }
            self.model.add_clause(&cl_i_wins);

            if emit_team_wins
                && let Some(cnt) = cnt_opt
            {
                let mut cl_t_wins = prior_eq_neg.clone();
                cl_t_wins.push((i_ge_t, true));
                cl_t_wins.push((cnt, false));
                self.model.add_clause(&cl_t_wins);
            }

            prior_eq_neg.push((i_gt_t, true));
            prior_eq_neg.push((i_ge_t, false));
        }
    }

    fn apply_cube_bounds(&mut self, cube: &[u8]) {
        for (v, &mask) in cube.iter().enumerate() {
            let Some(k) = self.week_col[v] else {
                continue;
            };
            let m = mask & MASK_ANY;
            let wh_lb = i64::from(m == MASK_HOME);
            let wh_ub = i64::from((m & MASK_HOME) != 0);
            let wt_lb = i64::from(m == MASK_TIE);
            let wt_ub = i64::from((m & MASK_TIE) != 0);
            let wha_lb = i64::from((m & MASK_AWAY) == 0);
            let wha_ub = i64::from((m & (MASK_HOME | MASK_TIE)) != 0);
            self.model.set_temp_col_bounds(self.wh_cols[k], wh_lb, wh_ub);
            self.model.set_temp_col_bounds(self.wt_cols[k], wt_lb, wt_ub);
            self.model
                .set_temp_col_bounds(self.wha_cols[k], wha_lb, wha_ub);
        }
    }

    fn reset_cube_bounds(&mut self) {
        for &opt_k in &self.week_col {
            if let Some(k) = opt_k {
                self.model.set_temp_col_bounds(self.wh_cols[k], 0, 1);
                self.model.set_temp_col_bounds(self.wt_cols[k], 0, 1);
                self.model.set_temp_col_bounds(self.wha_cols[k], 0, 1);
            }
        }
    }

    /// For the row test's own negative test only: a row that is wrong on purpose (open game `k` ends in a home win).
    #[doc(hidden)]
    pub fn add_wrong_row_for_test(&mut self, k: usize) {
        self.model.add_clause(&[(self.wh_cols[k], true)]);
    }

    /// The effort of every turn so far.
    pub fn effort(&self) -> f64 {
        self.effort
    }

    /// One turn of the solver loop on `way`: solve, replay the candidate through the seeding code, correct the model
    /// where the candidate fails, and solve again, until a candidate holds, the model has no solution inside the
    /// way, or `allowance` is used up. The allowance is in CP-SAT's deterministic time, summed over every solve of
    /// the turn. With `presolve` off, an "impossible" is found without CP-SAT's presolve. A turn that is still
    /// running at `cut_at` is cut there and is unfinished, like one whose allowance ran out: the clock ends a turn,
    /// and never decides an answer.
    pub fn turn(&mut self, way: &[u8], allowance: f64, presolve: bool, cut_at: Option<Instant>) -> Turn {
        for (v, &m) in way.iter().enumerate() {
            // A game with no result allowed, or a game already played with another result than the way allows.
            let played = match self.base.result[self.week_games[v]] {
                Outcome::HomeWin => MASK_HOME,
                Outcome::AwayWin => MASK_AWAY,
                Outcome::Tie => MASK_TIE,
                Outcome::Unplayed => MASK_ANY,
            };
            if (m & MASK_ANY & played) == 0 {
                let mut only = vec![MASK_ANY; way.len()];
                only[v] = m & MASK_ANY;
                return Turn::Impossible(only);
            }
        }

        self.apply_cube_bounds(way);
        let start = self.effort;
        let mut vals = vec![0i32; self.open_games.len()];
        let mut trace: Vec<StepDecision> = Vec::new();
        let turn = loop {
            // Between two solves of a turn the worker can go to another task: a turn with many rejected candidates
            // is many solves.
            crate::turns::breathe();
            let left = allowance - (self.effort - start);
            let seconds = cut_at.map(|at| at.saturating_duration_since(Instant::now()).as_secs_f64());
            if left <= 0.0 || seconds.is_some_and(|s| s <= 0.0) {
                break Turn::Unfinished;
            }
            // Without presolve, a game the model has no row about is given a result first: any one will do.
            let pinned = if presolve { Vec::new() } else { self.pin_free_games() };
            let before = self.model.effort_used;
            let result =
                self.model.solve(SolveLimits { effort: Some(left), seconds }, presolve, &mut self.sol_buf);
            let spent = self.model.effort_used - before + SOLVE_CHARGE;
            self.effort += spent;
            // The effort of a solve is work of the list as a task, and is counted before the next solve can wait
            // for a worker.
            crate::turns::worked(spent);
            for (col, asked) in pinned {
                self.model.set_temp_col_bounds(col, asked.0, asked.1);
            }
            if let Some(why) = self.model.take_failure() {
                break Turn::Failed(why);
            }
            match result {
                SolveResult::Unknown => break Turn::Unfinished,
                SolveResult::Infeasible => {
                    // The proof does not use a game the model has no row about, whatever the way says of it.
                    let mut proven = way.to_vec();
                    for (v, &col) in self.week_col.iter().enumerate() {
                        if col.is_none_or(|k| self.game_is_free(k)) {
                            proven[v] = MASK_ANY;
                        }
                    }
                    break Turn::Impossible(proven);
                }
                SolveResult::Feasible => {
                    self.scratch.copy_from(&self.base);
                    for (k, &g) in self.open_games.iter().enumerate() {
                        let home_points = 2 * self.sol_buf[self.wh_cols[k] as usize] + self.sol_buf[self.wt_cols[k] as usize];
                        vals[k] = home_points.clamp(0, 2) as i32;
                        self.scratch.apply(self.idx, g, Outcome::from_home_points(vals[k] as u8), None);
                    }
                    trace.clear();
                    let holds = verify_completion(
                        self.idx,
                        &self.scratch,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        false,
                        Some(&mut trace),
                    );
                    if holds {
                        break Turn::Possible(self.scratch.result.clone());
                    }
                    // Progress: this assignment of the open games is not a counterexample and cannot come back.
                    let rejected = self.assignment_lits(&vals);
                    self.model.add_clause(&rejected);
                    if !self.exact_corrections {
                        self.learn_rejection_cut(&vals, &trace);
                    }
                    self.total_cuts_added += 1;
                }
            }
        };
        self.reset_cube_bounds();
        turn
    }

    /// Which of the two sets of first rows the model has: the lean one (0), or the one with the rows written to make
    /// the solver faster (1). Two models of a list with the same set have the same first columns.
    pub(crate) fn family(&self) -> usize {
        usize::from(self.optional_rows)
    }

    /// The values the model's first columns have in the solution it holds for counterexample `id`.
    pub(crate) fn base_of(&self, id: u64) -> Option<&[i64]> {
        self.held.iter().find(|(held_id, _)| *held_id == id).map(|(_, held)| &held.values()[..self.base_cols])
    }

    /// Drops the solutions held for counterexamples that are not on record any more.
    pub(crate) fn forget_held(&mut self, on_record: impl Fn(u64) -> bool) {
        self.held.retain(|(id, _)| on_record(*id));
    }

    /// The values of the three columns of an open game that ended as `outcome`.
    fn game_values(outcome: Outcome) -> [i64; 3] {
        match outcome {
            Outcome::HomeWin => [1, 0, 1],
            Outcome::Tie => [0, 1, 1],
            _ => [0, 0, 0],
        }
    }

    /// Whether `values` has every open game as in `results`.
    fn games_as_in(&self, values: &[i64], results: &[Outcome]) -> bool {
        self.open_games.iter().enumerate().all(|(k, &g)| {
            let cols = [self.wh_cols[k], self.wt_cols[k], self.wha_cols[k]];
            cols.into_iter().zip(Self::game_values(results[g])).all(|(col, value)| values.get(col as usize) == Some(&value))
        })
    }

    /// Whether the model has a solution with every open game as in `results`: counterexample `id` of the list, a
    /// completion that the seeding code accepts as a counterexample and that agrees with the model's base. A model
    /// that has none has a wrong row.
    ///
    /// The solution the model had for it the last time is tried first, with the columns and rows added since
    /// (`IntModel::follows`); for a model that has not seen it, `base`: the first columns of the solution that
    /// another model with the same first rows has for it, which this model holds against every row of its own.
    /// Where that gives no solution the solver is asked, with every open game pinned, and its solution is held
    /// against the games, the domains and every row here before it is kept. The solver is not asked past `cut_at`.
    /// The model is left as it was, but for what it holds.
    ///
    /// `id` names one completion for as long as the model lives. What is held under it is used only while its games
    /// are the ones of `results`.
    pub fn admits(&mut self, id: u64, results: &[Outcome], base: Option<&[i64]>, cut_at: Option<Instant>) -> Admits {
        if self.open_games.iter().any(|&g| results[g] == Outcome::Unplayed) {
            return Admits::Unknown;
        }
        if let Some(at) = self.held.iter().position(|(held_id, _)| *held_id == id) {
            if self.games_as_in(self.held[at].1.values(), results) && self.model.follows(&mut self.held[at].1) {
                return Admits::Yes;
            }
            self.held.swap_remove(at);
        } else if let Some(base) = base.filter(|base| base.len() == self.base_cols && self.games_as_in(base, results)) {
            let mut held = Held::of(base.to_vec());
            if self.model.follows(&mut held) {
                self.held.push((id, held));
                return Admits::Yes;
            }
        }

        // Before a solve the worker can go to another task, as between the solves of a turn.
        crate::turns::breathe();
        let seconds = cut_at.map(|at| at.saturating_duration_since(Instant::now()).as_secs_f64());
        if seconds.is_some_and(|s| s <= 0.0) {
            return Admits::Unknown;
        }
        // The solve is not counted in the work of the list as a task (`turns::worked`), nor in the effort of its turns:
        // whether a list is a long one, and with that what it lends, is the same with this check as without it.
        let result = self.solve_with_games(results, SolveLimits { effort: Some(PINNED_EFFORT), seconds });
        self.pinned_solves += 1;
        if let Some(why) = self.model.take_failure() {
            return Admits::Failed(why);
        }
        match result {
            SolveResult::Infeasible => Admits::No,
            SolveResult::Unknown => Admits::Unknown,
            SolveResult::Feasible => {
                let mut held = Held::of(self.sol_buf.clone());
                if !self.games_as_in(held.values(), results) || !self.model.follows(&mut held) {
                    return Admits::Broken;
                }
                self.held.push((id, held));
                Admits::Yes
            }
        }
    }

    /// One solve with every open game pinned as in `results`. The solution, if there is one, is in `sol_buf`, and
    /// the bounds asked for the games are put back.
    fn solve_with_games(&mut self, results: &[Outcome], limits: SolveLimits) -> SolveResult {
        let mut asked = Vec::new();
        for (k, &g) in self.open_games.iter().enumerate() {
            let cols = [self.wh_cols[k], self.wt_cols[k], self.wha_cols[k]];
            for (col, value) in cols.into_iter().zip(Self::game_values(results[g])) {
                asked.push((col, self.model.temp_col_bounds(col)));
                self.model.set_temp_col_bounds(col, value, value);
            }
        }
        let result = self.model.solve(limits, true, &mut self.sol_buf);
        for (col, bounds) in asked {
            self.model.set_temp_col_bounds(col, bounds.0, bounds.1);
        }
        result
    }

    /// For the test of the exact comparison only: the sign of the strength of victory of `a` less that of `b` as the
    /// model's columns have it when the open games end as in `results`, a result for every game of the season. The
    /// comparison is made whatever the model's options say of it. `Ok(None)` where it has no exact form for one of
    /// the two clubs; `Ok(Some(None))` where the model has no solution with those games, as it has none for a
    /// completion that cannot answer its question; an error where the solver did not answer.
    #[doc(hidden)]
    pub fn exact_sov_sign_for_test(&mut self, a: usize, b: usize, results: &[Outcome]) -> Result<Option<Option<i64>>, String> {
        self.exact_sov = true;
        let Some(diff) = self.exact_sov_diff(a, b) else {
            return Ok(None);
        };
        match self.solve_with_games(results, SolveLimits::default()) {
            SolveResult::Infeasible => return Ok(Some(None)),
            SolveResult::Unknown => return Err(self.model.take_failure().unwrap_or_else(|| "the solver did not answer".to_string())),
            SolveResult::Feasible => {}
        }
        let value: i128 =
            i128::from(diff.constant) + diff.terms.iter().map(|&(col, coeff)| i128::from(coeff) * i128::from(self.sol_buf[col as usize])).sum::<i128>();
        Ok(Some(Some(value.signum() as i64)))
    }

    /// Whether the model has no row about open game `k` beyond the one that ties its three columns together.
    fn game_is_free(&self, k: usize) -> bool {
        [self.wh_cols[k], self.wt_cols[k], self.wha_cols[k]].iter().all(|&col| self.model.col_in_rows[col as usize] <= 1)
    }

    /// Gives every free game that the bounds leave open one result the bounds allow, and returns the bounds that
    /// were asked for those columns, to be put back after the solve.
    fn pin_free_games(&mut self) -> Vec<(i32, (i64, i64))> {
        let mut asked = Vec::new();
        for k in 0..self.open_games.len() {
            if !self.game_is_free(k) {
                continue;
            }
            let cols = [self.wh_cols[k], self.wt_cols[k], self.wha_cols[k]];
            let [bh, bt, bha] = cols.map(|col| self.model.solve_bounds(col));
            if bh.0 == bh.1 && bt.0 == bt.1 && bha.0 == bha.1 {
                continue;
            }
            // A home win, an away win or a tie, whichever the bounds allow first.
            let values = if bh.1 >= 1 && bt.0 <= 0 && bha.1 >= 1 {
                [1, 0, 1]
            } else if bh.0 <= 0 && bt.0 <= 0 && bha.0 <= 0 {
                [0, 0, 0]
            } else {
                [0, 1, 1]
            };
            for (col, value) in cols.into_iter().zip(values) {
                asked.push((col, self.model.temp_col_bounds(col)));
                self.model.set_temp_col_bounds(col, value, value);
            }
        }
        asked
    }

    /// The rejection cut learned from a candidate that the seeding code refuses.
    fn learn_rejection_cut(&mut self, vals: &[i32], trace: &[StepDecision]) {
        // Negated premises (`!p_1 || !p_2 || ...`): each entry `(col, positive_in_clause)`.
        let mut neg_clause: Vec<(i32, bool)> = Vec::new();

        let g_t = i64::from(self.idx.scheduled_games_count[self.team]);
        if g_t == 0 {
            // A team without a game has a model without rows about its rivals, so there is no premise to negate;
            // the caller's row for the rejected assignment is the whole correction.
            return;
        }
        let t_num = self.scratch.pct_num(self.team);
        let own_div = self.idx.div_of[self.team];

        let won_own_div = verify_completion(
            self.idx,
            &self.scratch,
            self.rules,
            self.team,
            ClinchTarget::Division,
            true,
            false,
            None,
        );
        // `won_own_div` is "under some resolution of a tie the rules cannot break". A division title puts the team
        // in the playoffs whatever the other divisions do only when it holds under every resolution: where the title
        // hangs on such a tie, the team's place can still depend on the wild-card race it falls into otherwise.
        let always_won_own_div = won_own_div
            && !verify_completion(
                self.idx,
                &self.scratch,
                self.rules,
                self.team,
                ClinchTarget::Division,
                false,
                false,
                None,
            );
        let own_div_only = (self.target == ClinchTarget::TopSeed && self.want_make && !won_own_div)
            || (self.target == ClinchTarget::Playoffs && !self.want_make && always_won_own_div);

        let mut total_gt = 0usize;
        let mut div_has_above = [false; 16];
        let mut div_has_eq = [false; 16];
        let mut div_eq_total = [0usize; 16];
        div_eq_total[own_div] = 1;
        for &i in &self.rivals {
            let d = self.idx.div_of[i];
            let g_i = i64::from(self.idx.scheduled_games_count[i]);
            let d_val = self.scratch.pct_num(i) * g_t - t_num * g_i;
            if d_val > 0 {
                total_gt += 1;
                div_has_above[d] = true;
            } else if d_val == 0 {
                div_has_eq[d] = true;
                div_eq_total[d] += 1;
            }
        }
        let gt_divs = div_has_above.iter().filter(|&&b| b).count();
        let n_rest_above = total_gt.saturating_sub(gt_divs);

        let mut pruned_by_div = ClubSet::EMPTY;
        let mut active_in_wc_steps = ClubSet::EMPTY;
        if self.want_make && self.target == ClinchTarget::Playoffs {
            for dec in trace {
                if dec.kind == TieKind::WildCard {
                    match dec.step {
                        DecisionKind::DivisionPruning => {
                            for c in dec.clubs.iter() {
                                if !dec.survivors.contains(c) {
                                    pruned_by_div.insert(c);
                                }
                            }
                        }
                        _ => {
                            active_in_wc_steps = ClubSet(active_in_wc_steps.0 | dec.clubs.0);
                        }
                    }
                }
            }
        }
        let wc_pruned_on_final_slot = self.want_make
            && self.target == ClinchTarget::Playoffs
            && !won_own_div
            && n_rest_above >= self.rules.wild_cards.saturating_sub(1)
            && trace.iter().all(|d| {
                d.kind != TieKind::WildCard
                    || matches!(
                        d.step,
                        DecisionKind::DivisionPruning | DecisionKind::SameDivisionOrder
                    )
            })
            && trace.iter().any(|d| {
                d.kind == TieKind::WildCard
                    && d.clubs.contains(self.team)
                    && !d.survivors.contains(self.team)
            });

        let top_seed_seeding_only =
            self.target == ClinchTarget::TopSeed && self.want_make && won_own_div;
        let mut seeding_entrants = ClubSet::EMPTY;
        if top_seed_seeding_only {
            for dec in trace {
                if dec.kind == TieKind::Seeding {
                    seeding_entrants = ClubSet(seeding_entrants.0 | dec.clubs.0);
                }
            }
        }
        let has_div_unknowable = trace.iter().any(|d| {
            d.kind == TieKind::DivisionTitle && matches!(d.step, DecisionKind::Unknowable(..))
        });
        let use_top_dw_proj =
            top_seed_seeding_only && self.optional_rows && !has_div_unknowable;
        let mut surv_conf_proj: Option<ClubSet> = None;
        if use_top_dw_proj {
            for dec in trace {
                if dec.kind == TieKind::Seeding
                    && dec.step == DecisionKind::Step(StepId::ConferenceRecord)
                    && dec.survivors.len() >= 2
                    && dec.survivors.contains(self.team)
                {
                    let sc = dec.survivors;
                    let team_can_sweep = sc
                        .iter()
                        .all(|o| o == self.team || self.can_ever_beat(self.team, o));
                    let rival_can_be_swept = sc.iter().any(|m| {
                        m != self.team
                            && sc.iter().all(|o| o == m || self.can_ever_beat(o, m))
                    });
                    // The row below needs the conference records of these clubs as a premise, so each has one.
                    let have_conf_games = sc.iter().all(|c| self.idx.scheduled_conf_games_count[c] > 0);
                    if !team_can_sweep && !rival_can_be_swept && have_conf_games {
                        surv_conf_proj = Some(sc);
                    }
                    break;
                }
            }
        }
        let mut spoofed_div: Option<(usize, i32)> = None;
        if use_top_dw_proj {
            // Every club that entered the seeding is looked at. A division winner that dropped out before the
            // conference-record step can be the one the model has wrong, and a row built without it excluded a
            // real top seed (Codex, review of phase 1 step 2; the season `top-seed-division-winner-misjudged`).
            for c_win in seeding_entrants.iter() {
                if c_win != self.team
                    && let Some(dw_c) = self.top_dw_cols[c_win]
                    && self.sol_buf[dw_c as usize] == 0
                {
                    spoofed_div = Some((self.idx.div_of[c_win], dw_c));
                    break;
                }
            }
        }
        if let Some((_, dw_c)) = spoofed_div {
            neg_clause.push((dw_c, true));
        }

        for &i in &self.rivals {
            let d = self.idx.div_of[i];
            if let Some((d_spoof, _)) = spoofed_div {
                if d != d_spoof {
                    continue;
                }
                let g_i = i64::from(self.idx.scheduled_games_count[i]);
                let d_val = self.scratch.pct_num(i) * g_t - t_num * g_i;
                if d_val > 0 {
                    neg_clause.push((self.gt_cols[i].unwrap(), false));
                } else if d_val == 0 {
                    neg_clause.push((self.eq0_cols[i].unwrap(), false));
                } else {
                    neg_clause.push((self.ge0_cols[i].unwrap(), true));
                }
                continue;
            }
            if (own_div_only && d != own_div) || (top_seed_seeding_only && d == own_div) {
                continue;
            }
            let g_i = i64::from(self.idx.scheduled_games_count[i]);
            let d_val = self.scratch.pct_num(i) * g_t - t_num * g_i;
            let gt = self.gt_cols[i].unwrap();
            let ge0 = self.ge0_cols[i].unwrap();
            let eq0 = self.eq0_cols[i].unwrap();

            if wc_pruned_on_final_slot && d != own_div {
                if d_val > 0 {
                    neg_clause.push((gt, false));
                }
                continue;
            }
            if use_top_dw_proj && d != own_div {
                if let Some(sc) = surv_conf_proj {
                    let div_in_sc = sc.iter().any(|c| self.idx.div_of[c] == d);
                    if !div_in_sc {
                        neg_clause.push((self.top_dw_ceq_cols[i].unwrap(), true));
                    } else if sc.contains(i) {
                        neg_clause.push((eq0, false));
                    } else {
                        neg_clause.push((self.top_dw_cols[i].unwrap(), true));
                    }
                } else if seeding_entrants.contains(i) {
                    neg_clause.push((eq0, false));
                } else {
                    neg_clause.push((self.top_dw_cols[i].unwrap(), true));
                }
                continue;
            }

            if d_val > 0 {
                if !self.want_make && !div_has_eq[d] {
                    // Premise was `!eq0`, so negation is `eq0` (`true`)!
                    neg_clause.push((eq0, true));
                } else {
                    // Premise was `gt`, so negation is `!gt` (`false`)!
                    neg_clause.push((gt, false));
                }
            } else if d_val < 0 {
                // A club below the team that ends above it instead does not help the team, so the premise is only
                // that the two are not level. One case is different: a playoff question, a club of the team's own
                // division, and nobody of that division above the team. Above the team that club takes the title
                // from the club that beat the team to it, which then is in the wild-card race: another field, in
                // which the team can get a place. There the club stays below the team (Codex, review of the phase 4
                // fault; the season `wildcard-after-another-club-takes-the-division`).
                let rise_moves_own_title =
                    d == own_div && self.target == ClinchTarget::Playoffs && !div_has_above[d];
                if self.want_make
                    && !rise_moves_own_title
                    && (d == own_div || div_has_above[d] || !div_has_eq[d])
                {
                    neg_clause.push((eq0, true));
                } else {
                    // Premise was `!ge0`, so negation is `ge0` (`true`)!
                    neg_clause.push((ge0, true));
                }
            } else if (self.want_make
                && self.target == ClinchTarget::Playoffs
                && i != self.team
                && pruned_by_div.contains(i)
                && !active_in_wc_steps.contains(i)
                && div_eq_total[d] == 2
                && (d == own_div || div_has_above[d]))
                || (top_seed_seeding_only
                    && !seeding_entrants.contains(i)
                    && div_eq_total[d] == 2)
            {
                // Pruned in 2-club division tie; dropping `i` below `t_num` still sends the same winner!
            } else {
                // Premise was `eq0`, so negation is `!eq0` (`false`)!
                neg_clause.push((eq0, false));
            }
        }

        let has_unknowable = trace
            .iter()
            .any(|d| matches!(d.step, DecisionKind::Unknowable(..)));
        let trace_len = trace.len();

        for (step_idx, dec) in trace.iter().enumerate() {
            if let Some((d_spoof, _)) = spoofed_div {
                let first_c = dec.clubs.first().unwrap_or(self.team);
                if dec.kind != TieKind::DivisionTitle || self.idx.div_of[first_c] != d_spoof {
                    continue;
                }
            } else if use_top_dw_proj && dec.kind == TieKind::DivisionTitle {
                continue;
            } else if let Some(sc) = surv_conf_proj
                && spoofed_div.is_none()
                && dec.kind == TieKind::Seeding
                && (dec.clubs.0 & !sc.0) != 0
            {
                // A step with a club the row leaves out is no premise of the row, but for one thing it says: the
                // clubs that went on from the conference record were level there. Without that premise the row
                // said the team loses the seed also where it is ahead of them at that step, which is how it gets
                // the seed (BUF 2020 week 13, level with KC and CLE; found by the full tier of the gate once the
                // rows after the conference record were gone, which had kept such candidates out of the model).
                if dec.step == DecisionKind::Step(StepId::ConferenceRecord) && dec.survivors == sc {
                    let exprs: Vec<(usize, MipExpr, i64)> = sc
                        .iter()
                        .map(|c| {
                            let d = 2 * i64::from(self.idx.scheduled_conf_games_count[c]);
                            (c, self.conf_exprs[c].clone(), d)
                        })
                        .collect();
                    self.push_ratio_survivor_negations(&exprs, sc, has_unknowable, &mut neg_clause);
                }
                continue;
            } else if wc_pruned_on_final_slot
                && matches!(dec.kind, TieKind::DivisionTitle | TieKind::DivisionOrder)
                && !dec.clubs.iter().any(|c| self.idx.div_of[c] == own_div)
            {
                continue;
            } else if top_seed_seeding_only
                && dec.kind == TieKind::DivisionTitle
                && dec.clubs.contains(self.team)
            {
                continue;
            }
            let DecisionKind::Step(step_id) = dec.step else {
                continue;
            };
            let is_terminal_team_loss = !has_unknowable
                && step_idx + 1 == trace_len
                && self.want_make
                && dec.clubs.contains(self.team)
                && !dec.survivors.contains(self.team);

            match step_id {
                StepId::HeadToHeadSweep => {
                    if dec.survivors == dec.clubs {
                        // Nobody swept or was swept: only clubs scheduled against ALL other members
                        // with zero disqualifying base H2H results can ever create a sweep!
                        for c in dec.clubs.iter() {
                            let other = dec.clubs.0 & !(1u64 << c);
                            if other == 0 || (self.idx.scheduled_opp_mask[c] & other) != other {
                                continue;
                            }
                            let other_set = ClubSet(other);
                            let can_sweep = other_set.iter().all(|o| {
                                self.base.h2h_w[o * MAX_TEAMS + c] == 0
                                    && self.base.h2h_t[c * MAX_TEAMS + o] == 0
                            });
                            if can_sweep {
                                for &g in &self.idx.team_games[c] {
                                    let opp = self.idx.opponent(g, c);
                                    if other_set.contains(opp)
                                        && let Some(k) = self.col_of_game[g]
                                    {
                                        let c_home = self.idx.home[g] == c;
                                        let c_won =
                                            (c_home && vals[k] == 2) || (!c_home && vals[k] == 0);
                                        if !c_won {
                                            neg_clause.push(if c_home {
                                                (self.wh_cols[k], true)
                                            } else {
                                                (self.wha_cols[k], false)
                                            });
                                            break;
                                        }
                                    }
                                }
                            }
                            // That the team is not swept out of the tie is left out of the premises only where
                            // being swept ends what it is asked about: a tie for a division title or for the top
                            // seed. Swept out of the tie for one wild card, the team is still in the race for the
                            // next, and against another field, because another club took the place it was swept
                            // from (Codex, review of the phase 4 fault; the season
                            // `wildcard-swept-before-the-last-place`).
                            let swept_is_the_end = self.want_make && self.target != ClinchTarget::Playoffs;
                            let can_be_swept = (c != self.team || !swept_is_the_end)
                                && other_set.iter().all(|o| {
                                    self.base.h2h_w[c * MAX_TEAMS + o] == 0
                                        && self.base.h2h_t[c * MAX_TEAMS + o] == 0
                                });
                            if can_be_swept {
                                for &g in &self.idx.team_games[c] {
                                    let opp = self.idx.opponent(g, c);
                                    if other_set.contains(opp)
                                        && let Some(k) = self.col_of_game[g]
                                    {
                                        let c_home = self.idx.home[g] == c;
                                        let opp_won =
                                            (c_home && vals[k] == 0) || (!c_home && vals[k] == 2);
                                        if !opp_won {
                                            neg_clause.push(if c_home {
                                                (self.wha_cols[k], false)
                                            } else {
                                                (self.wh_cols[k], true)
                                            });
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        let team_swept_by_all_others = is_terminal_team_loss
                            && dec.clubs.iter().all(|o| {
                                o == self.team || {
                                    let ot = o * MAX_TEAMS + self.team;
                                    let to = self.team * MAX_TEAMS + o;
                                    self.scratch.h2h_w[ot] > 0
                                        && self.scratch.h2h_w[to] == 0
                                        && self.scratch.h2h_t[ot] == 0
                                }
                            });
                        for c in dec.clubs.iter() {
                            for &g in &self.idx.team_games[c] {
                                let opp = self.idx.opponent(g, c);
                                if c < opp
                                    && dec.clubs.contains(opp)
                                    && (!team_swept_by_all_others
                                        || c == self.team
                                        || opp == self.team)
                                    && let Some(k) = self.col_of_game[g]
                                {
                                    match vals[k] {
                                        2 => neg_clause.push((self.wh_cols[k], false)),
                                        1 => neg_clause.push((self.wt_cols[k], false)),
                                        _ => neg_clause.push((self.wha_cols[k], true)),
                                    }
                                }
                            }
                        }
                    }
                }
                StepId::StrengthOfVictory => {
                    let (active_clubs, active_surv) = if is_terminal_team_loss {
                        let w = dec.survivors.first().unwrap();
                        let mut ac = ClubSet::EMPTY;
                        ac.insert(self.team);
                        ac.insert(w);
                        (ac, ClubSet::singleton(w))
                    } else {
                        (dec.clubs, dec.survivors)
                    };

                    // Where the model has the exact comparison, the row is about how the clubs compare whoever
                    // they beat. Otherwise the games of the clubs at this step stay as the candidate has them; with
                    // those, the row is about the records of the clubs they beat.
                    if !self.push_exact_sov_survivor_negations(active_clubs, active_surv, has_unknowable, &mut neg_clause) {
                        for c in active_clubs.iter() {
                            for &g in &self.idx.team_games[c] {
                                if let Some(k) = self.col_of_game[g] {
                                    let v = vals[k];
                                    if self.idx.home[g] == c {
                                        neg_clause.push((self.wh_cols[k], v != 2));
                                    } else {
                                        neg_clause.push((self.wha_cols[k], v == 0));
                                    }
                                }
                            }
                        }
                        let exprs: Vec<(usize, MipExpr, i64)> = active_clubs
                            .iter()
                            .map(|c| {
                                let (e, d) = self.sov_expr_for_scratch(c);
                                (c, e, d)
                            })
                            .collect();
                        self.push_ratio_survivor_negations(&exprs, active_surv, has_unknowable, &mut neg_clause);
                    }
                }
                StepId::HeadToHead => {
                    let exprs: Vec<(usize, MipExpr, i64)> = dec
                        .clubs
                        .iter()
                        .map(|c| {
                            let (e, d) = self.h2h_expr(c, dec.clubs);
                            (c, e, d)
                        })
                        .collect();
                    if exprs.iter().all(|&(_, _, d)| d > 0) {
                        self.push_ratio_survivor_negations(
                            &exprs,
                            dec.survivors,
                            has_unknowable,
                            &mut neg_clause,
                        );
                    }
                }
                StepId::DivisionRecord => {
                    let (active_clubs, active_surv) = if is_terminal_team_loss {
                        let w = dec.survivors.first().unwrap();
                        let mut ac = ClubSet::EMPTY;
                        ac.insert(self.team);
                        ac.insert(w);
                        (ac, ClubSet::singleton(w))
                    } else {
                        (dec.clubs, dec.survivors)
                    };
                    let exprs: Vec<(usize, MipExpr, i64)> = active_clubs
                        .iter()
                        .map(|c| {
                            let d = 2 * i64::from(self.idx.scheduled_div_games_count[c]);
                            (c, self.div_exprs[c].clone(), d)
                        })
                        .collect();
                    if exprs.iter().all(|&(_, _, d)| d > 0) {
                        self.push_ratio_survivor_negations(
                            &exprs,
                            active_surv,
                            has_unknowable,
                            &mut neg_clause,
                        );
                    }
                }
                StepId::ConferenceRecord => {
                    let (active_clubs, active_surv) = if is_terminal_team_loss {
                        let w = dec.survivors.first().unwrap();
                        let mut ac = ClubSet::EMPTY;
                        ac.insert(self.team);
                        ac.insert(w);
                        (ac, ClubSet::singleton(w))
                    } else {
                        (dec.clubs, dec.survivors)
                    };
                    let exprs: Vec<(usize, MipExpr, i64)> = active_clubs
                        .iter()
                        .map(|c| {
                            let d = 2 * i64::from(self.idx.scheduled_conf_games_count[c]);
                            (c, self.conf_exprs[c].clone(), d)
                        })
                        .collect();
                    if exprs.iter().all(|&(_, _, d)| d > 0) {
                        self.push_ratio_survivor_negations(
                            &exprs,
                            active_surv,
                            has_unknowable,
                            &mut neg_clause,
                        );
                    }
                }
                StepId::CommonGames { minimum } => {
                    let common = dec
                        .clubs
                        .iter()
                        .fold(!0u64, |acc, c| acc & self.idx.scheduled_opp_mask[c]);
                    let common_set = ClubSet(common);
                    let min_den = 2 * i64::from(minimum);
                    let all_valid = dec.clubs.iter().all(|c| {
                        let (_, d) = self.common_expr(c, common_set);
                        d > 0 && d >= min_den
                    });
                    if all_valid {
                        let (active_clubs, active_surv) = if is_terminal_team_loss {
                            let w = dec.survivors.first().unwrap();
                            let mut ac = ClubSet::EMPTY;
                            ac.insert(self.team);
                            ac.insert(w);
                            (ac, ClubSet::singleton(w))
                        } else {
                            (dec.clubs, dec.survivors)
                        };
                        let exprs: Vec<(usize, MipExpr, i64)> = active_clubs
                            .iter()
                            .map(|c| {
                                let (e, d) = self.common_expr(c, common_set);
                                (c, e, d)
                            })
                            .collect();
                        self.push_ratio_survivor_negations(
                            &exprs,
                            active_surv,
                            has_unknowable,
                            &mut neg_clause,
                        );
                    }
                }
                StepId::StrengthOfSchedule => {
                    let (active_clubs, active_surv) = if is_terminal_team_loss {
                        let w = dec.survivors.first().unwrap();
                        let mut ac = ClubSet::EMPTY;
                        ac.insert(self.team);
                        ac.insert(w);
                        (ac, ClubSet::singleton(w))
                    } else {
                        (dec.clubs, dec.survivors)
                    };
                    let exprs: Vec<(usize, MipExpr, i64)> = active_clubs
                        .iter()
                        .map(|c| {
                            let d = self.sos_expr(c);
                            (c, d.0, d.1)
                        })
                        .collect();
                    if exprs.iter().all(|&(_, _, d)| d > 0) {
                        self.push_ratio_survivor_negations(
                            &exprs,
                            active_surv,
                            has_unknowable,
                            &mut neg_clause,
                        );
                    }
                }
                _ => {}
            }
        }

        // A candidate that left no premise to negate is covered by the row that excludes its assignment.
        if !neg_clause.is_empty() {
            self.model.add_clause(&neg_clause);
        }
    }

    /// The clause that excludes exactly one assignment of the open games (`vals[k]`: the home side's points).
    fn assignment_lits(&self, vals: &[i32]) -> Vec<(i32, bool)> {
        vals.iter()
            .enumerate()
            .map(|(k, &v)| match v {
                2 => (self.wh_cols[k], false),
                1 => (self.wt_cols[k], false),
                _ => (self.wha_cols[k], true),
            })
            .collect()
    }

    /// The product of binary column `bin` and `expr`, made once; `key` names `expr`.
    fn product(&mut self, bin: i32, key: i32, expr: &MipExpr) -> MipExpr {
        if let Some(made) = self.products.get(&(bin, key)) {
            return made.clone();
        }
        let product = self.model.add_mccormick_product(bin, expr);
        self.products.insert((bin, key), product.clone());
        product
    }

    /// The strength of victory of `club` as the seeding code has it for a finished season, in exact form: the
    /// column of its numerator (the points of every club it beat, once for each win), the part of its denominator
    /// that its settled games give, and for each of its open games the column that is 1 where the club wins it,
    /// with what the win adds to the denominator. `None` where the model does not compare exactly (`exact_sov`),
    /// and for a club that has no win among its settled games: its denominator can come to nothing, which the
    /// seeding code treats as a case of its own.
    fn get_or_build_exact_sov(&mut self, club: usize) -> Option<(i32, i64, Vec<(i32, i64)>)> {
        if !self.exact_sov {
            return None;
        }
        if let Some(made) = &self.exact_sov_vars[club] {
            return Some(made.clone());
        }
        let (idx, gcd) = (self.idx, self.opp_den_gcd);
        let den_of = move |opp: usize| 2 * i64::from(idx.scheduled_games_count[opp]) / gcd;
        let mut base_den = 0i64;
        let mut num = MipExpr::constant(0);
        let mut open = Vec::new();
        for &g in &self.idx.team_games[club] {
            if self.col_of_game[g].is_some() {
                open.push(g);
            } else if (self.idx.home[g] == club && self.base.result[g] == Outcome::HomeWin)
                || (self.idx.away[g] == club && self.base.result[g] == Outcome::AwayWin)
            {
                let opp = self.idx.opponent(g, club);
                num.add_scaled(&self.pts_exprs[opp], 1);
                base_den += den_of(opp);
            }
        }
        if base_den <= 0 {
            return None;
        }

        let mut open_terms = Vec::with_capacity(open.len());
        for g in open {
            let opp = self.idx.opponent(g, club);
            let k = self.col_of_game[g].expect("an open game");
            let wins = if self.idx.home[g] == club {
                self.wh_cols[k]
            } else if let Some(away_wins) = self.products.get(&(self.wha_cols[k], -1)) {
                away_wins.terms[0].0
            } else {
                // The away side wins where the home side neither wins nor ties.
                let mut not_home = MipExpr::constant(1);
                not_home.add_term(self.wha_cols[k], -1);
                let away_wins = self.model.add_sum_var(&not_home);
                self.products.insert((self.wha_cols[k], -1), MipExpr::var(away_wins, 1));
                away_wins
            };
            let opp_points = self.pts_exprs[opp].clone();
            let won_points = self.product(wins, opp as i32, &opp_points);
            num.add_scaled(&won_points, 1);
            open_terms.push((wins, den_of(opp)));
        }

        let made = (self.model.add_sum_var(&num), base_den, open_terms);
        self.exact_sov_vars[club] = Some(made.clone());
        Some(made)
    }

    /// The strength of victory of `a` less that of `b`, multiplied by both denominators (which are above zero): its
    /// sign is the sign of the difference.
    fn exact_sov_diff(&mut self, a: usize, b: usize) -> Option<MipExpr> {
        let (num_a, base_den_a, open_a) = self.get_or_build_exact_sov(a)?;
        let (num_b, base_den_b, open_b) = self.get_or_build_exact_sov(b)?;
        let mut diff = MipExpr::constant(0);
        diff.add_term(num_a, base_den_b);
        let num_a_expr = MipExpr::var(num_a, 1);
        for (wins, den) in open_b {
            let part = self.product(wins, 20_000 + num_a, &num_a_expr);
            diff.add_scaled(&part, den);
        }
        diff.add_term(num_b, -base_den_a);
        let num_b_expr = MipExpr::var(num_b, 1);
        for (wins, den) in open_a {
            let part = self.product(wins, 20_000 + num_b, &num_b_expr);
            diff.add_scaled(&part, -den);
        }
        Some(diff)
    }

    /// The premises of a strength-of-victory step, negated, in exact form: how each club of the step compares with
    /// one that went on (the team, if it did). `false`, with nothing added, where the model does not have the exact
    /// comparison for every club of the step.
    fn push_exact_sov_survivor_negations(
        &mut self,
        clubs: ClubSet,
        survivors: ClubSet,
        has_unknowable: bool,
        neg_clause: &mut Vec<(i32, bool)>,
    ) -> bool {
        let rep = if survivors.contains(self.team) {
            self.team
        } else {
            let Some(first) = survivors.first() else {
                return false;
            };
            first
        };
        for c in clubs.iter() {
            if self.get_or_build_exact_sov(c).is_none() {
                return false;
            }
        }
        let team_must_survive = !has_unknowable
            && self.want_make
            && (self.target == ClinchTarget::TopSeed || self.target == ClinchTarget::Division)
            && rep == self.team;
        for c in clubs.iter() {
            if c == rep {
                continue;
            }
            let diff = self.exact_sov_diff(rep, c).expect("built above for every club of the step");
            if survivors.contains(c) {
                if !team_must_survive {
                    let lt0 = self.imply_ge_col(&diff.negated(), 1);
                    neg_clause.push((lt0, true));
                }
                let gt0 = self.imply_ge_col(&diff, 1);
                neg_clause.push((gt0, true));
            } else {
                let le0 = self.imply_ge_col(&diff.negated(), 0);
                neg_clause.push((le0, true));
            }
        }
        true
    }

    fn push_ratio_survivor_negations(
        &mut self,
        exprs: &[(usize, MipExpr, i64)],
        survivors: ClubSet,
        has_unknowable: bool,
        neg_clause: &mut Vec<(i32, bool)>,
    ) {
        if exprs.iter().any(|&(_, _, d)| d <= 0) {
            return;
        }
        let rep_opt = if survivors.contains(self.team) {
            exprs.iter().find(|&&(c, _, _)| c == self.team)
        } else {
            exprs.iter().find(|&&(c, _, _)| survivors.contains(c))
        };
        let Some(&(rep, ref rep_e, rep_d)) = rep_opt else {
            return;
        };
        let team_must_survive = !has_unknowable
            && self.want_make
            && (self.target == ClinchTarget::TopSeed || self.target == ClinchTarget::Division)
            && rep == self.team;
        let rep_e = rep_e.clone();
        for &(c, ref c_e, c_d) in exprs {
            if c == rep {
                continue;
            }
            let diff = MipExpr::cross_diff(&rep_e, c_d, c_e, rep_d);
            if survivors.contains(c) {
                if !team_must_survive {
                    let lt0 = self.imply_ge_col(&diff.negated(), 1);
                    neg_clause.push((lt0, true));
                }
                let gt0 = self.imply_ge_col(&diff, 1);
                neg_clause.push((gt0, true));
            } else {
                let le0 = self.imply_ge_col(&diff.negated(), 0);
                neg_clause.push((le0, true));
            }
        }
    }

    fn sov_expr_for_scratch(&self, club: usize) -> (MipExpr, i64) {
        let mut total = MipExpr::constant(0);
        let mut den = 0i64;
        for o in ClubSet(self.scratch.beaten_mask[club]).iter() {
            let wins = i64::from(self.scratch.h2h_w[club * MAX_TEAMS + o]);
            if wins > 0 {
                total.add_scaled(&self.pts_exprs[o], wins);
                den += wins * 2 * i64::from(self.idx.scheduled_games_count[o]);
            }
        }
        // A club that has beaten nobody has a strength of victory of 0/1 (`standings-core`, `apply_sov`). With a
        // zero here the comparison was left out of the premises and the row excluded real counterexamples (Codex,
        // review of phase 1 step 2; the season `winless-club-at-strength-of-victory`).
        (total, den.max(1))
    }

    fn sos_expr(&self, club: usize) -> (MipExpr, i64) {
        let mut counts = [0i64; MAX_TEAMS];
        for &g in &self.idx.team_games[club] {
            counts[self.idx.opponent(g, club)] += 1;
        }
        let mut total = MipExpr::constant(0);
        let mut den = 0i64;
        for (o, &cnt) in counts.iter().enumerate().take(self.idx.n) {
            if cnt > 0 {
                total.add_scaled(&self.pts_exprs[o], cnt);
                den += cnt * 2 * i64::from(self.idx.scheduled_games_count[o]);
            }
        }
        (total, den)
    }
}

fn build_mip_cat_expr(
    idx: &SeasonIndex,
    base: &SeasonState,
    col_of_game: &[Option<usize>],
    wh_cols: &[i32],
    wt_cols: &[i32],
    club: usize,
    pred: impl Fn(usize) -> bool,
) -> MipExpr {
    let mut expr = MipExpr::constant(0);
    for &g in &idx.team_games[club] {
        if !pred(g) {
            continue;
        }
        if let Some(k) = col_of_game[g] {
            if idx.home[g] == club {
                expr.add_term(wh_cols[k], 2);
                expr.add_term(wt_cols[k], 1);
            } else {
                expr.add_constant(2);
                expr.add_term(wh_cols[k], -2);
                expr.add_term(wt_cols[k], -1);
            }
        } else {
            let hp = match base.result[g] {
                Outcome::HomeWin => 2,
                Outcome::AwayWin => 0,
                Outcome::Tie => 1,
                Outcome::Unplayed => 0,
            };
            expr.add_constant(if idx.home[g] == club { hp } else { 2 - hp });
        }
    }
    expr
}
