//! A solver that cannot be asked while a model is held against the counterexamples on record. This test has a file
//! of its own because it sets up the faults of the helpers that the whole process starts (`common::misbehaving`).

#[path = "../../standings-clinch/tests/common/mod.rs"]
mod common;

use standings_clinch::ask::{Answer, AskOptions, Asker, Methods, Mode, Stop};
use standings_clinch::implicants::MASK_ANY;
use standings_clinch::model::{IntModel, MipExpr, SolveLimits, SolveResult};
use standings_core::ClinchTarget;
use standings_gate::load_season;

/// The check needs the solver for a counterexample the model has not seen. Where the helper cannot be started, that
/// is the fault it is in a turn, with the reason: the list is not written as if its model had been checked.
#[test]
fn a_solver_that_fails_in_the_check_of_the_record_is_a_fault() {
    // Before any helper starts. The first helper is as it should be; it is the one that says there is a solver.
    let faults = common::misbehaving();
    assert!(standings_clinch::solver_available(), "the CP-SAT helper must start (set STANDINGS_PYTHON)");
    // This thread takes that helper.
    let mut small = IntModel::new();
    let x = small.add_int_var(0, 1);
    small.add_ge(&MipExpr::var(x, 1), 1);
    assert_eq!(small.solve(SolveLimits::default(), true, &mut Vec::new()), SolveResult::Feasible);

    // From here on what starts as a helper says it is none, and a thread of its own has no helper yet.
    common::next_helpers(&faults, &["bad"; 8]);
    let found = std::thread::spawn(|| {
        let season = load_season("random-3").unwrap();
        let idx = &season.idx;
        let every = vec![MASK_ANY; season.week.len()];
        let mut found = Vec::new();
        for team in 0..idx.n {
            let options = AskOptions { methods: Methods::SearchOnly, ..AskOptions::default() };
            let mut asker = Asker::new(idx, &season.baseline, season.rules, team, ClinchTarget::Playoffs, false, Mode::Plain, &season.week, options);
            // A list with a counterexample on record, and then with a model.
            if !matches!(asker.ask(&every), Ok(Answer::Possible { .. })) {
                continue;
            }
            asker.add_wrong_row_for_test();
            match asker.models_hold() {
                Err(Stop::Fault(why)) => found.push(why),
                other => panic!("{}: {other:?}", idx.team_ids[team]),
            }
            // One list is enough: each start that fails takes its time.
            break;
        }
        found
    })
    .join()
    .unwrap();
    let _ = std::fs::remove_dir_all(&faults);
    assert!(!found.is_empty());
    for why in found {
        assert!(
            why.starts_with("the list's model could not be held against a counterexample on record: the CP-SAT helper could not be started: "),
            "{why}"
        );
    }
}
