//! The gate's own negative tests: each check must find the faults it is there for.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use standings_clinch::{ClinchOptions, ScenarioOptions, compute_clinch, compute_scenarios};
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

/// The small seasons are the ties in which three clause families of the model excluded real counterexamples (the sweep
/// clauses, `swp3c` and `pwccom3`; plan sections 16.2 and 17.2). The families are deleted, and the seasons stay so
/// that a clause like them is caught if one comes back.
#[test]
fn the_row_test_is_clean_on_the_small_seasons() {
    let opts = RowOptions { samples: 40, seed: 1, learned: false, team: Some("T".to_string()), keep_per_list: 0, wrong_row: false };
    for name in data_names("seasons", ".input.json") {
        let report = row_test(&load_season(&name).unwrap(), &opts);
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

#[test]
fn the_row_test_flags_a_wrong_row() {
    let opts = RowOptions { samples: 40, seed: 1, learned: false, team: Some("T".to_string()), keep_per_list: 0, wrong_row: true };
    let report = row_test(&load_season("division-unbreakable-three-clubs").unwrap(), &opts);
    assert!(report.excluded > 0 && report.failed(), "a row that excludes real counterexamples is reported");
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
