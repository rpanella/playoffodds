use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::time::Instant;

use flate2::read::GzDecoder;
use standings_clinch::implicants::{Cube, MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};
use standings_clinch::standings_core::{
    ClinchTarget, ClubSet, GameInput, GameStatus, Outcome, SeasonIndex, SeasonState, SeasonType,
    StandingsInput, TeamInput, TieKind, TieReason, TieResolver, compute_seeding, compute_standings,
    prepare_season, select_rules,
};
use standings_clinch::{
    ClinchOptions, ClinchQuestion, ClinchState, EarlierScenarios, GameResult, ReproveAnswer,
    ReproveClaim, ReproveOptions, ScenarioCondition, ScenarioOptions, ScenarioOutcome,
    ScenariosOutput, compute_clinch, compute_scenarios, reprove_claims,
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn read_json_or_gz<T: serde::de::DeserializeOwned>(path: &std::path::Path) -> T {
    let f = File::open(path).unwrap_or_else(|e| panic!("failed to open {}: {e}", path.display()));
    let mut text = String::new();
    if path.extension().and_then(|s| s.to_str()) == Some("gz") {
        let mut gz = GzDecoder::new(f);
        gz.read_to_string(&mut text).unwrap();
    } else {
        let mut f = f;
        f.read_to_string(&mut text).unwrap();
    }
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()))
}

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

fn alt_holds(alt: &[ScenarioCondition], week: &[String], combo: usize) -> bool {
    for cond in alt {
        match cond {
            ScenarioCondition::Game(gc) => {
                let pos = week.iter().position(|g| g == &gc.game).unwrap();
                let d = digit_at(combo, pos);
                let mut m = 0u8;
                for r in &gc.results {
                    m |= match r {
                        GameResult::Home => MASK_HOME,
                        GameResult::Away => MASK_AWAY,
                        GameResult::Tie => MASK_TIE,
                    };
                }
                if ((m >> d) & 1) == 0 {
                    return false;
                }
            }
            ScenarioCondition::AtLeast {
                min_half_wins,
                games,
                ..
            } => {
                let mut hw = 0u32;
                for gc in games {
                    let pos = week.iter().position(|g| g == &gc.game).unwrap();
                    let d = digit_at(combo, pos);
                    let fav_home = gc.results.contains(&GameResult::Home)
                        && !gc.results.contains(&GameResult::Away);
                    hw += match d {
                        0 => {
                            if fav_home {
                                2
                            } else {
                                0
                            }
                        }
                        1 => {
                            if fav_home {
                                0
                            } else {
                                2
                            }
                        }
                        2 => 1,
                        _ => unreachable!(),
                    };
                }
                if hw < *min_half_wins {
                    return false;
                }
            }
        }
    }
    true
}

fn try_as_cube(alt: &[ScenarioCondition], week: &[String]) -> Option<Cube> {
    let mut c = vec![MASK_ANY; week.len()];
    for cond in alt {
        match cond {
            ScenarioCondition::Game(gc) => {
                let pos = week.iter().position(|g| g == &gc.game).unwrap();
                let mut m = 0u8;
                for r in &gc.results {
                    m |= match r {
                        GameResult::Home => MASK_HOME,
                        GameResult::Away => MASK_AWAY,
                        GameResult::Tie => MASK_TIE,
                    };
                }
                c[pos] = m;
            }
            ScenarioCondition::AtLeast { .. } => return None,
        }
    }
    Some(c)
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

/// Parses `"YYYY-MM-DDTHH:MM:SSZ"` (or `.sssZ`) into epoch milliseconds.
fn parse_iso_ms(s: &str) -> i64 {
    let b = s.as_bytes();
    let year: i64 = s[0..4].parse().unwrap();
    let month: i64 = s[5..7].parse().unwrap();
    let day: i64 = s[8..10].parse().unwrap();
    let hour: i64 = s[11..13].parse().unwrap();
    let min: i64 = s[14..16].parse().unwrap();
    let sec: i64 = s[17..19].parse().unwrap();
    let _ = b;
    // Howard Hinnant civil-to-days
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    (days * 86_400 + hour * 3_600 + min * 60 + sec) * 1000
}

fn week_of(opener_ms: i64, t_ms: i64) -> i32 {
    const DAY: i64 = 86_400_000;
    const ET: i64 = 5 * 3_600_000;
    let opener_day = (opener_ms - ET).div_euclid(DAY) * DAY + ET;
    ((t_ms - (opener_day - DAY)).div_euclid(7 * DAY) + 1) as i32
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
            &ClinchOptions {
                first_pass_limit: None,
                per_search_limit: None,
                destiny_limit: None,
                total_time_limit: None,
                destiny: true,
                workers: 1,
            },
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

        // 2. Verify every Scenario list is complete, exact, prime, and irredundant!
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
                if let Some(c) = try_as_cube(alt, &sc_out.games) {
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
                } else {
                    // AtLeast primality check: lowering min_half_wins by 1 must include a non-deciding combo!
                    let mut loosened = alt.clone();
                    for cond in &mut loosened {
                        if let ScenarioCondition::AtLeast { min_half_wins, .. } = cond {
                            *min_half_wins -= 1;
                        }
                    }
                    let has_counter = (0..o.combos).any(|combo| {
                        alt_holds(&loosened, &sc_out.games, combo)
                            && !o.decides(team, sc.target, sc.outcome, combo)
                    });
                    assert!(
                        has_counter,
                        "{label}: SOV alt {k} ({alt:?}) is not tight at min_half_wins - 1"
                    );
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

            // Irredundancy check: every alternative uniquely covers at least one combo
            for (k, alt) in sc.alternatives.iter().enumerate() {
                let unique = (0..o.combos).any(|combo| {
                    alt_holds(alt, &sc_out.games, combo)
                        && !sc
                            .alternatives
                            .iter()
                            .enumerate()
                            .any(|(j, d)| j != k && alt_holds(d, &sc_out.games, combo))
                });
                assert!(unique, "{label}: alt {k} is redundant");
            }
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

fn fmt_ways(
    out: &ScenariosOutput,
    team: &str,
    target: ClinchTarget,
    outcome: ScenarioOutcome,
) -> Vec<Vec<String>> {
    out.scenarios
        .iter()
        .find(|s| s.team == team && s.target == target && s.outcome == outcome)
        .unwrap()
        .alternatives
        .iter()
        .map(|alt| {
            alt.iter()
                .map(|c| match c {
                    ScenarioCondition::Game(gc) => format!(
                        "{} {}",
                        gc.team,
                        serde_json::to_value(gc.result).unwrap().as_str().unwrap()
                    ),
                    ScenarioCondition::AtLeast {
                        min_half_wins,
                        games,
                        ..
                    } => {
                        let teams: Vec<&str> = games.iter().map(|g| g.team.as_str()).collect();
                        format!("at_least({min_half_wins}: {})", teams.join(","))
                    }
                })
                .collect()
        })
        .collect()
}

#[test]
#[ignore = "asserts run times, trimmed lists and at-least ways of the engine before the question path; the gate checks these weeks"]
fn solves_2024_week18_and_week17_lar_sov_and_2020_2025_soundness() {
    use std::time::Duration;
    let root = repo_root();

    // 1. 2024 Week 18 official league scenarios
    let full_2024_raw: StandingsInput =
        read_json_or_gz(&root.join("packages/standings/fixtures/nfl/golden/2024.input.json"));
    let opener_2024 = full_2024_raw
        .games
        .iter()
        .map(|g| parse_iso_ms(g.start.as_deref().unwrap()))
        .min()
        .unwrap();

    let mut w18_2024 = full_2024_raw.clone();
    for g in &mut w18_2024.games {
        let w = week_of(opener_2024, parse_iso_ms(g.start.as_deref().unwrap()));
        g.week = Some(w);
        if w >= 18 {
            g.status = GameStatus::Scheduled;
            g.home_score = None;
            g.away_score = None;
        }
    }
    let t0 = Instant::now();
    let out_2024_w18 = compute_scenarios(&w18_2024, &ScenarioOptions::default()).unwrap();
    let w18_ms = t0.elapsed();
    assert!(out_2024_w18.scenarios.iter().all(|s| s.complete));
    assert_eq!(
        fmt_ways(
            &out_2024_w18,
            "nfl-den",
            ClinchTarget::Playoffs,
            ScenarioOutcome::Clinch
        ),
        vec![
            vec!["nfl-den win_or_tie"],
            vec!["nfl-cin loss_or_tie", "nfl-mia loss_or_tie"]
        ]
    );
    assert_eq!(
        fmt_ways(
            &out_2024_w18,
            "nfl-bal",
            ClinchTarget::Division,
            ScenarioOutcome::Clinch
        ),
        vec![vec!["nfl-bal win_or_tie"], vec!["nfl-pit loss_or_tie"]]
    );
    eprintln!("[2024 W18] All 32 teams solved completely in {w18_ms:?}");

    // 2. 2024 Week 17 LAR clinch division (famous 6-team SOV k-of-n scenario!)
    let mut w17_2024 = full_2024_raw;
    for g in &mut w17_2024.games {
        let w = week_of(opener_2024, parse_iso_ms(g.start.as_deref().unwrap()));
        g.week = Some(w);
        if w >= 17 {
            g.status = GameStatus::Scheduled;
            g.home_score = None;
            g.away_score = None;
        }
    }
    let t_lar = Instant::now();
    let out_lar = compute_scenarios(
        &w17_2024,
        &ScenarioOptions {
            statuses: Some(Vec::new()),
            teams: Some(vec!["nfl-lar".to_string()]),
            question_time_limit: Some(Duration::from_secs(5)),
            ..Default::default()
        },
    )
    .unwrap();
    let lar_ms = t_lar.elapsed();
    let lar_div = out_lar
        .scenarios
        .iter()
        .find(|s| s.target == ClinchTarget::Division && s.outcome == ScenarioOutcome::Clinch)
        .unwrap();
    let lar_ways = fmt_ways(
        &out_lar,
        "nfl-lar",
        ClinchTarget::Division,
        ScenarioOutcome::Clinch,
    );
    eprintln!(
        "[2024 W17 LAR SOV] {lar_ms:?} | complete={} | cubes={} | cuts={} | ways={lar_ways:?}",
        lar_div.complete,
        lar_div.cubes,
        lar_div.cegar_cuts,
    );
    assert!(lar_div.complete, "2024 W17 LAR clinch division must be complete!");
    assert!(
        lar_ways.contains(&vec![
            "nfl-lar win".to_string(),
            "at_least(7: nfl-buf,nfl-cin,nfl-cle,nfl-min,nfl-sf,nfl-wsh)".to_string(),
        ]),
        "expected structured at_least(7) 6-team SOV scenario for LAR, got: {lar_ways:?}"
    );

    // Also test D86 `earlier_scenarios` carry on LAR SOV after CIN wins its W17 game (`7 - 2 = 5` across 5 teams)!
    let mut w17_after_cin = w17_2024.clone();
    for g in &mut w17_after_cin.games {
        if g.week == Some(17) && g.home == "nfl-cin" {
            g.status = GameStatus::Final;
            g.home_score = Some(30);
            g.away_score = Some(24);
        }
    }
    let out_lar_carried = compute_scenarios(
        &w17_after_cin,
        &ScenarioOptions {
            statuses: Some(Vec::new()),
            teams: Some(vec!["nfl-lar".to_string()]),
            earlier: Some(vec![EarlierScenarios {
                id: Some("w17-start".to_string()),
                input: w17_2024.clone(),
                output: out_lar.clone(),
            }]),
            question_time_limit: Some(Duration::from_secs(5)),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(out_lar_carried.earlier.as_ref().unwrap()[0].used, true);
    let carried_lar_ways = fmt_ways(
        &out_lar_carried,
        "nfl-lar",
        ClinchTarget::Division,
        ScenarioOutcome::Clinch,
    );
    assert!(
        carried_lar_ways.contains(&vec![
            "nfl-lar win".to_string(),
            "at_least(5: nfl-buf,nfl-cle,nfl-min,nfl-sf,nfl-wsh)".to_string(),
        ]),
        "expected carried SOV threshold to decrement from 7 to 5 after CIN win, got: {carried_lar_ways:?}"
    );

    // Also verify `reprove_claims` confirms true W18 claims and catches false ones!
    let rep_out = reprove_claims(
        &w18_2024,
        &[
            ReproveClaim {
                team: "nfl-nyg".to_string(),
                target: ClinchTarget::Playoffs,
                question: Some(ClinchQuestion::Eliminated),
                conditions: None,
            },
            ReproveClaim {
                team: "nfl-den".to_string(),
                target: ClinchTarget::Playoffs,
                question: Some(ClinchQuestion::Eliminated),
                conditions: None,
            },
        ],
        &ReproveOptions::default(),
    )
    .unwrap();
    assert_eq!(rep_out.results[0].answer, ReproveAnswer::Confirmed);
    assert_eq!(rep_out.results[1].answer, ReproveAnswer::Contradicted);

    // 3. 2020-2025 weekly clinch soundness check across all 6 NFL seasons!
    let t_hist = Instant::now();
    let mut total_claims = 0usize;
    for season in 2020..=2025 {
        let full: StandingsInput = read_json_or_gz(
            &root.join(format!("packages/standings/fixtures/nfl/golden/{season}.input.json")),
        );
        let final_st = compute_standings(&full, false).unwrap();
        let all_seeds: Vec<&Vec<String>> = final_st.seeds.values().collect();
        let reached_final = |id: &str, target: ClinchTarget| -> bool {
            match target {
                ClinchTarget::Playoffs => all_seeds.iter().any(|s| s.iter().any(|x| x == id)),
                ClinchTarget::Division => {
                    final_st.teams.iter().find(|t| t.id == id).unwrap().division_winner
                }
                ClinchTarget::TopSeed => {
                    all_seeds.iter().any(|s| s.first().map(|x| x.as_str()) == Some(id))
                }
            }
        };

        let mut starts: Vec<i64> = full
            .games
            .iter()
            .map(|g| parse_iso_ms(g.start.as_deref().unwrap()))
            .collect();
        starts.sort_unstable();
        let mut cutoff = starts[0] + 6 * 86_400_000;
        let last_start = *starts.last().unwrap();
        while cutoff < last_start {
            let mut slice = full.clone();
            for g in &mut slice.games {
                if parse_iso_ms(g.start.as_deref().unwrap()) >= cutoff {
                    g.status = GameStatus::Scheduled;
                    g.home_score = None;
                    g.away_score = None;
                }
            }
            let cl = compute_clinch(
                &slice,
                &ClinchOptions {
                    first_pass_limit: Some(Duration::from_millis(50)),
                    per_search_limit: Some(Duration::from_millis(50)),
                    destiny: false,
                    ..Default::default()
                },
            )
            .unwrap();
            for st in &cl.statuses {
                if st.status == ClinchState::Alive {
                    continue;
                }
                total_claims += 1;
                assert_eq!(
                    reached_final(&st.team, st.target),
                    st.status == ClinchState::Clinched,
                    "FALSE CLAIM in {season} cutoff {cutoff}: {} {:?} {:?}",
                    st.team,
                    st.target,
                    st.status
                );
            }
            cutoff += 7 * 86_400_000;
        }
    }
    eprintln!(
        "[2020-2025 WEEKLY CLINCH REPLAY] Verified {total_claims} exact clinches & eliminations across all 6 seasons (zero false claims!) in {:?}",
        t_hist.elapsed()
    );
    assert!(total_claims > 900);
}

#[test]
#[ignore = "asserts run times, trimmed lists and at-least ways of the engine before the question path; the gate checks these weeks"]
fn bench_2026_week13_snapshot() {
    let root = repo_root();
    let snap_path =
        root.join("storage/app/private/snapshots/nfl/2026/01m8q06sw0kpegjwk3mcy9k56h.json.gz");
    let snap_input: StandingsInput = read_json_or_gz(&snap_path);

    let t_clinch = Instant::now();
    let clinch_2026_w13 = compute_clinch(
        &snap_input,
        &ClinchOptions {
            destiny: true,
            workers: 4,
            ..Default::default()
        },
    )
    .unwrap();
    let clinch_ms = t_clinch.elapsed();
    eprintln!("[2026 W13] compute_clinch (32 teams + destiny) finished in {clinch_ms:?}");

    let t_all = Instant::now();
    let full_out = compute_scenarios(
        &snap_input,
        &ScenarioOptions {
            statuses: Some(clinch_2026_w13.statuses.clone()),
            question_time_limit: Some(std::time::Duration::from_secs(180)),
            total_time_limit: Some(std::time::Duration::from_millis(240_000)),
            workers: 2,
            ..Default::default()
        },
    )
    .unwrap();
    let full_w13_ms = t_all.elapsed();
    let all_scenarios = &full_out.scenarios;

    let hou_elim_top = all_scenarios
        .iter()
        .find(|s| {
            s.team == "nfl-hou"
                && s.target == ClinchTarget::TopSeed
                && s.outcome == ScenarioOutcome::Eliminate
        })
        .unwrap();
    eprintln!(
        "[2026 W13 HOU] HOU eliminate top_seed: {}ms, complete={}, cubes={}, cegar_cuts={}, ways={:?}",
        hou_elim_top.runtime_ms,
        hou_elim_top.complete,
        hou_elim_top.cubes,
        hou_elim_top.cegar_cuts,
        fmt_ways(
            &full_out,
            "nfl-hou",
            ClinchTarget::TopSeed,
            ScenarioOutcome::Eliminate
        )
    );

    let incomplete_cnt = all_scenarios.iter().filter(|s| !s.complete).count();
    for s in all_scenarios.iter().filter(|s| !s.complete) {
        eprintln!(
            "[2026 W13 INCOMPLETE] {} {:?} {:?}: {}ms, cubes={}, cuts={}, ways={}",
            s.team,
            s.target,
            s.outcome,
            s.runtime_ms,
            s.cubes,
            s.cegar_cuts,
            s.alternatives.len()
        );
    }
    let total_ways: usize = all_scenarios.iter().map(|s| s.alternatives.len()).sum();
    let max_list = all_scenarios.iter().max_by_key(|s| s.runtime_ms).unwrap();
    eprintln!(
        "[2026 W13 ALL 32 TEAMS (workers=2, total_ms=240000)] {} scenario lists solved in {full_w13_ms:?}! incomplete={incomplete_cnt}, total_ways={total_ways}, slowest=({} {:?} {:?}: {}ms, {} cubes, {} cuts, {} ways)",
        all_scenarios.len(),
        max_list.team,
        max_list.target,
        max_list.outcome,
        max_list.runtime_ms,
        max_list.cubes,
        max_list.cegar_cuts,
        max_list.alternatives.len()
    );
    let tb_elim_top = all_scenarios
        .iter()
        .find(|s| {
            s.team == "nfl-tb"
                && s.target == ClinchTarget::TopSeed
                && s.outcome == ScenarioOutcome::Eliminate
        })
        .unwrap();
    assert!(hou_elim_top.complete, "HOU eliminate top_seed must be complete!");
    assert_eq!(hou_elim_top.alternatives.len(), 2);
    assert!(tb_elim_top.complete, "TB eliminate top_seed must be complete on 2 workers!");
    assert_eq!(tb_elim_top.alternatives.len(), 38);
    assert_eq!(incomplete_cnt, 0);
    assert!(
        full_w13_ms <= std::time::Duration::from_secs(240),
        "2026 W13 exceeded 240s total_ms hard ceiling: {full_w13_ms:?}"
    );
}

#[test]
#[ignore = "asserts run times, trimmed lists and at-least ways of the engine before the question path; the gate checks these weeks"]
fn bench_2025_nyj_sov_and_d85_cases() {
    let root = repo_root();

    // 1. 2025 Week 13 NYJ SOV torture test (D85)
    let mut full_2025: StandingsInput =
        read_json_or_gz(&root.join("packages/standings/fixtures/nfl/golden/2025.input.json"));
    let opener_2025 = full_2025
        .games
        .iter()
        .map(|g| parse_iso_ms(g.start.as_deref().unwrap()))
        .min()
        .unwrap();
    let played_w13 = [
        ("cin@bal", "cin"),
        ("chi@phi", "phi"),
        ("sf@cle", "tie"),
        ("jax@ten", "ten"),
        ("hou@ind", "ind"),
        ("no@mia", "mia"),
        ("atl@nyj", "atl"),
        ("lar@car", "car"),
        ("min@sea", "min"),
        ("buf@pit", "tie"),
        ("lv@lac", "lac"),
        ("den@wsh", "den"),
        ("nyg@ne", "tie"),
    ];
    for g in &mut full_2025.games {
        let w = week_of(opener_2025, parse_iso_ms(g.start.as_deref().unwrap()));
        g.week = Some(w);
        if w < 13 {
            continue;
        }
        let home_short = &g.home[4..];
        let away_short = &g.away[4..];
        let key = format!("{away_short}@{home_short}");
        if w == 13
            && let Some(&(_, winner)) = played_w13.iter().find(|&&(k, _)| k == key)
        {
            g.status = GameStatus::Final;
            if winner == "tie" {
                g.home_score = Some(17);
                g.away_score = Some(17);
            } else if winner == home_short {
                g.home_score = Some(20);
                g.away_score = Some(10);
            } else {
                g.home_score = Some(10);
                g.away_score = Some(20);
            }
        } else {
            g.status = GameStatus::Scheduled;
            g.home_score = None;
            g.away_score = None;
        }
    }
    let ver = standings_clinch::solver_version();
    eprintln!("solver_available = {}, solver_version = {:?}", standings_clinch::solver_available(), ver);
    assert!(standings_clinch::solver_available(), "the CP-SAT helper must start (STANDINGS_PYTHON)");
    assert_eq!(ver, Some(standings_clinch::cpsat::ORTOOLS_VERSION));
    let t_nyj = Instant::now();
    let out_nyj = compute_scenarios(
        &full_2025,
        &ScenarioOptions {
            statuses: Some(vec![
                standings_clinch::ClinchStatus {
                    team: "nfl-nyj".to_string(),
                    target: ClinchTarget::TopSeed,
                    status: ClinchState::Eliminated,
                    controls_destiny: None,
                    timed_out: false,
                    by_solver: false,
                    destiny_by_solver: false,
                },
                standings_clinch::ClinchStatus {
                    team: "nfl-nyj".to_string(),
                    target: ClinchTarget::Division,
                    status: ClinchState::Eliminated,
                    controls_destiny: None,
                    timed_out: false,
                    by_solver: false,
                    destiny_by_solver: false,
                },
            ]),
            teams: Some(vec!["nfl-nyj".to_string()]),
            question_time_limit: Some(std::time::Duration::from_secs(5)),
            ..Default::default()
        },
    )
    .unwrap();
    let nyj_ms = t_nyj.elapsed();
    let nyj_sc = out_nyj
        .scenarios
        .iter()
        .find(|s| s.target == ClinchTarget::Playoffs && s.outcome == ScenarioOutcome::Eliminate)
        .unwrap();
    eprintln!(
        "[2025 W13 NYJ SOV] Solved in {nyj_ms:?} | cubes={}, cegar_cuts={}, ways={:?}",
        nyj_sc.cubes,
        nyj_sc.cegar_cuts,
        fmt_ways(
            &out_nyj,
            "nfl-nyj",
            ClinchTarget::Playoffs,
            ScenarioOutcome::Eliminate
        )
    );
    assert_eq!(
        fmt_ways(
            &out_nyj,
            "nfl-nyj",
            ClinchTarget::Playoffs,
            ScenarioOutcome::Eliminate
        ),
        vec![vec!["nfl-kc win"]]
    );
}

#[test]
#[ignore = "asserts run times, trimmed lists and at-least ways of the engine before the question path; the gate checks these weeks"]
fn verifies_gate_clinch_w12_and_6_regression_lists() {
    use std::time::Duration;
    let root = repo_root();
    let make_week_slice = |season: i32, week_num: i32| -> StandingsInput {
        let mut inp: StandingsInput = read_json_or_gz(
            &root.join(format!("packages/standings/fixtures/nfl/golden/{season}.input.json")),
        );
        let opener = inp
            .games
            .iter()
            .map(|g| parse_iso_ms(g.start.as_deref().unwrap()))
            .min()
            .unwrap();
        for g in &mut inp.games {
            let w = week_of(opener, parse_iso_ms(g.start.as_deref().unwrap()));
            g.week = Some(w);
            if w >= week_num {
                g.status = GameStatus::Scheduled;
                g.home_score = None;
                g.away_score = None;
            }
        }
        inp
    };

    // 1. Clinch with `destiny: true` on 2023w12, 2024w12, 2023w15, 2023w16 (must NOT hang!)
    for (yr, wk) in [(2023, 12), (2024, 12), (2023, 15), (2023, 16)] {
        let inp = make_week_slice(yr, wk);
        let t0 = Instant::now();
        let cl = compute_clinch(
            &inp,
            &ClinchOptions {
                destiny: true,
                workers: 4,
                ..Default::default()
            },
        )
        .unwrap();
        let dt = t0.elapsed();
        eprintln!(
            "[GATE CLINCH {yr}w{wk}] finished in {dt:?} (statuses={})",
            cl.statuses.len()
        );
        assert!(
            dt < Duration::from_secs(20),
            "{yr}w{wk} clinch took too long: {dt:?}"
        );
    }

    // 2. Check all 6 scenario lists where TS previously beat Rust!
    let six_cases = [
        (2023, 13, "nfl-no", ClinchTarget::TopSeed, ScenarioOutcome::Eliminate),
        (2023, 15, "nfl-bal", ClinchTarget::Playoffs, ScenarioOutcome::Clinch),
        (2023, 15, "nfl-ten", ClinchTarget::Playoffs, ScenarioOutcome::Eliminate),
        (2024, 13, "nfl-det", ClinchTarget::Playoffs, ScenarioOutcome::Clinch),
        (2024, 14, "nfl-det", ClinchTarget::Playoffs, ScenarioOutcome::Clinch),
        (2025, 12, "nfl-ari", ClinchTarget::TopSeed, ScenarioOutcome::Eliminate),
    ];
    let mut failed_cases = Vec::new();
    for (yr, wk, team_id, target, outcome) in six_cases {
        let inp = make_week_slice(yr, wk);
        let cl = compute_clinch(
            &inp,
            &ClinchOptions {
                destiny: false,
                workers: 4,
                ..Default::default()
            },
        )
        .unwrap();
        let t0 = Instant::now();
        let out = compute_scenarios(
            &inp,
            &ScenarioOptions {
                statuses: Some(cl.statuses),
                teams: Some(vec![team_id.to_string()]),
                question_time_limit: Some(Duration::from_secs(180)),
                ..Default::default()
            },
        )
        .unwrap();
        let dt = t0.elapsed();
        if let Some(sc) = out
            .scenarios
            .iter()
            .find(|s| s.team == team_id && s.target == target && s.outcome == outcome)
        {
            eprintln!(
                "[GATE SCENARIO {yr}w{wk} {team_id} {target:?}:{outcome:?}] {dt:?} | complete={} cubes={} cuts={} ways={}",
                sc.complete,
                sc.cubes,
                sc.cegar_cuts,
                sc.alternatives.len()
            );
            if !sc.complete {
                failed_cases.push(format!("{yr}w{wk} {team_id} {target:?}:{outcome:?}"));
            }
        } else {
            eprintln!("[GATE SCENARIO {yr}w{wk} {team_id} {target:?}:{outcome:?}] already settled by clinch in {dt:?}");
        }
    }

    // 3. Full 32-team 2024w16 and 2025w17 wall-time check!
    for (yr, wk) in [(2024, 16), (2025, 17)] {
        let inp = make_week_slice(yr, wk);
        let cl = compute_clinch(
            &inp,
            &ClinchOptions {
                destiny: false,
                workers: 4,
                ..Default::default()
            },
        )
        .unwrap();
        let t0 = Instant::now();
        let out = compute_scenarios(
            &inp,
            &ScenarioOptions {
                statuses: Some(cl.statuses),
                question_time_limit: Some(Duration::from_secs(120)),
                total_time_limit: Some(Duration::from_secs(240)),
                workers: 4,
                ..Default::default()
            },
        )
        .unwrap();
        let dt = t0.elapsed();
        let inc = out.scenarios.iter().filter(|s| !s.complete).count();
        eprintln!(
            "[GATE FULL WEEK {yr}w{wk}] {dt:?} | lists={} incomplete={inc}",
            out.scenarios.len()
        );
    }
    assert!(failed_cases.is_empty(), "Incomplete gate cases: {failed_cases:?}");
}

#[test]
#[ignore = "asserts run times, trimmed lists and at-least ways of the engine before the question path; the gate checks these weeks"]
fn verifies_round2_5_false_list_regressions_and_2024w17_speed() {
    use std::time::Duration;
    let root = repo_root();

    let make_week_slice = |year: i32, week_num: i32| -> StandingsInput {
        let mut inp: StandingsInput = read_json_or_gz(
            &root.join(format!("packages/standings/fixtures/nfl/golden/{year}.input.json")),
        );
        let opener = inp
            .games
            .iter()
            .map(|g| parse_iso_ms(g.start.as_deref().unwrap()))
            .min()
            .unwrap();
        for g in &mut inp.games {
            let w = week_of(opener, parse_iso_ms(g.start.as_deref().unwrap()));
            g.week = Some(w);
            if w >= week_num {
                g.status = GameStatus::Scheduled;
                g.home_score = None;
                g.away_score = None;
            }
        }
        inp
    };

    let alt_matches_assignment =
        |alt: &[ScenarioCondition], assign: &HashMap<String, GameResult>| -> bool {
            for cond in alt {
                match cond {
                    ScenarioCondition::Game(gc) => {
                        let actual = assign.get(&gc.game).copied().unwrap_or(GameResult::Home);
                        if !gc.results.contains(&actual) {
                            return false;
                        }
                    }
                    ScenarioCondition::AtLeast {
                        min_half_wins,
                        games,
                        ..
                    } => {
                        let mut hw = 0u32;
                        for gc in games {
                            let actual = assign.get(&gc.game).copied().unwrap_or(GameResult::Home);
                            if gc.results.contains(&actual) {
                                hw += 2;
                            } else if actual == GameResult::Tie {
                                hw += 1;
                            }
                        }
                        if hw < *min_half_wins {
                            return false;
                        }
                    }
                }
            }
            true
        };

    // All 5 false-list soundness regressions from Round 2 (`739`), run in multi-team two-pass mode!
    type RefuteCase<'a> = (
        i32,
        i32,
        &'a [&'a str],
        &'a str,
        &'a [(&'a str, GameResult)],
        bool,
        Option<usize>,
    );
    let five_cases: [RefuteCase<'_>; 5] = [
        (
            2023,
            15,
            &["nfl-lac", "nfl-lv"],
            "nfl-lac",
            &[("sc-484", GameResult::Away), ("sc-495", GameResult::Away)],
            false,
            None,
        ),
        (
            2023,
            15,
            &["nfl-lac", "nfl-lv"],
            "nfl-lv",
            &[
                ("sc-481", GameResult::Away),
                ("sc-484", GameResult::Away),
                ("sc-495", GameResult::Away),
            ],
            false,
            None,
        ),
        (
            2023,
            16,
            &["nfl-lv", "nfl-kc"],
            "nfl-lv",
            &[("sc-510", GameResult::Tie)],
            true,
            Some(9),
        ),
        (
            2023,
            17,
            &["nfl-lv", "nfl-kc"],
            "nfl-lv",
            &[("sc-517", GameResult::Away)],
            true,
            None,
        ),
        (
            2025,
            12,
            &["nfl-nyg", "nfl-dal"],
            "nfl-nyg",
            &[("sc-121392", GameResult::Away)],
            true,
            Some(3),
        ),
    ];

    for (yr, wk, team_group, check_team, overrides, must_complete, expected_ways) in five_cases {
        let inp = make_week_slice(yr, wk);

        // 1. Construct the exact refuting week assignment (overrides + rest HomeWin) and confirm `Alive`!
        let mut refuted_inp = inp.clone();
        let mut assign_map: HashMap<String, GameResult> = HashMap::new();
        for g in &mut refuted_inp.games {
            if g.week == Some(wk) {
                let pick = overrides
                    .iter()
                    .find(|&&(id, _)| id == g.id)
                    .map(|&(_, r)| r)
                    .unwrap_or(GameResult::Home);
                assign_map.insert(g.id.clone(), pick);
                g.status = GameStatus::Final;
                match pick {
                    GameResult::Home => {
                        g.home_score = Some(1);
                        g.away_score = Some(0);
                    }
                    GameResult::Away => {
                        g.home_score = Some(0);
                        g.away_score = Some(1);
                    }
                    GameResult::Tie => {
                        g.home_score = Some(0);
                        g.away_score = Some(0);
                    }
                }
            }
        }
        let cl_after = compute_clinch(
            &refuted_inp,
            &ClinchOptions {
                destiny: false,
                workers: 2,
                ..Default::default()
            },
        )
        .unwrap();
        let after_st = cl_after
            .statuses
            .iter()
            .find(|s| s.team == check_team && s.target == ClinchTarget::Playoffs)
            .unwrap();
        assert_eq!(
            after_st.status,
            ClinchState::Alive,
            "{yr}w{wk} {check_team} must be Alive under refuting assignment!"
        );

        // 2. Run `compute_scenarios` in multi-team two-pass mode (with a short 12s cap for 2023w15's 1,028-way lists)
        let cl_base = compute_clinch(
            &inp,
            &ClinchOptions {
                destiny: false,
                workers: 2,
                ..Default::default()
            },
        )
        .unwrap();
        let q_cap = if must_complete {
            Duration::from_secs(90)
        } else {
            Duration::from_secs(10)
        };
        let sc_out = compute_scenarios(
            &inp,
            &ScenarioOptions {
                statuses: Some(cl_base.statuses),
                teams: Some(team_group.iter().map(|s| (*s).to_string()).collect()),
                question_time_limit: Some(q_cap),
                workers: 2,
                ..Default::default()
            },
        )
        .unwrap();
        let sc = sc_out
            .scenarios
            .iter()
            .find(|s| {
                s.team == check_team
                    && s.target == ClinchTarget::Playoffs
                    && s.outcome == ScenarioOutcome::Eliminate
            })
            .unwrap();
        eprintln!(
            "[ROUND2 SOUNDNESS {yr}w{wk} {check_team} Playoffs:Eliminate] complete={} ways={} by_solver={}",
            sc.complete,
            sc.alternatives.len(),
            sc.by_solver
        );
        for (alt_idx, alt) in sc.alternatives.iter().enumerate() {
            assert!(
                !alt_matches_assignment(alt, &assign_map),
                "FALSE WAY in {yr}w{wk} {check_team} Playoffs:Eliminate way #{alt_idx}: {alt:?} matched Alive assignment!"
            );
        }
        if must_complete {
            if !sc.complete {
                eprintln!(
                    "  [INCOMPLETE WAYS {yr}w{wk} {check_team}]: {:?}",
                    sc.alternatives
                );
            }
            assert!(
                sc.complete,
                "{yr}w{wk} {check_team} Playoffs:Eliminate must be complete!"
            );
            assert!(
                !sc.alternatives.is_empty(),
                "{yr}w{wk} {check_team} Playoffs:Eliminate must be non-empty!"
            );
        }
        if yr == 2023 && wk == 17 && check_team == "nfl-lv" {
            assert!(
                (95..=105).contains(&sc.alternatives.len()),
                "2023w17 nfl-lv Playoffs:Eliminate expected 95..=105 ways (105 uncompressed), got {}",
                sc.alternatives.len()
            );
        }
        if let Some(exp_n) = expected_ways {
            assert_eq!(
                sc.alternatives.len(),
                exp_n,
                "{yr}w{wk} {check_team} Playoffs:Eliminate way count mismatch!"
            );
        }
    }

    // 3. Verify 2024w17 (workers=2) and 2025w13 (workers=4) speed regressions are resolved!
    {
        let inp17 = make_week_slice(2024, 17);
        let cl17 = compute_clinch(
            &inp17,
            &ClinchOptions {
                destiny: false,
                workers: 2,
                ..Default::default()
            },
        )
        .unwrap();
        let t17 = Instant::now();
        let out17 = compute_scenarios(
            &inp17,
            &ScenarioOptions {
                statuses: Some(cl17.statuses),
                question_time_limit: Some(Duration::from_secs(180)),
                total_time_limit: Some(Duration::from_secs(240)),
                workers: 2,
                ..Default::default()
            },
        )
        .unwrap();
        let dt17 = t17.elapsed();
        let inc17 = out17.scenarios.iter().filter(|s| !s.complete).count();
        eprintln!(
            "[ROUND2 SPEED 2024w17 (workers=2)] {dt17:?} | lists={} incomplete={inc17}",
            out17.scenarios.len()
        );
        assert_eq!(inc17, 0, "2024w17 must have 0 incomplete lists!");
        assert!(
            dt17 < Duration::from_secs(55),
            "2024w17 regressed in wall time: {dt17:?}"
        );

        let inp25w13 = make_week_slice(2025, 13);
        let cl25w13 = compute_clinch(
            &inp25w13,
            &ClinchOptions {
                destiny: false,
                workers: 4,
                ..Default::default()
            },
        )
        .unwrap();
        let t25w13 = Instant::now();
        let out25w13 = compute_scenarios(
            &inp25w13,
            &ScenarioOptions {
                statuses: Some(cl25w13.statuses),
                question_time_limit: Some(Duration::from_secs(180)),
                total_time_limit: Some(Duration::from_secs(240)),
                workers: 4,
                ..Default::default()
            },
        )
        .unwrap();
        let dt25w13 = t25w13.elapsed();
        let inc25w13 = out25w13.scenarios.iter().filter(|s| !s.complete).count();
        eprintln!(
            "[ROUND2 SPEED 2025w13 (workers=4)] {dt25w13:?} | lists={} incomplete={inc25w13}",
            out25w13.scenarios.len()
        );
        for s in &out25w13.scenarios {
            if !s.complete || s.runtime_ms >= 5_000 {
                eprintln!(
                    "  [2025w13 SLOW/INC] {} {:?} {:?} ms={} complete={} ways={} cubes={} cuts={}",
                    s.team,
                    s.target,
                    s.outcome,
                    s.runtime_ms,
                    s.complete,
                    s.alternatives.len(),
                    s.cubes,
                    s.cegar_cuts
                );
            }
        }
        assert_eq!(inc25w13, 0, "2025w13 must have 0 incomplete lists!");
        let nyj25 = out25w13
            .scenarios
            .iter()
            .find(|s| {
                s.team == "nfl-nyj"
                    && s.target == ClinchTarget::Playoffs
                    && s.outcome == ScenarioOutcome::Eliminate
            })
            .unwrap();
        assert_eq!(
            nyj25.alternatives.len(),
            11,
            "2025w13 nfl-nyj Playoffs:Eliminate must match metered complete 11 ways!"
        );
        assert!(
            dt25w13 < Duration::from_secs(75),
            "2025w13 regressed in wall time: {dt25w13:?}"
        );
    }
}
