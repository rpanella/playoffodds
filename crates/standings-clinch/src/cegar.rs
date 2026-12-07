//! Persistent Lazy Clause Generation (LCG) solver with exact Trace-Inequality CEGAR cuts.

use std::collections::HashMap;
use std::time::Duration;

use pumpkin_conflict_resolvers::resolvers::ResolutionResolver;
use pumpkin_constraints::{boolean_less_than_or_equals, less_than_or_equals};
use pumpkin_core::constraints::{Constraint, NegatableConstraint};
use pumpkin_core::predicates::Predicate;
use pumpkin_core::results::{ProblemSolution, SatisfactionResultUnderAssumptions};
use pumpkin_core::termination::{Indefinite, TimeBudget};
use pumpkin_core::variables::{DomainId, Literal, TransformableVariable};
use pumpkin_core::{DefaultBrancher, Solver, predicate};

use standings_core::{
    ClinchTarget, ClubSet, DecisionKind, MAX_TEAMS, Outcome, RulesModule, SeasonIndex, SeasonState,
    StepDecision, StepId, verify_completion,
};

use crate::highs_cegar::HighsCegarBackend;
use crate::highs_ffi::highs_available;
use crate::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};
use crate::milp_oneshot::{OneshotAnswer, OneshotPhase, solve_oneshot_explore, solve_oneshot_milp};
use crate::points_bnb::{
    exact_combinatorial_search, exact_combinatorial_search_game_only, points_branch_and_bound,
};
use crate::status_search::{status_first_search, status_first_search_ext};

#[derive(Debug, Clone)]
pub struct LinExpr {
    pub constant: i32,
    /// Sorted by variable index `k`, non-zero coefficients only.
    pub terms: Vec<(usize, i32)>,
}

impl LinExpr {
    pub fn constant(c: i32) -> Self {
        Self {
            constant: c,
            terms: Vec::new(),
        }
    }

    pub fn from_raw(constant: i32, mut raw: Vec<(usize, i32)>) -> Self {
        raw.sort_unstable_by_key(|&(k, _)| k);
        let mut terms: Vec<(usize, i32)> = Vec::with_capacity(raw.len());
        for (k, c) in raw {
            if c == 0 {
                continue;
            }
            if let Some(last) = terms.last_mut()
                && last.0 == k
            {
                last.1 += c;
                if last.1 == 0 {
                    terms.pop();
                }
            } else {
                terms.push((k, c));
            }
        }
        Self { constant, terms }
    }

    pub fn add_scaled(&mut self, other: &Self, scale: i32) {
        if scale == 0 {
            return;
        }
        self.constant += other.constant * scale;
        if other.terms.is_empty() {
            return;
        }
        let mut merged = Vec::with_capacity(self.terms.len() + other.terms.len());
        let mut i = 0;
        let mut j = 0;
        while i < self.terms.len() && j < other.terms.len() {
            let (ka, ca) = self.terms[i];
            let (kb, cb) = other.terms[j];
            if ka < kb {
                merged.push((ka, ca));
                i += 1;
            } else if kb < ka {
                let v = cb * scale;
                if v != 0 {
                    merged.push((kb, v));
                }
                j += 1;
            } else {
                let v = ca + cb * scale;
                if v != 0 {
                    merged.push((ka, v));
                }
                i += 1;
                j += 1;
            }
        }
        while i < self.terms.len() {
            merged.push(self.terms[i]);
            i += 1;
        }
        while j < other.terms.len() {
            let (kb, cb) = other.terms[j];
            let v = cb * scale;
            if v != 0 {
                merged.push((kb, v));
            }
            j += 1;
        }
        self.terms = merged;
    }

    /// `a * scale_a - b * scale_b`, dividing out any common factor when comparing against 0.
    pub fn cross_diff(a: &Self, scale_a: i32, b: &Self, scale_b: i32) -> Self {
        let g = gcd_i32(scale_a.abs(), scale_b.abs()).max(1);
        let sa = scale_a / g;
        let sb = scale_b / g;
        let mut out = Self::constant(0);
        out.add_scaled(a, sa);
        out.add_scaled(b, -sb);
        out
    }

    pub fn negated(&self) -> Self {
        Self {
            constant: -self.constant,
            terms: self.terms.iter().map(|&(k, c)| (k, -c)).collect(),
        }
    }
}

fn gcd_i32(mut x: i32, mut y: i32) -> i32 {
    while y != 0 {
        let t = x % y;
        x = y;
        y = t;
    }
    x.abs()
}

pub enum CegarAnswer {
    /// Certified witness completion of all season games achieving `want_make`.
    Sat {
        witness_results: Vec<Outcome>,
        cegar_cuts: usize,
    },
    /// Proven impossible under the given `week_games` cube assumptions; `core_cube` is an
    /// extracted sufficient subset (often already widened by LCG order literals!).
    Unsat {
        core_cube: Vec<u8>,
        cegar_cuts: usize,
    },
    Unknown,
}

pub struct SeasonCegarSolver<'a> {
    pub idx: &'a SeasonIndex,
    pub rules: &'a RulesModule,
    pub base: SeasonState,
    pub scratch: SeasonState,
    pub team: usize,
    pub target: ClinchTarget,
    pub want_make: bool,
    pub wins_out: bool,
    pub all_ties: bool,

    pub open_games: Vec<usize>,
    pub col_of_game: Vec<Option<usize>>,
    pub week_games: Vec<usize>,
    pub week_col: Vec<Option<usize>>,

    solver: Solver,
    brancher: DefaultBrancher,
    resolver: ResolutionResolver,
    p_vars: Vec<DomainId>,

    pts_exprs: Vec<LinExpr>,
    div_exprs: Vec<LinExpr>,
    conf_exprs: Vec<LinExpr>,

    rivals: Vec<usize>,
    gt_lits: [Option<Literal>; MAX_TEAMS],
    ge0_lits: [Option<Literal>; MAX_TEAMS],
    eq0_lits: [Option<Literal>; MAX_TEAMS],
    cnt_lits: [Option<Literal>; MAX_TEAMS],

    lit_cache: HashMap<(Vec<(usize, i32)>, i32), Literal>,
    pumpkin_globally_unsat: bool,
    pumpkin_timed_out: bool,
    pumpkin_timeouts: usize,
    pumpkin_deep_timeouts: usize,
    pumpkin_used_sov: bool,
    widen_pumpkin: Option<Box<SeasonCegarSolver<'a>>>,
    linear_highs: Option<HighsCegarBackend<'a>>,
    highs: Option<HighsCegarBackend<'a>>,
    pub allow_highs: bool,
    pub force_highs: bool,
    pub used_highs: bool,
    pub used_unconfirmed_highs: bool,
    pub last_unsat_by_solver: bool,
    pub last_unsat_used_sov: bool,
    pub last_unsat_confirmed: bool,
    pub ever_used_sov_mip: bool,
    pub in_marco: bool,
    pub widen_allow_solver: bool,
    pub widen_used_sov: bool,
    pub last_unverified_witness: Option<Vec<Outcome>>,
    pub total_cuts_added: usize,
    pub debug_print_cuts: usize,
}

impl<'a> SeasonCegarSolver<'a> {
    pub fn has_active_sov(&self) -> bool {
        self.ever_used_sov_mip || self.highs.is_some() || self.pumpkin_used_sov
    }

    pub fn new(
        idx: &'a SeasonIndex,
        baseline: &SeasonState,
        rules: &'a RulesModule,
        team: usize,
        target: ClinchTarget,
        want_make: bool,
        wins_out: bool,
        all_ties: bool,
        week_games: &[usize],
    ) -> Self {
        let mut base = baseline.clone();
        let mut in_week = vec![false; idx.game_ids.len()];
        for &wg in week_games {
            in_week[wg] = true;
        }

        // Fix team's own post-week games by dominance (won for make/wins_out, lost for miss).
        let win_own = want_make || wins_out;
        for &g in &idx.team_games[team] {
            if base.result[g] == Outcome::Unplayed && !in_week[g] {
                let out = if (idx.home[g] == team) == win_own {
                    Outcome::HomeWin
                } else {
                    Outcome::AwayWin
                };
                base.apply(idx, g, out, None);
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

        let week_col: Vec<Option<usize>> = week_games.iter().map(|&g| col_of_game[g]).collect();

        let mut solver = Solver::default();
        let p_vars: Vec<DomainId> = (0..open_games.len())
            .map(|_| solver.new_bounded_integer(0, 2))
            .collect();

        let pts_exprs: Vec<LinExpr> = (0..idx.n)
            .map(|c| build_cat_expr(idx, &base, &col_of_game, c, |_| true))
            .collect();
        let div_exprs: Vec<LinExpr> = (0..idx.n)
            .map(|c| build_cat_expr(idx, &base, &col_of_game, c, |g| idx.division_game[g]))
            .collect();
        let conf_exprs: Vec<LinExpr> = (0..idx.n)
            .map(|c| build_cat_expr(idx, &base, &col_of_game, c, |g| idx.conference_game[g]))
            .collect();

        let conf = idx.conf_of[team];
        let own_div = idx.div_of[team];
        let rivals: Vec<usize> = idx.conf_teams[conf]
            .iter()
            .filter(|&i| i != team && (target != ClinchTarget::Division || idx.div_of[i] == own_div))
            .collect();

        let brancher = solver.default_brancher();
        let scratch = base.clone();

        let mut instance = Self {
            idx,
            rules,
            base,
            scratch,
            team,
            target,
            want_make,
            wins_out,
            all_ties,
            open_games,
            col_of_game,
            week_games: week_games.to_vec(),
            week_col,
            solver,
            brancher,
            resolver: ResolutionResolver::default(),
            p_vars,
            pts_exprs,
            div_exprs,
            conf_exprs,
            rivals,
            gt_lits: [None; MAX_TEAMS],
            ge0_lits: [None; MAX_TEAMS],
            eq0_lits: [None; MAX_TEAMS],
            cnt_lits: [None; MAX_TEAMS],
            lit_cache: HashMap::new(),
            pumpkin_globally_unsat: false,
            pumpkin_timed_out: false,
            pumpkin_timeouts: 0,
            pumpkin_deep_timeouts: 0,
            pumpkin_used_sov: false,
            widen_pumpkin: None,
            linear_highs: None,
            highs: None,
            allow_highs: true,
            force_highs: false,
            used_highs: false,
            used_unconfirmed_highs: false,
            last_unsat_by_solver: false,
            last_unsat_used_sov: false,
            last_unsat_confirmed: false,
            ever_used_sov_mip: false,
            in_marco: false,
            widen_allow_solver: false,
            widen_used_sov: false,
            last_unverified_witness: None,
            total_cuts_added: 0,
            debug_print_cuts: 0,
        };

        if !instance.open_games.is_empty() {
            instance.post_base_model();
            if !instance.pumpkin_globally_unsat {
                instance.post_schwartz_conservation_cuts(None);
            }
            if !instance.pumpkin_globally_unsat {
                instance.brancher = instance.solver.default_brancher();
            }
        }

        instance
    }

    pub fn has_sov_backend(&self) -> bool {
        self.highs.is_some() || self.ever_used_sov_mip
    }

    pub fn has_mccormick_highs(&self) -> bool {
        self.highs.is_some()
    }

    fn rebuild_pumpkin(&mut self) {
        self.solver = Solver::default();
        self.resolver = ResolutionResolver::default();
        self.p_vars = (0..self.open_games.len())
            .map(|_| self.solver.new_bounded_integer(0, 2))
            .collect();
        self.gt_lits = [None; MAX_TEAMS];
        self.ge0_lits = [None; MAX_TEAMS];
        self.eq0_lits = [None; MAX_TEAMS];
        self.cnt_lits = [None; MAX_TEAMS];
        self.lit_cache.clear();
        self.pumpkin_globally_unsat = false;
        self.pumpkin_timed_out = false;
        if !self.open_games.is_empty() {
            self.post_base_model();
            if !self.pumpkin_globally_unsat {
                self.post_schwartz_conservation_cuts(None);
            }
            if !self.pumpkin_globally_unsat {
                self.brancher = self.solver.default_brancher();
            }
        }
    }

    /// Reifies `expr >= rhs` into a cached `Literal` (`!lit` is `expr <= rhs - 1`).
    fn ge_lit(&mut self, expr: &LinExpr, rhs: i32) -> (Literal, bool) {
        if self.pumpkin_globally_unsat {
            return (self.solver.get_false_literal(), false);
        }
        // expr.constant + sum(c_k * p_k) >= rhs  <=>  sum(-c_k * p_k) <= expr.constant - rhs
        let mut lhs_terms: Vec<(usize, i32)> = expr.terms.iter().map(|&(k, c)| (k, -c)).collect();
        let mut rhs_le = expr.constant - rhs;

        if !lhs_terms.is_empty() {
            let mut g = 0i32;
            for &(_, a) in &lhs_terms {
                g = gcd_i32(g, a.abs());
            }
            if g > 1 {
                for term in &mut lhs_terms {
                    term.1 /= g;
                }
                rhs_le = rhs_le.div_euclid(g);
            }
        }

        let mut min_lhs = 0i32;
        let mut max_lhs = 0i32;
        for &(_, a) in &lhs_terms {
            if a < 0 {
                min_lhs += 2 * a;
            } else {
                max_lhs += 2 * a;
            }
        }

        if max_lhs <= rhs_le {
            return (self.solver.get_true_literal(), false);
        }
        if min_lhs > rhs_le {
            return (self.solver.get_false_literal(), false);
        }

        let key = (lhs_terms, rhs_le);
        if let Some(&existing) = self.lit_cache.get(&key) {
            return (existing, false);
        }

        let lit = self.solver.new_literal();
        let tag = self.solver.new_constraint_tag();
        let views: Vec<_> = key
            .0
            .iter()
            .map(|&(k, a)| self.p_vars[k].scaled(a))
            .collect();
        less_than_or_equals(views, key.1, tag).reify(&mut self.solver, lit);
        if self.solver.is_inconsistent() {
            self.pumpkin_globally_unsat = true;
        }
        self.lit_cache.insert(key, lit);
        (lit, true)
    }

    fn post_clause_lits(&mut self, lits: impl IntoIterator<Item = Literal>) {
        if self.pumpkin_globally_unsat {
            return;
        }
        let true_lit = self.solver.get_true_literal();
        let false_lit = self.solver.get_false_literal();
        let mut preds = Vec::new();
        for l in lits {
            if l == true_lit {
                return;
            }
            if l != false_lit {
                preds.push(l.get_true_predicate());
            }
        }
        let tag = self.solver.new_constraint_tag();
        self.solver.add_clause(preds, tag);
        if self.solver.is_inconsistent() {
            self.pumpkin_globally_unsat = true;
        }
    }

    /// Ultra-fast (~0.5ms budget) Luby-restarted NFL witness search over `crossing` games.
    /// Branches ONLY on games touching `{team}` or rivals that can still finish on either side of `team`,
    /// filling SOV-only leaf games favorably for `team` and certifying every hit via `verify_completion`.
    fn fast_luby_witness_search(&mut self, cube: &[u8]) -> Option<Vec<Outcome>> {
        let g_t = i64::from(self.idx.scheduled_games_count[self.team]);
        if g_t == 0 {
            return None;
        }

        // Map each open game `g` to its allowed mask (`MASK_ANY` except Week-W games in `cube`).
        let mut allowed_of_game = vec![MASK_ANY; self.idx.game_ids.len()];
        for (v, &wg) in self.week_games.iter().enumerate() {
            allowed_of_game[wg] = cube[v] & MASK_ANY;
        }

        // Apply forced single-outcome games immediately onto `self.scratch`.
        self.scratch.copy_from(&self.base);
        let mut rem_open: Vec<usize> = Vec::with_capacity(self.open_games.len());
        let mut rem_count_club = [0i64; MAX_TEAMS];

        for &g in &self.open_games {
            let m = allowed_of_game[g];
            if m.count_ones() == 1 {
                let out = if m == MASK_HOME {
                    Outcome::HomeWin
                } else if m == MASK_AWAY {
                    Outcome::AwayWin
                } else {
                    Outcome::Tie
                };
                self.scratch.apply(self.idx, g, out, None);
            } else {
                rem_open.push(g);
                rem_count_club[self.idx.home[g]] += 1;
                rem_count_club[self.idx.away[g]] += 1;
            }
        }

        let conf = self.idx.conf_of[self.team];
        let own_div = self.idx.div_of[self.team];
        let mut rival_mask: u64 = 0;
        for &r in &self.rivals {
            rival_mask |= 1u64 << r;
        }

        if let Some(w) = self.try_flow_witness(
            &allowed_of_game,
            &rem_open,
            g_t,
            conf,
            own_div,
            rival_mask,
        ) {
            return Some(w);
        }

        const LUBY_BUDGETS: [usize; 12] = [150, 150, 300, 150, 150, 300, 600, 150, 150, 300, 600, 1200];

        struct SearchCtx<'b> {
            idx: &'b SeasonIndex,
            rules: &'b RulesModule,
            team: usize,
            g_t: i64,
            conf: usize,
            own_div: usize,
            target: ClinchTarget,
            want_make: bool,
            all_ties: bool,
            rival_mask: u64,
            allowed_of_game: &'b [u8],
            rem_open: &'b [usize],
            played: Vec<bool>,
            rem_cnt: [i64; MAX_TEAMS],
            attempt: u32,
            nodes: usize,
            limit: usize,
        }

        fn rec(ctx: &mut SearchCtx<'_>, s: &mut SeasonState) -> Option<Vec<Outcome>> {
            if ctx.nodes >= ctx.limit {
                return None;
            }
            ctx.nodes += 1;

            let t_lo = s.pct_num(ctx.team);
            let t_hi = t_lo + 2 * ctx.rem_cnt[ctx.team];

            // Quick O(N) points prune + crossing club identification
            let mut strictly_above = 0usize;
            let mut own_above = 0usize;
            let mut div_above = [false; 16];
            let mut can_tie_or_pass = 0usize;
            let mut own_can = 0usize;
            let mut div_can = [false; 16];
            let mut crossing_mask: u64 = if ctx.rem_cnt[ctx.team] > 0 {
                1u64 << ctx.team
            } else {
                0
            };

            for i in ctx.idx.conf_teams[ctx.conf].iter() {
                if i == ctx.team || (ctx.target == ClinchTarget::Division && ctx.idx.div_of[i] != ctx.own_div) {
                    continue;
                }
                let g_i = i64::from(ctx.idx.scheduled_games_count[i]);
                let i_lo = s.pct_num(i);
                let i_hi = i_lo + 2 * ctx.rem_cnt[i];

                if i_lo * ctx.g_t > t_hi * g_i {
                    strictly_above += 1;
                    div_above[ctx.idx.div_of[i]] = true;
                    if ctx.idx.div_of[i] == ctx.own_div {
                        own_above += 1;
                    }
                }
                if i_hi * ctx.g_t >= t_lo * g_i {
                    can_tie_or_pass += 1;
                    div_can[ctx.idx.div_of[i]] = true;
                    if ctx.idx.div_of[i] == ctx.own_div {
                        own_can += 1;
                    }
                }
                if i_lo * ctx.g_t <= t_hi * g_i && i_hi * ctx.g_t >= t_lo * g_i {
                    crossing_mask |= 1u64 << i;
                }
            }

            if ctx.want_make {
                let wc_above = strictly_above - div_above.iter().filter(|&&b| b).count();
                let dead = match ctx.target {
                    ClinchTarget::Division => own_above > 0,
                    ClinchTarget::TopSeed => strictly_above > 0,
                    ClinchTarget::Playoffs => own_above > 0 && wc_above >= ctx.rules.wild_cards,
                };
                if dead {
                    return None;
                }
            } else {
                let wc_can = can_tie_or_pass - div_can.iter().filter(|&&b| b).count();
                let can_miss = match ctx.target {
                    ClinchTarget::Division => own_can > 0,
                    ClinchTarget::TopSeed => can_tie_or_pass > 0,
                    ClinchTarget::Playoffs => own_can > 0 && wc_can >= ctx.rules.wild_cards,
                };
                if !can_miss {
                    return None;
                }
            }

            // Pick next unplayed game touching `crossing_mask` (most tight/relevant first, perturbed on restarts!)
            let mut best_pos: Option<usize> = None;
            let mut best_score = i64::MIN;
            for (pos, &g) in ctx.rem_open.iter().enumerate() {
                if ctx.played[pos] {
                    continue;
                }
                let h = ctx.idx.home[g];
                let a = ctx.idx.away[g];
                let touches = (crossing_mask & ((1u64 << h) | (1u64 << a))) != 0;
                if !touches {
                    continue;
                }
                let mut sc = 0i64;
                if h == ctx.team || a == ctx.team {
                    sc += 100_000;
                }
                if (crossing_mask & (1u64 << h)) != 0 {
                    let urgency = if ctx.want_make {
                        80 * s.pct_num(h)
                    } else {
                        40 * (s.pct_num(h) + 2 * ctx.rem_cnt[h])
                    };
                    sc += 1_000 + urgency - 40 * ctx.rem_cnt[h];
                }
                if (crossing_mask & (1u64 << a)) != 0 {
                    let urgency = if ctx.want_make {
                        80 * s.pct_num(a)
                    } else {
                        40 * (s.pct_num(a) + 2 * ctx.rem_cnt[a])
                    };
                    sc += 1_000 + urgency - 40 * ctx.rem_cnt[a];
                }
                if ctx.attempt > 0 {
                    let hash = ((g as u32)
                        .wrapping_mul(2654435761)
                        .wrapping_add(ctx.attempt.wrapping_mul(0x9e3779b9)))
                        >> 22;
                    sc += i64::from(hash & 511);
                }
                if sc > best_score {
                    best_score = sc;
                    best_pos = Some(pos);
                }
            }

            let Some(pos) = best_pos else {
                // Leaf: all crossing clubs' games are decided! Fill remaining SOV-only games favorably for `team`
                // AND unfavorably for any conference rivals tied with `team`!
                let beaten_t = s.beaten_mask[ctx.team];
                let sched_t = ctx.idx.scheduled_opp_mask[ctx.team];
                let t_now = s.pct_num(ctx.team);
                let mut rival_beaten = 0u64;
                let mut rival_sched = 0u64;
                for r in ctx.idx.conf_teams[ctx.conf].iter() {
                    if r != ctx.team {
                        let g_r = i64::from(ctx.idx.scheduled_games_count[r]);
                        if s.pct_num(r) * ctx.g_t == t_now * g_r {
                            rival_beaten |= s.beaten_mask[r];
                            rival_sched |= ctx.idx.scheduled_opp_mask[r];
                        }
                    }
                }
                let mut applied_leaf: Vec<usize> = Vec::new();
                for (lp, &lg) in ctx.rem_open.iter().enumerate() {
                    if ctx.played[lp] {
                        continue;
                    }
                    let m = ctx.allowed_of_game[lg];
                    let h = ctx.idx.home[lg];
                    let a = ctx.idx.away[lg];
                    let h_val = (if (beaten_t & (1u64 << h)) != 0 { 8i32 } else { 0 })
                        - (if (rival_beaten & (1u64 << h)) != 0 { 4 } else { 0 })
                        + (if (sched_t & (1u64 << h)) != 0 { 2 } else { 0 })
                        - (if (rival_sched & (1u64 << h)) != 0 { 1 } else { 0 });
                    let a_val = (if (beaten_t & (1u64 << a)) != 0 { 8i32 } else { 0 })
                        - (if (rival_beaten & (1u64 << a)) != 0 { 4 } else { 0 })
                        + (if (sched_t & (1u64 << a)) != 0 { 2 } else { 0 })
                        - (if (rival_sched & (1u64 << a)) != 0 { 1 } else { 0 });
                    let want_home = if h_val != a_val {
                        (h_val > a_val) == ctx.want_make
                    } else {
                        ((lg as u32).wrapping_add(ctx.attempt) & 1) == 0
                    };
                    let pref = if want_home {
                        [
                            (MASK_HOME, Outcome::HomeWin),
                            (MASK_TIE, Outcome::Tie),
                            (MASK_AWAY, Outcome::AwayWin),
                        ]
                    } else {
                        [
                            (MASK_AWAY, Outcome::AwayWin),
                            (MASK_TIE, Outcome::Tie),
                            (MASK_HOME, Outcome::HomeWin),
                        ]
                    };
                    let (_, chosen) = pref.into_iter().find(|&(b, _)| (m & b) != 0).unwrap();
                    s.apply(ctx.idx, lg, chosen, None);
                    applied_leaf.push(lg);
                }

                let ok = verify_completion(
                    ctx.idx,
                    s,
                    ctx.rules,
                    ctx.team,
                    ctx.target,
                    ctx.want_make,
                    ctx.all_ties,
                    None,
                );
                let res = if ok { Some(s.result.clone()) } else { None };
                for &lg in applied_leaf.iter().rev() {
                    s.unapply(ctx.idx, lg);
                }
                return res;
            };

            let g = ctx.rem_open[pos];
            let m = ctx.allowed_of_game[g];
            let h = ctx.idx.home[g];
            let a = ctx.idx.away[g];

            // Order outcomes favorably for `want_make` (with slight flip on higher attempts)
            let fav_home = if h == ctx.team || a == ctx.team {
                (h == ctx.team) == ctx.want_make
            } else {
                let rh = (ctx.rival_mask & (1u64 << h)) != 0;
                let ra = (ctx.rival_mask & (1u64 << a)) != 0;
                if rh != ra {
                    ra == ctx.want_make // rival loses when want_make=true, wins when want_make=false!
                } else {
                    // Between two rivals: let weaker rival win when want_make=true, stronger rival win when want_make=false!
                    let h_higher = s.pct_num(h) * i64::from(ctx.idx.scheduled_games_count[a])
                        >= s.pct_num(a) * i64::from(ctx.idx.scheduled_games_count[h]);
                    let mut pref_h = if ctx.want_make { !h_higher } else { h_higher };
                    if ctx.attempt >= 2 && (((g as u32).wrapping_add(ctx.attempt)) & 3) == 0 {
                        pref_h = !pref_h;
                    }
                    pref_h
                }
            };

            let order = if fav_home {
                [
                    (MASK_HOME, Outcome::HomeWin),
                    (MASK_AWAY, Outcome::AwayWin),
                    (MASK_TIE, Outcome::Tie),
                ]
            } else {
                [
                    (MASK_AWAY, Outcome::AwayWin),
                    (MASK_HOME, Outcome::HomeWin),
                    (MASK_TIE, Outcome::Tie),
                ]
            };

            ctx.played[pos] = true;
            ctx.rem_cnt[h] -= 1;
            ctx.rem_cnt[a] -= 1;

            for (bit, out) in order {
                if (m & bit) == 0 {
                    continue;
                }
                s.apply(ctx.idx, g, out, None);
                let hit = rec(ctx, s);
                s.unapply(ctx.idx, g);
                if hit.is_some() {
                    return hit;
                }
                if ctx.nodes >= ctx.limit {
                    break;
                }
            }

            ctx.rem_cnt[h] += 1;
            ctx.rem_cnt[a] += 1;
            ctx.played[pos] = false;
            None
        }

        let mut scratch = self.scratch.clone();
        for (attempt_idx, &budget) in LUBY_BUDGETS.iter().enumerate() {
            let mut ctx = SearchCtx {
                idx: self.idx,
                rules: self.rules,
                team: self.team,
                g_t,
                conf,
                own_div,
                target: self.target,
                want_make: self.want_make,
                all_ties: self.all_ties,
                rival_mask,
                allowed_of_game: &allowed_of_game,
                rem_open: &rem_open,
                played: vec![false; rem_open.len()],
                rem_cnt: rem_count_club,
                attempt: attempt_idx as u32,
                nodes: 0,
                limit: budget,
            };
            if let Some(w) = rec(&mut ctx, &mut scratch) {
                return Some(w);
            }
        }

        None
    }

    #[allow(clippy::too_many_arguments)]
    fn try_flow_witness(
        &self,
        allowed_of_game: &[u8],
        rem_open: &[usize],
        g_t: i64,
        conf: usize,
        own_div: usize,
        rival_mask: u64,
    ) -> Option<Vec<Outcome>> {
        if rem_open.is_empty() {
            let ok = verify_completion(
                self.idx,
                &self.scratch,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                self.all_ties,
                None,
            );
            return if ok {
                Some(self.scratch.result.clone())
            } else {
                None
            };
        }

        let num_games = self.idx.game_ids.len();
        let mut is_free_non_team = vec![false; num_games];
        for &g in rem_open {
            if self.idx.home[g] != self.team
                && self.idx.away[g] != self.team
                && allowed_of_game[g].count_ones() > 1
            {
                is_free_non_team[g] = true;
            }
        }

        if self.want_make {
            let mut own_div_mask = 0u64;
            for &r in &self.rivals {
                if self.idx.div_of[r] == own_div {
                    own_div_mask |= 1u64 << r;
                }
            }
            let masks_len = if self.target == ClinchTarget::Playoffs
                && own_div_mask != 0
                && own_div_mask != rival_mask
            {
                2usize
            } else {
                1usize
            };
            let masks = [
                if masks_len == 2 {
                    own_div_mask
                } else {
                    rival_mask
                },
                rival_mask,
            ];

            let mut trial = self.scratch.clone();
            for &drain_mask in &masks[..masks_len] {
                trial.copy_from(&self.scratch);

                // 1. Maximize `self.team`'s points across all remaining open games touching `self.team`.
                for &g in rem_open {
                    let h = self.idx.home[g];
                    let a = self.idx.away[g];
                    if h != self.team && a != self.team {
                        continue;
                    }
                    let m = allowed_of_game[g];
                    let pref = if h == self.team {
                        [
                            (MASK_HOME, Outcome::HomeWin),
                            (MASK_TIE, Outcome::Tie),
                            (MASK_AWAY, Outcome::AwayWin),
                        ]
                    } else {
                        [
                            (MASK_AWAY, Outcome::AwayWin),
                            (MASK_TIE, Outcome::Tie),
                            (MASK_HOME, Outcome::HomeWin),
                        ]
                    };
                    let (_, out) = pref.into_iter().find(|&(b, _)| (m & b) != 0).unwrap();
                    trial.apply(self.idx, g, out, None);
                }

                let t_pts = trial.pct_num(self.team);
                let beaten_t = trial.beaten_mask[self.team];

                // 2. Greedily initialize non-`team` open games to minimize rival excess over `t_pts`.
                for &g in rem_open {
                    let h = self.idx.home[g];
                    let a = self.idx.away[g];
                    if h == self.team || a == self.team {
                        continue;
                    }
                    let m = allowed_of_game[g];
                    let dh = (drain_mask & (1u64 << h)) != 0;
                    let da = (drain_mask & (1u64 << a)) != 0;
                    if !dh && !da {
                        let h_fav = (beaten_t & (1u64 << h)) != 0;
                        let a_fav = (beaten_t & (1u64 << a)) != 0;
                        let pref = if h_fav && !a_fav {
                            [
                                (MASK_HOME, Outcome::HomeWin),
                                (MASK_AWAY, Outcome::AwayWin),
                                (MASK_TIE, Outcome::Tie),
                            ]
                        } else {
                            [
                                (MASK_AWAY, Outcome::AwayWin),
                                (MASK_HOME, Outcome::HomeWin),
                                (MASK_TIE, Outcome::Tie),
                            ]
                        };
                        let (_, out) = pref.into_iter().find(|&(b, _)| (m & b) != 0).unwrap();
                        trial.apply(self.idx, g, out, None);
                        continue;
                    }

                    let g_h = i64::from(self.idx.scheduled_games_count[h]);
                    let g_a = i64::from(self.idx.scheduled_games_count[a]);
                    let base_h = trial.pct_num(h);
                    let base_a = trial.pct_num(a);
                    let mut best_out = Outcome::HomeWin;
                    let mut best_key = (i64::MAX, i64::MAX, i64::MAX);

                    for (bit, out, tie_pen) in [
                        (MASK_HOME, Outcome::HomeWin, 0i64),
                        (MASK_AWAY, Outcome::AwayWin, 0i64),
                        (MASK_TIE, Outcome::Tie, 1i64),
                    ] {
                        if (m & bit) == 0 {
                            continue;
                        }
                        let hp = i64::from(out.home_points());
                        let ex_h = if dh {
                            (base_h + hp) * g_t - t_pts * g_h
                        } else {
                            -1_000_000
                        };
                        let ex_a = if da {
                            (base_a + (2 - hp)) * g_t - t_pts * g_a
                        } else {
                            -1_000_000
                        };
                        let ge_cnt = i64::from(ex_h >= 0) + i64::from(ex_a >= 0);
                        let mx = ex_h.max(ex_a);
                        let key = (ge_cnt, mx, (ex_h + ex_a) * 2 + tie_pen);
                        if key < best_key {
                            best_key = key;
                            best_out = out;
                        }
                    }
                    trial.apply(self.idx, g, best_out, None);
                }

                // 3. Unit-flow augmenting paths to drain every drainable rival strictly below `t_pts`.
                let mut failed_mask = 0u64;
                for _iter in 0..96 {
                    let mut r0_opt: Option<usize> = None;
                    let mut best_ex = i64::MIN;
                    for c in ClubSet(drain_mask & !failed_mask).iter() {
                        let g_c = i64::from(self.idx.scheduled_games_count[c]);
                        let ex = trial.pct_num(c) * g_t - t_pts * g_c;
                        if ex >= 0 && ex > best_ex {
                            best_ex = ex;
                            r0_opt = Some(c);
                        }
                    }
                    let Some(r0) = r0_opt else {
                        break;
                    };

                    let mut visited: u64 = (1u64 << r0) | (1u64 << self.team);
                    let mut queue = [0usize; MAX_TEAMS];
                    let (mut qh, mut qt) = (0usize, 1usize);
                    queue[0] = r0;
                    let mut parent_u = [0usize; MAX_TEAMS];
                    let mut parent_g = [0usize; MAX_TEAMS];
                    let mut parent_out = [Outcome::HomeWin; MAX_TEAMS];
                    let mut in_step = [0i64; MAX_TEAMS];
                    let mut found_sink: Option<usize> = None;

                    'bfs: while qh < qt {
                        let u = queue[qh];
                        qh += 1;
                        let min_shed = if u == r0 { 1 } else { in_step[u] };
                        for &g in &self.idx.team_games[u] {
                            if !is_free_non_team[g] {
                                continue;
                            }
                            let v = self.idx.opponent(g, u);
                            if (visited & (1u64 << v)) != 0 {
                                continue;
                            }
                            let m = allowed_of_game[g];
                            let u_home = self.idx.home[g] == u;
                            let cur_hp = i64::from(trial.result[g].home_points());
                            let u_pts = if u_home { cur_hp } else { 2 - cur_hp };
                            if u_pts < min_shed {
                                continue;
                            }

                            let mut chosen: Option<(i64, Outcome)> = None;
                            for (bit, cand_out) in [
                                (MASK_TIE, Outcome::Tie),
                                (MASK_HOME, Outcome::HomeWin),
                                (MASK_AWAY, Outcome::AwayWin),
                            ] {
                                if (m & bit) == 0 {
                                    continue;
                                }
                                let nhp = i64::from(cand_out.home_points());
                                let nu_pts = if u_home { nhp } else { 2 - nhp };
                                let shed = u_pts - nu_pts;
                                if shed >= min_shed
                                    && chosen.is_none_or(|(bs, _)| shed < bs)
                                {
                                    chosen = Some((shed, cand_out));
                                }
                            }
                            let Some((shed, new_out)) = chosen else {
                                continue;
                            };

                            let g_v = i64::from(self.idx.scheduled_games_count[v]);
                            let v_sink = (drain_mask & (1u64 << v)) == 0
                                || (trial.pct_num(v) + shed) * g_t < t_pts * g_v;

                            parent_u[v] = u;
                            parent_g[v] = g;
                            parent_out[v] = new_out;
                            in_step[v] = shed;
                            visited |= 1u64 << v;
                            if v_sink {
                                found_sink = Some(v);
                                break 'bfs;
                            }
                            queue[qt] = v;
                            qt += 1;
                        }
                    }

                    if let Some(mut cur) = found_sink {
                        while cur != r0 {
                            let g = parent_g[cur];
                            trial.unapply(self.idx, g);
                            trial.apply(self.idx, g, parent_out[cur], None);
                            cur = parent_u[cur];
                        }
                    } else {
                        failed_mask |= 1u64 << r0;
                    }
                }

                // 4. Polish non-rival SOV games against any rivals tied with `self.team`.
                let mut rival_beaten = 0u64;
                for r in self.idx.conf_teams[conf].iter() {
                    if r != self.team {
                        let g_r = i64::from(self.idx.scheduled_games_count[r]);
                        if trial.pct_num(r) * g_t == t_pts * g_r {
                            rival_beaten |= trial.beaten_mask[r];
                        }
                    }
                }
                if rival_beaten != 0 {
                    for &g in rem_open {
                        if !is_free_non_team[g] {
                            continue;
                        }
                        let h = self.idx.home[g];
                        let a = self.idx.away[g];
                        if (drain_mask & ((1u64 << h) | (1u64 << a))) != 0 {
                            continue;
                        }
                        let h_val = (if (beaten_t & (1u64 << h)) != 0 { 2i32 } else { 0 })
                            - (if (rival_beaten & (1u64 << h)) != 0 { 1 } else { 0 });
                        let a_val = (if (beaten_t & (1u64 << a)) != 0 { 2i32 } else { 0 })
                            - (if (rival_beaten & (1u64 << a)) != 0 { 1 } else { 0 });
                        if h_val == a_val {
                            continue;
                        }
                        let m = allowed_of_game[g];
                        let pref = if h_val > a_val {
                            [
                                (MASK_HOME, Outcome::HomeWin),
                                (MASK_TIE, Outcome::Tie),
                                (MASK_AWAY, Outcome::AwayWin),
                            ]
                        } else {
                            [
                                (MASK_AWAY, Outcome::AwayWin),
                                (MASK_TIE, Outcome::Tie),
                                (MASK_HOME, Outcome::HomeWin),
                            ]
                        };
                        let (_, out) = pref.into_iter().find(|&(b, _)| (m & b) != 0).unwrap();
                        if out != trial.result[g] {
                            trial.unapply(self.idx, g);
                            trial.apply(self.idx, g, out, None);
                        }
                    }
                }

                if verify_completion(
                    self.idx,
                    &trial,
                    self.rules,
                    self.team,
                    self.target,
                    self.want_make,
                    self.all_ties,
                    None,
                ) {
                    return Some(trial.result);
                }

                // 5. Same-division sweeper knockout: if an un-drainable division leader `r_swept` (e.g. `BUF` at `20` pts)
                //    swept `self.team`, try promoting a non-sweeping division-mate `blk` (e.g. `NE`) to `t_pts` via
                //    division wins first (to win `DivisionTitle` over `r_swept`) and non-conference wins second
                //    (so `self.team` beats `blk` on `ConferenceRecord` without any SOV tiebreaker!).
                if failed_mask != 0 {
                    for r_swept in ClubSet(failed_mask).iter() {
                        if !self.already_swept_by(r_swept, self.team) {
                            continue;
                        }
                        let d_sw = self.idx.div_of[r_swept];
                        if d_sw == own_div {
                            continue;
                        }
                        for &blk in &self.rivals {
                            if self.idx.div_of[blk] != d_sw
                                || blk == r_swept
                                || self.already_swept_by(blk, self.team)
                            {
                                continue;
                            }
                            let g_blk = i64::from(self.idx.scheduled_games_count[blk]);
                            if (t_pts * g_blk) % g_t != 0 {
                                continue;
                            }
                            let goal_pts = (t_pts * g_blk) / g_t;
                            let mut t2 = trial.clone();
                            // Priority: (1) division games (maximize `blk` div record), (2) non-conf games (keep `blk` conf record low!), (3) other conf games.
                            while t2.pct_num(blk) < goal_pts {
                                let rem_need = goal_pts - t2.pct_num(blk);
                                let unit = if rem_need >= 2 { 2i64 } else { 1i64 };
                                let mut boosted = false;
                                'tier_loop: for tier in 0..3u8 {
                                    for &g in &self.idx.team_games[blk] {
                                        if !is_free_non_team[g] {
                                            continue;
                                        }
                                        let g_tier = if self.idx.division_game[g] {
                                            0
                                        } else if !self.idx.conference_game[g] {
                                            1
                                        } else {
                                            2
                                        };
                                        if g_tier != tier {
                                            continue;
                                        }
                                        let opp = self.idx.opponent(g, blk);
                                        if (failed_mask & (1u64 << opp)) != 0 {
                                            continue;
                                        }
                                        let m = allowed_of_game[g];
                                        let b_home = self.idx.home[g] == blk;
                                        let chp = i64::from(t2.result[g].home_points());
                                        let b_pts = if b_home { chp } else { 2 - chp };
                                        for (bit, cand_out) in [
                                            (MASK_TIE, Outcome::Tie),
                                            (MASK_HOME, Outcome::HomeWin),
                                            (MASK_AWAY, Outcome::AwayWin),
                                        ] {
                                            if (m & bit) == 0 {
                                                continue;
                                            }
                                            let nhp = i64::from(cand_out.home_points());
                                            let nb_pts = if b_home { nhp } else { 2 - nhp };
                                            if nb_pts - b_pts == unit {
                                                t2.unapply(self.idx, g);
                                                t2.apply(self.idx, g, cand_out, None);
                                                boosted = true;
                                                break 'tier_loop;
                                            }
                                        }
                                    }
                                }
                                if !boosted {
                                    break;
                                }
                            }
                            if t2.pct_num(blk) == goal_pts
                                && verify_completion(
                                    self.idx,
                                    &t2,
                                    self.rules,
                                    self.team,
                                    self.target,
                                    self.want_make,
                                    self.all_ties,
                                    None,
                                )
                            {
                                return Some(t2.result);
                            }
                        }
                    }
                }
            }
        } else if self.target == ClinchTarget::Division || self.target == ClinchTarget::TopSeed {
            // `!want_make` for Division or TopSeed: minimize `team` points and maximize the strongest single rival!
            let mut trial = self.scratch.clone();
            for &g in rem_open {
                let h = self.idx.home[g];
                let a = self.idx.away[g];
                if h != self.team && a != self.team {
                    continue;
                }
                let m = allowed_of_game[g];
                let pref = if h == self.team {
                    [
                        (MASK_AWAY, Outcome::AwayWin),
                        (MASK_TIE, Outcome::Tie),
                        (MASK_HOME, Outcome::HomeWin),
                    ]
                } else {
                    [
                        (MASK_HOME, Outcome::HomeWin),
                        (MASK_TIE, Outcome::Tie),
                        (MASK_AWAY, Outcome::AwayWin),
                    ]
                };
                let (_, out) = pref.into_iter().find(|&(b, _)| (m & b) != 0).unwrap();
                trial.apply(self.idx, g, out, None);
            }
            let t_pts = trial.pct_num(self.team);
            let mut best_r: Option<usize> = None;
            let mut best_pot = i64::MIN;
            for &r in &self.rivals {
                let mut max_r = trial.pct_num(r);
                for &g in &self.idx.team_games[r] {
                    if trial.result[g] == Outcome::Unplayed {
                        let m = allowed_of_game[g];
                        let r_home = self.idx.home[g] == r;
                        let add = if (r_home && (m & MASK_HOME) != 0)
                            || (!r_home && (m & MASK_AWAY) != 0)
                        {
                            2
                        } else if (m & MASK_TIE) != 0 {
                            1
                        } else {
                            0
                        };
                        max_r += add;
                    }
                }
                let g_r = i64::from(self.idx.scheduled_games_count[r]);
                let pot = max_r * g_t - t_pts * g_r;
                if pot > best_pot {
                    best_pot = pot;
                    best_r = Some(r);
                }
            }
            if let Some(r0) = best_r {
                for &g in rem_open {
                    let h = self.idx.home[g];
                    let a = self.idx.away[g];
                    if h == self.team || a == self.team {
                        continue;
                    }
                    let m = allowed_of_game[g];
                    let pref = if h == r0 {
                        [
                            (MASK_HOME, Outcome::HomeWin),
                            (MASK_TIE, Outcome::Tie),
                            (MASK_AWAY, Outcome::AwayWin),
                        ]
                    } else {
                        [
                            (MASK_AWAY, Outcome::AwayWin),
                            (MASK_TIE, Outcome::Tie),
                            (MASK_HOME, Outcome::HomeWin),
                        ]
                    };
                    let (_, out) = pref.into_iter().find(|&(b, _)| (m & b) != 0).unwrap();
                    trial.apply(self.idx, g, out, None);
                }
                if verify_completion(
                    self.idx,
                    &trial,
                    self.rules,
                    self.team,
                    self.target,
                    self.want_make,
                    self.all_ties,
                    None,
                ) {
                    return Some(trial.result);
                }
            }
        }

        None
    }

    fn post_base_model(&mut self) {
        let g_t = i32::from(self.idx.scheduled_games_count[self.team]);
        if g_t == 0 {
            return;
        }
        let rivals = self.rivals.clone();
        let mut cnt_lits = [None::<Literal>; MAX_TEAMS];

        for &i in &rivals {
            let g_i = i32::from(self.idx.scheduled_games_count[i]);
            let delta = LinExpr::cross_diff(&self.pts_exprs[i].clone(), g_t, &self.pts_exprs[self.team].clone(), g_i);
            let (gt, _) = self.ge_lit(&delta, 1);
            let (ge0, _) = self.ge_lit(&delta, 0);
            self.gt_lits[i] = Some(gt);
            self.ge0_lits[i] = Some(ge0);

            // eq0 <=> (!gt && ge0), so !eq0 means `delta != 0` (either > 0 or < 0) in a single literal!
            let eq0 = self.solver.new_literal();
            self.eq0_lits[i] = Some(eq0);
            self.post_clause_lits([!eq0, ge0]);
            self.post_clause_lits([!eq0, !gt]);
            self.post_clause_lits([eq0, !ge0, gt]);

            let cnt = self.solver.new_literal();
            cnt_lits[i] = Some(cnt);
            self.cnt_lits[i] = Some(cnt);
            // gt -> cnt, and !ge0 (strictly below) -> !cnt
            self.post_clause_lits([!gt, cnt]);
            self.post_clause_lits([ge0, !cnt]);
        }

        let own_div = self.idx.div_of[self.team];
        let own_rivals: Vec<usize> = rivals
            .iter()
            .copied()
            .filter(|&i| self.idx.div_of[i] == own_div)
            .collect();

        // Eager 2-club & multi-club own-division linear tiebreak propagation (H2H -> Div -> Common -> Conf).
        if self.rules.id == "nfl@2020" {
            for &i in &own_rivals {
                let mut guard_neg = vec![!self.eq0_lits[i].unwrap()];
                for &j in &own_rivals {
                    if j != i {
                        guard_neg.push(self.eq0_lits[j].unwrap());
                    }
                }
                let cnt = cnt_lits[i].unwrap();
                self.post_eager_two_club_chain(&guard_neg, i, cnt, true);
            }
            if self.want_make && own_rivals.len() <= 4 {
                for mask in 1usize..(1usize << own_rivals.len()) {
                    if mask.count_ones() < 2 {
                        continue;
                    }
                    let mut set_cs = ClubSet::singleton(self.team);
                    let mut guard_neg: Vec<Literal> = Vec::with_capacity(own_rivals.len());
                    let mut members: Vec<usize> = Vec::new();
                    for (k, &r) in own_rivals.iter().enumerate() {
                        if (mask & (1 << k)) != 0 {
                            set_cs.insert(r);
                            members.push(r);
                            guard_neg.push(!self.eq0_lits[r].unwrap());
                        } else {
                            guard_neg.push(self.eq0_lits[r].unwrap());
                        }
                    }
                    let (ht, hdt) = self.h2h_expr(self.team, set_cs);
                    if hdt <= 0 {
                        continue;
                    }
                    for &r in &members {
                        let (hr, hdr) = self.h2h_expr(r, set_cs);
                        if hdr <= 0 {
                            continue;
                        }
                        let diff_r_gt_t = LinExpr::cross_diff(&hr, hdt, &ht, hdr);
                        let (r_gt_t, _) = self.ge_lit(&diff_r_gt_t, 1);
                        let mut cl_some = guard_neg.clone();
                        cl_some.push(!r_gt_t);
                        for &w in &members {
                            cl_some.push(cnt_lits[w].unwrap());
                        }
                        self.post_clause_lits(cl_some);

                        if members.len() == 2 {
                            let mut g3 = guard_neg.clone();
                            g3.push(!r_gt_t);
                            for &x in &members {
                                let cnt_x = cnt_lits[x].unwrap();
                                self.post_eager_two_club_chain_inner(&g3, x, cnt_x, true, false);
                            }
                        }
                    }
                }
            }
        }

        match (self.target, self.want_make) {
            (ClinchTarget::Division, true) => {
                for &i in &own_rivals {
                    self.post_clause_lits([!cnt_lits[i].unwrap()]);
                }
            }
            (ClinchTarget::Division, false) => {
                let dis: Vec<Literal> = own_rivals.iter().map(|&i| cnt_lits[i].unwrap()).collect();
                self.post_clause_lits(dis);
            }
            (ClinchTarget::TopSeed, true) => {
                for &i in &rivals {
                    self.post_clause_lits([!self.gt_lits[i].unwrap()]);
                }
                for &i in &own_rivals {
                    self.post_clause_lits([!cnt_lits[i].unwrap()]);
                }
                // Eager conference-record, H2H-escape (`swp1` & `swp2`), intra-division ordering, & CommonGames(4) propagation.
                if self.rules.id == "nfl@2020" {
                    let conf = self.idx.conf_of[self.team];
                    let t_conf_den = 2 * i32::from(self.idx.scheduled_conf_games_count[self.team]);
                    let divs = self.idx.divs_of_conf[conf].clone();
                    let mut div_info: Vec<(usize, Vec<usize>, Literal, Vec<Literal>)> = Vec::new();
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
                        let has_eq = self.solver.new_literal();
                        let mut cov = vec![!has_eq];
                        for &i in &in_d {
                            let ge = self.ge0_lits[i].unwrap();
                            self.post_clause_lits([!ge, has_eq]);
                            cov.push(ge);
                        }
                        self.post_clause_lits(cov);

                        let dw_lits: Vec<Literal> = in_d
                            .iter()
                            .map(|_| self.solver.new_literal())
                            .collect();
                        let ge_lits_d: Vec<Literal> =
                            in_d.iter().map(|&i| self.ge0_lits[i].unwrap()).collect();
                        for (k, &ge) in ge_lits_d.iter().enumerate() {
                            self.post_clause_lits([!dw_lits[k], ge]);
                        }
                        if !self.pumpkin_globally_unsat {
                            let tag = self.solver.new_constraint_tag();
                            boolean_less_than_or_equals(
                                vec![1; dw_lits.len()],
                                dw_lits.clone(),
                                1,
                                tag,
                            )
                            .post(&mut self.solver);
                            if self.solver.is_inconsistent() {
                                self.pumpkin_globally_unsat = true;
                            }
                        }
                        for &ge in &ge_lits_d {
                            let mut cl = vec![!ge];
                            cl.extend_from_slice(&dw_lits);
                            self.post_clause_lits(cl);
                        }
                        self.post_intra_div_leader_ordering(&in_d, &ge_lits_d, &dw_lits, &[]);
                        div_info.push((d, in_d, has_eq, dw_lits));
                    }

                    // Precompute `dw_ceq_by_club` (`dw[j] && conf(j) >= conf(team)`) and `rescuer_lits` (`swp1`).
                    let mut dw_ceq_by_club = [None::<Literal>; MAX_TEAMS];
                    let mut all_dw_clubs: Vec<usize> = Vec::new();
                    let mut rescuer_lits: Vec<Vec<Literal>> = Vec::with_capacity(div_info.len());
                    for (_, in_d, _, dw_lits) in &div_info {
                        let mut lits_d = Vec::with_capacity(in_d.len());
                        for (k, &j) in in_d.iter().enumerate() {
                            let dw = dw_lits[k];
                            let j_conf_den =
                                2 * i32::from(self.idx.scheduled_conf_games_count[j]);
                            let base_lit = if t_conf_den > 0 && j_conf_den > 0 {
                                let j_ge_t_expr = LinExpr::cross_diff(
                                    &self.conf_exprs[j].clone(),
                                    t_conf_den,
                                    &self.conf_exprs[self.team].clone(),
                                    j_conf_den,
                                );
                                let (j_ge_t, _) = self.ge_lit(&j_ge_t_expr, 0);
                                let both = self.solver.new_literal();
                                self.post_clause_lits([!both, dw]);
                                self.post_clause_lits([!both, j_ge_t]);
                                self.post_clause_lits([!dw, !j_ge_t, both]);
                                both
                            } else {
                                dw
                            };
                            dw_ceq_by_club[j] = Some(base_lit);
                            all_dw_clubs.push(j);

                            if self.already_swept_by(j, self.team) {
                                continue;
                            }

                            let team_already_avoided_sweep =
                                self.base.h2h_w[self.team * MAX_TEAMS + j] > 0
                                    || self.base.h2h_t[self.team * MAX_TEAMS + j] > 0;
                            let open_jt: Vec<usize> = self.idx.team_games[self.team]
                                .iter()
                                .copied()
                                .filter(|&g| {
                                    self.col_of_game[g].is_some()
                                        && self.idx.opponent(g, self.team) == j
                                })
                                .collect();

                            if !team_already_avoided_sweep
                                && open_jt.len() == 1
                                && self.base.h2h_w[j * MAX_TEAMS + self.team] == 0
                            {
                                let gk = self.col_of_game[open_jt[0]].unwrap();
                                let p_expr = LinExpr::from_raw(0, vec![(gk, 1)]);
                                let resc = self.solver.new_literal();
                                self.post_clause_lits([!resc, base_lit]);
                                if self.idx.home[open_jt[0]] == self.team {
                                    let (wha, _) = self.ge_lit(&p_expr, 1);
                                    self.post_clause_lits([!resc, wha]);
                                } else {
                                    let (wh, _) = self.ge_lit(&p_expr, 2);
                                    self.post_clause_lits([!resc, !wh]);
                                }
                                lits_d.push(resc);
                            } else {
                                lits_d.push(base_lit);
                            }
                        }
                        rescuer_lits.push(lits_d);
                    }

                    let mut div_all_swept_or_absent = Vec::new();
                    for idx_div in 0..div_info.len() {
                        let (d_cur, in_d, has_eq_d, dw_lits) = div_info[idx_div].clone();
                        let other_div_eqs: Vec<Literal> = div_info
                            .iter()
                            .enumerate()
                            .filter(|&(m, _)| m != idx_div)
                            .map(|(_, &(_, _, he, _))| he)
                            .collect();
                        let other_dw_ceq: Vec<Literal> = all_dw_clubs
                            .iter()
                            .copied()
                            .filter(|&z| self.idx.div_of[z] != d_cur)
                            .map(|z| dw_ceq_by_club[z].unwrap())
                            .collect();

                        let swept_or_absent = self.solver.new_literal();
                        self.post_clause_lits([has_eq_d, swept_or_absent]);

                        for (idx_d, &i) in in_d.iter().enumerate() {
                            let dw = dw_lits[idx_d];
                            let swept_t = self.already_swept_by(i, self.team);
                            let no_win_guard = self.no_win_escape_guard(i);
                            let swept_on_loss = no_win_guard.and_then(|(_, sl)| sl);
                            if swept_t {
                                self.post_clause_lits([!dw, swept_or_absent]);
                            } else if let Some(not_loss_lit) = swept_on_loss {
                                self.post_clause_lits([!dw, not_loss_lit, swept_or_absent]);
                            }

                            // In a 2-club Seeding tie (no other division has an `eq0` winner), full 2-club WC chain applies!
                            let mut two_guard = vec![!dw];
                            two_guard.extend_from_slice(&other_div_eqs);
                            let false_lit = self.solver.get_false_literal();
                            self.post_eager_two_club_chain(&two_guard, i, false_lit, false);

                            let i_conf_den =
                                2 * i32::from(self.idx.scheduled_conf_games_count[i]);
                            if t_conf_den > 0
                                && i_conf_den > 0
                                && let Some((opt_win_esc, _)) = no_win_guard
                            {
                                let cdiff = LinExpr::cross_diff(
                                    &self.conf_exprs[self.team].clone(),
                                    i_conf_den,
                                    &self.conf_exprs[i].clone(),
                                    t_conf_den,
                                );
                                let (c_ge0, _) = self.ge_lit(&cdiff, 0);
                                let (c_gt0, _) = self.ge_lit(&cdiff, 1);
                                let mut cl_cge = vec![!dw, c_ge0];
                                if let Some(esc) = opt_win_esc {
                                    cl_cge.push(esc);
                                }
                                self.post_clause_lits(cl_cge);

                                // 3-club H2H-escape (`swp1` & `swp2`): when `i` swept `team` (in `base` or on `g0` loss),
                                // `team` MUST either beat `i` strictly on `ConferenceRecord` (`c_gt0`), OR:
                                //   - (`swp1`) have another division winner `j` (`!swept_by(j, team)`) with `conf(j) >= conf(team)`, AND
                                //   - (`swp2`) have another division winner `z` (`!already_swept_by(i, z)`) with `conf(z) >= conf(team)`!
                                if swept_t || swept_on_loss.is_some() {
                                    let mut esc_swp1 = vec![!dw, c_gt0];
                                    if !swept_t
                                        && let Some(not_loss_lit) = swept_on_loss
                                    {
                                        esc_swp1.push(not_loss_lit);
                                    }
                                    for (m, lits_m) in rescuer_lits.iter().enumerate() {
                                        if m != idx_div {
                                            esc_swp1.extend_from_slice(lits_m);
                                        }
                                    }
                                    self.post_clause_lits(esc_swp1);

                                    let d_i = self.idx.div_of[i];
                                    let mut esc_swp2 = vec![!dw, c_gt0];
                                    if !swept_t
                                        && let Some(not_loss_lit) = swept_on_loss
                                    {
                                        esc_swp2.push(not_loss_lit);
                                    }
                                    for &z in &all_dw_clubs {
                                        if self.idx.div_of[z] != d_i
                                            && !self.already_swept_by(i, z)
                                        {
                                            esc_swp2.push(dw_ceq_by_club[z].unwrap());
                                        }
                                    }
                                    self.post_clause_lits(esc_swp2);
                                }

                                let common2 = ClubSet(
                                    self.idx.scheduled_opp_mask[self.team]
                                        & self.idx.scheduled_opp_mask[i],
                                );
                                let (cm_t, cmd_t) = self.common_expr(self.team, common2);
                                let (cm_i, cmd_i) = self.common_expr(i, common2);
                                if cmd_t >= 8 && cmd_i >= 8 && !swept_t {
                                    let cmdiff2 = LinExpr::cross_diff(&cm_t, cmd_i, &cm_i, cmd_t);
                                    let (cm2_ge, _) = self.ge_lit(&cmdiff2, 0);
                                    let mut cl_cm2 = vec![!dw, c_gt0, cm2_ge];
                                    cl_cm2.extend_from_slice(&other_dw_ceq);
                                    if let Some(esc) = opt_win_esc {
                                        cl_cm2.push(esc);
                                    }
                                    self.post_clause_lits(cl_cm2);
                                }
                            }
                        }
                        div_all_swept_or_absent.push((has_eq_d, swept_or_absent));
                    }

                    // If >= 1 other division has an `eq0` winner AND every `eq0` division winner swept `team`,
                    // `team` loses at Step 1 (`HeadToHead` or `HeadToHeadSweep`)!
                    for &(has_eq_d, _) in &div_all_swept_or_absent {
                        let mut cl = vec![!has_eq_d];
                        for &(_, sa) in &div_all_swept_or_absent {
                            cl.push(!sa);
                        }
                        self.post_clause_lits(cl);
                    }
                }
            }
            (ClinchTarget::TopSeed, false) => {
                let dis: Vec<Literal> = rivals.iter().map(|&i| cnt_lits[i].unwrap()).collect();
                self.post_clause_lits(dis);
            }
            (ClinchTarget::Playoffs, true) => {
                let conf = self.idx.conf_of[self.team];
                let divs = self.idx.divs_of_conf[conf].clone();
                let mut w_own = self.solver.get_false_literal();
                let mut weights = Vec::new();
                let mut bools = Vec::new();
                for &i in &rivals {
                    weights.push(1);
                    bools.push(cnt_lits[i].unwrap());
                }
                for d in divs {
                    let in_d: Vec<usize> = rivals
                        .iter()
                        .copied()
                        .filter(|&i| self.idx.div_of[i] == d)
                        .collect();
                    if in_d.is_empty() {
                        continue;
                    }
                    let wd = self.solver.new_literal();
                    for &i in &in_d {
                        self.post_clause_lits([!cnt_lits[i].unwrap(), wd]);
                    }
                    let mut cov = vec![!wd];
                    for &i in &in_d {
                        cov.push(cnt_lits[i].unwrap());
                    }
                    self.post_clause_lits(cov);
                    if d == own_div {
                        w_own = wd;
                    }
                    weights.push(-1);
                    bools.push(wd);
                }
                if !self.pumpkin_globally_unsat {
                    let tag = self.solver.new_constraint_tag();
                    boolean_less_than_or_equals(
                        weights,
                        bools,
                        (self.rules.wild_cards as i32) - 1,
                        tag,
                    )
                    .implied_by(&mut self.solver, w_own);
                    if self.solver.is_inconsistent() {
                        self.pumpkin_globally_unsat = true;
                    }
                }

                // Eager multi-way conference-record dominance per other division (`nfl@2020`):
                // Whenever division `d != own_div` has >= 1 `eq0` club and NO `eq0` club `r` in `d` has
                // (`can_ever_beat(team, r)` OR `conf(team) >= conf(r)`), the division-pruned representative
                // of `d` is guaranteed to beat `team` (`win_eq[r] = eq0[r] && cnt[r]`)!
                if self.rules.id == "nfl@2020" {
                    let t_conf_den = 2 * i32::from(self.idx.scheduled_conf_games_count[self.team]);
                    let divs2 = self.idx.divs_of_conf[conf].clone();
                    if t_conf_den > 0 {
                        for d in divs2 {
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
                                let eq_r = self.eq0_lits[r].unwrap();
                                let cnt_r = cnt_lits[r].unwrap();
                                let win_eq = self.solver.new_literal();
                                self.post_clause_lits([!win_eq, eq_r]);
                                self.post_clause_lits([!win_eq, cnt_r]);
                                self.post_clause_lits([!eq_r, !cnt_r, win_eq]);
                                win_eqs.push(win_eq);

                                let esc = if self.can_ever_beat(self.team, r) {
                                    eq_r
                                } else {
                                    let r_conf_den = 2 * i32::from(self.idx.scheduled_conf_games_count[r]);
                                    if r_conf_den == 0 {
                                        eq_r
                                    } else {
                                        let cdiff = LinExpr::cross_diff(
                                            &self.conf_exprs[self.team].clone(),
                                            r_conf_den,
                                            &self.conf_exprs[r].clone(),
                                            t_conf_den,
                                        );
                                        let (t_ge_r, _) = self.ge_lit(&cdiff, 0);
                                        let e_lit = self.solver.new_literal();
                                        // e_lit <=> (eq_r && t_ge_r)
                                        self.post_clause_lits([!e_lit, eq_r]);
                                        self.post_clause_lits([!e_lit, t_ge_r]);
                                        self.post_clause_lits([!eq_r, !t_ge_r, e_lit]);
                                        e_lit
                                    }
                                };
                                escapes.push(esc);
                            }
                            for &c0 in &in_d {
                                let mut cl = vec![!self.eq0_lits[c0].unwrap()];
                                cl.extend_from_slice(&escapes);
                                cl.extend_from_slice(&win_eqs);
                                self.post_clause_lits(cl);
                            }

                            for &r in &in_d {
                                let mut cl = vec![!w_own, !self.ge0_lits[r].unwrap()];
                                for &j in &in_d {
                                    cl.push(cnt_lits[j].unwrap());
                                }
                                self.post_clause_lits(cl);
                            }
                        }

                        // Per other division `d != own_div`: `ueq[i] <=> (eq0[i] && !cnt[i])`,
                        // `rep[i]` (unique `DivisionOrder` leader among `ueq` in `d`), and
                        // `ceq[i] <=> (rep[i] && conf(i) >= conf(team))`!
                        let g_t = i64::from(self.idx.scheduled_games_count[self.team]);
                        let t_open_cnt = self.idx.team_games[self.team]
                            .iter()
                            .filter(|&&g| self.col_of_game[g].is_some())
                            .count() as i64;
                        let t_lo = self.base.pct_num(self.team);
                        let t_hi = t_lo + 2 * t_open_cnt;

                        let mut div_ueq: Vec<(
                            usize,
                            Vec<usize>,
                            Vec<Literal>,
                            Vec<Literal>,
                            Vec<Literal>,
                        )> = Vec::new();
                        for &d in &self.idx.divs_of_conf[conf] {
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
                                    hi * g_t >= t_lo * gi && lo * g_t <= t_hi * gi
                                })
                                .collect();
                            if in_d.is_empty() {
                                continue;
                            }
                            let hueq = self.solver.new_literal();
                            let mut ueq_lits = Vec::with_capacity(in_d.len());
                            let mut rep_lits = Vec::with_capacity(in_d.len());
                            let mut ceq_lits = Vec::with_capacity(in_d.len());
                            let mut cov = vec![!hueq];
                            let mut rep_cov = vec![!w_own, !hueq];
                            for &i in &in_d {
                                let eq_i = self.eq0_lits[i].unwrap();
                                let cnt_i = cnt_lits[i].unwrap();
                                let ueq = self.solver.new_literal();
                                self.post_clause_lits([!ueq, eq_i]);
                                self.post_clause_lits([!ueq, !cnt_i]);
                                self.post_clause_lits([!eq_i, cnt_i, ueq]);
                                self.post_clause_lits([!ueq, hueq]);
                                cov.push(ueq);
                                ueq_lits.push(ueq);

                                let rep = self.solver.new_literal();
                                self.post_clause_lits([!rep, ueq]);
                                rep_cov.push(rep);
                                rep_lits.push(rep);

                                let i_conf_den =
                                    2 * i32::from(self.idx.scheduled_conf_games_count[i]);
                                let ceq = if i_conf_den > 0 {
                                    let i_ge_t_expr = LinExpr::cross_diff(
                                        &self.conf_exprs[i].clone(),
                                        t_conf_den,
                                        &self.conf_exprs[self.team].clone(),
                                        i_conf_den,
                                    );
                                    let (i_ge_t, _) = self.ge_lit(&i_ge_t_expr, 0);
                                    let c = self.solver.new_literal();
                                    self.post_clause_lits([!c, rep]);
                                    self.post_clause_lits([!c, i_ge_t]);
                                    self.post_clause_lits([!rep, !i_ge_t, c]);
                                    c
                                } else {
                                    rep
                                };
                                ceq_lits.push(ceq);
                            }
                            self.post_clause_lits(cov);
                            self.post_clause_lits(rep_cov);
                            if !self.pumpkin_globally_unsat {
                                let tag = self.solver.new_constraint_tag();
                                boolean_less_than_or_equals(
                                    vec![1; rep_lits.len()],
                                    rep_lits.clone(),
                                    1,
                                    tag,
                                )
                                .post(&mut self.solver);
                                if self.solver.is_inconsistent() {
                                    self.pumpkin_globally_unsat = true;
                                }
                            }
                            div_ueq.push((d, in_d, ueq_lits, rep_lits, ceq_lits));
                        }

                        let mut ceq_of_club = [None::<Literal>; MAX_TEAMS];
                        let mut all_pooled: Vec<usize> = Vec::new();
                        for (_, in_d, _, _, ceq_lits) in &div_ueq {
                            for (&c_idx, &ceq) in in_d.iter().zip(ceq_lits.iter()) {
                                ceq_of_club[c_idx] = Some(ceq);
                                all_pooled.push(c_idx);
                            }
                        }

                        for idx_div in 0..div_ueq.len() {
                            let (d_cur, in_d, ueq_lits, rep_lits, _) = div_ueq[idx_div].clone();
                            let other_ceq: Vec<Literal> = all_pooled
                                .iter()
                                .copied()
                                .filter(|&z| self.idx.div_of[z] != d_cur)
                                .map(|z| ceq_of_club[z].unwrap())
                                .collect();

                            self.post_intra_div_leader_ordering(
                                &in_d,
                                &ueq_lits,
                                &rep_lits,
                                &[!w_own],
                            );

                            for (k, &i) in in_d.iter().enumerate() {
                                let rep = rep_lits[k];
                                let i_conf_den =
                                    2 * i32::from(self.idx.scheduled_conf_games_count[i]);
                                if i_conf_den <= 0 {
                                    continue;
                                }
                                let Some((opt_win_esc, swept_on_loss)) =
                                    self.no_win_escape_guard(i)
                                else {
                                    continue;
                                };
                                let cdiff = LinExpr::cross_diff(
                                    &self.conf_exprs[self.team].clone(),
                                    i_conf_den,
                                    &self.conf_exprs[i].clone(),
                                    t_conf_den,
                                );
                                let (t_conf_ge, _) = self.ge_lit(&cdiff, 0);
                                let (t_conf_gt, _) = self.ge_lit(&cdiff, 1);

                                let mut cl_cge = vec![!w_own, !rep, t_conf_ge];
                                if let Some(esc) = opt_win_esc {
                                    cl_cge.push(esc);
                                }
                                self.post_clause_lits(cl_cge);

                                let swept_t = self.already_swept_by(i, self.team);
                                if swept_t || swept_on_loss.is_some() {
                                    let mut swp1 = vec![!w_own, !rep, t_conf_gt];
                                    if !swept_t
                                        && let Some(not_loss_lit) = swept_on_loss
                                    {
                                        swp1.push(not_loss_lit);
                                    }
                                    for &z in &all_pooled {
                                        if self.idx.div_of[z] != d_cur
                                            && !self.already_swept_by(z, self.team)
                                        {
                                            swp1.push(ceq_of_club[z].unwrap());
                                        }
                                    }
                                    self.post_clause_lits(swp1);

                                    let mut swp2 = vec![!w_own, !rep, t_conf_gt];
                                    if !swept_t
                                        && let Some(not_loss_lit) = swept_on_loss
                                    {
                                        swp2.push(not_loss_lit);
                                    }
                                    for &z in &all_pooled {
                                        if self.idx.div_of[z] != d_cur
                                            && !self.already_swept_by(i, z)
                                        {
                                            swp2.push(ceq_of_club[z].unwrap());
                                        }
                                    }
                                    self.post_clause_lits(swp2);
                                }

                                let common2 = ClubSet(
                                    self.idx.scheduled_opp_mask[self.team]
                                        & self.idx.scheduled_opp_mask[i],
                                );
                                let (cm_t, cmd_t) = self.common_expr(self.team, common2);
                                let (cm_i, cmd_i) = self.common_expr(i, common2);
                                if cmd_t >= 8 && cmd_i >= 8 && !swept_t {
                                    let cmdiff2 = LinExpr::cross_diff(&cm_t, cmd_i, &cm_i, cmd_t);
                                    let (cm2_ge, _) = self.ge_lit(&cmdiff2, 0);
                                    let mut cl_cm2 = vec![!w_own, !rep, t_conf_gt, cm2_ge];
                                    cl_cm2.extend_from_slice(&other_ceq);
                                    if let Some(esc) = opt_win_esc {
                                        cl_cm2.push(esc);
                                    }
                                    self.post_clause_lits(cl_cm2);
                                }
                            }
                        }
                    }
                }
            }
            (ClinchTarget::Playoffs, false) => {
                let conf = self.idx.conf_of[self.team];
                let divs = self.idx.divs_of_conf[conf].clone();
                let t_conf_den = 2 * i32::from(self.idx.scheduled_conf_games_count[self.team]);
                let mut weights = Vec::new();
                let mut bools = Vec::new();
                for &i in &rivals {
                    weights.push(-1);
                    bools.push(cnt_lits[i].unwrap());
                }

                let mut wc_eq_of = [None::<Literal>; MAX_TEAMS];
                let mut wc_resc_of = [None::<Literal>; MAX_TEAMS];
                let mut other_div_groups: Vec<(usize, Vec<usize>, Vec<Literal>)> = Vec::new();

                for d in divs {
                    let in_d: Vec<usize> = rivals
                        .iter()
                        .copied()
                        .filter(|&i| self.idx.div_of[i] == d)
                        .collect();
                    if in_d.is_empty() {
                        continue;
                    }
                    let wd = self.solver.new_literal();
                    for &i in &in_d {
                        self.post_clause_lits([!cnt_lits[i].unwrap(), wd]);
                    }
                    let mut cov = vec![!wd];
                    for &i in &in_d {
                        cov.push(cnt_lits[i].unwrap());
                    }
                    self.post_clause_lits(cov);
                    if d == own_div {
                        self.post_clause_lits([wd]);
                    } else if self.rules.id == "nfl@2020" && t_conf_den > 0 {
                        let dw_lits: Vec<Literal> =
                            in_d.iter().map(|_| self.solver.new_literal()).collect();
                        let ge_lits_d: Vec<Literal> =
                            in_d.iter().map(|&i| self.ge0_lits[i].unwrap()).collect();
                        let no_gt_guard: Vec<Literal> =
                            in_d.iter().map(|&u| self.gt_lits[u].unwrap()).collect();
                        for (idx_i, &i) in in_d.iter().enumerate() {
                            let dw_i = dw_lits[idx_i];
                            self.post_clause_lits([!dw_i, self.ge0_lits[i].unwrap()]);
                            for &k in &in_d {
                                if k != i {
                                    self.post_clause_lits([
                                        !dw_i,
                                        self.gt_lits[i].unwrap(),
                                        !self.gt_lits[k].unwrap(),
                                    ]);
                                }
                            }

                            let eq_i = self.eq0_lits[i].unwrap();
                            let wc_eq = self.solver.new_literal();
                            self.post_clause_lits([!wc_eq, eq_i]);
                            self.post_clause_lits([!wc_eq, !dw_i]);
                            self.post_clause_lits([!eq_i, dw_i, wc_eq]);
                            wc_eq_of[i] = Some(wc_eq);

                            let i_conf_den =
                                2 * i32::from(self.idx.scheduled_conf_games_count[i]);
                            if !self.already_swept_by(self.team, i) && i_conf_den > 0 {
                                let idiff = LinExpr::cross_diff(
                                    &self.conf_exprs[i].clone(),
                                    t_conf_den,
                                    &self.conf_exprs[self.team].clone(),
                                    i_conf_den,
                                );
                                let (i_ge_t, _) = self.ge_lit(&idiff, 0);
                                let (i_gt_t, _) = self.ge_lit(&idiff, 1);
                                let cnt_i = cnt_lits[i].unwrap();
                                let resc = self.solver.new_literal();
                                self.post_clause_lits([!resc, wc_eq]);
                                self.post_clause_lits([!resc, i_ge_t]);
                                self.post_clause_lits([!resc, !cnt_i, !i_gt_t]);
                                wc_resc_of[i] = Some(resc);
                            }
                        }
                        if !self.pumpkin_globally_unsat {
                            let tag = self.solver.new_constraint_tag();
                            boolean_less_than_or_equals(
                                vec![1; dw_lits.len()],
                                dw_lits.clone(),
                                1,
                                tag,
                            )
                            .post(&mut self.solver);
                            if self.solver.is_inconsistent() {
                                self.pumpkin_globally_unsat = true;
                            }
                        }
                        for &ge in &ge_lits_d {
                            let mut cl = vec![!ge];
                            cl.extend_from_slice(&dw_lits);
                            self.post_clause_lits(cl);
                        }
                        self.post_intra_div_leader_ordering(
                            &in_d,
                            &ge_lits_d,
                            &dw_lits,
                            &no_gt_guard,
                        );
                        other_div_groups.push((d, in_d, dw_lits));
                    }
                    weights.push(1);
                    bools.push(wd);
                }

                let mut own_pruned_guard: Vec<Literal> = Vec::with_capacity(own_rivals.len());
                if own_rivals.len() >= 2 {
                    for &u in &own_rivals {
                        let eq_u = self.eq0_lits[u].unwrap();
                        let own_ahead = self.solver.new_literal();
                        self.post_clause_lits([!own_ahead, eq_u]);
                        let mut div_ord_guard = vec![!eq_u];
                        for &j in &own_rivals {
                            if j != u {
                                div_ord_guard.push(self.eq0_lits[j].unwrap());
                            }
                        }
                        self.post_eager_two_club_chain(&div_ord_guard, u, own_ahead, true);

                        let pruned_by_u = self.solver.new_literal();
                        self.post_clause_lits([!pruned_by_u, own_ahead]);
                        let mut other_ge = vec![!pruned_by_u];
                        for &w in &own_rivals {
                            if w != u {
                                other_ge.push(self.ge0_lits[w].unwrap());
                            }
                        }
                        self.post_clause_lits(other_ge);
                        own_pruned_guard.push(pruned_by_u);
                    }
                }

                for (d, in_d, dw_lits) in other_div_groups {
                    let third_div_eqs: Vec<Literal> = rivals
                        .iter()
                        .copied()
                        .filter(|&z| self.idx.div_of[z] != own_div && self.idx.div_of[z] != d)
                        .filter_map(|z| wc_eq_of[z])
                        .collect();

                    for (idx_i, &i) in in_d.iter().enumerate() {
                        let dw_i = dw_lits[idx_i];
                        let cnt_i = cnt_lits[i].unwrap();
                        let gt_i = self.gt_lits[i].unwrap();
                        let eq_i = self.eq0_lits[i].unwrap();

                        let mut two_guard = vec![dw_i, gt_i, !eq_i];
                        two_guard.extend_from_slice(&own_pruned_guard);
                        two_guard.extend_from_slice(&third_div_eqs);
                        self.post_eager_two_club_chain(&two_guard, i, cnt_i, false);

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
                                let p_expr = LinExpr::from_raw(0, vec![(gk, 1)]);
                                let (wh, _) = self.ge_lit(&p_expr, 2);
                                let (wha, _) = self.ge_lit(&p_expr, 1);
                                if self.idx.home[g0] == i { wh } else { !wha }
                            });
                            let i_conf_den =
                                2 * i32::from(self.idx.scheduled_conf_games_count[i]);
                            if i_conf_den > 0 {
                                let idiff = LinExpr::cross_diff(
                                    &self.conf_exprs[i].clone(),
                                    t_conf_den,
                                    &self.conf_exprs[self.team].clone(),
                                    i_conf_den,
                                );
                                let (i_ge_t, _) = self.ge_lit(&idiff, 0);
                                let mut cge_cl = vec![!cnt_i, dw_i, gt_i, i_ge_t];
                                cge_cl.extend_from_slice(&own_pruned_guard);
                                if let Some(iw) = opt_i_wins_g0 {
                                    cge_cl.push(iw);
                                }
                                self.post_clause_lits(cge_cl);

                                let can_team_sweep_i = self.base.h2h_t[self.team * MAX_TEAMS + i] == 0
                                    && ((self.base.h2h_w[self.team * MAX_TEAMS + i] > 0
                                        && open_it.is_empty())
                                        || open_it.len() == 1);
                                if can_team_sweep_i {
                                    let opt_team_not_win_g0 = open_it.first().map(|&g0| {
                                        let gk = self.col_of_game[g0].unwrap();
                                        let p_expr = LinExpr::from_raw(0, vec![(gk, 1)]);
                                        let (wh, _) = self.ge_lit(&p_expr, 2);
                                        let (wha, _) = self.ge_lit(&p_expr, 1);
                                        if self.idx.home[g0] == self.team { !wha } else { wh }
                                    });

                                    let mut swp_entry1 = vec![!cnt_i, dw_i, gt_i];
                                    swp_entry1.extend_from_slice(&own_pruned_guard);
                                    if let Some(tnw) = opt_team_not_win_g0 {
                                        swp_entry1.push(tnw);
                                    }
                                    for &z in &rivals {
                                        if self.idx.div_of[z] != own_div
                                            && self.idx.div_of[z] != d
                                            && !self.already_swept_by(self.team, z)
                                            && let Some(weq) = wc_eq_of[z]
                                        {
                                            swp_entry1.push(weq);
                                        }
                                    }
                                    self.post_clause_lits(swp_entry1);

                                    let mut swp_entry2 = vec![!cnt_i, dw_i, gt_i];
                                    swp_entry2.extend_from_slice(&own_pruned_guard);
                                    if let Some(tnw) = opt_team_not_win_g0 {
                                        swp_entry2.push(tnw);
                                    }
                                    for &z in &rivals {
                                        if self.idx.div_of[z] != own_div
                                            && self.idx.div_of[z] != d
                                            && !self.already_swept_by(z, i)
                                            && let Some(weq) = wc_eq_of[z]
                                        {
                                            swp_entry2.push(weq);
                                        }
                                    }
                                    self.post_clause_lits(swp_entry2);

                                    let (i_gt_t, _) = self.ge_lit(&idiff, 1);
                                    let mut swp_cl = vec![!cnt_i, dw_i, gt_i, i_gt_t];
                                    swp_cl.extend_from_slice(&own_pruned_guard);
                                    if let Some(tnw) = opt_team_not_win_g0 {
                                        swp_cl.push(tnw);
                                    }
                                    for &z in &rivals {
                                        if self.idx.div_of[z] != own_div
                                            && self.idx.div_of[z] != d
                                            && !self.already_swept_by(z, i)
                                            && let Some(rc) = wc_resc_of[z]
                                        {
                                            swp_cl.push(rc);
                                        }
                                    }
                                    self.post_clause_lits(swp_cl);
                                }
                            }
                        }
                    }
                }
                if !self.pumpkin_globally_unsat {
                    let tag = self.solver.new_constraint_tag();
                    boolean_less_than_or_equals(weights, bools, -(self.rules.wild_cards as i32), tag)
                        .post(&mut self.solver);
                    if self.solver.is_inconsistent() {
                        self.pumpkin_globally_unsat = true;
                    }
                }
            }
        }
    }

    fn can_ever_beat(&self, a: usize, b: usize) -> bool {
        if self.base.h2h_w[a * MAX_TEAMS + b] > 0 {
            return true;
        }
        self.idx.team_games[a].iter().any(|&g| {
            self.base.result[g] == Outcome::Unplayed && self.idx.opponent(g, a) == b
        })
    }

    /// True iff `a` has already swept `b` in `self.base` (>0 wins, 0 losses, 0 ties, and 0 open games between them).
    fn already_swept_by(&self, a: usize, b: usize) -> bool {
        if self.base.h2h_w[a * MAX_TEAMS + b] == 0
            || self.base.h2h_w[b * MAX_TEAMS + a] > 0
            || self.base.h2h_t[a * MAX_TEAMS + b] > 0
        {
            return false;
        }
        !self.idx.team_games[a].iter().any(|&g| {
            self.base.result[g] == Outcome::Unplayed && self.idx.opponent(g, a) == b
        })
    }

    fn no_win_escape_guard(&mut self, i: usize) -> Option<(Option<Literal>, Option<Literal>)> {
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
        let p_expr = LinExpr::from_raw(0, vec![(gk, 1)]);
        let is_home = self.idx.home[g0] == self.team;
        let (wh, _) = self.ge_lit(&p_expr, 2);
        let (wha, _) = self.ge_lit(&p_expr, 1);
        let win_lit = if is_home { wh } else { !wha };
        let sweep_not_loss_lit = if self.base.h2h_t[self.team * MAX_TEAMS + i] == 0 {
            Some(if is_home { wha } else { !wh })
        } else {
            None
        };
        Some((Some(win_lit), sweep_not_loss_lit))
    }

    fn post_intra_div_leader_ordering(
        &mut self,
        in_d: &[usize],
        member_lits: &[Literal],
        leader_lits: &[Literal],
        extra_guard: &[Literal],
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
                    base_guard.push(!member_lits[m_idx]);
                } else {
                    base_guard.push(member_lits[m_idx]);
                }
            }
            let h2h_all: Vec<(usize, LinExpr, i32)> = set_cs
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
                let rep_w = leader_lits[kw];
                let (_, ref hw, hdw) = *h2h_all.iter().find(|&&(c, _, _)| c == w_club).unwrap();
                let hw = hw.clone();

                if mask.count_ones() == 2 {
                    let &(j_club, ref hj, hdj) =
                        h2h_all.iter().find(|&&(c, _, _)| c != w_club).unwrap();
                    let mut step_guard = base_guard.clone();
                    step_guard.push(!rep_w);

                    let hdiff = LinExpr::cross_diff(&hw, hdj, hj, hdw);
                    let (h_ge, _) = self.ge_lit(&hdiff, 0);
                    let (h_gt, _) = self.ge_lit(&hdiff, 1);
                    let mut c1 = step_guard.clone();
                    c1.push(h_ge);
                    self.post_clause_lits(c1);
                    step_guard.push(h_gt);

                    let ddw = 2 * i32::from(self.idx.scheduled_div_games_count[w_club]);
                    let ddj = 2 * i32::from(self.idx.scheduled_div_games_count[j_club]);
                    if ddw > 0 && ddj > 0 {
                        let ddiff = LinExpr::cross_diff(
                            &self.div_exprs[w_club].clone(),
                            ddj,
                            &self.div_exprs[j_club].clone(),
                            ddw,
                        );
                        let (d_ge, _) = self.ge_lit(&ddiff, 0);
                        let (d_gt, _) = self.ge_lit(&ddiff, 1);
                        let mut c2 = step_guard.clone();
                        c2.push(d_ge);
                        self.post_clause_lits(c2);
                        step_guard.push(d_gt);

                        let cm_set = ClubSet(
                            self.idx.scheduled_opp_mask[w_club]
                                & self.idx.scheduled_opp_mask[j_club],
                        );
                        let (cmw, cmdw) = self.common_expr(w_club, cm_set);
                        let (cmj, cmdj) = self.common_expr(j_club, cm_set);
                        if cmdw > 0 && cmdj > 0 {
                            let cmdiff = LinExpr::cross_diff(&cmw, cmdj, &cmj, cmdw);
                            let (cm_ge, _) = self.ge_lit(&cmdiff, 0);
                            let (cm_gt, _) = self.ge_lit(&cmdiff, 1);
                            let mut c3 = step_guard.clone();
                            c3.push(cm_ge);
                            self.post_clause_lits(c3);
                            step_guard.push(cm_gt);

                            let cdw = 2 * i32::from(self.idx.scheduled_conf_games_count[w_club]);
                            let cdj = 2 * i32::from(self.idx.scheduled_conf_games_count[j_club]);
                            if cdw > 0 && cdj > 0 {
                                let kdiff = LinExpr::cross_diff(
                                    &self.conf_exprs[w_club].clone(),
                                    cdj,
                                    &self.conf_exprs[j_club].clone(),
                                    cdw,
                                );
                                let (k_ge, _) = self.ge_lit(&kdiff, 0);
                                let mut c4 = step_guard;
                                c4.push(k_ge);
                                self.post_clause_lits(c4);
                            }
                        }
                    }
                } else {
                    let mut any_h_gt = Vec::new();
                    for &(j_club, ref hj, hdj) in &h2h_all {
                        if j_club == w_club {
                            continue;
                        }
                        let hdiff = LinExpr::cross_diff(&hw, hdj, hj, hdw);
                        let (h_ge, _) = self.ge_lit(&hdiff, 0);
                        let (h_gt, _) = self.ge_lit(&hdiff, 1);
                        let mut c1 = base_guard.clone();
                        c1.push(!rep_w);
                        c1.push(h_ge);
                        self.post_clause_lits(c1);
                        any_h_gt.push(h_gt);
                    }
                    let ddw = 2 * i32::from(self.idx.scheduled_div_games_count[w_club]);
                    if ddw > 0 {
                        for &(j_club, _, _) in &h2h_all {
                            if j_club == w_club {
                                continue;
                            }
                            let ddj = 2 * i32::from(self.idx.scheduled_div_games_count[j_club]);
                            if ddj > 0 {
                                let ddiff = LinExpr::cross_diff(
                                    &self.div_exprs[w_club].clone(),
                                    ddj,
                                    &self.div_exprs[j_club].clone(),
                                    ddw,
                                );
                                let (d_ge, _) = self.ge_lit(&ddiff, 0);
                                let mut c2 = base_guard.clone();
                                c2.push(!rep_w);
                                c2.extend_from_slice(&any_h_gt);
                                c2.push(d_ge);
                                self.post_clause_lits(c2);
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
                        let hdiff_wj = LinExpr::cross_diff(&hw, hdj, hj, hdw);
                        let (w_gt_j, _) = self.ge_lit(&hdiff_wj, 1);
                        let mut rest_cl = base_guard.clone();
                        rest_cl.push(!rep_w);
                        rest_cl.push(w_gt_j);
                        for &(k_club, ref hk, hdk) in &h2h_all {
                            if k_club != w_club && k_club != j_club {
                                let hdiff_wk = LinExpr::cross_diff(&hw, hdk, hk, hdw);
                                let (w_gt_k, _) = self.ge_lit(&hdiff_wk, 1);
                                rest_cl.push(!w_gt_k);
                            }
                        }
                        let diff2 = LinExpr::cross_diff(&r2w, d2j, &r2j, d2w);
                        let (h2_ge, _) = self.ge_lit(&diff2, 0);
                        let (h2_gt, _) = self.ge_lit(&diff2, 1);
                        let mut rest_h2 = rest_cl.clone();
                        rest_h2.push(h2_ge);
                        self.post_clause_lits(rest_h2);

                        let ddj = 2 * i32::from(self.idx.scheduled_div_games_count[j_club]);
                        if ddw > 0 && ddj > 0 {
                            let ddiff = LinExpr::cross_diff(
                                &self.div_exprs[w_club].clone(),
                                ddj,
                                &self.div_exprs[j_club].clone(),
                                ddw,
                            );
                            let (d2_ge, _) = self.ge_lit(&ddiff, 0);
                            rest_cl.push(h2_gt);
                            rest_cl.push(d2_ge);
                            self.post_clause_lits(rest_cl);
                        }
                    }
                }
            }
        }
    }

    /// Posts exact 2-club linear tiebreak implications for `{self.team, i}` under `guard_neg`:
    /// - When `i` strictly wins an active linear step (all prior steps tied), forces `cnt` true (`!cnt` if `team` wins and `both_dirs` is true).
    fn post_eager_two_club_chain(
        &mut self,
        guard_neg: &[Literal],
        i: usize,
        cnt: Literal,
        is_division: bool,
    ) {
        self.post_eager_two_club_chain_inner(guard_neg, i, cnt, is_division, true);
    }

    fn post_eager_two_club_chain_inner(
        &mut self,
        guard_neg: &[Literal],
        i: usize,
        cnt: Literal,
        is_division: bool,
        emit_team_wins: bool,
    ) {
        let mut pair = ClubSet::EMPTY;
        pair.insert(self.team);
        pair.insert(i);

        let mut steps_exprs: Vec<(LinExpr, i32, LinExpr, i32)> = Vec::with_capacity(4);

        // 1. Head-to-head
        let (h_t, hd_t) = self.h2h_expr(self.team, pair);
        let (h_i, hd_i) = self.h2h_expr(i, pair);
        if hd_t > 0 && hd_i > 0 {
            steps_exprs.push((h_t, hd_t, h_i, hd_i));
        }

        if is_division {
            // 2. Division record
            let dd_t = 2 * i32::from(self.idx.scheduled_div_games_count[self.team]);
            let dd_i = 2 * i32::from(self.idx.scheduled_div_games_count[i]);
            if dd_t > 0 && dd_i > 0 {
                steps_exprs.push((self.div_exprs[self.team].clone(), dd_t, self.div_exprs[i].clone(), dd_i));
            }
            // 3. Common games (min 0)
            let common = ClubSet(self.idx.scheduled_opp_mask[self.team] & self.idx.scheduled_opp_mask[i]);
            let (cm_t, cmd_t) = self.common_expr(self.team, common);
            let (cm_i, cmd_i) = self.common_expr(i, common);
            if cmd_t > 0 && cmd_i > 0 {
                steps_exprs.push((cm_t, cmd_t, cm_i, cmd_i));
            }
            // 4. Conference record
            let cd_t = 2 * i32::from(self.idx.scheduled_conf_games_count[self.team]);
            let cd_i = 2 * i32::from(self.idx.scheduled_conf_games_count[i]);
            if cd_t > 0 && cd_i > 0 {
                steps_exprs.push((self.conf_exprs[self.team].clone(), cd_t, self.conf_exprs[i].clone(), cd_i));
            }
        } else {
            // Wild card / Seeding 2-club: 2. Conference record, 3. Common games (min 4 -> den >= 8)
            let cd_t = 2 * i32::from(self.idx.scheduled_conf_games_count[self.team]);
            let cd_i = 2 * i32::from(self.idx.scheduled_conf_games_count[i]);
            if cd_t > 0 && cd_i > 0 {
                steps_exprs.push((self.conf_exprs[self.team].clone(), cd_t, self.conf_exprs[i].clone(), cd_i));
            }
            let common = ClubSet(self.idx.scheduled_opp_mask[self.team] & self.idx.scheduled_opp_mask[i]);
            let (cm_t, cmd_t) = self.common_expr(self.team, common);
            let (cm_i, cmd_i) = self.common_expr(i, common);
            if cmd_t >= 8 && cmd_i >= 8 {
                steps_exprs.push((cm_t, cmd_t, cm_i, cmd_i));
            }
        }

        let false_lit = self.solver.get_false_literal();
        let mut prior_eq_neg: Vec<Literal> = guard_neg.to_vec();

        for (e_t, d_t, e_i, d_i) in steps_exprs {
            // diff_i_gt_t = e_i * d_t - e_t * d_i
            let diff = LinExpr::cross_diff(&e_i, d_t, &e_t, d_i);
            let (i_gt_t, _) = self.ge_lit(&diff, 1);
            let (i_ge_t, _) = self.ge_lit(&diff, 0);

            // If prior steps tied AND i_gt_t => cnt is true!
            let mut cl_i_wins = prior_eq_neg.clone();
            cl_i_wins.push(!i_gt_t);
            cl_i_wins.push(cnt);
            self.post_clause_lits(cl_i_wins);

            // If prior steps tied AND t_gt_i (!i_ge_t) => cnt is false! (Only needed when `cnt != false_lit`)
            if emit_team_wins && cnt != false_lit {
                let mut cl_t_wins = prior_eq_neg.clone();
                cl_t_wins.push(i_ge_t);
                cl_t_wins.push(!cnt);
                self.post_clause_lits(cl_t_wins);
            }

            // To reach the next step, this step must tie (`!i_gt_t` AND `i_ge_t`), so negated premise adds `i_gt_t` and `!i_ge_t`?
            // Wait: in CNF, `NOT(A && B)` is `!A || !B` (a single clause!). Pushing BOTH `!A` and `!B` to `prior_eq_neg`!
            prior_eq_neg.push(i_gt_t);
            prior_eq_neg.push(!i_ge_t);
        }
    }

    pub fn has_mip_backend(&self) -> bool {
        self.linear_highs.is_some() || self.highs.is_some()
    }

    fn ensure_linear_highs(&mut self) -> bool {
        if !self.allow_highs {
            return false;
        }
        if self.linear_highs.is_none() && highs_available() {
            self.linear_highs = HighsCegarBackend::new(
                self.idx,
                &self.base,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                self.all_ties,
                self.open_games.clone(),
                self.col_of_game.clone(),
                self.week_games.clone(),
                self.week_col.clone(),
                false,
            );
        }
        self.linear_highs.is_some()
    }

    fn ensure_highs(&mut self) -> bool {
        if !self.allow_highs {
            return false;
        }
        if self.highs.is_none() && highs_available() {
            self.highs = HighsCegarBackend::new(
                self.idx,
                &self.base,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                self.all_ties,
                self.open_games.clone(),
                self.col_of_game.clone(),
                self.week_games.clone(),
                self.week_col.clone(),
                true,
            );
        }
        self.highs.is_some()
    }

    /// Solves `cube` together with an optional SOV half-win range `[min_half_wins, max_half_wins]`
    /// over `sov_week_vars = &[(week_var_idx, favor_home)]`.
    pub fn solve_cube_with_sov_bounds(
        &mut self,
        cube: &[u8],
        sov_week_vars: &[(usize, bool)],
        min_half_wins: Option<i64>,
        max_half_wins: Option<i64>,
        timeout: Option<Duration>,
    ) -> CegarAnswer {
        if sov_week_vars.is_empty() || (min_half_wins.is_none() && max_half_wins.is_none()) {
            return self.solve_cube(cube, timeout);
        }
        let mut col_pairs: Vec<(usize, bool)> = Vec::with_capacity(sov_week_vars.len());
        for &(wv, fav_h) in sov_week_vars {
            if let Some(k) = self.week_col[wv] {
                col_pairs.push((k, fav_h));
            }
        }
        if self.ensure_highs() {
            let highs = self.highs.as_mut().unwrap();
            let is_verified = highs.verifies_presolve_off();
            let prev = highs.total_cuts_added;
            let ans = highs.solve_cube_with_sov_bounds(
                cube,
                &col_pairs,
                min_half_wins,
                max_half_wins,
                timeout,
            );
            self.total_cuts_added += highs.total_cuts_added - prev;
            if matches!(ans, CegarAnswer::Unsat { .. }) {
                self.used_highs = true;
                if !is_verified {
                    self.used_unconfirmed_highs = true;
                }
            }
            return ans;
        }

        // Pure-Rust fallback if `libhighs` is not installed: reify linear bounds in `pumpkin-core`!
        if self.pumpkin_globally_unsat {
            return CegarAnswer::Unsat {
                core_cube: vec![MASK_ANY; self.week_games.len()],
                cegar_cuts: 0,
            };
        }
        let mut raw_terms: Vec<(usize, i32)> = Vec::with_capacity(col_pairs.len());
        let mut c0 = 0i32;
        for &(k, fav_h) in &col_pairs {
            if fav_h {
                raw_terms.push((k, 1));
            } else {
                c0 += 2;
                raw_terms.push((k, -1));
            }
        }
        let expr = LinExpr::from_raw(c0, raw_terms);
        let mut extra_preds = Vec::new();
        let mut added_var = false;
        if let Some(lb) = min_half_wins {
            let (lit, nv) = self.ge_lit(&expr, lb as i32);
            added_var |= nv;
            extra_preds.push(lit.get_true_predicate());
        }
        if let Some(ub) = max_half_wins {
            let (lit, nv) = self.ge_lit(&expr, (ub + 1) as i32);
            added_var |= nv;
            extra_preds.push((!lit).get_true_predicate());
        }
        if added_var && !self.pumpkin_globally_unsat {
            self.brancher = self.solver.default_brancher();
        }
        let ans = self.solve_cube_pumpkin(cube, &extra_preds, timeout, false);
        if matches!(ans, CegarAnswer::Unsat { .. }) {
            self.used_highs = true;
        }
        ans
    }

    pub fn solve_cube(&mut self, cube: &[u8], timeout: Option<Duration>) -> CegarAnswer {
        debug_assert_eq!(cube.len(), self.week_games.len());
        if self.open_games.is_empty() {
            let ok = verify_completion(
                self.idx,
                &self.base,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                self.all_ties,
                None,
            );
            return if ok {
                CegarAnswer::Sat {
                    witness_results: self.base.result.clone(),
                    cegar_cuts: 0,
                }
            } else {
                CegarAnswer::Unsat {
                    core_cube: vec![MASK_ANY; self.week_games.len()],
                    cegar_cuts: 0,
                }
            };
        }

        for (v, &mask) in cube.iter().enumerate() {
            if mask == 0 {
                let mut core_cube = vec![MASK_ANY; self.week_games.len()];
                core_cube[v] = 0;
                return CegarAnswer::Unsat {
                    core_cube,
                    cegar_cuts: 0,
                };
            }
        }

        let started = std::time::Instant::now();
        let overall_deadline = timeout.map(|d| started + d);
        self.last_unsat_by_solver = false;
        self.last_unsat_used_sov = false;
        self.last_unsat_confirmed = false;
        self.last_unverified_witness = None;

        // Stage 0: Fast first-principles points-only dominance branch-and-bound (`by_solver = false`)!
        if !self.all_ties && !self.force_highs {
            if let Some((false, _)) = points_branch_and_bound(
                self.idx,
                &self.base,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                false,
                true,
                &self.week_games,
                cube,
                None,
                32_768,
                overall_deadline,
            ) {
                let mut core_cube = cube.to_vec();
                for v in (0..core_cube.len()).rev() {
                    if core_cube[v] == MASK_ANY {
                        continue;
                    }
                    let prev = core_cube[v];
                    core_cube[v] = MASK_ANY;
                    if !matches!(
                        points_branch_and_bound(
                            self.idx,
                            &self.base,
                            self.rules,
                            self.team,
                            self.target,
                            self.want_make,
                            false,
                            true,
                            &self.week_games,
                            &core_cube,
                            None,
                            8_192,
                            overall_deadline,
                        ),
                        Some((false, _))
                    ) {
                        core_cube[v] = prev;
                    }
                }
                self.last_unsat_confirmed = true;
                return CegarAnswer::Unsat {
                    core_cube,
                    cegar_cuts: 0,
                };
            }
            if let Some((true, Some(witness_results))) = points_branch_and_bound(
                self.idx,
                &self.base,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                false,
                false,
                &self.week_games,
                cube,
                None,
                32_768,
                overall_deadline,
            ) {
                return CegarAnswer::Sat {
                    witness_results,
                    cegar_cuts: 0,
                };
            }
        }

        // Stage 1a: Fast (< 1ms) Luby-restarted domain-specific witness search over crossing games!
        if !self.force_highs
            && let Some(witness_results) = self.fast_luby_witness_search(cube)
        {
            return CegarAnswer::Sat {
                witness_results,
                cegar_cuts: 0,
            };
        }

        // Stage 1b–1e: Exact solver cascade (`exact.ts:2150-2185`):
        //   1b. Fast 4,096-node game-only Luby search (`by_solver = false`, <= 25ms when HiGHS active)
        //   1c. One-shot compact necessary-condition MIP (`OneshotPhase::Base`, `presolve = on & off`, ~5-30ms)
        //   1d. Status-first network-flow search (`D80`, `40,000` cond + `8,000` uncond, `by_solver = false`)
        //   1e. One-shot SOV necessary-condition MIP (`OneshotPhase::Sov`, `presolve = on & off`, ~20-80ms)
        let can_escalate = self.allow_highs && highs_available();
        if !self.all_ties && !self.force_highs {
            if !can_escalate {
                let is_pt = !cube.contains(&MASK_ANY);
                let (comb_nodes, base_cap) = if self.week_games.is_empty() || is_pt {
                    (250_000, Duration::from_millis(1_800))
                } else {
                    (80_000, Duration::from_millis(300))
                };
                let comb_cap = match timeout {
                    Some(lim) => base_cap.min((lim * 3 / 5).max(Duration::from_millis(30))),
                    None => base_cap,
                };
                let comb_dl = match overall_deadline {
                    Some(dl) => Some(dl.min(std::time::Instant::now() + comb_cap)),
                    None => Some(std::time::Instant::now() + comb_cap),
                };
                match exact_combinatorial_search(
                    self.idx,
                    &self.base,
                    self.rules,
                    self.team,
                    self.target,
                    self.want_make,
                    false,
                    &self.week_games,
                    cube,
                    comb_nodes,
                    comb_dl,
                ) {
                    Some((true, Some(witness_results))) => {
                        return CegarAnswer::Sat {
                            witness_results,
                            cegar_cuts: 0,
                        };
                    }
                    Some((false, _)) => {
                        self.last_unsat_by_solver = false;
                        self.last_unsat_used_sov = true;
                        self.last_unsat_confirmed = true;
                        return CegarAnswer::Unsat {
                            core_cube: cube.to_vec(),
                            cegar_cuts: 0,
                        };
                    }
                    _ => {}
                }
            } else if !(self.in_marco
                && self.want_make
                && self.has_mip_backend()
                && (self.open_games.len() <= 50 || !cube.contains(&MASK_ANY)))
            {
                let open_week_cnt = self
                    .week_games
                    .iter()
                    .enumerate()
                    .filter(|&(v, &wg)| {
                        self.base.result[wg] == Outcome::Unplayed
                            && (cube[v] & MASK_ANY).count_ones() > 1
                    })
                    .count();
                let stage1_dl =
                    if self.want_make
                        && !self.week_games.is_empty()
                        && ((self.in_marco
                            && (self.linear_highs.is_some() || self.highs.is_some()))
                            || (self.highs.is_some()
                                && (self.open_games.len() <= 50 || open_week_cnt <= 2)))
                    {
                        let fast_cap = started + Duration::from_millis(120);
                        Some(overall_deadline.map_or(fast_cap, |dl| dl.min(fast_cap)))
                    } else {
                        match timeout {
                            Some(lim) => {
                                let num = if self.in_marco && self.open_games.len() > 36 && !self.week_games.is_empty() {
                                    3
                                } else {
                                    4
                                };
                                Some(started + (lim * num / 5))
                            }
                            None => overall_deadline,
                        }
                    };

                // Fast exact `pumpkin-core` LCG probe on MARCO point cubes (`open_week_cnt == 0`) FIRST:
                // extracts 2-4 literal `UnsatCore`s in < 1ms without setting false `last_unsat_used_sov`!
                if open_week_cnt == 0
                    && !self.week_games.is_empty()
                    && !self.pumpkin_timed_out
                    && self.pumpkin_timeouts < 10
                {
                    let p_cap = Duration::from_millis(40);
                    let p_lim = Some(stage1_dl.map_or(p_cap, |dl| {
                        dl.saturating_duration_since(std::time::Instant::now())
                            .min(p_cap)
                    }));
                    let p_ans = self.solve_cube_pumpkin(cube, &[], p_lim, true);
                    if !matches!(p_ans, CegarAnswer::Unknown) {
                        if matches!(p_ans, CegarAnswer::Unsat { .. }) {
                            self.used_highs = true;
                            self.last_unsat_by_solver = true;
                            self.last_unsat_used_sov = self.pumpkin_used_sov;
                            self.last_unsat_confirmed = true;
                        }
                        return p_ans;
                    }
                }

                // 1b. Fast 4,096-node game-only Luby search (`<= 25ms`, `by_solver = false`) for `clinch` / `'topdown'`!
                if !self.in_marco {
                    let fast_dl = match stage1_dl {
                        Some(dl) => {
                            Some(dl.min(std::time::Instant::now() + Duration::from_millis(25)))
                        }
                        None => Some(std::time::Instant::now() + Duration::from_millis(25)),
                    };
                    match exact_combinatorial_search_game_only(
                        self.idx,
                        &self.base,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        false,
                        &self.week_games,
                        cube,
                        4_096,
                        fast_dl,
                    ) {
                        Some((true, Some(witness_results))) => {
                            return CegarAnswer::Sat {
                                witness_results,
                                cegar_cuts: 0,
                            };
                        }
                        Some((false, _)) => {
                            let mut core_cube = cube.to_vec();
                            for v in (0..core_cube.len()).rev() {
                                if core_cube[v] == MASK_ANY {
                                    continue;
                                }
                                let prev = core_cube[v];
                                core_cube[v] = MASK_ANY;
                                let drop_dl = match stage1_dl {
                                    Some(dl) => Some(
                                        dl.min(
                                            std::time::Instant::now() + Duration::from_millis(10),
                                        ),
                                    ),
                                    None => {
                                        Some(std::time::Instant::now() + Duration::from_millis(10))
                                    }
                                };
                                if !matches!(
                                    exact_combinatorial_search_game_only(
                                        self.idx,
                                        &self.base,
                                        self.rules,
                                        self.team,
                                        self.target,
                                        self.want_make,
                                        false,
                                        &self.week_games,
                                        &core_cube,
                                        2_048,
                                        drop_dl,
                                    ),
                                    Some((false, _))
                                ) {
                                    core_cube[v] = prev;
                                }
                            }
                            self.last_unsat_by_solver = false;
                            self.last_unsat_used_sov = true;
                            self.last_unsat_confirmed = true;
                            return CegarAnswer::Unsat {
                                core_cube,
                                cegar_cuts: 0,
                            };
                        }
                        _ => {}
                    }
                }

                // Fast status-first probe (`D80`, `refine_depth = 3` per `exact.ts:594`) for `!self.want_make` (`Clinch`)
                // on `clinch` and mid-season `'topdown'` before building a `clinchModel` MIP!
                if !self.want_make && (self.week_games.is_empty() || !self.in_marco) {
                    let pre_cap = std::time::Instant::now() + Duration::from_millis(30);
                    let pre_dl = Some(stage1_dl.map_or(pre_cap, |dl| dl.min(pre_cap)));
                    let (pre_out, _, pre_unv, _) = status_first_search_ext(
                        self.idx,
                        &self.base,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        self.wins_out,
                        false,
                        true,
                        &self.week_games,
                        cube,
                        16_000,
                        pre_dl,
                        3,
                        false,
                    );
                    if let Some(uw) = pre_unv {
                        self.last_unverified_witness.get_or_insert(uw);
                    }
                    match pre_out {
                        Some((true, Some(witness_results))) => {
                            return CegarAnswer::Sat {
                                witness_results,
                                cegar_cuts: 0,
                            };
                        }
                        Some((false, _)) => {
                            self.last_unsat_by_solver = false;
                            self.last_unsat_used_sov = true;
                            self.last_unsat_confirmed = true;
                            return CegarAnswer::Unsat {
                                core_cube: cube.to_vec(),
                                cegar_cuts: 0,
                            };
                        }
                        _ => {}
                    }
                }

                if self.week_games.is_empty() || !self.in_marco {
                // 1c. One-shot compact necessary-condition Base MIP (`presolve = on & off` verified on clinch, D80/D83!)
                let base_confirm = self.week_games.is_empty() || self.want_make;
                let base_ans = if base_confirm {
                    solve_oneshot_milp(
                        self.idx,
                        &self.base,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        &self.week_games,
                        cube,
                        OneshotPhase::Base,
                        stage1_dl,
                    )
                } else {
                    let base_cap = std::time::Instant::now() + Duration::from_millis(250);
                    let base_dl = Some(stage1_dl.map_or(base_cap, |dl| dl.min(base_cap)));
                    solve_oneshot_explore(
                        self.idx,
                        &self.base,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        &self.week_games,
                        cube,
                        OneshotPhase::Base,
                        base_dl,
                    )
                };
                match base_ans {
                    OneshotAnswer::Sat(witness_results) => {
                        return CegarAnswer::Sat {
                            witness_results,
                            cegar_cuts: 0,
                        };
                    }
                    OneshotAnswer::Unsat { used_sov } => {
                        self.used_highs = true;
                        if !base_confirm {
                            self.used_unconfirmed_highs = true;
                        }
                        self.last_unsat_by_solver = true;
                        self.last_unsat_used_sov = used_sov;
                        self.last_unsat_confirmed = base_confirm;
                        return CegarAnswer::Unsat {
                            core_cube: cube.to_vec(),
                            cegar_cuts: 0,
                        };
                    }
                    OneshotAnswer::Unknown => {}
                }

                // 1d–1e. Interleaved growing crossing-game + status-first search (`D80`, `refine_depth = 3`) + one-shot SOV MIP (`D84`, `exact.ts:2165-2183`):
                let max_k = if !self.in_marco && self.open_games.len() > 50 && open_week_cnt >= 3 {
                    1usize
                } else if self.open_games.len() > 36 && open_week_cnt >= 1 {
                    3usize
                } else {
                    4usize
                };
                let mut sov_asked = false;
                let mut saw_refine_cap = false;
                for k in 0usize..max_k {
                    if stage1_dl.is_some_and(|dl| std::time::Instant::now() >= dl) {
                        break;
                    }
                    let cond_nodes = 40_000usize.saturating_mul(1usize << (2 * k));
                    let uncond_nodes = 8_000usize.saturating_mul(1usize << k);
                    let round_dl = if k == 0 && !sov_asked && self.want_make {
                        let now_r = std::time::Instant::now();
                        let r0_ms = match stage1_dl {
                            Some(dl) => (dl.saturating_duration_since(now_r) / 3)
                                .clamp(Duration::from_millis(25), Duration::from_millis(250)),
                            None => Duration::from_millis(250),
                        };
                        let r0_cap = now_r + r0_ms;
                        Some(stage1_dl.map_or(r0_cap, |dl| dl.min(r0_cap)))
                    } else {
                        stage1_dl
                    };

                    if k > 0 {
                        let game_nodes = 8_000usize.saturating_mul(1usize << (2 * (k - 1)));
                        let gm_cap = std::time::Instant::now() + Duration::from_millis(120 * k as u64);
                        let gm_dl = Some(round_dl.map_or(gm_cap, |dl| dl.min(gm_cap)));
                        match exact_combinatorial_search_game_only(
                            self.idx,
                            &self.base,
                            self.rules,
                            self.team,
                            self.target,
                            self.want_make,
                            false,
                            &self.week_games,
                            cube,
                            game_nodes,
                            gm_dl,
                        ) {
                            Some((true, Some(witness_results))) => {
                                return CegarAnswer::Sat {
                                    witness_results,
                                    cegar_cuts: 0,
                                };
                            }
                            Some((false, _)) => {
                                self.last_unsat_by_solver = false;
                                self.last_unsat_used_sov = true;
                                self.last_unsat_confirmed = true;
                                return CegarAnswer::Unsat {
                                    core_cube: cube.to_vec(),
                                    cegar_cuts: 0,
                                };
                            }
                            _ => {}
                        }
                    }

                    let mut both_hit_refine = true;
                    for (cond, st_nodes) in [(true, cond_nodes), (false, uncond_nodes)] {
                        if round_dl.is_some_and(|dl| std::time::Instant::now() >= dl) {
                            both_hit_refine = false;
                            break;
                        }
                        let (st_out, hit_ref, unv_opt, leaf_sol) = status_first_search_ext(
                            self.idx,
                            &self.base,
                            self.rules,
                            self.team,
                            self.target,
                            self.want_make,
                            self.wins_out,
                            false,
                            cond,
                            &self.week_games,
                            cube,
                            st_nodes,
                            round_dl,
                            3,
                            true,
                        );
                        if let Some(uw) = unv_opt {
                            self.last_unverified_witness.get_or_insert(uw);
                        }
                        if hit_ref {
                            saw_refine_cap = true;
                        } else {
                            both_hit_refine = false;
                        }
                        match st_out {
                            Some((true, Some(witness_results))) => {
                                return CegarAnswer::Sat {
                                    witness_results,
                                    cegar_cuts: 0,
                                };
                            }
                            Some((false, _)) => {
                                if leaf_sol {
                                    self.used_highs = true;
                                }
                                self.last_unsat_by_solver = leaf_sol;
                                self.last_unsat_used_sov = true;
                                self.last_unsat_confirmed = true;
                                return CegarAnswer::Unsat {
                                    core_cube: cube.to_vec(),
                                    cegar_cuts: 0,
                                };
                            }
                            _ => {}
                        }
                    }

                    if !sov_asked && self.want_make {
                        sov_asked = true;
                        let confirm_now = self.week_games.is_empty();
                        let sov_ans = if confirm_now {
                            solve_oneshot_milp(
                                self.idx,
                                &self.base,
                                self.rules,
                                self.team,
                                self.target,
                                self.want_make,
                                &self.week_games,
                                cube,
                                OneshotPhase::Sov,
                                stage1_dl,
                            )
                        } else {
                            solve_oneshot_explore(
                                self.idx,
                                &self.base,
                                self.rules,
                                self.team,
                                self.target,
                                self.want_make,
                                &self.week_games,
                                cube,
                                OneshotPhase::Sov,
                                stage1_dl,
                            )
                        };
                        match sov_ans {
                            OneshotAnswer::Sat(witness_results) => {
                                return CegarAnswer::Sat {
                                    witness_results,
                                    cegar_cuts: 0,
                                };
                            }
                            OneshotAnswer::Unsat { .. } => {
                                self.used_highs = true;
                                if !confirm_now {
                                    self.used_unconfirmed_highs = true;
                                }
                                self.ever_used_sov_mip = true;
                                self.last_unsat_by_solver = true;
                                self.last_unsat_used_sov = true;
                                self.last_unsat_confirmed = confirm_now;
                                return CegarAnswer::Unsat {
                                    core_cube: cube.to_vec(),
                                    cegar_cuts: 0,
                                };
                            }
                            OneshotAnswer::Unknown => {}
                        }
                    }

                    if both_hit_refine {
                        break;
                    }
                }

                // Deep SOV refinement pass (`scenarios.ts:705`, `refine_depth = 64`) when `refine_depth = 3`
                // finished its status tree on an unrefined SOV tie:
                if saw_refine_cap
                    && !(self.open_games.len() > 50
                        && (!self.want_make || self.ever_used_sov_mip || self.highs.is_some()))
                    && stage1_dl.is_none_or(|dl| std::time::Instant::now() < dl)
                {
                    let (deep_cond, deep_uncond, deep_ms) =
                        if self.open_games.len() > 36 && open_week_cnt >= 2 {
                            (180_000usize, 24_000usize, 1_400u64)
                        } else {
                            (640_000usize, 64_000usize, 8_000u64)
                        };
                    let deep_cap = std::time::Instant::now() + Duration::from_millis(deep_ms);
                    let deep_dl = Some(stage1_dl.map_or(deep_cap, |dl| dl.min(deep_cap)));
                    for (cond, d_nodes) in [(true, deep_cond), (false, deep_uncond)] {
                        if deep_dl.is_some_and(|dl| std::time::Instant::now() >= dl) {
                            break;
                        }
                        let (d_out, _, d_unv, d_leaf_sol) = status_first_search_ext(
                            self.idx,
                            &self.base,
                            self.rules,
                            self.team,
                            self.target,
                            self.want_make,
                            self.wins_out,
                            false,
                            cond,
                            &self.week_games,
                            cube,
                            d_nodes,
                            deep_dl,
                            64,
                            true,
                        );
                        if let Some(uw) = d_unv {
                            self.last_unverified_witness.get_or_insert(uw);
                        }
                        match d_out {
                            Some((true, Some(witness_results))) => {
                                return CegarAnswer::Sat {
                                    witness_results,
                                    cegar_cuts: 0,
                                };
                            }
                            Some((false, _)) => {
                                if d_leaf_sol {
                                    self.used_highs = true;
                                }
                                self.last_unsat_by_solver = d_leaf_sol;
                                self.last_unsat_used_sov = true;
                                self.last_unsat_confirmed = true;
                                return CegarAnswer::Unsat {
                                    core_cube: cube.to_vec(),
                                    cegar_cuts: 0,
                                };
                            }
                            _ => {}
                        }
                    }
                }
                }
            }
        }

        if self.force_highs && self.ensure_highs() {
            let highs = self.highs.as_mut().unwrap();
            let prev = highs.total_cuts_added;
            let ans = highs.solve_cube(cube, timeout);
            self.total_cuts_added += highs.total_cuts_added - prev;
            if matches!(ans, CegarAnswer::Unsat { .. }) {
                self.used_highs = true;
                self.used_unconfirmed_highs = true;
                self.last_unsat_by_solver = true;
                self.last_unsat_used_sov = highs.used_sov;
            }
            return ans;
        }

        // Stage 2: Fast probe in `pumpkin-core` so MARCO cubes resolve in microseconds with exact conflict-clause `UnsatCore`s.
        let skip_stage2_pumpkin = can_escalate
            && ((self.highs.is_some() && (self.open_games.len() > 50 || self.in_marco))
                || self.pumpkin_timeouts >= 6);
        if !self.pumpkin_timed_out && !skip_stage2_pumpkin {
            let probe_ms = if self.linear_highs.is_some() {
                35
            } else {
                70
            };
            let probe_limit = if can_escalate {
                let cap = Duration::from_millis(probe_ms);
                match timeout {
                    Some(lim) => {
                        let rem = lim.saturating_sub(started.elapsed());
                        Some(cap.min((rem / 5).max(Duration::from_millis(15))).min(rem))
                    }
                    None => Some(cap),
                }
            } else {
                timeout
            };
            let probe = self.solve_cube_pumpkin(cube, &[], probe_limit, can_escalate);
            if !matches!(probe, CegarAnswer::Unknown) || !can_escalate {
                if matches!(probe, CegarAnswer::Unsat { .. }) {
                    self.used_highs = true;
                    self.last_unsat_by_solver = true;
                    self.last_unsat_used_sov = self.pumpkin_used_sov;
                }
                return probe;
            }
        } else if !can_escalate {
            return CegarAnswer::Unknown;
        }

        // Stage 2b: On late-season snapshots (`open_games.len() <= 50`, Weeks 16–18), exact game-only
        // and status-first max-flow search (`refine_depth = 3`) over the <= 34 post-week games resolves
        // pigeonhole & SOV cubes in 1–15ms before escalating to 250ms–1500ms MIP / deep CP probes!
        if self.open_games.len() <= 50 && !self.all_ties && !self.force_highs {
            let gm_cap = std::time::Instant::now() + Duration::from_millis(12);
            let gm_dl = Some(overall_deadline.map_or(gm_cap, |dl| dl.min(gm_cap)));
            match exact_combinatorial_search_game_only(
                self.idx,
                &self.base,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                false,
                &self.week_games,
                cube,
                4_096,
                gm_dl,
            ) {
                Some((true, Some(witness_results))) => {
                    return CegarAnswer::Sat {
                        witness_results,
                        cegar_cuts: 0,
                    };
                }
                Some((false, _)) => {
                    self.last_unsat_by_solver = false;
                    self.last_unsat_used_sov = true;
                    self.last_unsat_confirmed = true;
                    return CegarAnswer::Unsat {
                        core_cube: cube.to_vec(),
                        cegar_cuts: 0,
                    };
                }
                _ => {}
            }
            let marco_sov = self.in_marco
                && (self.has_active_sov()
                    || self.linear_highs.as_ref().is_some_and(|l| l.used_sov));
            if !marco_sov {
                let st_cap = std::time::Instant::now() + Duration::from_millis(45);
                let st_dl = Some(overall_deadline.map_or(st_cap, |dl| dl.min(st_cap)));
                for (cond, st_nodes) in [(true, 32_000usize), (false, 10_000usize)] {
                    if st_dl.is_some_and(|dl| std::time::Instant::now() >= dl) {
                        break;
                    }
                    let (st_out, _, st_unv, leaf_sol) = status_first_search_ext(
                        self.idx,
                        &self.base,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        self.wins_out,
                        false,
                        cond,
                        &self.week_games,
                        cube,
                        st_nodes,
                        st_dl,
                        3,
                        can_escalate,
                    );
                    if let Some(uw) = st_unv {
                        self.last_unverified_witness.get_or_insert(uw);
                    }
                    match st_out {
                        Some((true, Some(witness_results))) => {
                            return CegarAnswer::Sat {
                                witness_results,
                                cegar_cuts: 0,
                            };
                        }
                        Some((false, _)) => {
                            if leaf_sol {
                                self.used_highs = true;
                                self.used_unconfirmed_highs = true;
                            }
                            self.last_unsat_by_solver = leaf_sol;
                            self.last_unsat_used_sov = true;
                            self.last_unsat_confirmed = !leaf_sol;
                            return CegarAnswer::Unsat {
                                core_cube: cube.to_vec(),
                                cegar_cuts: 0,
                            };
                        }
                        _ => {}
                    }
                }
            }
        }

        // Stage 3a: Pure-linear 64-bit HiGHS backend (`enable_mccormick = false`, zero bilinear cols, ~3-10ms per cube!).
        // Note: For `!self.want_make` (`Clinch`), `linear_highs` is already the complete exact MIP model
        // (`self.highs` adds zero rows/vars when `!want_make`). On wide mid-season internal cubes (`open_wk >= 3`),
        // cap `linear_highs` to `Some(4)` cuts / `60ms` so SAT witnesses are found in ~5ms without stalling UNSAT trees!
        let open_wk = if !self.week_games.is_empty() {
            self.week_games
                .iter()
                .enumerate()
                .filter(|&(v, &wg)| {
                    self.base.result[wg] == Outcome::Unplayed
                        && (cube[v] & MASK_ANY).count_ones() > 1
                })
                .count()
        } else {
            0
        };
        let midseason_wide_clinch =
            !self.want_make && self.open_games.len() > 36 && open_wk >= 3;

        let rem_linear = match timeout {
            Some(lim) => {
                let el = started.elapsed();
                if el >= lim {
                    return CegarAnswer::Unknown;
                }
                Some(lim - el)
            }
            None => None,
        };
        let is_point_cube = !cube.contains(&MASK_ANY);
        let sov_seen = self.highs.is_some() || self.ever_used_sov_mip;
        if (!self.want_make
            || self.highs.is_none()
            || is_point_cube
            || (!self.in_marco && open_wk >= 3))
            && self.ensure_linear_highs()
        {
            let lin_cap = if midseason_wide_clinch {
                Some(4)
            } else if !self.want_make {
                None
            } else if sov_seen {
                Some(2)
            } else {
                Some(14)
            };
            let lin_time = if midseason_wide_clinch {
                Some(rem_linear.map_or(Duration::from_millis(60), |t| {
                    t.min(Duration::from_millis(60))
                }))
            } else if !self.want_make {
                if self.target == ClinchTarget::Playoffs {
                    Some(rem_linear.map_or(Duration::from_millis(800), |t| {
                        (t / 3)
                            .clamp(Duration::from_millis(80), Duration::from_millis(800))
                            .min(t)
                    }))
                } else {
                    rem_linear
                }
            } else if sov_seen {
                Some(rem_linear.map_or(Duration::from_millis(80), |t| {
                    (t / 5)
                        .clamp(Duration::from_millis(30), Duration::from_millis(80))
                        .min(t)
                }))
            } else if self.target == ClinchTarget::Playoffs {
                Some(rem_linear.map_or(Duration::from_millis(250), |t| {
                    (t / 3)
                        .clamp(Duration::from_millis(60), Duration::from_millis(250))
                        .min(t)
                }))
            } else {
                Some(rem_linear.map_or(Duration::from_millis(450), |t| {
                    (t / 2)
                        .clamp(Duration::from_millis(80), Duration::from_millis(450))
                        .min(t)
                }))
            };
            let lin = self.linear_highs.as_mut().unwrap();
            let prev = lin.total_cuts_added;
            let ans = lin.solve_cube_capped(cube, lin_cap, lin_time);
            self.total_cuts_added += lin.total_cuts_added - prev;
            if !matches!(ans, CegarAnswer::Unknown) {
                if matches!(ans, CegarAnswer::Unsat { .. }) {
                    self.used_highs = true;
                    self.used_unconfirmed_highs = true;
                    self.last_unsat_by_solver = true;
                    self.last_unsat_used_sov = lin.used_sov;
                }
                return ans;
            }
        }

        if midseason_wide_clinch
            || (!self.in_marco && self.open_games.len() > 50 && open_wk >= 3 && self.want_make)
        {
            return CegarAnswer::Unknown;
        }

        // Stage 3a.5: For Playoff Pigeonhole cubes where Big-M LP branch-and-bound stalled,
        // give `pumpkin-core` CDCL/LCG (with exact Hall clauses) a deeper pass before McCormick Stage 3b!
        if self.target == ClinchTarget::Playoffs && !sov_seen && self.pumpkin_deep_timeouts < 4 {
            let rem_left = match timeout {
                Some(lim) => lim.saturating_sub(started.elapsed()),
                None => Duration::from_millis(2500),
            };
            if rem_left >= Duration::from_millis(120) {
                if self.pumpkin_timed_out {
                    self.rebuild_pumpkin();
                }
                let p_budget = if self.want_make {
                    (rem_left / 2).min(Duration::from_millis(1_500))
                } else {
                    rem_left.min(Duration::from_millis(2_500))
                };
                let deep_probe =
                    self.solve_cube_pumpkin_with_cap(cube, &[], Some(p_budget), Some(2000));
                if !matches!(deep_probe, CegarAnswer::Unknown) {
                    if matches!(deep_probe, CegarAnswer::Unsat { .. }) {
                        self.used_highs = true;
                        self.last_unsat_by_solver = true;
                        self.last_unsat_used_sov = self.pumpkin_used_sov;
                    }
                    return deep_probe;
                } else if p_budget >= Duration::from_millis(800) {
                    self.pumpkin_deep_timeouts += 1;
                }
            }
        }

        let rem_timeout = match timeout {
            Some(lim) => {
                let el = started.elapsed();
                if el >= lim {
                    return CegarAnswer::Unknown;
                }
                Some(lim - el)
            }
            None => None,
        };

        if !self.want_make {
            if midseason_wide_clinch {
                return CegarAnswer::Unknown;
            }
            if self.ensure_linear_highs() {
                let lin = self.linear_highs.as_mut().unwrap();
                let prev = lin.total_cuts_added;
                let ans = lin.solve_cube_capped(cube, None, rem_timeout);
                self.total_cuts_added += lin.total_cuts_added - prev;
                if matches!(ans, CegarAnswer::Unsat { .. }) {
                    self.used_highs = true;
                    self.used_unconfirmed_highs = true;
                    self.last_unsat_by_solver = true;
                    self.last_unsat_used_sov = lin.used_sov;
                }
                return ans;
            }
            return CegarAnswer::Unknown;
        }

        // Stage 3b: Try compact single-cube SOV MIP (`solve_oneshot_explore`, zero accumulated cuts,
        // zero fixed-game columns) before escalating to persistent McCormick 64-bit HiGHS + CEGAR!
        if self.open_games.len() > 50
            && (self.highs.is_none() || self.target == ClinchTarget::TopSeed)
            && (self.in_marco || is_point_cube || self.target == ClinchTarget::TopSeed)
            && self.want_make
            && (self.target == ClinchTarget::TopSeed || self.target == ClinchTarget::Playoffs)
        {
            let max_exp_ms = if self.highs.is_some() {
                900
            } else if self.in_marco || is_point_cube {
                2_200
            } else {
                1_100
            };
            let exp_cap = std::time::Instant::now() + Duration::from_millis(max_exp_ms);
            let exp_dl = Some(match rem_timeout {
                Some(r) => {
                    let share = if self.in_marco || is_point_cube {
                        r
                    } else {
                        (r / 2).min(Duration::from_millis(550))
                    };
                    (std::time::Instant::now() + share).min(exp_cap)
                }
                None => exp_cap,
            });
            let exp_phase = if sov_seen {
                OneshotPhase::Sov
            } else {
                OneshotPhase::All
            };
            match solve_oneshot_explore(
                self.idx,
                &self.base,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                &self.week_games,
                cube,
                exp_phase,
                exp_dl,
            ) {
                OneshotAnswer::Sat(witness_results) => {
                    return CegarAnswer::Sat {
                        witness_results,
                        cegar_cuts: 0,
                    };
                }
                OneshotAnswer::Unsat { used_sov } => {
                    self.used_highs = true;
                    self.used_unconfirmed_highs = true;
                    self.last_unsat_by_solver = true;
                    self.last_unsat_used_sov = used_sov;
                    if used_sov {
                        self.ever_used_sov_mip = true;
                    }
                    return CegarAnswer::Unsat {
                        core_cube: cube.to_vec(),
                        cegar_cuts: 0,
                    };
                }
                OneshotAnswer::Unknown => {}
            }
        }

        let rem_timeout = match timeout {
            Some(lim) => {
                let el = started.elapsed();
                if el >= lim {
                    return CegarAnswer::Unknown;
                }
                Some(lim - el)
            }
            None => None,
        };
        if self.ensure_highs() {
            let highs = self.highs.as_mut().unwrap();
            let prev = highs.total_cuts_added;
            let ans = highs.solve_cube(cube, rem_timeout);
            self.total_cuts_added += highs.total_cuts_added - prev;
            if highs.used_sov {
                self.ever_used_sov_mip = true;
            }
            if matches!(ans, CegarAnswer::Unsat { .. }) {
                self.used_highs = true;
                self.used_unconfirmed_highs = true;
                self.last_unsat_by_solver = true;
                self.last_unsat_used_sov = highs.used_sov;
            }
            return ans;
        }
        CegarAnswer::Unknown
    }

    /// Fast bounded probe for speculative cube-widening (`minimize_unsat_cube`, D76):
    /// skips `Stage 3a.5` (`2,500ms` pumpkin) and bounds `Stage 1b` + `Stage 3a/3b` tightly so a
    /// condition that is hard to drop never starves remaining cubes!
    pub fn solve_cube_widen(&mut self, cube: &[u8], timeout: Option<Duration>) -> CegarAnswer {
        if self.pumpkin_globally_unsat && !self.force_highs && !(self.allow_highs && highs_available()) {
            return CegarAnswer::Unsat {
                core_cube: vec![MASK_ANY; self.week_games.len()],
                cegar_cuts: 0,
            };
        }
        for (v, &mask) in cube.iter().enumerate() {
            if mask == 0 {
                let mut core_cube = vec![MASK_ANY; self.week_games.len()];
                core_cube[v] = 0;
                self.last_unsat_by_solver = false;
                self.last_unsat_used_sov = false;
                return CegarAnswer::Unsat {
                    core_cube,
                    cegar_cuts: 0,
                };
            }
        }
        let started = std::time::Instant::now();
        let max_widen_ms = if self.widen_allow_solver && (self.has_mip_backend() || self.used_highs) {
            1_000
        } else {
            160
        };
        let cap = timeout.map_or(Duration::from_millis(max_widen_ms), |t| {
            t.min(Duration::from_millis(max_widen_ms))
        });
        let overall_deadline = Some(started + cap);
        self.last_unsat_by_solver = false;
        self.last_unsat_used_sov = false;
        self.last_unsat_confirmed = false;
        self.last_unverified_witness = None;

        let can_escalate = self.allow_highs && highs_available();
        if !self.all_ties && !self.force_highs {
            if let Some((false, _)) = points_branch_and_bound(
                self.idx,
                &self.base,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                false,
                true,
                &self.week_games,
                cube,
                None,
                8_192,
                overall_deadline,
            ) {
                self.last_unsat_confirmed = true;
                return CegarAnswer::Unsat {
                    core_cube: cube.to_vec(),
                    cegar_cuts: 0,
                };
            }
            if let Some((true, Some(witness_results))) = points_branch_and_bound(
                self.idx,
                &self.base,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                false,
                false,
                &self.week_games,
                cube,
                None,
                8_192,
                overall_deadline,
            ) {
                return CegarAnswer::Sat {
                    witness_results,
                    cegar_cuts: 0,
                };
            }
            if let Some(witness_results) = self.fast_luby_witness_search(cube) {
                return CegarAnswer::Sat {
                    witness_results,
                    cegar_cuts: 0,
                };
            }
            if self.open_games.len() <= 50 {
                let comb_dl =
                    Some((started + Duration::from_millis(10)).min(overall_deadline.unwrap()));
                match exact_combinatorial_search_game_only(
                    self.idx,
                    &self.base,
                    self.rules,
                    self.team,
                    self.target,
                    self.want_make,
                    false,
                    &self.week_games,
                    cube,
                    2_048,
                    comb_dl,
                ) {
                    Some((true, Some(witness_results))) => {
                        return CegarAnswer::Sat {
                            witness_results,
                            cegar_cuts: 0,
                        };
                    }
                    Some((false, _)) => {
                        self.last_unsat_by_solver = false;
                        self.last_unsat_used_sov = true;
                        self.last_unsat_confirmed = true;
                        return CegarAnswer::Unsat {
                            core_cube: cube.to_vec(),
                            cegar_cuts: 0,
                        };
                    }
                    _ => {}
                }
                let skip_widen_st = (!self.want_make
                    && self.linear_highs.as_ref().is_some_and(|l| l.used_sov))
                    || self.ever_used_sov_mip
                    || self.highs.is_some();
                if !skip_widen_st {
                    let st_dl = Some(
                        (std::time::Instant::now() + Duration::from_millis(15))
                            .min(overall_deadline.unwrap()),
                    );
                    for (cond, st_nodes) in [(true, 12_000usize), (false, 4_000usize)] {
                        if st_dl.is_some_and(|dl| std::time::Instant::now() >= dl) {
                            break;
                        }
                        let (w_out, _, _, w_leaf_sol) = status_first_search_ext(
                            self.idx,
                            &self.base,
                            self.rules,
                            self.team,
                            self.target,
                            self.want_make,
                            self.wins_out,
                            false,
                            cond,
                            &self.week_games,
                            cube,
                            st_nodes,
                            st_dl,
                            3,
                            self.widen_allow_solver && can_escalate,
                        );
                        match w_out {
                            Some((true, Some(witness_results))) => {
                                return CegarAnswer::Sat {
                                    witness_results,
                                    cegar_cuts: 0,
                                };
                            }
                            Some((false, _)) => {
                                if w_leaf_sol {
                                    self.used_highs = true;
                                    self.used_unconfirmed_highs = true;
                                }
                                self.last_unsat_by_solver = w_leaf_sol;
                                self.last_unsat_used_sov = true;
                                self.last_unsat_confirmed = !w_leaf_sol;
                                return CegarAnswer::Unsat {
                                    core_cube: cube.to_vec(),
                                    cegar_cuts: 0,
                                };
                            }
                            _ => {}
                        }
                    }
                }
            } else if !(self.want_make
                && self.target == ClinchTarget::TopSeed
                && self.ever_used_sov_mip)
            {
                let comb_dl =
                    Some((started + Duration::from_millis(12)).min(overall_deadline.unwrap()));
                match exact_combinatorial_search_game_only(
                    self.idx,
                    &self.base,
                    self.rules,
                    self.team,
                    self.target,
                    self.want_make,
                    false,
                    &self.week_games,
                    cube,
                    2_048,
                    comb_dl,
                ) {
                    Some((true, Some(witness_results))) => {
                        return CegarAnswer::Sat {
                            witness_results,
                            cegar_cuts: 0,
                        };
                    }
                    Some((false, _)) => {
                        self.last_unsat_by_solver = false;
                        self.last_unsat_used_sov = true;
                        self.last_unsat_confirmed = true;
                        return CegarAnswer::Unsat {
                            core_cube: cube.to_vec(),
                            cegar_cuts: 0,
                        };
                    }
                    _ => {}
                }

                let full_st = self.widen_allow_solver || self.in_marco;
                let st_budget = if full_st {
                    (cap * 2 / 5).clamp(Duration::from_millis(40), Duration::from_millis(240))
                } else {
                    Duration::from_millis(32)
                };
                let st_dl = Some(
                    (std::time::Instant::now() + st_budget).min(overall_deadline.unwrap()),
                );
                let passes: &[(bool, usize)] = if full_st {
                    &[(true, 64_000), (false, 16_000)]
                } else {
                    &[(true, 10_000)]
                };
                for &(cond, st_nodes) in passes {
                    if st_dl.is_some_and(|dl| std::time::Instant::now() >= dl) {
                        break;
                    }
                    let (w_out, _, _, w_leaf_sol) = status_first_search_ext(
                        self.idx,
                        &self.base,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        self.wins_out,
                        false,
                        cond,
                        &self.week_games,
                        cube,
                        st_nodes,
                        st_dl,
                        if full_st { 8 } else { 3 },
                        self.widen_allow_solver && can_escalate,
                    );
                    match w_out {
                        Some((true, Some(witness_results))) => {
                            return CegarAnswer::Sat {
                                witness_results,
                                cegar_cuts: 0,
                            };
                        }
                        Some((false, _)) => {
                            if w_leaf_sol {
                                self.used_highs = true;
                                self.used_unconfirmed_highs = true;
                            }
                            self.last_unsat_by_solver = w_leaf_sol;
                            self.last_unsat_used_sov = true;
                            self.last_unsat_confirmed = !w_leaf_sol;
                            return CegarAnswer::Unsat {
                                core_cube: cube.to_vec(),
                                cegar_cuts: 0,
                            };
                        }
                        _ => {}
                    }
                }
            }

            // D76: For mid-season top-down solver-free cubes (`!in_marco && !widen_allow_solver`), keep widen
            // solver-free so 250-way combinatorial lists never stall on 2,000+ MIP calls; when in MARCO or when
            // the cube itself required the solver (`widen_allow_solver`), allow bounded widening so irrelevant games drop!
            if !self.in_marco && !self.widen_allow_solver {
                return CegarAnswer::Unknown;
            }
        }

        if !can_escalate {
            return CegarAnswer::Unknown;
        }
        let el = started.elapsed();
        if el >= cap {
            return CegarAnswer::Unknown;
        }
        let rem = cap - el;
        let use_mccormick =
            self.ever_used_sov_mip || self.highs.is_some() || self.widen_used_sov;
        if (!self.want_make || !use_mccormick || self.open_games.len() > 50)
            && self.ensure_linear_highs()
        {
            let lin_sov = self.linear_highs.as_ref().is_some_and(|l| l.used_sov);
            let lin_cap = if !self.want_make && lin_sov {
                Some(24)
            } else if self.want_make && use_mccormick && self.target == ClinchTarget::TopSeed {
                Some(12)
            } else if self.want_make && use_mccormick {
                Some(3)
            } else if !self.want_make || self.widen_allow_solver {
                Some(12)
            } else {
                Some(4)
            };
            let lin_budget = if !self.want_make && lin_sov {
                rem.min(Duration::from_millis(250))
            } else if self.want_make && use_mccormick && self.target == ClinchTarget::TopSeed {
                rem.min(Duration::from_millis(65))
            } else if self.target == ClinchTarget::Playoffs || use_mccormick {
                (rem / 4)
                    .clamp(Duration::from_millis(8), Duration::from_millis(35))
                    .min(rem)
            } else {
                rem
            };
            let lin = self.linear_highs.as_mut().unwrap();
            let prev = lin.total_cuts_added;
            let ans = lin.solve_cube_capped(cube, lin_cap, Some(lin_budget));
            self.total_cuts_added += lin.total_cuts_added - prev;
            if !matches!(ans, CegarAnswer::Unknown) {
                if matches!(ans, CegarAnswer::Unsat { .. }) {
                    self.used_highs = true;
                    self.used_unconfirmed_highs = true;
                    self.last_unsat_by_solver = true;
                    self.last_unsat_used_sov = lin.used_sov;
                }
                return ans;
            }
        }
        let el = started.elapsed();
        if el < cap
            && (self.in_marco || self.want_make)
            && (!self.want_make || !use_mccormick || self.target == ClinchTarget::TopSeed)
            && self.open_games.len() > 50
            && self.widen_allow_solver
            && (!self.want_make
                || self.target == ClinchTarget::TopSeed
                || self.target == ClinchTarget::Playoffs)
        {
            let exp_phase = if self.want_make && use_mccormick {
                OneshotPhase::Sov
            } else {
                OneshotPhase::Base
            };
            let rem_exp = cap - el;
            let max_exp = if self.want_make && use_mccormick {
                Duration::from_millis(450)
            } else {
                Duration::from_millis(400)
            };
            let exp_cap = std::time::Instant::now() + rem_exp.min(max_exp);
            let exp_dl = Some(overall_deadline.map_or(exp_cap, |d| d.min(exp_cap)));
            match solve_oneshot_explore(
                self.idx,
                &self.base,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                &self.week_games,
                cube,
                exp_phase,
                exp_dl,
            ) {
                OneshotAnswer::Sat(witness_results) => {
                    return CegarAnswer::Sat {
                        witness_results,
                        cegar_cuts: 0,
                    };
                }
                OneshotAnswer::Unsat { used_sov } => {
                    self.used_highs = true;
                    self.used_unconfirmed_highs = true;
                    self.last_unsat_by_solver = true;
                    self.last_unsat_used_sov = used_sov;
                    if self.want_make && used_sov {
                        self.ever_used_sov_mip = true;
                    }
                    return CegarAnswer::Unsat {
                        core_cube: cube.to_vec(),
                        cegar_cuts: 0,
                    };
                }
                OneshotAnswer::Unknown => {}
            }
        }
        let clinch_sov_warm =
            !self.want_make && self.linear_highs.as_ref().is_some_and(|l| l.used_sov);
        let el_p = started.elapsed();
        if el_p < cap
            && (self.in_marco || self.want_make)
            && !clinch_sov_warm
            && self.target == ClinchTarget::Playoffs
            && (self.in_marco || self.widen_allow_solver)
        {
            let idx_ref = self.idx;
            let base_ref = &self.base;
            let rules_ref = self.rules;
            let team = self.team;
            let target = self.target;
            let want_make = self.want_make;
            let wins_out = self.wins_out;
            let all_ties = self.all_ties;
            let wg_ref = &self.week_games;
            let wp = self.widen_pumpkin.get_or_insert_with(|| {
                Box::new(SeasonCegarSolver::new(
                    idx_ref,
                    base_ref,
                    rules_ref,
                    team,
                    target,
                    want_make,
                    wins_out,
                    all_ties,
                    wg_ref,
                ))
            });
            if !wp.pumpkin_timed_out {
                let (max_p_ms, max_p_cuts) = if use_mccormick {
                    (12, 40)
                } else {
                    (120, 300)
                };
                let p_lim = (cap - el_p).min(Duration::from_millis(max_p_ms));
                let p_ans =
                    wp.solve_cube_pumpkin_with_cap(cube, &[], Some(p_lim), Some(max_p_cuts));
                if !matches!(p_ans, CegarAnswer::Unknown) {
                    if matches!(p_ans, CegarAnswer::Unsat { .. }) {
                        self.used_highs = true;
                        self.last_unsat_by_solver = true;
                        self.last_unsat_used_sov = wp.pumpkin_used_sov;
                        self.last_unsat_confirmed = true;
                    }
                    return p_ans;
                }
            }
        }
        let el2 = started.elapsed();
        if el2 < cap
            && use_mccormick
            && (self.open_games.len() <= 50 || self.target != ClinchTarget::TopSeed)
            && self.ensure_highs()
        {
            let rem2 = cap - el2;
            let h_cap = if self.widen_allow_solver {
                Some(60)
            } else {
                Some(4)
            };
            let highs = self.highs.as_mut().unwrap();
            let prev = highs.total_cuts_added;
            let ans = highs.solve_cube_capped(cube, h_cap, Some(rem2));
            self.total_cuts_added += highs.total_cuts_added - prev;
            if !matches!(ans, CegarAnswer::Unknown) {
                if matches!(ans, CegarAnswer::Unsat { .. }) {
                    self.used_highs = true;
                    self.used_unconfirmed_highs = true;
                    self.last_unsat_by_solver = true;
                    self.last_unsat_used_sov = highs.used_sov;
                }
                return ans;
            }
        }
        CegarAnswer::Unknown
    }

    /// Strictly confirms a candidate `Unsat` claim (`cube` + optional `sov_vars` threshold):
    /// 1. Tries first-principles `points_branch_and_bound` + `exact_combinatorial_search` (`by_solver = false`).
    /// 2. Otherwise builds a fresh, single-cube `HighsCegarBackend` (with singleton `cube` games pre-applied
    ///    so zero dead cuts or fixed-game columns exist) and requires BOTH `presolve = "on"` AND `presolve = "off"`
    ///    to agree on `Infeasible` (`by_solver = true`)!
    pub fn confirm_unsat_cube(
        &self,
        cube: &[u8],
        sov_constraint: Option<(&[(usize, bool)], i64)>,
        timeout: Option<Duration>,
    ) -> (CegarAnswer, bool) {
        let mut none_shared = Vec::new();
        self.confirm_unsat_cube_shared(cube, sov_constraint, timeout, &mut none_shared)
    }

    pub fn confirm_unsat_cube_shared(
        &self,
        cube: &[u8],
        sov_constraint: Option<(&[(usize, bool)], i64)>,
        timeout: Option<Duration>,
        shared_clean: &mut Vec<(Vec<(usize, Outcome)>, SeasonCegarSolver<'a>)>,
    ) -> (CegarAnswer, bool) {
        let started = std::time::Instant::now();
        let deadline = timeout.map(|d| started + d);

        if sov_constraint.is_none() && !self.all_ties {
            if let Some((false, _)) = points_branch_and_bound(
                self.idx,
                &self.base,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                false,
                true,
                &self.week_games,
                cube,
                None,
                32_768,
                deadline,
            ) {
                return (
                    CegarAnswer::Unsat {
                        core_cube: cube.to_vec(),
                        cegar_cuts: 0,
                    },
                    false,
                );
            }
            // Try status-first network-flow proof (`by_solver = false`, works on 2-bit merged prime implicants!)
            let sov_seen = self.highs.is_some() || self.ever_used_sov_mip;
            let late_season = self.open_games.len() <= 50;
            let st_cap = if self.allow_highs && highs_available() {
                if sov_seen && late_season {
                    Duration::from_millis(5)
                } else if sov_seen {
                    Duration::from_millis(25)
                } else if late_season {
                    Duration::from_millis(140)
                } else {
                    Duration::from_millis(80)
                }
            } else {
                Duration::from_millis(1_500)
            };
            let st_dl = match deadline {
                Some(dl) => Some(dl.min(std::time::Instant::now() + st_cap)),
                None => Some(std::time::Instant::now() + st_cap),
            };
            let st_passes: &[(bool, usize)] = if sov_seen && late_season {
                &[(true, 4_000)]
            } else if sov_seen {
                &[(true, 20_000), (false, 6_000)]
            } else if late_season {
                &[(true, 120_000), (false, 36_000)]
            } else {
                &[(true, 40_000), (false, 12_000)]
            };
            for &(cond, st_nodes) in st_passes {
                if st_dl.is_some_and(|dl| std::time::Instant::now() >= dl) {
                    break;
                }
                match status_first_search(
                    self.idx,
                    &self.base,
                    self.rules,
                    self.team,
                    self.target,
                    self.want_make,
                    false,
                    false,
                    cond,
                    &self.week_games,
                    cube,
                    st_nodes,
                    st_dl,
                ) {
                    Some((false, _)) => {
                        return (
                            CegarAnswer::Unsat {
                                core_cube: cube.to_vec(),
                                cegar_cuts: 0,
                            },
                            false,
                        );
                    }
                    Some((true, Some(w))) => {
                        return (
                            CegarAnswer::Sat {
                                witness_results: w,
                                cegar_cuts: 0,
                            },
                            false,
                        );
                    }
                    _ => {}
                }
            }

            // If `team`'s own game in `cube` is a 2-bit condition (`loss_or_tie` / `win_or_tie`), split ONLY `team`'s
            // own game (at most 2 branches per own game!) before MIP confirmation so both outcomes are explicitly
            // verified and `team`'s final record is a constant integer (`team_open == 0`) in `shared_clean`!
            let split_own_2bit = (0..self.week_games.len()).find(|&v| {
                let wg = self.week_games[v];
                (self.idx.home[wg] == self.team || self.idx.away[wg] == self.team)
                    && self.base.result[wg] == Outcome::Unplayed
                    && (cube[v] & MASK_ANY).count_ones() == 2
            });
            if let Some(sv) = split_own_2bit {
                let m = cube[sv] & MASK_ANY;
                let mut any_by_sol = false;
                for bit in [MASK_HOME, MASK_AWAY, MASK_TIE] {
                    if (m & bit) == 0 {
                        continue;
                    }
                    let rem_b = match deadline {
                        Some(dl) => {
                            let now = std::time::Instant::now();
                            if now >= dl {
                                return (CegarAnswer::Unknown, true);
                            }
                            Some(dl - now)
                        }
                        None => Some(Duration::from_secs(30)),
                    };
                    let mut child = cube.to_vec();
                    child[sv] = bit;
                    let (b_ans, b_sol) =
                        self.confirm_unsat_cube_shared(&child, None, rem_b, shared_clean);
                    any_by_sol |= b_sol;
                    match b_ans {
                        CegarAnswer::Unsat { .. } => {}
                        CegarAnswer::Sat {
                            witness_results,
                            cegar_cuts,
                        } => {
                            return (
                                CegarAnswer::Sat {
                                    witness_results,
                                    cegar_cuts,
                                },
                                false,
                            );
                        }
                        CegarAnswer::Unknown => return (CegarAnswer::Unknown, true),
                    }
                }
                return (
                    CegarAnswer::Unsat {
                        core_cube: cube.to_vec(),
                        cegar_cuts: 0,
                    },
                    any_by_sol,
                );
            }

            let own_unconstrained = (0..self.week_games.len()).any(|v| {
                let wg = self.week_games[v];
                (self.idx.home[wg] == self.team || self.idx.away[wg] == self.team)
                    && self.base.result[wg] == Outcome::Unplayed
                    && (cube[v] & MASK_ANY) == MASK_ANY
            });

            if self.allow_highs
                && highs_available()
                && self.want_make
                && self.target == ClinchTarget::TopSeed
                && sov_seen
                && !late_season
                && !own_unconstrained
            {
                let two_cnt_up = cube
                    .iter()
                    .filter(|&&m| (m & MASK_ANY).count_ones() == 2)
                    .count();
                if (1..=2).contains(&two_cnt_up)
                    && let Some(sv2) = (0..self.week_games.len())
                        .filter(|&v| (cube[v] & MASK_ANY).count_ones() == 2)
                        .max_by_key(|&v| {
                            let wg = self.week_games[v];
                            let conf = self.idx.conf_of[self.team];
                            u8::from(self.idx.conf_of[self.idx.home[wg]] == conf)
                                + u8::from(self.idx.conf_of[self.idx.away[wg]] == conf)
                        })
                {
                    let m2 = cube[sv2] & MASK_ANY;
                    let mut any_by_sol = false;
                    for bit in [MASK_HOME, MASK_AWAY, MASK_TIE] {
                        if (m2 & bit) == 0 {
                            continue;
                        }
                        let rem_b = match deadline {
                            Some(dl) => {
                                let now = std::time::Instant::now();
                                if now >= dl {
                                    return (CegarAnswer::Unknown, true);
                                }
                                Some(dl - now)
                            }
                            None => Some(Duration::from_secs(30)),
                        };
                        let mut child = cube.to_vec();
                        child[sv2] = bit;
                        let (b_ans, b_sol) =
                            self.confirm_unsat_cube_shared(&child, None, rem_b, shared_clean);
                        any_by_sol |= b_sol;
                        match b_ans {
                            CegarAnswer::Unsat { .. } => {}
                            CegarAnswer::Sat {
                                witness_results,
                                cegar_cuts,
                            } => {
                                return (
                                    CegarAnswer::Sat {
                                        witness_results,
                                        cegar_cuts,
                                    },
                                    false,
                                );
                            }
                            CegarAnswer::Unknown => return (CegarAnswer::Unknown, true),
                        }
                    }
                    return (
                        CegarAnswer::Unsat {
                            core_cube: cube.to_vec(),
                            cegar_cuts: 0,
                        },
                        any_by_sol,
                    );
                }
            }

            if self.allow_highs && !(sov_seen && late_season) {
                let mut own_key: Vec<(usize, Outcome)> = Vec::new();
                for (v, &wg) in self.week_games.iter().enumerate() {
                    if (self.idx.home[wg] == self.team || self.idx.away[wg] == self.team)
                        && self.base.result[wg] == Outcome::Unplayed
                        && (cube[v] & MASK_ANY).count_ones() == 1
                    {
                        let m = cube[v] & MASK_ANY;
                        let out = if m == MASK_HOME {
                            Outcome::HomeWin
                        } else if m == MASK_AWAY {
                            Outcome::AwayWin
                        } else {
                            Outcome::Tie
                        };
                        own_key.push((wg, out));
                    }
                }
                let shared_idx = if let Some(pos) =
                    shared_clean.iter().position(|(k, _)| *k == own_key)
                {
                    pos
                } else {
                    let mut own_base = self.base.clone();
                    for &(wg, out) in &own_key {
                        own_base.apply(self.idx, wg, out, None);
                    }
                    let s_new = SeasonCegarSolver::new(
                        self.idx,
                        &own_base,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        false,
                        self.all_ties,
                        &self.week_games,
                    );
                    shared_clean.push((own_key, s_new));
                    shared_clean.len() - 1
                };
                let shared = &mut shared_clean[shared_idx].1;
                if shared.pumpkin_timed_out && shared.pumpkin_timeouts < 8 {
                    shared.rebuild_pumpkin();
                }
                if !shared.pumpkin_timed_out && shared.pumpkin_timeouts < 10 {
                    let p_ms = if sov_seen {
                        35
                    } else if self.target == ClinchTarget::Playoffs {
                        180
                    } else {
                        40
                    };
                    let p_lim = match deadline {
                        Some(dl) => {
                            let now = std::time::Instant::now();
                            if now >= dl {
                                return (CegarAnswer::Unknown, true);
                            }
                            Some((dl - now).min(Duration::from_millis(p_ms)))
                        }
                        None => Some(Duration::from_millis(p_ms)),
                    };
                    let p_ans = shared.solve_cube_pumpkin_with_cap(cube, &[], p_lim, Some(250));
                    if matches!(p_ans, CegarAnswer::Unsat { .. })
                        || (!sov_seen && matches!(p_ans, CegarAnswer::Sat { .. }))
                    {
                        let is_unsat = matches!(p_ans, CegarAnswer::Unsat { .. });
                        return (
                            match p_ans {
                                CegarAnswer::Unsat { cegar_cuts, .. } => CegarAnswer::Unsat {
                                    core_cube: cube.to_vec(),
                                    cegar_cuts,
                                },
                                other => other,
                            },
                            is_unsat,
                        );
                    }
                }
            }

            if self.allow_highs && highs_available() && !(self.want_make && sov_seen && late_season) {
                let two_cnt = cube
                    .iter()
                    .filter(|&&m| (m & MASK_ANY).count_ones() == 2)
                    .count();
                let om_ms = if self.target == ClinchTarget::Playoffs && self.open_games.len() <= 50 {
                    600
                } else if self.target == ClinchTarget::TopSeed
                    && sov_seen
                    && !late_season
                    && own_unconstrained
                {
                    240
                } else if self.target == ClinchTarget::TopSeed && sov_seen {
                    1_200
                } else if two_cnt >= 2 {
                    750
                } else if sov_seen {
                    2_500
                } else {
                    3_500
                };
                let om_cap = std::time::Instant::now() + Duration::from_millis(om_ms);
                let om_dl = Some(deadline.map_or(om_cap, |d| d.min(om_cap)));
                let om_phase = if sov_seen {
                    OneshotPhase::ConfirmSov
                } else {
                    OneshotPhase::All
                };
                match solve_oneshot_milp(
                    self.idx,
                    &self.base,
                    self.rules,
                    self.team,
                    self.target,
                    self.want_make,
                    &self.week_games,
                    cube,
                    om_phase,
                    om_dl,
                ) {
                    OneshotAnswer::Unsat { .. } => {
                        return (
                            CegarAnswer::Unsat {
                                core_cube: cube.to_vec(),
                                cegar_cuts: 0,
                            },
                            true,
                        );
                    }
                    OneshotAnswer::Sat(w) => {
                        return (
                            CegarAnswer::Sat {
                                witness_results: w,
                                cegar_cuts: 0,
                            },
                            false,
                        );
                    }
                    OneshotAnswer::Unknown => {
                        // If a merged prime way has 2-bit conditions (`win_or_tie` / `loss_or_tie`) that slowed
                        // down `presolve = "off"`, split ONE 2-bit game recursively so each branch pre-applies
                        // that game to `SeasonState` and confirms in ~35ms!
                        if self.want_make
                            && !own_unconstrained
                            && two_cnt == 1
                            && let Some(sv2) = (0..self.week_games.len())
                                .filter(|&v| (cube[v] & MASK_ANY).count_ones() == 2)
                                .max_by_key(|&v| {
                                    let wg = self.week_games[v];
                                    let conf = self.idx.conf_of[self.team];
                                    u8::from(self.idx.conf_of[self.idx.home[wg]] == conf)
                                        + u8::from(self.idx.conf_of[self.idx.away[wg]] == conf)
                                })
                        {
                            let m2 = cube[sv2] & MASK_ANY;
                            let mut any_by_sol = false;
                            for bit in [MASK_HOME, MASK_AWAY, MASK_TIE] {
                                if (m2 & bit) == 0 {
                                    continue;
                                }
                                let rem_b = match deadline {
                                    Some(dl) => {
                                        let now = std::time::Instant::now();
                                        if now >= dl {
                                            return (CegarAnswer::Unknown, true);
                                        }
                                        Some(dl - now)
                                    }
                                    None => Some(Duration::from_secs(30)),
                                };
                                let mut child = cube.to_vec();
                                child[sv2] = bit;
                                let (b_ans, b_sol) =
                                    self.confirm_unsat_cube_shared(&child, None, rem_b, shared_clean);
                                any_by_sol |= b_sol;
                                match b_ans {
                                    CegarAnswer::Unsat { .. } => {}
                                    CegarAnswer::Sat {
                                        witness_results,
                                        cegar_cuts,
                                    } => {
                                        return (
                                            CegarAnswer::Sat {
                                                witness_results,
                                                cegar_cuts,
                                            },
                                            false,
                                        );
                                    }
                                    CegarAnswer::Unknown => return (CegarAnswer::Unknown, true),
                                }
                            }
                            return (
                                CegarAnswer::Unsat {
                                    core_cube: cube.to_vec(),
                                    cegar_cuts: 0,
                                },
                                any_by_sol,
                            );
                        }
                    }
                }

                if !sov_seen {
                    let st_sol_cap = std::time::Instant::now() + Duration::from_millis(500);
                    let st_sol_dl = Some(deadline.map_or(st_sol_cap, |d| d.min(st_sol_cap)));
                    for (cond, st_nodes) in [(true, 120_000usize), (false, 30_000usize)] {
                        if st_sol_dl.is_some_and(|dl| std::time::Instant::now() >= dl) {
                            break;
                        }
                        let (st_out, _, _, leaf_sol) = status_first_search_ext(
                            self.idx,
                            &self.base,
                            self.rules,
                            self.team,
                            self.target,
                            self.want_make,
                            self.wins_out,
                            false,
                            cond,
                            &self.week_games,
                            cube,
                            st_nodes,
                            st_sol_dl,
                            8,
                            true,
                        );
                        match st_out {
                            Some((false, _)) => {
                                return (
                                    CegarAnswer::Unsat {
                                        core_cube: cube.to_vec(),
                                        cegar_cuts: 0,
                                    },
                                    leaf_sol,
                                );
                            }
                            Some((true, Some(w))) => {
                                return (
                                    CegarAnswer::Sat {
                                        witness_results: w,
                                        cegar_cuts: 0,
                                    },
                                    false,
                                );
                            }
                            _ => {}
                        }
                    }
                }
            }

            if !sov_seen {
                let comb_cap = if self.allow_highs && highs_available() {
                    Duration::from_millis(250)
                } else {
                    Duration::from_millis(1_500)
                };
                let comb_nodes = if self.allow_highs && highs_available() {
                    32_000
                } else {
                    250_000
                };
                let comb_dl = match deadline {
                    Some(dl) => Some(dl.min(std::time::Instant::now() + comb_cap)),
                    None => Some(std::time::Instant::now() + comb_cap),
                };
                match exact_combinatorial_search(
                    self.idx,
                    &self.base,
                    self.rules,
                    self.team,
                    self.target,
                    self.want_make,
                    false,
                    &self.week_games,
                    cube,
                    comb_nodes,
                    comb_dl,
                ) {
                    Some((false, _)) => {
                        return (
                            CegarAnswer::Unsat {
                                core_cube: cube.to_vec(),
                                cegar_cuts: 0,
                            },
                            false,
                        );
                    }
                    Some((true, Some(w))) => {
                        return (
                            CegarAnswer::Sat {
                                witness_results: w,
                                cegar_cuts: 0,
                            },
                            false,
                        );
                    }
                    _ => {}
                }
            }
        }

        if !self.allow_highs {
            return (CegarAnswer::Unknown, false);
        }
        let mut own_key: Vec<(usize, Outcome)> = Vec::new();
        for (v, &wg) in self.week_games.iter().enumerate() {
            if (self.idx.home[wg] == self.team || self.idx.away[wg] == self.team)
                && self.base.result[wg] == Outcome::Unplayed
                && (cube[v] & MASK_ANY).count_ones() == 1
            {
                let m = cube[v] & MASK_ANY;
                let out = if m == MASK_HOME {
                    Outcome::HomeWin
                } else if m == MASK_AWAY {
                    Outcome::AwayWin
                } else {
                    Outcome::Tie
                };
                own_key.push((wg, out));
            }
        }

        if !highs_available() {
            if sov_constraint.is_none() {
                let pos = if let Some(p) = shared_clean.iter().position(|(k, _)| *k == own_key) {
                    p
                } else {
                    let mut own_base = self.base.clone();
                    for &(wg, out) in &own_key {
                        own_base.apply(self.idx, wg, out, None);
                    }
                    let s_new = SeasonCegarSolver::new(
                        self.idx,
                        &own_base,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        false,
                        self.all_ties,
                        &self.week_games,
                    );
                    shared_clean.push((own_key, s_new));
                    shared_clean.len() - 1
                };
                let shared = &mut shared_clean[pos].1;
                let p_lim = match deadline {
                    Some(dl) => {
                        let now = std::time::Instant::now();
                        if now >= dl {
                            return (CegarAnswer::Unknown, false);
                        }
                        Some((dl - now).min(Duration::from_millis(500)))
                    }
                    None => Some(Duration::from_millis(500)),
                };
                let p_ans = shared.solve_cube_pumpkin_with_cap(cube, &[], p_lim, Some(2000));
                if !matches!(p_ans, CegarAnswer::Unknown) {
                    return (
                        match p_ans {
                            CegarAnswer::Unsat { cegar_cuts, .. } => CegarAnswer::Unsat {
                                core_cube: cube.to_vec(),
                                cegar_cuts,
                            },
                            other => other,
                        },
                        true,
                    );
                }
            }
            return (CegarAnswer::Unknown, false);
        }

        let rem_from_dl = || match deadline {
            Some(dl) => {
                let now = std::time::Instant::now();
                if now >= dl {
                    None
                } else {
                    Some(dl - now)
                }
            }
            None => Some(Duration::from_secs(30)),
        };

        // Reuse one persistent clean (`verify_presolve_off = true`) solver per `own_key` across all standard ways
        // of the same list, keeping `team`'s own week games pre-applied (`team_open == 0` even on 2-game weeks!)
        // and retaining warm SOS/SOV lazy cuts across all ways sharing `own_key`.
        if sov_constraint.is_none() {
            let pos = if let Some(p) = shared_clean.iter().position(|(k, _)| *k == own_key) {
                p
            } else {
                let mut own_base = self.base.clone();
                for &(wg, out) in &own_key {
                    own_base.apply(self.idx, wg, out, None);
                }
                let s_new = SeasonCegarSolver::new(
                    self.idx,
                    &own_base,
                    self.rules,
                    self.team,
                    self.target,
                    self.want_make,
                    false,
                    self.all_ties,
                    &self.week_games,
                );
                shared_clean.push((own_key, s_new));
                shared_clean.len() - 1
            };
            let shared = &mut shared_clean[pos].1;
            let Some(rem_s) = rem_from_dl() else {
                return (CegarAnswer::Unknown, true);
            };
            let sov_seen = self.highs.is_some() || self.ever_used_sov_mip;
            let try_lin = !self.want_make || !sov_seen || self.open_games.len() <= 50;
            if try_lin && shared.ensure_linear_highs() {
                let two_cnt_lin = cube
                    .iter()
                    .filter(|&&m| (m & MASK_ANY).count_ones() == 2)
                    .count();
                let (lin_cut_cap, lin_cap_time) = if !self.want_make {
                    let cap_ms = if two_cnt_lin >= 2 { 850 } else { 3_000 };
                    (None, Some(rem_s.min(Duration::from_millis(cap_ms))))
                } else if sov_seen {
                    (Some(3), Some(rem_s.min(Duration::from_millis(15))))
                } else if self.target == ClinchTarget::Playoffs {
                    (Some(25), Some(rem_s.min(Duration::from_millis(400))))
                } else {
                    (Some(45), Some(rem_s.min(Duration::from_millis(300))))
                };
                let lin = shared.linear_highs.as_mut().unwrap();
                lin.set_verify_presolve_off(true);
                let lin_ans = lin.solve_cube_capped(cube, lin_cut_cap, lin_cap_time);
                if !matches!(lin_ans, CegarAnswer::Unknown) {
                    return (
                        match lin_ans {
                            CegarAnswer::Unsat { cegar_cuts, .. } => CegarAnswer::Unsat {
                                core_cube: cube.to_vec(),
                                cegar_cuts,
                            },
                            other => other,
                        },
                        true,
                    );
                }
            }
            let own_unc = (0..self.week_games.len()).any(|v| {
                let wg = self.week_games[v];
                (self.idx.home[wg] == self.team || self.idx.away[wg] == self.team)
                    && self.base.result[wg] == Outcome::Unplayed
                    && (cube[v] & MASK_ANY) == MASK_ANY
            });
            let two_cnt_split = cube
                .iter()
                .filter(|&&m| (m & MASK_ANY).count_ones() == 2)
                .count();
            if self.want_make && sov_seen && self.open_games.len() <= 50 && shared.ensure_highs() {
                let Some(rem_h) = rem_from_dl() else {
                    return (CegarAnswer::Unknown, true);
                };
                let highs = shared.highs.as_mut().unwrap();
                let h_ms = if two_cnt_split >= 2 { 1_000 } else { 2_500 };
                highs.set_verify_presolve_off(true);
                let h_ans = highs.solve_cube_capped(
                    cube,
                    Some(80),
                    Some(rem_h.min(Duration::from_millis(h_ms))),
                );
                if !matches!(h_ans, CegarAnswer::Unknown) {
                    return (
                        match h_ans {
                            CegarAnswer::Unsat { cegar_cuts, .. } => CegarAnswer::Unsat {
                                core_cube: cube.to_vec(),
                                cegar_cuts,
                            },
                            other => other,
                        },
                        true,
                    );
                }
            }
            if self.want_make
                && self.target == ClinchTarget::TopSeed
                && sov_seen
                && self.open_games.len() > 50
            {
                let mut cube_sings: Vec<(usize, Outcome)> = Vec::new();
                for (v, &wg) in self.week_games.iter().enumerate() {
                    let m = cube[v] & MASK_ANY;
                    if m.count_ones() == 1 && self.base.result[wg] == Outcome::Unplayed {
                        let out = if m == MASK_HOME {
                            Outcome::HomeWin
                        } else if m == MASK_AWAY {
                            Outcome::AwayWin
                        } else {
                            Outcome::Tie
                        };
                        cube_sings.push((wg, out));
                    }
                }
                if cube_sings.len() >= 4 {
                    let sub_pos = shared_clean
                        .iter()
                        .enumerate()
                        .filter(|(_, (k, _))| {
                            k.len() >= 4 && k.iter().all(|pair| cube_sings.contains(pair))
                        })
                        .max_by_key(|(_, (k, _))| k.len())
                        .map(|(i, _)| i)
                        .or_else(|| {
                            if shared_clean.len() < 12 {
                                let key4 = cube_sings[..4].to_vec();
                                let mut sub_base = self.base.clone();
                                for &(wg, out) in &key4 {
                                    sub_base.apply(self.idx, wg, out, None);
                                }
                                let s_sub = SeasonCegarSolver::new(
                                    self.idx,
                                    &sub_base,
                                    self.rules,
                                    self.team,
                                    self.target,
                                    self.want_make,
                                    false,
                                    self.all_ties,
                                    &self.week_games,
                                );
                                shared_clean.push((key4, s_sub));
                                Some(shared_clean.len() - 1)
                            } else {
                                None
                            }
                        });
                    if let Some(sp) = sub_pos {
                        let sub_sh = &mut shared_clean[sp].1;
                        if sub_sh.allow_highs && sub_sh.ensure_highs() {
                            let Some(rem_sh) = rem_from_dl() else {
                                return (CegarAnswer::Unknown, true);
                            };
                            let highs = sub_sh.highs.as_mut().unwrap();
                            let was_cold = highs.total_cuts_added == 0;
                            let h_ms = if was_cold { 3_400 } else { 750 };
                            highs.set_verify_presolve_off(true);
                            let h_ans = highs.solve_cube_capped(
                                cube,
                                Some(80),
                                Some(rem_sh.min(Duration::from_millis(h_ms))),
                            );
                            if !matches!(h_ans, CegarAnswer::Unknown) {
                                return (
                                    match h_ans {
                                        CegarAnswer::Unsat { cegar_cuts, .. } => {
                                            CegarAnswer::Unsat {
                                                core_cube: cube.to_vec(),
                                                cegar_cuts,
                                            }
                                        }
                                        other => other,
                                    },
                                    true,
                                );
                            } else if was_cold {
                                sub_sh.allow_highs = false;
                            }
                        }
                    }
                }
            }
            if (self.open_games.len() <= 50 || !own_unc)
                && (1..=5).contains(&two_cnt_split)
                && let Some(sv2) = (0..self.week_games.len())
                    .filter(|&v| (cube[v] & MASK_ANY).count_ones() == 2)
                    .max_by_key(|&v| {
                        let wg = self.week_games[v];
                        let conf = self.idx.conf_of[self.team];
                        u8::from(self.idx.conf_of[self.idx.home[wg]] == conf)
                            + u8::from(self.idx.conf_of[self.idx.away[wg]] == conf)
                    })
            {
                let m2 = cube[sv2] & MASK_ANY;
                let mut any_by_sol = false;
                for bit in [MASK_HOME, MASK_AWAY, MASK_TIE] {
                    if (m2 & bit) == 0 {
                        continue;
                    }
                    let Some(rem_b) = rem_from_dl() else {
                        return (CegarAnswer::Unknown, true);
                    };
                    let mut child = cube.to_vec();
                    child[sv2] = bit;
                    let (b_ans, b_sol) =
                        self.confirm_unsat_cube_shared(&child, None, Some(rem_b), shared_clean);
                    any_by_sol |= b_sol;
                    match b_ans {
                        CegarAnswer::Unsat { .. } => {}
                        CegarAnswer::Sat {
                            witness_results,
                            cegar_cuts,
                        } => {
                            return (
                                CegarAnswer::Sat {
                                    witness_results,
                                    cegar_cuts,
                                },
                                false,
                            );
                        }
                        CegarAnswer::Unknown => return (CegarAnswer::Unknown, true),
                    }
                }
                return (
                    CegarAnswer::Unsat {
                        core_cube: cube.to_vec(),
                        cegar_cuts: 0,
                    },
                    any_by_sol,
                );
            }
        }

        // Build a clean single-cube model with singleton `cube` games already applied to `clean_base`.
        let mut clean_base = self.base.clone();
        let mut sub_week = Vec::new();
        let mut sub_cube = Vec::new();
        let mut old_to_sub = vec![None; self.week_games.len()];
        for (v, &wg) in self.week_games.iter().enumerate() {
            let m = cube[v] & MASK_ANY;
            if m == 0 {
                return (
                    CegarAnswer::Unsat {
                        core_cube: cube.to_vec(),
                        cegar_cuts: 0,
                    },
                    false,
                );
            }
            if m.count_ones() == 1 && clean_base.result[wg] == Outcome::Unplayed {
                let out = if m == MASK_HOME {
                    Outcome::HomeWin
                } else if m == MASK_AWAY {
                    Outcome::AwayWin
                } else {
                    Outcome::Tie
                };
                clean_base.apply(self.idx, wg, out, None);
            } else if clean_base.result[wg] == Outcome::Unplayed {
                old_to_sub[v] = Some(sub_week.len());
                sub_week.push(wg);
                sub_cube.push(m);
            }
        }

        let mut clean = SeasonCegarSolver::new(
            self.idx,
            &clean_base,
            self.rules,
            self.team,
            self.target,
            self.want_make,
            false,
            self.all_ties,
            &sub_week,
        );
        clean.force_highs = sov_constraint.is_some();

        let rem_for_clean = || match deadline {
            Some(dl) => {
                let now = std::time::Instant::now();
                if now >= dl {
                    None
                } else {
                    Some(dl - now)
                }
            }
            None => Some(Duration::from_secs(30)),
        };

        let Some(rem) = rem_for_clean() else {
            return (CegarAnswer::Unknown, true);
        };

        if let Some((sov_vars, min_hw)) = sov_constraint {
            let mut adj_hw = min_hw;
            let mut mapped_vars = Vec::new();
            for &(wv, fav_home) in sov_vars {
                let wg = self.week_games[wv];
                if clean_base.result[wg] != Outcome::Unplayed {
                    let hp = clean_base.result[wg].home_points() as i64;
                    adj_hw -= if fav_home { hp } else { 2 - hp };
                } else if let Some(sv) = old_to_sub[wv] {
                    mapped_vars.push((sv, fav_home));
                }
            }
            if !clean.ensure_highs() {
                return (CegarAnswer::Unknown, true);
            }
            clean.highs.as_mut().unwrap().set_verify_presolve_off(true);
            let ans = clean.solve_cube_with_sov_bounds(
                &sub_cube,
                &mapped_vars,
                Some(adj_hw.max(0)),
                None,
                Some(rem),
            );
            return (
                match ans {
                    CegarAnswer::Unsat { cegar_cuts, .. } => CegarAnswer::Unsat {
                        core_cube: cube.to_vec(),
                        cegar_cuts,
                    },
                    other => other,
                },
                true,
            );
        }

        // Try clean pure-linear HiGHS (`verify_presolve_off = true`) first (5-15ms on 99% of cubes!),
        // capped at 400ms on `Playoffs` so Playoff Pigeonhole instances (e.g. 2023 SF w15) fall through
        // quickly to `pumpkin-core` CDCL/LCG (`~500ms`) and then clean McCormick HiGHS!
        if clean.ensure_linear_highs() {
            let sov_seen = self.highs.is_some() || self.ever_used_sov_mip;
            let (lin_cut_cap, lin_cap_time) = if self.want_make && sov_seen {
                (Some(5), Some(rem.min(Duration::from_millis(40))))
            } else if self.target == ClinchTarget::Playoffs {
                (Some(25), Some(rem.min(Duration::from_millis(400))))
            } else if self.want_make {
                (Some(45), Some(rem.min(Duration::from_millis(600))))
            } else {
                (Some(250), Some(rem))
            };
            let lin = clean.linear_highs.as_mut().unwrap();
            lin.set_verify_presolve_off(true);
            let lin_ans = lin.solve_cube_capped(&sub_cube, lin_cut_cap, lin_cap_time);
            if !matches!(lin_ans, CegarAnswer::Unknown) {
                return (
                    match lin_ans {
                        CegarAnswer::Unsat { cegar_cuts, .. } => CegarAnswer::Unsat {
                            core_cube: cube.to_vec(),
                            cegar_cuts,
                        },
                        other => other,
                    },
                    true,
                );
            }
        }
        if self.target == ClinchTarget::Playoffs
            && let Some(rem_p) = rem_for_clean()
        {
            let p_cap = Some(rem_p.min(Duration::from_millis(3_000)));
            let p_ans = clean.solve_cube_pumpkin_with_cap(&sub_cube, &[], p_cap, Some(2000));
            if !matches!(p_ans, CegarAnswer::Unknown) {
                return (
                    match p_ans {
                        CegarAnswer::Unsat { cegar_cuts, .. } => CegarAnswer::Unsat {
                            core_cube: cube.to_vec(),
                            cegar_cuts,
                        },
                        other => other,
                    },
                    true,
                );
            }
        }
        let Some(rem2) = rem_for_clean() else {
            return (CegarAnswer::Unknown, true);
        };
        if clean.ensure_highs() {
            let highs = clean.highs.as_mut().unwrap();
            highs.set_verify_presolve_off(true);
            let ans = highs.solve_cube(&sub_cube, Some(rem2));
            return (
                match ans {
                    CegarAnswer::Unsat { cegar_cuts, .. } => CegarAnswer::Unsat {
                        core_cube: cube.to_vec(),
                        cegar_cuts,
                    },
                    other => other,
                },
                true,
            );
        }
        (CegarAnswer::Unknown, true)
    }

    fn solve_cube_pumpkin(
        &mut self,
        cube: &[u8],
        extra_assumptions: &[Predicate],
        timeout: Option<Duration>,
        allow_cut_cap: bool,
    ) -> CegarAnswer {
        let default_cap = if allow_cut_cap {
            Some(if self.open_games.len() <= 50 {
                60
            } else if self.linear_highs.is_some() || self.highs.is_some() {
                20
            } else {
                40
            })
        } else {
            None
        };
        self.solve_cube_pumpkin_with_cap(cube, extra_assumptions, timeout, default_cap)
    }

    fn solve_cube_pumpkin_with_cap(
        &mut self,
        cube: &[u8],
        extra_assumptions: &[Predicate],
        timeout: Option<Duration>,
        cut_cap_opt: Option<usize>,
    ) -> CegarAnswer {
        if self.pumpkin_globally_unsat {
            return CegarAnswer::Unsat {
                core_cube: vec![MASK_ANY; self.week_games.len()],
                cegar_cuts: 0,
            };
        }
        if self.pumpkin_timed_out || timeout.is_some_and(|d| d.is_zero()) {
            return CegarAnswer::Unknown;
        }
        if extra_assumptions.is_empty()
            && self.post_schwartz_conservation_cuts(Some(cube))
            && !self.pumpkin_globally_unsat
        {
            self.brancher = self.solver.default_brancher();
        }
        if self.pumpkin_globally_unsat {
            return CegarAnswer::Unsat {
                core_cube: vec![MASK_ANY; self.week_games.len()],
                cegar_cuts: 0,
            };
        }
        let mut assumptions = Vec::with_capacity(cube.len() + extra_assumptions.len());
        for (v, &mask) in cube.iter().enumerate() {
            if mask == MASK_ANY {
                continue;
            }
            let Some(col) = self.week_col[v] else {
                let played_bit = match self.base.result[self.week_games[v]] {
                    Outcome::HomeWin => MASK_HOME,
                    Outcome::AwayWin => MASK_AWAY,
                    Outcome::Tie => MASK_TIE,
                    Outcome::Unplayed => 0,
                };
                if (mask & played_bit) == 0 {
                    let mut core_cube = vec![MASK_ANY; self.week_games.len()];
                    core_cube[v] = mask;
                    return CegarAnswer::Unsat {
                        core_cube,
                        cegar_cuts: 0,
                    };
                }
                continue;
            };
            let p_var = self.p_vars[col];
            let pred = mask_to_predicate(p_var, mask);
            assumptions.push(pred);
        }
        assumptions.extend_from_slice(extra_assumptions);

        let mut timer = timeout.map(TimeBudget::starting_now);
        let mut cuts_here = 0usize;
        let mut vals = vec![0i32; self.p_vars.len()];
        let mut trace_buf: Vec<StepDecision> = Vec::new();

        loop {
            if self.pumpkin_globally_unsat {
                return CegarAnswer::Unsat {
                    core_cube: vec![MASK_ANY; self.week_games.len()],
                    cegar_cuts: cuts_here,
                };
            }
            if let Some(cut_cap) = cut_cap_opt
                && self.allow_highs
                && highs_available()
                && cuts_here >= cut_cap
            {
                self.pumpkin_timeouts += 1;
                return CegarAnswer::Unknown;
            }
            enum StepOutcome {
                Candidate,
                UnsatCore(Box<[Predicate]>),
                UnsatGlobal,
                TimedOut,
            }

            let step_outcome = if let Some(ref mut budget) = timer {
                match self.solver.satisfy_under_assumptions(
                    &mut self.brancher,
                    budget,
                    &mut self.resolver,
                    &assumptions,
                ) {
                    SatisfactionResultUnderAssumptions::Satisfiable(sat) => {
                        let sol = sat.solution();
                        for (k, &pv) in self.p_vars.iter().enumerate() {
                            vals[k] = sol.get_integer_value(pv);
                        }
                        StepOutcome::Candidate
                    }
                    SatisfactionResultUnderAssumptions::UnsatisfiableUnderAssumptions(
                        mut unsat,
                    ) => StepOutcome::UnsatCore(unsat.extract_core()),
                    SatisfactionResultUnderAssumptions::Unsatisfiable(_) => {
                        StepOutcome::UnsatGlobal
                    }
                    SatisfactionResultUnderAssumptions::Unknown(_) => StepOutcome::TimedOut,
                }
            } else {
                match self.solver.satisfy_under_assumptions(
                    &mut self.brancher,
                    &mut Indefinite,
                    &mut self.resolver,
                    &assumptions,
                ) {
                    SatisfactionResultUnderAssumptions::Satisfiable(sat) => {
                        let sol = sat.solution();
                        for (k, &pv) in self.p_vars.iter().enumerate() {
                            vals[k] = sol.get_integer_value(pv);
                        }
                        StepOutcome::Candidate
                    }
                    SatisfactionResultUnderAssumptions::UnsatisfiableUnderAssumptions(
                        mut unsat,
                    ) => StepOutcome::UnsatCore(unsat.extract_core()),
                    SatisfactionResultUnderAssumptions::Unsatisfiable(_) => {
                        StepOutcome::UnsatGlobal
                    }
                    SatisfactionResultUnderAssumptions::Unknown(_) => StepOutcome::TimedOut,
                }
            };

            match step_outcome {
                StepOutcome::TimedOut => {
                    // Work around pumpkin-core 0.5.0 bug: `restore_state_at_root` leaves `internal_state == Timeout`
                    // when a timeout fires at checkpoint 0, which panics on subsequent `satisfy_under_assumptions`.
                    // When escalating to HiGHS (`allow_cut_cap`), rebuild a clean Pumpkin solver in ~0.3ms so
                    // subsequent SAT cubes continue resolving in 1-5ms!
                    self.pumpkin_timeouts += 1;
                    if cut_cap_opt.is_some() && self.pumpkin_timeouts < 10 {
                        self.rebuild_pumpkin();
                    } else {
                        self.pumpkin_timed_out = true;
                    }
                    return CegarAnswer::Unknown;
                }
                StepOutcome::UnsatGlobal => {
                    self.pumpkin_timeouts = 0;
                    self.pumpkin_globally_unsat = true;
                    return CegarAnswer::Unsat {
                        core_cube: vec![MASK_ANY; self.week_games.len()],
                        cegar_cuts: cuts_here,
                    };
                }
                StepOutcome::UnsatCore(core) => {
                    self.pumpkin_timeouts = 0;
                    let core_cube = self.map_core_to_cube(&core, cube);
                    return CegarAnswer::Unsat {
                        core_cube,
                        cegar_cuts: cuts_here,
                    };
                }
                StepOutcome::Candidate => {
                    self.scratch.copy_from(&self.base);
                    for (k, &g) in self.open_games.iter().enumerate() {
                        self.scratch
                            .apply(self.idx, g, Outcome::from_home_points(vals[k] as u8), None);
                    }
                    trace_buf.clear();
                    let ok = verify_completion(
                        self.idx,
                        &self.scratch,
                        self.rules,
                        self.team,
                        self.target,
                        self.want_make,
                        self.all_ties,
                        Some(&mut trace_buf),
                    );
                    if ok {
                        self.pumpkin_timeouts = 0;
                        return CegarAnswer::Sat {
                            witness_results: self.scratch.result.clone(),
                            cegar_cuts: cuts_here,
                        };
                    }

                    let hit_sov_or_sos = trace_buf.iter().any(|d| {
                        matches!(
                            d.step,
                            DecisionKind::Step(
                                StepId::StrengthOfVictory | StepId::StrengthOfSchedule
                            )
                        )
                    });
                    if hit_sov_or_sos && self.try_polish_sov_candidate(cube, &trace_buf) {
                        return CegarAnswer::Sat {
                            witness_results: self.scratch.result.clone(),
                            cegar_cuts: cuts_here,
                        };
                    }
                    if hit_sov_or_sos
                        && cut_cap_opt == Some(20)
                        && (self.linear_highs.is_some() || self.highs.is_some())
                        && cuts_here >= 1
                    {
                        return CegarAnswer::Unknown;
                    }

                    if cuts_here < self.debug_print_cuts {
                        let eq_clubs: Vec<&str> = self
                            .rivals
                            .iter()
                            .copied()
                            .filter(|&i| {
                                let gi = i64::from(self.idx.scheduled_games_count[i]);
                                self.scratch.pct_num(i) * i64::from(self.idx.scheduled_games_count[self.team])
                                    == self.scratch.pct_num(self.team) * gi
                            })
                            .map(|i| self.idx.team_ids[i].as_str())
                            .collect();
                        let steps_summary: Vec<String> = trace_buf
                            .iter()
                            .map(|d| {
                                let cs: Vec<&str> =
                                    d.clubs.iter().map(|c| self.idx.team_ids[c].as_str()).collect();
                                let ss: Vec<&str> =
                                    d.survivors.iter().map(|c| self.idx.team_ids[c].as_str()).collect();
                                format!("{:?}({:?}: {:?}->{:?})", d.kind, d.step, cs, ss)
                            })
                            .collect();
                        eprintln!(
                            "    [cut #{cuts_here} {} {:?}] eq={eq_clubs:?} | trace={steps_summary:?}",
                            self.idx.team_ids[self.team], self.target
                        );
                    }
                    let added_new_vars = self.learn_rejection_cut(&vals, &trace_buf);
                    cuts_here += 1;
                    self.total_cuts_added += 1;
                    if added_new_vars && !self.pumpkin_globally_unsat {
                        self.brancher = self.solver.default_brancher();
                    }
                }
            }
        }
    }

    fn map_core_to_cube(&self, core: &[Predicate], original_cube: &[u8]) -> Vec<u8> {
        let mut core_cube = vec![MASK_ANY; self.week_games.len()];
        for &pred in core {
            for (v, &col_opt) in self.week_col.iter().enumerate() {
                let Some(col) = col_opt else {
                    continue;
                };
                let p_var = self.p_vars[col];
                if pred.get_domain() != p_var {
                    continue;
                }
                let mut m = 0u8;
                if predicate![p_var == 2].implies(pred) {
                    m |= MASK_HOME;
                }
                if predicate![p_var == 0].implies(pred) {
                    m |= MASK_AWAY;
                }
                if predicate![p_var == 1].implies(pred) {
                    m |= MASK_TIE;
                }
                core_cube[v] &= m;
                // Keep within valid assumption support if needed, though widened `m` is sound!
                let _ = original_cube;
            }
        }
        core_cube
    }

    /// Builds and posts an exact nogood clause explaining why `self.scratch` failed `verify_completion`.
    fn learn_rejection_cut(&mut self, vals: &[i32], trace: &[StepDecision]) -> bool {
        let mut premises: Vec<Predicate> = Vec::new();
        let mut added_new_var = false;

        let g_t = i64::from(self.idx.scheduled_games_count[self.team]);
        let t_num = self.scratch.pct_num(self.team);
        let own_div = self.idx.div_of[self.team];

        // Check if `own_div` alone already settled `verify_completion` (`TopSeed` loss of own div, or `Playoffs` win of own div)!
        let won_own_div = verify_completion(
            self.idx,
            &self.scratch,
            self.rules,
            self.team,
            ClinchTarget::Division,
            true,
            self.all_ties,
            None,
        );
        let own_div_only = (self.target == ClinchTarget::TopSeed && self.want_make && !won_own_div)
            || (self.target == ClinchTarget::Playoffs && !self.want_make && won_own_div);

        let mut total_gt = 0usize;
        let mut div_has_above = [false; 16];
        let mut div_has_eq = [false; 16];
        let mut div_eq_total = [0usize; 16];
        div_eq_total[own_div] = 1; // `team` itself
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

        // Identify rivals pruned in a 2-club `DivisionPruning` that never entered any WildCard step.
        let mut pruned_by_div = ClubSet::EMPTY;
        let mut active_in_wc_steps = ClubSet::EMPTY;
        if self.want_make && self.target == ClinchTarget::Playoffs {
            for dec in trace {
                if dec.kind == standings_core::TieKind::WildCard {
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
                d.kind != standings_core::TieKind::WildCard
                    || matches!(
                        d.step,
                        DecisionKind::DivisionPruning | DecisionKind::SameDivisionOrder
                    )
            })
            && trace.iter().any(|d| {
                d.kind == standings_core::TieKind::WildCard
                    && d.clubs.contains(self.team)
                    && !d.survivors.contains(self.team)
            });

        let top_seed_seeding_only =
            self.target == ClinchTarget::TopSeed && self.want_make && won_own_div;
        let mut seeding_entrants = ClubSet::EMPTY;
        if top_seed_seeding_only {
            for dec in trace {
                if dec.kind == standings_core::TieKind::Seeding {
                    seeding_entrants = ClubSet(seeding_entrants.0 | dec.clubs.0);
                }
            }
        }

        // 1. Tight relative record status of conference rivals against `team`.
        for &i in &self.rivals {
            let d = self.idx.div_of[i];
            if (own_div_only && d != own_div) || (top_seed_seeding_only && d == own_div) {
                continue;
            }
            let g_i = i64::from(self.idx.scheduled_games_count[i]);
            let d_val = self.scratch.pct_num(i) * g_t - t_num * g_i;
            let gt = self.gt_lits[i].unwrap();
            let ge0 = self.ge0_lits[i].unwrap();
            let eq0 = self.eq0_lits[i].unwrap();

            if wc_pruned_on_final_slot && d != own_div {
                if d_val > 0 {
                    premises.push(gt.get_true_predicate());
                }
                continue;
            }

            if d_val > 0 {
                if !self.want_make && !div_has_eq[d] {
                    // Dropping `i` from `> team` to `< team` when `E_d` is empty only helps `team` more!
                    premises.push((!eq0).get_true_predicate());
                } else {
                    premises.push(gt.get_true_predicate());
                }
            } else if d_val < 0 {
                if self.want_make && (d == own_div || div_has_above[d] || !div_has_eq[d]) {
                    // Raising `i` from `< team` to `> team` only hurts `team` more!
                    premises.push((!eq0).get_true_predicate());
                } else {
                    premises.push((!ge0).get_true_predicate());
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
                // `i` was pruned in a 2-club division tie; dropping `i` below `t_num` sends the same winner!
            } else {
                premises.push(eq0.get_true_predicate());
            }
        }

        // 2. Exact deterministic tiebreak step inequalities along the trace.
        let has_unknowable = trace
            .iter()
            .any(|d| matches!(d.step, DecisionKind::Unknowable(..)));
        let trace_len = trace.len();

        for (step_idx, dec) in trace.iter().enumerate() {
            if wc_pruned_on_final_slot
                && matches!(
                    dec.kind,
                    standings_core::TieKind::DivisionTitle | standings_core::TieKind::DivisionOrder
                )
                && !dec.clubs.iter().any(|c| self.idx.div_of[c] == own_div)
            {
                continue;
            }
            if top_seed_seeding_only
                && dec.kind == standings_core::TieKind::DivisionTitle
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
                                        let pv = self.p_vars[k];
                                        let c_home = self.idx.home[g] == c;
                                        let c_won =
                                            (c_home && vals[k] == 2) || (!c_home && vals[k] == 0);
                                        if !c_won {
                                            premises.push(if c_home {
                                                predicate![pv <= 1]
                                            } else {
                                                predicate![pv >= 1]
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
                                        let pv = self.p_vars[k];
                                        let c_home = self.idx.home[g] == c;
                                        let opp_won =
                                            (c_home && vals[k] == 0) || (!c_home && vals[k] == 2);
                                        if !opp_won {
                                            premises.push(if c_home {
                                                predicate![pv >= 1]
                                            } else {
                                                predicate![pv <= 1]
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
                                    let pv = self.p_vars[k];
                                    let v = vals[k];
                                    premises.push(predicate![pv == v]);
                                }
                            }
                        }
                    }
                }
                StepId::StrengthOfVictory => {
                    self.pumpkin_used_sov = true;
                    let mut active_clubs = dec.clubs;
                    let mut active_surv = dec.survivors;
                    if is_terminal_team_loss {
                        let w = dec.survivors.first().unwrap();
                        active_clubs = ClubSet::EMPTY;
                        active_clubs.insert(self.team);
                        active_clubs.insert(w);
                        active_surv = ClubSet::singleton(w);
                    }
                    // Fix win vs non-win indicator of `active_clubs`'s open games so defeated sets match.
                    for c in active_clubs.iter() {
                        for &g in &self.idx.team_games[c] {
                            if let Some(k) = self.col_of_game[g] {
                                let pv = self.p_vars[k];
                                let v = vals[k];
                                if self.idx.home[g] == c {
                                    premises.push(if v == 2 {
                                        predicate![pv >= 2]
                                    } else {
                                        predicate![pv <= 1]
                                    });
                                } else {
                                    premises.push(if v == 0 {
                                        predicate![pv <= 0]
                                    } else {
                                        predicate![pv >= 1]
                                    });
                                }
                            }
                        }
                    }
                    let exprs: Vec<(usize, LinExpr, i32)> = active_clubs
                        .iter()
                        .map(|c| {
                            let (e, d) = self.sov_expr_for_scratch(c);
                            (c, e, d)
                        })
                        .collect();
                    if self.push_ratio_survivor_premises(
                        &exprs,
                        active_surv,
                        has_unknowable,
                        &mut premises,
                    ) {
                        added_new_var = true;
                    }
                    // Also post local division-scoped `cnt[w] = 1` cut whenever multi-way invariance holds!
                    for w in dec.survivors.iter() {
                        if w != self.team && self.try_post_local_sov_dominance(w, vals) {
                            added_new_var = true;
                        }
                    }
                }
                StepId::HeadToHead => {
                    let exprs: Vec<(usize, LinExpr, i32)> = dec
                        .clubs
                        .iter()
                        .map(|c| {
                            let (e, d) = self.h2h_expr(c, dec.clubs);
                            (c, e, d)
                        })
                        .collect();
                    if exprs.iter().all(|&(_, _, d)| d > 0)
                        && self.push_ratio_survivor_premises(
                            &exprs,
                            dec.survivors,
                            has_unknowable,
                            &mut premises,
                        )
                    {
                        added_new_var = true;
                    }
                }
                StepId::DivisionRecord => {
                    let mut active_clubs = dec.clubs;
                    let mut active_surv = dec.survivors;
                    if is_terminal_team_loss {
                        let w = dec.survivors.first().unwrap();
                        active_clubs = ClubSet::EMPTY;
                        active_clubs.insert(self.team);
                        active_clubs.insert(w);
                        active_surv = ClubSet::singleton(w);
                    }
                    let exprs: Vec<(usize, LinExpr, i32)> = active_clubs
                        .iter()
                        .map(|c| {
                            let d = 2 * i32::from(self.idx.scheduled_div_games_count[c]);
                            (c, self.div_exprs[c].clone(), d)
                        })
                        .collect();
                    if exprs.iter().all(|&(_, _, d)| d > 0)
                        && self.push_ratio_survivor_premises(
                            &exprs,
                            active_surv,
                            has_unknowable,
                            &mut premises,
                        )
                    {
                        added_new_var = true;
                    }
                }
                StepId::ConferenceRecord => {
                    let mut active_clubs = dec.clubs;
                    let mut active_surv = dec.survivors;
                    if is_terminal_team_loss {
                        let w = dec.survivors.first().unwrap();
                        active_clubs = ClubSet::EMPTY;
                        active_clubs.insert(self.team);
                        active_clubs.insert(w);
                        active_surv = ClubSet::singleton(w);
                    }
                    let exprs: Vec<(usize, LinExpr, i32)> = active_clubs
                        .iter()
                        .map(|c| {
                            let d = 2 * i32::from(self.idx.scheduled_conf_games_count[c]);
                            (c, self.conf_exprs[c].clone(), d)
                        })
                        .collect();
                    if exprs.iter().all(|&(_, _, d)| d > 0)
                        && self.push_ratio_survivor_premises(
                            &exprs,
                            active_surv,
                            has_unknowable,
                            &mut premises,
                        )
                    {
                        added_new_var = true;
                    }
                }
                StepId::CommonGames { minimum } => {
                    let mut common_mask = !0u64;
                    for c in dec.clubs.iter() {
                        common_mask &= self.idx.scheduled_opp_mask[c];
                    }
                    let common = ClubSet(common_mask);
                    let min_den = 2 * i32::from(minimum);
                    let all_valid = dec.clubs.iter().all(|c| {
                        let (_, d) = self.common_expr(c, common);
                        d > 0 && d >= min_den
                    });
                    if all_valid {
                        let mut active_clubs = dec.clubs;
                        let mut active_surv = dec.survivors;
                        if is_terminal_team_loss {
                            let w = dec.survivors.first().unwrap();
                            active_clubs = ClubSet::EMPTY;
                            active_clubs.insert(self.team);
                            active_clubs.insert(w);
                            active_surv = ClubSet::singleton(w);
                        }
                        let exprs: Vec<(usize, LinExpr, i32)> = active_clubs
                            .iter()
                            .map(|c| {
                                let (e, d) = self.common_expr(c, common);
                                (c, e, d)
                            })
                            .collect();
                        if self.push_ratio_survivor_premises(
                            &exprs,
                            active_surv,
                            has_unknowable,
                            &mut premises,
                        ) {
                            added_new_var = true;
                        }
                    }
                }
                StepId::StrengthOfSchedule => {
                    self.pumpkin_used_sov = true;
                    let mut active_clubs = dec.clubs;
                    let mut active_surv = dec.survivors;
                    if is_terminal_team_loss {
                        let w = dec.survivors.first().unwrap();
                        active_clubs = ClubSet::EMPTY;
                        active_clubs.insert(self.team);
                        active_clubs.insert(w);
                        active_surv = ClubSet::singleton(w);
                    }
                    let exprs: Vec<(usize, LinExpr, i32)> = active_clubs
                        .iter()
                        .map(|c| {
                            let (e, d) = self.sos_expr(c);
                            (c, e, d)
                        })
                        .collect();
                    if exprs.iter().all(|&(_, _, d)| d > 0)
                        && self.push_ratio_survivor_premises(
                            &exprs,
                            active_surv,
                            has_unknowable,
                            &mut premises,
                        )
                    {
                        added_new_var = true;
                    }
                }
                _ => {}
            }
        }

        let true_pred = self.solver.get_true_literal().get_true_predicate();
        let false_pred = self.solver.get_false_literal().get_true_predicate();
        let mut nogood: Vec<Predicate> = Vec::with_capacity(premises.len());
        for p in premises {
            if p == true_pred {
                continue;
            }
            debug_assert_ne!(
                p, false_pred,
                "a rejection premise evaluated to unconditionally false"
            );
            let neg = !p;
            if !nogood.contains(&neg) {
                nogood.push(neg);
            }
        }

        if !self.pumpkin_globally_unsat {
            let tag = self.solver.new_constraint_tag();
            self.solver.add_clause(nogood, tag);
            if self.solver.is_inconsistent() {
                self.pumpkin_globally_unsat = true;
            }
        }
        added_new_var
    }

    /// Multi-way invariant local SOV dominance cut (`nfl@2020`):
    /// When `w` (`div(w) != own_div`) is the sole `eq0` club in `div(w)` (`!can_ever_beat(team, w)`
    /// and `< 4` common games between `team` and `w`), `conf(w) >= conf(team)` + `SOV(w) > SOV(team)`
    /// guarantees `w` beats `team` (`cnt[w] = 1` in Playoffs, `false` in TopSeed) regardless of
    /// all 12 clubs in the other 3 divisions!
    fn try_post_local_sov_dominance(&mut self, w: usize, vals: &[i32]) -> bool {
        if self.pumpkin_globally_unsat || self.rules.id != "nfl@2020" || !self.want_make {
            return false;
        }
        if self.target != ClinchTarget::Playoffs && self.target != ClinchTarget::TopSeed {
            return false;
        }
        let own_div = self.idx.div_of[self.team];
        let div_w = self.idx.div_of[w];
        if div_w == own_div || self.can_ever_beat(self.team, w) {
            return false;
        }

        // Verify `w` is at `d == 0` and no other club in `div_w` is at `d == 0` in `self.scratch`.
        let g_t = i64::from(self.idx.scheduled_games_count[self.team]);
        let t_num = self.scratch.pct_num(self.team);
        let g_w = i64::from(self.idx.scheduled_games_count[w]);
        if self.scratch.pct_num(w) * g_t != t_num * g_w {
            return false;
        }
        for &r in &self.rivals {
            if self.idx.div_of[r] == div_w && r != w {
                let g_r = i64::from(self.idx.scheduled_games_count[r]);
                if self.scratch.pct_num(r) * g_t == t_num * g_r {
                    return false;
                }
            }
        }

        // Check `< 4` common games (`den < 8`), OR in `TopSeed` when `already_swept_by(w, team)` collect
        // all distinct 3-way / 4-way `CommonGames(4)` masks (`2`-way never reaches CommonGames since `w` swept `team`!).
        let common = ClubSet(self.idx.scheduled_opp_mask[self.team] & self.idx.scheduled_opp_mask[w]);
        let (_, cmd_t) = self.common_expr(self.team, common);
        let (_, cmd_w) = self.common_expr(w, common);
        let mut multi_common_masks: Vec<u64> = Vec::new();
        if cmd_t >= 8 && cmd_w >= 8 {
            if self.target != ClinchTarget::TopSeed || !self.already_swept_by(w, self.team) {
                return false;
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
            // 3-club `{team, w, z}`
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
            // 4-club `{team, w, z1, z2}`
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

        // Verify `conf(w) >= conf(team)` in `self.scratch`.
        let t_cden = 2 * i32::from(self.idx.scheduled_conf_games_count[self.team]);
        let w_cden = 2 * i32::from(self.idx.scheduled_conf_games_count[w]);
        if t_cden == 0 || w_cden == 0 {
            return false;
        }
        let t_cnum = 2 * i64::from(self.scratch.cw[self.team]) + i64::from(self.scratch.ct[self.team]);
        let w_cnum = 2 * i64::from(self.scratch.cw[w]) + i64::from(self.scratch.ct[w]);
        if w_cnum * i64::from(t_cden) < t_cnum * i64::from(w_cden) {
            return false;
        }

        // Verify `SOV(w) > SOV(team)` in `self.scratch`.
        let (sov_w_e, sov_w_d) = self.sov_expr_for_scratch(w);
        let (sov_t_e, sov_t_d) = self.sov_expr_for_scratch(self.team);
        let sov_diff = LinExpr::cross_diff(&sov_w_e, sov_t_d, &sov_t_e, sov_w_d);
        let mut sov_val = i64::from(sov_diff.constant);
        for &(k, c) in &sov_diff.terms {
            sov_val += i64::from(c) * i64::from(vals[k]);
        }
        if sov_val < 1 {
            return false;
        }

        let mut added = false;
        let mut prem: Vec<Predicate> = Vec::new();
        prem.push(self.eq0_lits[w].unwrap().get_true_predicate());
        for &r in &self.rivals {
            if self.idx.div_of[r] == div_w && r != w {
                prem.push((!self.eq0_lits[r].unwrap()).get_true_predicate());
            }
        }

        let cdiff = LinExpr::cross_diff(&self.conf_exprs[w].clone(), t_cden, &self.conf_exprs[self.team].clone(), w_cden);
        let (w_conf_ge_t, nc) = self.ge_lit(&cdiff, 0);
        added |= nc;
        prem.push(w_conf_ge_t.get_true_predicate());

        for c in [self.team, w] {
            for &g in &self.idx.team_games[c] {
                if let Some(k) = self.col_of_game[g] {
                    let pv = self.p_vars[k];
                    let v = vals[k];
                    if self.idx.home[g] == c {
                        prem.push(if v == 2 { predicate![pv >= 2] } else { predicate![pv <= 1] });
                    } else {
                        prem.push(if v == 0 { predicate![pv <= 0] } else { predicate![pv >= 1] });
                    }
                }
            }
        }

        let (w_sov_gt_t, ns) = self.ge_lit(&sov_diff, 1);
        added |= ns;
        prem.push(w_sov_gt_t.get_true_predicate());

        for cm_mask in multi_common_masks {
            let (cw_e, cw_d) = self.common_expr(w, ClubSet(cm_mask));
            let (ct_e, ct_d) = self.common_expr(self.team, ClubSet(cm_mask));
            let cm_diff = LinExpr::cross_diff(&cw_e, ct_d, &ct_e, cw_d);
            let mut cm_val = i64::from(cm_diff.constant);
            for &(k, c) in &cm_diff.terms {
                cm_val += i64::from(c) * i64::from(vals[k]);
            }
            if cm_val < 0 {
                return added;
            }
            let (w_cm_ge_t, ncm) = self.ge_lit(&cm_diff, 0);
            added |= ncm;
            prem.push(w_cm_ge_t.get_true_predicate());
        }

        let true_pred = self.solver.get_true_literal().get_true_predicate();
        let mut clause: Vec<Predicate> = Vec::with_capacity(prem.len() + 1);
        for p in prem {
            if p != true_pred {
                let neg = !p;
                if !clause.contains(&neg) {
                    clause.push(neg);
                }
            }
        }
        if self.target == ClinchTarget::Playoffs {
            clause.push(self.cnt_lits[w].unwrap().get_true_predicate());
        }
        if !self.pumpkin_globally_unsat {
            let tag = self.solver.new_constraint_tag();
            self.solver.add_clause(clause, tag);
            if self.solver.is_inconsistent() {
                self.pumpkin_globally_unsat = true;
            }
        }
        added
    }

    /// Exact Schwartz (1966) / Hall subset conservation-of-wins cuts over `self.rivals` (`<= 15` clubs).
    /// Runs in ~50 microseconds via O(1) bitmask DP and eliminates exponential LCG pigeonhole searches!
    fn post_schwartz_conservation_cuts(&mut self, cube: Option<&[u8]>) -> bool {
        if self.pumpkin_globally_unsat {
            return false;
        }
        let m = self.rivals.len();
        if m == 0 || m > 15 {
            return false;
        }
        let g_t = i32::from(self.idx.scheduled_games_count[self.team]);
        if g_t <= 0 {
            return false;
        }

        let mut rival_bit = [None::<usize>; MAX_TEAMS];
        let mut base_r = [0i32; 15];
        let mut g_r = [0i32; 15];
        for (bit, &c) in self.rivals.iter().enumerate() {
            rival_bit[c] = Some(bit);
            base_r[bit] = self.base.pct_num(c) as i32;
            g_r[bit] = i32::from(self.idx.scheduled_games_count[c]);
        }

        // Map week games constrained in `cube`
        let mut week_mask_of_open = vec![MASK_ANY; self.open_games.len()];
        if let Some(cb) = cube {
            for (v, &m_v) in cb.iter().enumerate() {
                if m_v != MASK_ANY
                    && let Some(col) = self.week_col[v]
                {
                    week_mask_of_open[col] = m_v;
                }
            }
        }

        // Classify open games:
        // 1. Games involving `self.team`
        let mut team_open_cols: Vec<usize> = Vec::new();
        // 2. Unconstrained non-team open games
        let mut pair_unconstrained = [[0i32; 15]; 15];
        let mut deg_unconstrained = [0i32; 15];
        // 3. Cube-constrained non-team open games: (week_v, col, rb_h, rb_a, min_h, max_h)
        let mut constrained_games: Vec<(usize, Option<usize>, Option<usize>, i32, i32)> = Vec::new();

        for (col, &g) in self.open_games.iter().enumerate() {
            let h = self.idx.home[g];
            let a = self.idx.away[g];
            if h == self.team || a == self.team {
                team_open_cols.push(col);
                continue;
            }
            let rb_h = rival_bit[h];
            let rb_a = rival_bit[a];
            if rb_h.is_none() && rb_a.is_none() {
                continue;
            }
            let m_v = week_mask_of_open[col];
            if m_v == MASK_ANY {
                if let Some(bh) = rb_h {
                    deg_unconstrained[bh] += 1;
                }
                if let Some(ba) = rb_a {
                    deg_unconstrained[ba] += 1;
                }
                if let (Some(bh), Some(ba)) = (rb_h, rb_a) {
                    pair_unconstrained[bh][ba] += 1;
                    pair_unconstrained[ba][bh] += 1;
                }
            } else {
                let min_h = if (m_v & MASK_AWAY) != 0 {
                    0
                } else if (m_v & MASK_TIE) != 0 {
                    1
                } else {
                    2
                };
                let max_h = if (m_v & MASK_HOME) != 0 {
                    2
                } else if (m_v & MASK_TIE) != 0 {
                    1
                } else {
                    0
                };
                constrained_games.push((col, rb_h, rb_a, min_h, max_h));
            }
        }

        // In `solve_cube`, if no non-team game is constrained and team game isn't constrained, base cuts already covered everything!
        if cube.is_some()
            && constrained_games.is_empty()
            && team_open_cols.iter().all(|&col| week_mask_of_open[col] == MASK_ANY)
        {
            return false;
        }

        // Compute `pts_team` bounds
        let t_base = self.base.pct_num(self.team) as i32;
        let mut pt_min = t_base;
        let mut pt_max = t_base;
        for &col in &team_open_cols {
            let g = self.open_games[col];
            let m_v = week_mask_of_open[col];
            let is_home = self.idx.home[g] == self.team;
            let (lo, hi) = if m_v == MASK_ANY {
                (0, 2)
            } else {
                let min_h = if (m_v & MASK_AWAY) != 0 { 0 } else if (m_v & MASK_TIE) != 0 { 1 } else { 2 };
                let max_h = if (m_v & MASK_HOME) != 0 { 2 } else if (m_v & MASK_TIE) != 0 { 1 } else { 0 };
                if is_home { (min_h, max_h) } else { (2 - max_h, 2 - min_h) }
            };
            pt_min += lo;
            pt_max += hi;
        }

        let single_team_opp_bit: Option<usize> = if team_open_cols.len() == 1 {
            let g = self.open_games[team_open_cols[0]];
            rival_bit[self.idx.opponent(g, self.team)]
        } else {
            None
        };
        let total_team_open = team_open_cols.len() as i32;
        // Count how many team_open_cols are against each rival bit (for general upper bound `max_sum`)
        let mut team_games_vs_rival = [0i32; 15];
        for &col in &team_open_cols {
            let g = self.open_games[col];
            if let Some(rb) = rival_bit[self.idx.opponent(g, self.team)] {
                team_games_vs_rival[rb] += 1;
            }
        }

        let num_masks = 1usize << m;
        let mut base_sum = vec![0i32; num_masks];
        let mut uncons_int = vec![0i32; num_masks];
        let mut uncons_deg = vec![0i32; num_masks];
        let mut team_vs_mask = vec![0i32; num_masks];

        for mask in 1..num_masks {
            let b = mask.trailing_zeros() as usize;
            let prev = mask & (mask - 1);
            base_sum[mask] = base_sum[prev] + base_r[b];
            uncons_deg[mask] = uncons_deg[prev] + deg_unconstrained[b];
            team_vs_mask[mask] = team_vs_mask[prev] + team_games_vs_rival[b];
            let mut add_int = 0i32;
            let mut tmp = prev;
            while tmp != 0 {
                let u = tmp.trailing_zeros() as usize;
                add_int += pair_unconstrained[b][u];
                tmp &= tmp - 1;
            }
            uncons_int[mask] = uncons_int[prev] + add_int;
        }

        // Add contributions of `constrained_games` to `min_pts_base[mask]` and `max_pts_base[mask]`
        let mut min_pts = vec![0i32; num_masks];
        let mut max_pts = vec![0i32; num_masks];
        for mask in 1..num_masks {
            let touching_uncons = uncons_deg[mask] - uncons_int[mask];
            let mut mn = base_sum[mask] + 2 * uncons_int[mask];
            let mut mx = base_sum[mask] + 2 * touching_uncons;
            for &(_, rb_h, rb_a, min_h, max_h) in &constrained_games {
                let h_in = rb_h.is_some_and(|b| (mask & (1 << b)) != 0);
                let a_in = rb_a.is_some_and(|b| (mask & (1 << b)) != 0);
                match (h_in, a_in) {
                    (true, true) => {
                        mn += 2;
                        mx += 2;
                    }
                    (true, false) => {
                        mn += min_h;
                        mx += max_h;
                    }
                    (false, true) => {
                        mn += 2 - max_h;
                        mx += 2 - min_h;
                    }
                    (false, false) => {}
                }
            }
            min_pts[mask] = mn;
            max_pts[mask] = mx;
        }

        let mut added_new_var = false;
        let pts_team_expr = self.pts_exprs[self.team].clone();
        let true_pred = self.solver.get_true_literal().get_true_predicate();

        let mut viol_le = vec![false; num_masks];
        let mut viol_lt = vec![false; num_masks];
        let mut viol_ge = vec![false; num_masks];
        let mut viol_gt = vec![false; num_masks];
        let mut cap_le = vec![0i32; num_masks];
        let mut cap_lt = vec![0i32; num_masks];
        let mut need_ge = vec![0i32; num_masks];
        let mut need_gt = vec![0i32; num_masks];

        for pt in pt_min..=pt_max {
            let mut u_le = [0i32; 15];
            let mut u_lt = [0i32; 15];
            let mut l_ge = [0i32; 15];
            let mut l_gt = [0i32; 15];
            for b in 0..m {
                u_le[b] = (pt * g_r[b]).div_euclid(g_t);
                u_lt[b] = (pt * g_r[b] - 1).div_euclid(g_t);
                l_ge[b] = (pt * g_r[b] + g_t - 1).div_euclid(g_t);
                l_gt[b] = (pt * g_r[b]).div_euclid(g_t) + 1;
            }

            viol_le.fill(false);
            viol_lt.fill(false);
            viol_ge.fill(false);
            viol_gt.fill(false);

            let (pt_gt_lit, n_up) = if pt < t_base + 2 * total_team_open {
                self.ge_lit(&pts_team_expr, pt + 1)
            } else {
                (self.solver.get_false_literal(), false)
            };
            let (pt_ge_lit, n_dn) = if pt > t_base {
                self.ge_lit(&pts_team_expr, pt)
            } else {
                (self.solver.get_true_literal(), false)
            };
            added_new_var |= n_up || n_dn;
            let not_pt_le = pt_gt_lit.get_true_predicate();       // !(pts_team <= pt) <=> pts_team >= pt + 1
            let not_pt_ge = (!pt_ge_lit).get_true_predicate();    // !(pts_team >= pt) <=> pts_team <= pt - 1

            for mask in 1..num_masks {
                let b = mask.trailing_zeros() as usize;
                let prev = mask & (mask - 1);
                cap_le[mask] = cap_le[prev] + u_le[b];
                cap_lt[mask] = cap_lt[prev] + u_lt[b];
                need_ge[mask] = need_ge[prev] + l_ge[b];
                need_gt[mask] = need_gt[prev] + l_gt[b];

                // Extra points forced into `mask` from `team`'s games when `pts_team <= pt`:
                let extra_min_from_team = if let Some(opp_b) = single_team_opp_bit
                    && (mask & (1 << opp_b)) != 0
                {
                    (2 - (pt - t_base)).max(0)
                } else {
                    0
                };
                // Max points `mask` can extract from `team`'s games when `pts_team >= pt`:
                let max_from_team = if let Some(opp_b) = single_team_opp_bit {
                    if (mask & (1 << opp_b)) != 0 {
                        (2 - (pt - t_base)).clamp(0, 2)
                    } else {
                        0
                    }
                } else {
                    (2 * team_vs_mask[mask]).min(2 * total_team_open - (pt - t_base).max(0))
                };

                let mn = min_pts[mask] + extra_min_from_team;
                let mx = max_pts[mask] + max_from_team;

                // Check minimal subset violations (`!viol[mask ^ (1 << u)]` for all `u in mask`)
                let any_sub = |viol: &[bool]| -> bool {
                    let mut tmp = mask;
                    while tmp != 0 {
                        let u = tmp.trailing_zeros() as usize;
                        if viol[mask ^ (1 << u)] {
                            return true;
                        }
                        tmp &= tmp - 1;
                    }
                    false
                };

                if mn > cap_le[mask] {
                    viol_le[mask] = true;
                    if !any_sub(&viol_le) {
                        self.emit_hall_clause(
                            mask,
                            not_pt_le,
                            &constrained_games,
                            true,
                            true,
                            true_pred,
                        );
                    }
                }
                if mn > cap_lt[mask] {
                    viol_lt[mask] = true;
                    if !any_sub(&viol_lt) {
                        self.emit_hall_clause(
                            mask,
                            not_pt_le,
                            &constrained_games,
                            true,
                            false,
                            true_pred,
                        );
                    }
                }
                if mx < need_ge[mask] {
                    viol_ge[mask] = true;
                    if !any_sub(&viol_ge) {
                        self.emit_hall_clause(
                            mask,
                            not_pt_ge,
                            &constrained_games,
                            false,
                            true,
                            true_pred,
                        );
                    }
                }
                if mx < need_gt[mask] {
                    viol_gt[mask] = true;
                    if !any_sub(&viol_gt) {
                        self.emit_hall_clause(
                            mask,
                            not_pt_ge,
                            &constrained_games,
                            false,
                            false,
                            true_pred,
                        );
                    }
                }
            }
        }

        added_new_var
    }

    fn emit_hall_clause(
        &mut self,
        mask: usize,
        neg_pt_guard: Predicate,
        constrained_games: &[(usize, Option<usize>, Option<usize>, i32, i32)],
        is_upper_cap: bool,
        use_primary_lit: bool,
        true_pred: Predicate,
    ) {
        let false_pred = self.solver.get_false_literal().get_true_predicate();
        if neg_pt_guard == true_pred {
            return;
        }
        let mut preds: Vec<Predicate> = Vec::new();
        if neg_pt_guard != false_pred {
            preds.push(neg_pt_guard);
        }

        // Negate any boundary `constrained_games` assumptions that tightened `min_pts` or `max_pts`
        for &(col, rb_h, rb_a, min_h, max_h) in constrained_games {
            let h_in = rb_h.is_some_and(|b| (mask & (1 << b)) != 0);
            let a_in = rb_a.is_some_and(|b| (mask & (1 << b)) != 0);
            if h_in == a_in {
                continue;
            }
            let used = if is_upper_cap {
                if h_in { min_h > 0 } else { (2 - max_h) > 0 }
            } else if h_in {
                max_h < 2
            } else {
                (2 - min_h) < 2
            };
            if used {
                let pv = self.p_vars[col];
                // Reconstruct tightest predicate for that bound!
                let assum_pred = if is_upper_cap {
                    if h_in {
                        predicate![pv >= min_h]
                    } else {
                        predicate![pv <= max_h]
                    }
                } else if h_in {
                    predicate![pv <= max_h]
                } else {
                    predicate![pv >= min_h]
                };
                let neg = !assum_pred;
                if !preds.contains(&neg) {
                    preds.push(neg);
                }
            }
        }

        let mut tmp = mask;
        while tmp != 0 {
            let b = tmp.trailing_zeros() as usize;
            let r = self.rivals[b];
            let lit = if is_upper_cap {
                if use_primary_lit {
                    self.gt_lits[r].unwrap()
                } else {
                    self.ge0_lits[r].unwrap()
                }
            } else if use_primary_lit {
                !self.ge0_lits[r].unwrap()
            } else {
                !self.gt_lits[r].unwrap()
            };
            let lp = lit.get_true_predicate();
            if lp == true_pred {
                return;
            }
            if lp != false_pred && !preds.contains(&lp) {
                preds.push(lp);
            }
            tmp &= tmp - 1;
        }

        if !self.pumpkin_globally_unsat {
            let tag = self.solver.new_constraint_tag();
            self.solver.add_clause(preds, tag);
            if self.solver.is_inconsistent() {
                self.pumpkin_globally_unsat = true;
            }
        }
    }

    fn push_ratio_survivor_premises(
        &mut self,
        exprs: &[(usize, LinExpr, i32)],
        survivors: ClubSet,
        has_unknowable: bool,
        premises: &mut Vec<Predicate>,
    ) -> bool {
        let mut added = false;
        let rep = if survivors.contains(self.team) {
            self.team
        } else {
            survivors.first().unwrap()
        };
        let team_must_survive = !has_unknowable
            && self.want_make
            && (self.target == ClinchTarget::TopSeed || self.target == ClinchTarget::Division)
            && rep == self.team;
        let (_, ref rep_e, rep_d) = *exprs.iter().find(|&&(c, _, _)| c == rep).unwrap();
        let rep_e = rep_e.clone();

        for &(c, ref c_e, c_d) in exprs {
            if c == rep {
                continue;
            }
            let diff = LinExpr::cross_diff(&rep_e, c_d, c_e, rep_d);
            if survivors.contains(c) {
                if !team_must_survive {
                    let (l1, n1) = self.ge_lit(&diff, 0);
                    premises.push(l1.get_true_predicate());
                    added |= n1;
                }
                let (l2, n2) = self.ge_lit(&diff.negated(), 0);
                premises.push(l2.get_true_predicate());
                added |= n2;
            } else {
                let (l1, n1) = self.ge_lit(&diff, 1);
                premises.push(l1.get_true_predicate());
                added |= n1;
            }
        }
        added
    }

    fn h2h_expr(&self, c: usize, set: ClubSet) -> (LinExpr, i32) {
        let mut constant = 0i32;
        let mut den = 0i32;
        let mut raw = Vec::new();
        for &g in &self.idx.team_games[c] {
            let opp = self.idx.opponent(g, c);
            if !set.contains(opp) {
                continue;
            }
            den += 2;
            match self.base.result[g] {
                Outcome::Unplayed => {
                    let k = self.col_of_game[g].unwrap();
                    if self.idx.home[g] == c {
                        raw.push((k, 1));
                    } else {
                        constant += 2;
                        raw.push((k, -1));
                    }
                }
                out => {
                    let hp = out.home_points();
                    constant += if self.idx.home[g] == c { hp } else { 2 - hp };
                }
            }
        }
        (LinExpr::from_raw(constant, raw), den)
    }

    fn common_expr(&self, c: usize, common: ClubSet) -> (LinExpr, i32) {
        let mut constant = 0i32;
        let mut den = 0i32;
        let mut raw = Vec::new();
        for &g in &self.idx.team_games[c] {
            let opp = self.idx.opponent(g, c);
            if !common.contains(opp) {
                continue;
            }
            den += 2;
            match self.base.result[g] {
                Outcome::Unplayed => {
                    let k = self.col_of_game[g].unwrap();
                    if self.idx.home[g] == c {
                        raw.push((k, 1));
                    } else {
                        constant += 2;
                        raw.push((k, -1));
                    }
                }
                out => {
                    let hp = out.home_points();
                    constant += if self.idx.home[g] == c { hp } else { 2 - hp };
                }
            }
        }
        (LinExpr::from_raw(constant, raw), den)
    }

    fn sov_expr_for_scratch(&self, c: usize) -> (LinExpr, i32) {
        let mut out = LinExpr::constant(0);
        let mut den = 0i32;
        for &g in &self.idx.team_games[c] {
            let res = self.scratch.result[g];
            let won = (self.idx.home[g] == c && res == Outcome::HomeWin)
                || (self.idx.away[g] == c && res == Outcome::AwayWin);
            if won {
                let opp = self.idx.opponent(g, c);
                out.add_scaled(&self.pts_exprs[opp], 1);
                den += 2 * i32::from(self.idx.scheduled_games_count[opp]);
            }
        }
        (out, den.max(1))
    }

    fn sos_expr(&self, c: usize) -> (LinExpr, i32) {
        let mut out = LinExpr::constant(0);
        let mut den = 0i32;
        for &g in &self.idx.team_games[c] {
            let opp = self.idx.opponent(g, c);
            out.add_scaled(&self.pts_exprs[opp], 1);
            den += 2 * i32::from(self.idx.scheduled_games_count[opp]);
        }
        (out, den)
    }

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
        let tied_rivals: Vec<usize> = if active_set.is_empty() {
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

        let sov_score = |st: &SeasonState| -> i64 {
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
                for &r in &tied_rivals {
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
                for &r in &tied_rivals {
                    let (rn, rd) = ratio(r);
                    let diff = (rn * td - tn * rd) / g_t;
                    best = best.max(diff);
                    sum += diff;
                }
                120 * best + 6 * sum
            }
        };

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
                return self.want_make && !active_set.contains(c) && new_pts * g_t < t_pts * g_c;
            }
            (new_pts * g_t).cmp(&(t_pts * g_c)) == old_rel
        };

        let mut candidate = self.scratch.clone();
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
                    let r_won = (self.idx.home[g_win] == r
                        && candidate.result[g_win] == Outcome::HomeWin)
                        || (self.idx.away[g_win] == r
                            && candidate.result[g_win] == Outcome::AwayWin);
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
                        let before = sov_score(&candidate);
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
                            self.all_ties,
                            None,
                        ) {
                            self.scratch = candidate;
                            return true;
                        }
                        if sov_score(&candidate) <= before {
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
        }
        let mut rel_mask =
            candidate.beaten_mask[self.team] | candidate.played_opp_mask[self.team];
        for &r in &tied_rivals {
            rel_mask |= candidate.beaten_mask[r] | candidate.played_opp_mask[r];
        }

        let mut cur_sc = sov_score(&candidate);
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
                        self.all_ties,
                        None,
                    ) {
                        self.scratch = candidate;
                        return true;
                    }
                    let sc = sov_score(&candidate);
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
        false
    }
}

fn build_cat_expr(
    idx: &SeasonIndex,
    base: &SeasonState,
    col_of_game: &[Option<usize>],
    c: usize,
    filter: impl Fn(usize) -> bool,
) -> LinExpr {
    let mut constant = 0i32;
    let mut raw = Vec::new();
    for &g in &idx.team_games[c] {
        if !filter(g) {
            continue;
        }
        match base.result[g] {
            Outcome::Unplayed => {
                let k = col_of_game[g].unwrap();
                if idx.home[g] == c {
                    raw.push((k, 1));
                } else {
                    constant += 2;
                    raw.push((k, -1));
                }
            }
            out => {
                let hp = out.home_points();
                constant += if idx.home[g] == c { hp } else { 2 - hp };
            }
        }
    }
    LinExpr::from_raw(constant, raw)
}

#[inline]
pub fn mask_to_predicate(p_var: DomainId, mask: u8) -> Predicate {
    match mask & MASK_ANY {
        1 => predicate![p_var >= 2],                         // HomeWin
        2 => predicate![p_var <= 0],                         // AwayWin
        4 => predicate![p_var == 1],                         // Tie
        5 => predicate![p_var >= 1],                         // HomeWin | Tie
        6 => predicate![p_var <= 1],                         // AwayWin | Tie
        3 => predicate![p_var != 1],                         // HomeWin | AwayWin
        m => panic!("unexpected non-ANY game mask: {m}"),
    }
}
