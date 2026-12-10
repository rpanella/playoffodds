//! A panic is reported with its place once a program keeps places (`panics::keep_places`), as the engine's command
//! does. In a test binary of its own: the call replaces the panic hook of the whole process, and the failures of
//! other tests are printed by that hook.

use standings_clinch::standings_core::ClinchTarget;
use standings_clinch::{ClinchOptions, ScenarioOptions, ScenarioOutcome, compute_clinch, compute_scenarios, panics};
use standings_gate::{input_path, read_input};

#[test]
fn a_panic_is_reported_with_its_place() {
    panics::keep_places();
    let input = read_input(&input_path("wildcard-three-clubs-sweep-open-decider").unwrap()).unwrap();

    // Caught where it happens, the panic is a fault that names the place: of a list,
    let options = ScenarioOptions {
        workers: 2,
        panic_for_test: Some(("T".to_string(), ClinchTarget::Playoffs, ScenarioOutcome::Clinch)),
        ..ScenarioOptions::default()
    };
    let out = compute_scenarios(&input, &options).unwrap();
    assert_eq!(out.faults.len(), 1, "{:?}", out.faults);
    let fault = &out.faults[0];
    assert!(fault.starts_with("T Playoffs Clinch: the work on the list panicked at ") && fault.contains("scenarios.rs:") && fault.ends_with(": a test asked for it"), "{fault}");
    // and of a team's statuses.
    let out = compute_clinch(&input, &ClinchOptions { panic_for_test: Some("T".to_string()), ..ClinchOptions::default() }).unwrap();
    assert_eq!(out.faults.len(), 1, "{:?}", out.faults);
    let fault = &out.faults[0];
    assert!(fault.starts_with("T: the work on its statuses panicked at ") && fault.contains("scenarios.rs:") && fault.ends_with(": a test asked for it"), "{fault}");

    // The panic that ends a run is caught on another thread than the one it happened on: it goes on where its
    // thread is joined. Its place goes with it. Here two threads end in a panic, and the one that is joined is not
    // the one that panicked last.
    let line = line!() + 3;
    let panic = std::panic::catch_unwind(|| {
        std::thread::scope(|scope| {
            let first = scope.spawn(|| -> () { panic!("first") });
            while !first.is_finished() {
                std::thread::yield_now();
            }
            let second = scope.spawn(|| -> () { panic!("second") });
            while !second.is_finished() {
                std::thread::yield_now();
            }
            panics::join(first)
        })
    })
    .unwrap_err();
    assert_eq!(panics::said(&*panic), format!(" at {}:{line}: first", file!()));
    // Each panic is said once: nothing is kept of this one now, and the other thread's is not taken for it.
    assert_eq!(panics::said(&*panic), ": first");
}
