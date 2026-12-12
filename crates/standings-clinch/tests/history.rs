//! Real seasons as the oracle.
//!
//! - Six seasons are replayed week by week: with every later game taken back, a status that says clinched or
//!   eliminated has to agree with how the season ended.
//! - The lists of the last week of 2024 are held against the scenarios the league published for that week.
//! - A list in the middle of a week: thirteen of the sixteen games of 2025 week 13 given a result by hand.
//! - The five lists that an earlier engine got wrong: after the results that refuted each of them, the club is
//!   still alive.
//!
//! No test here asserts a run time.

use std::collections::HashSet;
use std::path::PathBuf;

use standings_clinch::standings_core::{ClinchTarget, GameInput, GameStatus, StandingsInput, compute_standings};
use standings_clinch::{
    ClinchOptions, ClinchState, ClinchStatus, GameResult, ScenarioOptions, ScenarioOutcome, ScenariosOutput, TeamResult,
    compute_clinch, compute_scenarios,
};

fn season(year: i32) -> StandingsInput {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../packages/standings/fixtures/nfl/golden/{year}.input.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn start_ms(g: &GameInput) -> i64 {
    parse_iso_ms(g.start.as_deref().expect("a game of a golden season has its start"))
}

/// Takes a played game back. A cancelled game stays cancelled: the season never counted it.
fn take_back(g: &mut GameInput) {
    if g.status == GameStatus::Final {
        g.status = GameStatus::Scheduled;
        g.home_score = None;
        g.away_score = None;
    }
}

/// Gives a game that is still to play a result: `won` points to `lost`, or `level` points each.
fn play(g: &mut GameInput, result: GameResult, (won, lost, level): (i32, i32, i32)) {
    assert_eq!(g.status, GameStatus::Scheduled, "{} is still to play", g.id);
    g.status = GameStatus::Final;
    (g.home_score, g.away_score) = match result {
        GameResult::Home => (Some(won), Some(lost)),
        GameResult::Away => (Some(lost), Some(won)),
        GameResult::Tie => (Some(level), Some(level)),
    };
}

/// The season with its week on every game, and the games of week `from` and later taken back.
fn at_week(year: i32, from: i32) -> StandingsInput {
    let mut input = season(year);
    let opener = input.games.iter().map(start_ms).min().unwrap();
    for g in &mut input.games {
        let week = week_of(opener, start_ms(g));
        g.week = Some(week);
        if week >= from {
            take_back(g);
        }
    }
    input
}

/// Parses `"YYYY-MM-DDTHH:MM:SSZ"` (or `.sssZ`) into epoch milliseconds.
fn parse_iso_ms(s: &str) -> i64 {
    let year: i64 = s[0..4].parse().unwrap();
    let month: i64 = s[5..7].parse().unwrap();
    let day: i64 = s[8..10].parse().unwrap();
    let hour: i64 = s[11..13].parse().unwrap();
    let min: i64 = s[14..16].parse().unwrap();
    let sec: i64 = s[17..19].parse().unwrap();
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

/// A condition as it is compared: the game, the results it allows, the club it is told from and the wording.
fn said(game: &str, results: &[GameResult], team: &str, wording: TeamResult) -> String {
    let mut results: Vec<String> = results.iter().map(|r| format!("{r:?}")).collect();
    results.sort();
    format!("{game} {} as {team} {wording:?}", results.join("/"))
}

/// What "`team` `wording`" has to stand for in week `week`, worked out from the schedule: the club's game of that
/// week and the results of it that the wording names.
fn condition(input: &StandingsInput, week: i32, team: &str, wording: TeamResult) -> String {
    let game = input.games.iter().find(|g| g.week == Some(week) && (g.home == team || g.away == team)).expect("the club's game of the week");
    let (win, loss) = if game.home == team { (GameResult::Home, GameResult::Away) } else { (GameResult::Away, GameResult::Home) };
    let results = match wording {
        TeamResult::Win => vec![win],
        TeamResult::Loss => vec![loss],
        TeamResult::Tie => vec![GameResult::Tie],
        TeamResult::WinOrTie => vec![win, GameResult::Tie],
        TeamResult::LossOrTie => vec![loss, GameResult::Tie],
        TeamResult::WinOrLoss => vec![win, loss],
    };
    said(&game.id, &results, team, wording)
}

/// The ways of one list, which has to be complete: each way as its conditions in order, the ways in order.
fn ways(out: &ScenariosOutput, team: &str, target: ClinchTarget, outcome: ScenarioOutcome) -> Vec<Vec<String>> {
    assert!(out.faults.is_empty(), "{:?}", out.faults);
    let lists: Vec<_> = out.scenarios.iter().filter(|s| s.team == team && s.target == target && s.outcome == outcome).collect();
    assert_eq!(lists.len(), 1, "one list for {team} {target:?} {outcome:?}");
    let list = lists[0];
    assert!(list.complete, "{team} {target:?} {outcome:?} is complete");
    let mut ways: Vec<Vec<String>> = list
        .alternatives
        .iter()
        .map(|way| {
            let mut conditions: Vec<String> = way.iter().map(|c| said(&c.game, &c.results, &c.team, c.result)).collect();
            conditions.sort();
            conditions
        })
        .collect();
    ways.sort();
    ways
}

/// The ways as a list is expected to have them, in the order `ways` gives.
fn expected(mut ways: Vec<Vec<String>>) -> Vec<Vec<String>> {
    for way in &mut ways {
        way.sort();
    }
    ways.sort();
    ways
}

#[test]
fn no_status_of_six_seasons_is_contradicted_by_how_the_season_ended() {
    const DAY: i64 = 86_400_000;
    const TARGETS: [ClinchTarget; 3] = [ClinchTarget::Playoffs, ClinchTarget::Division, ClinchTarget::TopSeed];
    let mut claims = 0usize;
    for year in 2020..=2025 {
        let full = season(year);
        let ended = compute_standings(&full, false).unwrap();
        let reached = |id: &str, target: ClinchTarget| match target {
            ClinchTarget::Playoffs => ended.seeds.values().any(|seeds| seeds.iter().any(|x| x == id)),
            ClinchTarget::Division => ended.teams.iter().find(|t| t.id == id).unwrap().division_winner,
            ClinchTarget::TopSeed => ended.seeds.values().any(|seeds| seeds.first().map(String::as_str) == Some(id)),
        };
        let (first, last) = (full.games.iter().map(start_ms).min().unwrap(), full.games.iter().map(start_ms).max().unwrap());
        let mut from = first + 6 * DAY;
        while from < last {
            let mut cut = full.clone();
            for g in cut.games.iter_mut().filter(|g| start_ms(g) >= from) {
                take_back(g);
            }
            let out = compute_clinch(&cut, &ClinchOptions::default()).unwrap();
            assert!(out.faults.is_empty(), "{year}, games from {from} on taken back: {:?}", out.faults);
            let rows: HashSet<(&str, ClinchTarget)> = out.statuses.iter().map(|s| (s.team.as_str(), s.target)).collect();
            let wanted: HashSet<(&str, ClinchTarget)> =
                full.teams.iter().flat_map(|t| TARGETS.map(|target| (t.id.as_str(), target))).collect();
            assert_eq!(rows, wanted, "{year}, games from {from} on taken back: a status for every club and target");
            assert_eq!(out.statuses.len(), wanted.len(), "{year}, games from {from} on taken back: one status each");
            for status in out.statuses.iter().filter(|s| s.status != ClinchState::Alive) {
                claims += 1;
                assert_eq!(
                    reached(&status.team, status.target),
                    status.status == ClinchState::Clinched,
                    "{year}, games from {from} on taken back: {} {:?} {:?}",
                    status.team,
                    status.target,
                    status.status
                );
            }
            from += 7 * DAY;
        }
    }
    assert!(claims > 900, "{claims} statuses were held against the end of their season");
}

#[test]
fn the_lists_of_the_last_week_of_2024_are_the_scenarios_the_league_published() {
    let input = at_week(2024, 18);
    let out = compute_scenarios(&input, &ScenarioOptions::default()).unwrap();
    assert!(out.scenarios.iter().all(|s| s.complete));
    let on = |team: &str, wording: TeamResult| condition(&input, 18, team, wording);
    // Denver: a win or a tie, or Cincinnati and Miami both fail to win.
    assert_eq!(
        ways(&out, "nfl-den", ClinchTarget::Playoffs, ScenarioOutcome::Clinch),
        expected(vec![
            vec![on("nfl-den", TeamResult::WinOrTie)],
            vec![on("nfl-cin", TeamResult::LossOrTie), on("nfl-mia", TeamResult::LossOrTie)],
        ])
    );
    // Baltimore: a win or a tie, or Pittsburgh fails to win.
    assert_eq!(
        ways(&out, "nfl-bal", ClinchTarget::Division, ScenarioOutcome::Clinch),
        expected(vec![vec![on("nfl-bal", TeamResult::WinOrTie)], vec![on("nfl-pit", TeamResult::LossOrTie)]])
    );
}

/// 2025 week 13 with thirteen of its sixteen games given a result by hand, as the TypeScript engine's test of the
/// same name has them (`packages/standings/test/clinch-scenarios.test.ts`). Of the 27 combinations of the three
/// games left, the nine with a Kansas City win put the Jets out, and no other does.
#[test]
fn a_list_in_the_middle_of_a_week_is_the_one_way_that_is_left() {
    const PLAYED: [(&str, &str, GameResult); 13] = [
        ("cin", "bal", GameResult::Away),
        ("chi", "phi", GameResult::Home),
        ("sf", "cle", GameResult::Tie),
        ("jax", "ten", GameResult::Home),
        ("hou", "ind", GameResult::Home),
        ("no", "mia", GameResult::Home),
        ("atl", "nyj", GameResult::Away),
        ("lar", "car", GameResult::Home),
        ("min", "sea", GameResult::Away),
        ("buf", "pit", GameResult::Tie),
        ("lv", "lac", GameResult::Home),
        ("den", "wsh", GameResult::Away),
        ("nyg", "ne", GameResult::Tie),
    ];
    let mut input = at_week(2025, 13);
    let mut played = 0;
    for g in input.games.iter_mut().filter(|g| g.week == Some(13)) {
        if let Some(&(_, _, result)) = PLAYED.iter().find(|&&(away, home, _)| g.away == format!("nfl-{away}") && g.home == format!("nfl-{home}")) {
            play(g, result, (20, 10, 17));
            played += 1;
        }
    }
    assert_eq!(played, PLAYED.len());
    let mut left: Vec<&str> =
        input.games.iter().filter(|g| g.week == Some(13) && g.status == GameStatus::Scheduled).map(|g| g.id.as_str()).collect();
    left.sort_unstable();
    assert_eq!(left.len(), 3);
    let out_of = |target| ClinchStatus {
        team: "nfl-nyj".to_string(),
        target,
        status: ClinchState::Eliminated,
        controls_destiny: None,
        timed_out: false,
        by_solver: false,
        destiny_by_solver: false,
    };
    let out = compute_scenarios(
        &input,
        &ScenarioOptions {
            statuses: Some(vec![out_of(ClinchTarget::TopSeed), out_of(ClinchTarget::Division)]),
            teams: Some(vec!["nfl-nyj".to_string()]),
            ..Default::default()
        },
    )
    .unwrap();
    let mut games: Vec<&str> = out.games.iter().map(String::as_str).collect();
    games.sort_unstable();
    assert_eq!((out.week, games), (Some(13), left), "the list is about the three games that are left of the week");
    assert_eq!(
        ways(&out, "nfl-nyj", ClinchTarget::Playoffs, ScenarioOutcome::Eliminate),
        vec![vec![condition(&input, 13, "nfl-kc", TeamResult::Win)]]
    );
}

/// The five lists an earlier engine got wrong each held a way that these results of the week lie inside (the games
/// named, and a home win in every other game). After them the club is still alive, so no list may hold them. These
/// are the results the lists were first refuted with. The gate holds each of those lists against a completion of
/// its own (`data/false-lists`), with other results of the week.
#[test]
fn a_club_is_still_alive_after_the_results_that_refuted_each_of_five_false_ways() {
    const REFUTED: [(i32, i32, &str, &[(&str, GameResult)]); 5] = [
        (2023, 15, "nfl-lac", &[("sc-484", GameResult::Away), ("sc-495", GameResult::Away)]),
        (2023, 15, "nfl-lv", &[("sc-481", GameResult::Away), ("sc-484", GameResult::Away), ("sc-495", GameResult::Away)]),
        (2023, 16, "nfl-lv", &[("sc-510", GameResult::Tie)]),
        (2023, 17, "nfl-lv", &[("sc-517", GameResult::Away)]),
        (2025, 12, "nfl-nyg", &[("sc-121392", GameResult::Away)]),
    ];
    for (year, week, team, results) in REFUTED {
        let mut input = at_week(year, week);
        let mut named = 0;
        for g in input.games.iter_mut().filter(|g| g.week == Some(week) && g.status == GameStatus::Scheduled) {
            let result = results.iter().find(|&&(id, _)| id == g.id).map(|&(_, result)| result);
            named += usize::from(result.is_some());
            play(g, result.unwrap_or(GameResult::Home), (1, 0, 0));
        }
        assert_eq!(named, results.len(), "{year} week {week}: every game named is a game of the week");
        let out = compute_clinch(&input, &ClinchOptions::default()).unwrap();
        assert!(out.faults.is_empty(), "{year} week {week}: {:?}", out.faults);
        let status = out.statuses.iter().find(|s| s.team == team && s.target == ClinchTarget::Playoffs).expect("the club's status");
        assert!(!status.timed_out, "{year} week {week}: {team} has an answer");
        assert_eq!(status.status, ClinchState::Alive, "{year} week {week}: {team}");
    }
}
