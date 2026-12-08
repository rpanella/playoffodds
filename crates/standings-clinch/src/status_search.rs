//! Exact Status-First Search (`D80`, `D71`, `D82` from `exact.ts` / `steps.ts`):
//! - Branches on each conference rival's final place relative to `team` (`ST_A` above, `ST_L` level,
//!   `ST_B` below) before individual games, checking exact multi-club feasibility at every node with a
//!   2-point-per-game integer network flow (`feasible()`).
//! - Clubs at `ST_A` or `ST_B` never enter percentage ties with `team`, so their internal ordering and
//!   remaining games are completely irrelevant unless an active `ST_L` tiebreaker reads them (`lazy`).
//! - Open `StrengthOfVictory` / `StrengthOfSchedule` steps among `ST_L` clubs are bounded and settled
//!   directly over the flow's base polyhedron via exact `i128` greedy maximization (`optimize_i128` +
//!   24-round Lagrangian multiplier updates `realise_exact`).
//! - 100% solver-free (`by_solver = false`): zero `HiGHS`, zero `pumpkin-core`, every `Sat` witness
//!   concretely verified by `standings_core::verify_completion`.

use std::collections::HashMap;
use std::time::Instant;

use standings_core::{
    ClinchTarget, MAX_TEAMS, Outcome, Procedure, RulesModule, SeasonIndex, SeasonState, StepId,
    StepNeeds, verify_completion,
};

use crate::cpsat::solver_available;
use crate::model::{IntModel, MipExpr, SolveResult};
use crate::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE, allowed_count};
use crate::points_bnb::{ExactSearchOutcome, points_branch_and_bound_with_status};

pub const ST_A: u8 = 1;
pub const ST_L: u8 = 2;
pub const ST_B: u8 = 4;
pub const ST_ALL: u8 = 7;

const CONCRETE_TRIES: u32 = 12;
const REALISE_ROUNDS: usize = 24;
const DEFAULT_REFINE_DEPTH: usize = 64;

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

#[derive(Clone)]
struct LinearComparison {
    weight: [i64; MAX_TEAMS],
    start: i64,
}

enum EvalAbort {
    TeamOut,
    NeedConf(usize),
    NeedGames(Vec<usize>),
}

enum RealiseResult {
    Witness(Vec<Outcome>),
    Impossible,
    Unknown,
}

struct StatusCtx<'a> {
    idx: &'a SeasonIndex,
    rules: &'a RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    all_ties: bool,
    use_conditional: bool,
    nfl_wc: bool,
    own_div: usize,
    conf: usize,
    t_pts: i64,
    t_games: i64,
    team_conf_num: i64,
    team_conf_den: i64,
    div_steps: Vec<StepId>,

    rivals: Vec<usize>,
    own_rivals: Vec<usize>,
    is_rival: [bool; MAX_TEAMS],
    division_order: Vec<usize>,

    level_pts: [i64; MAX_TEAMS],
    above_min: [i64; MAX_TEAMS],
    below_max: [i64; MAX_TEAMS],

    allowed: [u8; MAX_TEAMS],
    allowed_conf: [i32; MAX_TEAMS],
    to_level: [i64; MAX_TEAMS],
    level_settled: [i8; MAX_TEAMS],
    blocking: [bool; MAX_TEAMS],
    left: [i32; MAX_TEAMS],
    open_count: usize,

    // 2*n bipartite game-point flow buffers
    need_lo: [i32; 2 * MAX_TEAMS],
    need_hi: [i32; 2 * MAX_TEAMS],
    f_split: [bool; MAX_TEAMS],
    f_open: Vec<usize>,
    f_placed: Vec<i8>,
    f_to_home: Vec<i8>,
    f_home_node: Vec<usize>,
    f_away_node: Vec<usize>,
    f_hold: [i32; 2 * MAX_TEAMS],
    f_games: [Vec<usize>; 2 * MAX_TEAMS],
    f_count: usize,
    flow_seed: u32,

    nodes: usize,
    node_limit: usize,
    deadline: Option<Instant>,
    hit_limit: bool,
    hit_refine_limit: bool,
    allow_leaf_solver: bool,
    leaf_solver_calls: usize,
    leaf_solver_misses: usize,
    leaf_by_solver: bool,
    unverified_witness: Option<Vec<Outcome>>,
    search_depth: usize,
    refined: usize,
    refine_depth: usize,
    concrete_tries: u32,
}

impl<'a> StatusCtx<'a> {
    fn capture_flow(&mut self, s: &SeasonState) -> Option<Vec<Outcome>> {
        if !self.filter(s) || !self.feasible(s) {
            return None;
        }
        let mut res = s.result.clone();
        for k in 0..self.f_count {
            let g = self.f_open[k];
            res[g] = match self.f_to_home[k] {
                2 => Outcome::HomeWin,
                1 => Outcome::Tie,
                _ => Outcome::AwayWin,
            };
        }
        for out in &mut res {
            if *out == Outcome::Unplayed {
                *out = Outcome::HomeWin;
            }
        }
        Some(res)
    }

    #[inline]
    fn check_budget(&mut self) -> bool {
        if self.hit_limit {
            return true;
        }
        self.nodes += 1;
        if self.nodes > self.node_limit
            || ((self.nodes & 63) == 0 && self.deadline.is_some_and(|dl| Instant::now() >= dl))
        {
            self.hit_limit = true;
            return true;
        }
        false
    }

    #[inline]
    fn play(&mut self, s: &mut SeasonState, g: usize, out: Outcome) {
        s.apply(self.idx, g, out, None);
        self.left[self.idx.home[g]] -= 1;
        self.left[self.idx.away[g]] -= 1;
        self.open_count -= 1;
    }

    #[inline]
    fn undo(&mut self, s: &mut SeasonState, g: usize) {
        s.unapply(self.idx, g);
        self.left[self.idx.home[g]] += 1;
        self.left[self.idx.away[g]] += 1;
        self.open_count += 1;
    }

    fn open_conf_games(&self, s: &SeasonState, c: usize) -> i32 {
        let mut cnt = 0i32;
        for &g in &self.idx.team_games[c] {
            if s.result[g] == Outcome::Unplayed && self.idx.conference_game[g] {
                cnt += 1;
            }
        }
        cnt
    }

    fn filter(&mut self, s: &SeasonState) -> bool {
        let n = self.idx.n;
        for i in 0..n {
            self.f_split[i] = false;
            self.need_lo[n + i] = 0;
            self.need_hi[n + i] = 0;
            if !self.is_rival[i] {
                self.need_lo[i] = 0;
                self.need_hi[i] = 2 * self.left[i];
                continue;
            }
            let cur = s.pct_num(i);
            let hi = cur + 2 * i64::from(self.left[i]);
            let mut m = self.allowed[i];
            let mut lo2 = i64::MAX;
            let mut hi2 = i64::MIN;
            if (m & ST_B) != 0 {
                if cur <= self.below_max[i] {
                    lo2 = lo2.min(cur);
                    hi2 = hi2.max(hi.min(self.below_max[i]));
                } else {
                    m &= !ST_B;
                }
            }
            if (m & ST_L) != 0 {
                let lv = self.level_pts[i];
                if lv >= cur && lv <= hi {
                    lo2 = lo2.min(lv);
                    hi2 = hi2.max(lv);
                } else {
                    m &= !ST_L;
                }
            }
            if (m & ST_A) != 0 {
                if hi >= self.above_min[i] {
                    lo2 = lo2.min(cur.max(self.above_min[i]));
                    hi2 = hi2.max(hi);
                } else {
                    m &= !ST_A;
                }
            }
            if m == 0 {
                return false;
            }
            self.allowed[i] = m;
            self.need_lo[i] = (lo2 - cur) as i32;
            self.need_hi[i] = (hi2 - cur) as i32;
            if m == ST_L && self.allowed_conf[i] >= 0 {
                let open_conf = self.open_conf_games(s, i);
                let cur_conf = 2 * i32::from(s.cw[i]) + i32::from(s.ct[i]);
                let in_conf = self.allowed_conf[i] - cur_conf;
                let outside = (lo2 - cur) as i32 - in_conf;
                if in_conf < 0
                    || in_conf > 2 * open_conf
                    || outside < 0
                    || outside > 2 * (self.left[i] - open_conf)
                {
                    return false;
                }
                self.f_split[i] = true;
                self.need_lo[i] = in_conf;
                self.need_hi[i] = in_conf;
                self.need_lo[n + i] = outside;
                self.need_hi[n + i] = outside;
            }
        }
        true
    }

    #[inline]
    fn next_flow_rnd(&mut self) -> u32 {
        self.flow_seed = self.flow_seed.wrapping_mul(1103515245).wrapping_add(12345);
        self.flow_seed
    }

    fn pull(&mut self, c: usize) -> bool {
        let n2 = 2 * self.idx.n;
        let mut from = [-2i32; 2 * MAX_TEAMS];
        let mut prev = [0usize; 2 * MAX_TEAMS];
        let mut queue = [0usize; 2 * MAX_TEAMS];
        from[..n2].fill(-2);
        from[c] = -1;
        let mut head = 0usize;
        let mut tail = 1usize;
        queue[0] = c;
        while head < tail {
            let x = queue[head];
            head += 1;
            let len = self.f_games[x].len();
            for gi in 0..len {
                let k = self.f_games[x][gi];
                let hn = self.f_home_node[k];
                let an = self.f_away_node[k];
                if self.f_placed[k] < 2 {
                    self.f_placed[k] += 1;
                    if hn == x {
                        self.f_to_home[k] += 1;
                    }
                    let mut z = x;
                    while from[z] != -1 {
                        let via = from[z] as usize;
                        if self.f_home_node[via] == z {
                            self.f_to_home[via] -= 1;
                        } else {
                            self.f_to_home[via] += 1;
                        }
                        z = prev[z];
                    }
                    self.f_hold[c] += 1;
                    return true;
                }
                let y = if hn == x { an } else { hn };
                if from[y] != -2 {
                    continue;
                }
                let held = if hn == y {
                    self.f_to_home[k]
                } else {
                    self.f_placed[k] - self.f_to_home[k]
                };
                if held == 0 {
                    continue;
                }
                from[y] = k as i32;
                prev[y] = x;
                queue[tail] = y;
                tail += 1;
            }
        }
        false
    }

    fn place(&mut self, k: usize) -> bool {
        let n2 = 2 * self.idx.n;
        let mut from = [-2i32; 2 * MAX_TEAMS];
        let mut prev = [0usize; 2 * MAX_TEAMS];
        let mut queue = [0usize; 2 * MAX_TEAMS];
        from[..n2].fill(-2);
        let swap = self.flow_seed != 0 && (self.next_flow_rnd() >> 31) != 0;
        let h = self.f_home_node[k];
        let a = self.f_away_node[k];
        let (first, second) = if swap { (a, h) } else { (h, a) };
        from[first] = -1;
        let mut head = 0usize;
        let mut tail = 1usize;
        queue[0] = first;
        if second != first {
            from[second] = -1;
            queue[tail] = second;
            tail += 1;
        }
        while head < tail {
            let c = queue[head];
            head += 1;
            if self.f_hold[c] < self.need_hi[c] {
                self.f_hold[c] += 1;
                let mut d = c;
                loop {
                    let via = from[d];
                    if via == -1 {
                        self.f_placed[k] += 1;
                        if d == h {
                            self.f_to_home[k] += 1;
                        }
                        return true;
                    }
                    let v_idx = via as usize;
                    if self.f_home_node[v_idx] == d {
                        self.f_to_home[v_idx] += 1;
                    } else {
                        self.f_to_home[v_idx] -= 1;
                    }
                    d = prev[d];
                }
            }
            let len = self.f_games[c].len();
            for gi in 0..len {
                let x = self.f_games[c][gi];
                if x == k {
                    continue;
                }
                let xh = self.f_home_node[x];
                let xa = self.f_away_node[x];
                let held = if xh == c {
                    self.f_to_home[x]
                } else {
                    self.f_placed[x] - self.f_to_home[x]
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
        false
    }

    fn feasible(&mut self, s: &SeasonState) -> bool {
        let n = self.idx.n;
        let n2 = 2 * n;
        self.f_count = 0;
        for i in 0..n2 {
            self.f_games[i].clear();
            self.f_hold[i] = 0;
        }
        for g in 0..self.idx.game_ids.len() {
            if s.result[g] != Outcome::Unplayed {
                continue;
            }
            let k = self.f_count;
            self.f_placed[k] = 0;
            self.f_to_home[k] = 0;
            let outside = if self.idx.conference_game[g] { 0 } else { n };
            let h = self.idx.home[g] + if self.f_split[self.idx.home[g]] { outside } else { 0 };
            let a = self.idx.away[g] + if self.f_split[self.idx.away[g]] { outside } else { 0 };
            self.f_home_node[k] = h;
            self.f_away_node[k] = a;
            self.f_games[h].push(k);
            self.f_games[a].push(k);
            self.f_open[k] = g;
            self.f_count += 1;
        }
        for c in 0..n2 {
            while self.f_hold[c] < self.need_lo[c] {
                if !self.pull(c) {
                    return false;
                }
            }
        }
        if self.flow_seed != 0 && self.f_count > 0 {
            for _round in 0..2 {
                let offset = (self.next_flow_rnd() as usize) % self.f_count;
                for j in 0..self.f_count {
                    let k = (j + offset) % self.f_count;
                    if self.f_placed[k] < 2 && !self.place(k) {
                        return false;
                    }
                }
            }
        }
        for k in 0..self.f_count {
            while self.f_placed[k] < 2 {
                if !self.place(k) {
                    return false;
                }
            }
        }
        true
    }

    fn take_point(&mut self, y: usize, f_fixed: &[bool; 2 * MAX_TEAMS]) -> bool {
        let n2 = 2 * self.idx.n;
        let mut from = [-2i32; 2 * MAX_TEAMS];
        let mut prev = [0usize; 2 * MAX_TEAMS];
        let mut queue = [0usize; 2 * MAX_TEAMS];
        from[..n2].fill(-2);
        from[y] = -1;
        let mut head = 0usize;
        let mut tail = 1usize;
        queue[0] = y;
        while head < tail {
            let x = queue[head];
            head += 1;
            let len = self.f_games[x].len();
            for gi in 0..len {
                let k = self.f_games[x][gi];
                let hn = self.f_home_node[k];
                let an = self.f_away_node[k];
                let z = if hn == x { an } else { hn };
                if from[z] != -2 {
                    continue;
                }
                let held = if hn == z {
                    self.f_to_home[k]
                } else {
                    self.f_placed[k] - self.f_to_home[k]
                };
                if held == 0 {
                    continue;
                }
                from[z] = k as i32;
                prev[z] = x;
                if !f_fixed[z] && self.f_hold[z] > self.need_lo[z] {
                    let mut c = z;
                    while from[c] != -1 {
                        let via = from[c] as usize;
                        if self.f_home_node[via] == c {
                            self.f_to_home[via] -= 1;
                        } else {
                            self.f_to_home[via] += 1;
                        }
                        c = prev[c];
                    }
                    self.f_hold[z] -= 1;
                    self.f_hold[y] += 1;
                    return true;
                }
                queue[tail] = z;
                tail += 1;
            }
        }
        false
    }

    fn optimize_i128(&mut self, s: &SeasonState, w: &[i128; MAX_TEAMS]) -> Option<i128> {
        if !self.filter(s) || !self.feasible(s) {
            return None;
        }
        let n = self.idx.n;
        let n2 = 2 * n;
        let mut by_weight: Vec<usize> = (0..n2)
            .filter(|&c| !self.f_games[c].is_empty())
            .collect();
        by_weight.sort_by(|&a, &b| w[b % n].cmp(&w[a % n]));
        let mut f_fixed = [false; 2 * MAX_TEAMS];
        let mut total = 0i128;
        for y in by_weight {
            f_fixed[y] = true;
            while self.f_hold[y] < self.need_hi[y] && self.take_point(y, &f_fixed) {}
            total += w[y % n] * i128::from(self.f_hold[y]);
        }
        Some(total)
    }

    fn settle_ties_status(&mut self, s: &SeasonState) -> bool {
        let n = self.idx.n;
        let t_num = self.t_pts;
        let t_g = self.t_games;
        self.level_settled.fill(0);
        self.blocking.fill(0usize != 0);
        self.to_level.fill(-1);

        let can_be_level = |i: usize, allowed: &[u8; MAX_TEAMS], left: &[i32; MAX_TEAMS]| -> bool {
            if self.is_rival[i] && (allowed[i] & ST_L) == 0 {
                return false;
            }
            let lo = s.pct_num(i);
            let g_i = i64::from(self.idx.scheduled_games_count[i]);
            lo * t_g <= t_num * g_i && (lo + 2 * i64::from(left[i])) * t_g >= t_num * g_i
        };

        for &i in &self.rivals {
            let lv = t_num * i64::from(self.idx.scheduled_games_count[i]);
            if can_be_level(i, &self.allowed, &self.left) && lv % t_g == 0 {
                self.to_level[i] = lv / t_g - s.pct_num(i);
            }
        }

        let part_lo = |c: usize, open_in: i64| -> i64 {
            if self.use_conditional && self.to_level[c] >= 0 {
                (self.to_level[c] - 2 * (i64::from(self.left[c]) - open_in)).max(0)
            } else {
                0
            }
        };
        let part_hi = |c: usize, open_in: i64| -> i64 {
            if self.use_conditional && self.to_level[c] >= 0 {
                (2 * open_in).min(self.to_level[c])
            } else {
                2 * open_in
            }
        };

        let h2h_range = |c: usize, set: &[usize]| -> (i64, i64, i64) {
            let mut set_mask = 0u64;
            for &o in set {
                set_mask |= 1u64 << o;
            }
            let mut num = 0i64;
            let mut den = 0i64;
            let mut open = 0i64;
            for &o in set {
                if o == c {
                    continue;
                }
                let w = i64::from(s.h2h_w[c * MAX_TEAMS + o]);
                let l = i64::from(s.h2h_w[o * MAX_TEAMS + c]);
                let t = i64::from(s.h2h_t[c * MAX_TEAMS + o]);
                num += 2 * w + t;
                den += 2 * (w + l + t);
            }
            for &g in &self.idx.team_games[c] {
                if s.result[g] == Outcome::Unplayed
                    && (set_mask & (1u64 << self.idx.opponent(g, c))) != 0
                {
                    open += 1;
                }
            }
            (num + part_lo(c, open), num + part_hi(c, open), den + 2 * open)
        };

        let division_range = |c: usize| -> (i64, i64, i64) {
            let mut open = 0i64;
            for &g in &self.idx.team_games[c] {
                if s.result[g] == Outcome::Unplayed && self.idx.division_game[g] {
                    open += 1;
                }
            }
            let num = 2 * i64::from(s.dw[c]) + i64::from(s.dt[c]);
            let den = 2 * (i64::from(s.dw[c] + s.dl[c] + s.dt[c]) + open);
            (num + part_lo(c, open), num + part_hi(c, open), den)
        };

        let common_ranges = |set: &[usize]| -> Vec<(i64, i64, i64)> {
            let mut common_mask = !0u64;
            for &z in set {
                common_mask &= self.idx.scheduled_opp_mask[z];
            }
            set.iter()
                .map(|&c| {
                    let mut num = 0i64;
                    let mut den = 0i64;
                    let mut open = 0i64;
                    for &g in &self.idx.team_games[c] {
                        let opp = self.idx.opponent(g, c);
                        if (common_mask & (1u64 << opp)) == 0 {
                            continue;
                        }
                        den += 2;
                        let r = s.result[g];
                        if r == Outcome::Unplayed {
                            open += 1;
                        } else {
                            let hp = i64::from(r.home_points());
                            num += if self.idx.home[g] == c { hp } else { 2 - hp };
                        }
                    }
                    (num + part_lo(c, open), num + part_hi(c, open), den)
                })
                .collect()
        };

        let conference_range = |c: usize| -> (i64, i64, i64) {
            let mut open = 0i64;
            for &g in &self.idx.team_games[c] {
                if s.result[g] == Outcome::Unplayed && self.idx.conference_game[g] {
                    open += 1;
                }
            }
            let den = 2 * i64::from(self.idx.scheduled_conf_games_count[c]);
            if c != self.team
                && self.allowed_conf[c] >= 0
                && self.allowed[c] == ST_L
                && self.to_level[c] >= 0
            {
                return (i64::from(self.allowed_conf[c]), i64::from(self.allowed_conf[c]), den);
            }
            let num = 2 * i64::from(s.cw[c]) + i64::from(s.ct[c]);
            (num + part_lo(c, open), num + part_hi(c, open), den)
        };

        let not_picked_first = |c: usize, set: &[usize], ahead: &[usize]| -> bool {
            let Some(c_pos) = set.iter().position(|&x| x == c) else {
                return false;
            };
            for &st in &self.div_steps {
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

        let mut any = false;
        let own_lvl: Vec<usize> = self
            .own_rivals
            .iter()
            .copied()
            .filter(|&i| can_be_level(i, &self.allowed, &self.left))
            .collect();
        let own_settles = self.target != ClinchTarget::Playoffs || self.nfl_wc;
        if own_settles && !own_lvl.is_empty() {
            let mut full_own = Vec::with_capacity(1 + own_lvl.len());
            full_own.push(self.team);
            full_own.extend_from_slice(&own_lvl);
            for &x in &own_lvl {
                let ok = if self.want_make {
                    all_behind(&[self.team], &[x], &full_own)
                } else {
                    all_behind(&[x], &[self.team], &full_own)
                };
                if !ok {
                    self.blocking[x] = true;
                } else {
                    self.level_settled[x] = if self.want_make { 1 } else { -1 };
                    any = true;
                }
            }
        }

        if self.target == ClinchTarget::Division || self.team_conf_den == 0 || !self.nfl_wc {
            return any;
        }

        if !self.want_make && self.target == ClinchTarget::Playoffs {
            let ahead_own = self
                .own_rivals
                .iter()
                .filter(|&&i| {
                    let g_i = i64::from(self.idx.scheduled_games_count[i]);
                    ((self.allowed[i] & ST_A) != 0
                        && (s.pct_num(i) + 2 * i64::from(self.left[i])) * t_g > t_num * g_i)
                        || (can_be_level(i, &self.allowed, &self.left)
                            && self.level_settled[i] != -1)
                })
                .count();
            if ahead_own > 1 {
                return any;
            }
        }

        if (0..n).any(|i| {
            self.is_rival[i]
                && can_be_level(i, &self.allowed, &self.left)
                && self.idx.scheduled_conf_games_count[i] == 0
        }) {
            return any;
        }

        let other_divs: Vec<usize> = self.idx.divs_of_conf[self.conf]
            .iter()
            .copied()
            .filter(|&d| d != self.own_div)
            .collect();
        let mut level_in: Vec<Vec<usize>> = Vec::with_capacity(other_divs.len());
        let mut can_tie_conf: Vec<bool> = Vec::with_capacity(other_divs.len());
        for &d in &other_divs {
            let lv: Vec<usize> = self.idx.div_teams[d]
                .iter()
                .filter(|&i| can_be_level(i, &self.allowed, &self.left))
                .collect();
            let ties_c = lv.iter().any(|&z| {
                let (c_lo, c_hi, c_den) = conference_range(z);
                c_lo * self.team_conf_den <= self.team_conf_num * c_den
                    && c_hi * self.team_conf_den >= self.team_conf_num * c_den
            });
            level_in.push(lv);
            can_tie_conf.push(ties_c);
        }

        for (d_idx, level) in level_in.iter().enumerate() {
            if level.is_empty() {
                continue;
            }
            let alone = !(0..other_divs.len()).any(|j| j != d_idx && can_tie_conf[j]);
            let mut sure: Vec<usize> = Vec::new();
            for &x in level {
                let (c_lo, c_hi, c_den) = conference_range(x);
                let team_won = s.h2h_w[self.team * MAX_TEAMS + x];
                let x_won = s.h2h_w[x * MAX_TEAMS + self.team];
                let tied = s.h2h_t[self.team * MAX_TEAMS + x];
                let worst = c_lo * self.team_conf_den;
                let best = c_hi * self.team_conf_den;
                let team_pct = self.team_conf_num * c_den;
                if if self.want_make { team_won > 0 } else { x_won > 0 } {
                    continue;
                }
                if if self.want_make {
                    worst > team_pct
                } else {
                    best < team_pct
                } {
                    sure.push(x);
                    continue;
                }
                if !alone
                    || if self.want_make {
                        worst < team_pct
                    } else {
                        best > team_pct
                    }
                {
                    continue;
                }
                if (if self.want_make { x_won } else { team_won }) > 0 && tied == 0 {
                    sure.push(x);
                    continue;
                }
                if x_won + team_won + tied > 0 {
                    continue;
                }
                let (ahead_c, behind_c) = if self.want_make {
                    (x, self.team)
                } else {
                    (self.team, x)
                };
                let cr = common_ranges(&[ahead_c, behind_c]);
                if cr[0].2 >= 8 && cr[1].2 >= 8 && cr[0].0 * cr[1].2 > cr[1].1 * cr[0].2 {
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
            let ok = if self.want_make {
                all_behind(&unsure, &sure, level)
            } else {
                all_behind(&sure, &unsure, level)
            };
            if !ok {
                for &i in level {
                    self.blocking[i] = true;
                }
                continue;
            }
            any = true;
            for &i in &sure {
                self.level_settled[i] = if self.want_make { 1 } else { -1 };
            }
        }
        any
    }

    fn count_bound(&self) -> bool {
        let mut rivals_cnt = 0usize;
        let mut total = 0usize;
        let mut per_div = [0usize; 16];
        for &i in &self.rivals {
            let m = self.allowed[i];
            let counts_here = if self.want_make {
                (m & ST_B) == 0 && ((m & ST_L) == 0 || self.level_settled[i] == 1)
            } else {
                (m & ST_A) != 0 || ((m & ST_L) != 0 && self.level_settled[i] != -1)
            };
            if !counts_here {
                continue;
            }
            total += 1;
            per_div[self.idx.div_of[i]] += 1;
            if self.idx.div_of[i] == self.own_div {
                rivals_cnt += 1;
            }
        }
        let mut as_wc = total;
        for &k in &per_div {
            if k > 0 {
                as_wc -= 1;
            }
        }
        let wc = self.rules.wild_cards;
        if self.want_make {
            match self.target {
                ClinchTarget::Division => rivals_cnt == 0,
                ClinchTarget::TopSeed => total == 0,
                ClinchTarget::Playoffs => rivals_cnt == 0 || as_wc <= wc.saturating_sub(1),
            }
        } else {
            match self.target {
                ClinchTarget::Division => rivals_cnt > 0,
                ClinchTarget::TopSeed => total > 0,
                ClinchTarget::Playoffs => rivals_cnt > 0 && as_wc >= wc,
            }
        }
    }

    fn force_losses_status(&mut self, s: &mut SeasonState, forced: &mut Vec<usize>) -> Option<bool> {
        let mut no_room = [false; MAX_TEAMS];
        for &i in &self.rivals {
            let limit = self.t_pts * i64::from(self.idx.scheduled_games_count[i]);
            let most = if self.level_settled[i] == 1 || (self.allowed[i] & ST_L) == 0 {
                (limit - 1).div_euclid(self.t_games)
            } else {
                limit.div_euclid(self.t_games)
            };
            if s.pct_num(i) > most {
                return None;
            }
            if s.pct_num(i) == most && self.left[i] > 0 {
                no_room[i] = true;
            }
        }
        let mut progressed = false;
        let rivals_copy = self.rivals.clone();
        for i in rivals_copy {
            if !no_room[i] {
                continue;
            }
            for g_idx in 0..self.idx.team_games[i].len() {
                let g = self.idx.team_games[i][g_idx];
                if s.result[g] != Outcome::Unplayed {
                    continue;
                }
                let opp = self.idx.opponent(g, i);
                if no_room[opp] {
                    return None;
                }
                let out = if self.idx.home[g] == i {
                    Outcome::AwayWin
                } else {
                    Outcome::HomeWin
                };
                self.play(s, g, out);
                forced.push(g);
                progressed = true;
            }
        }
        Some(progressed)
    }

    fn pick_status_game(&self, s: &SeasonState, only: Option<usize>) -> Option<usize> {
        let mut weight = [0i32; MAX_TEAMS];
        for &i in &self.rivals {
            if self.left[i] > 0 && self.allowed[i] == ST_L && only.is_none_or(|o| o == i) {
                weight[i] = 1;
            }
        }
        let mut best: Option<usize> = None;
        let mut best_score = i32::MIN;
        for i in 0..self.idx.n {
            if weight[i] == 0 {
                continue;
            }
            for &g in &self.idx.team_games[i] {
                if s.result[g] != Outcome::Unplayed {
                    continue;
                }
                let h = self.idx.home[g];
                let a = self.idx.away[g];
                let opp = if h == i { a } else { h };
                if only.is_some() && !self.idx.division_game[g] && self.allowed[opp] != ST_L {
                    continue;
                }
                let score = (i32::from(self.blocking[h]) + i32::from(self.blocking[a])) * 4096
                    + (weight[h] + weight[a]) * 64
                    - self.left[h]
                    - self.left[a];
                if score > best_score {
                    best_score = score;
                    best = Some(g);
                }
            }
        }
        best
    }

    fn try_order(&self, s: &SeasonState, g: usize) -> [Outcome; 3] {
        let h = self.idx.home[g];
        let a = self.idx.away[g];
        let h_lvl = self.is_rival[h] && (self.allowed[h] & ST_L) != 0;
        let a_lvl = self.is_rival[a] && (self.allowed[a] & ST_L) != 0;
        let concentrate = self.want_make == (self.target == ClinchTarget::Playoffs);
        let home_first = if h_lvl && a_lvl {
            let ph = s.pct_num(h) * i64::from(self.idx.scheduled_games_count[a]);
            let pa = s.pct_num(a) * i64::from(self.idx.scheduled_games_count[h]);
            if concentrate { ph >= pa } else { ph <= pa }
        } else if h_lvl {
            !self.want_make
        } else if a_lvl {
            self.want_make
        } else {
            true
        };
        if home_first {
            [Outcome::HomeWin, Outcome::AwayWin, Outcome::Tie]
        } else {
            [Outcome::AwayWin, Outcome::HomeWin, Outcome::Tie]
        }
    }

    #[inline]
    fn side_of(&self, c: usize) -> i32 {
        if !self.is_rival[c] {
            0
        } else if self.allowed[c] == ST_A {
            1
        } else if self.allowed[c] == ST_B {
            -1
        } else {
            0
        }
    }

    #[inline]
    fn is_settled_for_tie(&self, c: usize, s: &SeasonState) -> bool {
        if self.is_rival[c] {
            self.allowed[c] != ST_L
        } else if c == self.team {
            false
        } else {
            let g_c = i64::from(self.idx.scheduled_games_count[c]);
            let t_den = 2 * self.t_games;
            (s.pct_num(c) + 2 * i64::from(self.left[c])) * t_den < self.t_pts * 2 * g_c
                || s.pct_num(c) * t_den > self.t_pts * 2 * g_c
        }
    }

    fn own_division_order(&mut self, s: &SeasonState) -> Result<[i8; MAX_TEAMS], usize> {
        let mut div_clubs: Vec<usize> = self.idx.div_teams[self.own_div].iter().collect();
        div_clubs.sort_by_key(|&c| -self.side_of(c));
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for c in div_clubs {
            if let Some(last) = groups.last_mut()
                && self.side_of(last[0]) == self.side_of(c)
            {
                last.push(c);
            } else {
                groups.push(vec![c]);
            }
        }

        let mut before = [true; MAX_TEAMS];
        let mut after = [true; MAX_TEAMS];
        let mut choices: Vec<(usize, usize)> = Vec::new();
        for ways in 0..200 {
            if ways == 199 {
                return Ok([0i8; MAX_TEAMS]);
            }
            let mut depth = 0usize;
            let mut order: Vec<usize> = Vec::with_capacity(4);
            let mut g_copy = groups.clone();
            let mut abort_game: Option<usize> = None;

            while !g_copy.is_empty() {
                if g_copy[0].len() == 1 {
                    order.push(g_copy.remove(0)[0]);
                    continue;
                }
                let grp = g_copy[0].clone();
                if grp.iter().all(|&c| c != self.team && self.allowed[c] != ST_L) {
                    let w = grp[0];
                    order.push(w);
                    g_copy[0].retain(|&x| x != w);
                    continue;
                }
                match self.eval_own_div_tie(s, &grp, &mut choices, &mut depth) {
                    Ok(w) => {
                        order.push(w);
                        g_copy[0].retain(|&x| x != w);
                        if g_copy[0].is_empty() {
                            g_copy.remove(0);
                        }
                    }
                    Err(g) => {
                        abort_game = Some(g);
                        break;
                    }
                }
            }
            if let Some(g) = abort_game {
                return Err(g);
            }
            let at = order.iter().position(|&x| x == self.team).unwrap_or(0);
            for &i in &self.own_rivals {
                if order.iter().position(|&x| x == i).unwrap_or(0) < at {
                    after[i] = false;
                } else {
                    before[i] = false;
                }
            }
            choices.truncate(depth);
            while let Some(&(pick, arity)) = choices.last() {
                if pick + 1 == arity {
                    choices.pop();
                } else {
                    break;
                }
            }
            let Some(last) = choices.last_mut() else {
                break;
            };
            last.0 += 1;
        }
        let mut out = [0i8; MAX_TEAMS];
        for &i in &self.own_rivals {
            out[i] = if before[i] {
                1
            } else if after[i] {
                -1
            } else {
                0
            };
        }
        Ok(out)
    }

    fn eval_own_div_tie(
        &self,
        s: &SeasonState,
        clubs: &[usize],
        choices: &mut Vec<(usize, usize)>,
        depth: &mut usize,
    ) -> Result<usize, usize> {
        let mut set: Vec<usize> = clubs.to_vec();
        loop {
            let steps = if set.len() == 2 {
                self.rules.division.two_club
            } else {
                self.rules.division.multi_club
            };
            let mut restarted = false;
            for step in steps {
                if step.needs().is_some() {
                    if *depth == choices.len() {
                        choices.push((0, set.len()));
                    }
                    let pick = choices[*depth].0;
                    *depth += 1;
                    return Ok(set[pick]);
                }
                let survivors = match self.apply_step_simple(s, &set, *step) {
                    Ok(sv) => sv,
                    Err(g) => return Err(g),
                };
                if survivors.len() == 1 {
                    return Ok(survivors[0]);
                }
                if survivors.len() < set.len() {
                    set = survivors;
                    restarted = true;
                    break;
                }
            }
            if !restarted {
                return Ok(set[0]);
            }
        }
    }

    fn apply_step_simple(
        &self,
        s: &SeasonState,
        clubs: &[usize],
        step: StepId,
    ) -> Result<Vec<usize>, usize> {
        let mut set_mask = 0u64;
        for &c in clubs {
            set_mask |= 1u64 << c;
        }
        match step {
            StepId::HeadToHead => {
                for &c in clubs {
                    for &g in &self.idx.team_games[c] {
                        if s.result[g] == Outcome::Unplayed
                            && (set_mask & (1u64 << self.idx.opponent(g, c))) != 0
                        {
                            return Err(g);
                        }
                    }
                }
                let mut num = Vec::with_capacity(clubs.len());
                let mut den = Vec::with_capacity(clubs.len());
                for &c in clubs {
                    let mut a = 0i64;
                    let mut b = 0i64;
                    for &o in clubs {
                        if o == c {
                            continue;
                        }
                        let w = i64::from(s.h2h_w[c * MAX_TEAMS + o]);
                        let l = i64::from(s.h2h_w[o * MAX_TEAMS + c]);
                        let t = i64::from(s.h2h_t[c * MAX_TEAMS + o]);
                        a += 2 * w + t;
                        b += 2 * (w + l + t);
                    }
                    num.push(a);
                    den.push(b);
                }
                Ok(best_ratio_vec(clubs, &num, &den))
            }
            StepId::DivisionRecord => {
                for &c in clubs {
                    for &g in &self.idx.team_games[c] {
                        if s.result[g] == Outcome::Unplayed && self.idx.division_game[g] {
                            return Err(g);
                        }
                    }
                }
                let num: Vec<i64> = clubs
                    .iter()
                    .map(|&c| 2 * i64::from(s.dw[c]) + i64::from(s.dt[c]))
                    .collect();
                let den: Vec<i64> = clubs
                    .iter()
                    .map(|&c| 2 * i64::from(s.dw[c] + s.dl[c] + s.dt[c]))
                    .collect();
                Ok(best_ratio_vec(clubs, &num, &den))
            }
            StepId::CommonGames { minimum } => {
                let mut common_mask = !0u64;
                for &c in clubs {
                    common_mask &= self.idx.scheduled_opp_mask[c];
                }
                for &c in clubs {
                    for &g in &self.idx.team_games[c] {
                        if s.result[g] == Outcome::Unplayed
                            && (common_mask & (1u64 << self.idx.opponent(g, c))) != 0
                        {
                            return Err(g);
                        }
                    }
                }
                let mut num = Vec::with_capacity(clubs.len());
                let mut den = Vec::with_capacity(clubs.len());
                for &c in clubs {
                    let mut pts = 0i64;
                    let mut cnt = 0usize;
                    for &g in &self.idx.team_games[c] {
                        if s.result[g] == Outcome::Unplayed
                            || (common_mask & (1u64 << self.idx.opponent(g, c))) == 0
                        {
                            continue;
                        }
                        cnt += 1;
                        let hp = i64::from(s.result[g].home_points());
                        pts += if self.idx.home[g] == c { hp } else { 2 - hp };
                    }
                    if cnt < usize::from(minimum) {
                        return Ok(clubs.to_vec());
                    }
                    num.push(pts);
                    den.push(2 * cnt as i64);
                }
                Ok(best_ratio_vec(clubs, &num, &den))
            }
            StepId::ConferenceRecord => {
                for &c in clubs {
                    for &g in &self.idx.team_games[c] {
                        if s.result[g] == Outcome::Unplayed && self.idx.conference_game[g] {
                            return Err(g);
                        }
                    }
                }
                let num: Vec<i64> = clubs
                    .iter()
                    .map(|&c| 2 * i64::from(s.cw[c]) + i64::from(s.ct[c]))
                    .collect();
                let den: Vec<i64> = clubs
                    .iter()
                    .map(|&c| 2 * i64::from(s.cw[c] + s.cl[c] + s.ct[c]))
                    .collect();
                Ok(best_ratio_vec(clubs, &num, &den))
            }
            StepId::StrengthOfVictory | StepId::StrengthOfSchedule => {
                let is_sov = step == StepId::StrengthOfVictory;
                for &c in clubs {
                    for &g in &self.idx.team_games[c] {
                        if s.result[g] == Outcome::Unplayed {
                            return Err(g);
                        }
                    }
                }
                // Check if any unplayed game touches any counted opponent
                let mut opp_mask = 0u64;
                for &c in clubs {
                    opp_mask |= if is_sov {
                        s.beaten_mask[c]
                    } else {
                        s.played_opp_mask[c]
                    };
                }
                for o in 0..self.idx.n {
                    if (opp_mask & (1u64 << o)) != 0 {
                        for &g in &self.idx.team_games[o] {
                            if s.result[g] == Outcome::Unplayed {
                                return Err(g);
                            }
                        }
                    }
                }
                let mut num = Vec::with_capacity(clubs.len());
                let mut den = Vec::with_capacity(clubs.len());
                for &c in clubs {
                    let mut a = 0i64;
                    let mut b = 0i64;
                    for &g in &self.idx.team_games[c] {
                        let hp = s.result[g].home_points();
                        let won = (self.idx.home[g] == c && hp == 2)
                            || (self.idx.away[g] == c && hp == 0);
                        if is_sov && !won {
                            continue;
                        }
                        let o = self.idx.opponent(g, c);
                        a += s.pct_num(o);
                        b += s.pct_den(o);
                    }
                    num.push(a);
                    den.push(if b == 0 && is_sov { 1 } else { b });
                }
                Ok(best_ratio_vec(clubs, &num, &den))
            }
            _ => Ok(clubs.to_vec()),
        }
    }

    fn try_concrete(&mut self, s: &SeasonState, seed_val: u32) -> Option<Vec<Outcome>> {
        self.flow_seed = seed_val;
        let ok = self.filter(s) && self.feasible(s);
        self.flow_seed = 0;
        if !ok {
            return None;
        }
        let mut concrete = s.clone();
        for k in 0..self.f_count {
            let g = self.f_open[k];
            let out = match self.f_to_home[k] {
                2 => Outcome::HomeWin,
                1 => Outcome::Tie,
                _ => Outcome::AwayWin,
            };
            concrete.apply(self.idx, g, out, None);
        }
        if verify_completion(
            self.idx,
            &concrete,
            self.rules,
            self.team,
            self.target,
            self.want_make,
            self.all_ties,
            None,
        ) {
            Some(concrete.result)
        } else {
            None
        }
    }

    fn realise_exact(
        &mut self,
        s: &SeasonState,
        comparisons: &[LinearComparison],
        judge_it: bool,
    ) -> RealiseResult {
        if self.open_count == 0 || comparisons.is_empty() {
            return RealiseResult::Unknown;
        }
        let m = comparisons.len();
        let n = self.idx.n;
        let mut lambda = vec![1024.0f64; m];
        let mut vals = vec![0i128; m];
        let mut judged = 0usize;

        for _round in 0..REALISE_ROUNDS {
            let mut w_sum = [0i128; MAX_TEAMS];
            let mut start_sum = 0i128;
            for k in 0..m {
                let lam = (lambda[k].round() as i128).max(1);
                start_sum += lam * i128::from(comparisons[k].start);
                for o in 0..n {
                    let wo = comparisons[k].weight[o];
                    if wo != 0 {
                        w_sum[o] += lam * i128::from(wo);
                    }
                }
            }
            let Some(opt) = self.optimize_i128(s, &w_sum) else {
                return RealiseResult::Impossible;
            };
            if start_sum + opt < 0 {
                return RealiseResult::Impossible;
            }
            let mut lowest = i128::MAX;
            let mut biggest = 1.0f64;
            for k in 0..m {
                let mut v = i128::from(comparisons[k].start);
                for o in 0..n {
                    let wo = comparisons[k].weight[o];
                    if wo != 0 {
                        let pts_o = i128::from(self.f_hold[o] + self.f_hold[n + o]);
                        v += i128::from(wo) * pts_o;
                    }
                }
                vals[k] = v;
                if v < lowest {
                    lowest = v;
                }
                let av = (v as f64).abs();
                if av > biggest {
                    biggest = av;
                }
            }
            if lowest >= 0 && judge_it && judged < 3 {
                judged += 1;
                let mut concrete = s.clone();
                for k in 0..self.f_count {
                    let g = self.f_open[k];
                    let out = match self.f_to_home[k] {
                        2 => Outcome::HomeWin,
                        1 => Outcome::Tie,
                        _ => Outcome::AwayWin,
                    };
                    concrete.apply(self.idx, g, out, None);
                }
                if verify_completion(
                    self.idx,
                    &concrete,
                    self.rules,
                    self.team,
                    self.target,
                    self.want_make,
                    self.all_ties,
                    None,
                ) {
                    return RealiseResult::Witness(concrete.result);
                }
            }
            if m == 1 {
                break;
            }
            let shift = if lowest >= 0 { 1.0 } else { 0.0 };
            for k in 0..m {
                let next = lambda[k] * (-1.5 * ((vals[k] as f64) - shift) / biggest).exp();
                lambda[k] = next.round().clamp(1.0, (1u32 << 20) as f64);
            }
        }
        RealiseResult::Unknown
    }

    /// Leaf ternary integer program (`D82`, `exact.ts:1719-1773` + `milp.ts:40-75`):
    /// settles open SOV/SOS linear comparisons over the flow network's `{0, 1, 2}` game variables
    /// with BOTH `presolve = "on"` and `presolve = "off"` (`verify_presolve_off = true`).
    fn solve_comparisons(
        &mut self,
        s: &SeasonState,
        comparisons: &[LinearComparison],
        judge_it: bool,
    ) -> RealiseResult {
        if !self.allow_leaf_solver
            || self.leaf_solver_calls >= 128
            || self.leaf_solver_misses >= 16
            || !solver_available()
        {
            return RealiseResult::Unknown;
        }
        if !self.filter(s) || !self.feasible(s) {
            return RealiseResult::Impossible;
        }
        if self.f_count == 0 {
            return RealiseResult::Unknown;
        }
        let rem_secs = match self.deadline {
            Some(dl) => {
                let now = Instant::now();
                if now >= dl {
                    return RealiseResult::Unknown;
                }
                (dl - now).as_secs_f64()
            }
            None => 0.5,
        };
        if rem_secs < 0.01 {
            return RealiseResult::Unknown;
        }
        self.leaf_solver_calls += 1;
        let solve_secs = rem_secs.clamp(0.02, 0.5).min(rem_secs);

        let mut model = IntModel::new();
        model.verify_presolve_off = true;
        model.verify_grace_secs = (rem_secs - 0.02).clamp(0.0, 0.5);

        let cols: Vec<i32> = (0..self.f_count).map(|_| model.add_int_var(0, 2)).collect();
        let mut check_rows: Vec<(Vec<(usize, i64)>, i64)> = Vec::new();

        let n2 = 2 * self.idx.n;
        for c in 0..n2 {
            let gs = &self.f_games[c];
            if gs.is_empty() || (self.need_lo[c] <= 0 && self.need_hi[c] >= 2 * gs.len() as i32) {
                continue;
            }
            let mut expr = MipExpr::constant(0);
            let mut terms_vec: Vec<(usize, i64)> = Vec::with_capacity(gs.len());
            let mut away = 0i64;
            for &k in gs {
                if self.f_home_node[k] == c {
                    expr.add_term(cols[k], 1);
                    terms_vec.push((k, 1));
                } else {
                    expr.add_term(cols[k], -1);
                    terms_vec.push((k, -1));
                    away += 2;
                }
            }
            if self.need_lo[c] > 0 {
                let min_rhs = i64::from(self.need_lo[c]) - away;
                model.add_ge(&expr, min_rhs);
                check_rows.push((terms_vec.clone(), min_rhs));
            }
            if self.need_hi[c] < 2 * gs.len() as i32 {
                let max_rhs = i64::from(self.need_hi[c]) - away;
                model.add_le(&expr, max_rhs);
                let neg_terms: Vec<(usize, i64)> = terms_vec.into_iter().map(|(k, v)| (k, -v)).collect();
                check_rows.push((neg_terms, -max_rhs));
            }
        }

        for cmp in comparisons {
            let mut expr = MipExpr::constant(0);
            let mut terms_vec: Vec<(usize, i64)> = Vec::new();
            let mut constant = cmp.start;
            for k in 0..self.f_count {
                let g = self.f_open[k];
                let hw = cmp.weight[self.idx.home[g]];
                let aw = cmp.weight[self.idx.away[g]];
                constant += 2 * aw;
                if hw != aw {
                    expr.add_term(cols[k], hw - aw);
                    terms_vec.push((k, hw - aw));
                }
            }
            let min_rhs = -constant;
            model.add_ge(&expr, min_rhs);
            check_rows.push((terms_vec, min_rhs));
        }

        let mut sol_buf = Vec::new();
        match model.solve_timed(solve_secs, &mut sol_buf) {
            SolveResult::Infeasible => {
                self.leaf_by_solver = true;
                RealiseResult::Impossible
            }
            SolveResult::Feasible => {
                if !judge_it {
                    return RealiseResult::Unknown;
                }
                let mut x = Vec::with_capacity(self.f_count);
                for &col in &cols {
                    let v = sol_buf[col as usize];
                    if !(0..=2).contains(&v) {
                        return RealiseResult::Unknown;
                    }
                    x.push(v);
                }
                let exact_ok = check_rows.iter().all(|(terms, min_rhs)| {
                    let total: i128 = terms
                        .iter()
                        .map(|&(k, c)| i128::from(c) * i128::from(x[k]))
                        .sum();
                    total >= i128::from(*min_rhs)
                });
                if !exact_ok {
                    return RealiseResult::Unknown;
                }
                let mut concrete = s.clone();
                for k in 0..self.f_count {
                    let g = self.f_open[k];
                    let out = match x[k] {
                        2 => Outcome::HomeWin,
                        1 => Outcome::Tie,
                        _ => Outcome::AwayWin,
                    };
                    concrete.apply(self.idx, g, out, None);
                }
                if verify_completion(
                    self.idx,
                    &concrete,
                    self.rules,
                    self.team,
                    self.target,
                    self.want_make,
                    self.all_ties,
                    None,
                ) {
                    RealiseResult::Witness(concrete.result)
                } else {
                    self.leaf_solver_misses += 1;
                    RealiseResult::Unknown
                }
            }
            SolveResult::Unknown => {
                self.leaf_solver_misses += 1;
                RealiseResult::Unknown
            }
        }
    }

    fn order_clubs_for_choice(&self, clubs: &[usize]) -> Vec<usize> {
        let mut ordered = clubs.to_vec();
        ordered.sort_by_key(|&c| usize::from(c == self.team));
        if self.want_make != self.all_ties {
            ordered.reverse();
        }
        ordered
    }

    fn order_sets_for_choice(&self, sets: &[Vec<usize>]) -> Vec<usize> {
        let mut indices: Vec<usize> = (0..sets.len()).collect();
        let team_first = self.want_make != self.all_ties;
        indices.sort_by_key(|&idx_s| {
            let has_t = sets[idx_s].contains(&self.team);
            if team_first { !has_t } else { has_t }
        });
        indices
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_step_status(
        &mut self,
        s: &SeasonState,
        clubs: &[usize],
        step: StepId,
        choices: &mut Vec<(usize, usize)>,
        depth: &mut usize,
        open_choice: &mut Option<Vec<usize>>,
        run_aim: &mut Vec<LinearComparison>,
        relations: &mut HashMap<(u8, usize, usize), i8>,
        team_out_ends: bool,
    ) -> Result<Vec<usize>, EvalAbort> {
        let mut set_mask = 0u64;
        for &c in clubs {
            set_mask |= 1u64 << c;
        }
        match step {
            StepId::HeadToHead => {
                let mut unplayed = Vec::new();
                for &c in clubs {
                    for &g in &self.idx.team_games[c] {
                        if s.result[g] == Outcome::Unplayed
                            && (set_mask & (1u64 << self.idx.opponent(g, c))) != 0
                            && !unplayed.contains(&g)
                        {
                            unplayed.push(g);
                        }
                    }
                }
                if !unplayed.is_empty() {
                    return Err(EvalAbort::NeedGames(unplayed));
                }
                let mut num = Vec::with_capacity(clubs.len());
                let mut den = Vec::with_capacity(clubs.len());
                for &c in clubs {
                    let mut a = 0i64;
                    let mut b = 0i64;
                    for &o in clubs {
                        if o == c {
                            continue;
                        }
                        let w = i64::from(s.h2h_w[c * MAX_TEAMS + o]);
                        let l = i64::from(s.h2h_w[o * MAX_TEAMS + c]);
                        let t = i64::from(s.h2h_t[c * MAX_TEAMS + o]);
                        a += 2 * w + t;
                        b += 2 * (w + l + t);
                    }
                    num.push(a);
                    den.push(b);
                }
                Ok(best_ratio_vec(clubs, &num, &den))
            }
            StepId::HeadToHeadSweep => {
                let mut unplayed = Vec::new();
                for &c in clubs {
                    for &g in &self.idx.team_games[c] {
                        if s.result[g] == Outcome::Unplayed
                            && (set_mask & (1u64 << self.idx.opponent(g, c))) != 0
                            && !unplayed.contains(&g)
                        {
                            unplayed.push(g);
                        }
                    }
                }
                if !unplayed.is_empty() {
                    return Err(EvalAbort::NeedGames(unplayed));
                }
                let swept_by = |c: usize, o: usize| -> bool {
                    s.h2h_w[c * MAX_TEAMS + o] > 0
                        && s.h2h_w[o * MAX_TEAMS + c] == 0
                        && s.h2h_t[c * MAX_TEAMS + o] == 0
                };
                let sweepers: Vec<usize> = clubs
                    .iter()
                    .copied()
                    .filter(|&c| clubs.iter().all(|&o| o == c || swept_by(c, o)))
                    .collect();
                if sweepers.len() == 1 {
                    return Ok(sweepers);
                }
                let swept: Vec<usize> = clubs
                    .iter()
                    .copied()
                    .filter(|&c| clubs.iter().all(|&o| o == c || swept_by(o, c)))
                    .collect();
                if swept.is_empty() || swept.len() == clubs.len() {
                    return Ok(clubs.to_vec());
                }
                Ok(clubs
                    .iter()
                    .copied()
                    .filter(|c| !swept.contains(c))
                    .collect())
            }
            StepId::DivisionRecord => {
                let mut unplayed = Vec::new();
                for &c in clubs {
                    for &g in &self.idx.team_games[c] {
                        if s.result[g] == Outcome::Unplayed
                            && self.idx.division_game[g]
                            && !unplayed.contains(&g)
                        {
                            unplayed.push(g);
                        }
                    }
                }
                if !unplayed.is_empty() {
                    return Err(EvalAbort::NeedGames(unplayed));
                }
                let num: Vec<i64> = clubs
                    .iter()
                    .map(|&c| 2 * i64::from(s.dw[c]) + i64::from(s.dt[c]))
                    .collect();
                let den: Vec<i64> = clubs
                    .iter()
                    .map(|&c| 2 * i64::from(s.dw[c] + s.dl[c] + s.dt[c]))
                    .collect();
                Ok(best_ratio_vec(clubs, &num, &den))
            }
            StepId::ConferenceRecord => {
                let mut num = Vec::with_capacity(clubs.len());
                let mut den = Vec::with_capacity(clubs.len());
                for &c in clubs {
                    let open_c = self.open_conf_games(s, c);
                    if open_c == 0 {
                        num.push(2 * i64::from(s.cw[c]) + i64::from(s.ct[c]));
                    } else if self.allowed_conf[c] >= 0 && self.allowed[c] == ST_L {
                        num.push(i64::from(self.allowed_conf[c]));
                    } else {
                        return Err(EvalAbort::NeedConf(c));
                    }
                    den.push(2 * i64::from(self.idx.scheduled_conf_games_count[c]));
                }
                Ok(best_ratio_vec(clubs, &num, &den))
            }
            StepId::CommonGames { minimum } => {
                let mut common_mask = !0u64;
                for &c in clubs {
                    common_mask &= self.idx.scheduled_opp_mask[c];
                }
                let mut unplayed = Vec::new();
                for &c in clubs {
                    for &g in &self.idx.team_games[c] {
                        if s.result[g] == Outcome::Unplayed
                            && (common_mask & (1u64 << self.idx.opponent(g, c))) != 0
                            && !unplayed.contains(&g)
                        {
                            unplayed.push(g);
                        }
                    }
                }
                if !unplayed.is_empty() {
                    return Err(EvalAbort::NeedGames(unplayed));
                }
                let mut num = Vec::with_capacity(clubs.len());
                let mut den = Vec::with_capacity(clubs.len());
                for &c in clubs {
                    let mut pts = 0i64;
                    let mut cnt = 0usize;
                    for &g in &self.idx.team_games[c] {
                        if s.result[g] == Outcome::Unplayed
                            || (common_mask & (1u64 << self.idx.opponent(g, c))) == 0
                        {
                            continue;
                        }
                        cnt += 1;
                        let hp = i64::from(s.result[g].home_points());
                        pts += if self.idx.home[g] == c { hp } else { 2 - hp };
                    }
                    if cnt < usize::from(minimum) {
                        return Ok(clubs.to_vec());
                    }
                    num.push(pts);
                    den.push(2 * cnt as i64);
                }
                Ok(best_ratio_vec(clubs, &num, &den))
            }
            StepId::StrengthOfVictory | StepId::StrengthOfSchedule => {
                let is_sov = step == StepId::StrengthOfVictory;
                let step_tag = if is_sov { 1u8 } else { 2u8 };
                let mut own_open = Vec::new();
                for &c in clubs {
                    for &g in &self.idx.team_games[c] {
                        if s.result[g] == Outcome::Unplayed && !own_open.contains(&g) {
                            own_open.push(g);
                        }
                    }
                }
                if !own_open.is_empty() {
                    return Err(EvalAbort::NeedGames(own_open));
                }

                let k = clubs.len();
                let mut coef: Vec<[i64; MAX_TEAMS]> = vec![[0i64; MAX_TEAMS]; k];
                let mut base = vec![0i64; k];
                let mut den = vec![0i64; k];
                let mut any_empty = false;
                for (ci, &c) in clubs.iter().enumerate() {
                    let mut a = 0i64;
                    let mut b = 0i64;
                    for &g in &self.idx.team_games[c] {
                        let hp = s.result[g].home_points();
                        let won = (self.idx.home[g] == c && hp == 2)
                            || (self.idx.away[g] == c && hp == 0);
                        if is_sov && !won {
                            continue;
                        }
                        let o = self.idx.opponent(g, c);
                        a += s.pct_num(o);
                        b += 2 * i64::from(self.idx.scheduled_games_count[o]);
                        coef[ci][o] += 1;
                    }
                    if b == 0 {
                        any_empty = true;
                    }
                    base[ci] = a;
                    den[ci] = if b == 0 { 1 } else { b };
                }
                if any_empty && !is_sov {
                    return Ok(clubs.to_vec());
                }

                let mut ranges = vec![vec![(0i64, 0i64); k]; k];
                let mut spread: HashMap<usize, i64> = HashMap::new();
                for i in 0..k {
                    for j in 0..k {
                        if i == j {
                            continue;
                        }
                        let start = base[i] * den[j] - base[j] * den[i];
                        let mut lo = start;
                        let mut hi = start;
                        for g in 0..self.idx.game_ids.len() {
                            if s.result[g] != Outcome::Unplayed {
                                continue;
                            }
                            let h = self.idx.home[g];
                            let a = self.idx.away[g];
                            let wh = coef[i][h] * den[j] - coef[j][h] * den[i];
                            let wa = coef[i][a] * den[j] - coef[j][a] * den[i];
                            let c0 = start + 2 * wa;
                            let _ = c0;
                            lo += (2 * wh).min(2 * wa);
                            hi += (2 * wh).max(2 * wa);
                        }
                        if lo < 0 && hi >= 0 && self.open_count > 0 {
                            let mut w_pos = [0i128; MAX_TEAMS];
                            let mut w_neg = [0i128; MAX_TEAMS];
                            for o in 0..self.idx.n {
                                let wo = i128::from(coef[i][o] * den[j] - coef[j][o] * den[i]);
                                w_pos[o] = wo;
                                w_neg[o] = -wo;
                            }
                            if let Some(top_add) = self.optimize_i128(s, &w_pos)
                                && let Some(bot_sub) = self.optimize_i128(s, &w_neg)
                            {
                                hi = (i128::from(start) + top_add)
                                    .clamp(i128::from(i64::MIN / 2), i128::from(i64::MAX / 2))
                                    as i64;
                                lo = (i128::from(start) - bot_sub)
                                    .clamp(i128::from(i64::MIN / 2), i128::from(i64::MAX / 2))
                                    as i64;
                            }
                        }
                        if let Some(&rel) = relations.get(&(step_tag, clubs[i], clubs[j])) {
                            if rel == 0 {
                                lo = 0;
                                hi = 0;
                            } else if rel > 0 {
                                lo = lo.max(1);
                                hi = hi.max(1);
                            } else {
                                lo = lo.min(-1);
                                hi = hi.min(-1);
                            }
                        }
                        ranges[i][j] = (lo, hi);
                    }
                }

                let surely_best: Vec<bool> = (0..k)
                    .map(|i| (0..k).all(|j| j == i || ranges[i][j].0 >= 0))
                    .collect();
                let surely_not: Vec<bool> = (0..k)
                    .map(|i| (0..k).any(|j| j != i && ranges[i][j].1 < 0))
                    .collect();
                if (0..k).all(|i| surely_best[i] || surely_not[i]) {
                    let sv: Vec<usize> = (0..k)
                        .filter(|&i| surely_best[i])
                        .map(|i| clubs[i])
                        .collect();
                    if !sv.is_empty() {
                        return Ok(sv);
                    }
                }

                for i in 0..k {
                    for j in 0..k {
                        if i != j && ranges[i][j].0 < 0 && ranges[i][j].1 >= 0 {
                            for g in 0..self.idx.game_ids.len() {
                                if s.result[g] != Outcome::Unplayed {
                                    continue;
                                }
                                let h = self.idx.home[g];
                                let a = self.idx.away[g];
                                let wh = coef[i][h] * den[j] - coef[j][h] * den[i];
                                let wa = coef[i][a] * den[j] - coef[j][a] * den[i];
                                let swing = 2 * (wh - wa).abs();
                                if swing > 0 {
                                    *spread.entry(g).or_insert(0) += swing;
                                }
                            }
                        }
                    }
                }
                let mut games_by_spread: Vec<(usize, i64)> = spread.into_iter().collect();
                games_by_spread.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                let asked_games: Vec<usize> = games_by_spread.into_iter().map(|(g, _)| g).collect();

                let mut sets: Vec<Vec<usize>> = Vec::new();
                if k <= 10 {
                    for mask in 1usize..(1usize << k) {
                        let mut possible = true;
                        for i in 0..k {
                            if (mask & (1 << i)) == 0 {
                                continue;
                            }
                            for j in 0..k {
                                if j == i {
                                    continue;
                                }
                                let (lo, hi) = ranges[i][j];
                                let ok = if (mask & (1 << j)) != 0 {
                                    lo <= 0 && hi >= 0
                                } else {
                                    hi >= 1
                                };
                                if !ok {
                                    possible = false;
                                    break;
                                }
                            }
                            if !possible {
                                break;
                            }
                        }
                        if possible {
                            let sv: Vec<usize> = (0..k)
                                .filter(|&i| (mask & (1 << i)) != 0)
                                .map(|i| clubs[i])
                                .collect();
                            sets.push(sv);
                        }
                    }
                }
                if sets.len() == 1 {
                    return Ok(sets.pop().unwrap());
                }
                if sets.len() > 1 {
                    let ord = self.order_sets_for_choice(&sets);
                    if *depth == choices.len() {
                        choices.push((0, ord.len()));
                    }
                    let chosen_idx = ord[choices[*depth].0];
                    *depth += 1;
                    if open_choice.is_none() && !asked_games.is_empty() {
                        *open_choice = Some(asked_games);
                    }
                    let chosen_set = &sets[chosen_idx];
                    if team_out_ends
                        && clubs.contains(&self.team)
                        && !chosen_set.contains(&self.team)
                    {
                        return Err(EvalAbort::TeamOut);
                    }
                    for i in 0..k {
                        if !chosen_set.contains(&clubs[i]) {
                            continue;
                        }
                        for j in 0..k {
                            if j == i {
                                continue;
                            }
                            let inside = chosen_set.contains(&clubs[j]);
                            let rel = if inside { 0 } else { 1 };
                            relations.insert((step_tag, clubs[i], clubs[j]), rel);
                            relations.insert((step_tag, clubs[j], clubs[i]), -rel);
                            if if inside {
                                ranges[i][j].0 >= 0
                            } else {
                                ranges[i][j].0 >= 1
                            } {
                                continue;
                            }
                            let mut w_arr = [0i64; MAX_TEAMS];
                            for o in 0..self.idx.n {
                                w_arr[o] = coef[i][o] * den[j] - coef[j][o] * den[i];
                            }
                            let st = base[i] * den[j] - base[j] * den[i] - i64::from(!inside);
                            run_aim.push(LinearComparison {
                                weight: w_arr,
                                start: st,
                            });
                        }
                    }
                    return Ok(chosen_set.clone());
                }

                // Fallback single-club choice when `sets` wasn't built
                let viable: Vec<usize> = (0..k)
                    .filter(|&i| !surely_not[i])
                    .map(|i| clubs[i])
                    .collect();
                let ord_c = self.order_clubs_for_choice(&viable);
                if *depth == choices.len() {
                    choices.push((0, ord_c.len()));
                }
                let winner = ord_c[choices[*depth].0];
                *depth += 1;
                if open_choice.is_none() && !asked_games.is_empty() {
                    *open_choice = Some(asked_games);
                }
                if let Some(wi) = clubs.iter().position(|&x| x == winner) {
                    for j in 0..k {
                        if j == wi || surely_not[j] || ranges[wi][j].0 >= 0 {
                            continue;
                        }
                        let mut w_arr = [0i64; MAX_TEAMS];
                        for o in 0..self.idx.n {
                            w_arr[o] = coef[wi][o] * den[j] - coef[j][o] * den[wi];
                        }
                        run_aim.push(LinearComparison {
                            weight: w_arr,
                            start: base[wi] * den[j] - base[j] * den[wi],
                        });
                    }
                }
                Ok(vec![winner])
            }
            _ => {
                // Unknowable / score / coin step
                let ord_c = self.order_clubs_for_choice(clubs);
                if *depth == choices.len() {
                    choices.push((0, ord_c.len()));
                }
                let winner = ord_c[choices[*depth].0];
                *depth += 1;
                Ok(vec![winner])
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn pick_winner_status(
        &mut self,
        s: &SeasonState,
        clubs: &[usize],
        proc: &Procedure,
        div_orders: &mut [Option<Vec<usize>>; 16],
        choices: &mut Vec<(usize, usize)>,
        depth: &mut usize,
        open_choice: &mut Option<Vec<usize>>,
        run_aim: &mut Vec<LinearComparison>,
        relations: &mut HashMap<(u8, usize, usize), i8>,
        team_out_ends: bool,
    ) -> Result<usize, EvalAbort> {
        if clubs.iter().all(|&c| self.is_settled_for_tie(c, s)) {
            return Ok(clubs[0]);
        }
        let mut set = clubs.to_vec();
        if proc.prune_to_division_leaders && set.len() > 2 {
            let mut best_in_div: [Option<(usize, usize)>; 16] = [None; 16];
            for &c in &set {
                let d = self.idx.div_of[c];
                if div_orders[d].is_none() {
                    let full_d = self.ensure_division_status(
                        s,
                        d,
                        self.idx.div_teams[d].len(),
                        div_orders,
                        choices,
                        depth,
                        open_choice,
                        run_aim,
                        relations,
                        false,
                    )?;
                    div_orders[d] = Some(full_d);
                }
                let rank = div_orders[d]
                    .as_ref()
                    .unwrap()
                    .iter()
                    .position(|&x| x == c)
                    .unwrap_or(99);
                if best_in_div[d].is_none_or(|(_, r)| rank < r) {
                    best_in_div[d] = Some((c, rank));
                }
            }
            set.retain(|&c| best_in_div[self.idx.div_of[c]].map(|(b, _)| b) == Some(c));
            if set.len() == 1 {
                return Ok(set[0]);
            }
        }
        if proc.prune_to_division_leaders
            && set.len() == 2
            && self.idx.div_of[set[0]] == self.idx.div_of[set[1]]
        {
            let d = self.idx.div_of[set[0]];
            if div_orders[d].is_none() {
                let full_d = self.ensure_division_status(
                    s,
                    d,
                    self.idx.div_teams[d].len(),
                    div_orders,
                    choices,
                    depth,
                    open_choice,
                    run_aim,
                    relations,
                    false,
                )?;
                div_orders[d] = Some(full_d);
            }
            let ord = div_orders[d].as_ref().unwrap();
            let r0 = ord.iter().position(|&x| x == set[0]).unwrap_or(99);
            let r1 = ord.iter().position(|&x| x == set[1]).unwrap_or(99);
            return Ok(if r0 < r1 { set[0] } else { set[1] });
        }

        loop {
            let steps = if set.len() == 2 {
                proc.two_club
            } else {
                proc.multi_club
            };
            let mut restarted = false;
            for &step in steps {
                if let Some(needs) = step.needs()
                    && !(needs == StepNeeds::Scores && s.scores_complete() && self.open_count == 0)
                {
                    let ord_c = self.order_clubs_for_choice(&set);
                    if *depth == choices.len() {
                        choices.push((0, ord_c.len()));
                    }
                    let w = ord_c[choices[*depth].0];
                    *depth += 1;
                    return Ok(w);
                }
                let survivors = self.eval_step_status(
                    s,
                    &set,
                    step,
                    choices,
                    depth,
                    open_choice,
                    run_aim,
                    relations,
                    team_out_ends,
                )?;
                if survivors.len() == 1 {
                    return Ok(survivors[0]);
                }
                if survivors.len() < set.len() {
                    set = survivors;
                    restarted = true;
                    break;
                }
            }
            if !restarted {
                return Ok(set[0]);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_order_status(
        &mut self,
        s: &SeasonState,
        clubs: &[usize],
        need_depth: usize,
        proc: &Procedure,
        div_orders: &mut [Option<Vec<usize>>; 16],
        choices: &mut Vec<(usize, usize)>,
        depth: &mut usize,
        open_choice: &mut Option<Vec<usize>>,
        run_aim: &mut Vec<LinearComparison>,
        relations: &mut HashMap<(u8, usize, usize), i8>,
        team_out_ends: bool,
    ) -> Result<Vec<usize>, EvalAbort> {
        let mut by_side = clubs.to_vec();
        by_side.sort_by_key(|&c| -self.side_of(c));
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for c in by_side {
            if let Some(last) = groups.last_mut()
                && self.side_of(last[0]) == self.side_of(c)
            {
                last.push(c);
            } else {
                groups.push(vec![c]);
            }
        }
        let mut order = Vec::with_capacity(need_depth);
        while order.len() < need_depth && !groups.is_empty() {
            let winner = if groups[0].len() == 1 {
                groups[0][0]
            } else {
                let grp = groups[0].clone();
                self.pick_winner_status(
                    s,
                    &grp,
                    proc,
                    div_orders,
                    choices,
                    depth,
                    open_choice,
                    run_aim,
                    relations,
                    team_out_ends,
                )?
            };
            order.push(winner);
            groups[0].retain(|&x| x != winner);
            if groups[0].is_empty() {
                groups.remove(0);
            }
        }
        Ok(order)
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_division_status(
        &mut self,
        s: &SeasonState,
        d: usize,
        need_depth: usize,
        div_orders: &mut [Option<Vec<usize>>; 16],
        choices: &mut Vec<(usize, usize)>,
        depth: &mut usize,
        open_choice: &mut Option<Vec<usize>>,
        run_aim: &mut Vec<LinearComparison>,
        relations: &mut HashMap<(u8, usize, usize), i8>,
        team_out_ends: bool,
    ) -> Result<Vec<usize>, EvalAbort> {
        let clubs: Vec<usize> = self.idx.div_teams[d].iter().collect();
        self.ensure_order_status(
            s,
            &clubs,
            need_depth,
            &self.rules.division,
            div_orders,
            choices,
            depth,
            open_choice,
            run_aim,
            relations,
            team_out_ends,
        )
    }

    fn team_reaches_status(
        &mut self,
        s: &SeasonState,
        choices: &mut Vec<(usize, usize)>,
        depth: &mut usize,
        open_choice: &mut Option<Vec<usize>>,
        run_aim: &mut Vec<LinearComparison>,
    ) -> Result<bool, EvalAbort> {
        let mut div_orders: [Option<Vec<usize>>; 16] = Default::default();
        let mut relations: HashMap<(u8, usize, usize), i8> = HashMap::new();
        let div_team_out =
            self.target == ClinchTarget::Division || self.target == ClinchTarget::TopSeed;
        let own_ord = self.ensure_division_status(
            s,
            self.own_div,
            1,
            &mut div_orders,
            choices,
            depth,
            open_choice,
            run_aim,
            &mut relations,
            div_team_out,
        )?;
        let won_div = own_ord[0] == self.team;
        if self.target == ClinchTarget::Division {
            return Ok(won_div);
        }
        if self.target == ClinchTarget::Playoffs && won_div {
            return Ok(true);
        }
        if self.target == ClinchTarget::TopSeed && !won_div {
            return Ok(false);
        }

        let mut winners = Vec::with_capacity(4);
        for &d in &self.idx.divs_of_conf[self.conf] {
            let w = if d == self.own_div {
                own_ord[0]
            } else {
                let d_ord = self.ensure_division_status(
                    s,
                    d,
                    1,
                    &mut div_orders,
                    choices,
                    depth,
                    open_choice,
                    run_aim,
                    &mut relations,
                    false,
                )?;
                d_ord[0]
            };
            winners.push(w);
        }

        if self.target == ClinchTarget::TopSeed {
            let top = self.ensure_order_status(
                s,
                &winners,
                1,
                &self.rules.wild_card,
                &mut div_orders,
                choices,
                depth,
                open_choice,
                run_aim,
                &mut relations,
                true,
            )?;
            return Ok(top[0] == self.team);
        }

        let rest: Vec<usize> = self.idx.conf_teams[self.conf]
            .iter()
            .filter(|t| !winners.contains(t))
            .collect();
        let wc = self.ensure_order_status(
            s,
            &rest,
            self.rules.wild_cards,
            &self.rules.wild_card,
            &mut div_orders,
            choices,
            depth,
            open_choice,
            run_aim,
            &mut relations,
            false,
        )?;
        Ok(wc.contains(&self.team))
    }

    fn branch_status(&mut self, s: &mut SeasonState, g: usize, outcomes: &[Outcome]) -> ExactSearchOutcome {
        let saved_a = self.allowed;
        let saved_c = self.allowed_conf;
        let mut saw_unknown = false;
        for &out in outcomes {
            self.play(s, g, out);
            let sub = self.search_status(s);
            self.undo(s, g);
            self.allowed = saved_a;
            self.allowed_conf = saved_c;
            match sub {
                Some((true, w)) => return Some((true, w)),
                Some((false, _)) => {}
                None => {
                    saw_unknown = true;
                    if self.hit_limit {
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

    fn split_conf(&mut self, s: &mut SeasonState, x: usize) -> ExactSearchOutcome {
        let open_conf = i64::from(self.open_conf_games(s, x));
        let need_pts = self.level_pts[x] - s.pct_num(x);
        let lo = (need_pts - 2 * (i64::from(self.left[x]) - open_conf)).max(0);
        let hi = (2 * open_conf).min(need_pts);
        if lo > hi {
            return Some((false, None));
        }
        let base = 2 * i64::from(s.cw[x]) + i64::from(s.ct[x]);
        let saved_a = self.allowed;
        let saved_c = self.allowed_conf;
        let mut saw_unknown = false;
        let span = (hi - lo) as usize;
        for k in 0..=span {
            let v = if self.want_make {
                lo + k as i64
            } else {
                hi - k as i64
            };
            self.allowed = saved_a;
            self.allowed_conf = saved_c;
            self.allowed_conf[x] = (base + v) as i32;
            match self.search_status(s) {
                Some((true, w)) => {
                    self.allowed = saved_a;
                    self.allowed_conf = saved_c;
                    return Some((true, w));
                }
                Some((false, _)) => {}
                None => {
                    saw_unknown = true;
                    if self.hit_limit {
                        self.allowed = saved_a;
                        self.allowed_conf = saved_c;
                        return None;
                    }
                }
            }
        }
        self.allowed = saved_a;
        self.allowed_conf = saved_c;
        if saw_unknown {
            None
        } else {
            Some((false, None))
        }
    }

    fn judge_status(&mut self, s: &mut SeasonState) -> ExactSearchOutcome {
        if !self.all_ties
            && self.open_count > 0
            && let Some(w_res) = self.try_concrete(s, 0)
        {
            return Some((true, Some(w_res)));
        }
        if self.open_count == 0 {
            let ok = verify_completion(
                self.idx,
                s,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                self.all_ties,
                None,
            );
            return Some((ok, if ok { Some(s.result.clone()) } else { None }));
        }

        let mut choices: Vec<(usize, usize)> = Vec::new();
        let mut need_games: Option<Vec<usize>> = None;
        let mut need_mandatory = false;
        let mut need_conf: Option<usize> = None;
        let mut saw_unconfirmed_hit = false;

        loop {
            if self.check_budget() {
                return None;
            }
            let mut depth = 0usize;
            let mut open_choice: Option<Vec<usize>> = None;
            let mut run_aim: Vec<LinearComparison> = Vec::new();

            let mut hit = false;
            let mut pending_games: Option<Vec<usize>> = None;
            let mut pending_conf: Option<usize> = None;

            match self.team_reaches_status(s, &mut choices, &mut depth, &mut open_choice, &mut run_aim) {
                Ok(reaches) => {
                    hit = reaches == self.want_make;
                }
                Err(EvalAbort::TeamOut) => {
                    hit = !self.want_make;
                }
                Err(EvalAbort::NeedConf(c)) => {
                    pending_conf = Some(c);
                    pending_games = Some(Vec::new());
                }
                Err(EvalAbort::NeedGames(gs)) => {
                    pending_games = Some(gs);
                }
            }

            let mut rests = RealiseResult::Unknown;
            if open_choice.is_some()
                && pending_games.is_none()
                && pending_conf.is_none()
                && (if self.all_ties { !hit } else { hit })
                && !run_aim.is_empty()
            {
                let judge_it = !self.all_ties && hit;
                rests = self.realise_exact(s, &run_aim, judge_it);
                if matches!(rests, RealiseResult::Unknown) && self.allow_leaf_solver {
                    rests = self.solve_comparisons(s, &run_aim, judge_it);
                }
            }

            match rests {
                RealiseResult::Witness(w_res) => return Some((true, Some(w_res))),
                RealiseResult::Impossible => {}
                RealiseResult::Unknown => {
                    if !self.all_ties {
                        if hit && open_choice.is_none() && pending_games.is_none() && pending_conf.is_none() {
                            if let Some(w_res) = self.try_concrete(s, 0) {
                                return Some((true, Some(w_res)));
                            }
                            for _ in 0..4 {
                                self.concrete_tries = self.concrete_tries.wrapping_add(1);
                                let seed = self.concrete_tries.wrapping_mul(2654435761).wrapping_add(1);
                                if let Some(w_res) = self.try_concrete(s, seed) {
                                    return Some((true, Some(w_res)));
                                }
                            }
                            saw_unconfirmed_hit = true;
                        }
                        if need_games.is_none() && need_conf.is_none() {
                            if hit {
                                need_games = open_choice;
                                need_mandatory = false;
                            } else if let Some(mc) = pending_conf {
                                need_conf = Some(mc);
                                need_mandatory = true;
                            } else if let Some(pg) = pending_games {
                                need_games = Some(pg);
                                need_mandatory = true;
                            }
                        }
                    } else if !hit {
                        let undecided = pending_games.or(open_choice);
                        if undecided.is_none() && pending_conf.is_none() {
                            return Some((false, None));
                        }
                        if need_games.is_none() && need_conf.is_none() {
                            if let Some(mc) = pending_conf {
                                need_conf = Some(mc);
                                need_mandatory = true;
                            } else {
                                need_mandatory = undecided.as_ref().is_some_and(|u| !u.is_empty());
                                need_games = undecided;
                            }
                        }
                    }
                }
            }

            choices.truncate(depth);
            while let Some(&(pick, arity)) = choices.last() {
                if pick + 1 == arity {
                    choices.pop();
                } else {
                    break;
                }
            }
            let Some(last) = choices.last_mut() else {
                break;
            };
            last.0 += 1;
        }

        if need_games.is_none() && need_conf.is_none() {
            if !self.all_ties {
                if saw_unconfirmed_hit {
                    if self.unverified_witness.is_none() {
                        self.unverified_witness = self.capture_flow(s);
                    }
                    self.hit_refine_limit = true;
                    self.hit_limit = true;
                    return None;
                }
                return Some((false, None));
            }
            if let Some(w_res) = self.try_concrete(s, 0) {
                return Some((true, Some(w_res)));
            }
            self.hit_refine_limit = true;
            self.hit_limit = true;
            return None;
        }

        if need_mandatory {
            if let Some(c) = need_conf {
                return self.split_conf(s, c);
            }
            if let Some(ref gs) = need_games
                && let Some(&g) = gs.iter().find(|&&x| s.result[x] == Outcome::Unplayed)
            {
                let ord = self.try_order(s, g);
                return self.branch_status(s, g, &ord);
            }
        }

        if !self.all_ties && self.open_count > 0 {
            for _ in 0..CONCRETE_TRIES {
                self.concrete_tries = self.concrete_tries.wrapping_add(1);
                let seed = self.concrete_tries.wrapping_mul(2654435761).wrapping_add(1);
                if let Some(w_res) = self.try_concrete(s, seed) {
                    return Some((true, Some(w_res)));
                }
            }
        }

        if self.refined >= self.refine_depth {
            if self.unverified_witness.is_none() {
                self.unverified_witness = self.capture_flow(s);
            }
            self.hit_refine_limit = true;
            self.hit_limit = true;
            return None;
        }

        if let Some(ref gs) = need_games
            && let Some(&g) = gs.iter().find(|&&x| s.result[x] == Outcome::Unplayed)
        {
            self.refined += 1;
            let ord = self.try_order(s, g);
            let res = self.branch_status(s, g, &ord);
            self.refined -= 1;
            return res;
        }

        self.hit_limit = true;
        None
    }

    fn search_status(&mut self, s: &mut SeasonState) -> ExactSearchOutcome {
        if self.check_budget() {
            return None;
        }
        let mut forced: Vec<usize> = Vec::new();
        self.search_depth += 1;
        let res = self.search_status_body(s, &mut forced);
        self.search_depth -= 1;
        for g in forced.into_iter().rev() {
            self.undo(s, g);
        }
        res
    }

    fn search_status_body(
        &mut self,
        s: &mut SeasonState,
        forced: &mut Vec<usize>,
    ) -> ExactSearchOutcome {
        if !self.filter(s) {
            return Some((false, None));
        }
        let mut has_ties = self.settle_ties_status(s);
        if self.want_make && self.target != ClinchTarget::Playoffs {
            loop {
                match self.force_losses_status(s, forced) {
                    None => return Some((false, None)),
                    Some(true) => {
                        if !self.filter(s) {
                            return Some((false, None));
                        }
                        has_ties = self.settle_ties_status(s);
                    }
                    Some(false) => break,
                }
            }
        }

        if self.search_depth == 1 {
            let ls_opt = if has_ties {
                Some(&self.level_settled)
            } else {
                None
            };
            match points_branch_and_bound_with_status(
                self.idx,
                s,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                false,
                true,
                ls_opt,
                None,
                &[],
                &[],
                None,
                512,
                self.deadline,
            ) {
                Some((false, _)) => return Some((false, None)),
                None if self.deadline.is_some_and(|dl| Instant::now() >= dl) => {
                    self.hit_limit = true;
                    return None;
                }
                _ => {}
            }
            if let Some((true, Some(w_res))) = points_branch_and_bound_with_status(
                self.idx,
                s,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                false,
                false,
                None,
                None,
                &[],
                &[],
                None,
                512,
                self.deadline,
            ) {
                let mut ws = s.clone();
                for g in 0..self.idx.game_ids.len() {
                    if ws.result[g] == Outcome::Unplayed {
                        ws.apply(self.idx, g, w_res[g], None);
                    }
                }
                if verify_completion(
                    self.idx,
                    &ws,
                    self.rules,
                    self.team,
                    self.target,
                    self.want_make,
                    self.all_ties,
                    None,
                ) {
                    return Some((true, Some(w_res)));
                }
            }
        }

        if !self.feasible(s) {
            return Some((false, None));
        }

        let mut own_need: Option<usize> = None;
        let own_settles = self.target != ClinchTarget::Playoffs || self.nfl_wc;
        if own_settles {
            let single = self
                .own_rivals
                .iter()
                .all(|&i| self.allowed[i].count_ones() == 1);
            let any_lvl = self.own_rivals.iter().any(|&i| self.allowed[i] == ST_L);
            if single && any_lvl {
                match self.own_division_order(s) {
                    Err(g) => own_need = Some(g),
                    Ok(arr) => {
                        for &i in &self.own_rivals {
                            if self.allowed[i] == ST_L && arr[i] != 0 {
                                self.level_settled[i] = arr[i];
                                has_ties = true;
                            }
                        }
                    }
                }
            }
        }

        if !self.count_bound() {
            return Some((false, None));
        }

        if self.search_depth > 1 {
            let ls_opt = if has_ties {
                Some(&self.level_settled)
            } else {
                None
            };
            match points_branch_and_bound_with_status(
                self.idx,
                s,
                self.rules,
                self.team,
                self.target,
                self.want_make,
                false,
                true,
                ls_opt,
                Some(&self.allowed),
                &[],
                &[],
                None,
                256,
                self.deadline,
            ) {
                Some((false, _)) => return Some((false, None)),
                None if self.deadline.is_some_and(|dl| Instant::now() >= dl) => {
                    self.hit_limit = true;
                    return None;
                }
                _ => {}
            }
        }

        if own_settles {
            let mut club_opt: Option<usize> = None;
            for &i in &self.own_rivals {
                if self.allowed[i].count_ones() > 1
                    && club_opt.is_none_or(|c| s.pct_num(i) > s.pct_num(c))
                {
                    club_opt = Some(i);
                }
            }
            if let Some(club) = club_opt {
                let saved_a = self.allowed;
                let saved_c = self.allowed_conf;
                let base_parts = if self.want_make {
                    [ST_B, ST_L, ST_A]
                } else {
                    [ST_A, ST_L, ST_B]
                };
                let mut saw_unknown = false;
                for part in base_parts {
                    if (saved_a[club] & part) == 0 {
                        continue;
                    }
                    self.allowed = saved_a;
                    self.allowed_conf = saved_c;
                    self.allowed[club] = part;
                    match self.search_status(s) {
                        Some((true, w)) => {
                            self.allowed = saved_a;
                            self.allowed_conf = saved_c;
                            return Some((true, w));
                        }
                        Some((false, _)) => {}
                        None => {
                            saw_unknown = true;
                            if self.hit_limit {
                                self.allowed = saved_a;
                                self.allowed_conf = saved_c;
                                return None;
                            }
                        }
                    }
                }
                self.allowed = saved_a;
                self.allowed_conf = saved_c;
                return if saw_unknown {
                    None
                } else {
                    Some((false, None))
                };
            }
            if let Some(g) = own_need {
                let ord = self.try_order(s, g);
                return self.branch_status(s, g, &ord);
            }
        }

        for d_idx in 0..self.division_order.len() {
            let division = self.division_order[d_idx];
            let mut blockers: Vec<usize> = Vec::new();
            for &i in &self.rivals {
                if self.idx.div_of[i] != division
                    || !self.blocking[i]
                    || (self.allowed[i] & ST_L) == 0
                {
                    continue;
                }
                let can_adv = self.pick_status_game(s, Some(i)).is_some()
                    || (self.allowed_conf[i] < 0 && self.open_conf_games(s, i) > 0);
                if self.allowed[i] != ST_L || can_adv {
                    blockers.push(i);
                }
            }

            let mut chosen_blocker: Option<usize> = None;
            if !blockers.is_empty() {
                blockers.sort_by_key(|&x| s.pct_num(x));
                let mut against = self.level_settled;
                let against_val = if self.want_make { 1i8 } else { -1i8 };
                for &b in &blockers {
                    against[b] = against_val;
                }
                let bound_unsat = |ls: &[i8; MAX_TEAMS], ctx_ref: &Self| -> bool {
                    matches!(
                        points_branch_and_bound_with_status(
                            ctx_ref.idx,
                            s,
                            ctx_ref.rules,
                            ctx_ref.team,
                            ctx_ref.target,
                            ctx_ref.want_make,
                            false,
                            true,
                            Some(ls),
                            Some(&ctx_ref.allowed),
                            &[],
                            &[],
                            None,
                            192,
                            ctx_ref.deadline,
                        ),
                        Some((false, _))
                    )
                };
                if bound_unsat(&against, self) {
                    for &b in &blockers {
                        let prev = self.level_settled[b];
                        against[b] = prev;
                        if !bound_unsat(&against, self) {
                            against[b] = against_val;
                        }
                    }
                    for &b in &blockers {
                        if against[b] == against_val
                            && chosen_blocker.is_none_or(|c| s.pct_num(b) > s.pct_num(c))
                        {
                            chosen_blocker = Some(b);
                        }
                    }
                }
            }

            if let Some(blocker) = chosen_blocker {
                if self.allowed[blocker] != ST_L {
                    let saved_a = self.allowed;
                    let saved_c = self.allowed_conf;
                    let parts = [saved_a[blocker] & !ST_L, ST_L];
                    let mut saw_unknown = false;
                    for part in parts {
                        if part == 0 {
                            continue;
                        }
                        self.allowed = saved_a;
                        self.allowed_conf = saved_c;
                        self.allowed[blocker] = part;
                        match self.search_status(s) {
                            Some((true, w)) => {
                                self.allowed = saved_a;
                                self.allowed_conf = saved_c;
                                return Some((true, w));
                            }
                            Some((false, _)) => {}
                            None => {
                                saw_unknown = true;
                                if self.hit_limit {
                                    self.allowed = saved_a;
                                    self.allowed_conf = saved_c;
                                    return None;
                                }
                            }
                        }
                    }
                    self.allowed = saved_a;
                    self.allowed_conf = saved_c;
                    return if saw_unknown {
                        None
                    } else {
                        Some((false, None))
                    };
                }
                if let Some(lg) = self.pick_status_game(s, Some(blocker)) {
                    let ord = self.try_order(s, lg);
                    return self.branch_status(s, lg, &ord);
                }
                if self.allowed_conf[blocker] < 0 && self.open_conf_games(s, blocker) > 0 {
                    return self.split_conf(s, blocker);
                }
            }

            let preferred = |i: usize, ls: &[i8; MAX_TEAMS], want_make: bool| -> u8 {
                if want_make {
                    if ls[i] == 1 { ST_B } else { ST_B | ST_L }
                } else if ls[i] == -1 {
                    ST_A
                } else {
                    ST_A | ST_L
                }
            };

            let mut best_club: Option<usize> = None;
            let mut best_sc = i64::MIN;
            for &i in &self.rivals {
                let m = self.allowed[i];
                if m.count_ones() <= 1 || self.idx.div_of[i] != division {
                    continue;
                }
                let pref = preferred(i, &self.level_settled, self.want_make);
                let coarse = (m & pref) != 0 && (m & !pref) != 0;
                let sc = (if coarse { 10_000_000i64 } else { 0 })
                    + i64::from(self.blocking[i]) * 100_000
                    + s.pct_num(i) * 64
                    - i64::from(self.left[i]);
                if sc > best_sc {
                    best_sc = sc;
                    best_club = Some(i);
                }
            }

            if let Some(club) = best_club {
                let saved_a = self.allowed;
                let saved_c = self.allowed_conf;
                let m = saved_a[club];
                let pref = preferred(club, &self.level_settled, self.want_make);
                let first = m & pref;
                let second = m & !pref;
                let parts_vec: Vec<u8> = if first != 0 && second != 0 {
                    vec![first, second]
                } else {
                    let ord = if self.want_make {
                        [ST_B, ST_L, ST_A]
                    } else {
                        [ST_A, ST_L, ST_B]
                    };
                    ord.into_iter().filter(|&st| (m & st) != 0).collect()
                };
                let mut saw_unknown = false;
                for part in parts_vec {
                    self.allowed = saved_a;
                    self.allowed_conf = saved_c;
                    self.allowed[club] = part;
                    match self.search_status(s) {
                        Some((true, w)) => {
                            self.allowed = saved_a;
                            self.allowed_conf = saved_c;
                            return Some((true, w));
                        }
                        Some((false, _)) => {}
                        None => {
                            saw_unknown = true;
                            if self.hit_limit {
                                self.allowed = saved_a;
                                self.allowed_conf = saved_c;
                                return None;
                            }
                        }
                    }
                }
                self.allowed = saved_a;
                self.allowed_conf = saved_c;
                return if saw_unknown {
                    None
                } else {
                    Some((false, None))
                };
            }
        }

        self.judge_status(s)
    }
}

fn best_ratio_vec(clubs: &[usize], num: &[i64], den: &[i64]) -> Vec<usize> {
    if den.contains(&0) {
        return clubs.to_vec();
    }
    let mut best_idx = 0usize;
    for i in 1..clubs.len() {
        if num[i] * den[best_idx] > num[best_idx] * den[i] {
            best_idx = i;
        }
    }
    clubs
        .iter()
        .enumerate()
        .filter(|&(i, _)| num[i] * den[best_idx] == num[best_idx] * den[i])
        .map(|(_, &c)| c)
        .collect()
}

/// The search branches on every game that a way leaves with two of its three results before anything else, so it
/// declines a way with more of them than this.
const MOST_RESTRICTED: usize = 14;

/// Whether the status-first search works on a question at all. It declines, at no cost, a season in which the team
/// or one of its rivals has no game, and a way with more than `MOST_RESTRICTED` games left with two results (the
/// team's own games do not count: the search settles them itself).
pub fn status_first_search_takes(
    idx: &SeasonIndex,
    s: &SeasonState,
    team: usize,
    target: ClinchTarget,
    week_games: &[usize],
    cube: &[u8],
) -> bool {
    let (conf, own_div) = (idx.conf_of[team], idx.div_of[team]);
    let no_game = |club: usize| idx.scheduled_games_count[club] == 0;
    if no_game(team)
        || idx.conf_teams[conf]
            .iter()
            .any(|i| i != team && (target != ClinchTarget::Division || idx.div_of[i] == own_div) && no_game(i))
    {
        return false;
    }
    let restricted = week_games
        .iter()
        .zip(cube)
        .filter(|&(&g, &m)| {
            s.result[g] == Outcome::Unplayed
                && idx.home[g] != team
                && idx.away[g] != team
                && allowed_count(m & MASK_ANY) == 2
        })
        .count();
    restricted <= MOST_RESTRICTED
}

#[allow(clippy::too_many_arguments)]
pub fn status_first_search(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    wins_out: bool,
    all_ties: bool,
    use_conditional: bool,
    week_games: &[usize],
    cube: &[u8],
    node_limit: usize,
    deadline: Option<Instant>,
) -> ExactSearchOutcome {
    status_first_search_ext(
        idx,
        s,
        rules,
        team,
        target,
        want_make,
        wins_out,
        all_ties,
        use_conditional,
        week_games,
        cube,
        node_limit,
        deadline,
        DEFAULT_REFINE_DEPTH,
        false,
    )
    .0
}

/// What a status-first search did beside answering.
#[derive(Clone, Copy, Debug, Default)]
pub struct SearchWork {
    pub nodes: usize,
    /// The search stopped at its refinement depth. More nodes do not get it further.
    pub gave_up: bool,
}

/// The status-first search of a plain question, with what it did.
#[allow(clippy::too_many_arguments)]
pub fn status_first_search_counted(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    use_conditional: bool,
    week_games: &[usize],
    cube: &[u8],
    node_limit: usize,
    cut_at: Option<Instant>,
) -> (ExactSearchOutcome, SearchWork) {
    let (out, gave_up, _, _, nodes) = status_first_search_run(
        idx, s, rules, team, target, want_make, false, false, use_conditional, week_games, cube, node_limit, cut_at,
        DEFAULT_REFINE_DEPTH, false,
    );
    (out, SearchWork { nodes, gave_up })
}

#[allow(clippy::too_many_arguments)]
pub fn status_first_search_ext(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    wins_out: bool,
    all_ties: bool,
    use_conditional: bool,
    week_games: &[usize],
    cube: &[u8],
    node_limit: usize,
    deadline: Option<Instant>,
    refine_depth: usize,
    allow_leaf_solver: bool,
) -> (ExactSearchOutcome, bool, Option<Vec<Outcome>>, bool) {
    let (out, gave_up, unverified, by_leaf_solver, _) = status_first_search_run(
        idx, s, rules, team, target, want_make, wins_out, all_ties, use_conditional, week_games, cube, node_limit,
        deadline, refine_depth, allow_leaf_solver,
    );
    (out, gave_up, unverified, by_leaf_solver)
}

#[allow(clippy::too_many_arguments)]
fn status_first_search_run(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    wins_out: bool,
    all_ties: bool,
    use_conditional: bool,
    week_games: &[usize],
    cube: &[u8],
    node_limit: usize,
    deadline: Option<Instant>,
    refine_depth: usize,
    allow_leaf_solver: bool,
) -> (ExactSearchOutcome, bool, Option<Vec<Outcome>>, bool, usize) {
    let mut state = s.clone();
    let mut allowed_mask = vec![MASK_ANY; idx.game_ids.len()];
    for (v, &wg) in week_games.iter().enumerate() {
        let m = cube[v] & MASK_ANY;
        if m == 0 {
            return (Some((false, None)), false, None, false, 0);
        }
        if state.result[wg] != Outcome::Unplayed {
            let bit = match state.result[wg] {
                Outcome::HomeWin => MASK_HOME,
                Outcome::AwayWin => MASK_AWAY,
                Outcome::Tie => MASK_TIE,
                Outcome::Unplayed => 0,
            };
            if (m & bit) == 0 {
                return (Some((false, None)), false, None, false, 0);
            }
            continue;
        }
        if allowed_count(m) == 1 {
            state.apply(idx, wg, single_mask_outcome(m), None);
        } else {
            allowed_mask[wg] = m;
        }
    }

    for &g in &idx.team_games[team] {
        if state.result[g] == Outcome::Unplayed {
            if wins_out {
                let win_bit = if idx.home[g] == team {
                    MASK_HOME
                } else {
                    MASK_AWAY
                };
                if (allowed_mask[g] & win_bit) == 0 {
                    return (Some((false, None)), false, None, false, 0);
                }
            }
            let out = best_outcome_for_club(idx, g, team, allowed_mask[g], want_make || wins_out);
            state.apply(idx, g, out, None);
        }
    }

    let t_games = i64::from(idx.scheduled_games_count[team]);
    let conf = idx.conf_of[team];
    let own_div = idx.div_of[team];
    let rivals: Vec<usize> = idx.conf_teams[conf]
        .iter()
        .filter(|&i| i != team && (target != ClinchTarget::Division || idx.div_of[i] == own_div))
        .collect();
    // The two cases in which the search declines are also what `status_first_search_takes` tells its callers.
    if t_games == 0 || rivals.iter().any(|&i| idx.scheduled_games_count[i] == 0) {
        return (None, false, None, false, 0);
    }

    // Branch out any non-`MASK_ANY` 2-bit restricted games upfront so every unplayed game in the
    // bipartite flow network has full `{0, 1, 2}` freedom (`MASK_ANY`).
    let restricted: Vec<(usize, u8)> = (0..idx.game_ids.len())
        .filter(|&g| state.result[g] == Outcome::Unplayed && allowed_mask[g] != MASK_ANY)
        .map(|g| (g, allowed_mask[g]))
        .collect();
    if restricted.len() > MOST_RESTRICTED {
        return (None, false, None, false, 0);
    }

    let mut is_rival = [false; MAX_TEAMS];
    for &i in &rivals {
        is_rival[i] = true;
    }
    let own_rivals: Vec<usize> = idx.div_teams[own_div]
        .iter()
        .filter(|&i| i != team)
        .collect();
    let t_pts = state.pct_num(team);

    let mut level_pts = [-1i64; MAX_TEAMS];
    let mut above_min = [0i64; MAX_TEAMS];
    let mut below_max = [0i64; MAX_TEAMS];
    for &i in &rivals {
        let lv = t_pts * i64::from(idx.scheduled_games_count[i]);
        level_pts[i] = if lv % t_games == 0 { lv / t_games } else { -1 };
        above_min[i] = lv.div_euclid(t_games) + 1;
        below_max[i] = (lv - 1).div_euclid(t_games);
    }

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

    let mut division_order: Vec<usize> = idx.divs_of_conf[conf].clone();
    division_order.sort_by(|&x, &y| {
        if x == own_div {
            std::cmp::Ordering::Less
        } else if y == own_div {
            std::cmp::Ordering::Greater
        } else {
            let best = |d: usize| -> i64 {
                idx.div_teams[d]
                    .iter()
                    .map(|i| {
                        (state.pct_num(i) * 1000)
                            / i64::from(idx.scheduled_games_count[i]).max(1)
                    })
                    .max()
                    .unwrap_or(0)
            };
            best(y).cmp(&best(x))
        }
    });

    let mut left = [0i32; MAX_TEAMS];
    let mut open_count = 0usize;
    for g in 0..idx.game_ids.len() {
        if state.result[g] == Outcome::Unplayed {
            left[idx.home[g]] += 1;
            left[idx.away[g]] += 1;
            open_count += 1;
        }
    }
    let g_len = idx.game_ids.len();
    let init_place = if want_make && target != ClinchTarget::Playoffs {
        ST_L | ST_B
    } else {
        ST_ALL
    };
    let mut init_allowed = [ST_ALL; MAX_TEAMS];
    for &i in &rivals {
        init_allowed[i] = init_place;
    }

    let mut ctx = StatusCtx {
        idx,
        rules,
        team,
        target,
        want_make,
        all_ties,
        use_conditional,
        nfl_wc: rules.id == "nfl@2020",
        own_div,
        conf,
        t_pts,
        t_games,
        team_conf_num: 2 * i64::from(state.cw[team]) + i64::from(state.ct[team]),
        team_conf_den: 2 * i64::from(idx.scheduled_conf_games_count[team]),
        div_steps,
        rivals,
        own_rivals,
        is_rival,
        division_order,
        level_pts,
        above_min,
        below_max,
        allowed: init_allowed,
        allowed_conf: [-1; MAX_TEAMS],
        to_level: [-1; MAX_TEAMS],
        level_settled: [0; MAX_TEAMS],
        blocking: [false; MAX_TEAMS],
        left,
        open_count,
        need_lo: [0; 2 * MAX_TEAMS],
        need_hi: [0; 2 * MAX_TEAMS],
        f_split: [false; MAX_TEAMS],
        f_open: vec![0; g_len],
        f_placed: vec![0; g_len],
        f_to_home: vec![0; g_len],
        f_home_node: vec![0; g_len],
        f_away_node: vec![0; g_len],
        f_hold: [0; 2 * MAX_TEAMS],
        f_games: std::array::from_fn(|_| Vec::with_capacity(16)),
        f_count: 0,
        flow_seed: 0,
        nodes: 0,
        node_limit,
        deadline,
        hit_limit: false,
        hit_refine_limit: false,
        allow_leaf_solver: allow_leaf_solver && !all_ties && !wins_out,
        leaf_solver_calls: 0,
        leaf_solver_misses: 0,
        leaf_by_solver: false,
        unverified_witness: None,
        search_depth: 0,
        refined: 0,
        refine_depth,
        concrete_tries: 0,
    };

    fn run_restricted(
        ctx: &mut StatusCtx<'_>,
        s: &mut SeasonState,
        restricted: &[(usize, u8)],
        pos: usize,
        init_allowed: &[u8; MAX_TEAMS],
    ) -> ExactSearchOutcome {
        if pos == restricted.len() {
            ctx.allowed = *init_allowed;
            ctx.allowed_conf.fill(-1);
            return ctx.search_status(s);
        }
        let (g, m) = restricted[pos];
        let mut saw_unknown = false;
        for (bit, out) in [
            (MASK_HOME, Outcome::HomeWin),
            (MASK_AWAY, Outcome::AwayWin),
            (MASK_TIE, Outcome::Tie),
        ] {
            if (m & bit) == 0 {
                continue;
            }
            ctx.play(s, g, out);
            let sub = run_restricted(ctx, s, restricted, pos + 1, init_allowed);
            ctx.undo(s, g);
            match sub {
                Some((true, w)) => return Some((true, w)),
                Some((false, _)) => {}
                None => {
                    saw_unknown = true;
                    if ctx.hit_limit {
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

    let out = run_restricted(&mut ctx, &mut state, &restricted, 0, &init_allowed);
    (out, ctx.hit_refine_limit, ctx.unverified_witness, ctx.leaf_by_solver, ctx.nodes)
}
