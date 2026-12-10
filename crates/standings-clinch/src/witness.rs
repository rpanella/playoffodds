//! A search for a counterexample only: a flow through the open games, then short randomised dives, each aiming the
//! team and its rivals at the records a counterexample needs. What it finds has passed the seeding code; when it
//! finds nothing, nothing is known.

use standings_core::{
    ClinchTarget, ClubSet, MAX_TEAMS, Outcome, RulesModule, SeasonIndex, SeasonState, verify_completion,
};

use crate::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};

/// One list's season and the scratch state the search may write to.
pub(crate) struct WitnessSearch<'s, 'a> {
    pub idx: &'a SeasonIndex,
    pub rules: &'a RulesModule,
    /// The season with the team's later games settled.
    pub base: &'s SeasonState,
    pub scratch: &'s mut SeasonState,
    pub team: usize,
    pub target: ClinchTarget,
    pub want_make: bool,
    pub all_ties: bool,
    pub rivals: &'s [usize],
    /// The games open in `base`.
    pub open_games: &'s [usize],
    pub week_games: &'s [usize],
}

impl WitnessSearch<'_, '_> {
    /// A counterexample inside `cube`, or `None` when these attempts find none (which proves nothing). Every
    /// completion returned has passed the seeding code.
    pub(crate) fn find(self, cube: &[u8]) -> Option<Vec<Outcome>> {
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

        for &g in self.open_games {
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
        for &r in self.rivals {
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
            for &r in self.rivals {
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
                        for &blk in self.rivals {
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
            for &r in self.rivals {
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

    /// Whether `a` has swept `b` for good: at least one win, no loss, no tie, and no game between them still open.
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
}
