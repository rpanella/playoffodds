//! One-shot compact necessary-condition MIP formulations (`D73`, `D75`, `D78`, `D79`, `D83`, `D84`
//! from `packages/standings/src/clinch/milp.ts`):
//! - `elimination_model`: proves a team eliminated from `TopSeed` or `Playoffs` (or proposes a
//!   tiebreaker-consistent conference completion candidate for `exact_combinatorial_search` to confirm).
//! - `clinch_model`: proves a team has clinched `Playoffs`, `Division`, or `TopSeed` (or proposes a
//!   tiebreaker-consistent miss candidate).
//! - Built directly into `HighsModel` via native C API calls (`0.2ms` construction, zero LP text
//!   serialization/parsing), and every `Infeasible` result is verified with BOTH `presolve = "on"`
//!   AND `presolve = "off"` (`D73` / `D83`).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use standings_core::{
    ClinchTarget, MAX_TEAMS, Outcome, RulesModule, SeasonIndex, SeasonState, verify_completion,
};

use crate::highs_ffi::{HighsModel, HighsSolveResult, MipExpr, gcd_i64, highs_available};
use crate::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE, allowed_count};
use crate::points_bnb::exact_combinatorial_search_game_only;

pub enum OneshotPhase {
    Base,
    Sov,
    ConfirmSov,
    All,
}

pub enum OneshotAnswer {
    Sat(Vec<Outcome>),
    Unsat { used_sov: bool },
    Unknown,
}

enum BuiltModel {
    Impossible,
    Model {
        model: HighsModel,
        state_after_team: SeasonState,
        games: Vec<usize>,
        h_cols: Vec<i32>,
        a_cols: Vec<i32>,
    },
}

#[inline]
fn single_mask_outcome(mask: u8) -> Outcome {
    if (mask & MASK_HOME) != 0 {
        Outcome::HomeWin
    } else if (mask & MASK_AWAY) != 0 {
        Outcome::AwayWin
    } else {
        Outcome::Tie
    }
}

#[inline]
fn best_outcome_for_club(
    idx: &SeasonIndex,
    g: usize,
    club: usize,
    mask: u8,
    maximize: bool,
) -> Outcome {
    let is_home = idx.home[g] == club;
    let (win_bit, win_out, loss_bit, loss_out) = if is_home {
        (MASK_HOME, Outcome::HomeWin, MASK_AWAY, Outcome::AwayWin)
    } else {
        (MASK_AWAY, Outcome::AwayWin, MASK_HOME, Outcome::HomeWin)
    };
    if maximize {
        if (mask & win_bit) != 0 {
            win_out
        } else if (mask & MASK_TIE) != 0 {
            Outcome::Tie
        } else {
            loss_out
        }
    } else if (mask & loss_bit) != 0 {
        loss_out
    } else if (mask & MASK_TIE) != 0 {
        Outcome::Tie
    } else {
        win_out
    }
}

#[inline]
fn game_result_for(idx: &SeasonIndex, s: &SeasonState, g: usize, c: usize) -> i32 {
    match s.result[g] {
        Outcome::HomeWin => {
            if idx.home[g] == c {
                1
            } else {
                -1
            }
        }
        Outcome::AwayWin => {
            if idx.away[g] == c {
                1
            } else {
                -1
            }
        }
        Outcome::Tie => 0,
        Outcome::Unplayed => 0,
    }
}

struct VarBank {
    by_name: HashMap<String, i32>,
}

impl VarBank {
    fn new() -> Self {
        Self {
            by_name: HashMap::with_capacity(256),
        }
    }

    fn bin(&mut self, model: &mut HighsModel, name: &str) -> i32 {
        if let Some(&c) = self.by_name.get(name) {
            c
        } else {
            let c = model.add_binary_var();
            self.by_name.insert(name.to_string(), c);
            c
        }
    }

    fn has(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }
}

#[inline]
fn term(col: i32, c: i64) -> MipExpr {
    MipExpr::var(col, c)
}

#[inline]
fn sum2(mut a: MipExpr, b: &MipExpr, scale_b: i64) -> MipExpr {
    a.add_scaled(b, scale_b);
    a
}

fn prepare_cube_state(
    idx: &SeasonIndex,
    base: &SeasonState,
    team: usize,
    want_make: bool,
    week_games: &[usize],
    cube: &[u8],
) -> Option<(SeasonState, HashMap<usize, u8>)> {
    let mut s = base.clone();
    let mut two_bit: HashMap<usize, u8> = HashMap::new();
    for (v, &wg) in week_games.iter().enumerate() {
        let m = cube[v] & MASK_ANY;
        if m == 0 {
            return None;
        }
        if s.result[wg] != Outcome::Unplayed {
            let cur_bit = match s.result[wg] {
                Outcome::HomeWin => MASK_HOME,
                Outcome::AwayWin => MASK_AWAY,
                Outcome::Tie => MASK_TIE,
                Outcome::Unplayed => 0,
            };
            if (m & cur_bit) == 0 {
                return None;
            }
            continue;
        }
        if allowed_count(m) == 1 {
            s.apply(idx, wg, single_mask_outcome(m), None);
        } else if m != MASK_ANY {
            two_bit.insert(wg, m);
        }
    }

    for &g in &idx.team_games[team] {
        if s.result[g] == Outcome::Unplayed {
            let m = two_bit.remove(&g).unwrap_or(MASK_ANY);
            let out = best_outcome_for_club(idx, g, team, m, want_make);
            s.apply(idx, g, out, None);
        }
    }

    Some((s, two_bit))
}

#[allow(clippy::too_many_arguments)]
fn build_elimination_model(
    idx: &SeasonIndex,
    s: SeasonState,
    two_bit: &HashMap<usize, u8>,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    full: bool,
    with_sov: bool,
    mccormick_int: bool,
) -> Option<BuiltModel> {
    if target != ClinchTarget::TopSeed && target != ClinchTarget::Playoffs {
        return None;
    }
    if rules.id != "nfl@2020" {
        return None;
    }
    let n = idx.n;
    let t_pts = s.pct_num(team);
    let t_g = i64::from(idx.scheduled_games_count[team]);
    if t_g == 0 {
        return None;
    }
    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];
    let conf_teams: Vec<usize> = idx.conf_teams[conf].iter().collect();
    let rivals: Vec<usize> = conf_teams.iter().copied().filter(|&i| i != team).collect();
    if rivals.iter().any(|&i| idx.scheduled_games_count[i] == 0) {
        return None;
    }

    let conf_all = |c: usize| -> i64 { i64::from(idx.scheduled_conf_games_count[c]) };
    let div_all = |c: usize| -> i64 {
        idx.team_games[c]
            .iter()
            .filter(|&&g| idx.division_game[g])
            .count() as i64
    };
    let left_of = |c: usize| -> i64 {
        idx.team_games[c]
            .iter()
            .filter(|&&g| s.result[g] == Outcome::Unplayed)
            .count() as i64
    };
    let t_conf_den = 2 * conf_all(team);
    let t_conf_num = 2 * i64::from(s.cw[team]) + i64::from(s.ct[team]);

    let mut sov_opps = [false; MAX_TEAMS];
    if with_sov {
        let mut any_target = false;
        for &i in &rivals {
            if idx.div_of[i] == own_div {
                continue;
            }
            let g_i = i64::from(idx.scheduled_games_count[i]);
            let limit = t_pts * g_i;
            let most = limit.div_euclid(t_g);
            if limit % t_g == 0 && s.pct_num(i) <= most && s.pct_num(i) + 2 * left_of(i) >= most {
                any_target = true;
                for &g in &idx.team_games[i] {
                    sov_opps[idx.opponent(g, i)] = true;
                }
            }
        }
        if any_target {
            for &g in &idx.team_games[team] {
                sov_opps[idx.opponent(g, team)] = true;
            }
        }
    }

    let mut games: Vec<usize> = Vec::new();
    let mut column: Vec<Option<usize>> = vec![None; idx.game_ids.len()];
    for g in 0..idx.game_ids.len() {
        if s.result[g] != Outcome::Unplayed {
            continue;
        }
        let h = idx.home[g];
        let a = idx.away[g];
        if idx.conf_of[h] != conf && idx.conf_of[a] != conf && !sov_opps[h] && !sov_opps[a] {
            continue;
        }
        column[g] = Some(games.len());
        games.push(g);
    }
    if games.is_empty() {
        return None;
    }

    let mut model = HighsModel::new()?;
    model.verify_presolve_off = true;
    let mut vars = VarBank::new();

    let mut h_cols = Vec::with_capacity(games.len());
    let mut a_cols = Vec::with_capacity(games.len());
    let mut t_cols = Vec::with_capacity(games.len());
    let mut points: Vec<MipExpr> = (0..n).map(|_| MipExpr::constant(0)).collect();
    let mut div_points: Vec<MipExpr> = (0..n).map(|_| MipExpr::constant(0)).collect();
    let mut conf_points: Vec<MipExpr> = (0..n).map(|_| MipExpr::constant(0)).collect();

    for &g in &games {
        let hk = model.add_binary_var();
        let ak = model.add_binary_var();
        let tk = model.add_binary_var();
        if let Some(&m) = two_bit.get(&g) {
            if (m & MASK_HOME) == 0 {
                model.set_col_bounds(hk, 0, 0);
            }
            if (m & MASK_AWAY) == 0 {
                model.set_col_bounds(ak, 0, 0);
            }
            if (m & MASK_TIE) == 0 {
                model.set_col_bounds(tk, 0, 0);
            }
        }
        let mut g_row = MipExpr::var(hk, 1);
        g_row.add_term(ak, 1);
        g_row.add_term(tk, 1);
        model.add_eq(&g_row, 1);

        for (c, w_col) in [(idx.home[g], hk), (idx.away[g], ak)] {
            let mut got = MipExpr::var(w_col, 2);
            got.add_term(tk, 1);
            points[c].add_scaled(&got, 1);
            if idx.conf_of[c] == conf && idx.division_game[g] {
                div_points[c].add_scaled(&got, 1);
            }
            if idx.conf_of[c] == conf && idx.conference_game[g] {
                conf_points[c].add_scaled(&got, 1);
            }
        }
        h_cols.push(hk);
        a_cols.push(ak);
        t_cols.push(tk);
    }

    let h2h = |c: usize, set: &[usize]| -> (i64, i64, MipExpr) {
        let mut set_mask = 0u64;
        for &o in set {
            set_mask |= 1u64 << o;
        }
        let mut b_pts = 0i64;
        let mut den = 0i64;
        let mut open = MipExpr::constant(0);
        for &o in set {
            if o == c {
                continue;
            }
            let w = i64::from(s.h2h_w[c * MAX_TEAMS + o]);
            let l = i64::from(s.h2h_w[o * MAX_TEAMS + c]);
            let t = i64::from(s.h2h_t[c * MAX_TEAMS + o]);
            b_pts += 2 * w + t;
            den += 2 * (w + l + t);
        }
        for &g in &idx.team_games[c] {
            if s.result[g] != Outcome::Unplayed {
                continue;
            }
            let o = idx.opponent(g, c);
            if (set_mask & (1u64 << o)) == 0 {
                continue;
            }
            den += 2;
            let k = column[g].unwrap();
            let w_col = if idx.home[g] == c { h_cols[k] } else { a_cols[k] };
            open.add_term(w_col, 2);
            open.add_term(t_cols[k], 1);
        }
        (b_pts, den, open)
    };

    let common_rec = |c: usize, common_mask: u64| -> (i64, i64, MipExpr) {
        let mut b_pts = 0i64;
        let mut den = 0i64;
        let mut open = MipExpr::constant(0);
        for &g in &idx.team_games[c] {
            let o = idx.opponent(g, c);
            if (common_mask & (1u64 << o)) == 0 {
                continue;
            }
            den += 2;
            if s.result[g] == Outcome::Unplayed {
                let k = column[g].unwrap();
                let w_col = if idx.home[g] == c { h_cols[k] } else { a_cols[k] };
                open.add_term(w_col, 2);
                open.add_term(t_cols[k], 1);
            } else {
                let r = game_result_for(idx, &s, g, c);
                if r > 0 {
                    b_pts += 2;
                } else if r == 0 {
                    b_pts += 1;
                }
            }
        }
        (b_pts, den, open)
    };

    let beat_only = |a: usize, b: usize| -> bool {
        s.h2h_w[a * MAX_TEAMS + b] > 0
            && s.h2h_w[b * MAX_TEAMS + a] == 0
            && s.h2h_t[a * MAX_TEAMS + b] == 0
    };
    let open_between = |a: usize, b: usize| -> bool {
        idx.team_games[a]
            .iter()
            .any(|&g| s.result[g] == Outcome::Unplayed && idx.opponent(g, a) == b)
    };

    // SOV against `team` (`D84`)
    let mut t_sov_base = 0i64;
    let mut t_sov_den_raw = 0i64;
    let mut t_sov_hi = 0i64;
    let mut t_sov_open = MipExpr::constant(0);
    if with_sov {
        for &g in &idx.team_games[team] {
            if s.result[g] == Outcome::Unplayed || game_result_for(idx, &s, g, team) != 1 {
                continue;
            }
            let o = idx.opponent(g, team);
            t_sov_base += s.pct_num(o);
            t_sov_den_raw += 2 * i64::from(idx.scheduled_games_count[o]);
            t_sov_hi += s.pct_num(o) + 2 * left_of(o);
            t_sov_open.add_scaled(&points[o], 1);
        }
    }
    let t_sov_den = if t_sov_den_raw == 0 { 1 } else { t_sov_den_raw };
    let mut t_sos_base = 0i64;
    let mut t_sos_den_raw = 0i64;
    let mut t_sos_open = MipExpr::constant(0);
    if with_sov {
        for &g in &idx.team_games[team] {
            let o = idx.opponent(g, team);
            t_sos_base += s.pct_num(o);
            t_sos_den_raw += 2 * i64::from(idx.scheduled_games_count[o]);
            t_sos_open.add_scaled(&points[o], 1);
        }
    }
    let mut times_points_cache: HashMap<(i32, usize), i32> = HashMap::new();
    let mut times_team_cache: HashMap<i32, i32> = HashMap::new();

    let mut build_sov_for = |model: &mut HighsModel, i: usize, level_points: i64| -> (MipExpr, i64, i64) {
        let mut i_base = 0i64;
        let mut i_den = 0i64;
        let mut i_max = 0i64;
        let mut i_open = MipExpr::constant(0);
        let mut open_gs = Vec::new();
        for &g in &idx.team_games[i] {
            if s.result[g] == Outcome::Unplayed {
                open_gs.push(g);
                continue;
            }
            if game_result_for(idx, &s, g, i) != 1 {
                continue;
            }
            let o = idx.opponent(g, i);
            i_base += s.pct_num(o);
            i_den += 2 * i64::from(idx.scheduled_games_count[o]);
            i_max += s.pct_num(o) + 2 * left_of(o);
            i_open.add_scaled(&points[o], 1);
        }
        let need = level_points - s.pct_num(i);
        let mut factor = t_sov_den;
        if i_den > 0 {
            factor = gcd_i64(factor, i_den);
        }
        for &g in &open_gs {
            let full_o = 2 * i64::from(idx.scheduled_games_count[idx.opponent(g, i)]);
            factor = gcd_i64(factor, full_o);
        }
        factor = factor.max(1);
        let dt = t_sov_den / factor;
        let di = i_den / factor;
        let mut lin = MipExpr::constant(0);
        let mut constant = dt * i_base - di * t_sov_base;
        lin.add_scaled(&i_open, dt);
        lin.add_scaled(&t_sov_open, -di);
        let mut max_pos = dt * i_max;
        let mut max_neg = di * t_sov_hi;

        if !open_gs.is_empty() && need >= 2 {
            if need == 2 * (open_gs.len() as i64) {
                for &g in &open_gs {
                    let o = idx.opponent(g, i);
                    let so = (2 * i64::from(idx.scheduled_games_count[o])) / factor;
                    constant += dt * s.pct_num(o) - so * t_sov_base;
                    lin.add_scaled(&points[o], dt);
                    lin.add_scaled(&t_sov_open, -so);
                    max_pos += dt * (s.pct_num(o) + 2 * left_of(o));
                    max_neg += so * t_sov_hi;
                }
            } else {
                let s0 = 2 * i64::from(idx.scheduled_games_count[idx.opponent(open_gs[0], i)]);
                let fixed_den = need == 2 * (open_gs.len() as i64) - 1
                    && open_gs.iter().all(|&g| {
                        2 * i64::from(idx.scheduled_games_count[idx.opponent(g, i)]) == s0
                    });
                if fixed_den {
                    let extra = (((open_gs.len() as i64) - 1) * s0) / factor;
                    constant -= extra * t_sov_base;
                    lin.add_scaled(&t_sov_open, -extra);
                    max_neg += extra * t_sov_hi;
                }
                let span_t = t_sov_hi - t_sov_base;
                for &g in &open_gs {
                    let o = idx.opponent(g, i);
                    let k = column[g].unwrap();
                    let w_col = if idx.home[g] == i { h_cols[k] } else { a_cols[k] };
                    let lo = s.pct_num(o);
                    let span_o = 2 * left_of(o);
                    let hi = lo + span_o;
                    lin.add_term(w_col, dt * lo);
                    if span_o > 0 {
                        let zv = *times_points_cache.entry((w_col, o)).or_insert_with(|| {
                            let c_var = if mccormick_int {
                                model.add_int_var(0, span_o)
                            } else {
                                model.add_continuous_var(0, span_o)
                            };
                            let mut r1 = MipExpr::var(c_var, 1);
                            r1.add_term(w_col, -span_o);
                            model.add_le(&r1, 0);
                            let mut r2 = MipExpr::var(c_var, 1);
                            r2.add_scaled(&points[o], -1);
                            model.add_le(&r2, 0);
                            let mut r3 = MipExpr::var(c_var, 1);
                            r3.add_scaled(&points[o], -1);
                            r3.add_term(w_col, -span_o);
                            model.add_ge(&r3, -span_o);
                            c_var
                        });
                        lin.add_term(zv, dt);
                    }
                    max_pos += dt * hi;
                    if !fixed_den {
                        let so = (2 * i64::from(idx.scheduled_games_count[o])) / factor;
                        lin.add_term(w_col, -so * t_sov_base);
                        if span_t > 0 {
                            let qv = *times_team_cache.entry(w_col).or_insert_with(|| {
                                let c_var = if mccormick_int {
                                    model.add_int_var(0, span_t)
                                } else {
                                    model.add_continuous_var(0, span_t)
                                };
                                let mut r1 = MipExpr::var(c_var, 1);
                                r1.add_term(w_col, -span_t);
                                model.add_le(&r1, 0);
                                let mut r2 = MipExpr::var(c_var, 1);
                                r2.add_scaled(&t_sov_open, -1);
                                model.add_le(&r2, 0);
                                let mut r3 = MipExpr::var(c_var, 1);
                                r3.add_scaled(&t_sov_open, -1);
                                r3.add_term(w_col, -span_t);
                                model.add_ge(&r3, -span_t);
                                c_var
                            });
                            lin.add_term(qv, -so);
                        }
                        max_neg += so * t_sov_hi;
                    }
                }
            }
        }
        (lin, constant, max_pos.max(max_neg) + 10)
    };

    let conf_at_least = |model: &mut HighsModel, i: usize, flag_col: i32| {
        let c_den = 2 * conf_all(i);
        let c_base = 2 * i64::from(s.cw[i]) + i64::from(s.ct[i]);
        let big = c_den * t_conf_den + 10;
        let mut e = MipExpr::constant(0);
        e.add_scaled(&conf_points[i], t_conf_den);
        e.add_term(flag_col, -big);
        model.add_ge(&e, t_conf_num * c_den - big - c_base * t_conf_den);
    };

    let conf_at_most = |model: &mut HighsModel,
                        i: usize,
                        active: &MipExpr,
                        active_cnt: i64,
                        relax: &MipExpr,
                        strict: bool| {
        let c_den = 2 * conf_all(i);
        let c_base = 2 * i64::from(s.cw[i]) + i64::from(s.ct[i]);
        let big = c_den * t_conf_den + 10;
        let mut e = MipExpr::constant(0);
        e.add_scaled(&conf_points[i], t_conf_den);
        e.add_scaled(active, big);
        e.add_scaled(relax, -big);
        model.add_le(
            &e,
            t_conf_num * c_den - i64::from(strict) + big * active_cnt - c_base * t_conf_den,
        );
    };

    let add_div_order = |model: &mut HighsModel,
                         vars: &mut VarBank,
                         label: &str,
                         level: &[usize],
                         winners: &[usize],
                         winner_prefix: Option<&str>| {
        if level.len() > 5 {
            return;
        }
        for mask in 1usize..(1usize << level.len()) {
            let set: Vec<usize> = level
                .iter()
                .copied()
                .enumerate()
                .filter(|&(b, _)| (mask & (1 << b)) != 0)
                .map(|(_, x)| x)
                .collect();
            if set.len() < 2 || (level.contains(&team) && !set.contains(&team)) {
                continue;
            }
            let out: Vec<usize> = level
                .iter()
                .copied()
                .enumerate()
                .filter(|&(b, _)| (mask & (1 << b)) == 0)
                .map(|(_, x)| x)
                .collect();
            let records: HashMap<usize, (i64, i64, MipExpr)> =
                set.iter().map(|&x| (x, h2h(x, &set))).collect();
            if records.values().any(|r| r.1 <= 0) {
                continue;
            }
            for &w in winners {
                if !set.contains(&w) {
                    continue;
                }
                let rw = &records[&w];
                let mut active = MipExpr::constant(0);
                let mut count = 0i64;
                for &x in &set {
                    if x != team {
                        let f = vars.bin(model, &format!("eq_{x}"));
                        active.add_term(f, 1);
                        count += 1;
                    }
                }
                for &y in &out {
                    if y != team {
                        let f = vars.bin(model, &format!("eq_{y}"));
                        active.add_term(f, -1);
                    }
                }
                if let Some(wp) = winner_prefix {
                    let wf = vars.bin(model, &format!("{wp}{w}"));
                    active.add_term(wf, 1);
                    count += 1;
                }

                for &j in &set {
                    if j == w {
                        continue;
                    }
                    let rj = &records[&j];
                    let big = rw.1 * rj.1 + 10;
                    let mut h_diff = MipExpr::constant(0);
                    h_diff.add_scaled(&rw.2, rj.1);
                    h_diff.add_scaled(&rj.2, -rw.1);
                    let h_base_rhs = rj.0 * rw.1 - rw.0 * rj.1;
                    model.add_ge(&sum2(h_diff.clone(), &active, -big), h_base_rhs - big * count);

                    if set.len() == 2 && div_all(w) > 0 && div_all(j) > 0 {
                        let th = vars.bin(model, &format!("{label}th_{mask}_{w}_{j}"));
                        model.add_le(&sum2(h_diff.clone(), &term(th, -big), 1), h_base_rhs);
                        let mut th_lo = h_diff.clone();
                        th_lo.add_term(th, -1);
                        th_lo.add_scaled(&active, -big);
                        model.add_ge(&th_lo, h_base_rhs - big * count);

                        let d_den_w = 2 * div_all(w);
                        let d_den_j = 2 * div_all(j);
                        let dw_pts = 2 * i64::from(s.dw[w]) + i64::from(s.dt[w]);
                        let dj_pts = 2 * i64::from(s.dw[j]) + i64::from(s.dt[j]);
                        let big_d = d_den_w * d_den_j + 10;
                        let mut d_diff = MipExpr::constant(0);
                        d_diff.add_scaled(&div_points[w], d_den_j);
                        d_diff.add_scaled(&div_points[j], -d_den_w);
                        let d_base_rhs = dj_pts * d_den_w - dw_pts * d_den_j;
                        let mut dr = d_diff.clone();
                        dr.add_term(th, big_d);
                        dr.add_scaled(&active, -big_d);
                        model.add_ge(&dr, d_base_rhs - big_d * count);

                        let common_mask = idx.scheduled_opp_mask[w] & idx.scheduled_opp_mask[j];
                        let cw = common_rec(w, common_mask);
                        let cj = common_rec(j, common_mask);
                        if cw.1 > 0 && cj.1 > 0 {
                            let td = vars.bin(model, &format!("{label}td_{mask}_{w}_{j}"));
                            model.add_le(&sum2(d_diff.clone(), &term(td, -big_d), 1), d_base_rhs);
                            let mut td_lo = d_diff.clone();
                            td_lo.add_term(td, -1);
                            td_lo.add_term(th, big_d);
                            td_lo.add_scaled(&active, -big_d);
                            model.add_ge(&td_lo, d_base_rhs - big_d * count);

                            let big_c = cw.1 * cj.1 + 10;
                            let mut c_diff = MipExpr::constant(0);
                            c_diff.add_scaled(&cw.2, cj.1);
                            c_diff.add_scaled(&cj.2, -cw.1);
                            let c_base_rhs = cj.0 * cw.1 - cw.0 * cj.1;
                            let mut cr_row = c_diff.clone();
                            cr_row.add_term(th, big_c);
                            cr_row.add_term(td, big_c);
                            cr_row.add_scaled(&active, -big_c);
                            model.add_ge(&cr_row, c_base_rhs - big_c * count);

                            if conf_all(w) > 0 && conf_all(j) > 0 {
                                let tc = vars.bin(model, &format!("{label}tc_{mask}_{w}_{j}"));
                                model.add_le(
                                    &sum2(c_diff.clone(), &term(tc, -big_c), 1),
                                    c_base_rhs,
                                );
                                let mut tc_lo = c_diff.clone();
                                tc_lo.add_term(tc, -1);
                                tc_lo.add_term(th, big_c);
                                tc_lo.add_term(td, big_c);
                                tc_lo.add_scaled(&active, -big_c);
                                model.add_ge(&tc_lo, c_base_rhs - big_c * count);

                                let k_den_w = 2 * conf_all(w);
                                let k_den_j = 2 * conf_all(j);
                                let kw = 2 * i64::from(s.cw[w]) + i64::from(s.ct[w]);
                                let kj = 2 * i64::from(s.cw[j]) + i64::from(s.ct[j]);
                                let big_k = k_den_w * k_den_j + 10;
                                let mut k_diff = MipExpr::constant(0);
                                k_diff.add_scaled(&conf_points[w], k_den_j);
                                k_diff.add_scaled(&conf_points[j], -k_den_w);
                                k_diff.add_term(th, big_k);
                                k_diff.add_term(td, big_k);
                                k_diff.add_term(tc, big_k);
                                k_diff.add_scaled(&active, -big_k);
                                model.add_ge(&k_diff, kj * k_den_w - kw * k_den_j - big_k * count);
                            }
                        }
                    }

                    if set.len() >= 3 && set.iter().all(|&x| div_all(x) > 0) {
                        let ad_name = format!("{label}ad_{mask}_{w}");
                        let any_drop = if vars.has(&ad_name) {
                            vars.bin(model, &ad_name)
                        } else {
                            let ad = vars.bin(model, &ad_name);
                            let mut sum_max = 0i64;
                            let mut sum_rhs = 0i64;
                            let mut sum_open = MipExpr::constant(0);
                            for &q in &set {
                                if q == w {
                                    continue;
                                }
                                let rq = &records[&q];
                                sum_max += rw.1 * rq.1;
                                sum_open.add_scaled(&rw.2, rq.1);
                                sum_open.add_scaled(&rq.2, -rw.1);
                                sum_rhs += rq.0 * rw.1 - rw.0 * rq.1;
                            }
                            let big_s = sum_max + 10;
                            model.add_le(&sum2(sum_open.clone(), &term(ad, -big_s), 1), sum_rhs);
                            let mut lo_r = sum_open;
                            lo_r.add_term(ad, -1);
                            lo_r.add_scaled(&active, -big_s);
                            model.add_ge(&lo_r, sum_rhs - big_s * count);
                            ad
                        };
                        let d_den_w = 2 * div_all(w);
                        let d_den_j = 2 * div_all(j);
                        let dw_pts = 2 * i64::from(s.dw[w]) + i64::from(s.dt[w]);
                        let dj_pts = 2 * i64::from(s.dw[j]) + i64::from(s.dt[j]);
                        let big_d = d_den_w * d_den_j + 10;
                        let mut dm = MipExpr::constant(0);
                        dm.add_scaled(&div_points[w], d_den_j);
                        dm.add_scaled(&div_points[j], -d_den_w);
                        dm.add_term(any_drop, big_d);
                        dm.add_scaled(&active, -big_d);
                        model.add_ge(&dm, dj_pts * d_den_w - dw_pts * d_den_j - big_d * count);
                    }

                    if set.len() == 3 || (full && set.len() == 4) {
                        let dropped: Vec<usize> = set
                            .iter()
                            .copied()
                            .filter(|&x| x != w && x != j)
                            .collect();
                        let r2w = h2h(w, &[w, j]);
                        let r2j = h2h(j, &[w, j]);
                        let mut drop_flags = Vec::with_capacity(dropped.len());
                        for &kc in &dropped {
                            let rk = &records[&kc];
                            let ks_name = format!("{label}ks_{mask}_{w}_{kc}");
                            let ks = if vars.has(&ks_name) {
                                vars.bin(model, &ks_name)
                            } else {
                                let col = vars.bin(model, &ks_name);
                                let big_k = rw.1 * rk.1 + 10;
                                let mut k_diff = MipExpr::constant(0);
                                k_diff.add_scaled(&rw.2, rk.1);
                                k_diff.add_scaled(&rk.2, -rw.1);
                                let k_rhs = rk.0 * rw.1 - rw.0 * rk.1;
                                model.add_ge(&sum2(k_diff.clone(), &term(col, big_k), 1), 1 + k_rhs);
                                let mut lo_r = k_diff;
                                lo_r.add_term(col, big_k);
                                lo_r.add_scaled(&active, big_k);
                                model.add_le(&lo_r, k_rhs + big_k + big_k * count);
                                col
                            };
                            drop_flags.push(ks);
                        }
                        if r2w.1 > 0 && r2j.1 > 0 {
                            let w_beats_j = vars.bin(model, &format!("{label}bj_{mask}_{w}_{j}"));
                            let big_j = rw.1 * rj.1 + 10;
                            let mut j_diff = MipExpr::constant(0);
                            j_diff.add_scaled(&rw.2, rj.1);
                            j_diff.add_scaled(&rj.2, -rw.1);
                            let j_rhs = rj.0 * rw.1 - rw.0 * rj.1;
                            model.add_le(&sum2(j_diff.clone(), &term(w_beats_j, -big_j), 1), j_rhs);
                            let mut j_lo = j_diff;
                            j_lo.add_term(w_beats_j, -1);
                            j_lo.add_scaled(&active, -big_j);
                            model.add_ge(&j_lo, j_rhs - big_j * count);

                            let big2 = r2w.1 * r2j.1 + 10;
                            let mut r2_diff = MipExpr::constant(0);
                            r2_diff.add_scaled(&r2w.2, r2j.1);
                            r2_diff.add_scaled(&r2j.2, -r2w.1);
                            let r2_rhs = r2j.0 * r2w.1 - r2w.0 * r2j.1;
                            let mut rel_sum = MipExpr::var(w_beats_j, 1);
                            for &df in &drop_flags {
                                rel_sum.add_term(df, 1);
                            }
                            let mut r2h = r2_diff.clone();
                            r2h.add_scaled(&rel_sum, big2);
                            r2h.add_scaled(&active, -big2);
                            model.add_ge(&r2h, r2_rhs - big2 * count);

                            if div_all(w) > 0 && div_all(j) > 0 {
                                let bj2 = vars.bin(model, &format!("{label}bj2_{mask}_{w}_{j}"));
                                model.add_le(&sum2(r2_diff.clone(), &term(bj2, -big2), 1), r2_rhs);
                                let mut bj2_lo = r2_diff;
                                bj2_lo.add_term(bj2, -1);
                                bj2_lo.add_scaled(&rel_sum, big2);
                                bj2_lo.add_scaled(&active, -big2);
                                model.add_ge(&bj2_lo, r2_rhs - big2 * count);

                                let d_den_w = 2 * div_all(w);
                                let d_den_j = 2 * div_all(j);
                                let dw_pts = 2 * i64::from(s.dw[w]) + i64::from(s.dt[w]);
                                let dj_pts = 2 * i64::from(s.dw[j]) + i64::from(s.dt[j]);
                                let big_d = d_den_w * d_den_j + 10;
                                let mut d_diff2 = MipExpr::constant(0);
                                d_diff2.add_scaled(&div_points[w], d_den_j);
                                d_diff2.add_scaled(&div_points[j], -d_den_w);
                                let d_rhs2 = dj_pts * d_den_w - dw_pts * d_den_j;
                                let mut rel_d = rel_sum.clone();
                                rel_d.add_term(bj2, 1);
                                let mut r2d = d_diff2.clone();
                                r2d.add_scaled(&rel_d, big_d);
                                r2d.add_scaled(&active, -big_d);
                                model.add_ge(&r2d, d_rhs2 - big_d * count);

                                if full {
                                    let cm_mask =
                                        idx.scheduled_opp_mask[w] & idx.scheduled_opp_mask[j];
                                    let cw = common_rec(w, cm_mask);
                                    let cj = common_rec(j, cm_mask);
                                    if cw.1 > 0 && cj.1 > 0 {
                                        let bj2d = vars
                                            .bin(model, &format!("{label}bj2d_{mask}_{w}_{j}"));
                                        model.add_le(
                                            &sum2(d_diff2.clone(), &term(bj2d, -big_d), 1),
                                            d_rhs2,
                                        );
                                        let mut bj2d_lo = d_diff2;
                                        bj2d_lo.add_term(bj2d, -1);
                                        bj2d_lo.add_scaled(&rel_d, big_d);
                                        bj2d_lo.add_scaled(&active, -big_d);
                                        model.add_ge(&bj2d_lo, d_rhs2 - big_d * count);

                                        let big_c = cw.1 * cj.1 + 10;
                                        let mut c_diff2 = MipExpr::constant(0);
                                        c_diff2.add_scaled(&cw.2, cj.1);
                                        c_diff2.add_scaled(&cj.2, -cw.1);
                                        let c_rhs2 = cj.0 * cw.1 - cw.0 * cj.1;
                                        let mut rel_c = rel_d.clone();
                                        rel_c.add_term(bj2d, 1);
                                        let mut r2c = c_diff2.clone();
                                        r2c.add_scaled(&rel_c, big_c);
                                        r2c.add_scaled(&active, -big_c);
                                        model.add_ge(&r2c, c_rhs2 - big_c * count);

                                        if conf_all(w) > 0 && conf_all(j) > 0 {
                                            let bj2c = vars.bin(
                                                model,
                                                &format!("{label}bj2c_{mask}_{w}_{j}"),
                                            );
                                            model.add_le(
                                                &sum2(c_diff2.clone(), &term(bj2c, -big_c), 1),
                                                c_rhs2,
                                            );
                                            let mut bj2c_lo = c_diff2;
                                            bj2c_lo.add_term(bj2c, -1);
                                            bj2c_lo.add_scaled(&rel_c, big_c);
                                            bj2c_lo.add_scaled(&active, -big_c);
                                            model.add_ge(&bj2c_lo, c_rhs2 - big_c * count);

                                            let k_den_w = 2 * conf_all(w);
                                            let k_den_j = 2 * conf_all(j);
                                            let kw =
                                                2 * i64::from(s.cw[w]) + i64::from(s.ct[w]);
                                            let kj =
                                                2 * i64::from(s.cw[j]) + i64::from(s.ct[j]);
                                            let big_cf = k_den_w * k_den_j + 10;
                                            let mut cf_diff = MipExpr::constant(0);
                                            cf_diff.add_scaled(&conf_points[w], k_den_j);
                                            cf_diff.add_scaled(&conf_points[j], -k_den_w);
                                            let mut rel_cf = rel_c;
                                            rel_cf.add_term(bj2c, 1);
                                            cf_diff.add_scaled(&rel_cf, big_cf);
                                            cf_diff.add_scaled(&active, -big_cf);
                                            model.add_ge(
                                                &cf_diff,
                                                kj * k_den_w - kw * k_den_j - big_cf * count,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    };

    let mut add_sov_row = |model: &mut HighsModel,
                           vars: &mut VarBank,
                           prefix: &str,
                           i: usize,
                           active: &MipExpr,
                           active_cnt: i64,
                           pool: &[usize],
                           d: usize,
                           third_club: Option<(usize, &MipExpr)>| {
        if !with_sov {
            return;
        }
        let lvl_pts = (t_pts * i64::from(idx.scheduled_games_count[i])).div_euclid(t_g);
        let (sov_lin, sov_const, sov_big) = build_sov_for(model, i, lvl_pts);
        if let Some((z, z_wins_i)) = third_club {
            let dz = idx.div_of[z];
            let mut relax3 = z_wins_i.clone();
            for &u in pool {
                if idx.div_of[u] != d && idx.div_of[u] != dz {
                    relax3.add_term(vars.bin(model, &format!("ceq_{u}")), 1);
                }
            }
            let cm3 = idx.scheduled_opp_mask[team]
                & idx.scheduled_opp_mask[i]
                & idx.scheduled_opp_mask[z];
            let ct3 = common_rec(team, cm3);
            let ci3 = common_rec(i, cm3);
            let cz3 = common_rec(z, cm3);
            if ct3.1 >= 8 && ci3.1 >= 8 && cz3.1 >= 8 {
                let c3ti = vars.bin(model, &format!("{prefix}3cti_{i}_{z}"));
                let big_ti = ci3.1 * ct3.1 + 10;
                let mut d_ti = MipExpr::constant(0);
                d_ti.add_scaled(&ct3.2, ci3.1);
                d_ti.add_scaled(&ci3.2, -ct3.1);
                d_ti.add_term(c3ti, -big_ti);
                model.add_ge(&d_ti, ci3.0 * ct3.1 - ct3.0 * ci3.1 + 1 - big_ti);
                relax3.add_term(c3ti, 1);

                let c3tz = vars.bin(model, &format!("{prefix}3ctz_{i}_{z}"));
                let big_tz = cz3.1 * ct3.1 + 10;
                let mut d_tz = MipExpr::constant(0);
                d_tz.add_scaled(&ct3.2, cz3.1);
                d_tz.add_scaled(&cz3.2, -ct3.1);
                d_tz.add_term(c3tz, -big_tz);
                model.add_ge(&d_tz, cz3.0 * ct3.1 - ct3.0 * cz3.1 + 1 - big_tz);
                relax3.add_term(c3tz, 1);
            }
            let (_, max_sov_i) = sov_lin.bounds(&model.col_int_bounds);
            let mut r3 = sov_lin.clone();
            r3.add_scaled(active, sov_big);
            r3.add_scaled(&relax3, -sov_big);
            model.add_le(&r3, -sov_const + sov_big * active_cnt);

            let lvl_pts_z = (t_pts * i64::from(idx.scheduled_games_count[z])).div_euclid(t_g);
            let (z_sov_lin, z_sov_const, _) = build_sov_for(model, z, lvl_pts_z);
            let (_, max_sov_z) = z_sov_lin.bounds(&model.col_int_bounds);
            if t_sos_den_raw > 0 && max_sov_i + sov_const >= 0 && max_sov_z + z_sov_const >= 0 {
                let mut i_sos_base = 0i64;
                let mut i_sos_den = 0i64;
                let mut i_sos_open = MipExpr::constant(0);
                for &g in &idx.team_games[i] {
                    let o = idx.opponent(g, i);
                    i_sos_base += s.pct_num(o);
                    i_sos_den += 2 * i64::from(idx.scheduled_games_count[o]);
                    i_sos_open.add_scaled(&points[o], 1);
                }
                if i_sos_den > 0 {
                    let f_sos = gcd_i64(t_sos_den_raw, i_sos_den).max(1);
                    let dt_s = t_sos_den_raw / f_sos;
                    let di_s = i_sos_den / f_sos;
                    let sos_const = dt_s * i_sos_base - di_s * t_sos_base;
                    let mut sos_lin = MipExpr::constant(0);
                    sos_lin.add_scaled(&i_sos_open, dt_s);
                    sos_lin.add_scaled(&t_sos_open, -di_s);
                    let (_, max_sos) = sos_lin.bounds(&model.col_int_bounds);
                    if max_sos + sos_const > 0 {
                        let sov_gt_i = vars.bin(model, &format!("{prefix}3sgi_{i}_{z}"));
                        let m_gti = max_sov_i + sov_const + 1;
                        let mut r_gti = sov_lin;
                        r_gti.add_term(sov_gt_i, m_gti);
                        model.add_le(&r_gti, -sov_const - 1 + m_gti);

                        let sov_gt_z = vars.bin(model, &format!("{prefix}3sgz_{i}_{z}"));
                        let m_gtz = max_sov_z + z_sov_const + 1;
                        let mut r_gtz = z_sov_lin;
                        r_gtz.add_term(sov_gt_z, m_gtz);
                        model.add_le(&r_gtz, -z_sov_const - 1 + m_gtz);

                        let m_sos = max_sos + sos_const;
                        let mut r_sos3 = sos_lin;
                        r_sos3.add_scaled(active, m_sos);
                        r_sos3.add_scaled(&relax3, -m_sos);
                        r_sos3.add_term(sov_gt_i, -m_sos);
                        r_sos3.add_term(sov_gt_z, -m_sos);
                        model.add_le(&r_sos3, -sos_const + m_sos * active_cnt);
                    }
                }
            }
            return;
        }
        let mut relax = MipExpr::constant(0);
        let cm2 = idx.scheduled_opp_mask[team] & idx.scheduled_opp_mask[i];
        let ct2 = common_rec(team, cm2);
        let ci2 = common_rec(i, cm2);
        if ct2.1 >= 8 && ci2.1 >= 8 {
            if !beat_only(i, team) {
                let comgt2 = vars.bin(model, &format!("{prefix}cgt2_{i}"));
                let big_c2 = ci2.1 * ct2.1 + 10;
                let mut diff2 = MipExpr::constant(0);
                diff2.add_scaled(&ct2.2, ci2.1);
                diff2.add_scaled(&ci2.2, -ct2.1);
                diff2.add_term(comgt2, -big_c2);
                model.add_ge(&diff2, ci2.0 * ct2.1 - ct2.0 * ci2.1 + 1 - big_c2);
                relax.add_term(comgt2, 1);
            }
            let mut common3_clubs = Vec::new();
            for &z in pool {
                if idx.div_of[z] == d {
                    continue;
                }
                let cm3 = cm2 & idx.scheduled_opp_mask[z];
                let ct3 = common_rec(team, cm3);
                let ci3 = common_rec(i, cm3);
                let cz3 = common_rec(z, cm3);
                if ct3.1 < 8 || ci3.1 < 8 || cz3.1 < 8 {
                    continue;
                }
                common3_clubs.push(z);
                let comgt3 = vars.bin(model, &format!("{prefix}cgt3_{i}_{z}"));
                let ceq_z = vars.bin(model, &format!("ceq_{z}"));
                let big_c3 = ci3.1 * ct3.1 + 10;
                model.add_le(&sum2(term(comgt3, 1), &term(ceq_z, -1), 1), 0);
                let mut diff3 = MipExpr::constant(0);
                diff3.add_scaled(&ct3.2, ci3.1);
                diff3.add_scaled(&ci3.2, -ct3.1);
                diff3.add_term(comgt3, -big_c3);
                model.add_ge(&diff3, ci3.0 * ct3.1 - ct3.0 * ci3.1 + 1 - big_c3);
                relax.add_term(comgt3, 1);
            }
            for a_i in 0..common3_clubs.len() {
                let z1 = common3_clubs[a_i];
                for &z2 in &common3_clubs[(a_i + 1)..] {
                    if idx.div_of[z1] == idx.div_of[z2] {
                        continue;
                    }
                    let cm4 = cm2 & idx.scheduled_opp_mask[z1] & idx.scheduled_opp_mask[z2];
                    if [team, i, z1, z2]
                        .iter()
                        .all(|&c| common_rec(c, cm4).1 >= 8)
                    {
                        let both4 = vars.bin(model, &format!("{prefix}c4_{i}_{z1}_{z2}"));
                        let ceq_z1 = vars.bin(model, &format!("ceq_{z1}"));
                        let ceq_z2 = vars.bin(model, &format!("ceq_{z2}"));
                        model.add_le(&sum2(term(both4, 1), &term(ceq_z1, -1), 1), 0);
                        model.add_le(&sum2(term(both4, 1), &term(ceq_z2, -1), 1), 0);
                        relax.add_term(both4, 1);
                    }
                }
            }
        }
        let (_, max_sov) = sov_lin.bounds(&model.col_int_bounds);
        let mut r = sov_lin.clone();
        r.add_scaled(active, sov_big);
        r.add_scaled(&relax, -sov_big);
        model.add_le(&r, -sov_const + sov_big * active_cnt);

        // Step 5 (`StrengthOfSchedule`): whenever `active` holds, `relax == 0` (did not beat `i` at
        // H2H / Conf / CommonGames), and `sov_gt == 0` (did not strictly beat `i` on `SOV`), `{team, i}`
        // reaches `StrengthOfSchedule` where `SOS(i) <= SOS(team)` is 100% pure linear!
        if t_sos_den_raw > 0 && max_sov + sov_const >= 0 {
            let mut i_sos_base = 0i64;
            let mut i_sos_den = 0i64;
            let mut i_sos_open = MipExpr::constant(0);
            for &g in &idx.team_games[i] {
                let o = idx.opponent(g, i);
                i_sos_base += s.pct_num(o);
                i_sos_den += 2 * i64::from(idx.scheduled_games_count[o]);
                i_sos_open.add_scaled(&points[o], 1);
            }
            if i_sos_den > 0 {
                let f_sos = gcd_i64(t_sos_den_raw, i_sos_den).max(1);
                let dt_s = t_sos_den_raw / f_sos;
                let di_s = i_sos_den / f_sos;
                let sos_const = dt_s * i_sos_base - di_s * t_sos_base;
                let mut sos_lin = MipExpr::constant(0);
                sos_lin.add_scaled(&i_sos_open, dt_s);
                sos_lin.add_scaled(&t_sos_open, -di_s);
                let (_, max_sos) = sos_lin.bounds(&model.col_int_bounds);
                if max_sos + sos_const > 0 {
                    let sov_gt = vars.bin(model, &format!("{prefix}sovgt_{i}"));
                    let m_gt = max_sov + sov_const + 1;
                    let mut r_gt = sov_lin;
                    r_gt.add_term(sov_gt, m_gt);
                    model.add_le(&r_gt, -sov_const - 1 + m_gt);

                    let m_sos = max_sos + sos_const;
                    let mut r_sos = sos_lin;
                    r_sos.add_scaled(active, m_sos);
                    r_sos.add_scaled(&relax, -m_sos);
                    r_sos.add_term(sov_gt, -m_sos);
                    model.add_le(&r_sos, -sos_const + m_sos * active_cnt);
                }
            }
        }
    };

    let divisions = &idx.divs_of_conf[conf];
    let mut level_capable: Vec<usize> = Vec::new();

    if target == ClinchTarget::TopSeed {
        for &i in &rivals {
            let g_i = i64::from(idx.scheduled_games_count[i]);
            let most = (t_pts * g_i).div_euclid(t_g);
            if s.pct_num(i) > most {
                return Some(BuiltModel::Impossible);
            }
            model.add_le(&points[i], most - s.pct_num(i));
            if (t_pts * g_i) % t_g == 0 && s.pct_num(i) + 2 * left_of(i) >= most {
                level_capable.push(i);
                let eq_i = vars.bin(&mut model, &format!("eq_{i}"));
                let big = 2 * g_i + 2;
                model.add_le(&sum2(points[i].clone(), &term(eq_i, -1), 1), most - 1 - s.pct_num(i));
                model.add_ge(
                    &sum2(points[i].clone(), &term(eq_i, -big), 1),
                    most - big - s.pct_num(i),
                );
            }
        }
        let with_conf = t_conf_den > 0 && level_capable.iter().all(|&i| conf_all(i) > 0);
        let mut seeded: Vec<usize> = Vec::new();
        for &d in divisions {
            let mut level: Vec<usize> = level_capable
                .iter()
                .copied()
                .filter(|&i| idx.div_of[i] == d)
                .collect();
            if d == own_div {
                level.insert(0, team);
            }
            if level.is_empty() {
                continue;
            }
            if d != own_div {
                let mut winners_sum = MipExpr::constant(0);
                for &i in &level {
                    let dw_i = vars.bin(&mut model, &format!("dw_{i}"));
                    let eq_i = vars.bin(&mut model, &format!("eq_{i}"));
                    winners_sum.add_term(dw_i, 1);
                    model.add_le(&sum2(term(dw_i, 1), &term(eq_i, -1), 1), 0);
                    if !with_conf {
                        continue;
                    }
                    let ceq_i = vars.bin(&mut model, &format!("ceq_{i}"));
                    conf_at_least(&mut model, i, ceq_i);
                    model.add_le(&sum2(term(ceq_i, 1), &term(dw_i, -1), 1), 0);
                    seeded.push(i);
                    if s.h2h_w[team * MAX_TEAMS + i] == 0 {
                        conf_at_most(
                            &mut model,
                            i,
                            &term(dw_i, 1),
                            1,
                            &MipExpr::constant(0),
                            false,
                        );
                    }
                }
                model.add_le(&winners_sum, 1);
                for &j in &level {
                    let eq_j = vars.bin(&mut model, &format!("eq_{j}"));
                    model.add_ge(&sum2(winners_sum.clone(), &term(eq_j, -1), 1), 0);
                }
            }
            if d == own_div {
                add_div_order(&mut model, &mut vars, &format!("d{d}"), &level, &[team], None);
            } else {
                add_div_order(
                    &mut model,
                    &mut vars,
                    &format!("d{d}"),
                    &level,
                    &level,
                    Some("dw_"),
                );
            }
        }
        if with_conf {
            let mut ceq_hi_emitted = HashSet::new();
            let mut ensure_ceq_hi = |model: &mut HighsModel, vars: &mut VarBank, i: usize| {
                if ceq_hi_emitted.insert(i) {
                    let c_den = 2 * conf_all(i);
                    let c_base = 2 * i64::from(s.cw[i]) + i64::from(s.ct[i]);
                    let big_c = c_den * t_conf_den + 10;
                    let ceq_i = vars.bin(model, &format!("ceq_{i}"));
                    let dw_i = vars.bin(model, &format!("dw_{i}"));
                    let mut e = MipExpr::constant(0);
                    e.add_scaled(&conf_points[i], t_conf_den);
                    e.add_term(ceq_i, -big_c);
                    e.add_term(dw_i, big_c);
                    model.add_le(&e, t_conf_num * c_den - 1 + big_c - c_base * t_conf_den);
                }
            };
            for &i in &seeded {
                let d = idx.div_of[i];
                let dw_i = vars.bin(&mut model, &format!("dw_{i}"));
                if beat_only(i, team) {
                    let mut not_beating = MipExpr::constant(0);
                    let mut not_swept = MipExpr::constant(0);
                    for &z in &seeded {
                        if idx.div_of[z] == d {
                            continue;
                        }
                        let ceq_z = vars.bin(&mut model, &format!("ceq_{z}"));
                        if !beat_only(z, team) {
                            not_beating.add_term(ceq_z, 1);
                        }
                        if !(beat_only(i, z) && !open_between(i, z)) {
                            not_swept.add_term(ceq_z, 1);
                        }
                    }
                    conf_at_most(&mut model, i, &term(dw_i, 1), 1, &not_beating, true);
                    conf_at_most(&mut model, i, &term(dw_i, 1), 1, &not_swept, true);
                } else if s.h2h_w[team * MAX_TEAMS + i] == 0 {
                    let cm = idx.scheduled_opp_mask[team] & idx.scheduled_opp_mask[i];
                    let ct = common_rec(team, cm);
                    let ci = common_rec(i, cm);
                    if ct.1 >= 8 && ci.1 >= 8 {
                        ensure_ceq_hi(&mut model, &mut vars, i);
                        let ceq_i = vars.bin(&mut model, &format!("ceq_{i}"));
                        let big_com = ci.1 * ct.1 + 10;
                        let mut e = MipExpr::constant(0);
                        e.add_scaled(&ci.2, ct.1);
                        e.add_scaled(&ct.2, -ci.1);
                        e.add_term(ceq_i, big_com);
                        for &z in &seeded {
                            if idx.div_of[z] != d {
                                let ceq_z = vars.bin(&mut model, &format!("ceq_{z}"));
                                e.add_term(ceq_z, -big_com);
                            }
                        }
                        model.add_le(&e, ct.0 * ci.1 - ci.0 * ct.1 + big_com);
                    }
                } else if s.h2h_w[team * MAX_TEAMS + i] > 0 {
                    for &z in &seeded {
                        if idx.div_of[z] == d || beat_only(team, z) || s.h2h_w[z * MAX_TEAMS + i] > 0
                        {
                            continue;
                        }
                        let mut z_wins_i = MipExpr::constant(0);
                        for &g in &idx.team_games[z] {
                            if s.result[g] == Outcome::Unplayed && idx.opponent(g, z) == i {
                                let k = column[g].unwrap();
                                let wc = if idx.home[g] == z { h_cols[k] } else { a_cols[k] };
                                z_wins_i.add_term(wc, 1);
                            }
                        }
                        let dw_z = vars.bin(&mut model, &format!("dw_{z}"));
                        let mut act = MipExpr::var(dw_i, 1);
                        act.add_term(dw_z, 1);
                        conf_at_most(&mut model, i, &act, 2, &z_wins_i, false);
                        if with_sov {
                            ensure_ceq_hi(&mut model, &mut vars, i);
                            ensure_ceq_hi(&mut model, &mut vars, z);
                            for &u in &seeded {
                                if idx.div_of[u] != d && idx.div_of[u] != idx.div_of[z] {
                                    ensure_ceq_hi(&mut model, &mut vars, u);
                                }
                            }
                            let ceq_i = vars.bin(&mut model, &format!("ceq_{i}"));
                            let ceq_z = vars.bin(&mut model, &format!("ceq_{z}"));
                            let mut act_iz = MipExpr::var(ceq_i, 1);
                            act_iz.add_term(ceq_z, 1);
                            add_sov_row(
                                &mut model,
                                &mut vars,
                                "ts",
                                i,
                                &act_iz,
                                2,
                                &seeded,
                                d,
                                Some((z, &z_wins_i)),
                            );
                        }
                    }
                }
                if with_sov && s.h2h_w[team * MAX_TEAMS + i] == 0 {
                    for &u in &seeded {
                        ensure_ceq_hi(&mut model, &mut vars, u);
                    }
                    let ceq_i = vars.bin(&mut model, &format!("ceq_{i}"));
                    add_sov_row(
                        &mut model,
                        &mut vars,
                        "ts",
                        i,
                        &term(ceq_i, 1),
                        1,
                        &seeded,
                        d,
                        None,
                    );
                }
            }

            if full {
                for a_idx in 0..seeded.len() {
                    let i = seeded[a_idx];
                    let di = idx.div_of[i];
                    for &z in &seeded[(a_idx + 1)..] {
                        let dz = idx.div_of[z];
                        if dz == di
                            || (beat_only(team, i) && beat_only(team, z))
                            || (beat_only(team, i) && s.h2h_w[z * MAX_TEAMS + i] > 0)
                            || (beat_only(team, z) && s.h2h_w[i * MAX_TEAMS + z] > 0)
                        {
                            continue;
                        }
                        let cm3 = idx.scheduled_opp_mask[team]
                            & idx.scheduled_opp_mask[i]
                            & idx.scheduled_opp_mask[z];
                        let ct = common_rec(team, cm3);
                        let ci = common_rec(i, cm3);
                        let cz = common_rec(z, cm3);
                        if ct.1 < 8 || ci.1 < 8 || cz.1 < 8 {
                            continue;
                        }
                        ensure_ceq_hi(&mut model, &mut vars, i);
                        ensure_ceq_hi(&mut model, &mut vars, z);
                        let ceq_i = vars.bin(&mut model, &format!("ceq_{i}"));
                        let ceq_z = vars.bin(&mut model, &format!("ceq_{z}"));
                        let mut sweep_rel = MipExpr::constant(0);
                        if beat_only(team, i) {
                            for &g in &idx.team_games[z] {
                                if s.result[g] == Outcome::Unplayed && idx.opponent(g, z) == i {
                                    let k = column[g].unwrap();
                                    sweep_rel.add_term(
                                        if idx.home[g] == z { h_cols[k] } else { a_cols[k] },
                                        1,
                                    );
                                }
                            }
                        }
                        if beat_only(team, z) {
                            for &g in &idx.team_games[i] {
                                if s.result[g] == Outcome::Unplayed && idx.opponent(g, i) == z {
                                    let k = column[g].unwrap();
                                    sweep_rel.add_term(
                                        if idx.home[g] == i { h_cols[k] } else { a_cols[k] },
                                        1,
                                    );
                                }
                            }
                        }
                        for (c_part, big_p) in [(&ci, ci.1 * ct.1 + 10), (&cz, cz.1 * ct.1 + 10)] {
                            let mut e = MipExpr::constant(0);
                            e.add_scaled(&c_part.2, ct.1);
                            e.add_scaled(&ct.2, -c_part.1);
                            e.add_term(ceq_i, big_p);
                            e.add_term(ceq_z, big_p);
                            e.add_scaled(&sweep_rel, -big_p);
                            for &u in &seeded {
                                if idx.div_of[u] != di && idx.div_of[u] != dz {
                                    let ceq_u = vars.bin(&mut model, &format!("ceq_{u}"));
                                    e.add_term(ceq_u, -big_p);
                                }
                            }
                            model.add_le(&e, ct.0 * c_part.1 - c_part.0 * ct.1 + 2 * big_p);
                        }
                    }
                }
            }
        }
    } else {
        // Playoffs eliminationModel
        let mut can_count: Vec<usize> = Vec::new();
        for &i in &rivals {
            let g_i = i64::from(idx.scheduled_games_count[i]);
            let p = s.pct_num(i);
            let limit = t_pts * g_i;
            let most_level = limit.div_euclid(t_g);
            let ceil_m1 = (limit - 1).div_euclid(t_g);
            if p + 2 * left_of(i) <= ceil_m1 {
                continue;
            }
            can_count.push(i);
            let gt_i = vars.bin(&mut model, &format!("gt_{i}"));
            let cnt_i = vars.bin(&mut model, &format!("cnt_{i}"));
            let big = 2 * g_i + 4;
            model.add_le(&sum2(points[i].clone(), &term(gt_i, -big), 1), most_level - p);
            model.add_ge(
                &sum2(points[i].clone(), &term(gt_i, -big), 1),
                most_level + 1 - big - p,
            );
            model.add_ge(&sum2(term(cnt_i, 1), &term(gt_i, -1), 1), 0);
            if limit % t_g == 0 && p <= most_level && p + 2 * left_of(i) >= most_level {
                level_capable.push(i);
                let eq_i = vars.bin(&mut model, &format!("eq_{i}"));
                let mut eq1 = points[i].clone();
                eq1.add_term(eq_i, -1);
                eq1.add_term(gt_i, -big);
                model.add_le(&eq1, most_level - 1 - p);
                model.add_ge(
                    &sum2(points[i].clone(), &term(eq_i, -big), 1),
                    most_level - big - p,
                );
                model.add_le(&sum2(term(eq_i, 1), &term(gt_i, 1), 1), 1);
            }
        }

        let u_own = vars.bin(&mut model, "u_own");
        let own_ahead: Vec<usize> = can_count
            .iter()
            .copied()
            .filter(|&i| idx.div_of[i] == own_div)
            .collect();
        if !own_ahead.is_empty() {
            let mut u_row = MipExpr::var(u_own, -(own_ahead.len() as i64));
            for &i in &own_ahead {
                u_row.add_term(vars.bin(&mut model, &format!("cnt_{i}")), 1);
            }
            model.add_le(&u_row, 0);
        } else {
            model.add_eq(&term(u_own, 1), 0);
        }

        let mut has_ahead = MipExpr::constant(0);
        for &d in divisions {
            let in_d: Vec<usize> = can_count
                .iter()
                .copied()
                .filter(|&i| idx.div_of[i] == d)
                .collect();
            if in_d.is_empty() {
                continue;
            }
            let w_d = vars.bin(&mut model, &format!("w_{d}"));
            has_ahead.add_term(w_d, 1);
            let mut wd_row = MipExpr::var(w_d, 1);
            for &i in &in_d {
                wd_row.add_term(vars.bin(&mut model, &format!("cnt_{i}")), -1);
            }
            model.add_le(&wd_row, 0);
        }

        let big_g = (can_count.len() as i64) + 2;
        let mut goal = MipExpr::var(u_own, big_g);
        goal.add_scaled(&has_ahead, -1);
        for &i in &can_count {
            goal.add_term(vars.bin(&mut model, &format!("cnt_{i}")), 1);
        }
        model.add_le(&goal, (rules.wild_cards as i64) - 1 + big_g);

        let with_conf = t_conf_den > 0 && level_capable.iter().all(|&i| conf_all(i) > 0);
        let own_level: Vec<usize> = level_capable
            .iter()
            .copied()
            .filter(|&i| idx.div_of[i] == own_div)
            .collect();
        if own_level.len() <= 4 {
            let mut all = Vec::with_capacity(1 + own_level.len());
            all.push(team);
            all.extend_from_slice(&own_level);
            for mask in 1usize..(1usize << all.len()) {
                let set: Vec<usize> = all
                    .iter()
                    .copied()
                    .enumerate()
                    .filter(|&(b, _)| (mask & (1 << b)) != 0)
                    .map(|(_, x)| x)
                    .collect();
                if set.len() < 2 || !set.contains(&team) {
                    continue;
                }
                let others: Vec<usize> = set.iter().copied().filter(|&x| x != team).collect();
                let out: Vec<usize> = own_level
                    .iter()
                    .copied()
                    .filter(|x| !set.contains(x))
                    .collect();
                if set.iter().any(|&x| h2h(x, &set).1 <= 0) {
                    continue;
                }
                let rt = h2h(team, &set);
                for &r in &others {
                    let rr = h2h(r, &set);
                    let big = rr.1 * rt.1 + 10;
                    let mut active = MipExpr::constant(0);
                    for &x in &others {
                        active.add_term(vars.bin(&mut model, &format!("eq_{x}")), 1);
                        active.add_term(vars.bin(&mut model, &format!("cnt_{x}")), -1);
                    }
                    for &y in &out {
                        active.add_term(vars.bin(&mut model, &format!("eq_{y}")), -1);
                    }
                    let o_len = others.len() as i64;
                    let mut lin = MipExpr::constant(0);
                    lin.add_scaled(&rr.2, rt.1);
                    lin.add_scaled(&rt.2, -rr.1);
                    lin.add_scaled(&active, big);
                    model.add_le(&lin, rt.0 * rr.1 - rr.0 * rt.1 + o_len * big);

                    if set.len() == 2 && div_all(r) > 0 && div_all(team) > 0 {
                        let th = vars.bin(&mut model, &format!("ownth_{r}"));
                        let mut h_diff = MipExpr::constant(0);
                        h_diff.add_scaled(&rt.2, rr.1);
                        h_diff.add_scaled(&rr.2, -rt.1);
                        let h_rhs = rr.0 * rt.1 - rt.0 * rr.1;
                        model.add_le(&sum2(h_diff.clone(), &term(th, -big), 1), h_rhs);
                        let mut th_lo = h_diff;
                        th_lo.add_term(th, -1);
                        th_lo.add_scaled(&active, -big);
                        model.add_ge(&th_lo, h_rhs - big * o_len);

                        let d_den_r = 2 * div_all(r);
                        let d_den_t = 2 * div_all(team);
                        let dr = 2 * i64::from(s.dw[r]) + i64::from(s.dt[r]);
                        let dt = 2 * i64::from(s.dw[team]) + i64::from(s.dt[team]);
                        let big_d = d_den_r * d_den_t + 10;
                        let mut own2d = MipExpr::constant(0);
                        own2d.add_scaled(&div_points[r], d_den_t);
                        own2d.add_term(th, -big_d);
                        own2d.add_scaled(&active, big_d);
                        model.add_le(&own2d, dt * d_den_r - dr * d_den_t + big_d * o_len);

                        let cm = idx.scheduled_opp_mask[r] & idx.scheduled_opp_mask[team];
                        let cr = common_rec(r, cm);
                        let ct = common_rec(team, cm);
                        if cr.1 > 0 && ct.1 > 0 {
                            let td = vars.bin(&mut model, &format!("owntd_{r}"));
                            let mut d_diff_t = MipExpr::constant(0);
                            d_diff_t.add_scaled(&div_points[r], -d_den_t);
                            let d_rhs_t = dr * d_den_t - dt * d_den_r;
                            model.add_le(&sum2(d_diff_t.clone(), &term(td, -big_d), 1), d_rhs_t);
                            let mut td_lo = d_diff_t;
                            td_lo.add_term(td, -1);
                            td_lo.add_term(th, big_d);
                            td_lo.add_scaled(&active, -big_d);
                            model.add_ge(&td_lo, d_rhs_t - big_d * o_len);

                            let big_c = cr.1 * ct.1 + 10;
                            let mut c_diff = MipExpr::constant(0);
                            c_diff.add_scaled(&cr.2, ct.1);
                            c_diff.add_scaled(&ct.2, -cr.1);
                            let c_rhs = ct.0 * cr.1 - cr.0 * ct.1;
                            let mut own2c = c_diff;
                            own2c.add_term(th, -big_c);
                            own2c.add_term(td, -big_c);
                            own2c.add_scaled(&active, big_c);
                            model.add_le(&own2c, c_rhs + big_c * o_len);

                            if conf_all(r) > 0 && conf_all(team) > 0 {
                                let tc = vars.bin(&mut model, &format!("owntc_{r}"));
                                let mut c_diff_t = MipExpr::constant(0);
                                c_diff_t.add_scaled(&ct.2, cr.1);
                                c_diff_t.add_scaled(&cr.2, -ct.1);
                                let c_rhs_t = cr.0 * ct.1 - ct.0 * cr.1;
                                model.add_le(
                                    &sum2(c_diff_t.clone(), &term(tc, -big_c), 1),
                                    c_rhs_t,
                                );
                                let mut tc_lo = c_diff_t;
                                tc_lo.add_term(tc, -1);
                                tc_lo.add_term(th, big_c);
                                tc_lo.add_term(td, big_c);
                                tc_lo.add_scaled(&active, -big_c);
                                model.add_ge(&tc_lo, c_rhs_t - big_c * o_len);

                                let k_den_r = 2 * conf_all(r);
                                let k_den_t = 2 * conf_all(team);
                                let kr = 2 * i64::from(s.cw[r]) + i64::from(s.ct[r]);
                                let kt = 2 * i64::from(s.cw[team]) + i64::from(s.ct[team]);
                                let big_k = k_den_r * k_den_t + 10;
                                let mut own2k = MipExpr::constant(0);
                                own2k.add_scaled(&conf_points[r], k_den_t);
                                own2k.add_term(th, -big_k);
                                own2k.add_term(td, -big_k);
                                own2k.add_term(tc, -big_k);
                                own2k.add_scaled(&active, big_k);
                                model.add_le(&own2k, kt * k_den_r - kr * k_den_t + big_k * o_len);
                            }
                        }
                    }

                    if full && set.len() >= 3 && set.iter().all(|&x| div_all(x) > 0) {
                        let ad_name = format!("ownad_{mask}");
                        let any_drop = if vars.has(&ad_name) {
                            vars.bin(&mut model, &ad_name)
                        } else {
                            let ad = vars.bin(&mut model, &ad_name);
                            let mut sum_max = 0i64;
                            let mut sum_rhs = 0i64;
                            let mut sum_open = MipExpr::constant(0);
                            for &q in &others {
                                let rq = h2h(q, &set);
                                sum_max += rt.1 * rq.1;
                                sum_open.add_scaled(&rt.2, rq.1);
                                sum_open.add_scaled(&rq.2, -rt.1);
                                sum_rhs += rq.0 * rt.1 - rt.0 * rq.1;
                            }
                            let big_s = sum_max + 10;
                            model.add_le(&sum2(sum_open.clone(), &term(ad, -big_s), 1), sum_rhs);
                            let mut ad_lo = sum_open;
                            ad_lo.add_term(ad, -1);
                            ad_lo.add_scaled(&active, -big_s);
                            model.add_ge(&ad_lo, sum_rhs - big_s * o_len);
                            ad
                        };
                        let d_den_r = 2 * div_all(r);
                        let d_den_t = 2 * div_all(team);
                        let dr = 2 * i64::from(s.dw[r]) + i64::from(s.dt[r]);
                        let dt = 2 * i64::from(s.dw[team]) + i64::from(s.dt[team]);
                        let big_d = d_den_r * d_den_t + 10;
                        let mut owndm = MipExpr::constant(0);
                        owndm.add_scaled(&div_points[r], d_den_t);
                        owndm.add_term(any_drop, -big_d);
                        owndm.add_scaled(&active, big_d);
                        model.add_le(&owndm, dt * d_den_r - dr * d_den_t + big_d * o_len);

                        let mut common_all = !0u64;
                        for &x in &set {
                            common_all &= idx.scheduled_opp_mask[x];
                        }
                        if set.iter().all(|&x| common_rec(x, common_all).1 > 0) {
                            let add_name = format!("ownadd_{mask}");
                            let any_div_drop = if vars.has(&add_name) {
                                vars.bin(&mut model, &add_name)
                            } else {
                                let add_col = vars.bin(&mut model, &add_name);
                                let mut sum_max = 0i64;
                                let mut sum_rhs = 0i64;
                                let mut sum_open = MipExpr::constant(0);
                                for &q in &others {
                                    let d_den_q = 2 * div_all(q);
                                    let dq = 2 * i64::from(s.dw[q]) + i64::from(s.dt[q]);
                                    sum_max += d_den_t * d_den_q;
                                    sum_open.add_scaled(&div_points[q], -d_den_t);
                                    sum_rhs += dq * d_den_t - dt * d_den_q;
                                }
                                let big_s = sum_max + 10;
                                model.add_le(
                                    &sum2(sum_open.clone(), &term(add_col, -big_s), 1),
                                    sum_rhs,
                                );
                                let mut add_lo = sum_open;
                                add_lo.add_term(add_col, -1);
                                add_lo.add_term(any_drop, big_s);
                                add_lo.add_scaled(&active, -big_s);
                                model.add_ge(&add_lo, sum_rhs - big_s * o_len);
                                add_col
                            };
                            let ct_all = common_rec(team, common_all);
                            let cr_all = common_rec(r, common_all);
                            let big_c = cr_all.1 * ct_all.1 + 10;
                            let mut owncm = MipExpr::constant(0);
                            owncm.add_scaled(&cr_all.2, ct_all.1);
                            owncm.add_scaled(&ct_all.2, -cr_all.1);
                            owncm.add_term(any_drop, -big_c);
                            owncm.add_term(any_div_drop, -big_c);
                            owncm.add_scaled(&active, big_c);
                            model.add_le(
                                &owncm,
                                ct_all.0 * cr_all.1 - cr_all.0 * ct_all.1 + big_c * o_len,
                            );
                        }
                    }
                }
            }
        }

        let mut pooled: Vec<usize> = Vec::new();
        for &d in divisions {
            if d == own_div {
                continue;
            }
            let level: Vec<usize> = level_capable
                .iter()
                .copied()
                .filter(|&i| idx.div_of[i] == d)
                .collect();
            if level.is_empty() {
                continue;
            }
            let in_d: Vec<usize> = can_count
                .iter()
                .copied()
                .filter(|&i| idx.div_of[i] == d)
                .collect();
            let hgt_d = vars.bin(&mut model, &format!("hgt_{d}"));
            let mut hgt_lo = MipExpr::var(hgt_d, 1);
            for &i in &in_d {
                let gt_i = vars.bin(&mut model, &format!("gt_{i}"));
                hgt_lo.add_term(gt_i, -1);
                model.add_ge(&sum2(term(hgt_d, 1), &term(gt_i, -1), 1), 0);
            }
            model.add_le(&hgt_lo, 0);

            let mut reps = MipExpr::constant(0);
            let mut nexts = MipExpr::constant(0);
            for &i in &level {
                let eq_i = vars.bin(&mut model, &format!("eq_{i}"));
                let cnt_i = vars.bin(&mut model, &format!("cnt_{i}"));
                let rep_i = vars.bin(&mut model, &format!("rep_{i}"));
                let wc2_i = vars.bin(&mut model, &format!("wc2_{i}"));
                let wcr_i = vars.bin(&mut model, &format!("wcr_{i}"));
                let ceq_i = vars.bin(&mut model, &format!("ceq_{i}"));
                reps.add_term(rep_i, 1);
                nexts.add_term(wc2_i, 1);

                model.add_le(&sum2(term(rep_i, 1), &term(eq_i, -1), 1), 0);
                model.add_le(&sum2(term(wc2_i, 1), &term(eq_i, -1), 1), 0);
                model.add_le(&sum2(term(wc2_i, 1), &term(rep_i, 1), 1), 1);
                model.add_le(&sum2(term(wc2_i, 1), &term(hgt_d, 1), 1), 1);

                let mut divwin = MipExpr::var(cnt_i, 1);
                divwin.add_term(rep_i, -1);
                divwin.add_term(hgt_d, 1);
                model.add_ge(&divwin, 0);

                let mut wcr1 = MipExpr::var(wcr_i, 1);
                wcr1.add_term(rep_i, -1);
                wcr1.add_term(hgt_d, -1);
                model.add_ge(&wcr1, -1);
                model.add_ge(&sum2(term(wcr_i, 1), &term(wc2_i, -1), 1), 0);
                let mut wcr3 = MipExpr::var(wcr_i, 1);
                wcr3.add_term(rep_i, -1);
                wcr3.add_term(wc2_i, -1);
                model.add_le(&wcr3, 0);
                let mut wcr4 = MipExpr::var(wcr_i, 1);
                wcr4.add_term(hgt_d, -1);
                wcr4.add_term(wc2_i, -1);
                model.add_le(&wcr4, 0);

                model.add_le(&sum2(term(ceq_i, 1), &term(eq_i, -1), 1), 0);
                let mut ceqpool = MipExpr::var(ceq_i, 1);
                ceqpool.add_term(rep_i, 1);
                ceqpool.add_term(hgt_d, -1);
                model.add_le(&ceqpool, 1);
                model.add_le(&sum2(term(ceq_i, 1), &term(cnt_i, 1), 1), 1);

                for &r in &level {
                    if r != i {
                        let wcr_r = vars.bin(&mut model, &format!("wcr_{r}"));
                        let cnt_r = vars.bin(&mut model, &format!("cnt_{r}"));
                        let mut co = MipExpr::var(ceq_i, 1);
                        co.add_term(wcr_r, 1);
                        co.add_term(cnt_r, -1);
                        model.add_le(&co, 1);
                    }
                }
                if !with_conf {
                    continue;
                }
                conf_at_least(&mut model, i, ceq_i);
                pooled.push(i);
                if s.h2h_w[team * MAX_TEAMS + i] == 0 {
                    let act = sum2(term(wcr_i, 1), &term(cnt_i, -1), 1);
                    conf_at_most(&mut model, i, &act, 1, &MipExpr::constant(0), false);
                }
            }
            model.add_le(&reps, 1);
            model.add_le(&nexts, 1);
            for &j in &level {
                let eq_j = vars.bin(&mut model, &format!("eq_{j}"));
                let rep_j = vars.bin(&mut model, &format!("rep_{j}"));
                model.add_ge(&sum2(reps.clone(), &term(eq_j, -1), 1), 0);
                let mut wc2cov = nexts.clone();
                wc2cov.add_term(hgt_d, 1);
                wc2cov.add_term(rep_j, 1);
                wc2cov.add_term(eq_j, -1);
                model.add_ge(&wc2cov, 0);
            }
            if level.len() <= 4 {
                add_div_order(
                    &mut model,
                    &mut vars,
                    &format!("r{d}"),
                    &level,
                    &level,
                    Some("rep_"),
                );
            }
        }

        if with_conf {
            let mut ceq_hi_emitted = HashSet::new();
            let mut ensure_ceq_hi = |model: &mut HighsModel, vars: &mut VarBank, i: usize| {
                if ceq_hi_emitted.insert(i) {
                    let c_den = 2 * conf_all(i);
                    let c_base = 2 * i64::from(s.cw[i]) + i64::from(s.ct[i]);
                    let big_c = c_den * t_conf_den + 10;
                    let ceq_i = vars.bin(model, &format!("ceq_{i}"));
                    let wcr_i = vars.bin(model, &format!("wcr_{i}"));
                    let cnt_i = vars.bin(model, &format!("cnt_{i}"));
                    let mut e = MipExpr::constant(0);
                    e.add_scaled(&conf_points[i], t_conf_den);
                    e.add_term(ceq_i, -big_c);
                    e.add_term(wcr_i, big_c);
                    e.add_term(cnt_i, -big_c);
                    model.add_le(&e, t_conf_num * c_den - 1 + big_c - c_base * t_conf_den);
                }
            };
            for &i in &pooled {
                let d = idx.div_of[i];
                let wcr_i = vars.bin(&mut model, &format!("wcr_{i}"));
                let cnt_i = vars.bin(&mut model, &format!("cnt_{i}"));
                if beat_only(i, team) {
                    let act = sum2(term(wcr_i, 1), &term(cnt_i, -1), 1);
                    let mut not_beating = MipExpr::constant(0);
                    let mut not_swept = MipExpr::constant(0);
                    for &z in &pooled {
                        if idx.div_of[z] == d {
                            continue;
                        }
                        let ceq_z = vars.bin(&mut model, &format!("ceq_{z}"));
                        if !beat_only(z, team) {
                            not_beating.add_term(ceq_z, 1);
                        }
                        if !(beat_only(i, z) && !open_between(i, z)) {
                            not_swept.add_term(ceq_z, 1);
                        }
                    }
                    conf_at_most(&mut model, i, &act, 1, &not_beating, true);
                    conf_at_most(&mut model, i, &act, 1, &not_swept, true);
                } else if s.h2h_w[team * MAX_TEAMS + i] == 0 {
                    let cm = idx.scheduled_opp_mask[team] & idx.scheduled_opp_mask[i];
                    let ct = common_rec(team, cm);
                    let ci = common_rec(i, cm);
                    if ct.1 >= 8 && ci.1 >= 8 {
                        ensure_ceq_hi(&mut model, &mut vars, i);
                        let ceq_i = vars.bin(&mut model, &format!("ceq_{i}"));
                        let big_com = ci.1 * ct.1 + 10;
                        let mut e = MipExpr::constant(0);
                        e.add_scaled(&ci.2, ct.1);
                        e.add_scaled(&ct.2, -ci.1);
                        e.add_term(wcr_i, big_com);
                        e.add_term(cnt_i, -big_com);
                        e.add_term(ceq_i, big_com);
                        for &z in &pooled {
                            if idx.div_of[z] != d {
                                let ceq_z = vars.bin(&mut model, &format!("ceq_{z}"));
                                e.add_term(ceq_z, -big_com);
                            }
                        }
                        model.add_le(&e, ct.0 * ci.1 - ci.0 * ct.1 + 2 * big_com);
                    }
                }
                if s.h2h_w[team * MAX_TEAMS + i] > 0 {
                    for &z in &pooled {
                        if idx.div_of[z] == d || beat_only(team, z) || s.h2h_w[z * MAX_TEAMS + i] > 0
                        {
                            continue;
                        }
                        let mut z_wins_i = MipExpr::constant(0);
                        for &g in &idx.team_games[z] {
                            if s.result[g] == Outcome::Unplayed && idx.opponent(g, z) == i {
                                let k = column[g].unwrap();
                                z_wins_i.add_term(
                                    if idx.home[g] == z { h_cols[k] } else { a_cols[k] },
                                    1,
                                );
                            }
                        }
                        let wcr_z = vars.bin(&mut model, &format!("wcr_{z}"));
                        let cnt_z = vars.bin(&mut model, &format!("cnt_{z}"));
                        let mut act3 = MipExpr::var(wcr_i, 1);
                        act3.add_term(cnt_i, -1);
                        act3.add_term(wcr_z, 1);
                        act3.add_term(cnt_z, -1);
                        conf_at_most(&mut model, i, &act3, 2, &z_wins_i, false);
                        if with_sov {
                            ensure_ceq_hi(&mut model, &mut vars, i);
                            ensure_ceq_hi(&mut model, &mut vars, z);
                        }
                    }
                }
                if with_sov && s.h2h_w[team * MAX_TEAMS + i] == 0 {
                    for &u in &pooled {
                        ensure_ceq_hi(&mut model, &mut vars, u);
                    }
                    let ceq_i = vars.bin(&mut model, &format!("ceq_{i}"));
                    let mut act_s = MipExpr::var(wcr_i, 1);
                    act_s.add_term(cnt_i, -1);
                    act_s.add_term(ceq_i, 1);
                    add_sov_row(
                        &mut model,
                        &mut vars,
                        "wc",
                        i,
                        &act_s,
                        2,
                        &pooled,
                        d,
                        None,
                    );
                }
            }

            if full || with_sov {
                for a_idx in 0..pooled.len() {
                    let i = pooled[a_idx];
                    let di = idx.div_of[i];
                    for &z in &pooled[(a_idx + 1)..] {
                        let dz = idx.div_of[z];
                        if dz == di
                            || (beat_only(team, i) && beat_only(team, z))
                            || (beat_only(team, i) && s.h2h_w[z * MAX_TEAMS + i] > 0)
                            || (beat_only(team, z) && s.h2h_w[i * MAX_TEAMS + z] > 0)
                        {
                            continue;
                        }
                        let cm3 = idx.scheduled_opp_mask[team]
                            & idx.scheduled_opp_mask[i]
                            & idx.scheduled_opp_mask[z];
                        let ct = common_rec(team, cm3);
                        let ci = common_rec(i, cm3);
                        let cz = common_rec(z, cm3);
                        if ct.1 < 8 || ci.1 < 8 || cz.1 < 8 {
                            continue;
                        }
                        ensure_ceq_hi(&mut model, &mut vars, i);
                        ensure_ceq_hi(&mut model, &mut vars, z);
                        let wcr_i = vars.bin(&mut model, &format!("wcr_{i}"));
                        let cnt_i = vars.bin(&mut model, &format!("cnt_{i}"));
                        let ceq_i = vars.bin(&mut model, &format!("ceq_{i}"));
                        let wcr_z = vars.bin(&mut model, &format!("wcr_{z}"));
                        let cnt_z = vars.bin(&mut model, &format!("cnt_{z}"));
                        let ceq_z = vars.bin(&mut model, &format!("ceq_{z}"));
                        let mut act_iz = MipExpr::var(wcr_i, 1);
                        act_iz.add_term(cnt_i, -1);
                        act_iz.add_term(ceq_i, 1);
                        act_iz.add_term(wcr_z, 1);
                        act_iz.add_term(cnt_z, -1);
                        act_iz.add_term(ceq_z, 1);

                        let mut sweep_rel = MipExpr::constant(0);
                        if beat_only(team, i) {
                            for &g in &idx.team_games[z] {
                                if s.result[g] == Outcome::Unplayed && idx.opponent(g, z) == i {
                                    let k = column[g].unwrap();
                                    sweep_rel.add_term(
                                        if idx.home[g] == z { h_cols[k] } else { a_cols[k] },
                                        1,
                                    );
                                }
                            }
                        }
                        if beat_only(team, z) {
                            for &g in &idx.team_games[i] {
                                if s.result[g] == Outcome::Unplayed && idx.opponent(g, i) == z {
                                    let k = column[g].unwrap();
                                    sweep_rel.add_term(
                                        if idx.home[g] == i { h_cols[k] } else { a_cols[k] },
                                        1,
                                    );
                                }
                            }
                        }
                        for (c_part, big_p) in [(&ci, ci.1 * ct.1 + 10), (&cz, cz.1 * ct.1 + 10)] {
                            let mut e = MipExpr::constant(0);
                            e.add_scaled(&c_part.2, ct.1);
                            e.add_scaled(&ct.2, -c_part.1);
                            e.add_scaled(&act_iz, big_p);
                            e.add_scaled(&sweep_rel, -big_p);
                            for &u in &pooled {
                                if idx.div_of[u] != di && idx.div_of[u] != dz {
                                    let ceq_u = vars.bin(&mut model, &format!("ceq_{u}"));
                                    e.add_term(ceq_u, -big_p);
                                }
                            }
                            model.add_le(&e, ct.0 * c_part.1 - c_part.0 * ct.1 + 4 * big_p);
                        }
                    }
                }
            }
        }
    }

    Some(BuiltModel::Model {
        model,
        state_after_team: s,
        games,
        h_cols,
        a_cols,
    })
}

fn build_clinch_model(
    idx: &SeasonIndex,
    s: SeasonState,
    two_bit: &HashMap<usize, u8>,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
) -> Option<BuiltModel> {
    if rules.id != "nfl@2020" {
        return None;
    }
    let n = idx.n;
    let t_pts = s.pct_num(team);
    let t_g = i64::from(idx.scheduled_games_count[team]);
    if t_g == 0 {
        return None;
    }
    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];
    let conf_teams: Vec<usize> = idx.conf_teams[conf].iter().collect();
    let rivals: Vec<usize> = conf_teams
        .iter()
        .copied()
        .filter(|&i| i != team && (target != ClinchTarget::Division || idx.div_of[i] == own_div))
        .collect();
    if rivals.iter().any(|&i| idx.scheduled_games_count[i] == 0) {
        return None;
    }

    let conf_all = |c: usize| -> i64 { i64::from(idx.scheduled_conf_games_count[c]) };
    let div_all = |c: usize| -> i64 {
        idx.team_games[c]
            .iter()
            .filter(|&&g| idx.division_game[g])
            .count() as i64
    };
    let left_of = |c: usize| -> i64 {
        idx.team_games[c]
            .iter()
            .filter(|&&g| s.result[g] == Outcome::Unplayed)
            .count() as i64
    };

    let mut sov_targets = [false; MAX_TEAMS];
    let mut any_sov_target = false;
    if target != ClinchTarget::Division {
        for &i in &rivals {
            if idx.div_of[i] == own_div {
                continue;
            }
            let g_i = i64::from(idx.scheduled_games_count[i]);
            let limit = t_pts * g_i;
            if limit % t_g == 0 && s.pct_num(i) == limit / t_g && s.h2h_w[i * MAX_TEAMS + team] == 0
            {
                sov_targets[i] = true;
                any_sov_target = true;
            }
        }
    }
    let mut sov_opps = [false; MAX_TEAMS];
    if any_sov_target {
        let mut collect_beaten = |c: usize| {
            for &g in &idx.team_games[c] {
                if s.result[g] != Outcome::Unplayed && game_result_for(idx, &s, g, c) == 1 {
                    sov_opps[idx.opponent(g, c)] = true;
                }
            }
        };
        collect_beaten(team);
        for i in 0..n {
            if sov_targets[i] {
                collect_beaten(i);
            }
        }
    }

    let mut games: Vec<usize> = Vec::new();
    let mut column: Vec<Option<usize>> = vec![None; idx.game_ids.len()];
    for g in 0..idx.game_ids.len() {
        if s.result[g] != Outcome::Unplayed {
            continue;
        }
        let h = idx.home[g];
        let a = idx.away[g];
        if idx.conf_of[h] != conf && idx.conf_of[a] != conf && !sov_opps[h] && !sov_opps[a] {
            continue;
        }
        column[g] = Some(games.len());
        games.push(g);
    }
    if games.is_empty() {
        return None;
    }

    let mut model = HighsModel::new()?;
    model.verify_presolve_off = true;
    let mut vars = VarBank::new();

    let mut h_cols = Vec::with_capacity(games.len());
    let mut a_cols = Vec::with_capacity(games.len());
    let mut t_cols = Vec::with_capacity(games.len());
    let mut points: Vec<MipExpr> = (0..n).map(|_| MipExpr::constant(0)).collect();
    let mut div_points: Vec<MipExpr> = (0..n).map(|_| MipExpr::constant(0)).collect();
    let mut conf_points: Vec<MipExpr> = (0..n).map(|_| MipExpr::constant(0)).collect();

    for &g in &games {
        let hk = model.add_binary_var();
        let ak = model.add_binary_var();
        let tk = model.add_binary_var();
        if let Some(&m) = two_bit.get(&g) {
            if (m & MASK_HOME) == 0 {
                model.set_col_bounds(hk, 0, 0);
            }
            if (m & MASK_AWAY) == 0 {
                model.set_col_bounds(ak, 0, 0);
            }
            if (m & MASK_TIE) == 0 {
                model.set_col_bounds(tk, 0, 0);
            }
        }
        let mut g_row = MipExpr::var(hk, 1);
        g_row.add_term(ak, 1);
        g_row.add_term(tk, 1);
        model.add_eq(&g_row, 1);

        for (c, w_col) in [(idx.home[g], hk), (idx.away[g], ak)] {
            let mut got = MipExpr::var(w_col, 2);
            got.add_term(tk, 1);
            points[c].add_scaled(&got, 1);
            if idx.conf_of[c] == conf && idx.division_game[g] {
                div_points[c].add_scaled(&got, 1);
            }
            if idx.conf_of[c] == conf && idx.conference_game[g] {
                conf_points[c].add_scaled(&got, 1);
            }
        }
        h_cols.push(hk);
        a_cols.push(ak);
        t_cols.push(tk);
    }

    let fixed_sov = |c: usize| -> (i64, i64, MipExpr) {
        let mut b_pts = 0i64;
        let mut den = 0i64;
        let mut open = MipExpr::constant(0);
        for &g in &idx.team_games[c] {
            if s.result[g] == Outcome::Unplayed || game_result_for(idx, &s, g, c) != 1 {
                continue;
            }
            let o = idx.opponent(g, c);
            b_pts += s.pct_num(o);
            den += 2 * i64::from(idx.scheduled_games_count[o]);
            open.add_scaled(&points[o], 1);
        }
        (b_pts, if den == 0 { 1 } else { den }, open)
    };

    let common_rec = |c: usize, common_mask: u64| -> (i64, i64, MipExpr) {
        let mut b_pts = 0i64;
        let mut den = 0i64;
        let mut open = MipExpr::constant(0);
        for &g in &idx.team_games[c] {
            let o = idx.opponent(g, c);
            if (common_mask & (1u64 << o)) == 0 {
                continue;
            }
            den += 2;
            if s.result[g] == Outcome::Unplayed {
                let k = column[g].unwrap();
                let w_col = if idx.home[g] == c { h_cols[k] } else { a_cols[k] };
                open.add_term(w_col, 2);
                open.add_term(t_cols[k], 1);
            } else {
                let r = game_result_for(idx, &s, g, c);
                if r > 0 {
                    b_pts += 2;
                } else if r == 0 {
                    b_pts += 1;
                }
            }
        }
        (b_pts, den, open)
    };

    let h2h = |c: usize, set: &[usize]| -> (i64, i64, MipExpr) {
        let mut set_mask = 0u64;
        for &o in set {
            set_mask |= 1u64 << o;
        }
        let mut b_pts = 0i64;
        let mut den = 0i64;
        let mut open = MipExpr::constant(0);
        for &o in set {
            if o == c {
                continue;
            }
            let w = i64::from(s.h2h_w[c * MAX_TEAMS + o]);
            let l = i64::from(s.h2h_w[o * MAX_TEAMS + c]);
            let t = i64::from(s.h2h_t[c * MAX_TEAMS + o]);
            b_pts += 2 * w + t;
            den += 2 * (w + l + t);
        }
        for &g in &idx.team_games[c] {
            if s.result[g] != Outcome::Unplayed {
                continue;
            }
            let o = idx.opponent(g, c);
            if (set_mask & (1u64 << o)) == 0 {
                continue;
            }
            den += 2;
            let k = column[g].unwrap();
            let w_col = if idx.home[g] == c { h_cols[k] } else { a_cols[k] };
            open.add_term(w_col, 2);
            open.add_term(t_cols[k], 1);
        }
        (b_pts, den, open)
    };

    let beat_only = |a: usize, b: usize| -> bool {
        s.h2h_w[a * MAX_TEAMS + b] > 0
            && s.h2h_w[b * MAX_TEAMS + a] == 0
            && s.h2h_t[a * MAX_TEAMS + b] == 0
    };
    let open_between = |a: usize, b: usize| -> bool {
        idx.team_games[a]
            .iter()
            .any(|&g| s.result[g] == Outcome::Unplayed && idx.opponent(g, a) == b)
    };

    let divisions = &idx.divs_of_conf[conf];
    let t_conf_den = 2 * conf_all(team);
    let t_conf_num = 2 * i64::from(s.cw[team]) + i64::from(s.ct[team]);

    let conf_at_least_cond = |model: &mut HighsModel,
                              i: usize,
                              active: &MipExpr,
                              active_cnt: i64,
                              relax: &MipExpr,
                              strict: bool| {
        let c_den = 2 * conf_all(i);
        let c_base = 2 * i64::from(s.cw[i]) + i64::from(s.ct[i]);
        let big = c_den * t_conf_den + 10;
        let mut e = MipExpr::constant(0);
        e.add_scaled(&conf_points[i], t_conf_den);
        e.add_scaled(active, -big);
        e.add_scaled(relax, big);
        model.add_ge(
            &e,
            t_conf_num * c_den + i64::from(strict) - big * active_cnt - c_base * t_conf_den,
        );
    };

    let conf_equals = |model: &mut HighsModel, i: usize, flag_col: i32| {
        let c_den = 2 * conf_all(i);
        let c_base = 2 * i64::from(s.cw[i]) + i64::from(s.ct[i]);
        let big = c_den * t_conf_den + 10;
        let mut lo_e = MipExpr::constant(0);
        lo_e.add_scaled(&conf_points[i], t_conf_den);
        lo_e.add_term(flag_col, -big);
        model.add_ge(&lo_e, t_conf_num * c_den - big - c_base * t_conf_den);
        let mut hi_e = MipExpr::constant(0);
        hi_e.add_scaled(&conf_points[i], t_conf_den);
        hi_e.add_term(flag_col, big);
        model.add_le(&hi_e, t_conf_num * c_den + big - c_base * t_conf_den);
    };

    let add_div_order_clinch = |model: &mut HighsModel,
                                vars: &mut VarBank,
                                label: &str,
                                level: &[usize],
                                winners: &[usize],
                                winner_prefix: &str,
                                member_prefix: &str,
                                extra_active: Option<(&MipExpr, i64)>| {
        if level.len() > 5 {
            return;
        }
        for mask in 1usize..(1usize << level.len()) {
            let set: Vec<usize> = level
                .iter()
                .copied()
                .enumerate()
                .filter(|&(b, _)| (mask & (1 << b)) != 0)
                .map(|(_, x)| x)
                .collect();
            if set.len() < 2 || (level.contains(&team) && !set.contains(&team)) {
                continue;
            }
            let out: Vec<usize> = level
                .iter()
                .copied()
                .enumerate()
                .filter(|&(b, _)| (mask & (1 << b)) == 0)
                .map(|(_, x)| x)
                .collect();
            let records: HashMap<usize, (i64, i64, MipExpr)> =
                set.iter().map(|&x| (x, h2h(x, &set))).collect();
            if records.values().any(|r| r.1 <= 0) {
                continue;
            }
            for &w in winners {
                if !set.contains(&w) {
                    continue;
                }
                let rw = &records[&w];
                let mut active = MipExpr::constant(0);
                let mut count = 0i64;
                if let Some((ea, ec)) = extra_active {
                    active.add_scaled(ea, 1);
                    count += ec;
                }
                for &x in &set {
                    if x != team {
                        active.add_term(vars.bin(model, &format!("{member_prefix}{x}")), 1);
                        count += 1;
                    }
                }
                for &y in &out {
                    if y != team {
                        active.add_term(vars.bin(model, &format!("{member_prefix}{y}")), -1);
                    }
                }
                active.add_term(vars.bin(model, &format!("{winner_prefix}{w}")), 1);
                count += 1;

                for &j in &set {
                    if j == w {
                        continue;
                    }
                    let rj = &records[&j];
                    let big = rw.1 * rj.1 + 10;
                    let mut h_diff = MipExpr::constant(0);
                    h_diff.add_scaled(&rw.2, rj.1);
                    h_diff.add_scaled(&rj.2, -rw.1);
                    let h_base_rhs = rj.0 * rw.1 - rw.0 * rj.1;
                    model.add_ge(&sum2(h_diff.clone(), &active, -big), h_base_rhs - big * count);

                    if set.len() == 2 && div_all(w) > 0 && div_all(j) > 0 {
                        let th = vars.bin(model, &format!("{label}th_{mask}_{w}_{j}"));
                        model.add_le(&sum2(h_diff.clone(), &term(th, -big), 1), h_base_rhs);
                        let mut th_lo = h_diff.clone();
                        th_lo.add_term(th, -1);
                        th_lo.add_scaled(&active, -big);
                        model.add_ge(&th_lo, h_base_rhs - big * count);

                        let d_den_w = 2 * div_all(w);
                        let d_den_j = 2 * div_all(j);
                        let dw_pts = 2 * i64::from(s.dw[w]) + i64::from(s.dt[w]);
                        let dj_pts = 2 * i64::from(s.dw[j]) + i64::from(s.dt[j]);
                        let big_d = d_den_w * d_den_j + 10;
                        let mut d_diff = MipExpr::constant(0);
                        d_diff.add_scaled(&div_points[w], d_den_j);
                        d_diff.add_scaled(&div_points[j], -d_den_w);
                        let d_base_rhs = dj_pts * d_den_w - dw_pts * d_den_j;
                        let mut dr = d_diff.clone();
                        dr.add_term(th, big_d);
                        dr.add_scaled(&active, -big_d);
                        model.add_ge(&dr, d_base_rhs - big_d * count);

                        let cm_mask = idx.scheduled_opp_mask[w] & idx.scheduled_opp_mask[j];
                        let cw = common_rec(w, cm_mask);
                        let cj = common_rec(j, cm_mask);
                        if cw.1 > 0 && cj.1 > 0 {
                            let td = vars.bin(model, &format!("{label}td_{mask}_{w}_{j}"));
                            model.add_le(&sum2(d_diff.clone(), &term(td, -big_d), 1), d_base_rhs);
                            let mut td_lo = d_diff;
                            td_lo.add_term(td, -1);
                            td_lo.add_term(th, big_d);
                            td_lo.add_scaled(&active, -big_d);
                            model.add_ge(&td_lo, d_base_rhs - big_d * count);

                            let big_c = cw.1 * cj.1 + 10;
                            let mut c_diff = MipExpr::constant(0);
                            c_diff.add_scaled(&cw.2, cj.1);
                            c_diff.add_scaled(&cj.2, -cw.1);
                            let c_base_rhs = cj.0 * cw.1 - cw.0 * cj.1;
                            let mut cr_row = c_diff.clone();
                            cr_row.add_term(th, big_c);
                            cr_row.add_term(td, big_c);
                            cr_row.add_scaled(&active, -big_c);
                            model.add_ge(&cr_row, c_base_rhs - big_c * count);

                            if conf_all(w) > 0 && conf_all(j) > 0 {
                                let tc = vars.bin(model, &format!("{label}tc_{mask}_{w}_{j}"));
                                model.add_le(
                                    &sum2(c_diff.clone(), &term(tc, -big_c), 1),
                                    c_base_rhs,
                                );
                                let mut tc_lo = c_diff;
                                tc_lo.add_term(tc, -1);
                                tc_lo.add_term(th, big_c);
                                tc_lo.add_term(td, big_c);
                                tc_lo.add_scaled(&active, -big_c);
                                model.add_ge(&tc_lo, c_base_rhs - big_c * count);

                                let k_den_w = 2 * conf_all(w);
                                let k_den_j = 2 * conf_all(j);
                                let kw = 2 * i64::from(s.cw[w]) + i64::from(s.ct[w]);
                                let kj = 2 * i64::from(s.cw[j]) + i64::from(s.ct[j]);
                                let big_k = k_den_w * k_den_j + 10;
                                let mut k_diff = MipExpr::constant(0);
                                k_diff.add_scaled(&conf_points[w], k_den_j);
                                k_diff.add_scaled(&conf_points[j], -k_den_w);
                                k_diff.add_term(th, big_k);
                                k_diff.add_term(td, big_k);
                                k_diff.add_term(tc, big_k);
                                k_diff.add_scaled(&active, -big_k);
                                model.add_ge(&k_diff, kj * k_den_w - kw * k_den_j - big_k * count);
                            }
                        }
                    }

                    if set.len() >= 3 && set.iter().all(|&x| div_all(x) > 0) {
                        let ad_name = format!("{label}ad_{mask}_{w}");
                        let any_drop = if vars.has(&ad_name) {
                            vars.bin(model, &ad_name)
                        } else {
                            let ad = vars.bin(model, &ad_name);
                            let mut sum_max = 0i64;
                            let mut sum_rhs = 0i64;
                            let mut sum_open = MipExpr::constant(0);
                            for &q in &set {
                                if q == w {
                                    continue;
                                }
                                let rq = &records[&q];
                                sum_max += rw.1 * rq.1;
                                sum_open.add_scaled(&rw.2, rq.1);
                                sum_open.add_scaled(&rq.2, -rw.1);
                                sum_rhs += rq.0 * rw.1 - rw.0 * rq.1;
                            }
                            let big_s = sum_max + 10;
                            model.add_le(&sum2(sum_open.clone(), &term(ad, -big_s), 1), sum_rhs);
                            let mut lo_r = sum_open;
                            lo_r.add_term(ad, -1);
                            lo_r.add_scaled(&active, -big_s);
                            model.add_ge(&lo_r, sum_rhs - big_s * count);
                            ad
                        };
                        let d_den_w = 2 * div_all(w);
                        let d_den_j = 2 * div_all(j);
                        let dw_pts = 2 * i64::from(s.dw[w]) + i64::from(s.dt[w]);
                        let dj_pts = 2 * i64::from(s.dw[j]) + i64::from(s.dt[j]);
                        let big_d = d_den_w * d_den_j + 10;
                        let mut dm = MipExpr::constant(0);
                        dm.add_scaled(&div_points[w], d_den_j);
                        dm.add_scaled(&div_points[j], -d_den_w);
                        dm.add_term(any_drop, big_d);
                        dm.add_scaled(&active, -big_d);
                        model.add_ge(&dm, dj_pts * d_den_w - dw_pts * d_den_j - big_d * count);
                    }

                    if set.len() == 3 {
                        let k_club = *set.iter().find(|&&x| x != w && x != j).unwrap();
                        let rk = &records[&k_club];
                        let r2w = h2h(w, &[w, j]);
                        let r2j = h2h(j, &[w, j]);
                        if r2w.1 > 0 && r2j.1 > 0 {
                            let ks_name = format!("{label}ks_{mask}_{w}_{k_club}");
                            let k_stays = if vars.has(&ks_name) {
                                vars.bin(model, &ks_name)
                            } else {
                                let ks = vars.bin(model, &ks_name);
                                let big_k = rw.1 * rk.1 + 10;
                                let mut k_diff = MipExpr::constant(0);
                                k_diff.add_scaled(&rw.2, rk.1);
                                k_diff.add_scaled(&rk.2, -rw.1);
                                let k_rhs = rk.0 * rw.1 - rw.0 * rk.1;
                                model.add_ge(&sum2(k_diff.clone(), &term(ks, big_k), 1), 1 + k_rhs);
                                let mut lo_r = k_diff;
                                lo_r.add_term(ks, big_k);
                                lo_r.add_scaled(&active, big_k);
                                model.add_le(&lo_r, k_rhs + big_k + big_k * count);
                                ks
                            };
                            let w_beats_j = vars.bin(model, &format!("{label}bj_{mask}_{w}_{j}"));
                            let big_j = rw.1 * rj.1 + 10;
                            let mut j_diff = MipExpr::constant(0);
                            j_diff.add_scaled(&rw.2, rj.1);
                            j_diff.add_scaled(&rj.2, -rw.1);
                            let j_rhs = rj.0 * rw.1 - rw.0 * rj.1;
                            model.add_le(&sum2(j_diff.clone(), &term(w_beats_j, -big_j), 1), j_rhs);
                            let mut j_lo = j_diff;
                            j_lo.add_term(w_beats_j, -1);
                            j_lo.add_scaled(&active, -big_j);
                            model.add_ge(&j_lo, j_rhs - big_j * count);

                            let big2 = r2w.1 * r2j.1 + 10;
                            let mut r2_diff = MipExpr::constant(0);
                            r2_diff.add_scaled(&r2w.2, r2j.1);
                            r2_diff.add_scaled(&r2j.2, -r2w.1);
                            let r2_rhs = r2j.0 * r2w.1 - r2w.0 * r2j.1;
                            let mut r2h = r2_diff.clone();
                            r2h.add_term(k_stays, big2);
                            r2h.add_term(w_beats_j, big2);
                            r2h.add_scaled(&active, -big2);
                            model.add_ge(&r2h, r2_rhs - big2 * count);

                            if div_all(w) > 0 && div_all(j) > 0 {
                                let bj2 = vars.bin(model, &format!("{label}bj2_{mask}_{w}_{j}"));
                                model.add_le(&sum2(r2_diff.clone(), &term(bj2, -big2), 1), r2_rhs);
                                let mut bj2_lo = r2_diff;
                                bj2_lo.add_term(bj2, -1);
                                bj2_lo.add_term(k_stays, big2);
                                bj2_lo.add_term(w_beats_j, big2);
                                bj2_lo.add_scaled(&active, -big2);
                                model.add_ge(&bj2_lo, r2_rhs - big2 * count);

                                let d_den_w = 2 * div_all(w);
                                let d_den_j = 2 * div_all(j);
                                let dw_pts = 2 * i64::from(s.dw[w]) + i64::from(s.dt[w]);
                                let dj_pts = 2 * i64::from(s.dw[j]) + i64::from(s.dt[j]);
                                let big_d = d_den_w * d_den_j + 10;
                                let mut r2d = MipExpr::constant(0);
                                r2d.add_scaled(&div_points[w], d_den_j);
                                r2d.add_scaled(&div_points[j], -d_den_w);
                                r2d.add_term(k_stays, big_d);
                                r2d.add_term(w_beats_j, big_d);
                                r2d.add_term(bj2, big_d);
                                r2d.add_scaled(&active, -big_d);
                                model.add_ge(
                                    &r2d,
                                    dj_pts * d_den_w - dw_pts * d_den_j - big_d * count,
                                );
                            }
                        }
                    }
                }
            }
        }
    };

    let mut can_count: Vec<usize> = Vec::new();
    let mut level_capable: Vec<usize> = Vec::new();
    for &i in &rivals {
        let g_i = i64::from(idx.scheduled_games_count[i]);
        let p = s.pct_num(i);
        let limit = t_pts * g_i;
        let most_level = limit.div_euclid(t_g);
        let ceil_m1 = (limit - 1).div_euclid(t_g);
        if p + 2 * left_of(i) <= ceil_m1 {
            continue;
        }
        can_count.push(i);
        let gt_i = vars.bin(&mut model, &format!("gt_{i}"));
        let big = 2 * g_i + 4;
        model.add_le(&sum2(points[i].clone(), &term(gt_i, -big), 1), most_level - p);
        model.add_ge(
            &sum2(points[i].clone(), &term(gt_i, -big), 1),
            most_level + 1 - big - p,
        );
        if limit % t_g == 0 && p <= most_level && p + 2 * left_of(i) >= most_level {
            level_capable.push(i);
            let eq_i = vars.bin(&mut model, &format!("eq_{i}"));
            let mut eq1 = points[i].clone();
            eq1.add_term(eq_i, -1);
            eq1.add_term(gt_i, -big);
            model.add_le(&eq1, most_level - 1 - p);
            model.add_ge(
                &sum2(points[i].clone(), &term(eq_i, -big), 1),
                most_level - big - p,
            );
            model.add_le(&sum2(term(eq_i, 1), &term(gt_i, 1), 1), 1);
        }
    }

    let own_can: Vec<usize> = can_count
        .iter()
        .copied()
        .filter(|&i| idx.div_of[i] == own_div)
        .collect();
    let own_level: Vec<usize> = level_capable
        .iter()
        .copied()
        .filter(|&i| idx.div_of[i] == own_div)
        .collect();
    let hgt_own = vars.bin(&mut model, "hgt_own");
    let ob = vars.bin(&mut model, "ob");
    if !own_can.is_empty() {
        let mut hgt_lo = MipExpr::var(hgt_own, 1);
        for &i in &own_can {
            let gt_i = vars.bin(&mut model, &format!("gt_{i}"));
            hgt_lo.add_term(gt_i, -1);
            model.add_ge(&sum2(term(hgt_own, 1), &term(gt_i, -1), 1), 0);
        }
        model.add_le(&hgt_lo, 0);
    } else {
        model.add_eq(&term(hgt_own, 1), 0);
    }
    let mut ob_def = MipExpr::var(ob, 1);
    for &r in &own_level {
        let odw_r = vars.bin(&mut model, &format!("odw_{r}"));
        let eq_r = vars.bin(&mut model, &format!("eq_{r}"));
        model.add_le(&sum2(term(odw_r, 1), &term(eq_r, -1), 1), 0);
        ob_def.add_term(odw_r, -1);
    }
    model.add_eq(&ob_def, 0);
    if !own_level.is_empty() {
        let mut lvl = Vec::with_capacity(1 + own_level.len());
        lvl.push(team);
        lvl.extend_from_slice(&own_level);
        add_div_order_clinch(&mut model, &mut vars, "do", &lvl, &own_level, "odw_", "eq_", None);
    }

    let add_sov_row_clinch = |model: &mut HighsModel,
                              vars: &mut VarBank,
                              prefix: &str,
                              i: usize,
                              active_flag: i32,
                              shield_col: Option<i32>,
                              pooled: &[usize],
                              d: usize| {
        if !sov_targets[i] {
            return;
        }
        let sov_t = fixed_sov(team);
        let sov_i = fixed_sov(i);
        let cm2 = idx.scheduled_opp_mask[team] & idx.scheduled_opp_mask[i];
        let ct = common_rec(team, cm2);
        let ci = common_rec(i, cm2);
        let cgt_name = format!("cgt_{i}");
        let cgt_col = if vars.has(&cgt_name) {
            vars.bin(model, &cgt_name)
        } else {
            let col = vars.bin(model, &cgt_name);
            conf_at_least_cond(model, i, &term(col, 1), 1, &MipExpr::constant(0), true);
            col
        };
        let mut relax = MipExpr::var(cgt_col, 1);
        if let Some(sc) = shield_col {
            relax.add_term(sc, 1);
        }
        if ct.1 >= 8 && ci.1 >= 8 {
            let comgt = vars.bin(model, &format!("{prefix}comgt_{i}"));
            let big_com = ci.1 * ct.1 + 10;
            let mut com_diff = MipExpr::constant(0);
            com_diff.add_scaled(&ci.2, ct.1);
            com_diff.add_scaled(&ct.2, -ci.1);
            com_diff.add_term(comgt, -big_com);
            model.add_ge(&com_diff, ct.0 * ci.1 - ci.0 * ct.1 + 1 - big_com);
            relax.add_term(comgt, 1);
            for &z in pooled {
                if idx.div_of[z] == d {
                    continue;
                }
                let cm3 = cm2 & idx.scheduled_opp_mask[z];
                if common_rec(team, cm3).1 >= 8
                    && common_rec(i, cm3).1 >= 8
                    && common_rec(z, cm3).1 >= 8
                {
                    relax.add_term(vars.bin(model, &format!("cexeq_{z}")), 1);
                }
            }
        }
        let big_sov = sov_i.1 * sov_t.1 + 10;
        let mut sov_diff = MipExpr::constant(0);
        sov_diff.add_scaled(&sov_i.2, sov_t.1);
        sov_diff.add_scaled(&sov_t.2, -sov_i.1);
        sov_diff.add_term(active_flag, -big_sov);
        sov_diff.add_scaled(&relax, big_sov);
        model.add_ge(&sov_diff, sov_t.0 * sov_i.1 - sov_i.0 * sov_t.1 - big_sov);
    };

    if target == ClinchTarget::Division {
        if own_can.is_empty() {
            return Some(BuiltModel::Impossible);
        }
        model.add_ge(&sum2(term(hgt_own, 1), &term(ob, 1), 1), 1);
    } else if target == ClinchTarget::TopSeed {
        if can_count.is_empty() {
            return Some(BuiltModel::Impossible);
        }
        let with_conf = t_conf_den > 0 && level_capable.iter().all(|&i| conf_all(i) > 0);
        let mut seed_win_cols: Vec<i32> = Vec::new();
        let mut pooled: Vec<usize> = Vec::new();
        for &d in divisions {
            if d == own_div {
                continue;
            }
            let level: Vec<usize> = level_capable
                .iter()
                .copied()
                .filter(|&i| idx.div_of[i] == d)
                .collect();
            let in_d: Vec<usize> = can_count
                .iter()
                .copied()
                .filter(|&i| idx.div_of[i] == d)
                .collect();
            if level.is_empty() {
                continue;
            }
            let hgt_d = vars.bin(&mut model, &format!("hgt_{d}"));
            let mut hgt_lo = MipExpr::var(hgt_d, 1);
            for &i in &in_d {
                let gt_i = vars.bin(&mut model, &format!("gt_{i}"));
                hgt_lo.add_term(gt_i, -1);
                model.add_ge(&sum2(term(hgt_d, 1), &term(gt_i, -1), 1), 0);
            }
            model.add_le(&hgt_lo, 0);

            let mut dws = MipExpr::constant(0);
            for &i in &level {
                let eq_i = vars.bin(&mut model, &format!("eq_{i}"));
                let dw_i = vars.bin(&mut model, &format!("dw_{i}"));
                let sw_i = vars.bin(&mut model, &format!("sw_{i}"));
                dws.add_term(dw_i, 1);
                seed_win_cols.push(sw_i);
                model.add_le(&sum2(term(dw_i, 1), &term(eq_i, -1), 1), 0);
                model.add_le(&sum2(term(dw_i, 1), &term(hgt_d, 1), 1), 1);
                model.add_le(&sum2(term(sw_i, 1), &term(dw_i, -1), 1), 0);
                if with_conf {
                    let cexeq_i = vars.bin(&mut model, &format!("cexeq_{i}"));
                    model.add_le(&sum2(term(cexeq_i, 1), &term(dw_i, -1), 1), 0);
                    conf_equals(&mut model, i, cexeq_i);
                    pooled.push(i);
                    if s.h2h_w[i * MAX_TEAMS + team] == 0 {
                        conf_at_least_cond(
                            &mut model,
                            i,
                            &term(sw_i, 1),
                            1,
                            &MipExpr::constant(0),
                            false,
                        );
                    }
                }
            }
            model.add_le(&dws, 1);
            for &j in &level {
                let eq_j = vars.bin(&mut model, &format!("eq_{j}"));
                let mut cov = dws.clone();
                cov.add_term(hgt_d, 1);
                cov.add_term(eq_j, -1);
                model.add_ge(&cov, 0);
            }
            add_div_order_clinch(
                &mut model,
                &mut vars,
                &format!("d{d}"),
                &level,
                &level,
                "dw_",
                "eq_",
                None,
            );
        }

        if with_conf {
            for &i in &pooled {
                let d = idx.div_of[i];
                let sw_i = vars.bin(&mut model, &format!("sw_{i}"));
                if beat_only(team, i) {
                    let mut p1 = MipExpr::var(sw_i, 1);
                    let mut p2 = MipExpr::var(sw_i, 1);
                    let mut r1 = MipExpr::constant(0);
                    let mut r2 = MipExpr::constant(0);
                    for &z in &pooled {
                        if idx.div_of[z] == d {
                            continue;
                        }
                        let dw_z = vars.bin(&mut model, &format!("dw_{z}"));
                        let cexeq_z = vars.bin(&mut model, &format!("cexeq_{z}"));
                        if !beat_only(team, z) {
                            p1.add_term(dw_z, -1);
                            r1.add_term(cexeq_z, 1);
                        }
                        if !(beat_only(z, i) && !open_between(z, i)) {
                            p2.add_term(dw_z, -1);
                            r2.add_term(cexeq_z, 1);
                        }
                    }
                    model.add_le(&p1, 0);
                    model.add_le(&p2, 0);
                    conf_at_least_cond(&mut model, i, &term(sw_i, 1), 1, &r1, true);
                    conf_at_least_cond(&mut model, i, &term(sw_i, 1), 1, &r2, true);
                } else if s.h2h_w[i * MAX_TEAMS + team] == 0 {
                    let cm = idx.scheduled_opp_mask[team] & idx.scheduled_opp_mask[i];
                    let ct = common_rec(team, cm);
                    let ci = common_rec(i, cm);
                    if ct.1 >= 8 && ci.1 >= 8 {
                        let cgt_i = vars.bin(&mut model, &format!("cgt_{i}"));
                        conf_at_least_cond(
                            &mut model,
                            i,
                            &term(cgt_i, 1),
                            1,
                            &MipExpr::constant(0),
                            true,
                        );
                        let big_com = ci.1 * ct.1 + 10;
                        let mut e = MipExpr::constant(0);
                        e.add_scaled(&ci.2, ct.1);
                        e.add_scaled(&ct.2, -ci.1);
                        e.add_term(sw_i, -big_com);
                        e.add_term(cgt_i, big_com);
                        for &z in &pooled {
                            if idx.div_of[z] != d {
                                e.add_term(vars.bin(&mut model, &format!("cexeq_{z}")), big_com);
                            }
                        }
                        model.add_ge(&e, ct.0 * ci.1 - ci.0 * ct.1 - big_com);
                    }
                    add_sov_row_clinch(&mut model, &mut vars, "sw", i, sw_i, None, &pooled, d);
                }
            }
        }

        let mut miss_top = MipExpr::var(hgt_own, 1);
        miss_top.add_term(ob, 1);
        for &i in &can_count {
            if idx.div_of[i] != own_div {
                miss_top.add_term(vars.bin(&mut model, &format!("gt_{i}")), 1);
            }
        }
        for &sw_col in &seed_win_cols {
            miss_top.add_term(sw_col, 1);
        }
        model.add_ge(&miss_top, 1);
    } else {
        // Playoffs clinchModel
        if own_can.is_empty() {
            return Some(BuiltModel::Impossible);
        }
        model.add_ge(&sum2(term(hgt_own, 1), &term(ob, 1), 1), 1);

        let shld = vars.bin(&mut model, "shld");
        let mut sum_own2 = MipExpr::constant(0);
        for &r in &own_level {
            let ownwc_r = vars.bin(&mut model, &format!("ownwc_{r}"));
            let own2_r = vars.bin(&mut model, &format!("own2_{r}"));
            let odw_r = vars.bin(&mut model, &format!("odw_{r}"));
            let eq_r = vars.bin(&mut model, &format!("eq_{r}"));
            sum_own2.add_term(own2_r, 1);
            let mut def = MipExpr::var(ownwc_r, 1);
            def.add_term(odw_r, 1);
            def.add_term(eq_r, -1);
            model.add_eq(&def, 0);
            model.add_le(&sum2(term(own2_r, 1), &term(ownwc_r, -1), 1), 0);
            model.add_le(&sum2(term(own2_r, 1), &term(hgt_own, 1), 1), 1);
        }
        model.add_le(&sum_own2, 1);
        if own_level.len() >= 2 {
            let mut lvl = Vec::with_capacity(1 + own_level.len());
            lvl.push(team);
            lvl.extend_from_slice(&own_level);
            let ea = term(hgt_own, -1);
            add_div_order_clinch(
                &mut model,
                &mut vars,
                "do2",
                &lvl,
                &own_level,
                "own2_",
                "ownwc_",
                Some((&ea, 0)),
            );
        }

        let mut sh1a = MipExpr::var(shld, 1);
        sh1a.add_term(ob, -1);
        sh1a.add_term(hgt_own, -1);
        model.add_ge(&sh1a, -1);
        let mut sh1b = MipExpr::var(shld, 1);
        sh1b.add_term(ob, -1);
        sh1b.add_term(hgt_own, 1);
        model.add_le(&sh1b, 1);
        let mut sh0a = MipExpr::var(shld, 1);
        sh0a.add_scaled(&sum_own2, -1);
        sh0a.add_term(hgt_own, 1);
        model.add_ge(&sh0a, 0);
        let mut sh0b = MipExpr::var(shld, 1);
        sh0b.add_scaled(&sum_own2, -1);
        sh0b.add_term(hgt_own, -1);
        model.add_le(&sh0b, 0);

        for &i in &can_count {
            let cnt_i = vars.bin(&mut model, &format!("cnt_{i}"));
            let gt_i = vars.bin(&mut model, &format!("gt_{i}"));
            model.add_ge(&sum2(term(cnt_i, 1), &term(gt_i, -1), 1), 0);
            if !level_capable.contains(&i) {
                model.add_le(&sum2(term(cnt_i, 1), &term(gt_i, -1), 1), 0);
            } else if idx.div_of[i] == own_div {
                let eq_i = vars.bin(&mut model, &format!("eq_{i}"));
                let odw_i = vars.bin(&mut model, &format!("odw_{i}"));
                let mut ceq = MipExpr::var(cnt_i, 1);
                ceq.add_term(gt_i, -1);
                ceq.add_term(eq_i, -1);
                model.add_le(&ceq, 0);
                let mut csh = MipExpr::var(cnt_i, 1);
                csh.add_term(gt_i, -1);
                csh.add_term(odw_i, -1);
                csh.add_term(shld, -1);
                model.add_le(&csh, 0);
            }
        }

        let mut w_vars = MipExpr::constant(0);
        for &d in divisions {
            let in_d: Vec<usize> = can_count
                .iter()
                .copied()
                .filter(|&i| idx.div_of[i] == d)
                .collect();
            if in_d.is_empty() {
                continue;
            }
            let w_d = vars.bin(&mut model, &format!("w_{d}"));
            w_vars.add_term(w_d, 1);
            for &i in &in_d {
                let cnt_i = vars.bin(&mut model, &format!("cnt_{i}"));
                model.add_ge(&sum2(term(w_d, 1), &term(cnt_i, -1), 1), 0);
            }
        }
        let mut miss_wc = MipExpr::constant(0);
        miss_wc.add_scaled(&w_vars, -1);
        for &i in &can_count {
            miss_wc.add_term(vars.bin(&mut model, &format!("cnt_{i}")), 1);
        }
        model.add_ge(&miss_wc, rules.wild_cards as i64);

        let with_conf = t_conf_den > 0 && level_capable.iter().all(|&i| conf_all(i) > 0);
        let mut pooled: Vec<usize> = Vec::new();
        for &d in divisions {
            if d == own_div {
                continue;
            }
            let level: Vec<usize> = level_capable
                .iter()
                .copied()
                .filter(|&i| idx.div_of[i] == d)
                .collect();
            if level.is_empty() {
                continue;
            }
            let in_d: Vec<usize> = can_count
                .iter()
                .copied()
                .filter(|&i| idx.div_of[i] == d)
                .collect();
            let hgt_d = vars.bin(&mut model, &format!("hgt_{d}"));
            let mut hgt_lo = MipExpr::var(hgt_d, 1);
            for &i in &in_d {
                let gt_i = vars.bin(&mut model, &format!("gt_{i}"));
                hgt_lo.add_term(gt_i, -1);
                model.add_ge(&sum2(term(hgt_d, 1), &term(gt_i, -1), 1), 0);
            }
            model.add_le(&hgt_lo, 0);

            let mut dws = MipExpr::constant(0);
            for &i in &level {
                let eq_i = vars.bin(&mut model, &format!("eq_{i}"));
                let gt_i = vars.bin(&mut model, &format!("gt_{i}"));
                let cnt_i = vars.bin(&mut model, &format!("cnt_{i}"));
                let dw_i = vars.bin(&mut model, &format!("dw_{i}"));
                let pool_i = vars.bin(&mut model, &format!("pool_{i}"));
                let wc_i = vars.bin(&mut model, &format!("wc_{i}"));
                dws.add_term(dw_i, 1);

                model.add_le(&sum2(term(dw_i, 1), &term(eq_i, -1), 1), 0);
                model.add_le(&sum2(term(dw_i, 1), &term(hgt_d, 1), 1), 1);
                let mut p_def = MipExpr::var(pool_i, 1);
                p_def.add_term(dw_i, 1);
                p_def.add_term(eq_i, -1);
                model.add_eq(&p_def, 0);
                model.add_le(&sum2(term(wc_i, 1), &term(pool_i, -1), 1), 0);
                let mut ccap = MipExpr::var(cnt_i, 1);
                ccap.add_term(gt_i, -1);
                ccap.add_term(dw_i, -1);
                ccap.add_term(wc_i, -1);
                model.add_le(&ccap, 0);
                model.add_ge(&sum2(term(cnt_i, 1), &term(dw_i, -1), 1), 0);

                if !with_conf {
                    continue;
                }
                let cexeq_i = vars.bin(&mut model, &format!("cexeq_{i}"));
                model.add_le(&sum2(term(cexeq_i, 1), &term(pool_i, -1), 1), 0);
                conf_equals(&mut model, i, cexeq_i);
                pooled.push(i);
                if s.h2h_w[i * MAX_TEAMS + team] == 0 {
                    conf_at_least_cond(&mut model, i, &term(wc_i, 1), 1, &term(shld, 1), false);
                }
            }
            model.add_le(&dws, 1);
            for &j in &level {
                let eq_j = vars.bin(&mut model, &format!("eq_{j}"));
                let mut cov = dws.clone();
                cov.add_term(hgt_d, 1);
                cov.add_term(eq_j, -1);
                model.add_ge(&cov, 0);
            }
            add_div_order_clinch(
                &mut model,
                &mut vars,
                &format!("d{d}"),
                &level,
                &level,
                "dw_",
                "eq_",
                None,
            );
        }

        if with_conf {
            let mut lasts = MipExpr::constant(0);
            for &i in &pooled {
                let wc_i = vars.bin(&mut model, &format!("wc_{i}"));
                let pool_i = vars.bin(&mut model, &format!("pool_{i}"));
                let cexeq_i = vars.bin(&mut model, &format!("cexeq_{i}"));
                let last_i = vars.bin(&mut model, &format!("last_{i}"));
                let unp_i = vars.bin(&mut model, &format!("unp_{i}"));
                let ucexeq_i = vars.bin(&mut model, &format!("ucexeq_{i}"));
                lasts.add_term(last_i, 1);
                model.add_le(&sum2(term(last_i, 1), &term(wc_i, -1), 1), 0);
                let mut unp_def = MipExpr::var(unp_i, 1);
                unp_def.add_term(wc_i, 1);
                unp_def.add_term(pool_i, -1);
                model.add_eq(&unp_def, 0);
                model.add_le(&sum2(term(ucexeq_i, 1), &term(unp_i, -1), 1), 0);
                model.add_le(&sum2(term(ucexeq_i, 1), &term(cexeq_i, -1), 1), 0);
            }
            if !pooled.is_empty() {
                model.add_le(&lasts, 1);
                for &i in &pooled {
                    let wc_i = vars.bin(&mut model, &format!("wc_{i}"));
                    model.add_ge(&sum2(lasts.clone(), &term(wc_i, -1), 1), 0);
                }
            }
            for &i in &pooled {
                let d = idx.div_of[i];
                let wc_i = vars.bin(&mut model, &format!("wc_{i}"));
                let last_i = vars.bin(&mut model, &format!("last_{i}"));
                if beat_only(team, i) {
                    let mut p1 = sum2(term(wc_i, 1), &term(shld, -1), 1);
                    let mut p2 = sum2(term(wc_i, 1), &term(shld, -1), 1);
                    let mut r1 = term(shld, 1);
                    let mut r2 = term(shld, 1);
                    let mut lp1 = sum2(term(last_i, 1), &term(shld, -1), 1);
                    let mut lp2 = sum2(term(last_i, 1), &term(shld, -1), 1);
                    let mut lr1 = term(shld, 1);
                    let mut lr2 = term(shld, 1);
                    for &z in &pooled {
                        if idx.div_of[z] == d {
                            continue;
                        }
                        let pool_z = vars.bin(&mut model, &format!("pool_{z}"));
                        let cexeq_z = vars.bin(&mut model, &format!("cexeq_{z}"));
                        let unp_z = vars.bin(&mut model, &format!("unp_{z}"));
                        let ucexeq_z = vars.bin(&mut model, &format!("ucexeq_{z}"));
                        if !beat_only(team, z) {
                            p1.add_term(pool_z, -1);
                            r1.add_term(cexeq_z, 1);
                            lp1.add_term(unp_z, -1);
                            lr1.add_term(ucexeq_z, 1);
                        }
                        if !(beat_only(z, i) && !open_between(z, i)) {
                            p2.add_term(pool_z, -1);
                            r2.add_term(cexeq_z, 1);
                            lp2.add_term(unp_z, -1);
                            lr2.add_term(ucexeq_z, 1);
                        }
                    }
                    model.add_le(&p1, 0);
                    model.add_le(&p2, 0);
                    conf_at_least_cond(&mut model, i, &term(wc_i, 1), 1, &r1, true);
                    conf_at_least_cond(&mut model, i, &term(wc_i, 1), 1, &r2, true);
                    model.add_le(&lp1, 0);
                    model.add_le(&lp2, 0);
                    conf_at_least_cond(&mut model, i, &term(last_i, 1), 1, &lr1, true);
                    conf_at_least_cond(&mut model, i, &term(last_i, 1), 1, &lr2, true);
                } else if s.h2h_w[i * MAX_TEAMS + team] == 0 {
                    let cm = idx.scheduled_opp_mask[team] & idx.scheduled_opp_mask[i];
                    let ct = common_rec(team, cm);
                    let ci = common_rec(i, cm);
                    if ct.1 >= 8 && ci.1 >= 8 {
                        let cgt_i = vars.bin(&mut model, &format!("cgt_{i}"));
                        conf_at_least_cond(
                            &mut model,
                            i,
                            &term(cgt_i, 1),
                            1,
                            &MipExpr::constant(0),
                            true,
                        );
                        let big_com = ci.1 * ct.1 + 10;
                        let mut e1 = MipExpr::constant(0);
                        e1.add_scaled(&ci.2, ct.1);
                        e1.add_scaled(&ct.2, -ci.1);
                        e1.add_term(wc_i, -big_com);
                        e1.add_term(shld, big_com);
                        e1.add_term(cgt_i, big_com);
                        let mut e2 = MipExpr::constant(0);
                        e2.add_scaled(&ci.2, ct.1);
                        e2.add_scaled(&ct.2, -ci.1);
                        e2.add_term(last_i, -big_com);
                        e2.add_term(shld, big_com);
                        e2.add_term(cgt_i, big_com);
                        for &z in &pooled {
                            if idx.div_of[z] != d {
                                e1.add_term(vars.bin(&mut model, &format!("cexeq_{z}")), big_com);
                                e2.add_term(vars.bin(&mut model, &format!("ucexeq_{z}")), big_com);
                            }
                        }
                        let rhs = ct.0 * ci.1 - ci.0 * ct.1 - big_com;
                        model.add_ge(&e1, rhs);
                        model.add_ge(&e2, rhs);
                    }
                    add_sov_row_clinch(&mut model, &mut vars, "wc", i, wc_i, Some(shld), &pooled, d);
                }
            }
        }
    }

    Some(BuiltModel::Model {
        model,
        state_after_team: s,
        games,
        h_cols,
        a_cols,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn solve_oneshot_milp(
    idx: &SeasonIndex,
    base: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    cube: &[u8],
    phase: OneshotPhase,
    deadline: Option<Instant>,
) -> OneshotAnswer {
    solve_oneshot_inner(
        idx, base, rules, team, target, want_make, week_games, cube, phase, deadline, true,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn solve_oneshot_explore(
    idx: &SeasonIndex,
    base: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    cube: &[u8],
    phase: OneshotPhase,
    deadline: Option<Instant>,
) -> OneshotAnswer {
    solve_oneshot_inner(
        idx, base, rules, team, target, want_make, week_games, cube, phase, deadline, false,
    )
}

#[allow(clippy::too_many_arguments)]
fn try_polish_mip_candidate(
    idx: &SeasonIndex,
    filled: &mut SeasonState,
    state_after_team: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    cube: &[u8],
) -> bool {
    let mut allowed_mask = vec![MASK_ANY; idx.game_ids.len()];
    for g in 0..idx.game_ids.len() {
        if state_after_team.result[g] != Outcome::Unplayed {
            allowed_mask[g] = 0;
        }
    }
    for (v, &wg) in week_games.iter().enumerate() {
        if allowed_mask[wg] != 0 {
            allowed_mask[wg] &= cube[v] & MASK_ANY;
        }
    }
    let modifiable: Vec<usize> = (0..idx.game_ids.len())
        .filter(|&g| allowed_count(allowed_mask[g]) > 1)
        .collect();
    if modifiable.is_empty() {
        return false;
    }

    let out_bit = |out: Outcome| -> u8 {
        match out {
            Outcome::HomeWin => MASK_HOME,
            Outcome::AwayWin => MASK_AWAY,
            Outcome::Tie => MASK_TIE,
            Outcome::Unplayed => 0,
        }
    };

    // 1. Exact 1-flip neighborhood over all modifiable open games (~0.2ms).
    for &g in &modifiable {
        let m = allowed_mask[g];
        let prev = filled.result[g];
        filled.unapply(idx, g);
        for out in [Outcome::HomeWin, Outcome::AwayWin, Outcome::Tie] {
            if out == prev || (m & out_bit(out)) == 0 {
                continue;
            }
            filled.apply(idx, g, out, None);
            if verify_completion(idx, filled, rules, team, target, want_make, false, None) {
                return true;
            }
            filled.unapply(idx, g);
        }
        filled.apply(idx, g, prev, None);
    }

    // 2. Greedy multi-step tie-drain + SOV polish (~0.8ms): collapse 3+-way ties on `team`'s record
    //    into pairwise ties (or strict point wins) and boost `team`'s SOV vs tied rivals!
    let conf = idx.conf_of[team];
    let g_t = i64::from(idx.scheduled_games_count[team]).max(1);
    let score_state = |st: &SeasonState| -> i64 {
        let t_pts = st.pct_num(team);
        let mut sc = 0i64;
        let mut sov_t = 0i64;
        for o in standings_core::ClubSet(st.beaten_mask[team]).iter() {
            sov_t += i64::from(st.h2h_w[team * MAX_TEAMS + o]) * st.pct_num(o);
        }
        let mut tied_rivals = 0u64;
        for r in idx.conf_teams[conf].iter() {
            if r == team {
                continue;
            }
            let g_r = i64::from(idx.scheduled_games_count[r]).max(1);
            let d = st.pct_num(r) * g_t - t_pts * g_r;
            if want_make {
                if d > 0 {
                    sc -= 10_000 + 200 * d;
                } else if d == 0 {
                    sc -= 1_200;
                    tied_rivals |= 1u64 << r;
                }
            } else if d < 0 {
                sc -= 200 * (-d);
            } else if d > 0 {
                sc += 1_500;
            }
        }
        if want_make && tied_rivals != 0 {
            let mut worst_sov_gap = i64::MAX;
            for r in standings_core::ClubSet(tied_rivals).iter() {
                let mut sov_r = 0i64;
                for o in standings_core::ClubSet(st.beaten_mask[r]).iter() {
                    sov_r += i64::from(st.h2h_w[r * MAX_TEAMS + o]) * st.pct_num(o);
                }
                worst_sov_gap = worst_sov_gap.min(sov_t - sov_r);
            }
            sc += 15 * worst_sov_gap;
        }
        sc
    };

    let mut cur_sc = score_state(filled);
    for _step in 0..10 {
        let mut best: Option<(usize, Outcome, i64)> = None;
        for &g in &modifiable {
            let m = allowed_mask[g];
            let prev = filled.result[g];
            filled.unapply(idx, g);
            for out in [Outcome::HomeWin, Outcome::AwayWin, Outcome::Tie] {
                if out == prev || (m & out_bit(out)) == 0 {
                    continue;
                }
                filled.apply(idx, g, out, None);
                if verify_completion(idx, filled, rules, team, target, want_make, false, None) {
                    return true;
                }
                let s_val = score_state(filled);
                filled.unapply(idx, g);
                if s_val > cur_sc && best.is_none_or(|(_, _, b)| s_val > b) {
                    best = Some((g, out, s_val));
                }
            }
            filled.apply(idx, g, prev, None);
        }
        let Some((bg, bout, bsc)) = best else {
            break;
        };
        filled.unapply(idx, bg);
        filled.apply(idx, bg, bout, None);
        cur_sc = bsc;
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn solve_oneshot_inner(
    idx: &SeasonIndex,
    base: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    cube: &[u8],
    phase: OneshotPhase,
    deadline: Option<Instant>,
    confirm_presolve_off: bool,
) -> OneshotAnswer {
    if !highs_available() {
        return OneshotAnswer::Unknown;
    }
    if want_make && target != ClinchTarget::TopSeed && target != ClinchTarget::Playoffs {
        return OneshotAnswer::Unknown;
    }

    let Some((s, two_bit)) = prepare_cube_state(idx, base, team, want_make, week_games, cube) else {
        return OneshotAnswer::Unsat { used_sov: false };
    };

    let tiers: &[(bool, bool)] = if want_make {
        if !confirm_presolve_off {
            match phase {
                OneshotPhase::Base => &[(true, false)],
                OneshotPhase::Sov => {
                    if target == ClinchTarget::TopSeed {
                        &[(false, true), (true, true)]
                    } else {
                        &[(true, true)]
                    }
                }
                OneshotPhase::ConfirmSov | OneshotPhase::All => &[(true, false), (true, true)],
            }
        } else {
            match phase {
                OneshotPhase::Base => &[(false, false), (true, false)],
                OneshotPhase::Sov => &[(false, true), (true, true)],
                OneshotPhase::ConfirmSov => {
                    let rem_open = s
                        .result
                        .iter()
                        .filter(|&&r| r == Outcome::Unplayed)
                        .count();
                    let short_probe = deadline.is_some_and(|dl| {
                        dl.saturating_duration_since(Instant::now()) <= Duration::from_millis(300)
                    });
                    if rem_open <= 50 {
                        &[(true, true)]
                    } else if target != ClinchTarget::TopSeed {
                        &[(true, false), (true, true)]
                    } else if short_probe {
                        &[(false, true)]
                    } else {
                        &[(false, true), (true, true)]
                    }
                }
                OneshotPhase::All => &[(false, false), (true, false), (false, true), (true, true)],
            }
        }
    } else {
        match phase {
            OneshotPhase::Sov => return OneshotAnswer::Unknown,
            OneshotPhase::Base | OneshotPhase::ConfirmSov | OneshotPhase::All => &[(true, false)],
        }
    };

    let mut sol_buf = Vec::new();
    for (tier_idx, &(full, sov)) in tiers.iter().enumerate() {
        let is_last_tier = tier_idx + 1 == tiers.len();
        let now = Instant::now();
        let rem_secs = match deadline {
            Some(dl) => {
                if now >= dl {
                    return OneshotAnswer::Unknown;
                }
                (dl - now).as_secs_f64()
            }
            None => 10.0,
        };
        if rem_secs < 0.03 {
            return OneshotAnswer::Unknown;
        }
        let solve_secs = if confirm_presolve_off {
            if !is_last_tier {
                (rem_secs * 0.35).clamp(0.10, 0.80).min(rem_secs)
            } else {
                (rem_secs * 0.55).clamp(0.15, 3.5).min(rem_secs)
            }
        } else if !is_last_tier {
            (rem_secs * 0.45).clamp(0.08, 0.45).min(rem_secs)
        } else {
            rem_secs.min(4.5)
        };
        let grace_secs = if confirm_presolve_off {
            if !is_last_tier {
                solve_secs.min(rem_secs)
            } else {
                rem_secs.min(2.5)
            }
        } else {
            0.0
        };

        let built_opt = if want_make {
            build_elimination_model(
                idx,
                s.clone(),
                &two_bit,
                rules,
                team,
                target,
                full,
                sov,
                false,
            )
        } else {
            build_clinch_model(idx, s.clone(), &two_bit, rules, team, target)
        };
        let Some(built) = built_opt else {
            return OneshotAnswer::Unknown;
        };
        match built {
            BuiltModel::Impossible => {
                return OneshotAnswer::Unsat {
                    used_sov: sov || !want_make,
                };
            }
            BuiltModel::Model {
                mut model,
                state_after_team,
                games,
                h_cols,
                a_cols,
            } => {
                model.verify_presolve_off = confirm_presolve_off;
                model.verify_grace_secs = grace_secs;
                match model.solve(solve_secs, &mut sol_buf) {
                    HighsSolveResult::Infeasible => {
                        return OneshotAnswer::Unsat {
                            used_sov: sov || !want_make,
                        };
                    }
                    HighsSolveResult::Unknown => {
                        if want_make && full && !sov && tiers.iter().any(|&(_, sv)| sv) {
                            continue;
                        }
                        return OneshotAnswer::Unknown;
                    }
                    HighsSolveResult::Feasible => {
                        let mut cand = state_after_team;
                        for (k, &g) in games.iter().enumerate() {
                            let h_val = sol_buf[h_cols[k] as usize];
                            let a_val = sol_buf[a_cols[k] as usize];
                            let out = if h_val > 0.5 {
                                Outcome::HomeWin
                            } else if a_val > 0.5 {
                                Outcome::AwayWin
                            } else {
                                Outcome::Tie
                            };
                            cand.apply(idx, g, out, None);
                        }
                        // Fast check by filling any remaining unmodeled (out-of-conference / non-SOV) games!
                        let mut filled = cand.clone();
                        for (v, &wg) in week_games.iter().enumerate() {
                            if filled.result[wg] == Outcome::Unplayed {
                                filled.apply(idx, wg, single_mask_outcome(cube[v]), None);
                            }
                        }
                        for g in 0..idx.game_ids.len() {
                            if filled.result[g] == Outcome::Unplayed {
                                filled.apply(idx, g, Outcome::HomeWin, None);
                            }
                        }
                        if verify_completion(
                            idx,
                            &filled,
                            rules,
                            team,
                            target,
                            want_make,
                            false,
                            None,
                        ) || try_polish_mip_candidate(
                            idx,
                            &mut filled,
                            &s,
                            rules,
                            team,
                            target,
                            want_make,
                            week_games,
                            cube,
                        ) {
                            return OneshotAnswer::Sat(filled.result);
                        }
                        if !cand.result.contains(&Outcome::Unplayed) {
                            continue;
                        }
                        let fast_cap = Instant::now() + Duration::from_millis(12);
                        let fast_dl = Some(deadline.map_or(fast_cap, |d| d.min(fast_cap)));
                        match exact_combinatorial_search_game_only(
                            idx, &cand, rules, team, target, want_make, false, week_games, cube,
                            512, fast_dl,
                        ) {
                            Some((true, Some(w_res))) => return OneshotAnswer::Sat(w_res),
                            Some((false, _)) => continue,
                            _ => {}
                        }
                        let (st_ms, st_nodes) = if is_last_tier {
                            (75u64, 24_000usize)
                        } else {
                            (22u64, 8_000usize)
                        };
                        let st_cap = Instant::now() + Duration::from_millis(st_ms);
                        let st_dl = Some(deadline.map_or(st_cap, |d| d.min(st_cap)));
                        if let Some((true, Some(w_res))) = crate::status_search::status_first_search(
                            idx, &cand, rules, team, target, want_make, false, false, true,
                            week_games, cube, st_nodes, st_dl,
                        ) {
                            return OneshotAnswer::Sat(w_res);
                        }
                    }
                }
            }
        }
    }

    OneshotAnswer::Unknown
}
