//! A helper that does not start. This test has a file of its own because it changes the environment of the whole
//! process, which names the Python that helpers run under.

use standings_clinch::cpsat::{notices, solver_available};
use standings_clinch::model::{IntModel, MipExpr, SolveLimits, SolveResult};

/// One solve of a small model on the calling thread's helper: its result, and why the solver could not be asked.
fn solve() -> (SolveResult, Option<String>) {
    let mut model = IntModel::new();
    let x = model.add_int_var(0, 5);
    model.add_ge(&MipExpr::var(x, 1), 4);
    let mut values = Vec::new();
    let result = model.solve(SolveLimits::default(), true, &mut values);
    (result, model.take_failure())
}

/// The solver is there and a worker's own helper does not start: that is a fault of the solve that needed it, with
/// the reason, and not a run without a solver. The other threads' helpers go on, and nothing is said of a run that
/// answers by search alone.
#[test]
fn a_helper_that_does_not_start_later_is_a_fault_of_its_solve() {
    assert!(solver_available(), "the CP-SAT helper must start (set STANDINGS_PYTHON)");
    let python = std::env::var("STANDINGS_PYTHON").ok();
    // This thread takes the helper that the question started.
    assert_eq!(solve(), (SolveResult::Feasible, None));

    // From here on no helper starts.
    // SAFETY: no other thread of this process runs while the variable is set.
    unsafe { std::env::set_var("STANDINGS_PYTHON", "no-such-python") };
    let (result, failure) = std::thread::spawn(solve).join().unwrap();
    let failure = failure.expect("a solve without a helper is a fault");
    assert_eq!(result, SolveResult::Unknown);
    assert!(failure.starts_with("the CP-SAT helper could not be started: ") && failure.contains("no-such-python"), "{failure}");

    assert!(solver_available());
    assert!(notices().is_empty(), "a run with a solver is not said to answer by search alone");
    assert_eq!(solve(), (SolveResult::Feasible, None), "the helper that runs goes on");

    // A Python that fails as it starts says why on its own error stream. The engine reads that stream: what was
    // written is in the reason, as much of it as a reason has room for, and none of it comes out on this process's
    // error stream. Here the Python that helpers ran under is sent looking for its library where there is none.
    let Some(python) = python else {
        return;
    };
    // SAFETY: as above.
    unsafe {
        std::env::set_var("STANDINGS_PYTHON", python);
        std::env::set_var("PYTHONHOME", "no-such-home");
    }
    let (result, failure) = std::thread::spawn(solve).join().unwrap();
    let failure = failure.expect("a solve without a helper is a fault");
    assert_eq!(result, SolveResult::Unknown);
    assert!(failure.starts_with("the CP-SAT helper could not be started: ") && failure.contains("(it wrote: "), "{failure}");
    assert!(failure.len() < 2400, "{} bytes", failure.len());
    assert!(notices().is_empty(), "{:?}", notices());
}
