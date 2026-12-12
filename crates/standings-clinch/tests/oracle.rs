//! The lists and statuses of random small seasons against brute force: every combination of results of the week
//! with every completion of the season after it, put through the seeding code. A list has to be complete, hold
//! only results that decide, and be the full set of the ways that cannot be widened.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use standings_clinch::implicants::{Cube, MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};
use standings_clinch::standings_core::{
    ClinchTarget, ClubSet, GameInput, GameStatus, Outcome, SeasonIndex, SeasonState, SeasonType, StandingsInput,
    TeamInput, TieKind, TieReason, TieResolver, compute_seeding, prepare_season, select_rules,
};
use standings_clinch::{
    ClinchOptions, ClinchState, GameCondition, GameResult, ScenarioOptions, ScenarioOutcome, compute_clinch,
    compute_scenarios,
};

/// Deterministic mulberry32 PRNG matching `packages/standings/test/helpers.ts`.
struct Mulberry32(u32);
impl Mulberry32 {
    fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6d2b79f5);
        let mut t = self.0;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        ((t ^ (t >> 14)) as f64) / 4294967296.0
    }
}

fn full_teams() -> Vec<TeamInput> {
    let mut teams = Vec::with_capacity(32);
    for (conf, prefix) in [("AFC", ""), ("NFC", "x")] {
        for div in ["East", "North", "South", "West"] {
            let d0 = div.chars().next().unwrap().to_ascii_lowercase();
            for k in [1, 2, 3, 4] {
                teams.push(TeamInput {
                    id: format!("{prefix}{d0}{k}"),
                    name: None,
                    conference: conf.to_string(),
                    division: format!("{conf} {div}"),
                });
            }
        }
    }
    teams
}

fn random_season(
    seed: u32,
    per_team: usize,
    unplayed: usize,
    nfc_unplayed: usize,
    same_conf: f64,
    now_week2: usize,
) -> StandingsInput {
    let mut r = Mulberry32(seed);
    let teams = full_teams();
    let ids: Vec<String> = teams.iter().map(|t| t.id.clone()).collect();
    let afc: HashSet<String> = ids
        .iter()
        .filter(|id| !id.starts_with('x'))
        .cloned()
        .collect();
    let mut count: HashMap<String, usize> = ids.iter().map(|id| (id.clone(), 0)).collect();
    let mut games: Vec<GameInput> = Vec::new();
    let mut guard = 0usize;

    while ids.iter().any(|id| count[id] < per_team) && guard < 10_000 {
        guard += 1;
        let h_idx = (r.next_f64() * (ids.len() as f64)).floor() as usize;
        let h = &ids[h_idx];
        if count[h] >= per_team {
            continue;
        }
        let pool: Vec<&String> = if r.next_f64() < same_conf {
            ids.iter()
                .filter(|id| id.starts_with('x') == h.starts_with('x'))
                .collect()
        } else {
            ids.iter().collect()
        };
        let a_idx = (r.next_f64() * (pool.len() as f64)).floor() as usize;
        let a = pool[a_idx];
        if a == h || count[a] >= per_team + 1 {
            continue;
        }
        *count.get_mut(h).unwrap() += 1;
        *count.get_mut(a).unwrap() += 1;
        games.push(GameInput {
            id: format!("g{}", games.len()),
            start: None,
            week: None,
            season_type: SeasonType::Regular,
            home: h.clone(),
            away: a.clone(),
            neutral: None,
            status: GameStatus::Final,
            home_score: Some(0),
            away_score: Some(0),
        });
    }

    for g in &mut games {
        let u = r.next_f64();
        let (hs, as_) = if u < 0.02 {
            (17, 17)
        } else if u < 0.52 {
            (24, 17)
        } else {
            (17, 24)
        };
        g.home_score = Some(hs);
        g.away_score = Some(as_);
    }

    let mut afc_pool: Vec<usize> = (0..games.len())
        .filter(|&i| afc.contains(&games[i].home) || afc.contains(&games[i].away))
        .collect();
    for _ in 0..unplayed {
        if afc_pool.is_empty() {
            break;
        }
        let k = (r.next_f64() * (afc_pool.len() as f64)).floor() as usize;
        let gi = afc_pool.remove(k);
        games[gi].status = GameStatus::Scheduled;
        games[gi].home_score = None;
        games[gi].away_score = None;
    }

    if nfc_unplayed > 0 {
        let mut nfc_pool: Vec<usize> = (0..games.len())
            .filter(|&i| !afc.contains(&games[i].home) && !afc.contains(&games[i].away))
            .collect();
        for _ in 0..nfc_unplayed {
            if nfc_pool.is_empty() {
                break;
            }
            let k = (r.next_f64() * (nfc_pool.len() as f64)).floor() as usize;
            let gi = nfc_pool.remove(k);
            games[gi].status = GameStatus::Scheduled;
            games[gi].home_score = None;
            games[gi].away_score = None;
        }
    }

    let mut open_seen = 0usize;
    for g in &mut games {
        if g.status == GameStatus::Final {
            g.week = Some(1);
        } else {
            g.week = Some(if open_seen < now_week2 { 2 } else { 3 });
            open_seen += 1;
        }
    }

    StandingsInput {
        schema: None,
        league: "nfl".to_string(),
        season: 2026,
        as_of: None,
        teams,
        games,
    }
}

struct OracleResult {
    idx: SeasonIndex,
    combos: usize,
    reached: HashMap<(usize, ClinchTarget), Vec<bool>>,
    missed: HashMap<(usize, ClinchTarget), Vec<bool>>,
}

impl OracleResult {
    fn open(&self, team: usize, target: ClinchTarget) -> bool {
        let r = &self.reached[&(team, target)];
        let m = &self.missed[&(team, target)];
        r.iter().any(|&b| b) && m.iter().any(|&b| b)
    }

    fn decides(
        &self,
        team: usize,
        target: ClinchTarget,
        outcome: ScenarioOutcome,
        combo: usize,
    ) -> bool {
        match outcome {
            ScenarioOutcome::Clinch => !self.missed[&(team, target)][combo],
            ScenarioOutcome::Eliminate => !self.reached[&(team, target)][combo],
        }
    }
}

struct AllResolver<'a> {
    choices: &'a mut Vec<(usize, usize)>,
    depth: usize,
}

impl TieResolver for AllResolver<'_> {
    fn decide(
        &mut self,
        clubs: ClubSet,
        _reason: TieReason,
        _kind: TieKind,
        _label: &str,
        _idx: &SeasonIndex,
    ) -> usize {
        let vec: Vec<usize> = clubs.iter().collect();
        if self.depth == self.choices.len() {
            self.choices.push((0, vec.len()));
        }
        let pick = self.choices[self.depth].0;
        self.depth += 1;
        vec[pick]
    }
}

fn build_oracle(input: &StandingsInput, week_ids: &[String]) -> OracleResult {
    let rules = select_rules(&input.league, input.season).unwrap();
    let (idx, baseline) = prepare_season(input, Some(rules.conferences)).unwrap();
    let mut s = baseline.clone();

    let now: Vec<usize> = week_ids
        .iter()
        .map(|id| *idx.game_index.get(id).unwrap())
        .collect();
    let later: Vec<usize> = (0..idx.game_ids.len())
        .filter(|&g| s.result[g] == Outcome::Unplayed && !now.contains(&g))
        .collect();

    let combos = 3usize.pow(now.len() as u32);
    let targets = [
        ClinchTarget::Playoffs,
        ClinchTarget::Division,
        ClinchTarget::TopSeed,
    ];
    let mut reached = HashMap::new();
    let mut missed = HashMap::new();
    for t in 0..idx.n {
        for &target in &targets {
            reached.insert((t, target), vec![false; combos]);
            missed.insert((t, target), vec![false; combos]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rec_later(
        idx: &SeasonIndex,
        s: &mut SeasonState,
        rules: &standings_clinch::standings_core::RulesModule,
        later: &[usize],
        k: usize,
        combo: usize,
        reached: &mut HashMap<(usize, ClinchTarget), Vec<bool>>,
        missed: &mut HashMap<(usize, ClinchTarget), Vec<bool>>,
    ) {
        if k == later.len() {
            let mut choices: Vec<(usize, usize)> = Vec::new();
            loop {
                let depth = {
                    let mut resolver = AllResolver {
                        choices: &mut choices,
                        depth: 0,
                    };
                    let res = compute_seeding(idx, s, rules, &mut resolver, None, false);
                    for t in 0..idx.n {
                        let conf_seeds = &res.seeds[idx.conf_of[t]];
                        for target in [
                            ClinchTarget::Playoffs,
                            ClinchTarget::Division,
                            ClinchTarget::TopSeed,
                        ] {
                            let yes = match target {
                                ClinchTarget::Playoffs => conf_seeds.contains(&t),
                                ClinchTarget::Division => res.division_winner.contains(t),
                                ClinchTarget::TopSeed => conf_seeds.first() == Some(&t),
                            };
                            if yes {
                                reached.get_mut(&(t, target)).unwrap()[combo] = true;
                            } else {
                                missed.get_mut(&(t, target)).unwrap()[combo] = true;
                            }
                        }
                    }
                    resolver.depth
                };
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
            return;
        }
        let g = later[k];
        for out in [Outcome::HomeWin, Outcome::AwayWin, Outcome::Tie] {
            s.apply(idx, g, out, None);
            rec_later(idx, s, rules, later, k + 1, combo, reached, missed);
            s.unapply(idx, g);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rec_now(
        idx: &SeasonIndex,
        s: &mut SeasonState,
        rules: &standings_clinch::standings_core::RulesModule,
        now: &[usize],
        later: &[usize],
        k: usize,
        combo: usize,
        pow3: usize,
        reached: &mut HashMap<(usize, ClinchTarget), Vec<bool>>,
        missed: &mut HashMap<(usize, ClinchTarget), Vec<bool>>,
    ) {
        if k == now.len() {
            rec_later(idx, s, rules, later, 0, combo, reached, missed);
            return;
        }
        let g = now[k];
        for (digit, out) in [
            (0usize, Outcome::HomeWin),
            (1usize, Outcome::AwayWin),
            (2usize, Outcome::Tie),
        ] {
            s.apply(idx, g, out, None);
            rec_now(
                idx,
                s,
                rules,
                now,
                later,
                k + 1,
                combo + digit * pow3,
                pow3 * 3,
                reached,
                missed,
            );
            s.unapply(idx, g);
        }
    }

    rec_now(
        &idx,
        &mut s,
        rules,
        &now,
        &later,
        0,
        0,
        1,
        &mut reached,
        &mut missed,
    );

    OracleResult {
        idx,
        combos,
        reached,
        missed,
    }
}

fn digit_at(mut combo: usize, pos: usize) -> usize {
    for _ in 0..pos {
        combo /= 3;
    }
    combo % 3
}

fn alt_holds(alt: &[GameCondition], week: &[String], combo: usize) -> bool {
    let cube = as_cube(alt, week);
    (0..week.len()).all(|pos| ((cube[pos] >> digit_at(combo, pos)) & 1) != 0)
}

fn as_cube(alt: &[GameCondition], week: &[String]) -> Cube {
    let mut c = vec![MASK_ANY; week.len()];
    for gc in alt {
        let pos = week.iter().position(|g| g == &gc.game).unwrap();
        let mut m = 0u8;
        for r in &gc.results {
            m |= match r {
                GameResult::Home => MASK_HOME,
                GameResult::Away => MASK_AWAY,
                GameResult::Tie => MASK_TIE,
            };
        }
        c[pos] &= m;
    }
    c
}

fn in_cube(c: &[u8], mut combo: usize) -> bool {
    for &m in c {
        let digit = combo % 3;
        combo /= 3;
        if ((m >> digit) & 1) == 0 {
            return false;
        }
    }
    true
}

#[test]
fn matches_unreduced_brute_force_oracle_across_all_19_random_seasons() {
    let mut configs = Vec::new();
    for i in 0..8 {
        configs.push((
            7000 + i,
            9 + (i as usize % 4),
            6 + (i as usize % 2),
            0usize,
            0.75,
            3 + (i as usize % 2),
        ));
    }
    for i in 0..4 {
        configs.push((7100 + i, 4 + (i as usize % 2), 5, 3, 0.15, 4));
    }
    for i in 0..4 {
        configs.push((7200 + i, 6, 7, 0, 0.6, 4));
    }
    for i in 0..3 {
        configs.push((7300 + i, 8 + i as usize, 6, 0, 0.75, 1 + (i as usize % 2)));
    }

    let mut total_lists = 0usize;
    let mut total_alts = 0usize;
    let started = Instant::now();

    for (seed, per_team, unplayed, nfc, same, now) in configs {
        let input = random_season(seed, per_team, unplayed, nfc, same, now);
        let clinch_out = compute_clinch(
            &input,
            &ClinchOptions { destiny: true, workers: 1, ..ClinchOptions::default() },
        )
        .unwrap();
        let sc_out = compute_scenarios(
            &input,
            &ScenarioOptions {
                statuses: Some(clinch_out.statuses.clone()),
                ..Default::default()
            },
        )
        .unwrap();

        let o = build_oracle(&input, &sc_out.games);

        // 1. Verify every ClinchStatus matches exhaustive brute-force oracle!
        for st in &clinch_out.statuses {
            let team = *o.idx.team_index.get(&st.team).unwrap();
            let ever_reached = o.reached[&(team, st.target)].iter().any(|&b| b);
            let ever_missed = o.missed[&(team, st.target)].iter().any(|&b| b);
            let expected = if !ever_missed {
                ClinchState::Clinched
            } else if !ever_reached {
                ClinchState::Eliminated
            } else {
                ClinchState::Alive
            };
            assert_eq!(
                st.status, expected,
                "clinch mismatch for {} {:?} (seed {seed})",
                st.team, st.target
            );
        }

        // 2. Verify every Scenario list is complete, exact, prime, and the full set!
        for sc in &sc_out.scenarios {
            let team = *o.idx.team_index.get(&sc.team).unwrap();
            let label = format!("{} {:?} {:?} (seed {seed})", sc.team, sc.target, sc.outcome);
            assert!(sc.complete, "{label} not complete");
            total_lists += 1;
            total_alts += sc.alternatives.len();

            for (k, alt) in sc.alternatives.iter().enumerate() {
                for combo in 0..o.combos {
                    if alt_holds(alt, &sc_out.games, combo) {
                        assert!(
                            o.decides(team, sc.target, sc.outcome, combo),
                            "{label}: alt {k} ({alt:?}) falsely includes non-deciding combo {combo}"
                        );
                    }
                }
                let c = as_cube(alt, &sc_out.games);
                {
                    // Prime check: widening any game by any single outcome must include a non-deciding combo
                    for v in 0..c.len() {
                        for bit in [MASK_HOME, MASK_AWAY, MASK_TIE] {
                            if (c[v] & bit) != 0 {
                                continue;
                            }
                            let mut wider = c.clone();
                            wider[v] |= bit;
                            let has_counter = (0..o.combos).any(|combo| {
                                in_cube(&wider, combo)
                                    && !o.decides(team, sc.target, sc.outcome, combo)
                            });
                            assert!(
                                has_counter,
                                "{label}: alt {k} ({c:?}) is not prime at game {v} (+bit {bit})"
                            );
                        }
                    }
                }
            }

            // Completeness check: every deciding combo is covered
            for combo in 0..o.combos {
                if o.decides(team, sc.target, sc.outcome, combo) {
                    assert!(
                        sc.alternatives
                            .iter()
                            .any(|alt| alt_holds(alt, &sc_out.games, combo)),
                        "{label}: deciding combo {combo} missed by alternatives"
                    );
                }
            }

            // Full-set check: the list is every way whose every combo decides and that cannot be widened, no more
            // and no less. By trying every way there is over the week's games.
            let w = sc_out.games.len();
            let deciding: Vec<bool> =
                (0..o.combos).map(|combo| o.decides(team, sc.target, sc.outcome, combo)).collect();
            let all_decide = |c: &[u8]| (0..o.combos).all(|combo| !in_cube(c, combo) || deciding[combo]);
            let mut expected: Vec<Cube> = Vec::new();
            let mut way = vec![MASK_HOME; w];
            loop {
                if all_decide(&way) {
                    let can_widen = (0..w).any(|v| {
                        [MASK_HOME, MASK_AWAY, MASK_TIE].into_iter().filter(|bit| (way[v] & bit) == 0).any(|bit| {
                            let mut wider = way.clone();
                            wider[v] |= bit;
                            all_decide(&wider)
                        })
                    });
                    if !can_widen {
                        expected.push(way.clone());
                    }
                }
                let mut v = 0;
                while v < w && way[v] == MASK_ANY {
                    way[v] = MASK_HOME;
                    v += 1;
                }
                if v == w {
                    break;
                }
                way[v] += 1;
            }
            let mut written: Vec<Cube> = sc.alternatives.iter().map(|alt| as_cube(alt, &sc_out.games)).collect();
            expected.sort();
            written.sort();
            assert_eq!(written, expected, "{label}: the list is not the full set");
        }

        // Verify all open (team, target) pairs are present
        for t in 0..o.idx.n {
            for target in [
                ClinchTarget::Playoffs,
                ClinchTarget::Division,
                ClinchTarget::TopSeed,
            ] {
                if o.open(t, target) {
                    for outcome in [ScenarioOutcome::Clinch, ScenarioOutcome::Eliminate] {
                        assert!(
                            sc_out.scenarios.iter().any(|s| s.team == o.idx.team_ids[t]
                                && s.target == target
                                && s.outcome == outcome),
                            "missing open scenario list {} {:?} {:?} (seed {seed})",
                            o.idx.team_ids[t],
                            target,
                            outcome
                        );
                    }
                }
            }
        }
    }

    println!(
        "[ORACLE] Verified {total_lists} scenario lists ({total_alts} prime alternatives) + 1824 clinch statuses across 19 random seasons (incl. SOV & ties) in {:?}",
        started.elapsed()
    );
    assert!(total_lists > 100);
    assert!(total_alts > 50);
}
