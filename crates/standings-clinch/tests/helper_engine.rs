//! A helper stops when the engine that started it is gone. This test has a file of its own because it starts itself
//! a second time, as the engine that is then killed.

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use standings_clinch::cpsat::{helper_process, solver_available};
use standings_clinch::model::{IntModel, MipExpr, SolveLimits, SolveResult};

/// An engine that is killed stops nothing itself, and its helper may be in the middle of a solve that does not look
/// at its input. The helper watches for the engine and stops when it is gone.
#[test]
fn a_helper_stops_when_its_engine_is_killed() {
    if std::env::var_os("STANDINGS_TEST_AS_ENGINE").is_some() {
        // The engine that is to be killed: it says which process its helper is and starts a solve that does not end.
        assert!(solver_available());
        let mut values = Vec::new();
        let mut small = IntModel::new();
        let x = small.add_int_var(0, 1);
        small.add_ge(&MipExpr::var(x, 1), 1);
        assert_eq!(small.solve(SolveLimits::default(), true, &mut values), SolveResult::Feasible);
        println!("helper {}", helper_process().expect("a solve leaves the thread with a helper"));
        let result = common::hard_model().solve(SolveLimits::default(), true, &mut values);
        panic!("the solve of the hard model ended: {result:?}");
    }

    assert!(solver_available(), "the CP-SAT helper must start (set STANDINGS_PYTHON)");
    let mut engine = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_helper_stops_when_its_engine_is_killed", "--nocapture"])
        .env("STANDINGS_TEST_AS_ENGINE", "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let helper: u32 = BufReader::new(engine.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix("helper ").and_then(|process| process.trim().parse().ok()))
        .expect("the engine says which process its helper is");
    // By now the helper is in the middle of the solve.
    std::thread::sleep(Duration::from_secs(2));
    assert!(common::runs(helper), "the helper runs while its engine does");
    assert!(engine.try_wait().unwrap().is_none(), "the engine is still at its solve");

    engine.kill().unwrap();
    engine.wait().unwrap();
    let patience = Instant::now() + Duration::from_secs(10);
    while common::runs(helper) && Instant::now() < patience {
        std::thread::sleep(Duration::from_millis(100));
    }
    if common::runs(helper) {
        // Not left behind: it holds the streams it was given, and whoever waits for those would wait for it.
        let stop = if cfg!(windows) { ("taskkill", vec!["/PID".to_string(), helper.to_string(), "/T".to_string(), "/F".to_string()]) } else { ("kill", vec!["-9".to_string(), helper.to_string()]) };
        let _ = Command::new(stop.0).args(stop.1).stdout(Stdio::null()).stderr(Stdio::null()).status();
        panic!("the helper went on after its engine was killed");
    }
}
