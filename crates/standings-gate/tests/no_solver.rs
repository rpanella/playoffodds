//! The engine without its solver. Whether the solver can be used is decided once for a process, so this file is a
//! test binary of its own, with one test.

use std::time::{Duration, Instant};

use standings_clinch::cegar::{CegarAnswer, SeasonCegarSolver};
use standings_clinch::implicants::{MASK_ANY, MASK_HOME};
use standings_clinch::{ScenarioOptions, compute_scenarios};
use standings_core::{ClinchTarget, Outcome, verify_completion};
use standings_gate::check::{CheckOptions, check_output};
use standings_gate::{data_names, input_path, load_season, read_input};

#[test]
fn without_the_solver_the_engine_claims_nothing_false() {
    // SAFETY: nothing else runs in this process yet, and nothing else changes the environment.
    unsafe { std::env::set_var("STANDINGS_PYTHON", "no-python-here") };
    assert!(!standings_clinch::solver_available());

    // The engine's second model had its own copy of the wrong sweep clauses and is what answers without the solver
    // (Codex, review of phase 1 unit 1): in this season T can miss the playoffs when the home team wins the one
    // open game, and the question below, which only adds a bound that this result meets, was answered "impossible".
    let season = load_season("wildcard-four-clubs-two-places").unwrap();
    let idx = &season.idx;
    let team = idx.team_index["T"];
    let mut state = season.baseline.clone();
    state.apply(idx, season.week[0], Outcome::HomeWin, None);
    assert!(verify_completion(idx, &state, season.rules, team, ClinchTarget::Playoffs, false, false, None));
    let mut solver =
        SeasonCegarSolver::new(idx, &season.baseline, season.rules, team, ClinchTarget::Playoffs, false, false, false, &season.week);
    let mut way = vec![MASK_ANY; season.week.len()];
    way[0] = MASK_HOME;
    let answer = solver.solve_cube_with_sov_bounds(&way, &[(0, true)], Some(2), None, Some(Duration::from_secs(60)));
    assert!(matches!(answer, CegarAnswer::Sat { .. }), "T can miss the playoffs");

    // And the lists it writes for the small seasons hold up against the checker, which only searches.
    for name in data_names("seasons", ".input.json") {
        let season = load_season(&name).unwrap();
        let input = read_input(&input_path(&name).unwrap()).unwrap();
        let options = ScenarioOptions {
            question_time_limit: Some(Duration::from_secs(60)),
            total_time_limit: Some(Duration::from_secs(60)),
            started_at: Some(Instant::now()),
            workers: 2,
            ..ScenarioOptions::default()
        };
        let output = serde_json::to_value(compute_scenarios(&input, &options).unwrap()).unwrap();
        let report = check_output(&season, &output, &CheckOptions { max_ways: 0, max_probes: 0, seed: 1, team: None }).unwrap();
        assert!(report.lists > 0 && !report.failed(), "{name}: {:?}", report.findings);
    }
}
