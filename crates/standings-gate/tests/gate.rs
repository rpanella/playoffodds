//! The gate's own negative tests: each check must find the faults it is there for.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use standings_clinch::ask::{Answer, AskOptions, Asker, Balance, Mode};
use standings_clinch::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};
use standings_clinch::{ClinchOptions, ScenarioOptions, compute_clinch, compute_scenarios};
use standings_gate::asks::{AskCheckOptions, ask_check};
use standings_core::{ClinchTarget, Outcome, verify_completion};
use standings_gate::check::{CheckOptions, check_output};
use standings_gate::lists::{ListReport, compare_lists, compare_statuses, load_expected};
use standings_gate::rows::{RowOptions, replay, row_test};
use standings_gate::{data_dir, data_names, input_path, load_season, mask_of, parse_results, read_input, read_text};

fn false_lists() -> Vec<Value> {
    let names = data_names("false-lists", ".json");
    assert_eq!(names.len(), 5, "the five false lists of gate round 2");
    names
        .iter()
        .map(|n| serde_json::from_str(&read_text(&data_dir().join("false-lists").join(format!("{n}.json"))).unwrap()).unwrap())
        .collect()
}

fn mask(results: &Value) -> u8 {
    results.as_array().unwrap().iter().fold(0, |m, r| {
        m | match r.as_str().unwrap() {
            "home" => 1,
            "away" => 2,
            "tie" => 4,
            other => panic!("result {other}"),
        }
    })
}

#[test]
fn each_stored_completion_refutes_its_false_way() {
    for doc in false_lists() {
        let season = load_season(doc["week"].as_str().unwrap()).unwrap();
        let idx = &season.idx;
        let list = &doc["list"];
        let team = idx.team_index[list["team"].as_str().unwrap()];
        for refuted in doc["refuted"].as_array().unwrap() {
            let results = parse_results(idx, refuted["completion"].as_str().unwrap()).unwrap();
            let way = &list["alternatives"][refuted["way"].as_u64().unwrap() as usize];
            for c in way.as_array().unwrap() {
                let g = idx.game_index[c["game"].as_str().unwrap()];
                assert_ne!(mask_of(results[g]) & mask(&c["results"]), 0, "the completion lies inside the way");
            }
            let mut state = season.baseline.clone();
            for g in 0..idx.game_ids.len() {
                if state.result[g] == Outcome::Unplayed {
                    assert_ne!(results[g], Outcome::Unplayed, "the completion settles every open game");
                    state.apply(idx, g, results[g], None);
                }
            }
            // The list says "eliminated"; the seeding code puts the team in the playoffs.
            assert!(verify_completion(idx, &state, season.rules, team, ClinchTarget::Playoffs, true, false, None));
        }
    }
}

#[test]
fn the_checker_flags_each_false_list() {
    for doc in false_lists() {
        let season = load_season(doc["week"].as_str().unwrap()).unwrap();
        let output = json!({ "games": doc["games"], "scenarios": [doc["list"]] });
        let opts = CheckOptions { max_ways: 0, max_probes: 0, seed: 1, team: None };
        let report = check_output(&season, &output, &opts).unwrap();
        assert_eq!(report.false_lists, 1, "{} {}", doc["week"], doc["list"]["team"]);
        assert!(report.failed());
    }
}

#[test]
fn the_checker_passes_a_true_way() {
    // The Raiders lose in week 16 of 2023: eliminated whatever else happens (one of the nine ways both engines list).
    let season = load_season("2023w16").unwrap();
    let games: Vec<&str> = season.week.iter().map(|&g| season.idx.game_ids[g].as_str()).collect();
    let own = *season.week.iter().find(|&&g| season.idx.team_ids[season.idx.home[g]] == "nfl-lv" || season.idx.team_ids[season.idx.away[g]] == "nfl-lv").unwrap();
    let loss = if season.idx.team_ids[season.idx.home[own]] == "nfl-lv" { "away" } else { "home" };
    let output = json!({ "games": games, "scenarios": [{
        "team": "nfl-lv", "target": "playoffs", "outcome": "eliminate", "complete": false,
        "alternatives": [[{ "game": season.idx.game_ids[own], "results": [loss] }]],
    }] });
    let opts = CheckOptions { max_ways: 0, max_probes: 0, seed: 1, team: None };
    let report = check_output(&season, &output, &opts).unwrap();
    assert_eq!((report.ways_checked, report.false_ways), (1, 0));
}

/// Each small season is a tie in which the model once went wrong, with the team it went wrong for. They stay so that
/// a fault like it is caught if one comes back.
///
/// - The first four: three clause families of the model excluded real counterexamples (the sweep clauses, `swp3c`
///   and `pwccom3`; plan sections 16.2 and 17.2). The families are deleted.
/// - `division-title-on-a-coin-toss` (the random season 9): a correction row took "wins its division under some
///   resolution of a tie the rules cannot break" for "wins it", and left the wild-card race out of its premises.
/// - `club-without-a-game` (the random season 51): the correction code stopped the run for a team without a game.
/// - `top-seed-division-winner-misjudged` and `winless-club-at-strength-of-victory` (Codex's seasons): a correction row
///   looked only at the clubs left at the conference-record step; and one left out a strength-of-victory comparison
///   with a club that has beaten nobody.
/// - `division-tie-with-a-club-outside-the-head-to-head` (the random season 103): rows for a division tie of three or
///   more clubs applied the head-to-head step although one of the clubs had no game against the others, which makes
///   the rules skip that step.
/// - The two ties `with-a-club-without-a-conference-game` (Codex's seasons): the same for the conference-record step.
///   Since then a season whose schedule lacks what every NFL schedule has gets the lean model.
#[test]
fn the_row_test_is_clean_on_the_small_seasons() {
    let seasons = [
        ("division-unbreakable-three-clubs", "T"),
        ("wildcard-four-clubs-two-places", "T"),
        ("wildcard-three-clubs-sweep", "T"),
        ("wildcard-three-clubs-sweep-open-decider", "T"),
        ("division-title-on-a-coin-toss", "S0"),
        ("club-without-a-game", "x2"),
        ("top-seed-division-winner-misjudged", "T"),
        ("winless-club-at-strength-of-victory", "T"),
        ("division-tie-with-a-club-outside-the-head-to-head", "W3"),
        ("top-seed-tie-with-a-club-without-a-conference-game", "T"),
        ("wildcard-tie-with-a-club-without-a-conference-game", "T"),
    ];
    assert_eq!(seasons.map(|(name, _)| name.to_string()).to_vec(), {
        let mut stored = data_names("seasons", ".input.json");
        stored.sort_by_key(|name| seasons.iter().position(|(n, _)| n == name));
        stored
    });
    for (name, team) in seasons {
        let opts = RowOptions { samples: 60, seed: 1, learned: true, team: Some(team.to_string()), keep_per_list: 0, wrong_row: false };
        let report = row_test(&load_season(name).unwrap(), &opts);
        assert!(report.counterexamples > 0 && !report.failed(), "{name}: {:?}", report.fails);
    }

    // Sixteen completions of real weeks that the `swp3c` clause excluded with every game open (16.2).
    let mut counterexamples = 0;
    for week in data_names("known-excluded", ".txt") {
        let lines = read_text(&data_dir().join("known-excluded").join(format!("{week}.txt"))).unwrap();
        let report = replay(&load_season(&week).unwrap(), &lines).unwrap();
        counterexamples += report.counterexamples;
        assert!(!report.failed(), "{week}: {:?}", report.fails);
    }
    assert_eq!(counterexamples, 16);
}

/// A random season is made from its seed alone: the same seed gives the same season, and its name is enough to find it.
#[test]
fn a_random_season_is_the_same_every_time() {
    let text = |seed| serde_json::to_string(&standings_gate::random::random_input(seed)).unwrap();
    assert_eq!(text(9), text(9));
    assert_ne!(text(9), text(10));
    assert_eq!(text(9), read_text(&data_dir().join("seasons").join("division-title-on-a-coin-toss.input.json")).unwrap().trim());
    let season = load_season("random-9").unwrap();
    assert!(!season.week.is_empty() && season.week.len() <= season.open_games().len());
}

/// The question path against every completion of small seasons: the two methods together, each alone, both modes.
#[test]
fn the_question_path_answers_as_every_completion_says() {
    let opts = AskCheckOptions { samples: 12, seed: 1, team: None, rounds: 2, balance: Balance::SolverFirst, wrong_row: false };
    for name in [
        "division-title-on-a-coin-toss",
        "winless-club-at-strength-of-victory",
        "top-seed-tie-with-a-club-without-a-conference-game",
        "wildcard-tie-with-a-club-without-a-conference-game",
        "random-3",
        "random-1000002",
    ] {
        let report = ask_check(&load_season(name).unwrap(), &opts);
        assert!(report.compared > 500 && report.possible > 0 && report.impossible > 0, "{name}");
        assert!(!report.failed(), "{name}: {:?}", report.fails);
    }
    // A wrong row in the solver's model is reported, by the answers of the solver alone at least.
    let wrong = AskCheckOptions { wrong_row: true, ..opts };
    let report = ask_check(&load_season("random-3").unwrap(), &wrong);
    assert!(report.wrong > 0 && report.fails.iter().any(|f| f.contains(" solver ")), "{:?}", report.fails.first());
}

/// A team does not win out when it loses or ties a game of this week: such a way is answered at once, whatever the
/// rest of it says (plan 6.2; the old path answered with a completion in which the team loses that game).
#[test]
fn a_way_against_winning_out_is_impossible() {
    let season = load_season("2023w15").unwrap();
    let idx = &season.idx;
    let team = idx.team_index["nfl-car"];
    let own = season.week.iter().position(|&g| idx.home[g] == team || idx.away[g] == team).unwrap();
    let loss = if idx.home[season.week[own]] == team { MASK_AWAY } else { MASK_HOME };
    let mut asker =
        Asker::new(idx, &season.baseline, season.rules, team, ClinchTarget::Division, false, Mode::WinsOut, &season.week, AskOptions::default());
    for results in [loss, MASK_TIE, loss | MASK_TIE] {
        let mut way = vec![MASK_ANY; season.week.len()];
        way[own] = results;
        match asker.ask(&way).unwrap() {
            Answer::Impossible { way: proven, .. } => assert_eq!(proven, way),
            Answer::Possible { .. } => panic!("the team does not win out inside this way"),
        }
    }
    assert_eq!(asker.stats.came_to_turns, 0);
}

#[test]
fn the_row_test_flags_a_wrong_row() {
    let opts = RowOptions { samples: 40, seed: 1, learned: false, team: Some("T".to_string()), keep_per_list: 0, wrong_row: true };
    let report = row_test(&load_season("division-unbreakable-three-clubs").unwrap(), &opts);
    assert!(report.excluded > 0 && report.failed(), "a row that excludes real counterexamples is reported");
}

/// A way is carried from an earlier run only if this engine's method proved it. The stored false list of 2023 week
/// 15 comes back as the output of an earlier run, once under the method of the engine that made it and once under
/// today's: the first is refused, and its way, which has a counterexample, is in no list.
#[test]
fn an_earlier_output_of_another_method_is_not_carried() {
    let input = read_input(&input_path("2023w15").unwrap()).unwrap();
    let stored = false_lists().into_iter().find(|f| f["week"] == "2023w15" && f["list"]["team"] == "nfl-lac").unwrap();
    // The stored conditions name a game and its results; an output also says them from a club's side.
    let mut list = stored["list"].clone();
    for way in list["alternatives"].as_array_mut().unwrap() {
        for condition in way.as_array_mut().unwrap() {
            let game = input.games.iter().find(|g| g.id == condition["game"].as_str().unwrap()).unwrap();
            condition["team"] = json!(game.home);
            condition["result"] = json!(match mask(&condition["results"]) {
                1 => "win",
                2 => "loss",
                4 => "tie",
                5 => "win_or_tie",
                6 => "loss_or_tie",
                _ => "win_or_loss",
            });
        }
    }
    let run = |method: &str| {
        let earlier = json!({
            "id": "earlier",
            "input": serde_json::to_value(&input).unwrap(),
            "output": {
                "schema": "scenarios-output/1",
                "engine_version": standings_core::STANDINGS_VERSION,
                "rules_id": "nfl@2020",
                "method": method,
                "league": input.league,
                "season": input.season,
                "as_of": input.as_of,
                "week": 15,
                "games": stored["games"],
                "scenarios": [list],
            },
        });
        // No time for a question: a list is written with what it was given.
        let out = compute_scenarios(
            &input,
            &ScenarioOptions {
                statuses: Some(Vec::new()),
                teams: Some(vec!["nfl-lac".to_string()]),
                earlier: Some(vec![serde_json::from_value(earlier).unwrap()]),
                question_time_limit: Some(Duration::ZERO),
                total_time_limit: Some(Duration::from_secs(30)),
                started_at: Some(Instant::now()),
                workers: 1,
                ..ScenarioOptions::default()
            },
        )
        .unwrap();
        let report = out.earlier.clone().unwrap().remove(0);
        let ways = out
            .scenarios
            .iter()
            .find(|l| l.target == ClinchTarget::Playoffs && l.outcome == standings_clinch::ScenarioOutcome::Eliminate)
            .map_or(0, |l| l.alternatives.len());
        (report, ways)
    };
    let (report, ways) = run("exact-scenarios@2");
    assert!(!report.used && report.reason.as_deref().is_some_and(|r| r.contains("another engine")), "{report:?}");
    assert_eq!(ways, 0, "a way of the earlier engine is in the list");
    // The same output under today's method is taken, which is what the refusal above rests on.
    let (report, ways) = run(standings_clinch::SCENARIO_METHOD);
    assert!(report.used && ways > 0, "{report:?}, {ways} ways");
}

/// The quick end of the gate's `weeks` command: two late weeks whose lists the engine finishes in a second.
#[test]
fn the_engine_matches_the_reference_on_two_late_weeks() {
    for name in ["2021w18", "2022w17"] {
        let season = load_season(name).unwrap();
        let expected = load_expected(&season).unwrap();
        let input = read_input(&input_path(name).unwrap()).unwrap();
        let clinch = compute_clinch(&input, &ClinchOptions { destiny: true, workers: 2, ..ClinchOptions::default() }).unwrap();
        let scenarios = compute_scenarios(
            &input,
            &ScenarioOptions {
                question_time_limit: Some(Duration::from_secs(120)),
                total_time_limit: Some(Duration::from_secs(120)),
                started_at: Some(Instant::now()),
                workers: 2,
                ..ScenarioOptions::default()
            },
        )
        .unwrap();
        let mut report = ListReport::default();
        compare_statuses(&season, &expected, &serde_json::to_value(&clinch).unwrap(), &mut report).unwrap();
        compare_lists(&season, &expected, &serde_json::to_value(&scenarios).unwrap(), &mut report).unwrap();
        assert!(report.mismatches.is_empty(), "{name}: {:?}", report.mismatches);
        assert!(report.lists > 0 && report.equal == report.lists, "{name}: every list complete and equal");
        assert_eq!(report.statuses, 96);
    }
}
