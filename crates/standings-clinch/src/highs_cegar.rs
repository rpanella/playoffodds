//! Persistent warm-started 64-bit HiGHS MIP + Exact Trace-Inequality CEGAR backend.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use standings_core::{
    ClinchTarget, ClubSet, DecisionKind, MAX_TEAMS, Outcome, RulesModule, SeasonIndex, SeasonState,
    StepDecision, StepId, TieKind, verify_completion,
};

use crate::cegar::CegarAnswer;
use crate::model::{IntModel, MipExpr, SolveLimits, SolveResult, gcd_i64};
use crate::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};

struct DeferredMccormickSov {
    club: usize,
    need: i64,
    t_sov_var: i32,
    t_sov_var_expr: MipExpr,
    t_sov_den: i64,
    base_clause: Vec<(i32, bool)>,
    /// Optional `(open_col_k, team_hp)` filter (`0`, `1`, `2`) when `team` has 1 open game!
    team_outcome_filter: Option<(usize, i32)>,
    /// For TopSeed `swept_t`: `(dw_ceq_by_club, all_dw_clubs)` so ties `SOV(team) == SOV(i)` also require
    /// Optional rescuer lists (each list requires >= 1 active rescuer `z` with `SOV(z) >= SOV(team)` when `SOV(team) == SOV(i)`).
    strict_unless_rescuers: Vec<Vec<(usize, i32)>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenGameTeamResult {
    NoOpenGame,
    Loss(usize),
    Tie(usize),
    Win(usize),
}

struct TeamSovCase {
    t_pts: i64,
    t_sov_var: i32,
    t_sov_var_expr: MipExpr,
    t_sov_den: i64,
    neg_guard: Option<(i32, bool)>,
    outcome_filter: Option<(usize, i32)>,
    open_result: OpenGameTeamResult,
}

/// Which rows a model has, and how it is corrected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelOptions {
    /// Exact strength-of-victory rows (products of columns) instead of none.
    pub exact_sov: bool,
    /// Only the rows that count clubs by their records: none of the rows written to make the solver faster. This is
    /// the model of a second proof: a wrong row of the faster model cannot be in it.
    pub lean: bool,
    /// The rows written to make the solver faster, cut short in two places. Where the model compares the team with
    /// a club of another division, for the wild-card race and for the top seed, it stops after the row on the
    /// conference record: the rows that follow there (a head-to-head sweep as a way out, common games, strength of
    /// victory) are left out, and no strength-of-victory row is added later. Wrong rows were found among those of
    /// the wild-card race. What stays: the rows that order a division, the chain of steps for a tie of two clubs
    /// (its step on common games included), and the top seed's rows on a sweep by a division winner.
    pub reduced: bool,
    /// A rejected candidate is corrected by the row that excludes exactly its assignment, and by no general row.
    pub exact_corrections: bool,
}

impl ModelOptions {
    /// The model a list's questions are asked of.
    pub fn of_list(exact_sov: bool) -> Self {
        Self { exact_sov, lean: false, reduced: false, exact_corrections: false }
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

/// What a solve costs beyond the effort CP-SAT counts: the exchange with the helper, and the replay and
/// correction of a candidate (measured at about 3.6 ms a solve, where a unit of CP-SAT's effort is about 2.5 s).
/// It also makes sure that a turn of solves CP-SAT counts as nothing comes to an end.
const SOLVE_CHARGE: f64 = 0.0015;

pub struct HighsCegarBackend<'a> {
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
    /// Cache `(binary_col, target_key) -> MipExpr` for McCormick products so `(wb, opp)` is never duplicated.
    mccormick_cache: HashMap<(i32, i32), MipExpr>,
    /// Cache `(club, t_sov_var) -> ge_col(sov_diff >= 0)` (`SOV(club) >= SOV(team)`).
    sov_ge_team_cache: HashMap<(usize, i32), i32>,
    /// Per-club exact McCormick SOV representation `(v_sov_num_col, base_den_scaled, open_win_terms)`.
    exact_sov_vars: [Option<(i32, i64, Vec<(i32, i64)>)>; MAX_TEAMS],
    opp_den_gcd: i64,
    deferred_sov: Vec<DeferredMccormickSov>,
    /// Saved `strict_unless_rescuer` entries `(base_cl, sov_gt_col, t_sov_var, rescuers)` re-tightened as rescuers flush!
    active_strict_sov: Vec<(Vec<(i32, bool)>, i32, i32, Vec<(usize, i32)>)>,
    /// Division-winner binary cols `dw[j]` for non-sweeping division-mates `j` of rivals that swept `self.team`.
    sweeper_blocker_dw_cols: Vec<i32>,
    /// Per-rival division-winner-at-`eq0` binary `dw[i]` for `(ClinchTarget::TopSeed, true)`.
    top_dw_cols: [Option<i32>; MAX_TEAMS],
    /// Per-rival `(dw[i] && conf(i) >= conf(team))` binary for `(ClinchTarget::TopSeed, true)`.
    top_dw_ceq_cols: [Option<i32>; MAX_TEAMS],
    /// Per-rival division-winner-at-`ge0` binary `dw[i]` for `(ClinchTarget::Playoffs, false)`.
    wc_miss_dw_cols: [Option<i32>; MAX_TEAMS],
    /// Per-cube gate (`1` = relaxed, `0` = active) on flushed McCormick SOV clauses so non-SOV cubes strip them in presolve.
    sov_gate_col: i32,
    enable_mccormick: bool,
    /// The rows written to make the solver faster are in the model (it is not a lean one).
    optional_rows: bool,
    /// Of those rows, the ones that follow the conference record between divisions are left out.
    reduced: bool,
    exact_corrections: bool,
    /// The effort of every turn so far: CP-SAT's deterministic time and `SOLVE_CHARGE` for each solve.
    effort: f64,
    pub used_sov: bool,
    sol_buf: Vec<i64>,
    pub total_cuts_added: usize,
}

impl<'a> HighsCegarBackend<'a> {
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
        let enable_mccormick = options.exact_sov && optional_rows && !options.reduced;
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

        let sov_gate_col = model.add_binary_var();
        model.set_temp_col_bounds(sov_gate_col, 1, 1);

        let mut opp_den_gcd = 0i64;
        for u in 0..idx.n {
            opp_den_gcd = gcd_i64(opp_den_gcd, 2 * i64::from(idx.scheduled_games_count[u]));
        }
        opp_den_gcd = opp_den_gcd.max(1);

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
            mccormick_cache: HashMap::new(),
            sov_ge_team_cache: HashMap::new(),
            exact_sov_vars: std::array::from_fn(|_| None),
            opp_den_gcd,
            deferred_sov: Vec::new(),
            active_strict_sov: Vec::new(),
            sweeper_blocker_dw_cols: Vec::new(),
            top_dw_cols: [None; MAX_TEAMS],
            top_dw_ceq_cols: [None; MAX_TEAMS],
            wc_miss_dw_cols: [None; MAX_TEAMS],
            sov_gate_col,
            enable_mccormick,
            optional_rows,
            reduced: options.reduced,
            exact_corrections: options.exact_corrections,
            effort: 0.0,
            used_sov: false,
            sol_buf: Vec::new(),
            total_cuts_added: 0,
        };

        if !backend.open_games.is_empty() {
            backend.build_eager_model();
        }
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
    /// allowing HiGHS dual presolve to fix `b = 0` and eliminate unused McCormick/tiebreak rows!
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
        let (lo, hi) = norm_expr.bounds(&self.model.col_int_bounds);
        let b = self.model.add_binary_var();
        if hi < rhs_adj {
            self.model.set_col_bounds(b, 0, 0);
        } else if lo < rhs_adj {
            self.model.add_indicator_ge(b, false, &norm_expr, rhs_adj);
        }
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
                if self.optional_rows {
                    let t_conf_den = 2 * i64::from(self.idx.scheduled_conf_games_count[self.team]);
                    if t_conf_den > 0 {
                        for &i in &rivals {
                            if self.idx.div_of[i] == own_div || self.can_ever_beat(i, self.team) {
                                continue;
                            }
                            let i_conf_den = 2 * i64::from(self.idx.scheduled_conf_games_count[i]);
                            if i_conf_den > 0 {
                                let idiff = MipExpr::cross_diff(
                                    &self.conf_exprs[i],
                                    t_conf_den,
                                    &self.conf_exprs[self.team],
                                    i_conf_den,
                                );
                                let i_ge_t = self.ge_col(&idiff, 0);
                                self.model.add_clause(&[
                                    (self.cnt_cols[i].unwrap(), false),
                                    (self.gt_cols[i].unwrap(), true),
                                    (i_ge_t, true),
                                ]);
                            }
                        }
                    }
                }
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
                let t_conf_den = 2 * i64::from(self.idx.scheduled_conf_games_count[self.team]);
                let mut wc_sum = MipExpr::constant(0);
                for &i in &rivals {
                    wc_sum.add_term(self.cnt_cols[i].unwrap(), 1);
                }

                let mut wc_eq_of = [None::<i32>; MAX_TEAMS];
                let mut other_div_groups: Vec<(usize, Vec<usize>, Vec<i32>)> = Vec::new();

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
                    } else if self.optional_rows && t_conf_den > 0 {
                        let mut dw_sum = MipExpr::constant(0);
                        let mut dw_cols = Vec::with_capacity(in_d.len());
                        let ge_cols_d: Vec<i32> =
                            in_d.iter().map(|&i| self.ge0_cols[i].unwrap()).collect();
                        let no_gt_guard: Vec<(i32, bool)> =
                            in_d.iter().map(|&u| (self.gt_cols[u].unwrap(), true)).collect();
                        for &i in &in_d {
                            let dw_i = self.model.add_binary_var();
                            self.wc_miss_dw_cols[i] = Some(dw_i);
                            dw_sum.add_term(dw_i, 1);
                            dw_cols.push(dw_i);
                            self.model
                                .add_clause(&[(dw_i, false), (self.ge0_cols[i].unwrap(), true)]);
                            for &k in &in_d {
                                if k != i {
                                    self.model.add_clause(&[
                                        (dw_i, false),
                                        (self.gt_cols[i].unwrap(), true),
                                        (self.gt_cols[k].unwrap(), false),
                                    ]);
                                }
                            }

                            let eq_i = self.eq0_cols[i].unwrap();
                            let wc_eq = self.model.add_binary_var();
                            self.model.add_clause(&[(wc_eq, false), (eq_i, true)]);
                            self.model.add_clause(&[(wc_eq, false), (dw_i, false)]);
                            self.model
                                .add_clause(&[(eq_i, false), (dw_i, true), (wc_eq, true)]);
                            wc_eq_of[i] = Some(wc_eq);
                        }
                        self.model.add_le(&dw_sum, 1);
                        for &ge in &ge_cols_d {
                            let mut cl = vec![(ge, false)];
                            for &dw in &dw_cols {
                                cl.push((dw, true));
                            }
                            self.model.add_clause(&cl);
                        }
                        self.post_intra_div_leader_ordering(
                            &in_d,
                            &ge_cols_d,
                            &dw_cols,
                            &no_gt_guard,
                        );
                        other_div_groups.push((d, in_d, dw_cols));
                    }
                    wc_sum.add_term(wd, -1);
                }

                let mut own_pruned_guard: Vec<(i32, bool)> = Vec::with_capacity(own_rivals.len());
                if self.optional_rows && own_rivals.len() >= 2 {
                    for &u in &own_rivals {
                        let eq_u = self.eq0_cols[u].unwrap();
                        let own_ahead = self.model.add_binary_var();
                        self.model.add_clause(&[(own_ahead, false), (eq_u, true)]);
                        let mut div_ord_guard = vec![(eq_u, false)];
                        for &j in &own_rivals {
                            if j != u {
                                div_ord_guard.push((self.eq0_cols[j].unwrap(), true));
                            }
                        }
                        self.post_eager_two_club_chain(&div_ord_guard, u, Some(own_ahead), true);

                        let pruned_by_u = self.model.add_binary_var();
                        self.model
                            .add_clause(&[(pruned_by_u, false), (own_ahead, true)]);
                        let mut other_ge = vec![(pruned_by_u, false)];
                        for &w in &own_rivals {
                            if w != u {
                                other_ge.push((self.ge0_cols[w].unwrap(), true));
                            }
                        }
                        self.model.add_clause(&other_ge);
                        own_pruned_guard.push((pruned_by_u, true));
                    }
                }

                for (d, in_d, dw_cols) in other_div_groups {
                    let third_div_eqs: Vec<(i32, bool)> = rivals
                        .iter()
                        .copied()
                        .filter(|&z| self.idx.div_of[z] != own_div && self.idx.div_of[z] != d)
                        .filter_map(|z| wc_eq_of[z].map(|c| (c, true)))
                        .collect();

                    for (idx_i, &i) in in_d.iter().enumerate() {
                        let dw_i = dw_cols[idx_i];
                        let cnt_i = self.cnt_cols[i].unwrap();
                        let gt_i = self.gt_cols[i].unwrap();
                        let eq_i = self.eq0_cols[i].unwrap();

                        let mut two_guard =
                            vec![(dw_i, true), (gt_i, true), (eq_i, false)];
                        two_guard.extend_from_slice(&own_pruned_guard);
                        two_guard.extend_from_slice(&third_div_eqs);
                        self.post_eager_two_club_chain(&two_guard, i, Some(cnt_i), false);

                        let open_it: Vec<usize> = self.idx.team_games[self.team]
                            .iter()
                            .copied()
                            .filter(|&g| {
                                self.col_of_game[g].is_some()
                                    && self.idx.opponent(g, self.team) == i
                            })
                            .collect();
                        if self.base.h2h_w[i * MAX_TEAMS + self.team] == 0 && open_it.len() <= 1 {
                            let opt_i_wins_g0 = open_it.first().map(|&g0| {
                                let gk = self.col_of_game[g0].unwrap();
                                if self.idx.home[g0] == i {
                                    (self.wh_cols[gk], true)
                                } else {
                                    (self.wha_cols[gk], false)
                                }
                            });
                            let i_conf_den =
                                2 * i64::from(self.idx.scheduled_conf_games_count[i]);
                            if i_conf_den > 0 {
                                let idiff = MipExpr::cross_diff(
                                    &self.conf_exprs[i],
                                    t_conf_den,
                                    &self.conf_exprs[self.team],
                                    i_conf_den,
                                );
                                let i_ge_t = self.ge_col(&idiff, 0);
                                let mut cge_cl = vec![
                                    (cnt_i, false),
                                    (dw_i, true),
                                    (gt_i, true),
                                    (i_ge_t, true),
                                ];
                                cge_cl.extend_from_slice(&own_pruned_guard);
                                if let Some(iw) = opt_i_wins_g0 {
                                    cge_cl.push(iw);
                                }
                                self.model.add_clause(&cge_cl);
                            }
                        }
                    }
                }
                self.model.add_ge(&wc_sum, self.rules.wild_cards as i64);
            }
        }

        // Tiebreak-steering objective (stops at the very first integer feasible point via `mip_abs_gap = 1e9`!)
        let mut obj = MipExpr::constant(0);
        if self.want_make {
            obj.add_scaled(&self.pts_exprs[self.team], -200);
            for &i in &rivals {
                obj.add_term(self.eq0_cols[i].unwrap(), 40);
            }
            for &dw in &self.sweeper_blocker_dw_cols {
                obj.add_term(dw, -15);
            }
            let t_conf = self.idx.conf_of[self.team];
            for &g in &self.idx.team_games[self.team] {
                let opp = self.idx.opponent(g, self.team);
                if self.base.result[g] != Outcome::Unplayed {
                    let won = (self.idx.home[g] == self.team
                        && self.base.result[g] == Outcome::HomeWin)
                        || (self.idx.away[g] == self.team
                            && self.base.result[g] == Outcome::AwayWin);
                    if won {
                        let w_opp = if self.idx.conf_of[opp] != t_conf { -2 } else { -1 };
                        obj.add_scaled(&self.pts_exprs[opp], w_opp);
                    }
                } else if self.idx.conf_of[opp] != t_conf {
                    // Maximize records of open out-of-conference opponents (`WSH`, `PHI`, `GB`, ...)
                    // beaten when `self.team` wins out, giving wide post-week SOV cushion!
                    obj.add_scaled(&self.pts_exprs[opp], -2);
                }
            }
            for &i in &rivals {
                if self.already_swept_by(i, self.team) {
                    for &g in &self.idx.team_games[i] {
                        if self.base.result[g] != Outcome::Unplayed {
                            let won = (self.idx.home[g] == i
                                && self.base.result[g] == Outcome::HomeWin)
                                || (self.idx.away[g] == i
                                    && self.base.result[g] == Outcome::AwayWin);
                            if won {
                                let opp = self.idx.opponent(g, i);
                                obj.add_scaled(&self.pts_exprs[opp], 2);
                            }
                        }
                    }
                }
            }
        } else {
            for &i in &rivals {
                obj.add_term(self.gt_cols[i].unwrap(), 100);
                obj.add_scaled(&self.conf_exprs[i], 1);
            }
        }
        self.model.set_objective(&obj, self.want_make);
    }

    fn post_top_seed_make_dominance(&mut self, rivals: &[usize], own_div: usize) {
        let conf = self.idx.conf_of[self.team];
        let t_conf_den = 2 * i64::from(self.idx.scheduled_conf_games_count[self.team]);
        let divs = self.idx.divs_of_conf[conf].clone();

        // Build per-other-division `has_eq` and `dw[i]` indicators.
        let mut div_info: Vec<(usize, Vec<usize>, i32, Vec<i32>)> = Vec::new();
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
            if in_d.iter().any(|&i| self.already_swept_by(i, self.team)) {
                for (k, &j) in in_d.iter().enumerate() {
                    if !self.already_swept_by(j, self.team) {
                        self.sweeper_blocker_dw_cols.push(dw_cols[k]);
                    }
                }
            }

            div_info.push((d, in_d, has_eq, dw_cols));
        }

        // Precompute `dw_ceq_by_club` (`dw[j] && conf(j) >= conf(team)`) and `rescuer_cols` (`swp1`)!
        let mut dw_ceq_by_club = [None::<i32>; MAX_TEAMS];
        let mut resc_by_club = [None::<i32>; MAX_TEAMS];
        let mut all_dw_clubs: Vec<usize> = Vec::new();
        let mut rescuer_cols: Vec<Vec<i32>> = Vec::with_capacity(div_info.len());
        for (_, in_d, _, dw_cols) in &div_info {
            let mut cols_d = Vec::with_capacity(in_d.len());
            for (k, &j) in in_d.iter().enumerate() {
                let dw = dw_cols[k];
                let j_conf_den = 2 * i64::from(self.idx.scheduled_conf_games_count[j]);
                let base_col = if t_conf_den > 0 && j_conf_den > 0 {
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
                };
                dw_ceq_by_club[j] = Some(base_col);
                self.top_dw_ceq_cols[j] = Some(base_col);
                all_dw_clubs.push(j);

                if self.already_swept_by(j, self.team) {
                    continue;
                }

                // Check if `j` could sweep `team` via an open game (e.g. `HOU at PIT` in Week 13!).
                let team_already_avoided_sweep = self.base.h2h_w[self.team * MAX_TEAMS + j] > 0
                    || self.base.h2h_t[self.team * MAX_TEAMS + j] > 0;
                let open_jt: Vec<usize> = self.idx.team_games[self.team]
                    .iter()
                    .copied()
                    .filter(|&g| self.col_of_game[g].is_some() && self.idx.opponent(g, self.team) == j)
                    .collect();

                if !team_already_avoided_sweep && open_jt.len() == 1 && self.base.h2h_w[j * MAX_TEAMS + self.team] == 0 {
                    // `j` sweeps `team` iff `j` wins `open_jt[0]`; so `j` can only rescue `team` if `team` wins or ties `open_jt[0]`!
                    let gk = self.col_of_game[open_jt[0]].unwrap();
                    let resc = self.model.add_binary_var();
                    self.model.add_clause(&[(resc, false), (base_col, true)]);
                    if self.idx.home[open_jt[0]] == self.team {
                        // `team` wins or ties <=> `wha_cols[gk] == 1`
                        self.model
                            .add_clause(&[(resc, false), (self.wha_cols[gk], true)]);
                    } else {
                        // `team` (away) wins or ties <=> `wh_cols[gk] == 0`
                        self.model
                            .add_clause(&[(resc, false), (self.wh_cols[gk], false)]);
                    }
                    resc_by_club[j] = Some(resc);
                    cols_d.push(resc);
                } else {
                    resc_by_club[j] = Some(base_col);
                    cols_d.push(base_col);
                }
            }
            rescuer_cols.push(cols_d);
        }

        let g_t = i64::from(self.idx.scheduled_games_count[self.team]);
        let sov_cases = self.build_team_sov_cases();

        let mut div_all_swept_or_absent: Vec<(i32, i32)> = Vec::new();
        for idx_div in 0..div_info.len() {
            let (d_cur, in_d, has_eq_d, dw_cols) = div_info[idx_div].clone();
            let other_div_eqs: Vec<(i32, bool)> = div_info
                .iter()
                .enumerate()
                .filter(|&(m, _)| m != idx_div)
                .map(|(_, &(_, _, he, _))| (he, true))
                .collect();
            let other_dw_ceq: Vec<(i32, bool)> = all_dw_clubs
                .iter()
                .copied()
                .filter(|&z| self.idx.div_of[z] != d_cur)
                .map(|z| (dw_ceq_by_club[z].unwrap(), true))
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
                    let c_gt0 = self.ge_col(&cdiff, 1);
                    let mut cl_cge = vec![(dw, false), (c_ge0, true)];
                    if let Some(esc) = opt_win_esc {
                        cl_cge.push(esc);
                    }
                    self.model.add_clause(&cl_cge);
                    if self.reduced {
                        // The reduced model stops at the conference record, here as in the wild-card race.
                        continue;
                    }

                    // 3-club H2H-escape (`swp1` & `swp2`): if `i` swept `team` (either already in `base` or via `g0` loss),
                    // `team` MUST either beat `i` strictly on `ConferenceRecord` (`c_gt0`), OR:
                    //   - (`swp1`) have another division winner `j` (`!swept_by(j, team)`) with `conf(j) >= conf(team)`, AND
                    //   - (`swp2`) have another division winner `z` (`!already_swept_by(i, z)`) with `conf(z) >= conf(team)`
                    //     so `i` does not win positive `HeadToHeadSweep` (e.g. `BUF` sweeping both `HOU` and `KC`!)!
                    if swept_t || swept_on_loss.is_some() {
                        let mut esc_swp1 = vec![(dw, false), (c_gt0, true)];
                        if !swept_t
                            && let Some(not_loss_lit) = swept_on_loss
                        {
                            esc_swp1.push(not_loss_lit);
                        }
                        for (m, cols_m) in rescuer_cols.iter().enumerate() {
                            if m != idx_div {
                                for &col_jm in cols_m {
                                    esc_swp1.push((col_jm, true));
                                }
                            }
                        }
                        self.model.add_clause(&esc_swp1);

                        let d_i = self.idx.div_of[i];
                        let mut esc_swp2 = vec![(dw, false), (c_gt0, true)];
                        if !swept_t
                            && let Some(not_loss_lit) = swept_on_loss
                        {
                            esc_swp2.push(not_loss_lit);
                        }
                        for &z in &all_dw_clubs {
                            if self.idx.div_of[z] != d_i && !self.already_swept_by(i, z) {
                                esc_swp2.push((dw_ceq_by_club[z].unwrap(), true));
                            }
                        }
                        self.model.add_clause(&esc_swp2);
                    }

                    // Seeding `CommonGames(4)` + `StrengthOfVictory` dominance rows against `dw[i]`!
                    let common2 = ClubSet(
                        self.idx.scheduled_opp_mask[self.team] & self.idx.scheduled_opp_mask[i],
                    );
                    let (cm_t, cmd_t) = self.common_expr(self.team, common2);
                    let (cm_i, cmd_i) = self.common_expr(i, common2);

                    let mut sov_base_cl = vec![(dw, false), (c_gt0, true)];
                    let mut cm2_gt_opt = None;
                    if cmd_t >= 8 && cmd_i >= 8 {
                        let cmdiff2 = MipExpr::cross_diff(&cm_t, cmd_i, &cm_i, cmd_t);
                        if !swept_t {
                            let cm2_ge = self.ge_col(&cmdiff2, 0);
                            let mut cl_cm2 =
                                vec![(dw, false), (c_gt0, true), (cm2_ge, true)];
                            cl_cm2.extend_from_slice(&other_dw_ceq);
                            if let Some(esc) = opt_win_esc {
                                cl_cm2.push(esc);
                            }
                            self.model.add_clause(&cl_cm2);

                            cm2_gt_opt = Some(self.ge_col(&cmdiff2, 1));
                        }
                        let mut common3_z: Vec<usize> = Vec::new();
                        for &z in &all_dw_clubs {
                            if self.idx.div_of[z] != d_cur {
                                let common3 = ClubSet(common2.0 & self.idx.scheduled_opp_mask[z]);
                                let (ct3, dt3) = self.common_expr(self.team, common3);
                                let (ci3, di3) = self.common_expr(i, common3);
                                let (_, dz3) = self.common_expr(z, common3);
                                if dt3 >= 8 && di3 >= 8 && dz3 >= 8 {
                                    common3_z.push(z);
                                    let cmdiff3 = MipExpr::cross_diff(&ct3, di3, &ci3, dt3);
                                    let cm3_gt = self.ge_col(&cmdiff3, 1);
                                    let ceq_z = dw_ceq_by_club[z].unwrap();
                                    let esc3 = self.model.add_binary_var();
                                    self.model.add_clause(&[(esc3, false), (ceq_z, true)]);
                                    self.model.add_clause(&[(esc3, false), (cm3_gt, true)]);
                                    self.model.add_clause(&[
                                        (ceq_z, false),
                                        (cm3_gt, false),
                                        (esc3, true),
                                    ]);
                                    sov_base_cl.push((esc3, true));
                                }
                            }
                        }
                        for a_idx in 0..common3_z.len() {
                            let z1 = common3_z[a_idx];
                            for &z2 in &common3_z[(a_idx + 1)..] {
                                if self.idx.div_of[z1] == self.idx.div_of[z2] {
                                    continue;
                                }
                                let common4 = ClubSet(
                                    common2.0
                                        & self.idx.scheduled_opp_mask[z1]
                                        & self.idx.scheduled_opp_mask[z2],
                                );
                                if [self.team, i, z1, z2]
                                    .into_iter()
                                    .all(|c| self.common_expr(c, common4).1 >= 8)
                                {
                                    let cz1 = dw_ceq_by_club[z1].unwrap();
                                    let cz2 = dw_ceq_by_club[z2].unwrap();
                                    let both4 = self.model.add_binary_var();
                                    self.model.add_clause(&[(both4, false), (cz1, true)]);
                                    self.model.add_clause(&[(both4, false), (cz2, true)]);
                                    self.model
                                        .add_clause(&[(cz1, false), (cz2, false), (both4, true)]);
                                    sov_base_cl.push((both4, true));
                                }
                            }
                        }
                    }

                    let open_i_cnt = self.idx.team_games[i]
                        .iter()
                        .filter(|&&g| self.col_of_game[g].is_some())
                        .count() as i64;
                    let strict_rescuers_for_i = if swept_t || swept_on_loss.is_some() {
                        let not_sweeping_t: Vec<(usize, i32)> = all_dw_clubs
                            .iter()
                            .copied()
                            .filter_map(|z| {
                                if self.idx.div_of[z] != d_cur {
                                    resc_by_club[z].map(|rc| (z, rc))
                                } else {
                                    None
                                }
                            })
                            .collect();
                        let not_swept_by_i: Vec<(usize, i32)> = all_dw_clubs
                            .iter()
                            .copied()
                            .filter(|&z| {
                                self.idx.div_of[z] != d_cur && !self.already_swept_by(i, z)
                            })
                            .map(|z| (z, dw_ceq_by_club[z].unwrap()))
                            .collect();
                        vec![not_sweeping_t, not_swept_by_i]
                    } else {
                        Vec::new()
                    };

                    let gi = i64::from(self.idx.scheduled_games_count[i]);
                    for tc in &sov_cases {
                        if tc.open_result == OpenGameTeamResult::Win(i) {
                            continue;
                        }
                        if (tc.t_pts * gi) % g_t != 0 {
                            continue;
                        }
                        let most_i = (tc.t_pts * gi) / g_t;
                        let need_i = most_i - self.base.pct_num(i);
                        if need_i < 0 || need_i > 2 * open_i_cnt {
                            continue;
                        }
                        let swept_in_tc = swept_t
                            || (tc.open_result == OpenGameTeamResult::Loss(i)
                                && swept_on_loss.is_some());
                        let mut cl_case = sov_base_cl.clone();
                        if !swept_in_tc
                            && let Some(cm2_gt) = cm2_gt_opt
                        {
                            cl_case.push((cm2_gt, true));
                        }
                        if let Some(esc) = opt_win_esc
                            && tc.neg_guard.is_none()
                        {
                            cl_case.push(esc);
                        }
                        if let Some(ng) = tc.neg_guard {
                            cl_case.push(ng);
                        }
                        let strict_rescuers = if swept_in_tc {
                            strict_rescuers_for_i.clone()
                        } else {
                            Vec::new()
                        };
                        let spec = DeferredMccormickSov {
                            club: i,
                            need: need_i,
                            t_sov_var: tc.t_sov_var,
                            t_sov_var_expr: tc.t_sov_var_expr.clone(),
                            t_sov_den: tc.t_sov_den,
                            base_clause: cl_case,
                            team_outcome_filter: tc.outcome_filter,
                            strict_unless_rescuers: strict_rescuers.clone(),
                        };
                        if tc.outcome_filter.is_none()
                            && strict_rescuers.is_empty()
                            && (need_i <= 1 || need_i == 2 * open_i_cnt)
                        {
                            self.post_one_sov_spec(spec, false);
                        } else {
                            self.deferred_sov.push(spec);
                        }
                    }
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
        //    Wait: `cnt[r]` means `r` finishes ahead of `team` in wild-card / overall seeding; in `cegar.rs`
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

        // 2. Wild-Card `rep_i` + CommonGames(4) + McCormick `SOV` rows when `team` has 0 open games in `base`!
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

        let sov_cases = self.build_team_sov_cases();
        let g_t = i64::from(self.idx.scheduled_games_count[self.team]);
        let t_open_cnt = self.idx.team_games[self.team]
            .iter()
            .filter(|&&g| self.col_of_game[g].is_some())
            .count() as i64;
        let t_lo = self.base.pct_num(self.team);
        let t_hi = t_lo + 2 * t_open_cnt;

        // Per other division `d`: `uncounted_eq[i] <=> (eq0[i] && !cnt[i])`, `has_uncounted_eq[d]`,
        // `rep[i]` (unique `DivisionPruning` leader among `uncounted_eq` in `d`), and
        // `ceq[i] <=> (rep[i] && conf(i) >= conf(team))` — restricted to `level_capable` rivals!
        let mut div_ueq: Vec<(usize, Vec<usize>, Vec<i32>, Vec<i32>, Vec<i32>, i32)> = Vec::new();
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
                    if sov_cases.is_empty() {
                        hi * g_t >= t_lo * gi && lo * g_t <= t_hi * gi
                    } else {
                        sov_cases.iter().any(|tc| {
                            (tc.t_pts * gi) % g_t == 0 && {
                                let most = (tc.t_pts * gi) / g_t;
                                lo <= most && hi >= most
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
            let mut ceq_cols = Vec::with_capacity(in_d.len());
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

                let i_conf_den = 2 * i64::from(self.idx.scheduled_conf_games_count[i]);
                let ceq = if i_conf_den > 0 {
                    let i_ge_t_expr = MipExpr::cross_diff(
                        &self.conf_exprs[i],
                        t_conf_den,
                        &self.conf_exprs[self.team],
                        i_conf_den,
                    );
                    let i_ge_t = self.ge_col(&i_ge_t_expr, 0);
                    let c = self.model.add_binary_var();
                    self.model.add_clause(&[(c, false), (rep, true)]);
                    self.model.add_clause(&[(c, false), (i_ge_t, true)]);
                    self.model
                        .add_clause(&[(rep, false), (i_ge_t, false), (c, true)]);
                    c
                } else {
                    rep
                };
                ceq_cols.push(ceq);
            }
            self.model.add_clause(&cov);
            self.model.add_clause(&rep_cov);
            self.model.add_le(&rep_sum, 1);
            div_ueq.push((d, in_d, ueq_cols, rep_cols, ceq_cols, hueq));
        }

        let mut ceq_of_club = [None::<i32>; MAX_TEAMS];
        let mut all_pooled: Vec<usize> = Vec::new();
        for (_, in_d, _, _, ceq_cols, _) in &div_ueq {
            for (&c_idx, &ceq) in in_d.iter().zip(ceq_cols.iter()) {
                ceq_of_club[c_idx] = Some(ceq);
                all_pooled.push(c_idx);
            }
        }

        for idx_div in 0..div_ueq.len() {
            let (d_cur, in_d, ueq_cols, rep_cols, _, _) = div_ueq[idx_div].clone();
            let other_ceq: Vec<(i32, bool)> = all_pooled
                .iter()
                .copied()
                .filter(|&z| self.idx.div_of[z] != d_cur)
                .map(|z| (ceq_of_club[z].unwrap(), true))
                .collect();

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
                let Some((opt_win_esc, swept_on_loss)) = self.no_win_escape_guard(i) else {
                    continue;
                };
                let t_conf_ge = self.ge_col(&cdiff, 0);
                let t_conf_gt = self.ge_col(&cdiff, 1);
                let mut cl_cge = vec![(w_own, false), (rep, false), (t_conf_ge, true)];
                if let Some(esc) = opt_win_esc {
                    cl_cge.push(esc);
                }
                self.model.add_clause(&cl_cge);
                if self.reduced {
                    // The reduced model stops at the conference record.
                    continue;
                }

                // 3-club H2H-escape (`swp1` / `swp2`): if `i` swept `team`, `{team, i}` cannot
                // tie alone at `ConferenceRecord` — either `conf(team) > conf(i)` OR another division has
                // `ceq[z]` (`!already_swept_by(z, team)`) keeping the tie at >= 3 clubs!
                let swept_t = self.already_swept_by(i, self.team);
                if swept_t || swept_on_loss.is_some() {
                    let mut swp1 = vec![(w_own, false), (rep, false), (t_conf_gt, true)];
                    if !swept_t
                        && let Some(not_loss_lit) = swept_on_loss
                    {
                        swp1.push(not_loss_lit);
                    }
                    for &z in &all_pooled {
                        if self.idx.div_of[z] != d_cur && !self.already_swept_by(z, self.team) {
                            swp1.push((ceq_of_club[z].unwrap(), true));
                        }
                    }
                    self.model.add_clause(&swp1);

                    let mut swp2 = vec![(w_own, false), (rep, false), (t_conf_gt, true)];
                    if !swept_t
                        && let Some(not_loss_lit) = swept_on_loss
                    {
                        swp2.push(not_loss_lit);
                    }
                    for &z in &all_pooled {
                        if self.idx.div_of[z] != d_cur && !self.already_swept_by(i, z) {
                            swp2.push((ceq_of_club[z].unwrap(), true));
                        }
                    }
                    self.model.add_clause(&swp2);
                }

                let gi = i64::from(self.idx.scheduled_games_count[i]);
                let common2 =
                    ClubSet(self.idx.scheduled_opp_mask[self.team] & self.idx.scheduled_opp_mask[i]);
                let (cm_t, cmd_t) = self.common_expr(self.team, common2);
                let (cm_i, cmd_i) = self.common_expr(i, common2);

                let mut sov_base_cl = vec![(w_own, false), (rep, false), (t_conf_gt, true)];
                let mut cm2_gt_opt = None;
                if cmd_t >= 8 && cmd_i >= 8 {
                    let cmdiff2 = MipExpr::cross_diff(&cm_t, cmd_i, &cm_i, cmd_t);
                    if !swept_t {
                        let cm2_ge = self.ge_col(&cmdiff2, 0);
                        let mut cl_cm2 = vec![
                            (w_own, false),
                            (rep, false),
                            (t_conf_gt, true),
                            (cm2_ge, true),
                        ];
                        cl_cm2.extend_from_slice(&other_ceq);
                        if let Some(esc) = opt_win_esc {
                            cl_cm2.push(esc);
                        }
                        self.model.add_clause(&cl_cm2);

                        cm2_gt_opt = Some(self.ge_col(&cmdiff2, 1));
                    }
                    let mut common3_z: Vec<usize> = Vec::new();
                    for &z in &all_pooled {
                        if self.idx.div_of[z] == d_cur {
                            continue;
                        }
                        let common3 = ClubSet(common2.0 & self.idx.scheduled_opp_mask[z]);
                        let (ct3, dt3) = self.common_expr(self.team, common3);
                        let (ci3, di3) = self.common_expr(i, common3);
                        let (_, dz3) = self.common_expr(z, common3);
                        if dt3 < 8 || di3 < 8 || dz3 < 8 {
                            continue;
                        }
                        common3_z.push(z);
                        let cmdiff3 = MipExpr::cross_diff(&ct3, di3, &ci3, dt3);
                        let cm3_gt = self.ge_col(&cmdiff3, 1);
                        let ceq_z = ceq_of_club[z].unwrap();
                        let esc3 = self.model.add_binary_var();
                        self.model.add_clause(&[(esc3, false), (ceq_z, true)]);
                        self.model.add_clause(&[(esc3, false), (cm3_gt, true)]);
                        self.model
                            .add_clause(&[(ceq_z, false), (cm3_gt, false), (esc3, true)]);
                        sov_base_cl.push((esc3, true));
                    }
                    for a_idx in 0..common3_z.len() {
                        let z1 = common3_z[a_idx];
                        for &z2 in &common3_z[(a_idx + 1)..] {
                            if self.idx.div_of[z1] == self.idx.div_of[z2] {
                                continue;
                            }
                            let common4 = ClubSet(
                                common2.0
                                    & self.idx.scheduled_opp_mask[z1]
                                    & self.idx.scheduled_opp_mask[z2],
                            );
                            if [self.team, i, z1, z2]
                                .into_iter()
                                .all(|c| self.common_expr(c, common4).1 >= 8)
                            {
                                let cz1 = ceq_of_club[z1].unwrap();
                                let cz2 = ceq_of_club[z2].unwrap();
                                let both4 = self.model.add_binary_var();
                                self.model.add_clause(&[(both4, false), (cz1, true)]);
                                self.model.add_clause(&[(both4, false), (cz2, true)]);
                                self.model
                                    .add_clause(&[(cz1, false), (cz2, false), (both4, true)]);
                                sov_base_cl.push((both4, true));
                            }
                        }
                    }
                }

                // Pure-linear cases (`need <= 1`: 0 open wins possible; `need == 2*open`: all open games won)
                // add ZERO McCormick variables, so post them eagerly when `team` has 0 open games; defer
                // bilinear `2 <= need < 2*open` until a candidate actually fails at `StrengthOfVictory`!
                let open_i_cnt = self.idx.team_games[i]
                    .iter()
                    .filter(|&&g| self.col_of_game[g].is_some())
                    .count() as i64;
                for tc in &sov_cases {
                    if tc.open_result == OpenGameTeamResult::Win(i) {
                        continue;
                    }
                    if (tc.t_pts * gi) % g_t != 0 {
                        continue;
                    }
                    let most_i = (tc.t_pts * gi) / g_t;
                    let need_i = most_i - self.base.pct_num(i);
                    if need_i < 0 || need_i > 2 * open_i_cnt {
                        continue;
                    }
                    let swept_in_tc = swept_t
                        || (tc.open_result == OpenGameTeamResult::Loss(i)
                            && swept_on_loss.is_some());
                    let mut cl_case = sov_base_cl.clone();
                    if !swept_in_tc
                        && let Some(cm2_gt) = cm2_gt_opt
                    {
                        cl_case.push((cm2_gt, true));
                    }
                    if let Some(esc) = opt_win_esc
                        && tc.neg_guard.is_none()
                    {
                        cl_case.push(esc);
                    }
                    if let Some(ng) = tc.neg_guard {
                        cl_case.push(ng);
                    }
                    let spec = DeferredMccormickSov {
                        club: i,
                        need: need_i,
                        t_sov_var: tc.t_sov_var,
                        t_sov_var_expr: tc.t_sov_var_expr.clone(),
                        t_sov_den: tc.t_sov_den,
                        base_clause: cl_case,
                        team_outcome_filter: tc.outcome_filter,
                        strict_unless_rescuers: Vec::new(),
                    };
                    if tc.outcome_filter.is_none() && (need_i <= 1 || need_i == 2 * open_i_cnt) {
                        self.post_one_sov_spec(spec, false);
                    } else {
                        self.deferred_sov.push(spec);
                    }
                }
            }
        }
    }

    fn build_team_sov_cases(&mut self) -> Vec<TeamSovCase> {
        let team_open: Vec<usize> = self.idx.team_games[self.team]
            .iter()
            .copied()
            .filter(|&g| self.col_of_game[g].is_some())
            .collect();
        if team_open.len() > 1 {
            return Vec::new();
        }

        let mut base_sov_expr = MipExpr::constant(0);
        let mut base_sov_den = 0i64;
        for &g in &self.idx.team_games[self.team] {
            if self.col_of_game[g].is_some() {
                continue;
            }
            let won = (self.idx.home[g] == self.team && self.base.result[g] == Outcome::HomeWin)
                || (self.idx.away[g] == self.team && self.base.result[g] == Outcome::AwayWin);
            if won {
                let opp = self.idx.opponent(g, self.team);
                base_sov_expr.add_scaled(&self.pts_exprs[opp], 1);
                base_sov_den += 2 * i64::from(self.idx.scheduled_games_count[opp]);
            }
        }

        let t_base_pts = self.base.pct_num(self.team);
        let mut make_var = |expr: &MipExpr| -> (i32, MipExpr) {
            let (lo, hi) = expr.bounds(&self.model.col_int_bounds);
            let v = self.model.add_int_var(lo, hi);
            let mut eq = expr.clone();
            eq.add_term(v, -1);
            self.model.add_eq(&eq, 0);
            (v, MipExpr::var(v, 1))
        };

        if team_open.is_empty() {
            if base_sov_den == 0 {
                return Vec::new();
            }
            let (v, ve) = make_var(&base_sov_expr);
            return vec![TeamSovCase {
                t_pts: t_base_pts,
                t_sov_var: v,
                t_sov_var_expr: ve,
                t_sov_den: base_sov_den,
                neg_guard: None,
                outcome_filter: None,
                open_result: OpenGameTeamResult::NoOpenGame,
            }];
        }

        let g0 = team_open[0];
        let gk = self.col_of_game[g0].unwrap();
        let opp0 = self.idx.opponent(g0, self.team);
        let is_home = self.idx.home[g0] == self.team;

        let mut out = Vec::with_capacity(3);
        if base_sov_den > 0 {
            let (v_base, ve_base) = make_var(&base_sov_expr);
            // Case 1: `team` loses `g0` (`0` pts for `team`)
            let (loss_neg_guard, loss_hp) = if is_home {
                // home loss <=> wha == 0 -> neg_guard is (wha, true)
                ((self.wha_cols[gk], true), 0)
            } else {
                // away loss <=> wh == 1 -> neg_guard is (wh, false)
                ((self.wh_cols[gk], false), 2)
            };
            out.push(TeamSovCase {
                t_pts: t_base_pts,
                t_sov_var: v_base,
                t_sov_var_expr: ve_base.clone(),
                t_sov_den: base_sov_den,
                neg_guard: Some(loss_neg_guard),
                outcome_filter: Some((gk, loss_hp)),
                open_result: OpenGameTeamResult::Loss(opp0),
            });

            // Case 2: `team` ties `g0` (`1` pt for `team`)
            out.push(TeamSovCase {
                t_pts: t_base_pts + 1,
                t_sov_var: v_base,
                t_sov_var_expr: ve_base,
                t_sov_den: base_sov_den,
                neg_guard: Some((self.wt_cols[gk], false)),
                outcome_filter: Some((gk, 1)),
                open_result: OpenGameTeamResult::Tie(opp0),
            });
        }

        // Case 3: `team` wins `g0` (`2` pts for `team`, beats `opp0`)
        let mut win_sov_expr = base_sov_expr;
        win_sov_expr.add_scaled(&self.pts_exprs[opp0], 1);
        let win_sov_den = base_sov_den + 2 * i64::from(self.idx.scheduled_games_count[opp0]);
        if win_sov_den > 0 {
            let (v_win, ve_win) = make_var(&win_sov_expr);
            let (win_neg_guard, win_hp) = if is_home {
                // home win <=> wh == 1 -> neg_guard is (wh, false)
                ((self.wh_cols[gk], false), 2)
            } else {
                // away win <=> wha == 0 -> neg_guard is (wha, true)
                ((self.wha_cols[gk], true), 0)
            };
            out.push(TeamSovCase {
                t_pts: t_base_pts + 2,
                t_sov_var: v_win,
                t_sov_var_expr: ve_win,
                t_sov_den: win_sov_den,
                neg_guard: Some(win_neg_guard),
                outcome_filter: Some((gk, win_hp)),
                open_result: OpenGameTeamResult::Win(opp0),
            });
        }

        out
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

    fn flush_deferred_sov(&mut self, vals: &[i32], sov_clubs: ClubSet) {
        if !self.enable_mccormick || self.deferred_sov.is_empty() {
            return;
        }
        let all_specs = std::mem::take(&mut self.deferred_sov);
        let mut to_flush = Vec::new();
        for spec in all_specs {
            let club_in_step = sov_clubs.contains(spec.club);
            let outcome_matches = spec
                .team_outcome_filter
                .is_none_or(|(gk, req_hp)| vals[gk] == req_hp);
            if club_in_step && outcome_matches {
                to_flush.push(spec);
            } else {
                self.deferred_sov.push(spec);
            }
        }
        if to_flush.is_empty() {
            return;
        }
        self.used_sov = true;

        for spec in to_flush {
            for p2 in self.post_one_sov_spec(spec, true) {
                self.active_strict_sov.push(p2);
            }
        }

        // Re-emit tightened strict-tie escape clauses using all currently flushed `sov_ge_team_cache` entries!
        let snapshot = self.active_strict_sov.clone();
        for (base_cl, sov_gt_col, t_sov_var, rescuers) in snapshot {
            let mut cl = base_cl;
            cl.push((self.sov_gate_col, true));
            cl.push((sov_gt_col, true));
            for (z, ceq_z) in rescuers {
                if let Some(&z_sov_ge_t) = self.sov_ge_team_cache.get(&(z, t_sov_var)) {
                    let both = self.model.add_binary_var();
                    self.model.add_clause(&[(both, false), (ceq_z, true)]);
                    self.model.add_clause(&[(both, false), (z_sov_ge_t, true)]);
                    cl.push((both, true));
                } else {
                    cl.push((ceq_z, true));
                }
            }
            self.model.add_clause(&cl);
        }
    }

    fn cached_mccormick(&mut self, wb: i32, key_id: i32, expr: &MipExpr) -> MipExpr {
        if let Some(cached) = self.mccormick_cache.get(&(wb, key_id)) {
            return cached.clone();
        }
        let prod = self.model.add_mccormick_product(wb, expr);
        self.mccormick_cache.insert((wb, key_id), prod.clone());
        prod
    }

    #[allow(clippy::type_complexity)]
    fn post_one_sov_spec(
        &mut self,
        spec: DeferredMccormickSov,
        gated: bool,
    ) -> Vec<(Vec<(i32, bool)>, i32, i32, Vec<(usize, i32)>)> {
        self.used_sov = true;
        let i = spec.club;
        let mut fixed_i_expr = MipExpr::constant(0);
        let mut fixed_i_den = 0i64;
        let mut open_games_i: Vec<usize> = Vec::new();
        for &g in &self.idx.team_games[i] {
            if self.col_of_game[g].is_some() {
                open_games_i.push(g);
            } else {
                let i_won = (self.idx.home[g] == i && self.base.result[g] == Outcome::HomeWin)
                    || (self.idx.away[g] == i && self.base.result[g] == Outcome::AwayWin);
                if i_won {
                    let opp = self.idx.opponent(g, i);
                    fixed_i_expr.add_scaled(&self.pts_exprs[opp], 1);
                    fixed_i_den += 2 * i64::from(self.idx.scheduled_games_count[opp]);
                }
            }
        }

        let mut factor = spec.t_sov_den;
        if fixed_i_den > 0 {
            factor = gcd_i64(factor, fixed_i_den);
        }
        for &g in &open_games_i {
            let opp = self.idx.opponent(g, i);
            factor = gcd_i64(factor, 2 * i64::from(self.idx.scheduled_games_count[opp]));
        }
        factor = factor.max(1);
        let dt = spec.t_sov_den / factor;
        let di = fixed_i_den / factor;

        let mut sov_diff = MipExpr::constant(0);
        sov_diff.add_scaled(&fixed_i_expr, dt);
        sov_diff.add_scaled(&spec.t_sov_var_expr, -di);

        let open_len = open_games_i.len() as i64;
        if open_len > 0 && spec.need >= 2 {
            if spec.need == 2 * open_len {
                // Every open game of `i` must be won when `eq0[i] == 1`: 100% linear!
                for &g in &open_games_i {
                    let opp = self.idx.opponent(g, i);
                    let so = (2 * i64::from(self.idx.scheduled_games_count[opp])) / factor;
                    sov_diff.add_scaled(&self.pts_exprs[opp], dt);
                    sov_diff.add_scaled(&spec.t_sov_var_expr, -so);
                }
            } else {
                let s0 = 2 * i64::from(
                    self.idx.scheduled_games_count[self.idx.opponent(open_games_i[0], i)],
                );
                let fixed_den = spec.need == 2 * open_len - 1
                    && open_games_i.iter().all(|&g| {
                        2 * i64::from(self.idx.scheduled_games_count[self.idx.opponent(g, i)])
                            == s0
                    });
                if fixed_den {
                    let extra = ((open_len - 1) * s0) / factor;
                    sov_diff.add_scaled(&spec.t_sov_var_expr, -extra);
                }
                for &g in &open_games_i {
                    let opp = self.idx.opponent(g, i);
                    let gk = self.col_of_game[g].unwrap();
                    let wb = if self.idx.home[g] == i {
                        self.wh_cols[gk]
                    } else if let Some(cached_wa) = self.mccormick_cache.get(&(self.wha_cols[gk], -1)) {
                        cached_wa.terms[0].0
                    } else {
                        let wa = self.model.add_binary_var();
                        let mut s = MipExpr::var(wa, 1);
                        s.add_term(self.wha_cols[gk], 1);
                        self.model.add_eq(&s, 1);
                        self.mccormick_cache
                            .insert((self.wha_cols[gk], -1), MipExpr::var(wa, 1));
                        wa
                    };
                    let opp_expr = self.pts_exprs[opp].clone();
                    let z_opp = self.cached_mccormick(wb, opp as i32, &opp_expr);
                    sov_diff.add_scaled(&z_opp, dt);
                    if !fixed_den {
                        let so = (2 * i64::from(self.idx.scheduled_games_count[opp])) / factor;
                        let q_t = self.cached_mccormick(
                            wb,
                            10_000 + spec.t_sov_var,
                            &spec.t_sov_var_expr,
                        );
                        sov_diff.add_scaled(&q_t, -so);
                    }
                }
            }
        }

        let i_sov_ge_t = self.imply_ge_col(&sov_diff, 0);
        self.sov_ge_team_cache
            .insert((i, spec.t_sov_var), i_sov_ge_t);

        let sov_ok = self.imply_ge_col(&sov_diff.negated(), 0);
        let mut cl = spec.base_clause.clone();
        if gated {
            cl.push((self.sov_gate_col, true));
        }
        cl.push((sov_ok, true));
        self.model.add_clause(&cl);

        if !spec.strict_unless_rescuers.is_empty() {
            let sov_gt = self.imply_ge_col(&sov_diff.negated(), 1);
            spec.strict_unless_rescuers
                .into_iter()
                .map(|r_list| (spec.base_clause.clone(), sov_gt, spec.t_sov_var, r_list))
                .collect()
        } else {
            Vec::new()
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
            self.effort += self.model.effort_used - before + SOLVE_CHARGE;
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
                    // A candidate that fails at strength of victory or of schedule may hold once the games that
                    // touch neither the team nor its level rivals are turned its way; that is tried before the
                    // model is corrected.
                    let step = |id: StepId| trace.iter().any(|d| d.step == DecisionKind::Step(id));
                    let at_strength = step(StepId::StrengthOfVictory) || step(StepId::StrengthOfSchedule);
                    if at_strength && self.try_polish_sov_candidate(way, &trace) {
                        break Turn::Possible(self.scratch.result.clone());
                    }
                    if at_strength {
                        self.used_sov = true;
                    }
                    // Progress: this assignment of the open games is not a counterexample and cannot come back.
                    let rejected = self.assignment_lits(&vals);
                    self.model.add_clause(&rejected);
                    if !self.exact_corrections {
                        self.learn_rejection_cut(&vals, &trace, 0);
                    }
                    self.total_cuts_added += 1;
                }
            }
        };
        self.reset_cube_bounds();
        turn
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

    pub fn set_verify_presolve_off(&mut self, verify: bool) {
        self.model.verify_presolve_off = verify;
        if verify && self.model.verify_grace_secs < 2.0 {
            self.model.verify_grace_secs = 2.0;
        }
    }

    pub fn verifies_presolve_off(&self) -> bool {
        self.model.verify_presolve_off
    }

    pub fn solve_cube(&mut self, cube: &[u8], timeout: Option<Duration>) -> CegarAnswer {
        self.solve_cube_internal(cube, None, None, timeout)
    }

    pub fn solve_cube_capped(
        &mut self,
        cube: &[u8],
        max_cuts: Option<usize>,
        timeout: Option<Duration>,
    ) -> CegarAnswer {
        self.solve_cube_internal(cube, None, max_cuts, timeout)
    }

    /// Solves `cube` together with an optional gated SOV half-win constraint:
    /// `sov_constraint = Some((&[(open_col_k, favor_home)], min_half_wins, max_half_wins))`.
    pub fn solve_cube_with_sov_bounds(
        &mut self,
        cube: &[u8],
        sov_games: &[(usize, bool)],
        min_half_wins: Option<i64>,
        max_half_wins: Option<i64>,
        timeout: Option<Duration>,
    ) -> CegarAnswer {
        if sov_games.is_empty() || (min_half_wins.is_none() && max_half_wins.is_none()) {
            return self.solve_cube_internal(cube, None, None, timeout);
        }
        let mut expr = MipExpr::constant(0);
        for &(k, favor_home) in sov_games {
            if favor_home {
                expr.add_term(self.wh_cols[k], 2);
                expr.add_term(self.wt_cols[k], 1);
            } else {
                expr.add_constant(2);
                expr.add_term(self.wh_cols[k], -2);
                expr.add_term(self.wt_cols[k], -1);
            }
        }
        let max_poss = 2 * (sov_games.len() as i64) + 4;
        let gate = self.model.add_binary_var();
        self.model.set_temp_col_bounds(gate, 0, 0); // active!
        if let Some(lb) = min_half_wins {
            let mut r = expr.clone();
            r.add_term(gate, max_poss);
            self.model.add_ge(&r, lb);
        }
        if let Some(ub) = max_half_wins {
            let mut r = expr;
            r.add_term(gate, -max_poss);
            self.model.add_le(&r, ub);
        }
        let ans = self.solve_cube_internal(cube, Some(gate), None, timeout);
        self.model.set_temp_col_bounds(gate, 1, 1); // permanently relax!
        ans
    }

    fn solve_cube_internal(
        &mut self,
        cube: &[u8],
        extra_gate: Option<i32>,
        max_cuts: Option<usize>,
        timeout: Option<Duration>,
    ) -> CegarAnswer {
        for (v, &m) in cube.iter().enumerate() {
            if (m & MASK_ANY) == 0 {
                let mut core_cube = vec![MASK_ANY; self.week_games.len()];
                core_cube[v] = 0;
                return CegarAnswer::Unsat {
                    core_cube,
                    cegar_cuts: 0,
                };
            }
            if self.week_col[v].is_none() {
                let played_bit = match self.base.result[self.week_games[v]] {
                    Outcome::HomeWin => MASK_HOME,
                    Outcome::AwayWin => MASK_AWAY,
                    Outcome::Tie => MASK_TIE,
                    Outcome::Unplayed => MASK_ANY,
                };
                if (m & played_bit) == 0 {
                    let mut core_cube = vec![MASK_ANY; self.week_games.len()];
                    core_cube[v] = m;
                    return CegarAnswer::Unsat {
                        core_cube,
                        cegar_cuts: 0,
                    };
                }
            }
        }

        self.apply_cube_bounds(cube);

        let started = Instant::now();
        let prev_grace = self.model.verify_grace_secs;
        if self.model.verify_presolve_off
            && let Some(lim) = timeout
        {
            self.model.verify_grace_secs = lim.as_secs_f64().min(prev_grace);
        }
        let mut cuts_here = 0usize;
        let mut sov_cuts_here = 0usize;
        let mut vals = vec![0i32; self.open_games.len()];
        let mut trace_buf: Vec<StepDecision> = Vec::new();

        let answer = loop {
            if max_cuts.is_some_and(|cap| cuts_here >= cap) {
                break CegarAnswer::Unknown;
            }
            let rem_secs = match timeout {
                Some(lim) => {
                    let el = started.elapsed();
                    if el >= lim {
                        break CegarAnswer::Unknown;
                    }
                    (lim - el).as_secs_f64()
                }
                None => 60.0,
            };
            let mut pinned_k: Vec<(usize, (i64, i64), (i64, i64), (i64, i64))> = Vec::new();
            if self.model.verify_presolve_off {
                for k in 0..self.open_games.len() {
                    let wh = self.wh_cols[k];
                    let wt = self.wt_cols[k];
                    let wha = self.wha_cols[k];
                    if self.model.col_in_rows[wh as usize] <= 1
                        && self.model.col_in_rows[wt as usize] <= 1
                        && self.model.col_in_rows[wha as usize] <= 1
                    {
                        let bh = self.model.solve_bounds(wh);
                        let bt = self.model.solve_bounds(wt);
                        let bha = self.model.solve_bounds(wha);
                        if bh.0 != bh.1 || bt.0 != bt.1 || bha.0 != bha.1 {
                            // Put back after the solve: the bounds that were asked for.
                            pinned_k.push((
                                k,
                                self.model.temp_col_bounds(wh),
                                self.model.temp_col_bounds(wt),
                                self.model.temp_col_bounds(wha),
                            ));
                            let (vh, vt, vha) = if bh.1 >= 1 && bt.0 <= 0 && bha.1 >= 1 {
                                (1, 0, 1)
                            } else if bh.0 <= 0 && bt.0 <= 0 && bha.0 <= 0 {
                                (0, 0, 0)
                            } else {
                                (0, 1, 1)
                            };
                            self.model.set_temp_col_bounds(wh, vh, vh);
                            self.model.set_temp_col_bounds(wt, vt, vt);
                            self.model.set_temp_col_bounds(wha, vha, vha);
                        }
                    }
                }
            }
            let res = self.model.solve_timed(rem_secs, &mut self.sol_buf);
            for (k, bh, bt, bha) in pinned_k {
                self.model
                    .set_temp_col_bounds(self.wh_cols[k], bh.0, bh.1);
                self.model
                    .set_temp_col_bounds(self.wt_cols[k], bt.0, bt.1);
                self.model
                    .set_temp_col_bounds(self.wha_cols[k], bha.0, bha.1);
            }
            match res {
                SolveResult::Infeasible => {
                    let mut core_cube = cube.to_vec();
                    for (v, &opt_k) in self.week_col.iter().enumerate() {
                        match opt_k {
                            None => {
                                if self.base.result[self.week_games[v]] == Outcome::Unplayed {
                                    core_cube[v] = MASK_ANY;
                                }
                            }
                            Some(k) => {
                                if self.model.col_in_rows[self.wh_cols[k] as usize] <= 1
                                    && self.model.col_in_rows[self.wt_cols[k] as usize] <= 1
                                    && self.model.col_in_rows[self.wha_cols[k] as usize] <= 1
                                {
                                    core_cube[v] = MASK_ANY;
                                }
                            }
                        }
                    }
                    break CegarAnswer::Unsat {
                        core_cube,
                        cegar_cuts: cuts_here,
                    };
                }
                SolveResult::Unknown => break CegarAnswer::Unknown,
                SolveResult::Feasible => {
                    self.scratch.copy_from(&self.base);
                    for (k, &g) in self.open_games.iter().enumerate() {
                        let wh = self.sol_buf[self.wh_cols[k] as usize] as i32;
                        let wt = self.sol_buf[self.wt_cols[k] as usize] as i32;
                        let hp = (2 * wh + wt).clamp(0, 2);
                        vals[k] = hp;
                        self.scratch
                            .apply(self.idx, g, Outcome::from_home_points(hp as u8), None);
                    }
                    trace_buf.clear();
                    let ok = verify_completion(
                        self.idx,
                        &self.scratch,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        false,
                        Some(&mut trace_buf),
                    );
                    if ok {
                        break CegarAnswer::Sat {
                            witness_results: self.scratch.result.clone(),
                            cegar_cuts: cuts_here,
                        };
                    }

                    // Before activating McCormick SOV or adding a cut: if `self.scratch` reached `StrengthOfVictory`
                    // or `StrengthOfSchedule`, polish free non-tied open games in microseconds to maximize SOV/SOS!
                    let hit_sov = trace_buf
                        .iter()
                        .any(|d| d.step == DecisionKind::Step(StepId::StrengthOfVictory));
                    let hit_sov_or_sos = hit_sov
                        || trace_buf
                            .iter()
                            .any(|d| d.step == DecisionKind::Step(StepId::StrengthOfSchedule));
                    if extra_gate.is_none()
                        && hit_sov_or_sos
                        && self.try_polish_sov_candidate(cube, &trace_buf)
                    {
                        break CegarAnswer::Sat {
                            witness_results: self.scratch.result.clone(),
                            cegar_cuts: cuts_here,
                        };
                    }
                    if hit_sov_or_sos {
                        self.used_sov = true;
                    }
                    // Progress: whatever the correction row covers, this assignment of the open games is not a
                    // counterexample and cannot be proposed again, at once or after others.
                    let rejected = self.assignment_lits(&vals);
                    self.model.add_clause(&rejected);
                    if !self.enable_mccormick && self.want_make && hit_sov {
                        sov_cuts_here += 1;
                        if sov_cuts_here >= 8 && max_cuts.is_some() {
                            break CegarAnswer::Unknown;
                        }
                    }

                    self.learn_rejection_cut(&vals, &trace_buf, cuts_here);
                    cuts_here += 1;
                    self.total_cuts_added += 1;
                }
            }
        };

        self.model.verify_grace_secs = prev_grace;
        self.reset_cube_bounds();
        answer
    }

    /// Fast in-memory SOV/SOS polisher: tilts open games whose endpoints stay strictly away from `team`'s
    /// record (`< team` vs `> team` invariant preserved, so H2H/Div/Conf/Common of all tied clubs stay untouched!)
    /// to maximize `team`'s SOV/SOS against the tied rivals, certifying any hit via `verify_completion`.
    fn try_polish_sov_candidate(&mut self, cube: &[u8], trace: &[StepDecision]) -> bool {
        let g_t = i64::from(self.idx.scheduled_games_count[self.team]);
        if g_t == 0 {
            return false;
        }
        let t_pts = self.scratch.pct_num(self.team);
        let conf = self.idx.conf_of[self.team];
        let own_div = self.idx.div_of[self.team];

        let mut allowed_of_open = vec![MASK_ANY; self.open_games.len()];
        for (v, &m) in cube.iter().enumerate() {
            if let Some(k) = self.week_col[v] {
                allowed_of_open[k] = m & MASK_ANY;
            }
        }

        // Target ONLY the rivals that actually entered a `StrengthOfVictory` / `StrengthOfSchedule` step in `trace`!
        let mut active_set = ClubSet::EMPTY;
        for dec in trace {
            if matches!(
                dec.step,
                DecisionKind::Step(StepId::StrengthOfVictory | StepId::StrengthOfSchedule)
            ) {
                for c in dec.clubs.iter() {
                    if c != self.team {
                        active_set.insert(c);
                    }
                }
            }
        }
        let mut tied_rivals: Vec<usize> = if active_set.is_empty() {
            self.rivals
                .iter()
                .copied()
                .filter(|&r| {
                    let g_r = i64::from(self.idx.scheduled_games_count[r]);
                    self.scratch.pct_num(r) * g_t == t_pts * g_r
                })
                .collect()
        } else {
            active_set.iter().collect()
        };
        if tied_rivals.is_empty() {
            return false;
        }

        let sov_score = |st: &SeasonState, tr: &[usize]| -> i64 {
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
            let (tn, td) = ratio(self.team);
            if self.want_make {
                let mut worst = i64::MAX;
                let mut sum = 0i64;
                let mut swept_tied_at_zero = false;
                let mut closest_rescuer_abs = i64::MAX;
                for &r in tr {
                    let (rn, rd) = ratio(r);
                    let diff = (tn * rd - rn * td) / g_t;
                    worst = worst.min(diff);
                    sum += diff;
                    let r_beat_t = st.h2h_w[r * MAX_TEAMS + self.team] > 0
                        && st.h2h_w[self.team * MAX_TEAMS + r] == 0;
                    if r_beat_t && diff <= 0 {
                        swept_tied_at_zero = true;
                    } else if !r_beat_t {
                        closest_rescuer_abs = closest_rescuer_abs.min(diff.abs());
                    }
                }
                let rescuer_pen = if swept_tied_at_zero && closest_rescuer_abs < i64::MAX {
                    -200 * closest_rescuer_abs
                } else {
                    0
                };
                120 * worst + 6 * sum + rescuer_pen
            } else {
                let mut best = i64::MIN;
                let mut sum = 0i64;
                for &r in tr {
                    let (rn, rd) = ratio(r);
                    let diff = (rn * td - tn * rd) / g_t;
                    best = best.max(diff);
                    sum += diff;
                }
                120 * best + 6 * sum
            }
        };

        let mut rel_mask = self.scratch.beaten_mask[self.team];
        for &r in &tied_rivals {
            rel_mask |= self.scratch.beaten_mask[r];
        }

        let mut candidate = self.scratch.clone();
        if self.want_make && self.target != ClinchTarget::Division {
            let mut free_open = vec![false; self.idx.game_ids.len()];
            for (k, &g) in self.open_games.iter().enumerate() {
                if allowed_of_open[k] == MASK_ANY
                    && self.idx.home[g] != self.team
                    && self.idx.away[g] != self.team
                {
                    free_open[g] = true;
                }
            }
            let mut check_trace = Vec::new();
            for &d in &self.idx.divs_of_conf[conf] {
                if d == own_div {
                    continue;
                }
                let mut div_mask = 0u64;
                for c in self.idx.div_teams[d].iter() {
                    let g_c = i64::from(self.idx.scheduled_games_count[c]);
                    if candidate.pct_num(c) * g_t >= t_pts * g_c {
                        div_mask |= 1u64 << c;
                    }
                }
                if div_mask == 0 {
                    continue;
                }
                let mut trial = candidate.clone();
                let mut drained_all = true;
                for _it in 0..12 {
                    let Some(r0) = ClubSet(div_mask).iter().find(|&c| {
                        let g_c = i64::from(self.idx.scheduled_games_count[c]);
                        trial.pct_num(c) * g_t >= t_pts * g_c
                    }) else {
                        break;
                    };
                    let mut visited: u64 = (1u64 << r0) | (1u64 << self.team);
                    let mut queue = [0usize; MAX_TEAMS];
                    let (mut qh, mut qt) = (0usize, 1usize);
                    queue[0] = r0;
                    let mut pu = [0usize; MAX_TEAMS];
                    let mut pg = [0usize; MAX_TEAMS];
                    let mut po = [Outcome::HomeWin; MAX_TEAMS];
                    let mut sink: Option<usize> = None;
                    'cbfs: while qh < qt {
                        let u = queue[qh];
                        qh += 1;
                        for &g in &self.idx.team_games[u] {
                            if !free_open[g] {
                                continue;
                            }
                            let v = self.idx.opponent(g, u);
                            if (visited & (1u64 << v)) != 0 {
                                continue;
                            }
                            let u_home = self.idx.home[g] == u;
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
                            let v_sink = self.idx.conf_of[v] != conf
                                || (trial.pct_num(v) + i64::from(u_pts)) * g_t
                                    < t_pts * i64::from(self.idx.scheduled_games_count[v]);
                            pu[v] = u;
                            pg[v] = g;
                            po[v] = new_out;
                            visited |= 1u64 << v;
                            if v_sink {
                                sink = Some(v);
                                break 'cbfs;
                            }
                            if u_pts == 2 {
                                queue[qt] = v;
                                qt += 1;
                            }
                        }
                    }
                    let Some(mut cur) = sink else {
                        drained_all = false;
                        break;
                    };
                    while cur != r0 {
                        let g = pg[cur];
                        trial.unapply(self.idx, g);
                        trial.apply(self.idx, g, po[cur], None);
                        cur = pu[cur];
                    }
                }
                if drained_all
                    && ClubSet(div_mask).iter().all(|c| {
                        let g_c = i64::from(self.idx.scheduled_games_count[c]);
                        trial.pct_num(c) * g_t < t_pts * g_c
                    })
                {
                    check_trace.clear();
                    if verify_completion(
                        self.idx,
                        &trial,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        false,
                        Some(&mut check_trace),
                    ) {
                        self.scratch = trial;
                        return true;
                    }
                    // ONLY keep `trial` if `self.team` STILL reaches `StrengthOfVictory` / `StrengthOfSchedule`
                    // (never clobber a necessary `7-5` conference-record rescuer like `KC`!)!
                    let mut new_active = ClubSet::EMPTY;
                    for dec in &check_trace {
                        if dec.clubs.contains(self.team)
                            && matches!(
                                dec.step,
                                DecisionKind::Step(
                                    StepId::StrengthOfVictory | StepId::StrengthOfSchedule
                                )
                            )
                        {
                            for c in dec.clubs.iter() {
                                if c != self.team {
                                    new_active.insert(c);
                                }
                            }
                        }
                    }
                    if !new_active.is_empty() {
                        candidate = trial;
                        active_set = new_active;
                        tied_rivals = active_set.iter().collect();
                    }
                }
            }
        }
        let is_rival_fixed_rel = |c: usize, old_pts: i64, new_pts: i64| -> bool {
            if c == self.team {
                return false;
            }
            if self.idx.conf_of[c] != conf
                || (self.target == ClinchTarget::Division && self.idx.div_of[c] != own_div)
            {
                return true;
            }
            let g_c = i64::from(self.idx.scheduled_games_count[c]);
            let old_rel = (old_pts * g_t).cmp(&(t_pts * g_c));
            if old_rel == std::cmp::Ordering::Equal {
                return self.want_make
                    && !active_set.contains(c)
                    && new_pts * g_t < t_pts * g_c;
            }
            (new_pts * g_t).cmp(&(t_pts * g_c)) == old_rel
        };
        // Next: if `want_make`, try swapping any active rival `r`'s post-week win against a strong opponent
        // with a post-week loss against a weak opponent (same `conference_game` flag, non-division, keeping both
        // opponents strictly `< t_pts`) so `SOV(r)` drops dramatically without altering `r`'s record or conf record!
        if self.want_make {
            for &r in &tied_rivals {
                let r_div = self.idx.div_of[r];
                let r_post_open: Vec<usize> = self
                    .open_games
                    .iter()
                    .enumerate()
                    .filter(|&(k, &g)| {
                        allowed_of_open[k] == MASK_ANY
                            && (self.idx.home[g] == r || self.idx.away[g] == r)
                            && self.idx.opponent(g, r) != self.team
                            && self.idx.div_of[self.idx.opponent(g, r)] != r_div
                    })
                    .map(|(_, &g)| g)
                    .collect();
                for &g_win in &r_post_open {
                    let r_won = (self.idx.home[g_win] == r && candidate.result[g_win] == Outcome::HomeWin)
                        || (self.idx.away[g_win] == r && candidate.result[g_win] == Outcome::AwayWin);
                    if !r_won {
                        continue;
                    }
                    let opp_hi = self.idx.opponent(g_win, r);
                    let g_opp_hi = i64::from(self.idx.scheduled_games_count[opp_hi]);
                    if self.idx.conf_of[opp_hi] == conf
                        && (candidate.pct_num(opp_hi) + 2) * g_t >= t_pts * g_opp_hi
                    {
                        continue;
                    }
                    for &g_loss in &r_post_open {
                        if g_loss == g_win
                            || self.idx.conference_game[g_loss] != self.idx.conference_game[g_win]
                        {
                            continue;
                        }
                        let r_lost = (self.idx.home[g_loss] == r
                            && candidate.result[g_loss] == Outcome::AwayWin)
                            || (self.idx.away[g_loss] == r
                                && candidate.result[g_loss] == Outcome::HomeWin);
                        if !r_lost {
                            continue;
                        }
                        let opp_lo = self.idx.opponent(g_loss, r);
                        if candidate.pct_num(opp_hi) <= candidate.pct_num(opp_lo) + 2 {
                            continue;
                        }
                        let prev_w = candidate.result[g_win];
                        let prev_l = candidate.result[g_loss];
                        let flip_w = if self.idx.home[g_win] == r {
                            Outcome::AwayWin
                        } else {
                            Outcome::HomeWin
                        };
                        let flip_l = if self.idx.home[g_loss] == r {
                            Outcome::HomeWin
                        } else {
                            Outcome::AwayWin
                        };
                        let before = sov_score(&candidate, &tied_rivals);
                        candidate.unapply(self.idx, g_win);
                        candidate.unapply(self.idx, g_loss);
                        candidate.apply(self.idx, g_win, flip_w, None);
                        candidate.apply(self.idx, g_loss, flip_l, None);
                        if verify_completion(
                            self.idx,
                            &candidate,
                            self.rules,
                            self.team,
                            self.target,
                            self.want_make,
                            false,
                            None,
                        ) {
                            self.scratch = candidate;
                            return true;
                        }
                        if sov_score(&candidate, &tied_rivals) <= before {
                            candidate.unapply(self.idx, g_win);
                            candidate.unapply(self.idx, g_loss);
                            candidate.apply(self.idx, g_win, prev_w, None);
                            candidate.apply(self.idx, g_loss, prev_l, None);
                        } else {
                            break;
                        }
                    }
                }
            }
            rel_mask = candidate.beaten_mask[self.team] | candidate.played_opp_mask[self.team];
            for &r in &tied_rivals {
                rel_mask |= candidate.beaten_mask[r] | candidate.played_opp_mask[r];
            }
        }
        let mut cur_sc = sov_score(&candidate, &tied_rivals);
        for _pass in 0..4 {
            let mut improved = false;
            for (k, &g) in self.open_games.iter().enumerate() {
                let m = allowed_of_open[k];
                if m.count_ones() <= 1 {
                    continue;
                }
                let h = self.idx.home[g];
                let a = self.idx.away[g];
                if h == self.team
                    || a == self.team
                    || (rel_mask & ((1u64 << h) | (1u64 << a))) == 0
                {
                    continue;
                }
                let old_out = candidate.result[g];
                let old_h = candidate.pct_num(h);
                let old_a = candidate.pct_num(a);
                candidate.unapply(self.idx, g);
                let base_h = candidate.pct_num(h);
                let base_a = candidate.pct_num(a);

                let mut best_out = old_out;
                let mut best_sc = cur_sc;
                for (bit, try_out, add_h, add_a) in [
                    (MASK_HOME, Outcome::HomeWin, 2i64, 0i64),
                    (MASK_AWAY, Outcome::AwayWin, 0i64, 2i64),
                    (MASK_TIE, Outcome::Tie, 1i64, 1i64),
                ] {
                    if (m & bit) == 0 || try_out == old_out {
                        continue;
                    }
                    if !is_rival_fixed_rel(h, old_h, base_h + add_h)
                        || !is_rival_fixed_rel(a, old_a, base_a + add_a)
                    {
                        continue;
                    }
                    candidate.apply(self.idx, g, try_out, None);
                    if verify_completion(
                        self.idx,
                        &candidate,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        false,
                        None,
                    ) {
                        self.scratch = candidate;
                        return true;
                    }
                    let sc = sov_score(&candidate, &tied_rivals);
                    candidate.unapply(self.idx, g);
                    if sc > best_sc {
                        best_sc = sc;
                        best_out = try_out;
                    }
                }
                candidate.apply(self.idx, g, best_out, None);
                if best_out != old_out {
                    cur_sc = best_sc;
                    improved = true;
                }
            }
            if !improved {
                break;
            }
        }

        if verify_completion(
            self.idx,
            &candidate,
            self.rules,
            self.team,
            self.target,
            self.want_make,
            false,
            None,
        ) {
            self.scratch = candidate;
            return true;
        }
        false
    }

    /// Exact CEGAR rejection cut matching `SeasonCegarSolver::learn_rejection_cut`.
    fn learn_rejection_cut(&mut self, vals: &[i32], trace: &[StepDecision], _cuts_here: usize) {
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
                    if !team_can_sweep && !rival_can_be_swept {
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
        } else if self.target == ClinchTarget::Playoffs
            && !self.want_make
            && !won_own_div
            && self.optional_rows
            && !has_div_unknowable
        {
            let conf = self.idx.conf_of[self.team];
            for &d in &self.idx.divs_of_conf[conf] {
                if d == own_div || div_has_above[d] || !div_has_eq[d] {
                    continue;
                }
                if let Some(c_win) = self.rivals.iter().copied().find(|&u| {
                    self.idx.div_of[u] == d
                        && verify_completion(
                            self.idx,
                            &self.scratch,
                            self.rules,
                            u,
                            ClinchTarget::Division,
                            true,
                            false,
                            None,
                        )
                }) && let Some(dw_c) = self.wc_miss_dw_cols[c_win]
                    && self.sol_buf[dw_c as usize] == 0
                {
                    spoofed_div = Some((d, dw_c));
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
                if self.want_make && (d == own_div || div_has_above[d] || !div_has_eq[d]) {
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
                            let can_be_swept = (!self.want_make || c != self.team)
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
                    self.model.set_temp_col_bounds(self.sov_gate_col, 0, 0);
                    if self.optional_rows && !self.reduced {
                        self.flush_deferred_sov(vals, dec.clubs);
                    }
                    let (active_clubs, active_surv) = if is_terminal_team_loss {
                        let w = dec.survivors.first().unwrap();
                        let mut ac = ClubSet::EMPTY;
                        ac.insert(self.team);
                        ac.insert(w);
                        (ac, ClubSet::singleton(w))
                    } else {
                        (dec.clubs, dec.survivors)
                    };

                    if !self.push_exact_sov_survivor_negations(
                        active_clubs,
                        active_surv,
                        has_unknowable,
                        &mut neg_clause,
                    ) {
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
                        self.push_ratio_survivor_negations(
                            &exprs,
                            active_surv,
                            has_unknowable,
                            &mut neg_clause,
                        );
                    }
                    for w in dec.survivors.iter() {
                        if w != self.team {
                            self.try_post_local_sov_dominance(w, vals);
                        }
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

    fn get_or_build_exact_sov(&mut self, club: usize) -> Option<(i32, i64, Vec<(i32, i64)>)> {
        if !self.enable_mccormick {
            return None;
        }
        if let Some(ref cached) = self.exact_sov_vars[club] {
            return Some(cached.clone());
        }
        let mut base_den_scaled = 0i64;
        let mut num_expr = MipExpr::constant(0);
        let mut open_games_c = Vec::new();
        for &g in &self.idx.team_games[club] {
            if self.col_of_game[g].is_some() {
                open_games_c.push(g);
            } else {
                let won = (self.idx.home[g] == club && self.base.result[g] == Outcome::HomeWin)
                    || (self.idx.away[g] == club && self.base.result[g] == Outcome::AwayWin);
                if won {
                    let opp = self.idx.opponent(g, club);
                    num_expr.add_scaled(&self.pts_exprs[opp], 1);
                    base_den_scaled +=
                        (2 * i64::from(self.idx.scheduled_games_count[opp])) / self.opp_den_gcd;
                }
            }
        }
        if base_den_scaled <= 0 {
            return None;
        }

        let mut open_terms = Vec::with_capacity(open_games_c.len());
        for g in open_games_c {
            let opp = self.idx.opponent(g, club);
            let gk = self.col_of_game[g].unwrap();
            let wb = if self.idx.home[g] == club {
                self.wh_cols[gk]
            } else if let Some(cached_wa) = self.mccormick_cache.get(&(self.wha_cols[gk], -1)) {
                cached_wa.terms[0].0
            } else {
                let wa = self.model.add_binary_var();
                let mut s = MipExpr::var(wa, 1);
                s.add_term(self.wha_cols[gk], 1);
                self.model.add_eq(&s, 1);
                self.mccormick_cache
                    .insert((self.wha_cols[gk], -1), MipExpr::var(wa, 1));
                wa
            };
            let opp_expr = self.pts_exprs[opp].clone();
            let z_opp = self.cached_mccormick(wb, opp as i32, &opp_expr);
            num_expr.add_scaled(&z_opp, 1);
            let d_opp = (2 * i64::from(self.idx.scheduled_games_count[opp])) / self.opp_den_gcd;
            open_terms.push((wb, d_opp));
        }

        let (lo, hi) = num_expr.bounds(&self.model.col_int_bounds);
        let v_col = self.model.add_int_var(lo, hi);
        let mut eq = num_expr;
        eq.add_term(v_col, -1);
        self.model.add_eq(&eq, 0);

        let entry = (v_col, base_den_scaled, open_terms);
        self.exact_sov_vars[club] = Some(entry.clone());
        Some(entry)
    }

    fn exact_sov_diff(&mut self, a: usize, b: usize) -> Option<MipExpr> {
        let (v_a, base_da, open_a) = self.get_or_build_exact_sov(a)?;
        let (v_b, base_db, open_b) = self.get_or_build_exact_sov(b)?;
        let mut diff = MipExpr::constant(0);
        diff.add_term(v_a, base_db);
        let expr_va = MipExpr::var(v_a, 1);
        for (wb_b, d_opp) in open_b {
            let p = self.cached_mccormick(wb_b, 20_000 + v_a, &expr_va);
            diff.add_scaled(&p, d_opp);
        }
        diff.add_term(v_b, -base_da);
        let expr_vb = MipExpr::var(v_b, 1);
        for (wb_a, d_opp) in open_a {
            let p = self.cached_mccormick(wb_a, 20_000 + v_b, &expr_vb);
            diff.add_scaled(&p, -d_opp);
        }
        Some(diff)
    }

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
            let Some(r) = survivors.first() else {
                return false;
            };
            r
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
        // Gate with `sov_gate_col` so Cut #0 (`sov_gate_col == 1`) dual presolve fixes all one-sided
        // implication binaries to `0` and strips the entire McCormick subgraph in 0.1ms (~15ms solve!).
        neg_clause.push((self.sov_gate_col, true));
        for c in clubs.iter() {
            if c == rep {
                continue;
            }
            let diff = self.exact_sov_diff(rep, c).unwrap();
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

    fn try_post_local_sov_dominance(&mut self, w: usize, vals: &[i32]) {
        if !self.optional_rows || self.reduced || !self.want_make {
            return;
        }
        if self.target != ClinchTarget::Playoffs && self.target != ClinchTarget::TopSeed {
            return;
        }
        let own_div = self.idx.div_of[self.team];
        let div_w = self.idx.div_of[w];
        if div_w == own_div || self.can_ever_beat(self.team, w) {
            return;
        }

        let g_t = i64::from(self.idx.scheduled_games_count[self.team]);
        let t_num = self.scratch.pct_num(self.team);
        let g_w = i64::from(self.idx.scheduled_games_count[w]);
        if self.scratch.pct_num(w) * g_t != t_num * g_w {
            return;
        }
        for &r in &self.rivals {
            if self.idx.div_of[r] == div_w && r != w {
                let g_r = i64::from(self.idx.scheduled_games_count[r]);
                if self.scratch.pct_num(r) * g_t == t_num * g_r {
                    return;
                }
            }
        }

        let common = ClubSet(self.idx.scheduled_opp_mask[self.team] & self.idx.scheduled_opp_mask[w]);
        let (_, cmd_t) = self.common_expr(self.team, common);
        let (_, cmd_w) = self.common_expr(w, common);
        let mut multi_common_masks: Vec<u64> = Vec::new();
        if cmd_t >= 8 && cmd_w >= 8 {
            if self.target != ClinchTarget::TopSeed || !self.already_swept_by(w, self.team) {
                return;
            }
            let conf = self.idx.conf_of[self.team];
            let other_divs: Vec<usize> = self.idx.divs_of_conf[conf]
                .iter()
                .copied()
                .filter(|&d| d != own_div && d != div_w)
                .collect();
            let in_other: Vec<Vec<usize>> = other_divs
                .iter()
                .map(|&d| {
                    self.rivals
                        .iter()
                        .copied()
                        .filter(|&c| self.idx.div_of[c] == d)
                        .collect()
                })
                .collect();
            for grp in &in_other {
                for &z in grp {
                    let cm3 = common.0 & self.idx.scheduled_opp_mask[z];
                    if [self.team, w, z]
                        .into_iter()
                        .all(|c| self.common_expr(c, ClubSet(cm3)).1 >= 8)
                        && !multi_common_masks.contains(&cm3)
                    {
                        multi_common_masks.push(cm3);
                    }
                }
            }
            if in_other.len() == 2 {
                for &z1 in &in_other[0] {
                    for &z2 in &in_other[1] {
                        let cm4 = common.0
                            & self.idx.scheduled_opp_mask[z1]
                            & self.idx.scheduled_opp_mask[z2];
                        if [self.team, w, z1, z2]
                            .into_iter()
                            .all(|c| self.common_expr(c, ClubSet(cm4)).1 >= 8)
                            && !multi_common_masks.contains(&cm4)
                        {
                            multi_common_masks.push(cm4);
                        }
                    }
                }
            }
        }

        let t_cden = 2 * i64::from(self.idx.scheduled_conf_games_count[self.team]);
        let w_cden = 2 * i64::from(self.idx.scheduled_conf_games_count[w]);
        if t_cden == 0 || w_cden == 0 {
            return;
        }
        let t_cnum = 2 * i64::from(self.scratch.cw[self.team]) + i64::from(self.scratch.ct[self.team]);
        let w_cnum = 2 * i64::from(self.scratch.cw[w]) + i64::from(self.scratch.ct[w]);
        if w_cnum * t_cden < t_cnum * w_cden {
            return;
        }

        let (sov_t_e, sov_t_d) = self.sov_expr_for_scratch(self.team);
        let (sov_w_e, sov_w_d) = self.sov_expr_for_scratch(w);
        if sov_t_d <= 0 || sov_w_d <= 0 {
            return;
        }
        // Check `SOV(w) > SOV(team)` in `self.scratch`
        let mut t_snum = 0i64;
        for o in ClubSet(self.scratch.beaten_mask[self.team]).iter() {
            t_snum += i64::from(self.scratch.h2h_w[self.team * MAX_TEAMS + o]) * self.scratch.pct_num(o);
        }
        let mut w_snum = 0i64;
        for o in ClubSet(self.scratch.beaten_mask[w]).iter() {
            w_snum += i64::from(self.scratch.h2h_w[w * MAX_TEAMS + o]) * self.scratch.pct_num(o);
        }
        if w_snum * sov_t_d <= t_snum * sov_w_d {
            return;
        }

        let mut cl: Vec<(i32, bool)> = Vec::new();
        cl.push((self.eq0_cols[w].unwrap(), false));
        for &r in &self.rivals {
            if self.idx.div_of[r] == div_w && r != w {
                cl.push((self.eq0_cols[r].unwrap(), true));
            }
        }

        let cdiff_t_gt_w = MipExpr::cross_diff(&self.conf_exprs[self.team], w_cden, &self.conf_exprs[w], t_cden);
        cl.push((self.imply_ge_col(&cdiff_t_gt_w, 1), true));

        for c in [self.team, w] {
            for &g in &self.idx.team_games[c] {
                if let Some(k) = self.col_of_game[g] {
                    let v = vals[k];
                    if self.idx.home[g] == c {
                        cl.push((self.wh_cols[k], v != 2));
                    } else {
                        cl.push((self.wha_cols[k], v == 0));
                    }
                }
            }
        }

        for cm_mask in multi_common_masks {
            let (ct_e, ct_d) = self.common_expr(self.team, ClubSet(cm_mask));
            let (cw_e, cw_d) = self.common_expr(w, ClubSet(cm_mask));
            // Verify `common(w) >= common(team)` in `self.scratch`
            let mut t_cm = 0i64;
            let mut w_cm = 0i64;
            for &g in &self.idx.team_games[self.team] {
                if (cm_mask & (1u64 << self.idx.opponent(g, self.team))) != 0 {
                    let hp = i64::from(self.scratch.result[g].home_points());
                    t_cm += if self.idx.home[g] == self.team { hp } else { 2 - hp };
                }
            }
            for &g in &self.idx.team_games[w] {
                if (cm_mask & (1u64 << self.idx.opponent(g, w))) != 0 {
                    let hp = i64::from(self.scratch.result[g].home_points());
                    w_cm += if self.idx.home[g] == w { hp } else { 2 - hp };
                }
            }
            if w_cm * ct_d < t_cm * cw_d {
                return;
            }
            let cmdiff_t_gt_w = MipExpr::cross_diff(&ct_e, cw_d, &cw_e, ct_d);
            cl.push((self.imply_ge_col(&cmdiff_t_gt_w, 1), true));
        }

        let sov_t_ge_w = MipExpr::cross_diff(&sov_t_e, sov_w_d, &sov_w_e, sov_t_d);
        cl.push((self.imply_ge_col(&sov_t_ge_w, 0), true));

        if self.target == ClinchTarget::Playoffs {
            cl.push((self.cnt_cols[w].unwrap(), true));
        }
        self.model.add_clause(&cl);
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
