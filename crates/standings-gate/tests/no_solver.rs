//! The engine without its solver. Whether the solver can be used is decided once for a process, so this file is a
//! test binary of its own, with one test.

use std::time::{Duration, Instant};

use standings_clinch::ask::{Answer, AskOptions, Asker, Method, Methods, Mode, Stop};
use standings_clinch::implicants::{MASK_ANY, MASK_HOME};
use standings_clinch::{EarlierScenarios, ScenarioOptions, ScenariosOutput, compute_scenarios};
use standings_core::{ClinchTarget, Outcome, verify_completion};
use standings_gate::check::{CheckOptions, check_output};
use standings_gate::{data_names, input_path, load_season, read_input};

#[test]
fn without_the_solver_the_engine_claims_nothing_false() {
    // SAFETY: nothing else runs in this process yet, and nothing else changes the environment.
    unsafe { std::env::set_var("STANDINGS_PYTHON", "no-python-here") };
    assert!(!standings_clinch::solver_available());

    // In this season T can miss the playoffs when the home team wins the one open game. The engine once had a second
    // model that answered without the solver and called that impossible (Codex, review of phase 1 unit 1). Now the
    // searches answer, and a question that may only use the solver ends in a fault, not in an answer.
    let season = load_season("wildcard-four-clubs-two-places").unwrap();
    let idx = &season.idx;
    let team = idx.team_index["T"];
    let mut state = season.baseline.clone();
    state.apply(idx, season.week[0], Outcome::HomeWin, None);
    assert!(verify_completion(idx, &state, season.rules, team, ClinchTarget::Playoffs, false, false, None));
    let mut way = vec![MASK_ANY; season.week.len()];
    way[0] = MASK_HOME;
    let asker = |methods| {
        let options = AskOptions { methods, ..AskOptions::default() };
        Asker::new(idx, &season.baseline, season.rules, team, ClinchTarget::Playoffs, false, Mode::Plain, &season.week, options)
    };
    assert!(matches!(asker(Methods::Both).ask(&way), Ok(Answer::Possible { by: Method::Search, .. })), "T can miss the playoffs");
    assert!(matches!(asker(Methods::SolverOnly).ask(&way), Err(Stop::Fault(_))));

    // And the lists it writes for the small seasons hold up against the checker, which only searches.
    for name in data_names("seasons", ".input.json") {
        let season = load_season(&name).unwrap();
        let input = read_input(&input_path(&name).unwrap()).unwrap();
        let options = ScenarioOptions {
            total_time_limit: Some(Duration::from_secs(60)),
            started_at: Some(Instant::now()),
            workers: 2,
            ..ScenarioOptions::default()
        };
        // A list with a fault is not written, so the checker would never see it.
        let scenarios = compute_scenarios(&input, &options).unwrap();
        assert!(scenarios.faults.is_empty(), "{name}: {:?}", scenarios.faults);
        let output = serde_json::to_value(scenarios).unwrap();
        let report = check_output(&season, &output, &CheckOptions { max_ways: 0, max_probes: 0, seed: 1, team: None, every_pair: true }).unwrap();
        assert!(report.lists > 0 && !report.failed(), "{name}: {:?}", report.findings);
    }

    // A run without the solver takes nothing from an output with ways that rest on one, whatever that output says
    // of itself. One that says it had the solver is another engine to the carry; one that says it had none does not
    // say of itself what holds of it.
    let input = read_input(&input_path("wildcard-three-clubs-sweep-open-decider").unwrap()).unwrap();
    let run = |earlier: Option<Vec<EarlierScenarios>>| compute_scenarios(&input, &ScenarioOptions { earlier, workers: 1, ..ScenarioOptions::default() }).unwrap();
    let handed = |output: &ScenariosOutput| Some(vec![EarlierScenarios { id: Some("earlier".to_string()), input: input.clone(), output: output.clone() }]);
    let own = run(None);
    assert!(!own.solver && run(handed(&own)).earlier.unwrap()[0].used, "its own output is taken");
    let at = own.scenarios.iter().position(|list| !list.alternatives.is_empty()).expect("a list with a way");
    let mut with_a_solver_way = own.clone();
    with_a_solver_way.scenarios[at].by_solver = true;
    with_a_solver_way.scenarios[at].ways_by_solver = vec![true; own.scenarios[at].alternatives.len()];
    with_a_solver_way.scenarios[at].solver_kept = own.scenarios[at].alternatives.clone();
    let mut says_so = with_a_solver_way.clone();
    says_so.solver = true;
    for (output, why) in [(&with_a_solver_way, "made without the solver, and has ways that rest on one"), (&says_so, "made with the solver, and this run has none")] {
        let report = run(handed(output)).earlier.unwrap().remove(0);
        assert!(!report.used && report.reason.as_deref().is_some_and(|reason| reason.contains(why)), "{report:?}");
    }
}
