//! A helper stops as soon as its input stream ends. Here the test holds a helper's streams itself, started as the
//! engine starts one, so that nothing but the end of the stream can be what stops it: the process is never killed.

use std::io::{BufRead, BufReader, Write};
use std::process::Child;
use std::time::{Duration, Instant};

use standings_clinch::cpsat::helper_for_test;

/// Whether the process ends within the time, by itself.
fn ends_within(helper: &mut Child, time: Duration) -> bool {
    let patience = Instant::now() + time;
    while Instant::now() < patience {
        if helper.try_wait().unwrap().is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// A model that the solver does not settle in the time of a test, as the helper is sent one: four sums over
/// thirty-four yes-or-no columns, each of which has to come to exactly half of all its weights.
fn hard_model() -> String {
    let mut seed = 7u64;
    let mut weight = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % 100
    };
    let mut text = "variables{domain:[0,1]}\n".repeat(34);
    let columns: Vec<String> = (0..34).map(|column| column.to_string()).collect();
    for _ in 0..4 {
        let weights: Vec<u64> = (0..34).map(|_| weight()).collect();
        let half = weights.iter().sum::<u64>() / 2;
        let weights: Vec<String> = weights.iter().map(u64::to_string).collect();
        text.push_str(&format!("constraints{{linear{{vars:[{}]coeffs:[{}]domain:[{half},{half}]}}}}\n", columns.join(","), weights.join(",")));
    }
    text
}

/// The engine stops a helper by ending its input stream, and the stream ends by itself when the engine is gone.
/// Either way the helper stops at once: in the middle of a solve, and also while it is still starting.
#[test]
fn a_helper_stops_when_its_input_stream_ends() {
    // In the middle of a solve that has no end.
    let mut helper = helper_for_test().expect("the CP-SAT helper must start (set STANDINGS_PYTHON)");
    let mut input = helper.stdin.take().unwrap();
    let mut answers = BufReader::new(helper.stdout.take().unwrap());
    let mut ready = String::new();
    answers.read_line(&mut ready).unwrap();
    assert!(ready.starts_with("ok "), "{ready}");
    let model = hard_model();
    write!(input, "A 0 {}\n{model}S 0 1 - -\n", model.len()).unwrap();
    input.flush().unwrap();
    assert!(!ends_within(&mut helper, Duration::from_secs(2)), "the helper is at its solve");
    drop(input);
    assert!(ends_within(&mut helper, Duration::from_secs(5)), "the helper went on with its solve after its input stream ended");

    // While it starts: before it has loaded the solver and said that it is ready.
    let mut helper = helper_for_test().unwrap();
    drop(helper.stdin.take());
    assert!(ends_within(&mut helper, Duration::from_secs(20)), "a helper whose input stream ended while it started did not stop");
    let mut ready = String::new();
    BufReader::new(helper.stdout.take().unwrap()).read_line(&mut ready).unwrap();
    assert!(!ready.starts_with("E "), "{ready}");
}
