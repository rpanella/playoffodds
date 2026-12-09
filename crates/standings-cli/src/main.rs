//! Native `standings` CLI binary replacing `packages/cli/dist/standings.mjs`:
//! - `standings [--trace]`
//! - `clinch [--workers N] [--total-ms MS]`
//! - `scenarios [--workers N] [--total-ms MS] [--regions N]`
//! - `reprove`
//! - `digest`
//! - `identity`
//! Supports `--in FILE` and `--out FILE` across all subcommands; `identity` reads nothing and has `--out` alone.
//!
//! `digest` says the digest of an input as a scenarios output names the input it was made from (`input_digest`).
//! Whoever is handed an output and holds the input it should be an answer to can ask for the input's digest and
//! hold the two against each other, as the engine does with an earlier output it is handed.
//!
//! `identity` says what the outputs of this binary on this machine are made by: the engine's version, the methods
//! of the statuses and of the lists, and the OR-tools version of the solver, or that there is none. The helper
//! script and the OR-tools version it accepts are built into the binary, so the binary and this answer together
//! are everything an output depends on beside its input. Whoever keeps outputs for later runs keeps them by both.
//!
//! A command takes the flags it has and no others: a flag it does not know, a flag given twice and a flag without
//! its value are errors of the input. A run of `clinch` or `scenarios` works until it is done unless `--total-ms`
//! gives it a stop; what is not settled by then is written as far as it got and marked.

use std::ffi::c_void;
use std::fs;
use std::io::{self, Read, Write};
use std::process;
use std::ptr;
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use standings_clinch::standings_core::{InputError, StandingsInput, compute_standings};
use standings_clinch::cpsat::notices;
use standings_clinch::standings_core::STANDINGS_VERSION;
use standings_clinch::{CLINCH_METHOD, SCENARIO_METHOD, input_digest, solver_version};
use standings_clinch::{
    ClinchOptions, ClinchStatus, EarlierReport, EarlierScenarios, ReproveClaim, ReproveOptions,
    ScenarioOptions, ScenariosOutput, compute_clinch, compute_scenarios, panics, reprove_claims,
};

#[derive(Debug)]
enum CliError {
    Input(String),
    Internal(String),
}

impl From<InputError> for CliError {
    fn from(e: InputError) -> Self {
        Self::Input(e.0)
    }
}

#[derive(Deserialize)]
struct ScenariosCliInput {
    #[serde(flatten)]
    base: StandingsInput,
    #[serde(default)]
    clinch_statuses: Option<Vec<ClinchStatus>>,
    /// Each earlier run as the text it came in, read for itself (`read_earlier`).
    #[serde(default)]
    earlier_scenarios: Option<Vec<Box<serde_json::value::RawValue>>>,
}

#[derive(Deserialize)]
struct EarlierSource {
    #[serde(default)]
    id: Option<String>,
    /// The input and the output are kept as the text they came in and parsed for their own source
    /// (`load_earlier`), as those in files are: a source that cannot be read is one source that is not used, not
    /// an input that is refused. The text is kept and not a parsed value, because a parsed value has already lost
    /// what makes an output unreadable: of a field that is given twice it keeps the last.
    #[serde(default)]
    input: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    output: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    input_file: Option<String>,
    #[serde(default)]
    output_file: Option<String>,
}

#[derive(Deserialize)]
struct ReproveCliInput {
    #[serde(flatten)]
    base: StandingsInput,
    #[serde(default)]
    claims: Option<Vec<ReproveClaim>>,
    #[serde(default)]
    search_time_limit_ms: Option<u64>,
    #[serde(default)]
    total_time_limit_ms: Option<u64>,
}

#[derive(Serialize)]
struct ScenariosSummary {
    /// The digest of the input the output was made from, as the output says it (`input_digest`).
    input_digest: String,
    week: Option<i32>,
    games: usize,
    lists: usize,
    incomplete: usize,
    by_solver: usize,
    /// Whether the run had its solver, as the output says (`solver`). Whoever keeps the output without reading it
    /// has to know: an output made with the solver is not handed to a run without one, nor the other way round.
    solver: bool,
    /// The lists that are not among `lists` because the engine contradicted itself on them or the work on them
    /// panicked, each named with what went wrong, as in the output.
    faults: Vec<String>,
    runtime_ms: u64,
    earlier: Vec<EarlierReport>,
}

/// The flags of a command, each with whether a value follows it. `None`: there is no such command.
fn flags_of(command: &str) -> Option<Vec<(&'static str, bool)>> {
    let own: &[(&str, bool)] = match command {
        "standings" => &[("--trace", false)],
        "clinch" => &[("--workers", true), ("--total-ms", true)],
        "scenarios" => &[("--workers", true), ("--total-ms", true), ("--regions", true)],
        "reprove" => &[],
        "digest" => &[],
        "identity" => return Some(vec![("--out", true)]),
        _ => return None,
    };
    Some([("--in", true), ("--out", true)].into_iter().chain(own.iter().copied()).collect())
}

/// The flags a command was given. Each is one the command has, is given once, and has its value where it takes one.
struct Flags(Vec<(&'static str, Option<String>)>);

impl Flags {
    fn read(command: &str, known: &[(&'static str, bool)], args: &[String]) -> Result<Self, CliError> {
        let mut given: Vec<(&'static str, Option<String>)> = Vec::new();
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            let Some(&(name, takes_value)) = known.iter().find(|(name, _)| name == arg) else {
                let has: Vec<&str> = known.iter().map(|&(name, _)| name).collect();
                return Err(CliError::Input(format!("{command} has no flag {arg}; its flags are {}", has.join(", "))));
            };
            if given.iter().any(|&(seen, _)| seen == name) {
                return Err(CliError::Input(format!("{name} is given twice")));
            }
            let value = if takes_value {
                match rest.next() {
                    Some(value) if !value.starts_with("--") => Some(value.clone()),
                    _ => return Err(CliError::Input(format!("{name} needs a value"))),
                }
            } else {
                None
            };
            given.push((name, value));
        }
        Ok(Self(given))
    }

    fn has(&self, name: &str) -> bool {
        self.0.iter().any(|&(given, _)| given == name)
    }

    fn text(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|&&(given, _)| given == name).and_then(|(_, value)| value.as_deref())
    }

    /// The whole number a flag was given, which is at least 1. `None`: the flag was not given.
    fn count(&self, name: &str) -> Result<Option<u64>, CliError> {
        let Some(raw) = self.text(name) else {
            return Ok(None);
        };
        match raw.parse::<u64>() {
            Ok(v) if v >= 1 => Ok(Some(v)),
            _ => Err(CliError::Input(format!("{name} needs a whole number, at least 1 (got {raw})"))),
        }
    }
}

/// Redirects OS/CRT file descriptor `1` (`stdout`) — and on Windows the Win32 `STD_OUTPUT_HANDLE`
/// as well — to `NUL` / `/dev/null` while solver code runs so stray C/C++ `printf` / `std::cout`
/// output (even from a DLL linked against a separate CRT) can never corrupt JSON stdout.
struct SilenceCStdoutGuard {
    saved_fd: i32,
}

#[cfg(unix)]
unsafe extern "C" {
    // As the C library declares it, with the optional mode after the flags: the compiler refuses any other
    // declaration of a symbol the standard library uses itself.
    fn open(pathname: *const std::ffi::c_char, flags: i32, ...) -> i32;
    fn dup(oldfd: i32) -> i32;
    fn dup2(oldfd: i32, newfd: i32) -> i32;
    fn close(fd: i32) -> i32;
    fn fflush(stream: *mut c_void) -> i32;
}

#[cfg(windows)]
unsafe extern "C" {
    fn _open(filename: *const std::ffi::c_char, oflag: i32) -> i32;
    fn _dup(fd: i32) -> i32;
    fn _dup2(fd1: i32, fd2: i32) -> i32;
    fn _close(fd: i32) -> i32;
    fn _get_osfhandle(fd: i32) -> isize;
    fn fflush(stream: *mut c_void) -> i32;
}

#[cfg(windows)]
#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn SetStdHandle(nStdHandle: u32, hHandle: *mut c_void) -> i32;
}

#[cfg(windows)]
const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;

impl SilenceCStdoutGuard {
    fn new() -> Result<Self, CliError> {
        let _ = io::stdout().flush();
        #[cfg(unix)]
        unsafe {
            fflush(ptr::null_mut());
            let saved = dup(1);
            if saved < 0 {
                return Err(CliError::Internal("failed to dup stdout fd".to_string()));
            }
            // O_WRONLY == 1 on Linux and macOS
            let nul = open(c"/dev/null".as_ptr(), 1);
            if nul < 0 {
                close(saved);
                return Err(CliError::Internal("failed to open /dev/null".to_string()));
            }
            if dup2(nul, 1) < 0 {
                close(nul);
                close(saved);
                return Err(CliError::Internal("failed to redirect stdout to /dev/null".to_string()));
            }
            close(nul);
            Ok(Self { saved_fd: saved })
        }
        #[cfg(windows)]
        unsafe {
            fflush(ptr::null_mut());
            let saved = _dup(1);
            if saved < 0 {
                return Err(CliError::Internal("failed to _dup stdout fd".to_string()));
            }
            // _O_WRONLY == 1 on Windows CRT
            let nul = _open(c"NUL".as_ptr(), 1);
            if nul < 0 {
                _close(saved);
                return Err(CliError::Internal("failed to open NUL".to_string()));
            }
            if _dup2(nul, 1) != 0 {
                _close(nul);
                _close(saved);
                return Err(CliError::Internal("failed to redirect CRT stdout to NUL".to_string()));
            }
            _close(nul);
            let fd1_nul_handle = _get_osfhandle(1) as *mut c_void;
            if SetStdHandle(STD_OUTPUT_HANDLE, fd1_nul_handle) == 0 {
                let _ = _dup2(saved, 1);
                _close(saved);
                let restored_win = _get_osfhandle(1) as *mut c_void;
                let _ = SetStdHandle(STD_OUTPUT_HANDLE, restored_win);
                return Err(CliError::Internal(
                    "failed to redirect Win32 STD_OUTPUT_HANDLE to NUL".to_string(),
                ));
            }
            Ok(Self { saved_fd: saved })
        }
    }

    fn finish(mut self) -> Result<(), CliError> {
        self.restore_inner()
    }

    fn restore_inner(&mut self) -> Result<(), CliError> {
        if self.saved_fd >= 0 {
            let fd = self.saved_fd;
            self.saved_fd = -1;
            #[cfg(unix)]
            unsafe {
                fflush(ptr::null_mut());
                let rc = dup2(fd, 1);
                close(fd);
                if rc < 0 {
                    return Err(CliError::Internal("failed to restore stdout fd".to_string()));
                }
            }
            #[cfg(windows)]
            unsafe {
                fflush(ptr::null_mut());
                let rc = _dup2(fd, 1);
                _close(fd);
                if rc != 0 {
                    return Err(CliError::Internal("failed to restore CRT stdout fd".to_string()));
                }
                // `_dup2(fd, 1)` creates a fresh live OS handle for CRT `fd 1` (the original pre-redirect
                // handle was closed by `_dup2(nul, 1)`); sync Win32 `STD_OUTPUT_HANDLE` to that live handle!
                let restored_win = _get_osfhandle(1) as *mut c_void;
                if SetStdHandle(STD_OUTPUT_HANDLE, restored_win) == 0 {
                    return Err(CliError::Internal(
                        "failed to restore Win32 STD_OUTPUT_HANDLE".to_string(),
                    ));
                }
            }
        }
        Ok(())
    }
}

impl Drop for SilenceCStdoutGuard {
    fn drop(&mut self) {
        let _ = self.restore_inner();
    }
}

fn decode_bytes_or_gz(bytes: &[u8], label: &str) -> Result<String, CliError> {
    if bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b {
        let mut gz = GzDecoder::new(bytes);
        let mut buf = String::new();
        gz.read_to_string(&mut buf)
            .map_err(|e| CliError::Input(format!("can't read {label}: {e}")))?;
        Ok(buf)
    } else {
        std::str::from_utf8(bytes)
            .map(|s| s.to_string())
            .map_err(|e| CliError::Input(format!("can't read {label}: {e}")))
    }
}

fn read_input_json<T: DeserializeOwned>(path: Option<&str>) -> Result<T, CliError> {
    let label = path.unwrap_or("stdin");
    let text = match path {
        Some(p) => {
            let bytes = fs::read(p).map_err(|e| CliError::Input(format!("can't read {p}: {e}")))?;
            decode_bytes_or_gz(&bytes, p)?
        }
        None => {
            let mut bytes = Vec::new();
            io::stdin()
                .read_to_end(&mut bytes)
                .map_err(|e| CliError::Input(format!("can't read stdin: {e}")))?;
            decode_bytes_or_gz(&bytes, "stdin")?
        }
    };
    serde_json::from_str(&text)
        .map_err(|e| CliError::Input(format!("{label} is not valid JSON: {e}")))
}

fn read_json_file<T: DeserializeOwned>(path: &str) -> Result<T, CliError> {
    let bytes = fs::read(path).map_err(|e| CliError::Input(format!("can't read {path}: {e}")))?;
    let text = decode_bytes_or_gz(&bytes, path)?;
    serde_json::from_str(&text).map_err(|e| CliError::Input(format!("can't read {path}: {e}")))
}

/// One of the earlier runs a run is handed, read for itself: its entry, and the input and the output that stand in
/// it or in the files it names. An entry that cannot be read is an error of that source and of no other, as an
/// input or an output inside it is: the run reports the source as not used and reads the next. With the result
/// comes the name the entry gives itself, where it can be told, for that report.
fn read_earlier(entry: &serde_json::value::RawValue) -> (Option<String>, Result<EarlierScenarios, CliError>) {
    match serde_json::from_str::<EarlierSource>(entry.get()) {
        Ok(source) => (source.id.clone(), load_earlier(source)),
        Err(e) => {
            // Its name alone, read as strictly as the rest: an entry that gives itself two names has none.
            #[derive(Deserialize)]
            struct Named {
                #[serde(default)]
                id: Option<String>,
            }
            let id = serde_json::from_str::<Named>(entry.get()).ok().and_then(|named| named.id);
            (id, Err(CliError::Input(format!("it can't be read: {e}"))))
        }
    }
}

fn load_earlier(src: EarlierSource) -> Result<EarlierScenarios, CliError> {
    let input = match (src.input, src.input_file) {
        (Some(inp), _) => Some(
            serde_json::from_str::<StandingsInput>(inp.get())
                .map_err(|e| CliError::Input(format!("its input can't be read: {e}")))?,
        ),
        (None, Some(ref p)) => Some(read_json_file::<StandingsInput>(p)?),
        (None, None) => None,
    };
    let output = match (src.output, src.output_file) {
        (Some(out), _) => Some(
            serde_json::from_str::<ScenariosOutput>(out.get())
                .map_err(|e| CliError::Input(format!("its output can't be read: {e}")))?,
        ),
        (None, Some(ref p)) => Some(read_json_file::<ScenariosOutput>(p)?),
        (None, None) => None,
    };
    let (Some(input), Some(output)) = (input, output) else {
        return Err(CliError::Input(
            "each of earlier_scenarios needs an input and an output, or their files".to_string(),
        ));
    };
    Ok(EarlierScenarios {
        id: src.id,
        input,
        output,
    })
}

/// What a scenarios run prints when its output goes to a file: what the output holds, for a caller that keeps the
/// file and does not read it.
fn summary_of(out: &ScenariosOutput) -> ScenariosSummary {
    ScenariosSummary {
        input_digest: out.input_digest.clone(),
        week: out.week,
        games: out.games.len(),
        lists: out.scenarios.len(),
        incomplete: out.scenarios.iter().filter(|sc| !sc.complete).count(),
        by_solver: out.scenarios.iter().filter(|sc| sc.by_solver).count(),
        solver: out.solver,
        faults: out.faults.clone(),
        runtime_ms: out.runtime_ms,
        earlier: out.earlier.clone().unwrap_or_default(),
    }
}

fn write_output<T: Serialize, S: Serialize>(
    result: &T,
    summary: &S,
    out_path: Option<&str>,
) -> Result<(), CliError> {
    let mut json =
        serde_json::to_string(result).map_err(|e| CliError::Internal(e.to_string()))?;
    json.push('\n');
    let stdout_payload = if let Some(path) = out_path {
        fs::write(path, json).map_err(|e| CliError::Internal(format!("can't write {path}: {e}")))?;
        let mut sum_json =
            serde_json::to_string(summary).map_err(|e| CliError::Internal(e.to_string()))?;
        sum_json.push('\n');
        sum_json
    } else {
        json
    };
    let mut out = io::stdout().lock();
    out.write_all(stdout_payload.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|e| CliError::Internal(format!("can't write stdout: {e}")))
}

fn run_cli() -> Result<(), CliError> {
    let cli_started = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map(|s| s.as_str());
    let Some(known) = command.and_then(flags_of) else {
        let got = command.unwrap_or("(none)");
        return Err(CliError::Input(format!(
            "unknown command: {got}; expected \"standings\", \"clinch\", \"scenarios\", \"reprove\", \"digest\" or \"identity\""
        )));
    };
    let flags = Flags::read(command.unwrap_or_default(), &known, &args[1..])?;

    let in_path = flags.text("--in");
    let out_path = flags.text("--out");
    let empty_summary = serde_json::json!({});

    match command {
        Some("standings") => {
            let input: StandingsInput = read_input_json(in_path)?;
            let trace = flags.has("--trace");
            let out = {
                let quiet = SilenceCStdoutGuard::new()?;
                let res = compute_standings(&input, trace)?;
                quiet.finish()?;
                res
            };
            write_output(&out, &empty_summary, out_path)
        }
        Some("clinch") => {
            let default_workers = std::thread::available_parallelism()
                .map(|n| (n.get() as u64).min(2))
                .unwrap_or(1);
            let workers = flags.count("--workers")?.unwrap_or(default_workers) as usize;
            let total_ms = flags.count("--total-ms")?;
            let input: StandingsInput = read_input_json(in_path)?;
            let out = {
                let quiet = SilenceCStdoutGuard::new()?;
                let res = compute_clinch(
                    &input,
                    &ClinchOptions {
                        total_time_limit: total_ms.map(Duration::from_millis),
                        started_at: Some(cli_started),
                        destiny: true,
                        workers,
                        ..ClinchOptions::default()
                    },
                )?;
                quiet.finish()?;
                res
            };
            write_output(&out, &empty_summary, out_path)
        }
        Some("scenarios") => {
            let workers = flags.count("--workers")?.unwrap_or(2) as usize;
            let total_ms = flags.count("--total-ms")?;
            // For the gate's region test: so many of the regions each list found possible go into the output.
            let regions = flags.count("--regions")?.unwrap_or(0) as usize;

            let cli_in: ScenariosCliInput = read_input_json(in_path)?;
            let mut unread: Vec<EarlierReport> = Vec::new();
            let earlier_opt = if let Some(raw_list) = cli_in.earlier_scenarios {
                let mut loaded = Vec::with_capacity(raw_list.len());
                for entry in raw_list {
                    match read_earlier(&entry) {
                        (_, Ok(es)) => loaded.push(es),
                        (id, Err(CliError::Input(msg) | CliError::Internal(msg))) => {
                            unread.push(EarlierReport { id, as_of: None, used: false, reason: Some(msg), ways: 0 });
                        }
                    }
                }
                Some(loaded)
            } else {
                None
            };

            let mut out = {
                let quiet = SilenceCStdoutGuard::new()?;
                let res = compute_scenarios(
                    &cli_in.base,
                    &ScenarioOptions {
                        statuses: cli_in.clinch_statuses,
                        teams: None,
                        earlier: earlier_opt,
                        total_time_limit: total_ms.map(Duration::from_millis),
                        started_at: Some(cli_started),
                        workers,
                        regions,
                        ..ScenarioOptions::default()
                    },
                )?;
                quiet.finish()?;
                res
            };

            if !unread.is_empty() {
                let mut combined = unread;
                if let Some(existing) = out.earlier.take() {
                    combined.extend(existing);
                }
                out.earlier = Some(combined);
            }

            write_output(&out, &summary_of(&out), out_path)
        }
        Some("reprove") => {
            let cli_in: ReproveCliInput = read_input_json(in_path)?;
            let Some(claims) = cli_in.claims else {
                return Err(CliError::Input("reprove needs \"claims\"".to_string()));
            };
            let out = {
                let quiet = SilenceCStdoutGuard::new()?;
                let res = reprove_claims(
                    &cli_in.base,
                    &claims,
                    &ReproveOptions {
                        search_time_limit: cli_in.search_time_limit_ms.map(Duration::from_millis),
                        total_time_limit: cli_in.total_time_limit_ms.map(Duration::from_millis),
                    },
                )?;
                quiet.finish()?;
                res
            };
            write_output(&out, &empty_summary, out_path)
        }
        Some("digest") => {
            let input: StandingsInput = read_input_json(in_path)?;
            let out = serde_json::json!({ "schema": "standings-digest/1", "input_digest": input_digest(&input) });
            write_output(&out, &empty_summary, out_path)
        }
        Some("identity") => {
            let out = serde_json::json!({
                "schema": "standings-identity/1",
                "engine_version": STANDINGS_VERSION,
                "clinch_method": CLINCH_METHOD,
                "scenario_method": SCENARIO_METHOD,
                // The version of the solver a run would use here, or null: a run without one answers by search
                // alone, and the notice on stderr says why there is none.
                "solver": solver_version(),
            });
            write_output(&out, &empty_summary, out_path)
        }
        _ => unreachable!("a command with flags is one of the six"),
    }
}

fn main() {
    // A panic prints nothing where it happens: its place and what it said are kept for whoever catches it. One in
    // the work on a list or on a team's statuses is caught there and is a fault of that list or team, which the run
    // reports in its output. Any other is caught here and ends the run as an internal error.
    //
    // The error stream of a run that failed is one JSON object and nothing else, since whoever started the run
    // reads it as that. What the engine has to say beside its output (that it found no solver) is therefore said
    // here, when the end of the run is known: in lines of its own after a run that ended well, and inside the error
    // after one that did not. One thing still comes as it is: what the Python of a helper writes to its own error
    // stream, which it inherits from this process.
    panics::keep_places();
    let err = match std::panic::catch_unwind(run_cli) {
        Ok(Ok(())) => {
            for notice in notices() {
                eprintln!("standings: {notice}");
            }
            return;
        }
        Ok(Err(err)) => err,
        Err(panic) => CliError::Internal(format!("panic{}", panics::said(&*panic))),
    };
    let (kind, msg, code) = match err {
        CliError::Input(m) => ("invalid_input", m, 2),
        CliError::Internal(m) => ("internal_error", m, 1),
    };
    let mut payload = serde_json::json!({
        "error": kind,
        "message": msg,
    });
    let notices = notices();
    if !notices.is_empty() {
        payload["notices"] = serde_json::json!(notices);
    }
    eprintln!("{payload}");
    process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An earlier output that cannot be read is an error of its own source, which the run reports as not used. It
    /// does not keep the input as a whole from being read, and it is read as strictly where it stands in the input
    /// as where it stands in a file: a condition of another kind, a field given twice (of which a parsed value would
    /// keep the last) and a number no field can hold all make their own source unreadable, and no other.
    #[test]
    fn an_earlier_output_that_cannot_be_read_is_an_error_of_its_source() {
        let season = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../standings-gate/data/seasons/wildcard-three-clubs-sweep.input.json");
        let season = fs::read_to_string(season).unwrap();
        let season = season.trim_end();
        let fields = season.strip_suffix('}').expect("the season is one object");
        // The text of an output with one list of one way of one condition.
        let output = |condition: &str| {
            format!(
                r#"{{"schema": "scenarios-output/1", "engine_version": "1", "rules_id": "nfl@2020", "method": "exact-scenarios@3",
                    "league": "nfl", "season": 2021, "as_of": null, "week": 1, "games": [],
                    "scenarios": [{{"team": "a", "target": "playoffs", "outcome": "eliminate", "complete": true, "alternatives": [[{condition}]]}}]}}"#
            )
        };
        let conditions = [
            r#"{"game": "g1", "results": ["home"], "team": "a", "result": "win"}"#,
            r#"{"kind": "at_least", "min_half_wins": 3, "games": []}"#,
            r#"{"game": "g1", "results": ["home"], "results": ["away"], "team": "a", "result": "win"}"#,
            r#"{"game": "g1", "results": ["home"], "team": "a", "result": "win", "min_half_wins": 1e400}"#,
        ];
        let sources: Vec<String> =
            conditions.iter().map(|c| format!(r#"{{"id": "earlier", "input": {season}, "output": {}}}"#, output(c))).collect();
        let text = format!(r#"{fields}, "earlier_scenarios": [{}]}}"#, sources.join(","));

        let input: ScenariosCliInput = serde_json::from_str(&text).expect("the input is read, whatever its earlier outputs hold");
        let loaded: Vec<bool> = input
            .earlier_scenarios
            .unwrap()
            .into_iter()
            .map(|source| match read_earlier(&source).1 {
                Ok(_) => true,
                Err(CliError::Input(why)) => {
                    assert!(why.contains("output"), "{why}");
                    false
                }
                Err(_) => panic!("an output that cannot be read is an error of the input"),
            })
            .collect();
        assert_eq!(loaded, [true, false, false, false]);

        // The same holds for the input a source comes with: one that cannot be read (a score as text) is an error
        // of that source, and the source after it is read.
        let bad_input = season.replacen(r#""home_score": "#, r#""home_score": "7", "was": "#, 1);
        assert_ne!(bad_input, season);
        let sources = [&bad_input[..], season].map(|input| format!(r#"{{"id": "earlier", "input": {input}, "output": {}}}"#, output(conditions[0])));
        let text = format!(r#"{fields}, "earlier_scenarios": [{}]}}"#, sources.join(","));
        let input: ScenariosCliInput = serde_json::from_str(&text).expect("the input is read, whatever its earlier inputs hold");
        let loaded: Vec<Result<(), String>> = input
            .earlier_scenarios
            .unwrap()
            .into_iter()
            .map(|source| match read_earlier(&source).1 {
                Ok(_) => Ok(()),
                Err(CliError::Input(why)) => Err(why),
                Err(_) => panic!("an input that cannot be read is an error of the input"),
            })
            .collect();
        assert!(loaded[0].as_ref().is_err_and(|why| why.contains("its input can't be read")) && loaded[1].is_ok(), "{loaded:?}");

        // And for an entry that cannot be read as a source at all: its input given twice, a number where the name
        // of a file belongs. Each is reported under its own name, and the source after them is read.
        let good = format!(r#"{{"id": "good", "input": {season}, "output": {}}}"#, output(conditions[0]));
        let twice = format!(r#"{{"id": "twice", "input": {season}, "input": {season}, "output": {}}}"#, output(conditions[0]));
        let no_name = r#"{"id": "a number", "input_file": 7, "output_file": "out.json"}"#;
        // An entry with two names is reported under neither.
        let two_names = r#"{"id": "one", "id": "other", "input_file": "in.json", "output_file": "out.json"}"#;
        let (id, read) = read_earlier(&serde_json::value::RawValue::from_string(two_names.to_string()).unwrap());
        assert!(id.is_none() && read.is_err());
        let text = format!(r#"{fields}, "earlier_scenarios": [{twice}, {no_name}, {good}]}}"#);
        let input: ScenariosCliInput = serde_json::from_str(&text).expect("the input is read, whatever its earlier runs are");
        let read: Vec<(Option<String>, Result<(), String>)> = input
            .earlier_scenarios
            .unwrap()
            .iter()
            .map(|entry| match read_earlier(entry) {
                (id, Ok(_)) => (id, Ok(())),
                (id, Err(CliError::Input(why))) => (id, Err(why)),
                (_, Err(_)) => panic!("an entry that cannot be read is an error of the input"),
            })
            .collect();
        let ids: Vec<&str> = read.iter().map(|(id, _)| id.as_deref().unwrap()).collect();
        assert_eq!(ids, ["twice", "a number", "good"]);
        assert!(read[0].1.as_ref().is_err_and(|why| why.contains("it can't be read")) && read[1].1.as_ref().is_err_and(|why| why.contains("it can't be read")), "{read:?}");
        assert!(read[2].1.is_ok(), "{read:?}");
    }

    /// A command takes the flags it has and no others. A flag it does not know is refused, and so is `--uncapped`,
    /// which the engine had until a run without `--total-ms` came to mean a run without a stop.
    #[test]
    fn a_command_takes_only_its_own_flags() {
        let args = |text: &str| -> Vec<String> { text.split_whitespace().map(str::to_string).collect() };
        let read = |command: &str, text: &str| Flags::read(command, &flags_of(command).unwrap(), &args(text));
        let refused = |command: &str, text: &str, why: &str| match read(command, text) {
            Err(CliError::Input(message)) => assert!(message.contains(why), "{message}"),
            _ => panic!("{command} {text} is taken"),
        };

        let flags = read("scenarios", "--in a.json --workers 3 --total-ms 5000 --regions 12 --out b.json").unwrap();
        assert_eq!((flags.text("--in"), flags.text("--out")), (Some("a.json"), Some("b.json")));
        assert_eq!((flags.count("--workers").unwrap(), flags.count("--total-ms").unwrap(), flags.count("--regions").unwrap()), (Some(3), Some(5000), Some(12)));
        // A run that is given no time has no stop.
        let flags = read("scenarios", "--workers 2").unwrap();
        assert_eq!(flags.count("--total-ms").unwrap(), None);
        assert!(read("standings", "--trace").unwrap().has("--trace"));
        // A flag without a value leaves the next argument to be read as what it is.
        let flags = read("standings", "--trace --in a.json").unwrap();
        assert!(flags.has("--trace") && flags.text("--in") == Some("a.json"));
        refused("standings", "--trace --bogus", "no flag --bogus");
        refused("standings", "--trace stray", "no flag stray");
        refused("standings", "--trace --trace", "given twice");
        assert!(read("clinch", "--workers 2 --total-ms 1000").is_ok());

        refused("scenarios", "--uncapped", "no flag --uncapped");
        refused("scenarios", "--workers 2 --wokers 3", "no flag --wokers");
        refused("clinch", "--regions 3", "no flag --regions");
        refused("reprove", "--total-ms 5", "no flag --total-ms");
        refused("identity", "--in a.json", "no flag --in");
        refused("digest", "--workers 2", "no flag --workers");
        assert_eq!(read("digest", "--in a.json").unwrap().text("--in"), Some("a.json"));
        assert_eq!(read("identity", "--out b.json").unwrap().text("--out"), Some("b.json"));
        refused("scenarios", "stray", "no flag stray");
        refused("scenarios", "--workers 2 --workers 3", "given twice");
        refused("scenarios", "--workers", "needs a value");
        refused("scenarios", "--workers --total-ms 5", "needs a value");
        assert!(matches!(read("scenarios", "--workers 0").unwrap().count("--workers"), Err(CliError::Input(_))));
        assert!(matches!(read("scenarios", "--total-ms soon").unwrap().count("--total-ms"), Err(CliError::Input(_))));
        assert!(flags_of("scenario").is_none());
    }

    #[test]
    fn the_summary_says_whether_the_run_had_its_solver() {
        let output = |solver: bool| -> ScenariosOutput {
            serde_json::from_value(serde_json::json!({
                "schema": "scenarios-output/1", "engine_version": "x", "rules_id": "x", "method": "x", "league": "nfl",
                "season": 2024, "as_of": null, "input_digest": "x", "week": 17, "games": ["g1", "g2"], "carried": [],
                "scenarios": [], "solver": solver, "faults": ["nfl-den Playoffs Clinch: why"], "runtime_ms": 5
            }))
            .expect("an output")
        };
        for solver in [false, true] {
            let summary = serde_json::to_value(summary_of(&output(solver))).expect("a summary");
            assert_eq!(summary["solver"], serde_json::json!(solver));
            assert_eq!(summary["input_digest"], serde_json::json!("x"));
            assert_eq!((summary["week"].as_i64(), summary["games"].as_u64(), summary["faults"].as_array().map(Vec::len)), (Some(17), Some(2), Some(1)));
        }
    }

    #[test]
    fn silence_stdout_guard_restores_live_stdout_across_handle_churn() {
        for _ in 0..8 {
            let guard = SilenceCStdoutGuard::new().expect("redirect stdout");
            // Allocate temporary files while redirected to exercise OS handle reuse on Windows.
            let tmp = std::env::temp_dir().join(format!("podds_guard_{}.tmp", process::id()));
            let _f = fs::File::create(&tmp).expect("create temp file");
            guard.finish().expect("restore stdout");
            let _ = fs::remove_file(&tmp);
            let mut out = io::stdout().lock();
            out.flush().expect("restored stdout must flush cleanly");
        }
    }
}
