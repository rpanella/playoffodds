//! A helper that does not answer, does not read, does not start, or stops in the middle of a solve. This test has a
//! file of its own because it shortens the waits of the whole process and gives its helpers faults
//! (`common::misbehaving`).

mod common;

use std::time::{Duration, Instant};

use standings_clinch::cpsat::{notices, set_waits_for_test, solver_available};
use standings_clinch::model::{IntModel, MipExpr, SolveLimits, SolveResult};

/// One solve on a thread of its own, which starts a helper for it: the result, why the solver could not be asked,
/// the effort counted, and how long it took.
fn on_a_new_helper(model: impl FnOnce() -> IntModel + Send + 'static, limits: SolveLimits) -> (SolveResult, Option<String>, f64, Duration) {
    std::thread::spawn(move || {
        let mut model = model();
        let mut values = Vec::new();
        let started = Instant::now();
        let result = model.solve(limits, true, &mut values);
        (result, model.take_failure(), model.effort_used, started.elapsed())
    })
    .join()
    .unwrap()
}

fn small_model() -> IntModel {
    let mut small = IntModel::new();
    let x = small.add_int_var(0, 1);
    small.add_ge(&MipExpr::var(x, 1), 1);
    small
}

/// Whether the process is gone within two seconds.
fn gone(process: u32) -> bool {
    let patience = Instant::now() + Duration::from_secs(2);
    while common::runs(process) && Instant::now() < patience {
        std::thread::sleep(Duration::from_millis(50));
    }
    !common::runs(process)
}

/// A solve is waited for only so long, counted from before its request goes out and with every helper that has to
/// be started on the way. A helper that has not answered by then is stopped, all of it: where the wait ended at
/// the run's stop, the solve is cut short and that is no fault; otherwise it is a fault of the solve. A helper that
/// stops by itself in the middle of a solve is replaced once. And whatever way a solve ends, what an attempt
/// without an answer could have used of its effort is counted.
#[test]
fn a_helper_that_does_not_answer_is_given_up() {
    let faults = common::misbehaving();
    assert!(solver_available(), "the CP-SAT helper must start (set STANDINGS_PYTHON)");
    // This thread takes the helper that the question started, so that every solve below starts its own.
    let mut values = Vec::new();
    assert_eq!(small_model().solve(SolveLimits::default(), true, &mut values), SolveResult::Feasible);
    let usual = || set_waits_for_test(120.0, 120.0, 60.0, 30.0);
    // The solve may use effort without end, and no wait of this test is as long as it takes.
    let no_end = 1e9;
    let silent = "the CP-SAT helper did not answer a solve within";

    // Waited for by its effort, here three seconds whatever the effort: a fault of the solve, after one wait, with
    // the effort the attempt could have used. The Python that was solving is gone.
    set_waits_for_test(120.0, 3.0, 0.0, 30.0);
    let (result, failure, effort, took) = on_a_new_helper(common::hard_model, SolveLimits { effort: Some(no_end), seconds: None });
    assert_eq!(result, SolveResult::Unknown);
    assert!(failure.as_deref().is_some_and(|why| why.starts_with(silent)), "{failure:?}");
    assert!(took < Duration::from_secs(5), "one wait for the whole solve, and no long goodbye: {took:?}");
    assert_eq!(effort, no_end);
    assert!(gone(common::last_helper(&faults)));
    assert!(notices().is_empty(), "{:?}", notices());

    // Waited for until three seconds, which is where a stop that is five seconds away is taken to cut the solve
    // short. (The solver keeps to such a stop itself; so that it is the wait that ends first, the test takes the
    // wait back to before the stop.) The solve is cut short, which is no fault.
    set_waits_for_test(120.0, 120.0, 60.0, -2.0);
    let (result, failure, effort, took) = on_a_new_helper(common::hard_model, SolveLimits { effort: Some(no_end), seconds: Some(5.0) });
    assert_eq!((result, failure), (SolveResult::Unknown, None), "a solve cut short at the stop answers nothing, and is no fault");
    assert!(took < Duration::from_millis(4500) && effort == no_end, "{took:?}, {effort}");
    let said = notices();
    assert!(said.iter().any(|notice| notice.starts_with(silent)), "{said:?}");

    // A helper that never reads its requests, and a request far larger than a pipe holds: the engine is not held
    // up while the request is written, and the wait ends as for any helper that does not answer. Such a helper
    // does not see its input stream end either, and its Python is stopped all the same.
    let large_model = || {
        let mut model = common::hard_model();
        let column = model.add_int_var(0, 1);
        for row in 0..40_000 {
            model.add_ge(&MipExpr::var(column, 1 + row % 7), 0);
        }
        model
    };
    set_waits_for_test(120.0, 3.0, 0.0, 30.0);
    common::next_helpers(&faults, &["deaf"]);
    let (result, failure, _, took) = on_a_new_helper(large_model, SolveLimits { effort: Some(no_end), seconds: None });
    assert_eq!(result, SolveResult::Unknown);
    assert!(failure.as_deref().is_some_and(|why| why.starts_with(silent)), "{failure:?}");
    assert!(took < Duration::from_secs(6), "{took:?}");
    assert!(gone(common::last_helper(&faults)), "the Python of a helper that never reads went on after the helper was given up");

    // The same behind something that starts the Python and leaves: the process the engine started is gone long
    // before the helper is given up, and the Python is stopped with the helper all the same.
    common::next_helpers(&faults, &["detach", "deaf"]);
    let (result, failure, _, _) = on_a_new_helper(common::hard_model, SolveLimits { effort: Some(no_end), seconds: None });
    assert_eq!(result, SolveResult::Unknown);
    assert!(failure.as_deref().is_some_and(|why| why.starts_with(silent)), "{failure:?}");
    assert!(gone(common::last_helper(&faults)), "the Python that a wrapper started and left went on after the helper was given up");
    // And such a helper that does read is a helper like any other.
    common::next_helpers(&faults, &["detach"]);
    assert_eq!(on_a_new_helper(small_model, SolveLimits::default()).0, SolveResult::Feasible);

    // A helper that stops by itself when it is asked for a solve that may use six units of effort. It is replaced,
    // and the second helper runs out of the effort: no fault, and both attempts counted. (Not a helper that stops
    // by the clock, as the ones below: how long six units of effort take is the machine's, and where they take
    // less than the helper has to live, it answers and no helper is lost.)
    usual();
    common::next_helpers(&faults, &["dies asked"]);
    let (result, failure, effort, _) = on_a_new_helper(common::hard_model, SolveLimits { effort: Some(6.0), seconds: None });
    assert_eq!((result, failure), (SolveResult::Unknown, None), "the second helper ran out of the effort, which is no fault");
    let said = notices();
    assert!(effort > 11.9 && effort < 12.6, "the effort the lost attempt could have used is counted with the second's: {effort} ({said:?})");
    assert!(said.iter().any(|notice| notice.starts_with("a CP-SAT helper was replaced: ")), "{said:?}");

    // Two helpers in a row that stop in the middle of the solve: a fault, and both attempts counted with it.
    common::next_helpers(&faults, &["dies 5", "dies 5"]);
    let (result, failure, effort, _) = on_a_new_helper(common::hard_model, SolveLimits { effort: Some(no_end), seconds: None });
    assert_eq!(result, SolveResult::Unknown);
    assert!(failure.as_deref().is_some_and(|why| why.starts_with("the CP-SAT helper failed twice on one solve")), "{failure:?}");
    assert_eq!(effort, 2.0 * no_end);
    notices();

    // The same with the wait ending at the run's stop, nine seconds on: the second helper is cut short there. No
    // fault, and both attempts are counted on this way out as well.
    set_waits_for_test(120.0, 120.0, 60.0, -1.0);
    common::next_helpers(&faults, &["dies 5"]);
    let (result, failure, effort, took) = on_a_new_helper(common::hard_model, SolveLimits { effort: Some(no_end), seconds: Some(10.0) });
    assert_eq!((result, failure), (SolveResult::Unknown, None));
    assert!(effort == 2.0 * no_end && took < Duration::from_millis(10_500), "{effort}, {took:?}");
    notices();

    // A helper that stops with half a second of the wait left, where the helper that would replace it takes thirty
    // seconds to start: it is not waited for beyond the solve's wait. It was never sent the request, so the lost
    // attempt is all that is counted, and the fault says that the helper had not started.
    set_waits_for_test(120.0, 5.5, 0.0, 30.0);
    common::next_helpers(&faults, &["dies 5", "slow 30"]);
    let (result, failure, effort, took) = on_a_new_helper(common::hard_model, SolveLimits { effort: Some(no_end), seconds: None });
    assert_eq!(result, SolveResult::Unknown);
    assert!(failure.as_deref().is_some_and(|why| why.starts_with(silent)), "{failure:?}");
    assert!(failure.as_deref().is_some_and(|why| why.contains("it had not started")), "{failure:?}");
    assert!(took < Duration::from_secs(9), "the helper that replaced the lost one was waited for past the solve's wait: {took:?}");
    assert_eq!(effort, no_end);

    // And a helper that says it is none: the solve could not start its helper, which is a fault with what the
    // helper said and wrote, whatever else was left over from it. It is told from a wait that ran out when the
    // helper's word arrives.
    usual();
    common::next_helpers(&faults, &["bad"]);
    let (result, failure, effort, _) = on_a_new_helper(common::hard_model, SolveLimits { effort: Some(no_end), seconds: Some(60.0) });
    assert_eq!((result, effort), (SolveResult::Unknown, 0.0));
    let failure = failure.expect("a helper that does not start is a fault");
    assert!(failure.starts_with("the CP-SAT helper could not be started: ") && failure.contains("bad for the test (it wrote: as the test asked)"), "{failure}");

    // After all of it a solve finds a helper as usual.
    assert_eq!(on_a_new_helper(small_model, SolveLimits::default()).0, SolveResult::Feasible);
    let _ = std::fs::remove_dir_all(&faults);
}
