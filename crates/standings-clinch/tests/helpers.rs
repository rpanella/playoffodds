//! The solver helpers of a run. This test has a file of its own because it counts the helpers the whole process
//! has started.

use std::thread;

use standings_clinch::ask::{Answer, AskOptions, Asker, Method, Methods, Mode};
use standings_clinch::cpsat::{helpers_started, solver_available};
use standings_clinch::implicants::MASK_ANY;
use standings_clinch::scenarios::select_this_week;
use standings_clinch::standings_core::{ClinchTarget, StandingsInput, prepare_season, select_rules};
use standings_clinch::turns::Workers;

/// A run starts no more helpers than it has workers. The helper that is started to see whether the solver can be
/// used is the first to be used, whichever thread asked; and a helper belongs to a worker, so two lists that take
/// turns at one worker, each on its own thread, solve with the same helper.
#[test]
fn a_run_starts_no_more_helpers_than_it_has_workers() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../standings-gate/data/seasons/wildcard-three-clubs-sweep.input.json");
    let input: StandingsInput = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let rules = select_rules(&input.league, input.season).unwrap();
    let (idx, baseline) = prepare_season(&input, Some(rules.conferences)).unwrap();
    let (_, week_games, _) = select_this_week(&idx, &baseline).unwrap();

    // The thread that asks whether there is a solver is not one that solves.
    assert!(solver_available(), "the CP-SAT helper must start (set STANDINGS_PYTHON)");
    assert_eq!(helpers_started(), 1);

    let workers = Workers::new(1, 2);
    thread::scope(|scope| {
        for task in 0..2 {
            let (workers, idx, baseline, week_games) = (&workers, &idx, &baseline, &week_games);
            scope.spawn(move || {
                workers.run(task, || {
                    let options = AskOptions { methods: Methods::SolverOnly, ..AskOptions::default() };
                    let mut asker = Asker::new(idx, baseline, rules, task, ClinchTarget::Playoffs, task == 0, Mode::Plain, week_games, options);
                    let answer = asker.ask(&vec![MASK_ANY; week_games.len()]).unwrap();
                    assert!(matches!(answer, Answer::Possible { by: Method::Solver, .. } | Answer::Impossible { by: Method::Solver, .. }));
                })
            });
        }
    });
    assert_eq!(helpers_started(), 1, "the two lists solved with the helper that was there");
}
