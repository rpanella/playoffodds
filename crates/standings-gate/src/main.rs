//! gate rows [--samples N] [--seed N] [--learned] [--team ID] [--jobs N] [--fails FILE] <what>...
//! gate check [--ways N] [--probes N] [--full] [--seed N] [--team ID] [--findings FILE] <season> <scenarios-output.json>
//!
//! `<what>` is `weeks` (the benchmark weeks), `seasons` (the small hand-built seasons), `all`, the name of one of
//! them, or a path to an input file; `<season>` is one such name or path. `check` looks at 200 ways and 300 outside
//! results of each list unless told otherwise; `--full` looks at everything. A command ends with a failure status
//! when its check finds anything.

use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use std::path::Path;

use standings_gate::check::{CheckOptions, check_output};
use standings_gate::rows::{RowOptions, RowReport, row_test};
use standings_gate::{data_names, load_season, read_text};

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

const VALUE_FLAGS: [&str; 8] = ["--samples", "--seed", "--team", "--jobs", "--fails", "--ways", "--probes", "--findings"];
const PLAIN_FLAGS: [&str; 2] = ["--learned", "--full"];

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
            "seasons" => names.extend(data_names("seasons", ".input.json")),
            "all" => {
                names.extend(data_names("seasons", ".input.json"));
                names.extend(data_names("weeks", ".input.json.gz"));
            }
            other => names.push(other.to_string()),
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
                    let result = load_season(&names[i]).map(|season| row_test(&season, &opts));
                    done.lock().unwrap().push((i, result));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|(i, _)| *i);

    let mut total = RowReport::default();
    let mut fails: Vec<String> = Vec::new();
    for (i, result) in done {
        let r = result?;
        println!(
            "rows {}: lists {} samples {} counterexamples {} excluded {} undecided {}",
            names[i], r.lists, r.samples, r.counterexamples, r.excluded, r.undecided
        );
        total.lists += r.lists;
        total.samples += r.samples;
        total.counterexamples += r.counterexamples;
        total.excluded += r.excluded;
        total.undecided += r.undecided;
        fails.extend(r.fails);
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

fn check(args: &Args) -> Result<bool, String> {
    let [season, output] = args.rest.as_slice() else {
        return Err("check: name a season and a scenarios output".to_string());
    };
    let season = load_season(season)?;
    let text = read_text(Path::new(output))?;
    // The engine's output is the first line; a solver library may print after it.
    let doc: serde_json::Value =
        serde_json::from_str(text.lines().next().unwrap_or("")).map_err(|e| format!("{output}: {e}"))?;
    let full = args.has("--full");
    let opts = CheckOptions {
        max_ways: if full { 0 } else { args.number("--ways", 200) as usize },
        max_probes: if full { 0 } else { args.number("--probes", 300) as usize },
        seed: args.number("--seed", 1),
        team: args.value("--team").map(str::to_string),
    };
    let started = Instant::now();
    let r = check_output(&season, &doc, &opts)?;
    println!(
        "check {}: lists {} (complete {}) ways {} (looked at {}) FALSE lists {} ways {} | outside results {} suspect lists {} ({:.0} s)",
        season.name,
        r.lists,
        r.complete_lists,
        r.ways,
        r.ways_checked,
        r.false_lists,
        r.false_ways,
        r.probes,
        r.suspect_lists,
        started.elapsed().as_secs_f64()
    );
    match args.value("--findings") {
        Some(path) => std::fs::write(path, r.findings.join("
") + "
").map_err(|e| format!("{path}: {e}"))?,
        None => {
            for f in r.findings.iter().take(8) {
                let short: String = f.chars().take(200).collect();
                println!("  {short}");
            }
        }
    }
    Ok(!r.failed())
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = argv.first() else {
        eprintln!("usage: gate rows|check ... (see the head of crates/standings-gate/src/main.rs)");
        return ExitCode::from(2);
    };
    let result = parse(&argv[1..]).and_then(|args| match command.as_str() {
        "rows" => rows(&args),
        "check" => check(&args),
        other => Err(format!("unknown command {other}")),
    });
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("gate: {e}");
            ExitCode::from(2)
        }
    }
}
