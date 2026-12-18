//! gate rows [--samples N] [--seed N] [--learned] [--team ID] [--jobs N] [--fails FILE] [--keep-per-list N --counterexamples FILE] <what>...
//! gate ask [--samples N] [--seed N] [--team ID] [--rounds N] [--less-used-first] [--jobs N] [--fails FILE] <what>...
//! gate check [--ways N] [--probes N] [--full] [--every-pair] [--seed N] [--team ID] [--findings FILE] <season> <scenarios-output.json>
//! gate weeks [--total-ms N] [--workers N] [--jobs N] [--from DIR] [--keep DIR] [--check] [--every-pair] [--ways N] [--probes N]
//!     [--regions N] [--points N] <week>...
//! gate regions [--regions N] [--points N] [--seed N] [--team ID] [--total-ms N] [--workers N] [--jobs N] <what>...
//! gate repeat [--total-ms N] [--workers N] [--jobs N] <week>...
//! gate resume [--stop-ms N] [--total-ms N] [--workers N] [--jobs N] [--from DIR] [--ways N] [--probes N] <week>...
//!
//! gate quick | full [--jobs N] [--workers N] [--total-ms N] [--keep DIR]
//!
//! gate input <season>
//!
//! `<what>` is `weeks` (the benchmark weeks), `quick` (the weeks in `data/quick.txt`, which the engine finishes within
//! a minute), `seasons` (the small seasons in `data/seasons`), `all`, the name of one of them, `random:<first>-<last>`
//! (random small seasons by seed, each also known as `random-<seed>`), or a path to an input file; `<season>` is one
//! such name or path. `input` prints a season's input file, which is how a random season that showed a fault is
//! stored. `check` looks at 200 ways and 300 outside
//! results of each list unless told otherwise; `--full` looks at everything. A complete list is also checked for
//! being the full set of its ways, on as many pairs of ways as the engine looks at in a run; `--every-pair` (which
//! `--full` and the full tier include) looks at every pair, which takes hours on the largest lists. A command ends
//! with a failure status when its check finds anything.
//!
//! `weeks` runs the engine (the `standings` binary beside this one) on benchmark weeks, as the site would, and
//! compares its statuses and lists with the expected data; `--check` also puts each output through the checker.
//! `--from DIR` reads `<week>.clinch.json` and `<week>.scenarios.json` from an earlier run kept with `--keep DIR`.
//!
//! `regions` is the region test: it runs the engine on a season or a week, asks it for a sample of the regions that
//! each list found possible (twelve a list unless told otherwise), and puts combinations of results inside each
//! (two hundred unless told otherwise) through the seeding code, with the later results the list accepted the
//! region with. A combination that is decided is a region that is wrong. `weeks --regions N` does the same on the
//! run it compares.
//!
//! `repeat` runs the engine twice on each week, with one worker and with several (`--workers`, four unless told
//! otherwise, never fewer than two), and compares the lists as the engine printed them: a list that is complete in
//! both runs has to be the same bytes. A list that one run did not finish is counted; its ways have to lie inside
//! the list the other run finished. A week that is expected to have lists and has none complete in both runs has
//! compared nothing and fails. Wherever the gate reads an output of the engine it reads it strictly: no field
//! twice.
//!
//! `resume` runs the engine on each week with a stop after `--stop-ms` (ten seconds unless told otherwise), then
//! again from that run's output, handed over with the input as the site hands it over, and holds the run that went
//! on against two others. Each run is handed the week's statuses, as a run on the site is. Against the stopped run: a list that was finished is written the same, and every way of
//! a list that was not is still inside that list. Against a run that was never stopped (made here, or read from
//! `--from DIR`; one that itself started from an earlier run is refused): as `repeat` compares two runs. The run
//! that went on also has to say that it started from the stopped one, to report no fault, and to pass the checker
//! as an output of `weeks --check` does, which holds what each list says of its proofs against its ways. A line
//! says how many lists the stop found unfinished, how many of those held a way, and how many of those went on: the
//! next run says it started the list from earlier ways, finished it, and wrote it as the run that was never stopped
//! wrote it, finished. Only those have shown that a list goes on from what it held, so a command that has none of
//! them in all its weeks fails: it has tested nothing of going on.
//!
//! The engine's solver runs in a helper under Python with the OR-tools version of `standings-clinch/requirements.txt`.
//! Name that Python in `STANDINGS_PYTHON` unless `python3` or `python` on the path has it. Without it the row test
//! reports every question as unanswered.
//!
//! `ask` checks the question path: on a season with few open games every answer is compared with every completion,
//! and on a week the searches and the solver are put to the same questions and must agree.
//!
//! The two tiers of the gate: `quick` is the row test with learned rows on the quick weeks, the same and the
//! question check on the small seasons and seventy random ones (of the three kinds), the question check on the
//! quick weeks, then `weeks --check --regions 12` and `repeat` on the quick weeks, and `regions` on the small and
//! the random seasons; `full` is the same on all 39 weeks, with two thousand random seasons.
//!
//! Both tiers run the row test with learned rows on real weeks: a wrong correction row shows only so, and rarely.
//! One that excluded 52 of 2.2 million samples of the 39 weeks excludes six on the quick tier's sixteen, which is
//! why the quick tier takes all of its weeks and not a few.

use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;
use standings_clinch::ask::Balance;
use standings_gate::asks::{AskCheckOptions, AskReport, ask_check};
use standings_gate::check::{CheckOptions, check_output};
use std::collections::HashMap;

use standings_gate::lists::{
    ListReport, RepeatReport, ResumeReport, compare_lists, compare_resumed, compare_runs, compare_statuses, faults_of, load_expected, strict_output,
};
use standings_gate::regions::{RegionOptions, RegionReport, check_regions};
use standings_gate::rows::{RowOptions, RowReport, replay, row_test};
use standings_gate::{data_dir, data_names, input_path, load_input, load_season, read_text};

struct Args {
    flags: Vec<String>,
    rest: Vec<String>,
}

impl Args {
    fn value(&self, name: &str) -> Option<&str> {
        self.flags.iter().position(|f| f == name).and_then(|i| self.flags.get(i + 1)).map(String::as_str)
    }

    fn number(&self, name: &str, default: u64) -> u64 {
        self.value(name).map_or(default, |v| v.parse().unwrap_or_else(|_| panic!("{name} needs a number")))
    }

    fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|f| f == name)
    }
}

const VALUE_FLAGS: [&str; 18] = [
    "--samples", "--seed", "--team", "--jobs", "--fails", "--ways", "--probes", "--findings", "--total-ms", "--workers", "--from", "--keep",
    "--keep-per-list", "--counterexamples", "--rounds", "--regions", "--points", "--stop-ms",
];
const PLAIN_FLAGS: [&str; 5] = ["--learned", "--full", "--check", "--less-used-first", "--every-pair"];

fn parse(args: &[String]) -> Result<Args, String> {
    let (mut flags, mut rest) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if VALUE_FLAGS.contains(&a.as_str()) {
            let v = args.get(i + 1).ok_or_else(|| format!("{a} needs a value"))?;
            flags.push(a.clone());
            flags.push(v.clone());
            i += 2;
        } else if PLAIN_FLAGS.contains(&a.as_str()) {
            flags.push(a.clone());
            i += 1;
        } else if a.starts_with("--") {
            return Err(format!("unknown flag {a}"));
        } else {
            rest.push(a.clone());
            i += 1;
        }
    }
    Ok(Args { flags, rest })
}

/// The names behind `weeks`, `seasons` and `all`; anything else is taken as it is.
fn expand(what: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    for w in what {
        match w.as_str() {
            "weeks" => names.extend(data_names("weeks", ".input.json.gz")),
            "quick" => {
                let text = read_text(&data_dir().join("quick.txt")).unwrap_or_default();
                names.extend(text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string));
            }
            "seasons" => names.extend(data_names("seasons", ".input.json")),
            "all" => {
                names.extend(data_names("seasons", ".input.json"));
                names.extend(data_names("weeks", ".input.json.gz"));
            }
            other => match other.strip_prefix("random:").and_then(|range| range.split_once('-')) {
                // `random:1-200`: the random small seasons with these seeds.
                Some((first, last)) => {
                    let (first, last): (u64, u64) = (first.parse().unwrap_or(1), last.parse().unwrap_or(0));
                    names.extend((first..=last).map(|seed| format!("random-{seed}")));
                }
                None => names.push(other.to_string()),
            },
        }
    }
    names
}

fn rows(args: &Args) -> Result<bool, String> {
    let names = expand(&args.rest);
    if names.is_empty() {
        return Err("rows: name weeks, seasons, all, a week, a small season or an input file".to_string());
    }
    let opts = RowOptions {
        samples: args.number("--samples", 200) as usize,
        seed: args.number("--seed", 1),
        learned: args.has("--learned"),
        team: args.value("--team").map(str::to_string),
        keep_per_list: args.number("--keep-per-list", 0) as usize,
        wrong_row: false,
    };
    let jobs = (args.number("--jobs", 4) as usize).clamp(1, names.len());
    let started = Instant::now();
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<(usize, Result<RowReport, String>)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= names.len() {
                        break;
                    }
                    let result = load_season(&names[i]).and_then(|season| {
                        let mut report = row_test(&season, &opts);
                        // Counterexamples a model is known to have excluded on this week, put to it again.
                        let known = data_dir().join("known-excluded").join(format!("{}.txt", season.name));
                        if known.exists() {
                            let again = replay(&season, &read_text(&known)?)?;
                            report.samples += again.samples;
                            report.counterexamples += again.counterexamples;
                            report.excluded += again.excluded;
                            report.undecided += again.undecided;
                            report.fails.extend(again.fails);
                        }
                        Ok(report)
                    });
                    done.lock().unwrap().push((i, result));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|(i, _)| *i);

    let mut total = RowReport::default();
    let mut fails: Vec<String> = Vec::new();
    let mut counterexamples: Vec<String> = Vec::new();
    for (i, result) in done {
        let r = result?;
        // With many seasons, a line only for those that failed.
        if names.len() <= 60 || r.failed() {
            println!(
                "rows {}: lists {} samples {} counterexamples {} excluded {} undecided {}",
                names[i], r.lists, r.samples, r.counterexamples, r.excluded, r.undecided
            );
        }
        total.lists += r.lists;
        total.samples += r.samples;
        total.counterexamples += r.counterexamples;
        total.excluded += r.excluded;
        total.undecided += r.undecided;
        fails.extend(r.fails);
        counterexamples.extend(r.counterexample_lines);
    }
    if let Some(path) = args.value("--counterexamples") {
        std::fs::write(path, counterexamples.join("\n") + "\n").map_err(|e| format!("{path}: {e}"))?;
    }
    println!(
        "rows TOTAL: lists {} samples {} counterexamples {} excluded {} undecided {} ({:.0} s)",
        total.lists,
        total.samples,
        total.counterexamples,
        total.excluded,
        total.undecided,
        started.elapsed().as_secs_f64()
    );
    match args.value("--fails") {
        Some(path) => std::fs::write(path, fails.join("\n") + "\n").map_err(|e| format!("{path}: {e}"))?,
        None => {
            for f in fails.iter().take(5) {
                let short: String = f.chars().take(160).collect();
                println!("  {short}");
            }
        }
    }
    Ok(!total.failed())
}

fn asks(args: &Args) -> Result<bool, String> {
    let names = expand(&args.rest);
    if names.is_empty() {
        return Err("ask: name weeks, seasons, a week, a small season or an input file".to_string());
    }
    let opts = AskCheckOptions {
        samples: args.number("--samples", 20) as usize,
        seed: args.number("--seed", 1),
        team: args.value("--team").map(str::to_string),
        rounds: args.number("--rounds", 2) as u32,
        balance: if args.has("--less-used-first") { Balance::LessUsedFirst } else { Balance::SolverFirst },
        wrong_row: false,
    };
    let jobs = (args.number("--jobs", 4) as usize).clamp(1, names.len());
    let started = Instant::now();
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<(usize, Result<AskReport, String>)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= names.len() {
                        break;
                    }
                    let result = load_season(&names[i]).map(|season| ask_check(&season, &opts));
                    done.lock().unwrap().push((i, result));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|(i, _)| *i);

    let mut total = AskReport::default();
    for (i, result) in done {
        let r = result?;
        if names.len() <= 60 || r.failed() {
            println!(
                "ask {}: lists {} questions {} possible {} impossible {} | compared {} second proofs {} (by a forced prover {}, without a prover {}) | both answered {} undecided {} wider ways {} | wrong {} faults {}",
                names[i], r.lists, r.questions, r.possible, r.impossible, r.compared, r.second_proofs, r.by_forced_prover, r.without_prover, r.both_answered, r.undecided, r.wider_ways, r.wrong, r.faults
            );
        }
        total.lists += r.lists;
        total.questions += r.questions;
        total.possible += r.possible;
        total.impossible += r.impossible;
        total.compared += r.compared;
        total.both_answered += r.both_answered;
        total.second_proofs += r.second_proofs;
        total.by_forced_prover += r.by_forced_prover;
        total.without_prover += r.without_prover;
        total.undecided += r.undecided;
        total.wider_ways += r.wider_ways;
        total.wrong += r.wrong;
        total.faults += r.faults;
        total.fails.extend(r.fails);
    }
    println!(
        "ask TOTAL: lists {} questions {} possible {} impossible {} | compared {} second proofs {} (by a forced prover {}, without a prover {}) | both answered {} undecided {} wider ways {} | wrong {} faults {} ({:.0} s)",
        total.lists,
        total.questions,
        total.possible,
        total.impossible,
        total.compared,
        total.second_proofs,
        total.by_forced_prover,
        total.without_prover,
        total.both_answered,
        total.undecided,
        total.wider_ways,
        total.wrong,
        total.faults,
        started.elapsed().as_secs_f64()
    );
    match args.value("--fails") {
        Some(path) => std::fs::write(path, total.fails.join("\n") + "\n").map_err(|e| format!("{path}: {e}"))?,
        None => {
            for f in total.fails.iter().take(8) {
                let short: String = f.chars().take(220).collect();
                println!("  {short}");
            }
        }
    }
    Ok(!total.failed())
}

fn check(args: &Args) -> Result<bool, String> {
    let [season, output] = args.rest.as_slice() else {
        return Err("check: name a season and a scenarios output".to_string());
    };
    let season = load_season(season)?;
    let text = read_text(Path::new(output))?;
    // The engine's output is the first line; a solver library may print after it.
    let doc: Value = strict_output(text.lines().next().unwrap_or("")).map_err(|e| format!("{output}: {e}"))?;
    season.made(&doc)?;
    let full = args.has("--full");
    let opts = CheckOptions {
        max_ways: if full { 0 } else { args.number("--ways", 200) as usize },
        max_probes: if full { 0 } else { args.number("--probes", 300) as usize },
        seed: args.number("--seed", 1),
        team: args.value("--team").map(str::to_string),
        every_pair: full || args.has("--every-pair"),
    };
    let started = Instant::now();
    let r = check_output(&season, &doc, &opts)?;
    println!(
        "check {}: lists {} (complete {}) ways {} (looked at {}) FALSE lists {} ways {} | outside results {} suspect lists {} | badly written {} ({:.0} s)",
        season.name,
        r.lists,
        r.complete_lists,
        r.ways,
        r.ways_checked,
        r.false_lists,
        r.false_ways,
        r.probes,
        r.suspect_lists,
        r.badly_written,
        started.elapsed().as_secs_f64()
    );
    match args.value("--findings") {
        Some(path) => std::fs::write(path, r.findings.join("\n") + "\n").map_err(|e| format!("{path}: {e}"))?,
        None => {
            for f in r.findings.iter().take(8) {
                let short: String = f.chars().take(200).collect();
                println!("  {short}");
            }
        }
    }
    Ok(!r.failed())
}

/// Runs the engine's command line on an input and returns its output as it was printed: the first line.
fn engine_text(command: &str, input: &str, flags: &[String]) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name(if cfg!(windows) { "standings.exe" } else { "standings" });
    let mut child = Command::new(&exe)
        .arg(command)
        .args(flags)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    child.stdin.take().unwrap().write_all(input.as_bytes()).map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("standings {command} ended with {}: {}", out.status, err.chars().take(400).collect::<String>()));
    }
    let text = String::from_utf8(out.stdout).map_err(|e| format!("standings {command}: {e}"))?;
    Ok(text.lines().next().unwrap_or("").to_string())
}

/// An output of an earlier run that `weeks --keep DIR` kept, as the engine printed it.
fn kept_text(dir: &str, name: &str, kind: &str) -> Result<String, String> {
    let path = Path::new(dir).join(format!("{name}.{kind}.json"));
    Ok(read_text(&path)?.lines().next().unwrap_or("").to_string())
}

/// Does `work` for every name, `jobs` at a time, and returns what it gave in the order of the names.
fn for_each_name<T: Send>(names: &[String], jobs: usize, work: impl Fn(&str) -> Result<T, String> + Sync) -> Vec<Result<T, String>> {
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<(usize, Result<T, String>)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..jobs.clamp(1, names.len().max(1)) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= names.len() {
                        break;
                    }
                    let result = work(&names[i]);
                    done.lock().unwrap().push((i, result));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, result)| result).collect()
}

fn region_options(args: &Args) -> RegionOptions {
    RegionOptions { points: args.number("--points", 200) as usize, seed: args.number("--seed", 1), team: args.value("--team").map(str::to_string) }
}

/// What the region test found, as the end of a line.
fn region_words(r: &RegionReport) -> String {
    format!(
        "regions {} results looked at {} possible {} wrong {} lists that do not cover the week {}{}",
        r.regions,
        r.points,
        r.possible,
        r.wrong,
        r.uncovered,
        if r.nothing_looked_at > 0 { " NOTHING LOOKED AT" } else { "" }
    )
}

fn add_regions(total: &mut RegionReport, r: &RegionReport) {
    total.lists += r.lists;
    total.regions += r.regions;
    total.points += r.points;
    total.possible += r.possible;
    total.wrong += r.wrong;
    total.uncovered += r.uncovered;
    total.nothing_looked_at += r.nothing_looked_at;
}

struct WeekResult {
    report: ListReport,
    /// The region test, where the week was run with `--regions`.
    regions: Option<RegionReport>,
    /// The scenarios output as the engine printed it, where this run made it.
    scenarios_text: Option<String>,
    false_ways: usize,
    suspects: usize,
    badly_written: usize,
    findings: Vec<String>,
    scenarios_ms: u64,
    incomplete: usize,
}

fn one_week(name: &str, args: &Args) -> Result<WeekResult, String> {
    let season = load_season(name)?;
    let expected = load_expected(&season)?;
    // Each output is held as the engine printed it, and kept that way.
    let from = |kind: &str| -> Result<Option<String>, String> { args.value("--from").map(|dir| kept_text(dir, name, kind)).transpose() };
    let input = read_text(&input_path(name)?)?;
    let clinch_text = match from("clinch")? {
        Some(text) => text,
        None => engine_text("clinch", &input, &[])?,
    };
    let (scenarios_text, made_here) = match from("scenarios")? {
        Some(text) => (text, false),
        None => {
            let mut flags =
                vec!["--workers".to_string(), args.number("--workers", 4).to_string(), "--total-ms".to_string(), args.number("--total-ms", 240_000).to_string()];
            if let Some(count) = args.value("--regions") {
                flags.extend(["--regions".to_string(), count.to_string()]);
            }
            (engine_text("scenarios", &input, &flags)?, true)
        }
    };
    let parsed = |kind: &str, text: &str| -> Result<Value, String> { strict_output(text).map_err(|e| format!("{name}: the {kind} output: {e}")) };
    let (clinch, scenarios) = (parsed("clinch", &clinch_text)?, parsed("scenarios", &scenarios_text)?);
    // Also where the run was made here: an output kept from an earlier run may be of another input by now.
    season.made(&scenarios)?;
    if let Some(dir) = args.value("--keep") {
        std::fs::create_dir_all(dir).map_err(|e| format!("{dir}: {e}"))?;
        for (kind, text) in [("clinch", &clinch_text), ("scenarios", &scenarios_text)] {
            let path = Path::new(dir).join(format!("{name}.{kind}.json"));
            std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    let mut report = ListReport::default();
    compare_statuses(&season, &expected, &clinch, &mut report)?;
    compare_lists(&season, &expected, &scenarios, &mut report)?;
    // A fault the engine reports on itself fails the week, like a mismatch.
    for (kind, doc) in [("clinch", &clinch), ("scenarios", &scenarios)] {
        for fault in faults_of(doc).map_err(|why| format!("{name}: the {kind} output: {why}"))? {
            report.mismatches.push(format!("{name}: the engine reports a fault in {kind}: {fault}"));
        }
    }
    let (mut false_ways, mut suspects, mut badly_written, mut findings) = (0, 0, 0, Vec::new());
    if args.has("--check") {
        let opts = CheckOptions {
            max_ways: args.number("--ways", 200) as usize,
            max_probes: args.number("--probes", 300) as usize,
            seed: args.number("--seed", 1),
            team: None,
            every_pair: args.has("--every-pair"),
        };
        let r = check_output(&season, &scenarios, &opts)?;
        (false_ways, suspects, badly_written, findings) = (r.false_ways, r.suspects, r.badly_written, r.findings);
    }
    let regions = match args.value("--regions") {
        Some(_) => Some(check_regions(&season, &scenarios, &region_options(args))?),
        None => None,
    };
    if let Some(r) = &regions {
        findings.extend(r.findings.iter().cloned());
    }
    let incomplete = scenarios["scenarios"].as_array().map_or(0, |l| l.iter().filter(|s| s["complete"] == false).count());
    let scenarios_ms = scenarios["runtime_ms"].as_u64().unwrap_or(0);
    Ok(WeekResult { report, regions, scenarios_text: made_here.then_some(scenarios_text), false_ways, suspects, badly_written, findings, scenarios_ms, incomplete })
}

fn weeks(args: &Args) -> Result<bool, String> {
    weeks_keeping(args, None)
}

/// `weeks`, which hands back the scenarios outputs it made, by week and as the engine printed them, where asked.
fn weeks_keeping(args: &Args, mut made: Option<&mut HashMap<String, String>>) -> Result<bool, String> {
    let names = expand(&args.rest);
    if names.is_empty() {
        return Err("weeks: name weeks or single weeks".to_string());
    }
    let done = for_each_name(&names, args.number("--jobs", 2) as usize, |name| one_week(name, args));
    let (mut total, mut false_ways, mut suspects, mut badly_written, mut incomplete) = (ListReport::default(), 0, 0, 0, 0);
    let mut regions: Option<RegionReport> = None;
    for (i, result) in done.into_iter().enumerate() {
        let mut w = result?;
        if let (Some(made), Some(text)) = (made.as_deref_mut(), w.scenarios_text.take()) {
            made.insert(names[i].clone(), text);
        }
        let r = &w.report;
        let region_part = w.regions.as_ref().map_or_else(String::new, |r| format!(" | {}", region_words(r)));
        if let Some(r) = &w.regions {
            add_regions(regions.get_or_insert_with(RegionReport::default), r);
        }
        println!(
            "weeks {}: lists {} equal {} engine-unfinished {} reference-unfinished {} both-unfinished {} | statuses {} destiny-unanswered {} | mismatches {} | false ways {} suspects {} badly written {}{region_part} | {:.0} s",
            names[i],
            r.lists,
            r.equal,
            r.engine_partial,
            r.reference_partial,
            r.both_partial,
            r.statuses,
            r.destiny_unanswered,
            r.mismatches.len(),
            w.false_ways,
            w.suspects,
            w.badly_written,
            w.scenarios_ms as f64 / 1000.0
        );
        for line in r.mismatches.iter().chain(&w.findings).take(12) {
            println!("  {}", line.chars().take(220).collect::<String>());
        }
        total.lists += r.lists;
        total.equal += r.equal;
        total.engine_partial += r.engine_partial;
        total.reference_partial += r.reference_partial;
        total.both_partial += r.both_partial;
        total.statuses += r.statuses;
        total.destiny_unanswered += r.destiny_unanswered;
        total.mismatches.extend(r.mismatches.iter().cloned());
        false_ways += w.false_ways;
        suspects += w.suspects;
        badly_written += w.badly_written;
        incomplete += w.incomplete;
    }
    let region_part = regions.as_ref().map_or_else(String::new, |r| format!(" | {}", region_words(r)));
    println!(
        "weeks TOTAL: lists {} equal {} engine-unfinished {} reference-unfinished {} both-unfinished {} (engine lists not complete: {}) | statuses {} destiny-unanswered {} | mismatches {} | false ways {} suspects {} badly written {}{region_part}",
        total.lists,
        total.equal,
        total.engine_partial,
        total.reference_partial,
        total.both_partial,
        incomplete,
        total.statuses,
        total.destiny_unanswered,
        total.mismatches.len(),
        false_ways,
        suspects,
        badly_written
    );
    Ok(!total.failed() && false_ways + suspects + badly_written == 0 && !regions.is_some_and(|r| r.failed()))
}

/// The region test on seasons and weeks: the engine is run on each, asked for a sample of its regions, and the
/// sample is looked at.
fn regions(args: &Args) -> Result<bool, String> {
    let names = expand(&args.rest);
    if names.is_empty() {
        return Err("regions: name seasons or weeks".to_string());
    }
    let one = |name: &str| -> Result<RegionReport, String> {
        let season = load_season(name)?;
        let input = serde_json::to_string(&load_input(name)?).map_err(|e| e.to_string())?;
        let flags = [
            "--workers".to_string(),
            args.number("--workers", 4).to_string(),
            "--total-ms".to_string(),
            args.number("--total-ms", 240_000).to_string(),
            "--regions".to_string(),
            args.number("--regions", 12).to_string(),
        ];
        let scenarios: Value = strict_output(&engine_text("scenarios", &input, &flags)?).map_err(|e| format!("{name}: {e}"))?;
        if let Some(fault) = faults_of(&scenarios).map_err(|why| format!("{name}: {why}"))?.first() {
            return Err(format!("{name}: the engine reports a fault: {fault}"));
        }
        check_regions(&season, &scenarios, &region_options(args))
    };
    let done = for_each_name(&names, args.number("--jobs", 2) as usize, one);
    let mut total = RegionReport::default();
    let quiet = names.len() > 40;
    let mut without_lists = 0;
    for (i, result) in done.into_iter().enumerate() {
        let r = result?;
        if r.lists == 0 {
            // Nothing is open in it, or nothing for the team that was named: there is nothing to look at.
            without_lists += 1;
            if !quiet {
                println!("regions {}: no list, left out", names[i]);
            }
        } else if !quiet || r.failed() {
            println!("regions {}: lists {} {}", names[i], r.lists, region_words(&r));
        }
        for line in r.findings.iter().take(12) {
            println!("  {}", line.chars().take(260).collect::<String>());
        }
        add_regions(&mut total, &r);
    }
    println!("regions TOTAL: lists {} {} | left out for having no list: {without_lists} of {}", total.lists, region_words(&total), names.len());
    if total.points == 0 {
        println!("regions: no combination of results was looked at in anything that was named, so nothing was tested");
        return Ok(false);
    }
    Ok(!total.failed())
}

/// The engine twice on one week, with one worker and with several, and what the two runs say of the lists. The run
/// with several workers is `several` where the caller has just made it, as the engine printed it.
fn one_repeat(name: &str, args: &Args, several: Option<&str>) -> Result<RepeatReport, String> {
    let season = load_season(name)?;
    let expected = load_expected(&season)?;
    let input = read_text(&input_path(name)?)?;
    let run = |workers: u64| {
        let flags = ["--workers".to_string(), workers.to_string(), "--total-ms".to_string(), args.number("--total-ms", 240_000).to_string()];
        engine_text("scenarios", &input, &flags)
    };
    let several = match several {
        Some(text) => text.to_string(),
        None => run(args.number("--workers", 4).max(2))?,
    };
    let one = run(1)?;
    let mut report = RepeatReport::default();
    compare_runs(&season, &expected, &one, &several, &mut report)?;
    Ok(report)
}

fn repeat(args: &Args) -> Result<bool, String> {
    repeat_with(args, None)
}

/// `repeat`, with the runs with several workers that the caller has just made, by week.
fn repeat_with(args: &Args, several: Option<&HashMap<String, String>>) -> Result<bool, String> {
    let names = expand(&args.rest);
    if names.is_empty() {
        return Err("repeat: name weeks or single weeks".to_string());
    }
    let made = |name: &str| several.and_then(|made| made.get(name)).map(String::as_str);
    let done = for_each_name(&names, args.number("--jobs", 2) as usize, |name| one_repeat(name, args, made(name)));
    let mut total = RepeatReport::default();
    for (i, result) in done.into_iter().enumerate() {
        let r = result?;
        println!(
            "repeat {}: lists {} complete in both {} the same {} | not finished with one worker {} with several {} by neither {} | differences {}",
            names[i],
            r.lists,
            r.compared,
            r.same,
            r.first_stopped,
            r.second_stopped,
            r.both_stopped,
            r.differences.len()
        );
        for line in r.differences.iter().take(12) {
            println!("  {}", line.chars().take(220).collect::<String>());
        }
        total.lists += r.lists;
        total.compared += r.compared;
        total.same += r.same;
        total.first_stopped += r.first_stopped;
        total.second_stopped += r.second_stopped;
        total.both_stopped += r.both_stopped;
        total.differences.extend(r.differences);
    }
    println!(
        "repeat TOTAL: lists {} complete in both {} the same {} | not finished with one worker {} with several {} by neither {} | differences {}",
        total.lists,
        total.compared,
        total.same,
        total.first_stopped,
        total.second_stopped,
        total.both_stopped,
        total.differences.len()
    );
    Ok(!total.failed())
}

/// One week of `resume`: the run that went on, held against the stopped run it started from and against the run
/// that was never stopped.
fn one_resume(name: &str, args: &Args) -> Result<(ResumeReport, RepeatReport), String> {
    let season = load_season(name)?;
    let expected = load_expected(&season)?;
    let input = read_text(&input_path(name)?)?;
    let total_ms = args.number("--total-ms", 240_000);
    let flags = |ms: u64| ["--workers".to_string(), args.number("--workers", 4).to_string(), "--total-ms".to_string(), ms.to_string()];
    let read = |which: &str, text: &str| strict_output(text).map_err(|e| format!("{name}: the output of the run that {which}: {e}"));

    // Each run is handed the statuses, as the site hands them to a run: a run that is stopped before it has worked
    // them out itself writes a list for every team, target and outcome, most of which the week does not have.
    let status_run = read("worked out the statuses", &engine_text("clinch", &input, &[])?)?;
    if let Some(fault) = faults_of(&status_run).map_err(|why| format!("{name}: the status run: {why}"))?.first() {
        return Err(format!("{name}: the status run reports a fault: {fault}"));
    }
    let statuses = status_run.get("statuses").filter(|statuses| statuses.is_array()).ok_or_else(|| format!("{name}: the status run has no statuses"))?.to_string();
    let body = input.trim_end().strip_suffix('}').ok_or_else(|| format!("{name}: the input is not one JSON object"))?;
    let with_statuses = format!("{body},\"clinch_statuses\":{statuses}}}");

    // The run that was never stopped. One that started from an earlier run is no such run.
    let whole = match args.value("--from") {
        Some(dir) => kept_text(dir, name, "scenarios")?,
        None => engine_text("scenarios", &with_statuses, &flags(total_ms))?,
    };
    let whole_doc = read("was never stopped", &whole)?;
    season.made(&whole_doc)?;
    if whole_doc["earlier"].as_array().is_some_and(|sources| sources.iter().any(|source| source["used"] == true)) {
        return Err(format!("{name}: the run that is to stand for one that was never stopped started from an earlier run"));
    }

    // The stopped run goes over as the site hands a run over: the input it was made from and the output as it
    // was printed, beside the input of the run that goes on.
    let stopped = engine_text("scenarios", &with_statuses, &flags(args.number("--stop-ms", 10_000)))?;
    let with_the_stopped_run = format!(
        "{body},\"clinch_statuses\":{statuses},\"earlier_scenarios\":[{{\"id\":\"stopped\",\"input\":{},\"output\":{stopped}}}]}}",
        input.trim_end()
    );
    let went_on = engine_text("scenarios", &with_the_stopped_run, &flags(total_ms))?;
    let went_on_doc = read("went on", &went_on)?;

    let mut kept = ResumeReport::default();
    compare_resumed(&season, &expected, &stopped, &went_on, &whole, &mut kept)?;
    let mut against_whole = RepeatReport::default();
    compare_runs(&season, &expected, &whole, &went_on, &mut against_whole)?;
    // A run that did not start from the stopped one has compared nothing of what this is about.
    let said = &went_on_doc["earlier"];
    if said[0]["id"] != "stopped" || said[0]["used"] != true {
        kept.differences.push(format!("{name}: the run that was to go on did not start from the stopped run: {said}"));
    }
    // What each of its lists says of its proofs has to fit its ways, and its ways have to hold: the checker.
    let opts = CheckOptions {
        max_ways: args.number("--ways", 200) as usize,
        max_probes: args.number("--probes", 300) as usize,
        seed: args.number("--seed", 1),
        team: None,
        every_pair: false,
    };
    let checked = check_output(&season, &went_on_doc, &opts)?;
    if checked.false_ways + checked.suspects + checked.badly_written > 0 {
        kept.differences.push(format!(
            "{name}: the checker on the run that went on: false ways {} suspects {} badly written {} ({})",
            checked.false_ways,
            checked.suspects,
            checked.badly_written,
            checked.findings.iter().take(3).cloned().collect::<Vec<_>>().join("; ")
        ));
    }
    Ok((kept, against_whole))
}

fn resume(args: &Args) -> Result<bool, String> {
    let names = expand(&args.rest);
    if names.is_empty() {
        return Err("resume: name weeks or single weeks".to_string());
    }
    let done = for_each_name(&names, args.number("--jobs", 2) as usize, |name| one_resume(name, args));
    let words = |kept: &ResumeReport, whole: &RepeatReport| {
        format!(
            "the stop found {} lists unfinished, {} of them with ways, {} of those went on and were finished as in the whole run | against the whole run: lists {} complete in both {} the same {} not finished by the whole run {} by the run that went on {} by neither {} | differences {}",
            kept.unfinished,
            kept.with_ways,
            kept.finished_from_ways,
            whole.lists,
            whole.compared,
            whole.same,
            whole.first_stopped,
            whole.second_stopped,
            whole.both_stopped,
            kept.differences.len() + whole.differences.len()
        )
    };
    let (mut total, mut total_whole) = (ResumeReport::default(), RepeatReport::default());
    for (i, result) in done.into_iter().enumerate() {
        let (kept, whole) = result?;
        println!("resume {}: {}", names[i], words(&kept, &whole));
        for line in kept.differences.iter().chain(&whole.differences).take(12) {
            println!("  {}", line.chars().take(220).collect::<String>());
        }
        total.unfinished += kept.unfinished;
        total.with_ways += kept.with_ways;
        total.finished_from_ways += kept.finished_from_ways;
        total.differences.extend(kept.differences);
        total_whole.lists += whole.lists;
        total_whole.compared += whole.compared;
        total_whole.same += whole.same;
        total_whole.first_stopped += whole.first_stopped;
        total_whole.second_stopped += whole.second_stopped;
        total_whole.both_stopped += whole.both_stopped;
        total_whole.differences.extend(whole.differences);
    }
    println!("resume TOTAL: {}", words(&total, &total_whole));
    if total.finished_from_ways == 0 {
        println!("  no list that the stop left with ways went on and was finished as in the whole run: nothing of going on was tested (another --stop-ms?)");
    }
    Ok(total.differences.is_empty() && !total_whole.failed() && total.finished_from_ways > 0)
}

/// A tier of the gate: the row test, the question check, then the weeks with the checker and the region test, the
/// weeks run again with one worker, and the region test on the small seasons. Each runs even when one before it
/// finds something.
fn tier(full: bool, args: &Args) -> Result<bool, String> {
    let pass = |names: &[&str]| -> Vec<String> {
        names.iter().filter_map(|n| args.value(n).map(|v| [n.to_string(), v.to_string()])).flatten().collect()
    };
    let what = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    // Always with learned rows: the corrections are rows of the model too, and a wrong one shows only so.
    let row_flags = |samples: &str| {
        let mut flags = pass(&["--jobs"]);
        flags.extend(["--samples".to_string(), samples.to_string(), "--learned".to_string()]);
        flags
    };
    // The weeks, then the small seasons, stored and random.
    let weeks_rows = rows(&Args { flags: row_flags("200"), rest: what(if full { &["weeks"] } else { &["quick"] }) })?;
    let small: [&str; 4] = if full {
        ["seasons", "random:1-600", "random:1000001-1000600", "random:2000001-2000800"]
    } else {
        ["seasons", "random:1-20", "random:1000001-1000020", "random:2000001-2000030"]
    };
    let small_rows = rows(&Args { flags: row_flags("120"), rest: what(&small) })?;
    // The question path: against every completion of the small seasons, and search against solver on the weeks.
    let ask_flags = |samples: &str| {
        let mut flags = pass(&["--jobs"]);
        flags.extend(["--samples".to_string(), samples.to_string()]);
        flags
    };
    let small_asks = asks(&Args { flags: ask_flags("20"), rest: what(&small) })?;
    let weeks_asks = asks(&Args { flags: ask_flags(if full { "6" } else { "2" }), rest: what(if full { &["weeks"] } else { &["quick"] }) })?;
    let rows_ok = weeks_rows && small_rows && small_asks && weeks_asks;
    let mut week_flags = pass(&["--jobs", "--workers", "--total-ms", "--keep"]);
    week_flags.extend(["--check".to_string(), "--regions".to_string(), "12".to_string()]);
    if full {
        week_flags.push("--every-pair".to_string());
    }
    let mut made: HashMap<String, String> = HashMap::new();
    let weeks_ok = weeks_keeping(&Args { flags: week_flags, rest: what(if full { &["weeks"] } else { &["quick"] }) }, Some(&mut made))?;
    // The runs the weeks step has just made are the runs with several workers, where it used more than one.
    let several = (args.number("--workers", 4) >= 2).then_some(&made);
    let repeat_flags = pass(&["--jobs", "--workers", "--total-ms"]);
    let repeat_ok = repeat_with(&Args { flags: repeat_flags, rest: what(if full { &["weeks"] } else { &["quick"] }) }, several)?;
    let regions_ok = regions(&Args { flags: pass(&["--jobs", "--workers", "--total-ms"]), rest: what(&small) })?;
    Ok(rows_ok && weeks_ok && repeat_ok && regions_ok)
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = argv.first() else {
        eprintln!("usage: gate rows|ask|check|weeks|repeat|resume|regions|quick|full|input ... (see the head of crates/standings-gate/src/main.rs)");
        return ExitCode::from(2);
    };
    let result = parse(&argv[1..]).and_then(|args| match command.as_str() {
        "rows" => rows(&args),
        "ask" => asks(&args),
        "check" => check(&args),
        "weeks" => weeks(&args),
        "repeat" => repeat(&args),
        "resume" => resume(&args),
        "regions" => regions(&args),
        "quick" => tier(false, &args),
        "full" => tier(true, &args),
        "input" => match args.rest.as_slice() {
            [name] => load_input(name).map(|input| {
                println!("{}", serde_json::to_string(&input).expect("an input file is plain data"));
                true
            }),
            _ => Err("input: name one season".to_string()),
        },
        other => Err(format!("unknown command {other}")),
    });
    for notice in standings_clinch::cpsat::notices() {
        eprintln!("gate: {notice}");
    }
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("gate: {e}");
            ExitCode::from(2)
        }
    }
}
