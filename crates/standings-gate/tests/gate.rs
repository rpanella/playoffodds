//! The gate's own negative tests: each check must find the faults it is there for.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use standings_clinch::ask::{Answer, AskOptions, Asker, Balance, Methods, Mode, Proof, SecondProof, Stop};
use standings_clinch::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};
use standings_clinch::{
    ClinchOptions, ClinchQuestion, EarlierScenarios, GameCondition, GameResult, ReproveAnswer, ReproveClaim, ReproveGameCondition,
    ReproveOptions, Scenario, ScenarioOptions, ScenariosOutput, TeamResult, compute_clinch, compute_scenarios, reprove_claims,
};
use standings_gate::asks::{AskCheckOptions, ask_check};
use standings_core::{ClinchTarget, GameStatus, MAX_TEAMS, Outcome, StandingsInput, verify_completion};
use standings_gate::check::{CheckOptions, check_output};
use standings_gate::lists::{
    ListReport, RepeatReport, ResumeReport, all_inside, compare_lists, compare_resumed, compare_runs, compare_statuses, load_expected, strict_output,
};
use standings_gate::regions::{RegionOptions, check_regions};
use standings_clinch::question_model::{ModelOptions, QuestionModel};
use standings_gate::rows::{RowOptions, replay, row_test};
use standings_gate::{Season, data_dir, data_names, input_path, load_season, mask_of, parse_results, read_input, read_text};

/// The options of a run that is stopped before any of its lists starts: every list is written with what it was
/// given. The statuses are worked out first, as a run with time has them; a run without time would leave every
/// status open.
fn stopped_at_once(input: &StandingsInput, options: ScenarioOptions) -> ScenarioOptions {
    let statuses = compute_clinch(input, &ClinchOptions::default()).unwrap().statuses;
    ScenarioOptions { statuses: Some(statuses), total_time_limit: Some(Duration::ZERO), started_at: Some(Instant::now()), ..options }
}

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
        let opts = CheckOptions { max_ways: 0, max_probes: 0, seed: 1, team: None, every_pair: true };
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
    let opts = CheckOptions { max_ways: 0, max_probes: 0, seed: 1, team: None, every_pair: true };
    let report = check_output(&season, &output, &opts).unwrap();
    assert_eq!((report.ways_checked, report.false_ways), (1, 0));
}

/// Each small season is a tie in which the model once went wrong, with the team it went wrong for, but for the last,
/// which is there for code that came back. They stay so that a fault like it is caught if one comes back.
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
/// - `wildcard-tie-of-a-winless-club-after-a-loss`: a club that has beaten nobody, with one game left, ends level
///   with a club of another division only if it loses, and then takes the last wild card on its conference record.
///   The rows of the wild-card race are written for every rival the team can end level with; before the
///   strength-of-victory rows went, a winless team's rivals were looked at for its win only.
/// - `top-seed-tie-ahead-at-the-conference-record`: three division winners end level and nobody has swept the two
///   others. Where one of them drops out at the conference record and the team loses the seed to the other on a
///   later step, the correction row left out that the two were level at the conference record, and so excluded the
///   season in which the team is ahead there and has the seed. The rows after the conference record had kept such
///   candidates out of the model until phase 4 removed them; the full tier of the gate found it on real weeks.
/// - `wildcard-swept-before-the-last-place` (Codex's season): three clubs tie for the last wild card but one and
///   nobody is swept. The correction row left out that the team itself is not swept there. Swept out of that tie,
///   the team is still in the race for the last place, against another field, and takes it.
/// - `wildcard-after-another-club-takes-the-division` (Codex's season, one open game): the team has lost a tied
///   division title, and a club of its division is below it. The correction row only said that club is not level
///   with the team. Above the team it takes the title, the club that had it joins the wild-card race, and in that
///   field the team gets the last place.
/// - `division-tie-level-at-strength-of-victory` (the random season 2000022, on a schedule with the rows written to
///   make the solver faster): a guard, no fault was found here. The team's division tie goes to the strength of
///   victory, and the correction row is written from the exact comparison that phase 5 brought back. A club that
///   went out at that step can end level with the club that went on as well as ahead of it; a row that says
///   "ahead" alone excludes nine counterexamples of this season.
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
        ("wildcard-tie-of-a-winless-club-after-a-loss", "T"),
        ("top-seed-tie-ahead-at-the-conference-record", "T"),
        ("wildcard-swept-before-the-last-place", "T"),
        ("wildcard-after-another-club-takes-the-division", "T"),
        ("division-tie-level-at-strength-of-victory", "N0"),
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

/// The models of a list are held against the counterexamples the list has on record: a model with a wrong row has no
/// solution for a counterexample that a search found, and the list is told. The row here says that the list's first
/// open game is a home win, so it is caught where a counterexample on record has that game end otherwise, and only
/// there.
#[test]
fn a_wrong_row_is_caught_on_a_counterexample_on_record() {
    let season = load_season("random-3").unwrap();
    let idx = &season.idx;
    let week = season.week.len();
    let mut ways = vec![vec![MASK_ANY; week]];
    for v in 0..week {
        for result in [MASK_HOME, MASK_AWAY, MASK_TIE] {
            let mut way = vec![MASK_ANY; week];
            way[v] = result;
            ways.push(way);
        }
    }
    let (mut caught, mut held) = (0, 0);
    for team in 0..idx.n {
        for target in [ClinchTarget::Playoffs, ClinchTarget::Division, ClinchTarget::TopSeed] {
            for want_make in [false, true] {
                // The games of this list that are open: the team's own games after this week are settled for it.
                let Some(first_open) = (0..idx.game_ids.len()).find(|&g| {
                    season.baseline.result[g] == Outcome::Unplayed && (season.week.contains(&g) || (idx.home[g] != team && idx.away[g] != team))
                }) else {
                    continue;
                };
                let options = AskOptions { methods: Methods::SearchOnly, ..AskOptions::default() };
                let mut asker = Asker::new(idx, &season.baseline, season.rules, team, target, want_make, Mode::Plain, &season.week, options);
                let mut otherwise = false;
                for way in &ways {
                    if let Answer::Possible { results, .. } = asker.ask(way).unwrap() {
                        otherwise |= results[first_open] != Outcome::HomeWin;
                    }
                }
                assert!(asker.models_hold().is_ok(), "a list that has no model yet has none to hold");
                asker.add_wrong_row_for_test();
                // Past the cut of a run the solver is not asked, and a check that is left undone says nothing.
                asker.set_cut_for_test(Some(Instant::now()));
                assert!(asker.models_hold().is_ok());
                asker.set_cut_for_test(None);
                match asker.models_hold() {
                    Err(Stop::Fault(why)) => {
                        assert!(otherwise && why.starts_with("the list's model has no solution for a completion"), "{why}");
                        // The fault names the completion, and it is one the wrong row excludes.
                        let games = why.split("the games in order ").nth(1).and_then(|rest| rest.split(' ').next()).expect("the completion");
                        assert!(games.len() == idx.game_ids.len() && games.as_bytes()[first_open] != b'h', "{why}");
                        caught += 1;
                    }
                    Ok(()) => {
                        assert!(!otherwise, "{} {target:?} {want_make}: the wrong row was not caught", idx.team_ids[team]);
                        held += 1;
                    }
                    Err(Stop::Stopped) => panic!("nothing stops this run"),
                }
            }
        }
    }
    assert!(caught > 0 && held > 0, "caught on {caught} lists, held on {held}");
}

/// A completion that the list hands in itself goes on record like one that answered a question, and a model is held
/// against the record when it calls a way impossible, whatever that way is: the wrong row is caught on the completion
/// before the model's word on another way counts. Without the completion on record the same model's word stands (the
/// way is impossible in truth).
#[test]
fn a_wrong_row_is_caught_before_the_models_word_on_another_way_counts() {
    let season = load_season("random-3").unwrap();
    let idx = &season.idx;
    let week = season.week.len();
    let every = vec![MASK_ANY; week];
    let mut ways = vec![every.clone()];
    for v in 0..week {
        for result in [MASK_HOME, MASK_AWAY, MASK_TIE] {
            let mut way = every.clone();
            way[v] = result;
            ways.push(way);
        }
    }
    let mut lists = 0;
    for team in 0..idx.n {
        for target in [ClinchTarget::Playoffs, ClinchTarget::Division, ClinchTarget::TopSeed] {
            for want_make in [false, true] {
                let Some(first_open) = (0..idx.game_ids.len()).find(|&g| {
                    season.baseline.result[g] == Outcome::Unplayed && (season.week.contains(&g) || (idx.home[g] != team && idx.away[g] != team))
                }) else {
                    continue;
                };
                let asker = |methods| {
                    let options = AskOptions { methods, ..AskOptions::default() };
                    Asker::new(idx, &season.baseline, season.rules, team, target, want_make, Mode::Plain, &season.week, options)
                };
                // By the search: a counterexample the wrong row excludes, and a way without any that it lies outside.
                let mut search = asker(Methods::SearchOnly);
                let (mut excluded, mut impossible) = (None, Vec::new());
                for way in &ways {
                    match search.ask(way).unwrap() {
                        Answer::Possible { results, .. } if results[first_open] != Outcome::HomeWin => excluded = Some(results),
                        Answer::Possible { .. } => {}
                        Answer::Impossible { .. } => impossible.push(way),
                    }
                }
                let Some(completion) = excluded else {
                    continue;
                };
                let outside = |way: &&&Vec<u8>| season.week.iter().zip(way.iter()).any(|(&g, &allowed)| (mask_of(completion[g]) & allowed) == 0);
                let Some(&way) = impossible.iter().find(outside) else {
                    continue;
                };
                lists += 1;

                let mut alone = asker(Methods::SolverOnly);
                alone.add_wrong_row_for_test();
                assert!(matches!(alone.ask(way), Ok(Answer::Impossible { .. })));

                let mut told = asker(Methods::SolverOnly);
                assert!(told.holds(&every, &completion));
                told.add_wrong_row_for_test();
                match told.ask(way) {
                    Err(Stop::Fault(why)) => assert!(why.starts_with("the list's model has no solution for a completion"), "{why}"),
                    other => panic!("{} {target:?} {want_make}: the wrong row was not caught: {other:?}", idx.team_ids[team]),
                }
            }
        }
    }
    assert!(lists > 0);
}

/// The copy of the list's model is kept for the list's second proofs, so a wrong row it has from one way is there
/// when it proves the next. The row here says that the list's first open game is a home win, and the next way has
/// that game end otherwise and has a counterexample: the copy calls it impossible by the wrong row alone. With that
/// counterexample on record the proof does not count and the list is told, and a counterexample that comes on record
/// after the copy's last proof is put to it at the end of the list. Without one on record the copy's word stands,
/// although the way has a counterexample: the check finds a wrong row on the counterexamples a list has, and on no
/// others.
#[test]
fn a_wrong_row_of_the_kept_copy_is_caught_on_a_counterexample_on_record() {
    let season = load_season("random-3").unwrap();
    let idx = &season.idx;
    let week = season.week.len();
    let every = vec![MASK_ANY; week];
    let mut ways = vec![every.clone()];
    for v in 0..week {
        for result in [MASK_HOME, MASK_AWAY, MASK_TIE] {
            let mut way = every.clone();
            way[v] = result;
            ways.push(way);
        }
    }
    let mut lists = 0;
    for team in 0..idx.n {
        for target in [ClinchTarget::Playoffs, ClinchTarget::Division, ClinchTarget::TopSeed] {
            for want_make in [false, true] {
                let Some(first_open) = (0..idx.game_ids.len()).find(|&g| {
                    season.baseline.result[g] == Outcome::Unplayed && (season.week.contains(&g) || (idx.home[g] != team && idx.away[g] != team))
                }) else {
                    continue;
                };
                let Some(first_in_week) = season.week.iter().position(|&g| g == first_open) else {
                    continue;
                };
                let asker = |methods, second_proof| {
                    let options = AskOptions { methods, second_proof, ..AskOptions::default() };
                    Asker::new(idx, &season.baseline, season.rules, team, target, want_make, Mode::Plain, &season.week, options)
                };
                // By the search: a way without a counterexample, for the copy's first proof, and a way in which the
                // first open game is no home win and that has one.
                let mut search = asker(Methods::SearchOnly, SecondProof::Tiered);
                let (mut impossible, mut excluded) = (None, None);
                for way in &ways {
                    match search.ask(way).unwrap() {
                        Answer::Impossible { .. } => impossible = impossible.or(Some(way)),
                        Answer::Possible { results, .. } if (way[first_in_week] & MASK_HOME) == 0 => excluded = Some((way, results)),
                        Answer::Possible { .. } => {}
                    }
                }
                let (Some(first), Some((next, completion))) = (impossible, excluded) else {
                    continue;
                };
                lists += 1;
                let label = format!("{} {target:?} {want_make}", idx.team_ids[team]);
                let copy_alone = || asker(Methods::Both, SecondProof::Only(Proof::Solver));

                // Nothing on record: the wrong row proves the next way.
                let mut alone = copy_alone();
                assert!(matches!(alone.second_proof_or_counterexample(first), Ok(Ok(Proof::Solver))), "{label}");
                alone.add_wrong_row_to_kept_models_for_test();
                assert!(matches!(alone.second_proof_or_counterexample(next), Ok(Ok(Proof::Solver))), "{label}");
                assert!(alone.models_hold().is_ok(), "{label}");
                // The counterexample comes on record after that proof: the end of the list finds the row.
                assert!(alone.holds(&every, &completion), "{label}");
                match alone.models_hold() {
                    Err(Stop::Fault(why)) => assert!(why.starts_with("a model kept for second proofs has no solution for a completion"), "{why}"),
                    other => panic!("{label}: the wrong row was not caught at the end of the list: {other:?}"),
                }

                // The counterexample on record first: the copy's proof of the next way does not count.
                let mut told = copy_alone();
                assert!(told.holds(&every, &completion), "{label}");
                assert!(matches!(told.second_proof_or_counterexample(first), Ok(Ok(Proof::Solver))), "{label}");
                told.add_wrong_row_to_kept_models_for_test();
                match told.second_proof_or_counterexample(next) {
                    Err(Stop::Fault(why)) => {
                        assert!(why.starts_with("a model of the second proof (Solver) has no solution for a completion"), "{why}");
                    }
                    other => panic!("{label}: the wrong row was not caught: {other:?}"),
                }
            }
        }
    }
    assert!(lists > 0);
}

/// The exact comparison of two clubs at the strength-of-victory step has the sign the seeding code's own sum has,
/// in every completion of small seasons: stored ones and random ones of the three kinds, with clubs that meet twice,
/// schedules of unequal length, wins at home and away, and ties. A club without a win among its settled games has
/// no exact form, and no other club lacks one. The comparison is read from the model of each of the two playoff
/// lists: a completion is a counterexample of one of them, and that model has to have a solution for it.
#[test]
fn the_exact_strength_of_victory_has_the_sign_of_the_seeding_codes() {
    let mut names: Vec<String> = data_names("seasons", ".input.json");
    names.extend([3, 9, 17, 1_000_002, 1_000_011, 2_000_001, 2_000_004, 2_000_013].map(|seed| format!("random-{seed}")));
    let results = [Outcome::HomeWin, Outcome::AwayWin, Outcome::Tie];
    let (mut compared, mut signs, mut without) = (0u64, [0u64; 3], 0u64);
    for name in &names {
        let season = load_season(name).unwrap();
        let idx = &season.idx;
        // The list of the first club that has an open game left when its own later games are settled.
        let Some((team, base, open)) = (0..idx.n).find_map(|team| {
            let mut base = season.baseline.clone();
            for &g in &idx.team_games[team] {
                if base.result[g] == Outcome::Unplayed && !season.week.contains(&g) {
                    base.apply(idx, g, if idx.home[g] == team { Outcome::HomeWin } else { Outcome::AwayWin }, None);
                }
            }
            let open: Vec<usize> = (0..idx.game_ids.len()).filter(|&g| base.result[g] == Outcome::Unplayed).collect();
            (!open.is_empty() && open.len() <= 6).then_some((team, base, open))
        }) else {
            continue;
        };
        let mut col_of_game = vec![None; idx.game_ids.len()];
        for (k, &g) in open.iter().enumerate() {
            col_of_game[g] = Some(k);
        }
        let cols: Vec<Option<usize>> = (0..open.len()).map(Some).collect();
        // The models of the two playoff lists: a completion answers the question of one of them, and that one has
        // a solution for it.
        let mut models = [true, false].map(|want_make| {
            let (open, col_of_game, cols) = (open.clone(), col_of_game.clone(), cols.clone());
            QuestionModel::new(idx, &base, season.rules, team, ClinchTarget::Playoffs, want_make, open.clone(), col_of_game, open, cols, ModelOptions::of_list())
                .unwrap()
        });
        let settled_win = |club: usize| {
            idx.team_games[club].iter().any(|&g| {
                (idx.home[g] == club && base.result[g] == Outcome::HomeWin) || (idx.away[g] == club && base.result[g] == Outcome::AwayWin)
            })
        };
        let clubs: Vec<usize> = idx.conf_teams[idx.conf_of[team]].iter().collect();
        // Every completion, or every third of a season with six open games: there the first game's result goes
        // round with the others, so that it has each of its three.
        let all = 3usize.pow(open.len() as u32);
        let third = all > 243;
        for code in (0..if third { all / 3 } else { all }).map(|i| {
            if third { 3 * i + (0..open.len()).map(|digit| i / 3usize.pow(digit as u32) % 3).sum::<usize>() % 3 } else { i }
        }) {
            let mut state = base.clone();
            let mut c = code;
            for &g in &open {
                state.apply(idx, g, results[c % 3], None);
                c /= 3;
            }
            // The seeding code's sum: the points and the games of every club beaten, once for each win.
            let sov = |club: usize| {
                let (mut num, mut den) = (0i64, 0i64);
                for other in 0..idx.n {
                    let wins = i64::from(state.h2h_w[club * MAX_TEAMS + other]);
                    num += wins * state.pct_num(other);
                    den += wins * state.pct_den(other);
                }
                (num, den)
            };
            // Two pairs of clubs for each completion, so that every pair has its turn.
            for pick in 0..2 {
                let a = clubs[(code + pick) % clubs.len()];
                let b = clubs[(code / clubs.len() + pick + 1) % clubs.len()];
                if a == b {
                    continue;
                }
                for (model, want_make) in models.iter_mut().zip([true, false]) {
                    let pair = format!("{name}: {} and {} in completion {code}", idx.team_ids[a], idx.team_ids[b]);
                    // A completion is a counterexample of the list whose question it answers.
                    let counterexample = verify_completion(idx, &state, season.rules, team, ClinchTarget::Playoffs, want_make, false, None);
                    match model.exact_sov_sign_for_test(a, b, &state.result).unwrap_or_else(|why| panic!("{pair}: {why}")) {
                        Some(Some(sign)) => {
                            let ((num_a, den_a), (num_b, den_b)) = (sov(a), sov(b));
                            assert!(settled_win(a) && settled_win(b) && den_a > 0 && den_b > 0, "{pair}: an exact form for a club without a win");
                            assert_eq!(sign, (num_a * den_b - num_b * den_a).signum(), "{pair}");
                            compared += 1;
                            signs[(sign + 1) as usize] += 1;
                        }
                        Some(None) => assert!(!counterexample, "{pair}: the model has no solution for a counterexample of its list"),
                        None => {
                            assert!(!settled_win(a) || !settled_win(b), "{pair}: no exact form");
                            without += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(compared > 2_000 && signs.iter().all(|&count| count > 50) && without > 0, "{compared} compared, signs {signs:?}, {without} without");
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

/// The work of a list is counted where it is done (`turns::work`): the effort of each solve of its solver, and what
/// its searches count. A question that is answered without a search or a solve is no work. The lists that would
/// start from a list's ways stop waiting for it when that work makes it a long one, so the count has to be there
/// for the question code that does the work, whichever method it uses.
#[test]
fn the_work_of_a_list_is_counted_where_it_is_done() {
    use standings_clinch::ask::Methods;
    use standings_clinch::turns;
    let season = load_season("wildcard-three-clubs-sweep").unwrap();
    let idx = &season.idx;
    let way = vec![MASK_ANY; season.week.len()];
    turns::tell_when_long(Box::new(|| {}));
    assert_eq!(turns::work(), 0.0);

    // A question against winning out with a tie in the team's own game is answered at once.
    let team = (0..idx.n).find(|&team| season.week.iter().any(|&g| idx.home[g] == team || idx.away[g] == team)).expect("a club plays this week");
    let own = season.week.iter().position(|&g| idx.home[g] == team || idx.away[g] == team).unwrap();
    let mut tied = way.clone();
    tied[own] = MASK_TIE;
    let mut asker = Asker::new(idx, &season.baseline, season.rules, team, ClinchTarget::Playoffs, false, Mode::WinsOut, &season.week, AskOptions::default());
    assert!(matches!(asker.ask(&tied), Ok(Answer::Impossible { .. })));
    assert_eq!(turns::work(), 0.0);

    // A question put to the solver alone is at least one solve, and each solve is counted as it ends.
    let options = AskOptions { methods: Methods::SolverOnly, ..AskOptions::default() };
    let mut asker = Asker::new(idx, &season.baseline, season.rules, team, ClinchTarget::Playoffs, false, Mode::Plain, &season.week, options);
    assert!(asker.ask(&way).is_ok());
    assert!(turns::work() > 0.0 && turns::work() >= asker.stats.solver_effort, "{} of {}", turns::work(), asker.stats.solver_effort);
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
                "input_digest": standings_clinch::input_digest(&input),
                "solver": standings_clinch::solver_available(),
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
                total_time_limit: Some(Duration::ZERO),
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
        // The statuses name the input they were made from, as the lists do.
        assert_eq!(clinch.input_digest, standings_clinch::input_digest(&input));
        let scenarios = compute_scenarios(
            &input,
            &ScenarioOptions {
                total_time_limit: Some(Duration::from_secs(120)),
                started_at: Some(Instant::now()),
                workers: 2,
                ..ScenarioOptions::default()
            },
        )
        .unwrap();
        assert!(clinch.faults.is_empty() && scenarios.faults.is_empty(), "{name}: {:?} {:?}", clinch.faults, scenarios.faults);
        let mut report = ListReport::default();
        compare_statuses(&season, &expected, &serde_json::to_value(&clinch).unwrap(), &mut report).unwrap();
        compare_lists(&season, &expected, &serde_json::to_value(&scenarios).unwrap(), &mut report).unwrap();
        assert!(report.mismatches.is_empty(), "{name}: {:?}", report.mismatches);
        assert!(report.lists > 0 && report.equal == report.lists, "{name}: every list complete and equal");
        assert_eq!(report.statuses, 96);
    }
}

/// The region test finds a region that is not possible. The regions that Pittsburgh's and the Chargers' lists found
/// possible at the start of 2021 week 18 stand: every combination of results looked at inside them leaves the
/// question open with the later results the region was written with. A way of a list, written as a region, does
/// not: inside a way every completion is decided. Each combination goes through the seeding code with exactly the
/// later results of its region, the team's own games among them, and nothing is searched. Later results that do
/// not fit the season are not read, nor is a region without them, and the conditions of a region are read as
/// strictly as those of a way. An output is read back for the carry whatever its sample of regions looks like.
#[test]
fn the_region_test_finds_a_region_that_is_not_possible() {
    let name = "2021w18";
    let season = load_season(name).unwrap();
    let input = read_input(&input_path(name).unwrap()).unwrap();
    let out = compute_scenarios(
        &input,
        &ScenarioOptions {
            teams: Some(vec!["nfl-pit".to_string(), "nfl-lac".to_string()]),
            total_time_limit: Some(Duration::from_secs(120)),
            started_at: Some(Instant::now()),
            workers: 2,
            regions: 12,
            ..ScenarioOptions::default()
        },
    )
    .unwrap();
    assert!(out.faults.is_empty(), "{:?}", out.faults);
    let opts = RegionOptions { points: 200, seed: 1, team: None };
    let mut output = serde_json::to_value(&out).unwrap();
    let found = check_regions(&season, &output, &opts).unwrap();
    assert!(found.regions > 0 && found.points > 0, "the lists wrote regions");
    assert_eq!((found.possible, found.wrong), (found.points, 0), "{:?}", found.findings);

    // Without the option a run writes none.
    let plain = compute_scenarios(
        &input,
        &ScenarioOptions { teams: Some(vec!["nfl-pit".to_string()]), started_at: Some(Instant::now()), workers: 1, ..ScenarioOptions::default() },
    )
    .unwrap();
    assert!(plain.scenarios.iter().all(|list| list.regions.is_none()));
    assert!(check_regions(&season, &serde_json::to_value(&plain).unwrap(), &opts).unwrap_err().contains("not asked"));
    // A run that was asked writes them for every list, also for one that found none.
    assert!(out.scenarios.iter().all(|list| list.regions.is_some()));

    // A way of a list is no region. Written as one, with the later results of a real region (in the last week of
    // the season there are none to name, and every region says so in the same letters), it is decided at every
    // combination inside it.
    let later = output["scenarios"].as_array().unwrap().iter().flat_map(|list| list["regions"].as_array().unwrap()).next().unwrap()["later"].clone();
    let lists = output["scenarios"].as_array_mut().unwrap();
    let list = lists.iter_mut().find(|list| !list["alternatives"].as_array().unwrap().is_empty()).unwrap();
    list["regions"] = json!([{ "conditions": list["alternatives"][0], "later": later }]);
    let found = check_regions(&season, &output, &opts).unwrap();
    assert!(found.wrong > 0 && found.failed(), "a way is no region: {} of {} decided", found.wrong, found.points);
    assert!(found.findings[0].starts_with("WRONG REGION 2021w18 nfl-"), "{}", found.findings[0]);

    // A complete list that wrote every region it found has every result of the week inside a way or a region.
    // With its regions taken out it has not, and that is a finding.
    let mut output = serde_json::to_value(&out).unwrap();
    let lists = output["scenarios"].as_array_mut().unwrap();
    let list = lists.iter_mut().find(|list| list["complete"] == true && !list["regions"].as_array().unwrap().is_empty()).unwrap();
    list["regions"] = json!([]);
    let found = check_regions(&season, &output, &opts).unwrap();
    assert_eq!((found.uncovered, found.wrong), (1, 0), "{:?}", found.findings);
    assert!(found.findings[0].starts_with("NOT COVERED 2021w18 nfl-"), "{}", found.findings[0]);
    // Regions that are not a list, and an output whose games are not the week's, are not looked at at all.
    let mut output = serde_json::to_value(&out).unwrap();
    output["scenarios"][0]["regions"] = json!({});
    assert!(check_regions(&season, &output, &opts).unwrap_err().contains("not a list"));
    let mut output = serde_json::to_value(&out).unwrap();
    output["games"].as_array_mut().unwrap().pop();
    assert!(check_regions(&season, &output, &opts).unwrap_err().contains("not the games of the input's week"));
    assert!(check_output(&season, &output, &CheckOptions { max_ways: 1, max_probes: 1, seed: 1, team: None, every_pair: false }).is_err());

    // A test that may look at no combination is refused, and a run that leaves nothing to look at has shown
    // nothing: here a run without time for a question.
    let output = serde_json::to_value(&out).unwrap();
    assert!(check_regions(&season, &output, &RegionOptions { points: 0, seed: 1, team: None }).is_err());
    // Nor is a team the season does not have a way to look at nothing.
    assert!(check_regions(&season, &output, &RegionOptions { points: 10, seed: 1, team: Some("nfl-pitt".to_string()) }).unwrap_err().contains("no team"));
    let no_time = compute_scenarios(
        &input,
        &stopped_at_once(&input, ScenarioOptions { teams: Some(vec!["nfl-pit".to_string()]), workers: 1, regions: 12, ..ScenarioOptions::default() }),
    )
    .unwrap();
    let found = check_regions(&season, &serde_json::to_value(&no_time).unwrap(), &opts).unwrap();
    assert!(found.lists > 0 && found.points == 0 && found.nothing_looked_at == 1 && found.failed(), "{:?}", found.findings);

    // A week with many games after it: 2022 week 16, every club. Every list writes regions, the lists in which
    // nothing can be decided this week among them, and every combination looked at holds with its later results.
    let name = "2022w16";
    let season = load_season(name).unwrap();
    let input = read_input(&input_path(name).unwrap()).unwrap();
    let out = compute_scenarios(
        &input,
        &ScenarioOptions {
            total_time_limit: Some(Duration::from_secs(120)),
            started_at: Some(Instant::now()),
            workers: 2,
            regions: 12,
            ..ScenarioOptions::default()
        },
    )
    .unwrap();
    assert!(out.faults.is_empty(), "{:?}", out.faults);
    let mut output = serde_json::to_value(&out).unwrap();
    let found = check_regions(&season, &output, &opts).unwrap();
    assert!(found.points > 0 && !found.failed(), "{:?}", found.findings);

    // A way of a list, written as a region with the later results of a real one, is decided at every combination,
    // and no search is needed to find that.
    let has_a_way = |list: &Value| list["alternatives"].as_array().unwrap().first().is_some_and(|way| !way.as_array().unwrap().is_empty());
    let lists = output["scenarios"].as_array_mut().unwrap();
    let later_of = |list: &Value| list["regions"].as_array().unwrap().first().map(|region| region["later"].clone());
    let at = lists.iter().position(|list| list["complete"] == true && has_a_way(list) && later_of(list).is_some()).unwrap();
    let one_team = RegionOptions { points: 40, seed: 1, team: Some(lists[at]["team"].as_str().unwrap().to_string()) };
    let later = later_of(&lists[at]).unwrap();
    lists[at]["regions"] = json!([{ "conditions": lists[at]["alternatives"][0], "later": later }]);
    // The forged list alone, so that every combination looked at is one of its region: each has to be wrong. (The
    // club's other lists kept their regions, which hold.) A way in the place of the regions also leaves the week
    // uncovered.
    let forged = lists[at].clone();
    let mut alone = output.clone();
    alone["scenarios"] = json!([forged]);
    let found = check_regions(&season, &alone, &opts).unwrap();
    assert!(found.points > 0 && found.wrong == found.points && found.uncovered == 1 && found.failed(), "{} of {}", found.wrong, found.points);
    assert!(found.findings[0].contains("with later results that decide the question"), "{}", found.findings[0]);
    // Later results have to fit the season: a letter for each game the season counts, a result for every game after
    // the week and for no other. This input has a cancelled game, which the season does not count. A region is
    // written as its conditions and its later results, and as nothing else.
    let good = later.as_str().unwrap().to_string();
    assert_eq!(good.len(), season.idx.game_ids.len());
    assert_eq!(input.games.len(), season.idx.game_ids.len() + 1, "the cancelled game is in the input");
    for (bad, why) in [
        (good[1..].to_string(), "later results for"),
        (good.replacen(['H', 'A', 'T'], "-", 1), "open"),
        (good.replacen('-', "H", 1), "of the week or was played before it"),
        (good.replacen(['H', 'A', 'T'], "x", 1), "the letter"),
    ] {
        let mut changed = output.clone();
        changed["scenarios"][at]["regions"][0]["later"] = json!(bad);
        let refused = check_regions(&season, &changed, &one_team).unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    let mut changed = output.clone();
    changed["scenarios"][at]["regions"][0]["later"] = json!(7);
    assert!(check_regions(&season, &changed, &one_team).unwrap_err().contains("not text"));
    changed["scenarios"][at]["regions"][0]["games"] = json!([]);
    assert!(check_regions(&season, &changed, &one_team).unwrap_err().contains("a field `games`"));
    changed["scenarios"][at]["regions"] = json!([[]]);
    assert!(check_regions(&season, &changed, &one_team).unwrap_err().contains("not written as one"));
    // A region that lost its later results has nothing to be held to, and is refused.
    let mut changed = output.clone();
    changed["scenarios"][at]["regions"][0].as_object_mut().unwrap().remove("later");
    assert!(check_regions(&season, &changed, &one_team).unwrap_err().contains("without the later results"));
    // The conditions of a region are read as strictly as those of a way.
    let mut changed = output.clone();
    changed["scenarios"][at]["regions"][0]["conditions"][0]["games"] = json!(null);
    assert!(check_regions(&season, &changed, &one_team).unwrap_err().contains("not a plain one"));
    let mut changed = output.clone();
    let condition = &mut changed["scenarios"][at]["regions"][0]["conditions"][0];
    condition["result"] = json!(if condition["result"] == "win" { "loss" } else { "win" });
    assert!(check_regions(&season, &changed, &one_team).unwrap_err().contains("wording"));

    // A list that lost its ways no longer covers the week, though each of its regions still holds: the Jets' list
    // of ways out of the playoffs wrote every region it found.
    let mut output = serde_json::to_value(&out).unwrap();
    assert_eq!(output["regions_asked"], 12, "the run says how many regions each list was asked for");
    let lists = output["scenarios"].as_array_mut().unwrap();
    let emptied = lists
        .iter()
        .position(|list| list["complete"] == true && has_a_way(list) && (1..12).contains(&list["regions"].as_array().unwrap().len()))
        .expect("a complete list with ways that wrote every region it found");
    lists[emptied]["alternatives"] = json!([]);
    let found = check_regions(&season, &output, &opts).unwrap();
    assert_eq!((found.uncovered, found.wrong), (1, 0), "{:?}", found.findings);
    // Whether a list wrote every region it found is read from the run, not from what the gate would ask for. An
    // output that does not say it, or says it in another way, is not looked at. Nor can the finding be lost by
    // writing the list loosely: a sample larger than was asked for, or a complete flag that is no flag.
    for (asked, why) in [(json!(null), "not asked"), (json!(0), "not a number of regions"), (json!("12"), "not a number of regions"), (json!(1), "was asked for 1")] {
        let mut changed = output.clone();
        if asked.is_null() {
            changed.as_object_mut().unwrap().remove("regions_asked");
        } else {
            changed["regions_asked"] = asked;
        }
        let refused = check_regions(&season, &changed, &opts).unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    let mut changed = output.clone();
    let sample = changed["scenarios"][emptied]["regions"].as_array_mut().unwrap();
    while sample.len() <= 12 {
        sample.push(sample[0].clone());
    }
    assert!(check_regions(&season, &changed, &opts).unwrap_err().contains("was asked for 12"));
    for flag in [json!("true"), json!(1), json!(null)] {
        let mut changed = output.clone();
        changed["scenarios"][emptied]["complete"] = flag;
        assert!(check_regions(&season, &changed, &opts).unwrap_err().contains("without a complete flag"));
    }
    let mut changed = output.clone();
    changed["scenarios"][emptied].as_object_mut().unwrap().remove("complete");
    assert!(check_regions(&season, &changed, &opts).unwrap_err().contains("without a complete flag"));

    // The later results are those of every game after the week, the team's own among them. The regions of Miami's
    // clinch lists hold with the later results they were written with. With Miami's own later games turned into
    // wins, combinations inside them are decided, and the replay says so.
    let mut output = serde_json::to_value(&out).unwrap();
    let miami = RegionOptions { points: 200, seed: 1, team: Some("nfl-mia".to_string()) };
    let as_written = check_regions(&season, &output, &miami).unwrap();
    assert!(as_written.points > 0 && !as_written.failed(), "{:?}", as_written.findings);
    let club = season.idx.team_index["nfl-mia"];
    for list in output["scenarios"].as_array_mut().unwrap() {
        if list["team"] != "nfl-mia" || list["outcome"] != "clinch" {
            continue;
        }
        for region in list["regions"].as_array_mut().unwrap() {
            let turned: String = region["later"]
                .as_str()
                .unwrap()
                .chars()
                .enumerate()
                .map(|(g, letter)| match letter {
                    '-' => '-',
                    _ if season.idx.home[g] == club => 'H',
                    _ if season.idx.away[g] == club => 'A',
                    other => other,
                })
                .collect();
            region["later"] = json!(turned);
        }
    }
    let turned = check_regions(&season, &output, &miami).unwrap();
    assert!(turned.wrong > 0 && turned.failed(), "{} wrong of {} looked at", turned.wrong, turned.points);

    // The sample of regions is for the gate alone, and so is the number each list was asked for. An output is read
    // back whatever they look like, without them, and the next run starts from its ways.
    let mut another_shape = serde_json::to_value(&out).unwrap();
    another_shape["regions_asked"] = json!("12");
    for list in another_shape["scenarios"].as_array_mut().unwrap() {
        list["regions"] = json!([[], "anything", 7]);
    }
    let read: ScenariosOutput = serde_json::from_value(another_shape).unwrap();
    assert!(read.scenarios.len() == out.scenarios.len() && read.scenarios.iter().all(|list| list.regions.is_none()) && read.regions_asked.is_none());
    let with_ways = out.scenarios.iter().find(|list| !list.alternatives.is_empty()).unwrap().team.clone();
    let next = compute_scenarios(
        &input,
        &ScenarioOptions {
            teams: Some(vec![with_ways]),
            total_time_limit: Some(Duration::from_secs(120)),
            started_at: Some(Instant::now()),
            workers: 1,
            earlier: Some(vec![EarlierScenarios { id: Some("with a sample".to_string()), input: input.clone(), output: read }]),
            ..ScenarioOptions::default()
        },
    )
    .unwrap();
    assert!(next.earlier.as_ref().is_some_and(|reports| reports[0].used), "{:?}", next.earlier);
    assert!(next.scenarios.iter().any(|list| list.earlier_ways.is_some_and(|n| n > 0)), "a list that has ways starts from the carried ones");
}

/// A season with more games than the points bound has room for is answered all the same: the bound gives no answer
/// and the other methods do. Here a small season with six hundred more games, all played: five between any two of
/// the sixteen clubs of the conference its lists are about, so that no two clubs meet more often than a season's
/// counters hold.
#[test]
fn a_season_too_long_for_the_points_bound_is_still_answered() {
    let mut input = read_input(&input_path("wildcard-three-clubs-sweep").unwrap()).unwrap();
    let played = input.games.iter().find(|game| game.status == GameStatus::Final).unwrap().clone();
    let clubs: Vec<String> = input.teams.iter().filter(|team| team.conference == "AFC").map(|team| team.id.clone()).collect();
    assert_eq!(clubs.len(), 16);
    let mut extra = 0;
    for round in 0..5 {
        for (a, home) in clubs.iter().enumerate() {
            for away in &clubs[a + 1..] {
                let mut game = played.clone();
                game.id = format!("extra-{extra}");
                (game.home, game.away) = (home.clone(), away.clone());
                // The two clubs win in turn, so the extra games move no club far from the others.
                (game.home_score, game.away_score) = if (round + extra) % 2 == 0 { (Some(20), Some(10)) } else { (Some(10), Some(20)) };
                input.games.push(game);
                extra += 1;
            }
        }
    }
    assert_eq!(extra, 600);
    assert!(input.games.len() > 640);
    let season = Season::from_input("a long season", &input).unwrap();
    let out = compute_scenarios(
        &input,
        &ScenarioOptions {
            total_time_limit: Some(Duration::from_secs(120)),
            started_at: Some(Instant::now()),
            workers: 2,
            regions: 12,
            ..ScenarioOptions::default()
        },
    )
    .unwrap();
    assert!(out.faults.is_empty(), "{:?}", out.faults);
    assert!(!out.scenarios.is_empty() && out.scenarios.iter().all(|list| list.complete), "every list is finished");
    let output = serde_json::to_value(&out).unwrap();
    let checked = check_output(&season, &output, &CheckOptions { max_ways: 0, max_probes: 0, seed: 1, team: None, every_pair: true }).unwrap();
    assert!(!checked.failed(), "{:?}", checked.findings);
    let regions = check_regions(&season, &output, &RegionOptions { points: 200, seed: 1, team: None }).unwrap();
    assert!(regions.points > 0 && !regions.failed(), "{:?}", regions.findings);
}

/// A complete list is the same bytes whatever the order of work: with one worker and with three, and by a run that
/// starts from the first run's output. The comparison finds a list whose ways come in another order or whose
/// conditions are written in another order, and runs with different lists. A list that one run did not finish is
/// not compared in that way, but a way of it outside the list the other run finished is found, and so is a way that
/// is not written as the engine writes one. A week where nothing was compared does not pass, and an output with a
/// field twice or a fault that is not written as one is not read.
#[test]
fn a_second_run_writes_the_same_lists() {
    for name in ["2021w18", "2022w17"] {
        let season = load_season(name).unwrap();
        let expected = load_expected(&season).unwrap();
        let input = read_input(&input_path(name).unwrap()).unwrap();
        let run = |workers: usize, earlier: Option<Vec<EarlierScenarios>>| {
            let out = compute_scenarios(
                &input,
                &ScenarioOptions {
                    earlier,
                    total_time_limit: Some(Duration::from_secs(120)),
                    started_at: Some(Instant::now()),
                    workers,
                    ..ScenarioOptions::default()
                },
            )
            .unwrap();
            assert!(out.faults.is_empty(), "{name}: {:?}", out.faults);
            out
        };
        let first = run(1, None);
        let second = run(3, None);
        let earlier = EarlierScenarios { id: Some("first".to_string()), input: input.clone(), output: first.clone() };
        let continued = run(2, Some(vec![earlier]));
        assert!(continued.earlier.as_ref().unwrap()[0].used, "{name}: the third run starts from the first");
        let compare = |a: &str, b: &str| {
            let mut report = RepeatReport::default();
            compare_runs(&season, &expected, a, b, &mut report).map(|()| report)
        };
        // As the engine prints an output.
        let printed = |out: &ScenariosOutput| serde_json::to_string(out).unwrap();
        let first_text = printed(&first);
        for other in [&second, &continued] {
            let report = compare(&first_text, &printed(other)).unwrap();
            assert!(report.differences.is_empty(), "{:?}", report.differences);
            assert!(report.lists > 0 && report.compared == report.lists && report.same == report.lists, "{name}: every list complete in both runs");
        }

        let at = first.scenarios.iter().position(|list| list.alternatives.len() > 1).unwrap();
        let lists = first.scenarios.len();
        let changed = |change: &dyn Fn(&mut ScenariosOutput)| {
            let mut other = first.clone();
            change(&mut other);
            compare(&first_text, &printed(&other)).unwrap()
        };
        // The ways of one list in another order.
        let report = changed(&|other| other.scenarios[at].alternatives.reverse());
        assert_eq!((report.differences.len(), report.compared, report.same), (1, lists, lists - 1), "{:?}", report.differences);
        // The same output with the fields of every condition in another order: other bytes.
        let reordered = serde_json::from_str::<Value>(&first_text).unwrap().to_string();
        assert_ne!(reordered, first_text);
        assert!(!compare(&first_text, &reordered).unwrap().differences.is_empty());

        // A list that one run did not finish: counted, and held against the list the other run finished.
        let report = changed(&|other| other.scenarios[at].complete = false);
        assert_eq!((report.differences.len(), report.second_stopped, report.same), (0, 1, lists - 1), "{:?}", report.differences);
        let report = changed(&|other| {
            other.scenarios[at].complete = false;
            other.scenarios[at].alternatives = vec![Vec::new()];
        });
        assert_eq!((report.differences.len(), report.second_stopped), (1, 1), "a way of every result lies outside the list: {:?}", report.differences);
        // Its ways are read as the engine writes them: not with wording that says another result, not with a
        // game named twice, and not where they are no list at all.
        let report = changed(&|other| {
            other.scenarios[at].complete = false;
            let condition = &mut other.scenarios[at].alternatives[0][0];
            condition.result = if condition.result == TeamResult::Win { TeamResult::Loss } else { TeamResult::Win };
        });
        assert!(report.differences.len() == 1 && report.differences[0].contains("wording"), "{:?}", report.differences);
        let report = changed(&|other| {
            other.scenarios[at].complete = false;
            let again = other.scenarios[at].alternatives[0][0].clone();
            other.scenarios[at].alternatives[0].push(again);
        });
        assert!(report.differences.len() == 1 && report.differences[0].contains("twice"), "{:?}", report.differences);
        // Nor with a condition that is not an object, or that has a field of another kind of condition. (These
        // are made from the parsed output, so both sides are printed the same way.)
        let parsed: Value = serde_json::from_str(&first_text).unwrap();
        let with_condition = |condition: Value| {
            let mut other = parsed.clone();
            other["scenarios"][at]["complete"] = json!(false);
            other["scenarios"][at]["alternatives"][0][0] = condition;
            compare(&parsed.to_string(), &other.to_string()).unwrap()
        };
        let condition = parsed["scenarios"][at]["alternatives"][0][0].clone();
        let report = with_condition(condition.clone());
        assert_eq!((report.differences.len(), report.second_stopped), (0, 1), "{:?}", report.differences);
        let report = with_condition(json!([condition["game"], condition["results"], condition["team"], condition["result"]]));
        assert!(report.differences.len() == 1 && report.differences[0].contains("not an object"), "{:?}", report.differences);
        let mut with_kind = condition.clone();
        with_kind["kind"] = Value::Null;
        let report = with_condition(with_kind);
        assert!(report.differences.len() == 1 && report.differences[0].contains("not a plain one"), "{:?}", report.differences);

        let mut no_ways: Value = serde_json::from_str(&first_text).unwrap();
        no_ways["scenarios"][at]["alternatives"] = Value::Null;
        let no_ways = no_ways.to_string();
        let report = compare(&no_ways, &no_ways).unwrap();
        assert!(report.differences.len() == 1 && report.differences[0].contains("not a list"), "{:?}", report.differences);

        // Runs with different lists.
        let report = changed(&|other| {
            other.scenarios.remove(at);
        });
        assert_eq!(report.differences.len(), 1);
        // Nothing compared: every list unfinished, or no list at all where the week is expected to have some.
        let report = changed(&|other| other.scenarios.iter_mut().for_each(|list| list.complete = false));
        assert!(report.compared == 0 && report.differences.iter().any(|d| d.contains("nothing was compared")), "{:?}", report.differences);
        let mut none = first.clone();
        none.scenarios.clear();
        let report = compare(&printed(&none), &printed(&none)).unwrap();
        assert!(report.lists == 0 && report.differences.iter().any(|d| d.contains("nothing was compared")), "{:?}", report.differences);
        // A list the week is not expected to have is a finding, and a complete one does not stand in for the
        // lists that were to be compared.
        let known: Vec<&str> = expected.lists.iter().map(|list| list.key.as_str()).collect();
        let mut stray = first.scenarios[at].clone();
        stray.team = input.teams.iter().map(|team| team.id.clone()).find(|id| !known.contains(&format!("{id} playoffs clinch").as_str())).unwrap();
        (stray.target, stray.outcome) = (ClinchTarget::Playoffs, standings_clinch::ScenarioOutcome::Clinch);
        let mut with_stray = first.clone();
        with_stray.scenarios.iter_mut().for_each(|list| list.complete = false);
        with_stray.scenarios.push(stray);
        let report = compare(&printed(&with_stray), &printed(&with_stray)).unwrap();
        assert_eq!(report.compared, 0, "the stray list is not compared");
        assert!(report.differences.iter().any(|d| d.contains("not expected to have")), "{:?}", report.differences);
        assert!(report.differences.iter().any(|d| d.contains("nothing was compared")), "{:?}", report.differences);
        // A fault that either run reports; one that is not written as a list; and one hidden behind a second field.
        let report = changed(&|other| other.faults.push("a fault".to_string()));
        assert_eq!(report.differences.len(), 1);
        let mut misfiled: Value = serde_json::from_str(&first_text).unwrap();
        misfiled["faults"] = json!("solver failed");
        assert!(compare(&first_text, &misfiled.to_string()).is_err());
        let twice = format!("{{\"faults\":[\"a fault\"],\"faults\":[],{}", &first_text[1..]);
        assert!(serde_json::from_str::<Value>(&twice).is_ok(), "it is JSON");
        assert!(strict_output(&twice).unwrap_err().contains("twice") && compare(&first_text, &twice).is_err());
    }
}

/// What `gate resume` holds against the stopped run. Lists of 2021 week 18 stand for the runs: a list that the
/// stopped run had finished has to be written the same by the run that went on; a list it had not finished keeps
/// its ways, has to be started from them where it held any, and counts as one that went on only where the next run
/// finished it as the run that was never stopped did; a fault of the stopped run is a finding.
#[test]
fn the_run_that_goes_on_is_held_against_the_stopped_run() {
    let season = load_season("2021w18").unwrap();
    let input = read_input(&input_path("2021w18").unwrap()).unwrap();
    let options = ScenarioOptions { teams: Some(vec!["nfl-pit".to_string()]), total_time_limit: Some(Duration::from_secs(120)), workers: 2, ..ScenarioOptions::default() };
    let whole = compute_scenarios(&input, &options).unwrap();
    // The runs here are of Pittsburgh's lists alone, so those are the lists to expect.
    let mut expected = load_expected(&season).unwrap();
    expected.lists.retain(|list| list.key.starts_with("nfl-pit "));
    assert_eq!(expected.lists.len(), whole.scenarios.len());
    let at = whole.scenarios.iter().position(|l| l.complete && l.alternatives.len() > 1).expect("Pittsburgh has a list of several ways");
    let printed = |out: &ScenariosOutput| serde_json::to_string(out).unwrap();
    let held = |stopped: &ScenariosOutput, went_on: &ScenariosOutput, reference: &ScenariosOutput| {
        let mut report = ResumeReport::default();
        compare_resumed(&season, &expected, &printed(stopped), &printed(went_on), &printed(reference), &mut report).unwrap();
        report
    };
    let changed = |change: &dyn Fn(&mut ScenariosOutput)| {
        let mut other = whole.clone();
        change(&mut other);
        other
    };
    let counts = |report: &ResumeReport| (report.differences.len(), report.unfinished, report.with_ways, report.finished_from_ways);

    // Nothing was stopped: every list is carried whole.
    assert_eq!(counts(&held(&whole, &whole, &whole)), (0, 0, 0, 0));
    // The stop found the list unfinished with one of its ways. The next run says it started the list from an
    // earlier way and finished it as the whole run did: the list went on.
    let with_one_way = changed(&|out| {
        out.scenarios[at].complete = false;
        out.scenarios[at].alternatives.truncate(1);
    });
    let went_on = changed(&|out| out.scenarios[at].earlier_ways = Some(1));
    assert_eq!(counts(&held(&with_one_way, &went_on, &whole)), (0, 1, 1, 1));
    // The next run does not say that it started the list from earlier ways: it started again, which is a finding.
    let report = held(&with_one_way, &whole, &whole);
    assert_eq!((report.unfinished, report.with_ways, report.finished_from_ways), (1, 1, 0));
    assert!(report.differences.iter().any(|d| d.contains("did not start it from them")), "{:?}", report.differences);
    // The whole run did not finish the list, so there is nothing to hold the list that went on against.
    let unfinished_reference = changed(&|out| out.scenarios[at].complete = false);
    assert_eq!(counts(&held(&with_one_way, &went_on, &unfinished_reference)), (0, 1, 1, 0));
    // The stop found it without a way: it starts again, which shows nothing of going on and is no finding.
    let without_a_way = changed(&|out| {
        out.scenarios[at].complete = false;
        out.scenarios[at].alternatives.clear();
    });
    assert_eq!(counts(&held(&without_a_way, &whole, &whole)), (0, 1, 0, 0));
    // The next run did not finish the list either: it still has to hold the way.
    let stopped_again = changed(&|out| {
        out.scenarios[at].complete = false;
        out.scenarios[at].alternatives.truncate(1);
        out.scenarios[at].earlier_ways = Some(1);
    });
    assert_eq!(counts(&held(&with_one_way, &stopped_again, &whole)), (0, 1, 1, 0));
    let lost_the_way = changed(&|out| {
        out.scenarios[at].complete = false;
        out.scenarios[at].alternatives.clear();
        out.scenarios[at].earlier_ways = Some(1);
    });
    let report = held(&with_one_way, &lost_the_way, &whole);
    assert!(report.differences.iter().any(|d| d.contains("is not inside the list of the run that went on")), "{:?}", report.differences);
    // A finished list that the next run writes otherwise, or does not finish, or does not have.
    for other in [changed(&|out| out.scenarios[at].alternatives.truncate(1)), with_one_way.clone()] {
        let report = held(&whole, &other, &whole);
        assert!(report.differences.iter().any(|d| d.contains("not written the same")), "{:?}", report.differences);
    }
    let report = held(&whole, &changed(&|out| drop(out.scenarios.remove(at))), &whole);
    assert!(report.differences.iter().any(|d| d.contains("does not have")), "{:?}", report.differences);
    // A fault of the stopped run.
    let report = held(&changed(&|out| out.faults.push("a fault".to_string())), &whole, &whole);
    assert!(report.differences.iter().any(|d| d.contains("the stopped run reports a fault")), "{:?}", report.differences);
    // A stopped run without one of the lists, and one with a list twice: neither is the run the other went on from.
    let report = held(&changed(&|out| drop(out.scenarios.remove(at))), &went_on, &whole);
    assert!(report.differences.iter().any(|d| d.contains("that the stopped run does not have")), "{:?}", report.differences);
    let twice = changed(&|out| {
        let again = out.scenarios[at].clone();
        out.scenarios.push(again);
    });
    let mut report = ResumeReport::default();
    assert!(compare_resumed(&season, &expected, &printed(&twice), &printed(&went_on), &printed(&whole), &mut report).is_err_and(|why| why.contains("twice")));
    // A list that every run leaves out: nothing would compare it, so it is held against what the week is to have.
    let without = changed(&|out| drop(out.scenarios.remove(at)));
    let report = held(&without, &without, &without);
    assert!(report.differences.iter().any(|d| d.contains("a list the week is expected to have")), "{:?}", report.differences);
}

/// The re-proof that a solver-backed claim waits for, which only searches. At the start of 2021 week 18 the Giants
/// are out of the playoffs and the Chargers are not: the first claim is confirmed, the second contradicted. With no
/// time to search, a claim is left undecided; it is never confirmed for want of an answer.
#[test]
fn the_re_proof_confirms_a_true_claim_and_contradicts_a_false_one() {
    let input = read_input(&input_path("2021w18").unwrap()).unwrap();
    let eliminated = |team: &str| ReproveClaim {
        team: team.to_string(),
        target: ClinchTarget::Playoffs,
        question: Some(ClinchQuestion::Eliminated),
        conditions: None,
    };
    let claims = [eliminated("nfl-nyg"), eliminated("nfl-lac")];
    let out = reprove_claims(&input, &claims, &ReproveOptions::default()).unwrap();
    assert_eq!(out.results.len(), claims.len());
    assert_eq!(out.results[0].answer, ReproveAnswer::Confirmed);
    assert_eq!(out.results[1].answer, ReproveAnswer::Contradicted);
    assert!(out.results.iter().all(|r| r.fault.is_none() && r.searched));
    // The answers name the input they hold for.
    assert_eq!(out.input_digest, standings_clinch::input_digest(&input));

    // A contradiction comes with the whole completion: every game that was still to play, with its result. Put
    // through the seeding code here, it is what it was found as. `finished` gives the season it ends, and whether
    // the team won every game it had left.
    let season = Season::from_input("2021w18", &input).unwrap();
    let finished = |result: &standings_clinch::ReproveResult| {
        let completion = result.results.as_ref().expect("a contradiction has its completion");
        let team = season.idx.team_index[&result.team];
        let mut state = season.baseline.clone();
        let mut won_out = true;
        for one in completion {
            let g = season.idx.game_index[&one.game];
            let (outcome, winner) = match one.result {
                GameResult::Home => (Outcome::HomeWin, Some(season.idx.home[g])),
                GameResult::Away => (Outcome::AwayWin, Some(season.idx.away[g])),
                GameResult::Tie => (Outcome::Tie, None),
            };
            won_out &= (season.idx.home[g] != team && season.idx.away[g] != team) || winner == Some(team);
            state.apply(&season.idx, g, outcome, None);
        }
        assert_eq!(completion.len(), season.open_games().len());
        assert!(!state.result.contains(&Outcome::Unplayed), "every open game has a result");
        (state, team, won_out)
    };
    let (state, lac, _) = finished(&out.results[1]);
    assert!(verify_completion(&season.idx, &state, season.rules, lac, ClinchTarget::Playoffs, true, false, None), "the Chargers are in");

    // A team that is alive and does not control its destiny: the claim that it does is contradicted by a
    // completion in which it wins every game it has left and misses.
    let statuses = compute_clinch(&input, &ClinchOptions { destiny: true, workers: 2, ..ClinchOptions::default() }).unwrap().statuses;
    let not_its_own = statuses.iter().find(|s| s.target == ClinchTarget::Playoffs && s.controls_destiny == Some(false)).expect("a team that needs help");
    let controls = ReproveClaim { team: not_its_own.team.clone(), target: ClinchTarget::Playoffs, question: Some(ClinchQuestion::ControlsDestiny), conditions: None };
    let out = reprove_claims(&input, &[controls], &ReproveOptions::default()).unwrap();
    assert_eq!(out.results[0].answer, ReproveAnswer::Contradicted, "{:?}", out.results[0].fault);
    let (state, team, won_out) = finished(&out.results[0]);
    assert!(won_out && verify_completion(&season.idx, &state, season.rules, team, ClinchTarget::Playoffs, false, false, None));

    // The Chargers control their destiny: a win at Las Vegas puts them in. The claim with a condition on that game
    // is asked with the win alone where the condition leaves it, and where the condition has them lose there is no
    // completion in which they win out, so nothing contradicts the claim.
    let at_las_vegas = input.games.iter().find(|g| g.week == Some(18) && g.home == "nfl-lv" && g.away == "nfl-lac").unwrap().id.clone();
    let chargers_control = |results: Vec<GameResult>| ReproveClaim {
        team: "nfl-lac".to_string(),
        target: ClinchTarget::Playoffs,
        question: Some(ClinchQuestion::ControlsDestiny),
        conditions: Some(vec![ReproveGameCondition { game: at_las_vegas.clone(), results }]),
    };
    let claims = [chargers_control(vec![GameResult::Home]), chargers_control(vec![GameResult::Away, GameResult::Tie])];
    let out = reprove_claims(&input, &claims, &ReproveOptions::default()).unwrap();
    assert!(out.results.iter().all(|r| r.answer == ReproveAnswer::Confirmed && r.fault.is_none()), "{:?}", out.results);

    let no_time = ReproveOptions { search_time_limit: Some(Duration::ZERO), total_time_limit: Some(Duration::ZERO) };
    let out = reprove_claims(&input, &claims, &no_time).unwrap();
    assert_eq!(out.results.len(), claims.len());
    assert!(out.results.iter().all(|r| r.answer == ReproveAnswer::Undecided), "{:?}", out.results);
    // And it says that it is undecided for want of time: the claim has not had its search.
    assert!(out.results.iter().all(|r| !r.searched));
    // A claim that is answered counts as searched, whatever time the run had left for it.
    let short = ReproveOptions { search_time_limit: Some(Duration::from_secs(3600)), total_time_limit: Some(Duration::from_secs(60)) };
    let out = reprove_claims(&input, &[eliminated("nfl-nyg")], &short).unwrap();
    assert!(out.results[0].answer == ReproveAnswer::Confirmed && out.results[0].searched);

    // A claim that names a game twice can stand for no results at all, which nothing contradicts. It is refused,
    // as is a condition without a result.
    let game = input.games.iter().find(|g| g.week == Some(18) && g.home == "nfl-jax").unwrap().id.clone();
    let with = |conditions: Vec<ReproveGameCondition>| ReproveClaim { conditions: Some(conditions), ..eliminated("nfl-lac") };
    let condition = |results: Vec<GameResult>| ReproveGameCondition { game: game.clone(), results };
    let once = reprove_claims(&input, &[with(vec![condition(vec![GameResult::Home])])], &ReproveOptions::default()).unwrap();
    assert_eq!(once.results[0].answer, ReproveAnswer::Contradicted);
    // The completion lies inside the claim's condition.
    let named = once.results[0].results.as_ref().unwrap().iter().find(|one| one.game == game).unwrap();
    assert!(matches!(named.result, GameResult::Home));
    let (state, lac, _) = finished(&once.results[0]);
    assert!(verify_completion(&season.idx, &state, season.rules, lac, ClinchTarget::Playoffs, true, false, None));
    let twice = [with(vec![condition(vec![GameResult::Home]), condition(vec![GameResult::Away])])];
    assert!(reprove_claims(&input, &twice, &ReproveOptions::default()).unwrap_err().0.contains("twice"));
    let no_result = [with(vec![condition(Vec::new())])];
    assert!(reprove_claims(&input, &no_result, &ReproveOptions::default()).unwrap_err().0.contains("no result"));
}

/// An earlier output is used only with the input it was made from. Codex's pair: the season with a three-club
/// wild-card tie and its decider open, and the same season with one earlier result reversed (T wins at N1 in week 1
/// where it lost). In the first season a tie in the decider eliminates T; in the second T is in with it. The first
/// season's output, handed over with the second season's input, was once taken for a run of that input, since the
/// input it came with fits the current one. An output names the input it was made from, so it is refused, and the
/// lists are those of a run that started from nothing.
#[test]
fn an_earlier_output_is_used_only_with_the_input_it_was_made_from() {
    let old = read_input(&input_path("wildcard-three-clubs-sweep-open-decider").unwrap()).unwrap();
    let mut new = old.clone();
    let game = new.games.iter_mut().find(|g| g.id == "g1").unwrap();
    assert_eq!((game.home.as_str(), game.away.as_str(), game.home_score, game.away_score), ("N1", "T", Some(7), Some(0)));
    (game.home_score, game.away_score) = (game.away_score, game.home_score);

    let run = |input: &StandingsInput, earlier: Option<Vec<EarlierScenarios>>| {
        let out = compute_scenarios(input, &ScenarioOptions { earlier, workers: 2, ..ScenarioOptions::default() }).unwrap();
        assert!(out.faults.is_empty(), "{:?}", out.faults);
        out
    };
    let lists = |out: &ScenariosOutput| -> Vec<Value> { out.scenarios.iter().map(|l| json!([l.team, l.target, l.outcome, l.complete, l.alternatives])).collect() };
    let (first, fresh) = (run(&old, None), run(&new, None));
    assert_eq!(first.input_digest, standings_clinch::input_digest(&old));
    assert_ne!(first.input_digest, fresh.input_digest);
    // What the pair would do: the first season's way out of the playoffs has the tie, which is false in the second.
    let out_with_a_tie = |out: &ScenariosOutput| {
        let list = out.scenarios.iter().find(|l| l.team == "T" && l.target == ClinchTarget::Playoffs && l.outcome == standings_clinch::ScenarioOutcome::Eliminate).unwrap();
        assert!(list.complete && list.alternatives.len() == 1 && list.alternatives[0].len() == 1, "{:?}", list.alternatives);
        list.alternatives[0][0].results.iter().any(|result| matches!(result, GameResult::Tie))
    };
    assert!(out_with_a_tie(&first) && !out_with_a_tie(&fresh));

    let handed = |input: &StandingsInput, output: &ScenariosOutput| Some(vec![EarlierScenarios { id: Some("before".to_string()), input: input.clone(), output: output.clone() }]);
    // With its own input the output is used.
    let own = run(&old, handed(&old, &first));
    let report = &own.earlier.as_ref().unwrap()[0];
    assert!(report.used && report.ways > 0, "{report:?}");
    assert_eq!(lists(&own), lists(&first));
    // With the other season's input it is refused, either way round, and nothing of it is in the lists.
    for (input, output, expected) in [(&new, &first, &fresh), (&old, &fresh, &first)] {
        let out = run(input, handed(input, output));
        let report = &out.earlier.as_ref().unwrap()[0];
        assert!(!report.used && report.ways == 0 && report.reason.as_deref().is_some_and(|why| why.contains("not made from the input")), "{report:?}");
        assert_eq!(lists(&out), lists(expected));
    }
    // An output that does not say what it was made from is refused as well: so reads one written before outputs
    // said so.
    let mut text = serde_json::to_value(&first).unwrap();
    assert!(text.as_object_mut().unwrap().remove("input_digest").is_some());
    let silent: ScenariosOutput = serde_json::from_value(text).unwrap();
    let out = run(&old, handed(&old, &silent));
    let report = &out.earlier.as_ref().unwrap()[0];
    assert!(!report.used && report.reason.as_deref().is_some_and(|why| why.contains("does not say which input")), "{report:?}");

    // An output made with the solver is not taken by a run without one, nor the other way round: to the carry
    // they are two engines.
    let mut of_the_other = first.clone();
    of_the_other.solver = !first.solver;
    assert_eq!(first.solver, standings_clinch::solver_available());
    let out = run(&old, handed(&old, &of_the_other));
    let report = &out.earlier.as_ref().unwrap()[0];
    assert!(!report.used && report.reason.as_deref().is_some_and(|why| why.contains("the solver, and this run has")), "{report:?}");
    assert_eq!(lists(&out), lists(&first));

    // The gate holds an output it is given to check against its season in the same way.
    let (old_season, new_season) = (Season::from_input("old", &old).unwrap(), Season::from_input("new", &new).unwrap());
    let saved = serde_json::to_value(&first).unwrap();
    assert!(old_season.made(&saved).is_ok());
    assert!(new_season.made(&saved).is_err_and(|why| why.contains("not made from this season's input")));
    assert!(old_season.made(&serde_json::to_value(&silent).unwrap()).is_err_and(|why| why.contains("does not say which input")));
}

/// Ways are carried from a run before a game was played into a run after it. The lists that start from carried
/// ways are the lists of a run that carried nothing, and the checker finds nothing against them.
#[test]
fn ways_carried_past_a_played_game_give_the_same_lists() {
    let before = read_input(&input_path("2021w18").unwrap()).unwrap();
    let run = |input: &StandingsInput, earlier: Option<Vec<EarlierScenarios>>| {
        let out = compute_scenarios(
            input,
            &ScenarioOptions {
                teams: Some(vec!["nfl-pit".to_string(), "nfl-lac".to_string(), "nfl-no".to_string()]),
                earlier,
                total_time_limit: Some(Duration::from_secs(120)),
                started_at: Some(Instant::now()),
                workers: 2,
                ..ScenarioOptions::default()
            },
        )
        .unwrap();
        assert!(out.faults.is_empty(), "{:?}", out.faults);
        assert!(out.scenarios.iter().all(|list| list.complete), "every list is complete");
        out
    };
    let first = run(&before, None);

    // Jacksonville beats Indianapolis.
    let mut after = before.clone();
    let game = after.games.iter_mut().find(|g| g.week == Some(18) && g.home == "nfl-jax").unwrap();
    game.status = GameStatus::Final;
    game.home_score = Some(26);
    game.away_score = Some(11);
    let earlier = EarlierScenarios { id: Some("before".to_string()), input: before.clone(), output: first.clone() };
    let carried = run(&after, Some(vec![earlier]));
    let fresh = run(&after, None);

    let report = &carried.earlier.as_ref().unwrap()[0];
    assert!(report.used && report.ways > 0, "{report:?}");
    // Pittsburgh's ways into the playoffs all need this result, so its list is one that starts from carried ways.
    let pit = carried
        .scenarios
        .iter()
        .find(|l| l.team == "nfl-pit" && l.target == ClinchTarget::Playoffs && l.outcome == standings_clinch::ScenarioOutcome::Clinch)
        .unwrap();
    assert!(pit.earlier_ways.is_some_and(|n| n > 0), "Pittsburgh's list started from carried ways: {:?}", pit.earlier_ways);

    // The same lists, as sets of results.
    let season = Season::from_input("2021w18 after one game", &after).unwrap();
    let cubes = |list: &Scenario| -> Vec<Vec<u8>> {
        let ways = serde_json::to_value(&list.alternatives).unwrap();
        ways.as_array()
            .unwrap()
            .iter()
            .map(|way| {
                let mut cube = vec![MASK_ANY; season.week.len()];
                for condition in way.as_array().unwrap() {
                    let game = condition["game"].as_str().unwrap();
                    let v = season.week.iter().position(|&g| season.idx.game_ids[g] == game).unwrap();
                    cube[v] = mask(&condition["results"]);
                }
                cube
            })
            .collect()
    };
    assert_eq!(carried.scenarios.len(), fresh.scenarios.len());
    for (a, b) in carried.scenarios.iter().zip(&fresh.scenarios) {
        assert_eq!((&a.team, a.target, a.outcome), (&b.team, b.target, b.outcome));
        let (ways_a, ways_b) = (cubes(a), cubes(b));
        assert!(all_inside(&ways_a, &ways_b) && all_inside(&ways_b, &ways_a), "{} {:?} {:?}", a.team, a.target, a.outcome);
    }
    let checked = check_output(&season, &serde_json::to_value(&carried).unwrap(), &CheckOptions { max_ways: 0, max_probes: 0, seed: 1, team: None, every_pair: true })
        .unwrap();
    assert!(checked.lists > 0 && !checked.failed(), "{:?}", checked.findings);
}

/// A list that is stopped before it starts keeps what it was given: the ways of an earlier run, and the ways it
/// borrows from the stronger target. In 2022 week 17 what puts Carolina out of the playoffs puts it out of its
/// division's title too, so a division list with no time for a question still holds those ways.
#[test]
fn a_list_stopped_before_it_starts_keeps_what_it_borrows() {
    let input = read_input(&input_path("2022w17").unwrap()).unwrap();
    let run = |earlier: Option<Vec<EarlierScenarios>>, stopped: bool| {
        let options = ScenarioOptions {
            teams: Some(vec!["nfl-car".to_string()]),
            earlier,
            total_time_limit: Some(Duration::from_secs(120)),
            started_at: Some(Instant::now()),
            workers: 1,
            ..ScenarioOptions::default()
        };
        let options = if stopped { stopped_at_once(&input, options) } else { options };
        let out = compute_scenarios(&input, &options).unwrap();
        assert!(out.faults.is_empty(), "{:?}", out.faults);
        out
    };
    // The ways of a list as sets of a game and its results, from whichever side a condition is told.
    let ways = |out: &ScenariosOutput, target: ClinchTarget| -> Option<Vec<Vec<(String, u8)>>> {
        let list = out.scenarios.iter().find(|l| l.target == target && l.outcome == standings_clinch::ScenarioOutcome::Eliminate)?;
        let ways = serde_json::to_value(&list.alternatives).unwrap();
        let mut ways: Vec<Vec<(String, u8)>> = ways
            .as_array()
            .unwrap()
            .iter()
            .map(|way| {
                let mut conditions: Vec<(String, u8)> =
                    way.as_array().unwrap().iter().map(|c| (c["game"].as_str().unwrap().to_string(), mask(&c["results"]))).collect();
                conditions.sort();
                conditions
            })
            .collect();
        ways.sort();
        Some(ways)
    };

    // An earlier run that holds the playoff list only.
    let mut first = run(None, false);
    first.scenarios.retain(|l| l.target == ClinchTarget::Playoffs && l.outcome == standings_clinch::ScenarioOutcome::Eliminate);
    let playoffs = ways(&first, ClinchTarget::Playoffs).unwrap();
    assert!(!playoffs.is_empty(), "Carolina can be put out of the playoffs this week");

    let earlier = EarlierScenarios { id: Some("playoffs only".to_string()), input: input.clone(), output: first };
    let stopped = run(Some(vec![earlier]), true);
    assert!(stopped.scenarios.iter().all(|l| !l.complete), "no list had time for a question");
    assert_eq!(ways(&stopped, ClinchTarget::Playoffs).unwrap(), playoffs, "the playoff list keeps the earlier run's ways");
    let division = ways(&stopped, ClinchTarget::Division).expect("Carolina's division title is open");
    for way in &playoffs {
        assert!(division.contains(way), "the division list holds the borrowed way {way:?}: {division:?}");
    }
}

/// A panic in the work on one list is a fault of that list alone: the run names it and does not write the list,
/// and every other list is what it is in a run without the panic. In 2022 week 17 Carolina has both playoff lists
/// and a division elimination list, which starts from the ways out of the playoffs. The work on that list of ways
/// out of the playoffs panics: the playoff list beside it and the division list that waited for it are as they
/// were. The same holds for the statuses of one team: they are left open, and the other teams' are as they were.
#[test]
fn a_panic_in_one_list_is_a_fault_of_that_list() {
    use standings_clinch::ScenarioOutcome::{Clinch, Eliminate};
    let input = read_input(&input_path("2022w17").unwrap()).unwrap();
    let run = |panic_for_test: Option<(String, ClinchTarget, standings_clinch::ScenarioOutcome)>| {
        let options = ScenarioOptions { total_time_limit: Some(Duration::from_secs(120)), workers: 2, panic_for_test, ..ScenarioOptions::default() };
        compute_scenarios(&input, &options).unwrap()
    };
    let whole = run(None);
    assert!(whole.faults.is_empty(), "{:?}", whole.faults);
    let hit = run(Some(("nfl-car".to_string(), ClinchTarget::Playoffs, Eliminate)));
    let lost = |l: &Scenario| l.team == "nfl-car" && l.target == ClinchTarget::Playoffs && l.outcome == Eliminate;
    assert_eq!(whole.scenarios.iter().filter(|l| lost(l)).count(), 1);
    assert_eq!(hit.faults, ["nfl-car Playoffs Eliminate: the work on the list panicked: a test asked for it"]);
    let rest: Vec<&Scenario> = whole.scenarios.iter().filter(|l| !lost(l)).collect();
    assert_eq!(hit.scenarios.len(), rest.len());
    for (ours, theirs) in hit.scenarios.iter().zip(rest) {
        assert_eq!((&ours.team, ours.target, ours.outcome, ours.complete), (&theirs.team, theirs.target, theirs.outcome, theirs.complete));
        assert_eq!(serde_json::to_value(&ours.alternatives).unwrap(), serde_json::to_value(&theirs.alternatives).unwrap(), "{} {:?}", ours.team, ours.target);
    }
    let of_carolina = |target: ClinchTarget, outcome: standings_clinch::ScenarioOutcome| hit.scenarios.iter().find(|l| l.team == "nfl-car" && l.target == target && l.outcome == outcome);
    assert!(of_carolina(ClinchTarget::Playoffs, Clinch).is_some(), "the other playoff list is written");
    assert!(of_carolina(ClinchTarget::Division, Eliminate).is_some_and(|l| l.complete && !l.alternatives.is_empty()), "the list that waited for the lost one is written");

    let statuses = |panic_for_test: Option<String>| compute_clinch(&input, &ClinchOptions { destiny: true, workers: 2, panic_for_test, ..ClinchOptions::default() }).unwrap();
    let (whole, hit) = (statuses(None), statuses(Some("nfl-car".to_string())));
    assert!(whole.faults.is_empty() && hit.faults.len() == 1 && hit.faults[0].contains("nfl-car") && hit.faults[0].contains("panicked"), "{:?}", hit.faults);
    assert_eq!(whole.statuses.len(), hit.statuses.len());
    for (ours, theirs) in hit.statuses.iter().zip(&whole.statuses) {
        if ours.team == "nfl-car" {
            assert!(ours.status == standings_clinch::ClinchState::Alive && ours.timed_out && ours.controls_destiny.is_none());
        } else {
            assert_eq!(serde_json::to_value(ours).unwrap(), serde_json::to_value(theirs).unwrap());
        }
    }
}

/// A status run counts its time from where its caller says it began, as a run of the lists does: a command reads
/// its input before it calls, and the time it was given is for all of it. A run whose caller began longer ago than
/// the time it has puts no question.
#[test]
fn a_status_run_counts_its_time_from_where_its_caller_began() {
    let input = read_input(&input_path("2022w17").unwrap()).unwrap();
    let limit = Duration::from_secs(30);
    let began = Instant::now();
    let statuses = |started_at: Option<Instant>| {
        compute_clinch(&input, &ClinchOptions { total_time_limit: Some(limit), started_at, workers: 2, ..ClinchOptions::default() }).unwrap().statuses
    };
    let in_time = statuses(Some(began));
    assert!(in_time.iter().all(|status| !status.timed_out) && in_time.iter().any(|status| status.status != standings_clinch::ClinchState::Alive));
    let late = statuses(Some(began.checked_sub(limit).expect("the clock has run for half a minute")));
    assert_eq!(late.len(), in_time.len());
    assert!(late.iter().all(|status| status.timed_out && status.status == standings_clinch::ClinchState::Alive), "a question was put after the stop");
}

/// A way that a list holds as impossible and a combination of results that it finds possible inside that way
/// contradict each other, whichever of the two comes first. Here the way comes first: an earlier output claims that
/// Pittsburgh is out of the playoffs of 2021 if it wins in week 18, which is false. The list finds a completion in
/// which Pittsburgh wins and gets in. It is not written, and the run reports the fault.
#[test]
fn a_counterexample_inside_a_kept_way_is_a_fault() {
    let input = read_input(&input_path("2021w18").unwrap()).unwrap();
    let options = |earlier: Option<Vec<EarlierScenarios>>| ScenarioOptions {
        statuses: Some(Vec::new()),
        teams: Some(vec!["nfl-pit".to_string()]),
        earlier,
        total_time_limit: Some(Duration::from_secs(120)),
        started_at: Some(Instant::now()),
        workers: 1,
        ..ScenarioOptions::default()
    };
    let is_the_list = |l: &Scenario| l.target == ClinchTarget::Playoffs && l.outcome == standings_clinch::ScenarioOutcome::Eliminate;
    let mut first = compute_scenarios(&input, &options(None)).unwrap();
    assert!(first.faults.is_empty(), "{:?}", first.faults);
    first.scenarios.retain(is_the_list);

    // The false claim, as a way of that list in an earlier output of this engine.
    let own = input.games.iter().find(|g| g.week == Some(18) && (g.home == "nfl-pit" || g.away == "nfl-pit")).unwrap();
    let win = if own.home == "nfl-pit" { "home" } else { "away" };
    let mut list = serde_json::to_value(&first.scenarios[0]).unwrap();
    list["alternatives"] = json!([[{"game": own.id, "team": "nfl-pit", "result": "win", "results": [win]}]]);
    list["complete"] = json!(false);
    first.scenarios = vec![serde_json::from_value(list).unwrap()];
    let earlier = EarlierScenarios { id: Some("false claim".to_string()), input: input.clone(), output: first };

    let out = compute_scenarios(&input, &options(Some(vec![earlier]))).unwrap();
    assert!(!out.scenarios.iter().any(is_the_list), "the list is not written");
    assert!(out.faults.iter().any(|f| f.contains("nfl-pit") && f.contains("found possible")), "{:?}", out.faults);
}

/// The engine writes plain ways only and reads no others. A condition that counts wins over several games, as the
/// engine before the rebuild wrote them, is refused where a list of an earlier output is read and where a claim to
/// prove again is read. It is refused as well when it has the fields of a plain condition beside its own: read as a
/// plain one it would say less than it means.
#[test]
fn a_condition_that_counts_wins_is_not_read() {
    let counts_wins = json!({"kind": "at_least", "min_half_wins": 3, "games": [
        {"game": "g1", "results": ["home"], "team": "a", "result": "win"},
        {"game": "g2", "results": ["away"], "team": "b", "result": "win"},
    ]});
    let plain = json!({"game": "g1", "results": ["home"], "team": "a", "result": "win"});
    let list = |condition: &Value| json!({"team": "a", "target": "playoffs", "outcome": "eliminate", "complete": true, "alternatives": [[condition]]});
    assert!(serde_json::from_value::<Scenario>(list(&plain)).is_ok());
    assert!(serde_json::from_value::<Scenario>(list(&counts_wins)).is_err());
    let claim = |condition: &Value| json!({"team": "a", "target": "playoffs", "question": "eliminated", "conditions": [condition]});
    assert!(serde_json::from_value::<ReproveClaim>(claim(&plain)).is_ok());
    assert!(serde_json::from_value::<ReproveClaim>(claim(&counts_wins)).is_err());

    // Both forms in one object, and each field of the other form on its own.
    let mut both = counts_wins.clone();
    for (field, value) in plain.as_object().unwrap() {
        both[field.as_str()] = value.clone();
    }
    assert!(serde_json::from_value::<Scenario>(list(&both)).is_err());
    assert!(serde_json::from_value::<ReproveClaim>(claim(&both)).is_err());
    for field in ["kind", "min_half_wins", "games"] {
        let mut marked = plain.clone();
        marked[field] = counts_wins[field].clone();
        assert!(serde_json::from_value::<Scenario>(list(&marked)).is_err(), "a list's condition with `{field}`");
        assert!(serde_json::from_value::<ReproveClaim>(claim(&marked)).is_err(), "a claim's condition with `{field}`");
    }
}

/// A complete list of this engine is every way that cannot be widened, and the checker says so where it is not: two
/// ways that differ in one game merge into a third, and a list without it is not the full set. A list of another
/// engine is not held to that: the reference lists are trimmed.
#[test]
fn the_checker_flags_a_complete_list_that_is_not_the_full_set() {
    let season = load_season("2023w16").unwrap();
    let games: Vec<&str> = season.week.iter().map(|&g| season.idx.game_ids[g].as_str()).collect();
    let list = |ways: Value| json!({ "team": "nfl-lv", "target": "playoffs", "outcome": "eliminate", "complete": true, "alternatives": ways });
    // A condition as the engine writes it: the results of the game, and the same from the home club's side.
    let condition = |game: usize, results: &[&str]| {
        let said = match results {
            ["home"] => "win",
            ["away"] => "loss",
            ["home", "away"] => "win_or_loss",
            _ => panic!("a wording for {results:?}"),
        };
        json!({ "game": games[game], "results": results, "team": season.idx.team_ids[season.idx.home[season.week[game]]], "result": said })
    };
    // "The first game is a home win", "it is an away win and the second a home win": with a home win in the second
    // game the first may go either way, and that way is missing.
    let trimmed = json!([[condition(0, &["home"])], [condition(0, &["away"]), condition(1, &["home"])]]);
    let full = json!([
        [condition(0, &["home"])],
        [condition(0, &["home", "away"]), condition(1, &["home"])],
    ]);
    let opts = CheckOptions { max_ways: 0, max_probes: 1, seed: 1, team: None, every_pair: true };
    let check = |method: Option<&str>, ways: &Value| {
        let mut output = json!({ "games": games, "scenarios": [list(ways.clone())] });
        if let Some(method) = method {
            output["method"] = json!(method);
        }
        check_output(&season, &output, &opts).unwrap()
    };
    let report = check(Some(standings_clinch::SCENARIO_METHOD), &trimmed);
    assert_eq!(report.badly_written, 1);
    assert!(report.failed() && report.findings.iter().any(|f| f.starts_with("NOT FULL")), "{:?}", report.findings);
    assert_eq!(check(Some(standings_clinch::SCENARIO_METHOD), &full).badly_written, 0);
    assert_eq!(check(None, &trimmed).badly_written, 0);
    assert_eq!(check(Some("exact-scenarios@2"), &trimmed).badly_written, 0);

    // The same for a condition whose wording does not say what its results say, and for one that is not a plain
    // condition, even where it stands for the same results as a plain one would.
    let mut misworded = full.clone();
    misworded[0][0]["result"] = json!("loss");
    let report = check(Some(standings_clinch::SCENARIO_METHOD), &misworded);
    assert!(report.badly_written == 1 && report.findings.iter().any(|f| f.starts_with("WORDING")), "{:?}", report.findings);
    let mut grouped = full.clone();
    grouped[0][0] = json!({ "kind": "at_least", "min_half_wins": 2, "games": [full[0][0].clone()] });
    let report = check(Some(standings_clinch::SCENARIO_METHOD), &grouped);
    assert!(report.badly_written == 1 && report.findings.iter().any(|f| f.starts_with("GROUPED")), "{:?}", report.findings);
    assert_eq!(check(Some("exact-scenarios@2"), &grouped).badly_written, 0);
}

/// How a way was proven goes with the way. In 2023 week 13 Arizona's and Carolina's ways out of the playoffs rest on
/// the solver. The output says so beside each way and names the kept ways a search has to prove again; Carolina's
/// division list borrows the playoff list's way and says the same of it; and a run that starts from the first
/// run's output says of every way what the first run said. A search that looks at a kept way again does not
/// contradict it.
#[test]
fn how_a_way_was_proven_goes_with_it() {
    let input = read_input(&input_path("2023w13").unwrap()).unwrap();
    let run = |earlier: Option<Vec<EarlierScenarios>>| {
        let out = compute_scenarios(
            &input,
            &ScenarioOptions {
                teams: Some(vec!["nfl-ari".to_string(), "nfl-car".to_string()]),
                earlier,
                total_time_limit: Some(Duration::from_secs(240)),
                started_at: Some(Instant::now()),
                workers: 2,
                ..ScenarioOptions::default()
            },
        )
        .unwrap();
        assert!(out.faults.is_empty(), "{:?}", out.faults);
        out
    };
    let list = |out: &ScenariosOutput, team: &str, target: ClinchTarget| -> Scenario {
        out.scenarios
            .iter()
            .find(|l| l.team == team && l.target == target && l.outcome == standings_clinch::ScenarioOutcome::Eliminate)
            .unwrap_or_else(|| panic!("{team} has a list for {target:?}"))
            .clone()
    };
    // Each written way as its conditions' games and results, with what the output says of it.
    let flagged = |l: &Scenario| -> Vec<(Vec<(String, u8)>, bool)> {
        let ways = serde_json::to_value(&l.alternatives).unwrap();
        let mut ways: Vec<(Vec<(String, u8)>, bool)> = ways
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, way)| {
                let mut conditions: Vec<(String, u8)> =
                    way.as_array().unwrap().iter().map(|c| (c["game"].as_str().unwrap().to_string(), mask(&c["results"]))).collect();
                conditions.sort();
                (conditions, l.ways_by_solver.get(i).copied().unwrap_or(false))
            })
            .collect();
        ways.sort();
        ways
    };

    let first = run(None);
    for (team, target) in [("nfl-ari", ClinchTarget::Playoffs), ("nfl-car", ClinchTarget::Playoffs), ("nfl-car", ClinchTarget::Division)] {
        let l = list(&first, team, target);
        assert!(l.complete && l.by_solver, "{team} {target:?} is complete and rests on the solver");
        assert_eq!(l.ways_by_solver.len(), l.alternatives.len(), "{team} {target:?}: a flag beside each way");
        assert!(l.ways_by_solver.contains(&true) && !l.solver_kept.is_empty(), "{team} {target:?}");
    }
    // A list that does not rest on the solver says nothing.
    for l in first.scenarios.iter().filter(|l| !l.by_solver) {
        assert!(l.ways_by_solver.is_empty() && l.solver_kept.is_empty(), "{} {:?} {:?}", l.team, l.target, l.outcome);
    }

    // A search that looks again at the kept ways that rest on the solver confirms them or runs out of time.
    let claims: Vec<ReproveClaim> = list(&first, "nfl-ari", ClinchTarget::Playoffs)
        .solver_kept
        .iter()
        .map(|way| ReproveClaim {
            team: "nfl-ari".to_string(),
            target: ClinchTarget::Playoffs,
            question: Some(ClinchQuestion::Eliminated),
            conditions: Some(serde_json::from_value(serde_json::to_value(way).unwrap()).unwrap()),
        })
        .collect();
    let limits = ReproveOptions { search_time_limit: Some(Duration::from_secs(2)), total_time_limit: Some(Duration::from_secs(20)) };
    let again = reprove_claims(&input, &claims, &limits).unwrap();
    assert_eq!(again.results.len(), claims.len());
    assert!(again.results.iter().all(|r| r.answer != ReproveAnswer::Contradicted), "{:?}", again.results);

    // The next run starts from the first run's ways and says of each what the first run said.
    let earlier = EarlierScenarios { id: Some("first".to_string()), input: input.clone(), output: first.clone() };
    let second = run(Some(vec![earlier]));
    for (team, target) in [("nfl-ari", ClinchTarget::Playoffs), ("nfl-car", ClinchTarget::Playoffs), ("nfl-car", ClinchTarget::Division)] {
        let (before, after) = (list(&first, team, target), list(&second, team, target));
        assert!(after.earlier_ways.is_some_and(|n| n > 0), "{team} {target:?} starts from carried ways");
        assert_eq!(flagged(&after), flagged(&before), "{team} {target:?}");
    }
}

/// What an output says of how its ways were proven has to fit together, and the checker says so where it does not:
/// a list that rests on the solver without a flag beside each way or without the kept ways to prove again, a flag
/// that is not what the kept ways say, and written ways that are not what the kept ways cover.
#[test]
fn the_checker_flags_a_list_whose_flags_do_not_fit() {
    let season = load_season("2023w16").unwrap();
    let games: Vec<&str> = season.week.iter().map(|&g| season.idx.game_ids[g].as_str()).collect();
    let own = *season.week.iter().find(|&&g| season.idx.team_ids[season.idx.home[g]] == "nfl-lv" || season.idx.team_ids[season.idx.away[g]] == "nfl-lv").unwrap();
    let loss = if season.idx.team_ids[season.idx.home[own]] == "nfl-lv" { "away" } else { "home" };
    let way = json!([{ "game": season.idx.game_ids[own], "results": [loss], "team": "nfl-lv", "result": "loss" }]);
    let other = json!([{ "game": season.idx.game_ids[own], "results": ["tie"], "team": "nfl-lv", "result": "tie" }]);
    let opts = CheckOptions { max_ways: 0, max_probes: 0, seed: 1, team: None, every_pair: true };
    let misflagged = |extra: Value| {
        let mut list = json!({ "team": "nfl-lv", "target": "playoffs", "outcome": "eliminate", "complete": false, "alternatives": [way] });
        for (field, value) in extra.as_object().unwrap() {
            list[field.as_str()] = value.clone();
        }
        let output = json!({ "method": standings_clinch::SCENARIO_METHOD, "games": games, "scenarios": [list] });
        check_output(&season, &output, &opts).unwrap().badly_written
    };
    assert_eq!(misflagged(json!({})), 0);
    assert_eq!(misflagged(json!({ "by_solver": true, "ways_by_solver": [true], "solver_kept": [way] })), 0);
    assert_eq!(misflagged(json!({ "by_solver": true })), 1);
    assert_eq!(misflagged(json!({ "by_solver": true, "ways_by_solver": [true] })), 1);
    assert_eq!(misflagged(json!({ "by_solver": true, "ways_by_solver": [false], "solver_kept": [way] })), 1);
    assert_eq!(misflagged(json!({ "by_solver": true, "ways_by_solver": [true], "solver_kept": [other] })), 1);
    assert_eq!(misflagged(json!({ "ways_by_solver": [true], "solver_kept": [way] })), 1);
    // Records that cannot be read: a flag or `by_solver` that is not true or false, a kept way that names a game
    // twice.
    assert_eq!(misflagged(json!({ "by_solver": true, "ways_by_solver": ["yes"], "solver_kept": [way] })), 1);
    assert_eq!(misflagged(json!({ "by_solver": "yes", "ways_by_solver": [true], "solver_kept": [way] })), 1);
    let twice = json!([way[0], way[0]]);
    assert_eq!(misflagged(json!({ "by_solver": true, "ways_by_solver": [true], "solver_kept": [twice] })), 1);
    // With two ways: a way with its flag set shares a result with a kept way to prove again, and a way that
    // holds such a kept way has its flag set.
    let two = json!([way, other]);
    let with = |flags: Value, solver_kept: Value, search_kept: Value| {
        misflagged(json!({ "alternatives": two, "by_solver": true, "ways_by_solver": flags, "solver_kept": solver_kept, "search_kept": search_kept }))
    };
    assert_eq!(with(json!([true, false]), json!([way]), json!([other])), 0);
    // A flag is what the kept ways say: set where the ways a search proved do not cover the way, and only there.
    assert_eq!(with(json!([true, true]), json!([way]), json!([other])), 1);
    assert_eq!(with(json!([false, true]), json!([way]), json!([other])), 1);
    // The kept ways cover what the written ways cover: a way without a flag needs a way a search proved, and a
    // way with a flag is not shown on the proof of a narrower one.
    assert_eq!(with(json!([true, false]), json!([way]), json!([])), 1);
    assert_eq!(with(json!([true, true]), json!([way]), json!([])), 1);
    // And a kept way that is to be proven again is not one that a search proved.
    assert_eq!(with(json!([true, false]), json!([way, other]), json!([other])), 1);
    // A list that is not complete writes its kept ways as they are, so its kept ways to prove again are its
    // written ways with a flag. A complete list may have merged the way from the two.
    let another = *season.week.iter().find(|&&g| g != own).unwrap();
    let home = season.idx.team_ids[season.idx.home[another]].as_str();
    let and = |results: Value, result: &str| {
        json!([way[0], { "game": season.idx.game_ids[another], "results": results, "team": home, "result": result }])
    };
    let halves = json!([and(json!(["home"]), "win"), and(json!(["away", "tie"]), "loss_or_tie")]);
    let split = |complete: bool| misflagged(json!({ "complete": complete, "by_solver": true, "ways_by_solver": [true], "solver_kept": halves }));
    assert_eq!((split(false), split(true)), (1, 0));
    // A way of this engine names a game once.
    assert_eq!(misflagged(json!({ "alternatives": [twice] })), 1);
}

/// A run that is stopped at once writes what the run before it wrote. Here the earlier list was stopped too: of its
/// three ways one is proven by two narrower ways that a search proved, each of which lies inside one of the two
/// ways that rest on the solver. The next run holds all three ways and both proofs, and so does the run after it.
/// (The ways are made up for the shape; a run without time for a question does not look into them.)
#[test]
fn a_stopped_list_is_carried_as_it_was_written() {
    let input = read_input(&input_path("2021w18").unwrap()).unwrap();
    let run = |earlier: Option<Vec<EarlierScenarios>>| {
        let options = ScenarioOptions { teams: Some(vec!["nfl-pit".to_string()]), earlier, workers: 1, ..ScenarioOptions::default() };
        compute_scenarios(&input, &stopped_at_once(&input, options)).unwrap()
    };
    let is_the_list = |l: &Scenario| l.team == "nfl-pit" && l.target == ClinchTarget::Playoffs && l.outcome == standings_clinch::ScenarioOutcome::Eliminate;
    let empty = run(None);
    let at = empty.scenarios.iter().position(is_the_list).unwrap();
    assert!(!empty.scenarios[at].complete && empty.scenarios[at].alternatives.is_empty());

    // Three games of the week, told from the home club's side.
    let condition = |game: &str, results: Vec<GameResult>, result: TeamResult| GameCondition {
        game: game.to_string(),
        results,
        team: input.games.iter().find(|g| g.id == game).unwrap().home.clone(),
        result,
    };
    let (g1, g2, g3) = (empty.games[0].as_str(), empty.games[1].as_str(), empty.games[2].as_str());
    let first = || condition(g1, vec![GameResult::Home], TeamResult::Win);
    let second = || condition(g2, vec![GameResult::Home], TeamResult::Win);
    let third_home = || condition(g3, vec![GameResult::Home], TeamResult::Win);
    let third_other = || condition(g3, vec![GameResult::Away, GameResult::Tie], TeamResult::LossOrTie);
    let mut stopped = empty.clone();
    {
        let list = &mut stopped.scenarios[at];
        list.alternatives = vec![vec![first(), second()], vec![first(), third_home()], vec![second(), third_other()]];
        list.by_solver = true;
        list.ways_by_solver = vec![false, true, true];
        list.solver_kept = vec![vec![first(), third_home()], vec![second(), third_other()]];
        list.search_kept = vec![vec![first(), second(), third_home()], vec![first(), second(), third_other()]];
    }

    // Each way as its games and results, with its flag; and the kept ways, as sets.
    let ways_of = |ways: &Vec<Vec<GameCondition>>| -> Vec<Vec<(String, u8)>> {
        serde_json::to_value(ways)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|way| {
                let mut conditions: Vec<(String, u8)> =
                    way.as_array().unwrap().iter().map(|c| (c["game"].as_str().unwrap().to_string(), mask(&c["results"]))).collect();
                conditions.sort();
                conditions
            })
            .collect()
    };
    let said = |l: &Scenario| {
        let mut flagged: Vec<(Vec<(String, u8)>, bool)> = ways_of(&l.alternatives).into_iter().zip(l.ways_by_solver.iter().copied()).collect();
        flagged.sort();
        let (mut to_prove_again, mut proven) = (ways_of(&l.solver_kept), ways_of(&l.search_kept));
        to_prove_again.sort();
        proven.sort();
        (l.complete, l.by_solver, flagged, to_prove_again, proven)
    };
    let season = load_season("2021w18").unwrap();
    let mut before = stopped;
    for _ in 0..2 {
        let earlier = EarlierScenarios { id: Some("before".to_string()), input: input.clone(), output: before.clone() };
        let after = run(Some(vec![earlier]));
        assert!(after.faults.is_empty(), "{:?}", after.faults);
        assert!(after.earlier.as_ref().unwrap()[0].used, "{:?}", after.earlier);
        assert_eq!(said(&after.scenarios[at]), said(&before.scenarios[at]));
        assert_eq!(after.scenarios[at].ways_by_solver.iter().filter(|&&flag| !flag).count(), 1, "the way that was showing still is");
        let opts = CheckOptions { max_ways: 0, max_probes: 0, seed: 1, team: None, every_pair: true };
        assert_eq!(check_output(&season, &serde_json::to_value(&after).unwrap(), &opts).unwrap().badly_written, 0);
        before = after;
    }
}

/// What an earlier output says of how its ways were proven is taken through the games played since, and an
/// output whose records do not fit together is not carried at all. Pittsburgh's ways into the playoffs at the
/// start of 2021 week 18 are given records as if a search had proven each of them only where a game that none of
/// them names ends in a home win, the rest of each way being a kept way to prove again. A run that starts from
/// that output on the same input writes the same records. Once that game is a home win, nothing is left that
/// rests on the solver; once it is an away win, every way does.
#[test]
fn the_carry_takes_the_proof_records_through_a_played_game() {
    let before = read_input(&input_path("2021w18").unwrap()).unwrap();
    let run = |input: &StandingsInput, earlier: Option<Vec<EarlierScenarios>>| {
        let out = compute_scenarios(
            input,
            &ScenarioOptions {
                teams: Some(vec!["nfl-pit".to_string()]),
                earlier,
                total_time_limit: Some(Duration::from_secs(120)),
                started_at: Some(Instant::now()),
                workers: 1,
                ..ScenarioOptions::default()
            },
        )
        .unwrap();
        assert!(out.faults.is_empty(), "{:?}", out.faults);
        out
    };
    let is_the_list = |l: &Scenario| l.team == "nfl-pit" && l.target == ClinchTarget::Playoffs && l.outcome == standings_clinch::ScenarioOutcome::Clinch;
    let first = run(&before, None);
    let at = first.scenarios.iter().position(is_the_list).unwrap();
    let ways = first.scenarios[at].alternatives.clone();
    assert!(first.scenarios[at].complete && !first.scenarios[at].by_solver && !ways.is_empty());

    // A game of the week that none of the ways names, and the records.
    let other_game = first.games.iter().find(|id| !ways.iter().flatten().any(|c| c.game == **id)).unwrap().clone();
    let away = before.games.iter().find(|g| g.id == other_game).unwrap().away.clone();
    let with_the_game = |results: Vec<GameResult>, result: TeamResult| -> Vec<Vec<GameCondition>> {
        ways.iter()
            .map(|way| {
                let mut kept = way.clone();
                kept.push(GameCondition { game: other_game.clone(), results: results.clone(), team: away.clone(), result });
                kept
            })
            .collect()
    };
    let mut with_records = first.clone();
    with_records.scenarios[at].by_solver = true;
    with_records.scenarios[at].ways_by_solver = vec![true; ways.len()];
    with_records.scenarios[at].solver_kept = with_the_game(vec![GameResult::Away, GameResult::Tie], TeamResult::WinOrTie);
    with_records.scenarios[at].search_kept = with_the_game(vec![GameResult::Home], TeamResult::Loss);

    let played = |home_score: i32, away_score: i32| {
        let mut after = before.clone();
        let game = after.games.iter_mut().find(|g| g.id == other_game).unwrap();
        game.status = GameStatus::Final;
        game.home_score = Some(home_score);
        game.away_score = Some(away_score);
        after
    };
    let carried = |input: &StandingsInput, output: &ScenariosOutput| {
        let earlier = EarlierScenarios { id: Some("before".to_string()), input: before.clone(), output: output.clone() };
        let out = run(input, Some(vec![earlier]));
        let list = out.scenarios.iter().find(|l| is_the_list(l)).unwrap().clone();
        (out.earlier.unwrap().remove(0), list)
    };

    // The same input: the run holds what the earlier run held, and writes the same ways and the same records.
    let (report, list) = carried(&before, &with_records);
    assert!(report.used && list.earlier_ways == Some(2 * ways.len()) && list.complete, "{report:?}");
    let records = |l: &Scenario| {
        // Kept ways as sets: each way as its games and their results, whatever the order they are written in.
        let set = |kept: &Vec<Vec<GameCondition>>| {
            let mut kept: Vec<Vec<(String, u8)>> = serde_json::to_value(kept)
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .map(|way| {
                    let mut conditions: Vec<(String, u8)> =
                        way.as_array().unwrap().iter().map(|c| (c["game"].as_str().unwrap().to_string(), mask(&c["results"]))).collect();
                    conditions.sort();
                    conditions
                })
                .collect();
            kept.sort();
            kept
        };
        (serde_json::to_value(&l.alternatives).unwrap(), l.by_solver, l.ways_by_solver.clone(), set(&l.solver_kept), set(&l.search_kept))
    };
    assert_eq!(records(&list), records(&with_records.scenarios[at]));

    let (report, list) = carried(&played(26, 11), &with_records);
    assert!(report.used && list.earlier_ways == Some(ways.len()) && list.complete, "{report:?}");
    assert!(!list.by_solver && list.ways_by_solver.is_empty() && list.solver_kept.is_empty(), "a home win: a search proved all that is left");

    let (report, list) = carried(&played(11, 26), &with_records);
    assert!(report.used && list.earlier_ways == Some(ways.len()) && list.complete, "{report:?}");
    assert_eq!(list.ways_by_solver, vec![true; list.alternatives.len()], "an away win: every way is still to be proven again");
    assert!(list.by_solver && !list.solver_kept.is_empty());

    // Records that do not fit: every way is said to be proven by a search, and is also to be proven again.
    let mut misfit = with_records.clone();
    misfit.scenarios[at].ways_by_solver = vec![false; ways.len()];
    let (report, list) = carried(&before, &misfit);
    assert!(!report.used && report.reason.as_ref().is_some_and(|why| why.contains("cannot be read as written")), "{report:?}");
    assert!(list.earlier_ways.is_none() && !list.by_solver, "the list is the run's own");
    // A way with a flag whose kept way to prove again is narrower, with nothing proven by a search beside it: once
    // a game went against the kept way, the written way would be left without anything to prove.
    let mut narrower = with_records.clone();
    narrower.scenarios[at].search_kept.clear();
    let (report, _) = carried(&played(26, 11), &narrower);
    assert!(!report.used && report.reason.as_ref().is_some_and(|why| why.contains("not inside the kept ways")), "{report:?}");
    // An output that names a game played before its week among its games.
    let mut another_week = with_records.clone();
    another_week.games.push(before.games.iter().find(|g| g.status == GameStatus::Final).unwrap().id.clone());
    let (report, _) = carried(&before, &another_week);
    assert!(!report.used && report.reason.as_ref().is_some_and(|why| why.contains("not those of its input")), "{report:?}");
    // And a kept way that names a game twice.
    let mut twice = with_records.clone();
    let again = twice.scenarios[at].solver_kept[0][0].clone();
    twice.scenarios[at].solver_kept[0].push(again);
    let (report, _) = carried(&before, &twice);
    assert!(!report.used && report.reason.as_ref().is_some_and(|why| why.contains("twice")), "{report:?}");
}
