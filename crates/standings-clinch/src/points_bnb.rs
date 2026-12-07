//! First-principles points-only dominance branch-and-bound (`problem.ts` + `solvers.ts`) and
//! solver-free exact combinatorial tiebreaker search (`exact.ts` / `reprove.ts`).
//!
//! Neither routine touches `pumpkin-core` or `HiGHS`, so any `Unsat` proved here is a pure
//! combinatorial proof (`by_solver = false`) and serves as the independent oracle in `reprove`.

use std::time::Instant;

use standings_core::{
    ClinchTarget, ClubSet, DecisionKind, MAX_TEAMS, Outcome, RulesModule, SeasonIndex, SeasonState,
    StepDecision, StepId, verify_completion,
};

use crate::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE, allowed_count};

/// Outcome of a points-only or exact combinatorial search:
/// - `Some((true, Some(witness)))`: a completion achieving the search goal exists.
/// - `Some((true, None))`: a witness exists under optimistic point bounds (`fixed_worst` non-empty).
/// - `Some((false, None))`: proved impossible — no completion can achieve the goal.
/// - `None`: hit `node_limit` or `deadline` before settling.
pub type ExactSearchOutcome = Option<(bool, Option<Vec<Outcome>>)>;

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
fn best_outcome_for_club(idx: &SeasonIndex, g: usize, club: usize, mask: u8, maximize: bool) -> Outcome {
    let is_home = idx.home[g] == club;
    let win_bit = if is_home { MASK_HOME } else { MASK_AWAY };
    let win_out = if is_home {
        Outcome::HomeWin
    } else {
        Outcome::AwayWin
    };
    let loss_bit = if is_home { MASK_AWAY } else { MASK_HOME };
    let loss_out = if is_home {
        Outcome::AwayWin
    } else {
        Outcome::HomeWin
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
fn max_points_for_club_in_mask(idx: &SeasonIndex, g: usize, club: usize, mask: u8) -> i64 {
    let is_home = idx.home[g] == club;
    let win_bit = if is_home { MASK_HOME } else { MASK_AWAY };
    if (mask & win_bit) != 0 {
        2
    } else if (mask & MASK_TIE) != 0 {
        1
    } else {
        0
    }
}

#[inline]
fn min_points_for_club_in_mask(idx: &SeasonIndex, g: usize, club: usize, mask: u8) -> i64 {
    let is_home = idx.home[g] == club;
    let loss_bit = if is_home { MASK_AWAY } else { MASK_HOME };
    if (mask & loss_bit) != 0 {
        0
    } else if (mask & MASK_TIE) != 0 {
        1
    } else {
        2
    }
}

#[inline]
fn home_points_bounds(mask: u8) -> (i64, i64, i64, i64) {
    let mut h_lo = 2i64;
    let mut h_hi = 0i64;
    let mut a_lo = 2i64;
    let mut a_hi = 0i64;
    if (mask & MASK_HOME) != 0 {
        h_lo = h_lo.min(2);
        h_hi = h_hi.max(2);
        a_lo = a_lo.min(0);
        a_hi = a_hi.max(0);
    }
    if (mask & MASK_AWAY) != 0 {
        h_lo = h_lo.min(0);
        h_hi = h_hi.max(0);
        a_lo = a_lo.min(2);
        a_hi = a_hi.max(2);
    }
    if (mask & MASK_TIE) != 0 {
        h_lo = h_lo.min(1);
        h_hi = h_hi.max(1);
        a_lo = a_lo.min(1);
        a_hi = a_hi.max(1);
    }
    (h_lo, h_hi, a_lo, a_hi)
}

#[inline]
fn dominant_home_points(mask: u8, favor_home: bool) -> i64 {
    if favor_home {
        if (mask & MASK_HOME) != 0 {
            2
        } else if (mask & MASK_TIE) != 0 {
            1
        } else {
            0
        }
    } else if (mask & MASK_AWAY) != 0 {
        0
    } else if (mask & MASK_TIE) != 0 {
        1
    } else {
        2
    }
}

/// Exact port of `problem.ts` + `solvers.ts` (`branchAndBound` + `allStayBelow`), generalized to
/// arbitrary per-game `cube` masks and returning a concrete `SeasonState` witness when `fixed_worst` is empty.
#[allow(clippy::too_many_arguments)]
pub fn points_branch_and_bound(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    wins_out: bool,
    ties_for_search: bool,
    week_games: &[usize],
    cube: &[u8],
    fixed_worst: Option<&[bool]>,
    node_limit: usize,
    deadline: Option<Instant>,
) -> ExactSearchOutcome {
    points_branch_and_bound_settled(
        idx,
        s,
        rules,
        team,
        target,
        want_make,
        wins_out,
        ties_for_search,
        None,
        week_games,
        cube,
        fixed_worst,
        node_limit,
        deadline,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn points_branch_and_bound_settled(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    wins_out: bool,
    ties_for_search: bool,
    level_settled: Option<&[i8; MAX_TEAMS]>,
    week_games: &[usize],
    cube: &[u8],
    fixed_worst: Option<&[bool]>,
    node_limit: usize,
    deadline: Option<Instant>,
) -> ExactSearchOutcome {
    points_branch_and_bound_with_status(
        idx,
        s,
        rules,
        team,
        target,
        want_make,
        wins_out,
        ties_for_search,
        level_settled,
        None,
        week_games,
        cube,
        fixed_worst,
        node_limit,
        deadline,
    )
}

const MAX_STACK_GAMES: usize = 640;

#[inline]
fn apply_pts_only(
    idx: &SeasonIndex,
    g: usize,
    out: Outcome,
    g_res: &mut [Outcome; MAX_STACK_GAMES],
    cur_pts: &mut [i64; MAX_TEAMS],
) {
    g_res[g] = out;
    let hp = match out {
        Outcome::HomeWin => 2,
        Outcome::Tie => 1,
        Outcome::AwayWin | Outcome::Unplayed => 0,
    };
    cur_pts[idx.home[g]] += hp;
    cur_pts[idx.away[g]] += 2 - hp;
}

#[allow(clippy::too_many_arguments)]
pub fn points_branch_and_bound_with_status(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    wins_out: bool,
    ties_for_search: bool,
    level_settled: Option<&[i8; MAX_TEAMS]>,
    status_of: Option<&[u8; MAX_TEAMS]>,
    week_games: &[usize],
    cube: &[u8],
    fixed_worst: Option<&[bool]>,
    node_limit: usize,
    deadline: Option<Instant>,
) -> ExactSearchOutcome {
    let n_games = idx.game_ids.len();
    assert!(n_games <= MAX_STACK_GAMES, "n_games ({n_games}) exceeds MAX_STACK_GAMES");
    let need_witness = fixed_worst.is_none() && status_of.is_none() && !ties_for_search;

    let mut allowed_mask = [MASK_ANY; MAX_STACK_GAMES];
    let mut g_res = [Outcome::Unplayed; MAX_STACK_GAMES];
    g_res[..n_games].copy_from_slice(&s.result);
    let mut cur_pts = [0i64; MAX_TEAMS];
    for c in 0..idx.n {
        cur_pts[c] = s.pct_num(c);
    }

    for (v, &wg) in week_games.iter().enumerate() {
        let m = cube[v] & MASK_ANY;
        if m == 0 {
            return Some((false, None));
        }
        if g_res[wg] != Outcome::Unplayed {
            let cur_bit = match g_res[wg] {
                Outcome::HomeWin => MASK_HOME,
                Outcome::AwayWin => MASK_AWAY,
                Outcome::Tie => MASK_TIE,
                Outcome::Unplayed => 0,
            };
            if (m & cur_bit) == 0 {
                return Some((false, None));
            }
            continue;
        }
        if allowed_count(m) == 1 {
            apply_pts_only(idx, wg, single_mask_outcome(m), &mut g_res, &mut cur_pts);
        } else {
            allowed_mask[wg] = m;
        }
    }

    // Fix `team`'s own remaining games by dominance (`make` or `wins_out` => maximize `team`, `miss` => minimize `team`).
    let max_team = want_make || wins_out;
    for &g in &idx.team_games[team] {
        if g_res[g] != Outcome::Unplayed {
            continue;
        }
        let out = best_outcome_for_club(idx, g, team, allowed_mask[g], max_team);
        apply_pts_only(idx, g, out, &mut g_res, &mut cur_pts);
    }

    let team_games = i64::from(idx.scheduled_games_count[team]);
    if team_games == 0 {
        let mut work = s.clone();
        for g in 0..n_games {
            if work.result[g] == Outcome::Unplayed && g_res[g] != Outcome::Unplayed {
                work.apply(idx, g, g_res[g], None);
            }
        }
        let ok = verify_completion(idx, &work, rules, team, target, want_make, false, None);
        return Some((ok, if ok && need_witness { Some(work.result) } else { None }));
    }
    let team_points = cur_pts[team];
    let miss = !want_make;
    let level_counts = miss == ties_for_search;
    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];

    // Identify contenders that can reach `team`'s winning percentage.
    let mut contenders = [0usize; MAX_TEAMS];
    let mut k_len = 0usize;
    let mut c_level_counts = [false; MAX_TEAMS];
    let mut c_forced = [false; MAX_TEAMS];
    let mut local = [-1i32; MAX_TEAMS];
    let mut worst_pts = [0i64; MAX_TEAMS];
    for i in idx.conf_teams[conf].iter() {
        if i == team || (target == ClinchTarget::Division && idx.div_of[i] != own_div) {
            continue;
        }
        let mut max_gain = 0i64;
        for &g in &idx.team_games[i] {
            if g_res[g] != Outcome::Unplayed {
                continue;
            }
            if fixed_worst.is_some_and(|fw| fw[g]) {
                worst_pts[i] += if want_make {
                    max_points_for_club_in_mask(idx, g, i, allowed_mask[g])
                } else {
                    min_points_for_club_in_mask(idx, g, i, allowed_mask[g])
                };
            } else {
                max_gain += max_points_for_club_in_mask(idx, g, i, allowed_mask[g]);
            }
        }
        let lhs = (cur_pts[i] + worst_pts[i] + max_gain) * team_games;
        let rhs = team_points * i64::from(idx.scheduled_games_count[i]);
        let level_here = match level_settled.map(|ls| ls[i]).unwrap_or(0) {
            1 => true,
            -1 => false,
            _ => level_counts,
        };
        let st = status_of.map_or(7u8, |so| so[i]);
        let can = (st & 1) != 0 || ((st & 2) != 0 && level_here);
        let must = (st & 4) == 0 && ((st & 2) == 0 || level_here);
        if !can {
            continue;
        }
        let reaches = must || if level_here { lhs >= rhs } else { lhs > rhs };
        if reaches {
            let k = k_len;
            local[i] = k as i32;
            c_level_counts[k] = level_here;
            c_forced[k] = must;
            contenders[k] = i;
            k_len += 1;
        }
    }

    // Fix all open non-fixed_worst games that do NOT have two contender endpoints, and collect contender-vs-contender games.
    let mut branch = [(0usize, 0usize, 0usize, 0u8); MAX_STACK_GAMES];
    let mut m_len = 0usize;
    for g in 0..n_games {
        if g_res[g] != Outcome::Unplayed {
            continue;
        }
        if fixed_worst.is_some_and(|fw| fw[g]) {
            continue;
        }
        let h = idx.home[g];
        let a = idx.away[g];
        let kh = local[h];
        let ka = local[a];
        let m = allowed_mask[g];
        if kh >= 0 && ka >= 0 {
            branch[m_len] = (kh as usize, ka as usize, g, m);
            m_len += 1;
        } else if kh >= 0 {
            let out = best_outcome_for_club(idx, g, h, m, miss);
            apply_pts_only(idx, g, out, &mut g_res, &mut cur_pts);
        } else if ka >= 0 {
            let out = best_outcome_for_club(idx, g, a, m, miss);
            apply_pts_only(idx, g, out, &mut g_res, &mut cur_pts);
        } else if need_witness {
            g_res[g] = single_mask_outcome(m);
        }
    }

    let mut div_ids = [0usize; MAX_TEAMS];
    let mut num_divs = 0usize;
    let mut c_div = [0usize; MAX_TEAMS];
    let mut c_rival = [false; MAX_TEAMS];
    let mut c_games = [0i64; MAX_TEAMS];
    let mut base_pts = [0i64; MAX_TEAMS];
    for (k, &c) in contenders[..k_len].iter().enumerate() {
        let d = idx.div_of[c];
        let d_pos = match div_ids[..num_divs].iter().position(|&x| x == d) {
            Some(pos) => pos,
            None => {
                div_ids[num_divs] = d;
                num_divs += 1;
                num_divs - 1
            }
        };
        c_div[k] = d_pos;
        c_rival[k] = d == own_div;
        c_games[k] = i64::from(idx.scheduled_games_count[c]);
        base_pts[k] = cur_pts[c] + worst_pts[c];
        if c_forced[k] && team_games > 0 {
            base_pts[k] = base_pts[k].max((team_points * c_games[k]).div_euclid(team_games) + 1);
        }
    }
    let wild_cards = rules.wild_cards as i32;

    let counts = |k: usize, pts: i64| -> bool {
        let lhs = pts * team_games;
        let rhs = team_points * c_games[k];
        if c_level_counts[k] {
            lhs >= rhs
        } else {
            lhs > rhs
        }
    };

    let goal = |y: &[bool]| -> bool {
        let mut rivals = 0i32;
        let mut total = 0i32;
        let mut per_div = [0i32; 8];
        for k in 0..k_len {
            if !y[k] {
                continue;
            }
            total += 1;
            per_div[c_div[k]] += 1;
            if c_rival[k] {
                rivals += 1;
            }
        }
        let mut above_wc = total;
        for &n in &per_div[..num_divs] {
            if n > 0 {
                above_wc -= 1;
            }
        }
        if miss {
            match target {
                ClinchTarget::Division => rivals > 0,
                ClinchTarget::TopSeed => total > 0,
                ClinchTarget::Playoffs => rivals > 0 && above_wc >= wild_cards,
            }
        } else {
            match target {
                ClinchTarget::Division => rivals == 0,
                ClinchTarget::TopSeed => total == 0,
                ClinchTarget::Playoffs => rivals == 0 || above_wc <= wild_cards - 1,
            }
        }
    };

    // Fast Schwartz (1966) max-flow shortcut for `make` on `Division` and `TopSeed` whenever no game forbids `Tie` while allowing both wins.
    let mut chosen_hp = [0i64; MAX_STACK_GAMES];
    let no_tie_hole = branch[..m_len]
        .iter()
        .all(|&(_, _, _, m)| m != (MASK_HOME | MASK_AWAY));
    if !miss && target != ClinchTarget::Playoffs && no_tie_hole {
        if solve_all_stay_below_flow(
            k_len,
            &base_pts,
            &c_games,
            team_points,
            team_games,
            &c_level_counts,
            &branch[..m_len],
            &mut chosen_hp,
        ) {
            if need_witness {
                for (b_idx, &(_, _, g, _)) in branch[..m_len].iter().enumerate() {
                    g_res[g] = Outcome::from_home_points(chosen_hp[b_idx] as u8);
                }
                return Some((true, Some(g_res[..n_games].to_vec())));
            }
            return Some((true, None));
        }
        return Some((false, None));
    }

    // General dominance branch-and-bound (`solvers.ts:branchAndBound`).
    let mut p = base_pts;
    let mut min_rem = [0i64; MAX_TEAMS];
    let mut max_rem = [0i64; MAX_TEAMS];
    let mut left_cnt = [0i32; MAX_TEAMS];
    let mut b_bounds = [(0i64, 0i64, 0i64, 0i64); MAX_STACK_GAMES];
    for (b_idx, &(kh, ka, _, m)) in branch[..m_len].iter().enumerate() {
        let bnd = home_points_bounds(m);
        min_rem[kh] += bnd.0;
        max_rem[kh] += bnd.1;
        min_rem[ka] += bnd.2;
        max_rem[ka] += bnd.3;
        left_cnt[kh] += 1;
        left_cnt[ka] += 1;
        b_bounds[b_idx] = bnd;
    }

    let mut done = [false; MAX_STACK_GAMES];
    let mut fixed_stack = [(0usize, 0i64); MAX_STACK_GAMES];
    let mut stack_len = 0usize;
    let mut nodes = 0usize;
    let mut gave_up = false;

    #[allow(clippy::too_many_arguments)]
    fn rec(
        k_len: usize,
        miss: bool,
        branch: &[(usize, usize, usize, u8)],
        b_bounds: &[(i64, i64, i64, i64)],
        counts: &dyn Fn(usize, i64) -> bool,
        goal: &dyn Fn(&[bool]) -> bool,
        p: &mut [i64; MAX_TEAMS],
        min_rem: &mut [i64; MAX_TEAMS],
        max_rem: &mut [i64; MAX_TEAMS],
        left_cnt: &mut [i32; MAX_TEAMS],
        done: &mut [bool],
        chosen_hp: &mut [i64],
        fixed_stack: &mut [(usize, i64); MAX_STACK_GAMES],
        stack_len: &mut usize,
        nodes: &mut usize,
        gave_up: &mut bool,
        node_limit: usize,
        deadline: Option<Instant>,
    ) -> bool {
        if *gave_up {
            return false;
        }
        *nodes += 1;
        if *nodes > node_limit
            || ((*nodes & 511) == 0 && deadline.is_some_and(|dl| Instant::now() >= dl))
        {
            *gave_up = true;
            return false;
        }

        let mark = *stack_len;
        let mut y_lo = [false; MAX_TEAMS];
        let mut y_hi = [false; MAX_TEAMS];

        loop {
            for k in 0..k_len {
                y_lo[k] = counts(k, p[k] + min_rem[k]);
                y_hi[k] = counts(k, p[k] + max_rem[k]);
            }
            if !goal(if miss { &y_hi[..k_len] } else { &y_lo[..k_len] }) {
                undo_fixed(branch, b_bounds, p, min_rem, max_rem, left_cnt, done, fixed_stack, stack_len, mark);
                return false;
            }
            if goal(if miss { &y_lo[..k_len] } else { &y_hi[..k_len] }) {
                // Any valid assignment to the still-open branching games is a witness!
                for b in 0..branch.len() {
                    if !done[b] {
                        chosen_hp[b] = dominant_home_points(branch[b].3, true);
                    }
                }
                undo_fixed(branch, b_bounds, p, min_rem, max_rem, left_cnt, done, fixed_stack, stack_len, mark);
                return true;
            }

            let mut changed = false;
            for b in 0..branch.len() {
                if done[b] {
                    continue;
                }
                let (kh, ka, _, m) = branch[b];
                let h_open = y_lo[kh] != y_hi[kh];
                let a_open = y_lo[ka] != y_hi[ka];
                if h_open && a_open {
                    continue;
                }
                let favor_home = if h_open {
                    miss
                } else if a_open {
                    !miss
                } else {
                    true
                };
                let dh = dominant_home_points(m, favor_home);
                let bnd = b_bounds[b];
                done[b] = true;
                chosen_hp[b] = dh;
                left_cnt[kh] -= 1;
                left_cnt[ka] -= 1;
                min_rem[kh] -= bnd.0;
                max_rem[kh] -= bnd.1;
                min_rem[ka] -= bnd.2;
                max_rem[ka] -= bnd.3;
                p[kh] += dh;
                p[ka] += 2 - dh;
                fixed_stack[*stack_len] = (b, dh);
                *stack_len += 1;
                changed = true;
            }
            if !changed {
                break;
            }
        }

        // Branch on an undecided game between two open contenders, preferring fewest games left.
        let mut pick: Option<usize> = None;
        let mut best_score = i32::MIN;
        for b in 0..branch.len() {
            if done[b] {
                continue;
            }
            let (kh, ka, _, _) = branch[b];
            let score = -left_cnt[kh].min(left_cnt[ka]);
            if score > best_score {
                best_score = score;
                pick = Some(b);
            }
        }
        let Some(b) = pick else {
            undo_fixed(branch, b_bounds, p, min_rem, max_rem, left_cnt, done, fixed_stack, stack_len, mark);
            return false;
        };

        let (kh, ka, _, m) = branch[b];
        let bnd = b_bounds[b];
        done[b] = true;
        left_cnt[kh] -= 1;
        left_cnt[ka] -= 1;
        min_rem[kh] -= bnd.0;
        max_rem[kh] -= bnd.1;
        min_rem[ka] -= bnd.2;
        max_rem[ka] -= bnd.3;

        let mut hit = false;
        for (bit, dh) in [(MASK_HOME, 2i64), (MASK_AWAY, 0i64), (MASK_TIE, 1i64)] {
            if (m & bit) == 0 {
                continue;
            }
            p[kh] += dh;
            p[ka] += 2 - dh;
            chosen_hp[b] = dh;
            if rec(
                k_len,
                miss,
                branch,
                b_bounds,
                counts,
                goal,
                p,
                min_rem,
                max_rem,
                left_cnt,
                done,
                chosen_hp,
                fixed_stack,
                stack_len,
                nodes,
                gave_up,
                node_limit,
                deadline,
            ) {
                hit = true;
            }
            p[kh] -= dh;
            p[ka] -= 2 - dh;
            if hit || *gave_up {
                break;
            }
        }

        done[b] = false;
        left_cnt[kh] += 1;
        left_cnt[ka] += 1;
        min_rem[kh] += bnd.0;
        max_rem[kh] += bnd.1;
        min_rem[ka] += bnd.2;
        max_rem[ka] += bnd.3;
        undo_fixed(branch, b_bounds, p, min_rem, max_rem, left_cnt, done, fixed_stack, stack_len, mark);
        hit
    }

    #[allow(clippy::too_many_arguments)]
    fn undo_fixed(
        branch: &[(usize, usize, usize, u8)],
        b_bounds: &[(i64, i64, i64, i64)],
        p: &mut [i64; MAX_TEAMS],
        min_rem: &mut [i64; MAX_TEAMS],
        max_rem: &mut [i64; MAX_TEAMS],
        left_cnt: &mut [i32; MAX_TEAMS],
        done: &mut [bool],
        fixed_stack: &[(usize, i64); MAX_STACK_GAMES],
        stack_len: &mut usize,
        mark: usize,
    ) {
        while *stack_len > mark {
            *stack_len -= 1;
            let (b, dh) = fixed_stack[*stack_len];
            let (kh, ka, _, _) = branch[b];
            let bnd = b_bounds[b];
            done[b] = false;
            left_cnt[kh] += 1;
            left_cnt[ka] += 1;
            min_rem[kh] += bnd.0;
            max_rem[kh] += bnd.1;
            min_rem[ka] += bnd.2;
            max_rem[ka] += bnd.3;
            p[kh] -= dh;
            p[ka] -= 2 - dh;
        }
    }

    let found = rec(
        k_len,
        miss,
        &branch[..m_len],
        &b_bounds[..m_len],
        &counts,
        &goal,
        &mut p,
        &mut min_rem,
        &mut max_rem,
        &mut left_cnt,
        &mut done[..m_len],
        &mut chosen_hp[..m_len],
        &mut fixed_stack,
        &mut stack_len,
        &mut nodes,
        &mut gave_up,
        node_limit,
        deadline,
    );
    if gave_up {
        return None;
    }
    if found && need_witness {
        for (b, &(_, _, g, _)) in branch[..m_len].iter().enumerate() {
            g_res[g] = Outcome::from_home_points(chosen_hp[b] as u8);
        }
        return Some((true, Some(g_res[..n_games].to_vec())));
    }
    Some((found, None))
}

#[allow(clippy::too_many_arguments)]
fn solve_all_stay_below_flow(
    k_len: usize,
    base_pts: &[i64; MAX_TEAMS],
    c_games: &[i64; MAX_TEAMS],
    team_points: i64,
    team_games: i64,
    c_level_counts: &[bool; MAX_TEAMS],
    branch: &[(usize, usize, usize, u8)],
    out_hp: &mut [i64; MAX_STACK_GAMES],
) -> bool {
    let mut room = [0i64; MAX_TEAMS];
    for k in 0..k_len {
        let limit = team_points * c_games[k];
        // Largest integer `most` such that `most * team_games < limit` (if `c_level_counts[k]`) or `<= limit` (otherwise).
        let most = if c_level_counts[k] {
            (limit - 1).div_euclid(team_games)
        } else {
            limit.div_euclid(team_games)
        };
        room[k] = most - base_pts[k];
        if room[k] < 0 {
            return false;
        }
    }

    let m_len = branch.len();
    let mut mandatory_home = [0i8; MAX_STACK_GAMES];
    let mut flow_units = [2u8; MAX_STACK_GAMES];
    for (b, &(kh, ka, _, m)) in branch.iter().enumerate() {
        if m == (MASK_HOME | MASK_TIE) {
            room[kh] -= 1;
            if room[kh] < 0 {
                return false;
            }
            mandatory_home[b] = 1;
            flow_units[b] = 1;
        } else if m == (MASK_AWAY | MASK_TIE) {
            room[ka] -= 1;
            if room[ka] < 0 {
                return false;
            }
            flow_units[b] = 1;
        }
    }

    let mut placed = [0i8; MAX_STACK_GAMES];
    let mut to_home = [0i8; MAX_STACK_GAMES];
    let mut adj_head = [-1i32; MAX_TEAMS];
    let mut adj_game = [0u16; MAX_STACK_GAMES * 2];
    let mut adj_next = [-1i32; MAX_STACK_GAMES * 2];
    let mut edge_cnt = 0usize;
    for b in (0..m_len).rev() {
        let (kh, ka, _, _) = branch[b];
        adj_game[edge_cnt] = b as u16;
        adj_next[edge_cnt] = adj_head[ka];
        adj_head[ka] = edge_cnt as i32;
        edge_cnt += 1;

        adj_game[edge_cnt] = b as u16;
        adj_next[edge_cnt] = adj_head[kh];
        adj_head[kh] = edge_cnt as i32;
        edge_cnt += 1;
    }

    let mut from = [-2i32; MAX_TEAMS];
    let mut prev = [0usize; MAX_TEAMS];
    let mut queue = [0usize; MAX_TEAMS];

    for b in 0..m_len {
        for _ in 0..flow_units[b] {
            let (kh, ka, _, _) = branch[b];
            from[..k_len].fill(-2);
            let mut head = 0usize;
            let mut tail = 0usize;
            for c in [kh, ka] {
                if from[c] == -2 {
                    from[c] = -1;
                    queue[tail] = c;
                    tail += 1;
                }
            }
            let mut ok = false;
            while head < tail {
                let c = queue[head];
                head += 1;
                if room[c] > 0 {
                    room[c] -= 1;
                    let mut d = c;
                    loop {
                        let via = from[d];
                        if via == -1 {
                            placed[b] += 1;
                            if d == kh {
                                to_home[b] += 1;
                            }
                            ok = true;
                            break;
                        }
                        let v_idx = via as usize;
                        if branch[v_idx].0 == d {
                            to_home[v_idx] += 1;
                        } else {
                            to_home[v_idx] -= 1;
                        }
                        d = prev[d];
                    }
                    break;
                }
                let mut e = adj_head[c];
                while e >= 0 {
                    let x = adj_game[e as usize] as usize;
                    e = adj_next[e as usize];
                    let (xh, xa, _, _) = branch[x];
                    let held = if xh == c {
                        to_home[x]
                    } else {
                        placed[x] - to_home[x]
                    };
                    let other = if xh == c { xa } else { xh };
                    if held == 0 || from[other] != -2 {
                        continue;
                    }
                    from[other] = x as i32;
                    prev[other] = c;
                    queue[tail] = other;
                    tail += 1;
                }
            }
            if !ok {
                return false;
            }
        }
    }

    for b in 0..m_len {
        out_hp[b] = i64::from(mandatory_home[b] + to_home[b]);
    }
    true
}

/// Computes `level_settled` (`+1` counts against `team` when level, `-1` doesn't, `0` unsettled)
/// and `blocking` clubs (`exact.ts:settleTies`, D64/D68/D72) once all of `team`'s games are decided.
fn settle_ties_for_state(
    idx: &SeasonIndex,
    state: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    allowed_mask: &[u8],
    min_pts: &[i64; MAX_TEAMS],
    max_pts: &[i64; MAX_TEAMS],
) -> ([i8; MAX_TEAMS], bool, [bool; MAX_TEAMS]) {
    let mut level_settled = [0i8; MAX_TEAMS];
    let mut blocking = [false; MAX_TEAMS];
    let mut any_settled = false;

    let t_g = i64::from(idx.scheduled_games_count[team]);
    if t_g == 0 {
        return (level_settled, false, blocking);
    }
    let t_num = state.pct_num(team);
    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];
    let nfl_wc = rules.id == "nfl@2020";

    let can_be_level = |i: usize| -> bool {
        let g_i = i64::from(idx.scheduled_games_count[i]);
        min_pts[i] * t_g <= t_num * g_i && max_pts[i] * t_g >= t_num * g_i
    };

    let h2h_range = |c: usize, set: &[usize]| -> (i64, i64, i64) {
        let mut set_mask = 0u64;
        for &o in set {
            set_mask |= 1u64 << o;
        }
        let mut num = 0i64;
        let mut den = 0i64;
        for &o in set {
            if o == c {
                continue;
            }
            let w = i64::from(state.h2h_w[c * MAX_TEAMS + o]);
            let l = i64::from(state.h2h_w[o * MAX_TEAMS + c]);
            let t = i64::from(state.h2h_t[c * MAX_TEAMS + o]);
            num += 2 * w + t;
            den += 2 * (w + l + t);
        }
        let mut lo_add = 0i64;
        let mut hi_add = 0i64;
        for &g in &idx.team_games[c] {
            if state.result[g] == Outcome::Unplayed {
                let opp = idx.opponent(g, c);
                if (set_mask & (1u64 << opp)) != 0 {
                    let m = allowed_mask[g];
                    lo_add += min_points_for_club_in_mask(idx, g, c, m);
                    hi_add += max_points_for_club_in_mask(idx, g, c, m);
                    den += 2;
                }
            }
        }
        (num + lo_add, num + hi_add, den)
    };

    let division_range = |c: usize| -> (i64, i64, i64) {
        let num = 2 * i64::from(state.dw[c]) + i64::from(state.dt[c]);
        let mut den = 2 * i64::from(state.dw[c] + state.dl[c] + state.dt[c]);
        let mut lo_add = 0i64;
        let mut hi_add = 0i64;
        for &g in &idx.team_games[c] {
            if state.result[g] == Outcome::Unplayed && idx.division_game[g] {
                let m = allowed_mask[g];
                lo_add += min_points_for_club_in_mask(idx, g, c, m);
                hi_add += max_points_for_club_in_mask(idx, g, c, m);
                den += 2;
            }
        }
        (num + lo_add, num + hi_add, den)
    };

    let common_ranges = |set: &[usize]| -> Vec<(i64, i64, i64)> {
        let mut common_mask = !0u64;
        for &z in set {
            common_mask &= idx.scheduled_opp_mask[z];
        }
        set.iter()
            .map(|&c| {
                let mut num = 0i64;
                let mut den = 0i64;
                let mut lo_add = 0i64;
                let mut hi_add = 0i64;
                for &g in &idx.team_games[c] {
                    let opp = idx.opponent(g, c);
                    if (common_mask & (1u64 << opp)) == 0 {
                        continue;
                    }
                    den += 2;
                    let res = state.result[g];
                    if res == Outcome::Unplayed {
                        let m = allowed_mask[g];
                        lo_add += min_points_for_club_in_mask(idx, g, c, m);
                        hi_add += max_points_for_club_in_mask(idx, g, c, m);
                    } else {
                        let hp = i64::from(res.home_points());
                        num += if idx.home[g] == c { hp } else { 2 - hp };
                    }
                }
                (num + lo_add, num + hi_add, den)
            })
            .collect()
    };

    let conference_range = |c: usize| -> (i64, i64, i64) {
        let num = 2 * i64::from(state.cw[c]) + i64::from(state.ct[c]);
        let den = 2 * i64::from(idx.scheduled_conf_games_count[c]);
        let mut lo_add = 0i64;
        let mut hi_add = 0i64;
        for &g in &idx.team_games[c] {
            if state.result[g] == Outcome::Unplayed && idx.conference_game[g] {
                let m = allowed_mask[g];
                lo_add += min_points_for_club_in_mask(idx, g, c, m);
                hi_add += max_points_for_club_in_mask(idx, g, c, m);
            }
        }
        (num + lo_add, num + hi_add, den)
    };

    // Prefix of division steps common to 2-club and multi-club among `{H2H, Div, Common(0), Conf}`.
    let mut div_steps: Vec<StepId> = Vec::with_capacity(4);
    for (s2, sm) in rules.division.two_club.iter().zip(rules.division.multi_club.iter()) {
        if s2 != sm {
            break;
        }
        match *s2 {
            StepId::HeadToHead
            | StepId::DivisionRecord
            | StepId::CommonGames { minimum: 0 }
            | StepId::ConferenceRecord => div_steps.push(*s2),
            _ => break,
        }
    }

    let not_picked_first = |c: usize, set: &[usize], ahead: &[usize]| -> bool {
        let Some(c_pos) = set.iter().position(|&x| x == c) else {
            return false;
        };
        for &st in &div_steps {
            let r: Vec<(i64, i64, i64)> = match st {
                StepId::HeadToHead => set.iter().map(|&z| h2h_range(z, set)).collect(),
                StepId::DivisionRecord => set.iter().map(|&z| division_range(z)).collect(),
                StepId::CommonGames { .. } => common_ranges(set),
                StepId::ConferenceRecord => set.iter().map(|&z| conference_range(z)).collect(),
                _ => unreachable!(),
            };
            if r.iter().any(|&(_, _, d)| d == 0) {
                return false;
            }
            let (_, c_hi, c_den) = r[c_pos];
            if set
                .iter()
                .enumerate()
                .any(|(k, &z)| z != c && r[k].0 * c_den > c_hi * r[k].2)
            {
                return true;
            }
            if !set
                .iter()
                .enumerate()
                .any(|(k, &z)| ahead.contains(&z) && r[k].0 * c_den >= c_hi * r[k].2)
            {
                return false;
            }
        }
        false
    };

    let all_behind = |clubs: &[usize], ahead: &[usize], level: &[usize]| -> bool {
        if level.len() > 8 {
            return false;
        }
        for &c in clubs {
            let others: Vec<usize> = level.iter().copied().filter(|&i| i != c).collect();
            for mask in 1usize..(1usize << others.len()) {
                let mut set = Vec::with_capacity(1 + others.len());
                set.push(c);
                for (k, &o) in others.iter().enumerate() {
                    if (mask & (1 << k)) != 0 {
                        set.push(o);
                    }
                }
                if set.iter().any(|i| ahead.contains(i)) && !not_picked_first(c, &set, ahead) {
                    return false;
                }
            }
        }
        true
    };

    // 1. Own-division settlement.
    let own: Vec<usize> = idx.div_teams[own_div]
        .iter()
        .filter(|&i| i != team && can_be_level(i))
        .collect();
    if target != ClinchTarget::Playoffs || nfl_wc {
        let mut own_with_team = Vec::with_capacity(1 + own.len());
        own_with_team.push(team);
        own_with_team.extend_from_slice(&own);
        for &x in &own {
            let ok = if want_make {
                all_behind(&[team], &[x], &own_with_team)
            } else {
                all_behind(&[x], &[team], &own_with_team)
            };
            if ok {
                level_settled[x] = if want_make { 1 } else { -1 };
                any_settled = true;
            } else {
                blocking[x] = true;
            }
        }
    }

    let t_conf_den = 2 * i64::from(idx.scheduled_conf_games_count[team]);
    if target == ClinchTarget::Division || t_conf_den == 0 || !nfl_wc {
        return (level_settled, any_settled, blocking);
    }

    // D72: For `!want_make && Playoffs`, `team` must be its division's highest-ranked club in every WC tie.
    if !want_make && target == ClinchTarget::Playoffs {
        let ahead_cnt = idx.div_teams[own_div]
            .iter()
            .filter(|&i| {
                if i == team {
                    return false;
                }
                let g_i = i64::from(idx.scheduled_games_count[i]);
                max_pts[i] * t_g > t_num * g_i || (can_be_level(i) && level_settled[i] != -1)
            })
            .count();
        if ahead_cnt > 1 {
            return (level_settled, any_settled, blocking);
        }
    }

    if idx.conf_teams[conf]
        .iter()
        .any(|i| i != team && can_be_level(i) && idx.scheduled_conf_games_count[i] == 0)
    {
        return (level_settled, any_settled, blocking);
    }

    let t_conf_num = 2 * i64::from(state.cw[team]) + i64::from(state.ct[team]);
    let other_divs: Vec<usize> = idx.divs_of_conf[conf]
        .iter()
        .copied()
        .filter(|&d| d != own_div)
        .collect();
    let level_in: Vec<Vec<usize>> = other_divs
        .iter()
        .map(|&d| idx.div_teams[d].iter().filter(|&i| can_be_level(i)).collect())
        .collect();
    let can_tie_conf: Vec<bool> = level_in
        .iter()
        .map(|lvl| {
            lvl.iter().any(|&z| {
                let (c_lo, c_hi, c_den) = conference_range(z);
                c_lo * t_conf_den <= t_conf_num * c_den && c_hi * t_conf_den >= t_conf_num * c_den
            })
        })
        .collect();
    let common_next =
        rules.wild_card.two_club.get(2) == Some(&StepId::CommonGames { minimum: 4 });

    for (d_idx, level) in level_in.iter().enumerate() {
        if level.is_empty() {
            continue;
        }
        let alone = !(0..other_divs.len()).any(|m| m != d_idx && can_tie_conf[m]);
        let mut sure: Vec<usize> = Vec::new();
        for &x in level {
            let (c_lo, c_hi, c_den) = conference_range(x);
            let team_won = state.h2h_w[team * MAX_TEAMS + x];
            let x_won = state.h2h_w[x * MAX_TEAMS + team];
            let tied = state.h2h_t[team * MAX_TEAMS + x];
            let worst = c_lo * t_conf_den;
            let best = c_hi * t_conf_den;
            let team_pct = t_conf_num * c_den;
            let is_sure = if want_make {
                if team_won > 0 {
                    false
                } else if worst > team_pct {
                    true
                } else if !alone || worst < team_pct {
                    false
                } else if x_won > 0 && tied == 0 {
                    true
                } else if common_next && x_won == 0 && team_won == 0 && tied == 0 {
                    let cm = common_ranges(&[x, team]);
                    cm[0].2 >= 8 && cm[1].2 >= 8 && cm[0].0 * cm[1].2 > cm[1].1 * cm[0].2
                } else {
                    false
                }
            } else if x_won > 0 {
                false
            } else if best < team_pct {
                true
            } else if !alone || best > team_pct {
                false
            } else if team_won > 0 && tied == 0 {
                true
            } else if common_next && x_won == 0 && team_won == 0 && tied == 0 {
                let cm = common_ranges(&[team, x]);
                cm[0].2 >= 8 && cm[1].2 >= 8 && cm[0].0 * cm[1].2 > cm[1].1 * cm[0].2
            } else {
                false
            };
            if is_sure {
                sure.push(x);
            }
        }
        if sure.is_empty() {
            continue;
        }
        let unsure: Vec<usize> = level
            .iter()
            .copied()
            .filter(|i| !sure.contains(i))
            .collect();
        let valid_order = if want_make {
            all_behind(&unsure, &sure, level)
        } else {
            all_behind(&sure, &unsure, level)
        };
        if !valid_order {
            for &i in level {
                blocking[i] = true;
            }
            continue;
        }
        any_settled = true;
        for &i in &sure {
            level_settled[i] = if want_make { 1 } else { -1 };
        }
    }

    (level_settled, any_settled, blocking)
}

/// Pure first-principles combinatorial branch-and-bound tiebreaker search (`by_solver = false`).
/// Uses `points_branch_and_bound` (`ties = true` and `ties = false`) as dual bounds at every node,
/// branches on `team` -> crossing rivals -> ambiguous division leaders -> critical SOV/SOS games,
/// and evaluates leaves via `verify_completion`. Zero `pumpkin-core`, zero `HiGHS`.
#[allow(clippy::too_many_arguments)]
pub fn exact_combinatorial_search(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    wins_out: bool,
    week_games: &[usize],
    cube: &[u8],
    node_limit: usize,
    deadline: Option<Instant>,
) -> ExactSearchOutcome {
    exact_combinatorial_search_inner(
        idx,
        s,
        rules,
        team,
        target,
        want_make,
        wins_out,
        false,
        true,
        week_games,
        cube,
        node_limit,
        deadline,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn exact_combinatorial_search_game_only(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    wins_out: bool,
    week_games: &[usize],
    cube: &[u8],
    node_limit: usize,
    deadline: Option<Instant>,
) -> ExactSearchOutcome {
    exact_combinatorial_search_inner(
        idx,
        s,
        rules,
        team,
        target,
        want_make,
        wins_out,
        false,
        false,
        week_games,
        cube,
        node_limit,
        deadline,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn exact_combinatorial_search_with_ties(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    wins_out: bool,
    all_ties: bool,
    week_games: &[usize],
    cube: &[u8],
    node_limit: usize,
    deadline: Option<Instant>,
) -> ExactSearchOutcome {
    exact_combinatorial_search_inner(
        idx,
        s,
        rules,
        team,
        target,
        want_make,
        wins_out,
        all_ties,
        !all_ties,
        week_games,
        cube,
        node_limit,
        deadline,
    )
}

#[allow(clippy::too_many_arguments)]
fn exact_combinatorial_search_inner(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    wins_out: bool,
    all_ties: bool,
    use_status_fallback: bool,
    week_games: &[usize],
    cube: &[u8],
    node_limit: usize,
    deadline: Option<Instant>,
) -> ExactSearchOutcome {
    let mut allowed_mask = vec![MASK_ANY; idx.game_ids.len()];
    let mut state = s.clone();
    for (v, &wg) in week_games.iter().enumerate() {
        let m = cube[v] & MASK_ANY;
        if m == 0 {
            return Some((false, None));
        }
        if state.result[wg] != Outcome::Unplayed {
            let bit = match state.result[wg] {
                Outcome::HomeWin => MASK_HOME,
                Outcome::AwayWin => MASK_AWAY,
                Outcome::Tie => MASK_TIE,
                Outcome::Unplayed => 0,
            };
            if (m & bit) == 0 {
                return Some((false, None));
            }
            continue;
        }
        if allowed_count(m) == 1 {
            state.apply(idx, wg, single_mask_outcome(m), None);
        } else {
            allowed_mask[wg] = m;
        }
    }

    // Fix `team`'s own remaining games upfront by dominance (`exact.ts:190-193`),
    // avoiding 3-way branching on `team`'s games and enabling root-level `settle_ties_for_state` + propagation!
    for &g in &idx.team_games[team] {
        if state.result[g] == Outcome::Unplayed {
            if wins_out {
                let win_bit = if idx.home[g] == team {
                    MASK_HOME
                } else {
                    MASK_AWAY
                };
                if (allowed_mask[g] & win_bit) == 0 {
                    return Some((false, None));
                }
            }
            let out = best_outcome_for_club(idx, g, team, allowed_mask[g], want_make || wins_out);
            state.apply(idx, g, out, None);
        }
    }

    let mut r_games = Vec::new();
    let mut r_masks = Vec::new();
    for (g, &m) in allowed_mask.iter().enumerate() {
        if state.result[g] == Outcome::Unplayed && m != MASK_ANY {
            r_games.push(g);
            r_masks.push(m);
        }
    }

    struct Ctx<'a> {
        idx: &'a SeasonIndex,
        rules: &'a RulesModule,
        team: usize,
        target: ClinchTarget,
        want_make: bool,
        all_ties: bool,
        allowed_mask: Vec<u8>,
        r_games: Vec<usize>,
        r_masks: Vec<u8>,
        nodes: usize,
        node_limit: usize,
        attempt_limit: usize,
        deadline: Option<Instant>,
        club_noise: [i32; MAX_TEAMS],
        game_noise: Vec<i32>,
        flipped: [bool; MAX_TEAMS],
        ties_first: bool,
        trace_buf: Vec<StepDecision>,
    }

    fn dfs(ctx: &mut Ctx<'_>, state: &mut SeasonState) -> ExactSearchOutcome {
        if ctx.nodes >= ctx.node_limit
            || ctx.nodes >= ctx.attempt_limit
            || ((ctx.nodes & 63) == 0 && ctx.deadline.is_some_and(|dl| Instant::now() >= dl))
        {
            return None;
        }
        ctx.nodes += 1;

        let next_team_game = ctx.idx.team_games[ctx.team]
            .iter()
            .copied()
            .find(|&g| state.result[g] == Outcome::Unplayed);

        let mut forced_games: Vec<usize> = Vec::new();
        let mut min_pts = [0i64; MAX_TEAMS];
        let mut max_pts = [0i64; MAX_TEAMS];
        let mut open_left = [0i32; MAX_TEAMS];
        let mut blocking = [false; MAX_TEAMS];
        let mut settled_opt: Option<[i8; MAX_TEAMS]> = None;

        // Iterative tie-settlement + forced-outcome propagation (`exact.ts:803-811`, D67/D72)!
        if next_team_game.is_none() {
            let t_g = i64::from(ctx.idx.scheduled_games_count[ctx.team]);
            let t_num = state.pct_num(ctx.team);
            let conf = ctx.idx.conf_of[ctx.team];
            let own_div = ctx.idx.div_of[ctx.team];
            let wild_cards = ctx.rules.wild_cards;

            let mut prop_ok = true;
            if t_g > 0 {
                loop {
                    min_pts.fill(0);
                    max_pts.fill(0);
                    open_left.fill(0);
                    for c in 0..ctx.idx.n {
                        min_pts[c] = state.pct_num(c);
                        max_pts[c] = state.pct_num(c);
                    }
                    for g in 0..ctx.idx.game_ids.len() {
                        if state.result[g] != Outcome::Unplayed {
                            continue;
                        }
                        let h = ctx.idx.home[g];
                        let a = ctx.idx.away[g];
                        let (h_lo, h_hi, a_lo, a_hi) = home_points_bounds(ctx.allowed_mask[g]);
                        min_pts[h] += h_lo;
                        max_pts[h] += h_hi;
                        min_pts[a] += a_lo;
                        max_pts[a] += a_hi;
                        open_left[h] += 1;
                        open_left[a] += 1;
                    }
                    let (ls, any_ls, blk) = settle_ties_for_state(
                        ctx.idx,
                        state,
                        ctx.rules,
                        ctx.team,
                        ctx.target,
                        ctx.want_make,
                        &ctx.allowed_mask,
                        &min_pts,
                        &max_pts,
                    );
                    blocking = blk;
                    settled_opt = if any_ls { Some(ls) } else { None };

                    let mut forced_club = [false; MAX_TEAMS];
                    let maximize_forced: bool;

                    if ctx.want_make {
                        maximize_forced = false;
                        let room_of = |i: usize| -> i64 {
                            let limit = t_num * i64::from(ctx.idx.scheduled_games_count[i]);
                            let most = if ls[i] == 1 {
                                (limit - 1).div_euclid(t_g)
                            } else {
                                limit.div_euclid(t_g)
                            };
                            most - min_pts[i]
                        };
                        if ctx.target != ClinchTarget::Playoffs {
                            for i in ctx.idx.conf_teams[conf].iter() {
                                if i == ctx.team
                                    || (ctx.target == ClinchTarget::Division
                                        && ctx.idx.div_of[i] != own_div)
                                {
                                    continue;
                                }
                                let r = room_of(i);
                                if r < 0 {
                                    prop_ok = false;
                                    break;
                                }
                                if r == 0 && open_left[i] > 0 {
                                    forced_club[i] = true;
                                }
                            }
                        } else {
                            let mut ahead = 0usize;
                            let mut own_ahead = 0usize;
                            let mut per_div = [0usize; 16];
                            for i in ctx.idx.conf_teams[conf].iter() {
                                if i == ctx.team {
                                    continue;
                                }
                                if room_of(i) < 0 {
                                    ahead += 1;
                                    per_div[ctx.idx.div_of[i]] += 1;
                                    if ctx.idx.div_of[i] == own_div {
                                        own_ahead += 1;
                                    }
                                }
                            }
                            let ahead_wc = ahead - per_div.iter().filter(|&&k| k > 0).count();
                            if own_ahead > 0 && ahead_wc >= wild_cards {
                                prop_ok = false;
                                break;
                            }
                            if own_ahead > 0 && ahead_wc + 1 >= wild_cards {
                                for i in ctx.idx.conf_teams[conf].iter() {
                                    if i != ctx.team
                                        && per_div[ctx.idx.div_of[i]] > 0
                                        && room_of(i) == 0
                                        && open_left[i] > 0
                                    {
                                        forced_club[i] = true;
                                    }
                                }
                            }
                        }
                    } else {
                        maximize_forced = true;
                        let fewest = |i: usize| -> i64 {
                            let limit = t_num * i64::from(ctx.idx.scheduled_games_count[i]);
                            if ls[i] == -1 {
                                limit.div_euclid(t_g) + 1
                            } else {
                                -((-limit).div_euclid(t_g))
                            }
                        };
                        let mut total = 0usize;
                        let mut own = 0usize;
                        let mut per_div = [0usize; 16];
                        let mut can_cnt = [false; MAX_TEAMS];
                        for i in ctx.idx.conf_teams[conf].iter() {
                            if i == ctx.team
                                || (ctx.target == ClinchTarget::Division
                                    && ctx.idx.div_of[i] != own_div)
                            {
                                continue;
                            }
                            if max_pts[i] >= fewest(i) {
                                can_cnt[i] = true;
                                total += 1;
                                per_div[ctx.idx.div_of[i]] += 1;
                                if ctx.idx.div_of[i] == own_div {
                                    own += 1;
                                }
                            }
                        }
                        let as_wc = total - per_div.iter().filter(|&&k| k > 0).count();
                        let misses = |tot: usize, in_div: usize, wc: usize| -> bool {
                            match ctx.target {
                                ClinchTarget::Division => in_div > 0,
                                ClinchTarget::TopSeed => tot > 0,
                                ClinchTarget::Playoffs => in_div > 0 && wc >= wild_cards,
                            }
                        };
                        if !misses(total, own, as_wc) {
                            prop_ok = false;
                            break;
                        }
                        for i in ctx.idx.conf_teams[conf].iter() {
                            if !can_cnt[i] || open_left[i] == 0 || max_pts[i] != fewest(i) {
                                continue;
                            }
                            let d = ctx.idx.div_of[i];
                            if !misses(
                                total - 1,
                                own - usize::from(d == own_div),
                                as_wc - usize::from(per_div[d] > 1),
                            ) {
                                forced_club[i] = true;
                            }
                        }
                    }

                    if !prop_ok {
                        break;
                    }

                    let mut progressed = false;
                    for g in 0..ctx.idx.game_ids.len() {
                        if state.result[g] != Outcome::Unplayed {
                            continue;
                        }
                        let h = ctx.idx.home[g];
                        let a = ctx.idx.away[g];
                        let fh = forced_club[h];
                        let fa = forced_club[a];
                        if !fh && !fa {
                            continue;
                        }
                        let m = ctx.allowed_mask[g];
                        let chosen = match (fh, fa) {
                            (true, false) => best_outcome_for_club(ctx.idx, g, h, m, maximize_forced),
                            (false, true) => best_outcome_for_club(ctx.idx, g, a, m, maximize_forced),
                            (true, true) => {
                                let oh = best_outcome_for_club(ctx.idx, g, h, m, maximize_forced);
                                let oa = best_outcome_for_club(ctx.idx, g, a, m, maximize_forced);
                                if oh != oa {
                                    prop_ok = false;
                                    break;
                                }
                                oh
                            }
                            (false, false) => unreachable!(),
                        };
                        state.apply(ctx.idx, g, chosen, None);
                        forced_games.push(g);
                        progressed = true;
                    }
                    if !prop_ok || !progressed {
                        break;
                    }
                }
            }
            if !prop_ok {
                for g in forced_games.into_iter().rev() {
                    state.unapply(ctx.idx, g);
                }
                return Some((false, None));
            }
        }

        let res = dfs_body(
            ctx,
            state,
            next_team_game,
            &min_pts,
            &max_pts,
            &open_left,
            settled_opt.as_ref(),
            &blocking,
        );
        for g in forced_games.into_iter().rev() {
            state.unapply(ctx.idx, g);
        }
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn dfs_body(
        ctx: &mut Ctx<'_>,
        state: &mut SeasonState,
        next_team_game: Option<usize>,
        min_pts: &[i64; MAX_TEAMS],
        max_pts: &[i64; MAX_TEAMS],
        open_left: &[i32; MAX_TEAMS],
        settled_opt: Option<&[i8; MAX_TEAMS]>,
        blocking: &[bool; MAX_TEAMS],
    ) -> ExactSearchOutcome {
        let bnb_cap = 192;
        match points_branch_and_bound_settled(
            ctx.idx,
            state,
            ctx.rules,
            ctx.team,
            ctx.target,
            ctx.want_make,
            false,
            true,
            settled_opt,
            &ctx.r_games,
            &ctx.r_masks,
            None,
            bnb_cap,
            ctx.deadline,
        ) {
            Some((false, _)) => return Some((false, None)),
            None if ctx.deadline.is_some_and(|dl| Instant::now() >= dl) => return None,
            _ => {}
        }
        match points_branch_and_bound_settled(
            ctx.idx,
            state,
            ctx.rules,
            ctx.team,
            ctx.target,
            ctx.want_make,
            false,
            false,
            None,
            &ctx.r_games,
            &ctx.r_masks,
            None,
            bnb_cap,
            ctx.deadline,
        ) {
            Some((true, Some(w_res))) => {
                let mut ws = state.clone();
                for g in 0..ctx.idx.game_ids.len() {
                    if ws.result[g] == Outcome::Unplayed {
                        ws.apply(ctx.idx, g, w_res[g], None);
                    }
                }
                if verify_completion(
                    ctx.idx,
                    &ws,
                    ctx.rules,
                    ctx.team,
                    ctx.target,
                    ctx.want_make,
                    ctx.all_ties,
                    None,
                ) {
                    return Some((true, Some(w_res)));
                }
            }
            None if ctx.deadline.is_some_and(|dl| Instant::now() >= dl) => return None,
            _ => {}
        }

        // 1. Branch on `team`'s own unplayed games first!
        if let Some(tg) = next_team_game {
            let can_lvl = [false; MAX_TEAMS];
            return branch_on_game(ctx, state, tg, &can_lvl);
        }

        let g_t = i64::from(ctx.idx.scheduled_games_count[ctx.team]);
        let t_pts = state.pct_num(ctx.team);
        let conf = ctx.idx.conf_of[ctx.team];
        let own_div = ctx.idx.div_of[ctx.team];

        // 2. Branch on any open game touching a rival that can still finish level with `team`
        //    (`blocking` clubs first, just like `exact.ts:707`!).
        let mut can_level = [false; MAX_TEAMS];
        for c in ctx.idx.conf_teams[conf].iter() {
            if c == ctx.team || (ctx.target == ClinchTarget::Division && ctx.idx.div_of[c] != own_div)
            {
                continue;
            }
            let g_c = i64::from(ctx.idx.scheduled_games_count[c]);
            if min_pts[c] * g_t <= t_pts * g_c && max_pts[c] * g_t >= t_pts * g_c && open_left[c] > 0
            {
                can_level[c] = true;
            }
        }
        let mut best_crossing_game: Option<usize> = None;
        let mut best_crossing_score = i32::MIN;
        for g in 0..ctx.idx.game_ids.len() {
            if state.result[g] != Outcome::Unplayed {
                continue;
            }
            let h = ctx.idx.home[g];
            let a = ctx.idx.away[g];
            if !can_level[h] && !can_level[a] {
                continue;
            }
            let blk_sum = i32::from(blocking[h]) + i32::from(blocking[a]);
            let w_sum = i32::from(can_level[h]) + i32::from(can_level[a]);
            let score = blk_sum * 8192 + w_sum * 2048 - open_left[h] - open_left[a]
                + ctx.club_noise[h]
                + ctx.club_noise[a]
                + ctx.game_noise[g];
            if score > best_crossing_score {
                best_crossing_score = score;
                best_crossing_game = Some(g);
            }
        }
        if let Some(bg) = best_crossing_game {
            return branch_on_game(ctx, state, bg, &can_level);
        }

        // 3. For `Playoffs` and `TopSeed`, ensure each other division in `conf` has an unambiguous leader
        //    whenever `>= 2` clubs in that division could still tie/swap for #1 in their division.
        if ctx.target != ClinchTarget::Division {
            let mut div_ambiguous_club = [false; MAX_TEAMS];
            for c in ctx.idx.conf_teams[conf].iter() {
                let d = ctx.idx.div_of[c];
                if d == own_div || open_left[c] == 0 {
                    continue;
                }
                let g_c = i64::from(ctx.idx.scheduled_games_count[c]);
                let c_can_lead = ctx.idx.div_teams[d].iter().all(|o| {
                    o == c
                        || max_pts[c] * i64::from(ctx.idx.scheduled_games_count[o])
                            >= min_pts[o] * g_c
                });
                if !c_can_lead {
                    continue;
                }
                let contested = ctx.idx.div_teams[d].iter().any(|o| {
                    if o == c {
                        return false;
                    }
                    let g_o = i64::from(ctx.idx.scheduled_games_count[o]);
                    let o_can_lead = ctx.idx.div_teams[d].iter().all(|z| {
                        z == o
                            || max_pts[o] * i64::from(ctx.idx.scheduled_games_count[z])
                                >= min_pts[z] * g_o
                    });
                    o_can_lead && (min_pts[c] * g_o <= max_pts[o] * g_c)
                });
                if contested {
                    div_ambiguous_club[c] = true;
                }
            }
            if let Some(dg) = (0..ctx.idx.game_ids.len()).find(|&g| {
                state.result[g] == Outcome::Unplayed
                    && (div_ambiguous_club[ctx.idx.home[g]] || div_ambiguous_club[ctx.idx.away[g]])
            }) {
                return branch_on_game(ctx, state, dg, &div_ambiguous_club);
            }
        }

        // 4. Leaf evaluation: complete remaining non-crossing games, polish SOV/SOS if needed, and check invariance!
        let mut rem_open: Vec<usize> = (0..ctx.idx.game_ids.len())
            .filter(|&g| state.result[g] == Outcome::Unplayed)
            .collect();
        let mut leaf = state.clone();
        for &g in &rem_open {
            leaf.apply(ctx.idx, g, single_mask_outcome(ctx.allowed_mask[g]), None);
        }
        ctx.trace_buf.clear();
        if verify_completion(
            ctx.idx,
            &leaf,
            ctx.rules,
            ctx.team,
            ctx.target,
            ctx.want_make,
            ctx.all_ties,
            Some(&mut ctx.trace_buf),
        ) {
            return Some((true, Some(leaf.result)));
        }

        // Try greedy SOV/SOS polisher over `rem_open` before branching!
        if ctx.trace_buf.iter().any(|d| {
            matches!(
                d.step,
                DecisionKind::Step(StepId::StrengthOfVictory | StepId::StrengthOfSchedule)
            )
        }) {
            for _pass in 0..2 {
                let Some(next_g) = pick_critical_sov_sos_game(
                    ctx.idx,
                    &leaf,
                    &rem_open,
                    &ctx.allowed_mask,
                    &ctx.trace_buf,
                ) else {
                    break;
                };
                let prev = leaf.result[next_g];
                let mut improved = false;
                for (bit, out) in [
                    (MASK_HOME, Outcome::HomeWin),
                    (MASK_AWAY, Outcome::AwayWin),
                    (MASK_TIE, Outcome::Tie),
                ] {
                    if (ctx.allowed_mask[next_g] & bit) == 0 || out == prev {
                        continue;
                    }
                    leaf.unapply(ctx.idx, next_g);
                    leaf.apply(ctx.idx, next_g, out, None);
                    ctx.trace_buf.clear();
                    if verify_completion(
                        ctx.idx,
                        &leaf,
                        ctx.rules,
                        ctx.team,
                        ctx.target,
                        ctx.want_make,
                        ctx.all_ties,
                        Some(&mut ctx.trace_buf),
                    ) {
                        return Some((true, Some(leaf.result)));
                    }
                    improved = true;
                    break;
                }
                if !improved {
                    break;
                }
            }
            leaf = state.clone();
            for &g in &rem_open {
                leaf.apply(ctx.idx, g, single_mask_outcome(ctx.allowed_mask[g]), None);
            }
            ctx.trace_buf.clear();
            if verify_completion(
                ctx.idx,
                &leaf,
                ctx.rules,
                ctx.team,
                ctx.target,
                ctx.want_make,
                ctx.all_ties,
                Some(&mut ctx.trace_buf),
            ) {
                return Some((true, Some(leaf.result)));
            }
        }

        rem_open.retain(|&g| allowed_count(ctx.allowed_mask[g]) >= 2);
        if let Some(sov_g) =
            pick_flipping_sov_sos_game(ctx.idx, &leaf, &rem_open, &ctx.allowed_mask, &ctx.trace_buf)
        {
            let can_lvl = [false; MAX_TEAMS];
            return branch_on_game(ctx, state, sov_g, &can_lvl);
        }

        Some((false, None))
    }

    fn branch_on_game(
        ctx: &mut Ctx<'_>,
        state: &mut SeasonState,
        g: usize,
        can_level: &[bool; MAX_TEAMS],
    ) -> ExactSearchOutcome {
        let m = ctx.allowed_mask[g];
        let h = ctx.idx.home[g];
        let a = ctx.idx.away[g];
        let is_team_home = h == ctx.team;
        let is_team_away = a == ctx.team;
        let order: [(u8, Outcome); 3] = if (is_team_home && ctx.want_make)
            || (is_team_away && !ctx.want_make)
        {
            [
                (MASK_HOME, Outcome::HomeWin),
                (MASK_TIE, Outcome::Tie),
                (MASK_AWAY, Outcome::AwayWin),
            ]
        } else if (is_team_away && ctx.want_make) || (is_team_home && !ctx.want_make) {
            [
                (MASK_AWAY, Outcome::AwayWin),
                (MASK_TIE, Outcome::Tie),
                (MASK_HOME, Outcome::HomeWin),
            ]
        } else {
            // Domain-informed `firstTry` (`exact.ts:724-741`):
            // - Two level clubs: for Playoffs+make or Div/TopSeed+miss, pile wins on the club ahead;
            //   otherwise give the win to the club behind.
            // - One level club vs non-level club: level club loses for `make` and wins for `miss`!
            let concentrate = ctx.want_make == (ctx.target == ClinchTarget::Playoffs);
            let mut tie_first = false;
            let home_first = if can_level[h] && can_level[a] {
                let ph = state.pct_num(h) * i64::from(ctx.idx.scheduled_games_count[a]);
                let pa = state.pct_num(a) * i64::from(ctx.idx.scheduled_games_count[h]);
                let base = if concentrate { ph >= pa } else { ph <= pa };
                tie_first = ctx.ties_first;
                base != (ctx.flipped[h] ^ ctx.flipped[a])
            } else if !can_level[h] && !can_level[a] {
                true
            } else {
                let base = can_level[h] != ctx.want_make;
                let flip_c = if can_level[h] { h } else { a };
                base != ctx.flipped[flip_c]
            };
            match (tie_first, home_first) {
                (false, true) => [
                    (MASK_HOME, Outcome::HomeWin),
                    (MASK_AWAY, Outcome::AwayWin),
                    (MASK_TIE, Outcome::Tie),
                ],
                (false, false) => [
                    (MASK_AWAY, Outcome::AwayWin),
                    (MASK_HOME, Outcome::HomeWin),
                    (MASK_TIE, Outcome::Tie),
                ],
                (true, true) => [
                    (MASK_TIE, Outcome::Tie),
                    (MASK_HOME, Outcome::HomeWin),
                    (MASK_AWAY, Outcome::AwayWin),
                ],
                (true, false) => [
                    (MASK_TIE, Outcome::Tie),
                    (MASK_AWAY, Outcome::AwayWin),
                    (MASK_HOME, Outcome::HomeWin),
                ],
            }
        };

        let mut saw_unknown = false;
        for (bit, out) in order {
            if (m & bit) == 0 {
                continue;
            }
            state.apply(ctx.idx, g, out, None);
            let sub = dfs(ctx, state);
            state.unapply(ctx.idx, g);
            match sub {
                Some((true, w)) => return Some((true, w)),
                Some((false, _)) => {}
                None => {
                    saw_unknown = true;
                    if ctx.nodes >= ctx.node_limit
                        || ctx.nodes >= ctx.attempt_limit
                        || ctx.deadline.is_some_and(|dl| Instant::now() >= dl)
                    {
                        return None;
                    }
                }
            }
        }
        if saw_unknown {
            None
        } else {
            Some((false, None))
        }
    }

    let open_total = state
        .result
        .iter()
        .filter(|&&r| r == Outcome::Unplayed)
        .count();
    let mut ctx = Ctx {
        idx,
        rules,
        team,
        target,
        want_make,
        all_ties,
        allowed_mask,
        r_games,
        r_masks,
        nodes: 0,
        node_limit,
        attempt_limit: node_limit,
        deadline,
        club_noise: [0; MAX_TEAMS],
        game_noise: vec![0; idx.game_ids.len()],
        flipped: [false; MAX_TEAMS],
        ties_first: false,
        trace_buf: Vec::new(),
    };

    // Luby restarts (`D67`, `exact.ts:1056`) when `node_limit >= 1024`:
    // 200 nodes in natural order, then Luby-perturbed attempts up to 1/3 of `node_limit`, then natural order to completion!
    if node_limit >= 1_024 {
        ctx.attempt_limit = 200.min(node_limit);
        if let Some(res) = dfs(&mut ctx, &mut state) {
            return Some(res);
        }
        const LUBY: [usize; 16] = [
            100, 100, 200, 100, 100, 200, 400, 100, 100, 200, 100, 100, 200, 400, 800, 800,
        ];
        let mut seed = ((team as u32 + 1).wrapping_mul(2654435761))
            ^ ((open_total as u32 + 1).wrapping_mul(2246822519))
            ^ if want_make { 0x9e3779b9 } else { 0x85ebca6b };
        let mut next_u32 = || -> u32 {
            seed = seed.wrapping_add(0x6d2b79f5);
            let mut z = seed;
            z = (z ^ (z >> 15)).wrapping_mul(z | 1);
            z ^= z.wrapping_add((z ^ (z >> 7)).wrapping_mul(z | 61));
            z ^ (z >> 14)
        };
        let restart_cap = (node_limit / 3).min(4_000);
        for (att, &step) in LUBY.iter().enumerate() {
            if ctx.nodes >= restart_cap || ctx.deadline.is_some_and(|dl| Instant::now() >= dl) {
                break;
            }
            for c in 0..idx.n {
                ctx.club_noise[c] = ((next_u32() % 2000) as i32) - 1000;
                ctx.flipped[c] = (next_u32() % 100) < 45;
            }
            for g in 0..idx.game_ids.len() {
                ctx.game_noise[g] = ((next_u32() % 200) as i32) - 100;
            }
            ctx.ties_first = att % 4 == 3;
            ctx.attempt_limit = (ctx.nodes + step).min(restart_cap);
            if let Some(res) = dfs(&mut ctx, &mut state) {
                return Some(res);
            }
        }
        ctx.club_noise.fill(0);
        ctx.game_noise.fill(0);
        ctx.flipped.fill(false);
        ctx.ties_first = false;

        if use_status_fallback {
            // Interleave Status-First Search (`D80`, `exact.ts:2160-2183`):
            // Classic game search (`4,000` -> `8,000 * 4^(k-1)`), conditional status-first (`40,000 * 4^k`),
            // and unconditional status-first (`8,000 * 2^k`) until one settles or `node_limit`/`deadline` ends!
            for k in 0usize..5 {
                if ctx.nodes >= node_limit || ctx.deadline.is_some_and(|dl| Instant::now() >= dl) {
                    return None;
                }
                let st_cond_budget = (40_000usize.saturating_mul(1usize << (2 * k)))
                    .min(node_limit.saturating_sub(ctx.nodes).max(8_192));
                if let Some(res) = crate::status_search::status_first_search(
                    idx,
                    s,
                    rules,
                    team,
                    target,
                    want_make,
                    wins_out,
                    all_ties,
                    true,
                    week_games,
                    cube,
                    st_cond_budget,
                    deadline,
                ) {
                    return Some(res);
                }
                if ctx.deadline.is_some_and(|dl| Instant::now() >= dl) {
                    return None;
                }
                let st_uncond_budget = (8_000usize.saturating_mul(1usize << k))
                    .min(node_limit.saturating_sub(ctx.nodes).max(4_096));
                if let Some(res) = crate::status_search::status_first_search(
                    idx,
                    s,
                    rules,
                    team,
                    target,
                    want_make,
                    wins_out,
                    all_ties,
                    false,
                    week_games,
                    cube,
                    st_uncond_budget,
                    deadline,
                ) {
                    return Some(res);
                }
                if ctx.deadline.is_some_and(|dl| Instant::now() >= dl) {
                    return None;
                }
                let game_step = if k == 0 {
                    4_000usize
                } else {
                    8_000usize.saturating_mul(1usize << (2 * (k - 1)))
                };
                ctx.attempt_limit = (ctx.nodes + game_step).min(node_limit);
                if let Some(res) = dfs(&mut ctx, &mut state) {
                    return Some(res);
                }
                if ctx.attempt_limit >= node_limit {
                    return None;
                }
            }
        }
        ctx.attempt_limit = node_limit;
    }

    dfs(&mut ctx, &mut state)
}

fn pick_critical_sov_sos_game(
    idx: &SeasonIndex,
    state: &SeasonState,
    rem_open: &[usize],
    allowed_mask: &[u8],
    trace_buf: &[StepDecision],
) -> Option<usize> {
    let mut best_g = None;
    let mut best_imp = 0i64;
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
        for &g in rem_open {
            if allowed_count(allowed_mask[g]) < 2 {
                continue;
            }
            let h = idx.home[g];
            let a = idx.away[g];
            let mut imp = 0i64;
            for c in dec.clubs.iter() {
                if c != rep {
                    imp += ((w_opp(rep, h) - w_opp(rep, a)) - (w_opp(c, h) - w_opp(c, a))).abs();
                }
            }
            if imp > best_imp {
                best_imp = imp;
                best_g = Some(g);
            }
        }
    }
    best_g
}

/// Checks whether ANY open game in `rem_open` can alter any `StrengthOfVictory`, `StrengthOfSchedule`,
/// or `StepDecision` outcome in `trace_buf`. If yes, returns the highest-impact open game `g` to branch on;
/// if `None`, `leaf` is provably invariant across all completions of `rem_open`!
fn pick_flipping_sov_sos_game(
    idx: &SeasonIndex,
    state: &SeasonState,
    rem_open: &[usize],
    allowed_mask: &[u8],
    trace_buf: &[StepDecision],
) -> Option<usize> {
    if rem_open.is_empty() {
        return None;
    }
    // Defensive check: if any open game directly touches a club in ANY `trace_buf` decision, branch on it!
    for dec in trace_buf {
        for &g in rem_open {
            if (dec.clubs.0 & ((1u64 << idx.home[g]) | (1u64 << idx.away[g]))) != 0 {
                return Some(g);
            }
        }
    }

    for dec in trace_buf {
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

        let Some(rep) = dec.survivors.first() else {
            continue;
        };
        for c in dec.clubs.iter() {
            if c == rep {
                continue;
            }
            let cur_d = num[rep] * den[c] - num[c] * den[rep];
            let mut min_shift = 0i64;
            let mut max_shift = 0i64;
            let mut best_g: Option<usize> = None;
            let mut best_abs_coef = 0i64;

            for &g in rem_open {
                let m = allowed_mask[g];
                let h = idx.home[g];
                let a = idx.away[g];
                let coef = (weight_opp(rep, h) - weight_opp(rep, a)) * den[c]
                    - (weight_opp(c, h) - weight_opp(c, a)) * den[rep];
                if coef == 0 {
                    continue;
                }
                if coef.abs() > best_abs_coef {
                    best_abs_coef = coef.abs();
                    best_g = Some(g);
                }
                let p0 = i64::from(state.result[g].home_points());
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

            let can_break = if dec.survivors.contains(c) {
                cur_d + min_shift != 0 || cur_d + max_shift != 0
            } else {
                cur_d + min_shift < 1
            };
            if can_break && let Some(bg) = best_g {
                return Some(bg);
            }
        }
    }
    None
}

/// Checks whether EVERY Week-W outcome combination inside `region` is provably SAT (cannot clinch /
/// cannot eliminate) on strict points alone (`ties_for_search = false`), even when `team`'s own
/// Week-W game (if multi-valued in `region`) takes its WORST outcome for the `want_make` search
/// and every other multi-valued Week-W game takes its simultaneous worst-case points (`fixed_worst`).
///
/// Exact port of `scenarios.ts:Explorer.outOfReach`, generalized to arbitrary `region` bitmasks!
#[allow(clippy::too_many_arguments)]
pub fn cube_out_of_reach_on_points(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    region: &[u8],
    deadline: Option<Instant>,
) -> bool {
    let mut k_state = baseline.clone();
    let mut fixed_worst = vec![false; idx.game_ids.len()];
    let mut sub_games = Vec::new();
    let mut sub_masks = Vec::new();

    for (v, &wg) in week_games.iter().enumerate() {
        let m = region[v] & MASK_ANY;
        if m == 0 {
            return false;
        }
        if allowed_count(m) == 1 {
            k_state.apply(idx, wg, single_mask_outcome(m), None);
        } else if idx.home[wg] == team || idx.away[wg] == team {
            // Worst for the `want_make` search = best for clinching (`!want_make` => maximize `team`)
            // or best for eliminating (`want_make` => minimize `team`).
            let worst_for_search = best_outcome_for_club(idx, wg, team, m, !want_make);
            k_state.apply(idx, wg, worst_for_search, None);
        } else {
            fixed_worst[wg] = true;
            sub_games.push(wg);
            sub_masks.push(m);
        }
    }

    matches!(
        points_branch_and_bound(
            idx,
            &k_state,
            rules,
            team,
            target,
            want_make,
            false,
            false,
            &sub_games,
            &sub_masks,
            Some(&fixed_worst),
            32_768,
            deadline,
        ),
        Some((true, _))
    )
}

/// If `point_cube` is out-of-reach on strict points alone (`cube_out_of_reach_on_points`), widens
/// it in microseconds into a full `Cube` region (`scenarios.ts:widenOutOfReach`) — covering
/// exponentially many Week-W combinations even when each combination needs a DIFFERENT post-week schedule!
#[allow(clippy::too_many_arguments)]
pub fn try_widen_out_of_reach_point(
    idx: &SeasonIndex,
    baseline: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    week_games: &[usize],
    weights: &[i32],
    point_cube: &[u8],
    deadline: Option<Instant>,
) -> Option<Vec<u8>> {
    if !cube_out_of_reach_on_points(
        idx, baseline, rules, team, target, want_make, week_games, point_cube, deadline,
    ) {
        return None;
    }

    let w = week_games.len();
    let mut region = point_cube.to_vec();
    let mut order: Vec<usize> = (0..w).filter(|&v| region[v] != MASK_ANY).collect();
    order.sort_by(|&a, &b| weights[a].cmp(&weights[b]).then_with(|| b.cmp(&a)));

    for v in order {
        if deadline.is_some_and(|dl| Instant::now() >= dl) {
            break;
        }
        let prev = region[v];
        region[v] = MASK_ANY;
        if !cube_out_of_reach_on_points(
            idx, baseline, rules, team, target, want_make, week_games, &region, deadline,
        ) {
            region[v] = prev;
            for bit in [MASK_TIE, MASK_HOME, MASK_AWAY] {
                if (prev & bit) != 0 {
                    continue;
                }
                let mut slice = region.clone();
                slice[v] = bit;
                if cube_out_of_reach_on_points(
                    idx, baseline, rules, team, target, want_make, week_games, &slice, deadline,
                ) {
                    region[v] = prev | bit;
                    break;
                }
            }
        }
    }

    Some(region)
}
